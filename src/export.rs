//! Turning result rows into CSV, JSON, INSERT statements and friends.

use crate::db::{Cell, Col};
use crate::sql::{self, Dialect};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Csv,
    Tsv,
    Json,
    Insert,
    Markdown,
    Html,
    Xlsx,
}

impl Format {
    pub const ALL: [Format; 7] =
        [Format::Csv, Format::Tsv, Format::Xlsx, Format::Json, Format::Insert, Format::Markdown, Format::Html];

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Tsv => "Tab-separated",
            Format::Json => "JSON",
            Format::Insert => "SQL INSERT statements",
            Format::Markdown => "Markdown table",
            Format::Html => "HTML table",
            Format::Xlsx => "Excel workbook",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Tsv => "tsv",
            Format::Json => "json",
            Format::Insert => "sql",
            Format::Markdown => "md",
            Format::Html => "html",
            Format::Xlsx => "xlsx",
        }
    }
}

fn csv_field(v: &str, sep: char) -> String {
    if v.contains(sep) || v.contains('"') || v.contains('\n') || v.contains('\r') {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v.to_string()
    }
}

fn html_escape(v: &str) -> String {
    v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// SQL literal for a value of the given column.
pub fn sql_value(v: &Cell, col: &Col, d: Dialect) -> String {
    let Some(v) = v else { return "NULL".into() };
    let ty = col.ty.to_uppercase();
    if col.numeric && v.parse::<f64>().is_ok() {
        return v.clone();
    }
    if d == Dialect::Oracle {
        if ty == "DATE" {
            return format!("TO_DATE({}, 'YYYY-MM-DD HH24:MI:SS')", sql::literal(v));
        }
        if ty.starts_with("TIMESTAMP") && !ty.contains("ZONE") {
            return format!("TO_TIMESTAMP({}, 'YYYY-MM-DD HH24:MI:SS.FF')", sql::literal(v));
        }
    }
    sql::literal_in(v, d)
}

pub fn render<'a>(
    fmt: Format,
    cols: &[Col],
    rows: impl Iterator<Item = &'a [Cell]>,
    table: &str,
    d: Dialect,
    headers: bool,
) -> String {
    let mut out = String::new();
    let text = |c: &Cell| c.clone().unwrap_or_default();
    match fmt {
        // a workbook is binary (see `xlsx`); as text it copies as tab-separated
        Format::Csv | Format::Tsv | Format::Xlsx => {
            let sep = if fmt == Format::Csv { ',' } else { '\t' };
            let line = |vals: Vec<String>| vals.iter().map(|v| csv_field(v, sep)).collect::<Vec<_>>().join(&sep.to_string());
            if headers {
                out.push_str(&line(cols.iter().map(|c| c.name.clone()).collect()));
                out.push('\n');
            }
            for r in rows {
                out.push_str(&line(r.iter().map(text).collect()));
                out.push('\n');
            }
        }
        Format::Json => {
            let arr: Vec<serde_json::Value> = rows
                .map(|r| {
                    let obj = cols
                        .iter()
                        .zip(r)
                        .map(|(c, v)| {
                            let val = match v {
                                None => serde_json::Value::Null,
                                Some(s) if c.numeric => serde_json::from_str::<serde_json::Number>(s)
                                    .map(serde_json::Value::Number)
                                    .unwrap_or_else(|_| serde_json::Value::String(s.clone())),
                                Some(s) => serde_json::Value::String(s.clone()),
                            };
                            (c.name.clone(), val)
                        })
                        .collect::<serde_json::Map<_, _>>();
                    serde_json::Value::Object(obj)
                })
                .collect();
            out = serde_json::to_string_pretty(&arr).unwrap_or_default();
            out.push('\n');
        }
        Format::Insert => {
            let names = cols.iter().map(|c| sql::ident(&c.name, d)).collect::<Vec<_>>().join(", ");
            for r in rows {
                let vals = cols.iter().zip(r).map(|(c, v)| sql_value(v, c, d)).collect::<Vec<_>>().join(", ");
                out.push_str(&format!("INSERT INTO {table} ({names}) VALUES ({vals});\n"));
            }
        }
        Format::Markdown => {
            let esc = |s: String| s.replace('|', "\\|").replace('\n', " ");
            out.push_str(&format!("| {} |\n", cols.iter().map(|c| esc(c.name.clone())).collect::<Vec<_>>().join(" | ")));
            out.push_str(&format!("|{}\n", cols.iter().map(|c| if c.numeric { " ---: |" } else { " --- |" }).collect::<String>()));
            for r in rows {
                out.push_str(&format!("| {} |\n", r.iter().map(|v| esc(text(v))).collect::<Vec<_>>().join(" | ")));
            }
        }
        Format::Html => {
            out.push_str("<table>\n  <thead><tr>");
            for c in cols {
                out.push_str(&format!("<th>{}</th>", html_escape(&c.name)));
            }
            out.push_str("</tr></thead>\n  <tbody>\n");
            for r in rows {
                out.push_str("    <tr>");
                for v in r {
                    out.push_str(&format!("<td>{}</td>", html_escape(&text(v))));
                }
                out.push_str("</tr>\n");
            }
            out.push_str("  </tbody>\n</table>\n");
        }
    }
    out
}

/// Rows as an Excel workbook: bold, frozen header row; numbers stay numbers.
pub fn xlsx(cols: &[Col], rows: &[Vec<Cell>]) -> Result<Vec<u8>, String> {
    let mut wb = rust_xlsxwriter::Workbook::new();
    let ws = wb.add_worksheet();
    let bold = rust_xlsxwriter::Format::new().set_bold();
    let err = |e: rust_xlsxwriter::XlsxError| e.to_string();
    for (c, col) in cols.iter().enumerate() {
        ws.write_string_with_format(0, c as u16, &col.name, &bold).map_err(err)?;
    }
    for (r, row) in rows.iter().enumerate() {
        let r = r as u32 + 1;
        for (c, (v, col)) in row.iter().zip(cols).enumerate() {
            let Some(v) = v else { continue };
            match v.parse::<f64>() {
                Ok(n) if col.numeric && n.is_finite() => ws.write_number(r, c as u16, n),
                _ => ws.write_string(r, c as u16, v),
            }
            .map_err(err)?;
        }
    }
    ws.set_freeze_panes(1, 0).map_err(err)?;
    ws.autofit();
    wb.save_to_buffer().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<Col> {
        vec![
            Col { name: "ID".into(), ty: "NUMBER".into(), numeric: true },
            Col { name: "NAME".into(), ty: "VARCHAR2(20)".into(), numeric: false },
            Col { name: "D".into(), ty: "DATE".into(), numeric: false },
        ]
    }

    fn rows() -> Vec<Vec<Cell>> {
        vec![
            vec![Some("1".into()), Some("a,\"b\"".into()), Some("2026-01-02 00:00:00".into())],
            vec![Some("2.5".into()), None, None],
        ]
    }

    #[test]
    fn csv_quotes() {
        let r = rows();
        let s = render(Format::Csv, &cols(), r.iter().map(|r| r.as_slice()), "T", Dialect::Oracle, true);
        assert_eq!(s, "ID,NAME,D\n1,\"a,\"\"b\"\"\",2026-01-02 00:00:00\n2.5,,\n");
    }

    #[test]
    fn inserts_and_json() {
        let r = rows();
        let s = render(Format::Insert, &cols(), r.iter().map(|r| r.as_slice()), "SCOTT.T", Dialect::Oracle, true);
        assert_eq!(
            s.lines().next().unwrap(),
            "INSERT INTO SCOTT.T (ID, NAME, D) VALUES (1, 'a,\"b\"', TO_DATE('2026-01-02 00:00:00', 'YYYY-MM-DD HH24:MI:SS'));"
        );
        assert!(s.contains("VALUES (2.5, NULL, NULL);"));
        let j = render(Format::Json, &cols(), r.iter().map(|r| r.as_slice()), "T", Dialect::Oracle, true);
        let v: serde_json::Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v[1]["ID"], serde_json::json!(2.5));
        assert_eq!(v[1]["NAME"], serde_json::Value::Null);
        let x = xlsx(&cols(), &r).unwrap();
        assert_eq!(&x[..2], b"PK", "a zip container");
    }
}
