//! utPLSQL test runner: `ut.run` for a test package or a whole schema, shown
//! as utPLSQL's documentation report with failures marked.

use crate::app::State;
use crate::db::{DbError, Task};
use crate::theme;
use egui::RichText;

pub struct TestDlg {
    conn: String,
    /// `schema.package` or `schema`.
    target: String,
    task: Option<Task<Vec<String>>>,
    lines: Vec<String>,
    error: Option<String>,
}

/// A line that reports a failure or error.
fn failed(line: &str) -> bool {
    line.contains("(FAILED") || line.contains("(ERROR") || line.trim_start().starts_with("Failures:") || line.trim_start().starts_with("Errors:")
}

/// The summary ("3 tests, 1 failed, 0 errored, ...") and whether all passed.
fn summary(lines: &[String]) -> Option<(String, bool)> {
    let s = lines.iter().rev().find(|l| l.contains(" tests, ") || l.contains(" test, "))?;
    let ok = s.contains(" 0 failed") && s.contains(" 0 errored");
    Some((s.trim().to_string(), ok))
}

impl TestDlg {
    pub fn new(conn: String, target: String, st: &mut State) -> TestDlg {
        let mut dlg = TestDlg { conn, target, task: None, lines: Vec::new(), error: None };
        dlg.run(st);
        dlg
    }

    fn run(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        let target = self.target.clone();
        match st.main(&self.conn) {
            Some(s) => {
                self.error = None;
                self.task = Some(s.run(&ctx, move |db| {
                    let t = db.query("SELECT * FROM TABLE(ut.run(:1, ut_documentation_reporter()))", &[&target]).map_err(|e| match e.msg.contains("PLS-00201") || e.msg.contains("ORA-00904") {
                        true => DbError::new(format!("utPLSQL is not installed or not visible to this user.\n{}", e.msg)),
                        false => e,
                    })?;
                    Ok(t.first_col())
                }));
            }
            None => st.connect(&self.conn),
        }
    }

    /// Show the dialog; false once closed.
    pub fn ui(&mut self, ctx: &egui::Context, st: &mut State) -> bool {
        if let Some(r) = self.task.as_mut().and_then(|t| t.poll()) {
            self.task = None;
            match r {
                Ok(l) => self.lines = l,
                Err(e) => self.error = Some(e.msg),
            }
        }
        let mut open = true;
        let mut again = false;
        theme::modal(("tests", &self.target), ctx).show(ctx, |ui| {
            ui.set_width(720.0);
            let p = theme::of(ui);
            if theme::title_bar(ui, format!("Tests: {}", self.target), true) {
                open = false;
            }
            if self.task.is_some() {
                ui.horizontal(|ui| {
                    theme::spinner(ui);
                    ui.label("Running utPLSQL…");
                });
            }
            if let Some(e) = &self.error {
                ui.colored_label(p.err, e);
            }
            if let Some((s, ok)) = summary(&self.lines) {
                ui.label(RichText::new(s).font(crate::theme::semibold(13.0)).strong().color(if ok { p.ok } else { p.err }));
            }
            egui::ScrollArea::both().max_height(420.0).show(ui, |ui| {
                for l in &self.lines {
                    let t = RichText::new(l).monospace();
                    ui.label(if failed(l) { t.color(p.err) } else { t });
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        open = false;
                    }
                    if ui.add_enabled(self.task.is_none(), egui::Button::new("Run again")).clicked() {
                        again = true;
                    }
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(self.lines.join("\n"));
                    }
                });
            });
        });
        if again {
            self.run(st);
        }
        if self.task.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_parsing() {
        let lines: Vec<String> = ["test_payroll", "  raises by percent [.01 sec]", "  fails for missing [.00 sec] (FAILED - 1)", "Failures:", "Finished in .02 seconds", "2 tests, 1 failed, 0 errored, 0 disabled, 0 warning(s)"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(failed(&lines[2]) && failed(&lines[3]) && !failed(&lines[1]));
        assert_eq!(summary(&lines), Some(("2 tests, 1 failed, 0 errored, 0 disabled, 0 warning(s)".into(), false)));
    }
}
