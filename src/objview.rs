//! Object viewer tab: table data with editing, columns, constraints and
//! the rest of the catalog, the DDL, and PL/SQL source with compile.

use crate::app::{Action, State, ToastKind, next_id};
use crate::db::{Cell, Col, InfoTab, ObjKind, ObjRef, Outcome, Table, Task};
use crate::editor::Editor;
use crate::grid::{self, Edits, ExportDlg, Grid};
use crate::sql::{self, Dialect};
use crate::theme;
use egui::{Key, Modifiers, RichText};
use egui_phosphor::bold as icon;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
enum VTab {
    Code(usize),
    Data,
    Info(InfoTab),
    Sql,
}

enum Info {
    Loading(Task<Table>),
    Ready(Grid),
    Failed(String),
}

enum Ddl {
    Loading(Task<String>),
    Ready(Editor),
    Failed(String),
}

struct Code {
    title: &'static str,
    body: bool,
    editor: Editor,
    load: Option<Task<String>>,
    loaded: bool,
    compile: Option<Task<Outcome>>,
    /// Source as last loaded or compiled, to restore a MySQL routine.
    orig: String,
    msg: Option<(String, bool)>,
    err_h: f32,
}

#[derive(Default)]
struct Data {
    grid: Option<Grid>,
    load: Option<Task<(Outcome, Vec<String>)>>,
    /// MySQL primary key columns that identify a row.
    keys: Vec<String>,
    fetch: Option<Task<(Vec<Vec<Cell>>, bool)>>,
    fetch_all: bool,
    save: Option<Task<Vec<String>>>,
    filter: String,
    order: String,
    error: Option<String>,
    requested: bool,
}

pub struct ObjectView {
    pub id: u64,
    pub conn: String,
    pub obj: ObjRef,
    d: Dialect,
    tab: VTab,
    infos: HashMap<InfoTab, Info>,
    ddl: Option<Ddl>,
    data: Data,
    code: Vec<Code>,
    export: Option<ExportDlg>,
}

/// A row of a PostgreSQL table as "1234(0,1)". Each partition counts its own ctids, so the partition belongs to it.
pub const PG_ROW_ID: &str = "tableoid::text || ctid::text";

/// Rows can be edited when they have an id: ROWID, tableoid and ctid, or (MySQL) a primary key.
fn editable(d: Dialect, kind: ObjKind, keys: &[String]) -> bool {
    kind == ObjKind::Table && (d != Dialect::MySql || !keys.is_empty())
}

/// SQL expression for a new cell value, with Oracle date conversions.
fn value_expr(col: &Col, v: &Cell, d: Dialect, bind: &str, binds: &mut Vec<(String, Option<String>)>) -> String {
    let Some(v) = v else { return "NULL".into() };
    if d != Dialect::Oracle {
        return sql::literal_in(v, d);
    }
    binds.push((bind.to_string(), Some(v.clone())));
    let ty = col.ty.to_uppercase();
    if ty == "DATE" {
        format!("TO_DATE(:{bind}, 'YYYY-MM-DD HH24:MI:SS')")
    } else if ty.starts_with("TIMESTAMP") && ty.contains("TIME ZONE") {
        format!("TO_TIMESTAMP_TZ(:{bind}, 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM')")
    } else if ty.starts_with("TIMESTAMP") {
        format!("TO_TIMESTAMP(:{bind}, 'YYYY-MM-DD HH24:MI:SS.FF')")
    } else {
        format!(":{bind}")
    }
}

/// A statement, its binds, and whether it must hit exactly one row.
type Edit = (String, Vec<(String, Option<String>)>, bool);

/// DML for the pending edits of a grid whose first (hidden) column is the row
/// id. For MySQL the id is the primary key `keys`, joined with NUL bytes.
pub fn edit_statements(g: &Grid, d: Dialect, target: &str, keys: &[String]) -> Vec<Edit> {
    let Some(e) = g.edits.as_ref() else { return Vec::new() };
    let cols = &g.table.cols;
    let rid = |r: usize| g.table.text(r, 0).to_string();
    let rid_cond = |r: usize, binds: &mut Vec<(String, Option<String>)>| match d {
        Dialect::Oracle => {
            binds.push(("rid".into(), Some(rid(r))));
            "ROWID = :rid".to_string()
        }
        Dialect::Postgres => {
            let id = rid(r);
            let (table, ctid) = id.split_at(id.find('(').unwrap_or(0));
            format!("tableoid = {} AND ctid = {}", sql::literal(table), sql::literal(ctid))
        }
        Dialect::MySql => {
            let id = rid(r);
            let parts: Vec<String> =
                keys.iter().zip(id.split('\0')).map(|(k, v)| format!("{} = {}", sql::ident(k, d), sql::literal_in(v, d))).collect();
            parts.join(" AND ")
        }
    };
    let mut out = Vec::new();
    let mut deleted: Vec<usize> = e.deleted.iter().copied().filter(|r| !e.added.contains(r)).collect();
    deleted.sort_unstable();
    for r in deleted {
        let mut binds = Vec::new();
        let cond = rid_cond(r, &mut binds);
        out.push((format!("DELETE FROM {target} WHERE {cond}"), binds, true));
    }
    let mut changed: Vec<usize> = e.changed.keys().map(|(r, _)| *r).filter(|r| !e.deleted.contains(r) && !e.added.contains(r)).collect();
    changed.sort_unstable();
    changed.dedup();
    for r in changed {
        let mut binds = Vec::new();
        let mut cs: Vec<usize> = e.changed.keys().filter(|(er, _)| *er == r).map(|(_, c)| *c).collect();
        cs.sort_unstable();
        let sets: Vec<String> = cs
            .iter()
            .map(|&c| format!("{} = {}", sql::ident(&cols[c].name, d), value_expr(&cols[c], &e.changed[&(r, c)], d, &format!("v{c}"), &mut binds)))
            .collect();
        let cond = rid_cond(r, &mut binds);
        out.push((format!("UPDATE {target} SET {} WHERE {cond}", sets.join(", ")), binds, true));
    }
    let mut added: Vec<usize> = e.added.iter().copied().filter(|r| !e.deleted.contains(r)).collect();
    added.sort_unstable();
    for r in added {
        let mut binds = Vec::new();
        let filled: Vec<usize> = (1..cols.len()).filter(|&c| g.table.rows[r][c].is_some()).collect();
        let sql = if filled.is_empty() {
            match d {
                Dialect::Postgres => format!("INSERT INTO {target} DEFAULT VALUES"),
                Dialect::MySql => format!("INSERT INTO {target} () VALUES ()"),
                Dialect::Oracle => format!("INSERT INTO {target} ({}) VALUES (DEFAULT)", sql::ident(&cols[1].name, d)),
            }
        } else {
            let names: Vec<String> = filled.iter().map(|&c| sql::ident(&cols[c].name, d)).collect();
            let vals: Vec<String> =
                filled.iter().map(|&c| value_expr(&cols[c], &g.table.rows[r][c], d, &format!("v{c}"), &mut binds)).collect();
            format!("INSERT INTO {target} ({}) VALUES ({})", names.join(", "), vals.join(", "))
        };
        out.push((sql, binds, false));
    }
    out
}

/// Run the statements from [`edit_statements`], all of them or none: with `commit` as a
/// transaction of their own, else as a part of the open one.
pub fn apply_edits(db: &mut dyn crate::db::Db, stmts: &[Edit], commit: bool) -> crate::db::R<Vec<String>> {
    if commit {
        db.set_autocommit(false);
    } else {
        db.exec("SAVEPOINT hematite_edits", &[], 1)?;
    }
    let r = run_edits(db, stmts);
    let end = match (r.is_ok(), commit) {
        (true, true) => db.commit(),
        (false, true) => db.rollback(),
        (true, false) => Ok(()),
        (false, false) => db.exec("ROLLBACK TO SAVEPOINT hematite_edits", &[], 1).map(|_| ()),
    };
    if commit {
        db.set_autocommit(true);
    }
    r.and_then(|msgs| end.map(|()| msgs))
}

/// An UPDATE or DELETE that does not hit exactly one row stops with an error.
fn run_edits(db: &mut dyn crate::db::Db, stmts: &[Edit]) -> crate::db::R<Vec<String>> {
    let mut msgs = Vec::new();
    for (i, (sql, binds, exact)) in stmts.iter().enumerate() {
        match db.exec(sql, binds, 1)? {
            Outcome::Count { n, .. } if *exact && n != 1 => {
                return Err(crate::db::DbError::new(format!(
                    "Change {} touched {n} rows instead of 1; the row was changed or deleted by someone else. Refresh and try again.",
                    i + 1
                )));
            }
            Outcome::Count { n, verb } => msgs.push(sql::rows_message(n, verb)),
            _ => msgs.push(String::new()),
        }
    }
    Ok(msgs)
}

impl ObjectView {
    pub fn new(conn: String, obj: ObjRef, d: Dialect) -> ObjectView {
        let id = next_id();
        let mut code = Vec::new();
        if obj.kind.is_code(d) {
            let spec = if obj.kind.has_body() && d == Dialect::Oracle { "Specification" } else { "Code" };
            code.push(Code::new(id, spec, false));
            if obj.kind.has_body() && d == Dialect::Oracle {
                code.push(Code::new(id, "Body", true));
            }
        }
        let tab = if !code.is_empty() {
            VTab::Code(0)
        } else if obj.kind.has_data() {
            VTab::Data
        } else {
            VTab::Info(InfoTab::Details)
        };
        ObjectView { id, conn, obj, d, tab, infos: HashMap::new(), ddl: None, data: Data::default(), code, export: None }
    }

    pub fn show_sql(&mut self) {
        self.tab = VTab::Sql;
    }

    fn target(&self) -> String {
        sql::qualified(&self.obj.schema, &self.obj.name, self.d)
    }

    fn load_data(&mut self, st: &mut State) {
        let Some(s) = st.main(&self.conn) else {
            st.connect(&self.conn);
            return;
        };
        let (d, obj, target) = (self.d, self.obj.clone(), self.target());
        let (filter, order) = (self.data.filter.trim().to_string(), self.data.order.trim().to_string());
        let n = st.store.settings.fetch_size;
        self.data.load = Some(s.run(&st.ctx, move |db| {
            // MySQL rows are found again by primary key
            let mut keys = Vec::new();
            if d == Dialect::MySql && obj.kind == ObjKind::Table {
                let cols = db.info(&obj, InfoTab::Columns)?;
                keys = (0..cols.rows.len()).filter(|&r| cols.text(r, 4) == "PK").map(|r| cols.text(r, 0).to_string()).collect();
            }
            let rid = match d {
                Dialect::Oracle => "ROWID AS \"ROWID$\", t.*".to_string(),
                Dialect::Postgres => format!("{PG_ROW_ID} AS \"ctid$\", t.*"),
                Dialect::MySql => {
                    let k: Vec<String> = keys.iter().map(|k| format!("t.{}", sql::ident(k, d))).collect();
                    format!("CONCAT_WS(CHAR(0 USING utf8mb4), {}) AS `key$`, t.*", k.join(", "))
                }
            };
            let cols = if editable(d, obj.kind, &keys) { rid.as_str() } else { "t.*" };
            let mut sql = format!("SELECT {cols} FROM {target} t");
            if !filter.is_empty() {
                sql.push_str(&format!(" WHERE {filter}"));
            }
            if !order.is_empty() {
                sql.push_str(&format!(" ORDER BY {order}"));
            }
            Ok((db.exec(&sql, &[], n)?, keys))
        }));
        self.data.requested = true;
        self.data.error = None;
        // a page still on its way belongs to the old rows, whose cursor this query takes
        (self.data.fetch, self.data.fetch_all) = (None, false);
        if let Some(g) = self.data.grid.as_mut().filter(|g| g.more) {
            (g.more, g.cut, g.fetching) = (false, true, false);
        }
    }

    fn poll(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        // data
        if let Some(r) = self.data.load.as_mut().and_then(|t| t.poll()) {
            self.data.load = None;
            match r {
                Ok((Outcome::Rows { table, more, tag }, keys)) => {
                    let mut g = Grid::new(table, more, tag);
                    (g.target, g.dialect, g.can_export) = (self.target(), self.d, true);
                    self.data.keys = keys;
                    if editable(self.d, self.obj.kind, &self.data.keys) {
                        g.hidden = 1;
                        g.edits = Some(Edits::default());
                    }
                    self.data.grid = Some(g);
                }
                Ok(_) => self.data.error = Some("The query returned no rows.".into()),
                Err(e) => self.data.error = Some(e.msg),
            }
        }
        if let Some(r) = self.data.fetch.as_mut().and_then(|t| t.poll()) {
            self.data.fetch = None;
            if let Some(g) = self.data.grid.as_mut() {
                match r {
                    Ok((rows, more)) => {
                        g.append(rows, more);
                        if more && self.data.fetch_all && let Some(s) = st.main(&self.conn) {
                            let tag = g.tag;
                            g.fetching = true;
                            self.data.fetch = Some(s.run(&ctx, move |db| db.fetch(tag, 5000)));
                        } else {
                            self.data.fetch_all = false;
                        }
                    }
                    Err(e) => {
                        g.fetching = false;
                        (g.more, g.cut) = (false, true);
                        st.toast(e.msg, ToastKind::Error);
                    }
                }
            }
        }
        if let Some(r) = self.data.save.as_mut().and_then(|t| t.poll()) {
            self.data.save = None;
            match r {
                Ok(msgs) => {
                    let saved = st.conns.get(&self.conn).is_some_and(|l| l.commits_itself());
                    if !saved {
                        st.live(&self.conn).tx_add(Some(msgs.len() as u64));
                    }
                    let note = if saved { "" } else { " Not committed yet." };
                    st.toast(format!("{} saved.{note}", sql::count(msgs.len(), "change")), ToastKind::Info);
                    if let Some(g) = self.data.grid.as_mut() {
                        g.settle();
                    }
                    self.load_data(st);
                }
                Err(e) => st.toast(format!("Saving failed: {}", e.msg), ToastKind::Error),
            }
        }
        // catalog tabs
        for info in self.infos.values_mut() {
            if let Info::Loading(t) = info
                && let Some(r) = t.poll()
            {
                *info = match r {
                    Ok(table) => Info::Ready(Grid::new(table.with_numbers(), false, 0)),
                    Err(e) => Info::Failed(e.msg),
                };
            }
        }
        if let Some(Ddl::Loading(t)) = self.ddl.as_mut()
            && let Some(r) = t.poll()
        {
            self.ddl = Some(match r {
                Ok(text) => Ddl::Ready(Editor::new(egui::Id::unique(("ddl", self.id)), text)),
                Err(e) => Ddl::Failed(e.msg),
            });
        }
        for c in &mut self.code {
            if let Some(r) = c.load.as_mut().and_then(|t| t.poll()) {
                c.load = None;
                c.loaded = true;
                match r {
                    Ok(text) if text.is_empty() && c.body => {
                        c.editor.text = format!(
                            "CREATE OR REPLACE {} BODY {} AS\nEND;\n/\n",
                            self.obj.kind.oracle(),
                            sql::qualified(&self.obj.schema, &self.obj.name, self.d)
                        );
                        c.orig = c.editor.text.clone();
                    }
                    Ok(text) => {
                        c.orig = text.clone();
                        c.editor.text = text;
                    }
                    Err(e) => c.msg = Some((e.msg, false)),
                }
            }
            if let Some(r) = c.compile.as_mut().and_then(|t| t.poll()) {
                c.compile = None;
                c.msg = Some(match r {
                    Ok(Outcome::Done(m)) => {
                        // with errors too: the server keeps the text
                        c.orig = c.editor.text.clone();
                        let ok = !m.contains("with errors");
                        (m, ok)
                    }
                    Ok(_) => ("Done.".into(), true),
                    Err(e) => (e.msg, false),
                });
                // every line USER_ERRORS lists ("12/5  PLS-00201: ...")
                c.editor.error_lines = match &c.msg {
                    Some((m, false)) if m.contains("LINE/COL") => {
                        m.lines()
                            .skip(3)
                            .filter_map(|l| {
                                let (pos, msg) = l.trim().split_once(char::is_whitespace)?;
                                let line = pos.split('/').next()?.parse::<usize>().ok()?;
                                Some((line.saturating_sub(1), msg.trim().to_string()))
                            })
                            .collect()
                    }
                    _ => Vec::new(),
                };
                self.infos.remove(&InfoTab::Errors);
                st.live(&self.conn).tree.invalidate();
            }
        }
    }

    fn ensure_loaded(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        let obj = self.obj.clone();
        match self.tab {
            VTab::Data => {
                if !self.data.requested && st.main(&self.conn).is_some() {
                    self.load_data(st);
                }
            }
            VTab::Info(tab) => {
                if !self.infos.contains_key(&tab)
                    && let Some(s) = st.meta(&self.conn)
                {
                    self.infos.insert(tab, Info::Loading(s.run(&ctx, move |db| db.info(&obj, tab))));
                }
            }
            VTab::Sql => {
                if self.ddl.is_none()
                    && let Some(s) = st.meta(&self.conn)
                {
                    self.ddl = Some(Ddl::Loading(s.run(&ctx, move |db| db.ddl(&obj))));
                }
            }
            VTab::Code(i) => {
                if let Some(c) = self.code.get_mut(i)
                    && !c.loaded
                    && c.load.is_none()
                    && let Some(s) = st.meta(&self.conn)
                {
                    let body = c.body;
                    c.load = Some(s.run(&ctx, move |db| db.source(&obj, body)));
                }
            }
        }
    }

    /// Changed rows or code that only this tab has.
    pub fn unsaved(&self) -> bool {
        self.data.grid.as_ref().is_some_and(Grid::unsaved) || self.code.iter().any(|c| c.loaded && c.editor.text != c.orig)
    }

    fn refresh(&mut self, st: &mut State) {
        if self.unsaved() {
            st.toast("This tab has changes that are not saved. Save or undo them first.", ToastKind::Error);
            return;
        }
        self.infos.clear();
        self.ddl = None;
        for c in &mut self.code {
            c.loaded = false;
        }
        if self.data.requested {
            self.load_data(st);
        }
    }

    fn tabs(&self, st: &State) -> Vec<(VTab, String)> {
        let mut v: Vec<(VTab, String)> =
            self.code.iter().enumerate().map(|(i, c)| (VTab::Code(i), format!("{}  {}", icon::CODE, c.title))).collect();
        if self.obj.kind.has_data() {
            v.push((VTab::Data, format!("{}  Data", icon::ROWS)));
        }
        let kinds: &[InfoTab] = match st.main(&self.conn) {
            Some(_) => match (self.d, self.obj.kind) {
                (Dialect::Oracle, k) => match k {
                    ObjKind::Table => &[InfoTab::Columns, InfoTab::Constraints, InfoTab::Indexes, InfoTab::Triggers, InfoTab::Grants, InfoTab::Dependencies, InfoTab::Details],
                    ObjKind::View => &[InfoTab::Columns, InfoTab::Grants, InfoTab::Dependencies, InfoTab::Errors, InfoTab::Details],
                    ObjKind::MView => &[InfoTab::Columns, InfoTab::Indexes, InfoTab::Details],
                    ObjKind::Procedure | ObjKind::Function | ObjKind::Package | ObjKind::Trigger | ObjKind::Type => {
                        &[InfoTab::Errors, InfoTab::Dependencies, InfoTab::Grants, InfoTab::Details]
                    }
                    _ => &[InfoTab::Details],
                },
                (Dialect::MySql, k) => match k {
                    ObjKind::Table => &[InfoTab::Columns, InfoTab::Constraints, InfoTab::Indexes, InfoTab::Triggers, InfoTab::Grants, InfoTab::Details],
                    ObjKind::View => &[InfoTab::Columns, InfoTab::Grants, InfoTab::Dependencies, InfoTab::Details],
                    _ => &[InfoTab::Details],
                },
                (Dialect::Postgres, k) => match k {
                    ObjKind::Table => &[InfoTab::Columns, InfoTab::Constraints, InfoTab::Indexes, InfoTab::Triggers, InfoTab::Grants, InfoTab::Details],
                    ObjKind::View | ObjKind::MView => &[InfoTab::Columns, InfoTab::Grants, InfoTab::Details],
                    _ => &[InfoTab::Details],
                },
            },
            None => &[],
        };
        v.extend(kinds.iter().map(|t| (VTab::Info(*t), t.label().to_string())));
        if self.code.is_empty() {
            v.push((VTab::Sql, format!("{}  SQL", icon::FILE_SQL)));
        }
        v
    }

    fn data_ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        let can_edit = editable(self.d, self.obj.kind, &self.data.keys);
        let mut apply = false;
        let mut save = false;
        // beside a wide sidebar, icons alone keep it to one row
        let short = ui.available_width() < 1240.0;
        let label = |icon: &str, text: &str| if short { icon.to_string() } else { format!("{icon}  {text}") };
        let width = |full: f32| if short { full * 0.7 } else { full };
        ui.horizontal_wrapped(|ui| {
            // a label that wraps as text would sit at the top of its row
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.label(RichText::new("WHERE").monospace().color(p.muted));
            let r = ui.add(crate::theme::line_edit(&mut self.data.filter).hint_text("filter, e.g. id > 10").desired_width(width(165.0)).font(egui::TextStyle::Monospace));
            apply |= theme::submitted(ui, &r);
            ui.label(RichText::new("ORDER BY").monospace().color(p.muted));
            let r = ui.add(crate::theme::line_edit(&mut self.data.order).hint_text("e.g. 1 DESC").desired_width(width(95.0)).font(egui::TextStyle::Monospace));
            apply |= theme::submitted(ui, &r);
            if ui.button(label(icon::FUNNEL, "Apply")).on_hover_text("Apply: run the query again (Enter)").clicked() {
                apply = true;
            }
            if self.data.load.is_some() || self.data.save.is_some() {
                theme::spinner(ui);
            }
            if let Some(g) = self.data.grid.as_mut() {
                if can_edit {
                    ui.separator();
                    let dirty = g.unsaved();
                    if ui.button(icon::PLUS).on_hover_text("Add row").clicked() {
                        g.add_row();
                    }
                    if ui.button(icon::MINUS).on_hover_text("Delete or restore selected rows").clicked() {
                        g.delete_selected();
                    }
                    let save_btn = if dirty {
                        egui::Button::new(RichText::new(label(icon::FLOPPY_DISK, "Save")).color(p.on_accent)).fill(p.accent)
                    } else {
                        egui::Button::new(label(icon::FLOPPY_DISK, "Save"))
                    };
                    if ui.add_enabled(dirty && self.data.save.is_none(), save_btn).on_hover_text("Save: write the changes (Ctrl+S)").clicked() {
                        save = true;
                    }
                    if ui.add_enabled(dirty, egui::Button::new("Revert")).clicked() {
                        g.revert();
                    }
                }
                let pending = st.conns.get(&self.conn).is_some_and(|l| l.tx_pending);
                if pending {
                    ui.separator();
                    if ui.button(RichText::new(label(icon::CHECK, "Commit")).color(p.warn)).on_hover_text("Commit").clicked() {
                        st.end_tx_now(&self.conn, true);
                    }
                    if ui.button(label(icon::ARROW_COUNTER_CLOCKWISE, "Rollback")).on_hover_text("Rollback").clicked() {
                        st.end_tx_now(&self.conn, false);
                        apply = true;
                    }
                }
                ui.separator();
                ui.add(crate::theme::line_edit(&mut g.filter).hint_text(format!("{}  Find in rows", icon::MAGNIFYING_GLASS)).desired_width(width(115.0)));
                ui.label(RichText::new(g.row_count_label()).color(p.muted));
                if g.more && ui.add_enabled(self.data.fetch.is_none(), egui::Button::new("Fetch all")).clicked() {
                    self.data.fetch_all = true;
                    if let Some(s) = st.main(&self.conn) {
                        let tag = g.tag;
                        g.fetching = true;
                        self.data.fetch = Some(s.run(&st.ctx, move |db| db.fetch(tag, 5000)));
                    }
                }
                if ui.button(icon::EXPORT).on_hover_text("Export").clicked() {
                    self.export = Some(ExportDlg::default());
                }
            }
        });
        if st.active == Some(self.id) && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) {
            save = true;
        }
        if apply {
            if self.data.grid.as_ref().is_some_and(Grid::unsaved) {
                st.toast("Save or revert your changes first.", ToastKind::Error);
            } else {
                self.load_data(st);
            }
        }
        if save
            && self.data.save.is_none()
            && let Some(s) = st.main(&self.conn)
            && let target = self.target()
            && let Some(g) = self.data.grid.as_mut()
        {
            g.commit_editing();
            let stmts = edit_statements(g, self.d, &target, &self.data.keys);
            if !stmts.is_empty() {
                let commit = st.conns.get(&self.conn).is_some_and(|l| l.commits_itself());
                self.data.save = Some(s.run(&st.ctx, move |db| apply_edits(db, &stmts, commit)));
            }
        }
        ui.separator();
        if let Some(e) = &self.data.error {
            ui.label(RichText::new(format!("{}  {e}", icon::WARNING_CIRCLE)).color(p.err));
        }
        let null = st.store.settings.null_text.clone();
        let font = st.store.settings.editor_font - 1.0;
        if let Some(g) = self.data.grid.as_mut() {
            match g.show(ui, &null, font) {
                Some(grid::Action::FetchMore) => {
                    if self.data.fetch.is_none()
                        && let Some(s) = st.main(&self.conn)
                    {
                        let tag = g.tag;
                        let n = st.store.settings.fetch_size;
                        g.fetching = true;
                        self.data.fetch = Some(s.run(&st.ctx, move |db| db.fetch(tag, n)));
                    }
                }
                Some(grid::Action::Export) => self.export = Some(ExportDlg::default()),
                None => {}
            }
        }
    }

    fn code_ui(&mut self, ui: &mut egui::Ui, st: &mut State, i: usize) {
        let p = theme::of(ui);
        let d = self.d;
        let mut compile = false;
        let debug = (d == Dialect::Oracle).then(|| crate::app::Action::Debug { conn: self.conn.clone(), obj: self.obj.clone() });
        let Some(c) = self.code.get_mut(i) else { return };
        ui.horizontal(|ui| {
            let label = if d == Dialect::Oracle { "Compile" } else { "Run" };
            if ui.add_enabled(c.compile.is_none() && c.loaded, egui::Button::new(RichText::new(format!("{}  {label}", icon::GEAR)).color(p.on_accent)).fill(p.accent))
                .on_hover_text("Ctrl+S")
                .clicked()
            {
                compile = true;
            }
            if let Some(a) = debug
                && ui.button(format!("{}  Debug", icon::BUG)).on_hover_text("Open the debugger for this unit").clicked()
            {
                st.actions.push(a);
            }
            if c.load.is_some() || c.compile.is_some() {
                theme::spinner(ui);
            }
            if let Some((m, ok)) = &c.msg {
                let (g, color) = if *ok { (icon::CHECK_CIRCLE, p.ok) } else { (icon::WARNING_CIRCLE, p.err) };
                ui.label(RichText::new(format!("{g}  {}", m.lines().next().unwrap_or(""))).color(color)).on_hover_text(m);
            }
        });
        if st.active == Some(self.id) && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) {
            compile = true;
        }
        let ctx = st.ctx.clone();
        if compile
            && c.loaded
            && c.compile.is_none()
            && let Some(s) = st.meta(&self.conn)
        {
            let text = c.editor.text.clone();
            let statement = |text: &str| {
                if d == Dialect::MySql && !text.to_uppercase().contains("DELIMITER") {
                    // the server takes a routine with its inner ';' as one statement
                    text.trim().trim_end_matches(';').to_string()
                } else {
                    sql::split(text, d).first().map(|s| s.text(text).to_string()).unwrap_or_default()
                }
            };
            let sql = statement(&text);
            c.msg = None;
            let replace = (d == Dialect::MySql).then(|| {
                let drop = format!("DROP {} IF EXISTS {}", self.obj.kind.oracle(), sql::qualified(&self.obj.schema, &self.obj.name, d));
                (drop, statement(&c.orig))
            });
            c.compile = Some(s.run(&ctx, move |db| match replace {
                // MySQL has no CREATE OR REPLACE for routines: drop, create, and put the old one back on failure
                Some((drop, orig)) => {
                    db.exec(&drop, &[], 1)?;
                    db.exec(&sql, &[], 1).map_err(|mut e| {
                        if let Err(r) = db.exec(&orig, &[], 1) {
                            e.msg = format!("{}\nThe old version could not be put back: {}. Keep this tab open, its code is only here.", e.msg, r.msg);
                        }
                        e
                    })
                }
                None => db.exec(&sql, &[], 1),
            }));
        }
        let font = st.store.settings.editor_font;
        let errors: Vec<String> = match &c.msg {
            Some((m, false)) if m.contains("LINE/COL") => m.lines().skip(3).map(str::to_string).collect(),
            _ => Vec::new(),
        };
        if errors.is_empty() {
            c.editor.show(ui, d, font);
            return;
        }
        let (top, bottom) = theme::vsplit(ui, egui::Id::unique(("code_split", self.id, i)), &mut c.err_h);
        ui.scope_builder(egui::UiBuilder::new().max_rect(bottom), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for line in &errors {
                    let r = ui.add(egui::Label::new(RichText::new(line).monospace().color(p.err)).sense(egui::Sense::click()));
                    if r.on_hover_text("Go to line").clicked()
                        && let Some(l) = line.split('/').next().and_then(|l| l.trim().parse::<usize>().ok())
                    {
                        let byte = c.editor.text.split_inclusive('\n').take(l.saturating_sub(1)).map(str::len).sum();
                        c.editor.select_bytes(byte, byte);
                        c.editor.focus();
                    }
                }
            });
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(top), |ui| {
            c.editor.show(ui, d, font);
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        self.poll(st);
        if st.main(&self.conn).is_none() && !st.is_connecting(&self.conn) && !st.awaiting_password(&self.conn) {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(format!("{} is not connected.", st.conn_name(&self.conn))).color(p.muted));
                if theme::primary(ui, format!("{}  Connect", icon::PLUG)).clicked() {
                    st.connect(&self.conn);
                }
            });
            return;
        }
        self.ensure_loaded(st);
        let pad = egui::Margin { left: theme::CONTENT_PAD, right: theme::CONTENT_PAD, top: 10, bottom: 4 };
        egui::Frame::new().inner_margin(pad).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(crate::tree::kind_icon(self.obj.kind)).size(20.0).color(p.accent));
                ui.vertical(|ui| {
                    ui.label(RichText::new(&self.obj.name).font(theme::semibold(17.0)));
                    ui.label(
                        RichText::new(format!("{} in {} · {}", self.obj.kind.oracle().to_lowercase(), self.obj.schema, st.conn_name(&self.conn)))
                            .color(p.muted),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(icon::ARROWS_CLOCKWISE).on_hover_text("Refresh").clicked() {
                        self.refresh(st);
                    }
                    let text = if self.obj.kind.has_data() {
                        format!("SELECT * FROM {};\n", self.target())
                    } else if let Some(Ddl::Ready(e)) = &self.ddl {
                        e.text.clone()
                    } else if let Some(c) = self.code.first() {
                        c.editor.text.clone()
                    } else {
                        String::new()
                    };
                    if ui.button(format!("{}  Open in worksheet", icon::FILE_SQL)).clicked() {
                        st.actions.push(Action::NewSheet { conn: Some(self.conn.clone()), text, path: None });
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (t, label) in self.tabs(st) {
                    ui.selectable_value(&mut self.tab, t, label);
                }
            });
        });
        ui.separator();
        egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 4)).show(ui, |ui| match self.tab {
            VTab::Data => self.data_ui(ui, st),
            VTab::Code(i) => self.code_ui(ui, st, i),
            VTab::Info(t) => match self.infos.get_mut(&t) {
                Some(Info::Ready(g)) if g.table.rows.is_empty() => {
                    ui.label(RichText::new(format!("No {}.", t.label().to_lowercase())).color(p.muted));
                }
                Some(Info::Ready(g)) => {
                    let null = st.store.settings.null_text.clone();
                    g.show(ui, &null, st.store.settings.editor_font - 1.0);
                }
                Some(Info::Failed(e)) => {
                    ui.label(RichText::new(e.as_str()).color(p.err));
                }
                _ => {
                    theme::spinner(ui);
                }
            },
            VTab::Sql => match self.ddl.as_mut() {
                Some(Ddl::Ready(e)) => {
                    e.show(ui, self.d, st.store.settings.editor_font);
                }
                Some(Ddl::Failed(e)) => {
                    ui.label(RichText::new(e.as_str()).color(p.err));
                }
                _ => {
                    theme::spinner(ui);
                }
            },
        });
        let target = self.target();
        if let Some(dlg) = self.export.as_mut()
            && let Some(g) = self.data.grid.as_ref()
        {
            if dlg.ui(ui.ctx(), g, &target, self.d).finish(st) {
                self.export = None;
            }
        }
    }
}

impl Code {
    fn new(id: u64, title: &'static str, body: bool) -> Code {
        Code {
            title,
            body,
            editor: Editor::new(egui::Id::unique(("code", id, body)), String::new()),
            load: None,
            loaded: false,
            compile: None,
            orig: String::new(),
            msg: None,
            err_h: 120.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_become_dml() {
        let col = |n: &str, ty: &str| Col { name: n.into(), ty: ty.into(), numeric: ty.starts_with("NUMBER") };
        let table = Table {
            cols: vec![col("ROWID$", "ROWID"), col("ID", "NUMBER"), col("NAME", "VARCHAR2(20)"), col("D", "DATE")],
            rows: vec![
                vec![Some("AAA".into()), Some("1".into()), Some("a".into()), None],
                vec![Some("AAB".into()), Some("2".into()), Some("b".into()), None],
            ],
        };
        let mut g = Grid::new(table, false, 0);
        g.hidden = 1;
        g.edits = Some(Edits::default());
        let e = g.edits.as_mut().unwrap();
        e.changed.insert((0, 2), Some("x".into()));
        e.changed.insert((0, 3), Some("2026-01-02 00:00:00".into()));
        e.deleted.insert(1);
        g.add_row();
        let r = g.table.rows.len() - 1;
        g.table.rows[r][1] = Some("3".into());
        let stmts = edit_statements(&g, Dialect::Oracle, "SCOTT.T", &[]);
        assert_eq!(stmts[0].0, "DELETE FROM SCOTT.T WHERE ROWID = :rid");
        assert_eq!(stmts[1].0, "UPDATE SCOTT.T SET NAME = :v2, D = TO_DATE(:v3, 'YYYY-MM-DD HH24:MI:SS') WHERE ROWID = :rid");
        assert_eq!(stmts[1].1.last().unwrap(), &("rid".to_string(), Some("AAA".to_string())));
        assert_eq!(stmts[2].0, "INSERT INTO SCOTT.T (ID) VALUES (:v1)");
        g.table.rows[0][0] = Some("16384(0,1)".into());
        let pg = edit_statements(&g, Dialect::Postgres, "public.t", &[]);
        assert_eq!(pg[1].0, "UPDATE public.t SET \"NAME\" = 'x', \"D\" = '2026-01-02 00:00:00' WHERE tableoid = '16384' AND ctid = '(0,1)'");
        g.table.rows[0][0] = Some("1\0a\\b".into());
        let my = edit_statements(&g, Dialect::MySql, "db.t", &["ID".into(), "NAME".into()]);
        assert_eq!(my[1].0, "UPDATE db.t SET NAME = 'x', D = '2026-01-02 00:00:00' WHERE ID = '1' AND NAME = 'a\\\\b'");
        assert_eq!(my[2].0, "INSERT INTO db.t (ID) VALUES ('3')");
    }
}
