//! A SQL worksheet tab: editor on top, results, script output, DBMS output
//! and explain plan below.

use crate::app::{Action, State, ToastKind, TxEnd, next_id};
use crate::db::{Cell, Db, InfoTab, ObjKind, ObjRef, Outcome, R, Table, Task};
use crate::editor::{CompItem, CompKind, CompRequest, Completion, Editor, Mark, MarkState};
use crate::grid::{self, ExportDlg, Grid};
use crate::sql::{self, Dialect, Tok};
use crate::store::HistoryItem;
use crate::theme;
use egui::{Key, Modifiers, RichText};
use egui_phosphor::bold as icon;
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
    /// Rows carry a hidden row id: the table to update and its key columns (MySQL).
    edit: Option<(String, Vec<String>)>,
}

struct Run {
    conn: String,
    queue: VecDeque<Item>,
    current: Option<(Item, Task<Step>)>,
    script: bool,
    started: Instant,
    done: usize,
    errors: usize,
    /// Graphite: the results on screen are from before this run, the first new rows replace them.
    stale: bool,
    /// The rows take the place of this grid's instead of opening a result of their own.
    replace: Option<egui::Id>,
}

/// What became of a statement that ran from this sheet; kept while its text stays the same.
struct Note {
    conn: String,
    sql: String,
    start: usize,
    text: String,
    ok: bool,
    /// Bytes in `sql` the error points at.
    error: std::ops::Range<usize>,
    /// The transaction (index in `Live::tx_ends`) its changes belong to.
    tx: Option<usize>,
}

struct ResultTab {
    /// Where the rows came from: fetching and saving go there, whatever the sheet is switched to.
    conn: String,
    grid: Grid,
    sql: String,
    /// The whole statement, to run again after saving edits; `refresh` when that is due.
    item: Item,
    refresh: bool,
    fetch: Option<Task<(Vec<Vec<Cell>>, bool)>>,
    fetch_all: bool,
    edit: Option<(String, Vec<String>)>,
    save: Option<Task<Vec<String>>>,
    /// Show the rows as a chart instead of the grid.
    chart: Option<crate::chart::ChartKind>,
    /// Numeric columns left out of the chart.
    chart_off: Vec<String>,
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
    /// Toolbar density for the window width: 0 labels, 1 icons only, 2 also a "more" menu.
    toolbar_level: usize,
    /// Widths of what the denser toolbar levels hide: run and transaction buttons, Auto-commit and file
    /// tools; and of the "more" menu that holds them.
    toolbar_mid_w: f32,
    toolbar_tail_w: f32,
    toolbar_more_w: f32,
    plan: Option<Grid>,
    /// The statement's offset, and for autotrace, which runs it, the connection and the statement.
    plan_task: Option<(usize, Option<(String, String)>, Task<Table>)>,
    pane: Pane,
    last: String,
    bind_prompt: Option<BindPrompt>,
    bind_values: HashMap<String, Option<String>>,
    export: Option<(usize, ExportDlg)>,
    save_task: Option<Task<Option<PathBuf>>>,
    tx_task: Option<TxEnd>,
    results_h: f32,
    /// AI ghost text: the request in flight (cursor, length, task), the last place asked,
    /// the last edit, and whether the model failed in this sheet.
    ghost_task: Option<(usize, usize, Task<String>)>,
    ghost_asked: Option<(usize, usize)>,
    last_edit: Option<Instant>,
    ghost_failed: bool,
    /// The ghost text shown came from the GROUP BY rule, not the model.
    ghost_rule: bool,
    notes: Vec<Note>,
    /// Length of the text `notes` were last placed in.
    noted_len: usize,
    /// Cursor and text length `editor.stmt_lines` was worked out for.
    stmt_at: Option<(usize, usize)>,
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
/// With `schema` (single statements), a single-table query gets a hidden row id
/// so its rows can be edited.
fn exec_step(db: &mut dyn Db, sql: &str, binds: &[(String, Option<String>)], fetch: usize, schema: Option<&str>) -> R<Step> {
    let t0 = Instant::now();
    let d = db.dialect();
    let words = sql::leading_words(sql, d, 3);
    let mut serveroutput = None;
    let mut edit = None;
    let outcome = if d == Dialect::Oracle && sql::is_sqlplus(&words) {
        sqlplus(db, sql, &words, binds, &mut serveroutput, fetch)
    } else if let Some(schema) = schema
        && let Some(shape) = sql::single_table_select(sql, d)
        && let Some((o, keys)) = exec_with_row_id(db, sql, binds, fetch, schema, &shape)
    {
        edit = Some((shape.table, keys));
        Ok(o)
    } else {
        db.exec(sql, binds, fetch)
    };
    let output = db.take_output().unwrap_or_default();
    Ok(Step { outcome, output, ms: t0.elapsed().as_millis() as u64, serveroutput, edit })
}

/// The query with a row id column in front; `None` when that does not run
/// (views, aggregates, a MySQL table without primary key), so the plain query runs.
fn exec_with_row_id(
    db: &mut dyn Db,
    sql: &str,
    binds: &[(String, Option<String>)],
    fetch: usize,
    schema: &str,
    shape: &sql::SelectShape,
) -> Option<(Outcome, Vec<String>)> {
    let d = db.dialect();
    let mut keys = Vec::new();
    let rid = match d {
        Dialect::Oracle => "ROWID AS \"ROWID$\"".to_string(),
        Dialect::Postgres => format!("{} AS \"ctid$\"", crate::objview::PG_ROW_ID),
        Dialect::MySql => {
            let parts: Vec<&str> = shape.table.split('.').map(|p| p.trim_matches(|c| c == '`' || c == '"')).collect();
            let (s, n) = match parts.as_slice() {
                [s, n] => (s.to_string(), n.to_string()),
                _ => (schema.to_string(), parts[0].to_string()),
            };
            let cols = db.info(&ObjRef { kind: ObjKind::Table, schema: s, name: n }, InfoTab::Columns).ok()?;
            keys = (0..cols.rows.len()).filter(|&r| cols.text(r, 4) == "PK").map(|r| cols.text(r, 0).to_string()).collect();
            if keys.is_empty() {
                return None;
            }
            let k: Vec<String> = keys.iter().map(|k| sql::ident(k, d)).collect();
            format!("CONCAT_WS(CHAR(0 USING utf8mb4), {}) AS `key$`", k.join(", "))
        }
    };
    match db.try_exec(&sql::with_row_id(sql, shape, &rid), binds, fetch) {
        Ok(o @ Outcome::Rows { .. }) => Some((o, keys)),
        _ => None,
    }
}

fn sqlplus(db: &mut dyn Db, sql: &str, words: &[String], binds: &[(String, Option<String>)], serveroutput: &mut Option<bool>, fetch: usize) -> R<Outcome> {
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
        "EXEC" | "EXECUTE" => db.exec(&format!("BEGIN {}; END;", rest(1)), binds, fetch),
        "DESC" | "DESCRIBE" => {
            let target = rest(1);
            if target.is_empty() {
                return Err(crate::db::DbError::new("Usage: DESCRIBE table, view or synonym"));
            }
            let cols = db.describe(&target).map_err(|e| {
                if e.msg.contains("ORA-00942") {
                    crate::db::DbError::new(format!("ERROR: object {target} does not exist"))
                } else if e.msg.contains("ORA-04044") {
                    crate::db::DbError::new(format!("ERROR: DESCRIBE shows tables, views and synonyms; {target} is none of them"))
                } else {
                    e
                }
            })?;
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


/// What a successful statement does to the open transaction.
pub fn tx_effect(sql: &str, d: Dialect, autocommit: bool) -> Option<bool> {
    let w = sql::leading_words(sql, d, 2);
    let first = w.first().map(String::as_str).unwrap_or("");
    match first {
        "ROLLBACK" if w.get(1).is_some_and(|x| x == "TO") => None,
        "COMMIT" | "ROLLBACK" | "END" | "ABORT" => Some(false),
        // a transaction opened by hand, also with auto-commit on; in Oracle BEGIN is a block
        "BEGIN" | "START" if d != Dialect::Oracle => Some(true),
        _ if autocommit => None,
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "BEGIN" | "DECLARE" | "CALL" | "EXEC" | "EXECUTE" | "LOCK" | "DO" => {
            Some(true)
        }
        "REPLACE" | "LOAD" if d == Dialect::MySql => Some(true),
        "COPY" | "REFRESH" | "REINDEX" if d == Dialect::Postgres => Some(true),
        "SELECT" if sql.to_uppercase().contains("FOR UPDATE") => Some(true),
        // WITH ... UPDATE
        "WITH" if sql::leading_words(sql, d, usize::MAX).iter().any(|w| matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")) => Some(true),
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

/// A name as the dictionary stores it: without quotes, otherwise folded the dialect's way.
fn fold_name(d: Dialect, n: &str) -> String {
    match d {
        _ if n.starts_with('"') => n.trim_matches('"').to_string(),
        Dialect::Oracle => n.to_uppercase(),
        Dialect::Postgres => n.to_lowercase(),
        Dialect::MySql => n.trim_matches('`').to_string(),
    }
}

/// (schema, name) of a name that may be qualified, `schema` when it is not.
fn split_name(d: Dialect, schema: &str, name: &str) -> (String, String) {
    match name.split_once('.') {
        Some((s, t)) => (fold_name(d, s), fold_name(d, t)),
        None => (schema.to_string(), fold_name(d, name)),
    }
}

/// The largest char boundary at or below `i`.
fn floor_boundary(s: &str, i: usize) -> usize {
    (0..=i.min(s.len())).rev().find(|&j| s.is_char_boundary(j)).unwrap_or(0)
}

/// Tables named after FROM, JOIN, UPDATE and INTO.
fn statement_tables(stmt: &str, d: Dialect) -> Vec<String> {
    let toks: Vec<_> = sql::tokenize(stmt, d).into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
    let mut out = Vec::new();
    let mut in_from = false;
    // the name at `i`, with the schema before it
    let name = |i: usize| {
        let is_name = |i: usize| toks.get(i).filter(|t| matches!(t.kind, Tok::Word | Tok::Quoted));
        let first = is_name(i)?;
        let dot = toks.get(i + 1).is_some_and(|t| &stmt[t.start..t.end] == ".");
        let last = is_name(i + 2).filter(|_| dot).unwrap_or(first);
        Some(stmt[first.start..last.end].to_string())
    };
    for i in 0..toks.len() {
        let w = stmt[toks[i].start..toks[i].end].to_uppercase();
        if matches!(w.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO") {
            in_from = w == "FROM";
            out.extend(name(i + 1));
        } else if in_from && w == "," {
            out.extend(name(i + 1));
        } else if matches!(w.as_str(), "WHERE" | "GROUP" | "ORDER" | "HAVING" | "CONNECT" | "START" | "UNION" | "MINUS") {
            in_from = false;
        }
    }
    out
}

impl Worksheet {
    pub fn new(conn: Option<String>, text: String, path: Option<PathBuf>) -> Worksheet {
        let (id, noted_len) = (next_id(), text.len());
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
            toolbar_level: 0,
            toolbar_mid_w: 0.0,
            toolbar_tail_w: 0.0,
            toolbar_more_w: 0.0,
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
            ghost_task: None,
            ghost_asked: None,
            last_edit: None,
            ghost_failed: false,
            ghost_rule: false,
            notes: Vec::new(),
            noted_len,
            stmt_at: None,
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

    /// Rows of a result were changed and not saved.
    pub fn unsaved_rows(&self) -> bool {
        self.results.iter().any(|rt| rt.grid.unsaved())
    }

    fn start_run(&mut self, st: &mut State, script: bool) {
        let Some(conn) = self.conn.clone() else {
            st.toast("Choose a connection for this worksheet first.", ToastKind::Error);
            return;
        };
        if self.run.is_some() {
            return;
        }
        if !script && self.unsaved_rows() {
            // new rows take the place of these
            st.toast("Save or revert your changed rows first.", ToastKind::Error);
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
        if theme::graphite() {
            // the rows stay until new ones come, but this run takes the cursor they page through
            for rt in self.results.iter_mut().filter(|rt| rt.grid.more && rt.conn == conn) {
                (rt.grid.more, rt.grid.cut) = (false, true);
            }
        } else if !script {
            self.results.clear();
            self.active_result = 0;
        }
        self.editor.error_lines.clear();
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
            stale: !script,
            replace: None,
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
                let step = r.unwrap_or_else(|e| Step { outcome: Err(e), output: Vec::new(), ms: 0, serveroutput: None, edit: None });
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
                    format!("{}, {} failed, {ms} ms", sql::count(run.done, "statement"), run.errors)
                } else {
                    format!("{} in {ms} ms", sql::count(run.done, "statement"))
                };
                self.run = None;
                return;
            };
            let d = sess.dialect;
            if item.binds.is_none() {
                let words = sql::leading_words(&item.sql, d, 3);
                // of the SQL*Plus commands only EXECUTE takes binds
                let plain = d == Dialect::Oracle && sql::is_sqlplus(&words) && !words[0].starts_with("EXEC");
                let names = if plain { Vec::new() } else { sql::binds(&item.sql, d) };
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
            let schema = (!run.script).then(|| sess.schema.clone());
            let task = sess.run(&ctx, move |db| exec_step(db, &sql, &binds, n, schema.as_deref()));
            run.current = Some((item, task));
        }
    }

    fn finish_step(&mut self, st: &mut State, item: Item, step: Step) {
        let conn = self.run.as_ref().map(|r| r.conn.clone()).unwrap_or_default();
        let script = self.run.as_ref().is_some_and(|r| r.script);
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
        let edit = step.edit.clone();
        // rows the statement changed; not known for PL/SQL and DDL
        let changed = match &step.outcome {
            Ok(Outcome::Count { n, .. }) => Some(*n),
            Ok(Outcome::Rows { .. }) => Some(0),
            _ => None,
        };
        let mut note = self.note(&conn, &item, &step);
        // Graphite shows short messages beside the statement, so the rows may stay on screen
        let stay = theme::graphite() && !script && !self.results.is_empty() && note.is_some();
        st.store.add_history(HistoryItem {
            at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            conn: st.conn_name(&conn),
            sql: sql::hide_passwords(&item.sql, st.dialect(&conn)),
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
                    let mut grid = Grid::new(table, more, tag);
                    (grid.bars, grid.can_export) = (true, true);
                    if self.run.as_mut().is_some_and(|r| std::mem::take(&mut r.stale)) {
                        self.results.clear();
                    }
                    grid.dialect = st.dialect(&conn);
                    if let Some((table, _)) = &edit {
                        grid.hidden = 1;
                        grid.edits = Some(Default::default());
                        grid.target = table.clone();
                    }
                    let replace = self.run.as_mut().and_then(|r| r.replace.take());
                    let new = ResultTab { conn: conn.clone(), grid, sql: first, item: item.clone(), refresh: false, fetch: None, fetch_all: false, edit, save: None, chart: None, chart_off: Vec::new() };
                    if let Some(rt) = self.results.iter_mut().find(|rt| Some(rt.grid.id) == replace) {
                        let old = std::mem::replace(rt, new);
                        (rt.chart, rt.chart_off, rt.grid.filter) = (old.chart, old.chart_off, old.grid.filter);
                    } else {
                        self.results.push(new);
                        self.active_result = self.results.len() - 1;
                    }
                    self.pane = Pane::Results;
                }
                self.last = format!("Fetched in {} ms", step.ms);
            }
            Ok(Outcome::Count { n, verb }) => {
                let msg = sql::rows_message(n, verb);
                self.script.push_str(&format!("{msg}\n\n"));
                self.last = format!("{msg} {} ms", step.ms);
                if !script && !stay {
                    self.pane = Pane::Script;
                }
            }
            Ok(Outcome::Done(msg)) => {
                if !msg.is_empty() {
                    self.script.push_str(&format!("{msg}\n\n"));
                }
                if !script && !(stay && msg.lines().count() < 2) {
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
                    if self.editor.text.get(item.start..item.start + item.sql.len()) == Some(&item.sql) {
                        // the cursor goes to the first error only
                        if self.editor.error_lines.is_empty() {
                            self.editor.select_bytes(pos, pos);
                        }
                        self.editor.error_lines.push((l - 1, first_line(&e.msg)));
                    }
                } else {
                    self.editor.error_lines.push((line - 1, first_line(&e.msg)));
                }
                self.script.push_str(&format!("Error report -\n{}\n\n", e.msg));
                if !stay {
                    self.pane = Pane::Script;
                }
                self.last = e.msg.lines().next().unwrap_or("").to_string();
            }
        }
        if ok {
            let tx = st.ran(&conn, &item.sql, changed);
            if let Some(n) = note.as_mut() {
                n.tx = tx;
            }
        } else if sql::leading_words(&item.sql, st.dialect(&conn), 1).first().is_some_and(|w| matches!(w.as_str(), "COMMIT" | "END")) {
            st.live(&conn).tx_end(false); // the server rolled it back
        }
        if let Some(n) = note {
            let range = |n: &Note| n.start..n.start + n.sql.len();
            self.notes.retain(|o| range(o).end <= n.start || range(&n).end <= o.start);
            self.notes.push(n);
            self.notes.sort_by_key(|n| n.start);
        }
    }

    /// The note beside a statement that just ran, unless the text changed meanwhile.
    fn note(&self, conn: &str, item: &Item, step: &Step) -> Option<Note> {
        if self.editor.text.get(item.start..item.start + item.sql.len()) != Some(&item.sql) {
            return None;
        }
        let mut error = 0..0;
        let text = match &step.outcome {
            Ok(Outcome::Rows { table, more, .. }) => {
                let (n, first) = (table.rows.len(), if *more { "first " } else { "" });
                format!("{first}{n} row{} in {} ms", if n == 1 { "" } else { "s" }, step.ms)
            }
            Ok(Outcome::Count { n, verb }) => sql::rows_message(*n, verb).trim_end_matches('.').to_string(),
            Ok(Outcome::Done(msg)) if msg.trim().is_empty() => "Done".into(),
            Ok(Outcome::Done(msg)) => first_line(msg).trim_end_matches('.').to_string(),
            Err(e) => {
                if let Some(off) = e.offset {
                    error = word_at(&item.sql, off);
                }
                first_line(&e.msg)
            }
        };
        Some(Note { conn: conn.to_string(), sql: item.sql.clone(), start: item.start, text, ok: step.outcome.is_ok(), error, tx: None })
    }

    /// After an edit: notes move with their statement and go when it changed.
    fn move_notes(&mut self, d: Dialect) {
        let text = &self.editor.text;
        let old_len = std::mem::replace(&mut self.noted_len, text.len());
        if self.notes.is_empty() {
            return;
        }
        let stmts = sql::split(text, d);
        self.notes.retain_mut(|n| {
            // text went in or out either after the statement or before it
            let moved = (n.start + text.len()).checked_sub(old_len);
            let at = [Some(n.start), moved].into_iter().flatten().find(|&at| stmts.iter().any(|s| s.start == at && s.text(text) == n.sql));
            n.start = at.unwrap_or(n.start);
            at.is_some()
        });
    }

    fn marks(&self, st: &State) -> Vec<Mark> {
        let text = &self.editor.text;
        let (mut line, mut pos) = (0, 0);
        // notes are in text order, so one pass counts all the lines
        let mut line_of = |b: usize| {
            line += text.get(pos..b).map_or(0, |t| t.matches('\n').count());
            pos = pos.max(b);
            line
        };
        self.notes
            .iter()
            .map(|n| {
                let first = line_of(n.start);
                let error = (!n.ok).then(|| (line_of(n.start + n.error.start), n.start + n.error.start..n.start + n.error.end));
                let last = line_of(n.start + n.sql.len());
                let ended = n.tx.and_then(|i| st.conns.get(&n.conn).map(|l| l.tx_ends.get(i).copied()));
                let (state, what) = match ended {
                    _ if !n.ok => (MarkState::Failed, ""),
                    Some(None) => (MarkState::Open, ", not committed"),
                    Some(Some(true)) => (MarkState::Done, ", committed"),
                    Some(Some(false)) => (MarkState::RolledBack, ", rolled back"),
                    None => (MarkState::Done, ""),
                };
                Mark { lines: (first, last), text: format!("{}{what}", n.text), state, error }
            })
            .collect()
    }

    /// The lines of the statement that is running, unless the text changed meanwhile.
    fn running_lines(&self) -> Option<(usize, usize)> {
        let (item, _) = self.run.as_ref()?.current.as_ref()?;
        let (text, end) = (&self.editor.text, item.start + item.sql.len());
        let line = |b: usize| text[..b].matches('\n').count();
        (text.get(item.start..end) == Some(&item.sql)).then(|| (line(item.start), line(end)))
    }

    /// The lines of the statement at the cursor, worked out again when either moved.
    fn mark_statement(&mut self, d: Dialect, ctx: &egui::Context) {
        let key = (self.editor.cursor_byte(), self.editor.text.len());
        if self.stmt_at == Some(key) {
            return;
        }
        self.stmt_at = Some(key);
        let text = &self.editor.text;
        let line = |b: usize| text[..b].matches('\n').count();
        let lines = sql::statement_at(&sql::split(text, d), key.0).map(|s| (line(s.start), line(s.end)));
        if self.editor.stmt_lines != lines {
            self.editor.stmt_lines = lines;
            ctx.request_repaint();
        }
    }

    /// The connection a statement of this sheet is running on.
    pub fn running_on(&self) -> Option<&str> {
        let traced = self.plan_task.as_ref().and_then(|(_, ran, _)| ran.as_ref());
        self.run.as_ref().map(|r| r.conn.as_str()).or(traced.map(|(conn, _)| conn.as_str()))
    }

    /// The sheet closes: interrupt what it runs. How far that got cannot be told any more, so the
    /// transaction counts as open.
    pub fn stop(&mut self, st: &mut State) {
        self.cancel(st);
        let current = self.run.take().and_then(|r| Some((r.conn, r.current?.0.sql)));
        if let Some((conn, sql)) = current {
            st.ran(&conn, &sql, None);
        }
        if let Some((_, Some((conn, sql)), _)) = self.plan_task.take() {
            if let Some(s) = st.main(&conn) {
                s.cancel();
            }
            st.ran(&conn, &sql, None);
        }
    }

    /// Work on another connection. A session of its own ends with that, so it asks before work in it is lost.
    pub fn choose_conn(&mut self, id: String, st: &mut State) {
        let own = self.conn.as_ref().filter(|c| c.contains('#'));
        let pending = own.is_some_and(|c| st.conns.get(c).is_some_and(|l| l.tx_pending));
        let running = own.is_some_and(|c| self.running_on() == Some(c));
        if own.is_some() && self.unsaved_rows() {
            st.toast("Save or revert your changed rows first.", ToastKind::Error);
        } else if pending || running {
            let what = if running { "a statement that is still running" } else { "uncommitted changes" };
            st.confirm = Some(crate::app::Confirm {
                title: "Leave this session?".into(),
                text: format!("\"{}\" has its own session with {what}. Choosing another connection ends the session and rolls its changes back.", self.title),
                code: String::new(),
                buttons: vec![("Roll back and leave".into(), Action::SetConn { sheet: self.id, conn: id }, true)],
            });
        } else {
            self.set_conn(id, st);
        }
    }

    pub fn set_conn(&mut self, id: String, st: &mut State) {
        if self.conn.as_ref().is_some_and(|c| c.contains('#')) {
            // open results page through the old session's cursors, notes tell of its transactions
            self.stop(st);
            self.results.clear();
            self.notes.clear();
        }
        st.connect(&id);
        self.conn = Some(id);
    }

    /// Switch between the connection's shared session and one of this sheet's own.
    pub fn toggle_own_session(&mut self, st: &mut State) {
        let Some(c) = self.conn.clone() else { return };
        if self.unsaved_rows() {
            st.toast("Save or revert your changed rows first.", ToastKind::Error);
            return;
        }
        let next = if c.contains('#') { crate::store::base_id(&c).to_string() } else { format!("{c}#ws{}", self.id) };
        self.results.clear();
        self.notes.clear();
        self.set_conn(next, st);
    }

    /// Explain plan, or with `trace` run it for real and show actual rows,
    /// times and session statistics (autotrace).
    fn explain(&mut self, st: &mut State, trace: bool) {
        let Some(conn) = self.conn.clone() else { return };
        let d = self.dialect(st);
        let Some(target) = self.target(d, false).into_iter().next() else { return };
        let sql = target.text(&self.editor.text).to_string();
        // binds take the values given last time
        let binds: Vec<(String, Option<String>)> =
            sql::binds(&sql, d).into_iter().map(|n| (n.clone(), self.bind_values.get(&n.to_uppercase()).cloned().flatten())).collect();
        let ctx = st.ctx.clone();
        match st.main(&conn) {
            Some(s) => {
                let ran = trace.then(|| (conn.clone(), sql.clone()));
                let task = if trace { s.run(&ctx, move |db| db.autotrace(&sql, &binds)) } else { s.run(&ctx, move |db| db.explain(&sql::inline_binds(&sql, d, &binds))) };
                self.plan_task = Some((target.start, ran, task));
                self.last = if trace { "Tracing…".into() } else { "Explaining…".into() };
            }
            None => {
                st.connect(&conn);
                self.last = "Connecting. Explain again once connected.".into();
            }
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

    /// AI ghost text: once typing pauses at the end of a line, ask the local model
    /// for the rest of it; show the answer only if nothing moved meanwhile.
    fn ghost_tick(&mut self, st: &mut State, changed: bool, ctx: &egui::Context) {
        let (at, len) = (self.editor.cursor_byte(), self.editor.text.len());
        // right after GROUP BY: the select items without an aggregate, at once and without the model
        if changed && let Some(text) = self.group_by_ghost(st) {
            self.editor.ghost = Some(crate::editor::Ghost { at, len, text });
            self.ghost_rule = true;
            self.ghost_asked = Some((at, len));
            return;
        }
        let s = &st.store.settings;
        if !(s.ai && s.ai_complete) || !crate::ghost::installed() {
            if !self.ghost_rule {
                self.editor.ghost = None;
            }
            return;
        }
        if changed {
            self.last_edit = Some(Instant::now());
        }
        if let Some((a, l, task)) = self.ghost_task.as_mut()
            && let Some(r) = task.poll()
        {
            let (a, l) = (*a, *l);
            self.ghost_task = None;
            match r {
                Ok(text) if !text.is_empty() && (a, l) == (at, len) && self.editor.completion.is_none() => {
                    self.editor.ghost = Some(crate::editor::Ghost { at, len, text });
                    self.ghost_rule = false;
                }
                Ok(_) => {}
                Err(e) => {
                    self.ghost_failed = true;
                    st.toast(format!("Ghost text is off for this worksheet: {}", e.msg), ToastKind::Error);
                }
            }
        }
        // only after typing, and once per place
        let Some(last) = self.last_edit else { return };
        let focused = ctx.memory(|m| m.has_focus(self.editor.id));
        if self.ghost_failed
            || self.ghost_task.is_some()
            || self.editor.ghost.is_some()
            || self.editor.completion.is_some()
            || !focused
            || self.editor.selection_bytes().is_some()
            || self.ghost_asked == Some((at, len))
        {
            return;
        }
        let pause = std::time::Duration::from_millis(300);
        if last.elapsed() < pause {
            ctx.request_repaint_after(pause - last.elapsed());
            return;
        }
        let text = &self.editor.text;
        let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        // at the end of a line that has something on it
        if !text[at..line_end].trim().is_empty() || text[line_start..at].trim().is_empty() {
            return;
        }
        let prefix = text[floor_boundary(text, at.saturating_sub(3000))..at].to_string();
        let suffix = text[at..floor_boundary(text, line_end + 1000)].to_string();
        let d = self.dialect(st);
        let schema = self.ghost_schema(st, d);
        self.ghost_asked = Some((at, len));
        self.ghost_task = Some((at, len, Task::spawn(ctx, move || crate::ghost::suggest(prefix, suffix, schema))));
    }

    /// GROUP BY ghost text, when the cursor ends a line right after GROUP BY.
    fn group_by_ghost(&self, st: &State) -> Option<String> {
        let d = self.dialect(st);
        let text = &self.editor.text;
        let at = self.editor.cursor_byte();
        let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        if self.editor.selection_bytes().is_some() || !text[at..line_end].trim().is_empty() {
            return None;
        }
        let stmt = self.target(d, false).into_iter().next().filter(|s| s.start <= at)?;
        let cols = sql::group_by_columns(&text[stmt.start..at], d)?;
        Some(if text[..at].ends_with(char::is_whitespace) { cols } else { format!(" {cols}") })
    }

    /// The schema for the model: the statement's tables with their columns, then the other names.
    fn ghost_schema(&self, st: &mut State, d: Dialect) -> String {
        let Some(conn) = self.conn.clone().filter(|c| st.main(c).is_some()) else { return String::new() };
        let schema = st.main(&conn).map(|s| s.schema.clone()).unwrap_or_default();
        let stmt = self.target(d, false).first().map(|s| s.text(&self.editor.text).to_string()).unwrap_or_default();
        let mut out = format!("-- {d:?} database, schema {schema}\n");
        for t in statement_tables(&stmt, d) {
            let (s, name) = split_name(d, &schema, &t);
            // loads the columns in the background when they are not known yet
            if let Some(cols) = st.table_columns(&conn, &s, &name) {
                let cols: Vec<String> = cols.iter().map(|(c, ty)| format!("{c} {ty}")).collect();
                out.push_str(&format!("CREATE TABLE {name} ({});\n", cols.join(", ")));
            }
        }
        if let Some(names) = st.completion_names(&conn) {
            // shortcut: the first 400 names only; every name makes each suggestion slower
            let names: Vec<&str> = names.iter().take(400).map(String::as_str).collect();
            out.push_str(&format!("-- Other tables and views: {}\n", names.join(", ")));
        }
        out
    }

    fn complete(&mut self, st: &mut State, req: CompRequest) {
        let d = self.dialect(st);
        let pre = req.prefix.to_uppercase();
        let hit = |s: &str| s.to_uppercase().starts_with(&pre);
        // as it has to be written; Oracle takes names in any case, so follow what is typed
        let lower = d == Dialect::Oracle && !req.prefix.is_empty() && req.prefix == req.prefix.to_lowercase();
        let write = |n: &str| match sql::ident(n, d) {
            s if lower && !s.starts_with('"') => s.to_lowercase(),
            s => s,
        };
        let mut items: Vec<CompItem> = Vec::new();
        let mut still = false;
        let conn = self.conn.clone().filter(|c| st.main(c).is_some());
        let stmt = self.target(d, false).first().map(|s| s.text(&self.editor.text).to_string()).unwrap_or_default();
        if let Some(conn) = &conn {
            let schema = st.main(conn).map(|s| s.schema.clone()).unwrap_or_default();
            let split = |name: &str| split_name(d, &schema, name);
            if let Some(q) = &req.qualifier {
                let table = resolve_alias(&stmt, q, d).unwrap_or_else(|| q.clone());
                let (s, t) = split(&table);
                match st.table_columns(conn, &s, &t) {
                    Some(cols) => {
                        items.extend(cols.iter().filter(|(n, _)| hit(n)).map(|(n, _)| CompItem { text: write(n), kind: CompKind::Column }))
                    }
                    None => items.push(CompItem { text: "Loading columns…".into(), kind: CompKind::Loading }),
                }
            } else {
                for t in statement_tables(&stmt, d) {
                    let (s, t) = split(&t);
                    let cols = st.table_columns(conn, &s, &t);
                    still |= cols.is_none();
                    if let Some(cols) = cols {
                        items.extend(cols.iter().filter(|(n, _)| hit(n)).map(|(n, _)| CompItem { text: write(n), kind: CompKind::Column }));
                    }
                }
                let names = st.completion_names(conn);
                still |= names.is_none();
                if let Some(names) = names {
                    items.extend(names.iter().filter(|n| hit(n)).map(|n| CompItem { text: write(n), kind: CompKind::Object }));
                }
            }
        }
        if req.qualifier.is_none() && !pre.is_empty() {
            items.extend(sql::KEYWORDS.iter().filter(|k| k.starts_with(&pre)).map(|k| CompItem { text: k.to_string(), kind: CompKind::Keyword }));
            items.extend(sql::FUNCTIONS.iter().filter(|k| k.starts_with(&pre)).map(|k| CompItem { text: k.to_string(), kind: CompKind::Function }));
        }
        if still {
            // last, so that what is known can be picked meanwhile; the list is made again when names arrive
            items.push(CompItem { text: "Loading names…".into(), kind: CompKind::Loading });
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

    /// Save without looking at what the file holds now.
    pub fn overwrite(&mut self, st: &mut State) {
        self.saved = None;
        self.save(st, false);
    }

    fn save(&mut self, st: &mut State, as_new: bool) {
        if self.save_task.is_some() {
            return; // the file dialog is open
        }
        if let (Some(p), Some(saved), false) = (&self.path, &self.saved, as_new)
            && std::fs::read_to_string(p).is_ok_and(|now| now.strip_prefix('\u{feff}').unwrap_or(&now) != saved)
        {
            st.confirm = Some(crate::app::Confirm {
                title: "The file has changed".into(),
                text: format!("{} is not what Hematite last read or saved. Overwriting it loses what was changed there.", p.display()),
                code: String::new(),
                buttons: vec![("Overwrite".into(), Action::OverwriteFile(self.id), true)],
            });
            return;
        }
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
        if pressed(Modifiers::NONE, Key::F6) {
            self.explain(st, true);
        }
        if pressed(Modifiers::NONE, Key::F10) || pressed(Modifiers::COMMAND, Key::E) {
            self.explain(st, false);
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
        let t = st.end_tx(&conn, commit);
        if t.is_some() {
            self.tx_task = t;
        }
    }

    fn poll_tasks(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        for rt in &mut self.results {
            if let Some(r) = rt.save.as_mut().and_then(|t| t.poll()) {
                rt.save = None;
                match r {
                    Ok(msgs) => {
                        let saved = st.conns.get(&rt.conn).is_some_and(|l| l.commits_itself());
                        if !saved {
                            st.live(&rt.conn).tx_add(Some(msgs.len() as u64));
                        }
                        let note = if saved { "" } else { " Not committed yet." };
                        // the toolbar and the status bar speak of the sheet's connection
                        let place = if self.conn.as_ref() == Some(&rt.conn) { String::new() } else { format!(" in {}", st.conn_name(&rt.conn)) };
                        st.toast(format!("{} saved{place}.{note}", sql::count(msgs.len(), "change")), ToastKind::Info);
                        rt.grid.settle();
                        rt.refresh = true;
                    }
                    Err(e) => st.toast(format!("Saving failed: {}", e.msg), ToastKind::Error),
                }
            }
            if let Some(r) = rt.fetch.as_mut().and_then(|t| t.poll()) {
                rt.fetch = None;
                match r {
                    Ok((rows, more)) => {
                        rt.grid.append(rows, more);
                        if more && rt.fetch_all && !rt.grid.cut {
                            let tag = rt.grid.tag;
                            if let Some(s) = st.main(&rt.conn) {
                                rt.grid.fetching = true;
                                rt.fetch = Some(s.run(&ctx, move |db| db.fetch(tag, 5000)));
                            }
                        } else {
                            rt.fetch_all = false;
                        }
                    }
                    Err(e) => {
                        rt.grid.fetching = false;
                        (rt.grid.more, rt.grid.cut) = (false, true);
                        rt.fetch_all = false;
                        st.toast(e.msg, ToastKind::Error);
                    }
                }
            }
        }
        if self.run.is_none()
            && let Some(rt) = self.results.iter_mut().find(|rt| rt.refresh)
        {
            // fresh rows, with row ids for the rows just added
            rt.refresh = false;
            let (conn, replace) = (rt.conn.clone(), Some(rt.grid.id));
            let queue = VecDeque::from([rt.item.clone()]);
            for rt in self.results.iter_mut().filter(|rt| rt.grid.more && rt.conn == conn) {
                (rt.grid.more, rt.grid.cut) = (false, true);
            }
            self.run = Some(Run { conn, queue, current: None, script: false, started: Instant::now(), done: 0, errors: 0, stale: false, replace });
        }
        if let Some((start, ran, t)) = self.plan_task.as_mut()
            && let Some(r) = t.poll()
        {
            let (start, ran) = (*start, ran.take());
            self.plan_task = None;
            match r {
                Ok(table) => {
                    if let Some((conn, sql)) = ran {
                        st.ran(&conn, &sql, None);
                    }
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
        if let Some(t) = self.tx_task.as_mut()
            && let Some(ok) = st.tx_over(t)
        {
            let msg = if t.commit { "Commit complete." } else { "Rollback complete." };
            self.tx_task = None;
            if ok {
                self.script.push_str(&format!("{msg}\n\n"));
                self.last = msg.into();
            }
        }
        if let Some(r) = self.save_task.as_mut().and_then(|t| t.poll()) {
            self.save_task = None;
            if let Ok(Some(path)) = r {
                self.title = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.path = Some(path);
                self.overwrite(st);
            }
        }
    }

    /// The toolbar's "more" menu; `runs` adds running and transactions, for where
    /// they are not all on the toolbar. Returns a changed Auto-commit.
    fn more_menu(&mut self, ui: &mut egui::Ui, st: &mut State, runs: bool) -> Option<bool> {
        let item = |ui: &mut egui::Ui, on: bool, text: &str, key: &str| ui.add_enabled_ui(on, |ui| theme::menu_item(ui, text, key)).inner.clicked();
        let running = self.run.is_some();
        let connected = self.conn.as_deref().is_some_and(|c| st.main(c).is_some());
        let ac = self.conn.as_deref().and_then(|c| st.conns.get(c)).map(|l| l.autocommit);
        let mut autocommit = None;
        if runs {
            if item(ui, !running, "Run as script", "F5") {
                self.start_run(st, true);
            }
            if item(ui, !running, "Explain plan", "F10") {
                self.explain(st, false);
            }
            if item(ui, !running, "Autotrace", "F6") {
                self.explain(st, true);
            }
            ui.separator();
            if item(ui, connected, "Commit", "F11") {
                self.end_tx(st, true);
            }
            if item(ui, connected, "Roll back", "F12") {
                self.end_tx(st, false);
            }
            ui.separator();
        }
        if let Some(mut ac) = ac {
            if theme::menu_toggle(ui, &mut ac, "Auto-commit", "").changed() {
                autocommit = Some(ac);
            }
            ui.separator();
        }
        if item(ui, true, "Format SQL", "Ctrl+Shift+F") {
            self.format_sql(st);
        }
        if item(ui, true, "Find and replace", "Ctrl+F") {
            self.editor.open_find(false);
        }
        if item(ui, true, "Save", "Ctrl+S") {
            self.save(st, false);
        }
        if item(ui, true, "Open file…", "Ctrl+O") {
            st.actions.push(Action::OpenFile);
        }
        ui.separator();
        let d = self.dialect(st);
        ui.menu_button("Snippets", |ui| {
            crate::snippets::menu(ui, d, |sql| {
                self.editor.insert_at_cursor(sql);
                self.editor.focus();
            })
        });
        autocommit
    }

    /// The toolbar of the Graphite design: the connection sits in the top bar, the open
    /// transaction at the right edge with both ways out in words.
    fn toolbar_graphite(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        let tone = theme::tone(ui.visuals().dark_mode);
        let running = self.run.is_some();
        let live = self.conn.as_deref().and_then(|c| st.conns.get(c));
        let connected = live.is_some_and(|l| l.main.is_some());
        let pending = live.filter(|l| l.tx_pending).map(|l| l.tx_label());
        let connecting = self.conn.as_deref().is_some_and(|c| st.is_connecting(c));

        // measured in the interface font: labels, icons only, or everything in the menu
        let font = egui::TextStyle::Button.resolve(ui.style());
        let w = |t: &str| ui.painter().layout_no_wrap(t.into(), font.clone(), p.muted).size().x;
        let tx_w = pending.as_deref().map_or(0.0, |t| w(t) + w("Roll back") + w("Commit") + 110.0);
        let fixed = 180.0 + if running { 150.0 } else { 0.0 } + if connected { 0.0 } else { 90.0 };
        let (labels, icons) = (["Script", "Explain", "Format"].map(|t| w(t) + 48.0).iter().sum::<f32>(), 3.0 * 40.0);
        let avail = ui.available_width();
        let level = [labels + tx_w, icons + tx_w, icons + tx_w.min(90.0)].iter().position(|need| fixed + need <= avail).unwrap_or(3);

        let mut autocommit = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.spacing_mut().interact_size.y = 30.0;
            let run = (
                RichText::new(format!("{}  Run", icon::PLAY)).font(theme::semibold(13.0)).color(p.on_accent),
                RichText::new(theme::keys("Ctrl") + " ↵").size(11.5).color(p.on_accent.gamma_multiply(0.75)),
            );
            let run = egui::Button::new(run).fill(p.accent).stroke(egui::Stroke::NONE).corner_radius(7.0).gap(10.0);
            if ui.add_enabled(!running, run).on_hover_text("Run statement at cursor or selection (Ctrl+Enter)").clicked() {
                self.start_run(st, false);
            }
            if running {
                if ui.button(format!("{}  Cancel", icon::STOP)).on_hover_text("Interrupt the running statement").clicked() {
                    self.cancel(st);
                }
                theme::spinner(ui);
                if let Some(r) = &self.run {
                    ui.label(RichText::new(format!("{:.1} s", r.started.elapsed().as_secs_f32())).color(p.muted));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
            ui.add_space(4.0);
            let tool = |ui: &mut egui::Ui, on: bool, glyph: &str, text: &str, tip: &str| {
                let label = if level == 0 { format!("{glyph}  {text}") } else { glyph.to_string() };
                ui.add_enabled(on, egui::Button::new(label).frame_when_inactive(false)).on_hover_text(tip).clicked()
            };
            if level < 3 {
                if tool(ui, !running, icon::FAST_FORWARD, "Script", "Run as script (F5)") {
                    self.start_run(st, true);
                }
                if tool(ui, !running, icon::TREE_STRUCTURE, "Explain", "Explain plan (F10)") {
                    self.explain(st, false);
                }
                if tool(ui, true, icon::TEXT_ALIGN_LEFT, "Format", "Format SQL (Ctrl+Shift+F)") {
                    self.format_sql(st);
                }
            }
            ui.scope(|ui| {
                ui.visuals_mut().widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
                ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
                ui.menu_button(icon::DOTS_THREE, |ui| autocommit = self.more_menu(ui, st, true)).response.on_hover_text("More");
            });
            if connecting {
                theme::spinner(ui);
            } else if !connected && let Some(c) = self.conn.as_deref() && ui.button(format!("{}  Connect", icon::PLUG)).clicked() {
                st.connect(c);
            }
            let Some(pending) = pending else { return };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let button = |glyph: &str, text: &str, fg: egui::Color32, bg: egui::Color32| {
                    let text = if level < 2 { text } else { glyph };
                    egui::Button::new(RichText::new(text).font(theme::semibold(12.5)).color(fg)).fill(bg).stroke(egui::Stroke::NONE).corner_radius(7.0)
                };
                if ui.add(button(icon::CHECK, "Commit", p.warn, p.warn.gamma_multiply(0.16))).on_hover_text("Commit (F11)").clicked() {
                    self.end_tx(st, true);
                }
                if ui.add(button(icon::ARROW_COUNTER_CLOCKWISE, "Roll back", tone.text, tone.raised)).on_hover_text("Roll back (F12)").clicked() {
                    self.end_tx(st, false);
                }
                ui.add_space(4.0);
                let text = RichText::new(if level < 2 { format!("●  {pending}") } else { "●".into() }).color(p.warn);
                ui.label(text).on_hover_text(pending);
            });
        });
        if let Some((ac, c)) = autocommit.zip(self.conn.as_deref()) {
            st.set_autocommit(c, ac);
        }
    }

    fn cancel(&mut self, st: &State) {
        if let Some(run) = self.run.as_mut() {
            run.queue.clear();
            if let Some(s) = st.main(&run.conn) {
                s.cancel();
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        let running = self.run.is_some();
        // before drawing: a row that overflows widens the ui to fit it
        let avail = ui.available_width();
        // 0 labels, 1 icons only, 2 Auto-commit and file tools in the "more" menu, 3 run and transaction buttons too
        let level = self.toolbar_level;
        let compact = level >= 1;
        const COMBO_W: [f32; 2] = [200.0, 150.0];
        let label = |glyph: &str, text: &str| if compact { glyph.to_string() } else { format!("{glyph}  {text}") };
        let mut autocommit = None;
        let mut connect_shown = false;
        // widths of what the denser levels hide, measured while it is shown
        let (mut mid_w, mut tail_w, mut more_w) = (self.toolbar_mid_w, self.toolbar_tail_w, self.toolbar_more_w);
        let bar = ui.horizontal(|ui| {
            let name = self.conn.as_deref().map(|c| st.conn_name(c)).unwrap_or_else(|| "Choose connection".into());
            let mut pick = self.conn.clone();
            egui::ComboBox::from_id_salt(("sheet_conn", self.id)).selected_text(format!("{}  {name}", icon::DATABASE)).width(COMBO_W[compact as usize]).show_ui(ui, |ui| {
                for c in &st.store.conns {
                    ui.selectable_value(&mut pick, Some(c.id.clone()), &c.name);
                }
            });
            if pick != self.conn
                && let Some(id) = pick
            {
                self.choose_conn(id, st);
            }
            if let Some(c) = self.conn.clone() {
                let own = c.contains('#');
                let pending = st.conns.get(&c).is_some_and(|l| l.tx_pending);
                let toggle = egui::Button::new(icon::ARROWS_SPLIT).selected(own);
                let tip = if pending {
                    "Own session: commit or roll back first"
                } else {
                    "Own session: run this worksheet in a separate database session, with its own transaction (unshared worksheet)"
                };
                if ui.add_enabled(!running && !pending, toggle).on_hover_text(tip).on_disabled_hover_text(tip).clicked() {
                    self.toggle_own_session(st);
                }
            }
            let connected = self.conn.as_deref().is_some_and(|c| st.main(c).is_some());
            if let Some(c) = self.conn.as_deref() {
                if st.is_connecting(c) {
                    theme::spinner(ui);
                } else if !connected {
                    connect_shown = true;
                    if ui.button(label(icon::PLUG, "Connect")).on_hover_text("Connect").clicked() {
                        st.connect(c);
                    }
                }
            }
            ui.separator();
            let run_btn = ui.add_enabled(!running, egui::Button::new(RichText::new(format!("{}  Run", icon::PLAY)).color(p.on_accent)).fill(p.accent));
            if run_btn.on_hover_text("Run statement at cursor or selection (Ctrl+Enter)").clicked() {
                self.start_run(st, false);
            }
            let x = ui.cursor().min.x;
            if level < 3 {
                if ui.add_enabled(!running, egui::Button::new(label(icon::FAST_FORWARD, "Script"))).on_hover_text("Run as script (F5)").clicked() {
                    self.start_run(st, true);
                }
                if ui.add_enabled(!running, egui::Button::new(label(icon::TREE_STRUCTURE, "Explain"))).on_hover_text("Explain plan (F10)").clicked() {
                    self.explain(st, false);
                }
                if ui
                    .add_enabled(!running, egui::Button::new(icon::GAUGE))
                    .on_hover_text("Autotrace (F6): run the statement, then show the plan with actual rows and times. DML really runs.")
                    .clicked()
                {
                    self.explain(st, true);
                }
                mid_w = ui.cursor().min.x - x;
            }
            if running {
                if ui.button(format!("{}  Cancel", icon::STOP)).on_hover_text("Interrupt the running statement").clicked() {
                    self.cancel(st);
                }
                theme::spinner(ui);
                if let Some(r) = &self.run {
                    ui.label(RichText::new(format!("{:.1} s", r.started.elapsed().as_secs_f32())).color(p.muted));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
            let x = ui.cursor().min.x;
            if level < 3 {
                ui.separator();
                let pending = self.conn.as_deref().and_then(|c| st.conns.get(c)).is_some_and(|l| l.tx_pending);
                let commit_text = RichText::new(label(icon::CHECK, "Commit"));
                let commit = egui::Button::new(if pending { commit_text.color(p.warn) } else { commit_text });
                if ui.add_enabled(connected, commit).on_hover_text("Commit (F11)").clicked() {
                    self.end_tx(st, true);
                }
                if ui.add_enabled(connected, egui::Button::new(label(icon::ARROW_COUNTER_CLOCKWISE, "Rollback"))).on_hover_text("Roll back (F12)").clicked() {
                    self.end_tx(st, false);
                }
                mid_w += ui.cursor().min.x - x;
            }
            let ac = self.conn.as_deref().and_then(|c| st.conns.get(c)).map(|l| l.autocommit);
            let x = ui.cursor().min.x;
            if level < 2 {
                if let Some(mut ac) = ac
                    && theme::check(ui, &mut ac, "Auto-commit").on_hover_text("Commit after every statement").changed()
                {
                    autocommit = Some(ac);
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
                tail_w = ui.cursor().min.x - x;
            } else {
                ui.separator();
                ui.menu_button(icon::DOTS_THREE, |ui| autocommit = self.more_menu(ui, st, level >= 3))
                .response
                .on_hover_text("More");
                more_w = ui.cursor().min.x - x;
            }
            // what the buttons took (the row's own rect always spans the whole width)
            ui.cursor().min.x - ui.max_rect().min.x - ui.spacing().item_spacing.x
        });
        if let Some((ac, c)) = autocommit.zip(self.conn.as_deref()) {
            st.set_autocommit(c, ac);
        }
        (self.toolbar_mid_w, self.toolbar_tail_w, self.toolbar_more_w) = (mid_w, tail_w, more_w);
        let w = bar.inner;
        // the width one level less dense would take: this width plus what this level hides
        let wider = match level {
            0 => f32::INFINITY,
            1 => {
                let font = egui::TextStyle::Button.resolve(ui.style());
                let labels: f32 = ["Script", "Explain", "Commit", "Rollback", if connect_shown { "Connect" } else { "" }]
                    .iter()
                    .filter(|t| !t.is_empty())
                    .map(|t| ui.fonts_mut(|f| f.layout_no_wrap(format!("  {t}"), font.clone(), egui::Color32::WHITE).size().x))
                    .sum();
                w + labels + COMBO_W[0] - COMBO_W[1]
            }
            2 => w - more_w + tail_w,
            _ => w + mid_w,
        };
        // a pixel of slack so rounding cannot flip it back and forth
        let next = if w > avail && level < 3 { level + 1 } else if wider + 1.0 <= avail { level - 1 } else { level };
        if next != level {
            self.toolbar_level = next;
            ui.ctx().request_repaint();
        }
    }

    fn results_ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        let null = st.store.settings.null_text.clone();
        let font = st.store.settings.editor_font;
        let graphite = theme::graphite();
        let sheet = ui.max_rect();
        // the tools take a row of their own where they would run into the tabs
        let narrow = ui.available_width() < if graphite { 480.0 } else { 640.0 };
        ui.horizontal(|ui| {
            let n = self.results.len();
            let pane = self.pane;
            let tab = |ui: &mut egui::Ui, this: Pane, glyph: &str, text: &str| {
                if graphite { theme::text_tab(ui, pane == this, text) } else { ui.selectable_label(pane == this, format!("{glyph}  {text}")) }
            };
            // short names keep room for the filter beside them
            let short = graphite || ui.available_width() < 800.0;
            let unread = if self.output_unread { "Output •" } else { "Output" };
            let results = if n > 1 { format!("Results ({n})") } else { "Results".to_string() };
            if graphite {
                ui.spacing_mut().item_spacing.x = 4.0;
            }
            if tab(ui, Pane::Results, icon::TABLE, &results).clicked() {
                self.pane = Pane::Results;
            }
            if tab(ui, Pane::Script, icon::TERMINAL_WINDOW, if short { "Script" } else { "Script Output" }).clicked() {
                self.pane = Pane::Script;
            }
            if tab(ui, Pane::Output, icon::CHAT_TEXT, unread).on_hover_text("DBMS_OUTPUT and server notices").clicked() {
                self.pane = Pane::Output;
                self.output_unread = false;
            }
            if tab(ui, Pane::Plan, icon::TREE_STRUCTURE, if short { "Plan" } else { "Explain Plan" }).clicked() {
                self.pane = Pane::Plan;
            }
            if !narrow {
                self.pane_tools(ui, st);
            }
        });
        if narrow && self.pane != Pane::Plan {
            ui.horizontal(|ui| self.pane_tools(ui, st));
            if graphite {
                ui.add_space(4.0);
            }
        }
        if !graphite {
            ui.separator();
            self.pane_ui(ui, st, &null, font);
            return;
        }
        // hairlines from edge to edge of the sheet, and a footer about the rows
        let line = egui::Stroke::new(1.0, theme::line(ui));
        let top = ui.cursor().top() - ui.spacing().item_spacing.y;
        ui.painter().hline(sheet.x_range().expand(theme::CONTENT_PAD as f32), top, line);
        let rows = self.results.get(self.active_result).filter(|rt| self.pane == Pane::Results && rt.chart.is_none());
        let foot = if rows.is_some() { 26.0 } else { 0.0 };
        if let Some(rt) = rows {
            let y = sheet.bottom() - foot;
            ui.painter().hline(sheet.x_range().expand(theme::CONTENT_PAD as f32), y, line);
            let part = egui::Rect::from_min_max(egui::pos2(sheet.left() + 8.0, y), sheet.right_bottom());
            ui.scope_builder(egui::UiBuilder::new().max_rect(part).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                let g = &rt.grid;
                let all = if g.more || g.cut || g.fetching { "" } else { ", all fetched" };
                ui.label(RichText::new(format!("{}{all}", g.row_count_label())).size(12.0).color(p.muted));
                if let Some((n, sum)) = g.selection_stats() {
                    ui.label(RichText::new(format!("{n} cells")).size(12.0).color(p.muted));
                    if let Some((sum, avg)) = sum {
                        ui.label(RichText::new(format!("Sum {sum}")).size(12.0));
                        ui.label(RichText::new(format!("Average {avg}")).size(12.0));
                    }
                }
            });
        }
        // a grid fills the sheet, text starts under the tab's name
        let inset = if matches!(self.pane, Pane::Script | Pane::Output) { egui::vec2(8.0, 8.0) } else { egui::vec2(0.0, 2.0) };
        let body = egui::Rect::from_min_max(egui::pos2(sheet.left(), top) + inset, sheet.max - egui::vec2(0.0, foot));
        ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(body.expand2(egui::vec2(4.0, 0.0))));
            self.pane_ui(ui, st, &null, font);
        });
    }

    /// What can be done with the open result tab, at the right edge.
    fn pane_tools(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        let graphite = theme::graphite();
        // with room to spare, the buttons say what they do
        let words = graphite && ui.available_width() > 560.0;
        let tool = |glyph: &str, text: &str| {
            let b = egui::Button::new(if words { format!("{glyph}  {text}") } else { glyph.to_string() });
            if graphite { b.frame_when_inactive(false) } else { b }
        };
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match self.pane {
            Pane::Results => {
                if let Some(rt) = self.results.get_mut(self.active_result) {
                    let dirty = rt.grid.unsaved();
                    if dirty && rt.save.is_none() {
                        if theme::primary(ui, format!("{}  Save", icon::FLOPPY_DISK)).on_hover_text("Write the changed rows to the table").clicked()
                            && let Some((table, keys)) = rt.edit.clone()
                            && let Some(s) = st.main(&rt.conn)
                        {
                            rt.grid.commit_editing();
                            let stmts = crate::objview::edit_statements(&rt.grid, s.dialect, &table, &keys);
                            let commit = st.conns.get(&rt.conn).is_some_and(|l| l.commits_itself());
                            rt.save = Some(s.run(&st.ctx, move |db| crate::objview::apply_edits(db, &stmts, commit)));
                        }
                        if ui.button("Revert").clicked() {
                            rt.grid.revert();
                        }
                    }
                    if rt.save.is_some() {
                        theme::spinner(ui);
                    }
                    if ui.add(tool(icon::EXPORT, "Export")).on_hover_text("Export").clicked() {
                        self.export = Some((self.active_result, ExportDlg::default()));
                    }
                    if ui.add(tool(icon::CHART_BAR, "Chart").selected(rt.chart.is_some())).on_hover_text("Chart: first column as labels, numeric columns as series").clicked() {
                        rt.chart = if rt.chart.is_some() { None } else { Some(Default::default()) };
                    }
                    if let Some(kind) = rt.chart.as_mut() {
                        for k in crate::chart::ChartKind::ALL.iter().rev() {
                            ui.selectable_value(kind, *k, k.label());
                        }
                    }
                    if rt.grid.more && ui.add_enabled(rt.fetch.is_none(), egui::Button::new("Fetch all")).clicked() {
                        rt.fetch_all = true;
                        if let Some(s) = st.main(&rt.conn) {
                            let tag = rt.grid.tag;
                            rt.grid.fetching = true;
                            rt.fetch = Some(s.run(&st.ctx, move |db| db.fetch(tag, 5000)));
                        }
                    }
                    if rt.fetch.is_some() {
                        theme::spinner(ui);
                    }
                    if !graphite && ui.available_width() > 80.0 {
                        ui.label(RichText::new(rt.grid.row_count_label()).color(p.muted));
                    }
                    if ui.available_width() > 90.0 {
                        ui.add(crate::theme::line_edit(&mut rt.grid.filter).hint_text(format!("{}  Filter rows", icon::FUNNEL)).desired_width(180.0));
                    }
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
                    if theme::check(ui, &mut on, "Capture DBMS_OUTPUT").changed() {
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
    }

    /// The content of the open result tab.
    fn pane_ui(&mut self, ui: &mut egui::Ui, st: &mut State, null: &str, font: f32) {
        let p = theme::of(ui);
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
                    Some(rt) if rt.chart.is_some() => {
                        let t = rt.grid.visible_table(1000);
                        crate::chart::show(ui, &format!("chart{}", self.id), &t, rt.chart.unwrap_or_default(), &mut rt.chart_off);
                    }
                    Some(rt) => match rt.grid.show(ui, null, font - 1.0) {
                        Some(grid::Action::FetchMore) => {
                            if rt.fetch.is_none()
                                && let Some(s) = st.main(&rt.conn)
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
                    g.show(ui, null, font - 1.0);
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
            if theme::title_bar(ui, "Enter binds", true) {
                cancel = true;
            }
            ui.label(RichText::new(bp.item.sql.lines().next().unwrap_or("")).monospace().weak());
            ui.add_space(6.0);
            egui::Grid::new("binds").num_columns(3).spacing([10.0, 6.0]).show(ui, |ui| {
                for i in 0..bp.names.len() {
                    // positional parameters ($1, ?) are named by number
                    let label = if bp.names[i].parse::<usize>().is_ok() { format!("#{}", bp.names[i]) } else { format!(":{}", bp.names[i]) };
                    ui.label(RichText::new(label).monospace());
                    let r = ui.add_enabled_ui(!bp.nulls[i], |ui| ui.add_sized([240.0, 24.0], crate::theme::line_edit(&mut bp.values[i]))).inner;
                    if i == 0 {
                        theme::autofocus(ui, &r);
                    }
                    if theme::submitted(ui, &r) {
                        ok = true;
                    }
                    theme::check(ui, &mut bp.nulls[i], "NULL");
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
        // behind a dialog the keys belong to the dialog
        if active && self.bind_prompt.is_none() && ui.memory(|m| m.top_modal_layer().is_none()) {
            self.shortcuts(ui, st);
        }
        let d = self.dialect(st);
        let graphite = theme::graphite();
        if !graphite && let Some(c) = self.conn.as_deref().and_then(|c| st.store.conn(c)).and_then(|c| c.color) {
            let r = ui.available_rect_before_wrap();
            ui.painter().rect_filled(egui::Rect::from_min_size(r.min, egui::vec2(r.width(), 3.0)), 0.0, egui::Color32::from_rgb(c[0], c[1], c[2]));
            ui.add_space(3.0);
        }
        if !graphite {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 6)).show(ui, |ui| self.toolbar(ui, st));
        }
        let (top, bottom) = theme::vsplit(ui, egui::Id::unique(("split", self.id)), &mut self.results_h);
        if graphite {
            theme::sheet(ui, top);
            theme::sheet(ui, bottom);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(bottom), |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 4)).show(ui, |ui| self.results_ui(ui, st));
        });
        // the lower corners of the sheet stay round
        let top = if graphite { top.with_max_y(top.bottom() - 6.0) } else { top };
        ui.scope_builder(egui::UiBuilder::new().max_rect(top), |ui| {
            let font = st.store.settings.editor_font;
            if graphite {
                egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 12, top: 10, bottom: 10 }).show(ui, |ui| self.toolbar_graphite(ui, st));
                let y = ui.cursor().top() - ui.spacing().item_spacing.y;
                ui.painter().hline(top.x_range(), y, egui::Stroke::new(1.0, theme::line(ui)));
                if self.editor.touched {
                    self.move_notes(d);
                }
                self.editor.marks = self.marks(st);
            }
            self.editor.running = self.running_lines();
            let out = self.editor.show(ui, d, font);
            if out.changed {
                self.move_notes(d);
                ui.ctx().request_repaint();
            }
            if graphite {
                self.mark_statement(d, ui.ctx());
            }
            self.ghost_tick(st, out.changed, ui.ctx());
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
                Some(rt) => dlg.ui(ui.ctx(), &rt.grid, &rt.grid.target, rt.grid.dialect),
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
    #[ignore]
    fn live_editable_results() {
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
        let mut ora = crate::db::oracle::connect(&p(Dialect::Oracle, 1521, "FREEPDB1", "demo", "demo")).unwrap().db;
        let step = exec_step(ora.as_mut(), "select * from emp e where deptno = 10", &[], 50, Some("DEMO")).unwrap();
        assert_eq!(step.edit.as_ref().map(|e| e.0.as_str()), Some("emp"));
        let Ok(Outcome::Rows { table, .. }) = step.outcome else { panic!() };
        assert_eq!((table.cols[0].name.as_str(), table.cols[1].name.as_str()), ("ROWID$", "EMPNO"));
        // aggregates fall back to the plain query
        let step = exec_step(ora.as_mut(), "select count(*) from emp", &[], 50, Some("DEMO")).unwrap();
        assert!(step.edit.is_none() && step.outcome.is_ok());

        let mut pg = crate::db::pg::connect(&p(Dialect::Postgres, 5433, "admin", "admin", "admin")).unwrap().db;
        pg.exec("create table if not exists hematite_e (id int primary key, v text)", &[], 1).unwrap();
        pg.set_autocommit(false);
        pg.exec("insert into hematite_e values (1, 'a') on conflict do nothing", &[], 1).unwrap();
        // a failed row-id attempt inside the open transaction must not abort it
        let step = exec_step(pg.as_mut(), "select count(*) from hematite_e", &[], 50, Some("public")).unwrap();
        assert!(step.edit.is_none() && step.outcome.is_ok(), "{:?}", step.outcome.err().map(|e| e.msg));
        let step = exec_step(pg.as_mut(), "select * from hematite_e", &[], 50, Some("public")).unwrap();
        assert!(step.edit.is_some());
        pg.rollback().unwrap();
        pg.set_autocommit(true);
        pg.exec("drop table hematite_e", &[], 1).unwrap();

        let mut my = crate::db::mysql::connect(&p(Dialect::MySql, 3307, "demo", "demo", "demo")).unwrap().db;
        let step = exec_step(my.as_mut(), "SELECT * FROM hematite_t ORDER BY id LIMIT 3", &[], 50, Some("demo")).unwrap();
        assert_eq!(step.edit, Some(("hematite_t".to_string(), vec!["id".to_string()])));
        let Ok(Outcome::Rows { table, .. }) = step.outcome else { panic!() };
        assert_eq!((table.cols[0].name.as_str(), table.text(0, 0)), ("key$", "1"));
    }

    /// Rows at the same place in two partitions: an edit changes one of them.
    #[test]
    #[ignore]
    fn live_partition_edit() {
        use crate::db::ConnectParams;
        let p = ConnectParams { dialect: Some(Dialect::Postgres), host: "127.0.0.1".into(), port: 5433, service: "admin".into(), user: "admin".into(), password: "admin".into(), ..Default::default() };
        let mut pg = crate::db::connect(&p).unwrap().db;
        for sql in [
            "drop table if exists hematite_p",
            "create table hematite_p (id int, v text) partition by list (id)",
            "create table hematite_p1 partition of hematite_p for values in (1)",
            "create table hematite_p2 partition of hematite_p for values in (2)",
            "insert into hematite_p values (1, 'a'), (2, 'b')",
        ] {
            pg.exec(sql, &[], 1).unwrap();
        }
        let step = exec_step(pg.as_mut(), "select * from hematite_p", &[], 50, Some("public")).unwrap();
        assert!(step.edit.is_some());
        let Ok(Outcome::Rows { table, .. }) = step.outcome else { panic!() };
        let row = table.rows.iter().position(|r| r[1].as_deref() == Some("2")).unwrap();
        let mut g = Grid::new(table, false, 0);
        g.edits = Some(Default::default());
        g.edits.as_mut().unwrap().changed.insert((row, 2), Some("new".into()));
        let stmts = crate::objview::edit_statements(&g, Dialect::Postgres, "public.hematite_p", &[]);
        crate::objview::apply_edits(pg.as_mut(), &stmts, true).unwrap_or_else(|e| panic!("{}", e.msg));
        let t = pg.query("select v from hematite_p order by id", &[]).unwrap();
        assert_eq!(t.first_col(), ["a", "new"]);
        pg.exec("drop table hematite_p", &[], 1).unwrap();
    }

    #[test]
    fn aliases_and_tables() {
        let s = "select e.ename from scott.emp e join dept as d on d.deptno = e.deptno";
        assert_eq!(resolve_alias(s, "e", Dialect::Oracle).as_deref(), Some("scott.emp"));
        assert_eq!(resolve_alias(s, "d", Dialect::Oracle).as_deref(), Some("dept"));
        assert_eq!(resolve_alias(s, "x", Dialect::Oracle), None);
        assert_eq!(statement_tables("select * from a, b where x in (select 1 from c)", Dialect::Oracle), ["a", "b", "c"]);
        assert_eq!(statement_tables(s, Dialect::Oracle), ["scott.emp", "dept"]);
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
        // opened by hand, also with auto-commit; a block in Oracle
        assert_eq!(tx_effect("begin", Dialect::Postgres, true), Some(true));
        assert_eq!(tx_effect("start transaction", Dialect::MySql, true), Some(true));
        assert_eq!(tx_effect("begin null; end;", o, true), None);
        assert_eq!(tx_effect("with x as (select 1 as id) update t set a = 1 from x where t.id = x.id", Dialect::Postgres, false), Some(true));
        assert_eq!(tx_effect("with x as (select 'update' as u) select * from x", Dialect::Postgres, false), None);
    }

    #[test]
    fn notes_follow_their_statement() {
        let d = Dialect::Oracle;
        let text = "select 1 from dual;\n\nselect nam from star;\n";
        let mut w = Worksheet::new(None, text.into(), None);
        let item = |sql: &str| Item { sql: sql.into(), start: text.find(sql).unwrap(), binds: None };
        let step = |outcome| Step { outcome, output: Vec::new(), ms: 3, serveroutput: None, edit: None };
        let rows = Table { cols: Vec::new(), rows: vec![vec![Some("1".into())]] };
        let a = w.note("c", &item("select 1 from dual"), &step(Ok(Outcome::Rows { table: rows, more: false, tag: 0 }))).unwrap();
        let mut e = crate::db::DbError::new("ORA-00904: \"NAM\": invalid identifier\nHelp: ...");
        e.offset = Some(7);
        let b = w.note("c", &item("select nam from star"), &step(Err(e))).unwrap();
        assert_eq!((a.text.as_str(), b.text.as_str(), &b.sql[b.error.clone()]), ("1 row in 3 ms", "ORA-00904: \"NAM\": invalid identifier", "nam"));
        (w.notes, w.noted_len) = (vec![a, b], text.len());
        let edit = |w: &mut Worksheet, at: usize, s: &str| {
            w.editor.text.insert_str(at, s);
            w.move_notes(d);
            w.notes.iter().map(|n| n.start).collect::<Vec<_>>()
        };
        // a line above moves both, one between only the second, one behind neither
        assert_eq!(edit(&mut w, 0, "-- x\n"), [5, 26]);
        assert_eq!(edit(&mut w, 25, "\n"), [5, 27]);
        let end = w.editor.text.len();
        assert_eq!(edit(&mut w, end, "select 2 from dual"), [5, 27]);
        // a changed statement loses its note
        assert_eq!(edit(&mut w, 13, " + 1"), [31]);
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

    #[test]
    fn lost_connection_errors() {
        assert!(crate::db::is_lost("ORA-03113: end-of-file on communication channel"));
        assert!(crate::db::is_lost("DPI-1080: connection was closed by ORA-3113"));
        assert!(crate::db::is_lost("ERROR 2013 (HY000): Lost connection to MySQL server during query"));
        assert!(!crate::db::is_lost("ORA-00942: table or view does not exist"));
    }

    #[test]
    #[ignore]
    fn live_describe() {
        use crate::db::ConnectParams;
        let p = ConnectParams {
            dialect: Some(Dialect::Oracle),
            host: "127.0.0.1".into(),
            port: 1521,
            service: "FREEPDB1".into(),
            user: "demo".into(),
            password: "demo".into(),
            ..Default::default()
        };
        let mut ora = crate::db::oracle::connect(&p).unwrap().db;
        let out = |db: &mut dyn Db, sql: &str| match exec_step(db, sql, &[], 50, None).unwrap().outcome {
            Ok(Outcome::Done(t)) => t,
            other => panic!("{sql}: {:?}", other.err().map(|e| e.msg)),
        };
        let t = out(ora.as_mut(), "DESCRIBE emp");
        assert!(t.contains("EMPNO") && t.contains("NOT NULL") && t.contains("NUMBER(4)"), "{t}");
        assert!(out(ora.as_mut(), "desc demo.dept;").contains("DNAME"));
        let err = exec_step(ora.as_mut(), "DESCRIBE no_such_table", &[], 50, None).unwrap().outcome.err().unwrap();
        assert_eq!(err.msg, "ERROR: object no_such_table does not exist");
    }
}

/// The name or word at byte `off`, what an error message points at.
fn word_at(s: &str, off: usize) -> std::ops::Range<usize> {
    let start = floor_boundary(s, off);
    let len = s[start..].find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#'))).unwrap_or(s.len() - start);
    start..start + len
}

/// The first line of an error message, cut to fit beside a line of code.
fn first_line(msg: &str) -> String {
    let line = msg.lines().next().unwrap_or("").trim();
    match line.char_indices().nth(120) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}
