// release builds on Windows open no console window; `hematite mcp` still talks over the pipes its client gives it
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod chart;
mod console;
mod copy;
mod db;
mod debugger;
mod ddl;
mod diagram;
mod diff;
mod editor;
mod export;
mod ghost;
mod git;
mod grid;
mod import;
mod mcp;
mod notebook;
mod objview;
mod pdf;
mod reports;
mod snippets;
mod sql;
mod store;
mod theme;
mod tree;
mod update;
mod utplsql;
mod worksheet;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Instant Client's libraries find each other only through the loader path,
/// so start once more with it set when the client lives in a private folder.
/// macOS and Windows need nothing: ODPI-C loads the client from `lib_dir` there.
#[cfg(not(target_os = "linux"))]
fn ensure_oracle_lib_path() {}

#[cfg(target_os = "linux")]
fn ensure_oracle_lib_path() {
    let Some(dir) = store::instant_client_dir() else { return };
    let current = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
    if current.split(':').any(|p| std::path::Path::new(p) == dir) || std::env::var_os("HEMATITE_REEXEC").is_some() {
        return;
    }
    let path = if current.is_empty() { dir.display().to_string() } else { format!("{}:{current}", dir.display()) };
    if let Ok(exe) = std::env::current_exe() {
        let err = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env("LD_LIBRARY_PATH", path)
            .env("HEMATITE_REEXEC", "1")
            .exec();
        eprintln!("hematite: could not restart with the Oracle client path: {err}");
    }
}

/// Replace this process with a fresh one (after installing Instant Client).
#[cfg(windows)]
pub fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        match std::process::Command::new(exe).args(std::env::args_os().skip(1)).spawn() {
            Ok(_) => std::process::exit(0),
            Err(e) => eprintln!("hematite: restart failed: {e}"),
        }
    }
}

/// Replace this process with a fresh one (after installing Instant Client).
#[cfg(unix)]
pub fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).env_remove("HEMATITE_REEXEC").exec();
        eprintln!("hematite: restart failed: {err}");
    }
}

fn main() -> eframe::Result {
    ensure_oracle_lib_path();
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        mcp::run();
        return Ok(());
    }
    let viewport = egui::ViewportBuilder::default()
        .with_title("Hematite")
        .with_app_id("hematite")
        .with_inner_size([1360.0, 860.0])
        .with_min_inner_size([720.0, 480.0])
        .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/hematite-256.png")).unwrap_or_default());
    // the top bar is the title bar: macOS keeps its traffic lights over it,
    // elsewhere the window is undecorated (GNOME draws no title bar for Wayland apps)
    let viewport = if cfg!(target_os = "macos") {
        viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false)
    } else {
        viewport.with_decorations(false)
    };
    let options = eframe::NativeOptions {
        viewport,
        persist_window: true,
        ..Default::default()
    };
    eframe::run_native("Hematite", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
