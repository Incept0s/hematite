//! SQL text handling that needs no database: tokenizer, statement splitter,
//! bind detection and the SQL*Plus style feedback messages.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Hash)]
pub enum Dialect {
    Oracle,
    Postgres,
    MySql,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tok {
    Word,
    Quoted,
    Str,
    Comment,
    Number,
    Bind,
    Op,
    Space,
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Tok,
    pub start: usize,
    pub end: usize,
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$' || c == '#'
}

/// Advance `i` to the next char boundary at or after it, clamped to `s.len()`.
fn boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

pub fn tokenize(s: &str, d: Dialect) -> Vec<Token> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let next_char = |i: usize| s.get(i..).and_then(|r| r.chars().next());
    while i < s.len() {
        let c = next_char(i).unwrap();
        let start = i;
        let kind;
        if c.is_whitespace() {
            while let Some(c) = next_char(i).filter(|c| c.is_whitespace()) {
                i += c.len_utf8();
            }
            kind = Tok::Space;
        // MySQL wants a space behind the dashes: 5--3 is a sum
        } else if s[i..].starts_with("--") && (d != Dialect::MySql || b.get(i + 2).is_none_or(|b| *b <= b' ')) || (c == '#' && d == Dialect::MySql) {
            i = s[i..].find('\n').map_or(s.len(), |p| i + p);
            kind = Tok::Comment;
        } else if d == Dialect::MySql && (c == '\'' || c == '"' || c == '`') {
            // MySQL: backslash escapes in '...' and "..." strings, `...` identifiers
            let q = c as u8;
            i += 1;
            loop {
                match b.get(i) {
                    None => break,
                    Some(b'\\') if q != b'`' => i += 2,
                    Some(&x) if x == q && b.get(i + 1) == Some(&q) => i += 2,
                    Some(&x) if x == q => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            i = boundary(s, i);
            kind = if q == b'`' { Tok::Quoted } else { Tok::Str };
        } else if s[i..].starts_with("/*") {
            let mut depth = 1;
            i += 2;
            while depth > 0 && i < b.len() {
                match &b[i..(i + 2).min(b.len())] {
                    b"*/" => (depth, i) = (depth - 1, i + 2),
                    // only PostgreSQL's comments nest
                    b"/*" if d == Dialect::Postgres => (depth, i) = (depth + 1, i + 2),
                    _ => i += 1,
                }
            }
            kind = Tok::Comment;
        } else if d == Dialect::Oracle
            && (c == 'q' || c == 'Q')
            && b.get(i + 1) == Some(&b'\'')
            && i + 2 < s.len()
        {
            // q'[...]' alternative quoting
            let open = next_char(i + 2).unwrap();
            let close = match open {
                '[' => ']',
                '{' => '}',
                '(' => ')',
                '<' => '>',
                o => o,
            };
            let body = i + 2 + open.len_utf8();
            let pat: String = [close, '\''].iter().collect();
            i = s[body..].find(&pat).map_or(s.len(), |p| body + p + pat.len());
            kind = Tok::Str;
        } else if c == '\'' || ((c == 'E' || c == 'e') && d == Dialect::Postgres && b.get(i + 1) == Some(&b'\'')) {
            let backslash = c != '\'';
            i += if backslash { 2 } else { 1 };
            loop {
                match b.get(i) {
                    None => break,
                    Some(b'\\') if backslash => i += 2,
                    Some(b'\'') if b.get(i + 1) == Some(&b'\'') => i += 2,
                    Some(b'\'') => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            i = boundary(s, i);
            kind = Tok::Str;
        } else if c == '"' {
            i += 1;
            loop {
                match b.get(i) {
                    None => break,
                    Some(b'"') if b.get(i + 1) == Some(&b'"') => i += 2,
                    Some(b'"') => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            i = boundary(s, i);
            kind = Tok::Quoted;
        } else if c == '$' && d == Dialect::Postgres {
            // $tag$ ... $tag$ dollar quoting, or $1 parameter
            let rest = &s[i + 1..];
            let tag_len = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
            if rest.as_bytes().first().is_some_and(|c| c.is_ascii_digit()) {
                i += 1 + tag_len;
                kind = Tok::Bind;
            } else if rest[tag_len..].starts_with('$') {
                let tag = &s[i..i + tag_len + 2];
                let body = i + tag.len();
                i = s[body..].find(tag).map_or(s.len(), |p| body + p + tag.len());
                kind = Tok::Str;
            } else {
                i += 1;
                kind = Tok::Op;
            }
        } else if c == ':' && d == Dialect::Oracle && next_char(i + 1).is_some_and(is_ident) {
            i += 1;
            while let Some(c) = next_char(i).filter(|c| is_ident(*c)) {
                i += c.len_utf8();
            }
            kind = Tok::Bind;
        } else if c.is_ascii_digit() || (c == '.' && b.get(i + 1).is_some_and(|n| n.is_ascii_digit())) {
            while b.get(i).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
                i += 1;
            }
            if b.get(i).is_some_and(|c| *c == b'e' || *c == b'E')
                && b.get(i + 1).is_some_and(|c| c.is_ascii_digit() || *c == b'+' || *c == b'-')
            {
                i += 2;
                while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
            }
            kind = Tok::Number;
        } else if is_ident_start(c) {
            while let Some(c) = next_char(i).filter(|c| is_ident(*c)) {
                i += c.len_utf8();
            }
            kind = Tok::Word;
        } else {
            i += c.len_utf8();
            kind = Tok::Op;
        }
        out.push(Token { kind, start, end: i });
    }
    out
}

/// A statement found in a script: byte range of its text without the terminator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stmt {
    pub start: usize,
    pub end: usize,
}

impl Stmt {
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }
}

/// SQL*Plus commands that SQL Developer understands; they end at the line end.
const SQLPLUS: &[&str] = &[
    "SET", "PROMPT", "DESC", "DESCRIBE", "EXEC", "EXECUTE", "SPOOL", "CLEAR", "COLUMN", "COL", "TTITLE", "BTITLE",
    "BREAK", "COMPUTE", "PAUSE", "ACCEPT", "DEFINE", "UNDEFINE", "VARIABLE", "VAR", "PRINT", "WHENEVER", "SHOW",
    "REM", "REMARK", "CONNECT", "CONN", "DISCONNECT", "START", "CL", "SHO",
];

const PLSQL_OBJECTS: &[&str] = &["PROCEDURE", "FUNCTION", "PACKAGE", "TRIGGER", "TYPE", "LIBRARY", "JAVA"];

/// Upper-cased leading words of a statement, skipping comments.
pub fn leading_words(s: &str, d: Dialect, n: usize) -> Vec<String> {
    tokenize(s, d)
        .iter()
        .filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment))
        .take(n)
        .map(|t| s[t.start..t.end].to_uppercase())
        .collect()
}

/// The statement without the database passwords in it, for the history. What takes their place is
/// no SQL: run again, the statement fails instead of setting a wrong password.
pub fn hide_passwords(sql: &str, d: Dialect) -> String {
    let up = sql.to_uppercase();
    if !["IDENTIFIED", "PASSWORD", "CONN"].iter().any(|w| up.contains(w)) {
        return sql.to_string();
    }
    let toks: Vec<Token> = tokenize(sql, d).into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
    let words: Vec<String> = toks.iter().map(|t| if t.kind == Tok::Str { String::new() } else { sql[t.start..t.end].to_uppercase() }).collect();
    let word = |i: usize, back: usize| i.checked_sub(back).map_or("", |i| words[i].as_str());
    let lead = words.first().map_or("", String::as_str);
    let mut hide: Vec<(usize, usize)> = Vec::new();
    // SQL*Plus: CONNECT user/password@database
    if d == Dialect::Oracle
        && matches!(lead, "CONN" | "CONNECT")
        && let Some(at) = sql.find('/')
    {
        let end = sql[at + 1..].find(|c: char| c == '@' || c.is_whitespace()).map_or(sql.len(), |e| at + 1 + e);
        hide.push((at + 1, end));
    }
    let mut identified = false;
    for (i, t) in toks.iter().enumerate() {
        identified |= words[i] == "IDENTIFIED";
        // IDENTIFIED BY x [REPLACE y], BY VALUES 'x', WITH plugin BY 'x', WITH plugin AS 'x'
        let by = identified && matches!(word(i, 1), "BY" | "VALUES" | "AS" | "REPLACE") && !matches!(words[i].as_str(), "VALUES" | "PASSWORD");
        // PASSWORD 'x', SET PASSWORD FOR y = 'x', MASTER_PASSWORD = 'x', CONNECTION '... password=x'
        let text = t.kind == Tok::Str
            && (word(i, 1).ends_with("PASSWORD")
                || word(i, 1) == "CONNECTION"
                || matches!(word(i, 1), "=" | "(")
                    && (word(i, 2).ends_with("PASSWORD") && matches!(lead, "SET" | "CHANGE" | "START" | "ALTER") || lead == "SET" && words.get(1).is_some_and(|w| w == "PASSWORD")));
        if by || text {
            // an unquoted password may be several tokens, up to the next space
            let glued = toks[i + 1..].iter().zip(&words[i + 1..]).scan(t.end, |end, (n, w)| (n.start == *end && !matches!(w.as_str(), ";" | "," | ")")).then(|| { *end = n.end; n.end }));
            hide.push((t.start, glued.last().unwrap_or(t.end)));
        }
    }
    let mut out = String::with_capacity(sql.len());
    let mut last = 0;
    for (a, b) in hide.into_iter().filter(|(a, b)| a < b) {
        if a >= last {
            out.push_str(&sql[last..a]);
            out.push_str("<hidden>");
            last = b;
        }
    }
    out.push_str(&sql[last..]);
    out
}

fn is_plsql_start(words: &[String]) -> bool {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["DECLARE", ..] | ["BEGIN", ..] => true,
        ["CREATE", rest @ ..] => rest
            .iter()
            .find(|w| !matches!(**w, "OR" | "REPLACE" | "EDITIONABLE" | "NONEDITIONABLE" | "EDITIONING"))
            .is_some_and(|w| PLSQL_OBJECTS.contains(w)),
        _ => false,
    }
}

pub fn is_sqlplus(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    if first.starts_with('@') {
        return true;
    }
    if first == "SET" {
        return !matches!(words.get(1).map(String::as_str), Some("TRANSACTION" | "ROLE" | "CONSTRAINT" | "CONSTRAINTS"));
    }
    SQLPLUS.contains(&first.as_str())
}

/// A statement from the history as it goes back into a worksheet. Only PL/SQL
/// keeps its last semicolon when split; it ends with a slash.
pub fn terminated(sql: &str) -> String {
    if sql.trim_end().ends_with(';') { format!("{sql}\n/\n") } else { format!("{sql};\n") }
}

/// Split a script into statements the way SQL Developer does: `;` ends SQL,
/// a lone `/` line ends PL/SQL blocks, a blank line ends SQL outside
/// parentheses, and SQL*Plus commands end at the line end.
pub fn split(s: &str, d: Dialect) -> Vec<Stmt> {
    let toks = tokenize(s, d);
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut last_end = 0;
    let mut words: Vec<String> = Vec::new();
    let mut depth = 0i32;
    let mut mode_known = false;
    let (mut plsql, mut line_cmd) = (false, false);
    // MySQL client `DELIMITER` command; a custom one also turns off the blank-line rule
    let mut delim = String::from(";");
    let mut skip_until = 0;
    // open blocks of a PostgreSQL `BEGIN ATOMIC` body, whose statements belong to the CREATE
    let (mut atomic, mut after_begin) = (0, false);

    for (idx, t) in toks.iter().enumerate() {
        let text = &s[t.start..t.end];
        if t.start < skip_until {
            continue;
        }
        match t.kind {
            Tok::Space if start.is_some() => {
                let newlines = text.matches('\n').count();
                if newlines > 0 && !mode_known && d == Dialect::Oracle && is_sqlplus(&words) {
                    // SQL*Plus commands are one line, so the line end decides
                    mode_known = true;
                    line_cmd = true;
                }
                if (newlines > 0 && line_cmd) || (newlines >= 2 && !plsql && atomic == 0 && depth <= 0 && delim == ";") {
                    out.push(Stmt { start: start.take().unwrap(), end: last_end });
                }
                continue;
            }
            Tok::Space | Tok::Comment => continue,
            _ => {}
        }
        // a "/" alone on its line terminates the buffer (Oracle)
        if d == Dialect::Oracle && text == "/" {
            let line_start = s[..t.start].rfind('\n').map_or(0, |p| p + 1);
            let line_end = s[t.end..].find('\n').map_or(s.len(), |p| t.end + p);
            if s[line_start..t.start].trim().is_empty() && s[t.end..line_end].trim().is_empty() {
                if let Some(st) = start.take() {
                    out.push(Stmt { start: st, end: last_end });
                }
                continue;
            }
        }
        if d == Dialect::MySql {
            if delim != ";" && s[t.start..].starts_with(delim.as_str()) {
                if let Some(st) = start.take() {
                    out.push(Stmt { start: st, end: last_end });
                }
                skip_until = t.start + delim.len();
                continue;
            }
            if start.is_none() && t.kind == Tok::Word && text.eq_ignore_ascii_case("DELIMITER") {
                let line_end = s[t.end..].find('\n').map_or(s.len(), |p| t.end + p);
                let new = s[t.end..line_end].trim();
                if !new.is_empty() {
                    delim = new.to_string();
                }
                skip_until = line_end;
                continue;
            }
        }
        if start.is_none() {
            start = Some(t.start);
            words.clear();
            depth = 0;
            atomic = 0;
            mode_known = false;
            plsql = false;
            line_cmd = false;
        }
        if !mode_known {
            if t.kind == Tok::Word || (words.is_empty() && text == "@") {
                words.push(text.to_uppercase());
            }
            // decide once enough words are known, or at the first non-word
            let next_is_word = toks[idx + 1..]
                .iter()
                .find(|t| !matches!(t.kind, Tok::Space | Tok::Comment))
                .is_some_and(|t| t.kind == Tok::Word);
            if words.len() >= 6 || !next_is_word || t.kind != Tok::Word {
                mode_known = true;
                plsql = d == Dialect::Oracle && is_plsql_start(&words);
                line_cmd = d == Dialect::Oracle && is_sqlplus(&words);
            }
        }
        if d == Dialect::Postgres && t.kind == Tok::Word {
            let is = |w: &str| text.eq_ignore_ascii_case(w);
            if atomic == 0 {
                atomic = usize::from(after_begin && is("ATOMIC"));
            } else if is("CASE") {
                atomic += 1;
            } else if is("END") {
                atomic -= 1;
            }
            after_begin = is("BEGIN");
        }
        match text {
            "(" => depth += 1,
            ")" => depth -= 1,
            // SQL*Plus commands tolerate a trailing ';'
            ";" if line_cmd => continue,
            ";" if !plsql && atomic == 0 && delim == ";" => {
                out.push(Stmt { start: start.take().unwrap(), end: last_end });
                continue;
            }
            _ => {}
        }
        last_end = t.end;
    }
    if let Some(st) = start {
        out.push(Stmt { start: st, end: last_end });
    }
    out
}

/// The statement the cursor is in, or the closest one before it.
pub fn statement_at(stmts: &[Stmt], cursor: usize) -> Option<Stmt> {
    let mut best = stmts.first().copied();
    for (i, st) in stmts.iter().enumerate() {
        let next_start = stmts.get(i + 1).map_or(usize::MAX, |n| n.start);
        if cursor >= st.start && cursor < next_start {
            best = Some(*st);
        }
    }
    best
}

/// Bind variables of a statement, unique, in order: Oracle `:name`,
/// PostgreSQL `$1`, MySQL `?` (named "1", "2", ... by position).
/// Trigger bodies use `:new`/`:old`, so CREATE statements have none.
pub fn binds(stmt: &str, d: Dialect) -> Vec<String> {
    if leading_words(stmt, d, 1).first().is_some_and(|w| w == "CREATE") {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let toks = tokenize(stmt, d);
    if d == Dialect::MySql {
        let n = toks.iter().filter(|t| t.kind == Tok::Op && &stmt[t.start..t.end] == "?").count();
        return (1..=n).map(|i| i.to_string()).collect();
    }
    if d == Dialect::Postgres {
        let mut n: Vec<usize> = toks.iter().filter(|t| t.kind == Tok::Bind).filter_map(|t| stmt[t.start + 1..t.end].parse().ok()).collect();
        n.sort_unstable();
        n.dedup();
        return n.into_iter().map(|i| i.to_string()).collect();
    }
    for t in toks {
        if t.kind == Tok::Bind {
            let name = stmt[t.start + 1..t.end].to_string();
            if !out.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                out.push(name);
            }
        }
    }
    out
}

fn title_case(w: &str) -> String {
    let lower = w.to_lowercase().replace('_', " ");
    let mut c = lower.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The object type words and the (possibly qualified) object name after them.
fn object_after(stmt: &str, d: Dialect, skip: usize) -> (String, String) {
    let toks: Vec<Token> = tokenize(stmt, d)
        .into_iter()
        .filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment))
        .collect();
    const NOISE: &[&str] = &[
        "OR", "REPLACE", "EDITIONABLE", "NONEDITIONABLE", "EDITIONING", "UNIQUE", "BITMAP", "GLOBAL", "PRIVATE",
        "TEMPORARY", "TEMP", "PUBLIC", "FORCE", "NOFORCE", "IF", "NOT", "EXISTS", "UNLOGGED", "SHARDED", "DUPLICATED",
        "IMMUTABLE", "BLOCKCHAIN", "CONCURRENTLY",
    ];
    const TWO_WORD: &[&str] = &["MATERIALIZED", "PACKAGE", "TYPE", "DATABASE"];
    let up = |t: &Token| stmt[t.start..t.end].to_uppercase();
    let mut i = skip;
    while toks.get(i).is_some_and(|t| NOISE.contains(&up(t).as_str())) {
        i += 1;
    }
    let Some(t) = toks.get(i) else { return (String::new(), String::new()) };
    let mut kind = up(t);
    i += 1;
    if TWO_WORD.contains(&kind.as_str()) && toks.get(i).is_some_and(|t| matches!(up(t).as_str(), "VIEW" | "BODY" | "LINK")) {
        kind = format!("{kind} {}", up(&toks[i]));
        i += 1;
    }
    while toks.get(i).is_some_and(|t| NOISE.contains(&up(t).as_str())) {
        i += 1;
    }
    let mut name = String::new();
    while let Some(t) = toks.get(i) {
        let text = &stmt[t.start..t.end];
        match t.kind {
            Tok::Word if name.is_empty() || name.ends_with('.') => name.push_str(&text.to_uppercase()),
            Tok::Quoted if name.is_empty() || name.ends_with('.') => name.push_str(text.trim_matches(|c| c == '"' || c == '`')),
            Tok::Op if text == "." && !name.is_empty() => name.push('.'),
            _ => break,
        }
        i += 1;
    }
    (kind, name)
}

/// For CREATE of a PL/SQL unit: (ALL_ERRORS type, schema, name).
pub fn plsql_object(stmt: &str) -> Option<(String, Option<String>, String)> {
    let words = leading_words(stmt, Dialect::Oracle, 6);
    if words.first().map(String::as_str) != Some("CREATE") || !is_plsql_start(&words) {
        return None;
    }
    let (kind, name) = object_after(stmt, Dialect::Oracle, 1);
    let (schema, name) = match name.split_once('.') {
        Some((s, n)) => (Some(s.to_string()), n.to_string()),
        None => (None, name),
    };
    (!name.is_empty()).then_some((kind, schema, name))
}

/// SQL*Plus style feedback for a statement that returned no rows.
pub fn done_message(stmt: &str, d: Dialect) -> String {
    let words = leading_words(stmt, d, 3);
    let first = words.first().map(String::as_str).unwrap_or("");
    let verb = match first {
        "CREATE" => "created",
        "DROP" => "dropped",
        "ALTER" => "altered",
        "TRUNCATE" => "truncated",
        "RENAME" => return "Table renamed.".into(),
        "COMMENT" => return "Comment created.".into(),
        "GRANT" => return "Grant succeeded.".into(),
        "REVOKE" => return "Revoke succeeded.".into(),
        "COMMIT" | "END" => return "Commit complete.".into(),
        "ROLLBACK" | "ABORT" => return "Rollback complete.".into(),
        "SAVEPOINT" => return "Savepoint created.".into(),
        "BEGIN" | "START" if d != Dialect::Oracle => return "Transaction started.".into(),
        "USE" if d == Dialect::MySql => return "Database changed.".into(),
        "BEGIN" | "DECLARE" | "CALL" | "EXEC" | "EXECUTE" => return "PL/SQL procedure successfully completed.".into(),
        "ANALYZE" => return "Table analyzed.".into(),
        "PURGE" => return "Purge complete.".into(),
        "" => return "Statement executed.".into(),
        _ => return format!("{} completed.", title_case(first)),
    };
    let (kind, name) = object_after(stmt, d, 1);
    let verb = if verb == "created" && d == Dialect::Oracle && plsql_object(stmt).is_some() { "compiled" } else { verb };
    let kind = title_case(&kind);
    if name.is_empty() { format!("{kind} {verb}.") } else { format!("{kind} {name} {verb}.") }
}

/// Verb for DML row counts ("3 rows updated.").
pub fn dml_verb(stmt: &str, d: Dialect) -> Option<&'static str> {
    match leading_words(stmt, d, 1).first()?.as_str() {
        "INSERT" => Some("inserted"),
        "UPDATE" => Some("updated"),
        "DELETE" => Some("deleted"),
        "MERGE" => Some("merged"),
        _ => None,
    }
}

pub fn rows_message(n: u64, verb: &str) -> String {
    format!("{} {verb}.", count(n as usize, "row"))
}

/// "1 row", "2 rows".
pub fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Quote an identifier only when it needs it.
pub fn ident(name: &str, d: Dialect) -> String {
    let plain = name.chars().next().is_some_and(is_ident_start)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || (d == Dialect::Oracle && (c == '$' || c == '#')))
        && match d {
            Dialect::Oracle => name == name.to_uppercase(),
            Dialect::Postgres => name == name.to_lowercase(),
            Dialect::MySql => true,
        }
        && !RESERVED.contains(&name.to_uppercase().as_str());
    match d {
        _ if plain => name.to_string(),
        Dialect::MySql => format!("`{}`", name.replace('`', "``")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

pub fn qualified(schema: &str, name: &str, d: Dialect) -> String {
    format!("{}.{}", ident(schema, d), ident(name, d))
}

/// PostgreSQL `$n` / MySQL `?` parameters replaced by literals from `binds`
/// (named by position, as [`binds`] returns them).
pub fn inline_binds(stmt: &str, d: Dialect, binds: &[(String, Option<String>)]) -> String {
    let value = |name: &str| match binds.iter().find(|(n, _)| n == name) {
        Some((_, Some(v))) => literal_in(v, d),
        _ => "NULL".to_string(),
    };
    let mut out = String::with_capacity(stmt.len());
    let (mut last, mut pos) = (0, 0);
    for t in tokenize(stmt, d) {
        let text = &stmt[t.start..t.end];
        let name = match (d, t.kind) {
            (Dialect::Postgres, Tok::Bind) => text[1..].to_string(),
            (Dialect::MySql, Tok::Op) if text == "?" => {
                pos += 1;
                pos.to_string()
            }
            _ => continue,
        };
        out.push_str(&stmt[last..t.start]);
        out.push_str(&value(&name));
        last = t.end;
    }
    out.push_str(&stmt[last..]);
    out
}

pub fn literal(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// String literal for a dialect: MySQL also reads backslash escapes.
pub fn literal_in(v: &str, d: Dialect) -> String {
    if d == Dialect::MySql { literal(&v.replace('\\', "\\\\")) } else { literal(v) }
}

/// A `SELECT ... FROM one_table [alias] [WHERE/ORDER BY/...]` that can carry a
/// row id: no joins, grouping, DISTINCT, set operators or subqueries in FROM.
#[derive(Debug, PartialEq)]
pub struct SelectShape {
    /// The table as written (maybe qualified and quoted).
    pub table: String,
    /// Where a row id column goes: after SELECT and any hint comment.
    pub insert_at: usize,
    /// A leading bare `*`, which then needs a qualifier.
    pub star: Option<usize>,
    /// Alias or table name for that qualifier.
    pub qualifier: String,
}

pub fn single_table_select(stmt: &str, d: Dialect) -> Option<SelectShape> {
    let toks: Vec<Token> = tokenize(stmt, d).into_iter().filter(|t| t.kind != Tok::Space).collect();
    let text = |t: &Token| &stmt[t.start..t.end];
    let up = |t: &Token| text(t).to_uppercase();
    let first = toks.iter().position(|t| t.kind != Tok::Comment)?;
    if up(&toks[first]) != "SELECT" {
        return None;
    }
    let mut insert_at = toks[first].end;
    let mut i = first + 1;
    while toks.get(i).is_some_and(|t| t.kind == Tok::Comment) {
        insert_at = toks[i].end;
        i += 1;
    }
    let star = toks.get(i).filter(|t| text(t) == "*").map(|t| t.start);
    const NO: &[&str] = &["DISTINCT", "UNIQUE", "GROUP", "HAVING", "UNION", "INTERSECT", "EXCEPT", "MINUS", "JOIN", "CONNECT", "PIVOT", "UNPIVOT", "MODEL", "WINDOW", "INTO"];
    let mut depth = 0;
    let mut from = None;
    for (j, t) in toks.iter().enumerate().skip(i) {
        match text(t) {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ if depth == 0 && t.kind == Tok::Word => {
                let w = up(t);
                if NO.contains(&w.as_str()) {
                    return None;
                }
                if w == "FROM" && from.is_none() {
                    from = Some(j);
                }
            }
            _ => {}
        }
    }
    let mut j = from? + 1;
    // table: name or schema.name
    let start = toks.get(j).filter(|t| matches!(t.kind, Tok::Word | Tok::Quoted))?.start;
    let mut end = toks[j].end;
    j += 1;
    while toks.get(j).is_some_and(|t| text(t) == ".") && toks.get(j + 1).is_some_and(|t| matches!(t.kind, Tok::Word | Tok::Quoted)) {
        end = toks[j + 1].end;
        j += 2;
    }
    let table = stmt[start..end].to_string();
    const AFTER: &[&str] = &["WHERE", "ORDER", "FETCH", "FOR", "LIMIT", "OFFSET"];
    let mut qualifier = table.clone();
    if toks.get(j).is_some_and(|t| up(t) == "AS") {
        j += 1;
    }
    if let Some(t) = toks.get(j).filter(|t| matches!(t.kind, Tok::Word | Tok::Quoted) && !AFTER.contains(&up(t).as_str())) {
        qualifier = text(t).to_string();
        j += 1;
    }
    // what follows the table must be a plain clause (or nothing, or a terminator)
    match toks.get(j) {
        None => {}
        Some(t) if text(t) == ";" => {}
        Some(t) if t.kind == Tok::Word && AFTER.contains(&up(t).as_str()) => {}
        _ => return None,
    }
    Some(SelectShape { table, insert_at, star, qualifier })
}

/// A select item that calls one of these stays out of GROUP BY.
const AGGREGATES: &[&str] = &[
    "COUNT", "SUM", "AVG", "MIN", "MAX", "LISTAGG", "STRING_AGG", "ARRAY_AGG", "GROUP_CONCAT", "JSON_ARRAYAGG",
    "JSON_OBJECTAGG", "JSON_AGG", "JSONB_AGG", "XMLAGG", "MEDIAN", "STDDEV", "STDDEV_POP", "STDDEV_SAMP", "VARIANCE",
    "VAR_POP", "VAR_SAMP", "BIT_AND", "BIT_OR", "BIT_XOR", "BOOL_AND", "BOOL_OR", "EVERY", "COLLECT", "CORR",
    "PERCENTILE_CONT", "PERCENTILE_DISC", "APPROX_COUNT_DISTINCT",
];

/// For a statement that so far ends in GROUP BY: its select items that call no
/// aggregate, without their aliases, as the GROUP BY needs them.
pub fn group_by_columns(prefix: &str, d: Dialect) -> Option<String> {
    let toks: Vec<Token> = tokenize(prefix, d).into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
    let text = |t: &Token| &prefix[t.start..t.end];
    let up = |t: &Token| text(t).to_uppercase();
    let n = toks.len();
    if n < 2 || up(&toks[n - 2]) != "GROUP" || up(&toks[n - 1]) != "BY" {
        return None;
    }
    // the SELECT and FROM at the GROUP BY's own depth, so subqueries do not count
    let mut depth = 0;
    let depths: Vec<i32> = toks
        .iter()
        .map(|t| {
            depth -= (text(t) == ")") as i32;
            let here = depth;
            depth += (text(t) == "(") as i32;
            here
        })
        .collect();
    let at = depths[n - 1];
    let select = (0..n - 2).rev().find(|&i| depths[i] == at && up(&toks[i]) == "SELECT")?;
    let from = (select + 1..n - 2).find(|&i| depths[i] == at && up(&toks[i]) == "FROM")?;
    let mut first = select + 1;
    while toks.get(first).is_some_and(|t| matches!(up(t).as_str(), "DISTINCT" | "ALL" | "UNIQUE")) {
        first += 1;
    }
    let mut out: Vec<String> = Vec::new();
    let mut item = first;
    for i in first..=from {
        if i < from && !(depths[i] == at && text(&toks[i]) == ",") {
            continue;
        }
        let mut t = &toks[item..i];
        item = i + 1;
        let calls = |w: &[&str]| t.windows(2).any(|p| p[0].kind == Tok::Word && w.contains(&up(&p[0]).as_str()) && text(&p[1]) == "(");
        // window functions, and scalar subqueries (Oracle allows no subquery in GROUP BY)
        let analytic = t.iter().any(|x| matches!(up(x).as_str(), "OVER" | "SELECT"));
        let plain_value = t.len() == 1 && matches!(t[0].kind, Tok::Number | Tok::Str | Tok::Bind);
        if t.is_empty() || calls(AGGREGATES) || analytic || plain_value || text(&t[t.len() - 1]) == "*" {
            continue;
        }
        // alias: `expr AS name` or `expr name`
        let k = t.len();
        if k >= 3 && up(&t[k - 2]) == "AS" {
            t = &t[..k - 2];
        } else if k >= 2
            && matches!(t[k - 1].kind, Tok::Word | Tok::Quoted)
            && !matches!(up(&t[k - 1]).as_str(), "END" | "NULL" | "TRUE" | "FALSE")
            && (matches!(t[k - 2].kind, Tok::Word | Tok::Quoted | Tok::Number | Tok::Str) || text(&t[k - 2]) == ")")
        {
            t = &t[..k - 1];
        }
        // the tokens as written, with one space wherever there was white space or a comment
        let mut s = String::new();
        for (j, x) in t.iter().enumerate() {
            if j > 0 && x.start > t[j - 1].end {
                s.push(' ');
            }
            s.push_str(text(x));
        }
        out.push(s);
    }
    (!out.is_empty()).then(|| out.join(", "))
}

/// The statement with `rid` as its first column; a bare `*` becomes `qualifier.*`.
pub fn with_row_id(stmt: &str, s: &SelectShape, rid: &str) -> String {
    let mut out = format!("{} {rid},", &stmt[..s.insert_at]);
    match s.star {
        Some(p) => {
            out.push_str(&stmt[s.insert_at..p]);
            out.push_str(&format!("{}.*", s.qualifier));
            out.push_str(&stmt[p + 1..]);
        }
        None => out.push_str(&stmt[s.insert_at..]),
    }
    out
}

/// Line and column (1-based) of a byte offset.
pub fn line_col(s: &str, offset: usize) -> (usize, usize) {
    let offset = boundary(s, offset);
    let before = &s[..offset];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

const RESERVED: &[&str] = &[
    "SELECT", "FROM", "WHERE", "TABLE", "ORDER", "GROUP", "BY", "USER", "LEVEL", "SIZE", "DATE", "NUMBER", "COMMENT",
    "INDEX", "VIEW", "UNION", "ALL", "AND", "OR", "NOT", "NULL", "AS", "IN", "IS", "ON", "TO", "WITH", "CHECK", "FOR",
    "DEFAULT", "DESC", "ASC", "UPDATE", "DELETE", "INSERT", "INTO", "VALUES", "SET", "MODE", "ROWID", "ROWNUM",
    "START", "CONNECT", "UID", "FILE", "ACCESS", "RESOURCE", "SESSION", "OPTION", "PRIOR", "ROW", "ROWS", "LOCK",
];

pub const KEYWORDS: &[&str] = &[
    "ACCESS", "ADD", "ALL", "ALTER", "ANALYZE", "AND", "ANY", "AS", "ASC", "AUTHID", "BEGIN", "BETWEEN", "BODY",
    "BOOLEAN", "BULK", "BY", "CASCADE", "CASE", "CAST", "CHAR", "CHECK", "CLOB", "BLOB", "CLOSE", "COLLECT", "COLUMN",
    "COMMENT", "COMMIT", "CONNECT", "CONSTRAINT", "CONSTANT", "CONTINUE", "CREATE", "CROSS", "CURRENT", "CURSOR",
    "DATABASE", "DATE", "DECIMAL", "DECLARE", "DEFAULT", "DEFERRABLE", "DELETE", "DESC", "DISTINCT", "DO", "DROP",
    "EACH", "ELSE", "ELSIF", "END", "ESCAPE", "EXCEPT", "EXCEPTION", "EXECUTE", "EXISTS", "EXIT", "EXPLAIN",
    "EXTENSION", "FETCH", "FIRST", "FLOAT", "FOR", "FORALL", "FOREIGN", "FROM", "FULL", "FUNCTION", "GLOBAL", "GOTO",
    "GRANT", "GROUP", "HAVING", "IDENTITY", "IF", "IMMEDIATE", "IN", "INDEX", "INNER", "INSERT", "INTEGER",
    "INTERSECT", "INTERVAL", "INTO", "IS", "JOIN", "KEY", "LANGUAGE", "LAST", "LATERAL", "LEFT", "LIKE", "LIMIT",
    "LOOP", "MATCHED", "MATERIALIZED", "MERGE", "MINUS", "MODIFY", "NATURAL", "NEXT", "NOCOPY", "NOT", "NOWAIT",
    "NULL", "NULLS", "NUMBER", "NUMERIC", "OF", "OFFSET", "ON", "ONLY", "OPEN", "OR", "ORDER", "OTHERS", "OUT",
    "OUTER", "OVER", "PACKAGE", "PARTITION", "PIPELINED", "PRAGMA", "PRIMARY", "PRIOR", "PROCEDURE", "PUBLIC",
    "RAISE", "RANGE", "RECORD", "REFERENCES", "REFRESH", "RENAME", "REPLACE", "RETURN", "RETURNING", "RETURNS",
    "REVOKE", "RIGHT", "ROLLBACK", "ROW", "ROWNUM", "ROWS", "ROWTYPE", "SAVEPOINT", "SCHEMA", "SELECT", "SEQUENCE",
    "SERIAL", "SET", "SOME", "START", "SYNONYM", "TABLE", "TEMPORARY", "TEXT", "THEN", "TIES", "TIMESTAMP", "TO",
    "TRIGGER", "TRUNCATE", "TYPE", "UNION", "UNIQUE", "UNTIL", "UPDATE", "USING", "VALUES", "VARCHAR", "VARCHAR2",
    "NVARCHAR2", "VIEW", "WHEN", "WHERE", "WHILE", "WINDOW", "WITH", "WITHIN", "ZONE", "TRUE", "FALSE", "LOCAL",
    "BINARY_INTEGER", "PLS_INTEGER", "VARRAY", "OBJECT", "ENABLE", "DISABLE", "PURGE", "BIGINT", "SMALLINT", "INT",
    "JSONB", "JSON", "UUID", "BYTEA", "RAW", "LONG", "CHARACTER", "VARYING", "PRECISION", "DOUBLE", "REAL",
    "ROLE", "USER", "IDENTIFIED", "TABLESPACE", "QUOTA", "UNLIMITED", "CONSTRAINTS", "INCLUDING", "ATOMIC", "LOG",
];

pub const FUNCTIONS: &[&str] = &[
    "ABS", "ADD_MONTHS", "AVG", "CEIL", "COALESCE", "CONCAT", "COUNT", "CURRENT_DATE", "CURRENT_TIMESTAMP", "DECODE",
    "DENSE_RANK", "EXTRACT", "FLOOR", "GREATEST", "INITCAP", "INSTR", "LAG", "LEAD", "LEAST", "LENGTH", "LISTAGG",
    "LOWER", "LPAD", "LTRIM", "MAX", "MIN", "MOD", "MONTHS_BETWEEN", "NOW", "NULLIF", "NVL", "NVL2", "RANK",
    "REGEXP_LIKE", "REGEXP_REPLACE", "REGEXP_SUBSTR", "ROUND", "ROW_NUMBER", "RPAD", "RTRIM", "SIGN",
    "STRING_AGG", "SUBSTR", "SUBSTRING", "SUM", "SYSDATE", "SYSTIMESTAMP", "TO_CHAR", "TO_DATE", "TO_NUMBER",
    "TO_TIMESTAMP", "TRIM", "TRUNC", "UPPER", "DBMS_OUTPUT", "PUT_LINE", "SQLERRM", "SQLCODE", "LAST_DAY",
    "NEXT_DAY", "ARRAY_AGG", "JSON_AGG", "DATE_TRUNC", "AGE", "GEN_RANDOM_UUID", "NEXTVAL", "CURRVAL",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str, d: Dialect) -> Vec<String> {
        split(s, d).iter().map(|st| st.text(s).to_string()).collect()
    }

    #[test]
    fn history_hides_passwords() {
        use Dialect::*;
        for (d, sql, want) in [
            (Oracle, "create user a identified by tiger#1! quota 1M on users", "create user a identified by <hidden> quota 1M on users"),
            (Oracle, "ALTER USER a IDENTIFIED BY \"New pw\" REPLACE \"old\";", "ALTER USER a IDENTIFIED BY <hidden> REPLACE <hidden>;"),
            (Oracle, "alter user a identified by values 'S:1F'", "alter user a identified by values <hidden>"),
            (Oracle, "create database link l connect to u identified by p using 'db'", "create database link l connect to u identified by <hidden> using 'db'"),
            (Oracle, "conn scott/tiger@db", "conn scott/<hidden>@db"),
            (Oracle, "select 1/2 from dual connect by level < 3", "select 1/2 from dual connect by level < 3"),
            (Postgres, "alter role a with password 'it''s' valid until '2030-01-01'", "alter role a with password <hidden> valid until '2030-01-01'"),
            (Postgres, "create user mapping for a server s options (user 'u', password 'p')", "create user mapping for a server s options (user 'u', password <hidden>)"),
            (MySql, "CREATE USER 'a'@'%' IDENTIFIED WITH caching_sha2_password BY 'p\\'q'", "CREATE USER 'a'@'%' IDENTIFIED WITH caching_sha2_password BY <hidden>"),
            (MySql, "SET PASSWORD FOR 'a'@'%' = PASSWORD('p')", "SET PASSWORD FOR 'a'@'%' = PASSWORD(<hidden>)"),
            (MySql, "CHANGE MASTER TO MASTER_HOST='h', MASTER_PASSWORD='p'", "CHANGE MASTER TO MASTER_HOST='h', MASTER_PASSWORD=<hidden>"),
            // a column of that name is data like any other
            (Postgres, "update users set password = 'x' where id = 1", "update users set password = 'x' where id = 1"),
        ] {
            assert_eq!(hide_passwords(sql, d), want);
        }
    }

    #[test]
    fn comments_by_dialect() {
        let s = "select 1 /* a /* ; */ ; */ + 1; select 2";
        assert_eq!(split(s, Dialect::Postgres).len(), 2);
        assert_eq!(split(s, Dialect::Oracle).len(), 3);
        assert_eq!(split("select 5--3; select 2", Dialect::MySql).len(), 2);
        assert_eq!(split("select 5 -- 3; select 2", Dialect::MySql).len(), 1);
        assert_eq!(split("select 1 /* ä", Dialect::Postgres).len(), 1);
        let f = "create function f(a int) returns int begin atomic\n select 1;\n\n select case when a > 1 then 2 end;\nend; begin; select 3; end;";
        assert_eq!(split(f, Dialect::Postgres).len(), 4);
    }

    #[test]
    fn splits_semicolons_and_blank_lines() {
        let s = "select 1 from dual;\nselect 'a;b' from dual ;\n\nselect 3\nfrom dual\n\nselect 4 from dual";
        assert_eq!(
            texts(s, Dialect::Oracle),
            ["select 1 from dual", "select 'a;b' from dual", "select 3\nfrom dual", "select 4 from dual"]
        );
    }

    #[test]
    fn blank_line_inside_parens_does_not_split() {
        let s = "select *\nfrom (\n\nselect 1 from dual)";
        assert_eq!(texts(s, Dialect::Oracle), [s]);
    }

    #[test]
    fn history_goes_back_as_one_statement() {
        for sql in ["select 1 from dual", "begin\n  null;\nend;"] {
            let text = terminated(sql);
            let back: Vec<_> = split(&text, Dialect::Oracle).iter().map(|s| s.text(&text).to_string()).collect();
            assert_eq!(back, [sql]);
        }
    }

    #[test]
    fn plsql_blocks_end_at_slash() {
        let s = "create or replace\nprocedure p as\nbegin\n  null;\n\n  null;\nend;\n/\nbegin p; end;\n/\nselect 1 from dual;";
        assert_eq!(
            texts(s, Dialect::Oracle),
            [
                "create or replace\nprocedure p as\nbegin\n  null;\n\n  null;\nend;",
                "begin p; end;",
                "select 1 from dual"
            ]
        );
    }

    #[test]
    fn sqlplus_commands_end_at_line() {
        let s = "set serveroutput on\ndesc emp;\nselect 1 from dual;\nset transaction read only;";
        assert_eq!(
            texts(s, Dialect::Oracle),
            ["set serveroutput on", "desc emp", "select 1 from dual", "set transaction read only"]
        );
    }

    #[test]
    fn comments_and_quotes_hide_terminators() {
        let s = "-- a; b\nselect q'[x;y]' /* ; */ from dual; select \"a;\" from t";
        assert_eq!(texts(s, Dialect::Oracle), ["select q'[x;y]' /* ; */ from dual", "select \"a;\" from t"]);
    }

    #[test]
    fn row_id_injection() {
        let s = single_table_select("select * from scott.emp e where deptno = 10 order by 1", Dialect::Oracle).unwrap();
        assert_eq!((s.table.as_str(), s.qualifier.as_str()), ("scott.emp", "e"));
        assert_eq!(with_row_id("select * from scott.emp e where deptno = 10 order by 1", &s, "ROWID AS \"ROWID$\""), "select ROWID AS \"ROWID$\", e.* from scott.emp e where deptno = 10 order by 1");
        let q = "SELECT /*+ first_rows */ ename, sal FROM emp";
        let s = single_table_select(q, Dialect::Oracle).unwrap();
        assert_eq!(with_row_id(q, &s, "ROWID"), "SELECT /*+ first_rows */ ROWID, ename, sal FROM emp");
        assert_eq!(single_table_select("select * from t as x limit 5", Dialect::Postgres).unwrap().qualifier, "x");
        for no in [
            "select a from t join u on 1 = 1",
            "select a from t, u",
            "select distinct a from t",
            "select a, count(*) from t group by a",
            "select a from (select a from t)",
            "select a from t union select a from u",
            "with x as (select 1 from dual) select * from x",
            "update t set a = 1",
        ] {
            assert_eq!(single_table_select(no, Dialect::Oracle), None, "{no}");
        }
        // subqueries elsewhere are fine
        assert!(single_table_select("select a from t where b in (select b from u)", Dialect::Oracle).is_some());
    }

    #[test]
    fn mysql_delimiter_and_quotes() {
        let s = "select 'a\\'; b', `x;y` from t; # c;\nDELIMITER //\ncreate procedure p()\nbegin\n  select 1;\n\n  select 2;\nend //\nDELIMITER ;\nselect \"q;\" from t;";
        let st = texts(s, Dialect::MySql);
        assert_eq!(st.len(), 3, "{st:?}");
        assert!(st[1].starts_with("create procedure") && st[1].ends_with("end"), "{st:?}");
        assert_eq!(st[2], "select \"q;\" from t");
        assert_eq!(ident("My_tab", Dialect::MySql), "My_tab");
        assert_eq!(ident("order", Dialect::MySql), "`order`");
        assert_eq!(literal_in("a\\b'c", Dialect::MySql), "'a\\\\b''c'");
    }

    #[test]
    fn postgres_dollar_quotes() {
        let s = "create function f() returns int as $$\nbegin\n  return 1;\n\nend;\n$$ language plpgsql;\nselect $1::int;";
        let st = texts(s, Dialect::Postgres);
        assert_eq!(st.len(), 2, "{st:?}");
        assert!(st[0].ends_with("language plpgsql"));
    }

    #[test]
    fn cursor_lookup() {
        let s = "select 1 from dual;\nselect 2 from dual;";
        let st = split(s, Dialect::Oracle);
        assert_eq!(statement_at(&st, 3).unwrap().text(s), "select 1 from dual");
        assert_eq!(statement_at(&st, 19).unwrap().text(s), "select 1 from dual");
        assert_eq!(statement_at(&st, 25).unwrap().text(s), "select 2 from dual");
    }

    #[test]
    fn bind_detection() {
        assert_eq!(binds("select * from t where a = :a and b = :B and c = :a and d := 1", Dialect::Oracle), ["a", "B"]);
        assert!(binds("create trigger x before insert on t for each row begin :new.a := 1; end;", Dialect::Oracle).is_empty());
        assert!(binds("select '::x', a::int from t", Dialect::Postgres).is_empty());
        assert_eq!(binds("select $2, $1, $2 from t", Dialect::Postgres), ["1", "2"]);
        assert_eq!(binds("select ? from t where a = ? and b = '?'", Dialect::MySql), ["1", "2"]);
        let b = [("1".to_string(), Some("it's".to_string())), ("2".to_string(), None)];
        assert_eq!(inline_binds("select $1, $2::int", Dialect::Postgres, &b), "select 'it''s', NULL::int");
        assert_eq!(inline_binds("select ? from t where a = ?", Dialect::MySql, &b), "select 'it''s' from t where a = NULL");
    }

    #[test]
    fn messages() {
        let o = Dialect::Oracle;
        assert_eq!(done_message("create table emp (id number)", o), "Table EMP created.");
        assert_eq!(done_message("CREATE OR REPLACE PACKAGE BODY scott.pkg AS", o), "Package body SCOTT.PKG compiled.");
        assert_eq!(done_message("drop materialized view \"Mv\"", o), "Materialized view Mv dropped.");
        assert_eq!(done_message("begin null; end;", o), "PL/SQL procedure successfully completed.");
        assert_eq!(done_message("create unique index ix on t(a)", o), "Index IX created.");
        assert_eq!(done_message("create table if not exists t (a int)", Dialect::Postgres), "Table T created.");
        assert_eq!(rows_message(1, "inserted"), "1 row inserted.");
        assert_eq!(
            plsql_object("create or replace editionable package body s.p is"),
            Some(("PACKAGE BODY".into(), Some("S".into()), "P".into()))
        );
    }

    #[test]
    fn identifiers() {
        assert_eq!(ident("EMP", Dialect::Oracle), "EMP");
        assert_eq!(ident("emp", Dialect::Oracle), "\"emp\"");
        assert_eq!(ident("emp", Dialect::Postgres), "emp");
        assert_eq!(ident("Order", Dialect::Postgres), "\"Order\"");
        assert_eq!(ident("user", Dialect::Postgres), "\"user\"");
        assert_eq!(line_col("ab\ncd", 4), (2, 2));
    }

    #[test]
    fn group_by_suggestion() {
        let g = |s: &str| group_by_columns(s, Dialect::Oracle);
        assert_eq!(g("select d.dname, e.job, count(*) n, sum(e.sal) from emp e join dept d on d.deptno = e.deptno group by").as_deref(), Some("d.dname, e.job"));
        assert_eq!(g("SELECT DISTINCT upper(ename) AS u, 'x', COUNT(*) FROM emp GROUP BY ").as_deref(), Some("upper(ename)"));
        assert_eq!(g("select case when sal > 1000 then 'hi' else 'lo' end, -- band\n count(*) from emp group by").as_deref(), Some("case when sal > 1000 then 'hi' else 'lo' end"));
        assert_eq!(g("select x from (select deptno, max(sal) m from emp group by").as_deref(), Some("deptno"));
        assert_eq!(g("select deptno, (select count(*) from dept) c, avg(sal) from emp group by").as_deref(), Some("deptno"));
        assert_eq!(g("select count(*) from emp group by"), None);
        assert_eq!(g("select deptno from emp where"), None);
    }
}
