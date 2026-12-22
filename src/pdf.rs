//! PDF viewer: the pages under each other, drawn on a background thread
//! while they are in view or next to it. Their text can be found and copied.

use crate::app::{Action, State};
use crate::db::{DbError, R, Task};
use crate::theme;
use egui::{Color32, ColorImage, Key, Modifiers, Pos2, Rect, RichText, Stroke, Vec2, pos2, vec2};
use egui_phosphor::bold as icon;
use hayro::hayro_interpret as pi;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo;
use pi::util::TransformExt;
use std::collections::HashMap;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Space around and between the pages.
const GAP: f32 = 12.0;
/// Longest side of a page picture in pixels (64 MB at most); beyond it a page is scaled up.
const MAX_SIDE: usize = 4096;

struct Doc {
    pdf: Arc<Pdf>,
    /// Page sizes in points, 1/72 inch.
    sizes: Vec<Vec2>,
}

fn load(path: &Path) -> R<Doc> {
    let data = std::fs::read(path).map_err(|e| DbError::new(format!("{}: {e}", path.display())))?;
    let pdf = Pdf::new(data).map_err(|e| {
        DbError::new(match e {
            LoadPdfError::Decryption(_) => "This PDF is protected with a password. Hematite cannot open it.",
            LoadPdfError::Invalid => "This file is not a readable PDF.",
        })
    })?;
    // a broken file may claim any size; 14400 is the format's own limit
    let side = |v: f32| if v.is_nan() { 1.0 } else { v.clamp(1.0, 14400.0) };
    let sizes: Vec<Vec2> = pdf.pages().iter().map(|p| p.render_dimensions()).map(|(w, h)| vec2(side(w), side(h))).collect();
    if sizes.is_empty() {
        return Err(DbError::new("This PDF has no pages."));
    }
    Ok(Doc { pdf: Arc::new(pdf), sizes })
}

/// Page `n` as a picture `width` pixels wide, smaller where a side would pass `max_side`.
fn draw(pdf: &Pdf, n: usize, width: u32, max_side: usize) -> R<ColorImage> {
    let page = pdf.pages().get(n).ok_or_else(|| DbError::new("no such page"))?;
    let (w, h) = page.render_dimensions();
    let scale = (width as f32 / w).min(max_side as f32 / w.max(h));
    let look = hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE };
    let pic = hayro::render(page, &hayro::RenderCache::new(), &Default::default(), &Default::default(), &look);
    Ok(ColorImage::from_rgba_premultiplied([pic.width().into(), pic.height().into()], pic.data_as_u8_slice()))
}

/// Top of every page at `scale`, and the height of them all.
fn tops(sizes: &[Vec2], scale: f32) -> (Vec<f32>, f32) {
    let mut y = GAP;
    let tops = sizes
        .iter()
        .map(|s| {
            let top = y;
            y += s.y * scale + GAP;
            top
        })
        .collect();
    (tops, y)
}

/// The characters of a page in reading order, each with its box in points.
#[derive(Default)]
struct Text {
    chars: Vec<char>,
    boxes: Vec<Rect>,
}

impl Text {
    /// Many PDFs place words without any space or line end between them; those are added here.
    fn push(&mut self, c: char, b: Rect) {
        let c = if c.is_whitespace() || c.is_control() { ' ' } else { c };
        if let (Some(&last), Some(&prev)) = (self.boxes.last(), self.chars.last()) {
            let h = last.height().max(b.height());
            let same_line = (last.center().y - b.center().y).abs() < h * 0.5 && b.left() > last.left() - h;
            let gap = if !same_line {
                Some('\n')
            } else if b.left() - last.right() > h * 0.18 && prev != ' ' && c != ' ' {
                Some(' ')
            } else {
                None
            };
            if let Some(g) = gap {
                self.chars.push(g);
                self.boxes.push(Rect::from_min_max(last.right_top(), last.right_bottom()));
            }
        }
        self.chars.push(c);
        self.boxes.push(b);
    }

    /// Where `needle` stands, in either case; a line end counts as a space.
    fn find(&self, needle: &str) -> Vec<Range<usize>> {
        let fold = |c: char| if c.is_whitespace() { ' ' } else { c.to_lowercase().next().unwrap_or(c) };
        let needle: Vec<char> = needle.chars().map(fold).collect();
        if needle.is_empty() {
            return Vec::new();
        }
        let hay: Vec<char> = self.chars.iter().copied().map(fold).collect();
        hay.windows(needle.len()).enumerate().filter(|(_, w)| *w == needle).map(|(i, _)| i..i + needle.len()).collect()
    }

    /// One box per line for the characters of `range`.
    fn marks(&self, range: Range<usize>) -> Vec<Rect> {
        let mut out: Vec<Rect> = Vec::new();
        let mut new_line = true;
        for i in range {
            if self.chars[i] == '\n' {
                new_line = true;
                continue;
            }
            match out.last_mut() {
                Some(r) if !new_line => *r = r.union(self.boxes[i]),
                _ => out.push(self.boxes[i]),
            }
            new_line = false;
        }
        out
    }

    /// The character nearest to `at`, and how far away it is.
    fn nearest(&self, at: Pos2) -> Option<(usize, f32)> {
        let far = |b: &Rect| (b.top() - at.y).max(at.y - b.bottom()).max(0.0) * 4.0 + (b.left() - at.x).max(at.x - b.right()).max(0.0);
        let real = self.boxes.iter().enumerate().filter(|(i, _)| self.chars[*i] != '\n');
        real.map(|(i, b)| (i, far(b))).min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// The gap between two characters that is nearest to `at`.
    fn caret(&self, at: Pos2) -> usize {
        self.nearest(at).map_or(0, |(i, _)| i + usize::from(at.x > self.boxes[i].center().x))
    }

    fn word(&self, i: usize) -> Range<usize> {
        let part = |c: &char| c.is_alphanumeric() || *c == '_';
        let from = self.chars[..i].iter().rposition(|c| !part(c)).map_or(0, |p| p + 1);
        let to = self.chars[i..].iter().position(|c| !part(c)).map_or(self.chars.len(), |p| i + p);
        from.min(to)..to
    }
}

/// Takes the characters out of a page's drawing instructions.
impl<'a> pi::Device<'a> for Text {
    fn draw_glyph_run(&mut self, run: &pi::font::GlyphRun<'_, 'a>, props: pi::DrawProps<'a>, _: &pi::DrawMode) {
        for g in run.glyphs() {
            let text = match g.as_unicode() {
                Some(pi::hayro_cmap::BfString::Char(c)) => c.to_string(),
                Some(pi::hayro_cmap::BfString::String(s)) => s,
                None => continue,
            };
            let width = match &**g {
                pi::font::Glyph::Outline(o) => o.advance_width(),
                pi::font::Glyph::Type3(t) => t.advance_width(),
            };
            // 1000 units to the em; a usual height above and below the base line
            let part = f64::from(width.unwrap_or(500.0)) / text.chars().count().max(1) as f64;
            for (k, c) in text.chars().enumerate() {
                let b = kurbo::Rect::new(k as f64 * part, -220.0, (k + 1) as f64 * part, 880.0);
                let b = (props.transform * g.transform()).transform_rect_bbox(b);
                self.push(c, Rect::from_min_max(pos2(b.x0 as f32, b.y0 as f32), pos2(b.x1 as f32, b.y1 as f32)));
            }
        }
    }
    fn draw_path(&mut self, _: &kurbo::BezPath, _: pi::DrawProps<'a>, _: &pi::DrawMode) {}
    fn draw_image(&mut self, _: pi::Image<'a, '_>, _: pi::ImageDrawProps<'a>) {}
    fn push_clip_path(&mut self, _: &pi::ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<pi::SoftMask<'a>>, _: pi::BlendMode, _: bool, _: bool) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

fn read_text(pdf: &Arc<Pdf>) -> Vec<Text> {
    let mut cache = pi::InterpreterCache::new();
    let mut out = Vec::new();
    for page in pdf.pages().iter() {
        // the tab was closed
        if Arc::strong_count(pdf) == 1 {
            break;
        }
        let text = catch_unwind(AssertUnwindSafe(|| {
            let mut text = Text::default();
            let (w, h) = page.render_dimensions();
            let area = kurbo::Rect::new(0.0, 0.0, w.into(), h.into());
            let mut cx = pi::Context::new(page.initial_transform(true).to_kurbo(), area, &cache, page.xref(), Default::default());
            pi::interpret_page(page, &mut cx, &mut text);
            text
        }));
        // one broken page does not cost the others their text
        out.push(text.unwrap_or_else(|_| {
            cache = pi::InterpreterCache::new();
            Text::default()
        }));
    }
    out
}

#[derive(Default)]
struct Find {
    query: String,
    focus: bool,
    /// Page and characters of every match.
    hits: Vec<(usize, Range<usize>)>,
    current: usize,
}

/// A place in the text: page, and the character it stands before.
type Caret = (usize, usize);

/// The characters of `page` between two places.
fn selected(sel: (Caret, Caret), page: usize, len: usize) -> Range<usize> {
    let (a, b) = (sel.0.min(sel.1), sel.0.max(sel.1));
    if page < a.0 || page > b.0 {
        return 0..0;
    }
    let from = if page == a.0 { a.1.min(len) } else { 0 };
    from..if page == b.0 { b.1.min(len) } else { len }
}

struct Shot {
    /// The width asked for, in pixels.
    width: u32,
    /// None: the page could not be drawn.
    tex: Option<egui::TextureHandle>,
}

pub struct PdfView {
    pub id: u64,
    pub path: PathBuf,
    /// In its own part of the window, next to the code; kept up to date by the app.
    pub beside: bool,
    load: Option<Task<Doc>>,
    doc: Option<Doc>,
    error: Option<String>,
    /// None fits the width.
    zoom: Option<f32>,
    /// Scale of the last frame.
    scale: f32,
    /// Page at the top of the view, and how much of it is scrolled past.
    at: (usize, f32),
    jump: bool,
    shots: HashMap<usize, Shot>,
    drawing: Option<(usize, u32, Task<ColorImage>)>,
    reading: Option<Task<Vec<Text>>>,
    /// Per page; empty until it is read.
    text: Vec<Text>,
    find: Option<Find>,
    /// Scroll to the current match.
    reveal: bool,
    /// Where the selection began and where it is now.
    sel: Option<(Caret, Caret)>,
}

impl PdfView {
    /// `page` counts from 0; past the end it is the last one.
    pub fn new(path: PathBuf, page: usize, ctx: &egui::Context) -> PdfView {
        let file = path.clone();
        PdfView {
            id: crate::app::next_id(),
            path,
            beside: false,
            load: Some(Task::spawn(ctx, move || load(&file))),
            doc: None,
            error: None,
            zoom: None,
            scale: 0.0,
            at: (page, 0.0),
            jump: true,
            shots: HashMap::new(),
            drawing: None,
            reading: None,
            text: Vec::new(),
            find: None,
            reveal: false,
            sel: None,
        }
    }

    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn page(&self) -> usize {
        self.at.0
    }

    fn go(&mut self, page: usize) {
        self.at = (page, 0.0);
        self.jump = true;
    }

    fn zoom_by(&mut self, factor: f32) {
        self.zoom = Some((self.scale * factor).clamp(0.1, 6.0));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if let Some(r) = self.load.as_mut().and_then(|t| t.poll()) {
            self.load = None;
            match r {
                Ok(d) => {
                    self.at.0 = self.at.0.min(d.sizes.len() - 1);
                    let pdf = d.pdf.clone();
                    self.reading = Some(Task::spawn(ui.ctx(), move || Ok(read_text(&pdf))));
                    self.doc = Some(d);
                }
                Err(e) => self.error = Some(e.msg),
            }
        }
        if let Some(r) = self.reading.as_mut().and_then(|t| t.poll()) {
            self.reading = None;
            self.text = r.unwrap_or_default();
            self.search();
        }
        if let Some((n, width, r)) = self.drawing.as_mut().and_then(|(n, w, t)| t.poll().map(|r| (*n, *w, r))) {
            self.drawing = None;
            let tex = r.ok().map(|img| ui.ctx().load_texture(format!("pdf-{}-{n}", self.id), img, egui::TextureOptions::LINEAR));
            self.shots.insert(n, Shot { width, tex });
        }
        // level with the worksheet's toolbar next to it
        let (top, bottom) = if theme::graphite() { (9, 8) } else { (6, 6) };
        egui::Frame::new().inner_margin(egui::Margin { left: theme::CONTENT_PAD, right: theme::CONTENT_PAD, top, bottom }).show(ui, |ui| {
            ui.horizontal(|ui| self.toolbar(ui, st));
        });
        if self.doc.is_some() {
            self.keys(ui, st);
            self.find_bar(ui);
        }
        if theme::graphite() {
            // from edge to edge of the sheet
            let y = ui.cursor().top() - ui.spacing().item_spacing.y;
            ui.painter().hline(ui.max_rect().x_range().expand(2.0), y, Stroke::new(1.0, theme::line(ui)));
        }
        if let Some(e) = &self.error {
            ui.centered_and_justified(|ui| ui.colored_label(theme::of(ui).err, e));
        } else if self.doc.is_none() {
            ui.centered_and_justified(theme::spinner);
        } else {
            self.pages(ui, st);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let muted = theme::of(ui).muted;
        let avail = ui.available_width();
        // the worksheet's buttons: framed in the original design, bare in Graphite
        let tool = |ui: &mut egui::Ui, on: bool, picked: bool, text: &str, tip: &str| {
            let b = egui::Button::new(text).selected(picked);
            let r = ui.add_enabled(on, if theme::graphite() { b.frame_when_inactive(picked) } else { b });
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, on, tip));
            r.on_hover_text(tip).clicked()
        };
        if let Some(count) = self.doc.as_ref().map(|d| d.sizes.len()) {
            let page = self.at.0;
            // the page field and the keys are left in a very narrow pane
            let arrows = avail >= 270.0;
            if arrows && tool(ui, page > 0, false, icon::CARET_UP, "Previous page (Page Up)") {
                self.go(page - 1);
            }
            let mut shown = page + 1;
            if ui.add(egui::DragValue::new(&mut shown).range(1..=count)).on_hover_text("Page").changed() {
                self.go(shown - 1);
            }
            ui.label(RichText::new(format!("/ {count}")).color(muted));
            if arrows && tool(ui, page + 1 < count, false, icon::CARET_DOWN, "Next page (Page Down)") {
                self.go(page + 1);
            }
            if avail >= 380.0 {
                ui.separator();
                if tool(ui, true, false, icon::MINUS, "Zoom out (Ctrl+scroll)") {
                    self.zoom_by(0.8);
                }
                // 100 % is the size on paper at 96 dpi
                ui.label(RichText::new(format!("{:.0} %", self.scale * 75.0)).color(muted));
                if tool(ui, true, false, icon::PLUS, "Zoom in (Ctrl+scroll)") {
                    self.zoom_by(1.25);
                }
                if tool(ui, self.zoom.is_some(), false, icon::ARROWS_HORIZONTAL, "Fit the width") {
                    self.zoom = None;
                }
            } else {
                let look = egui::Button::new(icon::DOTS_THREE);
                let look = if theme::graphite() { look.frame_when_inactive(false) } else { look };
                egui::containers::menu::MenuButton::from_button(look).ui(ui, |ui| {
                    if theme::menu_item(ui, "Find", "Ctrl+F").clicked() {
                        self.open_find();
                    }
                    if ui.button("Zoom in").clicked() {
                        self.zoom_by(1.25);
                    }
                    if ui.button("Zoom out").clicked() {
                        self.zoom_by(0.8);
                    }
                    if ui.button("Fit the width").clicked() {
                        self.zoom = None;
                    }
                })
                .0
                .on_hover_text("More");
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (glyph, name) = if self.beside { (icon::CORNERS_OUT, "Full page") } else { (icon::COLUMNS, "Beside the code") };
            let text = if avail >= 520.0 { format!("{glyph}  {name}") } else { glyph.to_string() };
            if tool(ui, true, false, &text, name) {
                st.actions.push(Action::PlacePdf { id: self.id, beside: !self.beside });
            }
            if self.doc.is_some() && avail >= 380.0 && tool(ui, true, self.find.is_some(), icon::MAGNIFYING_GLASS, &theme::keys("Find (Ctrl+F)")) {
                match self.find {
                    Some(_) => self.find = None,
                    None => self.open_find(),
                }
            }
        });
    }

    fn open_find(&mut self) {
        let picked = self.selected_text().filter(|t| !t.contains('\n'));
        let f = self.find.get_or_insert_with(Find::default);
        f.focus = true;
        if let Some(q) = picked {
            f.query = q;
        }
        self.search();
    }

    /// Find the query again, from the page in view on.
    fn search(&mut self) {
        let Some(f) = &mut self.find else { return };
        f.hits = self.text.iter().enumerate().flat_map(|(n, t)| t.find(&f.query).into_iter().map(move |r| (n, r))).collect();
        f.current = f.hits.iter().position(|(n, _)| *n >= self.at.0).unwrap_or(0);
        self.reveal = !f.hits.is_empty();
    }

    fn step(&mut self, forward: bool) {
        let Some(f) = self.find.as_mut().filter(|f| !f.hits.is_empty()) else { return };
        f.current = (f.current + if forward { 1 } else { f.hits.len() - 1 }) % f.hits.len();
        self.reveal = true;
    }

    /// The editor's find bar, without what only makes sense for text that can be changed.
    fn find_bar(&mut self, ui: &mut egui::Ui) {
        let Some(f) = &mut self.find else { return };
        let (mut close, mut again, mut step) = (false, false, None);
        let pad = egui::Margin { left: theme::CONTENT_PAD, right: theme::CONTENT_PAD, top: 0, bottom: 4 };
        egui::Frame::new().inner_margin(pad).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                let r = ui.add(theme::line_edit(&mut f.query).hint_text(format!("{}  Find", icon::MAGNIFYING_GLASS)).desired_width(200.0));
                if std::mem::take(&mut f.focus) {
                    r.request_focus();
                }
                if theme::submitted(ui, &r) {
                    step = Some(!ui.input(|i| i.modifiers.shift));
                    r.request_focus();
                }
                again = r.changed();
                if ui.button(icon::ARROW_UP).on_hover_text("Previous (Shift+Enter)").clicked() {
                    step = Some(false);
                }
                if ui.button(icon::ARROW_DOWN).on_hover_text("Next (Enter, F3)").clicked() {
                    step = Some(true);
                }
                let status = if self.reading.is_some() {
                    "Reading the text…".to_string()
                } else if self.text.iter().all(|t| t.chars.is_empty()) {
                    "This PDF has no text, only pictures".to_string()
                } else if f.query.is_empty() {
                    String::new()
                } else if f.hits.is_empty() {
                    "No matches".to_string()
                } else {
                    format!("{} of {}", f.current + 1, f.hits.len())
                };
                ui.label(RichText::new(status).weak());
                let esc = ui.input(|i| i.key_pressed(Key::Escape)) && (r.has_focus() || r.lost_focus());
                close = ui.button(icon::X).on_hover_text("Close (Esc)").clicked() || esc;
            });
        });
        if close {
            self.find = None;
        } else if again {
            self.search();
        } else if let Some(forward) = step {
            self.step(forward);
        }
    }

    fn selected_text(&self) -> Option<String> {
        let sel = self.sel?;
        let pages = self.text.iter().enumerate().map(|(n, t)| t.chars[selected(sel, n, t.chars.len())].iter().collect::<String>());
        let text = pages.filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
        (!text.is_empty()).then_some(text)
    }

    fn keys(&mut self, ui: &egui::Ui, st: &State) {
        if st.active != Some(self.id) || ui.memory(|m| m.top_modal_layer().is_some()) {
            return;
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            self.open_find();
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::F3)) {
            self.step(false);
        }
        let pressed = |k| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if pressed(Key::F3) {
            self.step(true);
        }
        // the rest belongs to a field while one has the keyboard
        if ui.memory(|m| m.focused().is_some()) {
            return;
        }
        if ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
            && let Some(t) = self.selected_text()
        {
            ui.ctx().copy_text(t);
        }
        let last = self.doc.as_ref().map_or(0, |d| d.sizes.len() - 1);
        if pressed(Key::Home) {
            self.go(0);
        }
        if pressed(Key::End) {
            self.go(last);
        }
        if pressed(Key::PageDown) {
            self.go((self.at.0 + 1).min(last));
        }
        if pressed(Key::PageUp) {
            // first to the top of a page that is half scrolled past
            self.go(if self.at.1 > 0.05 { self.at.0 } else { self.at.0.saturating_sub(1) });
        }
    }

    fn pages(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if ui.rect_contains_pointer(ui.available_rect_before_wrap()) {
            let z = ui.input(|i| i.zoom_delta());
            if z != 1.0 {
                self.zoom_by(z);
            }
        }
        let Some(doc) = &self.doc else { return };
        let widest = doc.sizes.iter().map(|s| s.x).fold(1.0, f32::max);
        let room = ui.available_width() - ui.spacing().scroll.allocated_width() - 2.0 * GAP;
        let scale = self.zoom.unwrap_or((room / widest).max(0.05));
        let (tops, height) = tops(&doc.sizes, scale);
        let mut area = egui::ScrollArea::both().id_salt(("pdf", self.id)).auto_shrink(false);
        // another scale or page: the place in the text stays, not the distance from the top
        if std::mem::take(&mut self.jump) || (self.scale != scale && self.scale != 0.0) {
            let (n, part) = self.at;
            area = area.vertical_scroll_offset(tops[n] - GAP + part * doc.sizes[n].y * scale);
        }
        self.scale = scale;
        let ppp = ui.ctx().pixels_per_point();
        let max_side = ui.input(|i| i.max_texture_side).min(MAX_SIDE);
        let p = theme::of(ui);
        let edge = Stroke::new(1.0, theme::line(ui));
        let copy = self.selected_text();
        area.show_viewport(ui, |ui, view| {
            let full = vec2((widest * scale + 2.0 * GAP).max(ui.available_width()), height);
            ui.set_min_size(full);
            let origin = ui.max_rect().min;
            // a hair of tolerance: scroll positions get rounded
            let first = tops.partition_point(|t| *t <= view.top() + GAP + 1.0).saturating_sub(1);
            self.at = (first, ((view.top() + GAP - tops[first]) / (doc.sizes[first].y * scale)).clamp(0.0, 1.0));
            let left = |n: usize| (full.x - doc.sizes[n].x * scale) / 2.0;
            // the text under a point of the window
            let on_page = |at: Pos2| {
                let at = at - origin.to_vec2();
                let n = tops.partition_point(|t| *t <= at.y).saturating_sub(1);
                (n, pos2((at.x - left(n)) / scale, (at.y - tops[n]) / scale))
            };
            let resp = ui.interact(view.translate(origin.to_vec2()), egui::Id::unique(("pdf text", self.id)), egui::Sense::click_and_drag());
            if (resp.is_pointer_button_down_on() || resp.clicked()) && st.active != Some(self.id) {
                // the dock does not see a press on the text; the keyboard comes here with it
                ui.memory_mut(|m| m.stop_text_input());
                st.actions.push(Action::FocusTab(self.id));
            }
            if resp.clicked() {
                self.sel = None;
            }
            if let Some(at) = resp.hover_pos() {
                let (n, at) = on_page(at);
                let hit = self.text.get(n).and_then(|t| t.nearest(at)).filter(|(_, far)| *far < 4.0);
                if hit.is_some() || resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                }
                if resp.double_clicked()
                    && let Some((i, _)) = hit
                {
                    let w = self.text[n].word(i);
                    self.sel = Some(((n, w.start), (n, w.end)));
                }
            }
            if resp.dragged_by(egui::PointerButton::Primary)
                && let Some(to) = resp.interact_pointer_pos()
            {
                let caret = |at| {
                    let (n, at) = on_page(at);
                    (n, self.text.get(n).map_or(0, |t| t.caret(at)))
                };
                let from = match self.sel {
                    Some((a, _)) if !resp.drag_started() => a,
                    _ => caret(ui.input(|i| i.pointer.press_origin()).unwrap_or(to)),
                };
                self.sel = Some((from, caret(to)));
            }
            resp.context_menu(|ui| {
                if ui.add_enabled(copy.is_some(), egui::Button::new("Copy").shortcut_text(theme::keys("Ctrl+C"))).clicked()
                    && let Some(t) = &copy
                {
                    ui.ctx().copy_text(t.clone());
                }
            });
            if self.reveal
                && let Some((n, hit)) = self.find.as_ref().and_then(|f| f.hits.get(f.current))
                && let Some(m) = self.text[*n].marks(hit.clone()).first()
            {
                let r = Rect::from_min_max((m.min.to_vec2() * scale).to_pos2(), (m.max.to_vec2() * scale).to_pos2());
                ui.scroll_to_rect(r.translate(origin.to_vec2() + vec2(left(*n), tops[*n])), Some(egui::Align::Center));
            }
            self.reveal = false;
            let near = view.expand2(vec2(0.0, view.height()));
            let mut wanted: Vec<(bool, usize, u32)> = Vec::new();
            for (n, size) in doc.sizes.iter().enumerate() {
                let size = *size * scale;
                let place = Rect::from_min_size(pos2(left(n), tops[n]), size);
                if place.bottom() < near.top() || place.top() > near.bottom() {
                    self.shots.remove(&n);
                    continue;
                }
                let seen = place.bottom() >= view.top() && place.top() <= view.bottom();
                let width = (size.x * ppp).round().max(1.0) as u32;
                let shot = self.shots.get(&n);
                if shot.is_none_or(|s| s.width != width) {
                    wanted.push((!seen, n, width));
                }
                if !seen {
                    continue;
                }
                let r = place.translate(origin.to_vec2());
                ui.painter().rect(r, 0.0, Color32::WHITE, edge, egui::StrokeKind::Outside);
                match shot {
                    Some(Shot { tex: Some(t), .. }) => {
                        ui.painter().image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    Some(_) => {
                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "This page cannot be shown.", egui::FontId::proportional(13.0), Color32::DARK_GRAY);
                    }
                    None => {
                        let spot = Rect::from_center_size(r.intersect(ui.clip_rect()).center(), Vec2::splat(16.0));
                        ui.put(spot, egui::Spinner::new().size(16.0).color(Color32::DARK_GRAY));
                    }
                }
                let Some(text) = self.text.get(n) else { continue };
                let mark = |m: Rect| Rect::from_min_max(r.min + m.min.to_vec2() * scale, r.min + m.max.to_vec2() * scale);
                if let Some(f) = &self.find {
                    for (i, (_, hit)) in f.hits.iter().enumerate().filter(|(_, h)| h.0 == n) {
                        for m in text.marks(hit.clone()) {
                            ui.painter().rect_filled(mark(m), 2.0, p.warn.gamma_multiply(0.35));
                            if i == f.current {
                                ui.painter().rect_stroke(mark(m), 2.0, Stroke::new(1.5, p.accent), egui::StrokeKind::Outside);
                            }
                        }
                    }
                }
                if let Some(sel) = self.sel {
                    for m in text.marks(selected(sel, n, text.chars.len())) {
                        // stronger than in a grid: the page is white in every theme
                        ui.painter().rect_filled(mark(m), 0.0, p.accent.gamma_multiply(0.35));
                    }
                }
            }
            // one at a time, those in view first
            if self.drawing.is_none()
                && let Some(&(_, n, width)) = wanted.iter().min()
            {
                let pdf = doc.pdf.clone();
                self.drawing = Some((n, width, Task::spawn(ui.ctx(), move || draw(&pdf, n, width, max_side))));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAW: &str = "0 0 50 50 re f BT /F 10 Tf 60 80 Td (Hello) Tj 40 0 Td (World) Tj -40 -20 Td (again) Tj ET";

    /// Pages of 200 × 100 points, each with a black square in the lower left corner and two lines of text.
    fn sample(pages: usize) -> Vec<u8> {
        let kids: String = (0..pages).map(|i| format!("{} 0 R ", i + 4)).collect();
        let mut objs = vec![
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            format!("<</Type/Pages/Kids[{kids}]/Count {pages}>>"),
            format!("<</Length {}>>stream\n{DRAW}\nendstream", DRAW.len()),
        ];
        objs.extend((0..pages).map(|_| "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 3 0 R/Resources<</Font<</F<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>>>>>>>".to_string()));
        let mut out = "%PDF-1.4\n".to_string();
        let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        for (i, o) in objs.iter().enumerate() {
            xref.push_str(&format!("{:010} 00000 n \n", out.len()));
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let start = out.len();
        out.push_str(&format!("{xref}trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n", objs.len() + 1));
        out.into_bytes()
    }

    #[test]
    fn draws_a_page() {
        let pdf = Pdf::new(sample(2)).unwrap();
        assert_eq!(pdf.pages().len(), 2);
        let img = draw(&pdf, 1, 400, 4096).unwrap();
        assert_eq!(img.resolution(), [400, 200]);
        assert_eq!(img[(20, 180)], Color32::BLACK);
        assert_eq!(img[(300, 20)], Color32::WHITE);
        assert_eq!(draw(&pdf, 0, 9000, 1000).unwrap().resolution(), [1000, 500], "never past the largest texture");
        assert!(draw(&pdf, 2, 400, 4096).is_err());
    }

    #[test]
    fn pages_stand_under_each_other() {
        let (t, h) = tops(&[vec2(10.0, 100.0), vec2(10.0, 50.0)], 2.0);
        assert_eq!(t, [GAP, 2.0 * GAP + 200.0]);
        assert_eq!(h, 3.0 * GAP + 300.0);
    }

    #[test]
    fn finds_and_selects_text() {
        let pages = read_text(&Arc::new(Pdf::new(sample(1)).unwrap()));
        // the only owner: taken for a closed tab
        assert!(pages.is_empty());
        let pdf = Arc::new(Pdf::new(sample(2)).unwrap());
        let _tab = pdf.clone();
        let pages = read_text(&pdf);
        assert_eq!(pages.len(), 2);
        let t = &pages[0];
        assert_eq!(t.chars.iter().collect::<String>(), "Hello World\nagain");
        assert_eq!(t.find("WORLD again"), [6..17], "either case, over a line end");
        assert!(t.find("").is_empty() && t.find("moon").is_empty());
        let marks = t.marks(6..17);
        assert_eq!(marks.len(), 2, "one box per line");
        assert!((marks[0].left() - 100.0).abs() < 0.1 && marks[0].y_range().contains(18.0), "{marks:?}");
        assert_eq!(t.caret(pos2(0.0, 17.0)), 0);
        assert_eq!(t.caret(pos2(199.0, 17.0)), 11);
        assert_eq!(t.word(8), 6..11);
    }

    #[test]
    fn selection_over_pages() {
        let sel = ((2, 1), (0, 4));
        assert_eq!([0, 1, 2, 3].map(|n| selected(sel, n, 9)), [4..9, 0..9, 0..1, 0..0]);
    }
}
