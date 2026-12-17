//! A large clock and date, with small CPU, GPU and memory gauges.
//!
//! The big digits change once a minute; the seconds bar grows a few pixels each second.

use super::*;

const WEEKDAYS: [&str; 7] = ["SUNDAY", "MONDAY", "TUESDAY", "WEDNESDAY", "THURSDAY", "FRIDAY", "SATURDAY"];
const MONTH_NAMES: [&str; 12] = [
    "JANUARY",
    "FEBRUARY",
    "MARCH",
    "APRIL",
    "MAY",
    "JUNE",
    "JULY",
    "AUGUST",
    "SEPTEMBER",
    "OCTOBER",
    "NOVEMBER",
    "DECEMBER",
];

pub(super) fn draw(cv: &mut Canvas, fonts: &mut Fonts, th: &Theme, live: &Live, t: &LocalTime) {
    let snap = &live.snap;

    // Day, time, seconds and date.
    let day = WEEKDAYS[usize::from(t.day_of_week % 7)];
    fonts.draw(cv, BOLD, 20, 160.0, 104.0, day, th.accent, Align::Center, false);
    let time = format!("{:02}:{:02}", t.hour, t.minute);
    fonts.draw(cv, UI, 108, 160.0, 222.0, &time, th.text, Align::Center, true);
    bar(cv, th, 40, 242, 240, 6, f32::from(t.second) / 60.0 * 100.0, th.accent);
    let date = format!("{} {} {}", t.day, MONTH_NAMES[usize::from(t.month.clamp(1, 12) - 1)], t.year);
    fonts.draw(cv, UI, 20, 160.0, 288.0, &date, th.dim, Align::Center, false);

    // Three small gauges.
    cv.rounded_rect(8.0, 324.0, 304.0, 150.0, 16.0, th.panel);
    let cpu_note = match snap.cpu_temp {
        Some(c) => format!("{c:.0}\u{00B0}C"),
        None => ghz(snap.cpu_mhz),
    };
    mini_gauge(fonts, cv, th, 60.0, "CPU", live.cpu, th.accent, &cpu_note);
    mini_gauge(fonts, cv, th, 160.0, "GPU", live.gpu, th.accent2, &celsius(snap.gpu_temp));
    let ram_note = format!("{:.1} GB", gib(snap.ram_used));
    mini_gauge(fonts, cv, th, 260.0, "RAM", live.ram, th.accent, &ram_note);
}

#[allow(clippy::too_many_arguments)]
fn mini_gauge(fonts: &mut Fonts, cv: &mut Canvas, th: &Theme, cx: f32, label: &str, v: Smooth, color: Rgb, note: &str) {
    gauge(cv, th, cx, 390.0, 38.0, 7.0, v.value, color);
    centered_value(fonts, cv, th, cx, 398.0, &format!("{:.0}", v.target), 22, "%", 11, th.text);
    fonts.draw(cv, BOLD, 13, cx, 445.0, label, color, Align::Center, false);
    fonts.draw(cv, UI, 13, cx, 463.0, note, th.dim, Align::Center, true);
}
