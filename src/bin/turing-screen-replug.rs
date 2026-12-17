//! Power-cycles the Turing screen's USB port (a software replug) and exits.
//!
//! Run by the "turing-screen replug" scheduled task, which `turing-screen replug --install`
//! sets up so that the dashboard can recover a locked-up panel without a UAC prompt. Takes no
//! arguments and has no window. Exit code 0 means the port was cycled; 5 means it was started
//! without administrator rights; 1 is any other failure.

#![windows_subsystem = "windows"]

use turing_screen::replug;

fn main() {
    let code = if !replug::is_elevated() {
        5
    } else {
        match replug::cycle_port() {
            Ok(_) => 0,
            Err(_) => 1,
        }
    };
    std::process::exit(code);
}
