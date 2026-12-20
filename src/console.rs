//! SQLcl console for an Oracle connection: Liquibase (`lb`), Data Pump,
//! `ddl`, scripts and the rest of SQLcl, line by line. The password goes
//! in through stdin, never on the command line.

use crate::app::State;
use crate::db::ConnectParams;
use crate::theme;
use egui::RichText;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::{Arc, Mutex};

/// The SQLcl launcher: the setting, then PATH, then the usual install folders.
pub fn find_sqlcl(setting: &str) -> Option<PathBuf> {
    if !setting.trim().is_empty() {
        return Some(PathBuf::from(setting.trim()));
    }
    let home = crate::store::home();
    let sql = if cfg!(windows) { "sql.exe" } else { "sql" };
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).map(|d| d.join(sql)).collect()).unwrap_or_default();
    candidates.extend([crate::store::sqlcl_in_data_dir(), home.join(".local/opt/sqlcl/bin").join(sql), home.join("sqlcl/bin").join(sql), PathBuf::from("/opt/sqlcl/bin/sql"), PathBuf::from("/opt/oracle/sqlcl/bin/sql")]);
    if cfg!(windows) {
        candidates.push(PathBuf::from("C:\\sqlcl\\bin\\sql.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// SQLcl's `connect` line for a connection.
pub fn connect_line(p: &ConnectParams) -> String {
    let target = if !p.connect_string.trim().is_empty() {
        p.connect_string.trim().to_string()
    } else if p.use_sid {
        format!("{}:{}:{}", p.host, p.port, p.service)
    } else {
        format!("//{}:{}/{}", p.host, p.port, p.service)
    };
    let role = if p.role.is_empty() { String::new() } else { format!(" AS {}", p.role) };
    if p.external_auth {
        return format!("connect /@{target}{role}");
    }
    // quoted, so passwords with special characters survive
    format!("connect {}/\"{}\"@{target}{role}", p.user, p.password.replace('"', ""))
}

pub struct ConsoleView {
    pub id: u64,
    pub conn: String,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    out: Arc<Mutex<String>>,
    input: String,
    history: Vec<String>,
    error: Option<String>,
    download: Option<crate::db::Task<PathBuf>>,
}

impl ConsoleView {
    pub fn new(conn: String, st: &State) -> ConsoleView {
        let mut c = ConsoleView { id: crate::app::next_id(), conn, child: None, stdin: None, out: Arc::default(), input: String::new(), history: Vec::new(), error: None, download: None };
        c.start(st);
        c
    }

    fn start(&mut self, st: &State) {
        let Some(bin) = find_sqlcl(&st.store.settings.sqlcl) else {
            self.error = Some("SQLcl was not found. Download it here, or install it yourself (oracle.com/sqlcl) and put `sql` on the PATH or set its path in Settings.".into());
            return;
        };
        let Some(params) = st.params(&self.conn) else { return };
        let mut cmd = crate::store::command(&bin);
        cmd.arg("/nolog").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if !params.wallet.trim().is_empty() {
            cmd.env("TNS_ADMIN", params.wallet.trim());
        }
        match cmd.spawn() {
            Ok(mut child) => {
                for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)].into_iter().flatten() {
                    let out = self.out.clone();
                    std::thread::spawn(move || {
                        for line in std::io::BufReader::new(pipe).lines() {
                            let Ok(line) = line else { break };
                            out.lock().unwrap().push_str(&format!("{line}\n"));
                        }
                    });
                }
                self.stdin = child.stdin.take();
                self.child = Some(child);
                self.send_raw(&connect_line(&params));
                self.out.lock().unwrap().push_str(&format!("-- {} started; connecting as {}\n", bin.display(), if params.external_auth { "OS user" } else { &params.user }));
            }
            Err(e) => self.error = Some(format!("{}: {e}", bin.display())),
        }
    }

    fn send_raw(&mut self, line: &str) {
        if let Some(stdin) = self.stdin.as_mut()
            && (writeln!(stdin, "{line}").is_err() || stdin.flush().is_err())
        {
            self.error = Some("SQLcl has ended.".into());
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = theme::of(ui);
        if let Some(c) = self.child.as_mut()
            && let Ok(Some(status)) = c.try_wait()
        {
            self.out.lock().unwrap().push_str(&format!("-- SQLcl ended ({status})\n"));
            self.child = None;
            self.stdin = None;
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        if let Some(r) = self.download.as_mut().and_then(|t| t.poll()) {
            self.download = None;
            match r {
                Ok(_) => {
                    self.error = None;
                    self.start(st);
                }
                Err(e) => self.error = Some(format!("SQLcl download failed: {}", e.msg)),
            }
        }
        egui::Frame::new().inner_margin(egui::Margin::same(theme::CONTENT_PAD)).show(ui, |ui| {
            if let Some(e) = &self.error {
                ui.colored_label(p.err, e);
                let missing = find_sqlcl(&st.store.settings.sqlcl).is_none();
                if missing {
                    ui.horizontal(|ui| {
                        if ui.add_enabled(self.download.is_none(), egui::Button::new("Download SQLcl")).clicked() {
                            self.download = Some(crate::db::Task::spawn(ui.ctx(), || crate::store::download_sqlcl().map_err(crate::db::DbError::new)));
                        }
                        if self.download.is_some() {
                            theme::spinner(ui);
                            ui.label("Downloading about 120 MB from oracle.com…");
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Oracle SQLcl is free to use under the").color(p.muted));
                        ui.hyperlink_to("Oracle Free Use Terms and Conditions", "https://www.oracle.com/downloads/licenses/oracle-free-license.html");
                        ui.label(RichText::new("and needs Java 11 or newer.").color(p.muted));
                    });
                } else if self.child.is_none() && ui.button("Start again").clicked() {
                    self.error = None;
                    self.start(st);
                }
            }
            let input_h = 34.0;
            let text = self.out.lock().unwrap().clone();
            egui::ScrollArea::both().id_salt(("console", self.id)).stick_to_bottom(true).max_height(ui.available_height() - input_h).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).monospace()).wrap_mode(egui::TextWrapMode::Extend));
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("SQL>").monospace().color(p.accent));
                let r = ui.add_enabled(self.child.is_some(), crate::theme::line_edit(&mut self.input).code_editor().desired_width(f32::INFINITY).hint_text("SQLcl command, e.g. lb generate-schema, ddl emp, help"));
                if theme::submitted(ui, &r) {
                    let line = std::mem::take(&mut self.input);
                    self.out.lock().unwrap().push_str(&format!("SQL> {line}\n"));
                    self.send_raw(&line);
                    self.history.push(line);
                    r.request_focus();
                }
                if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) && let Some(last) = self.history.last() {
                    self.input = last.clone();
                }
            });
        });
    }
}

impl Drop for ConsoleView {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            self.send_raw("exit");
            let _ = c.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_lines() {
        let p = ConnectParams { host: "h".into(), port: 1521, service: "FREEPDB1".into(), user: "scott".into(), password: "ti\"ger".into(), ..Default::default() };
        assert_eq!(connect_line(&p), "connect scott/\"tiger\"@//h:1521/FREEPDB1");
        let p = ConnectParams { connect_string: "db_high".into(), external_auth: true, role: "SYSDBA".into(), ..Default::default() };
        assert_eq!(connect_line(&p), "connect /@db_high AS SYSDBA");
    }
}
