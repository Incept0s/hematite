//! Data import: CSV, TSV, Excel and JSON files into a new or an existing
//! table. Rows go in as multi-row INSERTs inside one transaction on the
//! connection's browsing session, so a failure leaves nothing behind.

use crate::app::{State, ToastKind};
use crate::db::{Cell, Col, DbError, InfoTab, ObjKind, ObjRef, Task};
use crate::export;
use crate::sql::{self, Dialect};
use crate::theme;
use egui::{Align, Layout, RichText};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Source {
    pub cols: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
}

/// Read a file by its extension: .xlsx/.xls/.ods, .json, anything else as delimited text.
pub fn read(path: &Path, header: bool) -> Result<Source, String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut rows = match ext.as_str() {
        "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" => read_sheet(path)?,
        "json" => return read_json(path),
        _ => read_text(&text_of(path)?)?,
    };
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    for r in &mut rows {
        r.resize(width, None);
    }
    let cols = if header && !rows.is_empty() {
        rows.remove(0).into_iter().enumerate().map(|(i, c)| c.unwrap_or_else(|| format!("column_{}", i + 1))).collect()
    } else {
        (1..=width).map(|i| format!("column_{i}")).collect()
    };
    Ok(Source { cols, rows })
}

fn text_of(path: &Path) -> Result<String, String> {
    std::fs::read(path).map(decode).map_err(|e| format!("{}: {e}", path.display()))
}

/// Text files as spreadsheets write them: UTF-8 or UTF-16 with a mark in front, else Windows-1252.
fn decode(bytes: Vec<u8>) -> String {
    /// What the bytes 0x80 to 0x9F stand for.
    const HIGH: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    for (mark, unit) in [([0xFF, 0xFE], u16::from_le_bytes as fn([u8; 2]) -> u16), ([0xFE, 0xFF], u16::from_be_bytes)] {
        if let Some(b) = bytes.strip_prefix(&mark) {
            return String::from_utf16_lossy(&b.chunks_exact(2).map(|c| unit([c[0], c[1]])).collect::<Vec<_>>());
        }
    }
    match String::from_utf8(bytes) {
        Ok(s) => s.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(s),
        Err(e) => {
            let high: Vec<char> = HIGH.chars().collect();
            e.as_bytes().iter().map(|&b| if (0x80..0xA0).contains(&b) { high[usize::from(b) - 0x80] } else { b as char }).collect()
        }
    }
}

fn read_text(text: &str) -> Result<Vec<Vec<Cell>>, String> {
    // the delimiter that splits the first line most often
    let first = text.lines().next().unwrap_or("");
    let delim = [b',', b';', b'\t', b'|'].into_iter().max_by_key(|d| first.matches(*d as char).count()).unwrap_or(b',');
    let mut r = csv::ReaderBuilder::new().delimiter(delim).has_headers(false).flexible(true).from_reader(text.as_bytes());
    r.records()
        .map(|rec| {
            let rec = rec.map_err(|e| e.to_string())?;
            Ok(rec.iter().map(|f| (!f.is_empty()).then(|| f.to_string())).collect())
        })
        .collect()
}

fn read_sheet(path: &Path) -> Result<Vec<Vec<Cell>>, String> {
    use calamine::{Data, Reader};
    let mut wb = calamine::open_workbook_auto(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let first = wb.sheet_names().first().cloned().ok_or("The workbook has no sheets.")?;
    let range = wb.worksheet_range(&first).map_err(|e| e.to_string())?;
    Ok(range
        .rows()
        .map(|row| {
            row.iter()
                .map(|v| match v {
                    Data::Empty | Data::Error(_) => None,
                    Data::Int(i) => Some(i.to_string()),
                    Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => Some(format!("{}", *f as i64)),
                    Data::Float(f) => Some(f.to_string()),
                    Data::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
                    Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => Some(s.clone()),
                    Data::DateTime(d) => d.as_datetime().map(|t| {
                        let s = t.format("%Y-%m-%d %H:%M:%S").to_string();
                        s.strip_suffix(" 00:00:00").map(str::to_string).unwrap_or(s)
                    }),
                })
                .collect()
        })
        .collect())
}

/// An array of objects; columns are the keys in the order they first appear.
fn read_json(path: &Path) -> Result<Source, String> {
    let text = text_of(path)?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let items = v.as_array().ok_or("The JSON file must hold an array of objects.")?;
    let mut cols: Vec<String> = Vec::new();
    for it in items {
        for k in it.as_object().into_iter().flat_map(|o| o.keys()) {
            if !cols.contains(k) {
                cols.push(k.clone());
            }
        }
    }
    let rows = items
        .iter()
        .map(|it| {
            cols.iter()
                .map(|c| match it.get(c) {
                    None | Some(serde_json::Value::Null) => None,
                    Some(serde_json::Value::String(s)) => Some(s.clone()),
                    Some(serde_json::Value::Bool(b)) => Some(if *b { "1" } else { "0" }.into()),
                    Some(other) => Some(other.to_string()),
                })
                .collect()
        })
        .collect();
    Ok(Source { cols, rows })
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ty {
    Int,
    Num,
    Date,
    Timestamp,
    Text(usize),
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && s.chars().filter(char::is_ascii_digit).count() == 8
}

fn is_timestamp(s: &str) -> bool {
    s.len() >= 16
        && s.is_char_boundary(10)
        && is_date(&s[..10])
        && matches!(s.as_bytes()[10], b' ' | b'T')
        && s[11..].chars().all(|c| c.is_ascii_digit() || c == ':' || c == '.')
}

/// The narrowest type every value of a column fits.
fn infer(rows: &[Vec<Cell>], col: usize) -> Ty {
    let vals: Vec<&str> = rows.iter().filter_map(|r| r.get(col)?.as_deref()).collect();
    let longest = vals.iter().map(|v| v.chars().count()).max().unwrap_or(0);
    if vals.is_empty() {
        return Ty::Text(longest);
    }
    let int = |v: &&str| {
        let digits = v.strip_prefix('-').unwrap_or(v);
        !digits.is_empty() && digits.len() <= 18 && digits.chars().all(|c| c.is_ascii_digit())
    };
    // article and phone numbers: as a number they would lose the start
    let code = |v: &&str| v.starts_with('+') || (v.len() > 1 && v.starts_with('0') && v.bytes().all(|b| b.is_ascii_digit()));
    if vals.iter().any(code) {
        Ty::Text(longest)
    } else if vals.iter().all(int) {
        Ty::Int
    } else if vals.iter().all(|v| v.parse::<f64>().is_ok_and(f64::is_finite)) {
        Ty::Num
    } else if vals.iter().all(|v| is_date(v)) {
        Ty::Date
    } else if vals.iter().all(|v| is_timestamp(v)) {
        Ty::Timestamp
    } else {
        Ty::Text(longest)
    }
}

fn type_sql(t: Ty, d: Dialect) -> String {
    match (t, d) {
        (Ty::Int, Dialect::Oracle) => "NUMBER(19)".into(),
        (Ty::Int, _) => "BIGINT".into(),
        (Ty::Num, Dialect::Oracle) => "NUMBER".into(),
        (Ty::Num, Dialect::Postgres) => "NUMERIC".into(),
        (Ty::Num, Dialect::MySql) => "DOUBLE".into(),
        (Ty::Date, _) => "DATE".into(),
        (Ty::Timestamp, Dialect::MySql) => "DATETIME(6)".into(),
        (Ty::Timestamp, _) => "TIMESTAMP".into(),
        (Ty::Text(n), Dialect::Oracle) if n <= 4000 => format!("VARCHAR2({} CHAR)", n.max(1).div_ceil(50) * 50),
        (Ty::Text(_), Dialect::Oracle) => "CLOB".into(),
        (Ty::Text(_), Dialect::Postgres) => "TEXT".into(),
        // MySQL rows max out at 64 KB, so long text goes out of row
        (Ty::Text(n), Dialect::MySql) if n <= 255 => "VARCHAR(255)".into(),
        (Ty::Text(_), Dialect::MySql) => "TEXT".into(),
    }
}

/// A column name the database takes without quotes.
fn col_name(raw: &str, i: usize, d: Dialect) -> String {
    let mut s: String = raw.trim().chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
    s = s.trim_matches('_').chars().take(60).collect();
    if s.is_empty() {
        s = format!("column_{}", i + 1);
    }
    if s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        s = format!("c_{s}");
    }
    match d {
        Dialect::Oracle => s.to_uppercase(),
        Dialect::Postgres => s.to_lowercase(),
        Dialect::MySql => s,
    }
}

pub fn numeric_type(ty: &str) -> bool {
    // not the values of enum('print', '1')
    let t = ty.split('(').next().unwrap_or("").to_uppercase();
    ["NUMBER", "INT", "DEC", "NUMERIC", "FLOAT", "DOUBLE", "REAL", "SERIAL", "BINARY_"].iter().any(|k| t.contains(k))
}

/// One INSERT for a batch of rows; Oracle has no multi-row VALUES, so INSERT ALL.
pub fn insert_sql(target: &str, cols: &[Col], rows: &[Vec<Cell>], d: Dialect) -> String {
    let names = cols.iter().map(|c| sql::ident(&c.name, d)).collect::<Vec<_>>().join(", ");
    let values = |r: &Vec<Cell>| r.iter().zip(cols).map(|(v, c)| export::sql_value(v, c, d)).collect::<Vec<_>>().join(", ");
    match d {
        Dialect::Oracle => {
            let mut s = String::from("INSERT ALL\n");
            for r in rows {
                s.push_str(&format!("  INTO {target} ({names}) VALUES ({})\n", values(r)));
            }
            s.push_str("SELECT 1 FROM dual");
            s
        }
        _ => {
            let rows: Vec<String> = rows.iter().map(|r| format!("({})", values(r))).collect();
            format!("INSERT INTO {target} ({names}) VALUES\n{}", rows.join(",\n"))
        }
    }
}

/// Insert a batch of rows. Oracle takes no text literal over 4000 bytes: rows with one go one by one, with binds.
pub fn insert_rows(db: &mut dyn crate::db::Db, target: &str, cols: &[Col], rows: &[Vec<Cell>], d: Dialect) -> crate::db::R<()> {
    let long = |v: &Cell| d == Dialect::Oracle && v.as_ref().is_some_and(|v| v.len() > 4000);
    let (big, small): (Vec<_>, Vec<_>) = rows.iter().cloned().partition(|r| r.iter().any(long));
    if !small.is_empty() {
        db.exec(&insert_sql(target, cols, &small, d), &[], 1)?;
    }
    let names = cols.iter().map(|c| sql::ident(&c.name, d)).collect::<Vec<_>>().join(", ");
    for r in &big {
        let mut binds = Vec::new();
        let values: Vec<String> = (r.iter().zip(cols).enumerate())
            .map(|(i, (v, c))| {
                if !long(v) {
                    return export::sql_value(v, c, d);
                }
                binds.push((format!("v{i}"), v.clone()));
                format!(":v{i}")
            })
            .collect();
        db.exec(&format!("INSERT INTO {target} ({names}) VALUES ({})", values.join(", ")), &binds, 1)?;
    }
    Ok(())
}

/// Target of one source column in a new table.
struct NewCol {
    include: bool,
    name: String,
    ty: String,
}

pub struct ImportDlg {
    conn: String,
    d: Dialect,
    schema: String,
    header: bool,
    path: Option<PathBuf>,
    pick: Option<Task<Option<PathBuf>>>,
    src: Option<Source>,
    error: Option<String>,
    new_table: bool,
    table_name: String,
    tables: Option<Task<Vec<(String, bool)>>>,
    table_list: Vec<String>,
    /// `table_list` is known, even when it is empty.
    listed: bool,
    target: String,
    target_cols: Option<Task<crate::db::Table>>,
    cols: Vec<Col>,
    /// Existing table: target column index for each source column.
    mapping: Vec<Option<usize>>,
    new_cols: Vec<NewCol>,
    run: Option<Task<usize>>,
    progress: Arc<AtomicUsize>,
    finished: bool,
}

impl ImportDlg {
    /// `table`: import into this existing table; `None` starts with a new one.
    pub fn new(conn: String, d: Dialect, schema: String, table: Option<String>) -> ImportDlg {
        ImportDlg {
            conn,
            d,
            schema,
            header: true,
            path: None,
            pick: None,
            src: None,
            error: None,
            new_table: table.is_none(),
            table_name: String::new(),
            tables: None,
            table_list: Vec::new(),
            listed: false,
            target: table.unwrap_or_default(),
            target_cols: None,
            cols: Vec::new(),
            mapping: Vec::new(),
            new_cols: Vec::new(),
            run: None,
            progress: Arc::new(AtomicUsize::new(0)),
            finished: false,
        }
    }

    /// Rows are on their way into the database.
    pub fn busy(&self) -> bool {
        self.run.is_some()
    }

    fn load(&mut self) {
        let Some(path) = &self.path else { return };
        match read(path, self.header) {
            Ok(src) => {
                self.new_cols = (0..src.cols.len())
                    .map(|i| NewCol { include: true, name: col_name(&src.cols[i], i, self.d), ty: type_sql(infer(&src.rows, i), self.d) })
                    .collect();
                if self.table_name.is_empty() {
                    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    self.table_name = col_name(&stem, 0, self.d);
                }
                self.src = Some(src);
                self.error = None;
                self.map_by_name();
            }
            Err(e) => {
                self.src = None;
                self.error = Some(e);
            }
        }
    }

    /// Match source and target columns by name, ignoring case and punctuation.
    fn map_by_name(&mut self) {
        let Some(src) = &self.src else { return };
        let norm = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
        let mut taken = std::collections::HashSet::new();
        self.mapping =
            src.cols.iter().map(|s| self.cols.iter().position(|c| norm(&c.name) == norm(s)).filter(|&i| taken.insert(i))).collect();
    }

    /// Show the dialog; false once it is closed or the import is done.
    pub fn ui(&mut self, ctx: &egui::Context, st: &mut State) -> bool {
        self.poll(st);
        let mut open = true;
        let mut start = false;
        let running = self.run.is_some();
        theme::modal(("import", &self.conn), ctx).show(ctx, |ui| {
            ui.set_width(640.0);
            if theme::title_bar(ui, "Import data", !running) {
                open = false;
            }
            ui.label(RichText::new(format!("into schema {}", self.schema)).weak());
            ui.add_space(8.0);
            ui.add_enabled_ui(!running, |ui| {
                ui.horizontal(|ui| {
                    let label = self.path.as_ref().map_or("No file chosen".to_string(), |p| p.display().to_string());
                    ui.label(RichText::new(label).monospace());
                    if ui.add_enabled(self.pick.is_none(), egui::Button::new("Choose file…")).clicked() {
                        self.pick = Some(Task::spawn(ctx, || {
                            Ok(rfd::FileDialog::new().add_filter("Data", &["csv", "tsv", "txt", "xlsx", "xls", "ods", "json"]).pick_file())
                        }));
                    }
                });
                if theme::check(ui, &mut self.header, "First row has column names").changed() {
                    self.load();
                }
                if let Some(e) = &self.error {
                    ui.colored_label(theme::of(ui).err, e);
                }
                let Some(src) = &self.src else { return };
                ui.label(format!("{}, {}", crate::sql::count(src.rows.len(), "row"), crate::sql::count(src.cols.len(), "column")));
                ui.separator();
                ui.horizontal(|ui| {
                    theme::radio(ui, &mut self.new_table, true, "New table");
                    theme::radio(ui, &mut self.new_table, false, "Existing table");
                });
                if self.new_table {
                    ui.horizontal(|ui| {
                        ui.label("Name");
                        ui.add(crate::theme::line_edit(&mut self.table_name));
                    });
                } else {
                    egui::ComboBox::from_id_salt(("import_target", &self.conn))
                        .selected_text(if self.target.is_empty() { "Choose a table" } else { self.target.as_str() })
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            for t in &self.table_list {
                                if ui.selectable_label(*t == self.target, t).clicked() {
                                    self.target = t.clone();
                                    self.cols.clear();
                                    self.target_cols = None;
                                }
                            }
                        });
                }
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    egui::Grid::new(("import_cols", &self.conn)).num_columns(3).spacing([12.0, 4.0]).striped(true).show(ui, |ui| {
                        ui.label(RichText::new("File column").font(crate::theme::semibold(13.0)).strong());
                        ui.label(RichText::new("Table column").font(crate::theme::semibold(13.0)).strong());
                        ui.label(RichText::new(if self.new_table { "Type" } else { "Sample" }).font(crate::theme::semibold(13.0)).strong());
                        ui.end_row();
                        for (i, name) in src.cols.iter().enumerate() {
                            ui.label(name);
                            if self.new_table {
                                let c = &mut self.new_cols[i];
                                ui.horizontal(|ui| {
                                    theme::check(ui, &mut c.include, "");
                                    ui.add_enabled(c.include, crate::theme::line_edit(&mut c.name).desired_width(180.0));
                                });
                                ui.add_enabled(c.include, crate::theme::line_edit(&mut c.ty).desired_width(150.0));
                            } else {
                                let current = self.mapping.get(i).copied().flatten();
                                egui::ComboBox::from_id_salt(("import_map", i))
                                    .selected_text(current.map_or("(skip)", |c| self.cols[c].name.as_str()))
                                    .width(180.0)
                                    .show_ui(ui, |ui| {
                                        if ui.selectable_label(current.is_none(), "(skip)").clicked() {
                                            self.mapping[i] = None;
                                        }
                                        for (j, c) in self.cols.iter().enumerate() {
                                            if ui.selectable_label(current == Some(j), &c.name).clicked() {
                                                // a table column takes one file column
                                                self.mapping.iter_mut().filter(|m| **m == Some(j)).for_each(|m| *m = None);
                                                self.mapping[i] = Some(j);
                                            }
                                        }
                                    });
                                let sample = src.rows.iter().find_map(|r| r.get(i).cloned().flatten()).unwrap_or_default();
                                ui.label(RichText::new(sample.chars().take(30).collect::<String>()).monospace().weak());
                            }
                            ui.end_row();
                        }
                    });
                });
            });
            if running {
                let done = self.progress.load(Ordering::Relaxed);
                let total = self.src.as_ref().map_or(1, |s| s.rows.len().max(1));
                ui.add(egui::ProgressBar::new(done as f32 / total as f32).text(format!("{done} of {total} rows")));
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ready = self.src.as_ref().is_some_and(|s| !s.rows.is_empty())
                        && if self.new_table {
                            !self.table_name.trim().is_empty() && self.new_cols.iter().any(|c| c.include)
                        } else {
                            !self.target.is_empty() && self.mapping.iter().any(Option::is_some)
                        };
                    let p = theme::of(ui);
                    if running {
                        theme::spinner(ui);
                    } else if ui.add_enabled(ready, egui::Button::new(RichText::new("Import").color(p.on_accent)).fill(p.accent)).clicked() {
                        start = true;
                    }
                    if ui.add_enabled(!running, egui::Button::new("Cancel")).clicked() {
                        open = false;
                    }
                });
            });
        });
        if !running && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        if start {
            self.start(st);
        }
        open && !self.finished
    }

    fn poll(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        if let Some(r) = self.pick.as_mut().and_then(|t| t.poll()) {
            self.pick = None;
            if let Ok(Some(p)) = r {
                self.path = Some(p);
                self.load();
            }
        }
        // existing tables and the chosen table's columns come from the browsing session
        if !self.new_table
            && self.tables.is_none()
            && !self.listed
            && let Some(s) = st.meta(&self.conn)
        {
            let schema = self.schema.clone();
            self.tables = Some(s.run(&ctx, move |db| db.objects(&schema, ObjKind::Table)));
        }
        if let Some(r) = self.tables.as_mut().and_then(|t| t.poll()) {
            self.tables = None;
            self.listed = true;
            self.table_list = r.map(|v| v.into_iter().map(|(n, _)| n).collect()).unwrap_or_default();
        }
        if !self.new_table
            && !self.target.is_empty()
            && self.cols.is_empty()
            && self.target_cols.is_none()
            && let Some(s) = st.meta(&self.conn)
        {
            let obj = ObjRef { kind: ObjKind::Table, schema: self.schema.clone(), name: self.target.clone() };
            self.target_cols = Some(s.run(&ctx, move |db| db.info(&obj, InfoTab::Columns)));
        }
        if let Some(r) = self.target_cols.as_mut().and_then(|t| t.poll()) {
            self.target_cols = None;
            match r {
                Ok(t) => {
                    self.cols = (0..t.rows.len())
                        .map(|r| Col { name: t.text(r, 0).to_string(), ty: t.text(r, 1).to_string(), numeric: numeric_type(t.text(r, 1)) })
                        .collect();
                    self.map_by_name();
                }
                Err(e) => self.error = Some(e.msg),
            }
        }
        if let Some(r) = self.run.as_mut().and_then(|t| t.poll()) {
            self.run = None;
            match r {
                Ok(n) => {
                    let table = if self.new_table { self.table_name.trim().to_string() } else { self.target.clone() };
                    st.toast(format!("Imported {} into {table}.", crate::sql::count(n, "row")), ToastKind::Info);
                    st.live(&self.conn).tree.objects.remove(&(self.schema.clone(), ObjKind::Table));
                    self.finished = true;
                }
                Err(e) => self.error = Some(e.msg),
            }
        }
    }

    fn start(&mut self, st: &mut State) {
        let Some(src) = &self.src else { return };
        let d = self.d;
        // the source columns that go somewhere, and what they become
        let (picks, cols, create, target): (Vec<usize>, Vec<Col>, Option<String>, String) = if self.new_table {
            let target = sql::qualified(&self.schema, self.table_name.trim(), d);
            let picks: Vec<usize> = (0..self.new_cols.len()).filter(|&i| self.new_cols[i].include).collect();
            let cols: Vec<Col> = picks
                .iter()
                .map(|&i| {
                    let c = &self.new_cols[i];
                    Col { name: c.name.trim().to_string(), ty: c.ty.trim().to_string(), numeric: numeric_type(&c.ty) }
                })
                .collect();
            let defs: Vec<String> = cols.iter().map(|c| format!("  {} {}", sql::ident(&c.name, d), c.ty)).collect();
            (picks, cols, Some(format!("CREATE TABLE {target} (\n{}\n)", defs.join(",\n"))), target)
        } else {
            let picks: Vec<usize> = (0..self.mapping.len()).filter(|&i| self.mapping[i].is_some()).collect();
            let cols = picks.iter().filter_map(|&i| self.mapping[i].map(|t| self.cols[t].clone())).collect();
            (picks, cols, None, sql::qualified(&self.schema, &self.target, d))
        };
        let rows: Vec<Vec<Cell>> = src
            .rows
            .iter()
            .map(|r| {
                picks
                    .iter()
                    .zip(&cols)
                    .map(|(&i, c)| {
                        let v = r.get(i).cloned().flatten();
                        // ISO timestamps ("2026-01-02T03:04") use a space for the databases' default formats
                        let ty = c.ty.to_uppercase();
                        match v {
                            Some(s) if (ty.starts_with("TIMESTAMP") || ty.starts_with("DATETIME")) && is_timestamp(&s) => {
                                Some(format!("{} {}", &s[..10], &s[11..]))
                            }
                            v => v,
                        }
                    })
                    .collect()
            })
            .collect();
        let ctx = st.ctx.clone();
        let Some(s) = st.meta(&self.conn) else {
            self.error = Some("Connect first.".into());
            return;
        };
        self.error = None;
        self.progress.store(0, Ordering::Relaxed);
        let progress = self.progress.clone();
        let batch = if d == Dialect::Oracle { 100 } else { 500 };
        self.run = Some(s.run(&ctx, move |db| {
            if let Some(sql) = &create {
                db.exec(sql, &[], 1)?;
            }
            match d {
                Dialect::Postgres => drop(db.exec("BEGIN", &[], 1)?),
                Dialect::MySql => drop(db.exec("START TRANSACTION", &[], 1)?),
                Dialect::Oracle => {}
            }
            // take everything back, the new table too, so the next try starts clean
            let undo = |db: &mut dyn crate::db::Db| {
                let _ = db.rollback();
                if create.is_some() {
                    let _ = db.exec(&format!("DROP TABLE {target}"), &[], 1);
                }
            };
            let mut done = 0;
            for chunk in rows.chunks(batch) {
                if let Err(e) = insert_rows(db, &target, &cols, chunk, d) {
                    undo(db);
                    return Err(DbError::new(format!("Rows {}–{}: {}\nNothing was imported.", done + 1, done + chunk.len(), e.msg)));
                }
                done += chunk.len();
                progress.store(done, Ordering::Relaxed);
            }
            if let Err(e) = db.commit() {
                undo(db);
                return Err(e);
            }
            Ok(done)
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SQL an import runs, against the three test containers.
    #[test]
    #[ignore]
    fn live_import() {
        use crate::db::{ConnectParams, Outcome};
        let csv = "id,name,born,score\n1,O'Neil,1990-01-02,1.5\n2,back\\slash,,2\n3,\"x, y\",2001-12-31,\n";
        let rows = read_text(csv).unwrap();
        let (head, body) = (rows[0].clone(), rows[1..].to_vec());
        let p = |d, port, svc: &str, user: &str, pw: &str| ConnectParams {
            dialect: Some(d),
            host: "127.0.0.1".into(),
            port,
            service: svc.into(),
            user: user.into(),
            password: pw.into(),
            ..Default::default()
        };
        let dbs = [
            (Dialect::Oracle, crate::db::oracle::connect(&p(Dialect::Oracle, 1521, "FREEPDB1", "scott", "tiger")).unwrap(), "SCOTT"),
            (Dialect::Postgres, crate::db::pg::connect(&p(Dialect::Postgres, 5433, "admin", "admin", "admin")).unwrap(), "public"),
            (Dialect::MySql, crate::db::mysql::connect(&p(Dialect::MySql, 3307, "demo", "demo", "demo")).unwrap(), "demo"),
        ];
        for (d, c, schema) in dbs {
            let mut db = c.db;
            let cols: Vec<Col> = head
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let ty = type_sql(infer(&body, i), d);
                    Col { name: col_name(h.as_deref().unwrap(), i, d), numeric: numeric_type(&ty), ty }
                })
                .collect();
            let target = sql::qualified(schema, &col_name("hematite_import", 0, d), d);
            let _ = db.exec(&format!("DROP TABLE {target}"), &[], 1);
            let defs: Vec<String> = cols.iter().map(|c| format!("{} {}", sql::ident(&c.name, d), c.ty)).collect();
            db.exec(&format!("CREATE TABLE {target} ({})", defs.join(", ")), &[], 1).unwrap();
            match db.exec(&insert_sql(&target, &cols, &body, d), &[], 1).unwrap_or_else(|e| panic!("{d:?}: {}", e.msg)) {
                Outcome::Count { n, .. } => assert_eq!(n, 3, "{d:?}"),
                _ => panic!("{d:?}: expected a row count"),
            }
            // text of any length, and more columns in one batch than a statement of Oracle's may name
            let long = "ä€".repeat(20_000);
            let wide = format!("{target}W");
            let _ = db.exec(&format!("DROP TABLE {wide}"), &[], 1);
            let text = type_sql(Ty::Text(5000), d);
            let mut wcols: Vec<Col> = (0..12).map(|i| Col { name: col_name(&format!("n{i}"), i, d), ty: type_sql(Ty::Int, d), numeric: true }).collect();
            wcols.push(Col { name: col_name("t", 12, d), ty: if d == Dialect::MySql { "LONGTEXT".into() } else { text }, numeric: false });
            let defs: Vec<String> = wcols.iter().map(|c| format!("{} {}", sql::ident(&c.name, d), c.ty)).collect();
            db.exec(&format!("CREATE TABLE {wide} ({})", defs.join(", ")), &[], 1).unwrap_or_else(|e| panic!("{d:?}: {}", e.msg));
            let mut many: Vec<Vec<Cell>> = (0..100).map(|r| (0..12).map(|c| Some((r * c).to_string())).chain([Some("x".into())]).collect()).collect();
            many[7][12] = Some(long.clone());
            insert_rows(db.as_mut(), &wide, &wcols, &many, d).unwrap_or_else(|e| panic!("{d:?}: {}", e.msg));
            let t = db.query(&format!("SELECT {} FROM {wide} ORDER BY LENGTH({0}) DESC", sql::ident(&wcols[12].name, d)), &[]).unwrap();
            assert_eq!((t.rows.len(), t.rows[0][0].as_ref() == Some(&long)), (100, true), "{d:?}");
            db.exec(&format!("DROP TABLE {wide}"), &[], 1).unwrap();
            db.commit().unwrap();
            let t = db.query(&format!("SELECT {} FROM {target} ORDER BY {}", sql::ident(&cols[1].name, d), sql::ident(&cols[0].name, d)), &[]).unwrap();
            assert_eq!(t.first_col(), ["O'Neil", "back\\slash", "x, y"], "{d:?}");
            db.exec(&format!("DROP TABLE {target}"), &[], 1).unwrap();
        }
    }

    #[test]
    fn reading_and_types() {
        let rows = read_text("id;name;born;at\n1;Ann;1990-01-02;2026-01-02T03:04:05\n2;\"B;b\";;\n").unwrap();
        assert_eq!(rows[2], [Some("2".into()), Some("B;b".into()), None, None]);
        let body = rows[1..].to_vec();
        assert_eq!(infer(&body, 0), Ty::Int);
        assert_eq!(infer(&body, 1), Ty::Text(3));
        assert_eq!(infer(&body, 2), Ty::Date);
        assert_eq!(infer(&body, 3), Ty::Timestamp);
        for code in ["00123", "+43664123"] {
            assert_eq!(infer(&[vec![Some("7".into())], vec![Some(code.into())]], 0), Ty::Text(code.len()));
        }
        assert_eq!(infer(&[vec![Some("0".into())], vec![Some("0.5".into())]], 0), Ty::Num);
        assert_eq!(decode(b"\xEF\xBB\xBFid".to_vec()), "id");
        assert_eq!(decode(b"\xFF\xFEi\0d\0".to_vec()), "id");
        assert_eq!(decode(b"\xFE\xFF\0i\0d".to_vec()), "id");
        assert_eq!(decode(b"Gr\xF6\xDFe 5 \x80".to_vec()), "Größe 5 €");
        assert_eq!(infer(&[vec![Some("1.5".into())], vec![Some("-2".into())]], 0), Ty::Num);
        assert_eq!(type_sql(Ty::Text(3), Dialect::Oracle), "VARCHAR2(50 CHAR)");
        assert_eq!(col_name("2nd name", 0, Dialect::Oracle), "C_2ND_NAME");
        let cols = vec![
            Col { name: "ID".into(), ty: "NUMBER".into(), numeric: true },
            Col { name: "NAME".into(), ty: "VARCHAR2(50)".into(), numeric: false },
        ];
        let data = vec![vec![Some("1".into()), Some("O'Neil".into())], vec![Some("2".into()), None]];
        assert_eq!(
            insert_sql("S.T", &cols, &data, Dialect::Oracle),
            "INSERT ALL\n  INTO S.T (ID, NAME) VALUES (1, 'O''Neil')\n  INTO S.T (ID, NAME) VALUES (2, NULL)\nSELECT 1 FROM dual"
        );
        assert_eq!(insert_sql("t", &cols, &data[1..], Dialect::Postgres), "INSERT INTO t (\"ID\", \"NAME\") VALUES\n(2, NULL)");
    }
}
