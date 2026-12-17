//! The load of every logical processor as a tile, with the GPU and memory below.
//!
//! Each tile fills from the bottom like a glass, so a change of load repaints only the rows
//! between the old and new level, plus its digits.

use super::*;

pub(super) fn draw(cv: &mut Canvas, fonts: &mut Fonts, th: &Theme, live: &Live, t: &LocalTime) {
    let snap = &live.snap;

    // CPU summary: gauge on the left, readings on the right.
    cv.rounded_rect(8.0, 8.0, 304.0, 100.0, 14.0, th.panel);
    gauge(cv, th, 60.0, 62.0, 40.0, 8.0, live.cpu.value, th.accent);
    centered_value(fonts, cv, th, 60.0, 70.0, &format!("{:.0}", live.cpu.target), 24, "%", 12, th.text);
    fonts.draw(cv, BOLD, 15, 120.0, 34.0, "CPU", th.accent, Align::Left, false);
    let time = format!("{:02}:{:02}", t.hour, t.minute);
    fonts.draw(cv, UI, 18, 298.0, 35.0, &time, th.text, Align::Right, true);
    stat_row(fonts, cv, th, 120.0, 298.0, 64.0, "CLOCK", &ghz(snap.cpu_mhz));
    match snap.cpu_temp {
        Some(c) => stat_row(fonts, cv, th, 120.0, 298.0, 90.0, "TEMP", &format!("{c:.0}\u{00B0}C")),
        None => stat_row(fonts, cv, th, 120.0, 298.0, 90.0, "PEAK", &format!("{:.0}%", live.peak())),
    }

    // One tile per thread.
    cv.rounded_rect(8.0, 114.0, 304.0, 266.0, 14.0, th.panel);
    fonts.draw(cv, UI, 12, 22.0, 134.0, "THREADS", th.dim, Align::Left, false);
    let n = live.threads.len();
    let busy = format!("{} of {n} busy", live.busy());
    fonts.draw(cv, UI, 12, 298.0, 134.0, &busy, th.dim, Align::Right, true);
    if n == 0 {
        fonts.draw(cv, UI, 14, 160.0, 256.0, "No readings per thread", th.faint, Align::Center, false);
    } else {
        tiles(fonts, cv, th, 20, 144, 280, 224, &live.threads);
    }

    // GPU and memory.
    cv.rounded_rect(8.0, 386.0, 304.0, 88.0, 14.0, th.panel);
    let w = fonts.draw(cv, BOLD, 14, 22.0, 408.0, "GPU", th.accent2, Align::Left, false);
    let note = format!("{}  {}", celsius(snap.gpu_temp), watts(snap.gpu_power));
    fonts.draw(cv, UI, 13, 22.0 + w + 10.0, 408.0, &note, th.dim, Align::Left, true);
    fonts.draw(cv, UI, 14, 298.0, 408.0, &format!("{:.0}%", live.gpu.target), th.text, Align::Right, true);
    bar(cv, th, 22, 416, 276, 7, live.gpu.value, th.accent2);
    labeled_bar(fonts, cv, th, 22, 298, 446.0, "RAM", &ram_text(snap), live.ram.value, th.accent);
}

/// Lays the threads out in a grid that fills `w` x `h`, in reading order.
#[allow(clippy::too_many_arguments)]
fn tiles(fonts: &mut Fonts, cv: &mut Canvas, th: &Theme, x: i32, y: i32, w: i32, h: i32, threads: &[Smooth]) {
    let n = threads.len() as i32;
    let cols = match n {
        0..=4 => n.clamp(1, 2),
        5..=16 => 4,
        17..=36 => 6,
        _ => 8,
    };
    let rows = (n + cols - 1) / cols;
    let gap = if cols > 6 { 4 } else { 6 };
    let tw = (w - gap * (cols - 1)) / cols;
    let th_ = ((h - gap * (rows - 1)) / rows).min(tw * 2);
    // Digits sized to the tile, and left out when they would not fit.
    let px = ((th_ as f32 * 0.36).min(tw as f32 * 0.3) as u16).clamp(9, 22);
    let base = th.panel.lerp(th.track, 0.7);
    for (i, t) in threads.iter().enumerate() {
        let (c, r) = (i as i32 % cols, i as i32 / cols);
        let (tx, ty) = (x + c * (tw + gap), y + r * (th_ + gap));
        let radius = 5.0f32.min(tw as f32 / 4.0);
        cv.rounded_rect(tx as f32, ty as f32, tw as f32, th_ as f32, radius, base);
        let level = t.value.clamp(0.0, 100.0);
        let fh = (th_ as f32 * level / 100.0).round();
        if fh >= 1.0 {
            let color = if level >= 85.0 { th.accent2 } else { th.accent };
            // Strong enough to read as a level, light enough for the digits on it.
            let fill = th.panel.lerp(color, 0.65);
            cv.rounded_rect(tx as f32, ty as f32 + th_ as f32 - fh, tw as f32, fh, radius.min(fh / 2.0), fill);
        }
        if tw >= 26 && th_ >= 22 {
            let cx = tx as f32 + tw as f32 / 2.0;
            let baseline = ty as f32 + th_ as f32 / 2.0 + f32::from(px) * 0.36;
            fonts.draw(cv, BOLD, px, cx, baseline, &format!("{:.0}", t.target), th.text, Align::Center, true);
        }
    }
}
