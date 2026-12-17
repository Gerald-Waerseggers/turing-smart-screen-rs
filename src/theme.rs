//! Color themes of the dashboard.
//!
//! A theme is the dashboard's eight colors. Panels and graphs use `accent` for the CPU, memory
//! and download, and `accent2` for the GPU, disk, upload and threads above 85 % load.

use crate::canvas::Rgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    /// Name used in settings and on the command line.
    pub name: &'static str,
    /// Name shown in the settings window.
    pub label: &'static str,
    /// Screen background.
    pub bg: Rgb,
    /// Background of the rounded panels.
    pub panel: Rgb,
    /// Empty part of gauges and bars.
    pub track: Rgb,
    pub accent: Rgb,
    pub accent2: Rgb,
    /// Values.
    pub text: Rgb,
    /// Labels and units.
    pub dim: Rgb,
    /// Least important text.
    pub faint: Rgb,
}

pub const THEMES: &[Theme] = &[
    Theme {
        name: "ember",
        label: "Ember",
        bg: Rgb(0, 0, 0),
        panel: Rgb(17, 19, 23),
        track: Rgb(44, 48, 56),
        accent: Rgb(255, 122, 0),
        accent2: Rgb(255, 180, 48),
        text: Rgb(238, 240, 244),
        dim: Rgb(134, 142, 154),
        faint: Rgb(84, 90, 100),
    },
    Theme {
        name: "arctic",
        label: "Arctic",
        bg: Rgb(0, 0, 0),
        panel: Rgb(13, 19, 27),
        track: Rgb(36, 48, 62),
        accent: Rgb(24, 160, 255),
        accent2: Rgb(110, 215, 255),
        text: Rgb(234, 243, 250),
        dim: Rgb(124, 143, 162),
        faint: Rgb(74, 90, 107),
    },
    Theme {
        name: "phosphor",
        label: "Phosphor",
        bg: Rgb(0, 0, 0),
        panel: Rgb(10, 19, 13),
        track: Rgb(30, 50, 36),
        accent: Rgb(38, 212, 96),
        accent2: Rgb(176, 240, 72),
        text: Rgb(226, 250, 231),
        dim: Rgb(116, 156, 126),
        faint: Rgb(70, 98, 78),
    },
    Theme {
        name: "neon",
        label: "Neon",
        bg: Rgb(6, 3, 14),
        panel: Rgb(22, 13, 36),
        track: Rgb(50, 34, 76),
        accent: Rgb(255, 56, 150),
        accent2: Rgb(138, 108, 255),
        text: Rgb(246, 238, 255),
        dim: Rgb(158, 140, 186),
        faint: Rgb(98, 84, 124),
    },
    Theme {
        name: "crimson",
        label: "Crimson",
        bg: Rgb(0, 0, 0),
        panel: Rgb(22, 13, 14),
        track: Rgb(50, 34, 36),
        accent: Rgb(232, 36, 52),
        accent2: Rgb(255, 128, 96),
        text: Rgb(246, 236, 236),
        dim: Rgb(164, 132, 134),
        faint: Rgb(104, 80, 82),
    },
    Theme {
        name: "graphite",
        label: "Graphite",
        bg: Rgb(0, 0, 0),
        panel: Rgb(18, 18, 20),
        track: Rgb(50, 50, 54),
        accent: Rgb(196, 198, 204),
        accent2: Rgb(250, 250, 252),
        text: Rgb(250, 250, 252),
        dim: Rgb(138, 138, 144),
        faint: Rgb(88, 88, 94),
    },
    Theme {
        name: "paper",
        label: "Paper (light)",
        bg: Rgb(232, 235, 240),
        panel: Rgb(255, 255, 255),
        track: Rgb(212, 217, 226),
        accent: Rgb(0, 112, 224),
        accent2: Rgb(232, 104, 0),
        text: Rgb(22, 26, 32),
        dim: Rgb(92, 100, 112),
        faint: Rgb(146, 152, 163),
    },
];

impl Default for Theme {
    fn default() -> Self {
        THEMES[0]
    }
}

/// The theme called `name` (case is ignored).
pub fn by_name(name: &str) -> Option<Theme> {
    THEMES.iter().copied().find(|t| t.name.eq_ignore_ascii_case(name.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_found() {
        for (i, t) in THEMES.iter().enumerate() {
            assert_eq!(by_name(t.name), Some(*t));
            assert_eq!(by_name(&t.name.to_uppercase()), Some(*t));
            assert!(THEMES[..i].iter().all(|o| o.name != t.name), "duplicate theme {}", t.name);
        }
        assert_eq!(Theme::default().name, "ember");
        assert!(by_name("nope").is_none());
    }

    #[test]
    fn text_stands_out_from_panels() {
        // Rough contrast check on luma, so a new theme cannot hide its values.
        let luma = |c: Rgb| 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
        for t in THEMES {
            assert!((luma(t.text) - luma(t.panel)).abs() > 150.0, "{}: text on panel", t.name);
            assert!((luma(t.dim) - luma(t.panel)).abs() > 60.0, "{}: labels on panel", t.name);
            assert!((luma(t.accent) - luma(t.track)).abs() > 40.0, "{}: gauge on track", t.name);
        }
    }
}
