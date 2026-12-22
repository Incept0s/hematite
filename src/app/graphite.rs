//! The Graphite design's window: icon rail, top bar with the connection and
//! the search field, explorer with the selected table under it, and the
//! command palette (Ctrl+K). Tabs, status bar and dialogs are shared with the
//! original design.

use super::{Action, App, State};
use crate::db::{ObjKind, ObjRef};
use crate::store::{self, HistoryItem};
use crate::theme;
use crate::tree::{self, Cat, Load};
use egui::{Align, Align2, Color32, Key, Layout, Modifiers, Rect, RichText, Sense, Stroke, UiBuilder, pos2, vec2};
use egui_phosphor::regular as icon;

const TOP_H: f32 = 48.0;
const RAIL_W: f32 = 52.0;
/// Below this the explorer keeps its whole height for the tree.
const INSPECTOR_MIN_H: f32 = 460.0;

#[derive(Default)]
pub struct Palette {
    query: String,
    sel: usize,
}

#[derive(Clone)]
enum Pick {
    Do(fn(&mut App)),
    Connect(String),
    Open(String, ObjRef),
    Insert(String),
}

struct Hit {
    /// Better matches first: the name starts with the query, then it contains it.
    rank: u8,
    glyph: &'static str,
    text: String,
    sub: String,
    pick: Pick,
}

/// A frameless icon button that names itself to screen readers.
fn icon_button(ui: &mut egui::Ui, glyph: &str, name: &str) -> egui::Response {
    let r = ui.add(egui::Button::new(RichText::new(glyph).size(15.0)).frame_when_inactive(false));
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    r.on_hover_text(name)
}

impl App {
    pub(super) fn graphite_shell(&mut self, ui: &mut egui::Ui) {
        let ground = theme::tone(ui.visuals().dark_mode).ground;
        let frame = |l: i8, r: i8| egui::Frame::new().fill(ground).inner_margin(egui::Margin { left: l, right: r, top: 0, bottom: 0 });
        egui::Panel::top("g_top").exact_size(TOP_H).show_separator_line(false).frame(frame(0, 8)).show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("g_status").exact_size(28.0).show_separator_line(false).frame(frame(16, 16)).show(ui, |ui| {
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                // centred, the dividers shorter than the bar
                ui.add_space(5.0);
                ui.spacing_mut().interact_size.y = 18.0;
                self.status_bar(ui);
            });
        });
        egui::Panel::left("g_rail").exact_size(RAIL_W).resizable(false).show_separator_line(false).frame(frame(0, 0)).show(ui, |ui| self.rail(ui));
        self.explorer_panel(ui, frame(4, 8));
        egui::CentralPanel::default().frame(frame(0, 8)).show(ui, |ui| {
            if self.dock.iter_all_tabs().next().is_none() {
                theme::sheet(ui, ui.max_rect());
            }
            self.dock_ui(ui)
        });
    }

    /// The explorer slides open and shut. Its edge can be dragged: it stops at
    /// its least width, half of that further in it is gone, and back out it
    /// returns.
    fn explorer_panel(&mut self, ui: &mut egui::Ui, frame: egui::Frame) {
        const LEAST: f32 = 200.0;
        let left = ui.available_rect_before_wrap().left();
        let was = self.s.store.settings.sidebar;
        let mut open = was;
        // the time for a hover is too short for something this large to slide
        let ctx = ui.ctx().clone();
        let time = ctx.global_style().animation_time;
        ctx.global_style_mut(|s| s.animation_time = time * 2.5);
        // while it is shut, a line under the pointer shows where to pull it out
        let style = ui.style().clone();
        let edge = if was { Stroke::NONE } else { Stroke::new(2.0, theme::of(ui).accent) };
        let look = &mut ui.visuals_mut().widgets;
        (look.hovered.fg_stroke, look.active.fg_stroke) = (edge, edge);
        egui::Panel::left("g_explorer")
            .resizable(true)
            .default_size(296.0)
            .size_range(LEAST..=520.0)
            .show_separator_line(false)
            .frame(frame)
            .show_collapsible(ui, &mut open, |ui| {
                ui.set_style(style.clone());
                self.explorer(ui)
            });
        ui.set_style(style);
        ctx.global_style_mut(|s| s.animation_time = time);
        // egui shuts it as soon as the pointer is past the least width
        let dragged = ctx.dragged_id().or(ctx.drag_stopped_id()).is_some();
        if was && !open && dragged && ctx.pointer_latest_pos().is_some_and(|p| p.x - left > LEAST / 2.0) {
            open = true;
        }
        if open != was {
            self.s.store.settings.sidebar = open;
            self.s.store.save_settings();
        }
    }

    fn rail(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let button = |ui: &mut egui::Ui, glyph: &str, name: &str, on: bool| {
                let (rect, r) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
                let t = theme::tone(ui.visuals().dark_mode);
                let p = theme::of(ui);
                if on {
                    ui.painter().rect_filled(rect, 8.0, t.raised);
                    let mark = Rect::from_center_size(pos2(ui.max_rect().left() + 1.5, rect.center().y), vec2(3.0, 20.0));
                    ui.painter().rect_filled(mark, 1.5, p.accent);
                }
                if r.has_focus() {
                    ui.painter().rect_stroke(rect, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                }
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, egui::FontId::proportional(20.0), if on { t.strong } else { p.muted });
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
                r.on_hover_text(name)
            };
            let sidebar = self.s.store.settings.sidebar;
            if button(ui, icon::DATABASE, "Connections (Ctrl+B)", sidebar).clicked() {
                self.s.store.settings.sidebar = !sidebar;
                self.s.store.save_settings();
            }
            if button(ui, icon::FILE_SQL, "New worksheet (Ctrl+N)", false).clicked() {
                self.new_worksheet();
            }
            if button(ui, icon::CLOCK_COUNTER_CLOCKWISE, "SQL history (F8)", self.s.history_open).clicked() {
                self.s.history_open = !self.s.history_open;
            }
            if button(ui, icon::GIT_BRANCH, "Git", false).clicked() {
                self.s.actions.push(Action::OpenGit);
            }
            let snippets = button(ui, icon::BRACKETS_CURLY, "Insert a SQL snippet", false);
            egui::Popup::menu(&snippets).align(egui::RectAlign::RIGHT_START).show(|ui| {
                let d = self.active_conn().map_or(crate::sql::Dialect::Oracle, |c| self.s.dialect(&c));
                match self.active_sheet() {
                    Some(w) => crate::snippets::menu(ui, d, |sql| {
                        w.editor.insert_at_cursor(sql);
                        w.editor.focus();
                    }),
                    None => {
                        ui.label("Open a worksheet first.");
                    }
                }
            });
            ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                ui.add_space(6.0);
                if button(ui, icon::GEAR_SIX, "Settings (Ctrl+,)", self.s.settings_open).clicked() {
                    self.s.settings_open = !self.s.settings_open;
                }
                let ai = button(ui, icon::SPARKLE, "AI features", false);
                egui::Popup::menu(&ai).align(egui::RectAlign::RIGHT_END).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                    let before = self.s.store.settings.clone();
                    let st = &mut self.s.store.settings;
                    theme::check(ui, &mut st.ai, "Allow AI features");
                    ui.add_enabled_ui(st.ai, |ui| theme::check(ui, &mut st.ai_complete, "Suggest the rest of the line"));
                    if st.ai && st.ai_complete && !crate::ghost::installed() && ui.button("Set up in Settings…").clicked() {
                        self.s.settings_open = true;
                        ui.close();
                    }
                    let ctx = ui.ctx().clone();
                    self.settings_changed(&ctx, &before);
                });
            });
        });
    }

    pub(super) fn new_worksheet(&mut self) {
        let conn = self.active_conn().or_else(|| self.s.store.conns.first().map(|c| c.id.clone()));
        self.s.actions.push(Action::NewSheet { conn, text: String::new(), path: None });
    }

    /// The connection of the active tab.
    fn active_conn(&self) -> Option<String> {
        let active = self.s.active?;
        self.dock.iter_all_tabs().find(|(_, t)| t.id() == active).and_then(|(_, t)| t.conn().map(str::to_string))
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let bar = ui.max_rect();
        self.title_drag(ui, bar);
        let (left, right) = self.win_buttons.clone();
        let mut l = ui.new_child(UiBuilder::new().id_salt("left").max_rect(bar).layout(Layout::left_to_right(Align::Center)));
        l.spacing_mut().item_spacing.x = 0.0;
        // room for the macOS traffic lights, which sit over the top bar
        if cfg!(target_os = "macos") && !ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false)) {
            l.add_space(76.0);
        }
        if !left.is_empty() {
            l.add_space(8.0);
            self.window_buttons(&mut l, &left);
        }
        l.add_space(8.0);
        let (rect, logo) = l.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
        let texture = self.s.logo.get_or_insert_with(|| {
            let png = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/hematite-128.png")).unwrap_or_default();
            let image = egui::ColorImage::from_rgba_unmultiplied([png.width as usize, png.height as usize], &png.rgba);
            // mipmaps keep it clean at a quarter of its size
            let options = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
            l.ctx().load_texture("logo", image, options)
        });
        let at = Rect::from_center_size(rect.center(), vec2(32.0, 32.0));
        l.painter().image(texture.id(), at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        logo.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Menu"));
        egui::Popup::menu(&logo).show(|ui| {
            ui.menu_button("File", |ui| self.file_menu(ui));
            ui.menu_button("View", |ui| self.view_menu(ui));
            ui.menu_button("Help", |ui| self.help_menu(ui));
            ui.separator();
            self.app_menu(ui);
        });
        logo.on_hover_text("Menu");
        l.add_space(12.0);
        self.crumb(&mut l);
        let left_end = l.min_rect().right();

        let mut r = ui.new_child(UiBuilder::new().id_salt("right").max_rect(bar).layout(Layout::right_to_left(Align::Center)));
        let right: Vec<_> = right.iter().rev().copied().collect();
        self.window_buttons(&mut r, &right);
        self.update_button(&mut r);
        let right_end = r.min_rect().left();

        // the search field stays in the middle of the window while there is room
        let (a, b) = (left_end + 16.0, right_end - 16.0);
        let half = (bar.center().x - a).min(b - bar.center().x).min(240.0);
        let x = if half >= 130.0 { bar.center().x - half..=bar.center().x + half } else { a..=b.min(a + 320.0) };
        if x.end() - x.start() < 36.0 {
            return;
        }
        let field = Rect::from_x_y_ranges(x, bar.center().y - 15.0..=bar.center().y + 15.0);
        if self.search_field(ui, field).clicked() {
            self.s.palette = Some(Palette::default());
        }
    }

    /// Looks like a field, opens the command palette.
    fn search_field(&self, ui: &egui::Ui, rect: Rect) -> egui::Response {
        let r = ui.interact(rect, ui.scope_id().with("search"), Sense::click());
        let dark = ui.visuals().dark_mode;
        let (t, p) = (theme::tone(dark), theme::of(ui));
        let painter = ui.painter_at(rect);
        let edge = if r.has_focus() { p.accent } else { t.line };
        painter.rect(rect, 8.0, t.sheet, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        let y = rect.center().y;
        painter.text(pos2(rect.left() + 17.0, y), Align2::CENTER_CENTER, icon::MAGNIFYING_GLASS, egui::FontId::proportional(15.0), p.muted);
        let mut end = rect.right() - 8.0;
        if rect.width() >= 220.0 {
            for key in theme::keys("Ctrl+K").split('+').rev() {
                // laid out right to left: measure, then draw at its place
                let w = painter.layout_no_wrap(key.to_string(), theme::semibold(10.5), t.text).size().x + 12.0;
                theme::keycap_at(&painter, pos2(end - w, y), key, dark);
                end -= w + 4.0;
            }
        }
        let hint = ["Find a table, column, past query or action", "Find anything", "Find"]
            .into_iter()
            .find(|h| painter.layout_no_wrap((*h).into(), egui::FontId::proportional(13.0), t.faint).size().x < end - rect.left() - 40.0);
        painter.text(pos2(rect.left() + 32.0, y), Align2::LEFT_CENTER, hint.unwrap_or_default(), egui::FontId::proportional(13.0), t.faint);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Find anything"));
        r.on_hover_cursor(egui::CursorIcon::Text)
    }

    /// Where the active tab works: connection, environment, schema. On a
    /// worksheet it is also the place to change that.
    fn crumb(&mut self, ui: &mut egui::Ui) {
        let dark = ui.visuals().dark_mode;
        let (t, p) = (theme::tone(dark), theme::of(ui));
        let conn = self.active_conn();
        let sheet = self.active_sheet().is_some();
        if conn.is_none() && !sheet {
            return;
        }
        let name = conn.as_deref().map_or("Choose connection".to_string(), |c| self.s.conn_name(c));
        let env = conn.as_deref().and_then(|c| self.s.store.conn(c)).and_then(|c| c.env);
        let main = conn.as_deref().and_then(|c| self.s.main(c));
        let (connected, schema) = (main.is_some(), main.map(|s| s.schema.clone()).unwrap_or_default());
        let color = conn.as_deref().and_then(|c| self.s.conn_color(c)).unwrap_or(if connected { p.ok } else { p.muted });

        // a long name gives way to the search field and the window buttons
        let mut job = egui::text::LayoutJob::single_section(name.clone(), egui::TextFormat::simple(theme::semibold(13.5), t.strong));
        job.wrap = egui::text::TextWrapping::truncate_at_width((ui.available_width() * 0.3).max(80.0));
        let name_g = ui.painter().layout_job(job);
        let rest = if schema.is_empty() || ui.available_width() < 700.0 { String::new() } else { format!("/  {schema}") };
        let rest_g = ui.painter().layout_no_wrap(rest, egui::FontId::proportional(13.0), p.muted);
        let tag_w = if env.is_some() { 50.0 } else { 0.0 };
        let w = 28.0 + name_g.size().x + tag_w + rest_g.size().x + if sheet { 34.0 } else { 12.0 };
        let (rect, r) = ui.allocate_exact_size(vec2(w, 32.0), if sheet { Sense::click() } else { Sense::hover() });
        let y = rect.center().y;
        if r.has_focus() {
            ui.painter().rect_stroke(rect, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
        }
        let at = pos2(rect.left() + 12.0, y);
        if connected {
            ui.painter().circle_filled(at, 4.0, color);
        } else {
            ui.painter().circle_stroke(at, 3.5, Stroke::new(1.5, color));
        }
        let mut x = rect.left() + 24.0;
        ui.painter().galley(pos2(x, y - name_g.size().y / 2.0), name_g.clone(), t.strong);
        x += name_g.size().x;
        if let Some(e) = env {
            x = theme::env_tag(ui.painter(), pos2(x + 8.0, y), e, dark).right();
        }
        ui.painter().galley(pos2(x + 10.0, y - rest_g.size().y / 2.0), rest_g, p.muted);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, sheet, format!("Connection: {name}")));
        if !sheet {
            return;
        }
        ui.painter().text(pos2(rect.right() - 12.0, y), Align2::CENTER_CENTER, icon::CARET_DOWN, egui::FontId::proportional(11.0), p.muted);
        egui::Popup::menu(&r).show(|ui| self.conn_menu(ui, conn, connected));
        r.on_hover_text("Connection of this worksheet");
    }

    /// Connections to pick for the active worksheet, and what to do with the current one.
    fn conn_menu(&mut self, ui: &mut egui::Ui, conn: Option<String>, connected: bool) {
        let mut pick = None;
        for c in &self.s.store.conns {
            let on = conn.as_deref().map(store::base_id) == Some(c.id.as_str());
            let text = match c.env {
                Some(e) => format!("{}  ({})", c.name, e.label()),
                None => c.name.clone(),
            };
            if ui.add(egui::Button::selectable(on, text)).clicked() && !on {
                pick = Some(c.id.clone());
            }
        }
        let sheet = self.s.active.and_then(|id| super::sheet_of(&mut self.dock, id));
        if let Some(id) = pick {
            if let Some(w) = sheet {
                w.choose_conn(id, &mut self.s);
            }
            return;
        }
        ui.separator();
        if ui.button("New connection…").clicked() {
            self.open_conn_dialog(None);
            return;
        }
        let Some(conn) = conn else { return };
        if !connected {
            if ui.button("Connect").clicked() {
                self.s.connect(&conn);
            }
            return;
        }
        let pending = self.s.conns.get(&conn).is_some_and(|l| l.tx_pending);
        let s = &mut self.s;
        if let Some(w) = sheet.filter(|w| w.running_on().is_none()) {
            let mut own = conn.contains('#');
            let tip = "Run this worksheet in a database session of its own, with its own transaction. Commit or roll back first.";
            let r = ui.add_enabled_ui(!pending, |ui| theme::menu_toggle(ui, &mut own, "Own session", "")).inner;
            if r.on_hover_text(tip).on_disabled_hover_text(tip).changed() {
                w.toggle_own_session(s);
            }
        }
        if ui.button("Disconnect").clicked() {
            s.request_disconnect(&conn);
        }
    }

    fn explorer(&mut self, ui: &mut egui::Ui) {
        // right to left: the field takes what the buttons leave
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            self.conns_menu(ui);
            if icon_button(ui, icon::ARROWS_CLOCKWISE, "Reload all objects").clicked() {
                self.s.conns.values_mut().for_each(super::Live::reload);
            }
            if icon_button(ui, icon::PLUS, "New connection").clicked() {
                self.open_conn_dialog(None);
            }
            ui.add_space(4.0);
            // a field on the ground, not in a sheet
            let t = theme::tone(ui.visuals().dark_mode);
            ui.visuals_mut().text_edit_bg_color = Some(t.sheet);
            ui.visuals_mut().widgets.inactive.bg_stroke.color = t.line;
            let hint = format!("{}  Filter objects", icon::FUNNEL_SIMPLE);
            let w = ui.available_width();
            ui.add(theme::line_edit(&mut self.s.tree_filter).hint_text(hint).margin(egui::Margin::symmetric(8, 6)).desired_width(w));
        });
        ui.add_space(8.0);
        // a table that was dropped is gone from the list
        let there = |c: &str, o: &ObjRef| match self.s.conns.get(c).and_then(|l| l.tree.objects.get(&(o.schema.clone(), o.kind))) {
            Some(Load::Ready(v)) => v.iter().any(|(n, _)| *n == o.name),
            _ => true,
        };
        let shown = self.s.inspect.clone().filter(|(c, o)| self.s.main(c).is_some() && there(c, o));
        if let Some((conn, obj)) = shown
            && ui.available_height() > INSPECTOR_MIN_H
        {
            let max = ui.available_height() - 200.0;
            let margin = egui::Margin { left: 14, right: 14, top: 12, bottom: 12 };
            let sheet = egui::Frame::new().fill(theme::tone(ui.visuals().dark_mode).sheet).corner_radius(10.0).inner_margin(margin);
            egui::Panel::bottom("g_inspector")
                .resizable(true)
                .default_size(360.0)
                .size_range(180.0..=max)
                .show_separator_line(false)
                .frame(sheet)
                .show(ui, |ui| {
                    // in a ui of its own: the content fills the panel and must not push it
                    let r = ui.max_rect();
                    inspector(&mut ui.new_child(UiBuilder::new().max_rect(r)), &mut self.s, &conn, &obj);
                    ui.advance_cursor_after_rect(r);
                });
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
            // keeps its place when the panel under it comes or goes
            ui.scope_builder(UiBuilder::new().scope_id(egui::Id::unique("g_tree")), |ui| self.conn_tree(ui));
        });
    }

    /// Ctrl+K: tables, columns, connections, past queries and actions in one list.
    pub(super) fn palette_ui(&mut self, ctx: &egui::Context) {
        let Some(mut pal) = self.s.palette.take() else { return };
        let hits = self.hits(&pal.query);
        let key = |k| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        let n = hits.len().max(1);
        let moved = if key(Key::ArrowDown) {
            pal.sel = (pal.sel + 1) % n;
            true
        } else if key(Key::ArrowUp) {
            pal.sel = (pal.sel + n - 1) % n;
            true
        } else {
            false
        };
        pal.sel = pal.sel.min(n - 1);
        let mut chosen = key(Key::Enter).then_some(pal.sel);
        let mut close = key(Key::Escape);
        let id = egui::Id::unique("palette");
        let width = (ctx.content_rect().width() - 40.0).min(620.0);
        let area = egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, vec2(0.0, 8.0));
        let frame = theme::dialog_frame(ctx).inner_margin(egui::Margin::same(8));
        let modal = egui::Modal::new(id).area(area).frame(frame).show(ctx, |ui| {
            ui.set_width(width);
            let field = theme::line_edit(&mut pal.query)
                .hint_text("Find a table, column, past query or action")
                .font(egui::FontId::proportional(15.0))
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(10, 8)))
                .desired_width(f32::INFINITY);
            let r = ui.add(field);
            r.request_focus();
            if r.changed() {
                pal.sel = 0;
            }
            ui.separator();
            let max_h = (ui.ctx().content_rect().height() - 140.0).clamp(120.0, 420.0);
            egui::ScrollArea::vertical().max_height(max_h).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if hits.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Nothing found. Objects of a connection are searched once it is connected.").color(theme::of(ui).muted));
                    ui.add_space(8.0);
                }
                for (i, h) in hits.iter().enumerate() {
                    let r = hit_row(ui, h, i == pal.sel);
                    if moved && i == pal.sel {
                        r.scroll_to_me(None);
                    }
                    if r.clicked() {
                        chosen = Some(i);
                    }
                }
            });
        });
        close |= modal.backdrop_response.clicked();
        match chosen.and_then(|i| hits.into_iter().nth(i)) {
            Some(h) => self.act(h.pick),
            None if !close => self.s.palette = Some(pal),
            None => self.focus_editor(),
        }
    }

    fn act(&mut self, pick: Pick) {
        match pick {
            Pick::Do(f) => f(self),
            Pick::Connect(id) => {
                self.s.live(&id).then.push(Action::EnsureSheet(id.clone()));
                if self.s.main(&id).is_some() {
                    let then = std::mem::take(&mut self.s.live(&id).then);
                    self.s.actions.extend(then);
                } else {
                    self.s.connect(&id);
                }
            }
            Pick::Open(conn, obj) => self.s.actions.push(Action::OpenObject { conn, obj }),
            Pick::Insert(sql) => {
                self.s.actions.push(Action::InsertText(crate::sql::terminated(&sql)));
                self.focus_editor();
            }
        }
    }

    fn hits(&mut self, query: &str) -> Vec<Hit> {
        const SHOWN: usize = 60;
        let needle = query.trim().to_lowercase();
        let rank = |s: &str| {
            let s = s.to_lowercase();
            if s.starts_with(&needle) { Some(0) } else { s.contains(&needle).then_some(1) }
        };
        let mut out: Vec<Hit> = Vec::new();
        let actions: [(&str, &str, &str, fn(&mut App)); 10] = [
            (icon::FILE_SQL, "New worksheet", "Ctrl+N", |a| a.new_worksheet()),
            (icon::FOLDER_OPEN, "Open file…", "Ctrl+O", |a| a.s.actions.push(Action::OpenFile)),
            (icon::NOTEBOOK, "New notebook", "", |a| a.s.actions.push(Action::NewNotebook)),
            (icon::PLUS, "New connection…", "", |a| a.open_conn_dialog(None)),
            (icon::CLOCK_COUNTER_CLOCKWISE, "SQL history", "F8", |a| a.s.history_open = true),
            (icon::GIT_BRANCH, "Git…", "", |a| a.s.actions.push(Action::OpenGit)),
            (icon::SIDEBAR_SIMPLE, "Show or hide the connections", "Ctrl+B", |a| {
                a.s.store.settings.sidebar = !a.s.store.settings.sidebar;
                a.s.store.save_settings();
            }),
            (icon::GEAR_SIX, "Settings", "Ctrl+,", |a| a.s.settings_open = true),
            (icon::KEYBOARD, "Keyboard shortcuts", "", |a| a.s.shortcuts_open = true),
            (icon::INFO, "About Hematite", "", |a| a.s.about_open = true),
        ];
        if !needle.is_empty() {
            self.object_hits(&rank, &mut out);
        }
        for c in &self.s.store.conns {
            if let Some(rank) = rank(&c.name) {
                let state = if self.s.main(&c.id).is_some() { "connected" } else { "connect" };
                out.push(Hit { rank, glyph: icon::DATABASE, text: c.name.clone(), sub: state.into(), pick: Pick::Connect(c.id.clone()) });
            }
        }
        for (glyph, text, keys, f) in actions {
            if let Some(rank) = rank(text) {
                out.push(Hit { rank, glyph, text: text.into(), sub: theme::keys(keys), pick: Pick::Do(f) });
            }
        }
        if !needle.is_empty() {
            let past = self.s.store.history.iter().rev().filter(|h| h.sql.to_lowercase().contains(&needle));
            out.extend(past.take(10).map(|h: &HistoryItem| Hit {
                rank: 2,
                glyph: icon::CLOCK_COUNTER_CLOCKWISE,
                text: h.sql.split_whitespace().collect::<Vec<_>>().join(" "),
                sub: format!("{}  {}", h.conn, h.at),
                pick: Pick::Insert(h.sql.clone()),
            }));
        }
        out.sort_by_key(|h| h.rank); // stable: objects, connections, actions, past queries within a rank
        out.truncate(SHOWN);
        out
    }

    /// Tables, views, code and columns of the connected databases' own schemas.
    fn object_hits(&mut self, rank: &dyn Fn(&str) -> Option<u8>, out: &mut Vec<Hit>) {
        const KINDS: [ObjKind; 6] = [ObjKind::Table, ObjKind::View, ObjKind::MView, ObjKind::Package, ObjKind::Procedure, ObjKind::Function];
        let conns: Vec<(String, String, String)> = self
            .s
            .store
            .conns
            .iter()
            .filter_map(|c| self.s.main(&c.id).map(|m| (c.id.clone(), c.name.clone(), m.schema.clone())))
            .collect();
        for (id, name, schema) in conns {
            let kinds = tree::kinds(self.s.dialect(&id));
            for kind in KINDS.into_iter().filter(|k| kinds.contains(k)) {
                let Some(Load::Ready(list)) = tree::objects(&mut self.s, &id, &schema, kind) else { continue };
                out.extend(list.iter().filter_map(|(n, _)| {
                    let obj = ObjRef { kind, schema: schema.clone(), name: n.clone() };
                    Some(Hit { rank: rank(n)?, glyph: tree::kind_icon(kind), text: n.clone(), sub: name.clone(), pick: Pick::Open(id.clone(), obj) })
                }));
            }
            if let Some(t) = tree::catalog(&mut self.s, &id, &schema, Cat::Columns) {
                out.extend((0..t.rows.len()).filter_map(|r| {
                    let (table, col) = (t.text(r, 0), t.text(r, 1));
                    let rank = rank(col)? + 1; // just behind the objects that match as well
                    let obj = ObjRef { kind: ObjKind::Table, schema: schema.clone(), name: table.to_string() };
                    Some(Hit { rank, glyph: icon::COLUMNS, text: format!("{table}.{col}"), sub: name.clone(), pick: Pick::Open(id.clone(), obj) })
                }));
            }
        }
    }
}

fn hit_row(ui: &mut egui::Ui, h: &Hit, on: bool) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let (t, p) = (theme::tone(ui.visuals().dark_mode), theme::of(ui));
        if on {
            ui.painter().rect_filled(rect, 6.0, t.raised);
        }
        let painter = ui.painter_at(rect);
        let y = rect.center().y;
        painter.text(pos2(rect.left() + 18.0, y), Align2::CENTER_CENTER, h.glyph, egui::FontId::proportional(15.0), if on { p.accent } else { p.muted });
        let sub = painter.text(pos2(rect.right() - 10.0, y), Align2::RIGHT_CENTER, &h.sub, egui::FontId::proportional(12.0), t.faint);
        let fg = if on { t.strong } else { t.text };
        tree::elided(&painter, pos2(rect.left() + 34.0, y), &h.text, egui::FontId::proportional(13.0), fg, sub.left() - rect.left() - 46.0);
    }
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, on, &h.text));
    r
}

/// The table selected in the tree, without opening it: columns, keys, and the tables it joins.
fn inspector(ui: &mut egui::Ui, st: &mut State, conn: &str, obj: &ObjRef) {
    let dark = ui.visuals().dark_mode;
    let (t, p) = (theme::tone(dark), theme::of(ui));
    let (schema, name) = (obj.schema.as_str(), obj.name.as_str());
    let small = egui::FontId::proportional(12.0);
    let row = |ui: &mut egui::Ui, glyph: &str, color: Color32, text: &str, note: &str, right: &str, sense: Sense| {
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), sense);
        let painter = ui.painter_at(rect);
        let y = rect.center().y;
        painter.text(pos2(rect.left() + 7.0, y), Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), color);
        let end = painter.text(pos2(rect.right(), y), Align2::RIGHT_CENTER, right, small.clone(), t.faint).left();
        let n = tree::elided(&painter, pos2(rect.left() + 20.0, y), text, egui::FontId::proportional(12.5), t.text, end - rect.left() - 28.0);
        tree::elided(&painter, pos2(n.right() + 6.0, y), note, small.clone(), t.faint, end - n.right() - 12.0);
        r
    };

    let estimate = tree::catalog(st, conn, schema, Cat::Rows)
        .and_then(|c| (0..c.rows.len()).find(|&r| c.text(r, 0) == name).and_then(|r| c.text(r, 1).parse::<u64>().ok()));
    ui.horizontal(|ui| {
        ui.label(RichText::new(tree::kind_icon(obj.kind)).size(15.0).color(p.accent));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(n) = estimate {
                let text = if n == 1 { "1 row".to_string() } else { format!("{} rows", tree::short_count(n)) };
                ui.label(RichText::new(text).size(12.0).color(p.muted)).on_hover_text("From the optimizer statistics; the table may have changed since.");
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(name).font(theme::semibold(13.0)).color(t.strong)).truncate())
            });
        });
    });
    ui.add_space(4.0);
    ui.separator();

    // (column, other table) leaving this one, and (other table, its column) pointing here
    let (mut out, mut into): (Vec<(String, String)>, Vec<(String, String)>) = Default::default();
    if let Some(k) = tree::catalog(st, conn, schema, Cat::Keys) {
        for r in (0..k.rows.len()).filter(|&r| k.text(r, 2) == "R") {
            let (table, col, parent) = (k.text(r, 0), k.text(r, 1), k.text(r, 3));
            let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
            if table == name && !out.contains(&pair(col, parent)) {
                out.push(pair(col, parent));
            }
            if parent == name && !into.contains(&pair(table, col)) {
                into.push(pair(table, col));
            }
        }
    }
    let mut open = None;
    let buttons = 36.0;
    let body = Rect::from_min_max(ui.cursor().min, ui.max_rect().max - vec2(0.0, buttons));
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match tree::columns(st, conn, schema, name) {
                Some(Load::Ready(c)) => {
                    for r in 0..c.rows.len() {
                        let col = c.text(r, 0);
                        let (glyph, color) = if c.text(r, 4) == "PK" {
                            (icon::KEY, t.text)
                        } else if out.iter().any(|(k, _)| k == col) {
                            (icon::LINK_SIMPLE, t.blue)
                        } else {
                            ("", t.text)
                        };
                        let required = c.text(r, 2) == "N";
                        let r = row(ui, glyph, color, col, if required { "*" } else { "" }, &c.text(r, 1).to_lowercase(), Sense::hover());
                        if required {
                            r.on_hover_text("Must have a value (NOT NULL)");
                        }
                    }
                }
                Some(Load::Failed(e)) => {
                    ui.add(egui::Label::new(RichText::new(e).color(p.err)).wrap());
                }
                _ => {
                    theme::spinner(ui);
                }
            }
            if !out.is_empty() || !into.is_empty() {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
            }
            for (col, parent) in &out {
                let r = row(ui, icon::ARROW_RIGHT, t.blue, parent, &format!("by {col}"), "", Sense::click());
                if r.on_hover_text(format!("{name}.{col} points to {parent}")).clicked() {
                    open = Some(parent.clone());
                }
            }
            for (table, col) in &into {
                let r = row(ui, icon::ARROW_LEFT, t.blue, table, &format!("by {col}"), "", Sense::click());
                if r.on_hover_text(format!("{table}.{col} points here")).clicked() {
                    open = Some(table.clone());
                }
            }
        });
    });
    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        ui.horizontal(|ui| {
            let size = vec2((ui.available_width() - 8.0) / 2.0, 28.0);
            let button = |glyph: &str, text: &str| egui::Button::new(format!("{glyph}  {text}")).corner_radius(7.0).stroke(Stroke::NONE);
            if ui.add_sized(size, button(icon::ROWS, "Open data")).clicked() {
                st.actions.push(Action::OpenObject { conn: conn.into(), obj: obj.clone() });
            }
            if ui.add_sized(size, button(icon::CODE, "Show DDL")).clicked() {
                st.actions.push(Action::OpenDdl { conn: conn.into(), obj: obj.clone() });
            }
        });
    });
    if let Some(table) = open {
        let obj = ObjRef { kind: ObjKind::Table, schema: obj.schema.clone(), name: table };
        tree::select(ui, conn, &obj);
        st.inspect = Some((conn.to_string(), obj));
    }
}
