//! ER diagram of a schema: tables with their columns, lines for foreign
//! keys. Boxes can be dragged, the canvas panned and zoomed, and the
//! picture saved as SVG.

use crate::app::{Action, State, ToastKind};
use crate::db::{ObjKind, ObjRef, Table, Task};
use crate::sql::Dialect;
use crate::theme;
use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};
use egui_phosphor::bold as icon;
use std::collections::HashMap;

const W: f32 = 220.0;
const HEAD: f32 = 26.0;
const LINE: f32 = 18.0;
const MAX_COLS: usize = 16;

pub fn cols_sql(d: Dialect) -> &'static str {
    match d {
        Dialect::Oracle => {
            "SELECT c.table_name, c.column_name, c.data_type FROM all_tab_columns c JOIN all_tables t \
             ON t.owner = c.owner AND t.table_name = c.table_name WHERE c.owner = :1 ORDER BY c.table_name, c.column_id"
        }
        Dialect::Postgres => {
            "SELECT c.table_name, c.column_name, c.data_type FROM information_schema.columns c JOIN information_schema.tables t \
             ON t.table_schema = c.table_schema AND t.table_name = c.table_name WHERE c.table_schema = $1 AND t.table_type = 'BASE TABLE' \
             ORDER BY c.table_name, c.ordinal_position"
        }
        Dialect::MySql => {
            "SELECT c.TABLE_NAME, c.COLUMN_NAME, c.DATA_TYPE FROM information_schema.COLUMNS c JOIN information_schema.TABLES t \
             ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME WHERE c.TABLE_SCHEMA = ? AND t.TABLE_TYPE = 'BASE TABLE' \
             ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION"
        }
    }
}

/// (table, column, 'P' or 'R', referenced table) for primary and foreign key columns.
pub fn keys_sql(d: Dialect) -> &'static str {
    match d {
        Dialect::Oracle => {
            "SELECT cc.table_name, cc.column_name, c.constraint_type, r.table_name FROM all_constraints c \
             JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
             LEFT JOIN all_constraints r ON r.owner = c.r_owner AND r.constraint_name = c.r_constraint_name \
             WHERE c.owner = :1 AND c.constraint_type IN ('P', 'R')"
        }
        Dialect::Postgres => {
            "SELECT tc.table_name, kcu.column_name, CASE tc.constraint_type WHEN 'PRIMARY KEY' THEN 'P' ELSE 'R' END, ccu.table_name \
             FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage kcu \
             ON kcu.constraint_schema = tc.constraint_schema AND kcu.constraint_name = tc.constraint_name AND kcu.table_name = tc.table_name \
             LEFT JOIN information_schema.constraint_column_usage ccu ON tc.constraint_type = 'FOREIGN KEY' \
             AND ccu.constraint_schema = tc.constraint_schema AND ccu.constraint_name = tc.constraint_name \
             WHERE tc.table_schema = $1 AND tc.constraint_type IN ('PRIMARY KEY', 'FOREIGN KEY')"
        }
        Dialect::MySql => {
            "SELECT TABLE_NAME, COLUMN_NAME, IF(CONSTRAINT_NAME = 'PRIMARY', 'P', 'R'), REFERENCED_TABLE_NAME \
             FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = ? AND (CONSTRAINT_NAME = 'PRIMARY' OR REFERENCED_TABLE_NAME IS NOT NULL)"
        }
    }
}

struct Col {
    name: String,
    ty: String,
    pk: bool,
    fk: bool,
}

struct Entity {
    name: String,
    cols: Vec<Col>,
    pos: Pos2,
}

impl Entity {
    fn size(&self) -> Vec2 {
        let shown = self.cols.len().min(MAX_COLS) + usize::from(self.cols.len() > MAX_COLS);
        vec2(W, HEAD + LINE * shown as f32 + 6.0)
    }
    fn rect(&self) -> Rect {
        Rect::from_min_size(self.pos, self.size())
    }
}

/// Entities and (child, parent, child column row) edges from the two catalog queries.
fn model(cols: &Table, keys: &Table) -> (Vec<Entity>, Vec<(usize, usize, usize)>) {
    let mut ents: Vec<Entity> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for r in 0..cols.rows.len() {
        let t = cols.text(r, 0).to_string();
        let i = *index.entry(t.clone()).or_insert_with(|| {
            ents.push(Entity { name: t.clone(), cols: Vec::new(), pos: Pos2::ZERO });
            ents.len() - 1
        });
        // PostgreSQL's long names by the short ones it takes as well
        let ty = cols.text(r, 2).to_lowercase();
        let ty = ty.replace(" without time zone", "").replace("timestamp with time zone", "timestamptz").replace("character varying", "varchar");
        ents[i].cols.push(Col { name: cols.text(r, 1).into(), ty, pk: false, fk: false });
    }
    let mut edges = Vec::new();
    for r in 0..keys.rows.len() {
        let (t, c, k, parent) = (keys.text(r, 0), keys.text(r, 1), keys.text(r, 2), keys.text(r, 3));
        let Some(&i) = index.get(t) else { continue };
        if let Some(col) = ents[i].cols.iter_mut().find(|x| x.name == c) {
            if k == "P" {
                col.pk = true;
            } else {
                col.fk = true;
            }
        }
        if k == "R"
            && let Some(&j) = index.get(parent)
            && !edges.iter().any(|e: &(usize, usize, usize)| e.0 == i && e.1 == j)
        {
            let row = ents[i].cols.iter().position(|x| x.name == c).unwrap_or(0);
            edges.push((i, j, row));
        }
    }
    layout(&mut ents, &edges);
    (ents, edges)
}

/// Columns by foreign-key distance from the most connected table of each
/// group; unconnected tables go in a grid after them.
fn layout(ents: &mut [Entity], edges: &[(usize, usize, usize)]) {
    let n = ents.len();
    let mut adj = vec![Vec::new(); n];
    for &(a, b, _) in edges {
        if a != b {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(adj[i].len()));
    let mut level = vec![usize::MAX; n];
    let mut x0 = 0.0;
    let gap = vec2(60.0, 30.0);
    let mut lonely = Vec::new();
    for &start in &order {
        if level[start] != usize::MAX {
            continue;
        }
        if adj[start].is_empty() {
            lonely.push(start);
            continue;
        }
        // breadth-first from the hub
        let mut queue = std::collections::VecDeque::from([start]);
        level[start] = 0;
        let mut group = Vec::new();
        while let Some(i) = queue.pop_front() {
            group.push(i);
            for &j in &adj[i] {
                if level[j] == usize::MAX {
                    level[j] = level[i] + 1;
                    queue.push_back(j);
                }
            }
        }
        let depth = group.iter().map(|&i| level[i]).max().unwrap_or(0);
        for l in 0..=depth {
            let mut y = 0.0;
            for &i in group.iter().filter(|&&i| level[i] == l) {
                ents[i].pos = pos2(x0 + l as f32 * (W + gap.x), y);
                y += ents[i].size().y + gap.y;
            }
        }
        x0 += (depth + 1) as f32 * (W + gap.x) + gap.x;
    }
    let per_col = (lonely.len() as f32).sqrt().ceil().max(1.0) as usize;
    for (k, &i) in lonely.iter().enumerate() {
        let col = k / per_col;
        let y: f32 = lonely[col * per_col..k].iter().map(|&j| ents[j].size().y + gap.y).sum();
        ents[i].pos = pos2(x0 + col as f32 * (W + gap.x), y);
    }
}

/// Y of a column row inside a box (rows past the visible ones use the last).
fn row_y(r: Rect, row: usize) -> f32 {
    r.top() + HEAD + LINE * (row.min(MAX_COLS - 1) as f32 + 0.5) + 3.0
}

/// End points of a foreign key: from the child's column to the parent's key
/// row, on the sides that face each other (around the box when they overlap).
fn link(child: &Entity, row: usize, parent: &Entity) -> (Pos2, Pos2) {
    let (a, b) = (child.rect(), parent.rect());
    let (ya, yb) = (row_y(a, row), row_y(b, parent.cols.iter().position(|c| c.pk).unwrap_or(0)));
    if b.left() > a.right() {
        (pos2(a.right(), ya), pos2(b.left(), yb))
    } else if a.left() > b.right() {
        (pos2(a.left(), ya), pos2(b.right(), yb))
    } else {
        (pos2(a.right(), ya), pos2(b.right(), yb))
    }
}

pub struct DiagramView {
    pub id: u64,
    pub conn: String,
    pub schema: String,
    load: Option<Task<(Table, Table)>>,
    ents: Vec<Entity>,
    edges: Vec<(usize, usize, usize)>,
    error: Option<String>,
    offset: Vec2,
    zoom: f32,
    drag: Option<usize>,
    find: String,
    save: Option<Task<Option<std::path::PathBuf>>>,
    requested: bool,
    /// Load as soon as the connection is up.
    waiting: bool,
}

impl DiagramView {
    pub fn new(conn: String, schema: String) -> DiagramView {
        DiagramView {
            id: crate::app::next_id(),
            conn,
            schema,
            load: None,
            ents: Vec::new(),
            edges: Vec::new(),
            error: None,
            offset: vec2(24.0, 24.0),
            zoom: 1.0,
            drag: None,
            find: String::new(),
            save: None,
            requested: false,
            waiting: false,
        }
    }

    fn reload(&mut self, st: &mut State) {
        let d = st.dialect(&self.conn);
        let ctx = st.ctx.clone();
        let schema = self.schema.clone();
        // one connect attempt, then wait; retrying every frame would hammer a server that refused the login
        self.requested = true;
        match st.meta(&self.conn) {
            Some(s) => {
                self.waiting = false;
                self.load = Some(s.run(&ctx, move |db| Ok((db.query(cols_sql(d), &[&schema])?, db.query(keys_sql(d), &[&schema])?))));
            }
            None => {
                self.waiting = true;
                st.connect(&self.conn);
            }
        }
    }

    fn fit(&mut self, view: Rect) {
        let Some(bounds) = self.ents.iter().map(Entity::rect).reduce(|a, b| a.union(b)) else { return };
        // never larger than life: a small schema stays at 100 %
        self.zoom = ((view.width() - 48.0) / bounds.width()).min((view.height() - 48.0) / bounds.height()).clamp(0.2, 1.0);
        self.offset = vec2(24.0, 24.0) - bounds.min.to_vec2() * self.zoom;
    }

    fn svg(&self) -> String {
        let bounds = self.ents.iter().map(Entity::rect).reduce(|a, b| a.union(b)).unwrap_or(Rect::ZERO).expand(20.0);
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let mut s = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{} {} {} {}\" font-family=\"sans-serif\" font-size=\"12\">\n",
            bounds.left(),
            bounds.top(),
            bounds.width(),
            bounds.height()
        );
        for &(a, b, row) in &self.edges {
            let (p, q) = link(&self.ents[a], row, &self.ents[b]);
            s.push_str(&format!("<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#8a8f98\" stroke-width=\"1.5\"/>\n", p.x, p.y, q.x, q.y));
            s.push_str(&format!("<circle cx=\"{}\" cy=\"{}\" r=\"3.5\" fill=\"#8a8f98\"/>\n", q.x, q.y));
        }
        for e in &self.ents {
            let r = e.rect();
            s.push_str(&format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"6\" fill=\"#ffffff\" stroke=\"#c9ccd1\"/>\n", r.left(), r.top(), r.width(), r.height()));
            s.push_str(&format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{HEAD}\" rx=\"6\" fill=\"#B7410E\"/>\n", r.left(), r.top(), r.width()));
            s.push_str(&format!("<text x=\"{}\" y=\"{}\" fill=\"#ffffff\" font-weight=\"bold\">{}</text>\n", r.left() + 10.0, r.top() + 17.0, esc(&e.name)));
            for (k, c) in e.cols.iter().take(MAX_COLS).enumerate() {
                let y = r.top() + HEAD + LINE * (k as f32 + 0.75);
                let mark = if c.pk { "PK " } else if c.fk { "FK " } else { "" };
                s.push_str(&format!("<text x=\"{}\" y=\"{y}\" fill=\"#1f2328\">{mark}{}</text>\n", r.left() + 10.0, esc(&c.name)));
                s.push_str(&format!("<text x=\"{}\" y=\"{y}\" fill=\"#6b7280\" text-anchor=\"end\">{}</text>\n", r.right() - 10.0, esc(&c.ty)));
            }
        }
        s.push_str("</svg>\n");
        s
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if !self.requested || (self.waiting && st.meta(&self.conn).is_some()) {
            self.reload(st);
        }
        if let Some(r) = self.load.as_mut().and_then(|t| t.poll()) {
            self.load = None;
            match r {
                Ok((cols, keys)) => {
                    (self.ents, self.edges) = model(&cols, &keys);
                    self.error = None;
                    self.zoom = 0.0; // fit on the next frame, when the view size is known
                }
                Err(e) => self.error = Some(e.msg),
            }
        }
        if let Some(r) = self.save.as_mut().and_then(|t| t.poll()) {
            self.save = None;
            match r {
                Ok(Some(p)) => st.toast(format!("Saved {}", p.display()), ToastKind::Info),
                Ok(None) => {}
                Err(e) => st.toast(e.msg, ToastKind::Error),
            }
        }
        let p = theme::of(ui);
        let mut fit = false;
        egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}  {}", icon::GRAPH, self.schema)).font(crate::theme::semibold(13.0)).strong());
                ui.label(RichText::new(format!("{}, {}", crate::sql::count(self.ents.len(), "table"), crate::sql::count(self.edges.len(), "relation"))).color(p.muted));
                if self.load.is_some() {
                    theme::spinner(ui);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(format!("{}  Export SVG…", icon::EXPORT)).clicked() {
                        let svg = self.svg();
                        let name = format!("{}.svg", self.schema.to_lowercase());
                        self.save = Some(Task::spawn(ui.ctx(), move || {
                            let Some(path) = rfd::FileDialog::new().set_file_name(name).save_file() else { return Ok(None) };
                            std::fs::write(&path, svg).map_err(|e| crate::db::DbError::new(e.to_string()))?;
                            Ok(Some(path))
                        }));
                    }
                    if ui.button(format!("{}  Fit", icon::CORNERS_OUT)).clicked() {
                        fit = true;
                    }
                    if ui.button(format!("{}  Refresh", icon::ARROWS_CLOCKWISE)).clicked() {
                        self.reload(st);
                    }
                    ui.add(crate::theme::line_edit(&mut self.find).hint_text(format!("{}  Find table", icon::MAGNIFYING_GLASS)).desired_width(160.0));
                });
            });
        });
        if let Some(e) = &self.error {
            ui.colored_label(p.err, e);
        }
        let (view, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        if fit || self.zoom == 0.0 {
            self.fit(view);
        }
        let painter = ui.painter_at(view);
        let to_screen = |w: Pos2, z: f32, o: Vec2| view.min + o + w.to_vec2() * z;
        // pan, zoom, drag boxes
        if let Some(pos) = resp.interact_pointer_pos() {
            if resp.drag_started() {
                let world = ((pos - view.min - self.offset) / self.zoom).to_pos2();
                self.drag = self.ents.iter().rposition(|e| e.rect().contains(world));
            }
            if resp.dragged() {
                let delta = resp.drag_delta();
                match self.drag {
                    Some(i) => self.ents[i].pos += delta / self.zoom,
                    None => self.offset += delta,
                }
            }
        }
        if resp.drag_stopped() {
            self.drag = None;
        }
        if resp.hovered() {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            if zoom != 1.0
                && let Some(at) = resp.hover_pos()
            {
                let new = (self.zoom * zoom).clamp(0.15, 3.0);
                // keep the point under the pointer still
                self.offset = (at - view.min) - (at - view.min - self.offset) * (new / self.zoom);
                self.zoom = new;
            } else {
                self.offset += scroll;
            }
        }
        if resp.double_clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let world = ((pos - view.min - self.offset) / self.zoom).to_pos2();
            if let Some(e) = self.ents.iter().rev().find(|e| e.rect().contains(world)) {
                st.actions.push(Action::OpenObject { conn: self.conn.clone(), obj: ObjRef { kind: ObjKind::Table, schema: self.schema.clone(), name: e.name.clone() } });
            }
        }
        let (z, o) = (self.zoom, self.offset);
        let line = theme::line(ui);
        let edge_color = ui.visuals().weak_text_color();
        for &(a, b, row) in &self.edges {
            let (p1, p2) = link(&self.ents[a], row, &self.ents[b]);
            let (s1, s2) = (to_screen(p1, z, o), to_screen(p2, z, o));
            let bend = vec2((s2.x - s1.x).abs().max(40.0 * z) * 0.5 * (s2.x - s1.x).signum(), 0.0);
            let curve = egui::epaint::CubicBezierShape::from_points_stroke([s1, s1 + bend, s2 - bend, s2], false, Color32::TRANSPARENT, Stroke::new(1.4, edge_color));
            painter.add(curve);
            painter.circle_filled(s2, 3.5 * z.max(0.6), edge_color);
        }
        let needle = self.find.trim().to_lowercase();
        let font = |size: f32| egui::FontId::proportional(size * z);
        let mono = |size: f32| egui::FontId::monospace(size * z);
        for e in &self.ents {
            let r = Rect::from_min_size(to_screen(e.pos, z, o), e.size() * z);
            if !view.intersects(r) {
                continue;
            }
            let hit = !needle.is_empty() && e.name.to_lowercase().contains(&needle);
            painter.rect(r, 6.0 * z, ui.visuals().extreme_bg_color, Stroke::new(if hit { 2.0 } else { 1.0 }, if hit { p.accent } else { line }), egui::StrokeKind::Inside);
            let head = Rect::from_min_size(r.min, vec2(r.width(), HEAD * z));
            painter.rect_filled(head, egui::CornerRadius { nw: (6.0 * z) as u8, ne: (6.0 * z) as u8, sw: 0, se: 0 }, p.accent);
            if z < 0.35 {
                continue; // too small to read
            }
            crate::tree::elided(&painter, head.left_center() + vec2(10.0 * z, 0.0), &e.name, font(13.0), p.on_accent, head.width() - 20.0 * z);
            for (k, c) in e.cols.iter().take(MAX_COLS).enumerate() {
                let y = r.top() + (HEAD + LINE * (k as f32 + 0.5) + 3.0) * z;
                let mark = if c.pk { icon::KEY } else if c.fk { icon::LINK } else { "" };
                painter.text(pos2(r.left() + 8.0 * z, y), egui::Align2::LEFT_CENTER, mark, font(11.0), if c.pk { p.accent } else { p.muted });
                let name = crate::tree::elided(&painter, pos2(r.left() + 24.0 * z, y), &c.name, font(12.0), ui.visuals().text_color(), r.width() - 32.0 * z);
                // the type gets what the name leaves
                let right = r.right() - 8.0 * z;
                let mut job = egui::text::LayoutJob::single_section(c.ty.clone(), egui::TextFormat::simple(mono(10.5), p.muted));
                job.wrap = egui::text::TextWrapping::truncate_at_width((right - name.right() - 8.0 * z).max(0.0));
                let g = painter.layout_job(job);
                painter.galley(pos2(right - g.size().x, y - g.size().y / 2.0), g, p.muted);
            }
            if e.cols.len() > MAX_COLS {
                let y = r.top() + (HEAD + LINE * (MAX_COLS as f32 + 0.5) + 3.0) * z;
                painter.text(pos2(r.left() + 24.0 * z, y), egui::Align2::LEFT_CENTER, format!("… {} more", e.cols.len() - MAX_COLS), font(11.0), p.muted);
            }
        }
        if self.ents.is_empty() && self.load.is_none() && self.error.is_none() {
            painter.text(view.center(), egui::Align2::CENTER_CENTER, "This schema has no tables.", font(14.0 / z.max(0.01)), p.muted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Col as DbCol;

    fn t(rows: &[&[&str]]) -> Table {
        let n = rows.first().map_or(0, |r| r.len());
        Table {
            cols: (0..n).map(|i| DbCol { name: format!("c{i}"), ty: String::new(), numeric: false }).collect(),
            rows: rows.iter().map(|r| r.iter().map(|v| (!v.is_empty()).then(|| v.to_string())).collect()).collect(),
        }
    }

    #[test]
    fn model_and_layout() {
        let cols = t(&[&["DEPT", "DEPTNO", "NUMBER"], &["EMP", "EMPNO", "NUMBER"], &["EMP", "DEPTNO", "NUMBER"], &["LOG", "AT", "timestamp without time zone"]]);
        let keys = t(&[&["DEPT", "DEPTNO", "P", ""], &["EMP", "EMPNO", "P", ""], &["EMP", "DEPTNO", "R", "DEPT"]]);
        let (ents, edges) = model(&cols, &keys);
        assert_eq!(edges, [(1, 0, 1)]);
        assert!(ents[1].cols[1].fk && ents[1].cols[0].pk);
        assert_eq!(ents[2].cols[0].ty, "timestamp");
        // related tables sit next to each other, the lonely one after them
        assert!(ents[0].pos.x != ents[1].pos.x);
        assert!(ents[2].pos.x > ents[0].pos.x.max(ents[1].pos.x));
        assert!(!ents.iter().enumerate().any(|(i, a)| ents.iter().skip(i + 1).any(|b| a.rect().intersects(b.rect()))));
    }
}
