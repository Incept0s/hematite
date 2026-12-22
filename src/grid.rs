//! Result grid: virtual scrolling, sorting, filtering, cell selection,
//! copy, a value viewer and optional in-place editing.

use crate::db::{Cell, Col, Table};
use crate::export::{self, Format};
use crate::sql::Dialect;
use crate::theme;
use egui::{Align, Event, Key, Layout, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use egui_phosphor::bold as icon;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Pending changes of an editable grid, by table row index.
#[derive(Default)]
pub struct Edits {
    pub changed: HashMap<(usize, usize), Cell>,
    pub deleted: HashSet<usize>,
    pub added: HashSet<usize>,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.deleted.is_empty() && self.added.is_empty()
    }
}

pub enum Action {
    FetchMore,
    Export,
}

pub struct Grid {
    pub id: egui::Id,
    pub table: Table,
    pub more: bool,
    pub tag: u64,
    /// Leading columns that hold row ids and stay hidden.
    pub hidden: usize,
    pub filter: String,
    pub edits: Option<Edits>,
    pub fetching: bool,
    sort: Option<(usize, bool)>,
    order: Vec<usize>,
    order_key: Option<(usize, String, Option<(usize, bool)>)>,
    anchor: Option<(usize, usize)>,
    cursor: Option<(usize, usize)>,
    focused: bool,
    editing: Option<(usize, usize, String, bool)>,
    viewer: Option<(usize, usize, String)>,
    scroll_to: Option<usize>,
    /// Rows beyond these can no longer be fetched: another statement took the cursor.
    pub cut: bool,
    /// Table name and dialect for "Copy as INSERT".
    pub target: String,
    pub dialect: Dialect,
    /// The view opens a dialog for [`Action::Export`].
    pub can_export: bool,
    /// Draw a bar behind each number (Graphite design); with the row count they were
    /// computed for, the largest value per column (0: no bars), and whether there is room.
    pub bars: bool,
    bar_max: Option<(usize, Vec<f64>)>,
    bar_room: Option<bool>,
}

/// Widest bar of a numeric column.
const BAR_W: f32 = 90.0;

/// Numbers that name a thing instead of measuring it.
fn is_key(name: &str) -> bool {
    let n = name.to_uppercase();
    n == "ID" || ["_ID", "_NO", "_NR", "_KEY", "YEAR"].iter().any(|e| n.ends_with(e))
}

/// A sum or average without float noise: at most four decimals.
fn plain_number(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

impl Grid {
    pub fn new(table: Table, more: bool, tag: u64) -> Grid {
        Grid {
            id: egui::Id::unique(("grid", tag, crate::db::next_tag())),
            table,
            more,
            tag,
            hidden: 0,
            filter: String::new(),
            edits: None,
            fetching: false,
            sort: None,
            order: Vec::new(),
            order_key: None,
            anchor: None,
            cursor: None,
            focused: false,
            editing: None,
            viewer: None,
            scroll_to: None,
            cut: false,
            target: "TABLE_NAME".into(),
            dialect: Dialect::Oracle,
            can_export: false,
            bars: false,
            bar_max: None,
            bar_room: None,
        }
    }

    /// The largest value of each column that gets bars; 0 for text, keys,
    /// columns with negative numbers and columns with one value throughout.
    fn bar_maxima(&self) -> Vec<f64> {
        let max = |c: usize| {
            let col = &self.table.cols[c];
            if !col.numeric || is_key(&col.name) {
                return 0.0;
            }
            let (mut lo, mut hi) = (f64::INFINITY, 0.0f64);
            for v in self.table.rows.iter().filter_map(|r| r.get(c)?.as_deref()?.parse::<f64>().ok()) {
                (lo, hi) = (lo.min(v), hi.max(v));
            }
            if lo >= 0.0 && hi > lo && hi.is_finite() { hi } else { 0.0 }
        };
        (0..self.table.cols.len()).map(max).collect()
    }

    /// Number of selected cells, and sum and average when at least two of them are numbers.
    pub fn selection_stats(&self) -> Option<(usize, Option<(String, String)>)> {
        let (rows, cols) = self.selection()?;
        // a filter can leave fewer rows than were selected
        let n = rows.clone().filter(|vr| *vr < self.order.len()).count() * cols.clone().count();
        // shortcut: no sum beyond 50000 cells, it is added up again every frame
        if !(2..=50_000).contains(&n) {
            return (n > 1).then_some((n, None));
        }
        let numeric: Vec<usize> = cols.filter(|&c| self.table.cols.get(c).is_some_and(|c| c.numeric)).collect();
        let values: Vec<f64> = rows
            .filter_map(|vr| self.order.get(vr).copied())
            .flat_map(|r| numeric.iter().filter_map(move |&c| self.value(r, c).as_deref()?.parse::<f64>().ok()))
            .collect();
        let sum: f64 = values.iter().sum();
        Some((n, (values.len() > 1).then(|| (plain_number(sum), plain_number(sum / values.len() as f64)))))
    }

    pub fn append(&mut self, rows: Vec<Vec<Cell>>, more: bool) {
        self.table.rows.extend(rows);
        self.more = more && !self.cut;
        self.fetching = false;
    }

    /// Value shown for a cell, pending edits included.
    pub fn value(&self, row: usize, col: usize) -> &Cell {
        if let Some(v) = self.edits.as_ref().and_then(|e| e.changed.get(&(row, col))) {
            return v;
        }
        static NULL: Cell = None;
        self.table.rows.get(row).and_then(|r| r.get(col)).unwrap_or(&NULL)
    }

    pub fn visible_cols(&self) -> std::ops::Range<usize> {
        self.hidden..self.table.cols.len()
    }

    fn ensure_order(&mut self) {
        let key = (self.table.rows.len(), self.filter.clone(), self.sort);
        if self.order_key.as_ref() == Some(&key) {
            return;
        }
        let needle = self.filter.to_lowercase();
        let cols = self.visible_cols();
        let mut order: Vec<usize> = (0..self.table.rows.len())
            .filter(|&r| {
                needle.is_empty()
                    || cols.clone().any(|c| self.value(r, c).as_deref().is_some_and(|v| v.to_lowercase().contains(&needle)))
            })
            .collect();
        if let Some((c, asc)) = self.sort {
            let numeric = self.table.cols.get(c).is_some_and(|c| c.numeric);
            order.sort_by(|&a, &b| {
                let (va, vb) = (self.value(a, c), self.value(b, c));
                let ord = match (va, vb) {
                    (None, None) => std::cmp::Ordering::Equal,
                    // NULLs last in both directions
                    (None, _) => return std::cmp::Ordering::Greater,
                    (_, None) => return std::cmp::Ordering::Less,
                    (Some(x), Some(y)) => match (numeric, x.parse::<f64>(), y.parse::<f64>()) {
                        (true, Ok(x), Ok(y)) => x.total_cmp(&y),
                        _ => x.to_lowercase().cmp(&y.to_lowercase()),
                    },
                };
                if asc { ord } else { ord.reverse() }
            });
        }
        self.order = order;
        self.order_key = Some(key);
    }

    /// Selected block in visible coordinates: (rows, cols).
    fn selection(&self) -> Option<(std::ops::RangeInclusive<usize>, std::ops::RangeInclusive<usize>)> {
        let (a, c) = (self.anchor?, self.cursor?);
        Some((a.0.min(c.0)..=a.0.max(c.0), a.1.min(c.1)..=a.1.max(c.1)))
    }

    fn is_selected(&self, vr: usize, c: usize) -> bool {
        self.selection().is_some_and(|(rows, cols)| rows.contains(&vr) && cols.contains(&c))
    }

    /// Table rows covered by the selection.
    pub fn selected_rows(&self) -> Vec<usize> {
        match self.selection() {
            Some((rows, _)) => rows.filter_map(|vr| self.order.get(vr).copied()).collect(),
            None => Vec::new(),
        }
    }

    pub fn copy_text(&self, fmt: Format, headers: bool, table: &str, d: Dialect) -> String {
        let Some((rows, cols)) = self.selection() else { return String::new() };
        let cols: Vec<usize> = cols.collect();
        let col_defs: Vec<_> = cols.iter().map(|&c| self.table.cols[c].clone()).collect();
        let data: Vec<Vec<Cell>> = rows
            .filter_map(|vr| self.order.get(vr))
            .map(|&r| cols.iter().map(|&c| self.value(r, c).clone()).collect())
            .collect();
        let mut s = export::render(fmt, &col_defs, data.iter().map(|r| r.as_slice()), table, d, headers);
        if fmt == Format::Tsv && data.len() == 1 && cols.len() == 1 && !headers {
            s.pop(); // a single cell copies without the line break
        }
        s
    }

    /// Visible columns and the first `limit` rows in display order, for charts.
    pub fn visible_table(&self, limit: usize) -> Table {
        let (cols, mut rows) = self.export_rows();
        rows.truncate(limit);
        Table { cols, rows }
    }

    /// Number of rows an export writes.
    fn export_count(&self) -> usize {
        let e = self.edits.as_ref();
        self.order.iter().filter(|r| !e.is_some_and(|e| e.deleted.contains(r))).count()
    }

    /// Visible columns and rows in display order, without deleted rows (all rows, filtered and sorted).
    fn export_rows(&self) -> (Vec<Col>, Vec<Vec<Cell>>) {
        let cols: Vec<usize> = self.visible_cols().collect();
        let col_defs = cols.iter().map(|&c| self.table.cols[c].clone()).collect();
        let data = self
            .order
            .iter()
            .filter(|r| !self.edits.as_ref().is_some_and(|e| e.deleted.contains(r)))
            .map(|&r| cols.iter().map(|&c| self.value(r, c).clone()).collect())
            .collect();
        (col_defs, data)
    }

    pub fn export_text(&self, fmt: Format, table: &str, d: Dialect) -> String {
        let (cols, data) = self.export_rows();
        export::render(fmt, &cols, data.iter().map(|r| r.as_slice()), table, d, true)
    }

    pub fn export_bytes(&self, fmt: Format, table: &str, d: Dialect) -> Result<Vec<u8>, String> {
        if fmt == Format::Xlsx {
            let (cols, data) = self.export_rows();
            return export::xlsx(&cols, &data);
        }
        Ok(self.export_text(fmt, table, d).into_bytes())
    }

    fn set_cell(&mut self, row: usize, col: usize, v: Cell) {
        let Some(e) = self.edits.as_mut() else { return };
        let original = self.table.rows.get(row).and_then(|r| r.get(col)).cloned().flatten();
        if e.added.contains(&row) {
            self.table.rows[row][col] = v;
        } else if original == v {
            e.changed.remove(&(row, col));
        } else {
            e.changed.insert((row, col), v);
        }
    }

    /// Rows were changed, added or deleted and not saved.
    pub fn unsaved(&self) -> bool {
        self.edits.as_ref().is_some_and(|e| !e.is_empty() || self.typed())
    }

    /// The open cell editor holds something else than its cell.
    fn typed(&self) -> bool {
        self.editing.as_ref().is_some_and(|(r, c, buf, _)| buf != self.value(*r, *c).as_deref().unwrap_or(""))
    }

    /// Take over the value of an open cell editor, before saving.
    pub fn commit_editing(&mut self) {
        let typed = self.typed();
        if let Some((r, c, buf, _)) = self.editing.take() && typed {
            self.set_cell(r, c, Some(buf));
        }
    }

    pub fn add_row(&mut self) {
        if self.edits.is_none() {
            return;
        }
        self.filter.clear(); // it would hide the new row
        self.table.rows.push(vec![None; self.table.cols.len()]);
        let r = self.table.rows.len() - 1;
        self.edits.as_mut().unwrap().added.insert(r);
        self.ensure_order();
        if let Some(vr) = self.order.iter().position(|&x| x == r) {
            let c = self.hidden;
            self.anchor = Some((vr, c));
            self.cursor = Some((vr, c));
            self.scroll_to = Some(vr);
            self.editing = Some((r, c, String::new(), true));
        }
    }

    pub fn delete_selected(&mut self) {
        let rows = self.selected_rows();
        let Some(e) = self.edits.as_mut() else { return };
        let mut added = Vec::new();
        for r in rows {
            if e.added.contains(&r) {
                added.push(r);
            } else if !e.deleted.insert(r) {
                e.deleted.remove(&r);
            }
        }
        if !added.is_empty() {
            self.drop_added(added);
        }
    }

    /// Remove new rows that were never saved; the rows after them move up.
    fn drop_added(&mut self, mut rows: Vec<usize>) {
        let Some(e) = self.edits.as_mut() else { return };
        rows.sort_unstable();
        let up = |r: usize| r - rows.partition_point(|&x| x < r);
        let kept = |r: &usize| rows.binary_search(r).is_err();
        e.changed = e.changed.drain().filter(|((r, _), _)| kept(r)).map(|((r, c), v)| ((up(r), c), v)).collect();
        e.deleted = e.deleted.drain().filter(kept).map(up).collect();
        e.added = e.added.drain().filter(kept).map(up).collect();
        for r in rows.iter().rev() {
            self.table.rows.remove(*r);
        }
        self.reset_view();
    }

    fn reset_view(&mut self) {
        self.editing = None;
        self.viewer = None;
        self.order_key = None;
        self.anchor = None;
        self.cursor = None;
        self.ensure_order();
    }

    fn set_selected_null(&mut self) {
        let Some((rows, cols)) = self.selection() else { return };
        let targets: Vec<(usize, usize)> = rows
            .filter_map(|vr| self.order.get(vr).copied())
            .flat_map(|r| cols.clone().map(move |c| (r, c)))
            .collect();
        for (r, c) in targets {
            self.set_cell(r, c, None);
        }
    }

    /// The changes were saved: they become plain rows, read-only until the query runs again.
    pub fn settle(&mut self) {
        let Some(e) = self.edits.take() else { return };
        for ((r, c), v) in e.changed {
            self.table.rows[r][c] = v;
        }
        let mut r = 0..;
        self.table.rows.retain(|_| !e.deleted.contains(&r.next().unwrap()));
        self.reset_view();
    }

    pub fn revert(&mut self) {
        if let Some(e) = self.edits.as_mut() {
            e.changed.clear();
            e.deleted.clear();
            let added = e.added.iter().copied().collect();
            self.drop_added(added);
        }
    }

    pub fn row_count_label(&self) -> String {
        let n = self.table.rows.len();
        let shown = if self.filter.is_empty() { String::new() } else { format!("{} of ", self.order.len()) };
        let more = if self.more { "+" } else { "" };
        if self.cut && self.filter.is_empty() {
            return format!("first {n} rows");
        }
        format!("{shown}{n}{more} row{}", if n == 1 { "" } else { "s" })
    }

    fn handle_keys(&mut self, ui: &egui::Ui, n: usize) {
        let ncols = self.table.cols.len();
        if !self.focused || n == 0 || ncols <= self.hidden || ui.ctx().memory(|m| m.focused().is_some()) {
            return;
        }
        let (mut copy, mut all) = (false, false);
        let mut mv: Option<(isize, isize, bool)> = None;
        let mut enter = false;
        ui.input(|i| {
            for e in &i.events {
                match e {
                    Event::Copy => copy = true,
                    Event::Key { key, pressed: true, modifiers, .. } => {
                        let step = |d: isize| if modifiers.command { d * 1_000_000 } else { d };
                        match key {
                            Key::ArrowUp => mv = Some((step(-1), 0, modifiers.shift)),
                            Key::ArrowDown => mv = Some((step(1), 0, modifiers.shift)),
                            Key::ArrowLeft => mv = Some((0, step(-1), modifiers.shift)),
                            Key::ArrowRight => mv = Some((0, step(1), modifiers.shift)),
                            Key::PageUp => mv = Some((-25, 0, modifiers.shift)),
                            Key::PageDown => mv = Some((25, 0, modifiers.shift)),
                            Key::A if modifiers.command => all = true,
                            Key::Enter | Key::F2 => enter = true,
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        });
        if copy {
            let s = self.copy_text(Format::Tsv, false, "", Dialect::Oracle);
            ui.ctx().copy_text(s);
        }
        if all {
            self.anchor = Some((0, self.hidden));
            self.cursor = Some((n - 1, ncols - 1));
        }
        if let Some((dr, dc, shift)) = mv {
            let cur = self.cursor.unwrap_or((0, self.hidden));
            let r = (cur.0 as isize + dr).clamp(0, n as isize - 1) as usize;
            let c = (cur.1 as isize + dc).clamp(self.hidden as isize, ncols as isize - 1) as usize;
            self.cursor = Some((r, c));
            if !shift {
                self.anchor = Some((r, c));
            }
            self.scroll_to = Some(r);
        }
        if enter && let Some((vr, c)) = self.cursor && let Some(&r) = self.order.get(vr) {
            if self.edits.is_some() {
                self.editing = Some((r, c, self.value(r, c).clone().unwrap_or_default(), true));
            } else {
                self.viewer = Some((r, c, self.value(r, c).clone().unwrap_or_default()));
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, null_text: &str, font_size: f32) -> Option<Action> {
        self.ensure_order();
        let p = theme::of(ui);
        let font = theme::mono(font_size);
        let n = self.order.len();
        let mut action = None;
        self.handle_keys(ui, n);

        let graphite = theme::graphite();
        let tone = theme::tone(ui.visuals().dark_mode);
        let row_h = if graphite { (font_size * 1.8).max(22.0) } else { (font_size * 1.45).max(20.0) };
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
        // characters of the longest value among the first rows
        let value_len = |c: usize| {
            let len = |r: &Vec<Cell>| r.get(c).and_then(|v| v.as_deref()).map_or(null_text.chars().count(), |v| v.lines().next().unwrap_or("").chars().count());
            self.table.rows.iter().take(200).map(len).max().unwrap_or(0)
        };
        // Graphite's header has an icon in front of the name
        let extra = if graphite { 5 } else { 2 };
        // a plan or a list of one column has the room
        let most = if self.visible_cols().len() == 1 { 160 } else { 48 };
        let mut widths: Vec<f32> = self
            .visible_cols()
            .map(|c| {
                let longest = value_len(c).max(self.table.cols[c].name.chars().count() + extra);
                (longest.clamp(4, most) as f32) * char_w + 18.0
            })
            .collect();
        // width of the numbers in front of the bars, per table column; 0 without bars
        let mut num_w = vec![0.0f32; self.table.cols.len()];
        // columns whose bars were switched off, by upper-case name, for every result
        let off_id = egui::Id::unique("grid_bars_off");
        let off: Vec<String> = ui.data_mut(|d| d.get_persisted(off_id)).unwrap_or_default();
        let mut bar_toggle: Option<String> = None;
        if graphite && self.bars {
            if self.bar_max.as_ref().is_none_or(|(rows, _)| *rows != self.table.rows.len()) {
                self.bar_max = Some((self.table.rows.len(), self.bar_maxima()));
            }
            let max = &self.bar_max.as_ref().unwrap().1;
            let barred: Vec<usize> = self.visible_cols().filter(|&c| max[c] > 0.0 && !off.contains(&self.table.cols[c].name.to_uppercase())).collect();
            let full = |c: usize| value_len(c) as f32 * char_w + 24.0 + BAR_W;
            // bars only where they do not push columns out of view
            let total: f32 = self.visible_cols().zip(&widths).map(|(c, &w)| if barred.contains(&c) { w.max(full(c)) } else { w } + 18.0).sum();
            if *self.bar_room.get_or_insert(total + 60.0 <= ui.available_width()) {
                for c in barred {
                    widths[c - self.hidden] = widths[c - self.hidden].max(full(c));
                    num_w[c] = value_len(c) as f32 * char_w + 4.0;
                }
            }
        }
        let bar_max = self.bar_max.as_ref().map(|m| m.1.clone()).unwrap_or_default();
        let selection = self.selection();
        // left and right of a cell's content; fills and outlines cover it too
        let pad = if graphite { 9.0 } else { 4.0 };
        let digits = (n.max(1) as f32).log10().floor() + 1.0;
        let editable = self.edits.is_some();
        let can_export = self.can_export;
        let mut clicked: Option<(usize, usize, bool)> = None;
        let mut double: Option<(usize, usize)> = None;
        let mut sort_click: Option<usize> = None;
        let mut max_row_seen = 0;
        let mut commit_edit: Option<(usize, usize, Cell)> = None;
        let mut cancel_edit = false;
        let mut menu_pick: Option<MenuAction> = None;
        let mut editing = self.editing.take();

        let margin = if graphite { egui::Margin::symmetric(9, 0) } else { ui.visuals().table.cell_margin };
        let mut tb = TableBuilder::new(ui)
            .id_salt(self.id)
            .striped(!graphite)
            .cell_margin(margin)
            .resizable(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .min_scrolled_height(0.0)
            .auto_shrink([false, false])
            .column(Column::exact(digits * char_w + 26.0));
        for w in &widths {
            tb = tb.column(Column::initial(*w).at_least(36.0).clip(true));
        }
        if let Some(r) = self.scroll_to.take() {
            tb = tb.scroll_to_row(r, None);
        }
        let hidden = self.hidden;
        let ncols = self.table.cols.len();
        let header_bg = |ui: &egui::Ui| {
            let r = ui.max_rect().expand2(egui::vec2(pad, 0.0));
            // the panel colour, not the stripe colour, so the header never reads as a row
            ui.painter().rect_filled(r, 0.0, if graphite { ui.visuals().window_fill } else { ui.visuals().panel_fill });
            // Graphite's cells have no margin below, the clip would halve the line
            let y = if graphite { r.bottom() - 0.5 } else { r.bottom() };
            ui.painter().hline(r.x_range(), y, ui.visuals().widgets.noninteractive.bg_stroke);
        };
        let table = tb.header(row_h + 4.0, |mut h| {
            h.col(|ui| {
                header_bg(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let size = if graphite { 12.0 } else { 13.0 };
                    ui.label(RichText::new("#").size(size).color(p.muted))
                });
            });
            for c in hidden..ncols {
                h.col(|ui| {
                    header_bg(ui);
                    let col = &self.table.cols[c];
                    let arrow = match self.sort {
                        Some((sc, true)) if sc == c => format!(" {}", icon::CARET_UP),
                        Some((sc, false)) if sc == c => format!(" {}", icon::CARET_DOWN),
                        _ => String::new(),
                    };
                    let title: egui::WidgetText = if graphite {
                        let ty = col.ty.to_uppercase();
                        let kind = if col.numeric { icon::HASH } else if ty.contains("DATE") || ty.contains("TIME") { icon::CALENDAR_BLANK } else { icon::TEXT_AA };
                        let mut job = egui::text::LayoutJob::default();
                        let mut add = |s: &str, size: f32, c| job.append(s, 0.0, egui::TextFormat { font_id: theme::semibold(size), color: c, valign: Align::Center, ..Default::default() });
                        add(kind, 12.0, tone.faint);
                        add(&format!("  {}", col.name), 12.0, if arrow.is_empty() { p.muted } else { tone.strong });
                        add(&arrow, 11.0, p.accent);
                        job.into()
                    } else {
                        RichText::new(format!("{}{arrow}", col.name)).font(crate::theme::semibold(13.0)).strong().into()
                    };
                    let has_bars = bar_max.get(c).is_some_and(|m| *m > 0.0);
                    let hint = if has_bars { "Click to sort, right-click to show or hide its bars" } else { "Click to sort" };
                    let r = ui
                        .add(egui::Label::new(title).sense(Sense::click()).truncate())
                        .on_hover_text(if col.ty.is_empty() { hint.to_string() } else { format!("{}\n{hint}", col.ty) });
                    if r.clicked() {
                        sort_click = Some(c);
                    }
                    if has_bars {
                        let name = col.name.to_uppercase();
                        r.context_menu(|ui| {
                            let text = if off.contains(&name) { format!("{}  Show bars", icon::CHART_BAR_HORIZONTAL) } else { format!("{}  Hide bars", icon::EYE_SLASH) };
                            if ui.button(text).clicked() {
                                bar_toggle = Some(name.clone());
                            }
                        });
                    }
                });
            }
        });
        table.body(|body| {
            body.rows(row_h, n, |mut row| {
                let vr = row.index();
                max_row_seen = max_row_seen.max(vr);
                let r = self.order[vr];
                let edits = self.edits.as_ref();
                let added = edits.is_some_and(|e| e.added.contains(&r));
                let deleted = edits.is_some_and(|e| e.deleted.contains(&r));
                let changed_row = edits.is_some_and(|e| e.changed.keys().any(|(er, _)| *er == r));
                let (_, resp) = row.col(|ui| {
                    if deleted {
                        ui.painter().rect_filled(ui.max_rect(), 0.0, p.deleted);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mark = if added {
                            "+ "
                        } else if deleted {
                            "− "
                        } else if changed_row {
                            "• "
                        } else {
                            ""
                        };
                        ui.label(RichText::new(format!("{mark}{}", vr + 1)).font(font.clone()).color(p.muted));
                    });
                });
                if resp.clicked() {
                    clicked = Some((vr, usize::MAX, false));
                }
                for c in hidden..ncols {
                    let selected = self.is_selected(vr, c);
                    let is_editing = matches!(editing, Some((er, ec, _, _)) if er == r && ec == c);
                    let changed = edits.is_some_and(|e| e.changed.contains_key(&(r, c)));
                    let numeric = self.table.cols[c].numeric;
                    let value = self.value(r, c).clone();
                    let (_, resp) = row.col(|ui| {
                        let bg = if selected {
                            Some(p.cell_sel)
                        } else if deleted {
                            Some(p.deleted)
                        } else if changed {
                            Some(p.changed)
                        } else if added {
                            Some(p.added)
                        } else {
                            None
                        };
                        let cell = ui.max_rect().expand2(egui::vec2(pad, 0.0));
                        if let Some(bg) = bg {
                            ui.painter().rect_filled(cell, 0.0, bg);
                        }
                        if graphite && selected && let Some((rows, cols)) = &selection {
                            // one outline around the whole block
                            let (r, s) = (cell.shrink(0.5), egui::Stroke::new(1.5, p.accent));
                            let edges = [
                                (vr == *rows.start(), [r.left_top(), r.right_top()]),
                                (vr == *rows.end(), [r.left_bottom(), r.right_bottom()]),
                                (c == *cols.start(), [r.left_top(), r.left_bottom()]),
                                (c == *cols.end(), [r.right_top(), r.right_bottom()]),
                            ];
                            for (_, line) in edges.into_iter().filter(|e| e.0) {
                                ui.painter().line_segment(line, s);
                            }
                        }
                        if is_editing {
                            let Some((_, _, buf, first)) = editing.as_mut() else { return };
                            let te = ui.add(crate::theme::line_edit(buf).font(font.clone()).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
                            if *first {
                                te.request_focus();
                                *first = false;
                            }
                            let esc = ui.input(|i| i.key_pressed(Key::Escape));
                            if esc {
                                cancel_edit = true;
                            } else if te.lost_focus() {
                                commit_edit = Some((r, c, Some(buf.clone())));
                            }
                            return;
                        }
                        let text = match &value {
                            None => RichText::new(null_text).italics().color(p.muted),
                            Some(v) => {
                                let first_line = v.lines().next().unwrap_or("");
                                let shown: String = first_line.chars().take(300).collect();
                                let ellipsis = shown.len() < v.len();
                                RichText::new(if ellipsis { format!("{shown} …") } else { shown })
                            }
                        }
                        .font(font.clone());
                        let label = egui::Label::new(text).truncate().selectable(false);
                        if num_w[c] > 0.0 && value.is_some() {
                            // the number first, right-aligned; the bars start at one common line
                            let full = ui.max_rect();
                            let split = full.left() + num_w[c];
                            let part = egui::UiBuilder::new().max_rect(full.with_max_x(split)).layout(Layout::right_to_left(Align::Center));
                            ui.scope_builder(part, |ui| ui.add(label));
                            let share = value.as_deref().and_then(|v| v.parse::<f64>().ok()).map_or(0.0, |v| (v / bar_max[c]).clamp(0.0, 1.0)) as f32;
                            let room = (full.right() - 6.0 - split - 12.0).max(0.0);
                            if share > 0.0 {
                                let at = egui::pos2(split + 12.0, full.center().y - 3.0);
                                ui.painter().rect_filled(egui::Rect::from_min_size(at, egui::vec2((room * share).max(2.0), 6.0)), 1.5, tone.bar);
                            }
                        } else if numeric {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(label));
                        } else {
                            ui.add(label);
                        }
                    });
                    if resp.clicked() {
                        clicked = Some((vr, c, ui_shift(&resp)));
                    }
                    if resp.double_clicked() {
                        double = Some((r, c));
                    }
                    if resp.secondary_clicked() && !self.is_selected(vr, c) {
                        clicked = Some((vr, c, false));
                    }
                    resp.context_menu(|ui| {
                        if let Some(a) = cell_menu(ui, editable, can_export) {
                            menu_pick = Some(a);
                        }
                    });
                }
            });
        });

        // apply interactions after drawing
        self.editing = editing;
        if let Some(name) = bar_toggle {
            ui.data_mut(|d| {
                let off: &mut Vec<String> = d.get_persisted_mut_or_default(off_id);
                match off.iter().position(|n| *n == name) {
                    Some(i) => _ = off.remove(i),
                    None => off.push(name),
                }
            });
            // the room for bars is measured again with the new set
            self.bar_room = None;
        }
        if let Some((vr, c, shift)) = clicked {
            self.focused = true;
            if c == usize::MAX {
                self.anchor = Some((vr, hidden));
                self.cursor = Some((vr, ncols.saturating_sub(1)));
            } else {
                self.cursor = Some((vr, c));
                if !shift || self.anchor.is_none() {
                    self.anchor = Some((vr, c));
                }
            }
        } else if ui.input(|i| i.pointer.any_pressed()) && !ui.ui_contains_pointer() {
            self.focused = false;
        }
        if let Some((r, c)) = double {
            if editable {
                self.editing = Some((r, c, self.value(r, c).clone().unwrap_or_default(), true));
            } else {
                self.viewer = Some((r, c, self.value(r, c).clone().unwrap_or_default()));
            }
        }
        if cancel_edit {
            self.editing = None;
        } else if let Some((r, c, v)) = commit_edit {
            self.editing = None;
            // leaving a NULL without typing does not make it an empty text
            if v.as_deref().unwrap_or("") != self.value(r, c).as_deref().unwrap_or("") {
                self.set_cell(r, c, v);
            }
        }
        if let Some(c) = sort_click {
            self.sort = match self.sort {
                Some((sc, true)) if sc == c => Some((c, false)),
                Some((sc, false)) if sc == c => None,
                _ => Some((c, true)),
            };
        }
        if self.more && !self.fetching && n > 0 && max_row_seen + 40 >= n && self.filter.is_empty() {
            action = Some(Action::FetchMore);
        }
        if let Some(a) = menu_pick {
            match a {
                MenuAction::Copy(fmt, headers) => {
                    let s = self.copy_text(fmt, headers, &self.target, self.dialect);
                    ui.ctx().copy_text(s);
                }
                MenuAction::View => {
                    if let Some((vr, c)) = self.cursor && let Some(&r) = self.order.get(vr) {
                        self.viewer = Some((r, c, self.value(r, c).clone().unwrap_or_default()));
                    }
                }
                MenuAction::Null => self.set_selected_null(),
                MenuAction::Delete => self.delete_selected(),
                MenuAction::Add => self.add_row(),
                MenuAction::Export => action = Some(Action::Export),
            }
        }
        self.viewer_window(ui.ctx(), null_text, font_size);
        action
    }

}

fn cell_menu(ui: &mut egui::Ui, editable: bool, export: bool) -> Option<MenuAction> {
    let mut picked = None;
    {
        let mut pick = |ui: &mut egui::Ui, label: String, a: MenuAction| {
            if ui.button(label).clicked() {
                picked = Some(a);
                ui.close();
            }
        };
        pick(ui, format!("{}  Copy", icon::COPY), MenuAction::Copy(Format::Tsv, false));
        pick(ui, format!("{}  Copy with headers", icon::COPY), MenuAction::Copy(Format::Tsv, true));
        pick(ui, format!("{}  Copy as INSERT", icon::CODE), MenuAction::Copy(Format::Insert, false));
        pick(ui, format!("{}  Copy as JSON", icon::BRACKETS_CURLY), MenuAction::Copy(Format::Json, false));
        pick(ui, format!("{}  View value…", icon::MAGNIFYING_GLASS), MenuAction::View);
        if editable {
            ui.separator();
            pick(ui, format!("{}  Set to NULL", icon::PROHIBIT), MenuAction::Null);
            pick(ui, format!("{}  Add row", icon::PLUS), MenuAction::Add);
            pick(ui, format!("{}  Delete or restore row", icon::TRASH), MenuAction::Delete);
        }
        if export {
            ui.separator();
            pick(ui, format!("{}  Export…", icon::EXPORT), MenuAction::Export);
        }
    }
    picked
}

impl Grid {

    fn viewer_window(&mut self, ctx: &egui::Context, null_text: &str, font_size: f32) {
        let Some((r, c)) = self.viewer.as_ref().map(|v| (v.0, v.1)) else { return };
        let name = self.table.cols.get(c).map(|c| c.name.clone()).unwrap_or_default();
        let is_null = self.value(r, c).is_none();
        let editable = self.edits.is_some();
        let text = &mut self.viewer.as_mut().unwrap().2;
        let mut open = true;
        let mut apply = false;
        egui::Window::new(format!("Value of {name}")).collapsible(false)
            .id(self.id.with("viewer"))
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .default_size([560.0, 340.0])
            .collapsible(false)
            .show(ctx, |ui| {
                if theme::title_bar(ui, format!("Value of {name}"), true) {
                    open = false;
                }
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  Copy", icon::COPY)).clicked() {
                        ui.ctx().copy_text(text.clone());
                    }
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text)
                        && (v.is_object() || v.is_array())
                        && ui.button(format!("{}  Format JSON", icon::BRACKETS_CURLY)).clicked()
                    {
                        *text = serde_json::to_string_pretty(&v).unwrap_or_default();
                    }
                    if editable && ui.button("Apply").clicked() {
                        apply = true;
                    }
                    if is_null {
                        ui.label(RichText::new(null_text).italics());
                    }
                    ui.label(RichText::new(crate::sql::count(text.chars().count(), "character")).weak());
                });
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    if editable {
                        ui.add(egui::TextEdit::multiline(text).font(theme::mono(font_size)).desired_width(f32::INFINITY).desired_rows(14).code_editor());
                    } else {
                        // read-only results: selectable for copying, not editable
                        let mut view: &str = text.as_str();
                        ui.add(egui::TextEdit::multiline(&mut view).font(theme::mono(font_size)).desired_width(f32::INFINITY).desired_rows(14));
                    }
                });
            });
        if apply {
            let v = self.viewer.take().map(|(_, _, t)| t);
            // an untouched NULL stays NULL
            if v.as_deref().unwrap_or("") != self.value(r, c).as_deref().unwrap_or("") {
                self.set_cell(r, c, v);
            }
        } else if !open {
            self.viewer = None;
        }
    }
}

fn ui_shift(r: &egui::Response) -> bool {
    r.ctx.input(|i| i.modifiers.shift)
}

enum MenuAction {
    Copy(Format, bool),
    View,
    Null,
    Delete,
    Add,
    Export,
}

pub struct ExportDlg {
    pub format: Format,
    task: Option<crate::db::Task<Option<PathBuf>>>,
}

impl Default for ExportDlg {
    fn default() -> Self {
        ExportDlg { format: Format::Csv, task: None }
    }
}

pub enum ExportEvent {
    Open,
    Close,
    Done(String),
    Failed(String),
}

impl ExportEvent {
    /// Report the outcome as a toast; true when the dialog should close.
    pub fn finish(self, st: &mut crate::app::State) -> bool {
        match self {
            ExportEvent::Open => false,
            ExportEvent::Close => true,
            ExportEvent::Done(m) => {
                st.toast(m, crate::app::ToastKind::Info);
                true
            }
            ExportEvent::Failed(m) => {
                st.toast(m, crate::app::ToastKind::Error);
                false
            }
        }
    }
}

impl ExportDlg {
    pub fn ui(&mut self, ctx: &egui::Context, grid: &Grid, table: &str, d: Dialect) -> ExportEvent {
        if let Some(r) = self.task.as_mut().and_then(|t| t.poll()) {
            self.task = None;
            return match r {
                Ok(Some(p)) => ExportEvent::Done(format!("Exported {} to {}", crate::sql::count(grid.export_count(), "row"), p.display())),
                Ok(None) => ExportEvent::Open,
                Err(e) => ExportEvent::Failed(e.msg),
            };
        }
        let mut ev = ExportEvent::Open;
        theme::modal(("export", grid.id), ctx).show(ctx, |ui| {
            ui.set_width(380.0);
            if theme::title_bar(ui, "Export rows", true) {
                ev = ExportEvent::Close;
            }
            let more = if grid.more { " Only the rows fetched so far are exported; use Fetch all first for everything." } else { "" };
            ui.label(RichText::new(format!("{}, with the current filter and sort.{more}", crate::sql::count(grid.export_count(), "row"))).weak());
            ui.add_space(8.0);
            for f in Format::ALL {
                theme::radio(ui, &mut self.format, f, f.label());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.task.is_some() {
                        theme::spinner(ui);
                    } else if theme::primary(ui, "Save to file…").clicked() {
                        let bytes = grid.export_bytes(self.format, table, d);
                        let name = format!("export.{}", self.format.ext());
                        self.task = Some(crate::db::Task::spawn(ui.ctx(), move || {
                            let bytes = bytes.map_err(crate::db::DbError::new)?;
                            let Some(p) = rfd::FileDialog::new().set_file_name(name).save_file() else { return Ok(None) };
                            std::fs::write(&p, bytes).map_err(|e| crate::db::DbError::new(format!("{}: {e}", p.display())))?;
                            Ok(Some(p))
                        }));
                    }
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(grid.export_text(self.format, table, d));
                        ev = ExportEvent::Done(format!("Copied {}", crate::sql::count(grid.export_count(), "row")));
                    }
                    if ui.button("Cancel").clicked() {
                        ev = ExportEvent::Close;
                    }
                });
            });
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ev = ExportEvent::Close;
        }
        ev
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        let col = |name: &str, numeric| Col { name: name.into(), ty: String::new(), numeric };
        let rows = [("1", "Graz", "0.1", "5", "-1"), ("2", "Villach", "0.2", "5", "2"), ("3", "Treffen", "", "5", "3")];
        let cell = |v: &str| (!v.is_empty()).then(|| v.to_string());
        let table = Table {
            cols: vec![col("SITE_ID", true), col("SITE", false), col("SEEING", true), col("SAME", true), col("DELTA", true)],
            rows: rows.iter().map(|r| vec![cell(r.0), cell(r.1), cell(r.2), cell(r.3), cell(r.4)]).collect(),
        };
        let mut g = Grid::new(table, false, 0);
        g.ensure_order();
        g
    }

    #[test]
    fn bars_only_where_they_compare() {
        // key, text, measured, constant, negative
        assert_eq!(grid().bar_maxima(), [0.0, 0.0, 0.2, 0.0, 0.0]);
    }

    #[test]
    fn sums_the_selection() {
        let mut g = grid();
        assert_eq!(g.selection_stats(), None);
        (g.anchor, g.cursor) = (Some((0, 1)), Some((2, 2)));
        assert_eq!(g.selection_stats(), Some((6, Some(("0.3".into(), "0.15".into())))));
        (g.anchor, g.cursor) = (Some((0, 1)), Some((1, 1)));
        assert_eq!(g.selection_stats(), Some((2, None)));
    }

    #[test]
    fn new_rows_can_be_taken_out_again() {
        let mut g = grid();
        g.edits = Some(Edits::default());
        g.filter = "graz".into();
        g.add_row();
        g.commit_editing();
        assert_eq!((g.order.len(), g.unsaved()), (4, true));
        g.append(vec![vec![Some("4".into()), None, None, None, None]], false);
        g.ensure_order();
        g.set_cell(4, 1, Some("Linz".into()));
        (g.anchor, g.cursor) = (Some((3, 0)), Some((3, 0)));
        g.delete_selected();
        assert_eq!(g.table.rows.len(), 4);
        assert_eq!(g.value(3, 1).as_deref(), Some("Linz"));
        g.revert();
        assert!(!g.unsaved());
        // a value still in the editor counts and is taken over; leaving a NULL alone keeps it
        g.editing = Some((2, 2, String::new(), false));
        assert!(!g.unsaved());
        g.editing = Some((0, 1, "Wien".into(), false));
        assert!(g.unsaved());
        g.commit_editing();
        assert_eq!(g.value(0, 1).as_deref(), Some("Wien"));
        (g.anchor, g.cursor) = (Some((1, 0)), Some((1, 0)));
        g.delete_selected();
        g.settle();
        assert_eq!((g.table.rows.len(), g.unsaved()), (3, false));
        assert_eq!((g.value(0, 1).as_deref(), g.value(1, 1).as_deref()), (Some("Wien"), Some("Treffen")));
    }
}
