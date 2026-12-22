//! PostgreSQL backend. Values travel as text through the simple query
//! protocol; queries page through a server-side cursor.

use super::oracle::transpose;
use super::*;
use crate::sql::{self, Dialect, Tok};
use postgres::error::ErrorPosition;
use postgres::types::Type;
use postgres::config::SslMode;
use postgres::{Client, Config, SimpleQueryMessage};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio_postgres_rustls::MakeRustlsConnect;
use std::sync::Mutex;
use std::time::Duration;

impl From<postgres::Error> for DbError {
    fn from(e: postgres::Error) -> Self {
        match e.as_db_error() {
            Some(db) => {
                let mut msg = format!("ERROR: {} (SQLSTATE {})", db.message(), db.code().code());
                if let Some(d) = db.detail() {
                    msg.push_str(&format!("\nDETAIL: {d}"));
                }
                if let Some(h) = db.hint() {
                    msg.push_str(&format!("\nHINT: {h}"));
                }
                // character position, made a byte offset by `exec`
                let offset = match db.position() {
                    Some(ErrorPosition::Original(p)) => Some((*p as usize).saturating_sub(1)),
                    _ => None,
                };
                DbError::at(msg, offset)
            }
            None => DbError::new(e.to_string()),
        }
    }
}

pub struct Pg {
    client: Client,
    cursor: Option<u64>,
    /// The cursor's transaction was opened by us and ends with it.
    cursor_tx: bool,
    autocommit: bool,
    in_tx: bool,
    output: bool,
    notices: Arc<Mutex<Vec<String>>>,
}

pub fn connect(p: &ConnectParams) -> R<Connected> {
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = notices.clone();
    let mut cfg = if p.connect_string.trim().is_empty() {
        let mut c = Config::new();
        c.host(&p.host).port(p.port).dbname(&p.service).user(&p.user);
        c
    } else {
        p.connect_string.trim().parse::<Config>()?
    };
    if !p.password.is_empty() {
        cfg.password(&p.password);
    }
    cfg.application_name("Hematite").connect_timeout(Duration::from_secs(15)).notice_callback(move |n| {
        sink.lock().unwrap().push(format!("{}: {}", n.severity(), n.message()));
    });
    // a URI keeps its own sslmode; the form's setting decides otherwise
    if p.connect_string.trim().is_empty() {
        cfg.ssl_mode(if p.tls == Tls::Off { SslMode::Disable } else { SslMode::Require });
    }
    let tls = tls_connector(p.tls == Tls::Verify);
    let client = cfg.connect(tls.clone())?;
    let cancel = client.cancel_token();
    let mut pg = Pg { client, cursor: None, cursor_tx: false, autocommit: true, in_tx: false, output: true, notices };
    let banner = pg.query("SELECT version()", &[])?.text(0, 0).to_string();
    let schema = pg.query("SELECT current_schema()", &[])?.text(0, 0).to_string();
    Ok(Connected { db: Box::new(pg), cancel: Canceller::Pg(cancel, tls), banner, schema })
}

fn tls_connector(verify: bool) -> MakeRustlsConnect {
    // ring: no post-quantum key exchange, but no cmake/C++ toolchain (aws-lc) for the macOS build either
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions");
    let config = if verify {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(AnyCert(provider))).with_no_client_auth()
    };
    MakeRustlsConnect::new(config)
}

/// Accepts any server certificate but still checks the handshake signatures.
#[derive(Debug)]
struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn is_numeric(t: &Type) -> bool {
    matches!(*t, Type::INT2 | Type::INT4 | Type::INT8 | Type::NUMERIC | Type::FLOAT4 | Type::FLOAT8 | Type::OID | Type::MONEY)
}

impl Pg {
    fn simple(&mut self, sql: &str) -> R<(Vec<String>, Vec<Vec<Cell>>, u64)> {
        let mut names = Vec::new();
        let mut rows = Vec::new();
        let mut n = 0;
        for m in self.client.simple_query(sql)? {
            match m {
                SimpleQueryMessage::RowDescription(cols) => {
                    names = cols.iter().map(|c| c.name().to_string()).collect();
                }
                SimpleQueryMessage::Row(r) => {
                    if names.is_empty() {
                        names = r.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    rows.push((0..r.len()).map(|i| r.get(i).map(str::to_string)).collect());
                }
                SimpleQueryMessage::CommandComplete(c) => n = c,
                _ => {}
            }
        }
        Ok((names, rows, n))
    }

    fn close_cursor(&mut self) {
        if self.cursor.take().is_some() {
            let _ = self.client.batch_execute("CLOSE hematite_cursor");
            if self.cursor_tx {
                let _ = self.client.batch_execute("COMMIT");
                self.cursor_tx = false;
            }
        }
    }

    fn open_cursor(&mut self, sql: &str) -> R<()> {
        let own_tx = !self.in_tx;
        self.client.batch_execute(if own_tx { "BEGIN" } else { "SAVEPOINT hematite_cursor" })?;
        match self.client.batch_execute(&format!("DECLARE hematite_cursor NO SCROLL CURSOR FOR {sql}\n")) {
            Ok(()) => {
                self.cursor_tx = own_tx;
                Ok(())
            }
            Err(e) => {
                let _ = self.client.batch_execute(if own_tx { "ROLLBACK" } else { "ROLLBACK TO SAVEPOINT hematite_cursor" });
                Err(e.into())
            }
        }
    }

    fn begin(&mut self) -> R<()> {
        if !self.in_tx {
            self.client.batch_execute("BEGIN")?;
            self.in_tx = true;
        }
        Ok(())
    }

    /// Run `f` in the open transaction; if it fails, only its own changes are undone,
    /// as in Oracle and MySQL. PostgreSQL by itself gives up the whole transaction.
    fn alone<T>(&mut self, savepoint: &str, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        self.client.batch_execute(&format!("SAVEPOINT {savepoint}"))?;
        let r = f(self);
        let end = if r.is_ok() { "RELEASE" } else { "ROLLBACK TO" };
        let _ = self.client.batch_execute(&format!("{end} SAVEPOINT {savepoint}"));
        r
    }

    /// COMMIT of a transaction that PostgreSQL gave up rolls back, and reports no error.
    fn check_tx(&mut self) -> R<()> {
        if self.in_tx && self.client.batch_execute("SELECT 1").is_err() {
            self.client.batch_execute("ROLLBACK")?;
            self.in_tx = false;
            return Err(DbError::new("A statement in this transaction had failed, so PostgreSQL rolled all of it back."));
        }
        Ok(())
    }

    fn exec_inner(&mut self, sql: &str, fetch: usize) -> R<Outcome> {
        self.close_cursor();
        let mut words = sql::leading_words(sql, Dialect::Postgres, 2).into_iter();
        let (first, second) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
        if matches!(first.as_str(), "COMMIT" | "END") {
            self.check_tx()?;
        }
        match self.client.prepare(sql) {
            Ok(st) if !st.columns().is_empty() => {
                let cols: Vec<Col> = st
                    .columns()
                    .iter()
                    .map(|c| Col { name: c.name().to_string(), ty: c.type_().name().to_string(), numeric: is_numeric(c.type_()) })
                    .collect();
                if matches!(first.as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE") && self.open_cursor(sql).is_ok() {
                    let tag = next_tag();
                    self.cursor = Some(tag);
                    let (rows, more) = self.fetch(tag, fetch)?;
                    return Ok(Outcome::Rows { table: Table { cols, rows }, more, tag });
                }
                let (_, rows, _) = self.simple(sql)?;
                return Ok(Outcome::Rows { table: Table { cols, rows }, more: false, tag: 0 });
            }
            Ok(_) => {}
            // several commands in one string cannot be prepared; run them as they are
            Err(e) if e.as_db_error().is_some_and(|d| d.code().code() == "42601" && d.message().contains("multiple commands")) => {}
            Err(e) => return Err(e.into()),
        }
        let done = self.simple(sql);
        if matches!(first.as_str(), "COMMIT" | "END") {
            self.in_tx = false; // also when it failed
        }
        let (names, rows, n) = done?;
        match first.as_str() {
            "BEGIN" | "START" => self.in_tx = true,
            "ROLLBACK" if second == "TO" => {}
            "ROLLBACK" | "ABORT" => self.in_tx = false,
            _ => {}
        }
        if !names.is_empty() {
            let cols = names.into_iter().map(|name| Col { name, ty: String::new(), numeric: false }).collect();
            return Ok(Outcome::Rows { table: Table { cols, rows }, more: false, tag: 0 });
        }
        if let Some(verb) = sql::dml_verb(sql, Dialect::Postgres) {
            return Ok(Outcome::Count { n, verb });
        }
        Ok(Outcome::Done(sql::done_message(sql, Dialect::Postgres)))
    }

    fn oid_filter(obj: &ObjRef) -> &'static str {
        match obj.kind {
            ObjKind::Function | ObjKind::Procedure => {
                "p.proname || '(' || pg_get_function_identity_arguments(p.oid) || ')' = $2"
            }
            _ => "true",
        }
    }
}

impl Db for Pg {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    fn exec(&mut self, sql: &str, binds: &[(String, Option<String>)], fetch: usize) -> R<Outcome> {
        // values go in as literals: the cursor and simple-query paths take no parameters
        let inlined;
        let sql = if binds.is_empty() {
            sql
        } else {
            inlined = sql::inline_binds(sql, Dialect::Postgres, binds);
            &inlined
        };
        // savepoints of one's own would go with ours
        let first = sql::leading_words(sql, Dialect::Postgres, 1).pop().unwrap_or_default();
        let control = matches!(first.as_str(), "BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK" | "ABORT" | "SAVEPOINT" | "RELEASE");
        if !self.autocommit && first == "SAVEPOINT" {
            self.close_cursor();
            self.begin()?;
        }
        let r = if self.autocommit || control {
            self.exec_inner(sql, fetch.max(1))
        } else {
            self.close_cursor();
            self.begin()?;
            self.alone("hematite_stmt", |pg| pg.exec_inner(sql, fetch.max(1)))
        };
        r.map_err(|mut e| {
            e.offset = e.offset.map(|c| sql.char_indices().nth(c).map_or(sql.len(), |(b, _)| b));
            e
        })
    }

    fn try_exec(&mut self, sql: &str, binds: &[(String, Option<String>)], fetch: usize) -> R<Outcome> {
        if self.autocommit && !self.in_tx {
            return self.exec(sql, binds, fetch);
        }
        self.close_cursor();
        self.begin()?;
        self.alone("hematite_try", |pg| pg.exec(sql, binds, fetch))
    }

    fn fetch(&mut self, tag: u64, n: usize) -> R<(Vec<Vec<Cell>>, bool)> {
        if self.cursor != Some(tag) {
            return Err(DbError::cursor_gone());
        }
        match self.simple(&format!("FETCH {} FROM hematite_cursor", n.max(1))) {
            Ok((_, rows, _)) => {
                let more = rows.len() >= n.max(1);
                if !more {
                    self.close_cursor();
                }
                Ok((rows, more))
            }
            Err(e) => {
                self.cursor = None;
                if std::mem::take(&mut self.cursor_tx) {
                    let _ = self.client.batch_execute("ROLLBACK");
                }
                Err(e)
            }
        }
    }

    fn query(&mut self, sql: &str, params: &[&str]) -> R<Table> {
        // inline parameters as literals so every value comes back as text
        let mut text = String::with_capacity(sql.len());
        let mut last = 0;
        for t in sql::tokenize(sql, Dialect::Postgres) {
            if t.kind == Tok::Bind {
                let idx: usize = sql[t.start + 1..t.end].parse().unwrap_or(0);
                let v = params.get(idx.wrapping_sub(1)).ok_or_else(|| DbError::new("missing parameter"))?;
                text.push_str(&sql[last..t.start]);
                text.push_str(&sql::literal(v));
                last = t.end;
            }
        }
        text.push_str(&sql[last..]);
        let (names, rows, _) = self.simple(&text)?;
        let cols = names.into_iter().map(|name| Col { name, ty: String::new(), numeric: false }).collect();
        Ok(Table { cols, rows })
    }

    fn ping(&mut self, timeout: std::time::Duration) -> R<()> {
        Ok(self.client.is_valid(timeout)?)
    }

    fn commit(&mut self) -> R<()> {
        self.close_cursor();
        self.check_tx()?;
        self.in_tx = false; // also when it fails, over a deferred constraint for one
        Ok(self.client.batch_execute("COMMIT")?)
    }

    fn rollback(&mut self) -> R<()> {
        self.close_cursor();
        self.client.batch_execute("ROLLBACK")?;
        self.in_tx = false;
        Ok(())
    }

    fn set_autocommit(&mut self, on: bool) {
        self.autocommit = on;
    }

    fn set_output(&mut self, on: bool) -> R<()> {
        self.output = on;
        Ok(())
    }

    fn take_output(&mut self) -> R<Vec<String>> {
        let lines = std::mem::take(&mut *self.notices.lock().unwrap());
        Ok(if self.output { lines } else { Vec::new() })
    }

    fn explain(&mut self, sql: &str) -> R<Table> {
        let text = format!("EXPLAIN {sql}");
        let plan = if self.in_tx { self.alone("hematite_stmt", |pg| pg.simple(&text)) } else { self.simple(&text) };
        let (names, rows, _) = plan.map_err(|mut e| {
            e.offset = e.offset.and_then(|o| o.checked_sub("EXPLAIN ".len()));
            e
        })?;
        let cols = names.into_iter().map(|name| Col { name, ty: String::new(), numeric: false }).collect();
        Ok(Table { cols, rows })
    }

    fn autotrace(&mut self, sql: &str, binds: &[(String, Option<String>)]) -> R<Table> {
        // through exec, so manual-commit mode wraps DML in the open transaction
        match self.exec(&format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"), binds, 100_000)? {
            Outcome::Rows { table, .. } => Ok(table),
            _ => Ok(Table::default()),
        }
    }

    fn schemas(&mut self) -> R<Vec<String>> {
        Ok(self
            .query("SELECT nspname FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema' ORDER BY 1", &[])?
            .first_col())
    }

    fn objects(&mut self, schema: &str, kind: ObjKind) -> R<Vec<(String, bool)>> {
        let rel = |kinds: &str| {
            format!(
                "SELECT c.relname, 't' FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ({kinds}) ORDER BY 1"
            )
        };
        let q = match kind {
            ObjKind::Table => rel("'r', 'p', 'f'"),
            ObjKind::View => rel("'v'"),
            ObjKind::MView => rel("'m'"),
            ObjKind::Sequence => rel("'S'"),
            ObjKind::Index => "SELECT c.relname, CASE WHEN i.indisvalid THEN 't' ELSE 'f' END FROM pg_index i \
                 JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 ORDER BY 1"
                .into(),
            ObjKind::Function | ObjKind::Procedure => format!(
                "SELECT p.proname || '(' || pg_get_function_identity_arguments(p.oid) || ')', 't' FROM pg_proc p \
                 JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = $1 AND p.prokind = '{}' ORDER BY 1",
                if kind == ObjKind::Function { "f" } else { "p" }
            ),
            ObjKind::Trigger => "SELECT t.tgname || ' ON ' || c.relname, CASE WHEN t.tgenabled = 'D' THEN 'f' ELSE 't' END \
                 FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND NOT t.tgisinternal ORDER BY 1"
                .into(),
            ObjKind::Type => "SELECT t.typname, 't' FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                 WHERE n.nspname = $1 AND t.typtype IN ('c', 'e', 'd', 'r', 'm') AND t.typname !~ '^_' \
                 AND (t.typrelid = 0 OR (SELECT relkind FROM pg_class WHERE oid = t.typrelid) = 'c') ORDER BY 1"
                .into(),
            _ => return Ok(Vec::new()),
        };
        let t = self.query(&q, &[schema])?;
        Ok((0..t.rows.len()).map(|r| (t.text(r, 0).to_string(), t.text(r, 1) == "t")).collect())
    }

    fn info(&mut self, obj: &ObjRef, tab: InfoTab) -> R<Table> {
        let (s, n) = (obj.schema.as_str(), obj.name.as_str());
        match tab {
            InfoTab::Columns => self.query(
                "SELECT a.attname AS \"Column\", format_type(a.atttypid, a.atttypmod) AS \"Type\", \
                 CASE WHEN a.attnotnull THEN 'N' ELSE 'Y' END AS \"Nullable\", pg_get_expr(d.adbin, d.adrelid) AS \"Default\", \
                 CASE WHEN EXISTS (SELECT 1 FROM pg_constraint k WHERE k.conrelid = c.oid AND k.contype = 'p' \
                   AND a.attnum = ANY(k.conkey)) THEN 'PK' END AS \"Key\", a.attnum AS \"#\", \
                 col_description(c.oid, a.attnum) AS \"Comment\" \
                 FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                &[s, n],
            ),
            InfoTab::Constraints => self.query(
                "SELECT k.conname AS \"Name\", CASE k.contype WHEN 'p' THEN 'Primary key' WHEN 'u' THEN 'Unique' \
                 WHEN 'f' THEN 'Foreign key' WHEN 'c' THEN 'Check' WHEN 'x' THEN 'Exclusion' ELSE k.contype::text END AS \"Type\", \
                 pg_get_constraintdef(k.oid, true) AS \"Definition\" FROM pg_constraint k \
                 JOIN pg_class c ON c.oid = k.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 ORDER BY 2, 1",
                &[s, n],
            ),
            InfoTab::Indexes => self.query(
                "SELECT indexname AS \"Name\", indexdef AS \"Definition\" FROM pg_indexes \
                 WHERE schemaname = $1 AND tablename = $2 ORDER BY 1",
                &[s, n],
            ),
            InfoTab::Triggers => self.query(
                "SELECT t.tgname AS \"Name\", pg_get_triggerdef(t.oid, true) AS \"Definition\", \
                 CASE t.tgenabled WHEN 'D' THEN 'DISABLED' ELSE 'ENABLED' END AS \"Status\" FROM pg_trigger t \
                 JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 AND NOT t.tgisinternal ORDER BY 1",
                &[s, n],
            ),
            InfoTab::Grants => self.query(
                "SELECT grantee AS \"Grantee\", privilege_type AS \"Privilege\", is_grantable AS \"Grantable\", \
                 grantor AS \"Grantor\" FROM information_schema.role_table_grants \
                 WHERE table_schema = $1 AND table_name = $2 ORDER BY 1, 2",
                &[s, n],
            ),
            InfoTab::Details => {
                let q = match obj.kind {
                    ObjKind::Sequence => "SELECT * FROM pg_sequences WHERE schemaname = $1 AND sequencename = $2".to_string(),
                    ObjKind::Index => "SELECT * FROM pg_indexes WHERE schemaname = $1 AND indexname = $2".to_string(),
                    ObjKind::Function | ObjKind::Procedure => format!(
                        "SELECT p.proname AS name, pg_get_function_arguments(p.oid) AS arguments, \
                         pg_get_function_result(p.oid) AS returns, l.lanname AS language, p.provolatile AS volatility, \
                         pg_get_userbyid(p.proowner) AS owner, obj_description(p.oid, 'pg_proc') AS comment \
                         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace JOIN pg_language l ON l.oid = p.prolang \
                         WHERE n.nspname = $1 AND {}",
                        Self::oid_filter(obj)
                    ),
                    ObjKind::Trigger => "SELECT t.tgname AS name, c.relname AS table_name, pg_get_triggerdef(t.oid, true) AS definition \
                         FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND t.tgname || ' ON ' || c.relname = $2"
                        .to_string(),
                    ObjKind::Type => "SELECT t.typname AS name, t.typtype AS kind, pg_get_userbyid(t.typowner) AS owner, \
                         obj_description(t.oid, 'pg_type') AS comment FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                         WHERE n.nspname = $1 AND t.typname = $2"
                        .to_string(),
                    _ => "SELECT c.relname AS name, pg_get_userbyid(c.relowner) AS owner, c.relkind AS kind, \
                         c.reltuples::bigint AS estimated_rows, pg_size_pretty(pg_total_relation_size(c.oid)) AS total_size, \
                         c.relhasindex AS has_indexes, obj_description(c.oid, 'pg_class') AS comment \
                         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relname = $2"
                        .to_string(),
                };
                Ok(transpose(self.query(&q, &[s, n])?))
            }
            InfoTab::Dependencies | InfoTab::Errors => Ok(Table::default()),
        }
    }

    fn ddl(&mut self, obj: &ObjRef) -> R<String> {
        let (s, n) = (obj.schema.as_str(), obj.name.as_str());
        let q = sql::qualified(s, n, Dialect::Postgres);
        let one = |pg: &mut Pg, sql: &str, params: &[&str]| -> R<String> { Ok(pg.query(sql, params)?.text(0, 0).to_string()) };
        let out = match obj.kind {
            ObjKind::Table => {
                let cols = self.info(obj, InfoTab::Columns)?;
                // read as JSON: old servers do not have these columns
                let special = self.query(
                    "SELECT to_jsonb(a)->>'attidentity', to_jsonb(a)->>'attgenerated' FROM pg_attribute a \
                     JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                    &[s, n],
                )?;
                let mut lines: Vec<String> = (0..cols.rows.len())
                    .map(|r| {
                        let mut l = format!("  {} {}", sql::ident(cols.text(r, 0), Dialect::Postgres), cols.text(r, 1));
                        let identity = match special.text(r, 0) {
                            "a" => " GENERATED ALWAYS AS IDENTITY",
                            "d" => " GENERATED BY DEFAULT AS IDENTITY",
                            _ => "",
                        };
                        if cols.text(r, 2) == "N" {
                            l.push_str(" NOT NULL");
                        }
                        l.push_str(identity);
                        match (special.text(r, 1), cols.text(r, 3)) {
                            (_, "") => {}
                            ("s", e) => l.push_str(&format!(" GENERATED ALWAYS AS ({e}) STORED")),
                            ("v", e) => l.push_str(&format!(" GENERATED ALWAYS AS ({e}) VIRTUAL")),
                            (_, e) => l.push_str(&format!(" DEFAULT {e}")),
                        }
                        l
                    })
                    .collect();
                let cons = self.info(obj, InfoTab::Constraints)?;
                for r in 0..cons.rows.len() {
                    lines.push(format!("  CONSTRAINT {} {}", sql::ident(cons.text(r, 0), Dialect::Postgres), cons.text(r, 2)));
                }
                let mut out = format!("CREATE TABLE {q} (\n{}\n);", lines.join(",\n"));
                let idx = self.query(
                    "SELECT indexdef || ';' FROM pg_indexes i WHERE schemaname = $1 AND tablename = $2 \
                     AND NOT EXISTS (SELECT 1 FROM pg_constraint k JOIN pg_namespace m ON m.oid = k.connamespace \
                       WHERE m.nspname = i.schemaname AND k.conname = i.indexname) ORDER BY 1",
                    &[s, n],
                )?;
                for line in idx.first_col() {
                    out.push_str(&format!("\n\n{line}"));
                }
                for r in 0..cols.rows.len() {
                    if !cols.text(r, 6).is_empty() {
                        out.push_str(&format!(
                            "\n\nCOMMENT ON COLUMN {q}.{} IS {};",
                            sql::ident(cols.text(r, 0), Dialect::Postgres),
                            sql::literal(cols.text(r, 6))
                        ));
                    }
                }
                out
            }
            ObjKind::View | ObjKind::MView => {
                let def = one(
                    self,
                    "SELECT pg_get_viewdef(c.oid, true) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND c.relname = $2",
                    &[s, n],
                )?;
                let kw = if obj.kind == ObjKind::View { "CREATE OR REPLACE VIEW" } else { "CREATE MATERIALIZED VIEW" };
                format!("{kw} {q} AS\n{}", def.trim())
            }
            ObjKind::Index => one(self, "SELECT indexdef || ';' FROM pg_indexes WHERE schemaname = $1 AND indexname = $2", &[s, n])?,
            ObjKind::Sequence => {
                let t = self.query(
                    "SELECT data_type, start_value, increment_by, min_value, max_value, cache_size, cycle \
                     FROM pg_sequences WHERE schemaname = $1 AND sequencename = $2",
                    &[s, n],
                )?;
                format!(
                    "CREATE SEQUENCE {q} AS {} START {} INCREMENT {} MINVALUE {} MAXVALUE {} CACHE {}{};",
                    t.text(0, 0),
                    t.text(0, 1),
                    t.text(0, 2),
                    t.text(0, 3),
                    t.text(0, 4),
                    t.text(0, 5),
                    if t.text(0, 6) == "t" { " CYCLE" } else { "" }
                )
            }
            ObjKind::Function | ObjKind::Procedure => one(
                self,
                &format!(
                    "SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                     WHERE n.nspname = $1 AND {}",
                    Self::oid_filter(obj)
                ),
                &[s, n],
            )?,
            ObjKind::Trigger => one(
                self,
                "SELECT pg_get_triggerdef(t.oid, true) || ';' FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND t.tgname || ' ON ' || c.relname = $2",
                &[s, n],
            )?,
            ObjKind::Type => one(
                self,
                "SELECT CASE t.typtype \
                   WHEN 'e' THEN 'CREATE TYPE ' || $3 || ' AS ENUM (' || (SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid) || ');' \
                   WHEN 'c' THEN 'CREATE TYPE ' || $3 || ' AS (' || (SELECT string_agg(quote_ident(a.attname) || ' ' || format_type(a.atttypid, a.atttypmod), ', ' ORDER BY a.attnum) FROM pg_attribute a WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped) || ');' \
                   WHEN 'd' THEN 'CREATE DOMAIN ' || $3 || ' AS ' || format_type(t.typbasetype, t.typtypmod) || COALESCE(' DEFAULT ' || t.typdefault, '') || CASE WHEN t.typnotnull THEN ' NOT NULL' ELSE '' END || ';' \
                   ELSE '-- ' || $3 || ': type kind ' || t.typtype || ' has no generated DDL' END \
                 FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname = $1 AND t.typname = $2",
                &[s, n, &q],
            )?,
            _ => String::new(),
        };
        Ok(out)
    }

    fn source(&mut self, obj: &ObjRef, _body: bool) -> R<String> {
        self.ddl(obj)
    }

    fn completion_names(&mut self) -> R<Vec<String>> {
        Ok(self
            .query(
                "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = ANY(current_schemas(false)) AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
                 UNION SELECT p.proname FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = ANY(current_schemas(false)) ORDER BY 1",
                &[],
            )?
            .first_col())
    }
}
