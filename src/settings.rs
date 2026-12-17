//! User settings, shared by the dashboard and the settings window.
//!
//! Stored as TOML in `%APPDATA%\turing-screen\settings.toml`, or the file given with
//! `--settings`. A running dashboard watches the file and applies changes within a second;
//! options given on its command line take precedence.

use crate::link::ExitAction;
use crate::protocol::Orientation;
use crate::theme;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// Color theme, by name (see [`theme::THEMES`]).
    pub theme: String,
    /// Backlight brightness in percent.
    pub brightness: u8,
    /// `portrait`, or `reverse-portrait` for a panel mounted upside down.
    pub orientation: Orientation,
    /// Frames rendered per second.
    pub fps: u32,
    /// Sensor sampling period in milliseconds.
    pub sample_ms: u64,
    /// What happens to the backlight when the dashboard stops.
    pub on_exit: ExitAction,
    /// Power-cycle the panel's USB port when it locks up.
    pub replug: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: theme::Theme::default().name.to_string(),
            brightness: 100,
            orientation: Orientation::Portrait,
            fps: 20,
            sample_ms: 500,
            on_exit: ExitAction::Dim,
            replug: true,
        }
    }
}

/// One of the [`Settings`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Theme,
    Brightness,
    Orientation,
    Fps,
    SampleMs,
    OnExit,
    Replug,
}

/// Settings given on the command line, which the settings file does not override.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pinned {
    pub theme: bool,
    pub brightness: bool,
    pub orientation: bool,
    pub fps: bool,
    pub sample_ms: bool,
    pub on_exit: bool,
    pub replug: bool,
}

impl Settings {
    /// The theme, or the default one for an unknown name.
    pub fn theme(&self) -> theme::Theme {
        theme::by_name(&self.theme).unwrap_or_default()
    }

    /// The same settings with every value in its valid range: the dashboard is laid out in
    /// portrait, so a landscape orientation becomes portrait.
    pub fn sanitized(mut self) -> Self {
        self.theme = self.theme().name.to_string();
        self.brightness = self.brightness.min(100);
        if self.orientation.is_landscape() {
            self.orientation = Orientation::Portrait;
        }
        self.fps = self.fps.clamp(1, 60);
        self.sample_ms = self.sample_ms.clamp(100, 10_000);
        self
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        // Some Windows editors start UTF-8 files with a byte-order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        Ok(toml::from_str::<Settings>(text)?.sanitized())
    }

    /// Takes the values of `newer` that are not `pinned`; returns the settings that changed.
    pub fn merge(&mut self, newer: &Settings, pinned: &Pinned) -> Vec<Field> {
        let mut changed = Vec::new();
        macro_rules! take {
            ($field:ident, $which:expr) => {
                if !pinned.$field && self.$field != newer.$field {
                    self.$field = newer.$field.clone();
                    changed.push($which);
                }
            };
        }
        take!(theme, Field::Theme);
        take!(brightness, Field::Brightness);
        take!(orientation, Field::Orientation);
        take!(fps, Field::Fps);
        take!(sample_ms, Field::SampleMs);
        take!(on_exit, Field::OnExit);
        take!(replug, Field::Replug);
        changed
    }

    /// A setting and its value, for logs.
    pub fn describe(&self, field: Field) -> String {
        match field {
            Field::Theme => format!("theme {}", self.theme().label),
            Field::Brightness => format!("brightness {} %", self.brightness),
            Field::Orientation => match self.orientation {
                Orientation::ReversePortrait => "upside down".to_string(),
                _ => "upright".to_string(),
            },
            Field::Fps => format!("{} fps", self.fps),
            Field::SampleMs => format!("sensors every {} ms", self.sample_ms),
            Field::OnExit => match self.on_exit {
                ExitAction::Keep => "keeps the picture on exit",
                ExitAction::Dim => "dims on exit",
                ExitAction::Off => "turns the screen off on exit",
            }
            .to_string(),
            Field::Replug => format!("software replug {}", if self.replug { "on" } else { "off" }),
        }
    }

    pub fn to_toml(&self) -> String {
        format!(
            "# Turing Smart Screen dashboard settings, written by turing-screen-settings.\n\
             # A running dashboard applies changes within a second.\n{}",
            toml::to_string(self).expect("settings always serialize")
        )
    }

    /// Reads `path`; `Ok(None)` when it does not exist.
    pub fn load_from(path: &Path) -> Result<Option<Self>> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text).with_context(|| format!("reading {}", path.display())).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Writes `path` through a temporary file, so a reader never sees half a file.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml()).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
    }
}

/// The default settings file, `%APPDATA%\turing-screen\settings.toml`.
pub fn path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("turing-screen").join("settings.toml"))
}

/// Notices changes to a settings file by its modification time and size.
#[derive(Clone, Debug)]
pub struct Watch {
    path: PathBuf,
    seen: Option<(SystemTime, u64)>,
}

impl Watch {
    pub fn new(path: PathBuf) -> Self {
        let seen = stamp(&path);
        Self { path, seen }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True once after each change, including the file appearing or disappearing.
    pub fn changed(&mut self) -> bool {
        let now = stamp(&self.path);
        if now == self.seen {
            return false;
        }
        self.seen = now;
        true
    }
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_fills_in_missing_values() {
        let s = Settings { theme: "neon".into(), brightness: 60, on_exit: ExitAction::Keep, ..Settings::default() };
        assert_eq!(Settings::from_toml(&s.to_toml()).unwrap(), s);
        let partial = Settings::from_toml("brightness = 40\norientation = \"reverse-portrait\"\n").unwrap();
        assert_eq!(partial.brightness, 40);
        assert_eq!(partial.orientation, Orientation::ReversePortrait);
        assert_eq!(partial.theme, "ember");
        assert_eq!(partial.sample_ms, 500);
        assert_eq!(Settings::from_toml("\u{feff}theme = \"neon\"\n").unwrap().theme, "neon");
    }

    #[test]
    fn merge_skips_pinned_settings_and_reports_changes() {
        let mut cur = Settings::default();
        let newer = Settings { theme: "arctic".into(), brightness: 50, fps: 30, ..Settings::default() };
        let pinned = Pinned { brightness: true, ..Pinned::default() };
        assert_eq!(cur.merge(&newer, &pinned), vec![Field::Theme, Field::Fps]);
        assert_eq!((cur.theme.as_str(), cur.brightness, cur.fps), ("arctic", 100, 30));
        assert!(cur.merge(&newer, &pinned).is_empty());
        assert_eq!(cur.describe(Field::Theme), "theme Arctic");
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let s = Settings::from_toml("theme = \"nope\"\nbrightness = 250\nfps = 0\nsample-ms = 5\norientation = \"landscape\"\n")
            .unwrap();
        assert_eq!((s.theme.as_str(), s.brightness, s.fps, s.sample_ms), ("ember", 100, 1, 100));
        assert_eq!(s.orientation, Orientation::Portrait);
        assert!(Settings::from_toml("brightness = \"high\"").is_err());
    }

    #[test]
    fn save_replaces_the_file_and_the_watch_notices() {
        let dir = std::env::temp_dir().join(format!("turing-settings-test-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        let mut watch = Watch::new(path.clone());
        assert_eq!(Settings::load_from(&path).unwrap(), None);
        let s = Settings { brightness: 30, ..Settings::default() };
        s.save_to(&path).unwrap();
        assert!(watch.changed());
        assert!(!watch.changed());
        assert_eq!(Settings::load_from(&path).unwrap(), Some(s));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
