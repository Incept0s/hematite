//! Everything that is written to disk: connections, settings, history, open
//! worksheets. Passwords go to the system keyring: the macOS Keychain, the
//! Windows Credential Manager, or the desktop keyring through `secret-tool`.

use crate::db::ConnectParams;
use crate::sql::Dialect;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The user's home folder (USERPROFILE on Windows).
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// A command for a helper program. On Windows it gets no console window:
/// a GUI app starting curl, tar, git or SQLcl would flash one otherwise.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Open a file or web page with the system's default program.
pub fn open(target: impl AsRef<OsStr>) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = command(opener).arg(target).spawn();
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
        .join("hematite")
}

/// macOS keeps settings and data together in Application Support.
fn mac_dir() -> PathBuf {
    home().join("Library/Application Support/Hematite")
}

/// Windows: settings roam with the profile (APPDATA), the downloaded Oracle client stays local (LOCALAPPDATA).
fn win_dir(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(home).join("Hematite")
}

pub fn config_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        mac_dir()
    } else if cfg!(windows) {
        win_dir("APPDATA")
    } else {
        xdg("XDG_CONFIG_HOME", ".config")
    }
}

pub fn data_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        mac_dir()
    } else if cfg!(windows) {
        win_dir("LOCALAPPDATA")
    } else {
        xdg("XDG_DATA_HOME", ".local/share")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ConnConfig {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub params: ConnectParams,
    pub save_password: bool,
    pub color: Option<[u8; 3]>,
    pub autocommit: bool,
    /// Oracle option packs the site is licensed for; reports that need them stay off otherwise.
    #[serde(default)]
    pub diagnostics_pack: bool,
    #[serde(default)]
    pub tuning_pack: bool,
    /// Shown as a tag in the Graphite design.
    #[serde(default)]
    pub env: Option<Env>,
}

impl ConnConfig {
    pub fn new(dialect: Dialect) -> Self {
        let (port, service) = match dialect {
            Dialect::Oracle => (1521, "FREEPDB1"),
            Dialect::Postgres => (5432, "postgres"),
            Dialect::MySql => (3306, ""),
        };
        ConnConfig {
            id: new_id(),
            name: String::new(),
            params: ConnectParams {
                dialect: Some(dialect),
                host: "localhost".into(),
                port,
                service: service.into(),
                ..Default::default()
            },
            save_password: true,
            color: None,
            autocommit: dialect != Dialect::Oracle,
            diagnostics_pack: false,
            tuning_pack: false,
            env: None,
        }
    }

    pub fn dialect(&self) -> Dialect {
        self.params.dialect.unwrap_or(Dialect::Oracle)
    }

    /// "user@host:port/service" for subtitles.
    pub fn summary(&self) -> String {
        let p = &self.params;
        if !p.connect_string.trim().is_empty() {
            let url = split_password(&p.connect_string).map_or_else(|| p.connect_string.trim().to_string(), |(url, _)| url);
            return format!("{}@{url}", p.user);
        }
        format!("{}@{}:{}/{}", p.user, p.host, p.port, p.service)
    }
}

/// A connection URL, or PostgreSQL's `key=value` list, without the password in it; and that password.
pub fn split_password(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    let url = s.split_once("://");
    if let Some((scheme, rest)) = url {
        // an @ in the password belongs in %40; where it is not, the last one before the path ends it
        let host = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let path = rest.find('?').unwrap_or(rest.len());
        let at = rest[..host].rfind('@').or_else(|| rest[..path].find('@'));
        if let Some((user, password)) = at.and_then(|at| rest[..at].split_once(':')) {
            return Some((format!("{scheme}://{user}{}", &rest[at.unwrap_or(0)..]), percent_decode(password)));
        }
    }
    // password=... as a parameter
    let lower = s.to_ascii_lowercase();
    let (at, _) = lower.match_indices("password").find(|(i, _)| {
        s[..*i].chars().next_back().is_none_or(|c| if url.is_some() { matches!(c, '?' | '&') } else { c.is_whitespace() })
            && s[i + 8..].trim_start().starts_with('=')
    })?;
    let value = at + 8 + s[at + 8..].find('=')? + 1;
    let (end, password) = if url.is_some() {
        let end = s[value..].find(['&', '#']).map_or(s.len(), |e| value + e);
        (end, percent_decode(&s[value..end]))
    } else {
        let value = s.len() - s[value..].trim_start().len();
        let quoted = s[value..].starts_with('\'');
        let (mut end, mut password) = (s.len(), String::new());
        let mut chars = s[value..].char_indices().skip(usize::from(quoted));
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' => password.extend(chars.next().map(|(_, c)| c)),
                '\'' if quoted => {
                    end = value + i + 1;
                    break;
                }
                c if !quoted && c.is_whitespace() => {
                    end = value + i;
                    break;
                }
                c => password.push(c),
            }
        }
        (end, password)
    };
    // with the separator behind it, or else the one in front
    let rest = s[end..].trim_start_matches(|c: char| c == '&' || c.is_whitespace());
    let left = format!("{}{rest}", &s[..at]);
    Some((left.trim_end_matches(|c: char| rest.is_empty() && (c == '&' || c == '?' || c.is_whitespace())).to_string(), password))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match s.get(i + 1..i + 3).filter(|_| b[i] == b'%').and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(c) => (out.push(c), i += 3),
            None => (out.push(b[i]), i += 1),
        };
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn new_id() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{:x}{:04x}", t.as_nanos(), std::process::id() & 0xffff)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ThemePref {
    System,
    Light,
    Dark,
    /// Dark on pure black.
    Oled,
}

impl ThemePref {
    pub const ALL: [ThemePref; 4] = [ThemePref::System, ThemePref::Light, ThemePref::Dark, ThemePref::Oled];

    pub fn label(self) -> &'static str {
        match self {
            ThemePref::System => "Follow system",
            ThemePref::Light => "Light",
            ThemePref::Dark => "Dark",
            ThemePref::Oled => "OLED",
        }
    }
}

/// How the window looks: colours, icons and layout.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Design {
    #[default]
    Original,
    /// Also read for a design this version does not know, or all settings would be lost.
    #[serde(other)]
    Graphite,
}

/// What a connection is for. Production is marked so that it cannot be overlooked.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Env {
    Prod,
    Test,
    Dev,
    Lab,
}

impl Env {
    pub const ALL: [Env; 4] = [Env::Prod, Env::Test, Env::Dev, Env::Lab];

    pub fn label(self) -> &'static str {
        match self {
            Env::Prod => "PROD",
            Env::Test => "TEST",
            Env::Dev => "DEV",
            Env::Lab => "LAB",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Rows per fetch in result grids.
    pub fetch_size: usize,
    /// Rows printed per query in script output.
    pub script_rows: usize,
    pub editor_font: f32,
    pub theme: ThemePref,
    pub design: Design,
    pub null_text: String,
    pub capture_output: bool,
    pub sidebar: bool,
    /// Folder with tnsnames.ora and sqlnet.ora; empty means $TNS_ADMIN.
    pub tns_admin: String,
    /// SQLcl launcher (`sql`); empty means look on the PATH.
    pub sqlcl: String,
    /// Ask GitHub for a newer release every 12 hours.
    pub update_check: bool,
    /// Interface font; None is the bundled Inter.
    pub ui_font: Option<FontPick>,
    /// Editor and grid font; None is the bundled JetBrains Mono.
    pub mono_font: Option<FontPick>,
    /// Main AI switch; off keeps `hematite mcp` from starting.
    pub ai: bool,
    /// Ghost text from the local model (only while `ai` is on).
    pub ai_complete: bool,
}

/// One face in a font file (a .ttc holds several).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FontFace {
    pub file: PathBuf,
    pub index: u32,
}

/// An installed font family: its regular face, a semibold one for headings
/// if the family has one, and whether all its glyphs are equally wide.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FontPick {
    pub family: String,
    pub regular: FontFace,
    pub semibold: Option<FontFace>,
    pub mono: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            fetch_size: 200,
            script_rows: 5000,
            editor_font: 14.0,
            theme: ThemePref::System,
            design: Design::Original,
            null_text: "(null)".into(),
            capture_output: true,
            sidebar: true,
            tns_admin: String::new(),
            sqlcl: String::new(),
            update_check: true,
            ui_font: None,
            mono_font: None,
            ai: false,
            ai_complete: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryItem {
    pub at: String,
    pub conn: String,
    pub sql: String,
    pub ok: bool,
    pub ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SavedSheet {
    pub conn: Option<String>,
    pub title: String,
    pub path: Option<PathBuf>,
    pub text: String,
    /// The file content when it was last saved, to know if the text is dirty.
    pub saved: Option<String>,
}

pub struct Store {
    pub conns: Vec<ConnConfig>,
    pub settings: Settings,
    pub history: Vec<HistoryItem>,
}

const HISTORY_KEEP: usize = 5000;

pub fn read_json<T: for<'a> Deserialize<'a> + Default>(path: &Path) -> T {
    match std::fs::read(path) {
        Ok(s) => serde_json::from_slice(&s).unwrap_or_else(|e| {
            // keep the unreadable file instead of overwriting it later
            let _ = std::fs::copy(path, path.with_extension("json.broken"));
            eprintln!("hematite: {}: {e}", path.display());
            T::default()
        }),
        Err(_) => T::default(),
    }
}

/// Write via a temp file and rename, so a crash never leaves half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(tmp, path)
}

impl Store {
    pub fn load() -> Store {
        let history = std::fs::read_to_string(data_dir().join("history.jsonl"))
            .map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect::<Vec<HistoryItem>>())
            .unwrap_or_default();
        let skip = history.len().saturating_sub(HISTORY_KEEP);
        Store {
            conns: read_json(&config_dir().join("connections.json")),
            settings: read_json(&config_dir().join("settings.json")),
            history: history.into_iter().skip(skip).collect(),
        }
    }

    /// Take the passwords out of the files that earlier versions left them in: connection URLs go
    /// without, theirs into the keyring, and the history hides them.
    pub fn clean_passwords(&mut self) {
        let mut moved = false;
        for c in &mut self.conns {
            // one the keyring refuses stays, or it would be lost
            if let Some((url, password)) = split_password(&c.params.connect_string)
                && (password_get(&c.id).is_some() || password_set(&c.id, &c.name, &password).is_ok())
            {
                (c.params.connect_string, c.save_password, moved) = (url, true, true);
                // a name made from the URL has it too
                c.name = split_password(&c.name).map_or_else(|| c.name.clone(), |(name, _)| name);
            }
        }
        if moved && let Err(e) = self.save_conns() {
            eprintln!("hematite: connections.json: {e}");
        }
        // lines too old to be loaded go: they were not looked at
        let mut hidden = std::fs::read_to_string(data_dir().join("history.jsonl")).is_ok_and(|t| t.lines().count() > HISTORY_KEEP);
        for h in &mut self.history {
            let conn = split_password(&h.conn).map_or_else(|| h.conn.clone(), |(conn, _)| conn);
            let d = self.conns.iter().find(|c| conn.starts_with(&c.name)).map_or(Dialect::Oracle, ConnConfig::dialect);
            let sql = crate::sql::hide_passwords(&h.sql, d);
            hidden |= sql != h.sql || conn != h.conn;
            (h.sql, h.conn) = (sql, conn);
        }
        if hidden {
            self.write_history();
        }
    }

    fn write_history(&self) {
        let text: String = self.history.iter().map(|h| serde_json::to_string(h).unwrap_or_default() + "\n").collect();
        let _ = write_atomic(&data_dir().join("history.jsonl"), text.as_bytes());
    }

    pub fn save_conns(&self) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(&self.conns).map_err(|e| e.to_string())?;
        write_atomic(&config_dir().join("connections.json"), &json).map_err(|e| e.to_string())
    }

    pub fn save_settings(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(&self.settings) {
            let _ = write_atomic(&config_dir().join("settings.json"), &json);
        }
    }

    pub fn add_history(&mut self, item: HistoryItem) {
        let path = data_dir().join("history.jsonl");
        let _ = std::fs::create_dir_all(data_dir());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{}", serde_json::to_string(&item).unwrap_or_default());
        }
        self.history.push(item);
        if self.history.len() > HISTORY_KEEP * 2 {
            // compact the file once it holds twice what we keep
            self.history.drain(..self.history.len() - HISTORY_KEEP);
            self.write_history();
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        let _ = std::fs::remove_file(data_dir().join("history.jsonl"));
    }

    pub fn conn(&self, id: &str) -> Option<&ConnConfig> {
        let id = base_id(id);
        self.conns.iter().find(|c| c.id == id)
    }
}

pub fn load_sheets() -> Vec<SavedSheet> {
    read_json(&data_dir().join("worksheets.json"))
}

pub fn save_sheets(sheets: &[SavedSheet]) {
    if let Ok(json) = serde_json::to_vec(sheets) {
        let _ = write_atomic(&data_dir().join("worksheets.json"), &json);
    }
}

/// An open PDF, to come back with the worksheets.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SavedPdf {
    pub path: PathBuf,
    /// Counts from 0.
    pub page: usize,
    pub beside: bool,
}

pub fn load_pdfs() -> Vec<SavedPdf> {
    read_json(&data_dir().join("pdfs.json"))
}

pub fn save_pdfs(pdfs: &[SavedPdf]) {
    if let Ok(json) = serde_json::to_vec(pdfs) {
        let _ = write_atomic(&data_dir().join("pdfs.json"), &json);
    }
}

/// An unshared worksheet connects as `<id>#<sheet>`: its own sessions, the
/// settings and password of connection `<id>`.
pub fn base_id(id: &str) -> &str {
    id.split_once('#').map_or(id, |(b, _)| b)
}

// ---- keyring --------------------------------------------------------------

#[cfg(target_os = "macos")]
pub fn password_get(id: &str) -> Option<String> {
    String::from_utf8(security_framework::passwords::get_generic_password("Hematite", id).ok()?).ok()
}

#[cfg(target_os = "macos")]
pub fn password_set(id: &str, _label: &str, password: &str) -> Result<(), String> {
    security_framework::passwords::set_generic_password("Hematite", id, password.as_bytes())
        .map_err(|e| format!("The Keychain refused the password: {e}"))
}

#[cfg(target_os = "macos")]
pub fn password_clear(id: &str) {
    let _ = security_framework::passwords::delete_generic_password("Hematite", id);
}

#[cfg(windows)]
pub fn password_get(id: &str) -> Option<String> {
    keyring::Entry::new("Hematite", id).ok()?.get_password().ok()
}

#[cfg(windows)]
pub fn password_set(id: &str, _label: &str, password: &str) -> Result<(), String> {
    keyring::Entry::new("Hematite", id)
        .and_then(|e| e.set_password(password))
        .map_err(|e| format!("The Credential Manager refused the password: {e}"))
}

#[cfg(windows)]
pub fn password_clear(id: &str) {
    if let Ok(e) = keyring::Entry::new("Hematite", id) {
        let _ = e.delete_credential();
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn password_get(id: &str) -> Option<String> {
    let out = Command::new("secret-tool").args(["lookup", "application", "hematite", "connection", id]).output().ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn password_set(id: &str, label: &str, password: &str) -> Result<(), String> {
    use std::process::Stdio;
    let mut child = Command::new("secret-tool")
        .args(["store", &format!("--label=Hematite: {label}"), "application", "hematite", "connection", id])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("secret-tool not available ({e}); the password was not saved"))?;
    child.stdin.take().unwrap().write_all(password.as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("Keyring refused the password: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn password_clear(id: &str) {
    let _ = Command::new("secret-tool").args(["clear", "application", "hematite", "connection", id]).status();
}

// ---- SQL Developer import ---------------------------------------------------

/// Parse the part of a JDBC thin URL after `@` into connect params.
pub fn parse_jdbc(url: &str, p: &mut ConnectParams) {
    let rest = url.split_once('@').map_or(url, |(_, r)| r).trim();
    if let Some(ez) = rest.strip_prefix("//") {
        let (hostport, service) = ez.split_once('/').unwrap_or((ez, ""));
        let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "1521"));
        p.host = host.into();
        p.port = port.parse().unwrap_or(1521);
        p.service = service.into();
        p.use_sid = false;
    } else if rest.starts_with('(') {
        p.connect_string = rest.into();
    } else if let [host, port, sid] = rest.split(':').collect::<Vec<_>>()[..] {
        p.host = host.into();
        p.port = port.parse().unwrap_or(1521);
        p.service = sid.into();
        p.use_sid = true;
    } else {
        p.connect_string = rest.into();
    }
}

/// Connections saved by Oracle SQL Developer (without passwords).
pub fn sqldeveloper_connections() -> Vec<ConnConfig> {
    let home = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(home).join("SQL Developer")
    } else {
        home().join(".sqldeveloper")
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("system"))
        .flat_map(|e| std::fs::read_dir(e.path()).into_iter().flatten().flatten())
        .filter(|e| e.file_name().to_string_lossy().starts_with("o.jdeveloper.db.connection"))
        .map(|e| e.path().join("connections.json"))
        .filter(|p| p.exists())
        .collect();
    files.sort();
    let Some(newest) = files.last() else { return Vec::new() };
    let Ok(v) = std::fs::read_to_string(newest).map(|s| serde_json::from_str::<serde_json::Value>(&s)) else {
        return Vec::new();
    };
    let Ok(v) = v else { return Vec::new() };
    let mut out = Vec::new();
    for c in v["connections"].as_array().into_iter().flatten() {
        let info = &c["info"];
        let s = |k: &str| info[k].as_str().unwrap_or("").to_string();
        if !s("driver").is_empty() && !s("driver").contains("oracle") {
            continue;
        }
        let mut cfg = ConnConfig::new(Dialect::Oracle);
        cfg.name = c["name"].as_str().unwrap_or("Imported").to_string();
        cfg.params.user = s("user");
        cfg.params.role = s("role").to_uppercase();
        if !s("customUrl").is_empty() {
            parse_jdbc(&s("customUrl"), &mut cfg.params);
        } else {
            cfg.params.host = s("hostname");
            cfg.params.port = s("port").parse().unwrap_or(1521);
            if !s("serviceName").is_empty() {
                cfg.params.service = s("serviceName");
            } else {
                cfg.params.service = s("sid");
                cfg.params.use_sid = true;
            }
        }
        out.push(cfg);
    }
    out
}

// ---- Oracle Instant Client ----------------------------------------------------

#[cfg(all(unix, not(target_os = "macos")))]
const IC_URL: &str = "https://download.oracle.com/otn_software/linux/instantclient/instantclient-basiclite-linuxx64.zip";
#[cfg(windows)]
const IC_URL: &str = "https://download.oracle.com/otn_software/nt/instantclient/instantclient-basiclite-windows.zip";
#[cfg(target_os = "macos")]
const IC_URL: &str = "https://download.oracle.com/otn_software/mac/instantclient/instantclient-basiclite-macos-arm64.dmg";

fn has_client(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("libclntsh.so") || n.starts_with("libclntsh.dylib") || n.eq_ignore_ascii_case("oci.dll")
        })
}

/// The Instant Client directory to load, if one is installed in a known place.
/// `None` lets ODPI-C search the usual library path.
pub fn instant_client_dir() -> Option<PathBuf> {
    let home = home();
    // macOS: Oracle's install_ic.sh copies the client to ~/Downloads
    let mut roots = vec![data_dir(), home.join(".local/opt"), PathBuf::from("/opt/oracle"), home.join("Downloads")];
    if let Some(oh) = std::env::var_os("ORACLE_HOME") {
        roots.insert(0, PathBuf::from(oh));
    }
    for root in roots {
        if root.join("lib").is_dir() && has_client(&root.join("lib")) {
            return Some(root.join("lib"));
        }
        let mut found: Vec<PathBuf> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("instantclient")) && has_client(p))
            .collect();
        found.sort();
        if let Some(p) = found.pop() {
            return Some(p);
        }
    }
    // RPM installs
    let mut rpm: Vec<PathBuf> = std::fs::read_dir("/usr/lib/oracle")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("client64/lib"))
        .filter(|p| has_client(p))
        .collect();
    rpm.sort();
    rpm.pop()
}

/// Copy Instant Client out of Oracle's macOS disk image into `dir`.
fn install_dmg(dmg: &Path, dir: &Path) -> bool {
    let mnt = dir.join("dmg-mount");
    let _ = std::fs::create_dir_all(&mnt);
    let attached = Command::new("hdiutil")
        .args(["attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mnt)
        .arg(dmg)
        .status()
        .is_ok_and(|s| s.success());
    if !attached {
        return false;
    }
    // the files sit at the volume root or in one sub folder
    let src = if has_client(&mnt) {
        Some(mnt.clone())
    } else {
        std::fs::read_dir(&mnt).into_iter().flatten().flatten().map(|e| e.path()).find(|p| has_client(p))
    };
    let ok = src.is_some_and(|src| {
        let name = src
            .file_name()
            .filter(|n| n.to_string_lossy().starts_with("instantclient"))
            .map_or_else(|| "instantclient_mac".into(), |n| n.to_owned());
        Command::new("cp").arg("-R").arg(&src).arg(dir.join(name)).status().is_ok_and(|s| s.success())
    });
    let _ = Command::new("hdiutil").args(["detach", "-quiet"]).arg(&mnt).status();
    let _ = std::fs::remove_dir(&mnt);
    ok
}

/// Windows 10 and 11 ship bsdtar, which reads zip files.
#[cfg(windows)]
fn unzip(zip: &Path, dir: &Path) -> bool {
    command("tar").arg("-xf").arg(zip).arg("-C").arg(dir).status().is_ok_and(|s| s.success())
}

#[cfg(not(windows))]
fn unzip(zip: &Path, dir: &Path) -> bool {
    match Command::new("unzip").arg("-qo").arg(zip).arg("-d").arg(dir).status() {
        Ok(s) => s.success(),
        Err(_) => Command::new("python3")
            .args(["-I", "-m", "zipfile", "-e"])
            .arg(zip)
            .arg(dir)
            .status()
            .is_ok_and(|s| s.success()),
    }
}

const SQLCL_URL: &str = "https://download.oracle.com/otn_software/java/sqldeveloper/sqlcl-latest.zip";

/// SQLcl as [`download_sqlcl`] leaves it in the data dir.
pub fn sqlcl_in_data_dir() -> PathBuf {
    data_dir().join("sqlcl").join("bin").join(if cfg!(windows) { "sql.exe" } else { "sql" })
}

/// Download the latest SQLcl from oracle.com into the data dir; returns its launcher.
pub fn download_sqlcl() -> Result<PathBuf, String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let zip = dir.join("sqlcl.zip");
    let st = command("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&zip)
        .arg(SQLCL_URL)
        .status()
        .map_err(|e| format!("curl is needed to download: {e}"))?;
    if !st.success() {
        return Err(format!("Download failed ({st}). URL: {SQLCL_URL}"));
    }
    // jars of an older version would stay on SQLcl's class path
    let _ = std::fs::remove_dir_all(dir.join("sqlcl"));
    let ok = unzip(&zip, &dir);
    let _ = std::fs::remove_file(&zip);
    if !ok {
        return Err("Could not unpack the archive.".into());
    }
    let sql = sqlcl_in_data_dir();
    // python's zipfile, the fallback unpacker, drops the executable bit
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&sql, std::fs::Permissions::from_mode(0o755));
    }
    if sql.is_file() { Ok(sql) } else { Err("Archive unpacked but sqlcl/bin/sql was not found.".into()) }
}

/// Unpack a cloud wallet zip into the data dir; returns the wallet folder.
pub fn unpack_wallet(zip: &Path) -> Result<PathBuf, String> {
    let name = zip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "wallet".into());
    let dir = data_dir().join("wallets").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if !unzip(zip, &dir) {
        return Err(format!("Could not unpack {}.", zip.display()));
    }
    Ok(dir)
}

/// The TNS_ADMIN folder from the settings, read before the Oracle client starts.
pub fn tns_admin() -> String {
    read_json::<Settings>(&config_dir().join("settings.json")).tns_admin
}

/// Download and unpack Instant Client Basic Light into the data dir.
pub fn download_instant_client() -> Result<PathBuf, String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let zip = dir.join(if cfg!(target_os = "macos") { "instantclient.dmg" } else { "instantclient.zip" });
    let st = command("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&zip)
        .arg(IC_URL)
        .status()
        .map_err(|e| format!("curl is needed to download: {e}"))?;
    if !st.success() {
        return Err(format!("Download failed ({st}). URL: {IC_URL}"));
    }
    let ok = if cfg!(target_os = "macos") { install_dmg(&zip, &dir) } else { unzip(&zip, &dir) };
    let _ = std::fs::remove_file(&zip);
    if !ok {
        return Err("Could not unpack the archive.".into());
    }
    instant_client_dir().ok_or_else(|| "Archive unpacked but the Oracle client library was not found.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_design_keeps_the_other_settings() {
        let s: Settings = serde_json::from_str(r#"{"design":"Later","fetch_size":77}"#).unwrap();
        assert_eq!((s.design, s.fetch_size), (Design::Graphite, 77));
        let s: Settings = serde_json::from_str(r#"{"design":"Original"}"#).unwrap();
        assert_eq!(s.design, Design::Original);
    }

    #[test]
    fn jdbc_urls() {
        let mut p = ConnectParams::default();
        parse_jdbc("jdbc:oracle:thin:@//db.example.org:1522/PDB1", &mut p);
        assert_eq!((p.host.as_str(), p.port, p.service.as_str(), p.use_sid), ("db.example.org", 1522, "PDB1", false));
        let mut p = ConnectParams::default();
        parse_jdbc("jdbc:oracle:thin:@host:1521:ORCL", &mut p);
        assert_eq!((p.host.as_str(), p.service.as_str(), p.use_sid), ("host", "ORCL", true));
        let mut p = ConnectParams::default();
        parse_jdbc("jdbc:oracle:thin:@(DESCRIPTION=(ADDRESS=(HOST=h)))", &mut p);
        assert_eq!(p.connect_string, "(DESCRIPTION=(ADDRESS=(HOST=h)))");
    }

    #[test]
    fn passwords_leave_the_url() {
        for (url, left, password) in [
            ("postgres://demo:s%40c%2F1@h:5432/db?sslmode=require", "postgres://demo@h:5432/db?sslmode=require", "s@c/1"),
            ("mysql://root:a:b@h/db", "mysql://root@h/db", "a:b"),
            ("mysql://root:p@ss@h/db", "mysql://root@h/db", "p@ss"),
            ("postgres://u:p/w@h/db", "postgres://u@h/db", "p/w"),
            ("postgresql://h/db?user=u&password=x&sslmode=require", "postgresql://h/db?user=u&sslmode=require", "x"),
            ("postgresql://h/db?password=x", "postgresql://h/db", "x"),
            ("host=h password = 'a \\'b' user=u", "host=h user=u", "a 'b"),
            ("host=h password=x", "host=h", "x"),
        ] {
            assert_eq!(split_password(url), Some((left.into(), password.into())), "{url}");
            assert_eq!(split_password(left), None, "{left}");
        }
        for url in ["sales_high", "//h:1521/svc", "postgres://u@h/db", "(DESCRIPTION=(HOST=h))", "tcps://h:1522/s?wallet_location=/x", "mysql://h:3306/db?x=a@b"] {
            assert_eq!(split_password(url), None, "{url}");
        }
        let mut c = ConnConfig::new(Dialect::Postgres);
        (c.params.user, c.params.connect_string) = ("u".into(), "postgres://u:secret@h/db".into());
        assert_eq!(c.summary(), "u@postgres://u@h/db");
    }

    #[test]
    fn config_roundtrip_has_no_password() {
        let mut c = ConnConfig::new(Dialect::Oracle);
        c.params.password = "secret".into();
        let json = serde_json::to_string(&c).unwrap();
        assert!(!json.contains("secret"));
        let back: ConnConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.params.port, 1521);
    }
}
