//! Database sessions. Each session owns one connection on its own thread;
//! the UI sends it closures and polls the returned [`Task`] every frame.

pub mod mysql;
pub mod oracle;
pub mod pg;

use crate::sql::Dialect;
use serde::{Deserialize, Serialize};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub type Cell = Option<String>;

#[derive(Clone, Debug)]
pub struct Col {
    pub name: String,
    pub ty: String,
    pub numeric: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub cols: Vec<Col>,
    pub rows: Vec<Vec<Cell>>,
}

impl Table {
    pub fn text(&self, row: usize, col: usize) -> &str {
        self.rows.get(row).and_then(|r| r.get(col)).and_then(|c| c.as_deref()).unwrap_or("")
    }
    /// First column of every row; for one-column metadata queries.
    pub fn first_col(&self) -> Vec<String> {
        (0..self.rows.len()).map(|r| self.text(r, 0).to_string()).collect()
    }
    /// PostgreSQL's catalog queries come without types: columns that hold only numbers
    /// sort and align as such.
    pub fn with_numbers(mut self) -> Table {
        for (c, col) in self.cols.iter_mut().enumerate().filter(|(_, c)| c.ty.is_empty()) {
            let mut vals = self.rows.iter().filter_map(|r| r.get(c)?.as_deref()).peekable();
            col.numeric = vals.peek().is_some() && vals.all(|v| v.parse::<f64>().is_ok_and(f64::is_finite));
        }
        self
    }
}

#[derive(Clone, Debug)]
pub struct DbError {
    pub msg: String,
    /// Byte offset of the error inside the statement, when the server knows it.
    pub offset: Option<usize>,
}

impl DbError {
    /// A page was asked of a result whose cursor another statement took.
    fn cursor_gone() -> Self {
        Self::new("The other rows can no longer be fetched: another statement ran in this session. Run the query again to see them.")
    }

    pub fn new(msg: impl Into<String>) -> Self {
        Self::at(msg.into(), None)
    }

    /// Every error is built here, so a lost connection marks its session even
    /// when the error is then shown as a statement's result.
    pub fn at(msg: String, offset: Option<usize>) -> Self {
        if is_lost(&msg) {
            LOST.set(true);
        }
        DbError { msg, offset }
    }
}

thread_local! {
    /// This thread built an [`is_lost`] error; the session thread checks it after each job.
    static LOST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// When the session thread's last job ended.
    static LAST_JOB: std::cell::Cell<Option<SystemTime>> = const { std::cell::Cell::new(None) };
}

/// Idle this long, a job first checks that the connection still answers.
const IDLE: Duration = Duration::from_secs(120);
const PING_TIMEOUT: Duration = Duration::from_secs(5);

/// Wall-clock time, not `Instant`: on Linux and macOS `Instant` stops while the
/// computer sleeps, and sleep is when connections die. A clock that went back counts as idle.
fn idle_since(last: Option<SystemTime>, now: SystemTime) -> bool {
    last.is_some_and(|t| now.duration_since(t).map_or(true, |d| d > IDLE))
}

/// After a pause, a short ping before the job: a connection that died while the
/// computer slept would otherwise hang the next call until TCP gives up (about 15 minutes).
fn check_idle(db: &mut dyn Db) -> R<()> {
    if idle_since(LAST_JOB.get(), SystemTime::now())
        && let Err(e) = db.ping(PING_TIMEOUT)
    {
        LOST.set(true);
        return Err(DbError::new(format!("The connection did not answer after a pause, so it was closed. Run again to connect again. ({e})")));
    }
    Ok(())
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

pub type R<T> = Result<T, DbError>;

pub enum Outcome {
    Rows { table: Table, more: bool, tag: u64 },
    Count { n: u64, verb: &'static str },
    Done(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum ObjKind {
    Table,
    View,
    MView,
    Index,
    Sequence,
    Synonym,
    Procedure,
    Function,
    Package,
    Trigger,
    Type,
    DbLink,
}

impl ObjKind {
    pub fn plural(self) -> &'static str {
        match self {
            ObjKind::Table => "Tables",
            ObjKind::View => "Views",
            ObjKind::MView => "Materialized Views",
            ObjKind::Index => "Indexes",
            ObjKind::Sequence => "Sequences",
            ObjKind::Synonym => "Synonyms",
            ObjKind::Procedure => "Procedures",
            ObjKind::Function => "Functions",
            ObjKind::Package => "Packages",
            ObjKind::Trigger => "Triggers",
            ObjKind::Type => "Types",
            ObjKind::DbLink => "Database Links",
        }
    }
    /// The name Oracle's catalog views use.
    pub fn oracle(self) -> &'static str {
        match self {
            ObjKind::Table => "TABLE",
            ObjKind::View => "VIEW",
            ObjKind::MView => "MATERIALIZED VIEW",
            ObjKind::Index => "INDEX",
            ObjKind::Sequence => "SEQUENCE",
            ObjKind::Synonym => "SYNONYM",
            ObjKind::Procedure => "PROCEDURE",
            ObjKind::Function => "FUNCTION",
            ObjKind::Package => "PACKAGE",
            ObjKind::Trigger => "TRIGGER",
            ObjKind::Type => "TYPE",
            ObjKind::DbLink => "DATABASE LINK",
        }
    }
    pub fn has_data(self) -> bool {
        matches!(self, ObjKind::Table | ObjKind::View | ObjKind::MView)
    }
    pub fn is_code(self, d: Dialect) -> bool {
        match d {
            Dialect::Oracle => {
                matches!(self, ObjKind::Procedure | ObjKind::Function | ObjKind::Package | ObjKind::Trigger | ObjKind::Type)
            }
            Dialect::Postgres => matches!(self, ObjKind::Procedure | ObjKind::Function),
            Dialect::MySql => matches!(self, ObjKind::Procedure | ObjKind::Function | ObjKind::Trigger),
        }
    }
    /// Oracle units that have a separate body.
    pub fn has_body(self) -> bool {
        matches!(self, ObjKind::Package | ObjKind::Type)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjRef {
    pub kind: ObjKind,
    pub schema: String,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum InfoTab {
    Columns,
    Constraints,
    Indexes,
    Triggers,
    Grants,
    Dependencies,
    Details,
    Errors,
}

impl InfoTab {
    pub fn label(self) -> &'static str {
        match self {
            InfoTab::Columns => "Columns",
            InfoTab::Constraints => "Constraints",
            InfoTab::Indexes => "Indexes",
            InfoTab::Triggers => "Triggers",
            InfoTab::Grants => "Grants",
            InfoTab::Dependencies => "Dependencies",
            InfoTab::Details => "Details",
            InfoTab::Errors => "Errors",
        }
    }
}

pub trait Db: Send {
    fn dialect(&self) -> Dialect;
    /// Run one statement; a query keeps its cursor open for [`Db::fetch`].
    fn exec(&mut self, sql: &str, binds: &[(String, Option<String>)], fetch: usize) -> R<Outcome>;
    /// `exec` whose failure leaves an open transaction usable (PostgreSQL
    /// aborts the whole transaction on any error otherwise).
    fn try_exec(&mut self, sql: &str, binds: &[(String, Option<String>)], fetch: usize) -> R<Outcome> {
        self.exec(sql, binds, fetch)
    }
    /// More rows from the cursor opened by the `exec` that returned `tag`.
    fn fetch(&mut self, tag: u64, n: usize) -> R<(Vec<Vec<Cell>>, bool)>;
    /// Run a catalog query and fetch every row as text.
    fn query(&mut self, sql: &str, params: &[&str]) -> R<Table>;
    fn commit(&mut self) -> R<()>;
    fn rollback(&mut self) -> R<()>;
    fn set_autocommit(&mut self, on: bool);
    fn set_output(&mut self, on: bool) -> R<()>;
    fn take_output(&mut self) -> R<Vec<String>>;
    fn explain(&mut self, sql: &str) -> R<Table>;
    /// Run the statement, read every row, and show the plan with actual row
    /// counts and times (plus session statistics on Oracle). DML runs for real.
    fn autotrace(&mut self, sql: &str, binds: &[(String, Option<String>)]) -> R<Table>;
    fn schemas(&mut self) -> R<Vec<String>>;
    /// Object names of one kind with a validity flag.
    fn objects(&mut self, schema: &str, kind: ObjKind) -> R<Vec<(String, bool)>>;
    fn info(&mut self, obj: &ObjRef, tab: InfoTab) -> R<Table>;
    fn ddl(&mut self, obj: &ObjRef) -> R<String>;
    /// Editable source of a code unit (`body` for package/type bodies).
    fn source(&mut self, obj: &ObjRef, body: bool) -> R<String>;
    /// Names of tables, views and other objects for completion.
    fn completion_names(&mut self) -> R<Vec<String>>;
    /// One round trip to the server that gives up after `timeout`.
    fn ping(&mut self, timeout: Duration) -> R<()>;
    /// Columns of `target` as (name, type, nullable "Y"/"N"), for Oracle's DESCRIBE.
    fn describe(&mut self, target: &str) -> R<Table> {
        Err(DbError::new(format!("DESCRIBE {target}: not supported for this database")))
    }
}

/// Errors after which the connection is gone and only a new one helps.
pub fn is_lost(msg: &str) -> bool {
    const CODES: [&str; 12] = [
        "ORA-03113", // end-of-file on communication channel
        "ORA-03114", // not connected to ORACLE
        "ORA-03135", // connection lost contact
        "ORA-02396", // exceeded maximum idle time
        "ORA-00028", // your session has been killed
        "ORA-01012", // not logged on
        "DPI-1010",  // not connected
        "DPI-1080",  // connection was closed
        "server closed the connection unexpectedly",
        "connection closed",
        "MySQL server has gone away",
        "Lost connection to MySQL server",
    ];
    CODES.iter().any(|c| msg.contains(c))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ConnectParams {
    pub dialect: Option<Dialect>,
    pub host: String,
    pub port: u16,
    /// Oracle service name or SID, PostgreSQL database.
    pub service: String,
    pub use_sid: bool,
    pub user: String,
    #[serde(skip)]
    pub password: String,
    /// Oracle: EZConnect string, TNS alias or descriptor that replaces host/port/service.
    pub connect_string: String,
    /// Oracle: "", "SYSDBA" or "SYSOPER".
    pub role: String,
    /// PostgreSQL and MySQL encryption.
    #[serde(default)]
    pub tls: Tls,
    /// Oracle: wallet folder or cloud wallet .zip.
    #[serde(default)]
    pub wallet: String,
    /// Oracle: log in as the OS or Kerberos user (sqlnet.ora decides), no password.
    #[serde(default)]
    pub external_auth: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub enum Tls {
    #[default]
    Off,
    /// Encrypt, but accept any server certificate (libpq's `sslmode=require`).
    Require,
    /// Encrypt and check the certificate against the public CA roots.
    Verify,
}

pub struct Connected {
    pub db: Box<dyn Db>,
    pub cancel: Canceller,
    pub banner: String,
    pub schema: String,
}

pub enum Canceller {
    Oracle(Arc<::oracle::Connection>),
    Pg(postgres::CancelToken, tokio_postgres_rustls::MakeRustlsConnect),
    MySql(::mysql::Opts, u32),
}

impl Canceller {
    fn cancel(&self) {
        match self {
            Canceller::Oracle(c) => {
                let _ = c.break_execution();
            }
            Canceller::Pg(t, tls) => {
                let (t, tls) = (t.clone(), tls.clone());
                std::thread::spawn(move || {
                    let _ = t.cancel_query(tls);
                });
            }
            Canceller::MySql(opts, id) => {
                let (opts, id) = (opts.clone(), *id);
                std::thread::spawn(move || mysql::cancel(&opts, id));
            }
        }
    }
}

type Job = Box<dyn FnOnce(&mut dyn Db) + Send>;

/// Handle to a connection that lives on its own thread. Dropping it closes it.
pub struct Session {
    tx: Sender<Job>,
    busy: Arc<AtomicUsize>,
    /// Set when a job hits an [`is_lost`] error.
    lost: Arc<AtomicBool>,
    canceller: Canceller,
    pub dialect: Dialect,
    pub banner: String,
    pub schema: String,
}

/// Result of work running on a session thread.
pub struct Task<T>(Receiver<R<T>>);

impl<T> Task<T> {
    pub fn poll(&mut self) -> Option<R<T>> {
        match self.0.try_recv() {
            Ok(v) => Some(v),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(DbError::new("The session was closed."))),
        }
    }

    /// Run `f` on a plain background thread (file dialogs, downloads).
    pub fn spawn(ctx: &egui::Context, f: impl FnOnce() -> R<T> + Send + 'static) -> Self
    where
        T: Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|e| Err(DbError::new(panic_text(e)))));
            ctx.request_repaint();
        });
        Task(rx)
    }
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

impl Session {
    pub fn connect(p: ConnectParams, ctx: egui::Context) -> Task<Session> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name(format!("db {}", p.user))
            .spawn(move || {
                let dialect = p.dialect.unwrap_or(Dialect::Oracle);
                let res = catch_unwind(AssertUnwindSafe(|| connect(&p))).unwrap_or_else(|e| Err(DbError::new(panic_text(e))));
                let Connected { mut db, cancel, banner, schema } = match res {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        ctx.request_repaint();
                        return;
                    }
                };
                let (job_tx, job_rx) = mpsc::channel::<Job>();
                let session =
                    Session { tx: job_tx, busy: Arc::new(AtomicUsize::new(0)), lost: Arc::default(), canceller: cancel, dialect, banner, schema };
                let _ = tx.send(Ok(session));
                ctx.request_repaint();
                // runs until every Session handle (and so the sender) is gone
                for job in job_rx {
                    job(db.as_mut());
                }
            })
            .expect("spawn session thread");
        Task(rx)
    }

    /// Queue work on the session thread; jobs run one at a time, in order.
    pub fn run<T: Send + 'static>(
        &self,
        ctx: &egui::Context,
        f: impl FnOnce(&mut dyn Db) -> R<T> + Send + 'static,
    ) -> Task<T> {
        let (tx, rx) = mpsc::channel();
        let busy = self.busy.clone();
        let lost = self.lost.clone();
        let ctx = ctx.clone();
        busy.fetch_add(1, Ordering::SeqCst);
        let job: Job = Box::new(move |db| {
            LOST.set(false);
            let r = catch_unwind(AssertUnwindSafe(|| check_idle(db).and_then(|()| f(db)))).unwrap_or_else(|e| Err(DbError::new(panic_text(e))));
            LAST_JOB.set(Some(SystemTime::now()));
            if LOST.take() {
                lost.store(true, Ordering::SeqCst);
            }
            busy.fetch_sub(1, Ordering::SeqCst);
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        if self.tx.send(job).is_err() {
            self.busy.fetch_sub(1, Ordering::SeqCst);
        }
        Task(rx)
    }

    /// A job failed because the connection is gone.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// Interrupt the statement that is running now.
    pub fn cancel(&self) {
        self.canceller.cancel();
    }
}

/// Run DDL on the browsing session. Where an open transaction holds the object it gives up after
/// five seconds (Oracle does at once) instead of blocking the tree until that ends.
pub fn exec_ddl(db: &mut dyn Db, sql: &str) -> R<Outcome> {
    let (limit, reset) = match db.dialect() {
        Dialect::Oracle => return db.exec(sql, &[], 1),
        Dialect::Postgres => ("SET lock_timeout = '5s'", "RESET lock_timeout"),
        Dialect::MySql => ("SET SESSION lock_wait_timeout = 5", "SET SESSION lock_wait_timeout = DEFAULT"),
    };
    db.exec(limit, &[], 1)?;
    let r = db.exec(sql, &[], 1);
    let _ = db.exec(reset, &[], 1);
    r
}

/// Open a connection on the calling thread.
pub fn connect(p: &ConnectParams) -> R<Connected> {
    match p.dialect.unwrap_or(Dialect::Oracle) {
        Dialect::Oracle => oracle::connect(p),
        Dialect::Postgres => pg::connect(p),
        Dialect::MySql => mysql::connect(p),
    }
}

/// Execute and read every row; returns the row count.
pub fn drain(db: &mut dyn Db, sql: &str, binds: &[(String, Option<String>)]) -> R<u64> {
    match db.exec(sql, binds, 1000)? {
        Outcome::Rows { table, mut more, tag } => {
            let mut n = table.rows.len() as u64;
            while more {
                let (rows, m) = db.fetch(tag, 1000)?;
                n += rows.len() as u64;
                more = m;
            }
            Ok(n)
        }
        Outcome::Count { n, .. } => Ok(n),
        Outcome::Done(_) => Ok(0),
    }
}

/// A one-column table of text lines (plans).
pub fn lines(name: &str, text: &str) -> Table {
    Table {
        cols: vec![Col { name: name.into(), ty: String::new(), numeric: false }],
        rows: text.lines().map(|l| vec![Some(l.to_string())]).collect(),
    }
}

/// Monotonic tags that tie a result grid to the cursor it may fetch from.
pub fn next_tag() -> u64 {
    static TAG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    TAG.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod live_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_check() {
        let now = SystemTime::now();
        assert!(!idle_since(None, now), "a new connection is not pinged");
        assert!(!idle_since(Some(now - Duration::from_secs(30)), now));
        assert!(idle_since(Some(now - Duration::from_secs(600)), now));
        assert!(idle_since(Some(now + Duration::from_secs(60)), now), "the clock went back");
    }
}
