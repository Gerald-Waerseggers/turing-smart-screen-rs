//! Command-line options shared by `turing-screen run` and the windowless `turing-screen-bg`.

use crate::app::RunOptions;
use crate::dashboard;
use crate::diff::DiffConfig;
use crate::link::ExitAction;
use crate::protocol::Orientation;
use crate::settings::{self, Pinned, Settings};
use crate::theme;
use clap::builder::PossibleValuesParser;
use clap::{Args, Parser};
use std::path::PathBuf;

pub fn parse_orientation(s: &str) -> Result<Orientation, String> {
    Orientation::parse(s)
        .ok_or_else(|| format!("unknown orientation '{s}' (portrait, reverse-portrait, landscape, reverse-landscape)"))
}

/// Theme names, for `--theme` and its help.
pub fn theme_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(theme::THEMES.iter().map(|t| t.name))
}

/// Design names, for `--design` and its help.
pub fn design_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(dashboard::DESIGNS.iter().map(|d| d.name))
}

/// Options of the system-monitor dashboard.
///
/// The first eight come from the settings file (see `turing-screen-settings`) when not given,
/// and the dashboard applies the file's later changes while it runs. Given here, they stay.
#[derive(Args, Clone, Debug)]
pub struct RunArgs {
    /// Dashboard design [default: from the settings file, else classic].
    #[arg(long, ignore_case = true, value_parser = design_parser())]
    pub design: Option<String>,
    /// Color theme, for every design [default: from the settings file, else each design's
    /// own].
    #[arg(long, ignore_case = true, value_parser = theme_parser())]
    pub theme: Option<String>,
    /// Backlight brightness in percent [default: settings file, else 100].
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub brightness: Option<u8>,
    /// portrait, or reverse-portrait for a panel mounted upside down [default: settings file,
    /// else portrait].
    #[arg(long, value_parser = parse_orientation)]
    pub orientation: Option<Orientation>,
    /// Frames rendered per second; frames the panel cannot take in time are skipped
    /// [default: settings file, else 20].
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=60))]
    pub fps: Option<u32>,
    /// Sensor sampling period in milliseconds [default: settings file, else 500].
    #[arg(long, value_parser = clap::value_parser!(u64).range(100..=10_000))]
    pub sample_ms: Option<u64>,
    /// What the screen does when the dashboard stops or the PC sleeps or shuts down: go off, or
    /// keep the last picture [default: settings file, else off].
    #[arg(long, value_enum)]
    pub on_exit: Option<ExitAction>,
    /// Do not power-cycle the panel's USB port when it locks up (see `turing-screen replug`).
    #[arg(long)]
    pub no_replug: bool,
    /// Settings file [default: %APPDATA%\turing-screen\settings.toml].
    #[arg(long, value_name = "FILE")]
    pub settings: Option<PathBuf>,
    /// Ignore the settings file.
    #[arg(long, conflicts_with = "settings")]
    pub no_settings: bool,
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
    /// The settings file to follow: `--settings`, or the default one, unless `--no-settings`.
    pub fn settings_path(&self) -> Option<PathBuf> {
        if self.no_settings { None } else { self.settings.clone().or_else(settings::path) }
    }

    /// The settings given here over the defaults, and which of them were given.
    pub fn given(&self) -> (Settings, Pinned) {
        let d = Settings::default();
        let design = self.design.as_deref().and_then(dashboard::by_name);
        let theme = self.theme.as_deref().and_then(theme::by_name);
        let mut settings = Settings {
            design: design.map_or(d.design, |x| x.name().to_string()),
            brightness: self.brightness.unwrap_or(d.brightness),
            orientation: self.orientation.unwrap_or(d.orientation),
            fps: self.fps.unwrap_or(d.fps),
            sample_ms: self.sample_ms.unwrap_or(d.sample_ms),
            on_exit: self.on_exit.unwrap_or(d.on_exit),
            replug: !self.no_replug,
            themes: d.themes,
        };
        if let Some(t) = theme {
            settings.set_theme_everywhere(t);
        }
        let pinned = Pinned {
            design: design.is_some(),
            theme: theme.is_some(),
            brightness: self.brightness.is_some(),
            orientation: self.orientation.is_some(),
            fps: self.fps.is_some(),
            sample_ms: self.sample_ms.is_some(),
            on_exit: self.on_exit.is_some(),
            replug: self.no_replug,
        };
        (settings, pinned)
    }

    pub fn options(&self, port: Option<String>) -> RunOptions {
        let (settings, pinned) = self.given();
        RunOptions {
            port,
            settings,
            follow: self.settings_path().map(|p| (p, pinned)),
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
            pausable: true,
        }
    }
}
