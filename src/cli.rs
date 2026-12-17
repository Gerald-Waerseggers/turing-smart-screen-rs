//! Command-line options shared by `turing-screen run` and the windowless `turing-screen-bg`.

use crate::app::RunOptions;
use crate::diff::DiffConfig;
use crate::link::ExitAction;
use crate::protocol::Orientation;
use clap::{Args, Parser};

pub fn parse_orientation(s: &str) -> Result<Orientation, String> {
    Orientation::parse(s)
        .ok_or_else(|| format!("unknown orientation '{s}' (portrait, reverse-portrait, landscape, reverse-landscape)"))
}

/// Options of the system-monitor dashboard.
#[derive(Args, Clone, Debug)]
pub struct RunArgs {
    /// Frames rendered per second. Frames the panel cannot take in time are skipped.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=60))]
    pub fps: u32,
    /// Backlight brightness in percent.
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub brightness: u8,
    /// portrait, or reverse-portrait for a panel mounted upside down.
    #[arg(long, default_value = "portrait", value_parser = parse_orientation)]
    pub orientation: Orientation,
    /// Sensor sampling period in milliseconds.
    #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u64).range(100..=10_000))]
    pub sample_ms: u64,
    /// What to do with the backlight when the dashboard stops: keep, dim or off.
    #[arg(long, value_enum, default_value_t = ExitAction::Dim)]
    pub on_exit: ExitAction,
    /// Print link statistics every 5 seconds.
    #[arg(long)]
    pub stats: bool,
    /// Tile size of the change detector, in pixels.
    #[arg(long, default_value_t = DiffConfig::default().tile, value_parser = clap::value_parser!(u16).range(2..=64))]
    pub tile: u16,
    /// Cost of one extra blit command in bytes, used to decide when to merge rectangles.
    #[arg(long, default_value_t = DiffConfig::default().command_cost)]
    pub command_cost: u32,
    /// Grid that updated rectangles are snapped to, in pixels.
    #[arg(long, default_value_t = DiffConfig::default().align, value_parser = clap::value_parser!(u16).range(1..=16))]
    pub align: u16,
    /// Stop after this many seconds (0 runs until stopped).
    #[arg(long, default_value_t = 0)]
    pub seconds: u64,
    /// Minimum gap between two USB writes, in milliseconds. The vendor app's pace is 1 ms;
    /// sending back to back (0) locked the panel's firmware up.
    #[arg(long, default_value_t = 1.0)]
    pub gap_ms: f64,
    /// Smallest bitmap sent, in pixels; smaller changes are widened.
    #[arg(long, default_value_t = DiffConfig::default().min_pixels)]
    pub min_pixels: u32,
    /// Rest after each bitmap before the next command, in milliseconds.
    #[arg(long, default_value_t = 0.0)]
    pub settle_ms: f64,
    /// Most updates sent per second (0 = as fast as the panel takes them).
    #[arg(long, default_value_t = 0.0)]
    pub max_rate: f64,
    /// Do not power-cycle the panel's USB port when it locks up (see `turing-screen replug`).
    #[arg(long)]
    pub no_replug: bool,
}

impl Default for RunArgs {
    fn default() -> Self {
        #[derive(Parser)]
        struct Defaults {
            #[command(flatten)]
            run: RunArgs,
        }
        Defaults::parse_from(["turing-screen"]).run
    }
}

impl RunArgs {
    pub fn options(&self, port: Option<String>) -> RunOptions {
        RunOptions {
            port,
            fps: self.fps,
            brightness: self.brightness,
            orientation: self.orientation,
            sample_ms: self.sample_ms,
            on_exit: self.on_exit,
            stats: self.stats,
            diff: DiffConfig {
                tile: self.tile,
                command_cost: self.command_cost,
                align: self.align,
                min_pixels: self.min_pixels,
            },
            seconds: self.seconds,
            pace: std::time::Duration::from_secs_f64(self.gap_ms.clamp(0.0, 100.0) / 1000.0),
            settle: std::time::Duration::from_secs_f64(self.settle_ms.clamp(0.0, 1000.0) / 1000.0),
            max_rate: self.max_rate.clamp(0.0, 60.0),
            replug: !self.no_replug,
        }
    }
}
