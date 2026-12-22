<div align="center">

<img src="docs/assets/social-preview.png" width="860" alt="Hematite: SQL workbench for Oracle, PostgreSQL and MySQL">

### Your databases, one native window.

Worksheets, result grids, explain plans, a PL/SQL debugger, ER diagrams and schema compare<br>
for Oracle, PostgreSQL and MySQL. Written in Rust, no Java needed.

[![CI](https://github.com/Incept0s/hematite/actions/workflows/ci.yml/badge.svg)](../../actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-b7410e.svg)](LICENSE)
![Windows · macOS · Linux](https://img.shields.io/badge/Windows%20·%20macOS%20·%20Linux-x64%20·%20Apple%20Silicon-4d4d4d.svg)

[Install](#install) ·
[Tour](#a-quick-tour) ·
[Shortcuts](#keyboard-shortcuts) ·
[AI tools](#ai-tools-mcp) ·
[Help](#troubleshooting)

</div>

<table>
  <tr>
    <td><img src="docs/screenshots/chart.png" alt="A worksheet with a query and its result as a bar chart"></td>
    <td><img src="docs/screenshots/diagram.png" alt="ER diagram of a schema: tables, columns and a foreign key line"></td>
    <td><img src="docs/screenshots/debugger.png" alt="PL/SQL debugger stopped at a breakpoint, with a watched variable and the call stack"></td>
  </tr>
</table>

<sub>Screenshots show an invented sample schema (an observatory log), not real data.</sub>

## Install

### Windows 10 and 11 (x64)

Download `Hematite-…-windows-x64.msi` from the [latest release](../../releases/latest)
and open it. It installs for your user only (no admin rights) and adds Hematite
to the Start menu. The installer is not signed, so Windows SmartScreen may say
"Windows protected your PC": click **More info → Run anyway**.

### macOS (Apple Silicon)

Download `Hematite-…-macos-arm64.dmg` from the [latest release](../../releases/latest),
open it and drag Hematite to Applications. The app is not notarized by Apple,
so the first start is blocked: open **System Settings → Privacy & Security**
and click **Open Anyway**, or run:

```bash
xattr -dr com.apple.quarantine /Applications/Hematite.app
```

### Linux (x86_64, X11 or Wayland)

Every package is on the [latest release](../../releases/latest) page.

| Distribution | Package | Install |
|--------------|---------|---------|
| Fedora 40 or newer | `hematite-…x86_64.rpm` | `sudo dnf install ./hematite-*.x86_64.rpm` |
| Ubuntu 24.04+, Debian 13+ | `hematite_…_amd64.deb` | `sudo apt install ./hematite_*_amd64.deb` |
| Arch Linux, Manjaro, EndeavourOS | `hematite-…-x86_64.pkg.tar.zst` | `sudo pacman -U ./hematite-*-x86_64.pkg.tar.zst` |
| Any (glibc 2.39+) | `Hematite-…-x86_64.AppImage` | `chmod +x Hematite-*.AppImage`, then run it |

**Other distributions:** download `hematite-…-linux-x86_64.tar.gz`, then:

```bash
tar xzf hematite-*-linux-x86_64.tar.gz
cd hematite-*-linux-x86_64
./install.sh
```

The tarball installs for your user only (no root): `~/.local/bin/hematite`,
the icons and a launcher. Make sure `~/.local/bin` is on your `PATH`.

<details>
<summary><b>Build from source</b></summary>

Needs [Rust](https://rustup.rs) 1.95 or newer.

```bash
git clone https://github.com/Incept0s/hematite.git
cd hematite
./install.sh                 # Linux: builds, then installs as above
scripts/macos-bundle.sh      # macOS: writes target/macos/Hematite-…-macos-arm64.dmg
cargo build --release        # Windows: target\release\hematite.exe
```

`cargo run --release` starts it straight from the source tree.
</details>

<details>
<summary><b>Oracle and keyring requirements</b></summary>

- **Oracle** needs Oracle Instant Client. If none is installed, the first
  Oracle connection offers to download Instant Client Basic Light from
  oracle.com into Hematite's data folder; nothing else to set up. An existing
  client in `$ORACLE_HOME`, `~/.local/opt/instantclient*`, `/opt/oracle`,
  `/usr/lib/oracle/*/client64` or (macOS) `~/Downloads/instantclient_*` is used
  as it is. On Windows, Instant Client needs the
  [Visual C++ Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist)
  (Hematite itself does not). On Linux, Instant Client needs `libaio` (Fedora and Arch: `libaio`;
  Debian and Ubuntu: `libaio1t64`, and on Ubuntu 24.04+ also
  `sudo ln -s /usr/lib/x86_64-linux-gnu/libaio.so.1t64 /usr/lib/x86_64-linux-gnu/libaio.so.1`).
- **PostgreSQL and MySQL** need nothing extra.
- **Saved passwords** go to the Keychain on macOS, the Credential Manager on
  Windows, and the desktop keyring through `secret-tool` on Linux (package `libsecret` on Fedora and Arch,
  `libsecret-tools` on Debian and Ubuntu). Without it, Hematite asks for the
  password on each connect.
</details>

<details>
<summary><b>Uninstall</b></summary>

Windows: **Settings → Apps → Installed apps → Hematite → Uninstall**, then
delete `%APPDATA%\Hematite` and `%LOCALAPPDATA%\Hematite`.

Packages: `sudo dnf remove hematite`, `sudo apt remove hematite` or `sudo pacman -R hematite`. Tarball install:

```bash
rm ~/.local/bin/hematite ~/.local/share/applications/hematite.desktop
rm ~/.local/share/icons/hicolor/*/apps/hematite.*
rm -r ~/.config/hematite ~/.local/share/hematite   # connections, history, downloaded Instant Client
```

macOS: delete Hematite from Applications and the folder
`~/Library/Application Support/Hematite`.

Saved passwords stay in the keyring until you remove them (entries named
"Hematite: …").
</details>

## A quick tour

### Connections

Click **+** at the top of the sidebar, pick Oracle, PostgreSQL or MySQL, fill
in the details, **Test**, **Save**. Double-click a connection to connect; a
worksheet opens for it.

| Database | Ways to connect |
|----------|-----------------|
| **Oracle** | Service name or SID, TNS alias, EZConnect or a full descriptor, SYSDBA/SYSOPER, wallets (Autonomous Database cloud wallet zips included), OS or Kerberos login |
| **PostgreSQL** | Fields or a `postgresql://` URI, TLS with or without certificate check |
| **MySQL / MariaDB** | Fields or a `mysql://` URL, TLS with or without certificate check |

Connections from SQL Developer import in one step (File → Import from SQL
Developer). Several connections stay open side by side, and each has a second
session for browsing, so a long query never blocks the schema tree.

After two minutes without work, for example when the computer was asleep,
Hematite first checks that the connection still answers. If it does not answer
within a few seconds, it is closed instead of hanging for about 15 minutes,
and the next run connects again.

### Worksheets

- Syntax colouring, completion of tables, columns and aliases, formatting,
  find and replace, comment toggle, bind variable prompts (`:name`, `$1`, `?`).
- Type `GROUP BY` and the select items without an aggregate appear after it in
  grey, aliases dropped; <kbd>Tab</kbd> accepts them, <kbd>Esc</kbd> drops
  them. This needs no AI and no download.
- <kbd>Ctrl</kbd>+<kbd>Enter</kbd> runs the statement at the cursor;
  <kbd>F5</kbd> runs the script with SQL Developer's statement rules
  (`;`, `/`, blank lines, PL/SQL blocks, MySQL `DELIMITER`) and SQL*Plus
  commands (`SET SERVEROUTPUT`, `PROMPT`, `DESC`, `EXEC`).
- **Explain plan** (<kbd>F10</kbd>) and **autotrace** (<kbd>F6</kbd>): the
  plan with actual rows and times, plus session statistics on Oracle.
- DBMS_OUTPUT and `RAISE NOTICE` in their own pane; cancel stops the statement
  on the server.
- **Own session**: one click gives a worksheet its own connection and its own
  transaction (an unshared worksheet).

### Results and data

- Grids fetch more rows as you scroll; sort, filter, select cells or rows,
  copy as TSV, INSERT or JSON, show any result as a **bar, line or pie chart**.
- **Edit results in place** for single-table queries: change, add or delete
  rows, then **Save**. Rows are found again by ROWID, ctid or primary key.
- **Export** to CSV, TSV, Excel, JSON, INSERT, Markdown or HTML.
- **Import** CSV, TSV, Excel or JSON into a new table (types are guessed) or an
  existing one (columns matched by name); all rows or none.
- **Copy a table** with its rows to another connection, also to another kind
  of database: columns get the nearest type there.

### Schema objects

- A tree of tables, views, indexes, sequences, procedures, functions,
  packages, triggers, types and more, navigable with the arrow keys.
- The object viewer shows data, columns, constraints, indexes, triggers,
  grants, dependencies, details and DDL; PL/SQL, PostgreSQL functions and
  MySQL routines are editable and compile in place.
- **New and edit dialogs** for tables, views, indexes and sequences show the
  SQL before it runs.
- **ER diagram** of a schema (drag, pan, zoom, export as SVG) and **schema
  compare** between two schemas (columns, keys, indexes, views, code), which
  writes the script that makes the target match.

### Debugging and tests (Oracle)

- **PL/SQL debugger**: breakpoints on line numbers, continue, step over, into
  and out, watched variables and the call stack. Needs `DEBUG CONNECT SESSION`.
- **utPLSQL**: run the tests of a package or a whole schema; failures are marked.

### Reports, notebooks and more

- **Reports**: sessions (with "end session"), locks, storage, users, roles,
  scheduler jobs, parameters, top SQL, data dictionary checks; Oracle extras
  such as RMAN jobs, Data Pump export and import, APEX application export,
  and, only if you tick that your site is licensed, AWR, ASH and SQL Monitor.
  Save your own queries as reports, shown as a table or chart.
- **SQL notebooks** (`.sqlnb`): Markdown and SQL cells, results kept in the file.
- **PDF viewer**: <kbd>Ctrl</kbd>+<kbd>O</kbd> opens a PDF beside the code, for
  an exercise sheet or a schema; one button switches to the full page and back.
  Find and copy its text; open PDFs come back after a restart.
- **Git** for the folder of your worksheet files: status, diff, commit, pull, push.
- **SQLcl console** for Oracle (Liquibase `lb`, `ddl` and the rest), when
  SQLcl is installed.

### Design and theme

**Settings → Design** has two window layouts. **Original** is the default.
**Graphite** puts the connection in the top bar, finds tables, columns, past
queries and actions with <kbd>Ctrl</kbd>+<kbd>K</kbd>, marks a connection as
PROD, TEST, DEV or LAB, and shows results, errors and uncommitted changes beside
their statement. Both come in light, dark and OLED (pure black), or follow the
system.

### Updates

Hematite looks for a new release when it starts and every 12 hours after. When
there is one, a notification appears and the top bar shows **Update to …**.
Click it, or open **Settings → Updates**, and choose **Update now**: Hematite
downloads the release file for the way it was installed (MSI, app, AppImage,
tarball, RPM, .deb or Arch package), checks it against the release's
`SHA256SUMS`, installs it and restarts, after asking about uncommitted and
unsaved changes. Package updates (RPM, .deb, Arch) ask
for your password. **Help → Check for
updates** checks right away. A copy built from source only reports new versions;
update it with `git pull` and a new build.

## Keyboard shortcuts

On macOS, <kbd>Cmd</kbd> takes the place of <kbd>Ctrl</kbd>.

| Shortcut | Action |
|----------|--------|
| <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | Run the statement or selection |
| <kbd>F5</kbd> | Run as script |
| <kbd>F10</kbd> / <kbd>F6</kbd> | Explain plan / autotrace |
| <kbd>F11</kbd> / <kbd>F12</kbd> | Commit / roll back |
| <kbd>Ctrl</kbd>+<kbd>Space</kbd> | Complete |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> | Format SQL |
| <kbd>Ctrl</kbd>+<kbd>/</kbd> | Comment lines |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> / <kbd>Ctrl</kbd>+<kbd>H</kbd> | Find / replace |
| <kbd>Ctrl</kbd>+<kbd>N</kbd> / <kbd>Ctrl</kbd>+<kbd>O</kbd> / <kbd>Ctrl</kbd>+<kbd>S</kbd> | New worksheet / open / save |
| <kbd>F8</kbd> | SQL history |
| <kbd>Ctrl</kbd>+<kbd>B</kbd> | Show or hide the sidebar |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> | Find anything (Graphite design) |
| <kbd>F5</kbd> <kbd>F10</kbd> <kbd>F11</kbd> <kbd>Shift</kbd>+<kbd>F11</kbd> | In the debugger: continue, step over, into, out |

## AI tools (MCP)

`hematite mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server, so Claude Code, Claude Desktop, GitHub Copilot and other MCP clients can
look at the connections saved in Hematite: list schemas and objects, describe
tables, explain and run **read-only** queries.

AI features are off after a fresh install. Turn them on under **Settings → AI**
first; while they are off, `hematite mcp` does not start.

**Ghost text.** With AI on, **Settings → AI → Suggest the rest of the line**
shows the rest of the line you type in grey; Tab accepts it, Esc drops it. It
knows the columns of the tables in the statement and the other table names. A
local model (Qwen2.5-Coder 1.5B, Apache 2.0) runs in llama.cpp's
`llama-server` (MIT) on your computer: nothing is sent anywhere. Both are
downloaded once (about 1.7 GB) from Hugging Face and GitHub and checked against
pinned SHA-256 sums; the server needs about 2 GB of memory while it runs.

```bash
claude mcp add hematite -- hematite mcp          # Claude Code
```

Claude Desktop (`claude_desktop_config.json`) or VS Code (`.vscode/mcp.json`):

```json
{ "mcpServers": { "hematite": { "command": "/path/to/hematite", "args": ["mcp"] } } }
```

It uses connections whose password is saved in the keyring. Queries run in a
read-only transaction that is rolled back, so even a function with side
effects cannot change data.

## Privacy and security

- **Passwords are never written to disk.** The SQL history hides them. They live in the Keychain, the
  Windows Credential Manager or the desktop keyring; the connection file holds everything else.
- **No telemetry.** Hematite talks to the databases you connect to, to
  oracle.com when you agree to download Instant Client, and to
  `api.github.com` every 12 hours to look for a new release. That request
  carries nothing about you or your databases (GitHub sees your IP address,
  as with any web request). Turn it off under
  **Settings → Updates**; updates are downloaded only when you click
  **Update now**.
- **Destructive actions ask first**: dropping objects, ending sessions, closing
  with uncommitted or unsaved changes or while a statement runs. Schema compare scripts leave drops commented out.

Security issues: see [SECURITY.md](SECURITY.md).

## Troubleshooting

<details>
<summary><b>Oracle: "Oracle Instant Client not loaded"</b></summary>

Let Hematite download Instant Client when it offers, or point `ORACLE_HOME` at
an existing one. On Linux, install `libaio` (see Install).
</details>

<details>
<summary><b>The debugger waits and nothing happens</b></summary>

The user needs `DEBUG CONNECT SESSION` (and `DEBUG ANY PROCEDURE` for other
schemas' code), and the call must reach the unit. If Hematite was closed while
paused, the call aborts on its own after 15 minutes.
</details>

<details>
<summary><b>Autotrace says it needs SELECT_CATALOG_ROLE</b></summary>

Oracle's autotrace reads `V$MYSTAT`, `V$SESSION` and the plan statistics. Ask
for `SELECT_CATALOG_ROLE`, or use Explain plan, which needs no extra grant.
</details>

<details>
<summary><b>Windows: "Windows protected your PC"</b></summary>

The installer is not signed. Click **More info → Run anyway**. If Oracle
connections fail with a missing DLL, install the Visual C++ Redistributable
(see Install).
</details>

<details>
<summary><b>macOS: "Hematite can't be opened"</b></summary>

The build is not notarized. Use **Open Anyway** in System Settings → Privacy &
Security, or the `xattr` command from Install.
</details>

<details>
<summary><b>Reporting a bug</b></summary>

[Open an issue](../../issues/new/choose) with your OS, the database and its
version, what you did and what happened. Start Hematite from a terminal and
attach what it prints. Leave out passwords, host names and data you cannot share.
</details>

## Under the hood

<details>
<summary><b>How it works</b></summary>

```
egui window (worksheets, grids, tree, diagrams)
   │  one thread per database session
   ├── Oracle      oracle crate (ODPI-C) + Instant Client
   ├── PostgreSQL  postgres crate, TLS through rustls
   └── MySQL       mysql crate, TLS through rustls
hematite mcp       the same drivers over stdin/stdout for AI tools
```

- Every session runs on its own thread; the window never waits for the
  database. Result grids page through server-side cursors (MySQL rows stream
  from a helper thread), so big results stay small in memory.
- The PL/SQL debugger drives `DBMS_DEBUG` from a second session.
- The pure-Rust `oracle-rs` driver was tried first and dropped: it lost rows
  that contained NULLs and decoded ROWID, BINARY_DOUBLE and INTERVAL wrongly.
</details>

<details>
<summary><b>Configuration and data</b></summary>

| Path (Linux) | Contents |
|--------------|----------|
| `~/.config/hematite/connections.json` | Connections, without passwords |
| `~/.config/hematite/settings.json` | Settings |
| `~/.config/hematite/reports.json` | Your saved reports |
| `~/.local/share/hematite/history.jsonl` | SQL history |
| `~/.local/share/hematite/worksheets.json` | Open worksheets |
| `~/.local/share/hematite/pdfs.json` | Open PDFs: path and page |
| `~/.local/share/hematite/instantclient_*` | Downloaded Oracle Instant Client |
| `~/.local/share/hematite/update` | The last downloaded update |

`XDG_CONFIG_HOME` and `XDG_DATA_HOME` are honoured. On macOS everything is in
`~/Library/Application Support/Hematite`. On Windows the settings are in
`%APPDATA%\Hematite` and the history, open worksheets and the downloaded
Instant Client in `%LOCALAPPDATA%\Hematite`.
</details>

## Project status

**0.3.1**. Built and tested against Oracle Database 23ai
Free, PostgreSQL 18 and MySQL 8.4 on Fedora. The Windows and macOS builds are
made and tested by CI and have not run on a real Windows PC or Mac yet. Intel
Macs and ARM Windows are not built.

Known limits: Kerberos works for Oracle only; closing a MySQL result with many
unread rows reads the rest first; the SQLcl console and APEX export have not
been tried against a real SQLcl or APEX; updating in place has been tried
with the tarball only.

## Contributing

Bug reports and patches are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) covers
building, the test databases and the code layout.

## License

Copyright © 2026 Incept0s. Licensed under the [MIT License](LICENSE).
Hematite ships the [Inter](https://rsms.me/inter/) and
[JetBrains Mono](https://www.jetbrains.com/lp/mono/) fonts under the SIL Open
Font License 1.1 and [Phosphor](https://phosphoricons.com) icons under the MIT
License, plus the fallback fonts that egui bundles, and the Rust crates it is
built from (MIT, Apache 2.0, BSD, ISC and other permissive licenses). Their full
license texts are in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt), in
every package, and in **Hematite → About Hematite → Third-party licenses**.
Oracle, PostgreSQL and MySQL are trademarks of their owners; Hematite is not
affiliated with them.
