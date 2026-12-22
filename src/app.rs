//! Application shell: shared state, connection lifecycle, menus, dialogs,
//! the connections sidebar and the tab dock.

use crate::db::{ConnectParams, ObjRef, Session, Task, Tls};
use crate::objview::ObjectView;
use crate::sql::Dialect;
use crate::store::{self, ConnConfig, Design, Env, Store, ThemePref};
use crate::theme;
use crate::tree::ConnTree;
use crate::worksheet::Worksheet;
use egui::{Key, Modifiers, RichText};
use egui_dock::tab_viewer::OnCloseResponse;
use egui_dock::{DockArea, DockState, Node, NodePath, Split, TabViewer};
use egui_phosphor::bold as icon;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

mod graphite;

/// A saved connection while the app runs.
#[derive(Default)]
pub struct Live {
    pub main: Option<Session>,
    pub meta: Option<Session>,
    pub connecting: Option<Task<Session>>,
    meta_connecting: Option<Task<Session>>,
    meta_failed: bool,
    /// Kept in memory for the second session and reconnects.
    pub password: String,
    /// The user answered the password prompt (an empty password is valid).
    password_asked: bool,
    /// The server refused the password: ask instead of taking it from the keyring again.
    password_rejected: bool,
    pub error: Option<String>,
    pub tx_pending: bool,
    /// Rows changed in the open transaction, and whether something else changed too (PL/SQL, DDL).
    tx_rows: u64,
    tx_other: bool,
    /// How each transaction so far ended: committed or not.
    pub tx_ends: Vec<bool>,
    pub autocommit: bool,
    pub tree: ConnTree,
    pub names: Option<Vec<String>>,
    names_task: Option<Task<Vec<String>>>,
    pub columns: HashMap<String, Vec<(String, String)>>,
    col_tasks: HashMap<String, Task<crate::db::Table>>,
    /// Work to do once connected.
    pub then: Vec<Action>,
}

impl Live {
    /// Forget what is known about the schema; it loads again on use.
    pub fn reload(&mut self) {
        self.tree.invalidate();
        self.names = None;
        self.columns.clear();
        // answers still on their way are from before the change
        self.names_task = None;
        self.col_tasks.clear();
    }

    /// A step of the open transaction changed `rows` rows (`None`: it cannot be told).
    pub fn tx_add(&mut self, rows: Option<u64>) {
        self.tx_pending = true;
        match rows {
            Some(n) => self.tx_rows += n,
            None => self.tx_other = true,
        }
    }

    pub fn tx_end(&mut self, committed: bool) {
        if std::mem::take(&mut self.tx_pending) {
            self.tx_ends.push(committed);
        }
        (self.tx_rows, self.tx_other) = (0, false);
    }

    /// Each statement commits by itself, and no transaction was opened by hand.
    pub fn commits_itself(&self) -> bool {
        self.autocommit && !self.tx_pending
    }

    /// What is not committed yet, in words.
    pub fn tx_label(&self) -> String {
        match self.tx_rows {
            n if n == 0 || self.tx_other => "Uncommitted changes".into(),
            1 => "1 row not committed".into(),
            n => format!("{n} rows not committed"),
        }
    }
}

/// A commit or rollback on its way to the server.
pub struct TxEnd {
    conn: String,
    pub commit: bool,
    /// Its place in [`Live::tx_ends`], when there was something to end.
    end: Option<usize>,
    task: Task<()>,
}

pub enum Action {
    NewSheet { conn: Option<String>, text: String, path: Option<PathBuf> },
    /// Open a worksheet for the connection unless one is open already.
    EnsureSheet(String),
    /// End every open transaction, then quit.
    Quit { commit: bool },
    OpenObject { conn: String, obj: ObjRef },
    /// Open an object on its SQL tab.
    OpenDdl { conn: String, obj: ObjRef },
    Disconnect(String),
    EndTx { conn: String, commit: bool, then_disconnect: bool },
    DeleteConn(String),
    ClearHistory,
    CloseTab(u64),
    /// Switch a worksheet to a connection, ending the session of its own.
    SetConn { sheet: u64, conn: String },
    /// Save a worksheet over a file that was changed elsewhere.
    OverwriteFile(u64),
    FocusTab(u64),
    InsertText(String),
    RunSql { conn: String, sql: String, refresh: Option<(String, crate::db::ObjKind)> },
    OpenFile,
    /// Put a PDF beside the code, or over the full page as a tab with it.
    PlacePdf { id: u64, beside: bool },
    /// Import a file into `table`, or into a new table when `None`.
    Import { conn: String, schema: String, table: Option<String> },
    /// Create dialog for a table, view, index or sequence (index: on `table`).
    NewObject { conn: String, schema: String, kind: crate::db::ObjKind, table: Option<String> },
    AlterTable { conn: String, schema: String, table: String },
    OpenReports(String),
    OpenDiagram { conn: String, schema: String },
    OpenCompare { conn: String, schema: String },
    CopyTable { conn: String, obj: ObjRef },
    NewNotebook,
    /// utPLSQL for `schema.package` or a whole schema.
    RunTests { conn: String, target: String },
    /// Git for the active worksheet's folder, or a folder to pick.
    OpenGit,
    OpenConsole(String),
    Debug { conn: String, obj: ObjRef },
}

#[derive(Clone, Copy, PartialEq)]
pub enum ToastKind {
    Info,
    Error,
}

struct Toast {
    text: String,
    kind: ToastKind,
    until: Instant,
}

pub struct Confirm {
    pub title: String,
    pub text: String,
    /// SQL the action runs, shown as code under the text; empty for none.
    pub code: String,
    /// Label, action, destructive.
    pub buttons: Vec<(String, Action, bool)>,
}

struct ConnDialog {
    cfg: ConnConfig,
    password: String,
    is_new: bool,
    test: Option<Task<Session>>,
    result: Option<Result<String, String>>,
    wallet_pick: Option<Task<Option<std::path::PathBuf>>>,
    /// Wallet path the aliases were read from, and the aliases.
    aliases: (String, Vec<String>),
}

struct PasswordPrompt {
    id: String,
    password: String,
    save: bool,
}

pub struct State {
    pub ctx: egui::Context,
    pub store: Store,
    pub conns: HashMap<String, Live>,
    pub actions: Vec<Action>,
    toasts: Vec<Toast>,
    /// Tab with keyboard focus; only it reacts to shortcuts.
    pub active: Option<u64>,
    conn_dialog: Option<ConnDialog>,
    password_prompt: Option<PasswordPrompt>,
    pub confirm: Option<Confirm>,
    history_open: bool,
    history_filter: String,
    settings_open: bool,
    shortcuts_open: bool,
    about_open: bool,
    /// About: the logo once loaded, and whether the crate licenses are shown instead of the fonts'.
    about_logo: Option<egui::TextureHandle>,
    about_crates: bool,
    ic_setup: Option<Option<Task<PathBuf>>>,
    /// Download of llama.cpp and the ghost text model, and its last error.
    ghost_setup: Option<Task<()>>,
    ghost_error: String,
    file_task: Option<Task<Option<PathBuf>>>,
    tree_filter: String,
    import: Option<crate::import::ImportDlg>,
    ddl: Option<crate::ddl::DdlDlg>,
    copy: Option<crate::copy::CopyDlg>,
    tests: Option<crate::utplsql::TestDlg>,
    git_pick: Option<Task<Option<PathBuf>>>,
    /// Graphite: the command palette, the logo once loaded, the table shown under the tree, and the tabs
    /// whose content was drawn (last frame, and this one so far).
    palette: Option<graphite::Palette>,
    logo: Option<egui::TextureHandle>,
    pub inspect: Option<(String, ObjRef)>,
    shown: Vec<u64>,
    showing: Vec<u64>,
    /// The active tab and how far it sticks out of the tab bar, and the one last brought into view.
    tab_out: Option<(u64, f32)>,
    tab_in_view: Option<u64>,
    pub updater: crate::update::Updater,
    /// Commits and rollbacks nobody waits for; only a failure is told.
    ending: Vec<TxEnd>,
}

pub fn next_id() -> u64 {
    crate::db::next_tag()
}

impl State {
    pub fn toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        let secs = if kind == ToastKind::Error { 9 } else { 4 };
        self.toasts.push(Toast { text: text.into(), kind, until: Instant::now() + Duration::from_secs(secs) });
    }

    pub fn conn_name(&self, id: &str) -> String {
        let name = self.store.conn(id).map(|c| c.name.clone()).unwrap_or_else(|| "(deleted connection)".into());
        if id.contains('#') { format!("{name} · own session") } else { name }
    }

    /// The connection's own colour, or the one of its environment.
    pub fn conn_color(&self, id: &str) -> Option<egui::Color32> {
        let c = self.store.conn(id)?;
        let dark = self.ctx.global_style().visuals.dark_mode;
        c.color.map(|c| egui::Color32::from_rgb(c[0], c[1], c[2])).or(c.env.map(|e| theme::env_color(e, dark)))
    }

    pub fn dialect(&self, id: &str) -> Dialect {
        self.store.conn(id).map_or(Dialect::Oracle, |c| c.dialect())
    }

    pub fn live(&mut self, id: &str) -> &mut Live {
        self.conns.entry(id.to_string()).or_default()
    }

    pub fn main(&self, id: &str) -> Option<&Session> {
        self.conns.get(id).and_then(|l| l.main.as_ref())
    }

    pub fn awaiting_password(&self, id: &str) -> bool {
        self.password_prompt.as_ref().is_some_and(|p| p.id == id)
    }

    pub fn is_connecting(&self, id: &str) -> bool {
        self.conns.get(id).is_some_and(|l| l.connecting.is_some())
    }

    pub fn params(&self, id: &str) -> Option<ConnectParams> {
        let cfg = self.store.conn(id)?;
        let mut p = cfg.params.clone();
        p.dialect = Some(cfg.dialect());
        p.password = self.conns.get(id).map(|l| l.password.clone()).unwrap_or_default();
        Some(p)
    }

    /// Start connecting; asks for the password when none is known.
    pub fn connect(&mut self, id: &str) {
        let Some(cfg) = self.store.conn(id).cloned() else { return };
        // an unshared worksheet borrows the password its connection already has
        let known = self.conns.get(store::base_id(id)).map(|l| l.password.clone()).unwrap_or_default();
        let live = self.live(id);
        if live.password.is_empty() && !known.is_empty() {
            live.password = known;
        }
        if live.main.is_some() || live.connecting.is_some() {
            return;
        }
        if live.password.is_empty()
            && cfg.save_password
            && !live.password_rejected
            && let Some(pw) = store::password_get(store::base_id(id))
        {
            live.password = pw;
        }
        if live.password.is_empty() && !live.password_asked && !cfg.params.external_auth {
            self.password_prompt = Some(PasswordPrompt { id: id.to_string(), password: String::new(), save: cfg.save_password });
            return;
        }
        live.autocommit = cfg.autocommit;
        live.error = None;
        let p = self.params(id).unwrap();
        let task = Session::connect(p, self.ctx.clone());
        self.live(id).connecting = Some(task);
    }

    /// The browsing session: a second connection so long queries do not
    /// block the tree. Falls back to the main one if the server refuses.
    pub fn meta(&mut self, id: &str) -> Option<&Session> {
        let ctx = self.ctx.clone();
        let params = self.params(id);
        let live = self.conns.get_mut(id)?;
        live.main.as_ref()?;
        if live.meta.is_none() && live.meta_connecting.is_none() && !live.meta_failed {
            live.meta_connecting = params.map(|p| Session::connect(p, ctx));
        }
        if live.meta_failed { live.main.as_ref() } else { live.meta.as_ref() }
    }

    pub fn disconnect(&mut self, id: &str) {
        if let Some(l) = self.conns.get_mut(id) {
            l.main = None;
            l.meta = None;
            l.connecting = None;
            l.meta_connecting = None;
            l.meta_failed = false;
            l.tx_end(false);
            l.tree = ConnTree::default();
            l.names = None;
            l.names_task = None;
            l.columns.clear();
            l.col_tasks.clear();
        }
        self.inspect.take_if(|(c, _)| c == id);
    }

    pub fn request_disconnect(&mut self, id: &str) {
        if self.conns.get(id).is_some_and(|l| l.tx_pending) {
            self.confirm = Some(Confirm {
                title: "Uncommitted changes".into(),
                text: format!("{} has a transaction with uncommitted changes.", self.conn_name(id)),
                code: String::new(),
                buttons: vec![
                    ("Commit and disconnect".into(), Action::EndTx { conn: id.into(), commit: true, then_disconnect: true }, false),
                    ("Roll back and disconnect".into(), Action::EndTx { conn: id.into(), commit: false, then_disconnect: true }, true),
                ],
            });
        } else {
            self.disconnect(id);
        }
    }

    pub fn set_autocommit(&mut self, id: &str, on: bool) {
        let Some(live) = self.conns.get_mut(id) else { return };
        if on && live.tx_pending {
            // MySQL would commit it unasked, PostgreSQL would go on without committing anything
            self.toast("Commit or roll back first, then turn on Auto-commit.", ToastKind::Error);
            return;
        }
        live.autocommit = on;
        if let Some(s) = &live.main {
            s.run(&self.ctx, move |db| {
                db.set_autocommit(on);
                Ok(())
            });
        }
    }

    /// Commit or roll back the main session of a connection.
    pub fn end_tx(&mut self, id: &str, commit: bool) -> Option<TxEnd> {
        let ctx = self.ctx.clone();
        let s = self.main(id)?;
        let task = s.run(&ctx, move |db| if commit { db.commit() } else { db.rollback() });
        let live = self.live(id);
        let end = live.tx_pending.then_some(live.tx_ends.len());
        live.tx_end(commit);
        Some(TxEnd { conn: id.to_string(), commit, end, task })
    }

    /// Commit or roll back with nobody waiting for it; says so when it fails.
    pub fn end_tx_now(&mut self, id: &str, commit: bool) {
        let t = self.end_tx(id, commit);
        self.ending.extend(t);
    }

    /// Whether a commit or rollback worked, once that is known; a failure is told.
    pub fn tx_over(&mut self, t: &mut TxEnd) -> Option<bool> {
        let r = t.task.poll()?;
        if let Err(e) = &r {
            // not committed after all
            if let Some(end) = t.end.and_then(|i| self.conns.get_mut(&t.conn)?.tx_ends.get_mut(i)) {
                *end = false;
            }
            let what = if t.commit { "Not committed" } else { "Rolling back failed" };
            self.toast(format!("{}: {what}. {}", self.conn_name(&t.conn), e.msg), ToastKind::Error);
        }
        Some(r.is_ok())
    }

    /// Keep the transaction and the known schema up to date after `sql` ran on the main session and changed
    /// `rows` rows (`None`: it cannot be told). Returns the transaction these rows wait in, as an index in
    /// [`Live::tx_ends`].
    pub fn ran(&mut self, id: &str, sql: &str, rows: Option<u64>) -> Option<usize> {
        let d = self.dialect(id);
        let live = self.conns.get_mut(id)?;
        let word = crate::sql::leading_words(sql, d, 1).into_iter().next().unwrap_or_default();
        // BEGIN itself changes nothing; in Oracle it starts a block
        let rows = if d != Dialect::Oracle && matches!(word.as_str(), "BEGIN" | "START") { Some(0) } else { rows };
        let tx = crate::worksheet::tx_effect(sql, d, live.commits_itself());
        match tx {
            Some(true) => live.tx_add(rows),
            Some(false) => live.tx_end(!matches!(word.as_str(), "ROLLBACK" | "ABORT")),
            None => {}
        }
        let end = (tx == Some(true) && rows.is_some_and(|n| n > 0)).then_some(live.tx_ends.len());
        if matches!(word.as_str(), "CREATE" | "DROP" | "ALTER" | "RENAME") {
            live.reload();
            // a worksheet with a session of its own: the tree shows the connection's
            if let Some(base) = self.conns.get_mut(store::base_id(id)) {
                base.reload();
            }
        }
        end
    }

    /// Object names for completion, loaded once per connection.
    pub fn completion_names(&mut self, id: &str) -> Option<&Vec<String>> {
        let ctx = self.ctx.clone();
        if self.conns.get(id).is_some_and(|l| l.names.is_none() && l.names_task.is_none()) {
            let task = self.meta(id).map(|s| s.run(&ctx, |db| db.completion_names()));
            self.live(id).names_task = task;
        }
        self.conns.get(id).and_then(|l| l.names.as_ref())
    }

    /// Columns (name, type) of a table for completion; `None` while loading.
    pub fn table_columns(&mut self, id: &str, schema: &str, table: &str) -> Option<&Vec<(String, String)>> {
        let key = format!("{schema}.{table}");
        let ctx = self.ctx.clone();
        let needs = self.conns.get(id).is_some_and(|l| !l.columns.contains_key(&key) && !l.col_tasks.contains_key(&key));
        if needs {
            let obj = ObjRef { kind: crate::db::ObjKind::Table, schema: schema.into(), name: table.into() };
            if let Some(t) = self.meta(id).map(|s| s.run(&ctx, move |db| db.info(&obj, crate::db::InfoTab::Columns))) {
                self.live(id).col_tasks.insert(key.clone(), t);
            }
        }
        self.conns.get(id).and_then(|l| l.columns.get(&key))
    }

    fn poll(&mut self) {
        let mut ending = std::mem::take(&mut self.ending);
        ending.retain_mut(|t| self.tx_over(t).is_none());
        self.ending = ending;
        let ids: Vec<String> = self.conns.keys().cloned().collect();
        for id in ids {
            let name = self.conn_name(&id);
            let ctx = self.ctx.clone();
            let capture = self.store.settings.capture_output;
            // a dead connection (network drop, killed session) is dropped; the next run connects again
            let l = &self.conns[&id];
            if l.main.as_ref().is_some_and(Session::is_lost) {
                let gone = if l.tx_pending { " Uncommitted changes are gone." } else { "" };
                self.disconnect(&id);
                self.live(&id).error = Some("the connection was lost".into());
                self.toast(format!("{name}: the connection was lost.{gone} The next run connects again."), ToastKind::Error);
                continue;
            }
            let live = self.conns.get_mut(&id).unwrap();
            if live.meta.as_ref().is_some_and(Session::is_lost) {
                live.meta = None;
            }
            if let Some(r) = live.connecting.as_mut().and_then(|t| t.poll()) {
                live.connecting = None;
                match r {
                    Ok(s) => {
                        let ac = live.autocommit;
                        s.run(&ctx, move |db| {
                            db.set_autocommit(ac);
                            db.set_output(capture)
                        });
                        live.main = Some(s);
                        let then = std::mem::take(&mut live.then);
                        self.actions.extend(then);
                        self.toast(format!("Connected to {name}"), ToastKind::Info);
                    }
                    Err(e) => {
                        live.then.clear();
                        live.error = Some(e.msg.clone());
                        if ["ORA-01017", "password authentication failed", "SQLSTATE 28P01", "ERROR 1045"].iter().any(|m| e.msg.contains(m)) {
                            live.password_rejected = true;
                            live.password.clear();
                            live.password_asked = false;
                        }
                        if e.msg.contains("DPI-1047") || e.msg.contains("Instant Client") {
                            self.ic_setup = Some(None);
                        } else {
                            self.toast(format!("{name}: {}", e.msg), ToastKind::Error);
                        }
                    }
                }
                continue;
            }
            let live = self.conns.get_mut(&id).unwrap();
            if let Some(r) = live.meta_connecting.as_mut().and_then(|t| t.poll()) {
                live.meta_connecting = None;
                match r {
                    Ok(s) => live.meta = Some(s),
                    Err(_) => live.meta_failed = true,
                }
            }
            if let Some(r) = live.names_task.as_mut().and_then(|t| t.poll()) {
                live.names_task = None;
                live.names = Some(r.unwrap_or_default());
            }
            let done: Vec<String> =
                live.col_tasks.iter_mut().filter_map(|(k, t)| t.poll().map(|r| (k.clone(), r))).map(|(k, r)| {
                    let cols = r.map(|t| (0..t.rows.len()).map(|i| (t.text(i, 0).to_string(), t.text(i, 1).to_string())).collect()).unwrap_or_default();
                    live.columns.insert(k.clone(), cols);
                    k
                }).collect();
            for k in done {
                live.col_tasks.remove(&k);
            }
            let pending = live.tree.pending.len();
            let errors = live.tree.poll();
            if live.tree.pending.len() < pending {
                // dropped or compiled from the tree: completion learns it too
                (live.names, live.names_task) = (None, None);
                live.columns.clear();
                live.col_tasks.clear();
            }
            for e in errors {
                self.toast(e, ToastKind::Error);
            }
        }
        self.toasts.retain(|t| t.until > Instant::now());
    }
}

pub enum Tab {
    Sheet(Box<Worksheet>),
    Object(Box<ObjectView>),
    Reports(Box<crate::reports::ReportsView>),
    Diagram(Box<crate::diagram::DiagramView>),
    Compare(Box<crate::diff::CompareView>),
    Notebook(Box<crate::notebook::Notebook>),
    Git(Box<crate::git::GitView>),
    Console(Box<crate::console::ConsoleView>),
    Debug(Box<crate::debugger::DebugView>),
    Pdf(Box<crate::pdf::PdfView>),
}

impl Tab {
    pub fn id(&self) -> u64 {
        match self {
            Tab::Sheet(w) => w.id,
            Tab::Object(o) => o.id,
            Tab::Reports(r) => r.id,
            Tab::Diagram(g) => g.id,
            Tab::Compare(c) => c.id,
            Tab::Notebook(n) => n.id,
            Tab::Git(g) => g.id,
            Tab::Console(c) => c.id,
            Tab::Debug(d) => d.id,
            Tab::Pdf(v) => v.id,
        }
    }

    fn conn(&self) -> Option<&str> {
        match self {
            Tab::Sheet(w) => w.conn.as_deref(),
            Tab::Object(o) => Some(&o.conn),
            Tab::Reports(r) => Some(&r.conn),
            Tab::Diagram(g) => Some(&g.conn),
            Tab::Compare(c) => Some(&c.src_conn),
            Tab::Notebook(n) => n.conn.as_deref(),
            Tab::Git(_) | Tab::Pdf(_) => None,
            Tab::Console(c) => Some(&c.conn),
            Tab::Debug(d) => Some(&d.conn),
        }
    }

    /// The connection on which the tab's own SQL is running.
    fn running_on(&self) -> Option<&str> {
        match self {
            Tab::Sheet(w) => w.running_on(),
            Tab::Notebook(n) => n.running_on(),
            _ => None,
        }
    }
}

impl State {
    fn tab_body(&mut self, ui: &mut egui::Ui, tab: &mut Tab) {
        match tab {
            Tab::Sheet(w) => w.ui(ui, self),
            Tab::Object(o) => o.ui(ui, self),
            Tab::Reports(r) => r.ui(ui, self),
            Tab::Diagram(g) => g.ui(ui, self),
            Tab::Compare(c) => c.ui(ui, self),
            Tab::Notebook(n) => n.ui(ui, self),
            Tab::Git(g) => g.ui(ui, self),
            Tab::Console(c) => c.ui(ui, self),
            Tab::Debug(d) => d.ui(ui, self),
            Tab::Pdf(v) => v.ui(ui, self),
        }
    }
}

impl TabViewer for State {
    type Tab = Tab;

    fn title(&mut self, tab: &mut Tab) -> egui::WidgetText {
        let (glyph, name, dirty, sub) = match tab {
            Tab::Sheet(w) => (
                icon::FILE_SQL,
                w.title.clone(),
                w.is_dirty(),
                w.conn.as_deref().map(|c| self.conn_name(c)).unwrap_or_else(|| "no connection".into()),
            ),
            Tab::Object(o) => (crate::tree::kind_icon(o.obj.kind), o.obj.name.clone(), false, self.conn_name(&o.conn)),
            Tab::Reports(r) => (icon::CHART_BAR, "Reports".to_string(), false, self.conn_name(&r.conn)),
            Tab::Diagram(g) => (icon::GRAPH, g.schema.clone(), false, self.conn_name(&g.conn)),
            Tab::Compare(c) => (icon::GIT_DIFF, "Compare".to_string(), false, format!("{} · {}", self.conn_name(&c.src_conn), c.src_schema)),
            Tab::Notebook(n) => (
                icon::NOTEBOOK,
                n.title(),
                n.is_dirty(),
                n.conn.as_deref().map(|c| self.conn_name(c)).unwrap_or_else(|| "no connection".into()),
            ),
            Tab::Git(g) => (icon::GIT_BRANCH, "Git".to_string(), false, g.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            Tab::Console(c) => (icon::TERMINAL_WINDOW, "SQLcl".to_string(), false, self.conn_name(&c.conn)),
            Tab::Debug(d) => (icon::BUG, format!("Debug {}", d.obj.name), false, self.conn_name(&d.conn)),
            Tab::Pdf(v) => (icon::FILE_PDF, v.name(), false, String::new()),
        };
        let style = self.ctx.global_style();
        let p = theme::pal(style.visuals.dark_mode);
        let size = egui::TextStyle::Body.resolve(&style).size;
        let fmt = |color, size: f32| egui::TextFormat { font_id: egui::FontId::proportional(size), color, ..Default::default() };
        let mut job = egui::text::LayoutJob::default();
        if theme::graphite() {
            // the connection by its colour; its name is in the tooltip and the top bar
            let color = tab.conn().and_then(|c| self.conn_color(c)).unwrap_or(p.muted);
            let lead = if matches!(tab, Tab::Sheet(_)) { "●" } else { glyph };
            job.append(lead, 0.0, fmt(color, size));
            job.append(&name, 8.0, fmt(egui::Color32::PLACEHOLDER, size));
            if dirty {
                job.append(" •", 0.0, fmt(p.muted, size));
            }
            return job.into();
        }
        // PLACEHOLDER takes the dock's active or inactive text colour
        job.append(&format!("{glyph}  {name}"), 0.0, fmt(egui::Color32::PLACEHOLDER, size));
        if dirty {
            job.append(" •", 0.0, fmt(p.accent, size));
        }
        job.append(&sub, 8.0, fmt(p.muted, size - 1.5));
        job.into()
    }

    fn id(&mut self, tab: &mut Tab) -> egui::Id {
        egui::Id::unique(("tab", tab.id()))
    }

    fn on_tab_button(&mut self, tab: &mut Tab, r: &egui::Response) {
        if self.active == Some(tab.id()) {
            // how far it sticks out of the tab bar, right or left
            let (all, seen) = (r.rect, r.interact_rect);
            let out = if all.right() > seen.right() + 0.5 { all.right() - seen.right() } else { (all.left() - seen.left()).min(0.0) };
            self.tab_out = Some((tab.id(), out));
        }
        if !theme::graphite() {
            return;
        }
        let Some(conn) = tab.conn() else { return };
        // the open tab wears its connection's colour along the top
        if self.shown.contains(&tab.id()) {
            let c = self.conn_color(conn).unwrap_or(theme::pal(self.ctx.global_style().visuals.dark_mode).muted);
            let top = egui::Rect::from_min_max(r.rect.left_top() + egui::vec2(8.0, 0.0), r.rect.right_top() + egui::vec2(-8.0, 2.0));
            r.ctx.layer_painter(r.layer_id).with_clip_rect(r.interact_rect).rect_filled(top, 1.0, c);
        }
        r.clone().on_hover_text(self.conn_name(conn));
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Tab) {
        self.showing.push(tab.id());
        if theme::graphite() && !matches!(tab, Tab::Sheet(_)) {
            // a worksheet draws its own two sheets
            let r = ui.available_rect_before_wrap();
            theme::sheet(ui, r);
            ui.scope_builder(egui::UiBuilder::new().max_rect(r.shrink2(egui::vec2(2.0, 4.0))), |ui| self.tab_body(ui, tab));
        } else {
            self.tab_body(ui, tab);
        }
    }

    fn on_close(&mut self, tab: &mut Tab) -> OnCloseResponse {
        let (title, name, unsaved) = match tab {
            Tab::Sheet(w) => ("Close worksheet?", w.title.clone(), w.is_dirty() || w.unsaved_rows()),
            Tab::Notebook(n) => ("Close notebook?", n.title(), n.is_dirty()),
            Tab::Object(o) => ("Close tab?", o.obj.name.clone(), o.unsaved()),
            _ => return OnCloseResponse::Close,
        };
        let own_tx = matches!(tab, Tab::Sheet(w) if w.conn.as_deref().is_some_and(|c| c.contains('#') && self.conns.get(c).is_some_and(|l| l.tx_pending)));
        let running = tab.running_on().is_some();
        let effects = [
            (running, "stops the statement that is still running"),
            (unsaved, "loses the changes that are not saved"),
            (own_tx, "rolls back the uncommitted changes in its own session"),
        ];
        let effects: Vec<&str> = effects.into_iter().filter(|(on, _)| *on).map(|(_, text)| text).collect();
        let button = match (unsaved, running) {
            _ if effects.is_empty() => return OnCloseResponse::Close,
            (true, _) => "Close without saving",
            (_, true) => "Stop and close",
            _ => "Roll back and close",
        };
        self.confirm = Some(Confirm {
            title: title.into(),
            text: format!("Closing \"{name}\" {}.", effects.join(", and ")),
            code: String::new(),
            buttons: vec![(button.into(), Action::CloseTab(tab.id()), true)],
        });
        OnCloseResponse::Ignore
    }

    fn scroll_bars(&self, _tab: &Tab) -> [bool; 2] {
        [false, false]
    }
}

fn only_pdfs(tabs: &[Tab]) -> bool {
    tabs.iter().all(|t| matches!(t, Tab::Pdf(_)))
}

fn sheet_of(dock: &mut DockState<Tab>, id: u64) -> Option<&mut Worksheet> {
    dock.iter_all_tabs_mut().find_map(|(_, t)| match t {
        Tab::Sheet(w) if w.id == id => Some(w.as_mut()),
        _ => None,
    })
}

/// The part of the window with the code: the focused one if it has any, else the first.
fn code_leaf(dock: &DockState<Tab>) -> Option<NodePath> {
    let has_code = |p: &NodePath| dock.leaf(*p).is_ok_and(|l| !only_pdfs(&l.tabs));
    dock.focused_leaf().filter(has_code).or_else(|| dock.iter_leaves().map(|(p, _)| p).find(has_code))
}

/// Beside the code the keyboard stays with the code; as a full page the PDF takes it.
fn place_pdf(dock: &mut DockState<Tab>, tab: Tab, beside: bool) {
    let id = tab.id();
    let code = code_leaf(dock);
    if beside && let Some(code) = code {
        let pdfs = dock.iter_leaves().find(|(_, l)| only_pdfs(&l.tabs)).map(|(p, _)| p);
        match pdfs {
            Some(p) => {
                dock.set_focused_node_and_surface(p);
                dock.push_to_focused_leaf(tab);
                dock.set_focused_node_and_surface(code);
            }
            None => {
                let [old, _] = dock.split(code, Split::Right, 0.5, Node::leaf(tab));
                dock.set_focused_node_and_surface(NodePath { surface: code.surface, node: old });
            }
        }
        return;
    }
    if let Some(code) = code {
        dock.set_focused_node_and_surface(code);
    }
    dock.push_to_focused_leaf(tab);
    if let Some(path) = dock.find_tab_from(|t| t.id() == id) {
        let _ = dock.set_active_tab(path);
        dock.set_focused_node_and_surface(path.node_path());
    }
}

type Relaunch = Box<dyn FnOnce()>;

pub struct App {
    dock: DockState<Tab>,
    s: State,
    last_save: Instant,
    /// Commits or rollbacks that must finish before the window closes.
    quitting: Option<Vec<TxEnd>>,
    allow_close: bool,
    /// Starts Hematite again: asked for with the close request on its way, and settled for this one.
    restart_asked: Option<Relaunch>,
    relaunch: Option<Relaunch>,
    /// Window buttons left and right of the title bar.
    win_buttons: (Vec<theme::WinButton>, Vec<theme::WinButton>),
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> App {
        let ctx = cc.egui_ctx.clone();
        let mut store = Store::load();
        store.clean_passwords();
        theme::install_fonts(&ctx, &store.settings);
        theme::apply(&ctx, &store.settings);
        let mut tabs: Vec<Tab> = store::load_sheets()
            .into_iter()
            .map(|s| {
                let mut w = Worksheet::new(s.conn.filter(|c| store.conn(c).is_some()), s.text, s.path);
                w.title = s.title;
                w.saved = s.saved;
                Tab::Sheet(Box::new(w))
            })
            .collect();
        crate::worksheet::reserve_titles(tabs.iter().filter_map(|t| match t {
            Tab::Sheet(w) => Some(w.title.as_str()),
            _ => None,
        }));
        if tabs.is_empty() {
            let first = store.conns.first().map(|c| c.id.clone());
            tabs.push(Tab::Sheet(Box::new(Worksheet::new(first, String::new(), None))));
        }
        let s = State {
            ctx,
            store,
            conns: HashMap::new(),
            actions: Vec::new(),
            toasts: Vec::new(),
            active: None,
            conn_dialog: None,
            password_prompt: None,
            confirm: None,
            history_open: false,
            history_filter: String::new(),
            settings_open: false,
            shortcuts_open: false,
            about_open: false,
            about_logo: None,
            about_crates: false,
            ic_setup: None,
            ghost_setup: None,
            ghost_error: String::new(),
            updater: crate::update::Updater::new(),
            ending: Vec::new(),
            file_task: None,
            import: None,
            ddl: None,
            copy: None,
            tests: None,
            git_pick: None,
            palette: None,
            logo: None,
            inspect: None,
            shown: Vec::new(),
            showing: Vec::new(),
            tab_out: None,
            tab_in_view: None,
            tree_filter: String::new(),
        };
        let win_buttons = theme::window_buttons();
        let first = tabs[0].id();
        let mut dock = DockState::new(tabs);
        // a file that is gone is left out
        for saved in store::load_pdfs().into_iter().filter(|p| p.path.is_file()) {
            let v = crate::pdf::PdfView::new(saved.path, saved.page, &s.ctx);
            place_pdf(&mut dock, Tab::Pdf(Box::new(v)), saved.beside);
        }
        if let Some(path) = dock.find_tab_from(|t| t.id() == first) {
            let _ = dock.set_active_tab(path);
            dock.set_focused_node_and_surface(path.node_path());
        }
        App { dock, s, last_save: Instant::now(), quitting: None, allow_close: false, restart_asked: None, relaunch: None, win_buttons }
    }

    fn save_sheets(&mut self) {
        let sheets: Vec<store::SavedSheet> = self
            .dock
            .iter_all_tabs()
            .filter_map(|(_, t)| match t {
                Tab::Sheet(w) => Some(store::SavedSheet {
                    conn: w.conn.clone(),
                    title: w.title.clone(),
                    path: w.path.clone(),
                    text: w.editor.text.clone(),
                    saved: w.saved.clone(),
                }),
                _ => None,
            })
            .collect();
        store::save_sheets(&sheets);
        let pdfs: Vec<store::SavedPdf> = self
            .dock
            .iter_all_tabs()
            .filter_map(|(_, t)| match t {
                Tab::Pdf(v) => Some(store::SavedPdf { path: v.path.clone(), page: v.page(), beside: v.beside }),
                _ => None,
            })
            .collect();
        store::save_pdfs(&pdfs);
    }

    fn focus_tab(&mut self, id: u64) {
        if let Some(path) = self.dock.find_tab_from(|t| t.id() == id) {
            let _ = self.dock.set_active_tab(path);
            self.dock.set_focused_node_and_surface(path.node_path());
        }
    }

    fn push_tab(&mut self, tab: Tab) {
        let id = tab.id();
        self.dock.push_to_focused_leaf(tab);
        self.focus_tab(id);
    }

    fn open_pdf(&mut self, path: PathBuf) {
        let open = self.dock.iter_all_tabs().find_map(|(_, t)| match t {
            Tab::Pdf(v) if v.path == path => Some(v.id),
            _ => None,
        });
        match open {
            Some(id) => self.focus_tab(id),
            None => {
                let v = crate::pdf::PdfView::new(path, 0, &self.s.ctx);
                place_pdf(&mut self.dock, Tab::Pdf(Box::new(v)), true);
            }
        }
    }

    fn move_pdf(&mut self, id: u64, beside: bool) {
        if beside && code_leaf(&self.dock).is_none() {
            self.s.toast("Open a worksheet first, then put the PDF beside it.", ToastKind::Info);
            return;
        }
        let Some(path) = self.dock.find_tab_from(|t| t.id() == id) else { return };
        let mut ids = vec![id];
        if !beside && let Ok(leaf) = self.dock.leaf(path.node_path()) {
            // one PDF left behind would keep the window split
            ids.splice(0..0, leaf.tabs.iter().map(Tab::id).filter(|i| *i != id));
        }
        for id in ids {
            if let Some(tab) = self.dock.find_tab_from(|t| t.id() == id).and_then(|p| self.dock.remove_tab(p)) {
                place_pdf(&mut self.dock, tab, beside);
            }
        }
    }

    fn active_sheet(&mut self) -> Option<&mut Worksheet> {
        sheet_of(&mut self.dock, self.s.active?)
    }

    /// Give the keyboard back to the editor after a dialog.
    fn focus_editor(&mut self) {
        if let Some(w) = self.active_sheet() {
            w.editor.focus();
        }
    }

    fn handle_actions(&mut self) {
        for a in std::mem::take(&mut self.s.actions) {
            match a {
                Action::NewSheet { conn, text, path } => {
                    let open = path.as_ref().and_then(|p| {
                        self.dock.iter_all_tabs().find_map(|(_, t)| match t {
                            Tab::Sheet(w) if w.path.as_ref() == Some(p) => Some(w.id),
                            _ => None,
                        })
                    });
                    if let Some(id) = open {
                        self.focus_tab(id);
                        continue;
                    }
                    // a worksheet's own session stays its own
                    let conn = conn.map(|c| store::base_id(&c).to_string());
                    let mut w = Worksheet::new(conn.clone(), text.clone(), path.clone());
                    w.editor.focus();
                    if path.is_some() {
                        w.saved = Some(text);
                    }
                    if let Some(c) = &conn {
                        self.s.connect(c);
                    }
                    self.push_tab(Tab::Sheet(Box::new(w)));
                }
                Action::Quit { commit } => {
                    // a session that is still busy is not waited for: it rolls back when it closes
                    let busy: Vec<&str> = self.dock.iter_all_tabs().filter_map(|(_, t)| t.running_on()).collect();
                    let ids: Vec<String> =
                        self.s.conns.iter().filter(|(id, l)| l.tx_pending && !busy.contains(&id.as_str())).map(|(id, _)| id.clone()).collect();
                    self.quitting = Some(ids.iter().filter_map(|id| self.s.end_tx(id, commit)).collect());
                }
                Action::EnsureSheet(conn) => {
                    let open = self.dock.iter_all_tabs().any(|(_, t)| matches!(t, Tab::Sheet(w) if w.conn.as_deref() == Some(conn.as_str())));
                    if !open {
                        self.s.actions.push(Action::NewSheet { conn: Some(conn), text: String::new(), path: None });
                    }
                }
                Action::OpenObject { conn, obj } => {
                    let existing = self.dock.iter_all_tabs().find_map(|(_, t)| match t {
                        Tab::Object(o) if o.conn == conn && o.obj == obj => Some(o.id),
                        _ => None,
                    });
                    match existing {
                        Some(id) => self.focus_tab(id),
                        None => {
                            let d = self.s.dialect(&conn);
                            self.push_tab(Tab::Object(Box::new(ObjectView::new(conn, obj, d))));
                        }
                    }
                }
                Action::OpenDdl { conn, obj } => {
                    let open = self.dock.iter_all_tabs_mut().find_map(|(_, t)| match t {
                        Tab::Object(o) if o.conn == conn && o.obj == obj => {
                            o.show_sql();
                            Some(o.id)
                        }
                        _ => None,
                    });
                    match open {
                        Some(id) => self.focus_tab(id),
                        None => {
                            let d = self.s.dialect(&conn);
                            let mut o = ObjectView::new(conn, obj, d);
                            o.show_sql();
                            self.push_tab(Tab::Object(Box::new(o)));
                        }
                    }
                }
                // one question at a time
                Action::Disconnect(id) if self.s.confirm.is_some() => self.s.actions.push(Action::Disconnect(id)),
                Action::Disconnect(id) => self.s.request_disconnect(&id),
                Action::EndTx { conn, commit, then_disconnect } => {
                    // the job runs before the session closes because jobs run in order
                    self.s.end_tx_now(&conn, commit);
                    if then_disconnect {
                        self.s.disconnect(&conn);
                    }
                }
                Action::DeleteConn(id) => {
                    self.s.disconnect(&id);
                    // with the worksheets' own sessions
                    self.s.conns.retain(|c, _| store::base_id(c) != id);
                    self.s.store.conns.retain(|c| c.id != id);
                    store::password_clear(&id);
                    if let Err(e) = self.s.store.save_conns() {
                        self.s.toast(e, ToastKind::Error);
                    }
                }
                Action::ClearHistory => self.s.store.clear_history(),
                Action::FocusTab(id) => self.focus_tab(id),
                Action::CloseTab(id) => {
                    if let Some(path) = self.dock.find_tab_from(|t| t.id() == id) {
                        match self.dock.remove_tab(path) {
                            Some(Tab::Sheet(mut w)) => w.stop(&mut self.s),
                            Some(Tab::Notebook(mut n)) => n.stop(&mut self.s),
                            _ => {}
                        }
                    }
                }
                Action::SetConn { sheet, conn } => {
                    if let Some(w) = sheet_of(&mut self.dock, sheet) {
                        w.set_conn(conn, &mut self.s);
                    }
                }
                Action::OverwriteFile(id) => {
                    if let Some(w) = sheet_of(&mut self.dock, id) {
                        w.overwrite(&mut self.s);
                    }
                }
                Action::InsertText(text) => match self.active_sheet() {
                    Some(w) => {
                        let t = if w.editor.text.is_empty() || w.editor.text.ends_with('\n') { text } else { format!("\n{text}") };
                        let end = w.editor.text.len();
                        w.editor.replace_bytes(end, end, &t, end, end + t.len());
                    }
                    None => self.s.actions.push(Action::NewSheet { conn: None, text, path: None }),
                },
                Action::RunSql { conn, sql, refresh } => {
                    let ctx = self.s.ctx.clone();
                    // not the worksheets' session: in Oracle and MySQL it would commit their open transaction,
                    // in PostgreSQL it would wait in it
                    let Some(sess) = self.s.meta(&conn) else {
                        if self.s.main(&conn).is_some() {
                            self.s.actions.push(Action::RunSql { conn, sql, refresh }); // once it is connected
                        }
                        continue;
                    };
                    let task = sess.run(&ctx, move |db| crate::db::exec_ddl(db, &sql).map(|_| ()));
                    self.s.live(&conn).tree.pending.push((task, refresh));
                }
                Action::NewObject { conn, schema, kind, table } => {
                    use crate::ddl::{ColDef, Form};
                    let d = self.s.dialect(&conn);
                    let form = match kind {
                        crate::db::ObjKind::View => Form::View { name: String::new(), query: String::new(), replace: false },
                        crate::db::ObjKind::Index => Form::Index { table: table.unwrap_or_default(), name: String::new(), cols: String::new(), unique: false },
                        crate::db::ObjKind::Sequence => Form::Sequence { name: String::new(), start: "1".into(), increment: "1".into() },
                        _ => {
                            let id_ty = match d {
                                Dialect::Oracle => "NUMBER",
                                Dialect::Postgres => "bigint",
                                Dialect::MySql => "BIGINT",
                            };
                            let id = ColDef { name: if d == Dialect::Oracle { "ID".into() } else { "id".into() }, ty: id_ty.into(), nullable: false, pk: true, ..Default::default() };
                            Form::Table { name: String::new(), cols: vec![id], comment: String::new() }
                        }
                    };
                    self.s.ddl = Some(crate::ddl::DdlDlg::new(conn, d, schema, form));
                }
                Action::Debug { conn, obj } => {
                    self.push_tab(Tab::Debug(Box::new(crate::debugger::DebugView::new(conn, obj))));
                }
                Action::OpenConsole(conn) => {
                    let c = crate::console::ConsoleView::new(conn, &self.s);
                    self.push_tab(Tab::Console(Box::new(c)));
                }
                Action::OpenGit => {
                    let dir = self.active_sheet().and_then(|w| w.path.as_ref().and_then(|p| p.parent()).map(|d| d.to_path_buf()));
                    match dir {
                        Some(d) => self.push_tab(Tab::Git(Box::new(crate::git::GitView::new(d)))),
                        None => self.s.git_pick = Some(Task::spawn(&self.s.ctx, || Ok(rfd::FileDialog::new().pick_folder()))),
                    }
                }
                Action::RunTests { conn, target } => {
                    self.s.tests = Some(crate::utplsql::TestDlg::new(conn, target, &mut self.s));
                }
                Action::NewNotebook => {
                    // the shared session: a worksheet's own session goes away with it
                    let conn = self.active_sheet().and_then(|w| w.conn.as_deref().map(|c| store::base_id(c).to_string()));
                    self.push_tab(Tab::Notebook(Box::new(crate::notebook::Notebook::new(conn))));
                }
                Action::CopyTable { conn, obj } => {
                    self.s.copy = Some(crate::copy::CopyDlg::new(conn, obj));
                }
                Action::OpenCompare { conn, schema } => {
                    self.push_tab(Tab::Compare(Box::new(crate::diff::CompareView::new(conn, schema))));
                }
                Action::OpenDiagram { conn, schema } => {
                    let existing = self.dock.iter_all_tabs().find_map(|(_, t)| match t {
                        Tab::Diagram(g) if g.conn == conn && g.schema == schema => Some(g.id),
                        _ => None,
                    });
                    match existing {
                        Some(id) => self.focus_tab(id),
                        None => self.push_tab(Tab::Diagram(Box::new(crate::diagram::DiagramView::new(conn, schema)))),
                    }
                }
                Action::OpenReports(conn) => {
                    let existing = self.dock.iter_all_tabs().find_map(|(_, t)| match t {
                        Tab::Reports(r) if r.conn == conn => Some(r.id),
                        _ => None,
                    });
                    match existing {
                        Some(id) => self.focus_tab(id),
                        None => self.push_tab(Tab::Reports(Box::new(crate::reports::ReportsView::new(conn)))),
                    }
                }
                Action::AlterTable { conn, schema, table } => {
                    let d = self.s.dialect(&conn);
                    self.s.ddl = Some(crate::ddl::DdlDlg::alter_table(conn, d, schema, table, &mut self.s));
                }
                Action::Import { conn, schema, table } => {
                    let d = self.s.store.conn(&conn).map(|c| c.dialect()).unwrap_or(Dialect::Oracle);
                    self.s.import = Some(crate::import::ImportDlg::new(conn, d, schema, table));
                }
                Action::PlacePdf { id, beside } => self.move_pdf(id, beside),
                Action::OpenFile => {
                    self.s.file_task = Some(Task::spawn(&self.s.ctx, || {
                        Ok(rfd::FileDialog::new().add_filter("SQL, notebooks and PDF", &["sql", "pks", "pkb", "pls", "txt", "sqlnb", "pdf"]).pick_file())
                    }));
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        // tabs do not open or close behind a dialog
        let modal = ctx.memory(|m| m.top_modal_layer().is_some());
        if !modal && pressed(Modifiers::COMMAND, Key::N) {
            self.new_worksheet();
        }
        if !modal && self.s.file_task.is_none() && pressed(Modifiers::COMMAND, Key::O) {
            self.s.actions.push(Action::OpenFile);
        }
        if pressed(Modifiers::NONE, Key::F8) {
            self.s.history_open = !self.s.history_open;
        }
        if pressed(Modifiers::COMMAND, Key::Q) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if pressed(Modifiers::COMMAND, Key::Comma) {
            self.s.settings_open = true;
        }
        if theme::graphite() && pressed(Modifiers::COMMAND, Key::K) {
            if self.s.palette.take().is_some() {
                self.focus_editor();
            } else if ctx.memory(|m| m.top_modal_layer().is_none()) {
                self.s.palette = Some(Default::default());
            }
        }
        if pressed(Modifiers::COMMAND, Key::B) {
            self.s.store.settings.sidebar = !self.s.store.settings.sidebar;
            self.s.store.save_settings();
        }
        if !modal
            && pressed(Modifiers::COMMAND, Key::W)
            && let Some(id) = self.s.active
            && let Some(path) = self.dock.find_tab_from(|t| t.id() == id)
        {
            let close = match self.dock.iter_all_tabs_mut().find(|(p, _)| *p == path) {
                Some((_, tab)) => matches!(self.s.on_close(tab), OnCloseResponse::Close),
                None => false,
            };
            if close {
                self.dock.remove_tab(path);
            }
        }
        if pressed(Modifiers::COMMAND, Key::Plus) || pressed(Modifiers::COMMAND, Key::Equals) {
            self.s.store.settings.editor_font = (self.s.store.settings.editor_font + 1.0).min(28.0);
            self.s.store.save_settings();
        }
        if pressed(Modifiers::COMMAND, Key::Minus) {
            self.s.store.settings.editor_font = (self.s.store.settings.editor_font - 1.0).max(9.0);
            self.s.store.save_settings();
        }
    }

    fn window_buttons(&self, ui: &mut egui::Ui, buttons: &[theme::WinButton]) {
        let ctx = ui.ctx().clone();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        for &b in buttons {
            if theme::window_button(ui, b, maximized).clicked() {
                ctx.send_viewport_cmd(match b {
                    theme::WinButton::Minimize => egui::ViewportCommand::Minimized(true),
                    theme::WinButton::Maximize => egui::ViewportCommand::Maximized(!maximized),
                    theme::WinButton::Close => egui::ViewportCommand::Close,
                });
            }
        }
    }

    /// Empty parts of the top bar move the window; widgets added later win the pointer.
    fn title_drag(&self, ui: &egui::Ui, bar: egui::Rect) {
        let ctx = ui.ctx().clone();
        let drag = ui.interact(bar, egui::Id::unique("titlebar"), egui::Sense::click_and_drag());
        if drag.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            // the window manager takes the pointer and egui never sees the release
            ctx.stop_dragging();
        }
        if drag.double_clicked() {
            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
    }

    fn app_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("About Hematite").clicked() {
            self.s.about_open = true;
        }
        if theme::menu_item(ui, "Settings…", "Ctrl+,").clicked() {
            self.s.settings_open = true;
        }
        ui.separator();
        if theme::menu_item(ui, "Quit", "Ctrl+Q").clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn file_menu(&mut self, ui: &mut egui::Ui) {
        if theme::menu_item(ui, "New worksheet", "Ctrl+N").clicked() {
            self.new_worksheet();
        }
        if ui.button("New notebook").clicked() {
            self.s.actions.push(Action::NewNotebook);
        }
        if theme::menu_item(ui, "Open file…", "Ctrl+O").clicked() {
            self.s.actions.push(Action::OpenFile);
        }
        ui.separator();
        if ui.button("Git…").clicked() {
            self.s.actions.push(Action::OpenGit);
        }
        ui.separator();
        if ui.button("New connection…").clicked() {
            self.open_conn_dialog(None);
        }
        if ui.button("Import from SQL Developer").clicked() {
            self.import_sqldeveloper();
        }
    }

    fn view_menu(&mut self, ui: &mut egui::Ui) {
        if theme::menu_toggle(ui, &mut self.s.store.settings.sidebar, "Connections sidebar", "Ctrl+B").changed() {
            self.s.store.save_settings();
        }
        if theme::menu_item(ui, "SQL history", "F8").clicked() {
            self.s.history_open = true;
        }
        ui.separator();
        let mut theme = self.s.store.settings.theme;
        for t in ThemePref::ALL {
            theme::radio(ui, &mut theme, t, t.label());
        }
        if theme != self.s.store.settings.theme {
            self.s.store.settings.theme = theme;
            theme::apply(ui.ctx(), &self.s.store.settings);
            self.s.store.save_settings();
        }
        ui.separator();
        if theme::menu_item(ui, "Larger editor text", "Ctrl++").clicked() {
            self.s.store.settings.editor_font = (self.s.store.settings.editor_font + 1.0).min(28.0);
            self.s.store.save_settings();
        }
        if theme::menu_item(ui, "Smaller editor text", "Ctrl+-").clicked() {
            self.s.store.settings.editor_font = (self.s.store.settings.editor_font - 1.0).max(9.0);
            self.s.store.save_settings();
        }
    }

    fn help_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("Keyboard shortcuts").clicked() {
            self.s.shortcuts_open = true;
        }
        if ui.button("Oracle Instant Client…").clicked() {
            self.s.ic_setup = Some(None);
        }
        if ui.button("Check for updates…").clicked() {
            self.s.settings_open = true;
            self.s.updater.check_now(ui.ctx());
        }
    }

    /// Shown while a newer version is available.
    fn update_button(&mut self, ui: &mut egui::Ui) {
        if let Some(v) = self.s.updater.available.as_ref().map(|r| r.version.clone()) {
            let p = theme::of(ui);
            let b = egui::Button::new(RichText::new(format!("{}  Update to {v}", icon::DOWNLOAD_SIMPLE)).color(p.on_accent)).fill(p.accent);
            if ui.add(b).on_hover_text("A new version is available: open Settings → Updates").clicked() {
                self.s.settings_open = true;
            }
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        self.title_drag(ui, ui.max_rect().expand2(egui::vec2(theme::CHROME_PAD as f32, 5.0)));
        let (left, right) = self.win_buttons.clone();
        egui::MenuBar::new().ui(ui, |ui| {
            // room for the macOS traffic lights, which sit over the top bar
            if cfg!(target_os = "macos") && !ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false)) {
                ui.add_space(64.0);
            }
            if !left.is_empty() {
                self.window_buttons(ui, &left);
                ui.add_space(8.0);
            }
            let p = theme::of(ui);
            ui.label(RichText::new(icon::DATABASE).color(p.accent).size(16.0));
            ui.menu_button(RichText::new("Hematite").font(crate::theme::semibold(13.0)).strong(), |ui| self.app_menu(ui));
            ui.menu_button("File", |ui| self.file_menu(ui));
            ui.menu_button("View", |ui| self.view_menu(ui));
            ui.menu_button("Help", |ui| self.help_menu(ui));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let right: Vec<_> = right.iter().rev().copied().collect();
                self.window_buttons(ui, &right);
                self.update_button(ui);
            });
        });
    }

    /// Edges and corners that resize the undecorated window, and its outline.
    fn window_frame(&self, ui: &mut egui::Ui) {
        use egui::viewport::ResizeDirection as D;
        let ctx = ui.ctx().clone();
        let r = ctx.content_rect();
        let line = theme::line(ui);
        let (maximized, fullscreen) = ctx.input(|i| (i.viewport().maximized.unwrap_or(false), i.viewport().fullscreen.unwrap_or(false)));
        // macOS windows keep their native frame and resize edges
        if maximized || fullscreen || cfg!(target_os = "macos") {
            return;
        }
        ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("window_outline")))
            .rect_stroke(r, 0.0, egui::Stroke::new(1.0, line), egui::StrokeKind::Inside);
        let (t, c) = (5.0, 14.0);
        let (l, rt, top, b) = (r.left(), r.right(), r.top(), r.bottom());
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1));
        let zones = [
            (rect(l, top, l + c, top + c), D::NorthWest, egui::CursorIcon::ResizeNorthWest),
            (rect(rt - c, top, rt, top + c), D::NorthEast, egui::CursorIcon::ResizeNorthEast),
            (rect(l, b - c, l + c, b), D::SouthWest, egui::CursorIcon::ResizeSouthWest),
            (rect(rt - c, b - c, rt, b), D::SouthEast, egui::CursorIcon::ResizeSouthEast),
            (rect(l + c, top, rt - c, top + t), D::North, egui::CursorIcon::ResizeNorth),
            (rect(l + c, b - t, rt - c, b), D::South, egui::CursorIcon::ResizeSouth),
            (rect(l, top + c, l + t, b - c), D::West, egui::CursorIcon::ResizeWest),
            (rect(rt - t, top + c, rt, b - c), D::East, egui::CursorIcon::ResizeEast),
        ];
        // one foreground area per zone, so the dock's own layers cannot cover the edges
        for (i, (zone, dir, cursor)) in zones.into_iter().enumerate() {
            egui::Area::new(egui::Id::unique(("resize", i)))
                .order(egui::Order::Foreground)
                .fixed_pos(zone.min)
                .constrain(false)
                .movable(false)
                .show(&ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(zone.size(), egui::Sense::click_and_drag());
                    if resp.hovered() || resp.dragged() {
                        ctx.set_cursor_icon(cursor);
                    }
                    // start on press: resizing outward leaves the window before a drag registers
                    if resp.hovered() && ctx.input(|i| i.pointer.primary_pressed()) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
                        ctx.stop_dragging();
                    }
                });
        }
    }

    fn import_sqldeveloper(&mut self) {
        let found = store::sqldeveloper_connections();
        let mut added = 0;
        for c in found {
            let exists = self.s.store.conns.iter().any(|e| e.name == c.name && e.params.user == c.params.user);
            if !exists {
                self.s.store.conns.push(c);
                added += 1;
            }
        }
        match self.s.store.save_conns() {
            Ok(()) if added > 0 => {
                self.s.toast(format!("Imported {}. Passwords are asked on first connect.", crate::sql::count(added, "connection")), ToastKind::Info)
            }
            Ok(()) => self.s.toast("No new SQL Developer connections found.", ToastKind::Info),
            Err(e) => self.s.toast(e, ToastKind::Error),
        }
    }

    pub fn open_conn_dialog(&mut self, id: Option<&str>) {
        let (cfg, is_new) = match id.and_then(|id| self.s.store.conn(id)) {
            Some(c) => (c.clone(), false),
            None => (ConnConfig::new(Dialect::Oracle), true),
        };
        let password = self.s.conns.get(&cfg.id).map(|l| l.password.clone()).unwrap_or_default();
        self.s.conn_dialog = Some(ConnDialog { cfg, password, is_new, test: None, result: None, wallet_pick: None, aliases: Default::default() });
    }

    /// The "more" button over the connections.
    fn conns_menu(&mut self, ui: &mut egui::Ui) {
        let more = ui.add(egui::Button::new(icon::DOTS_THREE).frame_when_inactive(false)).on_hover_text("More");
        egui::Popup::menu(&more).show(|ui| {
            if ui.button("Import from SQL Developer").clicked() {
                self.import_sqldeveloper();
            }
            if ui.button("Disconnect all").clicked() {
                let ids: Vec<String> = self.s.conns.keys().cloned().collect();
                self.s.actions.extend(ids.into_iter().map(Action::Disconnect));
            }
        });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let p = theme::of(ui);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(RichText::new("Connections").font(crate::theme::semibold(13.0)).strong().color(p.muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.conns_menu(ui);
                if ui.add(egui::Button::new(icon::PLUS).frame_when_inactive(false)).on_hover_text("New connection").clicked() {
                    self.open_conn_dialog(None);
                }
            });
        });
        ui.add_space(4.0);
        ui.add(
            crate::theme::line_edit(&mut self.s.tree_filter)
                .hint_text(format!("{}  Filter objects", icon::MAGNIFYING_GLASS))
                .margin(egui::Margin::symmetric(8, 5))
                .desired_width(f32::INFINITY),
        );
        ui.add_space(8.0);
        self.conn_tree(ui);
    }

    /// The tree of connections, or what to do while there are none.
    fn conn_tree(&mut self, ui: &mut egui::Ui) {
        let p = theme::of(ui);
        if self.s.store.conns.is_empty() {
            ui.add_space(12.0);
            ui.label(RichText::new("No connections yet.").color(p.muted));
            if theme::primary(ui, format!("{}  New connection", icon::PLUS)).clicked() {
                self.open_conn_dialog(None);
            }
            if !store::sqldeveloper_connections().is_empty() && ui.button("Import from SQL Developer").clicked() {
                self.import_sqldeveloper();
            }
            return;
        }
        let filter = self.s.tree_filter.clone();
        let mut edit = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            edit = crate::tree::show(ui, &mut self.s, &filter);
        });
        if let Some(e) = edit {
            self.open_conn_dialog(e.as_deref());
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::of(ui);
        let active = self.s.active;
        let Some((conn, line)) = self.dock.iter_all_tabs_mut().find(|(_, t)| Some(t.id()) == active).map(|(_, t)| match t {
            Tab::Sheet(w) => (w.conn.clone(), w.status_line()),
            Tab::Object(o) => (Some(o.conn.clone()), format!("{}.{}", o.obj.schema, o.obj.name)),
            Tab::Reports(r) => (Some(r.conn.clone()), "Reports".to_string()),
            Tab::Diagram(g) => (Some(g.conn.clone()), format!("ER diagram of {}", g.schema)),
            Tab::Compare(c) => (Some(c.src_conn.clone()), "Schema compare".to_string()),
            Tab::Notebook(n) => (n.conn.clone(), n.path.as_ref().map_or("Notebook (not saved)".into(), |p| p.display().to_string())),
            Tab::Git(g) => (None, g.dir.display().to_string()),
            Tab::Console(c) => (Some(c.conn.clone()), "SQLcl console".to_string()),
            Tab::Debug(d) => (Some(d.conn.clone()), format!("Debugging {}.{}", d.obj.schema, d.obj.name)),
            Tab::Pdf(v) => (None, v.path.display().to_string()),
        }) else {
            return;
        };
        egui::Sides::new().shrink_left().truncate().show(
            ui,
            |ui| {
                let Some(c) = conn else { return };
                let name = self.s.conn_name(&c);
                let live = self.s.conns.get(&c);
                let (glyph, state, color) = match live {
                    Some(l) if l.main.is_some() => (icon::PLUGS_CONNECTED, "connected", p.ok),
                    Some(l) if l.connecting.is_some() => (icon::PLUG, "connecting…", p.muted),
                    _ => (icon::PLUG, "not connected", p.muted),
                };
                ui.label(RichText::new(glyph).color(color));
                ui.label(format!("{name} · {state}"));
                if let Some(l) = live.filter(|l| l.main.is_some()) {
                    ui.separator();
                    ui.label(RichText::new(if l.autocommit { "Auto-commit" } else { "Manual commit" }).color(p.muted));
                    if l.tx_pending {
                        ui.separator();
                        ui.label(RichText::new(format!("{}  Uncommitted changes", icon::WARNING)).color(p.warn));
                    }
                    if let Some(s) = &l.main {
                        ui.separator();
                        let short = s.banner.split(" - ").next().and_then(|b| b.split(" on ").next()).unwrap_or(&s.banner);
                        ui.label(RichText::new(short).color(p.muted)).on_hover_text(&s.banner);
                    }
                }
            },
            |ui| {
                ui.label(RichText::new(line).color(p.muted));
            },
        );
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        self.conn_dialog_ui(ctx);
        self.palette_ui(ctx);
        if let Some(mut dlg) = self.s.import.take()
            && dlg.ui(ctx, &mut self.s)
        {
            self.s.import = Some(dlg);
        }
        if let Some(mut dlg) = self.s.ddl.take()
            && dlg.ui(ctx, &mut self.s)
        {
            self.s.ddl = Some(dlg);
        }
        if let Some(mut dlg) = self.s.copy.take()
            && dlg.ui(ctx, &mut self.s)
        {
            self.s.copy = Some(dlg);
        }
        if let Some(mut dlg) = self.s.tests.take()
            && dlg.ui(ctx, &mut self.s)
        {
            self.s.tests = Some(dlg);
        }
        self.password_ui(ctx);
        self.confirm_ui(ctx);
        // Escape closes the topmost utility window, one per press, and none behind a dialog
        if ctx.memory(|m| m.top_modal_layer().is_none()) && ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ctx) {
            for open in [&mut self.s.about_open, &mut self.s.shortcuts_open, &mut self.s.history_open, &mut self.s.settings_open] {
                if *open {
                    *open = false;
                    break;
                }
            }
        }
        self.history_ui(ctx);
        self.settings_ui(ctx);
        self.shortcuts_ui(ctx);
        self.about_ui(ctx);
        self.ic_ui(ctx);
        if let Some(r) = self.s.git_pick.as_mut().and_then(|t| t.poll()) {
            self.s.git_pick = None;
            if let Ok(Some(d)) = r {
                self.push_tab(Tab::Git(Box::new(crate::git::GitView::new(d))));
            }
        }
        if let Some(r) = self.s.file_task.as_mut().and_then(|t| t.poll()) {
            self.s.file_task = None;
            if let Ok(Some(path)) = r {
                if path.extension().is_some_and(|e| e == "sqlnb") {
                    match crate::notebook::Notebook::open(path, &self.s) {
                        Ok(nb) => self.push_tab(Tab::Notebook(Box::new(nb))),
                        Err(e) => self.s.toast(e, ToastKind::Error),
                    }
                    return;
                }
                if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
                    self.open_pdf(path);
                    return;
                }
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        // the mark some Windows editors put first is no SQL
                        let text = text.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(text);
                        let conn = self.active_sheet().and_then(|w| w.conn.clone());
                        self.s.actions.push(Action::NewSheet { conn, text, path: Some(path) });
                    }
                    Err(e) => self.s.toast(format!("{}: {e}", path.display()), ToastKind::Error),
                }
            }
        }
    }

    fn conn_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = self.s.conn_dialog.as_mut() else { return };
        if let Some(r) = d.test.as_mut().and_then(|t| t.poll()) {
            d.test = None;
            d.result = Some(r.map(|s| s.banner.clone()).map_err(|e| e.msg));
        }
        if let Some(r) = d.wallet_pick.as_mut().and_then(|t| t.poll()) {
            d.wallet_pick = None;
            match r {
                Ok(Some(path)) => d.cfg.params.wallet = path.display().to_string(),
                Ok(None) => {}
                Err(e) => d.result = Some(Err(e.msg)),
            }
        }
        if d.aliases.0 != d.cfg.params.wallet {
            let w = std::path::Path::new(d.cfg.params.wallet.trim());
            let dir = if w.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
                crate::store::unpack_wallet(w).unwrap_or_default()
            } else {
                w.to_path_buf()
            };
            d.aliases = (d.cfg.params.wallet.clone(), crate::db::oracle::wallet_aliases(&dir));
        }
        let mut close = false;
        let mut save = false;
        let mut connect = false;
        let mut test = false;
        let title = if d.is_new { "New connection" } else { "Edit connection" };
        theme::modal("conn_dialog", ctx).show(ctx, |ui| {
            ui.set_width(460.0);
            if theme::title_bar(ui, title, true) {
                close = true;
            }
            ui.add_space(8.0);
            let p = theme::of(ui);
            let mut dialect = d.cfg.dialect();
            // scrolls when the window is small; the buttons stay in view
            let room = (theme::dialog_room(ctx) - 60.0).max(160.0);
            egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                egui::Grid::new("conn_form").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Name");
                    ui.add(crate::theme::line_edit(&mut d.cfg.name).hint_text("e.g. Sales reporting").desired_width(f32::INFINITY));
                    ui.end_row();
                    ui.label("Database");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut dialect, Dialect::Oracle, "Oracle");
                        ui.selectable_value(&mut dialect, Dialect::Postgres, "PostgreSQL");
                        ui.selectable_value(&mut dialect, Dialect::MySql, "MySQL");
                    });
                    ui.end_row();
                    ui.label("User");
                    ui.add(crate::theme::line_edit(&mut d.cfg.params.user).desired_width(f32::INFINITY));
                    ui.end_row();
                    let external = dialect == Dialect::Oracle && d.cfg.params.external_auth;
                    ui.label("Password");
                    ui.add_enabled(!external, crate::theme::line_edit(&mut d.password).password(true).desired_width(f32::INFINITY));
                    ui.end_row();
                    ui.label("");
                    theme::check(ui, &mut d.cfg.save_password, "Save password in the keyring");
                    ui.end_row();
                    let custom = !d.cfg.params.connect_string.trim().is_empty();
                    ui.label("Host");
                    ui.add_enabled(!custom, crate::theme::line_edit(&mut d.cfg.params.host).desired_width(f32::INFINITY));
                    ui.end_row();
                    ui.label("Port");
                    let mut port = d.cfg.params.port.to_string();
                    if ui.add_enabled(!custom, crate::theme::line_edit(&mut port).desired_width(80.0)).changed() {
                        d.cfg.params.port = port.trim().parse().unwrap_or(d.cfg.params.port);
                    }
                    ui.end_row();
                    if dialect == Dialect::Oracle {
                        ui.label(if d.cfg.params.use_sid { "SID" } else { "Service name" });
                        // right to left: the field takes what the checkbox leaves, so it ends with the others
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!custom, |ui| theme::check(ui, &mut d.cfg.params.use_sid, "SID"));
                            ui.add_enabled(!custom, crate::theme::line_edit(&mut d.cfg.params.service).desired_width(ui.available_width()));
                        });
                        ui.end_row();
                        ui.label("Role");
                        egui::ComboBox::from_id_salt("role")
                            .selected_text(if d.cfg.params.role.is_empty() { "Default" } else { d.cfg.params.role.as_str() })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut d.cfg.params.role, String::new(), "Default");
                                ui.selectable_value(&mut d.cfg.params.role, "SYSDBA".into(), "SYSDBA");
                                ui.selectable_value(&mut d.cfg.params.role, "SYSOPER".into(), "SYSOPER");
                            });
                        ui.end_row();
                        ui.label("Login");
                        theme::check(ui, &mut d.cfg.params.external_auth, "OS or Kerberos user (sqlnet.ora), no password");
                        ui.end_row();
                        ui.label("Licensed");
                        ui.horizontal(|ui| {
                            theme::check(ui, &mut d.cfg.diagnostics_pack, "Diagnostics Pack");
                            theme::check(ui, &mut d.cfg.tuning_pack, "Tuning Pack");
                        })
                        .response
                        .on_hover_text("Turns on AWR, ASH and SQL Monitor reports. Only tick what your site has licensed.");
                        ui.end_row();
                        ui.label("Wallet");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add_enabled(d.wallet_pick.is_none(), egui::Button::new("Browse…")).clicked() {
                                d.wallet_pick = Some(Task::spawn(ctx, || Ok(rfd::FileDialog::new().add_filter("Wallet", &["zip"]).pick_file())));
                            }
                            ui.add(
                                crate::theme::line_edit(&mut d.cfg.params.wallet)
                                    .hint_text("optional: cloud wallet .zip or folder")
                                    .desired_width(ui.available_width()),
                            );
                        });
                        ui.end_row();
                        if !d.aliases.1.is_empty() {
                            ui.label("Service");
                            let current = d.cfg.params.connect_string.trim().to_lowercase();
                            egui::ComboBox::from_id_salt("alias")
                                .selected_text(if d.aliases.1.contains(&current) { current.as_str() } else { "Choose…" })
                                .show_ui(ui, |ui| {
                                    for a in &d.aliases.1 {
                                        if ui.selectable_label(*a == current, a).clicked() {
                                            d.cfg.params.connect_string = a.clone();
                                        }
                                    }
                                });
                            ui.end_row();
                        }
                    } else {
                        ui.label("Database");
                        ui.add_enabled(!custom, crate::theme::line_edit(&mut d.cfg.params.service).desired_width(f32::INFINITY));
                        ui.end_row();
                        ui.label("Encryption");
                        let tls_label = |t: Tls| match t {
                            Tls::Off => "Off",
                            Tls::Require => "Required (any certificate)",
                            Tls::Verify => "Required, verify certificate",
                        };
                        egui::ComboBox::from_id_salt("tls").selected_text(tls_label(d.cfg.params.tls)).width(220.0).show_ui(ui, |ui| {
                            for t in [Tls::Off, Tls::Require, Tls::Verify] {
                                ui.selectable_value(&mut d.cfg.params.tls, t, tls_label(t));
                            }
                        });
                        ui.end_row();
                    }
                    ui.label("Connect string");
                    ui.add(
                        crate::theme::line_edit(&mut d.cfg.params.connect_string)
                            .hint_text(match dialect {
                                Dialect::Oracle => "optional: TNS alias, EZConnect or descriptor",
                                Dialect::Postgres => "optional: postgresql:// URI",
                                Dialect::MySql => "optional: mysql:// URL",
                            })
                            .desired_width(f32::INFINITY),
                    );
                    ui.end_row();
                    ui.label("Transactions");
                    theme::check(ui, &mut d.cfg.autocommit, "Auto-commit every statement");
                    ui.end_row();
                    ui.label("Colour");
                    ui.horizontal(|ui| {
                        let colors: [Option<[u8; 3]>; 6] = [
                            None,
                            Some([0x2F, 0x85, 0x4A]),
                            Some([0x25, 0x63, 0xEB]),
                            Some([0xD9, 0x7A, 0x06]),
                            Some([0xDC, 0x26, 0x26]),
                            Some([0x6B, 0x72, 0x80]),
                        ];
                        for c in colors {
                            let (rect, r) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
                            let fill = c.map_or(ui.visuals().faint_bg_color, |c| egui::Color32::from_rgb(c[0], c[1], c[2]));
                            ui.painter().circle_filled(rect.center(), 8.0, fill);
                            if d.cfg.color == c {
                                ui.painter().circle_stroke(rect.center(), 10.0, egui::Stroke::new(2.0, p.accent));
                            }
                            if c.is_none() {
                                ui.painter().line_segment([rect.left_bottom() + egui::vec2(5.0, -5.0), rect.right_top() + egui::vec2(-5.0, 5.0)], egui::Stroke::new(1.0, p.muted));
                            }
                            let r = r.on_hover_text(if c.is_none() { "No colour" } else { "Mark tabs of this connection with this colour" });
                            if r.clicked() {
                                d.cfg.color = c;
                            }
                        }
                    });
                    ui.end_row();
                    if theme::graphite() {
                        ui.label("Environment");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut d.cfg.env, None, "None");
                            for e in Env::ALL {
                                ui.selectable_value(&mut d.cfg.env, Some(e), e.label());
                            }
                        });
                        ui.end_row();
                    }
                });
            });
            if dialect != d.cfg.dialect() {
                let defaults = ConnConfig::new(dialect);
                d.cfg.params.dialect = Some(dialect);
                d.cfg.params.port = defaults.params.port;
                d.cfg.params.service = defaults.params.service;
                d.cfg.autocommit = defaults.autocommit;
            }
            ui.add_space(6.0);
            match &d.result {
                Some(Ok(banner)) => {
                    ui.label(RichText::new(format!("{}  Connection works: {banner}", icon::CHECK_CIRCLE)).color(p.ok));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(format!("{}  {e}", icon::WARNING_CIRCLE)).color(p.err));
                }
                None if d.test.is_some() => {
                    ui.horizontal(|ui| {
                        theme::spinner(ui);
                        ui.label("Testing…");
                    });
                }
                None => {}
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Test").clicked() {
                    test = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::primary(ui, "Save and connect").clicked() {
                        save = true;
                        connect = true;
                    }
                    if ui.button("Save").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        });
        if test {
            let mut p = d.cfg.params.clone();
            p.dialect = Some(d.cfg.dialect());
            p.password = d.password.clone();
            if p.password.is_empty() && !p.external_auth {
                // blank keeps the known password
                p.password = self.s.conns.get(&d.cfg.id).map(|l| l.password.clone()).unwrap_or_default();
                if p.password.is_empty() && d.cfg.save_password {
                    p.password = store::password_get(&d.cfg.id).unwrap_or_default();
                }
            }
            d.result = None;
            d.test = Some(Session::connect(p, ctx.clone()));
        }
        if save {
            if let Some((url, password)) = store::split_password(&d.cfg.params.connect_string) {
                d.cfg.params.connect_string = url;
                if d.password.is_empty() {
                    d.password = password;
                }
            }
            if d.cfg.name.trim().is_empty() {
                d.cfg.name = d.cfg.summary();
            }
            let cfg = d.cfg.clone();
            let password = d.password.clone();
            let mut autocommit = false;
            match self.s.store.conns.iter_mut().find(|c| c.id == cfg.id) {
                Some(c) => {
                    autocommit = c.autocommit != cfg.autocommit;
                    *c = cfg.clone();
                }
                None => self.s.store.conns.push(cfg.clone()),
            }
            if let Err(e) = self.s.store.save_conns() {
                self.s.toast(e, ToastKind::Error);
            }
            if cfg.save_password && !password.is_empty() {
                if let Err(e) = store::password_set(&cfg.id, &cfg.name, &password) {
                    self.s.toast(e, ToastKind::Error);
                }
            } else if !cfg.save_password {
                store::password_clear(&cfg.id);
            }
            if !password.is_empty() {
                let live = self.s.live(&cfg.id);
                live.password = password;
                live.password_rejected = false;
            }
            // an open session keeps what the worksheet's toolbar set, unless it was changed here
            if autocommit {
                self.s.set_autocommit(&cfg.id, cfg.autocommit);
            }
            if connect {
                self.s.connect(&cfg.id);
            }
            close = true;
        }
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.s.conn_dialog = None;
        }
    }

    fn password_ui(&mut self, ctx: &egui::Context) {
        let Some(pp) = self.s.password_prompt.as_mut() else { return };
        let name = self.s.store.conn(&pp.id).map(|c| format!("{} ({})", c.name, c.summary())).unwrap_or_default();
        let (mut ok, mut cancel) = (false, false);
        theme::modal("password", ctx).show(ctx, |ui| {
            ui.set_width(360.0);
            if theme::title_bar(ui, "Password", true) {
                cancel = true;
            }
            ui.label(RichText::new(name).weak());
            ui.add_space(8.0);
            let r = ui.add(crate::theme::line_edit(&mut pp.password).password(true).desired_width(f32::INFINITY));
            theme::autofocus(ui, &r);
            if theme::submitted(ui, &r) {
                ok = true;
            }
            theme::check(ui, &mut pp.save, "Save password in the keyring");
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::primary(ui, "Connect").clicked() {
                        ok = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        });
        if ok {
            let pp = self.s.password_prompt.take().unwrap();
            if pp.save {
                let label = self.s.conn_name(&pp.id);
                if let Err(e) = store::password_set(store::base_id(&pp.id), &label, &pp.password) {
                    self.s.toast(e, ToastKind::Error);
                }
            }
            let live = self.s.live(&pp.id);
            live.password = pp.password;
            live.password_asked = true;
            live.password_rejected = false;
            self.s.connect(&pp.id);
            self.focus_editor();
        } else if cancel || ctx.input(|i| i.key_pressed(Key::Escape)) {
            if let Some(pp) = self.s.password_prompt.take() {
                self.s.live(&pp.id).then.clear();
            }
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(c) = self.s.confirm.as_mut() else { return };
        let mut picked = None;
        let mut cancel = false;
        theme::modal("confirm", ctx).show(ctx, |ui| {
            // room for "Roll back and disconnect" beside two more buttons
            ui.set_width(440.0);
            if theme::title_bar(ui, &c.title, true) {
                cancel = true;
            }
            ui.add_space(4.0);
            ui.label(&c.text);
            if !c.code.is_empty() {
                ui.add_space(6.0);
                // white on white in the light theme otherwise
                let fill = if ui.visuals().dark_mode { ui.visuals().extreme_bg_color } else { ui.visuals().faint_bg_color };
                egui::Frame::new()
                    .fill(fill)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&c.code).monospace());
                    });
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for (i, (label, _, destructive)) in c.buttons.iter().enumerate().rev() {
                        let b = if *destructive {
                            // one deep red in both themes keeps white text at 6.5:1
                            ui.add(egui::Button::new(RichText::new(label).color(egui::Color32::WHITE)).fill(egui::Color32::from_rgb(0xB4, 0x23, 0x18)))
                        } else {
                            theme::primary(ui, label)
                        };
                        if b.clicked() {
                            picked = Some(i);
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        });
        if let Some(i) = picked {
            let c = self.s.confirm.take().unwrap();
            if let Some((_, a, _)) = c.buttons.into_iter().nth(i) {
                self.s.actions.push(a);
            }
        } else if cancel || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.s.confirm = None;
        }
    }

    fn history_ui(&mut self, ctx: &egui::Context) {
        if !self.s.history_open {
            return;
        }
        let mut open = true;
        let mut insert = None;
        let mut clear = false;
        egui::Window::new("SQL history").collapsible(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).title_bar(false).frame(theme::dialog_frame(ctx)).default_size([720.0, 460.0]).show(ctx, |ui| {
            if theme::title_bar(ui, "SQL history", true) {
                open = false;
            }
            ui.add_space(6.0);
            let p = theme::of(ui);
            ui.horizontal(|ui| {
                ui.add(crate::theme::line_edit(&mut self.s.history_filter).hint_text("Search").desired_width(280.0));
                ui.label(RichText::new(crate::sql::count(self.s.store.history.len(), "statement")).color(p.muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!self.s.store.history.is_empty(), egui::Button::new("Clear history")).clicked() {
                        clear = true;
                    }
                });
            });
            ui.label(RichText::new("Double-click a statement to add it to the current worksheet.").color(p.muted));
            let needle = self.s.history_filter.to_lowercase();
            let items: Vec<&store::HistoryItem> = self
                .s
                .store
                .history
                .iter()
                .rev()
                .filter(|h| needle.is_empty() || h.sql.to_lowercase().contains(&needle) || h.conn.to_lowercase().contains(&needle))
                .take(1000)
                .collect();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for h in items {
                    let first = h.sql.lines().next().unwrap_or("").chars().take(140).collect::<String>();
                    let r = ui
                        .horizontal(|ui| {
                            let (g, c) = if h.ok { (icon::CHECK, p.ok) } else { (icon::X, p.err) };
                            ui.label(RichText::new(g).color(c)).on_hover_text(if h.ok { "Succeeded" } else { "Failed" });
                            ui.label(RichText::new(&h.at).color(p.muted).monospace());
                            ui.label(RichText::new(&h.conn).color(p.muted));
                            ui.add(egui::Label::new(RichText::new(first).monospace()).truncate().sense(egui::Sense::click()))
                        })
                        .inner
                        .on_hover_text(&h.sql);
                    if r.double_clicked() {
                        insert = Some(h.sql.clone());
                    }
                }
            });
        });
        if let Some(sql) = insert {
            self.s.actions.push(Action::InsertText(crate::sql::terminated(&sql)));
        }
        if clear {
            self.s.confirm = Some(Confirm {
                title: "Clear the SQL history?".into(),
                text: format!("Removes {} for good.", crate::sql::count(self.s.store.history.len(), "statement")),
                code: String::new(),
                buttons: vec![("Clear history".into(), Action::ClearHistory, true)],
            });
        }
        self.s.history_open = open;
    }

    fn settings_ui(&mut self, ctx: &egui::Context) {
        if !self.s.settings_open {
            return;
        }
        let mut open = true;
        let before = self.s.store.settings.clone();
        if let Some(r) = self.s.ghost_setup.as_mut().and_then(|t| t.poll()) {
            self.s.ghost_setup = None;
            if let Err(e) = r {
                self.s.ghost_error = e.msg;
            }
        }
        egui::Window::new("Settings").collapsible(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).title_bar(false).frame(theme::dialog_frame(ctx)).resizable(false).show(ctx, |ui| {
            if theme::title_bar(ui, "Settings", true) {
                open = false;
            }
            ui.add_space(6.0);
            // scrolls when the window is small (720 × 480 at least)
            egui::ScrollArea::vertical().max_height(theme::dialog_room(ctx)).show(ui, |ui| {
                let st = &mut self.s.store.settings;
                egui::Grid::new("settings").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    ui.label("Design");
                    let name = if st.design == Design::Graphite { "Graphite" } else { "Original" };
                    egui::ComboBox::from_id_salt("design").selected_text(name).width(220.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut st.design, Design::Original, "Original");
                        ui.selectable_value(&mut st.design, Design::Graphite, "Graphite");
                        ui.add_enabled(false, egui::Button::selectable(false, "New design (coming in 0.4.0)"));
                    });
                    ui.end_row();
                    ui.label("Theme");
                    egui::ComboBox::from_id_salt("theme").selected_text(st.theme.label()).width(220.0).show_ui(ui, |ui| {
                        for t in ThemePref::ALL {
                            ui.selectable_value(&mut st.theme, t, t.label());
                        }
                    });
                    ui.end_row();
                    ui.label("Rows per fetch");
                    ui.add(egui::DragValue::new(&mut st.fetch_size).range(10..=10_000));
                    ui.end_row();
                    ui.label("Rows in script output");
                    ui.add(egui::DragValue::new(&mut st.script_rows).range(10..=100_000));
                    ui.end_row();
                    ui.label("Editor text size");
                    ui.add(egui::DragValue::new(&mut st.editor_font).range(9.0..=28.0).speed(0.25));
                    ui.end_row();
                    ui.label("Interface font");
                    theme::font_picker(ui, "ui_font", &mut st.ui_font, "Inter (built in)", false);
                    ui.end_row();
                    ui.label("Editor font");
                    theme::font_picker(ui, "mono_font", &mut st.mono_font, "JetBrains Mono (built in)", true);
                    ui.end_row();
                    ui.label("Show NULL as");
                    ui.add(crate::theme::line_edit(&mut st.null_text).desired_width(120.0));
                    ui.end_row();
                    ui.label("DBMS_OUTPUT");
                    theme::check(ui, &mut st.capture_output, "Capture for new connections");
                    ui.end_row();
                    ui.label("SQLcl");
                    ui.add(crate::theme::line_edit(&mut st.sqlcl).hint_text("empty: use the PATH").desired_width(220.0));
                    ui.end_row();
                    ui.label("TNS_ADMIN folder");
                    ui.add(crate::theme::line_edit(&mut st.tns_admin).hint_text("tnsnames.ora, sqlnet.ora").desired_width(220.0))
                        .on_hover_text("Used when the Oracle client starts; restart Hematite after changing it.");
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.separator();
                let p = theme::of(ui);
                ui.label(RichText::new("AI").font(crate::theme::semibold(13.0)).strong());
                theme::check(ui, &mut st.ai, "Allow AI features");
                ui.label(RichText::new("When off, the MCP server (hematite mcp) does not start, so AI tools such as Claude Code cannot see your connections.").color(p.muted));
                ui.add_enabled_ui(st.ai, |ui| theme::check(ui, &mut st.ai_complete, "Suggest the rest of the line as you type (Tab accepts)"));
                if st.ai && st.ai_complete && !crate::ghost::installed() {
                    if !crate::ghost::supported() {
                        ui.label(RichText::new("Not available for this platform yet.").color(p.muted));
                    } else if self.s.ghost_setup.is_some() {
                        let (done, total) = crate::ghost::progress();
                        ui.horizontal(|ui| {
                            theme::spinner(ui);
                            ui.label(format!("Downloading… {} of {} MB", done >> 20, total >> 20));
                        });
                        ui.ctx().request_repaint_after(Duration::from_millis(250));
                    } else {
                        ui.label(
                            RichText::new("Runs Qwen2.5-Coder 1.5B (Apache 2.0) with llama.cpp (MIT) on this computer; nothing is sent anywhere. Needs a one-time download of about 1.7 GB and about 2 GB of memory while it runs.")
                                .color(p.muted),
                        );
                        if !self.s.ghost_error.is_empty() {
                            ui.colored_label(p.err, &self.s.ghost_error);
                        }
                        if ui.button("Download").clicked() {
                            self.s.ghost_error.clear();
                            self.s.ghost_setup = Some(Task::spawn(ui.ctx(), || crate::ghost::install().map_err(crate::db::DbError::new)));
                        }
                    }
                }
                ui.add_space(6.0);
                ui.separator();
                let up = &mut self.s.updater;
                ui.label(RichText::new("Updates").font(crate::theme::semibold(13.0)).strong());
                theme::check(ui, &mut st.update_check, "Check for a new version every 12 hours");
                ui.horizontal(|ui| {
                    ui.label(format!("This is Hematite {}.", crate::update::CURRENT));
                    if ui.add_enabled(!up.busy(), egui::Button::new("Check now")).clicked() {
                        up.check_now(ui.ctx());
                    }
                    if up.busy() {
                        theme::spinner(ui);
                    }
                });
                if !up.status.is_empty() {
                    ui.label(RichText::new(&up.status).color(p.muted));
                }
                if let Some(rel) = up.available.clone() {
                    ui.horizontal(|ui| {
                        let can = up.kind != crate::update::Kind::Source && !up.busy();
                        let b = egui::Button::new(RichText::new(format!("{}  Update now", icon::DOWNLOAD_SIMPLE)).color(p.on_accent)).fill(p.accent);
                        if ui.add_enabled(can, b).clicked() {
                            up.install_now(ui.ctx());
                        }
                        if ui.button("What's new").clicked() {
                            store::open(&rel.page);
                        }
                    });
                    ui.label(RichText::new(up.kind.how()).color(p.muted));
                }
            });
        });
        self.settings_changed(ctx, &before);
        self.s.settings_open = open;
    }

    /// Put changed settings into effect and save them.
    fn settings_changed(&mut self, ctx: &egui::Context, before: &store::Settings) {
        let s = &self.s.store.settings;
        if s == before {
            return;
        }
        if (s.design, s.theme) != (before.design, before.theme) {
            theme::apply(ctx, s);
        }
        if s.design != before.design {
            self.s.palette = None;
        }
        // each design has its own weight of the icon font
        if (&s.ui_font, &s.mono_font, s.design) != (&before.ui_font, &before.mono_font, before.design) {
            theme::install_fonts(ctx, s);
        }
        // the model holds about 2 GB while it runs
        if !(s.ai && s.ai_complete) {
            crate::ghost::stop();
        }
        self.s.store.save_settings();
    }

    fn shortcuts_ui(&mut self, ctx: &egui::Context) {
        if !self.s.shortcuts_open {
            return;
        }
        let mut open = true;
        egui::Window::new("Keyboard shortcuts").collapsible(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).title_bar(false).frame(theme::dialog_frame(ctx)).resizable(false).show(ctx, |ui| {
            if theme::title_bar(ui, "Keyboard shortcuts", true) {
                open = false;
            }
            // one action per row; "A / B" means either key does it
            let groups: [(&str, &[(&str, &str)]); 6] = [
                (
                    "Run",
                    &[
                        ("Ctrl+Enter", "Run statement at cursor or selection"),
                        ("F5 / Ctrl+Shift+Enter", "Run as script"),
                        ("F10 / Ctrl+E", "Explain plan"),
                        ("F6", "Autotrace (runs the statement)"),
                        ("F11", "Commit"),
                        ("F12", "Roll back"),
                        ("F8", "SQL history"),
                    ],
                ),
                (
                    "Editor",
                    &[
                        ("Ctrl+Space", "Complete names and keywords"),
                        ("Ctrl+Shift+F", "Format statement or selection"),
                        ("Ctrl+/", "Comment or uncomment lines"),
                        ("Ctrl+'", "Cycle case of the selection"),
                        ("Tab", "Indent lines"),
                        ("Shift+Tab", "Unindent lines"),
                        ("Ctrl+F", "Find"),
                        ("Ctrl+H", "Replace"),
                        ("F3", "Find next"),
                        ("Shift+F3", "Find previous"),
                        ("Ctrl+Z", "Undo"),
                        ("Ctrl+Shift+Z", "Redo"),
                    ],
                ),
                (
                    "Files and window",
                    &[
                        ("Ctrl+N", "New worksheet"),
                        ("Ctrl+O", "Open file"),
                        ("Ctrl+S", "Save"),
                        ("Ctrl+Shift+S", "Save as"),
                        ("Ctrl+W", "Close tab"),
                        ("Ctrl+B", "Show or hide the sidebar"),
                        ("Ctrl+Plus", "Larger editor text"),
                        ("Ctrl+Minus", "Smaller editor text"),
                        ("Ctrl+K", "Find anything (Graphite design)"),
                        ("Ctrl+,", "Settings"),
                        ("Ctrl+Q", "Quit"),
                    ],
                ),
                ("Result grid", &[("Ctrl+C", "Copy selected cells"), ("Enter / F2", "Edit cell or view value"), ("Esc", "Stop editing")]),
                ("PDF", &[("Ctrl+F", "Find"), ("Page Up / Page Down", "Previous or next page"), ("Home / End", "First or last page")]),
                ("Debugger", &[("F5", "Continue"), ("F10", "Step over"), ("F11", "Step into"), ("Shift+F11", "Step out")]),
            ];
            fn show(ui: &mut egui::Ui, groups: &[(&str, &[(&str, &str)])]) {
                let muted = theme::of(ui).muted;
                for (i, (group, items)) in groups.iter().enumerate() {
                    ui.add_space(if i == 0 { 8.0 } else { 14.0 });
                    ui.label(RichText::new(*group).font(theme::semibold(13.0)).color(muted));
                    ui.add_space(2.0);
                    egui::Grid::new(("keys", *group)).num_columns(2).min_col_width(205.0).spacing([12.0, 6.0]).show(ui, |ui| {
                        for (k, what) in *items {
                            theme::key_combo(ui, k);
                            ui.label(*what);
                            ui.end_row();
                        }
                    });
                }
            }
            let screen = ui.ctx().content_rect();
            let max_h = (screen.height() - 180.0).max(200.0);
            egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h).show(ui, |ui| {
                // two columns when the window is wide enough for them
                if screen.width() >= 1100.0 {
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| show(ui, &groups[..2]));
                        ui.add_space(36.0);
                        ui.vertical(|ui| show(ui, &groups[2..]));
                    });
                } else {
                    show(ui, &groups);
                }
            });
        });
        self.s.shortcuts_open = open;
    }

    fn about_ui(&mut self, ctx: &egui::Context) {
        if !self.s.about_open {
            return;
        }
        if self.s.about_logo.is_none() {
            self.s.about_logo = eframe::icon_data::from_png_bytes(include_bytes!("../assets/hematite-128.png")).ok().map(|i| {
                let img = egui::ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba);
                ctx.load_texture("about-logo", img, egui::TextureOptions::LINEAR)
            });
        }
        let logo = self.s.about_logo.clone();
        let crates = &mut self.s.about_crates;
        let mut open = true;
        egui::Window::new("About").collapsible(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).title_bar(false).frame(theme::dialog_frame(ctx)).resizable(false).show(ctx, |ui| {
            ui.set_width(460.0);
            if theme::title_bar(ui, "", true) {
                open = false;
            }
            // the whole page scrolls when the window is small (720 × 480 at least)
            egui::ScrollArea::vertical().max_height(theme::dialog_room(ctx)).auto_shrink([false, true]).show(ui, |ui| {
                let p = theme::of(ui);
                const REPO: &str = "https://github.com/Incept0s/hematite";
                ui.vertical_centered(|ui| {
                    if let Some(t) = &logo {
                        ui.add(egui::Image::new((t.id(), egui::vec2(76.0, 76.0))));
                    }
                    ui.add_space(4.0);
                    ui.label(RichText::new("Hematite").font(theme::semibold(28.0)));
                    ui.add_space(2.0);
                    // the version as a pill, only as wide as its text
                    let g = ui.painter().layout_no_wrap(format!("Version {}", env!("CARGO_PKG_VERSION")), theme::semibold(12.0), p.accent);
                    let (rect, _) = ui.allocate_exact_size(g.size() + egui::vec2(20.0, 6.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, rect.height() / 2.0, p.accent.gamma_multiply(0.16));
                    ui.painter().galley(rect.center() - g.size() / 2.0, g, p.accent);
                    ui.add_space(8.0);
                    ui.label(RichText::new("SQL workbench for Oracle, PostgreSQL and MySQL").color(p.muted));
                });
                ui.add_space(16.0);
                let links = [
                    (egui_phosphor::bold::GITHUB_LOGO, "Source", REPO.to_string()),
                    (egui_phosphor::bold::GLOBE, "Website", "https://incept0s.github.io/hematite/".into()),
                    (egui_phosphor::bold::NEWSPAPER, "What's new", format!("{REPO}/blob/main/CHANGELOG.md")),
                    (egui_phosphor::bold::BUG, "Report a bug", format!("{REPO}/issues/new")),
                ];
                ui.columns(links.len(), |cols| {
                    for (ui, (icon, label, url)) in cols.iter_mut().zip(links) {
                        if theme::tile(ui, icon, label).on_hover_text(&url).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                        }
                    }
                });
                ui.add_space(12.0);
                // ~ for the home folder, as people write it
                let short = |path: &std::path::Path| {
                    let s = match path.strip_prefix(store::home()) {
                        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
                        Err(_) => path.display().to_string(),
                    };
                    // a longer one would widen the window past the page above it
                    let cut = s.chars().count().saturating_sub(40);
                    if cut > 0 { format!("…{}", s.chars().skip(cut + 1).collect::<String>()) } else { s }
                };
                egui::Frame::new().fill(ui.visuals().faint_bg_color).corner_radius(egui::CornerRadius::same(10)).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::Grid::new("about_paths").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                        for (what, path) in [("Settings", store::config_dir()), ("Data", store::data_dir())] {
                            ui.label(RichText::new(what).color(p.muted));
                            ui.add(egui::Label::new(RichText::new(short(&path)).monospace()).extend()).on_hover_text(path.display().to_string());
                            ui.horizontal(|ui| {
                                if ui.add(egui::Button::new(egui_phosphor::bold::COPY).frame(false)).on_hover_text("Copy the path").clicked() {
                                    ui.ctx().copy_text(path.display().to_string());
                                }
                                if ui.add(egui::Button::new(egui_phosphor::bold::FOLDER_OPEN).frame(false)).on_hover_text("Open the folder").clicked() {
                                    store::open(&path);
                                }
                            });
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("Written in Rust with egui.").small().color(p.muted));
                    ui.label(RichText::new("Fonts: Inter and JetBrains Mono (SIL OFL 1.1) · Icons: Phosphor (MIT)").small().color(p.muted));
                });
                ui.add_space(6.0);
                // the licenses ask for their text to ship with every copy; this is that copy
                egui::CollapsingHeader::new("Third-party licenses").show(ui, |ui| {
                    let (fonts, crate_lines) = &*NOTICES;
                    ui.horizontal(|ui| {
                        ui.selectable_value(crates, false, "Fonts");
                        ui.selectable_value(crates, true, "Rust crates");
                    });
                    let lines = if *crates { crate_lines } else { fonts };
                    let font = egui::FontId::monospace(11.0);
                    let row = ui.fonts_mut(|f| f.row_height(&font));
                    egui::ScrollArea::both().id_salt(*crates).max_height(260.0).auto_shrink([false, true]).show_rows(ui, row, lines.len(), |ui, range| {
                        for l in &lines[range] {
                            ui.add(egui::Label::new(RichText::new(*l).font(font.clone())).extend());
                        }
                    });
                });
                ui.add_space(8.0);
                ui.vertical_centered(|ui| ui.label(RichText::new("© 2026 Incept0s · MIT License").small().color(p.muted)));
            });
        });
        self.s.about_open = open;
    }

    fn ic_ui(&mut self, ctx: &egui::Context) {
        let Some(task) = self.s.ic_setup.as_mut() else { return };
        let mut close = false;
        let mut download = false;
        let mut restart = false;
        let done = task.as_mut().and_then(|t| t.poll());
        if let Some(r) = done {
            *task = None;
            match r {
                Ok(_) => restart = true,
                Err(e) => self.s.toasts.push(Toast { text: e.msg, kind: ToastKind::Error, until: Instant::now() + Duration::from_secs(12) }),
            }
        }
        let busy = self.s.ic_setup.as_ref().is_some_and(|t| t.is_some());
        theme::modal("ic", ctx).show(ctx, |ui| {
            ui.set_width(480.0);
            if theme::title_bar(ui, "Oracle Instant Client", true) {
                close = true;
            }
            ui.add_space(4.0);
            match store::instant_client_dir() {
                Some(dir) => {
                    ui.label(format!("Installed in {}.", dir.display()));
                }
                None => {
                    ui.label("Oracle connections need Oracle's client library. Hematite can download Instant Client Basic Light (about 75 MB) from oracle.com into its data folder. Oracle's free-use license applies.");
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if busy {
                    theme::spinner(ui);
                    ui.label("Downloading and unpacking…");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !busy && theme::primary(ui, "Download").clicked() {
                        download = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
        });
        if download {
            self.s.ic_setup = Some(Some(Task::spawn(ctx, || store::download_instant_client().map_err(crate::db::DbError::new))));
        }
        if close || (!busy && ctx.input(|i| i.key_pressed(Key::Escape))) {
            self.s.ic_setup = None;
        }
        if restart {
            self.s.ic_setup = None;
            self.restart(ctx, Box::new(crate::restart));
        }
    }

    /// Shown when every tab is closed.
    fn empty_state(&mut self, ui: &mut egui::Ui) {
        let p = theme::of(ui);
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.35);
            ui.label(RichText::new(icon::FILE_SQL).size(36.0).color(p.muted));
            ui.add_space(8.0);
            ui.label(RichText::new("No worksheet open").font(theme::semibold(17.0)));
            ui.label(RichText::new("Open one to write and run SQL, or double-click an object in the sidebar.").color(p.muted));
            ui.add_space(12.0);
            if theme::primary(ui, format!("{}  New worksheet", icon::PLUS)).clicked() {
                self.new_worksheet();
            }
        });
    }

    fn original_shell(&mut self, ui: &mut egui::Ui) {
        let chrome = |ui: &egui::Ui, m: egui::Margin| egui::Frame::new().fill(ui.visuals().panel_fill).inner_margin(m);
        let pad = theme::CHROME_PAD;
        let menu_frame = chrome(ui, egui::Margin { left: pad, right: pad - 4, top: 5, bottom: 5 });
        egui::Panel::top("menu").frame(menu_frame).show(ui, |ui| self.menu_bar(ui));
        let status_frame = chrome(ui, egui::Margin::symmetric(pad, 5));
        egui::Panel::bottom("status").frame(status_frame).show(ui, |ui| self.status_bar(ui));
        if self.s.store.settings.sidebar {
            let side_frame = chrome(ui, egui::Margin { left: 8, right: 8, top: 8, bottom: 8 });
            egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(270.0)
                .size_range(180.0..=520.0)
                .frame(side_frame)
                .show(ui, |ui| self.sidebar(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(ui.visuals().window_fill)).show(ui, |ui| self.dock_ui(ui));
    }

    /// The tabs, or what to do while none is open.
    fn dock_ui(&mut self, ui: &mut egui::Ui) {
        if self.dock.iter_all_tabs().next().is_none() {
            self.empty_state(ui);
            return;
        }
        // also right after a tab was dragged elsewhere
        let code = code_leaf(&self.dock).is_some();
        for (_, leaf) in self.dock.iter_leaves_mut() {
            let beside = code && only_pdfs(&leaf.tabs);
            for t in &mut leaf.tabs {
                if let Tab::Pdf(v) = t {
                    v.beside = beside;
                }
            }
        }
        let style = theme::dock_style(ui);
        DockArea::new(&mut self.dock)
            .style(style)
            .show_leaf_collapse_buttons(false)
            .show_leaf_close_all_buttons(false)
            .show_inside(ui, &mut self.s);
        // a tab that became active scrolls into view; after that the bar stays where it is put
        if let Some((id, out)) = self.s.tab_out.take()
            && self.s.tab_in_view.replace(id) != Some(id)
            && out != 0.0
            && let Some(path) = self.dock.find_tab_from(|t| t.id() == id)
            && let Ok(leaf) = self.dock.leaf_mut(path.node_path())
        {
            leaf.scroll -= out;
            ui.ctx().request_repaint();
        }
    }

    /// Quit like any other time, questions included, then start again with `relaunch`.
    fn restart(&mut self, ctx: &egui::Context, relaunch: Relaunch) {
        self.restart_asked = Some(relaunch);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Ask before quitting with uncommitted changes; quit once they are ended.
    fn guard_close(&mut self, ctx: &egui::Context) {
        if let Some(tasks) = self.quitting.as_mut() {
            let mut failed = false;
            tasks.retain_mut(|t| {
                let over = self.s.tx_over(t);
                failed |= t.commit && over == Some(false);
                over.is_none()
            });
            if failed {
                // stay open, the toast says why; what is left goes on
                self.s.ending.extend(self.quitting.take().unwrap_or_default());
            } else if tasks.is_empty() {
                self.quitting = None;
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        if !ctx.input(|i| i.viewport().close_requested()) || self.allow_close {
            return;
        }
        // one that was called off does not come back with a later quit
        self.relaunch = self.restart_asked.take();
        let pending: Vec<String> =
            self.s.conns.iter().filter(|(_, l)| l.tx_pending && l.main.is_some()).map(|(id, _)| self.s.conn_name(id)).collect();
        // worksheets come back with their text, these do not
        let unsaved: Vec<String> = self
            .dock
            .iter_all_tabs()
            .filter_map(|(_, t)| match t {
                Tab::Sheet(w) if w.unsaved_rows() => Some(w.title.clone()),
                Tab::Notebook(n) if n.is_dirty() => Some(n.title()),
                Tab::Object(o) if o.unsaved() => Some(o.obj.name.clone()),
                _ => None,
            })
            .collect();
        let mut running: Vec<String> = self
            .dock
            .iter_all_tabs()
            .filter(|(_, t)| t.running_on().is_some())
            .map(|(_, t)| match t {
                Tab::Sheet(w) => w.title.clone(),
                Tab::Notebook(n) => n.title(),
                _ => String::new(),
            })
            .collect();
        running.extend(self.s.import.as_ref().filter(|d| d.busy()).map(|_| "Import".into()));
        running.extend(self.s.copy.as_ref().filter(|d| d.busy()).map(|_| "Copy table".into()));
        if pending.is_empty() && unsaved.is_empty() && running.is_empty() {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        let mut text = Vec::new();
        if !running.is_empty() {
            text.push(format!("Still running, and quitting does not wait for it: {}. Changes that are not committed by then are lost.", running.join(", ")));
        }
        if !pending.is_empty() {
            text.push(format!("These connections have changes that are not committed: {}.", pending.join(", ")));
        }
        if !unsaved.is_empty() {
            text.push(format!("These tabs have changes that are not saved, and quitting loses them: {}.", unsaved.join(", ")));
        }
        let (title, buttons) = if !running.is_empty() {
            ("Quit while SQL is running?", vec![("Quit anyway".into(), Action::Quit { commit: false }, true)])
        } else if pending.is_empty() {
            ("Quit with unsaved changes?", vec![("Quit without saving".into(), Action::Quit { commit: false }, true)])
        } else {
            let commit = ("Commit and quit".into(), Action::Quit { commit: true }, false);
            ("Quit with uncommitted changes?", vec![commit, ("Roll back and quit".into(), Action::Quit { commit: false }, true)])
        };
        self.s.confirm = Some(Confirm { title: title.into(), text: text.join("\n\n"), code: String::new(), buttons });
    }

    /// Due update checks, and a notice the first time a newer version shows up.
    fn updates(&mut self, ctx: &egui::Context) {
        if let Some(rel) = self.s.updater.poll(ctx, self.s.store.settings.update_check) {
            let text = format!("Hematite {} is available. Install it from Settings → Updates.", rel.version);
            crate::update::notify("Hematite update", &text);
            self.s.toast(text, ToastKind::Info);
        }
        if std::mem::take(&mut self.s.updater.installed) {
            let relaunch = self.s.updater.relaunch();
            self.restart(ctx, relaunch);
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        if self.s.toasts.is_empty() {
            return;
        }
        let mut dismiss = None;
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -36.0))
            .layout(egui::Layout::top_down(egui::Align::Max)) // one right edge for short and long ones
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let p = theme::of(ui);
                for (i, t) in self.s.toasts.iter().enumerate() {
                    let (glyph, color) = match t.kind {
                        ToastKind::Info => (icon::INFO, p.accent),
                        ToastKind::Error => (icon::WARNING_CIRCLE, p.err),
                    };
                    let r = egui::Frame::popup(ui.style())
                        .show(ui, |ui| {
                            // as wide as its text, which wraps at 390
                            let font = egui::TextStyle::Body.resolve(ui.style());
                            let text = ui.painter().layout(t.text.clone(), font.clone(), ui.visuals().text_color(), 390.0);
                            let (rect, r) = ui.allocate_exact_size(text.size() + egui::vec2(24.0, 0.0), egui::Sense::hover());
                            ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, glyph, font, color);
                            ui.painter().galley(rect.min + egui::vec2(24.0, 0.0), text, color);
                            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &t.text));
                        })
                        .response
                        .interact(egui::Sense::click());
                    if r.clicked() {
                        dismiss = Some(i);
                    }
                }
            });
        if let Some(i) = dismiss {
            self.s.toasts.remove(i);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.s.poll();
        // keep the last focused tab when focus moves to the sidebar or a dialog
        if let Some(id) = self.dock.find_active_focused().map(|(_, t)| t.id()) {
            self.s.active = Some(id);
        } else if self.s.active.is_none_or(|a| self.dock.find_tab_from(|t| t.id() == a).is_none()) {
            self.s.active = self.dock.iter_all_tabs().next().map(|(_, t)| t.id());
        }
        self.shortcuts(&ctx);
        // an unshared session lives while a worksheet uses it; dropping it rolls back
        let used: std::collections::HashSet<String> = self
            .dock
            .iter_all_tabs()
            .filter_map(|(_, t)| match t {
                Tab::Sheet(w) => w.conn.clone().filter(|c| c.contains('#')),
                _ => None,
            })
            .collect();
        self.s.conns.retain(|id, _| !id.contains('#') || used.contains(id));

        if theme::graphite() {
            self.graphite_shell(ui);
        } else {
            self.original_shell(ui);
        }
        self.s.shown = std::mem::take(&mut self.s.showing);
        self.window_frame(ui);
        self.guard_close(&ctx);
        self.handle_actions();
        self.dialogs(&ctx);
        self.updates(&ctx);
        self.toasts_ui(&ctx);
        theme::hover_veil(&ctx);
        if self.last_save.elapsed() > Duration::from_secs(20) {
            self.save_sheets();
            self.last_save = Instant::now();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        crate::ghost::stop();

        self.save_sheets();
        if let Some(relaunch) = self.relaunch.take() {
            relaunch();
        }
    }
}

/// THIRD-PARTY-NOTICES.txt split into the fonts part and the crates part, one entry per line.
static NOTICES: std::sync::LazyLock<(Vec<&'static str>, Vec<&'static str>)> = std::sync::LazyLock::new(|| {
    let all = include_str!("../THIRD-PARTY-NOTICES.txt");
    let at = all.find(CRATES_HEADING).unwrap_or(all.len());
    (all[..at].lines().collect(), all[at..].lines().collect())
});

/// The first line of the generated crate part (scripts/notices.sh writes it).
const CRATES_HEADING: &str = "Rust crates compiled into Hematite";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_beside_the_code_and_full_page() {
        let ctx = egui::Context::default();
        let pdf = |name: &str| Tab::Pdf(Box::new(crate::pdf::PdfView::new(name.into(), 0, &ctx)));
        let sheet = Tab::Sheet(Box::new(Worksheet::new(None, String::new(), None)));
        let sheet_id = sheet.id();
        let mut dock = DockState::new(vec![sheet]);
        let (a, b) = (pdf("a.pdf"), pdf("b.pdf"));
        let a_id = a.id();
        let focused = |dock: &mut DockState<Tab>| dock.find_active_focused().map(|(_, t)| t.id());

        place_pdf(&mut dock, a, true);
        assert_eq!(dock.iter_leaves().count(), 2);
        assert_eq!(focused(&mut dock), Some(sheet_id), "the keyboard stays with the code");
        // the second one joins the first
        place_pdf(&mut dock, b, true);
        assert_eq!(dock.iter_leaves().count(), 2);
        assert_eq!(focused(&mut dock), Some(sheet_id));

        let path = dock.find_tab_from(|t| t.id() == a_id).unwrap();
        let a = dock.remove_tab(path).unwrap();
        place_pdf(&mut dock, a, false);
        assert_eq!(focused(&mut dock), Some(a_id));
        let leaf = dock.leaf(code_leaf(&dock).unwrap()).unwrap();
        assert!(leaf.tabs.iter().any(|t| t.id() == a_id), "a tab with the code");

        // with no tab open it has the window to itself
        let mut empty = DockState::new(Vec::new());
        place_pdf(&mut empty, pdf("c.pdf"), true);
        assert_eq!(empty.iter_all_tabs().count(), 1);
    }
}
