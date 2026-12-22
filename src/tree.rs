//! Connections sidebar: connections, object types, objects and columns,
//! loaded lazily on the browsing session.

use crate::app::{Action, Confirm, State};
use crate::db::{InfoTab, ObjKind, ObjRef, Table, Task};
use crate::sql::{self, Dialect};
use crate::store::Env;
use crate::theme;
use egui::{Color32, Id, Key, Modifiers, RichText, Sense};
use egui_phosphor::bold as icon;
use std::collections::HashMap;

pub enum Load<T> {
    Loading(Task<T>),
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    fn poll(&mut self) {
        if let Load::Loading(t) = self
            && let Some(r) = t.poll()
        {
            *self = match r {
                Ok(v) => Load::Ready(v),
                Err(e) => Load::Failed(e.msg),
            };
        }
    }
}

/// Whole-schema lists the Graphite design shows, each one catalog query.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cat {
    /// Table, column, 'P' or 'R', referenced table.
    Keys,
    /// Table, rows as the optimizer statistics estimate them.
    Rows,
    /// Table, column, type.
    Columns,
}

fn rows_sql(d: Dialect) -> &'static str {
    match d {
        Dialect::Oracle => "SELECT table_name, num_rows FROM all_tables WHERE owner = :1 AND num_rows IS NOT NULL",
        // -1: never analysed
        Dialect::Postgres => {
            "SELECT c.relname, c.reltuples::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') AND c.reltuples >= 0"
        }
        Dialect::MySql => {
            "SELECT TABLE_NAME, TABLE_ROWS FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' AND TABLE_ROWS IS NOT NULL"
        }
    }
}

#[derive(Default)]
pub struct ConnTree {
    schemas: Option<Load<Vec<String>>>,
    pub objects: HashMap<(String, ObjKind), Load<Vec<(String, bool)>>>,
    columns: HashMap<(String, String), Load<Table>>,
    catalog: HashMap<(String, Cat), Load<Table>>,
    /// Statements run from the tree (drop, compile) and what to reload after.
    pub pending: Vec<(Task<()>, Option<(String, ObjKind)>)>,
}

impl ConnTree {
    /// Poll loads; returns error messages of finished statements.
    pub fn poll(&mut self) -> Vec<String> {
        if let Some(s) = self.schemas.as_mut() {
            s.poll();
        }
        self.objects.values_mut().for_each(Load::poll);
        self.columns.values_mut().for_each(Load::poll);
        self.catalog.values_mut().for_each(Load::poll);
        let mut errors = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            if let Some(r) = self.pending[i].0.poll() {
                let (_, refresh) = self.pending.remove(i);
                if let Err(e) = r {
                    errors.push(e.msg);
                }
                if let Some(key) = refresh {
                    self.columns.retain(|(schema, _), _| *schema != key.0);
                    self.catalog.retain(|(schema, _), _| *schema != key.0);
                    self.objects.remove(&key);
                }
            } else {
                i += 1;
            }
        }
        errors
    }

    pub fn invalidate(&mut self) {
        self.objects.clear();
        self.columns.clear();
        self.catalog.clear();
        self.schemas = None;
    }
}

/// Objects of one kind, loaded on first use.
pub fn objects<'a>(st: &'a mut State, conn: &str, schema: &str, kind: ObjKind) -> Option<&'a Load<Vec<(String, bool)>>> {
    let key = (schema.to_string(), kind);
    if st.conns.get(conn).is_some_and(|l| !l.tree.objects.contains_key(&key)) {
        let (ctx, s) = (st.ctx.clone(), schema.to_string());
        if let Some(t) = st.meta(conn).map(|m| m.run(&ctx, move |db| db.objects(&s, kind))) {
            st.live(conn).tree.objects.insert(key.clone(), Load::Loading(t));
        }
    }
    st.conns.get(conn).and_then(|l| l.tree.objects.get(&key))
}

/// Select an object's row in the tree; the table panel follows it.
pub fn select(ui: &egui::Ui, conn: &str, obj: &ObjRef) {
    let id = Id::unique(("obj", conn, obj.schema.as_str(), obj.kind, obj.name.as_str()));
    ui.data_mut(|d| d.insert_temp(Id::unique("tree_selected"), id));
}

/// Columns of a table or view as [`InfoTab::Columns`] lists them, loaded on first use.
pub fn columns<'a>(st: &'a mut State, conn: &str, schema: &str, name: &str) -> Option<&'a Load<Table>> {
    let key = (schema.to_string(), name.to_string());
    if st.conns.get(conn).is_some_and(|l| !l.tree.columns.contains_key(&key)) {
        let ctx = st.ctx.clone();
        let o = ObjRef { kind: ObjKind::Table, schema: schema.into(), name: name.into() };
        if let Some(t) = st.meta(conn).map(|m| m.run(&ctx, move |db| db.info(&o, InfoTab::Columns))) {
            st.live(conn).tree.columns.insert(key.clone(), Load::Loading(t));
        }
    }
    st.conns.get(conn).and_then(|l| l.tree.columns.get(&key))
}

/// One of the whole-schema lists, loaded on first use; `None` until it is there.
pub fn catalog<'a>(st: &'a mut State, conn: &str, schema: &str, cat: Cat) -> Option<&'a Table> {
    let key = (schema.to_string(), cat);
    if st.conns.get(conn).is_some_and(|l| !l.tree.catalog.contains_key(&key)) {
        let (ctx, d, s) = (st.ctx.clone(), st.dialect(conn), schema.to_string());
        let sql = match cat {
            Cat::Keys => crate::diagram::keys_sql(d),
            Cat::Rows => rows_sql(d),
            Cat::Columns => crate::diagram::cols_sql(d),
        };
        if let Some(t) = st.meta(conn).map(|m| m.run(&ctx, move |db| db.query(sql, &[&s]))) {
            st.live(conn).tree.catalog.insert(key.clone(), Load::Loading(t));
        }
    }
    match st.conns.get(conn)?.tree.catalog.get(&key) {
        Some(Load::Ready(t)) => Some(t),
        _ => None,
    }
}

/// A row count short enough for the tree: 31, 1.2k, 48.7k, 3.1M.
pub fn short_count(n: u64) -> String {
    let (v, unit) = match n {
        0..1_000 => return n.to_string(),
        1_000..999_950 => (n as f64 / 1e3, "k"),
        999_950..999_950_000 => (n as f64 / 1e6, "M"),
        _ => (n as f64 / 1e9, "G"),
    };
    format!("{v:.1}{unit}").replace(".0", "")
}

/// "Oracle 23ai" or "PostgreSQL 17.2" from the server's version banner.
pub fn short_version(d: Dialect, banner: &str) -> String {
    let name = match d {
        Dialect::Oracle => "Oracle",
        Dialect::Postgres => "PostgreSQL",
        Dialect::MySql if banner.contains("MariaDB") => "MariaDB",
        Dialect::MySql => "MySQL",
    };
    let version = banner.split_whitespace().find(|w| w.starts_with(|c: char| c.is_ascii_digit())).unwrap_or("");
    format!("{name} {}", version.split('-').next().unwrap_or("")).trim_end().to_string()
}

pub fn kind_icon(kind: ObjKind) -> &'static str {
    match kind {
        ObjKind::Table => icon::TABLE,
        ObjKind::View => icon::EYE,
        ObjKind::MView => icon::STACK,
        ObjKind::Index => icon::LIST_NUMBERS,
        ObjKind::Sequence => icon::HASH,
        ObjKind::Synonym => icon::LINK,
        ObjKind::Procedure => icon::CODE,
        ObjKind::Function => icon::FUNCTION,
        ObjKind::Package => icon::PACKAGE,
        ObjKind::Trigger => icon::LIGHTNING,
        ObjKind::Type => icon::SHAPES,
        ObjKind::DbLink => icon::GLOBE,
    }
}

pub fn kinds(d: Dialect) -> &'static [ObjKind] {
    use ObjKind::*;
    match d {
        Dialect::Oracle => &[Table, View, MView, Index, Sequence, Synonym, Procedure, Function, Package, Trigger, Type, DbLink],
        Dialect::Postgres => &[Table, View, MView, Index, Sequence, Function, Procedure, Trigger, Type],
        Dialect::MySql => &[Table, View, Index, Procedure, Function, Trigger],
    }
}

/// Rows drawn this frame in order: (row id, widget id, depth), for the keys.
const ROWS: &str = "tree_rows";
/// Row that Enter activated, or that the Right key opened.
const ACTIVATE: &str = "tree_activate";
const KEY_OPEN: &str = "tree_key_open";
/// Row to scroll to once the table panel has taken its place under the tree.
const REVEAL: &str = "tree_reveal";

/// The flag `name` is set for row `id`; clears it.
fn take_flag(ui: &egui::Ui, name: &str, id: Id) -> bool {
    ui.data_mut(|d| {
        let hit = d.get_temp::<Id>(Id::unique(name)) == Some(id);
        if hit {
            d.remove::<Id>(Id::unique(name));
        }
        hit
    })
}

/// Arrow keys and Enter on a focused row, using the rows of the last frame:
/// Up/Down move, Right opens, Left closes or goes to the parent, Enter acts
/// like a double click.
fn keyboard(ui: &egui::Ui) {
    let rows: Vec<(Id, Id, usize)> = ui.data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<Vec<(Id, Id, usize)>>(Id::unique(ROWS))));
    let Some(focus) = ui.memory(|m| m.focused()) else { return };
    let Some(pos) = rows.iter().position(|r| r.1 == focus) else { return };
    let k = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
    let (down, up, right, left, enter) = (k(Key::ArrowDown), k(Key::ArrowUp), k(Key::ArrowRight), k(Key::ArrowLeft), k(Key::Enter));
    let go = |j: usize| {
        ui.data_mut(|d| d.insert_temp(Id::unique("tree_selected"), rows[j].0));
        ui.memory_mut(|m| m.request_focus(rows[j].1));
    };
    let (id, _, depth) = rows[pos];
    let open = ui.data_mut(|d| d.get_persisted::<bool>(id)).unwrap_or(false);
    if down && pos + 1 < rows.len() {
        go(pos + 1);
    } else if up && pos > 0 {
        go(pos - 1);
    } else if right && !open {
        ui.data_mut(|d| {
            d.insert_persisted(id, true);
            d.insert_temp(Id::unique(KEY_OPEN), id);
        });
    } else if left && open {
        ui.data_mut(|d| d.insert_persisted(id, false));
    } else if left && let Some(parent) = rows[..pos].iter().rposition(|r| r.2 < depth) {
        go(parent);
    } else if enter {
        ui.data_mut(|d| d.insert_temp(Id::unique(ACTIVATE), id));
    }
}

/// One full-width tree row. A click selects it; on rows with `toggle_on_click`
/// it also expands or collapses, otherwise only the caret does.
#[allow(clippy::too_many_arguments)]
fn row(
    ui: &mut egui::Ui,
    id: Id,
    depth: usize,
    expandable: bool,
    toggle_on_click: bool,
    glyph: &str,
    color: Color32,
    text: &str,
    sub: &str,
    env: Option<Env>,
) -> (egui::Response, bool) {
    let sel_key = Id::unique("tree_selected");
    let mut open = ui.data_mut(|d| d.get_persisted::<bool>(id)).unwrap_or(false);
    let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), 26.0));
    // an id of its own: one counted from the top changes when rows or the table panel come in,
    // and takes the row's menu and the keyboard with it
    let resp = ui.interact(rect, id.with("row"), Sense::click());
    ui.data_mut(|d| d.get_temp_mut_or_default::<Vec<(Id, Id, usize)>>(Id::unique(ROWS)).push((id, resp.id, depth)));
    if resp.clicked() || resp.secondary_clicked() {
        // a clicked row takes the keyboard, so the arrow keys continue from it
        resp.request_focus();
    }
    if resp.gained_focus() || take_flag(ui, REVEAL, id) {
        resp.scroll_to_me(None);
    }
    if resp.has_focus() {
        // the tree handles the arrows; egui would move focus by position otherwise
        let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, filter));
    }
    let indent = rect.left() + 6.0 + depth as f32 * 16.0;
    let caret_hit = egui::Rect::from_min_max(egui::pos2(indent - 4.0, rect.top()), egui::pos2(indent + 16.0, rect.bottom()));
    if resp.clicked() || resp.secondary_clicked() {
        ui.data_mut(|d| d.insert_temp(sel_key, id));
        let on_caret = resp.interact_pointer_pos().is_some_and(|p| caret_hit.contains(p));
        if expandable && resp.clicked() && (toggle_on_click || on_caret) {
            open = !open;
            ui.data_mut(|d| d.insert_persisted(id, open));
        }
    }
    if !ui.is_rect_visible(rect) {
        return (resp, open);
    }
    let p = theme::of(ui);
    let selected = ui.data(|d| d.get_temp::<Id>(sel_key)) == Some(id);
    if theme::graphite() {
        // a row that only groups others ("Tables") needs no icon
        let glyph = if expandable && toggle_on_click && depth > 0 { "" } else { glyph };
        paint_graphite(ui, rect, depth, expandable.then_some(open), glyph, color, text, sub, env, selected);
        if resp.has_focus() && !selected {
            ui.painter().rect_stroke(rect.shrink(0.5), 6.0, egui::Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
        }
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, text));
        return (resp, open);
    }
    if selected {
        ui.painter().rect_filled(rect, 6.0, p.cell_sel);
    }
    if resp.has_focus() && !selected {
        ui.painter().rect_stroke(rect.shrink(0.5), 6.0, egui::Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
    }
    let painter = ui.painter_at(rect);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let fg = ui.visuals().widgets.noninteractive.fg_stroke.color;
    let cy = rect.center().y;
    if expandable {
        let caret = if open { icon::CARET_DOWN } else { icon::CARET_RIGHT };
        painter.text(egui::pos2(indent, cy), egui::Align2::LEFT_CENTER, caret, font.clone(), p.muted);
    }
    let x = indent + 16.0;
    painter.text(egui::pos2(x, cy), egui::Align2::LEFT_CENTER, glyph, font.clone(), color);
    let right = rect.right() - 6.0;
    let r = elided(&painter, egui::pos2(x + 22.0, cy), text, font.clone(), fg, right - x - 22.0);
    if !sub.is_empty() && r.right() + 8.0 < right {
        let small = egui::FontId::proportional(font.size * 0.86);
        elided(&painter, egui::pos2(r.right() + 8.0, cy), sub, small, p.muted, right - r.right() - 8.0);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, text));
    (resp, open)
}

/// A tree row of the Graphite design: guides for the levels above, counts and
/// types at the right edge, copper only on the selected row's icon.
#[allow(clippy::too_many_arguments)]
fn paint_graphite(
    ui: &egui::Ui,
    rect: egui::Rect,
    depth: usize,
    open: Option<bool>,
    glyph: &str,
    color: Color32,
    text: &str,
    sub: &str,
    env: Option<Env>,
    selected: bool,
) {
    let dark = ui.visuals().dark_mode;
    let (t, p) = (theme::tone(dark), theme::of(ui));
    let painter = ui.painter_at(rect.expand2(egui::vec2(0.0, 0.5)));
    if selected {
        painter.rect_filled(rect, 6.0, t.raised);
    }
    let caret_x = |d: usize| rect.left() + 12.0 + d as f32 * 16.0;
    for d in 1..depth {
        painter.vline(caret_x(d), rect.y_range().expand(0.5), egui::Stroke::new(1.0, t.line));
    }
    let cy = rect.center().y;
    let font = egui::TextStyle::Body.resolve(ui.style());
    if let Some(open) = open {
        let caret = if open { icon::CARET_DOWN } else { icon::CARET_RIGHT };
        painter.text(egui::pos2(caret_x(depth), cy), egui::Align2::CENTER_CENTER, caret, egui::FontId::proportional(10.0), p.muted);
    }
    let mut x = caret_x(depth) + 10.0;
    if !glyph.is_empty() {
        let c = if selected && color == p.muted { p.accent } else { color };
        painter.text(egui::pos2(x + 7.0, cy), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(font.size + 1.0), c);
        x += 20.0;
    }
    let mut right = rect.right() - 8.0;
    if !sub.is_empty() {
        // the name has priority; what is left of the row goes to the note
        let name_w = painter.layout_no_wrap(text.to_owned(), font.clone(), t.text).size().x + if env.is_some() { 50.0 } else { 0.0 };
        let mut job = egui::text::LayoutJob::single_section(sub.to_owned(), egui::TextFormat::simple(egui::FontId::proportional(font.size * 0.88), t.faint));
        job.wrap = egui::text::TextWrapping::truncate_at_width((right - x - name_w - 12.0).max(0.0));
        let g = painter.layout_job(job);
        let at = egui::pos2(right - g.size().x, cy - g.size().y / 2.0);
        right = at.x - 8.0;
        painter.galley(at, g, t.faint);
    }
    let (font, fg) = match depth {
        0 => (theme::semibold(font.size), t.strong),
        _ if selected => (font, t.strong),
        _ => (font, t.text),
    };
    let name = elided(&painter, egui::pos2(x, cy), text, font, fg, right - x);
    if let Some(env) = env {
        theme::env_tag(&painter, egui::pos2(name.right() + 8.0, cy), env, dark);
    }
}

/// Paint one line of text, cut with "…" where it would pass `max_w`.
pub fn elided(painter: &egui::Painter, pos: egui::Pos2, text: &str, font: egui::FontId, color: Color32, max_w: f32) -> egui::Rect {
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), egui::TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(0.0));
    let galley = painter.layout_job(job);
    let rect = egui::Align2::LEFT_CENTER.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

fn message(ui: &mut egui::Ui, depth: usize, text: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.add_space(6.0 + depth as f32 * 16.0 + 38.0);
        ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
    });
}

fn spinner_row(ui: &mut egui::Ui, depth: usize) {
    ui.horizontal(|ui| {
        ui.add_space(6.0 + depth as f32 * 16.0 + 38.0);
        theme::spinner(ui);
    });
}

fn drop_sql(d: Dialect, obj: &ObjRef) -> String {
    let schema = sql::ident(&obj.schema, d);
    match (d, obj.kind) {
        (Dialect::Postgres, ObjKind::Function | ObjKind::Procedure) => {
            // the name carries the argument types: my_func(integer)
            let (name, args) = obj.name.split_at(obj.name.find('(').unwrap_or(obj.name.len()));
            format!("DROP {} {schema}.{}{args}", obj.kind.oracle(), sql::ident(name, d))
        }
        (Dialect::Postgres, ObjKind::Trigger) => {
            let (tg, table) = obj.name.split_once(" ON ").unwrap_or((&obj.name, ""));
            format!("DROP TRIGGER {} ON {schema}.{}", sql::ident(tg, d), sql::ident(table, d))
        }
        (Dialect::MySql, ObjKind::Index) => {
            let (idx, table) = obj.name.split_once(" ON ").unwrap_or((&obj.name, ""));
            format!("DROP INDEX {} ON {schema}.{}", sql::ident(idx, d), sql::ident(table, d))
        }
        (Dialect::Oracle, ObjKind::DbLink) => format!("DROP DATABASE LINK {}", obj.name),
        _ => format!("DROP {} {}", obj.kind.oracle(), sql::qualified(&obj.schema, &obj.name, d)),
    }
}

/// Render the tree. Returns `Some(id)` when a connection should be edited
/// (`Some(None)` for a new one).
pub fn show(ui: &mut egui::Ui, st: &mut State, filter: &str) -> Option<Option<String>> {
    let mut edit = None;
    let conns: Vec<(String, String, String, Option<[u8; 3]>, Dialect, Option<Env>)> =
        st.store.conns.iter().map(|c| (c.id.clone(), c.name.clone(), c.summary(), c.color, c.dialect(), c.env)).collect();
    let p = theme::of(ui);
    ui.spacing_mut().item_spacing.y = 1.0;
    keyboard(ui);
    let needle = filter.to_lowercase();
    for (id, name, summary, color, d, env) in conns {
        let connected = st.main(&id).is_some();
        let connecting = st.is_connecting(&id);
        let glyph = if connected { icon::PLUGS_CONNECTED } else { icon::PLUG };
        let gcolor = match color {
            Some(c) => Color32::from_rgb(c[0], c[1], c[2]),
            None if connected => p.ok,
            None => p.muted,
        };
        let rid = Id::unique(("conn", &id));
        if !connected && !connecting && !st.awaiting_password(&id) && st.conns.get(&id).is_none_or(|l| l.error.is_none()) {
            // a node left open in an earlier run has nothing to show until connected
            ui.data_mut(|dm| dm.insert_persisted(rid, false));
        }
        let (resp, open) = if theme::graphite() {
            let dot = if connected { "●" } else { icon::CIRCLE };
            let sub = st.main(&id).map(|s| short_version(d, &s.banner)).unwrap_or_default();
            row(ui, rid, 0, true, true, dot, st.conn_color(&id).unwrap_or(gcolor), &name, &sub, env)
        } else {
            row(ui, rid, 0, true, true, glyph, gcolor, &name, if connected { "" } else { &summary }, None)
        };
        let resp = resp.on_hover_text(format!("{summary}\n{}", if connected { "Connected" } else { "Not connected" }));
        if (resp.clicked() || take_flag(ui, KEY_OPEN, rid)) && open && !connected && !connecting {
            st.live(&id).then.push(Action::EnsureSheet(id.clone()));
            st.connect(&id);
            let now = ui.input(|i| i.time); // not inside data_mut: both take the same lock
            ui.data_mut(|dm| dm.insert_temp(rid.with("opening"), now));
        }
        // the first click of a double click connected, and that opens a worksheet already
        let opening = resp.double_clicked()
            && ui.data(|dm| dm.get_temp::<f64>(rid.with("opening"))).is_some_and(|t| ui.input(|i| i.time) - t < 1.0);
        if opening {
            ui.data_mut(|dm| dm.insert_persisted(rid, true));
        } else if resp.double_clicked() || take_flag(ui, ACTIVATE, rid) {
            ui.data_mut(|dm| dm.insert_persisted(rid, true));
            st.live(&id).then.push(Action::NewSheet { conn: Some(id.clone()), text: String::new(), path: None });
            if connected {
                let then = std::mem::take(&mut st.live(&id).then);
                st.actions.extend(then);
            } else {
                st.connect(&id);
            }
        }
        resp.context_menu(|ui| {
            if connected {
                if ui.button(format!("{}  New worksheet", icon::FILE_SQL)).clicked() {
                    st.actions.push(Action::NewSheet { conn: Some(id.clone()), text: String::new(), path: None });
                }
                if ui.button(format!("{}  Refresh", icon::ARROWS_CLOCKWISE)).clicked() {
                    st.live(&id).reload();
                }
                if ui.button(format!("{}  Reports", icon::CHART_BAR)).clicked() {
                    st.actions.push(Action::OpenReports(id.clone()));
                }
                if st.dialect(&id) == Dialect::Oracle && ui.button(format!("{}  SQLcl console", icon::TERMINAL_WINDOW)).clicked() {
                    st.actions.push(Action::OpenConsole(id.clone()));
                }
                if ui.button(format!("{}  Disconnect", icon::PLUG)).clicked() {
                    st.actions.push(Action::Disconnect(id.clone()));
                }
            } else if ui.button(format!("{}  Connect", icon::PLUGS_CONNECTED)).clicked() {
                st.connect(&id);
            }
            ui.separator();
            if ui.button(format!("{}  Edit…", icon::PENCIL_SIMPLE)).clicked() {
                edit = Some(Some(id.clone()));
            }
            if ui.button(format!("{}  Duplicate", icon::COPY)).clicked()
                && let Some(c) = st.store.conn(&id).cloned()
            {
                let mut c2 = c;
                c2.id = crate::store::new_id();
                c2.name = format!("{} copy", c2.name);
                st.store.conns.push(c2);
                let _ = st.store.save_conns();
            }
            if ui.button(format!("{}  Delete…", icon::TRASH)).clicked() {
                let open = st.conns.iter().any(|(c, l)| crate::store::base_id(c) == id && l.tx_pending);
                let lost = if open { " Its uncommitted changes are rolled back." } else { "" };
                st.confirm = Some(Confirm {
                    title: "Delete connection?".into(),
                    text: format!("\"{name}\" and its saved password are removed. The database itself is not touched.{lost}"),
                    code: String::new(),
                    buttons: vec![("Delete".into(), Action::DeleteConn(id.clone()), true)],
                });
            }
        });
        if !open {
            continue;
        }
        if connecting {
            spinner_row(ui, 1);
            continue;
        }
        if !connected {
            if let Some(e) = st.conns.get(&id).and_then(|l| l.error.clone()) {
                message(ui, 1, &e, p.err);
                ui.horizontal(|ui| {
                    ui.add_space(54.0);
                    if ui.button("Retry").clicked() {
                        st.connect(&id);
                    }
                    if ui.button("Edit…").clicked() {
                        edit = Some(Some(id.clone()));
                    }
                });
            }
            continue;
        }
        let schema = st.main(&id).map(|s| s.schema.clone()).unwrap_or_default();
        schema_body(ui, st, &id, &schema, 1, d, &needle);
        let others = if d == Dialect::Oracle { "Other Users" } else { "Schemas" };
        let oid = Id::unique(("others", &id));
        let (_, oopen) = row(ui, oid, 1, true, true, icon::USERS, p.muted, others, "", None);
        if oopen {
            let ctx = st.ctx.clone();
            if st.conns.get(&id).is_some_and(|l| l.tree.schemas.is_none())
                && let Some(t) = st.meta(&id).map(|s| s.run(&ctx, |db| db.schemas()))
            {
                st.live(&id).tree.schemas = Some(Load::Loading(t));
            }
            let list = match st.conns.get(&id).and_then(|l| l.tree.schemas.as_ref()) {
                Some(Load::Ready(v)) => Ok(v.clone()),
                Some(Load::Failed(e)) => Err(e.clone()),
                _ => Err(String::new()),
            };
            match list {
                Ok(v) => {
                    for s in v.into_iter().filter(|s| *s != schema) {
                        let sid = Id::unique(("schema", &id, &s));
                        let (_, sopen) = row(ui, sid, 2, true, true, icon::USER, p.muted, &s, "", None);
                        if sopen {
                            schema_body(ui, st, &id, &s, 3, d, &needle);
                        }
                    }
                }
                Err(e) if e.is_empty() => spinner_row(ui, 2),
                Err(e) => message(ui, 2, &e, p.err),
            }
        }
    }
    edit
}

fn schema_body(ui: &mut egui::Ui, st: &mut State, conn: &str, schema: &str, depth: usize, d: Dialect, needle: &str) {
    let p = theme::of(ui);
    for &kind in kinds(d) {
        let key = (schema.to_string(), kind);
        let count = match st.conns.get(conn).and_then(|l| l.tree.objects.get(&key)) {
            Some(Load::Ready(v)) if needle.is_empty() => format!("{}", v.len()),
            Some(Load::Ready(v)) => format!("{}", v.iter().filter(|(n, _)| n.to_lowercase().contains(needle)).count()),
            _ => String::new(),
        };
        let kid = Id::unique(("kind", conn, schema, kind));
        let (resp, open) = row(ui, kid, depth, true, true, kind_icon(kind), p.muted, kind.plural(), &count, None);
        resp.context_menu(|ui| {
            if ui.button(format!("{}  Refresh", icon::ARROWS_CLOCKWISE)).clicked() {
                st.live(conn).tree.objects.remove(&key);
                ui.close();
            }
            let creatable = matches!(kind, ObjKind::Table | ObjKind::View | ObjKind::Index) || (kind == ObjKind::Sequence && d != Dialect::MySql);
            if creatable && ui.button(format!("{}  New {}…", icon::PLUS, kind.oracle().to_lowercase())).clicked() {
                st.actions.push(Action::NewObject { conn: conn.to_string(), schema: schema.to_string(), kind, table: None });
                ui.close();
            }
            if d == Dialect::Oracle && kind == ObjKind::Package && ui.button(format!("{}  Run all tests in schema (utPLSQL)", icon::FLASK)).clicked() {
                st.actions.push(Action::RunTests { conn: conn.to_string(), target: schema.to_string() });
                ui.close();
            }
            if kind == ObjKind::Table && ui.button(format!("{}  Compare schema…", icon::GIT_DIFF)).clicked() {
                st.actions.push(Action::OpenCompare { conn: conn.to_string(), schema: schema.to_string() });
                ui.close();
            }
            if kind == ObjKind::Table && ui.button(format!("{}  ER diagram", icon::GRAPH)).clicked() {
                st.actions.push(Action::OpenDiagram { conn: conn.to_string(), schema: schema.to_string() });
                ui.close();
            }
            if kind == ObjKind::Table && ui.button(format!("{}  Import into new table…", icon::UPLOAD_SIMPLE)).clicked() {
                st.actions.push(Action::Import { conn: conn.to_string(), schema: schema.to_string(), table: None });
                ui.close();
            }
        });
        if !open {
            continue;
        }
        let list = match objects(st, conn, schema, kind) {
            Some(Load::Ready(v)) => Ok(v.iter().filter(|(n, _)| needle.is_empty() || n.to_lowercase().contains(needle)).cloned().collect::<Vec<_>>()),
            Some(Load::Failed(e)) => Err(e.clone()),
            _ => Err(String::new()),
        };
        match list {
            Ok(items) if items.is_empty() => message(ui, depth + 1, if needle.is_empty() { "None" } else { "No match" }, p.muted),
            Ok(items) => {
                const CAP: usize = 1000;
                let mut rows: HashMap<String, String> = HashMap::new();
                if theme::graphite() && kind == ObjKind::Table && let Some(t) = catalog(st, conn, schema, Cat::Rows) {
                    let n = |r: usize| t.text(r, 1).parse().map(short_count).unwrap_or_default();
                    rows = (0..t.rows.len()).map(|r| (t.text(r, 0).to_string(), n(r))).collect();
                }
                for (name, valid) in items.iter().take(CAP) {
                    let sub = if *valid { rows.get(name).map_or("", String::as_str) } else { "invalid" };
                    object_row(ui, st, conn, schema, kind, name, *valid, sub, depth + 1, d);
                }
                if items.len() > CAP {
                    message(ui, depth + 1, &format!("{} more; type in the filter to narrow the list.", items.len() - CAP), p.muted);
                }
            }
            Err(e) if e.is_empty() => spinner_row(ui, depth + 1),
            Err(e) => message(ui, depth + 1, &e, p.err),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn object_row(ui: &mut egui::Ui, st: &mut State, conn: &str, schema: &str, kind: ObjKind, name: &str, valid: bool, sub: &str, depth: usize, d: Dialect) {
    let p = theme::of(ui);
    let obj = ObjRef { kind, schema: schema.to_string(), name: name.to_string() };
    let expandable = matches!(kind, ObjKind::Table | ObjKind::View | ObjKind::MView);
    let oid = Id::unique(("obj", conn, schema, kind, name));
    let (glyph, color) = if valid { (kind_icon(kind), p.muted) } else { (icon::WARNING_CIRCLE, p.err) };
    let (resp, open) = row(ui, oid, depth, expandable, false, glyph, color, name, sub, None);
    if expandable && ui.data(|dm| dm.get_temp::<Id>(Id::unique("tree_selected"))) == Some(oid) {
        // the table panel under the tree follows the selection
        if st.inspect.is_none() {
            ui.data_mut(|dm| dm.insert_temp(Id::unique(REVEAL), oid));
            ui.ctx().request_repaint();
        }
        st.inspect = Some((conn.to_string(), obj.clone()));
    }
    if resp.double_clicked() || take_flag(ui, ACTIVATE, oid) {
        st.actions.push(Action::OpenObject { conn: conn.to_string(), obj: obj.clone() });
    }
    let q = sql::qualified(schema, name, d);
    resp.context_menu(|ui| {
        if ui.button(format!("{}  Open", icon::ARROW_SQUARE_OUT)).clicked() {
            st.actions.push(Action::OpenObject { conn: conn.to_string(), obj: obj.clone() });
        }
        if kind.has_data() && ui.button(format!("{}  Query in worksheet", icon::FILE_SQL)).clicked() {
            st.actions.push(Action::NewSheet { conn: Some(conn.to_string()), text: format!("SELECT * FROM {q};\n"), path: None });
        }
        if kind == ObjKind::Table && ui.button(format!("{}  Edit table…", icon::PENCIL_SIMPLE)).clicked() {
            st.actions.push(Action::AlterTable { conn: conn.to_string(), schema: schema.to_string(), table: name.to_string() });
        }
        if kind == ObjKind::Table && ui.button(format!("{}  New index…", icon::LIST_NUMBERS)).clicked() {
            st.actions.push(Action::NewObject { conn: conn.to_string(), schema: schema.to_string(), kind: ObjKind::Index, table: Some(name.to_string()) });
        }
        if kind == ObjKind::Table && ui.button(format!("{}  Copy to…", icon::COPY_SIMPLE)).clicked() {
            st.actions.push(Action::CopyTable { conn: conn.to_string(), obj: obj.clone() });
        }
        if kind == ObjKind::Table && ui.button(format!("{}  Import data…", icon::UPLOAD_SIMPLE)).clicked() {
            st.actions.push(Action::Import { conn: conn.to_string(), schema: schema.to_string(), table: Some(name.to_string()) });
        }
        if ui.button(format!("{}  Copy name", icon::COPY)).clicked() {
            ui.ctx().copy_text(name.to_string());
        }
        if ui.button(format!("{}  Copy qualified name", icon::COPY)).clicked() {
            ui.ctx().copy_text(q.clone());
        }
        if d == Dialect::Oracle
            && matches!(kind, ObjKind::Procedure | ObjKind::Function | ObjKind::Package | ObjKind::Trigger)
            && ui.button(format!("{}  Debug…", icon::BUG)).clicked()
        {
            st.actions.push(Action::Debug { conn: conn.to_string(), obj: obj.clone() });
        }
        if d == Dialect::Oracle && kind == ObjKind::Package && ui.button(format!("{}  Run tests (utPLSQL)", icon::FLASK)).clicked() {
            st.actions.push(Action::RunTests { conn: conn.to_string(), target: format!("{schema}.{name}") });
        }
        if d == Dialect::Oracle && kind.is_code(d) && ui.button(format!("{}  Compile", icon::GEAR)).clicked() {
            let what = if kind == ObjKind::Package { "PACKAGE".to_string() } else { kind.oracle().to_string() };
            st.actions.push(Action::RunSql { conn: conn.to_string(), sql: format!("ALTER {what} {q} COMPILE"), refresh: Some((schema.to_string(), kind)) });
        }
        ui.separator();
        if ui.button(RichText::new(format!("{}  Drop…", icon::TRASH)).color(p.err)).clicked() {
            let stmt = drop_sql(d, &obj);
            st.confirm = Some(Confirm {
                title: format!("Drop {}?", kind.oracle().to_lowercase()),
                text: "This runs the statement below. It cannot be undone.".into(),
                code: stmt.clone(),
                buttons: vec![("Drop".into(), Action::RunSql { conn: conn.to_string(), sql: stmt, refresh: Some((schema.to_string(), kind)) }, true)],
            });
        }
    });
    if !open || !expandable {
        return;
    }
    let cols = match columns(st, conn, schema, name) {
        Some(Load::Ready(t)) => Ok((0..t.rows.len()).map(|r| (t.text(r, 0).to_string(), t.text(r, 1).to_string(), t.text(r, 4) == "PK")).collect::<Vec<_>>()),
        Some(Load::Failed(e)) => Err(e.clone()),
        _ => Err(String::new()),
    };
    match cols {
        Ok(cols) => {
            for (c, ty, pk) in cols {
                let glyph = if pk { icon::KEY } else { icon::COLUMNS };
                let (r, _) = row(ui, Id::unique(("col", conn, schema, name, &c)), depth + 1, false, false, glyph, p.muted, &c, &ty, None);
                r.context_menu(|ui| {
                    if ui.button(format!("{}  Copy name", icon::COPY)).clicked() {
                        ui.ctx().copy_text(c.clone());
                    }
                });
            }
        }
        Err(e) if e.is_empty() => spinner_row(ui, depth + 1),
        Err(e) => message(ui, depth + 1, &e, p.err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The row estimates of all three databases come back as (table, number).
    #[test]
    #[ignore]
    fn live_row_estimates() {
        let p = |d, port, service: &str, user: &str, password: &str| crate::db::ConnectParams {
            dialect: Some(d),
            host: "127.0.0.1".into(),
            port,
            service: service.into(),
            user: user.into(),
            password: password.into(),
            ..Default::default()
        };
        let conns = [
            crate::db::oracle::connect(&p(Dialect::Oracle, 1521, "FREEPDB1", "demo", "demo")).unwrap(),
            crate::db::pg::connect(&p(Dialect::Postgres, 5433, "admin", "admin", "admin")).unwrap(),
            crate::db::mysql::connect(&p(Dialect::MySql, 3307, "demo", "demo", "demo")).unwrap(),
        ];
        for mut c in conns {
            let d = c.db.dialect();
            let pg = d == Dialect::Postgres;
            if pg {
                // PostgreSQL has no estimate before the first ANALYZE
                for sql in ["DROP TABLE IF EXISTS hematite_rows", "CREATE TABLE hematite_rows AS SELECT generate_series(1, 7) AS id", "ANALYZE hematite_rows"] {
                    c.db.exec(sql, &[], 1).unwrap();
                }
            }
            let rows = c.db.query(rows_sql(d), &[&c.schema]).unwrap();
            if pg {
                c.db.exec("DROP TABLE hematite_rows", &[], 1).unwrap();
            }
            assert!(!rows.rows.is_empty() && (0..rows.rows.len()).all(|r| rows.text(r, 1).parse::<u64>().is_ok()), "{d:?}: {:?}", rows.rows);
            c.db.query(crate::diagram::keys_sql(d), &[&c.schema]).unwrap();
            c.db.query(crate::diagram::cols_sql(d), &[&c.schema]).unwrap();
        }
    }

    #[test]
    fn short_forms() {
        for (n, s) in [(0, "0"), (999, "999"), (1_000, "1k"), (1_234, "1.2k"), (48_700, "48.7k"), (999_949, "999.9k"), (999_950, "1M"), (3_100_000_000, "3.1G")] {
            assert_eq!(short_count(n), s);
        }
        assert_eq!(short_version(Dialect::Oracle, "Oracle Database 23ai Free Release 23.0.0.0.0 - Develop"), "Oracle 23ai");
        assert_eq!(short_version(Dialect::Postgres, "PostgreSQL 17.2 on x86_64-pc-linux-gnu"), "PostgreSQL 17.2");
        assert_eq!(short_version(Dialect::MySql, "MySQL 8.4.3"), "MySQL 8.4.3");
        assert_eq!(short_version(Dialect::MySql, "11.4.2-MariaDB"), "MariaDB 11.4.2");
    }
}
