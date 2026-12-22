//! SQL notebooks: Markdown and SQL cells on one connection. Results are kept
//! in the file (`.sqlnb`, JSON) so a notebook reads like a report.

use crate::app::{State, ToastKind};
use crate::db::{Col, DbError, Outcome, Table, Task};
use crate::editor::Editor;
use crate::grid::Grid;
use crate::sql;
use crate::theme;
use egui::RichText;
use egui_phosphor::bold as icon;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Rows kept per cell, in memory and in the file.
const KEEP: usize = 500;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Sql,
    Markdown,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    Rows { cols: Vec<String>, rows: Vec<Vec<Option<String>>>, more: bool },
    Message(String),
    Error(String),
}

#[derive(Serialize, Deserialize)]
struct FileCell {
    kind: Kind,
    text: String,
    #[serde(default)]
    output: Option<Output>,
}

#[derive(Serialize, Deserialize)]
struct NbFile {
    /// Connection name, matched when the notebook opens.
    #[serde(default)]
    connection: Option<String>,
    cells: Vec<FileCell>,
}

struct NbCell {
    kind: Kind,
    editor: Editor,
    /// Markdown cells show rendered text until clicked.
    editing: bool,
    output: Option<Output>,
    grid: Option<Grid>,
    /// The connection it runs on, and what comes back.
    task: Option<(String, Task<Ran>)>,
}

/// A cell's output, and the statements that worked with the rows each changed (`None`: it cannot be told).
type Ran = (Output, Vec<(String, Option<u64>)>);

impl NbCell {
    fn new(id: u64, n: usize, kind: Kind, text: String, output: Option<Output>) -> NbCell {
        let mut c = NbCell { kind, editor: Editor::new(egui::Id::unique(("nbcell", id, n)), text), editing: kind == Kind::Sql, output: None, grid: None, task: None };
        c.set_output(output);
        c
    }

    fn set_output(&mut self, out: Option<Output>) {
        self.grid = match &out {
            Some(Output::Rows { cols, rows, more }) => {
                let numeric = |c: usize| rows.iter().all(|r| r.get(c).cloned().flatten().is_none_or(|v| v.parse::<f64>().is_ok()));
                let cols = cols.iter().enumerate().map(|(i, n)| Col { name: n.clone(), ty: String::new(), numeric: numeric(i) }).collect();
                Some(Grid::new(Table { cols, rows: rows.clone() }, *more, 0))
            }
            _ => None,
        };
        self.output = out;
    }
}

pub struct Notebook {
    pub id: u64,
    pub conn: Option<String>,
    pub path: Option<PathBuf>,
    cells: Vec<NbCell>,
    next: usize,
    /// Cell text as last saved, to know if it changed.
    saved: String,
    /// The file on its way to disk, and the cell text it holds.
    save: Option<(String, Task<Option<PathBuf>>)>,
    run_all: Option<usize>,
    /// The cell to run once the connection is there.
    waiting: Option<usize>,
}

/// Run one cell's statements; the last result is shown.
fn run_cell(db: &mut dyn crate::db::Db, text: &str) -> Ran {
    let d = db.dialect();
    let mut last = Output::Message("Nothing to run.".into());
    let mut ran = Vec::new();
    for st in sql::split(text, d) {
        let stmt = st.text(text);
        let r = db.exec(stmt, &[], KEEP);
        match &r {
            Ok(Outcome::Rows { .. }) => ran.push((stmt.to_string(), Some(0))),
            Ok(Outcome::Count { n, .. }) => ran.push((stmt.to_string(), Some(*n))),
            Ok(Outcome::Done(_)) => ran.push((stmt.to_string(), None)),
            Err(_) => {}
        }
        last = match r {
            Ok(Outcome::Rows { table, more, .. }) => Output::Rows { cols: table.cols.into_iter().map(|c| c.name).collect(), rows: table.rows, more },
            Ok(Outcome::Count { n, verb }) => Output::Message(sql::rows_message(n, verb)),
            Ok(Outcome::Done(m)) => Output::Message(m),
            Err(e) => return (Output::Error(e.msg), ran),
        };
    }
    (last, ran)
}

/// Headings, bullets, code blocks and paragraphs; inline marks stay as typed.
fn markdown(ui: &mut egui::Ui, text: &str) {
    let mut code = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            code = !code;
            continue;
        }
        if code {
            ui.label(RichText::new(line).monospace());
        } else if let Some(h) = line.strip_prefix("# ") {
            ui.heading(h);
        } else if let Some(h) = line.strip_prefix("## ").or_else(|| line.strip_prefix("### ")) {
            ui.label(RichText::new(h).font(crate::theme::semibold(16.0)));
        } else if let Some(b) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            ui.label(format!("•  {b}"));
        } else if line.trim().is_empty() {
            ui.add_space(4.0);
        } else {
            ui.add(egui::Label::new(line).wrap());
        }
    }
}

impl Notebook {
    pub fn new(conn: Option<String>) -> Notebook {
        let id = crate::app::next_id();
        let mut nb = Notebook { id, conn, path: None, cells: Vec::new(), next: 0, saved: String::new(), save: None, run_all: None, waiting: None };
        nb.push(Kind::Markdown, "# Notebook\n\nNotes go in text cells; queries in SQL cells.".into(), None);
        nb.push(Kind::Sql, String::new(), None);
        nb.saved = nb.text_key();
        nb
    }

    pub fn open(path: PathBuf, st: &State) -> Result<Notebook, String> {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file: NbFile = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let conn = file.connection.and_then(|n| st.store.conns.iter().find(|c| c.name == n).map(|c| c.id.clone()));
        let mut nb = Notebook { id: crate::app::next_id(), conn, path: Some(path), cells: Vec::new(), next: 0, saved: String::new(), save: None, run_all: None, waiting: None };
        for c in file.cells {
            nb.push(c.kind, c.text, c.output);
        }
        for c in &mut nb.cells {
            c.editing = c.kind == Kind::Sql;
        }
        nb.saved = nb.text_key();
        Ok(nb)
    }

    pub fn title(&self) -> String {
        self.path.as_ref().and_then(|p| p.file_stem()).map_or("Notebook".into(), |s| s.to_string_lossy().into_owned())
    }

    fn push(&mut self, kind: Kind, text: String, output: Option<Output>) {
        self.cells.push(NbCell::new(self.id, self.next, kind, text, output));
        self.next += 1;
    }

    fn text_key(&self) -> String {
        self.cells.iter().map(|c| format!("{}\u{0}{}", c.kind as u8, c.editor.text)).collect::<Vec<_>>().join("\u{1}")
    }

    pub fn is_dirty(&self) -> bool {
        self.text_key() != self.saved
    }

    /// The connection a cell is running on.
    pub fn running_on(&self) -> Option<&str> {
        self.cells.iter().find_map(|c| c.task.as_ref()).map(|(conn, _)| conn.as_str())
    }

    /// The notebook closes: as [`crate::worksheet::Worksheet::stop`].
    pub fn stop(&mut self, st: &mut State) {
        for c in &mut self.cells {
            let Some((conn, _)) = c.task.take() else { continue };
            if let Some(s) = st.main(&conn) {
                s.cancel();
            }
            for stmt in sql::split(&c.editor.text, st.dialect(&conn)) {
                st.ran(&conn, stmt.text(&c.editor.text), None);
            }
        }
    }

    fn file_json(&self, st: &State) -> String {
        let file = NbFile {
            connection: self.conn.as_deref().and_then(|c| st.store.conn(c)).map(|c| c.name.clone()),
            cells: self.cells.iter().map(|c| FileCell { kind: c.kind, text: c.editor.text.clone(), output: c.output.clone() }).collect(),
        };
        serde_json::to_string_pretty(&file).unwrap_or_default()
    }

    fn start(&mut self, i: usize, st: &mut State) {
        let Some(conn) = self.conn.clone() else {
            st.toast("Choose a connection for this notebook first.", ToastKind::Error);
            return;
        };
        let Some(s) = st.main(&conn) else {
            st.connect(&conn);
            self.waiting = Some(i);
            return;
        };
        let text = self.cells[i].editor.text.clone();
        let task = s.run(&st.ctx, move |db| Ok(run_cell(db, &text)));
        self.cells[i].task = Some((conn, task));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        // finished cells, and the next cell of "Run all"
        for c in &mut self.cells {
            if let Some((conn, t)) = c.task.as_mut()
                && let Some(r) = t.poll()
            {
                let conn = std::mem::take(conn);
                c.task = None;
                let (out, ran) = r.unwrap_or_else(|e: DbError| (Output::Error(e.msg), Vec::new()));
                for (sql, rows) in ran {
                    st.ran(&conn, &sql, rows);
                }
                if matches!(out, Output::Error(_)) {
                    self.run_all = None; // the cells below may build on this one
                }
                c.set_output(Some(out));
            }
        }
        if let Some(i) = self.waiting {
            let conn = self.conn.clone().unwrap_or_default();
            if st.main(&conn).is_some() && i < self.cells.len() {
                self.waiting = None;
                self.start(i, st);
            } else if !st.is_connecting(&conn) && !st.awaiting_password(&conn) {
                (self.waiting, self.run_all) = (None, None);
            }
        }
        if let Some(i) = self.run_all
            && self.waiting.is_none()
            && self.cells.iter().all(|c| c.task.is_none())
        {
            match (i..self.cells.len()).find(|&j| self.cells[j].kind == Kind::Sql) {
                Some(j) => {
                    self.run_all = Some(j + 1);
                    self.start(j, st);
                    if self.cells[j].task.is_none() && self.waiting.is_none() {
                        self.run_all = None;
                    }
                }
                None => self.run_all = None,
            }
        }
        if let Some((text, t)) = self.save.as_mut()
            && let Some(r) = t.poll()
        {
            let text = std::mem::take(text);
            self.save = None;
            match r {
                Ok(Some(p)) => {
                    self.path = Some(p);
                    self.saved = text;
                }
                Ok(None) => {}
                Err(e) => st.toast(e.msg, ToastKind::Error),
            }
        }
        let p = theme::of(ui);
        let d = self.conn.as_deref().map_or(sql::Dialect::Oracle, |c| st.dialect(c));
        let font = st.store.settings.editor_font;
        egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let name = self.conn.as_deref().map(|c| st.conn_name(c)).unwrap_or_else(|| "Choose connection".into());
                egui::ComboBox::from_id_salt(("nb_conn", self.id)).selected_text(format!("{}  {name}", icon::DATABASE)).width(200.0).show_ui(ui, |ui| {
                    for c in &st.store.conns {
                        ui.selectable_value(&mut self.conn, Some(c.id.clone()), &c.name);
                    }
                });
                let busy = self.waiting.is_some() || self.cells.iter().any(|c| c.task.is_some());
                if ui.add_enabled(!busy, egui::Button::new(RichText::new(format!("{}  Run all", icon::FAST_FORWARD)).color(p.on_accent)).fill(p.accent)).clicked() {
                    self.run_all = Some(0);
                }
                let save = ui.add_enabled(self.save.is_none(), egui::Button::new(format!("{}  Save", icon::FLOPPY_DISK))).clicked();
                let key = st.active == Some(self.id) && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S));
                if save || (key && self.save.is_none()) {
                    let json = self.file_json(st);
                    let path = self.path.clone();
                    let task = Task::spawn(ui.ctx(), move || {
                        let Some(p) = path.or_else(|| rfd::FileDialog::new().add_filter("SQL notebook", &["sqlnb"]).set_file_name("notebook.sqlnb").save_file()) else {
                            return Ok(None);
                        };
                        std::fs::write(&p, json).map_err(|e| DbError::new(format!("{}: {e}", p.display())))?;
                        Ok(Some(p))
                    });
                    self.save = Some((self.text_key(), task));
                }
                if busy {
                    theme::spinner(ui);
                }
            });
        });
        ui.separator();
        let mut action: Option<(usize, i32)> = None; // (cell, -1 up / 1 down / 0 delete / 2 run)
        // a run counts cells, and a running cell has to stay to report what it changed
        let busy = self.waiting.is_some() || self.run_all.is_some() || self.cells.iter().any(|c| c.task.is_some());
        egui::ScrollArea::vertical().id_salt(("nb", self.id)).auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 4)).show(ui, |ui| {
                let row_h = font * 1.45;
                for (i, c) in self.cells.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(if c.kind == Kind::Sql { "SQL" } else { "Text" }).small().color(p.muted));
                        if c.kind == Kind::Sql {
                            if ui.add_enabled(c.task.is_none(), egui::Button::new(icon::PLAY)).on_hover_text("Run cell (Ctrl+Enter)").clicked() {
                                action = Some((i, 2));
                            }
                        } else if ui.button(if c.editing { icon::CHECK } else { icon::PENCIL_SIMPLE }).on_hover_text(if c.editing { "Done" } else { "Edit" }).clicked() {
                            c.editing = !c.editing;
                        }
                        if c.task.is_some() {
                            theme::spinner(ui);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if busy {
                                ui.disable();
                            }
                            if ui.button(icon::TRASH).on_hover_text("Delete cell").clicked() {
                                action = Some((i, 0));
                            }
                            if ui.button(icon::ARROW_DOWN).on_hover_text("Move down").clicked() {
                                action = Some((i, 1));
                            }
                            if ui.button(icon::ARROW_UP).on_hover_text("Move up").clicked() {
                                action = Some((i, -1));
                            }
                        });
                    });
                    if c.editing {
                        let lines = c.editor.text.lines().count().clamp(3, 24) as f32;
                        let size = egui::vec2(ui.available_width(), (lines + 1.0) * row_h + 8.0);
                        let r = ui.allocate_ui(size, |ui| c.editor.show(ui, d, font)).response;
                        if theme::graphite() {
                            // the editor has no ground of its own there
                            ui.painter().rect_stroke(r.rect, 6.0, ui.visuals().widgets.noninteractive.bg_stroke, egui::StrokeKind::Outside);
                        }
                        if c.kind == Kind::Sql && ui.memory(|m| m.has_focus(c.editor.id)) && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)) {
                            action = Some((i, 2));
                        }
                    } else {
                        let r = egui::Frame::new().inner_margin(egui::Margin::symmetric(6, 4)).show(ui, |ui| markdown(ui, &c.editor.text)).response;
                        if r.interact(egui::Sense::click()).double_clicked() {
                            c.editing = true;
                        }
                    }
                    match &c.output {
                        Some(Output::Message(m)) => {
                            ui.label(RichText::new(m).color(p.muted));
                        }
                        Some(Output::Error(e)) => {
                            ui.colored_label(p.err, e);
                        }
                        Some(Output::Rows { .. }) => {
                            if let Some(g) = c.grid.as_mut() {
                                let h = (g.table.rows.len() as f32 + 2.0) * 24.0;
                                ui.allocate_ui(egui::vec2(ui.available_width(), h.min(280.0)), |ui| g.show(ui, &st.store.settings.null_text, font - 1.0));
                            }
                        }
                        None => {}
                    }
                    ui.add_space(10.0);
                }
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  SQL", icon::PLUS)).clicked() {
                        self.push(Kind::Sql, String::new(), None);
                    }
                    if ui.button(format!("{}  Text", icon::PLUS)).clicked() {
                        self.push(Kind::Markdown, String::new(), None);
                        if let Some(c) = self.cells.last_mut() {
                            c.editing = true;
                        }
                    }
                });
            });
        });
        match action {
            Some((i, 2)) if self.cells[i].task.is_none() && self.waiting.is_none() => self.start(i, st),
            Some((i, 0)) => _ = self.cells.remove(i),
            Some((i, -1)) if i > 0 => self.cells.swap(i, i - 1),
            Some((i, 1)) if i + 1 < self.cells.len() => self.cells.swap(i, i + 1),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_format() {
        let json = r##"{"connection": "Demo", "cells": [
            {"kind": "markdown", "text": "# Hi"},
            {"kind": "sql", "text": "select 1 from dual", "output": {"rows": {"cols": ["1"], "rows": [["1"]], "more": false}}}
        ]}"##;
        let f: NbFile = serde_json::from_str(json).unwrap();
        assert_eq!(f.cells.len(), 2);
        assert!(matches!(f.cells[1].output, Some(Output::Rows { .. })));
        let back = serde_json::to_string(&f).unwrap();
        assert!(back.contains("\"kind\":\"sql\""));
    }
}
