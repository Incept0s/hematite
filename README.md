<p align="center"><img src="assets/hematite-128.png" width="96" height="96" alt=""></p>

# Hematite

A desktop SQL workbench for Oracle, PostgreSQL and MySQL, written in Rust with
[egui](https://github.com/emilk/egui). It covers the daily SQL Developer
workflow in one native binary: several connections at once, query tabs, result
grids, script output, DBMS_OUTPUT, explain plans, an object browser with a
table data editor, and PL/SQL editing with compile errors. No Java needed.

![Hematite in dark mode: a worksheet with a query, its result grid below, the schema tree on the left](docs/screenshot-dark.png)

Hematite runs on Linux (X11 and Wayland) and macOS (Apple Silicon). Oracle
is the main target; PostgreSQL and MySQL support is a step behind (see
[Limitations](#limitations) and the [roadmap](docs/ROADMAP.md)).

## Features

**Connections**
- Oracle: service name, SID, TNS alias, EZConnect or a full descriptor,
  SYSDBA/SYSOPER, wallets (including Autonomous Database cloud wallet zips),
  and OS or Kerberos login through `sqlnet.ora`.
- PostgreSQL: separate fields or a `postgresql://` URI.
- MySQL and MariaDB: separate fields or a `mysql://` URL.
- PostgreSQL and MySQL connections can be encrypted (TLS), with or without
  checking the server certificate.
- Test a connection before saving it, give it a colour tag, or import your
  connections from SQL Developer (File → Import from SQL Developer).
- Passwords are stored in the desktop keyring (`secret-tool` on Linux, the
  Keychain on macOS) and are never written to disk.
- Several connections can be open at once, and each worksheet picks its own.
  Every connection has a second session for browsing, so a long query does not
  block the schema tree.

**Worksheets**
- Tabs that can be dragged and split side by side.
- Syntax colouring, line numbers, auto-indent and block indent, comment toggle,
  case cycling, find and replace.
- Completion of keywords, tables and columns, with table aliases resolved.
- Bind variables (`:name`) are prompted for when you run.
- SQL formatting, and opening and saving `.sql` files.
- Open worksheets come back on the next start.

**Running SQL**
- Ctrl+Enter runs the statement at the cursor or the selection.
- F5 runs the whole script. Statements are split the way SQL Developer does it
  (`;`, `/` lines, blank lines, PL/SQL blocks).
- SQL*Plus commands: `SET SERVEROUTPUT`, `PROMPT`, `DESC`, `EXEC`.
- Cancel stops the running statement on the server.
- Explain plan (F10) shows an indented tree with cost, rows and predicates.

**Results and output**
- Result grids fetch more rows as you scroll; Fetch all gets the rest.
- Sort, filter, and select cells, rows or blocks.
- Copy as TSV, INSERT statements or JSON. A value viewer formats JSON.
- Export to CSV, TSV, JSON, INSERT, Markdown or HTML.
- Script output reads like SQL Developer's, with error line and column and
  PL/SQL compile errors.
- DBMS_OUTPUT and PostgreSQL `RAISE NOTICE` messages get their own pane.

**Transactions**
- Oracle uses manual commit by default; auto-commit is one toggle away.
- The status bar shows when changes are not committed yet.
- Hematite asks before it disconnects or quits with open changes.

**Object browser and viewer**
- Browse tables, views, materialized views, indexes, sequences, synonyms,
  procedures, functions, packages, triggers, types, database links, and other
  users' schemas. Invalid objects are marked.
- Right-click to open, query, copy the name, compile, or drop (with a
  confirmation).
- The object viewer has tabs for Data, Columns, Constraints, Indexes, Triggers,
  Grants, Dependencies, Details and the generated DDL.
- In the Data tab you can filter (WHERE, ORDER BY) and add, edit or delete
  rows. Changes are saved by ROWID (Oracle), ctid (PostgreSQL) or the
  primary key (MySQL).
- PL/SQL source (including package spec and body) is editable, with compile
  and clickable errors. PostgreSQL functions and MySQL routines and triggers
  are editable too.

**Also**
- Searchable SQL history (F8); double-click an entry to reuse it.
- Light and dark themes that follow the system, and the system UI font.

![Hematite in light mode: the EMP table open in the object viewer, showing its rows](docs/screenshot-light.png)

## Install

### macOS

Download `Hematite-…-macos-arm64.dmg` from the
[Releases](../../releases) page, open it and drag Hematite to Applications.
The app is not notarized by Apple, so the first start is blocked: open System
Settings → Privacy & Security and click **Open Anyway** (or run
`xattr -dr com.apple.quarantine /Applications/Hematite.app`).

For Oracle, Hematite downloads Instant Client for macOS on the first Oracle
connection, or uses one in `~/Downloads/instantclient_*` or `/opt/oracle`.
Settings and data live in `~/Library/Application Support/Hematite`.

To build it yourself: `scripts/macos-bundle.sh` (needs Rust and Xcode's
command line tools) writes `target/macos/Hematite-…-macos-arm64.dmg`.

### Linux requirements

- Linux on x86_64.
- [Rust](https://rustup.rs) 1.95 or newer, to build.
- For Oracle: `libaio`. Oracle Instant Client itself is downloaded for you
  (see below).
  - Fedora: `sudo dnf install libaio`
  - Debian and Ubuntu: `sudo apt install libaio1t64` (on older releases the
    package is `libaio1`). On Ubuntu 24.04 and newer, Instant Client also needs
    this link:
    `sudo ln -s /usr/lib/x86_64-linux-gnu/libaio.so.1t64 /usr/lib/x86_64-linux-gnu/libaio.so.1`
- To save passwords: `secret-tool` and a running keyring (GNOME Keyring, or
  KWallet with the Secret Service). Fedora has it in `libsecret`;
  Debian and Ubuntu have it in `libsecret-tools`. Without it, Hematite asks
  for the password every time you connect.

PostgreSQL and MySQL need nothing extra.

### Build and install (Linux)

A release tarball (`hematite-…-linux-x86_64.tar.gz`) contains a ready
binary: unpack it and run `./install.sh`. From a clone of the repository,
the same script builds first:

```sh
./install.sh
```

This builds a release binary and installs it for your user only, with no root
needed:

- the program: `~/.local/bin/hematite`
- the icons: `~/.local/share/icons/hicolor/*/apps/hematite.*`
- the launcher: `~/.local/share/applications/hematite.desktop`

Make sure `~/.local/bin` is on your `PATH`. To try it without installing, run
`cargo run --release`.

### Oracle Instant Client

Hematite looks for an existing Instant Client first: `$ORACLE_HOME`,
`~/.local/opt/instantclient*`, `/opt/oracle`, `/usr/lib/oracle/*/client64`.
If it finds none, your first Oracle connection offers to download Instant
Client Basic Light (about 75 MB) from oracle.com into
`~/.local/share/hematite/`. Hematite then restarts itself with
`LD_LIBRARY_PATH` pointing there, so no system setup is needed.

### Uninstall

```sh
rm ~/.local/bin/hematite ~/.local/share/applications/hematite.desktop
rm ~/.local/share/icons/hicolor/*/apps/hematite.*
rm -r ~/.config/hematite ~/.local/share/hematite   # your connections, history and the downloaded Instant Client
```

On macOS, delete Hematite from Applications and the folder
`~/Library/Application Support/Hematite`.

Saved passwords stay in the keyring until you delete them. In GNOME, use
Passwords and Keys (Seahorse) and look for entries named "Hematite: …".

## Getting started

1. Click **+** at the top of the sidebar and choose Oracle or PostgreSQL.
2. Fill in the connection details, then click **Test** and **Save**.
3. Double-click the connection to connect. A worksheet opens for it.
4. Type a query and press **Ctrl+Enter**.

## Keyboard

| Keys | Action |
| --- | --- |
| Ctrl+Enter | Run statement or selection |
| F5, Ctrl+Shift+Enter | Run script |
| F10, Ctrl+E | Explain plan |
| F11 / F12 | Commit / roll back |
| Ctrl+Space | Complete |
| Ctrl+Shift+F | Format SQL |
| Ctrl+/ | Comment lines |
| Ctrl+' | Cycle case |
| Ctrl+F, Ctrl+H, F3 | Find, replace, find next |
| Ctrl+N, Ctrl+O, Ctrl+S | New worksheet, open, save (compile in a code tab) |
| Ctrl+W | Close tab |
| F8 | History |
| Ctrl+B | Toggle sidebar |
| Ctrl+, | Settings |
| Ctrl+Q | Quit |

## Files

| Path | Contents |
| --- | --- |
| `~/.config/hematite/connections.json` | Connections, without passwords |
| `~/.config/hematite/settings.json` | Settings |
| `~/.local/share/hematite/history.jsonl` | SQL history |
| `~/.local/share/hematite/worksheets.json` | Open worksheets |
| `~/.local/share/hematite/instantclient_*` | Downloaded Oracle Instant Client |

Hematite follows `XDG_CONFIG_HOME` and `XDG_DATA_HOME` if they are set. On
macOS everything is in `~/Library/Application Support/Hematite`.

## Limitations

- PostgreSQL and MySQL do not prompt for bind variables yet.
- Kerberos works for Oracle only (PostgreSQL GSSAPI and MySQL Kerberos are
  not supported).
- Closing a MySQL result that still has many unread rows takes a moment: the
  protocol has no cursors, so the rest is read and dropped.
- The macOS build is made and tested by CI only; Intel Macs are not built.
- Query results in worksheets are read-only. Rows can be edited only in the
  object viewer's Data tab.
- Not there yet: ER diagrams, data import, XLSX export, the PL/SQL debugger,
  DBA tools and more; see the [roadmap](docs/ROADMAP.md).
- Worksheets on the same connection share one session.
- The schema tree cannot be navigated with the keyboard yet.

## Development

```sh
cargo test        # unit tests
cargo run         # debug build
```

The live tests run against real databases and are skipped by default. To run
them, start these three containers with Podman or Docker:

```sh
podman run -d --name hematite-ora -p 127.0.0.1:1521:1521 -e ORACLE_PASSWORD=sysPass1 \
  -e APP_USER=scott -e APP_USER_PASSWORD=tiger docker.io/gvenzl/oracle-free:23-slim-faststart
podman run -d --name hematite-pg -p 127.0.0.1:5433:5432 -e POSTGRES_USER=admin \
  -e POSTGRES_PASSWORD=admin -e POSTGRES_DB=admin docker.io/library/postgres:18-alpine
podman run -d --name hematite-my -p 127.0.0.1:3307:3306 -e MYSQL_ROOT_PASSWORD=admin \
  -e MYSQL_DATABASE=demo -e MYSQL_USER=demo -e MYSQL_PASSWORD=demo docker.io/library/mysql:8.4
LD_LIBRARY_PATH=~/.local/share/hematite/instantclient_23_26 cargo test -- --include-ignored
```

Change the `LD_LIBRARY_PATH` to wherever your Instant Client is.

### Code layout

| File | What it does |
| --- | --- |
| `src/main.rs` | Startup, window, Instant Client library path |
| `scripts/macos-bundle.sh` | Builds `Hematite.app` and the `.dmg` on macOS |
| `src/app.rs` | App state, title bar, menus, dialogs, dock layout |
| `src/worksheet.rs` | Worksheet tab: run, script, explain, binds, output panes |
| `src/editor.rs` | SQL editor: highlighting, completion, find/replace |
| `src/grid.rs` | Result grid, value viewer, export dialog |
| `src/objview.rs` | Object viewer: data editing, info tabs, DDL, PL/SQL source |
| `src/tree.rs` | Connection and schema tree |
| `src/sql.rs` | Tokenizer, statement splitter, SQL helpers |
| `src/db/` | `Db` trait, session threads, Oracle, PostgreSQL and MySQL drivers |
| `src/store.rs` | Config files, keyring, SQL Developer import, Instant Client download |
| `src/export.rs` | CSV, JSON, INSERT, Markdown and HTML writers |
| `src/theme.rs` | Colours, fonts, shared widgets |

Oracle access uses the [`oracle`](https://crates.io/crates/oracle) crate,
which wraps ODPI-C and needs Instant Client at runtime. The pure-Rust
`oracle-rs` driver was tried first and dropped: it lost rows that contained
NULLs and decoded ROWID, BINARY_DOUBLE and INTERVAL values wrongly.

## License

[MIT](LICENSE)
