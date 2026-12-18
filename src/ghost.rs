//! AI ghost text: the rest of the line, suggested by a local model
//! (Qwen2.5-Coder 1.5B) that llama.cpp's `llama-server` runs on this
//! computer. Nothing is sent anywhere. Both are downloaded on request and
//! checked against pinned SHA-256 sums.

use crate::db::{DbError, R};
use crate::store::command;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BUILD: &str = "b13335";

/// llama.cpp release asset for this platform: (file, size, sha256).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA: Option<(&str, u64, &str)> =
    Some(("llama-b13335-bin-ubuntu-x64.tar.gz", 24_350_304, "68014731fa55d175a907b4ece891da0523ac4cc6e323e90bd3d442076c5d2a1c"));
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const LLAMA: Option<(&str, u64, &str)> =
    Some(("llama-b13335-bin-macos-arm64.tar.gz", 17_596_964, "b2b4a5f84587254a49bdfe3a42ccd4678a15c87484d864e44a6f43f44defe2e6"));
#[cfg(all(windows, target_arch = "x86_64"))]
const LLAMA: Option<(&str, u64, &str)> =
    Some(("llama-b13335-bin-win-cpu-x64.zip", 27_314_733, "aca0b3e0b4869932c8ff912c44b581c607361711c81a82dac134d93301b63c49"));
#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
    all(windows, target_arch = "x86_64")
)))]
const LLAMA: Option<(&str, u64, &str)> = None;

const MODEL: &str = "qwen2.5-coder-1.5b-q8_0.gguf";
const MODEL_URL: &str =
    "https://huggingface.co/ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF/resolve/8be1b8a895a84beea772817caaa71eba6b6e0d07/qwen2.5-coder-1.5b-q8_0.gguf";
const MODEL_SIZE: u64 = 1_646_573_056;
const MODEL_SHA: &str = "29871c94d15727a6e243f79a37113d4ae625a6215b5e800bf41a23af2da32832";

fn dir() -> PathBuf {
    crate::store::data_dir().join("ai")
}

fn model() -> PathBuf {
    dir().join(MODEL)
}

/// llama-server inside the unpacked release (the archives differ in nesting).
fn server_bin() -> Option<PathBuf> {
    let name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
    let root = dir().join(format!("llama-{BUILD}"));
    let direct = root.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    std::fs::read_dir(&root).ok()?.flatten().map(|e| e.path().join(name)).find(|p| p.is_file())
}

pub fn supported() -> bool {
    LLAMA.is_some()
}

pub fn installed() -> bool {
    server_bin().is_some() && model().is_file()
}

/// Bytes downloaded so far and in total, while [`install`] runs.
pub fn progress() -> (u64, u64) {
    let Some((asset, size, _)) = LLAMA else { return (0, 0) };
    let have = |p: PathBuf, full: u64| {
        if p.is_file() {
            return full;
        }
        std::fs::metadata(p.with_extension("part")).map(|m| m.len()).unwrap_or(0)
    };
    let llama = if server_bin().is_some() { size } else { have(dir().join(asset), size) };
    (llama + have(model(), MODEL_SIZE), size + MODEL_SIZE)
}

/// Download `url` to `dest`, keeping it only if its SHA-256 matches.
fn fetch(url: &str, dest: &PathBuf, sha: &str) -> Result<(), String> {
    let part = dest.with_extension("part");
    let st = command("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&part)
        .arg(url)
        .status()
        .map_err(|e| format!("curl is needed to download: {e}"))?;
    if !st.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Download failed ({st}). URL: {url}"));
    }
    let got = crate::update::sha256(&part).map_err(|e| e.to_string())?;
    if got != sha {
        let _ = std::fs::remove_file(&part);
        return Err(format!("{url} has the wrong checksum ({got}); nothing was installed."));
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

/// Download llama.cpp and the model.
pub fn install() -> Result<(), String> {
    let (asset, _, sha) = LLAMA.ok_or("There is no llama.cpp build for this platform.")?;
    let d = dir();
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    if server_bin().is_none() {
        let archive = d.join(asset);
        fetch(&format!("https://github.com/ggml-org/llama.cpp/releases/download/{BUILD}/{asset}"), &archive, sha)?;
        let root = d.join(format!("llama-{BUILD}"));
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        // tar reads .tar.gz everywhere and .zip on Windows (bsdtar)
        let ok = command("tar").arg("-xf").arg(&archive).arg("-C").arg(&root).status().is_ok_and(|s| s.success());
        let _ = std::fs::remove_file(&archive);
        if !ok || server_bin().is_none() {
            return Err("The llama.cpp archive did not unpack to a llama-server.".into());
        }
    }
    if !model().is_file() {
        fetch(MODEL_URL, &model(), MODEL_SHA)?;
    }
    Ok(())
}

struct Server {
    child: Child,
    port: u16,
}

/// The server's API key, and the header that sends it; per process, as each
/// running Hematite has its own server.
fn key_file() -> PathBuf {
    dir().join(format!("server-{}.key", std::process::id()))
}

fn auth_file() -> PathBuf {
    dir().join(format!("server-{}.auth", std::process::id()))
}

/// A file only this user can read (on Unix), made fresh so old permissions do not carry over.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)?.write_all(text.as_bytes())
}

static SERVER: Mutex<Option<Server>> = Mutex::new(None);

/// Start `cmd`. On Linux the child gets SIGKILL when the thread that started it
/// ends, so it is started from one thread that lives as long as Hematite: a crash
/// or `kill` then does not leave the 2 GB server running. Elsewhere [`stop`] at exit has to do.
fn spawn(mut cmd: std::process::Command) -> std::io::Result<Child> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        use std::sync::mpsc;
        type Job = (std::process::Command, mpsc::Sender<std::io::Result<Child>>);
        static SPAWNER: Mutex<Option<mpsc::Sender<Job>>> = Mutex::new(None);
        let tx = SPAWNER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| {
                let (tx, rx) = mpsc::channel::<Job>();
                std::thread::spawn(move || {
                    for (mut cmd, back) in rx {
                        let _ = back.send(cmd.spawn());
                    }
                });
                tx
            })
            .clone();
        // SAFETY: prctl is async-signal-safe and touches no memory of the parent
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let (back, got) = mpsc::channel();
        tx.send((cmd, back)).map_err(|e| std::io::Error::other(e.to_string()))?;
        got.recv().map_err(|e| std::io::Error::other(e.to_string()))?
    }
    #[cfg(not(target_os = "linux"))]
    cmd.spawn()
}

/// The running server's port; starts it on first use.
fn ensure_server() -> Result<u16, String> {
    let mut slot = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = slot.as_mut()
        && matches!(s.child.try_wait(), Ok(None))
    {
        return Ok(s.port);
    }
    let bin = server_bin().ok_or("llama.cpp is not installed.")?;
    let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
    // other local users must not use the server: it answers only with this key, which
    // goes through files only we can read, not the command lines that `ps` shows
    let key = {
        use std::hash::{BuildHasher, Hasher};
        let part = || std::collections::hash_map::RandomState::new().build_hasher().finish();
        format!("{:016x}{:016x}", part(), part())
    };
    write_private(&key_file(), &key).and_then(|()| write_private(&auth_file(), &format!("Authorization: Bearer {key}\n"))).map_err(|e| e.to_string())?;
    let mut cmd = command(&bin);
    cmd.arg("-m")
        .arg(model())
        .args(["--host", "127.0.0.1", "--port", &port.to_string(), "-c", "4096", "--api-key-file"])
        .arg(key_file())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = spawn(cmd).map_err(|e| format!("{}: {e}", bin.display()))?;
    *slot = Some(Server { child, port });
    // loading the model takes a second or two
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let up = command("curl").args(["-sf", "-o", null]).arg(format!("http://127.0.0.1:{port}/health")).status().is_ok_and(|s| s.success());
        if up {
            return Ok(port);
        }
        if let Some(s) = slot.as_mut()
            && !matches!(s.child.try_wait(), Ok(None))
        {
            *slot = None;
            return Err("llama-server stopped while starting.".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("llama-server did not start within a minute.".into())
}

/// Stop the server, if it runs (frees about 2 GB of memory).
pub fn stop() {
    if let Some(mut s) = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = s.child.kill();
        let _ = s.child.wait();
        let _ = std::fs::remove_file(key_file());
        let _ = std::fs::remove_file(auth_file());
    }
}

/// The rest of the line after `prefix`, given the text after the cursor and
/// the schema (as SQL) for context. Empty when the model has nothing.
pub fn suggest(prefix: String, suffix: String, schema: String) -> R<String> {
    let port = ensure_server().map_err(DbError::new)?;
    let body = serde_json::json!({
        "input_prefix": prefix,
        "input_suffix": suffix,
        "input_extra": [{"filename": "schema.sql", "text": schema}],
        "n_predict": 32,
        "temperature": 0,
        "stop": ["\n"],
        "cache_prompt": true,
    });
    let mut child = command("curl")
        .args(["-sf", "-m", "10", "-H", "Content-Type: application/json", "--data-binary", "@-"])
        .arg("-H")
        .arg(format!("@{}", auth_file().display()))
        .arg(format!("http://127.0.0.1:{port}/infill"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| DbError::new(format!("curl: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(body.to_string().as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| DbError::new(e.to_string()))?;
    if !out.status.success() {
        return Err(DbError::new(format!("llama-server did not answer ({}).", out.status)));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| DbError::new(e.to_string()))?;
    Ok(clean(v["content"].as_str().unwrap_or("")))
}

/// One line, without trailing spaces.
fn clean(s: &str) -> String {
    s.lines().next().unwrap_or("").trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_suggestions() {
        assert_eq!(clean("ON a.id = t.id;  \nSELECT"), "ON a.id = t.id;");
        assert_eq!(clean(""), "");
    }

    /// Needs the model in the data dir: `cargo test -- --ignored ghost`.
    #[test]
    #[ignore]
    fn ghost_suggests_a_join() {
        let schema = "CREATE TABLE TELESCOPE (ID NUMBER PRIMARY KEY, NAME VARCHAR2(100));\nCREATE TABLE ASTRONOMER (ID NUMBER PRIMARY KEY, NAME VARCHAR2(100), TELESCOPE_ID NUMBER REFERENCES TELESCOPE(ID));\n";
        let s = suggest("SELECT a.name, t.name FROM astronomer a JOIN telescope t ".into(), "\n".into(), schema.into()).unwrap();
        stop();
        assert!(s.to_uppercase().starts_with("ON "), "{s}");
    }
}
