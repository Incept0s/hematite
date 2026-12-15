//! Ready-made SQL for the worksheet's Snippets menu, per dialect. Names in
//! lower case (`table_name`, `col`) are placeholders to type over.

use crate::sql::Dialect;

/// A group of snippets: its title and (name, SQL) pairs.
pub type Group = (&'static str, &'static [(&'static str, &'static str)]);

const ORACLE: &[Group] = &[
    (
        "Queries",
        &[
            ("Join", "SELECT a.*, b.*\nFROM table_a a\nJOIN table_b b ON b.a_id = a.id\nWHERE a.col = :value"),
            ("Group by", "SELECT col, COUNT(*) AS n\nFROM table_name\nGROUP BY col\nHAVING COUNT(*) > 1\nORDER BY n DESC"),
            ("First rows", "SELECT *\nFROM table_name\nORDER BY col\nFETCH FIRST 10 ROWS ONLY"),
            ("Row number per group", "SELECT *\nFROM (\n  SELECT t.*, ROW_NUMBER() OVER (PARTITION BY group_col ORDER BY sort_col DESC) AS rn\n  FROM table_name t\n)\nWHERE rn = 1"),
            ("Tree (CONNECT BY)", "SELECT LEVEL, LPAD(' ', 2 * (LEVEL - 1)) || name AS name\nFROM table_name\nSTART WITH parent_id IS NULL\nCONNECT BY PRIOR id = parent_id"),
            ("WITH clause", "WITH recent AS (\n  SELECT *\n  FROM table_name\n  WHERE created > SYSDATE - 7\n)\nSELECT *\nFROM recent"),
        ],
    ),
    (
        "Changes",
        &[
            ("Insert", "INSERT INTO table_name (col1, col2)\nVALUES (:col1, :col2)"),
            ("Insert from select", "INSERT INTO target_table (col1, col2)\nSELECT col1, col2\nFROM source_table\nWHERE col = :value"),
            ("Update", "UPDATE table_name\nSET col = :value\nWHERE id = :id"),
            ("Delete", "DELETE FROM table_name\nWHERE id = :id"),
            ("Merge (upsert)", "MERGE INTO target_table t\nUSING source_table s\nON (t.id = s.id)\nWHEN MATCHED THEN\n  UPDATE SET t.col = s.col\nWHEN NOT MATCHED THEN\n  INSERT (id, col) VALUES (s.id, s.col)"),
        ],
    ),
    (
        "Tables",
        &[
            ("Create table", "CREATE TABLE table_name (\n  id         NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY,\n  name       VARCHAR2(100) NOT NULL,\n  created_at DATE DEFAULT SYSDATE NOT NULL\n)"),
            ("Add column", "ALTER TABLE table_name ADD (col VARCHAR2(100))"),
            ("Foreign key", "ALTER TABLE child_table\n  ADD CONSTRAINT fk_child_parent FOREIGN KEY (parent_id) REFERENCES parent_table (id)"),
            ("Index", "CREATE INDEX ix_table_col ON table_name (col)"),
            ("View", "CREATE OR REPLACE VIEW view_name AS\nSELECT *\nFROM table_name"),
        ],
    ),
    (
        "PL/SQL",
        &[
            ("Anonymous block", "DECLARE\n  v_count NUMBER;\nBEGIN\n  SELECT COUNT(*) INTO v_count FROM table_name;\n  DBMS_OUTPUT.PUT_LINE('Rows: ' || v_count);\nEND;\n/"),
            ("Cursor loop", "BEGIN\n  FOR r IN (SELECT id, name FROM table_name) LOOP\n    DBMS_OUTPUT.PUT_LINE(r.id || ' ' || r.name);\n  END LOOP;\nEND;\n/"),
            ("Procedure", "CREATE OR REPLACE PROCEDURE proc_name (p_id IN NUMBER) AS\nBEGIN\n  NULL;\nEND proc_name;\n/"),
            ("Function", "CREATE OR REPLACE FUNCTION func_name (p_id IN NUMBER) RETURN VARCHAR2 AS\n  v_result VARCHAR2(100);\nBEGIN\n  RETURN v_result;\nEND func_name;\n/"),
            ("Exception handler", "BEGIN\n  NULL;\nEXCEPTION\n  WHEN NO_DATA_FOUND THEN\n    NULL;\n  WHEN OTHERS THEN\n    DBMS_OUTPUT.PUT_LINE(SQLERRM);\n    RAISE;\nEND;\n/"),
        ],
    ),
    (
        "Dates and text",
        &[
            ("Date as text", "TO_CHAR(date_col, 'YYYY-MM-DD HH24:MI:SS')"),
            ("Text as date", "TO_DATE('2026-01-31', 'YYYY-MM-DD')"),
            ("Start of day", "TRUNC(SYSDATE)"),
            ("Last 7 days", "date_col >= SYSDATE - 7"),
            ("Case", "CASE\n  WHEN col = 1 THEN 'one'\n  ELSE 'other'\nEND"),
            ("List in one row", "LISTAGG(col, ', ') WITHIN GROUP (ORDER BY col)"),
            ("Null as default", "NVL(col, 0)"),
        ],
    ),
];

const POSTGRES: &[Group] = &[
    (
        "Queries",
        &[
            ("Join", "SELECT a.*, b.*\nFROM table_a a\nJOIN table_b b ON b.a_id = a.id\nWHERE a.col = $1"),
            ("Group by", "SELECT col, count(*) AS n\nFROM table_name\nGROUP BY col\nHAVING count(*) > 1\nORDER BY n DESC"),
            ("First rows", "SELECT *\nFROM table_name\nORDER BY col\nLIMIT 10"),
            ("Row number per group", "SELECT *\nFROM (\n  SELECT t.*, row_number() OVER (PARTITION BY group_col ORDER BY sort_col DESC) AS rn\n  FROM table_name t\n) x\nWHERE rn = 1"),
            ("Tree (recursive)", "WITH RECURSIVE tree AS (\n  SELECT id, parent_id, name, 1 AS depth\n  FROM table_name\n  WHERE parent_id IS NULL\n  UNION ALL\n  SELECT c.id, c.parent_id, c.name, t.depth + 1\n  FROM table_name c\n  JOIN tree t ON c.parent_id = t.id\n)\nSELECT *\nFROM tree"),
            ("WITH clause", "WITH recent AS (\n  SELECT *\n  FROM table_name\n  WHERE created_at > now() - interval '7 days'\n)\nSELECT *\nFROM recent"),
        ],
    ),
    (
        "Changes",
        &[
            ("Insert", "INSERT INTO table_name (col1, col2)\nVALUES ($1, $2)\nRETURNING id"),
            ("Insert from select", "INSERT INTO target_table (col1, col2)\nSELECT col1, col2\nFROM source_table\nWHERE col = $1"),
            ("Update", "UPDATE table_name\nSET col = $1\nWHERE id = $2"),
            ("Delete", "DELETE FROM table_name\nWHERE id = $1"),
            ("Upsert", "INSERT INTO table_name (id, col)\nVALUES ($1, $2)\nON CONFLICT (id) DO UPDATE SET col = EXCLUDED.col"),
        ],
    ),
    (
        "Tables",
        &[
            ("Create table", "CREATE TABLE table_name (\n  id         bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,\n  name       text NOT NULL,\n  created_at timestamptz NOT NULL DEFAULT now()\n)"),
            ("Add column", "ALTER TABLE table_name ADD COLUMN col text"),
            ("Foreign key", "ALTER TABLE child_table\n  ADD CONSTRAINT fk_child_parent FOREIGN KEY (parent_id) REFERENCES parent_table (id)"),
            ("Index", "CREATE INDEX ix_table_col ON table_name (col)"),
            ("View", "CREATE OR REPLACE VIEW view_name AS\nSELECT *\nFROM table_name"),
        ],
    ),
    (
        "PL/pgSQL",
        &[
            ("DO block", "DO $$\nDECLARE\n  n bigint;\nBEGIN\n  SELECT count(*) INTO n FROM table_name;\n  RAISE NOTICE 'Rows: %', n;\nEND\n$$;"),
            ("Function", "CREATE OR REPLACE FUNCTION func_name(p_id bigint)\nRETURNS text\nLANGUAGE plpgsql AS $$\nBEGIN\n  RETURN NULL;\nEND\n$$;"),
            ("Procedure", "CREATE OR REPLACE PROCEDURE proc_name(p_id bigint)\nLANGUAGE plpgsql AS $$\nBEGIN\n  NULL;\nEND\n$$;"),
        ],
    ),
    (
        "Dates and text",
        &[
            ("Date as text", "to_char(date_col, 'YYYY-MM-DD HH24:MI:SS')"),
            ("Text as date", "DATE '2026-01-31'"),
            ("Start of day", "date_trunc('day', now())"),
            ("Last 7 days", "date_col >= now() - interval '7 days'"),
            ("Case", "CASE\n  WHEN col = 1 THEN 'one'\n  ELSE 'other'\nEND"),
            ("List in one row", "string_agg(col, ', ' ORDER BY col)"),
            ("Null as default", "coalesce(col, 0)"),
        ],
    ),
];

const MYSQL: &[Group] = &[
    (
        "Queries",
        &[
            ("Join", "SELECT a.*, b.*\nFROM table_a a\nJOIN table_b b ON b.a_id = a.id\nWHERE a.col = ?"),
            ("Group by", "SELECT col, COUNT(*) AS n\nFROM table_name\nGROUP BY col\nHAVING COUNT(*) > 1\nORDER BY n DESC"),
            ("First rows", "SELECT *\nFROM table_name\nORDER BY col\nLIMIT 10"),
            ("Row number per group", "SELECT *\nFROM (\n  SELECT t.*, ROW_NUMBER() OVER (PARTITION BY group_col ORDER BY sort_col DESC) AS rn\n  FROM table_name t\n) x\nWHERE rn = 1"),
            ("Tree (recursive)", "WITH RECURSIVE tree AS (\n  SELECT id, parent_id, name, 1 AS depth\n  FROM table_name\n  WHERE parent_id IS NULL\n  UNION ALL\n  SELECT c.id, c.parent_id, c.name, t.depth + 1\n  FROM table_name c\n  JOIN tree t ON c.parent_id = t.id\n)\nSELECT *\nFROM tree"),
            ("WITH clause", "WITH recent AS (\n  SELECT *\n  FROM table_name\n  WHERE created_at > NOW() - INTERVAL 7 DAY\n)\nSELECT *\nFROM recent"),
        ],
    ),
    (
        "Changes",
        &[
            ("Insert", "INSERT INTO table_name (col1, col2)\nVALUES (?, ?)"),
            ("Insert from select", "INSERT INTO target_table (col1, col2)\nSELECT col1, col2\nFROM source_table\nWHERE col = ?"),
            ("Update", "UPDATE table_name\nSET col = ?\nWHERE id = ?"),
            ("Delete", "DELETE FROM table_name\nWHERE id = ?"),
            ("Upsert", "INSERT INTO table_name (id, col)\nVALUES (?, ?)\nON DUPLICATE KEY UPDATE col = VALUES(col)"),
        ],
    ),
    (
        "Tables",
        &[
            ("Create table", "CREATE TABLE table_name (\n  id         BIGINT AUTO_INCREMENT PRIMARY KEY,\n  name       VARCHAR(100) NOT NULL,\n  created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP\n)"),
            ("Add column", "ALTER TABLE table_name ADD COLUMN col VARCHAR(100)"),
            ("Foreign key", "ALTER TABLE child_table\n  ADD CONSTRAINT fk_child_parent FOREIGN KEY (parent_id) REFERENCES parent_table (id)"),
            ("Index", "CREATE INDEX ix_table_col ON table_name (col)"),
            ("View", "CREATE OR REPLACE VIEW view_name AS\nSELECT *\nFROM table_name"),
        ],
    ),
    (
        "Routines",
        &[
            ("Procedure", "CREATE PROCEDURE proc_name(IN p_id BIGINT)\nBEGIN\n  SELECT * FROM table_name WHERE id = p_id;\nEND"),
            ("Function", "CREATE FUNCTION func_name(p_id BIGINT) RETURNS VARCHAR(100)\nDETERMINISTIC\nBEGIN\n  RETURN NULL;\nEND"),
        ],
    ),
    (
        "Dates and text",
        &[
            ("Date as text", "DATE_FORMAT(date_col, '%Y-%m-%d %H:%i:%s')"),
            ("Text as date", "STR_TO_DATE('2026-01-31', '%Y-%m-%d')"),
            ("Start of day", "CURDATE()"),
            ("Last 7 days", "date_col >= NOW() - INTERVAL 7 DAY"),
            ("Case", "CASE\n  WHEN col = 1 THEN 'one'\n  ELSE 'other'\nEND"),
            ("List in one row", "GROUP_CONCAT(col ORDER BY col SEPARATOR ', ')"),
            ("Null as default", "IFNULL(col, 0)"),
        ],
    ),
];

pub fn for_dialect(d: Dialect) -> &'static [Group] {
    match d {
        Dialect::Oracle => ORACLE,
        Dialect::Postgres => POSTGRES,
        Dialect::MySql => MYSQL,
    }
}

/// The Snippets menu; inserts the picked snippet with `insert`.
pub fn menu(ui: &mut egui::Ui, d: Dialect, mut insert: impl FnMut(&str)) {
    for (group, items) in for_dialect(d) {
        ui.menu_button(*group, |ui| {
            for (name, sql) in *items {
                if ui.button(*name).on_hover_text(egui::RichText::new(*sql).monospace()).clicked() {
                    insert(sql);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_dialect_has_snippets() {
        for d in [Dialect::Oracle, Dialect::Postgres, Dialect::MySql] {
            let groups = for_dialect(d);
            assert!(groups.len() >= 4);
            assert!(groups.iter().all(|(_, items)| !items.is_empty() && items.iter().all(|(n, s)| !n.is_empty() && !s.is_empty())));
        }
    }
}
