//! Reads the CPU temperature for the dashboard until the dashboard ends.
//!
//! Run with administrator rights by the "turing-screen CPU temperature" scheduled task, which
//! `turing-screen cpu-temp --install` sets up. Takes no arguments and has no window. Exit code
//! 0 means that the dashboard ended, 1 that the temperature cannot be read.

#![windows_subsystem = "windows"]

fn main() {
    std::process::exit(i32::from(turing_screen::cputemp::serve().is_err()));
}
