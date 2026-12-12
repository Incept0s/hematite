# Changelog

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
