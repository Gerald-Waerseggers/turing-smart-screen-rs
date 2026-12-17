//! System-monitor dashboard for the 320x480 portrait panel.
//!
//! Designed around the panel's ~128 KB/s intake: digits are tabular so only changed digits
//! repaint, animations settle exactly on their target (no endless sub-pixel churn), and graphs
//! sweep like an oscilloscope so each new sample changes three columns instead of scrolling
//! the whole graph.

use crate::canvas::{Align, Canvas, Fonts, Rgb};
use crate::frame::Frame;
use crate::sensors::Snapshot;
use crate::sensors::win::LocalTime;
use crate::theme::Theme;

pub const WIDTH: u16 = 320;
pub const HEIGHT: u16 = 480;

/// Font faces from [`Fonts::system`].
const UI: usize = 0;
const BOLD: usize = 1;

const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];

/// Exponential smoothing that lands exactly on the target.
#[derive(Clone, Copy, Default)]
struct Smooth {
    value: f32,
    target: f32,
}

impl Smooth {
    fn step(&mut self, dt: f32, tau: f32) {
        self.value += (self.target - self.value) * (1.0 - (-dt / tau).exp());
        if (self.value - self.target).abs() < 0.2 {
            self.value = self.target;
        }
    }
}

const SWEEP_GAP: usize = 3;

/// Oscilloscope-style graph: a cursor paints one column per sample and erases a short gap
/// ahead of itself.
struct Sweep {
    cols: Vec<Option<f32>>,
    cursor: usize,
    floor: f32,
}

impl Sweep {
    fn new(width: usize, floor: f32) -> Self {
        Self { cols: vec![None; width], cursor: 0, floor }
    }

    fn push(&mut self, v: f32) {
        let n = self.cols.len();
        self.cols[self.cursor] = Some(v.max(0.0));
        self.cursor = (self.cursor + 1) % n;
        for g in 0..SWEEP_GAP {
            self.cols[(self.cursor + g) % n] = None;
        }
    }

    /// Power-of-two full scale: it changes rarely, so the whole graph is rarely redrawn.
    fn scale(&self) -> f32 {
        let max = self.cols.iter().flatten().copied().fold(0.0, f32::max);
        let mut s = self.floor;
        while s < max {
            s *= 2.0;
        }
        s
    }

    fn draw(&self, cv: &mut Canvas, th: &Theme, x: i32, y: i32, h: i32, color: Rgb) {
        let scale = self.scale();
        let fill = th.bg.lerp(color, 0.28);
        let n = self.cols.len();
        let height_of = |v: f32| ((v / scale) * (h - 2) as f32).round() as i32;
        cv.fill_rect(x, y + h - 1, n as i32, 1, th.track);
        for i in 0..n {
            let Some(v) = self.cols[i] else { continue };
            let px = x + i as i32;
            let top = y + h - 1 - height_of(v);
            if top < y + h - 1 {
                cv.fill_rect(px, top, 1, y + h - 1 - top, fill);
            }
            // Line from the previous sample's top to this one, drawn inside this column only.
            let prev_top = match self.cols[(i + n - 1) % n] {
                Some(p) if i > 0 => y + h - 1 - height_of(p),
                _ => top,
            };
            let (a, b) = (top.min(prev_top), top.max(prev_top));
            cv.fill_rect(px, a, 1, b - a + 1, color);
        }
    }
}

pub struct Dashboard {
    fonts: Fonts,
    theme: Theme,
    canvas: Canvas,
    cpu: Smooth,
    gpu: Smooth,
    ram: Smooth,
    disk: Smooth,
    vram: Smooth,
    threads: Vec<Smooth>,
    down: Sweep,
    up: Sweep,
    snap: Snapshot,
}

impl Dashboard {
    pub fn new(fonts: Fonts, theme: Theme) -> Self {
        Self {
            fonts,
            theme,
            canvas: Canvas::new(WIDTH, HEIGHT, theme.bg),
            cpu: Smooth::default(),
            gpu: Smooth::default(),
            ram: Smooth::default(),
            disk: Smooth::default(),
            vram: Smooth::default(),
            threads: Vec::new(),
            down: Sweep::new(132, 64.0 * 1024.0),
            up: Sweep::new(132, 64.0 * 1024.0),
            snap: Snapshot::default(),
        }
    }

    /// Feeds a new sensor sample (values animate towards it).
    pub fn update(&mut self, s: &Snapshot) {
        self.cpu.target = s.cpu_load.unwrap_or(0.0);
        self.gpu.target = s.gpu_load.unwrap_or(0.0);
        self.ram.target = percent(s.ram_used, s.ram_total);
        self.disk.target = s.disk_used.map_or(0.0, |(u, t)| percent(u, t));
        self.vram.target = match (s.vram_used, s.vram_total) {
            (Some(u), Some(t)) => percent(u, t),
            _ => 0.0,
        };
        self.threads.resize(s.cpu_threads.len(), Smooth::default());
        for (sm, &v) in self.threads.iter_mut().zip(&s.cpu_threads) {
            sm.target = v;
        }
        self.down.push(s.net_down.unwrap_or(0.0) as f32);
        self.up.push(s.net_up.unwrap_or(0.0) as f32);
        self.snap = s.clone();
    }

    /// Advances animations by `dt` seconds.
    pub fn animate(&mut self, dt: f32) {
        for sm in [&mut self.cpu, &mut self.gpu, &mut self.ram, &mut self.disk, &mut self.vram] {
            sm.step(dt, 0.16);
        }
        for sm in &mut self.threads {
            sm.step(dt, 0.12);
        }
    }

    /// Jumps animations to their targets (used for previews).
    pub fn settle(&mut self) {
        self.animate(10.0);
    }

    pub fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Draws the next frames in `theme`.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn render(&mut self, t: &LocalTime) -> Frame {
        let th = self.theme;
        let Self { fonts, theme: _, canvas: cv, cpu, gpu, ram, disk, vram, threads, down, up, snap } = self;
        cv.fill(th.bg);

        // Header: clock, date, uptime.
        let time = format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second);
        fonts.draw(cv, UI, 42, 14.0, 42.0, &time, th.text, Align::Left, true);
        let date = format!(
            "{} {:02} {}",
            DAYS[usize::from(t.day_of_week % 7)],
            t.day,
            MONTHS[usize::from(t.month.clamp(1, 12) - 1)]
        );
        fonts.draw(cv, UI, 16, 306.0, 21.0, &date, th.dim, Align::Right, false);
        fonts.draw(cv, UI, 14, 306.0, 41.0, &uptime(snap.uptime_secs), th.faint, Align::Right, true);

        // CPU panel.
        cv.rounded_rect(8.0, 52.0, 304.0, 178.0, 14.0, th.panel);
        fonts.draw(cv, BOLD, 15, 22.0, 76.0, "CPU", th.accent, Align::Left, false);
        gauge(cv, &th, 88.0, 154.0, 66.0, 12.0, cpu.value, th.accent);
        centered_value(fonts, cv, &th, 88.0, 168.0, &format!("{:.0}", cpu.target), 44, "%", 18, th.text);
        let clock = snap.cpu_mhz.map_or("--".into(), |m| format!("{:.2} GHz", m / 1000.0));
        fonts.draw(cv, UI, 15, 88.0, 214.0, &clock, th.dim, Align::Center, true);

        match snap.cpu_temp {
            Some(c) => stat_row(fonts, cv, &th, 170.0, 298.0, 84.0, "TEMP", &format!("{c:.0}\u{00B0}C")),
            None => {
                // No CPU temperature without a kernel driver: show the busiest thread instead.
                let peak = threads.iter().map(|t| t.target).fold(0.0, f32::max);
                stat_row(fonts, cv, &th, 170.0, 298.0, 84.0, "PEAK", &format!("{peak:.0}%"));
            }
        }
        let used_threads = threads.iter().filter(|s| s.target >= 50.0).count();
        stat_row(fonts, cv, &th, 170.0, 298.0, 108.0, "BUSY", &format!("{used_threads}/{}", threads.len()));
        thread_bars(cv, &th, 168, 122, 128, 92, threads);

        // GPU panel.
        cv.rounded_rect(8.0, 236.0, 304.0, 116.0, 14.0, th.panel);
        let title_w = fonts.draw(cv, BOLD, 15, 22.0, 260.0, "GPU", th.accent2, Align::Left, false);
        if let Some(name) = &snap.gpu_name {
            let short = name.trim_start_matches("AMD ").trim_start_matches("Radeon ").trim_start_matches("NVIDIA ");
            fonts.draw(cv, UI, 13, 22.0 + title_w + 8.0, 259.0, short, th.faint, Align::Left, false);
        }
        gauge(cv, &th, 72.0, 308.0, 42.0, 9.0, gpu.value, th.accent2);
        centered_value(fonts, cv, &th, 72.0, 317.0, &format!("{:.0}", gpu.target), 26, "%", 13, th.text);
        let gclock = snap.gpu_mhz.map_or("--".into(), |m| format!("{:.2} GHz", m / 1000.0));
        fonts.draw(cv, UI, 12, 72.0, 346.0, &gclock, th.dim, Align::Center, true);
        stat_cell(fonts, cv, &th, 128.0, 284.0, "TEMP", &snap.gpu_temp.map_or("--".into(), |c| format!("{c:.0}\u{00B0}C")));
        stat_cell(fonts, cv, &th, 216.0, 284.0, "POWER", &snap.gpu_power.map_or("--".into(), |w| format!("{w:.0} W")));
        let vram_text = match (snap.vram_used, snap.vram_total) {
            (Some(u), Some(t)) => format!("{:.1}/{:.0} GB", gib(u), gib(t)),
            (Some(u), None) => format!("{:.1} GB", gib(u)),
            _ => "--".into(),
        };
        fonts.draw(cv, UI, 12, 128.0, 318.0, "VRAM", th.dim, Align::Left, false);
        fonts.draw(cv, UI, 14, 298.0, 318.0, &vram_text, th.text, Align::Right, true);
        bar(cv, &th, 128, 326, 170, 7, vram.value, th.accent2);

        // Memory and disk.
        cv.rounded_rect(8.0, 358.0, 304.0, 48.0, 14.0, th.panel);
        fonts.draw(cv, BOLD, 14, 22.0, 378.0, "RAM", th.accent, Align::Left, false);
        let ram_text = format!("{:.1}/{:.0} GB", gib(snap.ram_used), gib(snap.ram_total));
        fonts.draw(cv, UI, 14, 186.0, 378.0, &ram_text, th.text, Align::Right, true);
        bar(cv, &th, 22, 386, 164, 7, ram.value, th.accent);
        fonts.draw(cv, BOLD, 14, 202.0, 378.0, "SSD", th.accent2, Align::Left, false);
        fonts.draw(cv, UI, 14, 298.0, 378.0, &format!("{:.0}%", disk.target), th.text, Align::Right, true);
        bar(cv, &th, 202, 386, 96, 7, disk.value, th.accent2);

        // Network.
        cv.rounded_rect(8.0, 412.0, 304.0, 62.0, 14.0, th.panel);
        fonts.draw(cv, UI, 12, 22.0, 430.0, "DOWN", th.dim, Align::Left, false);
        fonts.draw(cv, UI, 14, 154.0, 430.0, &rate(snap.net_down), th.text, Align::Right, true);
        down.draw(cv, &th, 22, 436, 30, th.accent);
        fonts.draw(cv, UI, 12, 166.0, 430.0, "UP", th.dim, Align::Left, false);
        fonts.draw(cv, UI, 14, 298.0, 430.0, &rate(snap.net_up), th.text, Align::Right, true);
        up.draw(cv, &th, 166, 436, 30, th.accent2);

        cv.to_frame()
    }
}

fn percent(used: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { (used as f64 / total as f64 * 100.0) as f32 }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

fn rate(bps: Option<f64>) -> String {
    let Some(b) = bps else { return "--".into() };
    const K: f64 = 1024.0;
    if b < K {
        format!("{b:.0} B/s")
    } else if b < K * K {
        format!("{:.0} KB/s", b / K)
    } else if b < 10.0 * K * K {
        format!("{:.1} MB/s", b / K / K)
    } else if b < K * K * K {
        format!("{:.0} MB/s", b / K / K)
    } else {
        format!("{:.1} GB/s", b / K / K / K)
    }
}

fn uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    if d > 0 { format!("UP {d}d {h:02}:{m:02}") } else { format!("UP {h:02}:{m:02}") }
}

/// 270-degree gauge opening at the bottom.
#[allow(clippy::too_many_arguments)]
fn gauge(cv: &mut Canvas, th: &Theme, cx: f32, cy: f32, r: f32, thickness: f32, percent: f32, color: Rgb) {
    cv.arc(cx, cy, r, thickness, 225.0, 270.0, th.track, true);
    let sweep = 270.0 * percent.clamp(0.0, 100.0) / 100.0;
    if sweep > 0.5 {
        cv.arc(cx, cy, r, thickness, 225.0, sweep, color, true);
    }
}

/// Big number with a small unit, centred as a group.
#[allow(clippy::too_many_arguments)]
fn centered_value(fonts: &mut Fonts, cv: &mut Canvas, th: &Theme, cx: f32, baseline: f32, number: &str, px: u16, unit: &str, unit_px: u16, color: Rgb) {
    let wn = fonts.width(BOLD, px, number, true);
    let wu = fonts.width(BOLD, unit_px, unit, false);
    let x = (cx - (wn + 2.0 + wu) / 2.0).round();
    fonts.draw(cv, BOLD, px, x, baseline, number, color, Align::Left, true);
    fonts.draw(cv, BOLD, unit_px, x + wn + 2.0, baseline, unit, th.dim, Align::Left, false);
}

/// Label on the left, value right-aligned on the same baseline.
#[allow(clippy::too_many_arguments)]
fn stat_row(fonts: &mut Fonts, cv: &mut Canvas, th: &Theme, x: f32, right: f32, baseline: f32, label: &str, value: &str) {
    fonts.draw(cv, UI, 12, x, baseline, label, th.dim, Align::Left, false);
    fonts.draw(cv, BOLD, 17, right, baseline, value, th.text, Align::Right, true);
}

/// Small label above a value.
fn stat_cell(fonts: &mut Fonts, cv: &mut Canvas, th: &Theme, x: f32, baseline: f32, label: &str, value: &str) {
    fonts.draw(cv, UI, 12, x, baseline - 20.0, label, th.dim, Align::Left, false);
    fonts.draw(cv, BOLD, 19, x, baseline, value, th.text, Align::Left, true);
}

#[allow(clippy::too_many_arguments)]
fn bar(cv: &mut Canvas, th: &Theme, x: i32, y: i32, w: i32, h: i32, percent: f32, color: Rgb) {
    cv.rounded_rect(x as f32, y as f32, w as f32, h as f32, h as f32 / 2.0, th.track);
    let fw = (w as f32 * percent.clamp(0.0, 100.0) / 100.0).round();
    if fw >= 1.0 {
        cv.rounded_rect(x as f32, y as f32, fw.max(h as f32), h as f32, h as f32 / 2.0, color);
    }
}

/// One vertical bar per logical processor, each in its own 8-pixel column so the diff engine
/// can update bars independently.
fn thread_bars(cv: &mut Canvas, th: &Theme, x: i32, y: i32, w: i32, h: i32, threads: &[Smooth]) {
    if threads.is_empty() {
        return;
    }
    let pitch = (w / threads.len() as i32).max(2);
    let bw = (pitch - 2).max(1);
    for (i, t) in threads.iter().enumerate() {
        let bx = x + i as i32 * pitch;
        cv.fill_rect(bx, y, bw, h, th.track);
        let fh = (h as f32 * t.value.clamp(0.0, 100.0) / 100.0).round() as i32;
        if fh > 0 {
            let color = if t.value >= 85.0 { th.accent2 } else { th.accent };
            cv.fill_rect(bx, y + h - fh, bw, fh, color);
        }
    }
}
