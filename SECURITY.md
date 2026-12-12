# Security

## Reporting a problem

Please report security problems privately through GitHub's
[security advisories](../../security/advisories/new) for this repository, not
in a public issue. Describe what you found and how to reproduce it.

## What counts

* A password written to disk, a log, a crash report or the process list.
* `hematite mcp` changing data, or reaching connections without a saved password.
* SQL that Hematite generates (row edits, imports, copies, DDL dialogs, schema
  compare scripts) that can be steered into a different statement by data or
  object names.
* Any action that changes or drops data without showing it first.

## Design choices

* Passwords live only in the Keychain (macOS) or the desktop keyring (Linux).
* `hematite mcp` accepts single read-only statements and runs them inside a
  read-only transaction that is rolled back.
* Generated statements quote identifiers and literals; values for row edits on
  Oracle are bound, not inlined.
* Ending a session and dropping objects ask for confirmation; schema compare
  scripts leave drops commented out.
