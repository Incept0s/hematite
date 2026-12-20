//! Oracle backend on ODPI-C (the `oracle` crate), loaded from Instant Client.

use super::*;
use crate::sql::{self, Dialect};
use ::oracle as ora;
use ora::sql_type::{OracleType, RefCursor, ToSql};
use ora::{Connection, Connector, Privilege, ResultSet, Row, SqlValue};
use std::sync::Arc;

impl From<ora::Error> for DbError {
    fn from(e: ora::Error) -> Self {
        let offset = e.db_error().map(|d| d.offset() as usize).filter(|o| *o > 0);
        DbError::at(e.to_string().trim_start_matches("OCI Error: ").to_string(), offset)
    }
}

/// Load the Oracle client library once; later calls are cheap.
pub fn init_client() -> R<()> {
    let mut p = ora::InitParams::new();
    if let Some(dir) = crate::store::instant_client_dir() {
        p.oracle_client_lib_dir(dir)?;
    }
    let tns = crate::store::tns_admin();
    if !tns.trim().is_empty() {
        p.oracle_client_config_dir(tns.trim())?;
    }
    p.init().map(|_| ()).map_err(|e| DbError::new(format!("Oracle Instant Client not loaded: {e}")))
}

pub struct Ora {
    conn: Arc<Connection>,
    autocommit: bool,
    cursor: Option<(u64, ResultSet<'static, Row>)>,
    output: bool,
    ddl_ready: bool,
}

pub fn connect_string(p: &ConnectParams) -> String {
    if !p.connect_string.trim().is_empty() {
        p.connect_string.trim().to_string()
    } else if p.use_sid {
        // EXPIRE_TIME: a keepalive probe every minute, so firewalls and routers do not drop an idle connection
        format!(
            "(DESCRIPTION=(CONNECT_TIMEOUT=15)(EXPIRE_TIME=1)(ADDRESS=(PROTOCOL=TCP)(HOST={})(PORT={}))(CONNECT_DATA=(SID={})))",
            p.host, p.port, p.service
        )
    } else {
        format!("//{}:{}/{}?connect_timeout=15&expire_time=1", p.host, p.port, p.service)
    }
}

/// `alias = (DESCRIPTION=...)` entries of a tnsnames.ora, aliases upper-cased.
fn tns_entries(text: &str) -> Vec<(String, String)> {
    let text: String = text.lines().filter(|l| !l.trim_start().starts_with('#')).collect::<Vec<_>>().join("\n");
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(eq) = rest.find('=') {
        let names = rest[..eq].trim().to_uppercase();
        let body = &rest[eq + 1..];
        let Some(open) = body.find('(') else { break };
        let mut depth = 0;
        let mut end = body.len();
        for (i, c) in body[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let desc: String = body[open..end].split_whitespace().collect();
        for n in names.split(',') {
            out.push((n.trim().to_string(), desc.clone()));
        }
        rest = &body[end..];
    }
    out
}

/// Aliases a wallet's tnsnames.ora offers (Autonomous: `db_high`, `db_low`, ...).
pub fn wallet_aliases(dir: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("tnsnames.ora")).unwrap_or_default();
    tns_entries(&text).into_iter().map(|(n, _)| n.to_lowercase()).collect()
}

/// Point a connect string at a wallet: descriptors get MY_WALLET_DIRECTORY,
/// EZConnect gets `wallet_location`, a TNS alias is looked up in the wallet.
fn with_wallet(cs: &str, dir: &std::path::Path) -> Result<String, String> {
    let d = dir.display();
    if cs.starts_with('(') {
        let up = cs.to_uppercase();
        return Ok(match up.find("(SECURITY=") {
            Some(i) => format!("{}(MY_WALLET_DIRECTORY={d}){}", &cs[..i + 10], &cs[i + 10..]),
            None => match cs.rfind(')') {
                Some(i) => format!("{}(SECURITY=(MY_WALLET_DIRECTORY={d})){}", &cs[..i], &cs[i..]),
                None => cs.to_string(),
            },
        });
    }
    if cs.contains('/') || cs.contains(':') {
        let sep = if cs.contains('?') { '&' } else { '?' };
        return Ok(format!("{cs}{sep}wallet_location={d}"));
    }
    let text = std::fs::read_to_string(dir.join("tnsnames.ora")).map_err(|e| format!("{}: {e}", dir.join("tnsnames.ora").display()))?;
    let desc = tns_entries(&text)
        .into_iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(cs))
        .map(|(_, d)| d)
        .ok_or_else(|| format!("The wallet has no alias {cs}. It offers: {}", wallet_aliases(dir).join(", ")))?;
    with_wallet(&desc, dir)
}

pub fn connect(p: &ConnectParams) -> R<Connected> {
    init_client()?;
    let mut cs = connect_string(p);
    if !p.wallet.trim().is_empty() {
        let w = std::path::Path::new(p.wallet.trim());
        let dir = if w.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
            crate::store::unpack_wallet(w).map_err(DbError::new)?
        } else {
            w.to_path_buf()
        };
        cs = with_wallet(&cs, &dir).map_err(DbError::new)?;
    }
    let mut c = if p.external_auth {
        let mut c = Connector::new("", "", cs);
        c.external_auth(true);
        c
    } else {
        Connector::new(p.user.as_str(), p.password.as_str(), cs)
    };
    match p.role.as_str() {
        "SYSDBA" => {
            c.privilege(Privilege::Sysdba);
        }
        "SYSOPER" => {
            c.privilege(Privilege::Sysoper);
        }
        _ => {}
    }
    let conn = Arc::new(c.connect()?);
    let _ = conn.set_module("Hematite");
    let banner = conn.server_version().map(|(_, b)| b.lines().next().unwrap_or("").to_string()).unwrap_or_default();
    let schema = conn.query_row_as::<String>("SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual", &[])?;
    Ok(Connected {
        db: Box::new(Ora { conn: conn.clone(), autocommit: false, cursor: None, output: false, ddl_ready: false }),
        cancel: Canceller::Oracle(conn),
        banner,
        schema,
    })
}

fn cell(v: &SqlValue) -> Cell {
    if v.is_null().unwrap_or(false) {
        return None;
    }
    Some(v.get::<String>().unwrap_or_else(|_| v.to_string()))
}

fn cells(r: &Row) -> Vec<Cell> {
    r.sql_values().iter().map(cell).collect()
}

fn cols(rs: &ResultSet<'_, Row>) -> Vec<Col> {
    rs.column_info()
        .iter()
        .map(|c| Col {
            name: c.name().to_string(),
            ty: c.oracle_type().to_string(),
            numeric: matches!(
                c.oracle_type(),
                OracleType::Number(..)
                    | OracleType::Float(_)
                    | OracleType::BinaryFloat
                    | OracleType::BinaryDouble
                    | OracleType::Int64
                    | OracleType::UInt64
            ),
        })
        .collect()
}

fn take(rs: &mut ResultSet<'static, Row>, n: usize) -> R<(Vec<Vec<Cell>>, bool)> {
    let mut rows = Vec::with_capacity(n.min(1000));
    while rows.len() < n {
        match rs.next() {
            Some(r) => rows.push(cells(&r?)),
            None => return Ok((rows, false)),
        }
    }
    Ok((rows, true))
}

const ERRORS_SQL: &str = "SELECT line || '/' || position AS \"LINE/COL\", text AS \"ERROR\" FROM all_errors \
     WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND name = :2 AND type = :3 ORDER BY sequence";

const PLAN_SQL: &str = "SELECT LPAD(' ', 2 * (LEVEL - 1)) || operation || NVL2(options, ' ' || options, NULL) AS \"Operation\", \
     object_name AS \"Object\", cardinality AS \"Rows\", bytes AS \"Bytes\", cost AS \"Cost\", \
     access_predicates AS \"Access\", filter_predicates AS \"Filter\" \
     FROM plan_table START WITH id = 0 AND statement_id = :1 \
     CONNECT BY PRIOR id = parent_id AND statement_id = :2 ORDER SIBLINGS BY position";

impl Ora {
    fn one_string(&mut self, sql: &str, params: &[&str]) -> R<String> {
        let t = self.query(sql, params)?;
        Ok(t.text(0, 0).to_string())
    }
}

impl Db for Ora {
    fn dialect(&self) -> Dialect {
        Dialect::Oracle
    }

    fn exec(&mut self, sql: &str, binds: &[(String, Option<String>)], fetch: usize) -> R<Outcome> {
        self.cursor = None;
        let fetch = fetch.max(1);
        let mut stmt = self.conn.statement(sql).fetch_array_size(fetch.min(1000) as u32).build()?;
        let named: Vec<(&str, &dyn ToSql)> = binds.iter().map(|(n, v)| (n.as_str(), v as &dyn ToSql)).collect();
        if stmt.is_query() {
            let mut rs = stmt.into_result_set_named::<Row>(&named)?;
            let cols = cols(&rs);
            let (rows, more) = take(&mut rs, fetch)?;
            let tag = next_tag();
            if more {
                self.cursor = Some((tag, rs));
            }
            return Ok(Outcome::Rows { table: Table { cols, rows }, more, tag });
        }
        stmt.execute_named(&named)?;
        if self.autocommit && (stmt.is_dml() || stmt.is_plsql()) {
            self.conn.commit()?;
        }
        if let Some(verb) = sql::dml_verb(sql, Dialect::Oracle) {
            return Ok(Outcome::Count { n: stmt.row_count()?, verb });
        }
        let msg = sql::done_message(sql, Dialect::Oracle);
        if let Some((kind, schema, name)) = sql::plsql_object(sql) {
            let errs = self.query(ERRORS_SQL, &[schema.as_deref().unwrap_or(""), &name, &kind])?;
            if !errs.rows.is_empty() {
                let mut out = format!("{} with errors.\n\nLINE/COL  ERROR\n", msg.trim_end_matches('.'));
                for r in 0..errs.rows.len() {
                    out.push_str(&format!("{:<9} {}\n", errs.text(r, 0), errs.text(r, 1)));
                }
                return Ok(Outcome::Done(out.trim_end().to_string()));
            }
        }
        Ok(Outcome::Done(msg))
    }

    fn fetch(&mut self, tag: u64, n: usize) -> R<(Vec<Vec<Cell>>, bool)> {
        let Some((t, rs)) = self.cursor.as_mut() else { return Err(DbError::cursor_gone()) };
        if *t != tag {
            return Err(DbError::cursor_gone());
        }
        let r = take(rs, n.max(1));
        if !matches!(r, Ok((_, true))) {
            self.cursor = None;
        }
        r
    }

    fn describe(&mut self, target: &str) -> R<Table> {
        // what SQL*Plus DESC shows, read from the cursor: one round trip instead of the slow ALL_* views
        let rs = self.conn.query(&format!("SELECT * FROM {target} WHERE 1 = 0"), &[])?;
        let rows = rs
            .column_info()
            .iter()
            .map(|c| vec![Some(c.name().to_string()), Some(c.oracle_type().to_string()), Some(if c.nullable() { "Y" } else { "N" }.into())])
            .collect();
        Ok(Table { cols: Vec::new(), rows })
    }

    fn query(&mut self, sql: &str, params: &[&str]) -> R<Table> {
        let ps: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();
        let rs = self.conn.query(sql, &ps)?;
        let cols = cols(&rs);
        let mut rows = Vec::new();
        for r in rs {
            rows.push(cells(&r?));
        }
        Ok(Table { cols, rows })
    }

    fn commit(&mut self) -> R<()> {
        Ok(self.conn.commit()?)
    }

    fn ping(&mut self, timeout: std::time::Duration) -> R<()> {
        self.conn.set_call_timeout(Some(timeout))?;
        let r = self.conn.ping();
        let _ = self.conn.set_call_timeout(None);
        Ok(r?)
    }

    fn rollback(&mut self) -> R<()> {
        Ok(self.conn.rollback()?)
    }

    fn set_autocommit(&mut self, on: bool) {
        self.autocommit = on;
    }

    fn set_output(&mut self, on: bool) -> R<()> {
        let sql = if on { "BEGIN DBMS_OUTPUT.ENABLE(NULL); END;" } else { "BEGIN DBMS_OUTPUT.DISABLE; END;" };
        self.conn.execute(sql, &[])?;
        self.output = on;
        Ok(())
    }

    fn take_output(&mut self) -> R<Vec<String>> {
        if !self.output {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .statement(
                "DECLARE l DBMSOUTPUT_LINESARRAY; n INTEGER := 100000; BEGIN DBMS_OUTPUT.GET_LINES(l, n); \
                 OPEN :1 FOR SELECT column_value FROM TABLE(l) WHERE ROWNUM <= n; END;",
            )
            .build()?;
        stmt.execute(&[&OracleType::RefCursor])?;
        let mut cur: RefCursor = stmt.bind_value(1)?;
        let mut lines = Vec::new();
        for r in cur.query()? {
            lines.push(r?.get::<_, Option<String>>(0)?.unwrap_or_default());
        }
        Ok(lines)
    }

    fn explain(&mut self, sql: &str) -> R<Table> {
        let id = format!("HEMATITE_{}", next_tag());
        let prefix = format!("EXPLAIN PLAN SET STATEMENT_ID = '{id}' FOR ");
        self.conn.execute(&format!("{prefix}{sql}"), &[]).map_err(|e| {
            let mut e = DbError::from(e);
            e.offset = e.offset.and_then(|o| o.checked_sub(prefix.len()));
            e
        })?;
        self.query(PLAN_SQL, &[&id, &id])
    }

    fn autotrace(&mut self, sql: &str, binds: &[(String, Option<String>)]) -> R<Table> {
        // prev_sql_id read inside the statistics query is the statement just run
        const STATS: &str = "SELECT n.name, s.value, (SELECT prev_sql_id || ' ' || prev_child_number FROM v$session \
             WHERE sid = SYS_CONTEXT('USERENV', 'SID')) AS prev FROM v$mystat s JOIN v$statname n ON n.statistic# = s.statistic# \
             WHERE n.name IN ('recursive calls', 'db block gets', 'consistent gets', 'physical reads', 'redo size', \
             'bytes sent via SQL*Net to client', 'bytes received via SQL*Net from client', 'SQL*Net roundtrips to/from client', \
             'sorts (memory)', 'sorts (disk)') ORDER BY n.statistic#";
        let hint = |e: DbError| match e.msg.contains("ORA-00942") {
            true => DbError::new(format!(
                "{}\nAutotrace needs SELECT_CATALOG_ROLE, or SELECT on V$MYSTAT, V$STATNAME, V$SESSION and V$SQL_PLAN_STATISTICS_ALL.",
                e.msg
            )),
            false => e,
        };
        self.conn.execute("ALTER SESSION SET statistics_level = ALL", &[])?;
        let mut run = || -> R<Table> {
            let before = self.query(STATS, &[]).map_err(hint)?;
            let t0 = std::time::Instant::now();
            let rows = drain(self, sql, binds)?;
            let ms = t0.elapsed().as_millis();
            let after = self.query(STATS, &[]).map_err(hint)?;
            let prev = after.text(0, 2).to_string();
            let (id, child) = prev.split_once(' ').unwrap_or((prev.as_str(), "0"));
            let plan = self.query("SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY_CURSOR(:1, :2, 'ALLSTATS LAST'))", &[id, child]).map_err(hint)?;
            let mut out = lines("Autotrace", &plan.first_col().join("\n"));
            out.cols.push(Col { name: "Value".into(), ty: String::new(), numeric: true });
            for r in &mut out.rows {
                r.push(None);
            }
            out.rows.push(vec![None, None]);
            out.rows.push(vec![Some("Statistics".into()), None]);
            out.rows.push(vec![Some("rows processed".into()), Some(rows.to_string())]);
            out.rows.push(vec![Some("elapsed ms".into()), Some(ms.to_string())]);
            for r in 0..after.rows.len() {
                let name = after.text(r, 0);
                let was = (0..before.rows.len()).find(|&b| before.text(b, 0) == name).and_then(|b| before.text(b, 1).parse::<i64>().ok()).unwrap_or(0);
                let now = after.text(r, 1).parse::<i64>().unwrap_or(0);
                out.rows.push(vec![Some(name.to_string()), Some((now - was).to_string())]);
            }
            Ok(out)
        };
        let r = run();
        let _ = self.conn.execute("ALTER SESSION SET statistics_level = TYPICAL", &[]);
        r
    }

    fn schemas(&mut self) -> R<Vec<String>> {
        Ok(self.query("SELECT username FROM all_users ORDER BY username", &[])?.first_col())
    }

    fn objects(&mut self, schema: &str, kind: ObjKind) -> R<Vec<(String, bool)>> {
        let t = if kind == ObjKind::DbLink {
            self.query("SELECT db_link, 'VALID' FROM all_db_links WHERE owner = :1 ORDER BY 1", &[schema])?
        } else {
            self.query(
                "SELECT object_name, status FROM all_objects WHERE owner = :1 AND object_type = :2 \
                 AND object_name NOT LIKE 'BIN$%' ORDER BY object_name",
                &[schema, kind.oracle()],
            )?
        };
        Ok((0..t.rows.len()).map(|r| (t.text(r, 0).to_string(), t.text(r, 1) == "VALID")).collect())
    }

    fn info(&mut self, obj: &ObjRef, tab: InfoTab) -> R<Table> {
        let (s, n) = (obj.schema.as_str(), obj.name.as_str());
        match tab {
            InfoTab::Columns => self.query(COLUMNS_SQL, &[s, n]),
            InfoTab::Constraints => self.query(CONSTRAINTS_SQL, &[s, n]),
            InfoTab::Indexes => self.query(INDEXES_SQL, &[s, n]),
            InfoTab::Triggers => self.query(
                "SELECT trigger_name AS \"Name\", trigger_type AS \"Timing\", triggering_event AS \"Event\", \
                 status AS \"Status\" FROM all_triggers WHERE table_owner = :1 AND table_name = :2 ORDER BY 1",
                &[s, n],
            ),
            InfoTab::Grants => self.query(
                "SELECT grantee AS \"Grantee\", privilege AS \"Privilege\", grantable AS \"Grantable\", \
                 grantor AS \"Grantor\" FROM all_tab_privs WHERE table_schema = :1 AND table_name = :2 ORDER BY 1, 2",
                &[s, n],
            ),
            InfoTab::Dependencies => self.query(
                "SELECT 'Uses' AS \"Direction\", referenced_owner || '.' || referenced_name AS \"Object\", \
                 referenced_type AS \"Type\" FROM all_dependencies WHERE owner = :1 AND name = :2 \
                 AND referenced_owner NOT IN ('SYS', 'PUBLIC') \
                 UNION ALL SELECT 'Used by', owner || '.' || name, type FROM all_dependencies \
                 WHERE referenced_owner = :3 AND referenced_name = :4 ORDER BY 1, 2",
                &[s, n, s, n],
            ),
            InfoTab::Errors => self.query(
                "SELECT type AS \"Unit\", line AS \"Line\", position AS \"Col\", text AS \"Error\", \
                 attribute AS \"Kind\" FROM all_errors WHERE owner = :1 AND name = :2 ORDER BY type, sequence",
                &[s, n],
            ),
            InfoTab::Details => {
                let specific = match obj.kind {
                    ObjKind::Table => Some("SELECT * FROM all_tables WHERE owner = :1 AND table_name = :2"),
                    ObjKind::View => Some("SELECT * FROM all_views WHERE owner = :1 AND view_name = :2"),
                    ObjKind::MView => Some("SELECT * FROM all_mviews WHERE owner = :1 AND mview_name = :2"),
                    ObjKind::Index => Some("SELECT * FROM all_indexes WHERE owner = :1 AND index_name = :2"),
                    ObjKind::Sequence => {
                        Some("SELECT * FROM all_sequences WHERE sequence_owner = :1 AND sequence_name = :2")
                    }
                    ObjKind::Synonym => Some("SELECT * FROM all_synonyms WHERE owner = :1 AND synonym_name = :2"),
                    ObjKind::DbLink => Some("SELECT * FROM all_db_links WHERE owner = :1 AND db_link = :2"),
                    _ => None,
                };
                let mut out = Table::default();
                if let Some(q) = specific {
                    out = transpose(self.query(q, &[s, n])?);
                }
                if obj.kind != ObjKind::DbLink {
                    let objs = transpose(self.query(
                        "SELECT object_type, status, created, last_ddl_time, timestamp FROM all_objects \
                         WHERE owner = :1 AND object_name = :2 AND object_type = :3",
                        &[s, n, obj.kind.oracle()],
                    )?);
                    if out.cols.is_empty() {
                        out = objs;
                    } else {
                        out.rows.extend(objs.rows);
                    }
                }
                Ok(out)
            }
        }
    }

    fn ddl(&mut self, obj: &ObjRef) -> R<String> {
        if !self.ddl_ready {
            self.conn.execute(
                "BEGIN DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SQLTERMINATOR', TRUE); \
                 DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'PRETTY', TRUE); END;",
                &[],
            )?;
            self.ddl_ready = true;
        }
        let ty = match obj.kind {
            ObjKind::MView => "MATERIALIZED_VIEW",
            ObjKind::DbLink => "DB_LINK",
            k => k.oracle(),
        };
        let mut parts =
            vec![self.one_string("SELECT DBMS_METADATA.GET_DDL(:1, :2, :3) FROM dual", &[ty, &obj.name, &obj.schema])?];
        if matches!(obj.kind, ObjKind::Table | ObjKind::MView) {
            for dep in ["COMMENT", "INDEX", "TRIGGER"] {
                // ORA-31608 just means there is nothing of that kind
                if let Ok(s) = self.one_string(
                    "SELECT DBMS_METADATA.GET_DEPENDENT_DDL(:1, :2, :3) FROM dual",
                    &[dep, &obj.name, &obj.schema],
                ) {
                    parts.push(s);
                }
            }
        }
        Ok(parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n"))
    }

    fn source(&mut self, obj: &ObjRef, body: bool) -> R<String> {
        let ty = if body { format!("{} BODY", obj.kind.oracle()) } else { obj.kind.oracle().to_string() };
        let t = self.query(
            "SELECT text FROM all_source WHERE owner = :1 AND name = :2 AND type = :3 ORDER BY line",
            &[&obj.schema, &obj.name, &ty],
        )?;
        let text: String = t.rows.iter().map(|r| r[0].as_deref().unwrap_or("")).collect();
        if text.trim().is_empty() {
            return Ok(String::new());
        }
        Ok(format!("CREATE OR REPLACE {}\n/\n", text.trim_end()))
    }

    fn completion_names(&mut self) -> R<Vec<String>> {
        let mut v = self
            .query(
                "SELECT object_name FROM all_objects WHERE owner = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') \
                 AND object_type IN ('TABLE', 'VIEW', 'SYNONYM', 'MATERIALIZED VIEW', 'SEQUENCE', 'PACKAGE', \
                 'PROCEDURE', 'FUNCTION') ORDER BY 1",
                &[],
            )?
            .first_col();
        v.push("DUAL".into());
        Ok(v)
    }
}

/// One-row result as (Property, Value) rows.
pub fn transpose(t: Table) -> Table {
    let Some(row) = t.rows.into_iter().next() else { return Table::default() };
    Table {
        cols: vec![
            Col { name: "Property".into(), ty: String::new(), numeric: false },
            Col { name: "Value".into(), ty: String::new(), numeric: false },
        ],
        rows: t.cols.into_iter().zip(row).map(|(c, v)| vec![Some(c.name), v]).collect(),
    }
}

const COLUMNS_SQL: &str = "SELECT c.column_name AS \"Column\", \
  c.data_type || CASE \
    WHEN c.data_type IN ('VARCHAR2', 'NVARCHAR2', 'CHAR', 'NCHAR') THEN '(' || c.char_length || DECODE(c.char_used, 'C', ' CHAR', '') || ')' \
    WHEN c.data_type = 'RAW' THEN '(' || c.data_length || ')' \
    WHEN c.data_type = 'NUMBER' AND c.data_precision IS NOT NULL THEN '(' || c.data_precision || DECODE(c.data_scale, 0, '', ',' || c.data_scale) || ')' \
    WHEN c.data_type = 'NUMBER' AND c.data_scale = 0 THEN '(*,0)' END AS \"Type\", \
  c.nullable AS \"Nullable\", c.data_default AS \"Default\", \
  (SELECT 'PK' FROM all_cons_columns k JOIN all_constraints p ON p.owner = k.owner AND p.constraint_name = k.constraint_name \
    WHERE p.constraint_type = 'P' AND k.owner = c.owner AND k.table_name = c.table_name AND k.column_name = c.column_name AND ROWNUM = 1) AS \"Key\", \
  c.column_id AS \"#\", m.comments AS \"Comment\" \
  FROM all_tab_columns c LEFT JOIN all_col_comments m ON m.owner = c.owner AND m.table_name = c.table_name AND m.column_name = c.column_name \
  WHERE c.owner = :1 AND c.table_name = :2 ORDER BY c.column_id";

const CONSTRAINTS_SQL: &str = "SELECT c.constraint_name AS \"Name\", \
  DECODE(c.constraint_type, 'P', 'Primary key', 'U', 'Unique', 'R', 'Foreign key', 'C', 'Check', 'V', 'View check', 'O', 'Read only', c.constraint_type) AS \"Type\", \
  (SELECT LISTAGG(k.column_name, ', ') WITHIN GROUP (ORDER BY k.position) FROM all_cons_columns k WHERE k.owner = c.owner AND k.constraint_name = c.constraint_name) AS \"Columns\", \
  (SELECT r.owner || '.' || r.table_name FROM all_constraints r WHERE r.owner = c.r_owner AND r.constraint_name = c.r_constraint_name) AS \"References\", \
  c.search_condition AS \"Condition\", c.delete_rule AS \"On delete\", c.status AS \"Status\" \
  FROM all_constraints c WHERE c.owner = :1 AND c.table_name = :2 \
  ORDER BY DECODE(c.constraint_type, 'P', 1, 'U', 2, 'R', 3, 4), c.constraint_name";

const INDEXES_SQL: &str = "SELECT i.index_name AS \"Name\", i.uniqueness AS \"Uniqueness\", i.index_type AS \"Type\", \
  (SELECT LISTAGG(k.column_name || DECODE(k.descend, 'DESC', ' DESC'), ', ') WITHIN GROUP (ORDER BY k.column_position) \
   FROM all_ind_columns k WHERE k.index_owner = i.owner AND k.index_name = i.index_name) AS \"Columns\", \
  i.status AS \"Status\", i.tablespace_name AS \"Tablespace\" \
  FROM all_indexes i WHERE i.table_owner = :1 AND i.table_name = :2 ORDER BY i.index_name";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallets() {
        let dir = std::env::temp_dir().join(format!("hematite-wallet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("tnsnames.ora"),
            "# cloud wallet\ndb_high = (description= (retry_count=20)(address=(protocol=tcps)(port=1522)(host=adb.example.com))\n  (connect_data=(service_name=x_high.adb.oraclecloud.com))(security=(ssl_server_dn_match=yes)))\n\ndb_low, db_tp = (description=(address=(protocol=tcps)(port=1522)(host=h))(connect_data=(service_name=low)))\n",
        )
        .unwrap();
        assert_eq!(wallet_aliases(&dir), ["db_high", "db_low", "db_tp"]);
        let d = dir.display();
        let high = with_wallet("DB_HIGH", &dir).unwrap();
        assert!(high.contains(&format!("(security=(MY_WALLET_DIRECTORY={d})(ssl_server_dn_match=yes))")), "{high}");
        let low = with_wallet("db_tp", &dir).unwrap();
        assert!(low.ends_with(&format!("(service_name=low))(SECURITY=(MY_WALLET_DIRECTORY={d})))")), "{low}");
        assert_eq!(with_wallet("tcps://h:1522/svc", &dir).unwrap(), format!("tcps://h:1522/svc?wallet_location={d}"));
        assert!(with_wallet("nope", &dir).unwrap_err().contains("db_high"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
