//! SQL editor: syntax colouring, line numbers, auto-indent, block indent,
//! comment toggling, case cycling, find/replace and a completion popup.

use crate::sql::{self, Dialect, Tok};
use crate::theme;
use egui::cache::{ComputerMut, FrameCache};
use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{Color32, Id, Key, Modifiers, RichText};
use egui_phosphor::bold as icon;
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CompKind {
    Keyword,
    Object,
    Column,
    Function,
    Loading,
}

#[derive(Clone, Debug)]
pub struct CompItem {
    pub text: String,
    pub kind: CompKind,
}

/// AI ghost text: `text` would go in at byte `at` while the buffer is `len` bytes long.
#[derive(Clone)]
pub struct Ghost {
    pub at: usize,
    pub len: usize,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MarkState {
    Done,
    /// Changed rows that are not committed.
    Open,
    RolledBack,
    Failed,
}

/// What became of a statement, shown beside it in the Graphite design.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    /// First and last line of the statement, from 0.
    pub lines: (usize, usize),
    pub text: String,
    pub state: MarkState,
    /// Where it failed: the line, and the bytes of the name the error points at.
    pub error: Option<(usize, std::ops::Range<usize>)>,
}

pub struct Completion {
    pub items: Vec<CompItem>,
    pub sel: usize,
}

/// What the editor wants completed: the word being typed and what precedes a dot.
#[derive(Clone, Debug, PartialEq)]
pub struct CompRequest {
    pub qualifier: Option<String>,
    pub prefix: String,
}

#[derive(Default)]
pub struct Find {
    pub query: String,
    pub replace: String,
    pub case: bool,
    pub with_replace: bool,
    focus: bool,
    status: String,
}

pub struct Editor {
    pub id: Id,
    pub text: String,
    /// Selection as char indices (start, end); equal when nothing is selected.
    pub sel: (usize, usize),
    /// Lines (from 0) where a statement failed, with the error's first line;
    /// cleared by the next edit.
    pub error_lines: Vec<(usize, String)>,
    /// Graphite: results beside their statements, and the lines Ctrl+Enter would run.
    pub marks: Vec<Mark>,
    pub stmt_lines: Option<(usize, usize)>,
    /// First and last line of the statement that is running.
    pub running: Option<(usize, usize)>,
    pub find: Option<Find>,
    pub completion: Option<Completion>,
    pub ghost: Option<Ghost>,
    set_sel: Option<(usize, usize)>,
    scroll_to: Option<usize>,
    /// Focus on the next frame: a widget clicked this frame takes focus after us.
    want_focus: bool,
    /// The text changed from outside the text field (Format, a snippet, replace all).
    pub touched: bool,
}

#[derive(Default)]
pub struct EditorOut {
    pub changed: bool,
    pub complete: Option<CompRequest>,
}

pub fn byte_of(s: &str, ch: usize) -> usize {
    s.char_indices().nth(ch).map_or(s.len(), |(b, _)| b)
}

/// Also for a `byte` inside a character: positions found before an edit may be off.
pub fn char_of(s: &str, byte: usize) -> usize {
    s.char_indices().take_while(|(b, _)| *b < byte).count()
}

fn keywords() -> &'static (HashSet<&'static str>, HashSet<&'static str>) {
    static SETS: OnceLock<(HashSet<&'static str>, HashSet<&'static str>)> = OnceLock::new();
    SETS.get_or_init(|| (sql::KEYWORDS.iter().copied().collect(), sql::FUNCTIONS.iter().copied().collect()))
}

#[derive(Default)]
struct Highlighter;

impl ComputerMut<(&str, Dialect, bool, u32, Color32), LayoutJob> for Highlighter {
    fn compute(&mut self, (text, d, dark, size, fg): (&str, Dialect, bool, u32, Color32)) -> LayoutJob {
        let p = theme::pal(dark);
        let font = theme::mono(f32::from_bits(size));
        let (kw, func) = keywords();
        let mut job = LayoutJob::default();
        for t in sql::tokenize(text, d) {
            let s = &text[t.start..t.end];
            let mut fmt = TextFormat { font_id: font.clone(), color: fg, line_height: Some(line_height(font.size)), ..Default::default() };
            match t.kind {
                Tok::Comment => {
                    fmt.color = p.comment;
                    fmt.italics = true;
                }
                Tok::Str => fmt.color = p.string,
                Tok::Number => fmt.color = p.number,
                Tok::Bind => fmt.color = p.bind,
                Tok::Word => {
                    let up = s.to_uppercase();
                    if kw.contains(up.as_str()) {
                        fmt.color = p.keyword;
                    } else if func.contains(up.as_str()) {
                        fmt.color = p.function;
                    }
                }
                _ => {}
            }
            job.append(s, 0.0, fmt);
        }
        job
    }
}

fn highlighted(ctx: &egui::Context, text: &str, d: Dialect, dark: bool, size: f32, fg: Color32) -> LayoutJob {
    type Cache = FrameCache<LayoutJob, Highlighter>;
    ctx.memory_mut(|m| m.caches.cache::<Cache>().get((text, d, dark, size.to_bits(), fg)).clone())
}

fn line_height(font_size: f32) -> f32 {
    font_size * if theme::graphite() { 1.6 } else { 1.45 }
}

fn mark_look(state: MarkState, p: &theme::Pal) -> (&'static str, Color32) {
    match state {
        MarkState::Done => (icon::CHECK, p.ok),
        MarkState::Open => (icon::CHECK, p.warn),
        MarkState::RolledBack => (icon::ARROW_COUNTER_CLOCKWISE, p.muted),
        MarkState::Failed => (icon::X, p.err),
    }
}

fn line_start(s: &str, byte: usize) -> usize {
    s[..byte].rfind('\n').map_or(0, |p| p + 1)
}

fn line_end(s: &str, byte: usize) -> usize {
    s[byte..].find('\n').map_or(s.len(), |p| byte + p)
}

impl Editor {
    pub fn new(id: Id, text: String) -> Editor {
        Editor { id, text, sel: (0, 0), error_lines: Vec::new(), marks: Vec::new(), stmt_lines: None, running: None, find: None, completion: None, ghost: None, set_sel: None, scroll_to: None, want_focus: false, touched: false }
    }

    pub fn cursor_byte(&self) -> usize {
        byte_of(&self.text, self.sel.1)
    }

    /// Selected byte range, if anything is selected.
    pub fn selection_bytes(&self) -> Option<(usize, usize)> {
        let (a, b) = (self.sel.0.min(self.sel.1), self.sel.0.max(self.sel.1));
        (a != b).then(|| (byte_of(&self.text, a), byte_of(&self.text, b)))
    }

    pub fn select_bytes(&mut self, a: usize, b: usize) {
        let (a, b) = (char_of(&self.text, a), char_of(&self.text, b));
        self.set_sel = Some((a, b));
        self.sel = (a, b);
        self.scroll_to = Some(b);
    }

    pub fn focus(&mut self) {
        self.want_focus = true;
    }

    /// Replace a byte range and put the cursor (as byte offset) somewhere.
    pub fn replace_bytes(&mut self, a: usize, b: usize, with: &str, sel_a: usize, sel_b: usize) {
        self.text.replace_range(a..b, with);
        self.touched = true;
        self.select_bytes(sel_a, sel_b);
    }

    pub fn insert_at_cursor(&mut self, s: &str) {
        let (a, b) = self.selection_bytes().unwrap_or((self.cursor_byte(), self.cursor_byte()));
        self.replace_bytes(a, b, s, a + s.len(), a + s.len());
    }

    /// Line range (bytes) covered by the selection or cursor.
    fn selected_lines(&self) -> (usize, usize) {
        let (a, b) = self.selection_bytes().unwrap_or((self.cursor_byte(), self.cursor_byte()));
        // a selection ending at a line start does not include that line
        let b = if b > a && self.text[..b].ends_with('\n') { b - 1 } else { b };
        (line_start(&self.text, a), line_end(&self.text, b))
    }

    fn map_lines(&mut self, f: impl Fn(&str) -> String) {
        let (a, b) = self.selected_lines();
        let had_sel = self.selection_bytes().is_some();
        let new: String = self.text[a..b].split('\n').map(&f).collect::<Vec<_>>().join("\n");
        let end = a + new.len();
        self.text.replace_range(a..b, &new);
        if had_sel {
            self.select_bytes(a, end);
        } else {
            let c = end.min(line_end(&self.text, a));
            self.select_bytes(c, c);
        }
    }

    pub fn toggle_comment(&mut self) {
        let (a, b) = self.selected_lines();
        let lines: Vec<&str> = self.text[a..b].split('\n').collect();
        let all = lines.iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with("--"));
        let indent = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start_matches([' ', '\t']).len()).min().unwrap_or(0);
        self.map_lines(|l| {
            if l.trim().is_empty() {
                l.to_string()
            } else if all {
                let pos = l.find("--").unwrap();
                let rest = &l[pos + 2..];
                format!("{}{}", &l[..pos], rest.strip_prefix(' ').unwrap_or(rest))
            } else {
                format!("{}-- {}", &l[..indent], &l[indent..])
            }
        });
    }

    fn indent(&mut self, out: bool) {
        self.map_lines(|l| {
            if out && l.starts_with('\t') {
                l[1..].to_string()
            } else if out {
                let n = l.len() - l.trim_start_matches(' ').len();
                l[n.min(4)..].to_string()
            } else if l.is_empty() {
                l.to_string()
            } else {
                format!("    {l}")
            }
        });
    }

    fn cycle_case(&mut self) {
        let Some((a, b)) = self.selection_bytes() else { return };
        let s = &self.text[a..b];
        let new = if s == s.to_uppercase() && s != s.to_lowercase() {
            s.to_lowercase()
        } else if s == s.to_lowercase() {
            let mut out = String::with_capacity(s.len());
            let mut start = true;
            for c in s.chars() {
                out.extend(if start { c.to_uppercase().collect::<Vec<_>>() } else { vec![c] });
                start = !c.is_alphanumeric();
            }
            out
        } else {
            s.to_uppercase()
        };
        let end = a + new.len();
        self.replace_bytes(a, b, &new, a, end);
    }

    fn newline_indent(&mut self) {
        let at = self.selection_bytes().map_or(self.cursor_byte(), |(a, _)| a);
        let ls = line_start(&self.text, at);
        let indent: String = self.text[ls..at].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        self.insert_at_cursor(&format!("\n{indent}"));
    }

    /// Word before the cursor and the identifier before a preceding dot.
    pub fn completion_context(&self) -> (CompRequest, usize) {
        let cur = self.cursor_byte();
        let before = &self.text[..cur];
        let is_id = |c: char| c.is_alphanumeric() || c == '_' || c == '$' || c == '#' || c == '"';
        let start = before.rfind(|c: char| !is_id(c)).map_or(0, |p| p + before[p..].chars().next().unwrap().len_utf8());
        let prefix = before[start..].trim_matches('"').to_string();
        let qualifier = before[..start].strip_suffix('.').map(|q| {
            let qs = q.rfind(|c: char| !is_id(c)).map_or(0, |p| p + q[p..].chars().next().unwrap().len_utf8());
            q[qs..].trim_matches('"').to_string()
        });
        (CompRequest { qualifier: qualifier.filter(|q| !q.is_empty()), prefix }, start)
    }

    fn accept_completion(&mut self) {
        let Some(c) = self.completion.take() else { return };
        let Some(item) = c.items.get(c.sel).filter(|i| i.kind != CompKind::Loading) else { return };
        let (req, start) = self.completion_context();
        let lower = !req.prefix.is_empty() && req.prefix == req.prefix.to_lowercase();
        // names come as they have to be written
        let word = matches!(item.kind, CompKind::Keyword | CompKind::Function);
        let text = if lower && word { item.text.to_lowercase() } else { item.text.clone() };
        let cur = self.cursor_byte();
        self.replace_bytes(start, cur, &text, start + text.len(), start + text.len());
    }

    fn find_next(&mut self, forward: bool) {
        let (sa, sb) = self.selection_bytes().unwrap_or((self.cursor_byte(), self.cursor_byte()));
        let Some(f) = self.find.as_mut() else { return };
        if f.query.is_empty() {
            f.status.clear();
            return;
        }
        let (hay, needle) = if f.case || self.text.to_lowercase().len() != self.text.len() {
            (self.text.clone(), f.query.clone())
        } else {
            (self.text.to_lowercase(), f.query.to_lowercase())
        };
        let matches: Vec<usize> = hay.match_indices(&needle).map(|(i, _)| i).collect();
        if matches.is_empty() {
            f.status = "No matches".into();
            return;
        }
        let idx = if forward {
            matches.iter().position(|&m| m >= sb).or_else(|| matches.iter().position(|&m| m > sa)).unwrap_or(0)
        } else {
            matches.iter().rposition(|&m| m < sa).unwrap_or(matches.len() - 1)
        };
        f.status = format!("{} of {}", idx + 1, matches.len());
        let (m, len) = (matches[idx], needle.len());
        self.select_bytes(m, m + len);
    }

    fn replace_one(&mut self) {
        let Some(f) = self.find.as_ref() else { return };
        let (q, r, case) = (f.query.clone(), f.replace.clone(), f.case);
        if let Some((a, b)) = self.selection_bytes() {
            let s = &self.text[a..b];
            if s == q || (!case && s.to_lowercase() == q.to_lowercase()) {
                self.replace_bytes(a, b, &r, a + r.len(), a + r.len());
            }
        }
        self.find_next(true);
    }

    fn replace_all(&mut self) {
        let Some(f) = self.find.as_mut() else { return };
        if f.query.is_empty() {
            return;
        }
        let n = if f.case {
            let n = self.text.matches(&f.query).count();
            self.text = self.text.replace(&f.query, &f.replace);
            n
        } else {
            let lower = self.text.to_lowercase();
            let q = f.query.to_lowercase();
            if lower.len() != self.text.len() {
                0
            } else {
                let mut out = String::with_capacity(self.text.len());
                let mut last = 0;
                let mut n = 0;
                for (i, _) in lower.match_indices(&q) {
                    out.push_str(&self.text[last..i]);
                    out.push_str(&f.replace);
                    last = i + q.len();
                    n += 1;
                }
                out.push_str(&self.text[last..]);
                self.text = out;
                n
            }
        };
        f.status = format!("Replaced {n}");
        self.touched |= n > 0;
        let c = self.text.len().min(self.cursor_byte());
        self.select_bytes(c, c);
    }

    fn find_bar(&mut self, ui: &mut egui::Ui) {
        let mut close = false;
        let (mut next, mut prev, mut rep, mut rep_all, mut again) = (false, false, false, false, false);
        let Some(f) = self.find.as_mut() else { return };
        // in line with the toolbar above it
        let pad = egui::Margin { left: theme::CONTENT_PAD, right: theme::CONTENT_PAD, top: 0, bottom: 4 };
        egui::Frame::new().inner_margin(pad).show(ui, |ui| ui.horizontal_wrapped(|ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            let r = ui.add(crate::theme::line_edit(&mut f.query).hint_text(format!("{}  Find", icon::MAGNIFYING_GLASS)).desired_width(200.0));
            if std::mem::take(&mut f.focus) {
                r.request_focus();
            }
            if theme::submitted(ui, &r) {
                next = !ui.input(|i| i.modifiers.shift);
                prev = !next;
                r.request_focus();
            }
            again |= r.changed();
            if ui.add(egui::Button::new("Aa").selected(f.case)).on_hover_text("Match case").clicked() {
                f.case = !f.case;
                again = true;
            }
            if ui.button(icon::ARROW_UP).on_hover_text("Previous (Shift+Enter)").clicked() {
                prev = true;
            }
            if ui.button(icon::ARROW_DOWN).on_hover_text("Next (Enter, F3)").clicked() {
                next = true;
            }
            if f.with_replace {
                ui.add(crate::theme::line_edit(&mut f.replace).hint_text("Replace with").desired_width(180.0));
                rep = ui.button("Replace").clicked();
                rep_all = ui.button("Replace all").clicked();
            } else if ui.button("Replace…").clicked() {
                f.with_replace = true;
            }
            ui.label(RichText::new(&f.status).weak());
            if ui.button(icon::X).on_hover_text("Close (Esc)").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) && (r.has_focus() || r.lost_focus())
            {
                close = true;
            }
        }));
        if again {
            // a longer query may still match where the last one did
            let a = self.selection_bytes().map_or(self.cursor_byte(), |(a, _)| a);
            self.select_bytes(a, a);
        }
        if next || again {
            self.find_next(true);
        } else if prev {
            self.find_next(false);
        }
        if rep {
            self.replace_one();
        }
        if rep_all {
            self.replace_all();
        }
        if close {
            self.find = None;
            self.focus();
        }
    }

    pub fn open_find(&mut self, replace: bool) {
        let picked = self.selection_bytes().map(|(a, b)| self.text[a..b].to_string()).filter(|s| !s.contains('\n'));
        let f = self.find.get_or_insert_with(Find::default);
        f.focus = true;
        f.with_replace |= replace;
        if let Some(q) = picked {
            f.query = q;
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, d: Dialect, font_size: f32) -> EditorOut {
        let mut out = EditorOut::default();
        if self.find.is_some() {
            self.find_bar(ui);
        }
        let ctx = ui.ctx().clone();
        if self.want_focus {
            // egui keeps the focus from the editor for one more frame after a dialog closed
            if ctx.memory(|m| m.top_modal_layer().is_none()) {
                self.want_focus = false;
                ctx.memory_mut(|m| m.request_focus(self.id));
            }
            ctx.request_repaint();
        }
        let focused = ctx.memory(|m| m.has_focus(self.id));
        let mut edited = false;
        let mut want_complete = false;
        if focused {
            let consume = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
            if self.completion.is_some() {
                let n = self.completion.as_ref().unwrap().items.len().max(1);
                if consume(Modifiers::NONE, Key::ArrowDown) {
                    self.completion.as_mut().unwrap().sel = (self.completion.as_ref().unwrap().sel + 1) % n;
                }
                if consume(Modifiers::NONE, Key::ArrowUp) {
                    let c = self.completion.as_mut().unwrap();
                    c.sel = (c.sel + n - 1) % n;
                }
                if consume(Modifiers::NONE, Key::Escape) {
                    self.completion = None;
                } else if consume(Modifiers::NONE, Key::Enter) || consume(Modifiers::NONE, Key::Tab) {
                    self.accept_completion();
                    edited = true;
                }
            }
            if consume(Modifiers::COMMAND, Key::Space) {
                want_complete = true;
            }
            if consume(Modifiers::COMMAND, Key::Slash) {
                self.toggle_comment();
                edited = true;
            }
            if consume(Modifiers::COMMAND, Key::Quote) {
                self.cycle_case();
                edited = true;
            }
            // ghost text: Tab takes it, Esc drops it
            if self.ghost.is_some() && self.selection_bytes().is_none() && consume(Modifiers::NONE, Key::Tab) {
                let g = self.ghost.take().unwrap();
                self.insert_at_cursor(&g.text);
                edited = true;
            } else if self.ghost.is_some() && consume(Modifiers::NONE, Key::Escape) {
                self.ghost = None;
            }
            if consume(Modifiers::SHIFT, Key::Tab) {
                self.indent(true);
                edited = true;
            } else if consume(Modifiers::NONE, Key::Tab) {
                if self.selection_bytes().is_some_and(|(a, b)| self.text[a..b].contains('\n')) {
                    self.indent(false);
                } else {
                    self.insert_at_cursor("    ");
                }
                edited = true;
            }
            if consume(Modifiers::NONE, Key::Enter) {
                self.newline_indent();
                edited = true;
            }
            if consume(Modifiers::COMMAND, Key::F) {
                self.open_find(false);
            }
            if consume(Modifiers::COMMAND, Key::H) {
                self.open_find(true);
            }
        }
        if focused || self.find.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::F3)) {
                self.find_next(false);
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F3)) {
                self.find_next(true);
            }
        }
        if let Some((a, b)) = self.set_sel.take() {
            let mut st = egui::TextEdit::load_state(&ctx, self.id).unwrap_or_default();
            st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
            st.store(&ctx, self.id);
        }

        let dark = ui.visuals().dark_mode;
        let fg = ui.visuals().widgets.noninteractive.fg_stroke.color;
        let font = theme::mono(font_size);
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let lines = self.text.matches('\n').count() + 1;
        let graphite = theme::graphite();
        let tone = theme::tone(dark);
        // Graphite has a column for what became of each statement
        let gutter = ((lines as f32).log10().floor() + 1.0).max(2.0) * char_w + if graphite { 54.0 } else { 24.0 };
        let p = theme::pal(dark);
        if !graphite {
            let bg = ui.visuals().extreme_bg_color;
            ui.painter().rect_filled(ui.available_rect_before_wrap(), 0.0, bg);
        }
        let rows = ((ui.available_height() / row_h) as usize).max(3);
        let cursor_line = self.text[..self.cursor_byte().min(self.text.len())].matches('\n').count();
        let id = self.id;
        let scroll_to = self.scroll_to.take();
        let error_lines = if graphite { Vec::new() } else { self.error_lines.clone() };
        let marks = if graphite { self.marks.clone() } else { Vec::new() };
        let stmt_lines = self.stmt_lines.filter(|_| graphite);
        let ghosted = self.ghost.is_some();
        let scroll = egui::ScrollArea::both().id_salt(id.with("scroll")).auto_shrink([false, false]).min_scrolled_height(0.0).show(ui, |ui| {
            let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _w: f32| {
                let job = highlighted(ui.ctx(), buf.as_str(), d, dark, font_size, fg);
                ui.fonts_mut(|f| f.layout_job(job))
            };
            // painted behind the text once the rows are known
            let tint_idx = ui.painter().add(egui::Shape::Noop);
            let mut tints = Vec::new();
            let te = egui::TextEdit::multiline(&mut self.text)
                .id(id)
                .font(font.clone())
                .code_editor()
                .lock_focus(true)
                .desired_width(f32::INFINITY)
                .desired_rows(rows)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin { left: gutter as i8, right: 8, top: 6, bottom: 6 }))
                .layouter(&mut layouter)
                .show(ui);
            // gutter with line numbers
            let gpos = te.galley_pos;
            let clip = ui.clip_rect();
            let painter = ui.painter();
            // sticky: stays at the left edge while the text scrolls under it
            let gutter_rect = egui::Rect::from_min_max(egui::pos2(clip.left(), clip.top()), egui::pos2(clip.left() + gutter - 8.0, clip.bottom()));
            painter.rect_filled(gutter_rect, 0.0, if graphite { ui.visuals().window_fill } else { ui.visuals().faint_bg_color });
            // notes end before the ticks at the right edge
            let code = painter.with_clip_rect(clip.with_min_x(gutter_rect.right()).with_max_x(clip.right() - 14.0));
            let mut stmt_bar: Option<(f32, f32)> = None;
            let mut line = 0;
            let mut new_line = true;
            for row in &te.galley.rows {
                let y = gpos.y + row.rect().min.y;
                let this = if new_line { line } else { line - 1 };
                // the row's full height (line spacing included), not the font's
                let bottom = gpos.y + row.rect().max.y;
                let visible = bottom >= clip.top() && y <= clip.bottom();
                let error = error_lines.iter().find(|(l, _)| *l == this);
                let failed = visible && (error.is_some() || marks.iter().any(|m| m.error.as_ref().is_some_and(|e| e.0 == this)));
                let running = self.running.is_some_and(|(a, b)| (a..=b).contains(&this));
                let tint = if failed {
                    // red, not the orange accent: that is the selection colour
                    Some(p.err.gamma_multiply(0.16))
                } else if running {
                    Some(p.running)
                } else {
                    (graphite && this == cursor_line).then_some(tone.band)
                };
                if let Some(tint) = tint.filter(|_| visible) {
                    let split = gutter_rect.right();
                    tints.push(egui::Shape::rect_filled(egui::Rect::from_min_max(egui::pos2(split, y), egui::pos2(clip.right(), bottom)), 0.0, tint));
                    // the gutter part goes over the gutter's own fill, under the icon
                    painter.rect_filled(egui::Rect::from_min_max(egui::pos2(clip.left(), y), egui::pos2(split, bottom)), 0.0, tint);
                }
                // the message after the line's last row, like VS Code's Error Lens
                if let Some((_, msg)) = error.filter(|_| visible)
                    && (row.ends_with_newline || std::ptr::eq(row, te.galley.rows.last().unwrap()))
                {
                    let at = egui::pos2(gpos.x + row.rect().max.x + 3.0 * char_w, gpos.y + row.rect().center().y);
                    painter.text(at, egui::Align2::LEFT_CENTER, msg, font.clone(), p.err);
                }
                if graphite {
                    if stmt_lines.is_some_and(|(a, b)| (a..=b).contains(&this)) {
                        stmt_bar = Some((stmt_bar.map_or(y, |b| b.0), bottom));
                    }
                    if visible {
                        let cy = gpos.y + row.rect().center().y;
                        if new_line {
                            let color = if failed { p.err } else if this == cursor_line { tone.strong } else if running { p.muted } else { tone.faint.gamma_multiply(0.8) };
                            painter.text(egui::pos2(gutter_rect.right() - 12.0, cy), egui::Align2::RIGHT_CENTER, (this + 1).to_string(), font.clone(), color);
                            if let Some(m) = marks.iter().find(|m| m.lines.0 == this) {
                                let (glyph, color) = mark_look(m.state, &p);
                                painter.text(egui::pos2(clip.left() + 18.0, cy), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), color);
                            }
                        }
                        // the note after the statement, or after the line with the error
                        let last = row.ends_with_newline || std::ptr::eq(row, te.galley.rows.last().unwrap());
                        let note = marks.iter().find(|m| m.error.as_ref().map_or(m.lines.1, |e| e.0) == this);
                        if let Some(m) = note.filter(|_| last && !(ghosted && this == cursor_line)) {
                            let at = egui::pos2(gpos.x + row.rect().max.x + 2.5 * char_w, cy);
                            code.text(at, egui::Align2::LEFT_CENTER, &m.text, egui::FontId::proportional(font_size * 0.9), mark_look(m.state, &p).1);
                        }
                    }
                } else if new_line && visible {
                    let (text, color) = if error_lines.iter().any(|(l, _)| *l == line) {
                        (icon::WARNING_CIRCLE.to_string(), p.err)
                    } else if line == cursor_line {
                        ((line + 1).to_string(), fg)
                    } else {
                        ((line + 1).to_string(), p.muted)
                    };
                    let cy = gpos.y + row.rect().center().y;
                    painter.text(egui::pos2(clip.left() + gutter - 14.0, cy), egui::Align2::RIGHT_CENTER, text, font.clone(), color);
                }
                if new_line {
                    line += 1;
                }
                new_line = row.ends_with_newline;
                if y > clip.bottom() {
                    break;
                }
            }
            if let Some((a, b)) = stmt_bar {
                let x = gutter_rect.right() - 5.0;
                ui.painter().rect_filled(egui::Rect::from_min_max(egui::pos2(x, a + 2.0), egui::pos2(x + 3.0, b - 2.0)), 1.5, p.accent);
            }
            // a wave under the name an error points at
            for (_, bytes) in marks.iter().filter_map(|m| m.error.as_ref()).filter(|e| !e.1.is_empty()) {
                let at = |b: usize| te.galley.pos_from_cursor(CCursor::new(char_of(&self.text, b))).translate(gpos.to_vec2());
                let (a, b) = (at(bytes.start), at(bytes.end));
                let y = a.center().y + font_size * 0.62;
                let n = ((b.left() - a.left()) / 2.0).max(2.0) as usize;
                let wave = (0..=n).map(|i| egui::pos2(a.left() + i as f32 * 2.0, y + (i % 2) as f32 * 2.0)).collect();
                code.add(egui::Shape::line(wave, egui::Stroke::new(1.2, p.err)));
            }
            // while the find field has the focus, egui does not paint the selection, which is the match
            if self.find.is_some() && !te.response.has_focus() && self.sel.0 != self.sel.1 {
                let at = |c: usize| te.galley.pos_from_cursor(CCursor::new(c)).translate(gpos.to_vec2());
                let (a, b) = (at(self.sel.0.min(self.sel.1)), at(self.sel.0.max(self.sel.1)));
                if a.top() == b.top() {
                    let shown = clip.with_min_x(gutter_rect.right());
                    tints.push(egui::Shape::rect_filled(egui::Rect::from_min_max(a.left_top(), b.right_bottom()).intersect(shown), 2.0, ui.visuals().selection.bg_fill));
                }
            }
            ui.painter().set(tint_idx, egui::Shape::Vec(tints));
            if let Some(c) = scroll_to {
                let r = te.galley.pos_from_cursor(CCursor::new(c)).translate(gpos.to_vec2());
                ui.scroll_to_rect(r.expand(row_h * 2.0), None);
            }
            te
        });
        let view = scroll.inner_rect;
        let te = scroll.inner;
        let mut inserted = false;
        te.response.context_menu(|ui| {
            ui.label(egui::RichText::new("Insert snippet").color(theme::pal(dark).muted));
            crate::snippets::menu(ui, d, |sql| {
                // at the cursor, never over a selection: a right-click can select a word
                let c = self.cursor_byte();
                self.replace_bytes(c, c, sql, c + sql.len(), c + sql.len());
                self.want_focus = true;
                inserted = true;
            });
        });
        if let Some(r) = te.cursor_range {
            self.sel = (r.secondary.index.0, r.primary.index.0);
        }
        if !te.response.has_focus() {
            self.completion = None;
        }
        let changed = te.response.changed();
        out.changed = changed || edited || inserted || std::mem::take(&mut self.touched);
        // ghost text shrinks while the typing matches it and goes on anything else
        let c = self.cursor_byte();
        if let Some(g) = self.ghost.as_mut() {
            let typed = (c >= g.at).then(|| self.text.get(g.at..c)).flatten().filter(|t| self.text.len() == g.len + t.len());
            match typed {
                Some(t) if g.text.starts_with(t) && !(t.is_empty() && out.changed) => {
                    g.text.drain(..t.len());
                    g.at = c;
                    g.len = self.text.len();
                }
                _ => g.text.clear(),
            }
        }
        if self.completion.is_some() || self.ghost.as_ref().is_some_and(|g| g.text.is_empty()) {
            self.ghost = None;
        }
        if let Some(g) = self.ghost.as_ref().filter(|_| focused) {
            let ci = self.text[..g.at].chars().count();
            let r = te.galley.pos_from_cursor(CCursor::new(ci)).translate(te.galley_pos.to_vec2());
            let painter = ui.painter_at(view);
            // laid out like the code before it, so both stand on one line
            let color = if graphite { tone.faint } else { p.muted };
            let format = TextFormat { font_id: font.clone(), color, line_height: Some(line_height(font.size)), ..Default::default() };
            let galley = painter.layout_job(LayoutJob::single_section(g.text.clone(), format));
            let drawn = egui::Rect::from_min_size(r.left_top(), galley.size());
            painter.galley(drawn.min, galley, color);
            if graphite && !g.text.contains('\n') {
                theme::keycap_at(&painter, drawn.right_center() + egui::vec2(10.0, 0.0), "Tab", dark);
            }
        }
        // ticks at the right edge for every mark, also those scrolled out of view
        let height = te.galley.size().y.max(1.0);
        for m in &marks {
            let Some(row) = te.galley.rows.get(m.error.as_ref().map_or(m.lines.0, |e| e.0)) else { continue };
            let y = if height <= view.height() { te.galley_pos.y + row.rect().center().y } else { view.top() + row.rect().center().y / height * view.height() };
            let tick = egui::Rect::from_min_max(egui::pos2(view.right() - 10.0, y - 1.5), egui::pos2(view.right() - 3.0, y + 1.5));
            ui.painter_at(view).rect_filled(tick, 1.0, mark_look(m.state, &p).1);
        }
        if out.changed {
            self.error_lines.clear();
        }
        // completion: on request, after typing a dot, and while the popup is open
        let typed_dot = changed && self.text[..self.cursor_byte()].ends_with('.');
        if want_complete || typed_dot || (self.completion.is_some() && out.changed) {
            let (req, _) = self.completion_context();
            if !want_complete && !typed_dot && req.prefix.is_empty() && req.qualifier.is_none() {
                self.completion = None;
            } else {
                out.complete = Some(req);
            }
        }
        if self.completion.as_ref().is_some_and(|c| c.items.is_empty()) {
            self.completion = None;
        }
        if let Some(c) = self.completion.as_mut() {
            let rect = te.galley.pos_from_cursor(CCursor::new(self.sel.1)).translate(te.galley_pos.to_vec2());
            let mut accept = None;
            egui::Area::new(id.with("completion"))
                .order(egui::Order::Foreground)
                .fixed_pos(rect.left_bottom() + egui::vec2(0.0, 2.0))
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_min_width(220.0);
                        egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                            for (i, item) in c.items.iter().enumerate() {
                                let glyph = match item.kind {
                                    CompKind::Keyword => icon::TEXT_AA,
                                    CompKind::Object => icon::TABLE,
                                    CompKind::Column => icon::COLUMNS,
                                    CompKind::Function => icon::FUNCTION,
                                    CompKind::Loading => icon::HOURGLASS,
                                };
                                let r = ui.selectable_label(i == c.sel, RichText::new(format!("{glyph}  {}", item.text)).font(font.clone()));
                                if i == c.sel {
                                    r.scroll_to_me(None);
                                }
                                if r.clicked() {
                                    accept = Some(i);
                                }
                            }
                        }));
                    });
                });
            if let Some(i) = accept {
                c.sel = i;
                self.accept_completion();
                self.touched = false;
                out.changed = true;
                self.focus();
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed(text: &str, a: usize, b: usize) -> Editor {
        let mut e = Editor::new(Id::unique("t"), text.into());
        e.sel = (a, b);
        e
    }

    #[test]
    fn comment_toggle_roundtrip() {
        let mut e = ed("select 1\n  from dual", 0, 12);
        e.toggle_comment();
        assert_eq!(e.text, "-- select 1\n--   from dual");
        e.sel = (0, 5);
        e.toggle_comment();
        assert_eq!(e.text, "select 1\n--   from dual");
    }

    #[test]
    fn char_of_inside_a_character() {
        assert_eq!([0, 1, 2, 3, 4, 9].map(|b| char_of("aöü", b)), [0, 1, 2, 2, 3, 3]);
    }

    #[test]
    fn completion_context_reads_qualifier() {
        let e = ed("select e.na from emp e", 11, 11);
        let (req, start) = e.completion_context();
        assert_eq!(req, CompRequest { qualifier: Some("e".into()), prefix: "na".into() });
        assert_eq!(start, 9);
    }

    #[test]
    fn indent_and_case() {
        let mut e = ed("a\nb", 0, 3);
        e.indent(false);
        assert_eq!(e.text, "    a\n    b");
        let mut e = ed("\ta\n    b", 0, 8);
        e.indent(true);
        assert_eq!(e.text, "a\nb");
        // a no-break space is no indent, and more than one byte
        let mut e = ed("  a\n\u{a0}\u{a0}b", 0, 7);
        e.toggle_comment();
        assert_eq!(e.text, "--   a\n-- \u{a0}\u{a0}b");
        let mut e = ed("select", 0, 6);
        e.cycle_case();
        assert_eq!(e.text, "Select");
        e.sel = (0, 6);
        e.cycle_case();
        assert_eq!(e.text, "SELECT");
    }
}
