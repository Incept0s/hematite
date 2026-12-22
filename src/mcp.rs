//! `hematite mcp`: a Model Context Protocol server on stdin/stdout, so AI
//! tools (Claude Code, Claude Desktop, Copilot) can look at the databases
//! saved in Hematite. Queries run read-only and are rolled back.

use crate::db::{self, Db, InfoTab, ObjKind, ObjRef, Outcome};
use crate::export::{self, Format};
use crate::sql::{self, Dialect};
use crate::store::{self, Store};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Write};

const MAX_ROWS: usize = 200;

struct Server {
    store: Store,
    open: HashMap<String, Box<dyn Db>>,
}

fn tools() -> Value {
    let conn = json!({"type": "string", "description": "Connection name as shown in Hematite"});
    json!([
        {"name": "list_connections", "description": "Database connections saved in Hematite (Oracle, PostgreSQL, MySQL).",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "list_schemas", "description": "Schemas (users, databases) of a connection.",
         "inputSchema": {"type": "object", "properties": {"connection": conn}, "required": ["connection"]}},
        {"name": "list_objects", "description": "Tables, views, procedures and other objects of a schema.",
         "inputSchema": {"type": "object", "properties": {"connection": conn, "schema": {"type": "string"},
            "kind": {"type": "string", "enum": ["table", "view", "materialized view", "index", "sequence", "procedure", "function", "package", "trigger", "type"]}},
            "required": ["connection", "schema", "kind"]}},
        {"name": "describe", "description": "Columns, constraints, indexes and DDL of a table or view; source of code objects.",
         "inputSchema": {"type": "object", "properties": {"connection": conn, "schema": {"type": "string"}, "name": {"type": "string"},
            "kind": {"type": "string", "description": "table (default), view, procedure, function, package, trigger"}},
            "required": ["connection", "schema", "name"]}},
        {"name": "query", "description": "Run one read-only SQL query (SELECT, WITH, SHOW, EXPLAIN) and return up to 200 rows as a Markdown table. Writes are refused.",
         "inputSchema": {"type": "object", "properties": {"connection": conn, "sql": {"type": "string"}}, "required": ["connection", "sql"]}},
        {"name": "explain", "description": "Execution plan of one read-only SQL query, without running it.",
         "inputSchema": {"type": "object", "properties": {"connection": conn, "sql": {"type": "string"}}, "required": ["connection", "sql"]}}
    ])
}

fn kind(s: &str) -> Option<ObjKind> {
    Some(match s.to_lowercase().as_str() {
        "table" | "tables" => ObjKind::Table,
        "view" | "views" => ObjKind::View,
        "materialized view" => ObjKind::MView,
        "index" => ObjKind::Index,
        "sequence" => ObjKind::Sequence,
        "procedure" => ObjKind::Procedure,
        "function" => ObjKind::Function,
        "package" => ObjKind::Package,
        "trigger" => ObjKind::Trigger,
        "type" => ObjKind::Type,
        _ => return None,
    })
}

/// Only statements that read: the read-only transaction is the real guard,
/// this gives a clear message first.
fn read_only(stmt: &str, d: Dialect) -> bool {
    let words = sql::leading_words(stmt, d, 1);
    matches!(words.first().map(String::as_str), Some("SELECT" | "WITH" | "SHOW" | "EXPLAIN" | "DESC" | "DESCRIBE" | "VALUES" | "TABLE"))
        && sql::split(stmt, d).len() <= 1
}

/// Run `f`, which executes a statement or only plans it, on a single one that only reads.
fn reading<T>(db: &mut dyn Db, sql: &str, plan: bool, f: impl FnOnce(&mut dyn Db, &str) -> db::R<T>) -> Result<T, String> {
    let d = db.dialect();
    let stmt = sql.trim().trim_end_matches(';');
    if !read_only(stmt, d) {
        return Err("Only a single read-only statement (SELECT, WITH, SHOW, EXPLAIN) is allowed.".into());
    }
    // the database refuses writes inside a read-only transaction, even from functions
    let begin = match d {
        // EXPLAIN PLAN never runs the statement, and has to write to PLAN_TABLE
        Dialect::Oracle if plan => "",
        Dialect::Oracle => "SET TRANSACTION READ ONLY",
        Dialect::Postgres => "BEGIN TRANSACTION READ ONLY",
        Dialect::MySql => "START TRANSACTION READ ONLY",
    };
    if !begin.is_empty() {
        db.exec(begin, &[], 1).map_err(|e| e.msg)?;
    }
    let r = f(db, stmt);
    let _ = db.rollback();
    r.map_err(|e| e.msg)
}

fn table_md(t: &db::Table) -> String {
    let rows: Vec<Vec<db::Cell>> =
        t.rows.iter().map(|r| r.iter().map(|c| c.as_ref().map(|v| if v.chars().count() > 300 { format!("{}…", v.chars().take(300).collect::<String>()) } else { v.clone() })).collect()).collect();
    export::render(Format::Markdown, &t.cols, rows.iter().map(|r| r.as_slice()), "", Dialect::Oracle, true)
}

impl Server {
    fn db(&mut self, name: &str) -> Result<&mut Box<dyn Db>, String> {
        let cfg = self.store.conns.iter().find(|c| c.name.eq_ignore_ascii_case(name)).ok_or_else(|| {
            let names: Vec<&str> = self.store.conns.iter().map(|c| c.name.as_str()).collect();
            format!("No connection named {name:?}. Saved: {}", names.join(", "))
        })?;
        if !self.open.contains_key(&cfg.id) {
            let mut p = cfg.params.clone();
            p.dialect = Some(cfg.dialect());
            if !p.external_auth {
                p.password = store::password_get(&cfg.id)
                    .ok_or_else(|| format!("No saved password for {name:?}. Connect once in Hematite with \"Save password in the keyring\" ticked."))?;
            }
            let c = db::connect(&p).map_err(|e| e.msg)?;
            self.open.insert(cfg.id.clone(), c.db);
        }
        Ok(self.open.get_mut(&cfg.id).unwrap())
    }

    fn call(&mut self, name: &str, a: &Value) -> Result<String, String> {
        let s = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("missing argument {k:?}"));
        match name {
            "list_connections" => Ok(self
                .store
                .conns
                .iter()
                .map(|c| format!("- {} ({:?}, {})", c.name, c.dialect(), c.summary()))
                .collect::<Vec<_>>()
                .join("\n")),
            "list_schemas" => Ok(self.db(&s("connection")?)?.schemas().map_err(|e| e.msg)?.join("\n")),
            "list_objects" => {
                let k = kind(&s("kind")?).ok_or("unknown kind")?;
                let objs = self.db(&s("connection")?)?.objects(&s("schema")?, k).map_err(|e| e.msg)?;
                Ok(objs.into_iter().map(|(n, ok)| if ok { n } else { format!("{n} (invalid)") }).collect::<Vec<_>>().join("\n"))
            }
            "describe" => {
                let k = a.get("kind").and_then(Value::as_str).map_or(Some(ObjKind::Table), kind).ok_or("unknown kind")?;
                let obj = ObjRef { kind: k, schema: s("schema")?, name: s("name")? };
                let db = self.db(&s("connection")?)?;
                let mut out = String::new();
                if k.has_data() {
                    for tab in [InfoTab::Columns, InfoTab::Constraints, InfoTab::Indexes] {
                        if let Ok(t) = db.info(&obj, tab)
                            && !t.rows.is_empty()
                        {
                            out.push_str(&format!("## {}\n\n{}\n", tab.label(), table_md(&t)));
                        }
                    }
                }
                let ddl = if k.has_data() { db.ddl(&obj) } else { db.source(&obj, false) }.map_err(|e| e.msg)?;
                out.push_str(&format!("## DDL\n\n```sql\n{ddl}\n```\n"));
                Ok(out)
            }
            "query" => match reading(self.db(&s("connection")?)?.as_mut(), &s("sql")?, false, |db, stmt| db.exec(stmt, &[], MAX_ROWS))? {
                Outcome::Rows { mut table, more, .. } => {
                    table.rows.truncate(MAX_ROWS);
                    let note = if more { format!("\n(first {MAX_ROWS} rows; add a filter or LIMIT for the rest)") } else { String::new() };
                    Ok(format!("{}{note}", table_md(&table)))
                }
                _ => Ok("The statement returned no rows.".into()),
            },
            "explain" => Ok(table_md(&reading(self.db(&s("connection")?)?.as_mut(), &s("sql")?, true, |db, stmt| db.explain(stmt))?)),
            _ => Err(format!("unknown tool {name}")),
        }
    }

    /// One JSON-RPC message in, maybe one out (notifications get no reply).
    fn handle(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id")?.clone();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let result = match method {
            "initialize" => {
                let version = msg.pointer("/params/protocolVersion").and_then(Value::as_str).unwrap_or("2025-06-18");
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "hematite", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Read-only access to the Oracle, PostgreSQL and MySQL connections saved in Hematite. Start with list_connections."
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools": tools()}),
            "tools/call" => {
                let name = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
                let args = msg.pointer("/params/arguments").cloned().unwrap_or(json!({}));
                match self.call(name, &args) {
                    Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
                    Err(text) => json!({"content": [{"type": "text", "text": text}], "isError": true}),
                }
            }
            _ => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("unknown method {method}")}})),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }
}

/// Serve until stdin closes. Only protocol messages go to stdout.
pub fn run() {
    let store = Store::load();
    if !store.settings.ai {
        // stderr ends up in the MCP client's log
        eprintln!("hematite mcp: AI features are off. Turn them on in Hematite under Settings → AI.");
        std::process::exit(1);
    }
    let mut server = Server { store, open: HashMap::new() };
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(&msg),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}})),
        };
        if let Some(r) = reply {
            let _ = writeln!(out, "{r}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn live_read_only() {
        use crate::db::ConnectParams;
        let mut store = Store { conns: Vec::new(), settings: Default::default(), history: Vec::new() };
        let mut open: HashMap<String, Box<dyn Db>> = HashMap::new();
        for (name, d, port, svc, user, pw) in [("pg", Dialect::Postgres, 5433, "admin", "admin", "admin"), ("my", Dialect::MySql, 3307, "demo", "demo", "demo")] {
            let mut cfg = crate::store::ConnConfig::new(d);
            cfg.name = name.into();
            let p = ConnectParams { dialect: Some(d), host: "127.0.0.1".into(), port, service: svc.into(), user: user.into(), password: pw.into(), ..Default::default() };
            let mut c = db::connect(&p).unwrap().db;
            c.exec("create table if not exists hematite_ro (a int)", &[], 1).unwrap();
            open.insert(cfg.id.clone(), c);
            store.conns.push(cfg);
        }
        let mut s = Server { store, open };
        let call = |s: &mut Server, conn: &str, sql: &str| s.call("query", &json!({"connection": conn, "sql": sql}));
        assert!(call(&mut s, "pg", "select 41 + 1 as answer").unwrap().contains("| 42 |"));
        assert!(call(&mut s, "pg", "delete from pg_class").is_err());
        // a write hidden in a function is stopped by the read-only transaction
        let e = call(&mut s, "pg", "with x as (insert into hematite_ro values (1) returning 1) select * from x").unwrap_err();
        assert!(e.contains("read-only"), "{e}");
        assert!(call(&mut s, "my", "select count(*) as n from hematite_ro").unwrap().contains("| n |"));
        // the plan of a query, and no way from there to a write
        for name in ["pg", "my"] {
            let explain = |s: &mut Server, sql: &str| s.call("explain", &json!({"connection": name, "sql": sql}));
            assert!(explain(&mut s, "select * from hematite_ro;").is_ok());
            for sql in ["select 1; insert into hematite_ro values (1)", "analyze insert into hematite_ro values (1)", "commit; insert into hematite_ro values (1)"] {
                assert!(explain(&mut s, sql).is_err(), "{name}: {sql}");
            }
            assert!(call(&mut s, name, "select count(*) as n from hematite_ro").unwrap().contains("| 0 |"));
        }
        let mut ora = db::connect(&ConnectParams { dialect: Some(Dialect::Oracle), host: "127.0.0.1".into(), port: 1521, service: "FREEPDB1".into(), user: "scott".into(), password: "tiger".into(), ..Default::default() }).unwrap().db;
        assert!(table_md(&reading(ora.as_mut(), "select * from dual", true, |db, stmt| db.explain(stmt)).unwrap()).contains("DUAL"));
        assert!(reading(ora.as_mut(), "delete from emp", true, |db, stmt| db.explain(stmt)).is_err());
        let d = s.call("describe", &json!({"connection": "my", "schema": "demo", "name": "hematite_ro"})).unwrap();
        assert!(d.contains("## Columns") && d.contains("CREATE TABLE"), "{d}");
    }

    #[test]
    fn protocol_and_guards() {
        let mut s = Server { store: Store { conns: Vec::new(), settings: Default::default(), history: Vec::new() }, open: HashMap::new() };
        let init = s.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "hematite");
        assert!(s.handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).is_none());
        let list = s.handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 6);
        let call = s.handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "query", "arguments": {"connection": "x", "sql": "select 1"}}})).unwrap();
        assert_eq!(call["result"]["isError"], true);
        assert!(read_only("select * from t", Dialect::Oracle));
        assert!(read_only("with x as (select 1 from dual) select * from x", Dialect::Oracle));
        assert!(!read_only("delete from t", Dialect::Oracle));
        assert!(!read_only("select 1 from dual; delete from t", Dialect::Oracle));
    }
}
