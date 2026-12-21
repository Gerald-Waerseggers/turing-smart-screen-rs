//! System-monitor dashboards for the 320x480 portrait panel, in several designs.
//!
//! Designed around the panel's ~128 KB/s intake: digits are tabular so only changed digits
//! repaint, animations settle exactly on their target (no endless sub-pixel churn), and graphs
//! sweep like an oscilloscope so each new sample changes a few columns instead of scrolling
//! the whole graph.
//!
//! Every design draws the same live values in its own layout, in any [`Theme`]; [`DESIGNS`]
//! lists them.

mod classic;
mod clock;
mod cores;
mod focus;
mod gaming;
mod history;

use crate::canvas::{Align, Canvas, Fonts, Rgb};
use crate::frame::Frame;
use crate::sensors::Snapshot;
use crate::sensors::fps::{Api, Fps, GameFps};
use crate::sensors::win::LocalTime;
use crate::theme::{self, Theme};

pub const WIDTH: u16 = 320;
pub const HEIGHT: u16 = 480;

/// Font faces from [`Fonts::system`].
const UI: usize = 0;
const BOLD: usize = 1;

const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];

/// A dashboard layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Design {
    #[default]
    Classic,
    Focus,
    History,
    Cores,
    Clock,
    Gaming,
}

/// What the settings window and the command line say about a design.
#[derive(Clone, Copy, Debug)]
pub struct DesignInfo {
    pub design: Design,
    /// Name used in settings and on the command line.
    pub name: &'static str,
    /// Name shown in the settings window.
    pub label: &'static str,
    /// What the design shows, in a line.
    pub summary: &'static str,
    /// The theme it uses until another one is chosen for it.
    pub theme: &'static str,
}

pub const DESIGNS: &[DesignInfo] = &[
    DesignInfo {
        design: Design::Classic,
        name: "classic",
        label: "Classic",
        summary: "Gauges for the CPU and GPU, with memory, disk and network",
        theme: "ember",
    },
    DesignInfo {
        design: Design::Focus,
        name: "focus",
        label: "Focus",
        summary: "CPU and GPU load in numbers you can read across the room",
        theme: "arctic",
    },
    DesignInfo {
        design: Design::History,
        name: "history",
        label: "History",
        summary: "Graphs of the last minutes of CPU, GPU and network activity",
        theme: "phosphor",
    },
    DesignInfo {
        design: Design::Cores,
        name: "cores",
        label: "Cores",
        summary: "The load of every processor thread, with the GPU and memory",
        theme: "neon",
    },
    DesignInfo {
        design: Design::Clock,
        name: "clock",
        label: "Clock",
        summary: "A large clock and date, with small CPU, GPU and memory gauges",
        theme: "graphite",
    },
    DesignInfo {
        design: Design::Gaming,
        name: "gaming",
        label: "Gaming",
        summary: "The game's frame rate and lows, then GPU and CPU; Classic while no game runs",
        theme: "crimson",
    },
];

impl Design {
    pub fn info(self) -> &'static DesignInfo {
        DESIGNS.iter().find(|d| d.design == self).expect("every design is listed")
    }

    pub fn name(self) -> &'static str {
        self.info().name
    }

    pub fn label(self) -> &'static str {
        self.info().label
    }

    /// The theme this design uses until another one is chosen for it.
    pub fn default_theme(self) -> Theme {
        theme::by_name(self.info().theme).unwrap_or_default()
    }
}

/// The design called `name` (case is ignored).
pub fn by_name(name: &str) -> Option<Design> {
    DESIGNS.iter().find(|d| d.name.eq_ignore_ascii_case(name.trim())).map(|d| d.design)
}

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

    /// Empties the graph.
    fn clear(&mut self) {
        self.cols.fill(None);
        self.cursor = 0;
    }

    fn push(&mut self, v: f32) {
        let n = self.cols.len();
        self.cols[self.cursor] = Some(v.max(0.0));
        self.cursor = (self.cursor + 1) % n;
        for g in 0..SWEEP_GAP {
            self.cols[(self.cursor + g) % n] = None;
        }
    }

    /// Power-of-two full scale: it changes rarely, so the whole graph is rarely redrawn. A
    /// floor of 100 keeps percentages at a fixed scale.
    fn scale(&self) -> f32 {
        let max = self.cols.iter().flatten().copied().fold(0.0, f32::max);
        let mut s = self.floor;
        while s < max {
            s *= 2.0;
        }
        s
    }

    /// Draws the graph over `base`, the color behind it.
    #[allow(clippy::too_many_arguments)]
    fn draw(&self, cv: &mut Canvas, th: &Theme, base: Rgb, x: i32, y: i32, h: i32, color: Rgb) {
        let scale = self.scale();
        let fill = base.lerp(color, 0.28);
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

/// The values every design shows, animated towards each new sample.
#[derive(Default)]
struct Live {
    cpu: Smooth,
    gpu: Smooth,
    ram: Smooth,
    disk: Smooth,
    vram: Smooth,
    /// Frames per second of the game (Gaming).
    fps: Smooth,
    threads: Vec<Smooth>,
    snap: Snapshot,
}

impl Live {
    fn update(&mut self, s: &Snapshot) {
        self.cpu.target = s.cpu_load.unwrap_or(0.0);
        self.gpu.target = s.gpu_load.unwrap_or(0.0);
        self.ram.target = percent(s.ram_used, s.ram_total);
        self.disk.target = s.disk_used.map_or(0.0, |(u, t)| percent(u, t));
        self.vram.target = match (s.vram_used, s.vram_total) {
            (Some(u), Some(t)) => percent(u, t),
            _ => 0.0,
        };
        self.fps.target = match &s.fps {
            Fps::Game(g) => g.fps,
            _ => 0.0,
        };
        self.threads.resize(s.cpu_threads.len(), Smooth::default());
        for (sm, &v) in self.threads.iter_mut().zip(&s.cpu_threads) {
            sm.target = v;
        }
        self.snap = s.clone();
    }

    fn animate(&mut self, dt: f32) {
        for sm in [&mut self.cpu, &mut self.gpu, &mut self.ram, &mut self.disk, &mut self.vram, &mut self.fps] {
            sm.step(dt, 0.16);
        }
        for sm in &mut self.threads {
            sm.step(dt, 0.12);
        }
    }

    /// Load of the busiest thread.
    fn peak(&self) -> f32 {
        self.threads.iter().map(|t| t.target).fold(0.0, f32::max)
    }

    /// Threads at half load or more.
    fn busy(&self) -> usize {
        self.threads.iter().filter(|s| s.target >= 50.0).count()
    }
}

pub struct Dashboard {
    fonts: Fonts,
    design: Design,
    theme: Theme,
    /// Classic's theme, for the Gaming design's Classic while no game is in front.
    classic_theme: Theme,
    canvas: Canvas,
    live: Live,
    // The designs with graphs. Each takes every sample, whichever design is shown, so a
    // switch shows full graphs.
    classic: classic::Classic,
    history: history::History,
    gaming: gaming::Gaming,
}

impl Dashboard {
    pub fn new(fonts: Fonts, design: Design, theme: Theme) -> Self {
        Self {
            fonts,
            design,
            theme,
            classic_theme: Design::Classic.default_theme(),
            canvas: Canvas::new(WIDTH, HEIGHT, theme.bg),
            live: Live::default(),
            classic: classic::Classic::new(),
            history: history::History::new(),
            gaming: gaming::Gaming::new(),
        }
    }

    /// Feeds a new sensor sample (values animate towards it).
    pub fn update(&mut self, s: &Snapshot) {
        self.live.update(s);
        self.classic.sample(s);
        self.history.sample(s);
        self.gaming.sample(s);
    }

    /// Advances animations by `dt` seconds.
    pub fn animate(&mut self, dt: f32) {
        self.live.animate(dt);
    }

    /// Jumps animations to their targets (used for previews).
    pub fn settle(&mut self) {
        self.animate(10.0);
    }

    /// The last frame drawn.
    pub fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    pub fn design(&self) -> Design {
        self.design
    }

    /// Draws the next frames in `design`.
    pub fn set_design(&mut self, design: Design) {
        self.design = design;
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Draws the next frames in `theme`.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// The theme the Gaming design shows Classic in while no game is in front.
    pub fn set_classic_theme(&mut self, theme: Theme) {
        self.classic_theme = theme;
    }

    /// What [`Self::render`] draws: the design and theme in use, but Classic in its own theme
    /// for the Gaming design while no game is in front on the main screen.
    pub fn shown(&self) -> (Design, Theme) {
        match (self.design, &self.live.snap.fps) {
            (Design::Gaming, Fps::Idle) => (Design::Classic, self.classic_theme),
            _ => (self.design, self.theme),
        }
    }

    pub fn render(&mut self, t: &LocalTime) -> Frame {
        let (design, theme) = self.shown();
        self.render_as(design, theme, t)
    }

    /// Draws `design` in `theme` from the same values, without changing what [`Self::render`]
    /// draws (the settings window uses it for its miniatures).
    pub fn render_as(&mut self, design: Design, theme: Theme, t: &LocalTime) -> Frame {
        let th = &theme;
        let Self { fonts, canvas: cv, live, classic, history, gaming, .. } = self;
        cv.fill(th.bg);
        match design {
            Design::Classic => classic.draw(cv, fonts, th, live, t),
            Design::Focus => focus::draw(cv, fonts, th, live, t),
            Design::History => history.draw(cv, fonts, th, live, t),
            Design::Cores => cores::draw(cv, fonts, th, live, t),
            Design::Clock => clock::draw(cv, fonts, th, live, t),
            Design::Gaming => gaming.draw(cv, fonts, th, live, t),
        }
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

/// "WED 17 DEC".
fn short_date(t: &LocalTime) -> String {
    format!("{} {:02} {}", DAYS[usize::from(t.day_of_week % 7)], t.day, MONTHS[usize::from(t.month.clamp(1, 12) - 1)])
}

fn ghz(mhz: Option<f32>) -> String {
    mhz.map_or("--".into(), |m| format!("{:.2} GHz", m / 1000.0))
}

fn celsius(c: Option<f32>) -> String {
    c.map_or("--".into(), |c| format!("{c:.0}\u{00B0}C"))
}

fn watts(w: Option<f32>) -> String {
    w.map_or("--".into(), |w| format!("{w:.0} W"))
}

/// "12.3/32 GB".
fn ram_text(s: &Snapshot) -> String {
    format!("{:.1}/{:.0} GB", gib(s.ram_used), gib(s.ram_total))
}

fn vram_text(s: &Snapshot) -> String {
    match (s.vram_used, s.vram_total) {
        (Some(u), Some(t)) => format!("{:.1}/{:.0} GB", gib(u), gib(t)),
        (Some(u), None) => format!("{:.1} GB", gib(u)),
        _ => "--".into(),
    }
}

/// The GPU's name without the vendor's brand words.
fn short_gpu_name(name: &str) -> &str {
    let name = name.trim_start_matches("AMD ").trim_start_matches("Radeon ");
    name.trim_start_matches("NVIDIA ").trim_start_matches("GeForce ")
}

/// The end of `text` that fits in `max_w` pixels, dropping whole words from its start.
fn fit_tail<'a>(fonts: &mut Fonts, face: usize, px: u16, text: &'a str, max_w: f32) -> &'a str {
    let mut s = text;
    while !s.is_empty() && fonts.width(face, px, s, false) > max_w {
        s = s.split_once(' ').map_or("", |(_, rest)| rest);
    }
    s
}

/// `text` cut at its end to fit in `max_w` pixels, with an ellipsis where it was cut.
fn fit_end(fonts: &mut Fonts, face: usize, px: u16, text: &str, max_w: f32) -> String {
    if fonts.width(face, px, text, false) <= max_w {
        return text.to_string();
    }
    let mut end = text.len();
    while let Some((i, _)) = text[..end].char_indices().next_back() {
        end = i;
        let cut = format!("{}\u{2026}", text[..end].trim_end());
        if fonts.width(face, px, &cut, false) <= max_w {
            return cut;
        }
    }
    String::new()
}

/// `text` broken at spaces into lines of at most `max_w` pixels.
fn wrap(fonts: &mut Fonts, face: usize, px: u16, text: &str, max_w: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if fonts.width(face, px, &format!("{line} {word}"), false) <= max_w => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// A made-up game for previews, whose frame rate wanders with `t` (seconds). The settings
/// window shows it in the Gaming design, as it measures no frame rate itself.
pub fn demo_fps(t: f32) -> Fps {
    let fps = 132.0 + 14.0 * (t / 3.1).sin() + 5.0 * (t * 1.7).sin();
    // Now and then a stutter.
    let hitch = if (t * 0.9).sin() > 0.97 { 2.6 } else { 1.0 };
    Fps::Game(GameFps {
        name: "Game preview".into(),
        pid: 0,
        fps,
        avg: 134.0,
        low_1: 96.0,
        low_01: 71.0,
        frame_ms: 1000.0 / fps,
        worst_ms: 1000.0 / fps * hitch * 1.15,
        refresh_hz: Some(165),
        running_secs: 3_900 + t as u64,
        api: Api::Dxgi,
    })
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

/// A label, a value right-aligned at `right`, and a bar under them: the memory rows.
#[allow(clippy::too_many_arguments)]
fn labeled_bar(fonts: &mut Fonts, cv: &mut Canvas, th: &Theme, x: i32, right: i32, baseline: f32, label: &str, value: &str, percent: f32, color: Rgb) {
    fonts.draw(cv, BOLD, 14, x as f32, baseline, label, color, Align::Left, false);
    fonts.draw(cv, UI, 14, right as f32, baseline, value, th.text, Align::Right, true);
    bar(cv, th, x, baseline as i32 + 8, right - x, 7, percent, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024 * 1024 * 1024;

    fn sample(i: u32, threads: usize) -> Snapshot {
        let f = i as f32;
        Snapshot {
            cpu_load: Some(35.0 + 30.0 * (f / 7.0).sin()),
            cpu_threads: (0..threads).map(|t| (f + t as f32 * 13.0) * 7.3 % 100.0).collect(),
            cpu_mhz: Some(4625.0),
            gpu_name: Some("AMD Radeon RX 7900 XTX".into()),
            gpu_load: Some(50.0 + 45.0 * (f / 5.0).cos()),
            gpu_temp: Some(51.0),
            gpu_mhz: Some(2450.0),
            gpu_power: Some(87.0),
            vram_used: Some(3 * GB + GB / 3),
            vram_total: Some(24 * GB),
            ram_used: 13 * GB,
            ram_total: 32 * GB,
            net_down: Some(f64::from(i % 40) * 90_000.0),
            net_up: Some(f64::from(i % 17) * 20_000.0),
            disk_used: Some((600 * GB, 1000 * GB)),
            uptime_secs: 90_000,
            fps: demo_fps(i as f32 * 0.4),
            ..Snapshot::default()
        }
    }

    #[test]
    fn designs_are_listed_once_with_existing_themes() {
        for (i, d) in DESIGNS.iter().enumerate() {
            assert_eq!(by_name(d.name), Some(d.design));
            assert_eq!(by_name(&d.name.to_uppercase()), Some(d.design));
            assert!(theme::by_name(d.theme).is_some(), "{}: unknown theme {}", d.name, d.theme);
            assert!(DESIGNS[..i].iter().all(|o| o.name != d.name && o.design != d.design), "{} twice", d.name);
        }
        assert_eq!(Design::default().name(), "classic");
    }

    #[test]
    fn gaming_draws_every_fps_state() {
        let Ok(fonts) = Fonts::system() else { return };
        let t = LocalTime { year: 2026, month: 12, day_of_week: 1, day: 21, hour: 21, minute: 7, second: 0, millis: 0 };
        let mut dash = Dashboard::new(fonts, Design::Gaming, Theme::default());
        let long = GameFps {
            name: "A Game With A Very Long Window Title That Cannot Fit (DirectX 12)".into(),
            fps: 1234.0,
            refresh_hz: None,
            ..GameFps::default()
        };
        let states = [Fps::Off, Fps::Idle, Fps::Unavailable("FPS needs the Performance Log Users group".into()), Fps::Game(long)];
        for fps in states {
            for _ in 0..3 {
                dash.update(&Snapshot { fps: fps.clone(), ..Snapshot::default() });
            }
            dash.settle();
            let frame = dash.render(&t);
            assert_eq!((frame.width, frame.height), (WIDTH, HEIGHT));
        }
    }

    #[test]
    fn gaming_shows_classic_while_no_game_is_in_front() {
        let Ok(fonts) = Fonts::system() else { return };
        let (crimson, ember) = (theme::by_name("crimson").unwrap(), theme::by_name("ember").unwrap());
        let mut dash = Dashboard::new(fonts, Design::Gaming, crimson);
        dash.set_classic_theme(ember);
        let shown = |dash: &mut Dashboard, fps: Fps| {
            dash.update(&Snapshot { fps, ..Snapshot::default() });
            dash.shown()
        };
        assert_eq!(shown(&mut dash, Fps::Idle), (Design::Classic, ember));
        assert_eq!(shown(&mut dash, demo_fps(1.0)), (Design::Gaming, crimson));
        // It says why it cannot measure.
        assert_eq!(shown(&mut dash, Fps::Unavailable("no access".into())), (Design::Gaming, crimson));
        dash.set_design(Design::Focus);
        assert_eq!(shown(&mut dash, Fps::Idle).0, Design::Focus);
    }

    #[test]
    fn names_are_cut_to_fit() {
        let Ok(mut fonts) = Fonts::system() else { return };
        assert_eq!(fit_end(&mut fonts, UI, 16, "Doom", 200.0), "Doom");
        let cut = fit_end(&mut fonts, UI, 16, "Microsoft Flight Simulator 2024", 120.0);
        assert!(cut.ends_with('\u{2026}') && fonts.width(UI, 16, &cut, false) <= 120.0, "{cut}");
        let lines = wrap(&mut fonts, UI, 12, "FPS needs the Performance Log Users group", 128.0);
        assert!(lines.len() > 1 && lines.iter().all(|l| fonts.width(UI, 12, l, false) <= 128.0), "{lines:?}");
    }

    /// Draws every design from no readings, and from 0 to 64 threads. With
    /// `TURING_DESIGN_PNGS` set to a folder, also writes one sheet per theme there.
    #[test]
    fn every_design_draws_any_readings() {
        let Ok(fonts) = Fonts::system() else { return };
        let t = LocalTime { year: 2026, month: 12, day_of_week: 4, day: 17, hour: 23, minute: 59, second: 41, millis: 0 };
        let mut dash = Dashboard::new(fonts, Design::default(), Theme::default());
        for d in DESIGNS {
            dash.render_as(d.design, Theme::default(), &t);
        }
        let dir = std::env::var_os("TURING_DESIGN_PNGS").map(std::path::PathBuf::from);
        for threads in [0, 1, 64, 16] {
            for i in 0..300 {
                dash.update(&sample(i, threads));
            }
            dash.settle();
            let themes = if threads == 16 { theme::THEMES } else { &theme::THEMES[..1] };
            for th in themes {
                let gap = 8;
                let mut sheet = image::RgbImage::new(DESIGNS.len() as u32 * (u32::from(WIDTH) + gap) - gap, u32::from(HEIGHT));
                for (n, d) in DESIGNS.iter().enumerate() {
                    let frame = dash.render_as(d.design, *th, &t);
                    assert_eq!((frame.width, frame.height), (WIDTH, HEIGHT));
                    image::imageops::replace(&mut sheet, &dash.canvas().to_image(), i64::from(n as u32 * (u32::from(WIDTH) + gap)), 0);
                }
                if let Some(dir) = &dir {
                    sheet.save(dir.join(format!("{}-{threads}.png", th.name))).unwrap();
                }
            }
        }
    }
}
