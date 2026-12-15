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
        }
    }

    pub fn append(&mut self, rows: Vec<Vec<Cell>>, more: bool) {
        self.table.rows.extend(rows);
        self.more = more;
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

    /// All rows (visible columns, filtered and sorted) for export.
    /// Visible columns and the first `limit` rows in display order, for charts.
    pub fn visible_table(&self, limit: usize) -> Table {
        let (cols, mut rows) = self.export_rows();
        rows.truncate(limit);
        Table { cols, rows }
    }

    /// Visible columns and rows in display order, without deleted rows.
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

    pub fn add_row(&mut self) {
        if self.edits.is_none() {
            return;
        }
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
        for r in rows {
            if e.added.contains(&r) {
                continue; // new rows are removed when the edit is reverted or saved
            }
            if !e.deleted.insert(r) {
                e.deleted.remove(&r);
            }
        }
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

    pub fn revert(&mut self) {
        if let Some(e) = self.edits.as_mut() {
            let mut added: Vec<usize> = e.added.drain().collect();
            added.sort_unstable_by(|a, b| b.cmp(a));
            for r in added {
                self.table.rows.remove(r);
            }
            e.changed.clear();
            e.deleted.clear();
        }
        self.editing = None;
        self.order_key = None;
        self.anchor = None;
        self.cursor = None;
    }

    pub fn row_count_label(&self) -> String {
        let n = self.table.rows.len();
        let shown = if self.filter.is_empty() { String::new() } else { format!("{} of ", self.order.len()) };
        let more = if self.more { "+" } else { "" };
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
        if enter && let Some((vr, c)) = self.cursor {
            let r = self.order[vr];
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

        let row_h = (font_size * 1.45).max(20.0);
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
        let widths: Vec<f32> = self
            .visible_cols()
            .map(|c| {
                let longest = std::iter::once(self.table.cols[c].name.chars().count() + 2)
                    .chain(self.table.rows.iter().take(200).map(|r| {
                        r.get(c).and_then(|v| v.as_deref()).map_or(null_text.len(), |v| v.lines().next().unwrap_or("").chars().count())
                    }))
                    .max()
                    .unwrap_or(4);
                (longest.clamp(4, 48) as f32) * char_w + 18.0
            })
            .collect();
        let digits = (n.max(1) as f32).log10().floor() + 1.0;
        let editable = self.edits.is_some();
        let mut clicked: Option<(usize, usize, bool)> = None;
        let mut double: Option<(usize, usize)> = None;
        let mut sort_click: Option<usize> = None;
        let mut max_row_seen = 0;
        let mut commit_edit: Option<(usize, usize, Cell)> = None;
        let mut cancel_edit = false;
        let mut menu_pick: Option<MenuAction> = None;
        let mut editing = self.editing.take();

        let mut tb = TableBuilder::new(ui)
            .id_salt(self.id)
            .striped(true)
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
            let r = ui.max_rect().expand2(egui::vec2(4.0, 0.0));
            // the panel colour, not the stripe colour, so the header never reads as a row
            ui.painter().rect_filled(r, 0.0, ui.visuals().panel_fill);
            ui.painter().hline(r.x_range(), r.bottom(), ui.visuals().widgets.noninteractive.bg_stroke);
        };
        let table = tb.header(row_h + 4.0, |mut h| {
            h.col(|ui| {
                header_bg(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new("#").color(p.muted)));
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
                    let r = ui
                        .add(egui::Label::new(RichText::new(format!("{}{arrow}", col.name)).font(crate::theme::semibold(13.0)).strong()).sense(Sense::click()).truncate())
                        .on_hover_text(if col.ty.is_empty() { "Click to sort".to_string() } else { format!("{}\nClick to sort", col.ty) });
                    if r.clicked() {
                        sort_click = Some(c);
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
                        if let Some(bg) = bg {
                            ui.painter().rect_filled(ui.max_rect().expand2(egui::vec2(4.0, 0.0)), 0.0, bg);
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
                        if numeric && value.is_some() {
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
                        if let Some(a) = cell_menu(ui, editable) {
                            menu_pick = Some(a);
                        }
                    });
                }
            });
        });

        // apply interactions after drawing
        self.editing = editing;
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
            self.set_cell(r, c, v);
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
                    let s = self.copy_text(fmt, headers, "TABLE_NAME", Dialect::Oracle);
                    ui.ctx().copy_text(s);
                }
                MenuAction::View => {
                    if let Some((vr, c)) = self.cursor {
                        let r = self.order[vr];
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

fn cell_menu(ui: &mut egui::Ui, editable: bool) -> Option<MenuAction> {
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
        ui.separator();
        pick(ui, format!("{}  Export…", icon::EXPORT), MenuAction::Export);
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
                    ui.label(RichText::new(format!("{} characters", text.chars().count())).weak());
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
            self.set_cell(r, c, v);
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
                Ok(Some(p)) => ExportEvent::Done(format!("Exported {} rows to {}", grid.order.len(), p.display())),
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
            ui.label(RichText::new(format!("{} rows, with the current filter and sort.{more}", grid.order.len())).weak());
            ui.add_space(8.0);
            for f in Format::ALL {
                theme::radio(ui, &mut self.format, f, f.label());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.task.is_some() {
                        ui.spinner();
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
                        ev = ExportEvent::Done(format!("Copied {} rows", grid.order.len()));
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
