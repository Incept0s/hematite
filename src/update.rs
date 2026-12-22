//! Updates from the GitHub releases: a check at start and every 12 hours, and
//! installing a newer release in place, the same way this copy was installed.

use crate::db::{DbError, R, Task};
use crate::store;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const REPO: &str = "Incept0s/hematite";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const EVERY: Duration = Duration::from_secs(12 * 3600);

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub page: String,
    /// (file name, download URL)
    pub assets: Vec<(String, String)>,
}

/// How this copy was installed; it decides which release file updates it and how.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Msi,
    MacApp,
    AppImage,
    Tarball,
    Rpm,
    Deb,
    Pacman,
    Source,
}

impl Kind {
    fn detect(exe: &Path) -> Kind {
        let s = exe.to_string_lossy();
        if cfg!(windows) {
            return if s.contains("\\Programs\\Hematite\\") { Kind::Msi } else { Kind::Source };
        }
        if cfg!(target_os = "macos") {
            return if s.contains(".app/Contents/MacOS/") { Kind::MacApp } else { Kind::Source };
        }
        if std::env::var_os("APPIMAGE").is_some() {
            return Kind::AppImage;
        }
        if exe == Path::new("/usr/bin/hematite") {
            let owns = |tool: &str, flag: &str| store::command(tool).arg(flag).arg(exe).output().is_ok_and(|o| o.status.success());
            return if owns("rpm", "-qf") {
                Kind::Rpm
            } else if owns("dpkg", "-S") {
                Kind::Deb
            } else if owns("pacman", "-Qo") {
                Kind::Pacman
            } else {
                Kind::Source
            };
        }
        if exe.starts_with(store::home().join(".local/bin")) { Kind::Tarball } else { Kind::Source }
    }

    /// The end of the release file name for this kind (see the CI release job).
    fn suffix(self) -> Option<&'static str> {
        Some(match self {
            Kind::Msi => "-windows-x64.msi",
            Kind::MacApp => "-macos-arm64.dmg",
            Kind::AppImage => "-x86_64.AppImage",
            Kind::Tarball => "-linux-x86_64.tar.gz",
            Kind::Rpm => ".x86_64.rpm",
            Kind::Deb => "_amd64.deb",
            Kind::Pacman => "-x86_64.pkg.tar.zst",
            Kind::Source => return None,
        })
    }

    /// What "Update now" will do, for the Settings window.
    pub fn how(self) -> &'static str {
        match self {
            Kind::Msi => "Downloads the new installer and runs it; Hematite restarts.",
            Kind::MacApp => "Replaces Hematite.app with the new version and restarts.",
            Kind::AppImage => "Replaces this AppImage file with the new one and restarts.",
            Kind::Tarball => "Replaces ~/.local/bin/hematite and restarts.",
            Kind::Rpm | Kind::Deb | Kind::Pacman => "Installs the new package (asks for your password) and restarts.",
            Kind::Source => "This copy was built from source: update it with git pull and a new build.",
        }
    }
}

fn parse(v: &str) -> Vec<u64> {
    v.trim().trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    parse(latest) > parse(current)
}

fn curl(url: &str) -> R<Vec<u8>> {
    let out = store::command("curl")
        .args(["-fsSL", "--retry", "2", "-A", "Hematite"])
        .arg(url)
        .output()
        .map_err(|e| DbError::new(format!("curl is needed for updates: {e}")))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(DbError::new(format!("Could not reach GitHub: {}", String::from_utf8_lossy(&out.stderr).trim())))
    }
}

/// The newest published release.
pub fn latest() -> R<Release> {
    // drafts do not count: until the first release is published GitHub answers 404
    let body = curl(&format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .map_err(|e| if e.msg.contains("404") { DbError::new("No release has been published yet.") } else { e })?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| DbError::new(format!("Unexpected answer from GitHub: {e}")))?;
    Ok(Release {
        version: v["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string(),
        page: v["html_url"].as_str().unwrap_or("").to_string(),
        assets: v["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| Some((a["name"].as_str()?.to_string(), a["browser_download_url"].as_str()?.to_string())))
            .collect(),
    })
}

/// The checksum for `name` in a `sha256sum` listing.
fn sum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
    })
}

pub(crate) fn sha256(path: &Path) -> std::io::Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

fn io(e: std::io::Error) -> DbError {
    DbError::new(e.to_string())
}

fn run(cmd: &mut std::process::Command, what: &str) -> R<()> {
    let st = cmd.status().map_err(|e| DbError::new(format!("{what}: {e}")))?;
    if st.success() { Ok(()) } else { Err(DbError::new(format!("{what} failed ({st})."))) }
}

/// Swap `new` in for `target` by renaming next to it; a running program keeps its old file.
fn replace_file(new: &Path, target: &Path) -> R<()> {
    let staged = target.with_file_name(".hematite-update");
    std::fs::copy(new, &staged).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).map_err(io)?;
    }
    std::fs::rename(&staged, target).map_err(io)
}

/// Download the release file for `kind`, check it against SHA256SUMS and install it.
/// `exe` is the path this copy started from.
pub fn install(rel: &Release, kind: Kind, exe: &Path) -> R<()> {
    install_in(rel, kind, exe, &download_dir())
}

fn download_dir() -> PathBuf {
    store::data_dir().join("update")
}

/// `install` with its download folder; `dir` is emptied first.
fn install_in(rel: &Release, kind: Kind, exe: &Path, dir: &Path) -> R<()> {
    let suffix = kind.suffix().ok_or_else(|| DbError::new(kind.how()))?;
    let (name, url) = rel.assets.iter().find(|(n, _)| n.ends_with(suffix)).ok_or_else(|| DbError::new(format!("Release {} has no {suffix} file.", rel.version)))?;
    let (_, sums_url) = rel.assets.iter().find(|(n, _)| n == "SHA256SUMS").ok_or_else(|| DbError::new("The release has no SHA256SUMS file."))?;
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(io)?;
    let file = dir.join(name);
    std::fs::write(&file, curl(url)?).map_err(io)?;
    let want = sum_for(&String::from_utf8_lossy(&curl(sums_url)?), name).ok_or_else(|| DbError::new(format!("SHA256SUMS does not list {name}.")))?;
    if sha256(&file).map_err(io)? != want {
        return Err(DbError::new("The download does not match its checksum; nothing was changed."));
    }
    match kind {
        // installed by `restart`, once Hematite has quit
        Kind::Msi => Ok(()),
        Kind::MacApp => {
            let bundle = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).ok_or_else(|| DbError::new("Hematite.app not found."))?;
            let mnt = dir.join("mnt");
            std::fs::create_dir_all(&mnt).map_err(io)?;
            run(store::command("hdiutil").args(["attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint"]).arg(&mnt).arg(&file), "Opening the disk image")?;
            let staged = bundle.with_extension("app-update");
            let _ = std::fs::remove_dir_all(&staged);
            let copied = run(store::command("ditto").arg(mnt.join("Hematite.app")).arg(&staged), "Copying the new app");
            let _ = store::command("hdiutil").args(["detach", "-quiet"]).arg(&mnt).status();
            copied?;
            let old = bundle.with_extension("app-old");
            let _ = std::fs::remove_dir_all(&old);
            std::fs::rename(bundle, &old).map_err(io)?;
            std::fs::rename(&staged, bundle).map_err(io)?;
            let _ = std::fs::remove_dir_all(&old);
            Ok(())
        }
        Kind::AppImage => {
            let target = std::env::var_os("APPIMAGE").map(PathBuf::from).ok_or_else(|| DbError::new("APPIMAGE is not set."))?;
            replace_file(&file, &target)
        }
        Kind::Tarball => {
            run(store::command("tar").arg("-xzf").arg(&file).arg("-C").arg(dir), "Unpacking")?;
            let bin = std::fs::read_dir(dir).map_err(io)?.flatten().map(|e| e.path().join("hematite")).find(|p| p.is_file()).ok_or_else(|| DbError::new("The archive holds no hematite binary."))?;
            replace_file(&bin, exe)
        }
        Kind::Rpm => {
            let tool: &[&str] = if Path::new("/usr/bin/dnf").exists() { &["dnf", "install", "-y"] } else { &["rpm", "-U"] };
            run(store::command("pkexec").args(tool).arg(&file), "Installing the package")
        }
        Kind::Deb => run(store::command("pkexec").args(["apt-get", "install", "-y"]).arg(&file), "Installing the package"),
        Kind::Pacman => run(store::command("pkexec").args(["pacman", "-U", "--noconfirm"]).arg(&file), "Installing the package"),
        Kind::Source => Err(DbError::new(kind.how())),
    }
}

/// Start the installed new version in place of this process.
fn restart(kind: Kind, exe: &Path) {
    match kind {
        Kind::Msi => {
            // the running exe is locked: the installer starts after this process has quit, then opens the new version
            #[cfg(windows)]
            if let Some(file) = std::fs::read_dir(download_dir()).ok().and_then(|d| d.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "msi"))) {
                use std::os::windows::process::CommandExt;
                let script = format!("/c ping -n 3 127.0.0.1 >nul & msiexec /i \"{}\" /passive /norestart & start \"\" \"{}\"", file.display(), exe.display());
                let _ = store::command("cmd").raw_arg(script).spawn();
            }
            std::process::exit(0)
        }
        Kind::MacApp => {
            if let Some(bundle) = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")) {
                let _ = store::command("open").arg("-n").arg(bundle).spawn();
            }
            std::process::exit(0)
        }
        _ => {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                // not current_exe(): after the swap it names the replaced file
                let path = std::env::var_os("APPIMAGE").map(PathBuf::from).unwrap_or_else(|| exe.to_path_buf());
                let err = std::process::Command::new(path).args(std::env::args_os().skip(1)).env_remove("HEMATITE_REEXEC").exec();
                eprintln!("hematite: restart failed: {err}");
            }
        }
    }
}

/// A desktop notification, best effort.
pub fn notify(title: &str, body: &str) {
    if cfg!(target_os = "macos") {
        // {:?} quotes like AppleScript: double quotes, backslash escapes
        let _ = store::command("osascript").arg("-e").arg(format!("display notification {body:?} with title {title:?}")).spawn();
    } else if cfg!(windows) {
        // Windows PowerShell's toast API; the notice shows up as coming from PowerShell
        let esc = |s: &str| s.replace('\'', "''");
        let ps = format!(
            "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
             $x = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
             $t = $x.GetElementsByTagName('text'); $t[0].AppendChild($x.CreateTextNode('{}')) > $null; $t[1].AppendChild($x.CreateTextNode('{}')) > $null; \
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}}\\WindowsPowerShell\\v1.0\\powershell.exe').Show([Windows.UI.Notifications.ToastNotification]::new($x))",
            esc(title),
            esc(body)
        );
        let _ = store::command("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &ps]).spawn();
    } else {
        let _ = store::command("notify-send").args(["--app-name=Hematite", "--icon=hematite", title, body]).spawn();
    }
}

/// The update state of the running app.
pub struct Updater {
    pub kind: Kind,
    exe: PathBuf,
    next: Instant,
    check: Option<Task<Release>>,
    install: Option<Task<()>>,
    /// A release newer than this one, once found.
    pub available: Option<Release>,
    /// The last check's outcome, for the Settings window.
    pub status: String,
    /// The new version is in place: restart into it.
    pub installed: bool,
    notified: String,
}

impl Updater {
    pub fn new() -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        Updater {
            kind: Kind::detect(&exe),
            exe,
            // not during start-up
            next: Instant::now() + Duration::from_secs(10),
            check: None,
            install: None,
            available: None,
            status: String::new(),
            installed: false,
            notified: String::new(),
        }
    }

    /// Starts the version just installed.
    pub fn relaunch(&self) -> Box<dyn FnOnce()> {
        let (kind, exe) = (self.kind, self.exe.clone());
        Box::new(move || restart(kind, &exe))
    }

    pub fn busy(&self) -> bool {
        self.check.is_some() || self.install.is_some()
    }

    pub fn check_now(&mut self, ctx: &egui::Context) {
        if self.check.is_none() {
            self.status = "Checking…".into();
            self.check = Some(Task::spawn(ctx, latest));
        }
    }

    pub fn install_now(&mut self, ctx: &egui::Context) {
        let Some(rel) = self.available.clone() else { return };
        if self.install.is_none() {
            let (kind, exe) = (self.kind, self.exe.clone());
            self.status = format!("Downloading and installing {}…", rel.version);
            self.install = Some(Task::spawn(ctx, move || install(&rel, kind, &exe)));
        }
    }

    /// Run due checks and finished tasks. Returns a newer release the first time it is found.
    pub fn poll(&mut self, ctx: &egui::Context, auto: bool) -> Option<Release> {
        let now = Instant::now();
        if auto && now >= self.next && self.check.is_none() && self.install.is_none() {
            self.check_now(ctx);
        }
        if auto {
            ctx.request_repaint_after(self.next.saturating_duration_since(now));
        }
        if let Some(r) = self.install.as_mut().and_then(|t| t.poll()) {
            self.install = None;
            match r {
                Ok(()) => {
                    self.installed = true;
                    // for those who call the restart off; Windows installs during it
                    self.status = match self.kind {
                        Kind::Msi => "The update installs when Hematite restarts: press Update now again.".into(),
                        _ => "The update is installed. It takes effect the next time Hematite starts.".into(),
                    };
                }
                Err(e) => self.status = e.msg,
            }
        }
        let r = self.check.as_mut().and_then(|t| t.poll())?;
        self.check = None;
        self.next = now + EVERY;
        match r {
            Ok(rel) if is_newer(&rel.version, CURRENT) => {
                self.status = format!("Version {} is available (you have {CURRENT}).", rel.version);
                self.available = Some(rel.clone());
                if self.notified != rel.version {
                    self.notified = rel.version.clone();
                    return Some(rel);
                }
            }
            Ok(_) => self.status = format!("Hematite {CURRENT} is up to date."),
            Err(e) => self.status = e.msg,
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v0.10.0", "0.9.3"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
    }

    #[test]
    fn checksum_listing() {
        let sums = "abc123  Hematite-0.2.0-windows-x64.msi\nDEF456 *hematite_0.2.0-1_amd64.deb\n";
        assert_eq!(sum_for(sums, "hematite_0.2.0-1_amd64.deb").as_deref(), Some("def456"));
        assert_eq!(sum_for(sums, "Hematite-0.2.0-windows-x64.msi").as_deref(), Some("abc123"));
        assert_eq!(sum_for(sums, "other"), None);
    }

    #[test]
    fn release_file_names() {
        // the names the CI jobs give the files
        let files = [
            "Hematite-0.2.0-windows-x64.msi",
            "Hematite-0.2.0-macos-arm64.dmg",
            "Hematite-0.2.0-x86_64.AppImage",
            "hematite-0.2.0-linux-x86_64.tar.gz",
            "hematite-0.2.0-1.x86_64.rpm",
            "hematite_0.2.0-1_amd64.deb",
            "hematite-0.2.0-1-x86_64.pkg.tar.zst",
        ];
        for kind in [Kind::Msi, Kind::MacApp, Kind::AppImage, Kind::Tarball, Kind::Rpm, Kind::Deb, Kind::Pacman] {
            let hits: Vec<_> = files.iter().filter(|f| f.ends_with(kind.suffix().unwrap())).collect();
            assert_eq!(hits.len(), 1, "{kind:?}: {hits:?}");
        }
        assert_eq!(Kind::Source.suffix(), None);
    }

    /// A tarball "release" served from file:// URLs replaces the binary; a bad checksum leaves it alone.
    #[cfg(unix)]
    #[test]
    fn tarball_update_replaces_the_binary() {
        let root = std::env::temp_dir().join(format!("hematite-update-test-{}", std::process::id()));
        let (pkg, bin_dir) = (root.join("hematite-9.9.9-linux-x86_64"), root.join("bin"));
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(pkg.join("hematite"), "new version").unwrap();
        let tar = root.join("hematite-9.9.9-linux-x86_64.tar.gz");
        assert!(std::process::Command::new("tar").arg("-czf").arg(&tar).arg("-C").arg(&root).arg("hematite-9.9.9-linux-x86_64").status().unwrap().success());
        let exe = bin_dir.join("hematite");
        let url = |p: &Path| format!("file://{}", p.display());
        let release = |sums: &str| {
            std::fs::write(root.join("SHA256SUMS"), sums).unwrap();
            Release {
                version: "9.9.9".into(),
                page: String::new(),
                assets: vec![("hematite-9.9.9-linux-x86_64.tar.gz".into(), url(&tar)), ("SHA256SUMS".into(), url(&root.join("SHA256SUMS")))],
            }
        };

        std::fs::write(&exe, "old version").unwrap();
        let bad = release("0000  hematite-9.9.9-linux-x86_64.tar.gz\n");
        let e = install_in(&bad, Kind::Tarball, &exe, &root.join("dl")).unwrap_err();
        assert!(e.msg.contains("checksum"), "{}", e.msg);
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old version");

        let good = release(&format!("{}  hematite-9.9.9-linux-x86_64.tar.gz\n", sha256(&tar).unwrap()));
        install_in(&good, Kind::Tarball, &exe, &root.join("dl")).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new version");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777, 0o755);
        let _ = std::fs::remove_dir_all(&root);
    }
}
