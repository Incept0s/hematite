//! Copy a table and its rows to another connection, also to another kind of
//! database ("migration" without stored code). Columns get the nearest type
//! there; rows move a page at a time over two connections of its own.

use crate::app::{State, ToastKind};
use crate::db::{Cell, Col, InfoTab, ObjKind, ObjRef, Outcome, Session, Task};
use crate::sql::{self, Dialect};
use crate::theme;
use egui::RichText;

const PAGE: usize = 2000;

/// Types that every database of the kind has, and that take their values as text. A type someone
/// created may be missing in the target.
fn built_in(base: &str, d: Dialect) -> bool {
    match d {
        Dialect::Oracle => ["varchar2", "nvarchar2", "char", "nchar", "number", "float", "binary_float", "binary_double", "date", "timestamp", "interval", "clob", "nclob", "json"].contains(&base),
        Dialect::Postgres => [
            "smallint", "integer", "bigint", "numeric", "real", "double", "boolean", "character", "varchar", "text", "name", "date", "time", "timestamp", "interval", "json", "jsonb",
            "uuid", "inet", "cidr", "macaddr", "money", "bit", "xml", "tsvector", "point", "int4range", "int8range", "numrange", "tsrange", "tstzrange", "daterange",
        ]
        .contains(&base.trim_end_matches("[]")),
        Dialect::MySql => !["geometry", "point", "linestring", "polygon", "geom", "multi", "vector"].iter().any(|b| base.starts_with(b)),
    }
}

/// A point in time with its offset; not "timestamp without time zone".
fn zoned(t: &str) -> bool {
    t.starts_with("timestamptz") || t.contains("with time zone") || t.contains("with local time zone")
}

/// The nearest column type on `to` for a type as the catalog of `from` shows it.
pub fn map_type(ty: &str, from: Dialect, to: Dialect) -> String {
    let t = ty.trim().to_lowercase();
    // PostgreSQL spells some types in two words
    let base = match () {
        _ if t.starts_with("character varying") => "varchar",
        _ if t.starts_with("double precision") => "double",
        _ => t.split(['(', ' ']).next().unwrap_or(""),
    };
    let args = t.find('(').and_then(|i| t[i + 1..].split(')').next()).map(|a| a.replace(' ', ""));
    if from == to && built_in(base, to) {
        return ty.trim().to_string();
    }
    let len = args.as_deref().and_then(|a| a.split(',').next()?.trim_end_matches("char").parse::<u32>().ok());
    use Dialect::*;
    let text = |n: Option<u32>| match (to, n) {
        (Oracle, Some(n)) if n <= 4000 => format!("VARCHAR2({n} CHAR)"),
        (Oracle, _) => "CLOB".into(),
        (Postgres, Some(n)) => format!("varchar({n})"),
        (Postgres, None) => "text".into(),
        (MySql, Some(n)) if n <= 255 => format!("VARCHAR({n})"),
        (MySql, Some(n)) if n <= 16_383 => "TEXT".into(), // 64 KB
        (MySql, _) => "LONGTEXT".into(),
    };
    // unsigned numbers reach twice as far
    let base = match base {
        "smallint" if t.contains("unsigned") => "int",
        "int" if t.contains("unsigned") => "bigint",
        "bigint" if t.contains("unsigned") => return if to == Oracle { "NUMBER(20)".into() } else { "numeric(20)".into() },
        // Oracle's has 38 decimal digits
        "float" if from == Oracle => return if to == Postgres { "numeric".into() } else { "DOUBLE".into() },
        b => b,
    };
    match base {
        "smallint" | "int2" | "tinyint" => if to == Oracle { "NUMBER(5)".into() } else { "SMALLINT".into() },
        "integer" | "int" | "int4" | "mediumint" | "serial" => if to == Oracle { "NUMBER(10)".into() } else { "INTEGER".into() },
        "bigint" | "int8" | "bigserial" => if to == Oracle { "NUMBER(19)".into() } else { "BIGINT".into() },
        "number" if args.is_none() => match to { Oracle => "NUMBER".into(), Postgres => "numeric".into(), MySql => "DECIMAL(38,10)".into() },
        "number" | "numeric" | "decimal" => {
            let a = args.unwrap_or_default().replace('*', "38");
            match (to, a.is_empty()) {
                (Oracle, true) => "NUMBER".into(),
                (Oracle, false) => format!("NUMBER({a})"),
                (Postgres, true) => "numeric".into(),
                (Postgres, false) => format!("numeric({a})"),
                (MySql, true) => "DECIMAL(38,10)".into(),
                (MySql, false) => format!("DECIMAL({a})"),
            }
        }
        "real" | "float4" | "binary_float" | "float" => if to == Oracle { "BINARY_FLOAT".into() } else { "REAL".into() },
        "double" | "float8" | "binary_double" => if to == Oracle { "BINARY_DOUBLE".into() } else if to == Postgres { "double precision".into() } else { "DOUBLE".into() },
        "boolean" | "bool" => if to == Oracle { "NUMBER(1)".into() } else { "BOOLEAN".into() },
        "char" | "nchar" | "character" | "bpchar" => match to { Oracle => format!("CHAR({} CHAR)", len.unwrap_or(1)), _ => format!("CHAR({})", len.unwrap_or(1)) },
        "varchar" | "varchar2" | "nvarchar2" | "nvarchar" | "character varying" => text(len),
        "text" | "clob" | "nclob" | "mediumtext" | "longtext" | "tinytext" | "long" => text(None),
        // Oracle's has a time of day
        "date" if from == Oracle => if to == Postgres { "timestamp(0)".into() } else { "DATETIME".into() },
        "date" => "DATE".into(),
        "timestamp" | "timestamptz" if zoned(&t) && to != MySql => if to == Oracle { "TIMESTAMP WITH TIME ZONE".into() } else { "timestamptz".into() },
        "datetime" | "timestamp" | "timestamptz" => match to { Oracle => "TIMESTAMP".into(), Postgres => "timestamp".into(), MySql => "DATETIME(6)".into() },
        "time" => if to == Oracle { "VARCHAR2(20)".into() } else { "TIME".into() },
        "json" | "jsonb" => match to { Oracle => "CLOB".into(), Postgres => "jsonb".into(), MySql => "JSON".into() },
        "uuid" => if to == Oracle { "VARCHAR2(36)".into() } else if to == Postgres { "uuid".into() } else { "CHAR(36)".into() },
        "year" => if to == Oracle { "NUMBER(4)".into() } else { "SMALLINT".into() },
        "enum" | "set" => text(Some(255)),
        _ => text(None),
    }
}

/// Values that do not survive as plain text: binary data.
fn binary(ty: &str) -> bool {
    let t = ty.to_lowercase();
    // BINARY_DOUBLE is a number
    !t.starts_with("binary_") && ["blob", "bytea", "raw", "binary", "varbinary", "bfile", "longblob", "mediumblob", "tinyblob"].iter().any(|b| t.starts_with(b))
}

/// Source value in a form the target takes: booleans become 1/0.
fn convert(v: Cell, src_ty: &str, to: Dialect) -> Cell {
    let v = v?;
    let t = src_ty.to_lowercase();
    if (t == "boolean" || t == "bool") && to != Dialect::Postgres {
        return Some(if matches!(v.to_lowercase().as_str(), "t" | "true" | "1") { "1" } else { "0" }.into());
    }
    if zoned(&t) {
        let split = v.rfind(['+', '-']).filter(|&i| i >= 19);
        return Some(match (split, to) {
            // no type there has an offset
            (Some(i), Dialect::MySql) => v[..i].trim_end().to_string(),
            // PostgreSQL shortens +02:00 to +02
            (Some(i), Dialect::Oracle) => format!("{} {}{}", v[..i].trim_end(), &v[i..], if v[i..].contains(':') { "" } else { ":00" }),
            _ => v,
        });
    }
    Some(v)
}

enum Step {
    /// Both connections; each result is kept until the other one is there.
    Connecting(Task<Session>, Task<Session>, Option<crate::db::R<Session>>, Option<crate::db::R<Session>>),
    /// Source columns and the first page.
    Start(Task<(Vec<Col>, Outcome)>),
    Insert(Task<usize>, bool, u64),
    Fetch(Task<(Vec<Vec<Cell>>, bool)>, u64),
    Commit(Task<()>),
}

pub struct CopyDlg {
    src_conn: String,
    obj: ObjRef,
    tgt_conn: String,
    tgt_schema: String,
    tgt_name: String,
    create: bool,
    sessions: Option<(Session, Session)>,
    step: Option<Step>,
    src_cols: Vec<Col>,
    tgt_cols: Vec<Col>,
    done: usize,
    skipped: Vec<String>,
    error: Option<String>,
    finished: bool,
}

impl CopyDlg {
    pub fn new(conn: String, obj: ObjRef) -> CopyDlg {
        CopyDlg {
            tgt_conn: conn.clone(),
            src_conn: conn,
            tgt_name: obj.name.clone(),
            obj,
            tgt_schema: String::new(),
            create: true,
            sessions: None,
            step: None,
            src_cols: Vec::new(),
            tgt_cols: Vec::new(),
            done: 0,
            skipped: Vec::new(),
            error: None,
            finished: false,
        }
    }

    pub fn busy(&self) -> bool {
        self.step.is_some()
    }

    fn fail(&mut self, msg: String) {
        if let Some((_, t)) = &self.sessions {
            // nothing half-copied stays behind (a created table does, being DDL)
            t.run(&egui::Context::default(), |db| db.rollback());
        }
        self.error = Some(msg);
        self.step = None;
        self.sessions = None;
    }

    /// Insert a page on the target; `pre` runs first in the same job (CREATE TABLE).
    fn insert(&mut self, rows: Vec<Vec<Cell>>, more: bool, tag: u64, pre: Vec<String>, ctx: &egui::Context) {
        let Some((_, t)) = &self.sessions else { return };
        let d = t.dialect;
        let target = sql::qualified(&self.tgt_schema, &self.tgt_name, d);
        let cols = self.tgt_cols.clone();
        let src = self.src_cols.clone();
        let keep: Vec<usize> = (0..src.len()).filter(|&i| !binary(&src[i].ty)).collect();
        let rows: Vec<Vec<Cell>> = rows.into_iter().map(|r| keep.iter().map(|&i| convert(r.get(i).cloned().flatten(), &src[i].ty, d)).collect()).collect();
        let batch = if d == Dialect::Oracle { 100 } else { 500 };
        self.step = Some(Step::Insert(
            t.run(ctx, move |db| {
                for sql in &pre {
                    db.exec(sql, &[], 1)?;
                }
                for chunk in rows.chunks(batch) {
                    crate::import::insert_rows(db, &target, &cols, chunk, d)?;
                }
                Ok(rows.len())
            }),
            more,
            tag,
        ));
    }

    fn poll(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        match self.step.as_mut() {
            Some(Step::Connecting(a, b, ra, rb)) => {
                if ra.is_none() {
                    *ra = a.poll();
                }
                if rb.is_none() {
                    *rb = b.poll();
                }
                if ra.is_none() || rb.is_none() {
                    return;
                }
                let (ra, rb) = (ra.take().unwrap(), rb.take().unwrap());
                match (ra, rb) {
                    (Ok(sa), Ok(sb)) => {
                        if self.tgt_schema.trim().is_empty() {
                            self.tgt_schema = sb.schema.clone();
                        }
                        let obj = self.obj.clone();
                        let sel = format!("SELECT * FROM {}", sql::qualified(&obj.schema, &obj.name, sa.dialect));
                        self.step = Some(Step::Start(sa.run(&ctx, move |db| {
                            let info = db.info(&obj, InfoTab::Columns)?;
                            let cols: Vec<Col> = (0..info.rows.len())
                                .map(|r| Col { name: info.text(r, 0).into(), ty: info.text(r, 1).into(), numeric: crate::import::numeric_type(info.text(r, 1)) })
                                .collect();
                            Ok((cols, db.exec(&sel, &[], PAGE)?))
                        })));
                        self.sessions = Some((sa, sb));
                    }
                    (Err(e), _) | (_, Err(e)) => self.fail(e.msg),
                }
            }
            Some(Step::Start(t)) => {
                let Some(r) = t.poll() else { return };
                match r {
                    Ok((src, first)) => {
                        let Some((from, d)) = self.sessions.as_ref().map(|(s, t)| (s.dialect, t.dialect)) else { return };
                        self.skipped = src.iter().filter(|c| binary(&c.ty)).map(|c| c.name.clone()).collect();
                        self.tgt_cols = src
                            .iter()
                            .filter(|c| !binary(&c.ty))
                            .map(|c| {
                                let name = match d {
                                    Dialect::Oracle => c.name.to_uppercase(),
                                    Dialect::Postgres => c.name.to_lowercase(),
                                    Dialect::MySql => c.name.clone(),
                                };
                                let ty = map_type(&c.ty, from, d);
                                Col { name, numeric: crate::import::numeric_type(&ty), ty }
                            })
                            .collect();
                        self.src_cols = src;
                        let Outcome::Rows { table, more, tag } = first else { return self.fail("The table returned no rows.".into()) };
                        let mut pre = Vec::new();
                        if self.create {
                            let target = sql::qualified(self.tgt_schema.trim(), self.tgt_name.trim(), d);
                            let defs: Vec<String> = self.tgt_cols.iter().map(|c| format!("  {} {}", sql::ident(&c.name, d), c.ty)).collect();
                            pre.push(format!("CREATE TABLE {target} (\n{}\n)", defs.join(",\n")));
                        }
                        // one transaction for all rows (Oracle opens it by itself)
                        match d {
                            Dialect::Postgres => pre.push("BEGIN".into()),
                            Dialect::MySql => pre.push("START TRANSACTION".into()),
                            Dialect::Oracle => {}
                        }
                        self.insert(table.rows, more, tag, pre, &ctx);
                    }
                    Err(e) => self.fail(e.msg),
                }
            }
            Some(Step::Insert(t, more, tag)) => {
                let (more, tag) = (*more, *tag);
                let Some(r) = t.poll() else { return };
                match r {
                    Ok(n) => {
                        self.done += n;
                        let Some((s, t)) = &self.sessions else { return };
                        self.step = Some(if more {
                            Step::Fetch(s.run(&ctx, move |db| db.fetch(tag, PAGE)), tag)
                        } else {
                            Step::Commit(t.run(&ctx, |db| db.commit()))
                        });
                    }
                    Err(e) => self.fail(format!("After {}: {}", crate::sql::count(self.done, "row"), e.msg)),
                }
            }
            Some(Step::Fetch(t, tag)) => {
                let tag = *tag;
                let Some(r) = t.poll() else { return };
                match r {
                    Ok((rows, more)) => self.insert(rows, more, tag, Vec::new(), &ctx),
                    Err(e) => self.fail(e.msg),
                }
            }
            Some(Step::Commit(t)) => {
                let Some(r) = t.poll() else { return };
                match r {
                    Ok(()) => {
                        let mut note = format!("Copied {} into {}.{}.", crate::sql::count(self.done, "row"), self.tgt_schema, self.tgt_name);
                        if !self.skipped.is_empty() {
                            note.push_str(&format!(" Binary columns left out: {}.", self.skipped.join(", ")));
                        }
                        st.toast(note, ToastKind::Info);
                        st.live(&self.tgt_conn).tree.objects.remove(&(self.tgt_schema.clone(), ObjKind::Table));
                        self.finished = true;
                        self.step = None;
                        self.sessions = None;
                    }
                    Err(e) => self.fail(e.msg),
                }
            }
            None => {}
        }
    }

    /// Show the dialog; false once it is closed or the copy is done.
    pub fn ui(&mut self, ctx: &egui::Context, st: &mut State) -> bool {
        self.poll(st);
        let busy = self.busy();
        let mut open = true;
        let mut start = false;
        theme::modal(("copy", &self.obj.name), ctx).show(ctx, |ui| {
            ui.set_width(460.0);
            if theme::title_bar(ui, "Copy table", !busy) {
                open = false;
            }
            ui.label(RichText::new(format!("{}.{} from {}", self.obj.schema, self.obj.name, st.conn_name(&self.src_conn))).weak());
            ui.add_space(8.0);
            ui.add_enabled_ui(!busy, |ui| {
                egui::Grid::new("copy_form").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("To connection");
                    egui::ComboBox::from_id_salt("copy_conn").selected_text(st.conn_name(&self.tgt_conn)).width(ui.available_width()).show_ui(ui, |ui| {
                        for c in &st.store.conns {
                            ui.selectable_value(&mut self.tgt_conn, c.id.clone(), &c.name);
                        }
                    });
                    ui.end_row();
                    ui.label("Schema");
                    ui.add(crate::theme::line_edit(&mut self.tgt_schema).hint_text("the connection's own").desired_width(f32::INFINITY));
                    ui.end_row();
                    ui.label("Table");
                    ui.add(crate::theme::line_edit(&mut self.tgt_name).desired_width(f32::INFINITY));
                    ui.end_row();
                    ui.label("");
                    theme::check(ui, &mut self.create, "Create the table (otherwise add to an existing one)");
                    ui.end_row();
                });
            });
            if busy {
                ui.horizontal(|ui| {
                    theme::spinner(ui);
                    ui.label(format!("{} copied", crate::sql::count(self.done, "row")));
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            if let Some(e) = &self.error {
                ui.colored_label(theme::of(ui).err, e);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let p = theme::of(ui);
                    if !busy && ui.add_enabled(!self.tgt_name.trim().is_empty(), egui::Button::new(RichText::new("Copy").color(p.on_accent)).fill(p.accent)).clicked() {
                        start = true;
                    }
                    if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                        open = false;
                    }
                });
            });
        });
        if start {
            for s in [&mut self.tgt_schema, &mut self.tgt_name] {
                *s = s.trim().to_string();
            }
            // two connections of its own: no open transaction or cursor of the user is touched
            match (st.params(&self.src_conn), st.params(&self.tgt_conn)) {
                (Some(a), Some(b)) if st.main(&self.src_conn).is_some() && st.main(&self.tgt_conn).is_some() => {
                    self.error = None;
                    self.done = 0;
                    self.step = Some(Step::Connecting(Session::connect(a, ctx.clone()), Session::connect(b, ctx.clone()), None, None));
                }
                _ => {
                    st.connect(&self.src_conn);
                    st.connect(&self.tgt_conn);
                    self.error = Some("Connecting both sides; press Copy again when they are connected.".into());
                }
            }
        }
        if !busy && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        open && !self.finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SQL a copy runs, from each database into all three.
    #[test]
    #[ignore]
    fn live_cross_copy() {
        use crate::db::ConnectParams;
        let connect = |d| {
            let (port, svc, user, pw) = match d {
                Dialect::Oracle => (1521, "FREEPDB1", "scott", "tiger"),
                Dialect::Postgres => (5433, "admin", "admin", "admin"),
                Dialect::MySql => (3307, "demo", "demo", "demo"),
            };
            let p = ConnectParams { dialect: Some(d), host: "127.0.0.1".into(), port, service: svc.into(), user: user.into(), password: pw.into(), ..Default::default() };
            crate::db::connect(&p).unwrap().db
        };
        let long = "x".repeat(70_000);
        // its own source tables: other live tests rebuild hematite_t in parallel
        let sources = [
            (Dialect::MySql, "demo", "hematite_copy_src",
             "id INT PRIMARY KEY, name VARCHAR(30), d DATETIME, b VARBINARY(4), j JSON, f DOUBLE, u INT UNSIGNED, bu BIGINT UNSIGNED, e ENUM('a', 'point', '1'), t LONGTEXT, y TINYINT(1)",
             vec!["1, 'a', '2026-01-02 03:04:05', x'CAFE', '{\"n\": 1}', 0.5, 4294967295, 18446744073709551615, '1', REPEAT('x', 70000), 1", "2, 'O''Neil', NULL, NULL, NULL, 2, 0, 0, 'a', NULL, 0"]),
            (Dialect::Postgres, "public", "hematite_copy_src",
             "id int PRIMARY KEY, name varchar(30), b bytea, z timestamptz, i interval, a int[], n numeric, t text, ok boolean, u uuid, r real",
             vec!["1, 'a', NULL, '2026-01-02 03:04:05.25+02', '1 day 02:00', '{1,2}', 0.12345678901234567890123, repeat('x', 70000), true, 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 1.5", "2, NULL, NULL, '2026-01-02 03:04:05+00', NULL, NULL, 2, NULL, false, NULL, NULL"]),
            (Dialect::Oracle, "SCOTT", "HEMATITE_COPY_SRC",
             "ID NUMBER PRIMARY KEY, NAME VARCHAR2(30), F FLOAT, Z TIMESTAMP(3) WITH TIME ZONE, L TIMESTAMP WITH LOCAL TIME ZONE, I INTERVAL DAY TO SECOND, T CLOB, D DATE, B BINARY_DOUBLE, R RAW(4)",
             vec!["1, 'a', 0.12345678901234567890123, TIMESTAMP '2026-01-02 03:04:05.25 +02:00', TIMESTAMP '2026-01-02 03:04:05', INTERVAL '1 02:00:00' DAY TO SECOND, (SELECT XMLAGG(XMLELEMENT(E, RPAD('x', 3500, 'x')).EXTRACT('//text()')).GETCLOBVAL() FROM dual CONNECT BY LEVEL <= 20), TIMESTAMP '2026-01-02 03:04:05', 1.5, NULL", "2, NULL, NULL, TIMESTAMP '2026-01-02 03:04:05 +00:00', NULL, NULL, NULL, NULL, NULL, NULL"]),
        ];
        for (from, schema, name, defs, rows) in sources {
            let mut src = connect(from);
            let source = sql::qualified(schema, name, from);
            let _ = src.exec(&format!("DROP TABLE {source}"), &[], 1);
            src.exec(&format!("CREATE TABLE {source} ({defs})"), &[], 1).unwrap_or_else(|e| panic!("{from:?}: {}", e.msg));
            for r in rows {
                src.exec(&format!("INSERT INTO {source} VALUES ({r})"), &[], 1).unwrap_or_else(|e| panic!("{from:?}: {}", e.msg));
            }
            src.commit().unwrap();
            let obj = ObjRef { kind: ObjKind::Table, schema: schema.into(), name: name.into() };
            let info = src.info(&obj, InfoTab::Columns).unwrap();
            let cols: Vec<Col> = (0..info.rows.len()).map(|r| Col { name: info.text(r, 0).into(), ty: info.text(r, 1).into(), numeric: false }).collect();
            let Outcome::Rows { table, .. } = src.exec(&format!("SELECT * FROM {source}"), &[], 100_000).unwrap() else { panic!() };
            for (d, schema) in [(Dialect::Oracle, "SCOTT"), (Dialect::Postgres, "public"), (Dialect::MySql, "demo")] {
                let mut db = connect(d);
                let name = if d == Dialect::Oracle { "HEMATITE_COPY" } else { "hematite_copy" };
                let target = sql::qualified(schema, name, d);
                let _ = db.exec(&format!("DROP TABLE {target}"), &[], 1);
                let keep: Vec<usize> = (0..cols.len()).filter(|&i| !binary(&cols[i].ty)).collect();
                let tcols: Vec<Col> = keep
                    .iter()
                    .map(|&i| {
                        let ty = map_type(&cols[i].ty, from, d);
                        let n = if d == Dialect::Oracle { cols[i].name.to_uppercase() } else { cols[i].name.to_lowercase() };
                        Col { name: n, numeric: crate::import::numeric_type(&ty), ty }
                    })
                    .collect();
                let defs: Vec<String> = tcols.iter().map(|c| format!("{} {}", sql::ident(&c.name, d), c.ty)).collect();
                db.exec(&format!("CREATE TABLE {target} ({})", defs.join(", ")), &[], 1).unwrap_or_else(|e| panic!("{from:?} to {d:?}: {}\n{defs:?}", e.msg));
                let rows: Vec<Vec<Cell>> = table.rows.iter().map(|r| keep.iter().map(|&i| convert(r[i].clone(), &cols[i].ty, d)).collect()).collect();
                crate::import::insert_rows(db.as_mut(), &target, &tcols, &rows, d).unwrap_or_else(|e| panic!("{from:?} to {d:?}: {}", e.msg));
                db.commit().unwrap();
                let copy = db.query(&format!("SELECT * FROM {target} ORDER BY 1"), &[]).unwrap();
                assert_eq!(copy.rows.len(), 2, "{from:?} to {d:?}");
                let t = tcols.iter().position(|c| c.name.eq_ignore_ascii_case("t")).unwrap();
                assert!(copy.rows[0][t].as_deref() == Some(&long), "{from:?} to {d:?}: long text");
                let short = |rows: &[Vec<Cell>]| -> Vec<Vec<Cell>> { rows.iter().map(|r| r.iter().enumerate().filter(|(i, _)| *i != t).map(|(_, v)| v.clone()).collect()).collect() };
                let row = format!("{:?}", short(&copy.rows)[0]);
                eprintln!("{from:?} to {d:?}\n  {defs:?}\n  {row}");
                if from == Dialect::Oracle {
                    assert!(row.contains("2026-01-02 03:04:05") && row.contains("1.5"), "{d:?}: {row}");
                }
                if from == d {
                    // nothing gets lost within one kind of database
                    let types: Vec<&str> = tcols.iter().map(|c| c.ty.as_str()).collect();
                    assert_eq!(types, keep.iter().map(|&i| cols[i].ty.as_str()).collect::<Vec<_>>());
                    let kept: Vec<Vec<Cell>> = table.rows.iter().map(|r| keep.iter().map(|&i| r[i].clone()).collect()).collect();
                    assert_eq!(short(&kept), short(&copy.rows), "{d:?}");
                }
                db.exec(&format!("DROP TABLE {target}"), &[], 1).unwrap();
            }
            src.exec(&format!("DROP TABLE {source}"), &[], 1).unwrap();
        }
    }

    #[test]
    fn type_mapping() {
        use Dialect::*;
        for (ty, from, to, want) in [
            ("VARCHAR2(30)", Oracle, Postgres, "varchar(30)"),
            ("VARCHAR2(30 CHAR)", Oracle, MySql, "VARCHAR(30)"),
            ("NUMBER(7,2)", Oracle, MySql, "DECIMAL(7,2)"),
            ("NUMBER", Oracle, Postgres, "numeric"),
            ("DATE", Oracle, Postgres, "timestamp(0)"),
            ("DATE", Oracle, MySql, "DATETIME"),
            ("date", Postgres, Oracle, "DATE"),
            ("BINARY_DOUBLE", Oracle, Postgres, "double precision"),
            ("FLOAT", Oracle, Postgres, "numeric"),
            ("FLOAT", Oracle, MySql, "DOUBLE"),
            ("float", MySql, Postgres, "REAL"),
            ("int", MySql, Oracle, "NUMBER(10)"),
            ("int unsigned", MySql, Postgres, "BIGINT"),
            ("bigint unsigned", MySql, Postgres, "numeric(20)"),
            ("character varying(10)", Postgres, Oracle, "VARCHAR2(10 CHAR)"),
            ("timestamp without time zone", Postgres, MySql, "DATETIME(6)"),
            ("timestamp with time zone", Postgres, MySql, "DATETIME(6)"),
            ("timestamp with time zone", Postgres, Oracle, "TIMESTAMP WITH TIME ZONE"),
            ("TIMESTAMP(6) WITH TIME ZONE", Oracle, Postgres, "timestamptz"),
            ("boolean", Postgres, Oracle, "NUMBER(1)"),
            ("jsonb", Postgres, MySql, "JSON"),
            ("datetime", MySql, Oracle, "TIMESTAMP"),
            ("text", Postgres, MySql, "LONGTEXT"),
            // the same kind of database keeps the type, unless someone made it
            ("timestamp(3) with time zone", Postgres, Postgres, "timestamp(3) with time zone"),
            ("integer[]", Postgres, Postgres, "integer[]"),
            ("mood", Postgres, Postgres, "text"),
            ("enum('a','B')", MySql, MySql, "enum('a','B')"),
            ("tinyint(1)", MySql, MySql, "tinyint(1)"),
            ("LONG", Oracle, Oracle, "CLOB"),
        ] {
            assert_eq!(map_type(ty, from, to), want, "{ty}");
        }
        assert!(binary("bytea") && binary("BLOB") && !binary("varchar(10)") && !binary("BINARY_DOUBLE"));
        for (v, to, want) in [("t", Oracle, "1"), ("f", MySql, "0"), ("TRUE", MySql, "1"), ("t", Postgres, "t")] {
            assert_eq!(convert(Some(v.into()), "boolean", to).as_deref(), Some(want));
        }
        for (v, to, want) in [
            ("2026-01-02 03:04:05+01", MySql, "2026-01-02 03:04:05"),
            ("2026-01-02 03:04:05.5+01", Oracle, "2026-01-02 03:04:05.5 +01:00"),
            ("2026-01-02 03:04:05 +05:30", MySql, "2026-01-02 03:04:05"),
            ("2026-01-02 03:04:05-02:30", Oracle, "2026-01-02 03:04:05 -02:30"),
            ("2026-01-02 03:04:05+01", Postgres, "2026-01-02 03:04:05+01"),
        ] {
            assert_eq!(convert(Some(v.into()), "timestamp with time zone", to).as_deref(), Some(want));
        }
    }
}
