# Changelog

## 0.3.0 (2026-12-18)

* **Ghost text.** Right after `GROUP BY`, the select items without an
  aggregate appear in grey; Tab takes them, Esc drops them. This needs no AI.
  With AI on, **Settings → AI → Suggest the rest of the line** shows the rest
  of any line from a local model (Qwen2.5-Coder 1.5B in llama.cpp, about
  1.7 GB, downloaded once on request and checked against pinned SHA-256
  sums). Nothing is sent anywhere.
* **AI switch.** AI features are off after a fresh install. While they are
  off, `hematite mcp` does not start. If you use Hematite with Claude Code or
  another MCP client, turn them on under **Settings → AI** after updating.
* **Error lines.** Every statement that fails gets a red line and its error
  message beside the code, not only the first one; PL/SQL compile errors too.
* **Fonts.** Pick the interface and editor font from the fonts installed on
  your computer (Settings); Inter and JetBrains Mono stay the default.
* **After sleep.** A connection that died while the computer slept no longer
  hangs the next query for about 15 minutes: after two idle minutes Hematite
  checks it first and, if it does not answer within a few seconds, closes it;
  the next run connects again.
* **Snippets.** Ready-made SQL per database in the editor's right-click menu
  and the toolbar's "more" menu.
* **SQLcl.** The SQLcl console offers to download SQLcl from oracle.com when
  it is missing.
* **Look.** Every dialog has the same title bar with a round close button;
  hover fades in and out; the keyboard shortcuts window shows keys as keycaps
  and lists the ones it was missing. The About page is new: links, the
  settings and data folders with copy and open buttons, and the licenses.
* **Licenses.** The license texts of the Rust crates Hematite is built from
  are in THIRD-PARTY-NOTICES.txt, in every package and under About.

## 0.2.2 (2026-12-15)

* Oracle connections send a keepalive probe every minute (`expire_time=1`),
  so firewalls and routers no longer drop them while idle. Before, a query on
  such a connection hung for about 15 minutes.
* A connection that is gone (ORA-03113, ORA-03135, a killed session, DPI-1010
  and the like, or the PostgreSQL and MySQL equivalents) is marked as not
  connected with a message; the next run connects again.
* DESCRIBE reads the columns from the query itself instead of the ALL_* views:
  one round trip, so it is fast on large shared databases too.

## 0.2.1 (2026-12-13)

A polish release: type, icons, contrast and alignment, and the license texts
of the bundled fonts.

* Inter and JetBrains Mono are built in, so every desktop gets the same type
  (the desktop's own fonts stay as a fallback for other scripts). Text is a
  little larger (13 px), titles and table headers are SemiBold.
* Icons use Phosphor's bold weight, which matches the text instead of looking
  faint next to it.
* Contrast: fields and buttons have a visible edge; checkboxes and radio
  buttons have a 3:1 outline and fill with the accent colour when ticked.
* Text in fields lines up with the labels beside it.
* The worksheet toolbar fits down to the smallest window, with the sidebar
  open: it shows icons only when its labels do not fit, then moves Auto-commit
  and the file tools, then the run and transaction buttons, into a "more" (…)
  menu, instead of wrapping onto a second line or clipping.
* Long names in the sidebar end with "…" instead of being cut off.
* The find bar, object viewer and notebook line up with the toolbar; dialog
  fields reach the right edge; the New table form has one label column.
* Menus show shortcuts in a right-aligned column (Cmd on macOS). Escape closes
  Settings, About, Keyboard shortcuts and SQL history.
* Result grids: the header row has its own colour; the row-number header is
  right-aligned.
* Debugger: source lines are spaced like the editor and long lines scroll.
* No scroll bar over the tabs when many tabs are open.
* Drop and End session prompts show their SQL as code; About names MySQL.
* Third-party licenses: the full license texts of the bundled fonts (Inter,
  JetBrains Mono, Phosphor and egui's fallback fonts) are in
  THIRD-PARTY-NOTICES.txt, in every package, and under
  **Hematite → About Hematite → Third-party licenses**.
* README screenshots and the social preview show the new look.

## 0.2.0 (2026-12-12)

* Windows 10 and 11 (x64), with a per-user MSI installer.
* Linux: .deb for Ubuntu 24.04+ and Debian 13+, a package for Arch Linux,
  and an AppImage.
* Copy and paste now work with other programs (system clipboard).
* The minimize, maximize and close buttons were missing on Linux desktops
  without GNOME's settings schemas (KDE, Xfce and others).
* Updates: Hematite checks GitHub for a new release at start and every 12
  hours, shows a notice, and installs the update in place from
  Settings → Updates after checking it against the release's SHA256SUMS.
  The check can be turned off there.

## 0.1.0 (2026-12-12)

First version.

* Oracle, PostgreSQL and MySQL/MariaDB; TLS for PostgreSQL and MySQL; Oracle
  wallets and OS/Kerberos login; import from SQL Developer.
* Worksheets with completion, formatting, scripts, binds, explain plan,
  autotrace, DBMS_OUTPUT and unshared sessions.
* Result grids with editing, charts, export (CSV, TSV, Excel, JSON, INSERT,
  Markdown, HTML) and import (CSV, TSV, Excel, JSON).
* Schema tree with keyboard navigation, object viewer, create and alter dialogs.
* ER diagrams, schema compare with a sync script, table copy across databases.
* PL/SQL debugger, utPLSQL runner, reports and DBA views, SQL notebooks, Git
  panel, SQLcl console, APEX export.
* `hematite mcp`, a read-only MCP server for AI tools.
* Linux (RPM for Fedora, tarball for the rest) and macOS (Apple Silicon) builds.
