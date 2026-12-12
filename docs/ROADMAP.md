# Roadmap

Goal: close every gap to SQL Developer (desktop and VS Code) and DataGrip,
add MySQL, and ship a macOS build. Each item names the smallest version that
does the job; anything bigger waits until someone needs it.

Decisions: macOS builds run on GitHub Actions (no Mac here to test on). AI
support is an MCP server only, with no API key inside Hematite.

## 1. MySQL and connections
- [x] MySQL / MariaDB driver: run, script, paging, explain, catalog, DDL,
      routines, cancel (`KILL QUERY`), warnings as output
- [x] Row editing by primary key (MySQL has no ROWID/ctid)
- [x] TLS for PostgreSQL and MySQL
- [x] Oracle wallet / cloud wallet (Autonomous) and Kerberos (external auth)

## 2. macOS
- [x] Portable code: Keychain through `security`, Instant Client via
      `lib_dir`, system fonts, native traffic-light title bar, Cmd shortcuts
- [x] Instant Client download for macOS (arm64 DMG)
- [x] GitHub repo (private), CI for Linux and macOS, unsigned `.app` in a `.dmg`
      (CI builds and tests it; not yet run on a real Mac)

## 3. Data
- [x] Edit query results in worksheets (single-table queries with ROWID/ctid/PK)
- [x] Data import: CSV, TSV, XLSX, JSON into a new or existing table, column mapping
- [x] XLSX export
- [x] Create/alter dialogs: table, view, index, sequence, with DDL preview
- [x] PostgreSQL and MySQL bind prompts
- [x] Optional separate session per worksheet

## 4. Oracle tools
- [x] Autotrace (DISPLAY_CURSOR ALLSTATS LAST + session statistics)
- [x] Per-connection licensed packs setting (Diagnostics, Tuning); features
      that need them stay off until it is set
- [x] Real-time SQL Monitor (Tuning Pack)
- [x] DBA panel: sessions and locks (kill), tablespaces and storage,
      users/roles/grants, scheduler jobs, parameters, AWR report
      (Diagnostics Pack), RMAN job status, Data Pump export/import
      (DBMS_DATAPUMP); PostgreSQL and MySQL equivalents where they exist

## 5. Debugger
- [x] PL/SQL debugger through DBMS_DEBUG: breakpoints in the gutter, step
      over/into/out, variables, call stack

## 6. Modeling and migration
- [x] ER diagram from foreign keys, auto layout, pan/zoom, SVG export
- [x] Schema compare (same or two connections) with an ALTER script
- [x] Copy tables and data between connections (type mapping); this is the
      "migration" feature, without translating stored procedures

## 7. Reports, charts, notebooks
- [x] Data dictionary reports and saved user reports
- [x] Charts from result grids (bar, line, pie)
- [x] SQL notebooks: Markdown and SQL cells, results saved with the file

## 8. Integrations
- [x] utPLSQL test runner (documentation report, failures marked)
- [x] Git: status, diff and commit for the worksheet folder
- [x] SQLcl console tab (Liquibase `lb`, Data Pump CLI), when SQLcl is installed (not tested against a real SQLcl)
- [x] APEX: application list and export (not tested: no APEX in the test database)
- [x] MCP server: `hematite mcp` (list connections and schemas, describe,
      read-only query) for Claude Code, Claude Desktop and Copilot

## 9. Smaller gaps
- [x] Keyboard navigation in the schema tree
