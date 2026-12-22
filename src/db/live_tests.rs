//! Tests against real servers. Start the containers from README.md, then
//! `cargo test -- --ignored`.

use super::*;

fn oracle() -> Box<dyn Db> {
    let p = ConnectParams {
        dialect: Some(Dialect::Oracle),
        host: "127.0.0.1".into(),
        port: 1521,
        service: "FREEPDB1".into(),
        user: "scott".into(),
        password: "tiger".into(),
        ..Default::default()
    };
    oracle::connect(&p).expect("oracle container on 127.0.0.1:1521").db
}

fn pg() -> Box<dyn Db> {
    let p = ConnectParams {
        dialect: Some(Dialect::Postgres),
        host: "127.0.0.1".into(),
        port: 5433,
        service: "admin".into(),
        user: "admin".into(),
        password: "admin".into(),
        ..Default::default()
    };
    pg::connect(&p).expect("postgres container on 127.0.0.1:5433").db
}

fn my() -> Box<dyn Db> {
    let p = ConnectParams {
        dialect: Some(Dialect::MySql),
        host: "127.0.0.1".into(),
        port: 3307,
        service: "demo".into(),
        user: "demo".into(),
        password: "demo".into(),
        ..Default::default()
    };
    mysql::connect(&p).expect("mysql container on 127.0.0.1:3307").db
}

fn rows(o: Outcome) -> (Table, bool, u64) {
    match o {
        Outcome::Rows { table, more, tag } => (table, more, tag),
        _ => panic!("expected rows"),
    }
}

fn msg(o: Outcome) -> String {
    match o {
        Outcome::Done(m) => m,
        Outcome::Count { n, verb } => crate::sql::rows_message(n, verb),
        Outcome::Rows { .. } => panic!("expected a message"),
    }
}

#[test]
#[ignore]
fn oracle_roundtrip() {
    let mut db = oracle();
    let _ = db.exec("drop table hematite_t purge", &[], 10);
    assert_eq!(
        msg(db.exec("create table hematite_t (id number primary key, name varchar2(30), d date, f binary_double)", &[], 10).unwrap()),
        "Table HEMATITE_T created."
    );
    assert_eq!(
        msg(db.exec("insert into hematite_t select level, 'row ' || level, date '2026-01-02', level / 4 from dual connect by level <= 25", &[], 10).unwrap()),
        "25 rows inserted."
    );
    let (t, more, tag) = rows(db.exec("select id, name, d, f, null as z, rowid from hematite_t order by id", &[], 10).unwrap());
    assert_eq!(t.cols.len(), 6);
    assert!(t.cols[0].numeric && !t.cols[1].numeric);
    assert_eq!(t.rows.len(), 10);
    assert!(more);
    assert_eq!(t.text(0, 1), "row 1");
    assert_eq!(t.text(0, 2), "2026-01-02 00:00:00");
    assert_eq!(t.text(1, 3), "0.5");
    assert_eq!(t.rows[0][4], None);
    assert_eq!(t.text(0, 5).len(), 18, "rowid {}", t.text(0, 5));
    let (r2, more2) = db.fetch(tag, 10).unwrap();
    assert_eq!((r2.len(), more2), (10, true));
    let (r3, more3) = db.fetch(tag, 10).unwrap();
    assert_eq!((r3.len(), more3), (5, false));
    // binds
    let (t, _, _) = rows(db.exec("select name from hematite_t where id = :id", &[("id".into(), Some("7".into()))], 10).unwrap());
    assert_eq!(t.text(0, 0), "row 7");
    // errors carry the offset of the bad name
    let e = db.exec("select * from no_such_table", &[], 10).err().unwrap();
    assert!(e.msg.contains("ORA-00942"), "{}", e.msg);
    assert_eq!(e.offset, Some(14));
    // compile errors are reported like SQL Developer
    let m = msg(db.exec("create or replace procedure hematite_p as begin x := 1; end;", &[], 10).unwrap());
    assert!(m.starts_with("Procedure HEMATITE_P compiled with errors."), "{m}");
    assert!(m.contains("PLS-00201"), "{m}");
    // dbms_output
    db.set_output(true).unwrap();
    db.exec("begin dbms_output.put_line('hello'); dbms_output.put_line('world'); end;", &[], 10).unwrap();
    assert_eq!(db.take_output().unwrap(), ["hello", "world"]);
    // explain plan
    let plan = db.explain("select * from hematite_t where id = 3").unwrap();
    assert!(plan.rows.iter().any(|r| r[0].as_deref().unwrap_or("").contains("INDEX UNIQUE SCAN")), "{plan:?}");
    // catalog
    let obj = ObjRef { kind: ObjKind::Table, schema: "SCOTT".into(), name: "HEMATITE_T".into() };
    let cols = db.info(&obj, InfoTab::Columns).unwrap();
    assert_eq!(cols.text(0, 0), "ID");
    assert_eq!(cols.text(0, 4), "PK");
    assert_eq!(cols.text(1, 1), "VARCHAR2(30)");
    assert!(db.objects("SCOTT", ObjKind::Table).unwrap().iter().any(|(n, ok)| n == "HEMATITE_T" && *ok));
    assert!(!db.objects("SCOTT", ObjKind::Procedure).unwrap().iter().find(|(n, _)| n == "HEMATITE_P").unwrap().1);
    let ddl = db.ddl(&obj).unwrap();
    assert!(ddl.starts_with("CREATE TABLE \"SCOTT\".\"HEMATITE_T\""), "{ddl}");
    let src = db.source(&ObjRef { kind: ObjKind::Procedure, schema: "SCOTT".into(), name: "HEMATITE_P".into() }, false).unwrap();
    assert!(src.starts_with("CREATE OR REPLACE procedure hematite_p"), "{src}");
    for tab in [InfoTab::Columns, InfoTab::Constraints, InfoTab::Indexes, InfoTab::Triggers, InfoTab::Grants, InfoTab::Dependencies, InfoTab::Details] {
        db.info(&obj, tab).unwrap_or_else(|e| panic!("{tab:?}: {e}"));
    }
    db.rollback().unwrap();
}

#[test]
#[ignore]
fn postgres_roundtrip() {
    let mut db = pg();
    let _ = db.exec("drop table if exists hematite_t", &[], 10);
    db.exec("create table hematite_t (id int primary key, name text, d date)", &[], 10).unwrap();
    assert_eq!(
        msg(db.exec("insert into hematite_t select g, 'row ' || g, date '2026-01-02' from generate_series(1, 25) g", &[], 10).unwrap()),
        "25 rows inserted."
    );
    let (t, more, tag) = rows(db.exec("select id, name, d, null as z from hematite_t order by id", &[], 10).unwrap());
    assert_eq!(t.cols[0].ty, "int4");
    assert!(t.cols[0].numeric);
    assert_eq!((t.rows.len(), more), (10, true));
    assert_eq!(t.text(0, 2), "2026-01-02");
    assert_eq!(t.rows[0][3], None);
    let (r2, _) = db.fetch(tag, 10).unwrap();
    let (r3, more3) = db.fetch(tag, 10).unwrap();
    assert_eq!((r2.len(), r3.len(), more3), (10, 5, false));
    let e = db.exec("select * from no_such_table", &[], 10).err().unwrap();
    assert_eq!(e.offset, Some(14), "{}", e.msg);
    db.take_output().unwrap();
    db.exec("do $$ begin raise notice 'hi there'; end $$", &[], 10).unwrap();
    assert_eq!(db.take_output().unwrap(), ["NOTICE: hi there"]);
    // manual commit mode keeps changes in a transaction
    db.set_autocommit(false);
    db.exec("delete from hematite_t where id = 1", &[], 10).unwrap();
    db.rollback().unwrap();
    let (t, _, _) = rows(db.exec("select count(*) from hematite_t", &[], 10).unwrap());
    assert_eq!(t.text(0, 0), "25");
    db.set_autocommit(true);
    let obj = ObjRef { kind: ObjKind::Table, schema: "public".into(), name: "hematite_t".into() };
    assert!(db.ddl(&obj).unwrap().contains("CONSTRAINT hematite_t_pkey PRIMARY KEY (id)"));
    for tab in [InfoTab::Columns, InfoTab::Constraints, InfoTab::Indexes, InfoTab::Triggers, InfoTab::Grants, InfoTab::Details] {
        db.info(&obj, tab).unwrap_or_else(|e| panic!("{tab:?}: {e}"));
    }
    assert!(db.objects("public", ObjKind::Table).unwrap().iter().any(|(n, _)| n == "hematite_t"));
}

#[test]
#[ignore]
fn postgres_table_ddl_runs_again() {
    let mut db = pg();
    let _ = db.exec("drop table if exists hematite_ident", &[], 10);
    db.exec(
        "create table hematite_ident (id int generated always as identity primary key, n int default 3, \
         twice int generated always as (n * 2) stored)",
        &[],
        10,
    )
    .unwrap();
    let obj = ObjRef { kind: ObjKind::Table, schema: "public".into(), name: "hematite_ident".into() };
    let ddl = db.ddl(&obj).unwrap();
    assert!(ddl.contains("GENERATED ALWAYS AS IDENTITY") && ddl.contains("STORED") && ddl.contains("DEFAULT 3"), "{ddl}");
    db.exec("drop table hematite_ident", &[], 10).unwrap();
    for s in crate::sql::split(&ddl, Dialect::Postgres) {
        db.exec(s.text(&ddl), &[], 10).unwrap_or_else(|e| panic!("{e}\n{ddl}"));
    }
    db.exec("drop table hematite_ident", &[], 10).unwrap();
}

#[test]
#[ignore]
fn postgres_failed_statement() {
    let mut db = pg();
    let _ = db.exec("drop table if exists hematite_f", &[], 10);
    db.exec("create table hematite_f (id int primary key)", &[], 10).unwrap();
    let count = |db: &mut Box<dyn Db>| rows(db.exec("select count(*) from hematite_f", &[], 10).unwrap()).0.text(0, 0).to_string();
    // manual commit: a savepoint can come first, and a statement that fails takes nothing else with it
    db.set_autocommit(false);
    db.exec("savepoint early", &[], 10).unwrap();
    db.rollback().unwrap();
    db.exec("select nam from hematite_f", &[], 10).err().unwrap();
    db.exec("insert into hematite_f values (1)", &[], 10).unwrap();
    db.exec("insert into hematite_f values (1)", &[], 10).err().unwrap();
    db.explain("select nam from hematite_f").err().unwrap();
    db.exec("savepoint mine", &[], 10).unwrap();
    db.exec("insert into hematite_f values (2)", &[], 10).unwrap();
    db.exec("rollback to mine", &[], 10).unwrap();
    db.exec("insert into hematite_f values (3)", &[], 10).unwrap();
    db.commit().unwrap();
    db.rollback().unwrap();
    assert_eq!(count(&mut db), "2");
    db.rollback().unwrap();
    // a page of rows can still be fetched after the savepoint around the query is gone
    let (_, more, tag) = rows(db.exec("select id from hematite_f order by id", &[], 1).unwrap());
    assert!(more);
    assert_eq!(db.fetch(tag, 10).unwrap().0.len(), 1);
    db.rollback().unwrap();
    // one's own BEGIN keeps PostgreSQL's rules, but COMMIT says what happened
    db.set_autocommit(true);
    db.exec("begin", &[], 10).unwrap();
    db.exec("insert into hematite_f values (4)", &[], 10).unwrap();
    db.exec("select nam from hematite_f", &[], 10).err().unwrap();
    let e = db.exec("commit", &[], 10).err().unwrap();
    assert!(e.msg.contains("rolled all of it back"), "{}", e.msg);
    assert_eq!(count(&mut db), "2");
    // a COMMIT that fails ends the transaction, and work goes on in a new one
    db.set_autocommit(false);
    db.exec("create table hematite_f2 (id int references hematite_f deferrable initially deferred)", &[], 10).unwrap();
    db.commit().unwrap();
    for typed in [false, true] {
        db.exec("insert into hematite_f2 values (99)", &[], 10).unwrap();
        let r = if typed { db.exec("commit", &[], 10).map(|_| ()) } else { db.commit() };
        assert!(r.unwrap_err().msg.contains("foreign key"));
        db.exec("insert into hematite_f values (5)", &[], 10).unwrap();
        db.rollback().unwrap();
        assert_eq!(count(&mut db), "2");
    }
    db.exec("drop table hematite_f2, hematite_f", &[], 10).unwrap();
    db.commit().unwrap();
}

#[test]
#[ignore]
fn ddl_does_not_wait_for_ever() {
    for connect in [pg, my] {
        let (mut busy, mut tree) = (connect(), connect());
        busy.exec("create table if not exists hematite_l (id int)", &[], 10).unwrap();
        busy.set_autocommit(false);
        busy.exec("insert into hematite_l values (1)", &[], 10).unwrap();
        let t = std::time::Instant::now();
        let e = exec_ddl(tree.as_mut(), "drop table hematite_l").err().unwrap();
        assert!(t.elapsed().as_secs() < 8 && e.msg.to_lowercase().contains("lock"), "{}", e.msg);
        busy.rollback().unwrap();
        exec_ddl(tree.as_mut(), "drop table hematite_l").unwrap();
    }
}

#[test]
#[ignore]
fn mysql_roundtrip() {
    let mut db = my();
    let _ = db.exec("drop table if exists hematite_t", &[], 10);
    db.exec("create table hematite_t (id int primary key, name varchar(30), d datetime, b varbinary(4), j json, f double)", &[], 10).unwrap();
    assert_eq!(
        msg(db.exec(
            "insert into hematite_t with recursive g(n) as (select 1 union all select n + 1 from g where n < 25) \
             select n, concat('row ', n), '2026-01-02 03:04:05', x'CAFE', json_object('n', n), n / 4 from g",
            &[],
            10
        )
        .unwrap()),
        "25 rows inserted."
    );
    let (t, more, tag) = rows(db.exec("select id, name, d, b, j, f, null as z from hematite_t order by id", &[], 10).unwrap());
    assert!(t.cols[0].numeric && !t.cols[1].numeric);
    assert_eq!((t.rows.len(), more), (10, true));
    assert_eq!(t.text(0, 1), "row 1");
    assert_eq!(t.text(0, 2), "2026-01-02 03:04:05");
    assert_eq!(t.text(0, 3), "0xCAFE");
    assert_eq!(t.text(0, 4), "{\"n\": 1}");
    assert_eq!(t.text(1, 5), "0.5");
    assert_eq!(t.rows[0][6], None);
    // paging keeps the connection on the reader thread until the rows end
    let (r2, more2) = db.fetch(tag, 10).unwrap();
    assert_eq!((r2.len(), more2), (10, true));
    let (r3, more3) = db.fetch(tag, 10).unwrap();
    assert_eq!((r3.len(), more3), (5, false));
    // a new statement closes an open cursor
    let (_, more, _) = rows(db.exec("select * from hematite_t", &[], 5).unwrap());
    assert!(more);
    let (t, _, _) = rows(db.exec("select count(*) from hematite_t", &[], 5).unwrap());
    assert_eq!(t.text(0, 0), "25");
    // errors carry the offset of the bad token
    let e = db.exec("select * from hematite_t wher id = 1", &[], 10).err().unwrap();
    assert!(e.msg.starts_with("ERROR 1064 (42000)"), "{}", e.msg);
    assert_eq!(e.offset, Some(30), "{}", e.msg);
    // warnings become output
    db.take_output().unwrap();
    db.exec("insert into hematite_t (id, name) values (100, repeat('x', 40))", &[], 10).err();
    db.exec("set session sql_mode = ''", &[], 10).unwrap();
    db.exec("insert into hematite_t (id, name) values (100, repeat('x', 40))", &[], 10).unwrap();
    assert!(db.take_output().unwrap().iter().any(|w| w.contains("1265")), "truncation warning");
    // manual commit
    db.set_autocommit(false);
    db.exec("delete from hematite_t where id = 1", &[], 10).unwrap();
    db.rollback().unwrap();
    db.set_autocommit(true);
    let (t, _, _) = rows(db.exec("select count(*) from hematite_t", &[], 10).unwrap());
    assert_eq!(t.text(0, 0), "26");
    // routines and catalog
    let _ = db.exec("drop procedure if exists hematite_p", &[], 10);
    db.exec("create procedure hematite_p(in x int) begin select x; select x + 1; end", &[], 10).unwrap();
    let (t, _, _) = rows(db.exec("call hematite_p(4)", &[], 10).unwrap());
    assert_eq!(t.text(0, 0), "4");
    let p = ObjRef { kind: ObjKind::Procedure, schema: "demo".into(), name: "hematite_p".into() };
    let src = db.source(&p, false).unwrap();
    assert!(src.starts_with("CREATE PROCEDURE `hematite_p`"), "{src}");
    assert!(db.ddl(&p).unwrap().starts_with("DELIMITER //"));
    let obj = ObjRef { kind: ObjKind::Table, schema: "demo".into(), name: "hematite_t".into() };
    let cols = db.info(&obj, InfoTab::Columns).unwrap();
    assert_eq!((cols.text(0, 0), cols.text(0, 4)), ("id", "PK"));
    assert!(db.ddl(&obj).unwrap().starts_with("CREATE TABLE `hematite_t`"));
    for tab in [InfoTab::Columns, InfoTab::Constraints, InfoTab::Indexes, InfoTab::Triggers, InfoTab::Grants, InfoTab::Details] {
        db.info(&obj, tab).unwrap_or_else(|e| panic!("{tab:?}: {e}"));
    }
    // a prefix index keeps its length; a failing autotrace tells the statement's own error
    let _ = db.exec("drop index hematite_ix on hematite_t", &[], 10);
    db.exec("create index hematite_ix on hematite_t (name(5))", &[], 10).unwrap();
    let ix = ObjRef { kind: ObjKind::Index, schema: "demo".into(), name: "hematite_ix ON hematite_t".into() };
    assert!(db.ddl(&ix).unwrap().contains("(`name`(5))"), "{}", db.ddl(&ix).unwrap());
    let e = db.autotrace("select nam from hematite_t", &[]).err().unwrap();
    assert!(e.msg.contains("Unknown column"), "{}", e.msg);
    let idx = ObjRef { kind: ObjKind::Index, schema: "demo".into(), name: "PRIMARY ON hematite_t".into() };
    assert_eq!(db.ddl(&idx).unwrap(), "ALTER TABLE demo.hematite_t ADD PRIMARY KEY (`id`);");
    assert!(db.objects("demo", ObjKind::Table).unwrap().iter().any(|(n, _)| n == "hematite_t"));
    assert!(db.objects("demo", ObjKind::Procedure).unwrap().iter().any(|(n, _)| n == "hematite_p"));
    let plan = db.explain("select * from hematite_t where id = 3").unwrap();
    assert!(!plan.rows.is_empty());
    assert!(db.completion_names().unwrap().iter().any(|n| n == "hematite_t"));
}

#[test]
#[ignore]
fn edited_rows_are_saved_together() {
    let stmt = |s: &str, exact| (s.to_string(), Vec::new(), exact);
    let delete = stmt("delete from hematite_g where id = 1", true);
    for mut db in [oracle(), pg(), my()] {
        let d = db.dialect();
        let _ = db.exec("drop table hematite_g", &[], 10);
        db.exec("create table hematite_g (id int primary key)", &[], 10).unwrap();
        for id in [1, 2] {
            db.exec(&format!("insert into hematite_g values ({id})"), &[], 10).unwrap();
        }
        db.commit().unwrap();
        let count = |db: &mut Box<dyn Db>| rows(db.exec("select count(*) from hematite_g", &[], 10).unwrap()).0.text(0, 0).to_string();
        for commit in [false, true] {
            db.set_autocommit(commit);
            // the second change fails, so the first one does not stay either and can be saved again
            let twice = stmt("insert into hematite_g values (2)", false);
            crate::objview::apply_edits(db.as_mut(), &[delete.clone(), twice], commit).unwrap_err();
            assert_eq!(count(&mut db), "2", "{d:?} {commit}");
            let more = [delete.clone(), stmt("insert into hematite_g values (3)", false), stmt("insert into hematite_g values (4)", false)];
            assert_eq!(crate::objview::apply_edits(db.as_mut(), &more, commit).unwrap().len(), 3);
            assert_eq!(count(&mut db), "3", "{d:?} {commit}");
            // in an open transaction they can still be rolled back, else they are committed
            db.rollback().unwrap();
            assert_eq!(count(&mut db), if commit { "3" } else { "2" }, "{d:?} {commit}");
        }
        // the rest of a result is gone once another statement ran
        db.set_autocommit(false);
        let (_, more, tag) = rows(db.exec("select id from hematite_g", &[], 1).unwrap());
        assert!(more);
        count(&mut db);
        assert!(db.fetch(tag, 10).unwrap_err().msg.contains("Run the query again"));
        db.rollback().unwrap();
        db.exec("drop table hematite_g", &[], 10).unwrap();
        db.commit().unwrap();
    }
}

#[test]
#[ignore]
fn mysql_tls() {
    let p = |tls| ConnectParams {
        dialect: Some(Dialect::MySql),
        host: "127.0.0.1".into(),
        port: 3307,
        service: "demo".into(),
        user: "demo".into(),
        password: "demo".into(),
        tls,
        ..Default::default()
    };
    let mut db = mysql::connect(&p(Tls::Require)).expect("TLS with any certificate").db;
    let t = db.query("SHOW SESSION STATUS LIKE 'Ssl_cipher'", &[]).unwrap();
    assert!(!t.text(0, 1).is_empty(), "not encrypted");
    // the container's certificate is self-signed
    assert!(mysql::connect(&p(Tls::Verify)).is_err());
}

#[test]
#[ignore]
fn postgres_tls() {
    // needs ssl = on in the server; the README's container has it off, so this is skipped by default
    let Ok(port) = std::env::var("HEMATITE_PG_TLS_PORT") else { return };
    let p = ConnectParams {
        dialect: Some(Dialect::Postgres),
        host: "127.0.0.1".into(),
        port: port.parse().unwrap(),
        service: "admin".into(),
        user: "admin".into(),
        password: "admin".into(),
        tls: Tls::Require,
        ..Default::default()
    };
    let mut db = pg::connect(&p).expect("TLS with any certificate").db;
    let t = db.query("SELECT ssl::text FROM pg_stat_ssl WHERE pid = pg_backend_pid()", &[]).unwrap();
    assert_eq!(t.text(0, 0), "true");
}

#[test]
#[ignore]
fn autotrace_everywhere() {
    let sys = ConnectParams {
        dialect: Some(Dialect::Oracle),
        host: "127.0.0.1".into(),
        port: 1521,
        service: "FREEPDB1".into(),
        user: "system".into(),
        password: "sysPass1".into(),
        ..Default::default()
    };
    let mut ora = oracle::connect(&sys).unwrap().db;
    let t = ora.autotrace("select * from demo.emp where deptno = :d", &[("d".into(), Some("10".into()))]).unwrap();
    let text: Vec<String> = t.rows.iter().map(|r| r[0].clone().unwrap_or_default()).collect();
    assert!(text.iter().any(|l| l.contains("A-Rows")), "{text:#?}");
    let rows = t.rows.iter().find(|r| r[0].as_deref() == Some("rows processed")).unwrap();
    assert_eq!(rows[1].as_deref(), Some("3"));
    assert!(t.rows.iter().any(|r| r[0].as_deref() == Some("consistent gets")));
    // without the catalog grants the message says what is missing
    let mut scott = oracle();
    let e = scott.autotrace("select 1 from dual", &[]).unwrap_err();
    assert!(e.msg.contains("SELECT_CATALOG_ROLE"), "{}", e.msg);

    let mut db = pg();
    let t = db.autotrace("select $1::int + 1", &[("1".into(), Some("41".into()))]).unwrap();
    assert!(t.text(0, 0).contains("actual time"), "{t:?}");

    let mut db = my();
    let t = db.autotrace("select count(*) from hematite_t", &[]).unwrap();
    assert!(t.rows.iter().any(|r| r[0].as_deref().unwrap_or("").contains("actual time")), "{t:?}");
}

#[test]
#[ignore]
fn ping_everywhere() {
    let t = std::time::Duration::from_secs(5);
    for mut db in [oracle(), pg(), my()] {
        db.ping(t).unwrap();
        // with an open cursor that is paged on afterwards
        let (_, more, tag) = rows(db.exec("select 1 from (select 1 union all select 2) x", &[], 1).unwrap_or_else(|_| db.exec("select 1 from dual connect by level <= 2", &[], 1).unwrap()));
        assert!(more);
        db.ping(t).unwrap();
        assert_eq!(db.fetch(tag, 10).unwrap().0.len(), 1);
    }
}
