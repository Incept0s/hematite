//! Schema compare: tables (by column), views, indexes and code of two
//! schemas on the same kind of database, and a script that makes the target
//! match the source. Drops come out commented.

use crate::app::{Action, State};
use crate::db::{Db, ObjKind, ObjRef, R, Task};
use crate::ddl::ColDef;
use crate::sql::{self, Dialect};
use crate::theme;
use egui::RichText;
use egui_phosphor::bold as icon;
use std::collections::BTreeMap;

const SCHEMA: &str = "\u{1}SCHEMA\u{1}";

fn cols_sql(d: Dialect) -> &'static str {
    match d {
        Dialect::Oracle => {
            "SELECT c.table_name, c.column_name, c.data_type || CASE \
               WHEN c.data_type IN ('VARCHAR2', 'NVARCHAR2', 'CHAR', 'NCHAR') THEN '(' || c.char_length || DECODE(c.char_used, 'C', ' CHAR', '') || ')' \
               WHEN c.data_type = 'RAW' THEN '(' || c.data_length || ')' \
               WHEN c.data_type = 'NUMBER' AND c.data_precision IS NOT NULL THEN '(' || c.data_precision || DECODE(c.data_scale, 0, '', ',' || c.data_scale) || ')' END, \
             c.nullable, c.data_default FROM all_tab_columns c JOIN all_tables t ON t.owner = c.owner AND t.table_name = c.table_name \
             WHERE c.owner = :1 ORDER BY c.table_name, c.column_id"
        }
        Dialect::Postgres => {
            "SELECT c.relname, a.attname, format_type(a.atttypid, a.atttypmod), CASE WHEN a.attnotnull THEN 'N' ELSE 'Y' END, \
             pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') AND a.attnum > 0 AND NOT a.attisdropped ORDER BY c.relname, a.attnum"
        }
        Dialect::MySql => {
            "SELECT c.TABLE_NAME, c.COLUMN_NAME, c.COLUMN_TYPE, IF(c.IS_NULLABLE = 'YES', 'Y', 'N'), c.COLUMN_DEFAULT \
             FROM information_schema.COLUMNS c JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
             WHERE c.TABLE_SCHEMA = ? AND t.TABLE_TYPE = 'BASE TABLE' ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION"
        }
    }
}

fn kinds(d: Dialect) -> &'static [ObjKind] {
    use ObjKind::*;
    match d {
        Dialect::Oracle => &[View, Index, Sequence, Procedure, Function, Package, Trigger, Type],
        Dialect::Postgres => &[View, Index, Sequence, Function, Procedure, Trigger],
        // MySQL's SHOW CREATE TABLE carries the indexes
        Dialect::MySql => &[View, Procedure, Function, Trigger],
    }
}

/// What one schema holds; schema names in DDL are replaced by a marker.
#[derive(Default)]
pub struct Snapshot {
    tables: BTreeMap<String, (Vec<ColDef>, String)>,
    objects: BTreeMap<(String, String), String>,
}

/// DDL with the schema qualifier replaced by [`SCHEMA`], in its quoted and plain forms.
fn unqualify(ddl: &str, schema: &str, d: Dialect) -> String {
    let mut s = ddl.to_string();
    for q in [format!("\"{schema}\"."), format!("`{schema}`."), format!("{}.", sql::ident(schema, d)), format!("{schema}.")] {
        s = s.replace(&q, SCHEMA);
    }
    s
}

/// The same text up to whitespace, trailing terminators, and whether Oracle
/// has statistics for an index.
fn same(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").replace(" COMPUTE STATISTICS", "").trim_end_matches([';', '/', ' ']).to_string();
    norm(a) == norm(b)
}

/// Runs on the session thread.
pub fn snapshot(db: &mut dyn Db, schema: &str) -> R<Snapshot> {
    let d = db.dialect();
    let mut snap = Snapshot::default();
    let cols = db.query(cols_sql(d), &[schema])?;
    for r in 0..cols.rows.len() {
        let col = ColDef {
            name: cols.text(r, 1).into(),
            ty: cols.text(r, 2).into(),
            nullable: cols.text(r, 3) != "N",
            default: cols.text(r, 4).trim().into(),
            pk: false,
        };
        snap.tables.entry(cols.text(r, 0).to_string()).or_default().0.push(col);
    }
    for (name, (_, ddl)) in snap.tables.iter_mut() {
        let text = if d == Dialect::Oracle {
            // the table alone: its indexes and triggers are items of their own
            db.query("SELECT DBMS_METADATA.GET_DDL('TABLE', :1, :2) FROM dual", &[name, schema])?.text(0, 0).to_string()
        } else {
            db.ddl(&ObjRef { kind: ObjKind::Table, schema: schema.into(), name: name.clone() }).unwrap_or_default()
        };
        *ddl = unqualify(&text, schema, d);
    }
    // indexes behind primary and unique keys come with their table
    let implied = match d {
        Dialect::Oracle => db.query("SELECT index_name FROM all_constraints WHERE owner = :1 AND index_name IS NOT NULL", &[schema])?.first_col(),
        Dialect::Postgres => db
            .query("SELECT c.conname FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace WHERE n.nspname = $1 AND c.contype IN ('p', 'u', 'x')", &[schema])?
            .first_col(),
        Dialect::MySql => Vec::new(),
    };
    for &kind in kinds(d) {
        for (name, _) in db.objects(schema, kind)? {
            if kind == ObjKind::Index && implied.contains(&name) {
                continue;
            }
            let obj = ObjRef { kind, schema: schema.into(), name: name.clone() };
            let mut text = if kind.is_code(d) { db.source(&obj, false) } else { db.ddl(&obj) }.unwrap_or_default();
            if d == Dialect::Oracle && kind.has_body() {
                let body = db.source(&obj, true).unwrap_or_default();
                if !body.trim().is_empty() {
                    text = format!("{}\n/\n{}", text.trim_end().trim_end_matches('/'), body);
                }
            }
            snap.objects.insert((kind.oracle().to_string(), name), unqualify(&text, schema, d));
        }
    }
    Ok(snap)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Status {
    OnlySource,
    OnlyTarget,
    Different,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::OnlySource => "missing in target",
            Status::OnlyTarget => "only in target",
            Status::Different => "different",
        }
    }
}

pub struct Item {
    pub kind: String,
    pub name: String,
    pub status: Status,
    /// Source and target DDL (with the target's schema), for the side-by-side view.
    pub left: String,
    pub right: String,
    pub script: Vec<String>,
}

/// Differences that make `target` (schema `tschema`) look like `source`.
pub fn compare(source: &Snapshot, target: &Snapshot, tschema: &str, d: Dialect) -> Vec<Item> {
    // DBMS_METADATA output starts with a line break and indentation
    let qual = |s: &str| s.trim().replace(SCHEMA, &format!("{}.", sql::ident(tschema, d)));
    let mut out = Vec::new();
    for (name, (cols, ddl)) in &source.tables {
        match target.tables.get(name) {
            None => out.push(Item { kind: "TABLE".into(), name: name.clone(), status: Status::OnlySource, left: qual(ddl), right: String::new(), script: vec![qual(ddl)] }),
            Some((tcols, tddl)) => {
                let t = sql::qualified(tschema, name, d);
                let mut script = Vec::new();
                for c in cols {
                    match tcols.iter().find(|o| o.name == c.name) {
                        None => script.extend(crate::ddl::alter(&t, std::slice::from_ref(c), &[], d)),
                        Some(o) => script.extend(crate::ddl::alter(&t, std::slice::from_ref(c), std::slice::from_ref(o), d)),
                    }
                }
                for o in tcols.iter().filter(|o| !cols.iter().any(|c| c.name == o.name)) {
                    script.push(format!("-- ALTER TABLE {t} DROP COLUMN {}", sql::ident(&o.name, d)));
                }
                if !script.is_empty() {
                    out.push(Item { kind: "TABLE".into(), name: name.clone(), status: Status::Different, left: qual(ddl), right: qual(tddl), script });
                }
            }
        }
    }
    for (name, (_, ddl)) in target.tables.iter().filter(|(n, _)| !source.tables.contains_key(*n)) {
        out.push(Item {
            kind: "TABLE".into(),
            name: name.clone(),
            status: Status::OnlyTarget,
            left: String::new(),
            right: qual(ddl),
            script: vec![format!("-- DROP TABLE {}", sql::qualified(tschema, name, d))],
        });
    }
    // PostgreSQL table DDL creates the table's indexes too
    let new_tables: Vec<&String> = source.tables.keys().filter(|n| !target.tables.contains_key(*n)).collect();
    for ((kind, name), ddl) in &source.objects {
        if d == Dialect::Postgres
            && kind == "INDEX"
            && new_tables.iter().any(|t| ddl.contains(&format!(" ON {SCHEMA}{} ", sql::ident(t, d))))
        {
            continue;
        }
        let theirs = target.objects.get(&(kind.clone(), name.clone()));
        let status = match theirs {
            None => Status::OnlySource,
            Some(t) if !same(t, ddl) => Status::Different,
            Some(_) => continue,
        };
        // indexes and sequences have no CREATE OR REPLACE: the old one goes first
        let mut script = Vec::new();
        if status == Status::Different && matches!(kind.as_str(), "INDEX" | "SEQUENCE") {
            script.push(format!("DROP {kind} {}", sql::qualified(tschema, name.split(" ON ").next().unwrap_or(name), d)));
        }
        script.push(qual(ddl));
        out.push(Item { kind: kind.clone(), name: name.clone(), status, left: qual(ddl), right: theirs.map(|t| qual(t)).unwrap_or_default(), script });
    }
    for ((kind, name), ddl) in &target.objects {
        if !source.objects.contains_key(&(kind.clone(), name.clone())) {
            out.push(Item {
                kind: kind.clone(),
                name: name.clone(),
                status: Status::OnlyTarget,
                left: String::new(),
                right: qual(ddl),
                script: vec![format!("-- DROP {kind} {}", sql::qualified(tschema, name.split(" ON ").next().unwrap_or(name), d))],
            });
        }
    }
    out
}

/// One script for the chosen items; PL/SQL units end with "/". It first
/// switches to the target schema, so unqualified names in code and views
/// resolve there and new objects land there.
fn script(items: &[Item], picked: &[bool], d: Dialect, tschema: &str) -> String {
    let mut out = match d {
        Dialect::Oracle => format!("ALTER SESSION SET CURRENT_SCHEMA = {};\n\n", sql::ident(tschema, d)),
        Dialect::Postgres => format!("SET search_path TO {};\n\n", sql::ident(tschema, d)),
        Dialect::MySql => format!("USE {};\n\n", sql::ident(tschema, d)),
    };
    for (it, _) in items.iter().zip(picked).filter(|(_, p)| **p) {
        out.push_str(&format!("-- {} {}: {}\n", it.kind, it.name, it.status.label()));
        for s in &it.script {
            let s = s.trim().trim_end_matches(';');
            if s.starts_with("--") {
                out.push_str(&format!("{s}\n"));
            } else if d == Dialect::Oracle && sql::plsql_object(s).is_some() {
                out.push_str(&format!("{}\n/\n", s.trim_end_matches('/').trim_end()));
            } else if d == Dialect::MySql && matches!(it.kind.as_str(), "PROCEDURE" | "FUNCTION" | "TRIGGER") {
                let body = s.trim_start_matches("DELIMITER //").trim_end_matches("DELIMITER").trim().trim_end_matches("//").trim();
                out.push_str(&format!("DELIMITER //\n{body}\n//\nDELIMITER ;\n"));
            } else {
                out.push_str(&format!("{s};\n"));
            }
        }
        out.push('\n');
    }
    out
}

pub struct CompareView {
    pub id: u64,
    pub src_conn: String,
    pub src_schema: String,
    tgt_conn: String,
    tgt_schema: String,
    tasks: Option<(Task<Snapshot>, Task<Snapshot>)>,
    left: Option<Snapshot>,
    right: Option<Snapshot>,
    items: Vec<Item>,
    picked: Vec<bool>,
    selected: Option<usize>,
    error: Option<String>,
    compared: bool,
}

impl CompareView {
    pub fn new(conn: String, schema: String) -> CompareView {
        CompareView {
            id: crate::app::next_id(),
            src_conn: conn.clone(),
            src_schema: schema,
            tgt_conn: conn,
            tgt_schema: String::new(),
            tasks: None,
            left: None,
            right: None,
            items: Vec::new(),
            picked: Vec::new(),
            selected: None,
            error: None,
            compared: false,
        }
    }

    fn start(&mut self, st: &mut State) {
        if st.dialect(&self.src_conn) != st.dialect(&self.tgt_conn) {
            self.error = Some("Both sides must be the same kind of database.".into());
            return;
        }
        let ctx = st.ctx.clone();
        let (ss, ts) = (self.src_schema.trim().to_string(), self.tgt_schema.trim().to_string());
        let Some(a) = st.meta(&self.src_conn).map(|s| s.run(&ctx, move |db| snapshot(db, &ss))) else {
            st.connect(&self.src_conn);
            self.error = Some("Connecting the source; press Compare again.".into());
            return;
        };
        let Some(b) = st.meta(&self.tgt_conn).map(|s| s.run(&ctx, move |db| snapshot(db, &ts))) else {
            st.connect(&self.tgt_conn);
            self.error = Some("Connecting the target; press Compare again.".into());
            return;
        };
        self.error = None;
        self.items.clear();
        self.compared = false;
        self.tasks = Some((a, b));
    }

    fn poll(&mut self, st: &State) {
        let Some((a, b)) = self.tasks.as_mut() else { return };
        if self.left.is_none()
            && let Some(r) = a.poll()
        {
            match r {
                Ok(s) => self.left = Some(s),
                Err(e) => self.error = Some(format!("Source: {}", e.msg)),
            }
        }
        if self.right.is_none()
            && let Some(r) = b.poll()
        {
            match r {
                Ok(s) => self.right = Some(s),
                Err(e) => self.error = Some(format!("Target: {}", e.msg)),
            }
        }
        if self.error.is_some() {
            self.tasks = None;
            (self.left, self.right) = (None, None);
        }
        if self.left.is_some() && self.right.is_some() {
            self.tasks = None;
            let (l, r) = (self.left.take().unwrap(), self.right.take().unwrap());
            self.items = compare(&l, &r, self.tgt_schema.trim(), st.dialect(&self.tgt_conn));
            // drops are never picked by default
            self.picked = self.items.iter().map(|i| i.status != Status::OnlyTarget).collect();
            self.selected = None;
            self.compared = true;
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        self.poll(st);
        let p = theme::of(ui);
        let d = st.dialect(&self.tgt_conn);
        egui::Frame::new().inner_margin(egui::Margin::same(theme::CONTENT_PAD)).show(ui, |ui| {
            egui::Grid::new(("cmp_sides", self.id)).num_columns(3).spacing([10.0, 6.0]).show(ui, |ui| {
                let conns: Vec<(String, String)> = st.store.conns.iter().map(|c| (c.id.clone(), c.name.clone())).collect();
                for (label, conn, schema) in [("Source", &mut self.src_conn, &mut self.src_schema), ("Target", &mut self.tgt_conn, &mut self.tgt_schema)] {
                    ui.label(label);
                    egui::ComboBox::from_id_salt((label, self.id)).selected_text(st.conn_name(conn)).width(200.0).show_ui(ui, |ui| {
                        for (id, name) in &conns {
                            ui.selectable_value(conn, id.clone(), name);
                        }
                    });
                    ui.add(crate::theme::line_edit(schema).hint_text("schema").desired_width(200.0));
                    ui.end_row();
                }
            });
            ui.horizontal(|ui| {
                let ready = !self.src_schema.trim().is_empty() && !self.tgt_schema.trim().is_empty() && self.tasks.is_none();
                if ui.add_enabled(ready, egui::Button::new(RichText::new(format!("{}  Compare", icon::GIT_DIFF)).color(p.on_accent)).fill(p.accent)).clicked() {
                    self.start(st);
                }
                if self.tasks.is_some() {
                    theme::spinner(ui);
                    ui.label(RichText::new("Reading both schemas…").color(p.muted));
                } else if self.compared {
                    let text = if self.items.is_empty() { "The schemas match.".to_string() } else { crate::sql::count(self.items.len(), "difference") };
                    ui.label(RichText::new(text).color(p.muted));
                }
            });
            if let Some(e) = &self.error {
                ui.colored_label(p.err, e);
            }
            if self.items.is_empty() {
                return;
            }
            ui.separator();
            let h = ui.available_height();
            egui::ScrollArea::vertical().id_salt(("cmp_list", self.id)).max_height(h * 0.3).auto_shrink([false, true]).show(ui, |ui| {
                egui::Grid::new(("cmp_items", self.id)).num_columns(4).striped(true).spacing([14.0, 4.0]).show(ui, |ui| {
                    for (i, it) in self.items.iter().enumerate() {
                        theme::check(ui, &mut self.picked[i], "");
                        ui.label(RichText::new(&it.kind).color(p.muted));
                        if ui.selectable_label(self.selected == Some(i), &it.name).clicked() {
                            self.selected = Some(i);
                        }
                        let color = match it.status {
                            Status::OnlySource => p.accent,
                            Status::OnlyTarget => p.err,
                            Status::Different => p.warn,
                        };
                        ui.label(RichText::new(it.status.label()).color(color));
                        ui.end_row();
                    }
                });
            });
            ui.separator();
            if let Some(it) = self.selected.and_then(|i| self.items.get(i)) {
                ui.columns(2, |cols| {
                    for (c, (title, text)) in cols.iter_mut().zip([("Source", &it.left), ("Target", &it.right)]) {
                        c.label(RichText::new(title).font(crate::theme::semibold(13.0)).strong());
                        egui::ScrollArea::both().id_salt((title, self.id)).max_height(h * 0.3).show(c, |ui| {
                            ui.add(egui::TextEdit::multiline(&mut text.as_str()).code_editor().desired_width(f32::INFINITY));
                        });
                    }
                });
                ui.separator();
            }
            let text = script(&self.items, &self.picked, d, self.tgt_schema.trim());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Script for the target").font(crate::theme::semibold(13.0)).strong());
                if ui.button(format!("{}  Open in worksheet", icon::FILE_SQL)).clicked() {
                    st.actions.push(Action::NewSheet { conn: Some(self.tgt_conn.clone()), text: text.clone(), path: None });
                }
                if ui.button(icon::COPY).on_hover_text("Copy").clicked() {
                    ui.ctx().copy_text(text.clone());
                }
            });
            egui::ScrollArea::both().id_salt(("cmp_script", self.id)).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut text.as_str()).code_editor().desired_width(f32::INFINITY));
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, ty: &str) -> ColDef {
        ColDef { name: name.into(), ty: ty.into(), nullable: true, default: String::new(), pk: false }
    }

    #[test]
    #[ignore]
    fn live_self_compare() {
        use crate::db::ConnectParams;
        let p = |d, port, svc: &str, user: &str, pw: &str| ConnectParams {
            dialect: Some(d),
            host: "127.0.0.1".into(),
            port,
            service: svc.into(),
            user: user.into(),
            password: pw.into(),
            ..Default::default()
        };
        let dbs = [
            (Dialect::Oracle, crate::db::connect(&p(Dialect::Oracle, 1521, "FREEPDB1", "system", "sysPass1")).unwrap(), "DEMO", "SCOTT"),
            (Dialect::Postgres, crate::db::connect(&p(Dialect::Postgres, 5433, "admin", "admin", "admin")).unwrap(), "public", "information_schema"),
            (Dialect::MySql, crate::db::connect(&p(Dialect::MySql, 3307, "demo", "root", "admin")).unwrap(), "demo", "sys"),
        ];
        for (d, c, a, b) in dbs {
            let mut db = c.db;
            let sa = snapshot(db.as_mut(), a).unwrap_or_else(|e| panic!("{d:?}: {}", e.msg));
            let same: Vec<String> = compare(&sa, &snapshot(db.as_mut(), a).unwrap(), a, d).iter().map(|i| format!("{} {}", i.kind, i.name)).collect();
            assert!(same.is_empty(), "{d:?}: {same:?}");
            let sb = snapshot(db.as_mut(), b).unwrap();
            assert!(!compare(&sa, &sb, b, d).is_empty(), "{d:?}");
        }
    }

    /// Copy a schema into an empty one with the script; then nothing differs.
    #[test]
    #[ignore]
    fn live_round_trip() {
        use crate::db::ConnectParams;
        let p = |d, port, svc: &str, user: &str, pw: &str| ConnectParams {
            dialect: Some(d),
            host: "127.0.0.1".into(),
            port,
            service: svc.into(),
            user: user.into(),
            password: pw.into(),
            ..Default::default()
        };
        let dbs = [
            (Dialect::Oracle, p(Dialect::Oracle, 1521, "FREEPDB1", "system", "sysPass1"), "DEMO", "HEMATITE_CMP",
             "DROP USER HEMATITE_CMP CASCADE", "CREATE USER HEMATITE_CMP IDENTIFIED BY x QUOTA UNLIMITED ON USERS"),
            (Dialect::Postgres, p(Dialect::Postgres, 5433, "admin", "admin", "admin"), "public", "hematite_cmp",
             "DROP SCHEMA hematite_cmp CASCADE", "CREATE SCHEMA hematite_cmp"),
            (Dialect::MySql, p(Dialect::MySql, 3307, "demo", "root", "admin"), "demo", "hematite_cmp",
             "DROP DATABASE hematite_cmp", "CREATE DATABASE hematite_cmp"),
        ];
        for (d, params, src, tgt, drop, create) in dbs {
            let mut db = crate::db::connect(&params).unwrap().db;
            let _ = db.exec(drop, &[], 1);
            db.exec(create, &[], 1).unwrap();
            let items = compare(&snapshot(db.as_mut(), src).unwrap(), &snapshot(db.as_mut(), tgt).unwrap(), tgt, d);
            let picked: Vec<bool> = items.iter().map(|i| i.status != Status::OnlyTarget).collect();
            let text = script(&items, &picked, d, tgt);
            for st in sql::split(&text, d) {
                let stmt = st.text(&text);
                if let Err(e) = db.exec(stmt, &[], 1) {
                    panic!("{d:?}: {}\n{stmt}", e.msg);
                }
            }
            let left: Vec<String> = compare(&snapshot(db.as_mut(), src).unwrap(), &snapshot(db.as_mut(), tgt).unwrap(), tgt, d)
                .iter()
                .map(|i| format!("{} {} {:?}\n--- source\n{}\n--- target\n{}", i.kind, i.name, i.status, i.left, i.right))
                .collect();
            let _ = db.exec(drop, &[], 1);
            assert!(left.is_empty(), "{d:?}: {left:?}");
        }
    }

    #[test]
    fn differences_and_script() {
        let mut a = Snapshot::default();
        let mut b = Snapshot::default();
        a.tables.insert("T".into(), (vec![c("ID", "NUMBER"), c("NAME", "VARCHAR2(30)")], format!("CREATE TABLE {SCHEMA}\"T\" (...)")));
        b.tables.insert("T".into(), (vec![c("ID", "NUMBER"), c("OLD", "DATE")], String::new()));
        a.tables.insert("NEW".into(), (vec![c("X", "NUMBER")], format!("CREATE TABLE {SCHEMA}\"NEW\" (X NUMBER)")));
        a.objects.insert(("VIEW".into(), "V".into()), format!("CREATE OR REPLACE VIEW {SCHEMA}V AS SELECT 1 FROM dual"));
        b.objects.insert(("VIEW".into(), "V".into()), format!("CREATE OR REPLACE VIEW {SCHEMA}V AS  SELECT 1 FROM dual"));
        b.objects.insert(("PROCEDURE".into(), "GONE".into()), "x".into());
        let items = compare(&a, &b, "DEV", Dialect::Oracle);
        let names: Vec<(&str, Status)> = items.iter().map(|i| (i.name.as_str(), i.status)).collect();
        assert_eq!(names, [("NEW", Status::OnlySource), ("T", Status::Different), ("GONE", Status::OnlyTarget)], "the view only differs in spacing");
        let picked: Vec<bool> = items.iter().map(|i| i.status != Status::OnlyTarget).collect();
        let s = script(&items, &picked, Dialect::Oracle, "DEV");
        assert!(s.contains("CREATE TABLE DEV.\"NEW\" (X NUMBER);"), "{s}");
        assert!(s.contains("ALTER TABLE DEV.T ADD (NAME VARCHAR2(30));"), "{s}");
        assert!(s.contains("-- ALTER TABLE DEV.T DROP COLUMN OLD"), "{s}");
        assert!(!s.contains("GONE"), "drops are not picked");
        assert_eq!(unqualify("CREATE TABLE \"SCOTT\".\"T\" (A REFERENCES SCOTT.U)", "SCOTT", Dialect::Oracle), format!("CREATE TABLE {SCHEMA}\"T\" (A REFERENCES {SCHEMA}U)"));
    }
}
