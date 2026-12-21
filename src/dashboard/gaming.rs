//! For gaming: the frame rate of the game in front on the main screen, with its average and
//! its 1% and 0.1% lows, where Classic has its CPU panel. Then Classic's GPU panel, the CPU
//! and memory, and a graph of frame times in which stutters stand out. While no game is in
//! front, the dashboard shows Classic instead (see `Dashboard::shown`).

use super::classic::gpu_panel;
use super::*;
use crate::sensors::fps::Fps;

pub(super) struct Gaming {
    /// Frame rate, one column per sample, at full scale at the screen's refresh rate.
    fps: Sweep,
    /// The slowest frame of each sample, in milliseconds, in steps of the refresh period.
    frame_ms: Sweep,
    /// The process of the game the graphs show.
    pid: Option<u32>,
}

impl Gaming {
    pub(super) fn new() -> Self {
        Self { fps: Sweep::new(128, 60.0), frame_ms: Sweep::new(276, 1000.0 / 60.0), pid: None }
    }

    pub(super) fn sample(&mut self, s: &Snapshot) {
        match &s.fps {
            Fps::Game(g) => {
                // Another game starts with empty graphs.
                if self.pid != Some(g.pid) {
                    self.pid = Some(g.pid);
                    self.fps.clear();
                    self.frame_ms.clear();
                }
                let hz = refresh(g.refresh_hz);
                self.fps.floor = hz;
                self.frame_ms.floor = 1000.0 / hz;
                self.fps.push(g.fps);
                self.frame_ms.push(g.worst_ms);
            }
            Fps::Unavailable(_) => {
                self.fps.push(0.0);
                self.frame_ms.push(0.0);
            }
            // Classic is shown while no game is in front, and nothing is measured while
            // another design is.
            Fps::Idle | Fps::Off => {}
        }
    }

    pub(super) fn draw(&self, cv: &mut Canvas, fonts: &mut Fonts, th: &Theme, live: &Live, t: &LocalTime) {
        let snap = &live.snap;
        let game = match &snap.fps {
            Fps::Game(g) => Some(g),
            _ => None,
        };

        // Header: the clock, then the game and how long it has been running (else the date and
        // uptime, as in Classic).
        let clock = format!("{:02}:{:02}", t.hour, t.minute);
        let clock_w = fonts.draw(cv, UI, 42, 14.0, 42.0, &clock, th.text, Align::Left, true);
        let (top, top_color, bottom) = match game {
            Some(g) => (fit_end(fonts, UI, 16, &g.name, 306.0 - 14.0 - clock_w - 18.0), th.text, running(g.running_secs)),
            None => (short_date(t), th.dim, uptime(snap.uptime_secs)),
        };
        fonts.draw(cv, UI, 16, 306.0, 21.0, &top, top_color, Align::Right, false);
        fonts.draw(cv, UI, 14, 306.0, 41.0, &bottom, th.faint, Align::Right, true);

        // FPS panel: a gauge that is full at the screen's refresh rate, the lows and a graph.
        cv.rounded_rect(8.0, 52.0, 304.0, 178.0, 14.0, th.panel);
        fonts.draw(cv, BOLD, 15, 22.0, 76.0, "FPS", th.accent, Align::Left, false);
        let hz = refresh(game.and_then(|g| g.refresh_hz));
        gauge(cv, th, 88.0, 154.0, 66.0, 12.0, live.fps.value / hz * 100.0, th.accent);
        let (number, color, under) = match &snap.fps {
            Fps::Game(_) => (format!("{:.0}", live.fps.target), th.text, format!("{hz:.0} Hz")),
            Fps::Unavailable(_) => ("--".to_string(), th.faint, "NO ACCESS".to_string()),
            _ => ("--".to_string(), th.faint, "NO GAME".to_string()),
        };
        fonts.draw(cv, BOLD, 48, 88.0, 171.0, &number, color, Align::Center, true);
        fonts.draw(cv, UI, 15, 88.0, 214.0, &under, th.dim, Align::Center, true);
        let value = |v: Option<f32>| v.map_or("--".to_string(), |v| format!("{v:.0}"));
        stat_row(fonts, cv, th, 170.0, 298.0, 84.0, "AVG", &value(game.map(|g| g.avg)));
        stat_row(fonts, cv, th, 170.0, 298.0, 108.0, "1% LOW", &value(game.map(|g| g.low_1)));
        stat_row(fonts, cv, th, 170.0, 298.0, 132.0, "0.1% LOW", &value(game.map(|g| g.low_01)));
        match &snap.fps {
            Fps::Unavailable(why) => {
                for (i, line) in wrap(fonts, UI, 12, why, 128.0).iter().take(4).enumerate() {
                    fonts.draw(cv, UI, 12, 170.0, 162.0 + 16.0 * i as f32, line, th.faint, Align::Left, false);
                }
            }
            _ => self.fps.draw(cv, th, th.bg, 170, 146, 68, th.accent),
        }

        gpu_panel(cv, fonts, th, live);

        // CPU and memory.
        cv.rounded_rect(8.0, 358.0, 304.0, 48.0, 14.0, th.panel);
        let cpu = match snap.cpu_temp {
            Some(c) => format!("{:.0}%  {c:.0}\u{00B0}C", live.cpu.target),
            None => format!("{:.0}%", live.cpu.target),
        };
        labeled_bar(fonts, cv, th, 22, 154, 378.0, "CPU", &cpu, live.cpu.value, th.accent);
        labeled_bar(fonts, cv, th, 170, 298, 378.0, "RAM", &ram_text(snap), live.ram.value, th.accent2);

        // Frame times: each column is the slowest frame of a sample.
        cv.rounded_rect(8.0, 412.0, 304.0, 62.0, 14.0, th.panel);
        fonts.draw(cv, UI, 12, 22.0, 430.0, "FRAME TIME", th.dim, Align::Left, false);
        let ft = game.map_or("--".to_string(), |g| format!("{:.1} ms", g.frame_ms));
        fonts.draw(cv, UI, 14, 298.0, 430.0, &ft, th.text, Align::Right, true);
        self.frame_ms.draw(cv, th, th.bg, 22, 436, 30, th.accent2);
    }
}

/// The screen's refresh rate, or 60 Hz when it is not known.
fn refresh(hz: Option<u32>) -> f32 {
    hz.unwrap_or(60).max(24) as f32
}

/// "RUNNING 1h 05m": how long the game has been running.
fn running(secs: u64) -> String {
    match secs {
        0..60 => format!("RUNNING {secs}s"),
        60..3600 => format!("RUNNING {}m", secs / 60),
        _ => format!("RUNNING {}h {:02}m", secs / 3600, secs / 60 % 60),
    }
}
