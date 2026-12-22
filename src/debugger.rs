//! PL/SQL debugger on DBMS_DEBUG. A target session runs the call with
//! debugging on; a second session attaches to it, sets breakpoints, steps
//! and reads variables. PL/SQL records cannot be bound from outside, so the
//! control blocks report back through DBMS_OUTPUT as `key=value` lines.

use crate::app::State;
use crate::db::{Db, DbError, ObjKind, ObjRef, R, Session, Task};
use crate::sql;
use crate::theme;
use egui::{RichText, Sense};
use egui_phosphor::bold as icon;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

/// Where execution stopped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stop {
    pub owner: String,
    pub name: String,
    /// DBMS_DEBUG namespace: 1 spec or top-level unit, 2 package body, 3 trigger.
    pub ns: i32,
    pub line: usize,
    pub terminated: bool,
    pub stack: Vec<String>,
    pub watches: Vec<(String, String)>,
}

fn quote(s: &str) -> String {
    sql::literal(s)
}

/// `key=value` lines from DBMS_OUTPUT.
fn parse(lines: &[String]) -> HashMap<String, String> {
    lines.iter().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// Run a control block and read what it printed.
fn block(db: &mut dyn Db, plsql: &str) -> R<HashMap<String, String>> {
    db.take_output()?;
    db.exec(plsql, &[], 1)?;
    Ok(parse(&db.take_output()?))
}

/// Target session, before the call: compile for debugging, start a debug session, arm it.
pub fn prepare_target(db: &mut dyn Db, obj: &ObjRef) -> R<String> {
    let q = sql::qualified(&obj.schema, &obj.name, sql::Dialect::Oracle);
    let compile = match obj.kind {
        ObjKind::Package => format!("ALTER PACKAGE {q} COMPILE DEBUG BODY"),
        ObjKind::Type => format!("ALTER TYPE {q} COMPILE DEBUG BODY"),
        k => format!("ALTER {} {q} COMPILE DEBUG", k.oracle()),
    };
    db.exec(&compile, &[], 1)?;
    db.set_output(true)?;
    // if the debugger disappears (Hematite closed or crashed while paused), the call
    // aborts after 15 minutes instead of holding its locks forever
    db.exec(
        "DECLARE r BINARY_INTEGER; BEGIN r := DBMS_DEBUG.SET_TIMEOUT(900); \
         DBMS_DEBUG.SET_TIMEOUT_BEHAVIOUR(DBMS_DEBUG.abort_on_timeout); END;",
        &[],
        1,
    )?;
    let id = db.query("SELECT DBMS_DEBUG.INITIALIZE() FROM dual", &[])?.text(0, 0).to_string();
    db.exec("BEGIN DBMS_DEBUG.DEBUG_ON(); END;", &[], 1)?;
    Ok(id)
}

/// The call as one block that ends debugging itself: after the debugger
/// detaches, any further PL/SQL in a session still in debug mode (even
/// DEBUG_OFF) would wait for a debugger forever.
pub fn wrap_call(call: &str) -> String {
    let body = call.trim().trim_end_matches('/').trim_end();
    format!("BEGIN\n{body}\nDBMS_DEBUG.DEBUG_OFF;\nEXCEPTION WHEN OTHERS THEN\n  DBMS_DEBUG.DEBUG_OFF;\n  RAISE;\nEND;")
}

/// Control session: attach and wait until the target starts running the call.
pub fn attach(db: &mut dyn Db, id: &str) -> R<Stop> {
    db.set_output(true)?;
    db.exec(&format!("BEGIN DBMS_DEBUG.ATTACH_SESSION({}); END;", quote(id)), &[], 1)?;
    // waits on the target give up instead of hanging the session for an hour
    let kv = block(
        db,
        "DECLARE ri DBMS_DEBUG.RUNTIME_INFO; r BINARY_INTEGER;\n\
         BEGIN\n  r := DBMS_DEBUG.SET_TIMEOUT(60);\n  r := DBMS_DEBUG.SYNCHRONIZE(ri, DBMS_DEBUG.info_getLineInfo);\n\
         \x20 DBMS_OUTPUT.PUT_LINE('ret=' || r);\n  DBMS_OUTPUT.PUT_LINE('line=' || ri.line#);\n  DBMS_OUTPUT.PUT_LINE('name=' || ri.program.name);\nEND;",
    )?;
    if kv.get("ret").map(String::as_str) != Some("0") {
        return Err(DbError::new(format!("The target did not start (DBMS_DEBUG status {}).", kv.get("ret").cloned().unwrap_or_default())));
    }
    Ok(Stop::default())
}

/// Breakpoint at `line` of a unit; returns the breakpoint number.
pub fn set_breakpoint(db: &mut dyn Db, owner: &str, name: &str, ns: i32, line: usize) -> R<i64> {
    let kv = block(
        db,
        &format!(
            "DECLARE pi DBMS_DEBUG.PROGRAM_INFO; bp BINARY_INTEGER; r BINARY_INTEGER;\n\
             BEGIN\n  pi.namespace := {ns}; pi.name := {}; pi.owner := {}; pi.dblink := NULL; pi.entrypointname := NULL;\n\
             \x20 r := DBMS_DEBUG.SET_BREAKPOINT(pi, {line}, bp);\n  DBMS_OUTPUT.PUT_LINE('ret=' || r);\n  DBMS_OUTPUT.PUT_LINE('bp=' || bp);\nEND;",
            quote(name),
            quote(owner)
        ),
    )?;
    match kv.get("ret").map(String::as_str) {
        Some("0") => Ok(kv.get("bp").and_then(|b| b.parse().ok()).unwrap_or(0)),
        r => Err(DbError::new(format!("No breakpoint at line {line} (DBMS_DEBUG status {}): it needs a statement on that line.", r.unwrap_or("?")))),
    }
}

pub fn delete_breakpoint(db: &mut dyn Db, number: i64) -> R<()> {
    db.exec(&format!("DECLARE r BINARY_INTEGER;\nBEGIN\n  r := DBMS_DEBUG.DELETE_BREAKPOINT({number});\nEND;"), &[], 1).map(|_| ())
}

/// (owner, name, namespace) of a unit.
type Unit = (String, String, i32);

/// How to continue.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Go {
    Run,
    Over,
    Into,
    Out,
    Abort,
}

impl Go {
    fn flags(self) -> &'static str {
        match self {
            Go::Run => "0",
            Go::Over => "DBMS_DEBUG.break_next_line",
            Go::Into => "DBMS_DEBUG.break_any_call",
            Go::Out => "DBMS_DEBUG.break_any_return",
            Go::Abort => "DBMS_DEBUG.abort_execution",
        }
    }
}

/// PL/SQL that prints `w<i>=<value>` for each watched variable in the paused frame.
fn watch_lines(watches: &[String]) -> String {
    watches
        .iter()
        .enumerate()
        .map(|(i, w)| {
            format!(
                "    r := DBMS_DEBUG.GET_VALUE({}, 0, v, NULL);\n    DBMS_OUTPUT.PUT_LINE('w{i}=' || CASE r WHEN 0 THEN v ELSE '<not available>' END);\n",
                quote(&w.to_uppercase())
            )
        })
        .collect()
}

/// The watched values where the target is paused now, without stepping.
pub fn peek(db: &mut dyn Db, watches: &[String]) -> R<Vec<(String, String)>> {
    let kv = block(db, &format!("DECLARE r BINARY_INTEGER; v VARCHAR2(4000);\nBEGIN\n{}END;", watch_lines(watches)))?;
    Ok(watches.iter().enumerate().map(|(i, w)| (w.clone(), kv.get(&format!("w{i}")).cloned().unwrap_or_default())).collect())
}

/// Continue, then report where it stopped, the call stack and the watched values.
pub fn go(db: &mut dyn Db, how: Go, watches: &[String]) -> R<Stop> {
    let mut plsql = format!(
        "DECLARE ri DBMS_DEBUG.RUNTIME_INFO; r BINARY_INTEGER; bt DBMS_DEBUG.BACKTRACE_TABLE; i BINARY_INTEGER; s VARCHAR2(32767); v VARCHAR2(4000);\n\
         BEGIN\n  r := DBMS_DEBUG.CONTINUE(ri, {}, DBMS_DEBUG.info_getLineInfo + DBMS_DEBUG.info_getStackDepth);\n\
         \x20 DBMS_OUTPUT.PUT_LINE('ret=' || r);\n  DBMS_OUTPUT.PUT_LINE('line=' || ri.line#);\n\
         \x20 DBMS_OUTPUT.PUT_LINE('owner=' || ri.program.owner);\n  DBMS_OUTPUT.PUT_LINE('name=' || ri.program.name);\n\
         \x20 DBMS_OUTPUT.PUT_LINE('ns=' || ri.program.namespace);\n  DBMS_OUTPUT.PUT_LINE('terminated=' || ri.terminated);\n\
         \x20 IF NVL(ri.terminated, 0) = 0 THEN\n    DBMS_DEBUG.PRINT_BACKTRACE(bt);\n    i := bt.LAST;\n    WHILE i IS NOT NULL LOOP\n\
         \x20     s := s || NVL2(bt(i).name, bt(i).owner || '.' || bt(i).name, 'anonymous block') || CASE WHEN bt(i).line# > 0 THEN ' line ' || bt(i).line# END || CHR(31);\n\
         \x20     i := bt.PRIOR(i);\n    END LOOP;\n    DBMS_OUTPUT.PUT_LINE('stack=' || s);\n",
        how.flags()
    );
    plsql.push_str(&watch_lines(watches));
    plsql.push_str("  END IF;\nEND;");
    let kv = block(db, &plsql)?;
    let get = |k: &str| kv.get(k).cloned().unwrap_or_default();
    // 0 is success; error_timeout and the like mean the target is gone
    if get("ret") != "0" && how != Go::Abort {
        return Err(DbError::new(format!("DBMS_DEBUG.CONTINUE returned status {}.", get("ret"))));
    }
    Ok(Stop {
        owner: get("owner"),
        name: get("name"),
        ns: get("ns").parse().unwrap_or(0),
        line: get("line").parse().unwrap_or(0),
        terminated: get("terminated") == "1" || how == Go::Abort,
        // frames are joined with the unit separator: source text can hold '|' ("||")
        stack: get("stack").split('\u{1f}').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        watches: watches.iter().enumerate().map(|(i, w)| (w.clone(), get(&format!("w{i}")))).collect(),
    })
}

pub fn detach(db: &mut dyn Db) {
    let _ = db.exec("BEGIN DBMS_DEBUG.DETACH_SESSION; END;", &[], 1);
}

/// Source lines of the unit execution stopped in.
fn source(db: &mut dyn Db, owner: &str, name: &str, ns: i32) -> R<Vec<String>> {
    let ty = match ns {
        2 => "('PACKAGE BODY', 'TYPE BODY')",
        3 => "('TRIGGER')",
        _ => "('PROCEDURE', 'FUNCTION', 'PACKAGE', 'TYPE')",
    };
    let t = db.query(&format!("SELECT text FROM all_source WHERE owner = :1 AND name = :2 AND type IN {ty} ORDER BY line"), &[owner, name])?;
    Ok(t.first_col().into_iter().map(|l| l.trim_end_matches('\n').to_string()).collect())
}

fn default_call(obj: &ObjRef) -> String {
    let q = sql::qualified(&obj.schema, &obj.name, sql::Dialect::Oracle);
    match obj.kind {
        ObjKind::Function => format!("DECLARE\n  r VARCHAR2(4000);\nBEGIN\n  r := {q}(/* arguments */);\n  DBMS_OUTPUT.PUT_LINE(r);\nEND;"),
        ObjKind::Package => format!("BEGIN\n  {q}.procedure_name(/* arguments */);\nEND;"),
        _ => format!("BEGIN\n  {q}(/* arguments */);\nEND;"),
    }
}

pub struct DebugView {
    pub id: u64,
    pub conn: String,
    pub obj: ObjRef,
    call: String,
    /// Unit shown and its lines.
    unit: Unit,
    lines: Vec<String>,
    breakpoints: BTreeSet<(Unit, usize)>,
    /// Numbers the server gave the breakpoints of this run.
    numbers: Arc<Mutex<HashMap<(Unit, usize), i64>>>,
    watches: Vec<String>,
    new_watch: String,
    stop: Option<Stop>,
    target: Option<Session>,
    control: Option<Session>,
    connecting: Option<(Task<Session>, Task<Session>)>,
    /// Connections that finished while the other was still opening.
    opened: (Option<crate::db::R<Session>>, Option<crate::db::R<Session>>),
    step: Option<Task<Stop>>,
    /// The call on the target; an error here ends the run.
    call_task: Option<Task<()>>,
    run: Option<Task<Vec<String>>>,
    load: Option<Task<Vec<String>>>,
    output: Vec<String>,
    error: Option<String>,
    scroll_to: Option<usize>,
}

impl DebugView {
    pub fn new(conn: String, obj: ObjRef) -> DebugView {
        let ns = if obj.kind.has_body() { 2 } else if obj.kind == ObjKind::Trigger { 3 } else { 1 };
        DebugView {
            id: crate::app::next_id(),
            call: default_call(&obj),
            unit: (obj.schema.clone(), obj.name.clone(), ns),
            conn,
            obj,
            lines: Vec::new(),
            breakpoints: BTreeSet::new(),
            numbers: Default::default(),
            watches: Vec::new(),
            new_watch: String::new(),
            stop: None,
            target: None,
            control: None,
            connecting: None,
            opened: (None, None),
            step: None,
            call_task: None,
            run: None,
            load: None,
            output: Vec::new(),
            error: None,
            scroll_to: None,
        }
    }

    fn running(&self) -> bool {
        self.control.is_some() || self.connecting.is_some()
    }

    fn load_unit(&mut self, st: &mut State) {
        let (o, n, ns) = self.unit.clone();
        let ctx = st.ctx.clone();
        let session = self.control.as_ref().or(st.conns.get(&self.conn).and_then(|l| l.meta.as_ref())).or(st.main(&self.conn));
        if let Some(s) = session {
            self.load = Some(s.run(&ctx, move |db| source(db, &o, &n, ns)));
        }
    }

    fn start(&mut self, st: &mut State) {
        let Some(p) = st.params(&self.conn) else { return };
        if st.main(&self.conn).is_none() {
            st.connect(&self.conn);
            self.error = Some("Connecting; press Start again.".into());
            return;
        }
        self.error = None;
        self.output.clear();
        self.stop = None;
        self.connecting = Some((Session::connect(p.clone(), st.ctx.clone()), Session::connect(p, st.ctx.clone())));
    }

    fn command(&mut self, how: Go, st: &State) {
        let Some(c) = &self.control else { return };
        let watches = self.watches.clone();
        self.step = Some(c.run(&st.ctx, move |db| go(db, how, &watches)));
    }

    /// A watch added while paused gets its value now, not at the next step.
    fn refresh_watches(&mut self, st: &State) {
        let (Some(c), Some(stop), None) = (&self.control, &self.stop, &self.step) else { return };
        if stop.terminated {
            return;
        }
        let (mut stop, watches) = (stop.clone(), self.watches.clone());
        self.step = Some(c.run(&st.ctx, move |db| {
            stop.watches = peek(db, &watches)?;
            Ok(stop)
        }));
    }

    fn poll(&mut self, st: &mut State) {
        let ctx = st.ctx.clone();
        if let Some((a, b)) = self.connecting.as_mut() {
            if self.opened.0.is_none() {
                self.opened.0 = a.poll();
            }
            if self.opened.1.is_none() {
                self.opened.1 = b.poll();
            }
        }
        if self.opened.0.is_some() && self.opened.1.is_some() {
            self.connecting = None;
            let (ra, rb) = (self.opened.0.take().unwrap(), self.opened.1.take().unwrap());
            match (ra, rb) {
                (Ok(target), Ok(control)) => {
                    let obj = self.obj.clone();
                    let call = self.call.clone();
                    // the target: arm, then run the call (it blocks while we debug)
                    let (tx, rx) = std::sync::mpsc::channel::<R<String>>();
                    self.call_task = Some(target.run(&ctx, move |db| {
                        let id = prepare_target(db, &obj);
                        let ok = id.is_ok();
                        let _ = tx.send(id);
                        if ok {
                            db.exec(&wrap_call(&call), &[], 1)?;
                        }
                        Ok(())
                    }));
                    self.run = Some(target.run(&ctx, |db| db.take_output()));
                    let bps = self.breakpoints.clone();
                    self.numbers = Default::default();
                    let numbers = self.numbers.clone();
                    let watches = self.watches.clone();
                    // the control session: attach, breakpoints, run to the first one
                    self.step = Some(control.run(&ctx, move |db| {
                        let id = rx.recv().map_err(|_| DbError::new("The target session ended."))??;
                        attach(db, &id)?;
                        for (unit, line) in bps {
                            let number = set_breakpoint(db, &unit.0, &unit.1, unit.2, line)?;
                            numbers.lock().unwrap().insert((unit, line), number);
                        }
                        go(db, Go::Run, &watches)
                    }));
                    self.target = Some(target);
                    self.control = Some(control);
                }
                (Err(e), _) | (_, Err(e)) => self.error = Some(e.msg),
            }
        }
        if let Some(r) = self.step.as_mut().and_then(|t| t.poll()) {
            self.step = None;
            match r {
                Ok(stop) => {
                    if stop.terminated {
                        if let Some(c) = self.control.take() {
                            c.run(&ctx, |db| {
                                detach(db);
                                Ok(())
                            });
                        }
                    } else if (stop.owner.clone(), stop.name.clone(), stop.ns) != self.unit {
                        self.unit = (stop.owner.clone(), stop.name.clone(), stop.ns);
                        self.load_unit(st);
                    }
                    self.scroll_to = Some(stop.line);
                    self.stop = Some(stop);
                }
                Err(e) => {
                    // the call's own error, when there is one, says more than the cancelled wait
                    if self.error.is_none() {
                        self.error = Some(e.msg);
                    }
                    if let Some(c) = self.control.take() {
                        c.run(&ctx, |db| {
                            detach(db);
                            Ok(())
                        });
                    }
                }
            }
        }
        if let Some(r) = self.call_task.as_mut().and_then(|t| t.poll()) {
            self.call_task = None;
            if let Err(e) = r {
                // the call never reached the debugger (a typo, a missing grant): stop waiting for it
                self.error = Some(e.msg);
                if let Some(c) = &self.control
                    && self.stop.is_none()
                {
                    c.cancel();
                }
            }
        }
        if let Some(r) = self.run.as_mut().and_then(|t| t.poll()) {
            self.run = None;
            match r {
                Ok(out) => self.output = out,
                Err(e) => self.output = vec![e.msg],
            }
            self.target = None;
        }
        if let Some(r) = self.load.as_mut().and_then(|t| t.poll()) {
            self.load = None;
            match r {
                Ok(l) => self.lines = l,
                Err(e) => self.error = Some(e.msg),
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if self.lines.is_empty() && self.load.is_none() && self.error.is_none() {
            self.load_unit(st);
        }
        self.poll(st);
        let p = theme::of(ui);
        let paused = self.control.is_some() && self.step.is_none() && self.stop.as_ref().is_some_and(|s| !s.terminated);
        let mut cmd = None;
        egui::Frame::new().inner_margin(egui::Margin::symmetric(theme::CONTENT_PAD, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                if !self.running() {
                    if ui.add(egui::Button::new(RichText::new(format!("{}  Start", icon::BUG)).color(p.on_accent)).fill(p.accent)).clicked() {
                        self.start(st);
                    }
                } else {
                    for (label, how, tip) in [
                        (format!("{}  Continue", icon::PLAY), Go::Run, "Run to the next breakpoint (F5)"),
                        (format!("{}  Over", icon::ARROW_BEND_DOWN_RIGHT), Go::Over, "Step over (F10)"),
                        (format!("{}  Into", icon::ARROW_DOWN), Go::Into, "Step into (F11)"),
                        (format!("{}  Out", icon::ARROW_UP), Go::Out, "Step out (Shift+F11)"),
                        (format!("{}  Stop", icon::STOP), Go::Abort, "Abort the call"),
                    ] {
                        if ui.add_enabled(paused, egui::Button::new(label)).on_hover_text(tip).clicked() {
                            cmd = Some(how);
                        }
                    }
                }
                if self.step.is_some() || self.connecting.is_some() {
                    theme::spinner(ui);
                }
                let status = match &self.stop {
                    Some(s) if s.terminated => "Finished".to_string(),
                    Some(s) => format!("Stopped at {}.{} line {}", s.owner, s.name, s.line),
                    None if self.running() => "Waiting for the call to start…".into(),
                    None => "Click line numbers to set breakpoints, edit the call on the right, then Start.".into(),
                };
                ui.label(RichText::new(status).color(p.muted));
            });
            if let Some(e) = &self.error {
                ui.colored_label(p.err, e);
            }
        });
        // the keys of VS Code's debugger; the worksheet meanings of F5/F10/F11 apply only in worksheets
        if paused && st.active == Some(self.id) {
            let key = |m, k| ui.input_mut(|i| i.consume_key(m, k));
            use egui::{Key, Modifiers};
            if key(Modifiers::NONE, Key::F5) {
                cmd = Some(Go::Run);
            } else if key(Modifiers::NONE, Key::F10) {
                cmd = Some(Go::Over);
            } else if key(Modifiers::SHIFT, Key::F11) {
                cmd = Some(Go::Out);
            } else if key(Modifiers::NONE, Key::F11) {
                cmd = Some(Go::Into);
            }
        }
        if let Some(how) = cmd {
            self.command(how, st);
        }
        ui.separator();
        let current = self.stop.as_ref().filter(|s| !s.terminated && (s.owner.clone(), s.name.clone(), s.ns) == self.unit).map(|s| s.line);
        let font = egui::FontId::monospace(st.store.settings.editor_font - 1.0);
        let row_h = font.size * 1.5;
        let mut toggle = None;
        let pad = egui::Margin { left: theme::CONTENT_PAD, right: theme::CONTENT_PAD, top: 0, bottom: theme::CONTENT_PAD };
        egui::Frame::new().inner_margin(pad).show(ui, |ui| ui.columns(2, |cols| {
            let ui = &mut cols[0];
            ui.label(RichText::new(format!("{}.{}", self.unit.0, self.unit.1)).font(crate::theme::semibold(13.0)).strong());
            let scroll = egui::ScrollArea::both().id_salt(("dbg_src", self.id)).auto_shrink([false, false]);
            // rows as wide as the longest line, so long lines scroll instead of being cut off
            let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
            let longest = self.lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f32;
            let breaks: BTreeSet<usize> = self.breakpoints.iter().filter(|b| b.0 == self.unit).map(|b| b.1).collect();
            scroll.show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let row_w = ui.available_width().max(60.0 + longest * char_w + 16.0);
                for (i, text) in self.lines.iter().enumerate() {
                    let line = i + 1;
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(row_w, row_h), Sense::click());
                    if current == Some(line) {
                        ui.painter().rect_filled(rect, 3.0, p.cell_sel);
                        if self.scroll_to == Some(line) {
                            // only the gutter end: scrolling to the whole wide row moves sideways
                            ui.scroll_to_rect(egui::Rect::from_min_size(rect.min, egui::vec2(60.0, row_h)), Some(egui::Align::Center));
                            self.scroll_to = None;
                        }
                    }
                    let gutter = egui::Rect::from_min_size(rect.min, egui::vec2(52.0, row_h));
                    if breaks.contains(&line) {
                        ui.painter().circle_filled(gutter.left_center() + egui::vec2(10.0, 0.0), 5.0, p.err);
                    }
                    ui.painter().text(gutter.right_center() - egui::vec2(8.0, 0.0), egui::Align2::RIGHT_CENTER, line.to_string(), font.clone(), p.muted);
                    ui.painter().text(rect.left_center() + egui::vec2(60.0, 0.0), egui::Align2::LEFT_CENTER, text, font.clone(), ui.visuals().text_color());
                    if resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| gutter.contains(q)) {
                        toggle = Some(line);
                    }
                }
            });
            let ui = &mut cols[1];
            ui.label(RichText::new("Call").font(crate::theme::semibold(13.0)).strong());
            ui.add_enabled(!self.running(), egui::TextEdit::multiline(&mut self.call).code_editor().desired_rows(5).desired_width(f32::INFINITY));
            ui.add_space(6.0);
            ui.label(RichText::new("Watches").font(crate::theme::semibold(13.0)).strong());
            let values: HashMap<String, String> = self.stop.as_ref().map(|s| s.watches.iter().cloned().collect()).unwrap_or_default();
            let mut remove = None;
            for (i, w) in self.watches.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button(icon::X).on_hover_text("Remove watch").clicked() {
                        remove = Some(i);
                    }
                    ui.label(RichText::new(w).monospace());
                    ui.label(RichText::new(values.get(w).cloned().unwrap_or_default()).monospace().color(p.accent));
                });
            }
            if let Some(i) = remove {
                self.watches.remove(i);
            }
            let mut added = false;
            ui.horizontal(|ui| {
                let r = ui.add(crate::theme::line_edit(&mut self.new_watch)
                        // stable id: each added row moves the field, and a position-based id would hand focus to the row's remove button
                        .id(egui::Id::unique(("debug-new-watch", &self.obj.schema, &self.obj.name)))
                        .hint_text("variable name")
                        .desired_width(180.0));
                if (ui.button("Add").clicked() || theme::submitted(ui, &r)) && !self.new_watch.trim().is_empty() {
                    self.watches.push(self.new_watch.trim().to_string());
                    self.new_watch.clear();
                    added = true;
                    // ready for the next name
                    r.request_focus();
                }
            });
            if added {
                self.refresh_watches(st);
            }
            ui.add_space(6.0);
            ui.label(RichText::new("Call stack").font(crate::theme::semibold(13.0)).strong());
            for f in self.stop.iter().flat_map(|s| s.stack.iter()) {
                ui.label(RichText::new(f).monospace());
            }
            if !self.output.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new("Output").font(crate::theme::semibold(13.0)).strong());
                for l in &self.output {
                    ui.label(RichText::new(l).monospace());
                }
            }
        }));
        if let Some(line) = toggle {
            let at = (self.unit.clone(), line);
            let removed = self.breakpoints.remove(&at);
            if !removed {
                self.breakpoints.insert(at.clone());
            }
            // while paused, the change goes in at once
            if paused && let Some(c) = &self.control {
                let numbers = self.numbers.clone();
                let t = c.run(&st.ctx, move |db| {
                    if removed {
                        let number = numbers.lock().unwrap().remove(&at);
                        return number.map_or(Ok(()), |n| delete_breakpoint(db, n));
                    }
                    let number = set_breakpoint(db, &at.0.0, &at.0.1, at.0.2, line)?;
                    numbers.lock().unwrap().insert(at, number);
                    Ok(())
                });
                drop(t);
            }
        }
    }
}

impl Drop for DebugView {
    /// Closing the tab while paused ends the call, so the target session
    /// does not wait (and hold locks) for a debugger that is gone.
    fn drop(&mut self) {
        if let Some(c) = self.control.take() {
            let ctx = egui::Context::default();
            c.run(&ctx, |db| {
                let _ = go(db, Go::Abort, &[]);
                detach(db);
                Ok(())
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_parsing() {
        let kv = parse(&["ret=0".into(), "stack=DEMO.P line 4 a || b\u{1f}anonymous block line 1".into(), "noise".into()]);
        assert_eq!(kv["ret"], "0");
        assert_eq!(kv["stack"].split('\u{1f}').count(), 2);
    }

    /// Break in PAYROLL.RAISE_SALARY, read a parameter, step, run to the end.
    #[test]
    #[ignore]
    fn live_debug_session() {
        let p = crate::db::ConnectParams {
            dialect: Some(sql::Dialect::Oracle),
            host: "127.0.0.1".into(),
            port: 1521,
            service: "FREEPDB1".into(),
            user: "demo".into(),
            password: "demo".into(),
            ..Default::default()
        };
        let obj = ObjRef { kind: ObjKind::Package, schema: "DEMO".into(), name: "PAYROLL".into() };
        let mut target = crate::db::connect(&p).unwrap().db;
        let mut control = crate::db::connect(&p).unwrap().db;
        let id = prepare_target(target.as_mut(), &obj).unwrap();
        let runner = std::thread::spawn(move || {
            let r = target.exec(&wrap_call("BEGIN payroll.raise_salary(7369, 10); ROLLBACK; END;\n/"), &[], 1).map(|_| ());
            // debug mode is off again: ordinary PL/SQL runs without a debugger
            r.and_then(|_| target.exec("BEGIN NULL; END;", &[], 1).map(|_| ())).map_err(|e| e.msg)
        });
        attach(control.as_mut(), &id).unwrap();
        // the UPDATE in the package body
        let src = source(control.as_mut(), "DEMO", "PAYROLL", 2).unwrap();
        let line = src.iter().position(|l| l.to_lowercase().contains("update emp")).unwrap() + 1;
        set_breakpoint(control.as_mut(), "DEMO", "PAYROLL", 2, line).unwrap();
        let stop = go(control.as_mut(), Go::Run, &["p_pct".into(), "p_empno".into()]).unwrap();
        assert_eq!((stop.name.as_str(), stop.line, stop.terminated), ("PAYROLL", line, false), "{stop:?}");
        assert_eq!(stop.watches, [("p_pct".to_string(), "10".to_string()), ("p_empno".to_string(), "7369".to_string())]);
        assert!(stop.stack[0].starts_with("DEMO.PAYROLL line "), "{:?}", stop.stack);
        assert_eq!(peek(control.as_mut(), &["p_pct".into()]).unwrap(), [("p_pct".to_string(), "10".to_string())]);
        let next = go(control.as_mut(), Go::Over, &[]).unwrap();
        assert_eq!(next.line, line + 1, "{next:?}");
        let end = go(control.as_mut(), Go::Run, &[]).unwrap();
        assert!(end.terminated, "{end:?}");
        detach(control.as_mut());
        runner.join().unwrap().unwrap();
    }
}
