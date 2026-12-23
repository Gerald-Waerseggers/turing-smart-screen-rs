//! The first design: gauges for the CPU and GPU, then memory, disk and network panels.

use super::*;

pub(super) struct Classic {
    down: Sweep,
    up: Sweep,
}

impl Classic {
    pub(super) fn new() -> Self {
        Self { down: Sweep::new(132, 64.0 * 1024.0), up: Sweep::new(132, 64.0 * 1024.0) }
    }

    pub(super) fn sample(&mut self, s: &Snapshot) {
        self.down.push(s.net_down.unwrap_or(0.0) as f32);
        self.up.push(s.net_up.unwrap_or(0.0) as f32);
    }

    pub(super) fn draw(&self, cv: &mut Canvas, fonts: &mut Fonts, th: &Theme, live: &Live, t: &LocalTime) {
        let snap = &live.snap;

        // Header: clock, date, uptime.
        let time = format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second);
        fonts.draw(cv, UI, 42, 14.0, 42.0, &time, th.text, Align::Left, true);
        fonts.draw(cv, UI, 16, 306.0, 21.0, &short_date(t), th.dim, Align::Right, false);
        fonts.draw(cv, UI, 14, 306.0, 41.0, &uptime(snap.uptime_secs), th.faint, Align::Right, true);

        // CPU panel.
        cv.rounded_rect(8.0, 52.0, 304.0, 178.0, 14.0, th.panel);
        fonts.draw(cv, BOLD, 15, 22.0, 76.0, "CPU", th.accent, Align::Left, false);
        gauge(cv, th, 88.0, 154.0, 66.0, 12.0, live.cpu.value, th.accent);
        centered_value(fonts, cv, th, 88.0, 168.0, &format!("{:.0}", live.cpu.target), 44, "%", 18, th.text);
        fonts.draw(cv, UI, 15, 88.0, 214.0, &ghz(snap.cpu_mhz), th.dim, Align::Center, true);
        stat_row(fonts, cv, th, 170.0, 298.0, 84.0, "PEAK", &format!("{:.0}%", live.peak()));
        match snap.cpu_temp {
            Some(c) => stat_row(fonts, cv, th, 170.0, 298.0, 108.0, "TEMP", &format!("{c:.0}\u{00B0}C")),
            // The temperature needs the helper of `crate::cputemp`.
            None => {
                let busy = format!("{}/{}", live.busy(), live.threads.len());
                stat_row(fonts, cv, th, 170.0, 298.0, 108.0, "BUSY", &busy);
            }
        }
        thread_bars(cv, th, 168, 122, 128, 92, &live.threads);

        gpu_panel(cv, fonts, th, live);

        // Memory and disk.
        cv.rounded_rect(8.0, 358.0, 304.0, 48.0, 14.0, th.panel);
        labeled_bar(fonts, cv, th, 22, 186, 378.0, "RAM", &ram_text(snap), live.ram.value, th.accent);
        let disk = format!("{:.0}%", live.disk.target);
        labeled_bar(fonts, cv, th, 202, 298, 378.0, "SSD", &disk, live.disk.value, th.accent2);

        // Network.
        cv.rounded_rect(8.0, 412.0, 304.0, 62.0, 14.0, th.panel);
        fonts.draw(cv, UI, 12, 22.0, 430.0, "DOWN", th.dim, Align::Left, false);
        fonts.draw(cv, UI, 14, 154.0, 430.0, &rate(snap.net_down), th.text, Align::Right, true);
        self.down.draw(cv, th, th.bg, 22, 436, 30, th.accent);
        fonts.draw(cv, UI, 12, 166.0, 430.0, "UP", th.dim, Align::Left, false);
        fonts.draw(cv, UI, 14, 298.0, 430.0, &rate(snap.net_up), th.text, Align::Right, true);
        self.up.draw(cv, th, th.bg, 166, 436, 30, th.accent2);
    }
}

/// The GPU panel, below the top panel: load gauge, temperature, power and VRAM. Gaming has it
/// too.
pub(super) fn gpu_panel(cv: &mut Canvas, fonts: &mut Fonts, th: &Theme, live: &Live) {
    let snap = &live.snap;
    cv.rounded_rect(8.0, 236.0, 304.0, 116.0, 14.0, th.panel);
    let title_w = fonts.draw(cv, BOLD, 15, 22.0, 260.0, "GPU", th.accent2, Align::Left, false);
    if let Some(name) = &snap.gpu_name {
        // Up to the TEMP label.
        let x = 22.0 + title_w + 8.0;
        let name = fit_tail(fonts, UI, 13, short_gpu_name(name), 122.0 - x);
        fonts.draw(cv, UI, 13, x, 259.0, name, th.faint, Align::Left, false);
    }
    gauge(cv, th, 72.0, 308.0, 42.0, 9.0, live.gpu.value, th.accent2);
    centered_value(fonts, cv, th, 72.0, 317.0, &format!("{:.0}", live.gpu.target), 26, "%", 13, th.text);
    fonts.draw(cv, UI, 12, 72.0, 346.0, &ghz(snap.gpu_mhz), th.dim, Align::Center, true);
    stat_cell(fonts, cv, th, 128.0, 284.0, "TEMP", &celsius(snap.gpu_temp));
    stat_cell(fonts, cv, th, 216.0, 284.0, "POWER", &watts(snap.gpu_power));
    fonts.draw(cv, UI, 12, 128.0, 318.0, "VRAM", th.dim, Align::Left, false);
    fonts.draw(cv, UI, 14, 298.0, 318.0, &vram_text(snap), th.text, Align::Right, true);
    bar(cv, th, 128, 326, 170, 7, live.vram.value, th.accent2);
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
