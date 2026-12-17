//! Oscilloscope graphs of the last minutes of CPU, GPU and network activity.
//!
//! Each graph is one column per sensor sample, so with samples every 500 ms the CPU and GPU
//! graphs span 138 s.

use super::*;

const GRAPH_W: usize = 276;
const NET_W: usize = 132;

pub(super) struct History {
    cpu: Sweep,
    gpu: Sweep,
    down: Sweep,
    up: Sweep,
}

impl History {
    pub(super) fn new() -> Self {
        Self {
            cpu: Sweep::new(GRAPH_W, 100.0),
            gpu: Sweep::new(GRAPH_W, 100.0),
            down: Sweep::new(NET_W, 64.0 * 1024.0),
            up: Sweep::new(NET_W, 64.0 * 1024.0),
        }
    }

    pub(super) fn sample(&mut self, s: &Snapshot) {
        self.cpu.push(s.cpu_load.unwrap_or(0.0));
        self.gpu.push(s.gpu_load.unwrap_or(0.0));
        self.down.push(s.net_down.unwrap_or(0.0) as f32);
        self.up.push(s.net_up.unwrap_or(0.0) as f32);
    }

    pub(super) fn draw(&self, cv: &mut Canvas, fonts: &mut Fonts, th: &Theme, live: &Live, t: &LocalTime) {
        let snap = &live.snap;

        // Header: time and date.
        let time = format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second);
        fonts.draw(cv, UI, 30, 16.0, 36.0, &time, th.text, Align::Left, true);
        fonts.draw(cv, UI, 15, 304.0, 33.0, &short_date(t), th.dim, Align::Right, false);

        let cpu_note = match snap.cpu_temp {
            Some(c) => format!("{c:.0}\u{00B0}C  {}", ghz(snap.cpu_mhz)),
            None => ghz(snap.cpu_mhz),
        };
        graph_panel(fonts, cv, th, 46.0, "CPU", th.accent, &self.cpu, live.cpu.target, &cpu_note);
        let gpu_note = format!("{}  {}", celsius(snap.gpu_temp), watts(snap.gpu_power));
        graph_panel(fonts, cv, th, 180.0, "GPU", th.accent2, &self.gpu, live.gpu.target, &gpu_note);

        // Network.
        cv.rounded_rect(8.0, 314.0, 304.0, 100.0, 14.0, th.panel);
        fonts.draw(cv, UI, 12, 22.0, 336.0, "DOWN", th.dim, Align::Left, false);
        fonts.draw(cv, BOLD, 15, 154.0, 336.0, &rate(snap.net_down), th.text, Align::Right, true);
        self.down.draw(cv, th, th.panel, 22, 346, 56, th.accent);
        fonts.draw(cv, UI, 12, 166.0, 336.0, "UP", th.dim, Align::Left, false);
        fonts.draw(cv, BOLD, 15, 298.0, 336.0, &rate(snap.net_up), th.text, Align::Right, true);
        self.up.draw(cv, th, th.panel, 166, 346, 56, th.accent2);

        // Memory.
        cv.rounded_rect(8.0, 420.0, 304.0, 54.0, 14.0, th.panel);
        labeled_bar(fonts, cv, th, 22, 150, 442.0, "RAM", &ram_text(snap), live.ram.value, th.accent);
        labeled_bar(fonts, cv, th, 170, 298, 442.0, "VRAM", &vram_text(snap), live.vram.value, th.accent2);
    }
}

/// A panel with a title, a note, the load and its graph.
#[allow(clippy::too_many_arguments)]
fn graph_panel(fonts: &mut Fonts, cv: &mut Canvas, th: &Theme, top: f32, title: &str, color: Rgb, sweep: &Sweep, load: f32, note: &str) {
    cv.rounded_rect(8.0, top, 304.0, 128.0, 14.0, th.panel);
    let w = fonts.draw(cv, BOLD, 15, 22.0, top + 25.0, title, color, Align::Left, false);
    fonts.draw(cv, UI, 13, 22.0 + w + 10.0, top + 24.0, note, th.dim, Align::Left, true);
    fonts.draw(cv, BOLD, 20, 298.0, top + 26.0, &format!("{load:.0}%"), th.text, Align::Right, true);
    let (x, y, h) = (22, top as i32 + 38, 78);
    // A dotted line at half load, drawn first so the graph covers it.
    for gx in (x..x + GRAPH_W as i32).step_by(4) {
        cv.fill_rect(gx, y + h / 2, 2, 1, th.track);
    }
    sweep.draw(cv, th, th.panel, x, y, h, color);
}
