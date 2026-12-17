//! CPU and GPU load in numbers big enough to read across a room.
//!
//! The big numbers change once per sensor sample, a few digit-sized bitmaps at a time; the
//! bars under them animate.

use super::*;

const BLOCK_H: f32 = 186.0;

pub(super) fn draw(cv: &mut Canvas, fonts: &mut Fonts, th: &Theme, live: &Live, t: &LocalTime) {
    let snap = &live.snap;

    // Header: time and date.
    let time = format!("{:02}:{:02}", t.hour, t.minute);
    fonts.draw(cv, UI, 40, 16.0, 44.0, &time, th.text, Align::Left, true);
    fonts.draw(cv, UI, 16, 304.0, 40.0, &short_date(t), th.dim, Align::Right, false);

    let first = match snap.cpu_temp {
        Some(c) => ("TEMP", format!("{c:.0}\u{00B0}C")),
        None => ("PEAK", format!("{:.0}%", live.peak())),
    };
    let busy = ("BUSY", format!("{}/{}", live.busy(), live.threads.len()));
    block(fonts, cv, th, 54.0, "CPU", th.accent, &ghz(snap.cpu_mhz), live.cpu, [first, busy]);

    let gpu_stats = [("TEMP", celsius(snap.gpu_temp)), ("POWER", watts(snap.gpu_power))];
    block(fonts, cv, th, 246.0, "GPU", th.accent2, &ghz(snap.gpu_mhz), live.gpu, gpu_stats);

    // Memory.
    cv.rounded_rect(8.0, 438.0, 304.0, 36.0, 12.0, th.panel);
    fonts.draw(cv, BOLD, 13, 22.0, 461.0, "RAM", th.accent, Align::Left, false);
    fonts.draw(cv, UI, 14, 150.0, 461.0, &ram_text(snap), th.text, Align::Right, true);
    fonts.draw(cv, BOLD, 13, 170.0, 461.0, "VRAM", th.accent2, Align::Left, false);
    fonts.draw(cv, UI, 14, 298.0, 461.0, &vram_text(snap), th.text, Align::Right, true);
}

/// A panel with a title and clock speed, the load as a big number with a bar, and two
/// readings.
#[allow(clippy::too_many_arguments)]
fn block(
    fonts: &mut Fonts,
    cv: &mut Canvas,
    th: &Theme,
    top: f32,
    title: &str,
    color: Rgb,
    clock: &str,
    load: Smooth,
    stats: [(&str, String); 2],
) {
    cv.rounded_rect(8.0, top, 304.0, BLOCK_H, 16.0, th.panel);
    fonts.draw(cv, BOLD, 16, 22.0, top + 30.0, title, color, Align::Left, false);
    fonts.draw(cv, UI, 15, 298.0, top + 30.0, clock, th.dim, Align::Right, true);
    centered_value(fonts, cv, th, 160.0, top + 122.0, &format!("{:.0}", load.target), 100, "%", 34, th.text);
    bar(cv, th, 22, (top + 138.0) as i32, 276, 10, load.value, color);
    let [(l1, v1), (l2, v2)] = &stats;
    stat_row(fonts, cv, th, 22.0, 140.0, top + 172.0, l1, v1);
    stat_row(fonts, cv, th, 170.0, 298.0, top + 172.0, l2, v2);
}
