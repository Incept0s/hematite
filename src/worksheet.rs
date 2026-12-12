//! A SQL worksheet tab: editor on top, results, script output, DBMS output
//! and explain plan below.

use crate::app::{Action, State, ToastKind, next_id};
use crate::db::{Cell, Db, ObjKind, ObjRef, Outcome, R, Table, Task};
use crate::editor::{CompItem, CompKind, CompRequest, Completion, Editor};
use crate::grid::{self, ExportDlg, Grid};
use crate::sql::{self, Dialect, Tok};
use crate::store::HistoryItem;
use crate::theme;
use egui::{Key, Modifiers, RichText};
use egui_phosphor::regular as icon;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Results,
    Script,
    Output,
    Plan,
}

#[derive(Clone)]
struct Item {
    sql: String,
    /// Byte offset of the statement in the editor text when the run started.
    start: usize,
    binds: Option<Vec<(String, Option<String>)>>,
}

pub struct Step {
    outcome: R<Outcome>,
    output: Vec<String>,
    ms: u64,
    serveroutput: Option<bool>,
}

struct Run {
    conn: String,
    queue: VecDeque<Item>,
    current: Option<(Item, Task<Step>)>,
    script: bool,
    started: Instant,
    done: usize,
    errors: usize,
}

struct ResultTab {
    grid: Grid,
    sql: String,
    fetch: Option<Task<(Vec<Vec<Cell>>, bool)>>,
    fetch_all: bool,
}

struct BindPrompt {
    item: Item,
    names: Vec<String>,
    values: Vec<String>,
    nulls: Vec<bool>,
}

pub struct Worksheet {
    pub id: u64,
    pub conn: Option<String>,
    pub title: String,
    pub path: Option<PathBuf>,
    /// Text as last saved to `path`.
    pub saved: Option<String>,
    pub editor: Editor,
    run: Option<Run>,
    results: Vec<ResultTab>,
    active_result: usize,
    script: String,
    output: String,
    output_unread: bool,
    plan: Option<Grid>,
    plan_task: Option<(usize, Task<Table>)>,
    pane: Pane,
    last: String,
    bind_prompt: Option<BindPrompt>,
    bind_values: HashMap<String, Option<String>>,
    export: Option<(usize, ExportDlg)>,
    save_task: Option<Task<Option<PathBuf>>>,
    tx_task: Option<(bool, Task<()>)>,
    results_h: f32,
}

static SHEET_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

fn sheet_title() -> String {
    format!("Worksheet {}", SHEET_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Number new worksheets after the highest "Worksheet N" restored from last time.
pub fn reserve_titles<'a>(titles: impl Iterator<Item = &'a str>) {
    let max = titles.filter_map(|t| t.strip_prefix("Worksheet ")?.parse::<usize>().ok()).max().unwrap_or(0);
    SHEET_N.store(max + 1, std::sync::atomic::Ordering::Relaxed);
}

/// Runs on the session thread: SQL*Plus commands, the statement, DBMS output.
fn exec_step(db: &mut dyn Db, sql: &str, binds: &[(String, Option<String>)], fetch: usize) -> R<Step> {
    let t0 = Instant::now();
    let d = db.dialect();
    let words = sql::leading_words(sql, d, 3);
    let mut serveroutput = None;
    let outcome = if d == Dialect::Oracle && sql::is_sqlplus(&words) {
        sqlplus(db, sql, &words, &mut serveroutput, fetch)
    } else {
        db.exec(sql, binds, fetch)
    };
    let output = db.take_output().unwrap_or_default();
    Ok(Step { outcome, output, ms: t0.elapsed().as_millis() as u64, serveroutput })
}

fn sqlplus(db: &mut dyn Db, sql: &str, words: &[String], serveroutput: &mut Option<bool>, fetch: usize) -> R<Outcome> {
    let rest = |n: usize| {
        let mut s = sql.trim();
        for _ in 0..n {
            s = s.split_once(char::is_whitespace).map_or("", |(_, r)| r).trim_start();
        }
        s.trim_end_matches(';').trim().to_string()
    };
    match words[0].as_str() {
        "SET" if words.get(1).is_some_and(|w| w.starts_with("SERVEROUT")) => {
            let on = words.get(2).is_some_and(|w| w == "ON");
            db.set_output(on)?;
            *serveroutput = Some(on);
            Ok(Outcome::Done(String::new()))
        }
        "PROMPT" => Ok(Outcome::Done(rest(1))),
        "EXEC" | "EXECUTE" => db.exec(&format!("BEGIN {}; END;", rest(1)), &[], fetch),
        "DESC" | "DESCRIBE" => {
            let target = rest(1);
            let (schema, name) = match target.split_once('.') {
                Some((s, n)) => (Some(norm(s)), norm(n)),
                None => (None, norm(&target)),
            };
            let schema = match schema {
                Some(s) => s,
                None => db.query("SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual", &[])?.text(0, 0).to_string(),
            };
            let cols = db.info(&ObjRef { kind: ObjKind::Table, schema, name: name.clone() }, crate::db::InfoTab::Columns)?;
            if cols.rows.is_empty() {
                return Err(crate::db::DbError::new(format!("ERROR: object {name} does not exist")));
            }
            let mk = |n: &str| crate::db::Col { name: n.into(), ty: String::new(), numeric: false };
            let rows = (0..cols.rows.len())
                .map(|r| {
                    vec![
                        Some(cols.text(r, 0).to_string()),
                        Some(if cols.text(r, 2) == "N" { "NOT NULL".into() } else { String::new() }),
                        Some(cols.text(r, 1).to_string()),
                    ]
                })
                .collect();
            Ok(Outcome::Done(text_table(&Table { cols: vec![mk("Name"), mk("Null?"), mk("Type")], rows }, "")))
        }
        w => Ok(Outcome::Done(format!("{w} skipped: this SQL*Plus command is not supported."))),
    }
}

/// Oracle folds unquoted names to upper case.
fn norm(name: &str) -> String {
    let n = name.trim();
    if n.starts_with('"') { n.trim_matches('"').to_string() } else { n.to_uppercase() }
}

/// What a successful statement does to the open transaction.
fn tx_effect(sql: &str, d: Dialect, autocommit: bool) -> Option<bool> {
    let w = sql::leading_words(sql, d, 2);
    let first = w.first().map(String::as_str).unwrap_or("");
    match first {
        "ROLLBACK" if w.get(1).is_some_and(|x| x == "TO") => None,
        "COMMIT" | "ROLLBACK" | "END" | "ABORT" => Some(false),
        _ if autocommit => None,
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "BEGIN" | "DECLARE" | "CALL" | "EXEC" | "EXECUTE" | "LOCK" | "DO" => {
            Some(true)
        }
        "SELECT" if sql.to_uppercase().contains("FOR UPDATE") => Some(true),
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "GRANT" | "REVOKE" | "RENAME" | "COMMENT" | "ANALYZE" | "PURGE" => {
            Some(d == Dialect::Postgres)
        }
        _ => None,
    }
}

/// SQL*Plus-like text table for script output.
fn text_table(t: &Table, null: &str) -> String {
    let cell = |c: &Cell| c.as_deref().map_or(null.to_string(), |v| v.lines().next().unwrap_or("").chars().take(60).collect());
    let widths: Vec<usize> = (0..t.cols.len())
        .map(|c| {
            t.rows.iter().map(|r| cell(&r[c]).chars().count()).chain([t.cols[c].name.chars().count()]).max().unwrap_or(1).min(60)
        })
        .collect();
    let pad = |s: &str, w: usize, right: bool| {
        let n = s.chars().count();
        let fill = " ".repeat(w.saturating_sub(n));
        if right { format!("{fill}{s}") } else { format!("{s}{fill}") }
    };
    let mut out = String::new();
    let line = |vals: Vec<String>| vals.join(" ").trim_end().to_string() + "\n";
    out.push_str(&line(t.cols.iter().zip(&widths).map(|(c, w)| pad(&c.name, *w, false)).collect()));
    out.push_str(&line(widths.iter().map(|w| "-".repeat(*w)).collect()));
    for r in &t.rows {
        out.push_str(&line(t.cols.iter().zip(&widths).zip(r).map(|((c, w), v)| pad(&cell(v), *w, c.numeric)).collect()));
    }
    out
}

/// Table name an alias stands for, from the FROM/JOIN clauses of a statement.
fn resolve_alias(stmt: &str, alias: &str, d: Dialect) -> Option<String> {
    let toks: Vec<_> = sql::tokenize(stmt, d).into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
    let text = |i: usize| &stmt[toks[i].start..toks[i].end];
    for i in 1..toks.len() {
        if toks[i].kind != Tok::Word || !text(i).eq_ignore_ascii_case(alias) {
            continue;
        }
        let mut j = i - 1;
        if text(j).eq_ignore_ascii_case("AS") && j > 0 {
            j -= 1;
        }
        if !matches!(toks[j].kind, Tok::Word | Tok::Quoted) || sql::KEYWORDS.contains(&text(j).to_uppercase().as_str()) {
            continue;
        }
        let mut name = text(j).to_string();
        if j >= 2 && text(j - 1) == "." {
            name = format!("{}.{name}", text(j - 2));
        }
        return Some(name);
    }
    None
}

/// Tables named after FROM, JOIN, UPDATE and INTO.
fn statement_tables(stmt: &str, d: Dialect) -> Vec<String> {
    let toks: Vec<_> = sql::tokenize(stmt, d).into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
    let mut out = Vec::new();
    let mut in_from = false;
    for i in 0..toks.len() {
        let w = stmt[toks[i].start..toks[i].end].to_uppercase();
        if matches!(w.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO") {
            in_from = w == "FROM";
            if let Some(n) = toks.get(i + 1).filter(|t| matches!(t.kind, Tok::Word | Tok::Quoted)) {
                out.push(stmt[n.start..n.end].to_string());
            }
        } else if in_from && w == "," {
            if let Some(n) = toks.get(i + 1).filter(|t| matches!(t.kind, Tok::Word | Tok::Quoted)) {
                out.push(stmt[n.start..n.end].to_string());
            }
        } else if matches!(w.as_str(), "WHERE" | "GROUP" | "ORDER" | "HAVING" | "CONNECT" | "START" | "UNION" | "MINUS") {
            in_from = false;
        }
    }
    out
}

impl Worksheet {
    pub fn new(conn: Option<String>, text: String, path: Option<PathBuf>) -> Worksheet {
        let id = next_id();
        let title = path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_else(sheet_title);
        Worksheet {
            id,
            conn,
            title,
            path,
            saved: None,
            editor: Editor::new(egui::Id::unique(("editor", id)), text),
            run: None,
            results: Vec::new(),
            active_result: 0,
            script: String::new(),
            output: String::new(),
            output_unread: false,
            plan: None,
            plan_task: None,
            pane: Pane::Results,
            last: String::new(),
            bind_prompt: None,
            bind_values: HashMap::new(),
            export: None,
            save_task: None,
            tx_task: None,
            results_h: 300.0,
        }
    }

    pub fn is_dirty(&self) -> bool {
        match &self.saved {
            Some(s) => *s != self.editor.text,
            None => self.path.is_some() || !self.editor.text.trim().is_empty(),
        }
    }

    pub fn status_line(&self) -> String {
        let (l, c) = sql::line_col(&self.editor.text, self.editor.cursor_byte());
        if self.last.is_empty() { format!("Ln {l}, Col {c}") } else { format!("{}   ·   Ln {l}, Col {c}", self.last) }
    }

    fn dialect(&self, st: &State) -> Dialect {
        self.conn.as_deref().map_or(Dialect::Oracle, |c| st.dialect(c))
    }

    /// Statement under the cursor, or the selection; byte ranges in the editor.
    fn target(&self, d: Dialect, script: bool) -> Vec<sql::Stmt> {
        let text = &self.editor.text;
        if let Some((a, b)) = self.editor.selection_bytes() {
            return sql::split(&text[a..b], d).into_iter().map(|s| sql::Stmt { start: s.start + a, end: s.end + a }).collect();
        }
        let all = sql::split(text, d);
        if script { all } else { sql::statement_at(&all, self.editor.cursor_byte()).into_iter().collect() }
    }

    fn start_run(&mut self, st: &mut State, script: bool) {
        let Some(conn) = self.conn.clone() else {
            st.toast("Choose a connection for this worksheet first.", ToastKind::Error);
            return;
        };
        if self.run.is_some() {
            return;
        }
        let d = self.dialect(st);
        let stmts = self.target(d, script);
        if stmts.is_empty() {
            st.toast("Nothing to run.", ToastKind::Info);
            return;
        }
        let queue: VecDeque<Item> =
            stmts.iter().map(|s| Item { sql: s.text(&self.editor.text).to_string(), start: s.start, binds: None }).collect();
        if !script {
            self.results.clear();
            self.active_result = 0;
        }
        self.editor.error_line = None;
        if !self.script.is_empty() {
            self.script.push('\n');
        }
        st.connect(&conn);
        self.run = Some(Run {
            conn,
            queue,
            current: None,
            script,
            started: Instant::now(),
            done: 0,
            errors: 0,
        });
        self.last = "Running…".into();
    }

    fn pump(&mut self, st: &mut State) {
        let fetch = st.store.settings.fetch_size;
        let script_rows = st.store.settings.script_rows;
        let ctx = st.ctx.clone();
        loop {
            let Some(run) = self.run.as_mut() else { return };
            if let Some((item, task)) = run.current.as_mut() {
                let Some(r) = task.poll() else { return };
                let item = item.clone();
                run.current = None;
                let step = r.unwrap_or_else(|e| Step { outcome: Err(e), output: Vec::new(), ms: 0, serveroutput: None });
                self.finish_step(st, item, step);
                continue;
            }
            if self.bind_prompt.is_some() {
                return;
            }
            let run = self.run.as_mut().unwrap();
            let Some(sess) = st.main(&run.conn) else {
                if !st.is_connecting(&run.conn) && !st.awaiting_password(&run.conn) {
                    // the connection was refused or the password prompt cancelled
                    let err = st.conns.get(&run.conn).and_then(|l| l.error.clone()).unwrap_or_else(|| "cancelled".into());
                    self.script.push_str(&format!("Not connected: {err}\n"));
                    self.pane = Pane::Script;
                    self.last = "Not connected".into();
                    self.run = None;
                }
                return;
            };
            let Some(mut item) = run.queue.pop_front() else {
                let ms = run.started.elapsed().as_millis();
                self.last = if run.errors > 0 {
                    format!("{} statement(s), {} failed, {ms} ms", run.done, run.errors)
                } else {
                    format!("{} statement(s) in {ms} ms", run.done)
                };
                self.run = None;
                return;
            };
            let d = sess.dialect;
            if item.binds.is_none() {
                let names = sql::binds(&item.sql, d);
                if names.is_empty() {
                    item.binds = Some(Vec::new());
                } else {
                    let values = names.iter().map(|n| self.bind_values.get(&n.to_uppercase()).cloned().flatten().unwrap_or_default()).collect();
                    let nulls = names.iter().map(|n| matches!(self.bind_values.get(&n.to_uppercase()), Some(None))).collect();
                    self.bind_prompt = Some(BindPrompt { item, names, values, nulls });
                    return;
                }
            }
            let n = if run.script { script_rows } else { fetch };
            let sql = item.sql.clone();
            let binds = item.binds.clone().unwrap_or_default();
            if run.done == 0 {
                run.started = Instant::now(); // not counting the wait for a connection or binds
            }
            let task = sess.run(&ctx, move |db| exec_step(db, &sql, &binds, n));
            run.current = Some((item, task));
        }
    }

    fn finish_step(&mut self, st: &mut State, item: Item, step: Step) {
        let conn = self.run.as_ref().map(|r| r.conn.clone()).unwrap_or_default();
        let script = self.run.as_ref().is_some_and(|r| r.script);
        let d = st.dialect(&conn);
        let null = st.store.settings.null_text.clone();
        if !step.output.is_empty() {
            for l in &step.output {
                self.output.push_str(l);
                self.output.push('\n');
            }
            if self.pane != Pane::Output {
                self.output_unread = true;
            }
        }
        if let Some(on) = step.serveroutput {
            self.script.push_str(if on { "Server output is on.\n" } else { "Server output is off.\n" });
        }
        let ok = step.outcome.is_ok();
        st.store.add_history(HistoryItem {
            at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            conn: st.conn_name(&conn),
            sql: item.sql.clone(),
            ok,
            ms: step.ms,
        });
        if let Some(run) = self.run.as_mut() {
            run.done += 1;
            run.errors += usize::from(!ok);
        }
        match step.outcome {
            Ok(Outcome::Rows { table, more, tag }) => {
                if script {
                    self.script.push_str(&text_table(&table, &null));
                    let n = table.rows.len();
                    self.script.push_str(&format!(
                        "\n{}{}\n\n",
                        sql::rows_message(n as u64, "selected"),
                        if more { " More rows exist; run the statement alone to page through them." } else { "" }
                    ));
                    self.pane = Pane::Script;
                } else {
                    let first = item.sql.lines().next().unwrap_or("").to_string();
                    self.results.push(ResultTab { grid: Grid::new(table, more, tag), sql: first, fetch: None, fetch_all: false });
                    self.active_result = self.results.len() - 1;
                    self.pane = Pane::Results;
                }
                self.last = format!("Fetched in {} ms", step.ms);
            }
            Ok(Outcome::Count { n, verb }) => {
                let msg = sql::rows_message(n, verb);
                self.script.push_str(&format!("{msg}\n\n"));
                self.last = format!("{msg} {} ms", step.ms);
                if !script {
                    self.pane = Pane::Script;
                }
            }
            Ok(Outcome::Done(msg)) => {
                if !msg.is_empty() {
                    self.script.push_str(&format!("{msg}\n\n"));
                }
                if !script {
                    self.pane = Pane::Script;
                }
                self.last = format!("{} {} ms", msg.lines().next().unwrap_or(""), step.ms);
            }
            Err(e) => {
                let (line, _) = sql::line_col(&self.editor.text, item.start);
                self.script.push_str(&format!("Error starting at line : {line} in command -\n{}\n", item.sql));
                if let Some(off) = e.offset {
                    let pos = item.start + off.min(item.sql.len());
                    let (l, c) = sql::line_col(&self.editor.text, pos);
                    self.script.push_str(&format!("Error at Command Line : {l} Column : {c}\n"));
                    if self.editor.error_line.is_none() && self.editor.text.get(item.start..item.start + item.sql.len()) == Some(&item.sql) {
                        self.editor.error_line = Some(l - 1);
                        self.editor.select_bytes(pos, pos);
                    }
                } else if self.editor.error_line.is_none() {
                    self.editor.error_line = Some(line - 1);
                }
                self.script.push_str(&format!("Error report -\n{}\n\n", e.msg));
                self.pane = Pane::Script;
                self.last = e.msg.lines().next().unwrap_or("").to_string();
            }
        }
        if ok && let Some(live) = st.conns.get_mut(&conn) {
            if let Some(pending) = tx_effect(&item.sql, d, live.autocommit) {
                live.tx_pending = pending;
            }
            if sql::leading_words(&item.sql, d, 1).first().is_some_and(|w| matches!(w.as_str(), "CREATE" | "DROP" | "ALTER" | "RENAME")) {
                live.tree.invalidate();
                live.names = None;
                live.columns.clear();
            }
        }
    }

    fn explain(&mut self, st: &mut State) {
        let Some(conn) = self.conn.clone() else { return };
        let d = self.dialect(st);
        let Some(target) = self.target(d, false).into_iter().next() else { return };
        let sql = target.text(&self.editor.text).to_string();
        let ctx = st.ctx.clone();
        match st.main(&conn) {
            Some(s) => {
                self.plan_task = Some((target.start, s.run(&ctx, move |db| db.explain(&sql))));
                self.last = "Explaining…".into();
            }
            None => st.connect(&conn),
        }
    }

    fn format_sql(&mut self, st: &mut State) {
        let d = self.dialect(st);
        let range = self.editor.selection_bytes().or_else(|| self.target(d, false).first().map(|s| (s.start, s.end)));
        let Some((a, b)) = range else { return };
        let text = &self.editor.text[a..b];
        let words = sql::leading_words(text, d, 6);
        if d == Dialect::Oracle && (sql::plsql_object(text).is_some() || matches!(words.first().map(String::as_str), Some("BEGIN" | "DECLARE"))) {
            st.toast("PL/SQL blocks are left as they are.", ToastKind::Info);
            return;
        }
        let opts = sqlformat::FormatOptions {
            indent: sqlformat::Indent::Spaces(2),
            uppercase: Some(true),
            lines_between_queries: 2,
            ..Default::default()
        };
        let out = sqlformat::format(text, &sqlformat::QueryParams::None, &opts);
        self.editor.replace_bytes(a, b, &out, a, a + out.len());
    }

    fn complete(&mut self, st: &mut State, req: CompRequest) {
        let d = self.dialect(st);
        let pre = req.prefix.to_uppercase();
        let hit = |s: &str| s.to_uppercase().starts_with(&pre);
        let mut items: Vec<CompItem> = Vec::new();
        let conn = self.conn.clone().filter(|c| st.main(c).is_some());
        let stmt = self.target(d, false).first().map(|s| s.text(&self.editor.text).to_string()).unwrap_or_default();
        let fold = |n: &str| match d {
            _ if n.starts_with('"') => n.trim_matches('"').to_string(),
            Dialect::Oracle => n.to_uppercase(),
            Dialect::Postgres => n.to_lowercase(),
            Dialect::MySql => n.trim_matches('`').to_string(),
        };
        if let Some(conn) = &conn {
            let schema = st.main(conn).map(|s| s.schema.clone()).unwrap_or_default();
            let split = |name: &str| match name.split_once('.') {
                Some((s, t)) => (fold(s), fold(t)),
                None => (schema.clone(), fold(name)),
            };
            if let Some(q) = &req.qualifier {
                let table = resolve_alias(&stmt, q, d).unwrap_or_else(|| q.clone());
                let (s, t) = split(&table);
                match st.table_columns(conn, &s, &t) {
                    Some(cols) => {
                        items.extend(cols.iter().filter(|(n, _)| hit(n)).map(|(n, _)| CompItem { text: n.clone(), kind: CompKind::Column }))
                    }
                    None => items.push(CompItem { text: "Loading columns…".into(), kind: CompKind::Loading }),
                }
            } else {
                for t in statement_tables(&stmt, d) {
                    let (s, t) = split(&t);
                    if let Some(cols) = st.table_columns(conn, &s, &t) {
                        items.extend(cols.iter().filter(|(n, _)| hit(n)).map(|(n, _)| CompItem { text: n.clone(), kind: CompKind::Column }));
                    }
                }
                if let Some(names) = st.completion_names(conn) {
                    items.extend(names.iter().filter(|n| hit(n)).map(|n| CompItem { text: n.clone(), kind: CompKind::Object }));
                }
            }
        }
        if req.qualifier.is_none() && !pre.is_empty() {
            items.extend(sql::KEYWORDS.iter().filter(|k| k.starts_with(&pre)).map(|k| CompItem { text: k.to_string(), kind: CompKind::Keyword }));
            items.extend(sql::FUNCTIONS.iter().filter(|k| k.starts_with(&pre)).map(|k| CompItem { text: k.to_string(), kind: CompKind::Function }));
        }
        let mut seen = std::collections::HashSet::new();
        items.retain(|i| seen.insert(i.text.to_uppercase()));
        items.truncate(200);
        if items.len() == 1 && items[0].text.eq_ignore_ascii_case(&req.prefix) {
            items.clear(); // the word is already complete
        }
        let sel = self.editor.completion.as_ref().map_or(0, |c| c.sel).min(items.len().saturating_sub(1));
        self.editor.completion = (!items.is_empty()).then_some(Completion { items, sel });
    }

    fn save(&mut self, st: &mut State, as_new: bool) {
        match (&self.path, as_new) {
            (Some(p), false) => match std::fs::write(p, &self.editor.text) {
                Ok(()) => {
                    self.saved = Some(self.editor.text.clone());
                    st.toast(format!("Saved {}", p.display()), ToastKind::Info);
                }
                Err(e) => st.toast(format!("Could not save {}: {e}", p.display()), ToastKind::Error),
            },
            _ => {
                let name = format!("{}.sql", self.title.trim_end_matches(".sql"));
                self.save_task = Some(Task::spawn(&st.ctx, move || {
                    Ok(rfd::FileDialog::new().add_filter("SQL", &["sql"]).set_file_name(name).save_file())
                }));
            }
        }
    }

    fn shortcuts(&mut self, ui: &egui::Ui, st: &mut State) {
        let ctx = ui.ctx();
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter) || pressed(Modifiers::NONE, Key::F5) {
            self.start_run(st, true);
        } else if pressed(Modifiers::COMMAND, Key::Enter) {
            self.start_run(st, false);
        }
        if pressed(Modifiers::NONE, Key::F10) || pressed(Modifiers::COMMAND, Key::E) {
            self.explain(st);
        }
        if pressed(Modifiers::NONE, Key::F11) {
            self.end_tx(st, true);
        }
        if pressed(Modifiers::NONE, Key::F12) {
            self.end_tx(st, false);
        }
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::F) {
            self.format_sql(st);
        }
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
            self.save(st, true);
        } else if pressed(Modifiers::COMMAND, Key::S) {
            self.save(st, false);
        }
    }

    fn end_tx(&mut self, st: &mut State, commit: bool) {
        let Some(conn) = self.conn.clone() else { return };
        if let Some(t) = st.end_tx(&conn, commit) {
            self.tx_task = Some((commit, t));
        }
    }

    fn poll_tasks(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        for rt in &mut self.results {
            if let Some(r) = rt.fetch.as_mut().and_then(|t| t.poll()) {
                rt.fetch = None;
                match r {
                    Ok((rows, more)) => {
                        rt.grid.append(rows, more);
                        if more && rt.fetch_all {
                            let tag = rt.grid.tag;
                            if let Some(s) = self.conn.as_deref().and_then(|c| st.main(c)) {
                                rt.grid.fetching = true;
                                rt.fetch = Some(s.run(&ctx, move |db| db.fetch(tag, 5000)));
                            }
                        } else {
                            rt.fetch_all = false;
                        }
                    }
                    Err(e) => {
                        rt.grid.fetching = false;
                        rt.grid.more = false;
                        rt.fetch_all = false;
                        st.toast(e.msg, ToastKind::Error);
                    }
                }
            }
        }
        if let Some((start, t)) = self.plan_task.as_mut()
            && let Some(r) = t.poll()
        {
            let start = *start;
            self.plan_task = None;
            match r {
                Ok(table) => {
                    self.plan = Some(Grid::new(table, false, 0));
                    self.pane = Pane::Plan;
                    self.last = "Explain plan ready".into();
                }
                Err(e) => {
                    let (l, _) = sql::line_col(&self.editor.text, start);
                    self.script.push_str(&format!("Error explaining the statement at line {l}:\n{}\n\n", e.msg));
                    self.pane = Pane::Script;
                    self.last = e.msg;
                }
            }
        }
        if let Some((commit, t)) = self.tx_task.as_mut()
            && let Some(r) = t.poll()
        {
            let commit = *commit;
            self.tx_task = None;
            match r {
                Ok(()) => {
                    let msg = if commit { "Commit complete." } else { "Rollback complete." };
                    self.script.push_str(&format!("{msg}\n\n"));
                    self.last = msg.into();
                }
                Err(e) => st.toast(e.msg, ToastKind::Error),
            }
        }
        if let Some(r) = self.save_task.as_mut().and_then(|t| t.poll()) {
            self.save_task = None;
            if let Ok(Some(path)) = r {
                self.title = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.path = Some(path);
                self.save(st, false);
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        let running = self.run.is_some();
        ui.horizontal_wrapped(|ui| {
            let name = self.conn.as_deref().map(|c| st.conn_name(c)).unwrap_or_else(|| "Choose connection".into());
            let before = self.conn.clone();
            egui::ComboBox::from_id_salt(("sheet_conn", self.id)).selected_text(format!("{}  {name}", icon::DATABASE)).width(200.0).show_ui(ui, |ui| {
                for c in &st.store.conns {
                    ui.selectable_value(&mut self.conn, Some(c.id.clone()), &c.name);
                }
            });
            if self.conn != before {
                if let Some(c) = self.conn.clone() {
                    st.connect(&c);
                }
            }
            let connected = self.conn.as_deref().is_some_and(|c| st.main(c).is_some());
            if let Some(c) = self.conn.as_deref() {
                if st.is_connecting(c) {
                    ui.spinner();
                } else if !connected && ui.button(format!("{}  Connect", icon::PLUG)).clicked() {
                    st.connect(c);
                }
            }
            ui.separator();
            let run_btn = ui.add_enabled(!running, egui::Button::new(RichText::new(format!("{}  Run", icon::PLAY)).color(p.on_accent)).fill(p.accent));
            if run_btn.on_hover_text("Run statement at cursor or selection (Ctrl+Enter)").clicked() {
                self.start_run(st, false);
            }
            if ui.add_enabled(!running, egui::Button::new(format!("{}  Script", icon::FAST_FORWARD))).on_hover_text("Run as script (F5)").clicked() {
                self.start_run(st, true);
            }
            if ui.add_enabled(!running, egui::Button::new(format!("{}  Explain", icon::TREE_STRUCTURE))).on_hover_text("Explain plan (F10)").clicked() {
                self.explain(st);
            }
            if running {
                if ui.button(format!("{}  Cancel", icon::STOP)).on_hover_text("Interrupt the running statement").clicked() {
                    if let Some(run) = self.run.as_mut() {
                        run.queue.clear();
                        if let Some(s) = st.main(&run.conn) {
                            s.cancel();
                        }
                    }
                }
                ui.spinner();
                if let Some(r) = &self.run {
                    ui.label(RichText::new(format!("{:.1} s", r.started.elapsed().as_secs_f32())).color(p.muted));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
            ui.separator();
            let pending = self.conn.as_deref().and_then(|c| st.conns.get(c)).is_some_and(|l| l.tx_pending);
            let commit = egui::Button::new(if pending { RichText::new(format!("{}  Commit", icon::CHECK)).color(p.warn) } else { RichText::new(format!("{}  Commit", icon::CHECK)) });
            if ui.add_enabled(connected, commit).on_hover_text("Commit (F11)").clicked() {
                self.end_tx(st, true);
            }
            if ui.add_enabled(connected, egui::Button::new(format!("{}  Rollback", icon::ARROW_COUNTER_CLOCKWISE))).on_hover_text("Roll back (F12)").clicked() {
                self.end_tx(st, false);
            }
            if let Some(c) = self.conn.clone()
                && let Some(live) = st.conns.get_mut(&c)
            {
                let mut ac = live.autocommit;
                if ui.checkbox(&mut ac, "Auto-commit").on_hover_text("Commit after every statement").changed() {
                    live.autocommit = ac;
                    if let Some(s) = &live.main {
                        s.run(&st.ctx, move |db| {
                            db.set_autocommit(ac);
                            Ok(())
                        });
                    }
                }
            }
            ui.separator();
            if ui.button(icon::TEXT_ALIGN_LEFT).on_hover_text("Format SQL (Ctrl+Shift+F)").clicked() {
                self.format_sql(st);
            }
            if ui.button(icon::MAGNIFYING_GLASS).on_hover_text("Find and replace (Ctrl+F)").clicked() {
                self.editor.open_find(false);
            }
            if ui.button(icon::FLOPPY_DISK).on_hover_text("Save (Ctrl+S)").clicked() {
                self.save(st, false);
            }
            if ui.button(icon::FOLDER_OPEN).on_hover_text("Open file (Ctrl+O)").clicked() {
                st.actions.push(Action::OpenFile);
            }
        });
    }

    fn results_ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        let null = st.store.settings.null_text.clone();
        let font = st.store.settings.editor_font;
        ui.horizontal(|ui| {
            let n = self.results.len();
            let label = if n > 1 { format!("{}  Results ({n})", icon::TABLE) } else { format!("{}  Results", icon::TABLE) };
            ui.selectable_value(&mut self.pane, Pane::Results, label);
            ui.selectable_value(&mut self.pane, Pane::Script, format!("{}  Script Output", icon::TERMINAL_WINDOW));
            let out_label = if self.output_unread { format!("{}  Output •", icon::CHAT_TEXT) } else { format!("{}  Output", icon::CHAT_TEXT) };
            if ui.selectable_value(&mut self.pane, Pane::Output, out_label).on_hover_text("DBMS_OUTPUT and server notices").clicked() {
                self.output_unread = false;
            }
            ui.selectable_value(&mut self.pane, Pane::Plan, format!("{}  Explain Plan", icon::TREE_STRUCTURE));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match self.pane {
                Pane::Results => {
                    if let Some(rt) = self.results.get_mut(self.active_result) {
                        if ui.button(icon::EXPORT).on_hover_text("Export").clicked() {
                            self.export = Some((self.active_result, ExportDlg::default()));
                        }
                        if rt.grid.more && ui.add_enabled(rt.fetch.is_none(), egui::Button::new("Fetch all")).clicked() {
                            rt.fetch_all = true;
                            if let Some(s) = self.conn.as_deref().and_then(|c| st.main(c)) {
                                let tag = rt.grid.tag;
                                rt.grid.fetching = true;
                                rt.fetch = Some(s.run(&st.ctx, move |db| db.fetch(tag, 5000)));
                            }
                        }
                        if rt.fetch.is_some() {
                            ui.spinner();
                        }
                        ui.label(RichText::new(rt.grid.row_count_label()).color(p.muted));
                        ui.add(egui::TextEdit::singleline(&mut rt.grid.filter).hint_text(format!("{}  Filter rows", icon::FUNNEL)).desired_width(180.0));
                    }
                }
                Pane::Script => {
                    if ui.button("Clear").clicked() {
                        self.script.clear();
                    }
                    if ui.button(icon::COPY).on_hover_text("Copy all").clicked() {
                        ui.ctx().copy_text(self.script.clone());
                    }
                }
                Pane::Output => {
                    if ui.button("Clear").clicked() {
                        self.output.clear();
                    }
                    if let Some(c) = self.conn.clone() {
                        let mut on = st.store.settings.capture_output;
                        if ui.checkbox(&mut on, "Capture DBMS_OUTPUT").changed() {
                            st.store.settings.capture_output = on;
                            st.store.save_settings();
                            if let Some(s) = st.main(&c) {
                                s.run(&st.ctx, move |db| db.set_output(on));
                            }
                        }
                    }
                }
                Pane::Plan => {}
            });
        });
        ui.separator();
        match self.pane {
            Pane::Results => {
                if self.results.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        for i in 0..self.results.len() {
                            let r = ui.selectable_label(self.active_result == i, format!("Result {}", i + 1)).on_hover_text(&self.results[i].sql);
                            if r.clicked() {
                                self.active_result = i;
                            }
                        }
                    });
                }
                match self.results.get_mut(self.active_result) {
                    Some(rt) => match rt.grid.show(ui, &null, font - 1.0) {
                        Some(grid::Action::FetchMore) => {
                            if rt.fetch.is_none()
                                && let Some(s) = self.conn.as_deref().and_then(|c| st.main(c))
                            {
                                let tag = rt.grid.tag;
                                let n = st.store.settings.fetch_size;
                                rt.grid.fetching = true;
                                rt.fetch = Some(s.run(&st.ctx, move |db| db.fetch(tag, n)));
                            }
                        }
                        Some(grid::Action::Export) => self.export = Some((self.active_result, ExportDlg::default())),
                        None => {}
                    },
                    None => {
                        ui.add_space(16.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new("Run a query to see its rows here.").color(p.muted));
                            ui.label(RichText::new("Ctrl+Enter runs the statement at the cursor, F5 runs the whole script.").color(p.muted));
                        });
                    }
                }
            }
            Pane::Script => text_pane(ui, &self.script, font - 1.0, "Messages, row counts and errors appear here."),
            Pane::Output => text_pane(ui, &self.output, font - 1.0, "DBMS_OUTPUT.PUT_LINE and RAISE NOTICE output appears here."),
            Pane::Plan => match self.plan.as_mut() {
                Some(g) => {
                    g.show(ui, &null, font - 1.0);
                }
                None => {
                    ui.add_space(16.0);
                    ui.vertical_centered(|ui| ui.label(RichText::new("Press F10 to explain the statement at the cursor.").color(p.muted)));
                }
            },
        }
    }

    fn bind_ui(&mut self, ctx: &egui::Context) {
        let Some(bp) = self.bind_prompt.as_mut() else { return };
        let (mut ok, mut cancel) = (false, false);
        theme::modal(("binds", self.id), ctx).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Enter binds");
            ui.label(RichText::new(bp.item.sql.lines().next().unwrap_or("")).monospace().weak());
            ui.add_space(6.0);
            egui::Grid::new("binds").num_columns(3).spacing([10.0, 6.0]).show(ui, |ui| {
                for i in 0..bp.names.len() {
                    ui.label(RichText::new(format!(":{}", bp.names[i])).monospace());
                    let r = ui.add_enabled_ui(!bp.nulls[i], |ui| ui.add_sized([240.0, 24.0], egui::TextEdit::singleline(&mut bp.values[i]))).inner;
                    if i == 0 {
                        theme::autofocus(ui, &r);
                    }
                    if theme::submitted(ui, &r) {
                        ok = true;
                    }
                    ui.checkbox(&mut bp.nulls[i], "NULL");
                    ui.end_row();
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::primary(ui, "Run").clicked() {
                        ok = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        });
        if ok {
            let mut bp = self.bind_prompt.take().unwrap();
            let binds: Vec<(String, Option<String>)> = bp
                .names
                .iter()
                .zip(bp.values.iter().zip(&bp.nulls))
                .map(|(n, (v, null))| (n.clone(), (!null).then(|| v.clone())))
                .collect();
            for (n, v) in &binds {
                self.bind_values.insert(n.to_uppercase(), v.clone());
            }
            bp.item.binds = Some(binds);
            if let Some(run) = self.run.as_mut() {
                run.queue.push_front(bp.item);
            }
        } else if cancel || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.bind_prompt = None;
            self.run = None;
            self.last = "Cancelled".into();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let active = st.active == Some(self.id);
        self.poll_tasks(st);
        self.pump(st);
        if active && self.bind_prompt.is_none() {
            self.shortcuts(ui, st);
        }
        let d = self.dialect(st);
        if let Some(c) = self.conn.as_deref().and_then(|c| st.store.conn(c)).and_then(|c| c.color) {
            let r = ui.available_rect_before_wrap();
            ui.painter().rect_filled(egui::Rect::from_min_size(r.min, egui::vec2(r.width(), 3.0)), 0.0, egui::Color32::from_rgb(c[0], c[1], c[2]));
            ui.add_space(3.0);
        }
        egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 6)).show(ui, |ui| self.toolbar(ui, st));
        let (top, bottom) = theme::vsplit(ui, egui::Id::unique(("split", self.id)), &mut self.results_h);
        ui.scope_builder(egui::UiBuilder::new().max_rect(bottom), |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 4)).show(ui, |ui| self.results_ui(ui, st));
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(top), |ui| {
            let font = st.store.settings.editor_font;
            let out = self.editor.show(ui, d, font);
            if let Some(req) = out.complete {
                self.complete(st, req);
            } else if self.editor.completion.as_ref().is_some_and(|c| c.items.iter().any(|i| i.kind == CompKind::Loading)) {
                let (req, _) = self.editor.completion_context();
                self.complete(st, req);
            }
        });
        self.bind_ui(ui.ctx());
        if let Some((i, dlg)) = self.export.as_mut() {
            let ev = match self.results.get(*i) {
                Some(rt) => dlg.ui(ui.ctx(), &rt.grid, "TABLE_NAME", d),
                None => grid::ExportEvent::Close,
            };
            if ev.finish(st) {
                self.export = None;
            }
        }
    }
}

fn text_pane(ui: &mut egui::Ui, text: &str, font: f32, empty: &str) {
    if text.is_empty() {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| ui.label(RichText::new(empty).color(theme::of(ui).muted)));
        return;
    }
    egui::ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        let mut t = text;
        ui.add(egui::TextEdit::multiline(&mut t).font(theme::mono(font)).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_tables() {
        let s = "select e.ename from scott.emp e join dept as d on d.deptno = e.deptno";
        assert_eq!(resolve_alias(s, "e", Dialect::Oracle).as_deref(), Some("scott.emp"));
        assert_eq!(resolve_alias(s, "d", Dialect::Oracle).as_deref(), Some("dept"));
        assert_eq!(resolve_alias(s, "x", Dialect::Oracle), None);
        assert_eq!(statement_tables("select * from a, b where x in (select 1 from c)", Dialect::Oracle), ["a", "b", "c"]);
    }

    #[test]
    fn transaction_tracking() {
        let o = Dialect::Oracle;
        assert_eq!(tx_effect("insert into t values (1)", o, false), Some(true));
        assert_eq!(tx_effect("insert into t values (1)", o, true), None);
        assert_eq!(tx_effect("create table t (a int)", o, false), Some(false));
        assert_eq!(tx_effect("create table t (a int)", Dialect::Postgres, false), Some(true));
        assert_eq!(tx_effect("rollback to savepoint a", o, false), None);
        assert_eq!(tx_effect("commit", o, true), Some(false));
    }

    #[test]
    fn script_table() {
        let t = Table {
            cols: vec![
                crate::db::Col { name: "ID".into(), ty: String::new(), numeric: true },
                crate::db::Col { name: "NAME".into(), ty: String::new(), numeric: false },
            ],
            rows: vec![vec![Some("10".into()), Some("x".into())], vec![Some("2".into()), None]],
        };
        assert_eq!(text_table(&t, ""), "ID NAME\n-- ----\n10 x\n 2\n");
    }
}
