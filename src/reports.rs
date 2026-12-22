//! Reports: built-in DBA and data dictionary queries per database, reports
//! the user saves, row actions (kill a session, SQL Monitor and AWR
//! reports), Data Pump jobs, and a chart view.

use crate::app::{Action, Confirm, State, ToastKind};
use crate::chart::ChartKind;
use crate::db::{DbError, Table, Task};
use crate::grid::Grid;
use crate::sql::{self, Dialect};
use crate::theme;
use egui::RichText;
use egui_phosphor::bold as icon;
use serde::{Deserialize, Serialize};

/// Oracle option packs a report needs a licence for.
#[derive(Clone, Copy, PartialEq)]
enum Pack {
    None,
    Diagnostics,
    Tuning,
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    None,
    Kill,
    MonitorReport,
    Awr,
    DataPump,
    ApexExport,
}

struct Builtin {
    cat: &'static str,
    name: &'static str,
    pack: Pack,
    act: Act,
    oracle: Option<&'static str>,
    pg: Option<&'static str>,
    my: Option<&'static str>,
}

impl Builtin {
    fn sql(&self, d: Dialect) -> Option<&'static str> {
        match d {
            Dialect::Oracle => self.oracle,
            Dialect::Postgres => self.pg,
            Dialect::MySql => self.my,
        }
    }
}

const fn r(cat: &'static str, name: &'static str, oracle: Option<&'static str>, pg: Option<&'static str>, my: Option<&'static str>) -> Builtin {
    Builtin { cat, name, pack: Pack::None, act: Act::None, oracle, pg, my }
}

const fn with(b: Builtin, pack: Pack, act: Act) -> Builtin {
    Builtin { pack, act, ..b }
}

const DBA: &str = "Database";
const DICT: &str = "Data dictionary";
const PERF: &str = "Performance";

static BUILTIN: &[Builtin] = &[
    with(
        r(
            DBA,
            "Sessions",
            Some("SELECT s.sid, s.serial#, s.username, s.status, s.osuser, s.machine, s.program, s.sql_id, s.event, s.seconds_in_wait, s.logon_time FROM v$session s WHERE s.type = 'USER' ORDER BY s.username, s.sid"),
            Some("SELECT pid, usename, datname, state, application_name, client_addr, backend_start, query_start, wait_event, left(query, 200) AS query FROM pg_stat_activity WHERE backend_type = 'client backend' ORDER BY pid"),
            Some("SELECT ID, USER, HOST, DB, COMMAND, TIME, STATE, LEFT(INFO, 200) AS INFO FROM information_schema.PROCESSLIST ORDER BY ID"),
        ),
        Pack::None,
        Act::Kill,
    ),
    r(
        DBA,
        "Blocking sessions",
        Some("SELECT sid, serial#, username, blocking_session, event, seconds_in_wait, sql_id FROM v$session WHERE blocking_session IS NOT NULL"),
        Some("SELECT pid, usename, pg_blocking_pids(pid) AS blocked_by, wait_event_type, wait_event, left(query, 200) AS query FROM pg_stat_activity WHERE cardinality(pg_blocking_pids(pid)) > 0"),
        Some("SELECT REQUESTING_ENGINE_TRANSACTION_ID AS waiting_trx, BLOCKING_ENGINE_TRANSACTION_ID AS blocking_trx, REQUESTING_THREAD_ID, BLOCKING_THREAD_ID FROM performance_schema.data_lock_waits"),
    ),
    r(
        DBA,
        "Locks",
        Some("SELECT l.sid, s.username, l.type, l.lmode, l.request, l.block, o.owner || '.' || o.object_name AS object FROM v$lock l JOIN v$session s ON s.sid = l.sid LEFT JOIN all_objects o ON o.object_id = l.id1 AND l.type = 'TM' WHERE s.type = 'USER' ORDER BY l.sid"),
        Some("SELECT l.pid, a.usename, l.locktype, l.mode, l.granted, l.relation::regclass AS relation FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid ORDER BY l.granted, l.pid"),
        Some("SELECT ENGINE_TRANSACTION_ID, THREAD_ID, OBJECT_SCHEMA, OBJECT_NAME, LOCK_TYPE, LOCK_MODE, LOCK_STATUS FROM performance_schema.data_locks"),
    ),
    r(
        DBA,
        "Storage",
        Some("SELECT df.tablespace_name, ROUND(df.bytes / 1048576) AS size_mb, ROUND(NVL(fs.free, 0) / 1048576) AS free_mb, ROUND(100 * (1 - NVL(fs.free, 0) / df.bytes), 1) AS used_pct FROM (SELECT tablespace_name, SUM(bytes) bytes FROM dba_data_files GROUP BY tablespace_name) df LEFT JOIN (SELECT tablespace_name, SUM(bytes) free FROM dba_free_space GROUP BY tablespace_name) fs ON fs.tablespace_name = df.tablespace_name ORDER BY 1"),
        Some("SELECT datname, pg_database_size(datname) / 1048576 AS size_mb FROM pg_database ORDER BY 2 DESC"),
        Some("SELECT TABLE_SCHEMA, ROUND(SUM(DATA_LENGTH + INDEX_LENGTH) / 1048576, 1) AS size_mb FROM information_schema.TABLES GROUP BY TABLE_SCHEMA ORDER BY 2 DESC"),
    ),
    r(
        DBA,
        "Largest objects",
        Some("SELECT owner || '.' || segment_name AS name, segment_type, ROUND(bytes / 1048576, 1) AS size_mb FROM dba_segments ORDER BY bytes DESC FETCH FIRST 50 ROWS ONLY"),
        Some("SELECT n.nspname || '.' || c.relname AS name, c.relkind, pg_total_relation_size(c.oid) / 1048576 AS size_mb FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r', 'm', 'i') AND n.nspname NOT IN ('pg_catalog', 'information_schema') ORDER BY pg_total_relation_size(c.oid) DESC LIMIT 50"),
        Some("SELECT CONCAT(TABLE_SCHEMA, '.', TABLE_NAME) AS name, ROUND((DATA_LENGTH + INDEX_LENGTH) / 1048576, 2) AS size_mb, TABLE_ROWS FROM information_schema.TABLES ORDER BY DATA_LENGTH + INDEX_LENGTH DESC LIMIT 50"),
    ),
    r(
        DBA,
        "Users",
        Some("SELECT username, account_status, default_tablespace, created, last_login FROM dba_users ORDER BY username"),
        Some("SELECT rolname, rolsuper, rolcreaterole, rolcreatedb, rolcanlogin, rolvaliduntil FROM pg_roles ORDER BY 1"),
        Some("SELECT User, Host, account_locked, password_expired FROM mysql.user ORDER BY 1, 2"),
    ),
    r(
        DBA,
        "Role grants",
        Some("SELECT grantee, granted_role, admin_option FROM dba_role_privs ORDER BY 1, 2"),
        Some("SELECT r.rolname AS role, m.rolname AS member FROM pg_auth_members a JOIN pg_roles r ON r.oid = a.roleid JOIN pg_roles m ON m.oid = a.member ORDER BY 1, 2"),
        Some("SELECT FROM_USER, FROM_HOST, TO_USER, TO_HOST FROM mysql.role_edges ORDER BY 1, 3"),
    ),
    r(
        DBA,
        "Scheduler jobs",
        Some("SELECT owner, job_name, enabled, state, repeat_interval, last_start_date, next_run_date, failure_count FROM all_scheduler_jobs ORDER BY owner, job_name"),
        None,
        Some("SELECT EVENT_SCHEMA, EVENT_NAME, STATUS, INTERVAL_VALUE, INTERVAL_FIELD, LAST_EXECUTED FROM information_schema.EVENTS ORDER BY 1, 2"),
    ),
    r(
        DBA,
        "Parameters",
        Some("SELECT name, value, isdefault, ismodified, description FROM v$parameter ORDER BY name"),
        Some("SELECT name, setting, unit, source, short_desc FROM pg_settings ORDER BY name"),
        Some("SHOW GLOBAL VARIABLES"),
    ),
    r(DBA, "RMAN backups", Some("SELECT session_key, input_type, status, start_time, end_time, output_bytes_display, time_taken_display FROM v$rman_backup_job_details ORDER BY start_time DESC"), None, None),
    with(
        r(DBA, "Data Pump jobs", Some("SELECT owner_name, job_name, operation, job_mode, state, attached_sessions FROM dba_datapump_jobs ORDER BY job_name"), None, None),
        Pack::None,
        Act::DataPump,
    ),
    r(DBA, "Directories", Some("SELECT directory_name, directory_path FROM all_directories ORDER BY 1"), None, None),
    with(
        r(DBA, "APEX applications", Some("SELECT application_id, application_name, alias, owner, pages, last_updated_on FROM apex_applications ORDER BY application_id"), None, None),
        Pack::None,
        Act::ApexExport,
    ),
    r(
        PERF,
        "Top SQL",
        Some("SELECT sql_id, executions, ROUND(elapsed_time / 1e6, 2) AS elapsed_s, ROUND(cpu_time / 1e6, 2) AS cpu_s, buffer_gets, disk_reads, SUBSTR(sql_text, 1, 200) AS sql_text FROM v$sqlstats ORDER BY elapsed_time DESC FETCH FIRST 50 ROWS ONLY"),
        Some("SELECT left(query, 200) AS query, calls, round(total_exec_time::numeric, 1) AS total_ms, round(mean_exec_time::numeric, 2) AS mean_ms, rows FROM pg_stat_statements ORDER BY total_exec_time DESC LIMIT 50"),
        Some("SELECT LEFT(DIGEST_TEXT, 200) AS query, COUNT_STAR AS calls, ROUND(SUM_TIMER_WAIT / 1e12, 3) AS total_s, ROUND(AVG_TIMER_WAIT / 1e12, 4) AS avg_s FROM performance_schema.events_statements_summary_by_digest ORDER BY SUM_TIMER_WAIT DESC LIMIT 50"),
    ),
    with(
        r(PERF, "SQL Monitor", Some("SELECT sql_id, sql_exec_id, status, username, ROUND(elapsed_time / 1e6, 1) AS elapsed_s, sql_exec_start, SUBSTR(sql_text, 1, 200) AS sql_text FROM v$sql_monitor ORDER BY sql_exec_start DESC FETCH FIRST 100 ROWS ONLY"), None, None),
        Pack::Tuning,
        Act::MonitorReport,
    ),
    with(
        r(PERF, "Active session history", Some("SELECT NVL(event, 'ON CPU') AS event, COUNT(*) AS samples FROM v$active_session_history WHERE sample_time > SYSTIMESTAMP - INTERVAL '1' HOUR GROUP BY NVL(event, 'ON CPU') ORDER BY 2 DESC"), None, None),
        Pack::Diagnostics,
        Act::None,
    ),
    with(
        r(PERF, "AWR snapshots", Some("SELECT snap_id, begin_interval_time, end_interval_time FROM dba_hist_snapshot ORDER BY snap_id DESC"), None, None),
        Pack::Diagnostics,
        Act::Awr,
    ),
    r(
        DICT,
        "Tables without primary key",
        Some("SELECT table_name FROM user_tables t WHERE NOT EXISTS (SELECT 1 FROM user_constraints c WHERE c.table_name = t.table_name AND c.constraint_type = 'P') ORDER BY 1"),
        Some("SELECT c.relname AS table_name FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'r' AND n.nspname = current_schema() AND NOT EXISTS (SELECT 1 FROM pg_constraint k WHERE k.conrelid = c.oid AND k.contype = 'p') ORDER BY 1"),
        Some("SELECT t.TABLE_NAME FROM information_schema.TABLES t WHERE t.TABLE_SCHEMA = DATABASE() AND t.TABLE_TYPE = 'BASE TABLE' AND NOT EXISTS (SELECT 1 FROM information_schema.TABLE_CONSTRAINTS c WHERE c.TABLE_SCHEMA = t.TABLE_SCHEMA AND c.TABLE_NAME = t.TABLE_NAME AND c.CONSTRAINT_TYPE = 'PRIMARY KEY') ORDER BY 1"),
    ),
    r(DICT, "Invalid objects", Some("SELECT object_type, object_name, last_ddl_time FROM user_objects WHERE status = 'INVALID' ORDER BY 1, 2"), None, None),
    r(
        DICT,
        "Foreign keys",
        Some("SELECT c.table_name, c.constraint_name, r.table_name AS references_table FROM user_constraints c JOIN user_constraints r ON r.constraint_name = c.r_constraint_name WHERE c.constraint_type = 'R' ORDER BY 1, 2"),
        Some("SELECT conrelid::regclass AS table_name, conname, confrelid::regclass AS references_table FROM pg_constraint WHERE contype = 'f' AND connamespace = current_schema()::regnamespace ORDER BY 1, 2"),
        Some("SELECT TABLE_NAME, CONSTRAINT_NAME, REFERENCED_TABLE_NAME FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = DATABASE() ORDER BY 1, 2"),
    ),
    r(
        DICT,
        "Row counts",
        Some("SELECT table_name, num_rows, last_analyzed FROM user_tables ORDER BY num_rows DESC NULLS LAST"),
        Some("SELECT relname AS table_name, reltuples::bigint AS estimated_rows FROM pg_class WHERE relkind = 'r' AND relnamespace = current_schema()::regnamespace ORDER BY 2 DESC"),
        Some("SELECT TABLE_NAME, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE' ORDER BY 2 DESC"),
    ),
    r(
        DICT,
        "Recently changed objects",
        Some("SELECT object_type, object_name, last_ddl_time FROM user_objects ORDER BY last_ddl_time DESC FETCH FIRST 50 ROWS ONLY"),
        None,
        Some("SELECT TABLE_NAME, CREATE_TIME, UPDATE_TIME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() ORDER BY GREATEST(COALESCE(UPDATE_TIME, CREATE_TIME), CREATE_TIME) DESC LIMIT 50"),
    ),
];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct UserReport {
    pub name: String,
    pub sql: String,
    #[serde(default)]
    pub chart: Option<ChartKind>,
}

fn reports_path() -> std::path::PathBuf {
    crate::store::config_dir().join("reports.json")
}

pub fn load_user() -> Vec<UserReport> {
    crate::store::read_json(&reports_path())
}

fn save_user(list: &[UserReport]) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(list).map_err(|e| e.to_string())?;
    crate::store::write_atomic(&reports_path(), &json).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Sel {
    Builtin(usize),
    User(usize),
}

/// Data Pump export or import of one schema.
struct DataPump {
    export: bool,
    dir: String,
    file: String,
    schema: String,
    remap_to: String,
}

pub struct ReportsView {
    pub id: u64,
    pub conn: String,
    sel: Option<Sel>,
    grid: Option<Grid>,
    task: Option<Task<Table>>,
    error: Option<String>,
    chart: Option<ChartKind>,
    /// Numeric columns left out of the chart.
    chart_off: Vec<String>,
    text: Option<(String, String)>,
    text_task: Option<Task<(String, String)>>,
    note: Option<Task<String>>,
    user: Vec<UserReport>,
    /// The report before the edit, none for a new one, and the form.
    editing: Option<(Option<UserReport>, UserReport)>,
    dp: Option<DataPump>,
    /// Run as soon as the browsing session is open.
    waiting: bool,
}

/// Column index by name, ignoring case.
fn col(t: &Table, name: &str) -> Option<usize> {
    t.cols.iter().position(|c| c.name.eq_ignore_ascii_case(name))
}

/// The statement that ends the session in a row of the Sessions report.
fn kill_sql(d: Dialect, t: &Table, row: usize) -> Option<String> {
    let v = |name: &str| col(t, name).map(|c| t.text(row, c).to_string()).filter(|v| v.chars().all(|c| c.is_ascii_digit()) && !v.is_empty());
    match d {
        Dialect::Oracle => Some(format!("ALTER SYSTEM KILL SESSION '{},{}' IMMEDIATE", v("SID")?, v("SERIAL#")?)),
        Dialect::Postgres => Some(format!("SELECT pg_terminate_backend({})", v("pid")?)),
        Dialect::MySql => Some(format!("KILL {}", v("ID")?)),
    }
}

impl ReportsView {
    pub fn new(conn: String) -> ReportsView {
        ReportsView {
            id: crate::app::next_id(),
            conn,
            sel: None,
            grid: None,
            task: None,
            error: None,
            chart: None,
            chart_off: Vec::new(),
            text: None,
            text_task: None,
            note: None,
            user: load_user(),
            editing: None,
            dp: None,
            waiting: false,
        }
    }

    fn licensed(st: &State, conn: &str, p: Pack) -> bool {
        let cfg = st.store.conn(conn);
        match p {
            Pack::None => true,
            Pack::Diagnostics => cfg.is_some_and(|c| c.diagnostics_pack || c.tuning_pack),
            Pack::Tuning => cfg.is_some_and(|c| c.tuning_pack),
        }
    }

    fn run(&mut self, st: &mut State) {
        let d = st.dialect(&self.conn);
        let sql = match self.sel {
            Some(Sel::Builtin(i)) => BUILTIN[i].sql(d).map(str::to_string),
            Some(Sel::User(i)) => self.user.get(i).map(|u| u.sql.trim().trim_end_matches(';').to_string()),
            None => None,
        };
        let Some(sql) = sql else { return };
        let ctx = st.ctx.clone();
        match st.meta(&self.conn) {
            Some(s) => {
                self.error = None;
                self.text = None;
                self.waiting = false;
                self.task = Some(s.run(&ctx, move |db| db.query(&sql, &[])));
            }
            None => {
                self.waiting = true;
                st.connect(&self.conn);
            }
        }
    }

    fn poll(&mut self, st: &mut State) {
        if self.waiting && st.meta(&self.conn).is_some() {
            self.run(st);
        }
        if let Some(r) = self.task.as_mut().and_then(|t| t.poll()) {
            self.task = None;
            match r {
                Ok(t) => self.grid = Some(Grid::new(t.with_numbers(), false, 0)),
                Err(e) => {
                    self.grid = None;
                    self.error = Some(e.msg);
                }
            }
        }
        if let Some(r) = self.text_task.as_mut().and_then(|t| t.poll()) {
            self.text_task = None;
            match r {
                Ok(t) => self.text = Some(t),
                Err(e) => self.error = Some(e.msg),
            }
        }
        if let Some(r) = self.note.as_mut().and_then(|t| t.poll()) {
            self.note = None;
            match r {
                Ok(m) => st.toast(m, ToastKind::Info),
                Err(e) => st.toast(e.msg, ToastKind::Error),
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        self.poll(st);
        egui::Frame::new().inner_margin(egui::Margin::same(theme::CONTENT_PAD)).show(ui, |ui| self.body(ui, st));
    }

    fn body(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let d = st.dialect(&self.conn);
        let p = theme::of(ui);
        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            // the list
            ui.allocate_ui_with_layout(egui::vec2(240.0, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().id_salt(("reports_list", self.id)).show(ui, |ui| {
                    for cat in [DBA, PERF, DICT] {
                        ui.label(RichText::new(cat).font(crate::theme::semibold(13.0)).strong().color(p.muted));
                        for (i, b) in BUILTIN.iter().enumerate().filter(|(_, b)| b.cat == cat) {
                            if b.sql(d).is_none() {
                                continue;
                            }
                            let ok = Self::licensed(st, &self.conn, b.pack);
                            let resp = ui.add_enabled(ok, egui::Button::selectable(self.sel == Some(Sel::Builtin(i)), b.name));
                            let resp = if ok {
                                resp
                            } else {
                                let pack = if b.pack == Pack::Tuning { "Tuning" } else { "Diagnostics" };
                                resp.on_disabled_hover_text(format!("Needs the Oracle {pack} Pack licence. Tick it in the connection's settings if you have it."))
                            };
                            if resp.clicked() {
                                self.sel = Some(Sel::Builtin(i));
                                self.dp = None;
                                self.grid = None;
                                self.chart_off.clear();
                                self.run(st);
                            }
                        }
                        ui.add_space(6.0);
                    }
                    ui.label(RichText::new("My reports").font(crate::theme::semibold(13.0)).strong().color(p.muted));
                    let mut delete = None;
                    for i in 0..self.user.len() {
                        let resp = ui.add(egui::Button::selectable(self.sel == Some(Sel::User(i)), &self.user[i].name));
                        if resp.clicked() {
                            self.sel = Some(Sel::User(i));
                            self.dp = None;
                            self.chart = self.user[i].chart;
                            self.grid = None;
                            self.chart_off.clear();
                            self.run(st);
                        }
                        resp.context_menu(|ui| {
                            if ui.button(format!("{}  Edit", icon::PENCIL_SIMPLE)).clicked() {
                                self.editing = Some((Some(self.user[i].clone()), self.user[i].clone()));
                            }
                            if ui.button(format!("{}  Delete", icon::TRASH)).clicked() {
                                delete = Some(i);
                            }
                        });
                    }
                    if let Some(i) = delete {
                        let gone = self.user[i].clone();
                        if let Err(e) = self.change_user(Some(&gone), None) {
                            st.toast(e, ToastKind::Error);
                        }
                    }
                    if ui.button(format!("{}  New report…", icon::PLUS)).clicked() {
                        self.editing = Some((None, UserReport::default()));
                    }
                });
            });
            ui.separator();
            ui.vertical(|ui| self.detail(ui, st, d));
        });
    }

    /// Replace, remove or add a report of the user's. The file is read again first:
    /// another Reports tab may have changed it.
    fn change_user(&mut self, old: Option<&UserReport>, new: Option<UserReport>) -> Result<(), String> {
        let selected = match self.sel {
            Some(Sel::User(i)) => self.user.get(i).cloned(),
            _ => None,
        };
        let mut list = load_user();
        match (old.and_then(|o| list.iter().position(|u| u == o)), new) {
            (Some(i), Some(n)) => list[i] = n,
            (Some(i), None) => _ = list.remove(i),
            (None, Some(n)) => list.push(n),
            (None, None) => {}
        }
        self.user = list;
        if matches!(self.sel, Some(Sel::User(_))) {
            self.sel = self.user.iter().position(|u| Some(u) == selected.as_ref()).map(Sel::User);
        }
        save_user(&self.user)
    }

    fn detail(&mut self, ui: &mut egui::Ui, st: &mut State, d: Dialect) {
        let p = theme::of(ui);
        if let Some((old, r)) = self.editing.as_mut() {
            ui.heading(if old.is_some() { "Edit report" } else { "New report" });
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.add(crate::theme::line_edit(&mut r.name).desired_width(300.0));
            });
            ui.label("Query (first column labels the chart, numeric columns are its series)");
            ui.add(egui::TextEdit::multiline(&mut r.sql).code_editor().desired_rows(10).desired_width(f32::INFINITY));
            ui.horizontal(|ui| {
                ui.label("Show as");
                ui.selectable_value(&mut r.chart, None, "Table");
                for k in ChartKind::ALL {
                    ui.selectable_value(&mut r.chart, Some(k), k.label());
                }
            });
            let (mut close, mut save) = (false, None);
            ui.horizontal(|ui| {
                let ok = !r.name.trim().is_empty() && !r.sql.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new(RichText::new("Save").color(p.on_accent)).fill(p.accent)).clicked() {
                    save = Some((old.clone(), r.clone()));
                    close = true;
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            if let Some((old, new)) = save {
                if let Err(e) = self.change_user(old.as_ref(), Some(new.clone())) {
                    st.toast(e, ToastKind::Error);
                }
                self.sel = self.user.iter().position(|u| *u == new).map(Sel::User);
                self.chart = new.chart;
            }
            if close {
                self.editing = None;
                self.run(st);
            }
            return;
        }
        let Some(sel) = self.sel else {
            // same empty state as the results pane
            ui.add_space(16.0);
            ui.vertical_centered(|ui| ui.label(RichText::new("Choose a report on the left.").color(p.muted)));
            return;
        };
        let (title, act) = match sel {
            Sel::Builtin(i) => (BUILTIN[i].name.to_string(), BUILTIN[i].act),
            Sel::User(i) => (self.user.get(i).map(|u| u.name.clone()).unwrap_or_default(), Act::None),
        };
        ui.horizontal(|ui| {
            ui.heading(&title);
            if self.task.is_some() || self.text_task.is_some() {
                theme::spinner(ui);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(format!("{}  Refresh", icon::ARROWS_CLOCKWISE)).clicked() {
                    self.run(st);
                }
                for k in ChartKind::ALL.iter().rev() {
                    ui.selectable_value(&mut self.chart, Some(*k), k.label());
                }
                ui.selectable_value(&mut self.chart, None, "Table");
                self.actions(ui, st, d, act);
            });
        });
        if let Some(e) = &self.error {
            ui.colored_label(p.err, e);
        }
        if let Some(dp) = self.dp.as_mut() {
            Self::data_pump_form(ui, dp, &mut self.note, &self.conn, st);
            ui.separator();
        }
        if let Some((t, body)) = &self.text {
            let mut close = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(t).font(crate::theme::semibold(13.0)).strong());
                close = ui.button("Close").clicked();
            });
            egui::ScrollArea::both().id_salt(("report_text", self.id)).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut body.as_str()).code_editor().desired_width(f32::INFINITY));
            });
            if close {
                self.text = None;
            }
            return;
        }
        let null = st.store.settings.null_text.clone();
        let font = st.store.settings.editor_font - 1.0;
        match (self.grid.as_mut(), self.chart) {
            (Some(g), Some(kind)) => crate::chart::show(ui, &format!("report{}", self.id), &g.visible_table(1000), kind, &mut self.chart_off),
            (Some(g), None) => {
                g.show(ui, &null, font);
            }
            (None, _) => {}
        }
    }

    fn actions(&mut self, ui: &mut egui::Ui, st: &mut State, d: Dialect, act: Act) {
        let Some(g) = self.grid.as_ref() else { return };
        let row = g.selected_rows().first().copied();
        let ctx = st.ctx.clone();
        match act {
            Act::Kill => {
                let sql = row.and_then(|r| kill_sql(d, &g.table, r));
                if ui.add_enabled(sql.is_some(), egui::Button::new(format!("{}  End session", icon::X_CIRCLE))).on_disabled_hover_text("Select a session row first").clicked()
                    && let Some(sql) = sql
                {
                    st.confirm = Some(Confirm {
                        title: "End this session?".into(),
                        text: "Hematite runs the statement below. The session's open transaction is rolled back.".into(),
                        code: sql.clone(),
                        buttons: vec![("End session".into(), Action::RunSql { conn: self.conn.clone(), sql, refresh: None }, true)],
                    });
                }
            }
            Act::MonitorReport => {
                let id = row.and_then(|r| col(&g.table, "SQL_ID").map(|c| g.table.text(r, c).to_string()));
                if ui.add_enabled(id.is_some(), egui::Button::new(format!("{}  Report", icon::FILE_TEXT))).clicked()
                    && let Some(id) = id
                    && let Some(s) = st.meta(&self.conn)
                {
                    self.text_task = Some(s.run(&ctx, move |db| {
                        let t = db.query("SELECT DBMS_SQL_MONITOR.REPORT_SQL_MONITOR(sql_id => :1, type => 'TEXT') FROM dual", &[&id])?;
                        Ok((format!("SQL Monitor report for {id}"), t.text(0, 0).to_string()))
                    }));
                }
            }
            Act::Awr => {
                let snaps: Vec<String> = g.selected_rows().iter().filter_map(|&r| col(&g.table, "SNAP_ID").map(|c| g.table.text(r, c).to_string())).collect();
                let range = snaps.iter().filter_map(|s| s.parse::<i64>().ok()).fold(None, |acc: Option<(i64, i64)>, s| Some(acc.map_or((s, s), |(a, b)| (a.min(s), b.max(s)))));
                if ui.add_enabled(range.is_some(), egui::Button::new(format!("{}  AWR report", icon::FILE_HTML))).on_disabled_hover_text("Select one snapshot (report from the one before) or a range").clicked()
                    && let Some((a, b)) = range
                    && let Some(s) = st.meta(&self.conn)
                {
                    let begin = if a == b { a - 1 } else { a };
                    self.note = Some(s.run(&ctx, move |db| {
                        let ids = db.query("SELECT d.dbid, i.instance_number FROM v$database d, v$instance i", &[])?;
                        let (dbid, inst) = (ids.text(0, 0).to_string(), ids.text(0, 1).to_string());
                        let t = db.query(
                            "SELECT output FROM TABLE(DBMS_WORKLOAD_REPOSITORY.AWR_REPORT_HTML(:1, :2, :3, :4))",
                            &[&dbid, &inst, &begin.to_string(), &b.to_string()],
                        )?;
                        let html: String = t.first_col().join("\n");
                        let path = crate::store::data_dir().join(format!("awr_{begin}_{b}.html"));
                        std::fs::write(&path, html).map_err(|e| DbError::new(e.to_string()))?;
                        crate::store::open(&path);
                        Ok(format!("AWR report saved to {}", path.display()))
                    }));
                }
            }
            Act::DataPump => {
                if ui.button(format!("{}  Import…", icon::DOWNLOAD_SIMPLE)).clicked() {
                    self.dp = Some(DataPump { export: false, dir: "DATA_PUMP_DIR".into(), file: String::new(), schema: String::new(), remap_to: String::new() });
                }
                if ui.button(format!("{}  Export schema…", icon::UPLOAD_SIMPLE)).clicked() {
                    let schema = st.main(&self.conn).or(st.conns.get(&self.conn).and_then(|l| l.meta.as_ref())).map(|s| s.schema.clone()).unwrap_or_default();
                    self.dp = Some(DataPump { export: true, dir: "DATA_PUMP_DIR".into(), file: format!("{}.dmp", schema.to_lowercase()), schema, remap_to: String::new() });
                }
            }
            Act::ApexExport => {
                let app = row.and_then(|r| col(&g.table, "APPLICATION_ID").map(|c| g.table.text(r, c).to_string()));
                if ui.add_enabled(app.is_some(), egui::Button::new(format!("{}  Export…", icon::EXPORT))).on_disabled_hover_text("Select an application row first").clicked()
                    && let Some(app) = app
                    && let Some(s) = st.meta(&self.conn)
                {
                    let files = s.run(&ctx, move |db| {
                        let t = db.query("SELECT name, contents FROM TABLE(apex_export.get_application(p_application_id => :1))", &[&app])?;
                        Ok((0..t.rows.len()).map(|r| (t.text(r, 0).to_string(), t.text(r, 1).to_string())).collect::<Vec<_>>())
                    });
                    // the export runs on the session; the folder is chosen meanwhile
                    self.note = Some(Task::spawn(&ctx, move || {
                        let Some(dir) = rfd::FileDialog::new().pick_folder() else { return Ok("Export cancelled.".into()) };
                        let mut files = files;
                        let list = loop {
                            if let Some(r) = files.poll() {
                                break r?;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        };
                        for (name, text) in &list {
                            // names can hold sub folders (split exports); never above the chosen folder
                            let rel = std::path::Path::new(name);
                            if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                                return Err(DbError::new(format!("Unexpected file name in the export: {name}")));
                            }
                            let path = dir.join(rel);
                            if let Some(parent) = path.parent() {
                                std::fs::create_dir_all(parent).map_err(|e| DbError::new(e.to_string()))?;
                            }
                            std::fs::write(&path, text).map_err(|e| DbError::new(format!("{}: {e}", path.display())))?;
                        }
                        Ok(format!("Exported {} to {}", sql::count(list.len(), "file"), dir.display()))
                    }));
                }
            }
            Act::None => {}
        }
    }

    fn data_pump_form(ui: &mut egui::Ui, dp: &mut DataPump, note: &mut Option<Task<String>>, conn: &str, st: &mut State) {
        ui.label(RichText::new(if dp.export { "Export a schema with Data Pump" } else { "Import a dump file with Data Pump" }).font(crate::theme::semibold(13.0)).strong());
        egui::Grid::new(("dp", conn)).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Directory object");
            ui.add(crate::theme::line_edit(&mut dp.dir));
            ui.end_row();
            ui.label("Dump file");
            ui.add(crate::theme::line_edit(&mut dp.file));
            ui.end_row();
            ui.label("Schema");
            ui.add(crate::theme::line_edit(&mut dp.schema));
            ui.end_row();
            if !dp.export {
                ui.label("Into schema");
                ui.add(crate::theme::line_edit(&mut dp.remap_to).hint_text("optional: remap to another schema"));
                ui.end_row();
            }
        });
        let ready = !dp.dir.trim().is_empty() && !dp.file.trim().is_empty() && !dp.schema.trim().is_empty();
        let p = theme::of(ui);
        if ui.add_enabled(ready && note.is_none(), egui::Button::new(RichText::new("Start job").color(p.on_accent)).fill(p.accent)).clicked() {
            let ctx = st.ctx.clone();
            if let Some(s) = st.meta(conn) {
                let (plsql, binds) = data_pump_plsql(dp);
                *note = Some(s.run(&ctx, move |db| {
                    db.exec(&plsql, &binds, 1)?;
                    Ok("Data Pump job started. Refresh this report to follow its state.".into())
                }));
            }
        }
    }
}

/// The PL/SQL that starts a Data Pump job and detaches from it.
fn data_pump_plsql(dp: &DataPump) -> (String, Vec<(String, Option<String>)>) {
    let log = format!("{}.log", dp.file.trim().trim_end_matches(".dmp"));
    let mut binds = vec![
        ("dir".to_string(), Some(dp.dir.trim().to_uppercase())),
        ("dumpfile".to_string(), Some(dp.file.trim().to_string())),
        ("logfile".to_string(), Some(log)),
        ("schema_expr".to_string(), Some(format!("IN ({})", sql::literal(&dp.schema.trim().to_uppercase())))),
    ];
    let mut plsql = format!(
        "DECLARE\n  h NUMBER;\nBEGIN\n  h := DBMS_DATAPUMP.OPEN('{}', 'SCHEMA');\n  DBMS_DATAPUMP.ADD_FILE(h, :dumpfile, :dir{});\n  DBMS_DATAPUMP.ADD_FILE(h, :logfile, :dir, filetype => DBMS_DATAPUMP.KU$_FILE_TYPE_LOG_FILE, reusefile => 1);\n  DBMS_DATAPUMP.METADATA_FILTER(h, 'SCHEMA_EXPR', :schema_expr);\n",
        if dp.export { "EXPORT" } else { "IMPORT" },
        // a second export to the same file replaces it
        if dp.export { ", reusefile => 1" } else { "" }
    );
    if !dp.export && !dp.remap_to.trim().is_empty() {
        plsql.push_str("  DBMS_DATAPUMP.METADATA_REMAP(h, 'REMAP_SCHEMA', :remap_from, :remap_to);\n");
        binds.push(("remap_from".into(), Some(dp.schema.trim().to_uppercase())));
        binds.push(("remap_to".into(), Some(dp.remap_to.trim().to_uppercase())));
    }
    if !dp.export {
        plsql.push_str("  DBMS_DATAPUMP.SET_PARAMETER(h, 'TABLE_EXISTS_ACTION', 'SKIP');\n");
    }
    plsql.push_str("  DBMS_DATAPUMP.START_JOB(h);\n  DBMS_DATAPUMP.DETACH(h);\nEND;");
    (plsql, binds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Col;

    /// Every built-in report runs, as an administrator so privileges do not hide syntax errors.
    #[test]
    #[ignore]
    fn live_builtins() {
        use crate::db::ConnectParams;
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
            (Dialect::Oracle, crate::db::oracle::connect(&p(Dialect::Oracle, 1521, "FREEPDB1", "system", "sysPass1")).unwrap()),
            (Dialect::Postgres, crate::db::pg::connect(&p(Dialect::Postgres, 5433, "admin", "admin", "admin")).unwrap()),
            (Dialect::MySql, crate::db::mysql::connect(&p(Dialect::MySql, 3307, "demo", "root", "admin")).unwrap()),
        ];
        let mut failed = Vec::new();
        for (d, c) in dbs {
            let mut db = c.db;
            for b in BUILTIN {
                if let Some(sql) = b.sql(d)
                    && let Err(e) = db.query(sql, &[])
                {
                    failed.push(format!("{d:?} {}: {}", b.name, e.msg.lines().next().unwrap_or("")));
                }
            }
        }
        // pg_stat_statements and APEX are not installed on the test servers
        failed.retain(|f| !f.contains("pg_stat_statements") && !f.contains("APEX"));
        assert!(failed.is_empty(), "{failed:#?}");
    }

    #[test]
    #[ignore]
    fn live_datapump_export() {
        let p = crate::db::ConnectParams {
            dialect: Some(Dialect::Oracle),
            host: "127.0.0.1".into(),
            port: 1521,
            service: "FREEPDB1".into(),
            user: "system".into(),
            password: "sysPass1".into(),
            ..Default::default()
        };
        let mut db = crate::db::oracle::connect(&p).unwrap().db;
        let dp = DataPump { export: true, dir: "DATA_PUMP_DIR".into(), file: "hematite_test.dmp".into(), schema: "scott".into(), remap_to: String::new() };
        let (plsql, binds) = data_pump_plsql(&dp);
        db.exec(&plsql, &binds, 1).unwrap_or_else(|e| panic!("{}", e.msg));
    }

    #[test]
    fn kill_and_datapump() {
        let c = |n: &str| Col { name: n.into(), ty: String::new(), numeric: false };
        let t = Table { cols: vec![c("SID"), c("SERIAL#"), c("USERNAME")], rows: vec![vec![Some("12".into()), Some("345".into()), Some("X".into())]] };
        assert_eq!(kill_sql(Dialect::Oracle, &t, 0).unwrap(), "ALTER SYSTEM KILL SESSION '12,345' IMMEDIATE");
        let t = Table { cols: vec![c("pid")], rows: vec![vec![Some("1; drop".into())]] };
        assert_eq!(kill_sql(Dialect::Postgres, &t, 0), None, "only numbers go into the statement");
        let (plsql, binds) = data_pump_plsql(&DataPump { export: false, dir: "dp".into(), file: "x.dmp".into(), schema: "scott".into(), remap_to: "demo".into() });
        assert!(plsql.contains("OPEN('IMPORT'") && plsql.contains("REMAP_SCHEMA") && plsql.ends_with("END;"));
        assert_eq!(binds[3].1.as_deref(), Some("IN ('SCOTT')"));
        assert!(BUILTIN.iter().all(|b| b.oracle.is_some() || b.pg.is_some() || b.my.is_some()));
    }
}
