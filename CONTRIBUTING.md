# Contributing

Bug reports and patches are welcome.

## Reporting a bug

Please include:

* Your OS, and the database with its version (Oracle 19c, PostgreSQL 16, …).
* What you did, what you expected and what happened.
* What Hematite prints when you start it from a terminal.

Leave out passwords, host names and any data you cannot share.

## Building

Needs [Rust](https://rustup.rs) 1.95 or newer.

```bash
cargo run            # debug build
cargo test           # unit tests
./install.sh         # Linux: release build, installed for your user
scripts/macos-bundle.sh   # macOS: Hematite.app in a .dmg
```

On Windows, `cargo build --release` gives `target\release\hematite.exe`;
`wix build packaging/hematite.wxs -d Version=0.3.1` turns it into an MSI
(WiX 5: `dotnet tool install --global wix --version 5.0.2`). Linux packages:
`cargo generate-rpm`, `cargo deb --no-build`, `scripts/appimage.sh` and
`makepkg` in `packaging/arch` (on Arch) after a release build.

After adding or updating a dependency, run `scripts/notices.sh` (needs
`cargo install cargo-about --locked --features cli`): it rewrites the crate
licenses at the end of THIRD-PARTY-NOTICES.txt, and CI fails while they do not
match Cargo.lock.

## Test databases

The live tests (`#[ignore]`) run against three local containers. Start them
with Podman or Docker:

```bash
podman run -d --name hematite-ora -p 127.0.0.1:1521:1521 -e ORACLE_PASSWORD=sysPass1 \
  -e APP_USER=scott -e APP_USER_PASSWORD=tiger docker.io/gvenzl/oracle-free:23-slim-faststart
podman run -d --name hematite-pg -p 127.0.0.1:5433:5432 -e POSTGRES_USER=admin \
  -e POSTGRES_PASSWORD=admin -e POSTGRES_DB=admin docker.io/library/postgres:18-alpine
podman run -d --name hematite-my -p 127.0.0.1:3307:3306 -e MYSQL_ROOT_PASSWORD=admin \
  -e MYSQL_DATABASE=demo -e MYSQL_USER=demo -e MYSQL_PASSWORD=demo docker.io/library/mysql:8.4
LD_LIBRARY_PATH=/path/to/instantclient cargo test -- --include-ignored
```

A few Oracle live tests expect extra sample objects (a second user with sample
tables, a package, debug rights, utPLSQL). Read a test before running it.

## Layout

| Path | What |
|------|------|
| `src/main.rs` | Startup, window, Instant Client library path, `hematite mcp` |
| `src/app.rs` | App state, title bar, menus, dialogs, tabs |
| `src/worksheet.rs`, `src/editor.rs`, `src/grid.rs` | Worksheets, SQL editor, result grid |
| `src/tree.rs`, `src/objview.rs`, `src/ddl.rs` | Schema tree, object viewer, create and alter dialogs |
| `src/db/` | `Db` trait, session threads, Oracle, PostgreSQL and MySQL drivers |
| `src/sql.rs` | Tokenizer, statement splitter, SQL helpers |
| `src/import.rs`, `src/export.rs`, `src/copy.rs` | Data import, export, table copy |
| `src/reports.rs`, `src/chart.rs`, `src/notebook.rs` | Reports, charts, notebooks |
| `src/diagram.rs`, `src/diff.rs` | ER diagram, schema compare |
| `src/pdf.rs` | PDF viewer |
| `src/debugger.rs`, `src/utplsql.rs` | PL/SQL debugger, utPLSQL runner |
| `src/git.rs`, `src/console.rs`, `src/mcp.rs` | Git panel, SQLcl console, MCP server |
| `src/store.rs`, `src/theme.rs` | Config files and keyring, colours and shared widgets |
| `packaging/`, `scripts/`, `build.rs` | Windows installer, macOS bundle, AppImage, Windows exe icon |

## Rules of the house

* The smallest change that fully solves the problem; no options nobody asked for.
* New logic gets a test; database code gets a live test when it can.
* Never write a password to disk or to a log.
* Anything that changes data in a database asks first or is undoable.
