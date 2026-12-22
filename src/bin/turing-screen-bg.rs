//! The dashboard without a console window, for starting at logon.
//!
//! Takes the same options as `turing-screen run`. Logs to `turing-screen-bg.log` next to the
//! executable. On logoff or shutdown it finishes the bitmap in flight and applies the exit
//! action (the screen off, by default). It does the same before the PC sleeps, and draws again
//! once somebody is back at the PC.

#![windows_subsystem = "windows"]

use clap::Parser;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use turing_screen::cli::RunArgs;
use turing_screen::{app, shutdown};

#[derive(Parser)]
#[command(name = "turing-screen-bg", version, about = "Turing Smart Screen dashboard without a console window")]
struct Cli {
    /// Serial port of the screen, e.g. COM3. Found by its USB ID when omitted.
    #[arg(long)]
    port: Option<String>,
    #[command(flatten)]
    run: RunArgs,
}

static LOG: Mutex<Option<File>> = Mutex::new(None);

fn log(msg: &str) {
    let t = turing_screen::sensors::win::local_time();
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {msg}\n",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    );
    if let Some(f) = LOG.lock().unwrap().as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
}

fn log_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("turing-screen-bg.log")))
        .unwrap_or_else(|| std::env::temp_dir().join("turing-screen-bg.log"))
}

fn main() {
    let path = log_path();
    let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024);
    let file = OpenOptions::new().create(true).append(!too_big).write(true).truncate(too_big).open(&path);
    *LOG.lock().unwrap() = file.ok();

    if !shutdown::single_instance(app::DASHBOARD_LOCK) {
        log("Another dashboard is already running; exiting.");
        return;
    }
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            log(&format!("Bad arguments: {e}"));
            return;
        }
    };
    let opts = cli.run.options(cli.port);
    let worker = std::thread::spawn(move || {
        let result = app::run_dashboard(&opts, shutdown::quit_flag(), &mut |m| log(m));
        if let Err(e) = &result {
            log(&format!("Error: {e:#}"));
        }
        shutdown::mark_done();
    });
    shutdown::run_session_listener();
    shutdown::request_quit();
    let _ = worker.join();
    log("Exited.");
}
