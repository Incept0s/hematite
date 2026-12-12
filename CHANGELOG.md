# Changelog

## 0.2.2 (2026-12-13)

* Third-party licenses: the full license texts of the bundled fonts (Inter,
  JetBrains Mono, Phosphor and egui's fallback fonts) are in
  THIRD-PARTY-NOTICES.txt, in every package, and under
  **Hematite → About Hematite → Third-party licenses**.
* The worksheet toolbar fits down to the smallest window, with the sidebar
  open: when even icons do not fit, Auto-commit and the file tools, then the
  run and transaction buttons, move into a "more" (…) menu.
* README screenshots and the social preview show the 0.2.1 look.

## 0.2.1 (2026-12-12)

A polish release: type, icons, contrast and alignment.

* Inter and JetBrains Mono are built in, so every desktop gets the same type
  (the desktop's own fonts stay as a fallback for other scripts). Text is a
  little larger (13 px), titles and table headers are SemiBold.
* Icons use Phosphor's bold weight, which matches the text instead of looking
  faint next to it.
* Contrast: fields and buttons have a visible edge; checkboxes and radio
  buttons have a 3:1 outline and fill with the accent colour when ticked.
* Text in fields lines up with the labels beside it.
* The worksheet toolbar shows icons only when the window is too narrow for its
  labels, instead of wrapping onto a second line.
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
