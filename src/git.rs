//! Git for the folder of the worksheet files: status, diff, commit of the
//! chosen files, pull and push, through the `git` command (so the user's own
//! configuration and credentials apply).

use crate::app::{State, ToastKind};
use crate::db::{DbError, R, Task};
use crate::theme;
use egui::RichText;
use egui_phosphor::bold as icon;
use std::path::{Path, PathBuf};

fn git(dir: &Path, args: &[&str]) -> R<String> {
    let out = crate::store::command("git").arg("-C").arg(dir).args(args).output().map_err(|e| DbError::new(format!("git: {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(DbError::new(String::from_utf8_lossy(&out.stderr).trim().to_string()))
    }
}

/// `git status --porcelain=v1 -z`: (two status letters, path).
fn parse_status(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut parts = s.split('\0').filter(|p| !p.is_empty());
    while let Some(p) = parts.next() {
        if p.len() < 4 {
            continue;
        }
        let (code, path) = (p[..2].to_string(), p[3..].to_string());
        // a rename carries the old path as the next entry
        if code.starts_with('R') || code.starts_with('C') {
            parts.next();
        }
        out.push((code, path));
    }
    out
}

/// Commit the given files (status letters, path) and nothing else.
fn commit(dir: &Path, files: &[(String, String)], msg: &str) -> R<String> {
    // `git add` does not know a deletion that is already staged
    let add: Vec<&str> = files.iter().filter(|f| f.0 != "D ").map(|f| f.1.as_str()).collect();
    if !add.is_empty() {
        git(dir, &[&["add", "--all", "--"], add.as_slice()].concat())?;
    }
    let all: Vec<&str> = files.iter().map(|f| f.1.as_str()).collect();
    git(dir, &[&["commit", "-m", msg, "--"], all.as_slice()].concat())
}

struct Status {
    /// The repository's top folder: the paths count from there.
    root: PathBuf,
    branch: String,
    files: Vec<(String, String)>,
}

fn status(dir: &Path) -> R<Status> {
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|_| "(no commits yet)".into()).trim().to_string();
    let root = git(dir, &["rev-parse", "--show-toplevel"])?;
    let files = parse_status(&git(dir, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"])?);
    Ok(Status { root: root.trim_end().into(), branch, files })
}

pub struct GitView {
    pub id: u64,
    pub dir: PathBuf,
    branch: String,
    files: Vec<(String, String, bool)>,
    selected: Option<usize>,
    diff: String,
    message: String,
    /// The message on its way with a commit; comes back if that fails.
    sent: String,
    load: Option<Task<Status>>,
    diff_task: Option<Task<String>>,
    action: Option<Task<String>>,
    error: Option<String>,
}

impl GitView {
    pub fn new(dir: PathBuf) -> GitView {
        GitView {
            id: crate::app::next_id(),
            dir,
            branch: String::new(),
            files: Vec::new(),
            selected: None,
            diff: String::new(),
            message: String::new(),
            sent: String::new(),
            load: None,
            diff_task: None,
            action: None,
            error: None,
        }
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        let dir = self.dir.clone();
        self.load = Some(Task::spawn(ctx, move || status(&dir)));
    }

    fn run(&mut self, ctx: &egui::Context, f: impl FnOnce(&Path) -> R<String> + Send + 'static) {
        let dir = self.dir.clone();
        self.action = Some(Task::spawn(ctx, move || f(&dir)));
    }

    fn show_diff(&mut self, ctx: &egui::Context) {
        let Some((code, path, _)) = self.selected.and_then(|i| self.files.get(i)).cloned() else { return };
        let dir = self.dir.clone();
        self.diff_task = Some(Task::spawn(ctx, move || {
            if code == "??" {
                return std::fs::read_to_string(dir.join(&path)).map(|t| t.lines().map(|l| format!("+{l}")).collect::<Vec<_>>().join("\n")).map_err(|e| DbError::new(e.to_string()));
            }
            git(&dir, &["diff", "HEAD", "--", &path]).or_else(|_| git(&dir, &["diff", "--cached", "--", &path]))
        }));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let ctx = ui.ctx().clone();
        if self.load.is_none() && self.branch.is_empty() && self.error.is_none() {
            self.refresh(&ctx);
        }
        if let Some(r) = self.load.as_mut().and_then(|t| t.poll()) {
            self.load = None;
            match r {
                Ok(s) => {
                    self.branch = s.branch;
                    self.dir = s.root;
                    let shown = self.selected.and_then(|i| self.files.get(i)).map(|f| f.1.clone());
                    // keep the ticks of files still changed
                    let old = std::mem::take(&mut self.files);
                    self.files = s.files.into_iter().map(|(c, p)| {
                        let tick = old.iter().find(|o| o.1 == p).is_none_or(|o| o.2);
                        (c, p, tick)
                    }).collect();
                    self.selected = self.files.iter().position(|f| Some(&f.1) == shown.as_ref());
                    if self.selected.is_none() {
                        self.diff.clear();
                    } else {
                        self.show_diff(&ctx);
                    }
                    self.error = None;
                }
                Err(e) => self.error = Some(e.msg),
            }
        }
        if let Some(r) = self.diff_task.as_mut().and_then(|t| t.poll()) {
            self.diff_task = None;
            self.diff = r.unwrap_or_else(|e| e.msg);
        }
        if let Some(r) = self.action.as_mut().and_then(|t| t.poll()) {
            self.action = None;
            match r {
                Ok(m) => {
                    self.sent.clear();
                    st.toast(if m.trim().is_empty() { "Done.".to_string() } else { m.lines().last().unwrap_or("").to_string() }, ToastKind::Info)
                }
                Err(e) => {
                    if self.message.is_empty() {
                        self.message = std::mem::take(&mut self.sent);
                    }
                    st.toast(e.msg, ToastKind::Error)
                }
            }
            self.refresh(&ctx);
        }
        let p = theme::of(ui);
        let busy = self.action.is_some();
        egui::Frame::new().inner_margin(egui::Margin::same(theme::CONTENT_PAD)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}  {}", icon::GIT_BRANCH, self.branch)).font(crate::theme::semibold(13.0)).strong());
                ui.label(RichText::new(self.dir.display().to_string()).color(p.muted));
                if self.load.is_some() || busy {
                    theme::spinner(ui);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!busy, egui::Button::new(format!("{}  Push", icon::ARROW_UP))).clicked() {
                        self.run(&ctx, |d| git(d, &["push"]));
                    }
                    if ui.add_enabled(!busy, egui::Button::new(format!("{}  Pull", icon::ARROW_DOWN))).clicked() {
                        self.run(&ctx, |d| git(d, &["pull", "--ff-only"]));
                    }
                    if ui.button(format!("{}  Refresh", icon::ARROWS_CLOCKWISE)).clicked() {
                        self.refresh(&ctx);
                    }
                });
            });
            if let Some(e) = &self.error {
                ui.colored_label(p.err, e);
                if e.contains("not a git repository") && ui.button("Create a repository here (git init)").clicked() {
                    self.error = None;
                    self.run(&ctx, |d| git(d, &["init"]));
                }
                return;
            }
            ui.separator();
            if self.files.is_empty() && self.load.is_none() {
                ui.label(RichText::new("No changes.").color(p.muted));
            }
            let mut open_diff = None;
            egui::ScrollArea::vertical().id_salt(("git_files", self.id)).max_height(200.0).show(ui, |ui| {
                for (i, (code, path, tick)) in self.files.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        theme::check(ui, tick, "");
                        let color = match code.trim() {
                            "??" => p.accent,
                            c if c.contains('D') => p.err,
                            _ => p.warn,
                        };
                        ui.label(RichText::new(code.replace(' ', "·")).monospace().color(color));
                        if ui.selectable_label(self.selected == Some(i), path.as_str()).clicked() {
                            open_diff = Some(i);
                        }
                    });
                }
            });
            if let Some(i) = open_diff {
                self.selected = Some(i);
                self.show_diff(&ctx);
            }
            ui.horizontal(|ui| {
                ui.add(crate::theme::line_edit(&mut self.message).hint_text("Commit message").desired_width(420.0));
                let picked: Vec<(String, String)> = self.files.iter().filter(|f| f.2).map(|f| (f.0.clone(), f.1.clone())).collect();
                let ok = !busy && !picked.is_empty() && !self.message.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new(RichText::new(format!("{}  Commit {}", icon::CHECK, picked.len())).color(p.on_accent)).fill(p.accent)).clicked() {
                    let msg = self.message.trim().to_string();
                    self.sent = std::mem::take(&mut self.message);
                    self.run(&ctx, move |d| commit(d, &picked, &msg));
                }
            });
            ui.separator();
            egui::ScrollArea::both().id_salt(("git_diff", self.id)).show(ui, |ui| {
                for line in self.diff.lines() {
                    let t = RichText::new(line).monospace();
                    ui.label(match line.as_bytes().first() {
                        Some(b'+') if !line.starts_with("+++") => t.color(p.ok),
                        Some(b'-') if !line.starts_with("---") => t.color(p.err),
                        Some(b'@') => t.color(p.muted),
                        _ => t,
                    });
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain() {
        let s = " M a.sql\0?? new file.sql\0R  b.sql\0old b.sql\0D  gone.sql\0";
        assert_eq!(
            parse_status(s),
            [(" M".into(), "a.sql".into()), ("??".into(), "new file.sql".into()), ("R ".into(), "b.sql".into()), ("D ".into(), "gone.sql".into())]
        );
    }

    #[test]
    fn commit_in_a_new_repo() {
        let dir = std::env::temp_dir().join(format!("hematite-git-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        git(&dir, &["config", "user.email", "test@example.com"]).unwrap();
        git(&dir, &["config", "user.name", "Test"]).unwrap();
        std::fs::write(dir.join("q.sql"), "select 1 from dual;\n").unwrap();
        let s = status(&dir).unwrap();
        assert_eq!(s.files, [("??".to_string(), "q.sql".to_string())]);
        commit(&dir, &s.files, "first").unwrap();
        assert!(status(&dir).unwrap().files.is_empty());
        // a staged rename: the old path goes with the new one
        git(&dir, &["mv", "q.sql", "[q].sql"]).unwrap();
        let s = status(&dir).unwrap();
        assert_eq!(s.files.len(), 2, "{:?}", s.files);
        commit(&dir, &s.files, "second").unwrap();
        assert!(status(&dir).unwrap().files.is_empty());
        // a staged deletion on its own
        git(&dir, &["rm", "-q", "[q].sql"]).unwrap();
        commit(&dir, &status(&dir).unwrap().files, "third").unwrap();
        assert!(status(&dir).unwrap().files.is_empty());
        // opened in a folder below: paths still count from the top
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/r.sql"), "select 2 from dual;\n").unwrap();
        let s = status(&dir.join("sub")).unwrap();
        assert_eq!(s.files, [("??".to_string(), "sub/r.sql".to_string())]);
        assert!(s.root.join(&s.files[0].1).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
