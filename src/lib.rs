//! Driver and system monitor for the Turing Smart Screen 3.5" (USB `1A86:5722`).
//!
//! * [`protocol`] - the reverse-engineered wire format (see `docs/PROTOCOL.md`).
//! * [`device`] - serial transport, commands and recovery.
//! * [`diff`] - dirty-rectangle engine that keeps traffic within the panel's ~128 KB/s.
//! * [`link`] - background sender that always transmits the newest frame.
//! * [`replug`] - software replug (USB port power-cycle) for a locked-up panel.
//! * [`cputemp`] - the CPU temperature, through a helper with administrator rights.
//! * [`signalrgb`] - tells whether SignalRGB is running, because it freezes the screen.
//! * [`canvas`], [`dashboard`], [`theme`], [`sensors`] - the system-monitor UI.
//! * [`settings`] - the settings file shared with the settings window.
//! * [`tools`] - the screen tools behind the command line, shared with the settings window.
//! * [`shutdown`] - clean exit on Ctrl+C, console close, logoff and shutdown.

pub mod app;
pub mod canvas;
pub mod cli;
pub mod cputemp;
pub mod dashboard;
pub mod device;
pub mod diff;
pub mod frame;
pub mod link;
pub mod protocol;
pub mod replug;
pub mod sensors;
pub mod settings;
pub mod signalrgb;
pub mod shutdown;
pub mod theme;
pub mod tools;
