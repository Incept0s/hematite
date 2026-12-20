//! Create and alter dialogs for tables, views, indexes and sequences. Each
//! form turns into SQL that is shown before it runs.

use crate::app::{State, ToastKind};
use crate::db::{InfoTab, ObjKind, ObjRef, Table, Task};
use crate::sql::{self, Dialect};
use crate::theme;
use egui::{Align, Layout, RichText};

#[derive(Clone, Debug, PartialEq)]
pub struct ColDef {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub default: String,
    pub pk: bool,
}

#[derive(Debug)]
pub enum Form {
    Table { name: String, cols: Vec<ColDef>, comment: String },
    View { name: String, query: String, replace: bool },
    Index { table: String, name: String, cols: String, unique: bool },
    Sequence { name: String, start: String, increment: String },
}

impl Form {
    pub fn kind(&self) -> ObjKind {
        match self {
            Form::Table { .. } => ObjKind::Table,
            Form::View { .. } => ObjKind::View,
            Form::Index { .. } => ObjKind::Index,
            Form::Sequence { .. } => ObjKind::Sequence,
        }
    }
}

fn col_sql(c: &ColDef, d: Dialect) -> String {
    let mut s = format!("{} {}", sql::ident(c.name.trim(), d), c.ty.trim());
    if !c.default.trim().is_empty() {
        s.push_str(&format!(" DEFAULT {}", c.default.trim()));
    }
    if !c.nullable {
        s.push_str(" NOT NULL");
    }
    s
}

/// SQL for a form. `orig` holds a table's columns as loaded: then the table
/// form becomes ALTER statements for what changed (matched by position).
pub fn statements(form: &Form, d: Dialect, schema: &str, orig: Option<&[ColDef]>) -> Vec<String> {
    let q = |name: &str| sql::qualified(schema, name.trim(), d);
    match form {
        Form::Table { name, cols, comment } => match orig {
            None => {
                let mut lines: Vec<String> = cols.iter().filter(|c| !c.name.trim().is_empty()).map(|c| format!("  {}", col_sql(c, d))).collect();
                let pk: Vec<String> = cols.iter().filter(|c| c.pk && !c.name.trim().is_empty()).map(|c| sql::ident(c.name.trim(), d)).collect();
                if !pk.is_empty() {
                    lines.push(format!("  PRIMARY KEY ({})", pk.join(", ")));
                }
                let mut out = vec![format!("CREATE TABLE {} (\n{}\n)", q(name), lines.join(",\n"))];
                if !comment.trim().is_empty() {
                    out.push(match d {
                        Dialect::MySql => format!("ALTER TABLE {} COMMENT = {}", q(name), sql::literal_in(comment.trim(), d)),
                        _ => format!("COMMENT ON TABLE {} IS {}", q(name), sql::literal(comment.trim())),
                    });
                }
                out
            }
            Some(orig) => alter(&q(name), cols, orig, d),
        },
        Form::View { name, query, replace } => {
            let head = if *replace { "CREATE OR REPLACE VIEW" } else { "CREATE VIEW" };
            vec![format!("{head} {} AS\n{}", q(name), query.trim().trim_end_matches(';'))]
        }
        Form::Index { table, name, cols, unique } => {
            let u = if *unique { "UNIQUE " } else { "" };
            // PostgreSQL indexes live in the table's schema and take no schema prefix
            let idx = if d == Dialect::Oracle { q(name) } else { sql::ident(name.trim(), d) };
            vec![format!("CREATE {u}INDEX {idx} ON {} ({})", q(table), cols.trim())]
        }
        Form::Sequence { name, start, increment } => {
            vec![format!("CREATE SEQUENCE {} START WITH {} INCREMENT BY {}", q(name), start.trim(), increment.trim())]
        }
    }
}

/// ALTER statements that turn `orig` into `cols`; rows beyond `orig` are new
/// columns, rows with an empty name are dropped ones.
pub fn alter(t: &str, cols: &[ColDef], orig: &[ColDef], d: Dialect) -> Vec<String> {
    let id = |s: &str| sql::ident(s.trim(), d);
    let mut out = Vec::new();
    for (o, c) in orig.iter().zip(cols) {
        if c.name.trim().is_empty() {
            out.push(format!("ALTER TABLE {t} DROP COLUMN {}", id(&o.name)));
            continue;
        }
        if c.name.trim() != o.name {
            out.push(format!("ALTER TABLE {t} RENAME COLUMN {} TO {}", id(&o.name), id(&c.name)));
        }
        let (ty, null, def) = (c.ty.trim() != o.ty.trim(), c.nullable != o.nullable, c.default.trim() != o.default.trim());
        if !(ty || null || def) {
            continue;
        }
        let col = id(&c.name);
        match d {
            // MODIFY redefines the whole column in MySQL
            Dialect::MySql => out.push(format!("ALTER TABLE {t} MODIFY COLUMN {}", col_sql(c, d))),
            Dialect::Oracle => {
                let mut parts = Vec::new();
                if ty {
                    parts.push(c.ty.trim().to_string());
                }
                if def {
                    parts.push(format!("DEFAULT {}", if c.default.trim().is_empty() { "NULL" } else { c.default.trim() }));
                }
                if null {
                    parts.push(if c.nullable { "NULL" } else { "NOT NULL" }.to_string());
                }
                out.push(format!("ALTER TABLE {t} MODIFY ({col} {})", parts.join(" ")));
            }
            Dialect::Postgres => {
                if ty {
                    out.push(format!("ALTER TABLE {t} ALTER COLUMN {col} TYPE {}", c.ty.trim()));
                }
                if def {
                    out.push(if c.default.trim().is_empty() {
                        format!("ALTER TABLE {t} ALTER COLUMN {col} DROP DEFAULT")
                    } else {
                        format!("ALTER TABLE {t} ALTER COLUMN {col} SET DEFAULT {}", c.default.trim())
                    });
                }
                if null {
                    out.push(format!("ALTER TABLE {t} ALTER COLUMN {col} {} NOT NULL", if c.nullable { "DROP" } else { "SET" }));
                }
            }
        }
    }
    for c in cols.iter().skip(orig.len()).filter(|c| !c.name.trim().is_empty()) {
        out.push(match d {
            Dialect::Oracle => format!("ALTER TABLE {t} ADD ({})", col_sql(c, d)),
            _ => format!("ALTER TABLE {t} ADD COLUMN {}", col_sql(c, d)),
        });
    }
    out
}

/// Column definitions from the Columns info tab (same layout on every database).
fn cols_from(t: &Table) -> Vec<ColDef> {
    (0..t.rows.len())
        .map(|r| ColDef {
            name: t.text(r, 0).to_string(),
            ty: t.text(r, 1).to_string(),
            nullable: t.text(r, 2) != "N",
            default: t.text(r, 3).trim().to_string(),
            pk: t.text(r, 4) == "PK",
        })
        .collect()
}

const TYPES: &[(Dialect, &[&str])] = &[
    (Dialect::Oracle, &["NUMBER", "NUMBER(10)", "VARCHAR2(100 CHAR)", "DATE", "TIMESTAMP", "CLOB", "BLOB"]),
    (Dialect::Postgres, &["integer", "bigint", "numeric", "text", "varchar(100)", "boolean", "date", "timestamp", "jsonb", "uuid"]),
    (Dialect::MySql, &["INT", "BIGINT", "DECIMAL(10,2)", "VARCHAR(100)", "TEXT", "DATE", "DATETIME", "JSON", "TINYINT(1)"]),
];

pub struct DdlDlg {
    conn: String,
    d: Dialect,
    schema: String,
    form: Form,
    /// The table as loaded, for an alter form.
    orig: Option<Vec<ColDef>>,
    load: Option<Task<Table>>,
    run: Option<Task<usize>>,
    error: Option<String>,
    done: bool,
}

impl DdlDlg {
    pub fn new(conn: String, d: Dialect, schema: String, form: Form) -> DdlDlg {
        DdlDlg { conn, d, schema, form, orig: None, load: None, run: None, error: None, done: false }
    }

    /// Edit an existing table: its columns load first.
    pub fn alter_table(conn: String, d: Dialect, schema: String, table: String, st: &mut State) -> DdlDlg {
        let mut dlg = DdlDlg::new(conn, d, schema, Form::Table { name: table.clone(), cols: Vec::new(), comment: String::new() });
        let ctx = st.ctx.clone();
        if let Some(s) = st.meta(&dlg.conn) {
            let obj = ObjRef { kind: ObjKind::Table, schema: dlg.schema.clone(), name: table };
            dlg.load = Some(s.run(&ctx, move |db| db.info(&obj, InfoTab::Columns)));
        }
        dlg.orig = Some(Vec::new());
        dlg
    }

    /// Show the dialog; false once it is closed or its SQL ran.
    pub fn ui(&mut self, ctx: &egui::Context, st: &mut State) -> bool {
        if let Some(r) = self.load.as_mut().and_then(|t| t.poll()) {
            self.load = None;
            match r {
                Ok(t) => {
                    let cols = cols_from(&t);
                    if let Form::Table { cols: c, .. } = &mut self.form {
                        *c = cols.clone();
                    }
                    self.orig = Some(cols);
                }
                Err(e) => self.error = Some(e.msg),
            }
        }
        if let Some(r) = self.run.as_mut().and_then(|t| t.poll()) {
            self.run = None;
            match r {
                Ok(n) => {
                    st.toast(format!("{} ran.", crate::sql::count(n, "statement")), ToastKind::Info);
                    let live = st.live(&self.conn);
                    live.tree.objects.remove(&(self.schema.clone(), self.form.kind()));
                    live.names = None;
                    live.columns.clear();
                    self.done = true;
                }
                Err(e) => self.error = Some(e.msg),
            }
        }
        let (d, schema) = (self.d, self.schema.clone());
        let altering = self.orig.is_some();
        let stmts = statements(&self.form, d, &schema, self.orig.as_deref());
        let (Form::Table { name, .. } | Form::View { name, .. } | Form::Index { name, .. } | Form::Sequence { name, .. }) = &self.form;
        let named = !name.trim().is_empty();
        let mut open = true;
        let mut run = false;
        let title = match (&self.form, altering) {
            (Form::Table { .. }, true) => "Edit table",
            (Form::Table { .. }, false) => "New table",
            (Form::View { .. }, _) => "New view",
            (Form::Index { .. }, _) => "New index",
            (Form::Sequence { .. }, _) => "New sequence",
        };
        theme::modal(("ddl", &self.conn), ctx).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 60.0).min(680.0));
            if theme::title_bar(ui, title, true) {
                open = false;
            }
            ui.label(RichText::new(format!("in schema {schema}")).weak());
            ui.add_space(8.0);
            let busy = self.run.is_some() || self.load.is_some();
            ui.add_enabled_ui(!busy, |ui| match &mut self.form {
                Form::Table { name, cols, comment } => {
                    // one label column, as in the other forms
                    egui::Grid::new(("ddl_table", &self.conn)).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("Name");
                        ui.add_enabled(!altering, crate::theme::line_edit(name).desired_width(400.0));
                        ui.end_row();
                        if !altering {
                            ui.label("Comment");
                            ui.add(crate::theme::line_edit(comment).desired_width(400.0));
                            ui.end_row();
                        }
                    });
                    ui.add_space(6.0);
                    // less in a small window, so that the buttons stay in view
                    let room = (theme::dialog_room(ctx) - 260.0).clamp(90.0, 240.0);
                    egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                        egui::Grid::new(("ddl_cols", &self.conn)).num_columns(6).spacing([8.0, 4.0]).show(ui, |ui| {
                            for h in ["Column", "Type", "", "Null", "Default", "Key"] {
                                ui.label(RichText::new(h).font(crate::theme::semibold(13.0)).strong());
                            }
                            ui.end_row();
                            let types = TYPES.iter().find(|(td, _)| *td == d).map_or(&[][..], |(_, t)| *t);
                            for (i, c) in cols.iter_mut().enumerate() {
                                // grids ignore desired_width, so fixed sizes
                                let hint = if altering && i < self.orig.as_ref().map_or(0, Vec::len) { "(dropped)" } else { "" };
                                ui.add_sized([170.0, 24.0], crate::theme::line_edit(&mut c.name).hint_text(hint));
                                ui.add_sized([160.0, 24.0], crate::theme::line_edit(&mut c.ty));
                                ui.menu_button(egui_phosphor::bold::CARET_DOWN, |ui| {
                                    for t in types {
                                        if ui.button(*t).clicked() {
                                            c.ty = t.to_string();
                                            ui.close();
                                        }
                                    }
                                });
                                theme::check(ui, &mut c.nullable, "");
                                ui.add_sized([120.0, 24.0], crate::theme::line_edit(&mut c.default));
                                ui.add_enabled_ui(!altering, |ui| theme::check(ui, &mut c.pk, "PK"));
                                ui.end_row();
                            }
                        });
                    });
                    if ui.button("+ Column").clicked() {
                        let ty = TYPES.iter().find(|(td, _)| *td == d).map_or("", |(_, t)| t[0]).to_string();
                        cols.push(ColDef { name: String::new(), ty, nullable: true, default: String::new(), pk: false });
                    }
                    if altering {
                        ui.label(RichText::new("Clear a column's name to drop it.").weak());
                    }
                }
                Form::View { name, query, replace } => {
                    ui.horizontal(|ui| {
                        ui.label("Name");
                        ui.add(crate::theme::line_edit(name).desired_width(260.0));
                        theme::check(ui, replace, "Replace if it exists");
                    });
                    ui.label("Query");
                    ui.add(egui::TextEdit::multiline(query).code_editor().desired_rows(8).desired_width(f32::INFINITY));
                }
                Form::Index { table, name, cols, unique } => {
                    egui::Grid::new(("ddl_idx", &self.conn)).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("Table");
                        ui.add(crate::theme::line_edit(table).desired_width(260.0));
                        ui.end_row();
                        ui.label("Name");
                        ui.add(crate::theme::line_edit(name).desired_width(260.0));
                        ui.end_row();
                        ui.label("Columns");
                        ui.add(crate::theme::line_edit(cols).hint_text("a, b DESC").desired_width(260.0));
                        ui.end_row();
                        ui.label("");
                        theme::check(ui, unique, "Unique");
                        ui.end_row();
                    });
                }
                Form::Sequence { name, start, increment } => {
                    egui::Grid::new(("ddl_seq", &self.conn)).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("Name");
                        ui.add(crate::theme::line_edit(name).desired_width(260.0));
                        ui.end_row();
                        ui.label("Start with");
                        ui.add(crate::theme::line_edit(start).desired_width(100.0));
                        ui.end_row();
                        ui.label("Increment by");
                        ui.add(crate::theme::line_edit(increment).desired_width(100.0));
                        ui.end_row();
                    });
                }
            });
            ui.add_space(8.0);
            ui.label(RichText::new("SQL").font(crate::theme::semibold(13.0)).strong());
            let mut preview = stmts.iter().map(|s| format!("{s};")).collect::<Vec<_>>().join("\n\n");
            if preview.is_empty() {
                preview = "-- nothing changed".into();
            }
            egui::ScrollArea::vertical().id_salt(("ddl_sql", &self.conn)).max_height(160.0).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut preview.as_str()).code_editor().desired_width(f32::INFINITY));
            });
            if let Some(e) = &self.error {
                ui.colored_label(theme::of(ui).err, e);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let p = theme::of(ui);
                    let label = if altering { "Apply" } else { "Create" };
                    if busy {
                        theme::spinner(ui);
                    } else if ui
                        .add_enabled(named && !stmts.is_empty(), egui::Button::new(RichText::new(label).color(p.on_accent)).fill(p.accent))
                        .on_disabled_hover_text(if named { "Nothing changed" } else { "Enter a name first" })
                        .clicked()
                    {
                        run = true;
                    }
                    if ui.button("Copy SQL").clicked() {
                        ui.ctx().copy_text(preview.clone());
                    }
                    if ui.button("Cancel").clicked() {
                        open = false;
                    }
                });
            });
        });
        if self.run.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        if run {
            let ctx = st.ctx.clone();
            match st.meta(&self.conn) {
                Some(s) => {
                    self.error = None;
                    // DDL commits by itself in Oracle and MySQL; PostgreSQL runs it in the session's mode
                    self.run = Some(s.run(&ctx, move |db| {
                        for (i, sql) in stmts.iter().enumerate() {
                            crate::db::exec_ddl(db, sql).map_err(|e| crate::db::DbError::new(format!("Statement {}: {}", i + 1, e.msg)))?;
                        }
                        Ok(stmts.len())
                    }));
                }
                None => self.error = Some("Connect first.".into()),
            }
        }
        open && !self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, ty: &str, nullable: bool, default: &str, pk: bool) -> ColDef {
        ColDef { name: name.into(), ty: ty.into(), nullable, default: default.into(), pk }
    }

    /// Create, read back, alter: the read-back form must produce no changes.
    #[test]
    #[ignore]
    fn live_roundtrip() {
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
            (Dialect::Oracle, crate::db::oracle::connect(&p(Dialect::Oracle, 1521, "FREEPDB1", "scott", "tiger")).unwrap(), "SCOTT", "HEMATITE_DDL", ["NUMBER", "VARCHAR2(30)", "DATE"]),
            (Dialect::Postgres, crate::db::pg::connect(&p(Dialect::Postgres, 5433, "admin", "admin", "admin")).unwrap(), "public", "hematite_ddl", ["bigint", "text", "date"]),
            (Dialect::MySql, crate::db::mysql::connect(&p(Dialect::MySql, 3307, "demo", "demo", "demo")).unwrap(), "demo", "hematite_ddl", ["bigint", "varchar(30)", "date"]),
        ];
        for (d, conn, schema, table, [t_id, t_name, t_date]) in dbs {
            let mut db = conn.db;
            let _ = db.exec(&format!("DROP TABLE {}", sql::qualified(schema, table, d)), &[], 1);
            let up = |s: &str| if d == Dialect::Oracle { s.to_uppercase() } else { s.to_string() };
            let form = Form::Table { name: table.into(), cols: vec![c(&up("id"), t_id, false, "", true), c(&up("name"), t_name, true, "", false)], comment: String::new() };
            for s in statements(&form, d, schema, None) {
                db.exec(&s, &[], 1).unwrap_or_else(|e| panic!("{d:?} {s}: {}", e.msg));
            }
            let obj = ObjRef { kind: ObjKind::Table, schema: schema.into(), name: table.into() };
            let orig = cols_from(&db.info(&obj, InfoTab::Columns).unwrap());
            assert!(alter("t", &orig, &orig, d).is_empty(), "{d:?}: {orig:?}");
            let mut now = orig.clone();
            now[1].nullable = false;
            now.push(c(&up("born"), t_date, true, "", false));
            for s in alter(&sql::qualified(schema, table, d), &now, &orig, d) {
                db.exec(&s, &[], 1).unwrap_or_else(|e| panic!("{d:?} {s}: {}", e.msg));
            }
            let after = cols_from(&db.info(&obj, InfoTab::Columns).unwrap());
            assert_eq!((after.len(), after[1].nullable), (3, false), "{d:?}");
            db.exec(&format!("DROP TABLE {}", sql::qualified(schema, table, d)), &[], 1).unwrap();
        }
    }

    #[test]
    fn create_and_alter() {
        let form = Form::Table { name: "T".into(), cols: vec![c("ID", "NUMBER", false, "", true), c("NAME", "VARCHAR2(30)", true, "'x'", false)], comment: "People".into() };
        assert_eq!(
            statements(&form, Dialect::Oracle, "S", None),
            ["CREATE TABLE S.T (\n  ID NUMBER NOT NULL,\n  NAME VARCHAR2(30) DEFAULT 'x',\n  PRIMARY KEY (ID)\n)", "COMMENT ON TABLE S.T IS 'People'"]
        );
        let orig = vec![c("id", "integer", false, "", true), c("name", "text", true, "", false), c("old", "text", true, "", false)];
        let now = vec![c("id", "bigint", false, "", true), c("full_name", "text", false, "'?'", false), c("", "text", true, "", false), c("born", "date", true, "", false)];
        assert_eq!(
            alter("t", &now, &orig, Dialect::Postgres),
            [
                "ALTER TABLE t ALTER COLUMN id TYPE bigint",
                "ALTER TABLE t RENAME COLUMN name TO full_name",
                "ALTER TABLE t ALTER COLUMN full_name SET DEFAULT '?'",
                "ALTER TABLE t ALTER COLUMN full_name SET NOT NULL",
                "ALTER TABLE t DROP COLUMN old",
                "ALTER TABLE t ADD COLUMN born date",
            ]
        );
        assert_eq!(alter("t", &now[..2], &orig[..2], Dialect::MySql)[2], "ALTER TABLE t MODIFY COLUMN full_name text DEFAULT '?' NOT NULL");
        assert_eq!(alter("T", &[c("A", "NUMBER", false, "", false)], &[c("A", "NUMBER", true, "", false)], Dialect::Oracle), ["ALTER TABLE T MODIFY (A NOT NULL)"]);
        let v = Form::View { name: "v".into(), query: "select 1;".into(), replace: true };
        assert_eq!(statements(&v, Dialect::MySql, "db", None), ["CREATE OR REPLACE VIEW db.v AS\nselect 1"]);
        let i = Form::Index { table: "t".into(), name: "t_ix".into(), cols: "a, b".into(), unique: true };
        assert_eq!(statements(&i, Dialect::Postgres, "public", None), ["CREATE UNIQUE INDEX t_ix ON public.t (a, b)"]);
    }
}
