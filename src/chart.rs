//! Charts of a result table: the first column labels the rows, every numeric
//! column is a series.

use crate::db::Table;
use egui::{Color32, RichText};
use egui_plot::{Bar, BarChart, Legend, Line, Plot, PlotPoints};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ChartKind {
    #[default]
    Bar,
    Line,
    Pie,
}

impl ChartKind {
    pub const ALL: [ChartKind; 3] = [ChartKind::Bar, ChartKind::Line, ChartKind::Pie];
    pub fn label(self) -> &'static str {
        match self {
            ChartKind::Bar => "Bar",
            ChartKind::Line => "Line",
            ChartKind::Pie => "Pie",
        }
    }
}

/// Series colours: the rust accent first, then hues that stay apart in light and dark.
const PALETTE: [Color32; 8] = [
    Color32::from_rgb(0xE0, 0x7A, 0x45),
    Color32::from_rgb(0x3B, 0x82, 0xC4),
    Color32::from_rgb(0x4E, 0xA8, 0x6A),
    Color32::from_rgb(0xC9, 0xA2, 0x27),
    Color32::from_rgb(0x8E, 0x6B, 0xC8),
    Color32::from_rgb(0x2B, 0xA3, 0xA8),
    Color32::from_rgb(0xC2, 0x55, 0x7A),
    Color32::from_rgb(0x8A, 0x8F, 0x98),
];

/// Row labels and (column name, values) for every numeric column.
fn series(t: &Table) -> (Vec<String>, Vec<(String, Vec<f64>)>) {
    let labels = (0..t.rows.len()).map(|r| t.text(r, 0).to_string()).collect();
    let numeric = |c: usize| {
        let mut any = false;
        let ok = (0..t.rows.len()).all(|r| match t.rows[r].get(c).cloned().flatten() {
            None => true,
            Some(v) => {
                any = true;
                v.trim().parse::<f64>().is_ok()
            }
        });
        ok && any
    };
    let first = if t.cols.len() > 1 { 1 } else { 0 };
    let series = (first..t.cols.len())
        .filter(|&c| numeric(c))
        .map(|c| (t.cols[c].name.clone(), (0..t.rows.len()).map(|r| t.text(r, c).trim().parse().unwrap_or(0.0)).collect()))
        .collect();
    (labels, series)
}

/// `off` holds the names of the numeric columns switched off: an id or a key is
/// numeric too, but charting it tells nothing.
pub fn show(ui: &mut egui::Ui, id: &str, t: &Table, kind: ChartKind, off: &mut Vec<String>) {
    let (labels, series) = series(t);
    if series.is_empty() {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| ui.label(RichText::new("Nothing to chart: the result needs a numeric column after the label column.").weak()));
        return;
    }
    // shortcut: columns are known by name, so two columns of the same name switch together
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Columns").weak());
        for (name, _) in &series {
            let mut on = !off.contains(name);
            if crate::theme::check(ui, &mut on, name).on_hover_text("Show this column in the chart").changed() {
                if on {
                    off.retain(|n| n != name);
                } else {
                    off.push(name.clone());
                }
            }
        }
    });
    // the colour stays with its column when others are switched off
    let shown: Vec<usize> = (0..series.len()).filter(|&i| !off.contains(&series[i].0)).collect();
    if shown.is_empty() {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| ui.label(RichText::new("Every column is switched off. Tick one above to see the chart.").weak()));
        return;
    }
    let label_of = move |x: f64| labels.get(x.round() as usize).cloned().unwrap_or_default();
    match kind {
        ChartKind::Pie => pie(ui, t, &series[shown[0]].1),
        ChartKind::Bar | ChartKind::Line => {
            let n = shown.len() as f64;
            // horizontal guides only: vertical lines through every label are noise
            Plot::new(id)
                .show_grid([false, true])
                // Graphite's results are a sheet of their own already
                .show_background(!crate::theme::graphite())
                .legend(Legend::default())
                .x_axis_formatter(move |m, _| if m.value.fract() == 0.0 { label_of(m.value) } else { String::new() })
                .show(ui, |plot| {
                    for (j, &i) in shown.iter().enumerate() {
                        let (name, vals) = &series[i];
                        let color = PALETTE[i % PALETTE.len()];
                        if kind == ChartKind::Bar {
                            let w = 0.8 / n;
                            let bars = vals
                                .iter()
                                .enumerate()
                                .map(|(x, v)| Bar::new(x as f64 - 0.4 + w * (j as f64 + 0.5), *v).width(w * 0.9).fill(color).stroke(egui::Stroke::NONE))
                                .collect();
                            plot.bar_chart(BarChart::new(name.clone(), bars).color(color));
                        } else {
                            let pts: PlotPoints = vals.iter().enumerate().map(|(x, v)| [x as f64, *v]).collect();
                            plot.line(Line::new(name.clone(), pts).color(color).width(2.0));
                        }
                    }
                });
        }
    }
}

/// Pie of the first numeric column switched on: the seven largest slices and "Other".
fn pie(ui: &mut egui::Ui, t: &Table, vals: &[f64]) {
    let mut items: Vec<(String, f64)> = (0..vals.len()).map(|r| (t.text(r, 0).to_string(), vals[r].max(0.0))).filter(|(_, v)| *v > 0.0).collect();
    items.sort_by(|a, b| b.1.total_cmp(&a.1));
    if items.len() > 8 {
        let other: f64 = items[7..].iter().map(|i| i.1).sum();
        items.truncate(7);
        items.push(("Other".into(), other));
    }
    let total: f64 = items.iter().map(|i| i.1).sum();
    if total <= 0.0 {
        ui.label(RichText::new("All values are zero or negative.").weak());
        return;
    }
    // measured outside the row: inside it the height is the row's own
    let size = ui.available_height().min(ui.available_width() * 0.5).clamp(160.0, 420.0);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
        let (c, r) = (rect.center(), size * 0.45);
        let mut a = -std::f32::consts::FRAC_PI_2;
        let bg = ui.visuals().window_fill;
        for (i, (_, v)) in items.iter().enumerate() {
            let sweep = (*v / total) as f32 * std::f32::consts::TAU;
            let steps = ((sweep / 0.05).ceil() as usize).max(2);
            let mut pts = vec![c];
            pts.extend((0..=steps).map(|s| {
                let t = a + sweep * s as f32 / steps as f32;
                c + egui::vec2(t.cos(), t.sin()) * r
            }));
            ui.painter().add(egui::Shape::convex_polygon(pts, PALETTE[i % PALETTE.len()], egui::Stroke::new(1.5, bg)));
            a += sweep;
        }
        ui.vertical(|ui| {
            for (i, (name, v)) in items.iter().enumerate() {
                ui.horizontal(|ui| {
                    let (sw, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().rect_filled(sw, 2.0, PALETTE[i % PALETTE.len()]);
                    ui.label(format!("{name}  {v}  ({:.1}%)", v / total * 100.0));
                });
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Col;

    #[test]
    fn numeric_series() {
        let col = |n: &str| Col { name: n.into(), ty: String::new(), numeric: false };
        let t = Table {
            cols: vec![col("dept"), col("staff"), col("note"), col("pay")],
            rows: vec![
                vec![Some("A".into()), Some("3".into()), Some("x".into()), None],
                vec![Some("B".into()), Some("5".into()), Some("y".into()), Some("2.5".into())],
            ],
        };
        let (labels, s) = series(&t);
        assert_eq!(labels, ["A", "B"]);
        assert_eq!(s.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["staff", "pay"]);
        assert_eq!(s[1].1, [0.0, 2.5]);
    }
}
