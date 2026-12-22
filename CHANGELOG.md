# Changelog

## 0.3.2 (2026-12-22)

New:

* **PDF viewer**: open a PDF with Ctrl+O and read it beside the code, or
  switch it to the full page. Its text can be found and copied, and open PDFs
  come back after a restart.
* **Graphite**: the sidebar slides open and shut. Drag its edge far enough in and
  it is gone, drag it back out from the icons and it returns.
* **Schema compare** also finds keys, foreign keys, checks and, on MySQL,
  indexes that differ, and its script changes them.
* Charts can show or hide each column, and the data bars of a number column can
  be turned off.
* Completion quotes names that need it and knows tables written with their
  schema. Find stays on the match while you type.
* SQLcl console: the arrow keys bring back earlier commands, and a button
  restarts it.
* Debugger: breakpoints in several units, which can be removed while it is paused.

Passwords and AI tools:

* A password in a connection URL was written to `connections.json`. It now goes
  to the keyring, also for connections you saved before.
* The SQL history hides passwords (`IDENTIFIED BY …`, `PASSWORD '…'`). Entries
  from before are cleaned at the first start.
* MCP server: a second statement behind the one to explain could change data.
  `explain` now takes a single query and runs in a read-only transaction, as
  `query` does.
* A password the database refused is asked for again. Leaving it blank in the
  connection form keeps the saved one.

Work that could get lost:

* Choosing another connection for a worksheet with its own session asks before
  that session's uncommitted changes are rolled back.
* Quitting, or closing a tab, while a statement runs asks first.
* "Update now" restarts Hematite the way you quit it: it asks about uncommitted
  and unsaved changes, and you can call it off.
* Saving a worksheet asks when its file was changed by another program.
* PostgreSQL: an edit to a row of a partitioned table could also change a row
  of another partition.
* MySQL: editing a table keeps defaults that are empty or look like a number
  (`''`, `'007'`), AUTO_INCREMENT, comments, collations, generated columns and
  prefix indexes. A routine that does not compile no longer replaces the old one.
* Saving edited rows refreshes only that result, saves the cell you are still
  typing in, and leaves an untouched NULL alone.
* A damaged `reports.json` is kept as a copy instead of being overwritten.

Copy, import and export:

* Copying a table within one kind of database keeps the column types. Between
  kinds, time zones, the time of an Oracle `DATE`, Oracle's `FLOAT`,
  `BINARY_FLOAT` and `BINARY_DOUBLE`, unsigned numbers and long text arrive
  whole, and booleans can be copied to MySQL.
* Text longer than 4000 bytes can be imported and copied into Oracle.
* JSON keeps the order of the columns, all digits of a decimal, and both of two
  columns with the same name. Long integers keep their digits in JSON and Excel.
* Import reads UTF-16 and Windows-1252, keeps values such as `00123` as text,
  and removes the new table when it fails.
* "Copy as INSERT" and the export name the real table.

Other fixes:

* PostgreSQL: nested comments and `BEGIN ATOMIC` bodies stay one statement. The
  DDL of a table shows identity and generated columns, and lists an index whose
  name is also a constraint's in another schema.
* MySQL: `5--3` is a sum, not a comment; autotrace shows the real error.
* `EXEC` and Explain work with bind variables. The tree and completion follow
  after DDL.
* Notebooks: "Run all" stops at an error, and cells cannot be moved while they
  run. Two Reports tabs no longer overwrite each other's queries.
* Git: renamed and deleted files can be committed, and the diff refreshes.
* Schema compare no longer mistakes part of a longer name for the schema.
* Graphite: the buttons above a table's rows stay on one line in a narrow window.
* Ctrl+N, Ctrl+O and Ctrl+W do nothing behind an open dialog.

## 0.3.1 (2026-12-20)

New:

* **Graphite, a second design** (Settings → Design; the original one stays the
  default). The connection sits in the top bar, Ctrl+K finds tables, columns,
  connections, past queries and actions, and each connection can be marked as
  PROD, TEST, DEV or LAB. Results, errors and uncommitted changes stand beside
  their statement, the selected table's columns and keys under the tree, and
  the result grid has data bars, sum and average.
* **OLED theme**: the dark theme on pure black, in both designs. The theme is
  now in the settings too.
* **The statement that is running** is highlighted in the editor.
* A new icon.

Transactions and saving:

* Dropping or compiling an object from the tree no longer commits the open
  transaction of your worksheets (Oracle and MySQL). It gives up after five
  seconds when a transaction holds the object.
* Edited rows are saved all or none. Before, a change that failed left the
  earlier ones in place.
* PostgreSQL with manual commit: a statement that fails undoes only itself, as
  in Oracle and MySQL. Before, it ended the whole transaction, and the commit
  after it still said "Commit complete."
* A commit that fails is always reported, also when disconnecting or quitting,
  and Hematite stays open then.
* Uncommitted changes are noticed after notebook cells, autotrace,
  `WITH … UPDATE` and your own `BEGIN`. Auto-commit cannot be turned on while
  there are any.
* Rows are fetched from and saved to the connection they came from, also after
  the worksheet was switched to another one.
* Changed rows, edited code and notebooks ask before they are lost when you
  close a tab, refresh, run again or quit. Clearing the SQL history asks too.
* A NULL cell stays NULL when you leave it without typing.

Other fixes:

* "Fetch all" says so when another statement has taken over the result, instead
  of passing off a part of the rows as all of them.
* Text and icons sit in the middle of buttons, fields and rows, and lines of
  text have more room.
* Settings, the connection form and the table editor fit small windows; the
  result tabs no longer overlap their buttons.
* Run shortcuts and Esc no longer reach behind an open dialog.
* A double click on a connection opens one worksheet, not two.
* A tab that opens scrolls into view when the tab bar is full.
* "Disconnect all" asks for every connection with uncommitted changes.
* Notebook cells run once the connection is there.
* Git works from a folder inside the repository and keeps the message when a
  commit fails.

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
