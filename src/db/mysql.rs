//! MySQL and MariaDB backend. The protocol has no server-side cursors, so
//! while a result is open a helper thread owns the connection and hands out
//! pages; the connection comes back when the result is read or closed.

use super::oracle::transpose;
use super::*;
use crate::sql::{self, Dialect};
use ::mysql::consts::{ColumnFlags, ColumnType};
use ::mysql::prelude::{Protocol, Queryable};
use ::mysql::{Column, Conn, Opts, OptsBuilder, QueryResult, SslOpts, Value};
use std::time::Duration;

impl From<::mysql::Error> for DbError {
    fn from(e: ::mysql::Error) -> Self {
        match e {
            ::mysql::Error::MySqlError(e) => DbError::new(format!("ERROR {} ({}): {}", e.code, e.state, e.message)),
            e => DbError::new(e.to_string()),
        }
    }
}

/// Byte offset of a syntax error from MySQL's "near '...' at line N".
fn error_offset(sql: &str, msg: &str) -> Option<usize> {
    let (snippet, line) = msg.split_once("near '")?.1.rsplit_once("' at line ")?;
    let line: usize = line.trim().parse().ok()?;
    if snippet.is_empty() {
        return Some(sql.trim_end().len());
    }
    let line_start: usize = sql.split_inclusive('\n').take(line.saturating_sub(1)).map(str::len).sum();
    let probe: String = snippet.chars().take(20).collect();
    Some(sql.get(line_start..)?.find(&probe).map_or(line_start, |p| line_start + p))
}

type Page = R<(Vec<Vec<Cell>>, bool)>;

enum Head {
    Rows(Vec<Col>, Vec<Vec<Cell>>, bool),
    Done { affected: u64, warnings: Vec<String> },
}

struct Cursor {
    tag: u64,
    /// Page size requests; dropping it closes the result.
    more: mpsc::SyncSender<usize>,
    pages: Receiver<Page>,
    back: Receiver<Conn>,
}

pub struct My {
    conn: Option<Conn>,
    cursor: Option<Cursor>,
    output: bool,
    warnings: Vec<String>,
}

pub fn connect(p: &ConnectParams) -> R<Connected> {
    let pass = (!p.password.is_empty()).then(|| p.password.clone());
    let builder = if p.connect_string.trim().is_empty() {
        OptsBuilder::new()
            .ip_or_hostname(Some(p.host.clone()))
            .tcp_port(p.port)
            .user(Some(p.user.clone()))
            .db_name((!p.service.trim().is_empty()).then(|| p.service.trim().to_string()))
    } else {
        let opts = Opts::from_url(p.connect_string.trim()).map_err(|e| DbError::new(e.to_string()))?;
        OptsBuilder::from_opts(opts)
    };
    let builder = if pass.is_some() { builder.pass(pass) } else { builder };
    let builder = match p.tls {
        Tls::Off => builder,
        Tls::Require => builder.ssl_opts(SslOpts::default().with_danger_accept_invalid_certs(true)),
        Tls::Verify => builder.ssl_opts(SslOpts::default()),
    };
    let opts: Opts = builder.prefer_socket(false).tcp_connect_timeout(Some(Duration::from_secs(15))).into();
    let mut conn = Conn::new(opts.clone())?;
    let id = conn.connection_id();
    let banner: String =
        conn.query_first("SELECT CONCAT(@@version_comment, ' ', VERSION())")?.unwrap_or_default();
    let mut schema: Option<String> = conn.query_first("SELECT DATABASE()")?.flatten();
    if schema.is_none() {
        // no default database: pick the first user database so the tree and completion work
        let first: Option<String> = conn.query_first(
            "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN \
             ('information_schema', 'performance_schema', 'mysql', 'sys') ORDER BY 1",
        )?;
        if let Some(db) = &first {
            conn.query_drop(format!("USE {}", sql::ident(db, Dialect::MySql)))?;
        }
        schema = first;
    }
    let my = My { conn: Some(conn), cursor: None, output: true, warnings: Vec::new() };
    Ok(Connected { db: Box::new(my), cancel: Canceller::MySql(opts, id), banner, schema: schema.unwrap_or_default() })
}

/// KILL QUERY from a second connection.
pub fn cancel(opts: &Opts, id: u32) {
    if let Ok(mut c) = Conn::new(opts.clone()) {
        let _ = c.query_drop(format!("KILL QUERY {id}"));
    }
}

fn is_numeric(t: ColumnType) -> bool {
    use ColumnType::*;
    matches!(
        t,
        MYSQL_TYPE_DECIMAL
            | MYSQL_TYPE_NEWDECIMAL
            | MYSQL_TYPE_TINY
            | MYSQL_TYPE_SHORT
            | MYSQL_TYPE_LONG
            | MYSQL_TYPE_FLOAT
            | MYSQL_TYPE_DOUBLE
            | MYSQL_TYPE_LONGLONG
            | MYSQL_TYPE_INT24
            | MYSQL_TYPE_YEAR
            | MYSQL_TYPE_BIT
    )
}

fn is_temporal(t: ColumnType) -> bool {
    use ColumnType::*;
    matches!(
        t,
        MYSQL_TYPE_DATE
            | MYSQL_TYPE_DATETIME
            | MYSQL_TYPE_TIMESTAMP
            | MYSQL_TYPE_TIME
            | MYSQL_TYPE_NEWDATE
            | MYSQL_TYPE_DATETIME2
            | MYSQL_TYPE_TIMESTAMP2
            | MYSQL_TYPE_TIME2
    )
}

fn col_meta(c: &Column) -> Col {
    let ty = format!("{:?}", c.column_type()).trim_start_matches("MYSQL_TYPE_").to_lowercase();
    Col { name: c.name_str().into_owned(), ty, numeric: is_numeric(c.column_type()) }
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(2 + b.len() * 2);
    s.push_str("0x");
    for x in b {
        s.push_str(&format!("{x:02X}"));
    }
    s
}

/// Text of one value. The text protocol sends everything as bytes; the
/// binary protocol (catalog queries with parameters) sends typed values.
fn text(v: Value, col: &Column) -> Cell {
    let ty = col.column_type();
    // charset 63 is "binary": BLOB, BINARY and VARBINARY data
    let binary = col.character_set() == 63 && !is_numeric(ty) && !is_temporal(ty) && ty != ColumnType::MYSQL_TYPE_JSON;
    Some(match v {
        Value::NULL => return None,
        Value::Bytes(b) if ty == ColumnType::MYSQL_TYPE_BIT => b.iter().fold(0u64, |n, x| n << 8 | *x as u64).to_string(),
        Value::Bytes(b) if binary && col.flags().contains(ColumnFlags::BINARY_FLAG) => hex(&b),
        Value::Bytes(b) => String::from_utf8(b).unwrap_or_else(|e| hex(e.as_bytes())),
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => u.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Double(f) => f.to_string(),
        Value::Date(y, m, d, 0, 0, 0, 0) if ty == ColumnType::MYSQL_TYPE_DATE => format!("{y:04}-{m:02}-{d:02}"),
        Value::Date(y, m, d, h, mi, s, us) => {
            let frac = if us > 0 { format!(".{us:06}") } else { String::new() };
            format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}{frac}")
        }
        Value::Time(neg, d, h, m, s, us) => {
            let frac = if us > 0 { format!(".{us:06}") } else { String::new() };
            format!("{}{:02}:{m:02}:{s:02}{frac}", if neg { "-" } else { "" }, d * 24 + h as u32)
        }
    })
}

fn row_text(r: ::mysql::Row, cols: &[Column]) -> Vec<Cell> {
    r.unwrap().into_iter().zip(cols).map(|(v, c)| text(v, c)).collect()
}

/// Read every row of the first result set into a table (catalog queries).
fn collect<P: Protocol>(mut qr: QueryResult<'_, '_, '_, P>) -> R<Table> {
    let mut out = Table::default();
    while let Some(set) = qr.iter() {
        let cols: Vec<Column> = set.columns().as_ref().to_vec();
        let first = out.cols.is_empty() && !cols.is_empty();
        if first {
            out.cols = cols.iter().map(col_meta).collect();
        }
        for row in set {
            let row = row?;
            if first {
                out.rows.push(row_text(row, &cols));
            }
        }
    }
    Ok(out)
}

/// Runs on the helper thread: send the first page (or the error), then a
/// page per request until the rows end or the cursor is dropped. Returns the
/// affected-rows and warning counts when the statement had no rows.
fn stream(conn: &mut Conn, sql: &str, fetch: usize, head: &Sender<R<Head>>, more: Receiver<usize>, pages: Sender<Page>) -> Option<(u64, u16)> {
    let mut qr = match conn.query_iter(sql) {
        Ok(q) => q,
        Err(e) => {
            let _ = head.send(Err(e.into()));
            return None;
        }
    };
    let (mut affected, mut warnings, mut sent) = (0, 0, false);
    while let Some(mut set) = qr.iter() {
        let cols: Vec<Column> = set.columns().as_ref().to_vec();
        if cols.is_empty() || sent {
            // counts first: draining moves on to the next set's OK packet
            affected += set.affected_rows();
            warnings += set.warnings();
            // shortcut: later row sets (CALL, multi-statement strings) are skipped
            for _ in set.by_ref() {}
            continue;
        }
        sent = true;
        let meta: Vec<Col> = cols.iter().map(col_meta).collect();
        let mut n = fetch.max(1);
        let mut first = true;
        loop {
            let mut rows = Vec::new();
            let mut err = None;
            while rows.len() < n {
                match set.next() {
                    Some(Ok(r)) => rows.push(row_text(r, &cols)),
                    Some(Err(e)) => {
                        err = Some(e);
                        break;
                    }
                    None => break,
                }
            }
            let done = rows.len() < n || err.is_some();
            let page: Page = match err {
                Some(e) => Err(e.into()),
                None => Ok((rows, !done)),
            };
            if first {
                first = false;
                let _ = head.send(page.map(|(rows, more)| Head::Rows(meta.clone(), rows, more)));
            } else if pages.send(page).is_err() {
                break;
            }
            if done {
                break;
            }
            match more.recv() {
                Ok(k) => n = k.max(1),
                // shortcut: closing reads and drops the remaining rows (the protocol needs it), slow for huge results
                Err(_) => break,
            }
        }
    }
    (!sent).then_some((affected, warnings))
}

impl My {
    /// Get the connection back from an open cursor, closing it.
    fn reclaim(&mut self) {
        if let Some(c) = self.cursor.take() {
            drop(c.more);
            if let Ok(conn) = c.back.recv() {
                self.conn = Some(conn);
            }
        }
    }

    fn conn(&mut self) -> R<&mut Conn> {
        self.reclaim();
        self.conn.as_mut().ok_or_else(|| DbError::new("The connection was lost. Disconnect and connect again."))
    }

    fn run(&mut self, sql: &str, fetch: usize) -> R<Outcome> {
        self.conn()?;
        let mut conn = self.conn.take().expect("checked above");
        let (head_tx, head_rx) = mpsc::channel();
        let (more_tx, more_rx) = mpsc::sync_channel(0);
        let (page_tx, page_rx) = mpsc::channel();
        let (back_tx, back_rx) = mpsc::channel();
        let text = sql.to_string();
        std::thread::spawn(move || {
            if let Some((affected, count)) = stream(&mut conn, &text, fetch, &head_tx, more_rx, page_tx) {
                let mut warnings = Vec::new();
                if count > 0
                    && let Ok(rows) = conn.query::<(String, u32, String), _>("SHOW WARNINGS")
                {
                    warnings = rows.into_iter().map(|(level, code, msg)| format!("{level} {code}: {msg}")).collect();
                }
                let _ = head_tx.send(Ok(Head::Done { affected, warnings }));
            }
            let _ = back_tx.send(conn);
        });
        let head = head_rx.recv().unwrap_or_else(|_| Err(DbError::new("The connection was lost.")));
        let tag = next_tag();
        self.cursor = Some(Cursor { tag, more: more_tx, pages: page_rx, back: back_rx });
        match head {
            Ok(Head::Rows(cols, rows, more)) => {
                if !more {
                    self.reclaim();
                }
                Ok(Outcome::Rows { table: Table { cols, rows }, more, tag })
            }
            Ok(Head::Done { affected, warnings }) => {
                self.reclaim();
                self.warnings.extend(warnings);
                Ok(match sql::dml_verb(sql, Dialect::MySql) {
                    Some(verb) => Outcome::Count { n: affected, verb },
                    None => Outcome::Done(sql::done_message(sql, Dialect::MySql)),
                })
            }
            Err(e) => {
                self.reclaim();
                Err(e)
            }
        }
    }

    fn one(&mut self, sql: &str, params: &[&str], col: usize) -> R<String> {
        Ok(self.query(sql, params)?.text(0, col).to_string())
    }
}

/// `CREATE DEFINER=`u`@`h` PROCEDURE` without the definer, so anyone can recreate it.
fn strip_definer(s: &str) -> String {
    match s.find(" DEFINER=") {
        Some(i) => {
            let rest = &s[i + " DEFINER=".len()..];
            let end = rest.find(' ').unwrap_or(rest.len());
            format!("{}{}", &s[..i], &rest[end..])
        }
        None => s.to_string(),
    }
}

impl Db for My {
    fn dialect(&self) -> Dialect {
        Dialect::MySql
    }

    fn exec(&mut self, sql: &str, binds: &[(String, Option<String>)], fetch: usize) -> R<Outcome> {
        let inlined;
        let sql = if binds.is_empty() {
            sql
        } else {
            inlined = sql::inline_binds(sql, Dialect::MySql, binds);
            &inlined
        };
        self.run(sql, fetch).map_err(|mut e| {
            e.offset = error_offset(sql, &e.msg);
            e
        })
    }

    fn fetch(&mut self, tag: u64, n: usize) -> R<(Vec<Vec<Cell>>, bool)> {
        let Some(c) = self.cursor.as_ref().filter(|c| c.tag == tag) else { return Err(DbError::cursor_gone()) };
        if c.more.send(n).is_err() {
            self.reclaim();
            return Ok((Vec::new(), false));
        }
        let page = c.pages.recv().unwrap_or_else(|_| Err(DbError::new("The connection was lost.")));
        if !matches!(page, Ok((_, true))) {
            self.reclaim();
        }
        page
    }

    fn query(&mut self, sql: &str, params: &[&str]) -> R<Table> {
        let conn = self.conn()?;
        if params.is_empty() {
            collect(conn.query_iter(sql)?)
        } else {
            let values: Vec<Value> = params.iter().map(|p| Value::from(*p)).collect();
            collect(conn.exec_iter(sql, values)?)
        }
    }

    fn commit(&mut self) -> R<()> {
        Ok(self.conn()?.query_drop("COMMIT")?)
    }

    fn ping(&mut self, timeout: Duration) -> R<()> {
        // an open result still holds the connection and may be paged on; leave it be
        if self.cursor.is_some() {
            return Ok(());
        }
        let Some(mut conn) = self.conn.take() else { return Ok(()) };
        // COM_PING has no timeout of its own: wait for it on another thread
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = conn.ping();
            let _ = tx.send((conn, r));
        });
        match rx.recv_timeout(timeout) {
            Ok((conn, r)) => {
                self.conn = Some(conn);
                Ok(r?)
            }
            Err(_) => Err(DbError::new("Lost connection to MySQL server: no answer to a ping")),
        }
    }

    fn rollback(&mut self) -> R<()> {
        Ok(self.conn()?.query_drop("ROLLBACK")?)
    }

    fn set_autocommit(&mut self, on: bool) {
        if let Ok(c) = self.conn() {
            let _ = c.query_drop(format!("SET autocommit = {}", on as u8));
        }
    }

    fn set_output(&mut self, on: bool) -> R<()> {
        self.output = on;
        Ok(())
    }

    fn take_output(&mut self) -> R<Vec<String>> {
        let lines = std::mem::take(&mut self.warnings);
        Ok(if self.output { lines } else { Vec::new() })
    }

    fn explain(&mut self, sql: &str) -> R<Table> {
        // MySQL 8 prints a readable tree; MariaDB and older MySQL only have the table form
        let t = match self.query(&format!("EXPLAIN FORMAT=TREE {sql}"), &[]) {
            Ok(t) => t,
            Err(_) => return self.query(&format!("EXPLAIN {sql}"), &[]),
        };
        let rows = t.text(0, 0).lines().map(|l| vec![Some(l.to_string())]).collect();
        Ok(Table { cols: vec![Col { name: "QUERY PLAN".into(), ty: String::new(), numeric: false }], rows })
    }

    fn autotrace(&mut self, sql: &str, binds: &[(String, Option<String>)]) -> R<Table> {
        let sql = if binds.is_empty() { sql.to_string() } else { sql::inline_binds(sql, Dialect::MySql, binds) };
        // MySQL 8.0.18+ prints a timed tree; MariaDB has ANALYZE with a table
        match self.query(&format!("EXPLAIN ANALYZE {sql}"), &[]) {
            Ok(t) => Ok(lines("Autotrace", t.text(0, 0))),
            // only MariaDB, which stops at the word, gets the second try; its error is the one to show then
            Err(e) if e.msg.contains("near 'ANALYZE") => self.query(&format!("ANALYZE {sql}"), &[]),
            Err(e) => Err(e),
        }
    }

    fn schemas(&mut self) -> R<Vec<String>> {
        Ok(self.query("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1", &[])?.first_col())
    }

    fn objects(&mut self, schema: &str, kind: ObjKind) -> R<Vec<(String, bool)>> {
        let q = match kind {
            ObjKind::Table => {
                "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? \
                 AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED') ORDER BY 1"
            }
            ObjKind::View => "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'VIEW' ORDER BY 1",
            ObjKind::Index => {
                "SELECT DISTINCT CONCAT(INDEX_NAME, ' ON ', TABLE_NAME) FROM information_schema.STATISTICS \
                 WHERE TABLE_SCHEMA = ? ORDER BY 1"
            }
            ObjKind::Procedure => {
                "SELECT ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ? \
                 AND ROUTINE_TYPE = 'PROCEDURE' ORDER BY 1"
            }
            ObjKind::Function => {
                "SELECT ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ? \
                 AND ROUTINE_TYPE = 'FUNCTION' ORDER BY 1"
            }
            ObjKind::Trigger => "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = ? ORDER BY 1",
            _ => return Ok(Vec::new()),
        };
        Ok(self.query(q, &[schema])?.first_col().into_iter().map(|n| (n, true)).collect())
    }

    fn info(&mut self, obj: &ObjRef, tab: InfoTab) -> R<Table> {
        let (s, n) = (obj.schema.as_str(), obj.name.as_str());
        match tab {
            // same column order as PostgreSQL: Column, Type, Nullable, Default, Key, #, Comment
            InfoTab::Columns => self.query(
                "SELECT COLUMN_NAME AS `Column`, COLUMN_TYPE AS `Type`, IF(IS_NULLABLE = 'YES', 'Y', 'N') AS `Nullable`, \
                 COLUMN_DEFAULT AS `Default`, IF(COLUMN_KEY = 'PRI', 'PK', NULLIF(COLUMN_KEY, '')) AS `Key`, \
                 ORDINAL_POSITION AS `#`, NULLIF(COLUMN_COMMENT, '') AS `Comment`, NULLIF(EXTRA, '') AS `Extra`, \
                 NULLIF(GENERATION_EXPRESSION, '') AS `Expression`, COLLATION_NAME AS `Collation` \
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
                &[s, n],
            ),
            InfoTab::Constraints => self.query(
                "SELECT c.CONSTRAINT_NAME AS `Name`, c.CONSTRAINT_TYPE AS `Type`, \
                 CONCAT('(', GROUP_CONCAT(k.COLUMN_NAME ORDER BY k.ORDINAL_POSITION SEPARATOR ', '), ')', \
                   IFNULL(CONCAT(' REFERENCES ', MAX(k.REFERENCED_TABLE_NAME), ' (', \
                   GROUP_CONCAT(k.REFERENCED_COLUMN_NAME ORDER BY k.ORDINAL_POSITION SEPARATOR ', '), ')'), '')) AS `Definition` \
                 FROM information_schema.TABLE_CONSTRAINTS c LEFT JOIN information_schema.KEY_COLUMN_USAGE k \
                   ON k.CONSTRAINT_SCHEMA = c.CONSTRAINT_SCHEMA AND k.CONSTRAINT_NAME = c.CONSTRAINT_NAME AND k.TABLE_NAME = c.TABLE_NAME \
                 WHERE c.TABLE_SCHEMA = ? AND c.TABLE_NAME = ? GROUP BY c.CONSTRAINT_NAME, c.CONSTRAINT_TYPE ORDER BY 2, 1",
                &[s, n],
            ),
            InfoTab::Indexes => self.query(
                "SELECT INDEX_NAME AS `Name`, IF(NON_UNIQUE = 0, 'UNIQUE', '') AS `Unique`, \
                 GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ', ') AS `Columns`, INDEX_TYPE AS `Type` \
                 FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                 GROUP BY INDEX_NAME, NON_UNIQUE, INDEX_TYPE ORDER BY 1",
                &[s, n],
            ),
            InfoTab::Triggers => self.query(
                "SELECT TRIGGER_NAME AS `Name`, CONCAT(ACTION_TIMING, ' ', EVENT_MANIPULATION) AS `Event`, \
                 ACTION_STATEMENT AS `Body` FROM information_schema.TRIGGERS \
                 WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ? ORDER BY 1",
                &[s, n],
            ),
            InfoTab::Grants => self.query(
                "SELECT GRANTEE AS `Grantee`, PRIVILEGE_TYPE AS `Privilege`, IS_GRANTABLE AS `Grantable` \
                 FROM information_schema.TABLE_PRIVILEGES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY 1, 2",
                &[s, n],
            ),
            // VIEW_TABLE_USAGE exists from MySQL 8.0.13; older servers show nothing
            InfoTab::Dependencies => Ok(self
                .query(
                    "SELECT TABLE_SCHEMA AS `Schema`, TABLE_NAME AS `Uses` FROM information_schema.VIEW_TABLE_USAGE \
                     WHERE VIEW_SCHEMA = ? AND VIEW_NAME = ? ORDER BY 1, 2",
                    &[s, n],
                )
                .unwrap_or_default()),
            InfoTab::Details => match obj.kind {
                ObjKind::Procedure | ObjKind::Function => Ok(transpose(self.query(
                    "SELECT ROUTINE_NAME, ROUTINE_TYPE, DATA_TYPE AS RETURNS, SECURITY_TYPE, SQL_DATA_ACCESS, IS_DETERMINISTIC, \
                     DEFINER, CREATED, LAST_ALTERED, ROUTINE_COMMENT FROM information_schema.ROUTINES \
                     WHERE ROUTINE_SCHEMA = ? AND ROUTINE_NAME = ? AND ROUTINE_TYPE = ?",
                    &[s, n, obj.kind.oracle()],
                )?)),
                ObjKind::Trigger => Ok(transpose(self.query(
                    "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE AS TABLE_NAME, ACTION_TIMING, EVENT_MANIPULATION, DEFINER, CREATED \
                     FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = ? AND TRIGGER_NAME = ?",
                    &[s, n],
                )?)),
                ObjKind::Index => {
                    let (idx, table) = n.split_once(" ON ").unwrap_or((n, ""));
                    self.query(
                        "SELECT SEQ_IN_INDEX AS `#`, COLUMN_NAME AS `Column`, NON_UNIQUE, INDEX_TYPE, CARDINALITY, SUB_PART \
                         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND INDEX_NAME = ? AND TABLE_NAME = ? \
                         ORDER BY SEQ_IN_INDEX",
                        &[s, idx, table],
                    )
                }
                _ => Ok(transpose(self.query(
                    "SELECT TABLE_NAME, TABLE_TYPE, ENGINE, ROW_FORMAT, TABLE_ROWS AS ESTIMATED_ROWS, DATA_LENGTH, INDEX_LENGTH, \
                     AUTO_INCREMENT, CREATE_TIME, UPDATE_TIME, TABLE_COLLATION, TABLE_COMMENT \
                     FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
                    &[s, n],
                )?)),
            },
            InfoTab::Errors => Ok(Table::default()),
        }
    }

    fn ddl(&mut self, obj: &ObjRef) -> R<String> {
        let q = sql::qualified(&obj.schema, &obj.name, Dialect::MySql);
        Ok(match obj.kind {
            ObjKind::Table => format!("{};", self.one(&format!("SHOW CREATE TABLE {q}"), &[], 1)?),
            ObjKind::View => format!("{};", self.one(&format!("SHOW CREATE VIEW {q}"), &[], 1)?),
            // routines contain ';', so a runnable script needs another delimiter
            ObjKind::Procedure | ObjKind::Function | ObjKind::Trigger => {
                format!("DELIMITER //\n{}\n//\nDELIMITER ;", self.source(obj, false)?)
            }
            ObjKind::Index => {
                let (idx, table) = obj.name.split_once(" ON ").unwrap_or((&obj.name, ""));
                let t = self.query(
                    "SELECT MAX(NON_UNIQUE), GROUP_CONCAT(CONCAT('`', COLUMN_NAME, '`', IFNULL(CONCAT('(', SUB_PART, ')'), '')) ORDER BY SEQ_IN_INDEX SEPARATOR ', ') \
                     FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND INDEX_NAME = ? AND TABLE_NAME = ?",
                    &[&obj.schema, idx, table],
                )?;
                let target = sql::qualified(&obj.schema, table, Dialect::MySql);
                if idx == "PRIMARY" {
                    format!("ALTER TABLE {target} ADD PRIMARY KEY ({});", t.text(0, 1))
                } else {
                    let unique = if t.text(0, 0) == "0" { "UNIQUE " } else { "" };
                    format!("CREATE {unique}INDEX {} ON {target} ({});", sql::ident(idx, Dialect::MySql), t.text(0, 1))
                }
            }
            _ => String::new(),
        })
    }

    fn source(&mut self, obj: &ObjRef, _body: bool) -> R<String> {
        let q = sql::qualified(&obj.schema, &obj.name, Dialect::MySql);
        // SHOW CREATE puts the statement in the third column; NULL without privileges
        let text = match obj.kind {
            ObjKind::Procedure => self.one(&format!("SHOW CREATE PROCEDURE {q}"), &[], 2)?,
            ObjKind::Function => self.one(&format!("SHOW CREATE FUNCTION {q}"), &[], 2)?,
            ObjKind::Trigger => self.one(&format!("SHOW CREATE TRIGGER {q}"), &[], 2)?,
            _ => return self.ddl(obj),
        };
        if text.is_empty() {
            return Err(DbError::new("The server did not return the source. You need to own the routine or have SHOW_ROUTINE."));
        }
        Ok(strip_definer(&text))
    }

    fn completion_names(&mut self) -> R<Vec<String>> {
        Ok(self
            .query(
                "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() \
                 UNION SELECT ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE() ORDER BY 1",
                &[],
            )?
            .first_col())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_errors_and_definer() {
        let sql = "select 1,\nfrom t where";
        let msg = "ERROR 1064 (42000): You have an error in your SQL syntax; ... near 'from t where' at line 2";
        assert_eq!(error_offset(sql, msg), Some(10));
        assert_eq!(error_offset(sql, "... near '' at line 2"), Some(sql.len()));
        assert_eq!(strip_definer("CREATE DEFINER=`root`@`%` PROCEDURE p()"), "CREATE PROCEDURE p()");
    }
}
