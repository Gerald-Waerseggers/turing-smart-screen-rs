//! The screen tools behind the command line, shared with the settings window. Each reports
//! through `out`; the ones that run for a while stop early when `stop` is set.
//!
//! All but [`list`], [`replug_now`] and [`replug_status`] open the screen's serial port, which
//! fails while a dashboard holds it.

use crate::canvas::Rgb;
use crate::device::{self, Screen};
use crate::frame::Frame;
use crate::protocol::{self, Orientation, SubRevision};
use crate::replug;
use crate::sensors::{Snapshot, adl};
use crate::signalrgb;
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Where a tool reports, one line per call.
pub type Out<'a> = &'a mut dyn FnMut(&str);

/// Lists the serial ports and marks the screen's.
pub fn list(out: Out) -> Result<()> {
    let ports = device::list_ports()?;
    if ports.is_empty() {
        out("No serial ports found.");
    }
    for p in &ports {
        let usb = p.usb.map_or("-".to_string(), |(v, d)| format!("USB {v:04X}:{d:04X}"));
        let mark = if p.is_screen() { "  <- Turing Smart Screen" } else { "" };
        out(&format!(
            "{:<6} {:<14} serial {:<16} {}{mark}",
            p.name,
            usb,
            p.serial.as_deref().unwrap_or("-"),
            p.product.as_deref().unwrap_or("")
        ));
    }
    if !ports.iter().any(|p| p.is_screen()) {
        out("The screen (USB 1A86:5722) is not connected.");
    }
    Ok(())
}

/// Identifies the connected screen.
pub fn info(port: Option<&str>, out: Out) -> Result<()> {
    let mut s = Screen::open(port)?;
    let t = Instant::now();
    let rev = s.hello()?;
    let ms = t.elapsed().as_millis();
    out(&format!("Port:    {}", s.name()));
    match rev {
        SubRevision::Turing35 => out(&format!("Model:   {} after {ms} ms", rev.describe())),
        _ => out(&format!("Model:   {} (replied in {ms} ms)", rev.describe())),
    }
    out(&format!(
        "Panel:   {}x{} RGB565, about {} KB/s, so a full frame takes {:.1} s",
        protocol::NATIVE_WIDTH,
        protocol::NATIVE_HEIGHT,
        protocol::MEASURED_BYTES_PER_SEC / 1000,
        (6.0 + f64::from(protocol::NATIVE_WIDTH) * f64::from(protocol::NATIVE_HEIGHT) * 2.0)
            / f64::from(protocol::MEASURED_BYTES_PER_SEC)
    ));
    Ok(())
}

/// A color name (black, white, red, green, blue, orange) or `rrggbb` hex value.
pub fn parse_color(s: &str) -> Result<Rgb> {
    let named = match s.to_ascii_lowercase().as_str() {
        "black" => Some(Rgb(0, 0, 0)),
        "white" => Some(Rgb(255, 255, 255)),
        "red" => Some(Rgb(255, 0, 0)),
        "green" => Some(Rgb(0, 255, 0)),
        "blue" => Some(Rgb(0, 0, 255)),
        "orange" => Some(Rgb(255, 122, 0)),
        _ => None,
    };
    named.or_else(|| Rgb::parse_hex(s)).with_context(|| format!("'{s}' is not a color name or rrggbb hex value"))
}

/// Turns the backlight on at `brightness` percent, when given. A dashboard that stopped with
/// its backlight dimmed leaves the panel dark otherwise.
fn light(s: &mut Screen, brightness: Option<u8>) -> Result<()> {
    s.screen_on()?;
    if let Some(b) = brightness {
        s.set_brightness(b)?;
    }
    Ok(())
}

/// Fills the screen with one color.
pub fn fill(port: Option<&str>, color: Rgb, brightness: Option<u8>, out: Out) -> Result<()> {
    let mut s = Screen::open(port)?;
    light(&mut s, brightness)?;
    s.set_orientation(Orientation::Portrait)?;
    let (w, h) = s.size();
    let t = Instant::now();
    s.blit(0, 0, w, h, &Frame::new(w, h, color.to_565()).pixels)?;
    out(&format!("Filled in {:.1} s", t.elapsed().as_secs_f64()));
    Ok(())
}

/// Shows a PNG or JPEG image, letterboxed, or cropped to fill the screen.
pub fn show_image(
    port: Option<&str>,
    path: &Path,
    fill: bool,
    orientation: Orientation,
    brightness: Option<u8>,
    out: Out,
) -> Result<()> {
    let (w, h) = orientation.size();
    let frame = Frame::load_image(path, w, h, fill)?;
    let mut s = Screen::open(port)?;
    light(&mut s, brightness)?;
    s.set_orientation(orientation)?;
    let t = Instant::now();
    s.blit(0, 0, w, h, &frame.pixels)?;
    out(&format!("Shown in {:.1} s", t.elapsed().as_secs_f64()));
    Ok(())
}

/// The firmware's own clear to white.
pub fn clear_white(port: Option<&str>, brightness: Option<u8>) -> Result<()> {
    let mut s = Screen::open(port)?;
    light(&mut s, brightness)?;
    s.clear_white()
}

/// The firmware's own fill to black (the vendor lists it as untested).
pub fn to_black(port: Option<&str>, brightness: Option<u8>) -> Result<()> {
    let mut s = Screen::open(port)?;
    light(&mut s, brightness)?;
    s.to_black()
}

/// Reboots the panel, which also unsticks it.
pub fn reset(port: Option<&str>, out: Out) -> Result<()> {
    let s = Screen::open(port)?;
    out(&format!("Rebooting the panel on {}...", s.name()));
    let t = Instant::now();
    let r = s.reboot();
    match (r.dropped_off, r.port) {
        (true, Some(p)) => out(&format!("Rebooted; back on {p} after {:.1} s.", t.elapsed().as_secs_f64())),
        (true, None) => out("The panel dropped off USB and has not come back yet."),
        (false, _) => out("The panel did not drop off USB, so it may not have rebooted."),
    }
    Ok(())
}

/// Power-cycles the screen's USB port, as if it had been replugged. Works while a dashboard
/// runs: it reconnects by itself.
pub fn replug_now(out: Out) -> Result<()> {
    let before = replug::arrival_time();
    let t = Instant::now();
    let method = replug::request()?;
    out(&format!("Power-cycling the screen's USB port {}...", method.describe()));
    if !replug::wait_for_arrival(before, Duration::from_secs(10)) {
        bail!("the screen did not come back on USB within 10 s");
    }
    let back = t.elapsed().as_secs_f64();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut port = None;
    while port.is_none() && Instant::now() < deadline {
        port = device::find_screen_port()?;
        if port.is_none() {
            thread::sleep(Duration::from_millis(100));
        }
    }
    match port {
        Some(p) => out(&format!("Back on USB after {back:.1} s, as {p}.")),
        None => out(&format!("Back on USB after {back:.1} s, but its serial port has not appeared yet.")),
    }
    Ok(())
}

/// Reports the screen's USB port, whether its USB responds and whether replug is set up.
pub fn replug_status(out: Out) -> Result<()> {
    match replug::screen_port_status() {
        Ok((screen, p)) => {
            out(&format!("Screen: {} on port {} of {}", screen.instance_id, screen.port, screen.hub_id));
            out(&format!(
                "Hub reports: {:04X}:{:04X} at address {}, connection status {}",
                p.vid, p.pid, p.address, p.status
            ));
        }
        Err(e) => out(&format!("Screen: {e:#}")),
    }
    match device::find_screen_port()? {
        Some(name) => match serialport::new(&name, protocol::BAUD).timeout(Duration::from_secs(2)).open() {
            Ok(_) => out(&format!("{name}: opens, so its USB is responding")),
            Err(e) if e.to_string().contains("Access is denied") => {
                out(&format!("{name}: in use by another program (a dashboard or Turing System Monitor?)"))
            }
            Err(e) => out(&format!("{name}: {e}")),
        },
        None => out("No serial port for the screen."),
    }
    out(&format!("This process runs as administrator: {}", if replug::is_elevated() { "yes" } else { "no" }));
    if replug::task_installed() {
        out(&format!("Replug task: installed ({})", replug::install_dir().join(replug::HELPER_EXE).display()));
    } else {
        out("Replug task: not installed (`turing-screen replug --install` sets it up)");
    }
    if signalrgb::running() {
        out(signalrgb::ADVICE);
    }
    Ok(())
}

/// A bitmap size, `WxH`.
pub fn parse_size(s: &str) -> Result<(u16, u16), String> {
    let (w, h) = s.split_once(['x', 'X']).ok_or("expected WxH, e.g. 16x4")?;
    let w: u16 = w.trim().parse().map_err(|_| "bad width")?;
    let h: u16 = h.trim().parse().map_err(|_| "bad height")?;
    if w == 0 || h == 0 || w > protocol::NATIVE_WIDTH || h > protocol::NATIVE_HEIGHT {
        return Err(format!("size must be within {}x{}", protocol::NATIVE_WIDTH, protocol::NATIVE_HEIGHT));
    }
    Ok((w, h))
}

/// Diagnostic: sends bitmaps of one size, at random 4-pixel-aligned places and in random
/// colors, as fast as the pacing allows, and stops at the first failure. Then checks whether
/// the port can be opened again from this process.
pub fn stress(
    port: Option<&str>,
    (w, h): (u16, u16),
    seconds: u64,
    gap_ms: f64,
    pause_ms: f64,
    stop: &AtomicBool,
    out: Out,
) -> Result<()> {
    let mut s = Screen::open(port)?;
    s.set_pace(Duration::from_secs_f64(gap_ms.clamp(0.0, 100.0) / 1000.0));
    s.initialize(70, Orientation::Portrait, false)?;
    let (sw, sh) = s.size();
    let name = s.name().to_string();
    let mut rng = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos() as u64 | 1;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut px = vec![0u8; usize::from(w) * usize::from(h) * 2];
    let pause = Duration::from_secs_f64(pause_ms.clamp(0.0, 1000.0) / 1000.0);
    out(&format!(
        "Stressing {name} with {w}x{h} bitmaps ({} bytes each), {gap_ms} ms gaps, {pause_ms} ms pause, up to {seconds} s.",
        px.len()
    ));
    let start = Instant::now();
    let mut report = start;
    let mut count = 0u64;
    while !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(seconds) {
        let x = (next() % u64::from((sw - w) / 4 + 1)) as u16 * 4;
        let y = (next() % u64::from((sh - h) / 4 + 1)) as u16 * 4;
        let c = (next() as u16).to_le_bytes();
        for p in px.as_chunks_mut::<2>().0 {
            *p = c;
        }
        if let Err(e) = s.bitmap(x, y, w, h, &px) {
            out(&format!(
                "FAILED after {count} bitmaps and {} writes, {:.1} s in, at {}: {e:#}",
                s.writes(),
                start.elapsed().as_secs_f64(),
                clock()
            ));
            drop(s);
            thread::sleep(Duration::from_secs(1));
            match serialport::new(&name, protocol::BAUD).timeout(Duration::from_secs(2)).open() {
                Ok(_) => out(&format!("Reopening {name} from this process 1 s later: ok")),
                Err(e) => out(&format!("Reopening {name} from this process 1 s later: {e}")),
            }
            return Ok(());
        }
        count += 1;
        if !pause.is_zero() {
            thread::sleep(pause);
        }
        if report.elapsed() >= Duration::from_secs(10) {
            report = Instant::now();
            let t = start.elapsed().as_secs_f64();
            out(&format!("{t:6.1} s: {count} bitmaps ({:.0}/s), {} writes", count as f64 / t, s.writes()));
        }
    }
    let t = start.elapsed().as_secs_f64();
    out(&format!("No failure: {count} bitmaps in {t:.1} s ({:.0}/s), {} writes.", count as f64 / t, s.writes()));
    Ok(())
}

fn clock() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("{:02}:{:02}:{:02} UTC", secs / 3600 % 24, secs / 60 % 60, secs % 60)
}

fn opt<T>(v: Option<T>, f: impl Fn(T) -> String) -> String {
    v.map_or("--".to_string(), f)
}

fn rate(b: f64) -> String {
    if b >= 1024.0 * 1024.0 { format!("{:.1} MB/s", b / 1024.0 / 1024.0) } else { format!("{:.0} KB/s", b / 1024.0) }
}

/// The sensor readings, one line per device, as `turing-screen sensors` prints them.
pub fn describe_snapshot(s: &Snapshot) -> Vec<String> {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let threads: Vec<String> = s.cpu_threads.iter().map(|v| format!("{v:.0}")).collect();
    vec![
        format!(
            "CPU      {} load   {} effective clock   {} temperature",
            opt(s.cpu_load, |v| format!("{v:.1} %")),
            opt(s.cpu_mhz, |v| format!("{:.2} GHz", v / 1000.0)),
            opt(s.cpu_temp, |v| format!("{v:.0} C"))
        ),
        format!("Threads  [{}] %", threads.join(" ")),
        format!(
            "GPU      {}: {} load   {} temperature   {} clock   {} power   {} fan",
            s.gpu_name.as_deref().unwrap_or("?"),
            opt(s.gpu_load, |v| format!("{v:.0} %")),
            opt(s.gpu_temp, |v| format!("{v:.0} C")),
            opt(s.gpu_mhz, |v| format!("{v:.0} MHz")),
            opt(s.gpu_power, |v| format!("{v:.0} W")),
            opt(s.gpu_fan_rpm, |v| format!("{v:.0} rpm"))
        ),
        format!(
            "VRAM     {} of {}",
            opt(s.vram_used, |v| format!("{:.2} GB", v as f64 / GB)),
            opt(s.vram_total, |v| format!("{:.1} GB", v as f64 / GB))
        ),
        format!("RAM      {:.1} of {:.1} GB", s.ram_used as f64 / GB, s.ram_total as f64 / GB),
        format!("Disk C:  {}", opt(s.disk_used, |(u, t)| format!("{:.0} of {:.0} GB", u as f64 / GB, t as f64 / GB))),
        format!("Disk IO  {} read   {} write", opt(s.disk_read, rate), opt(s.disk_write, rate)),
        format!("Network  {} down   {} up", opt(s.net_down, rate), opt(s.net_up, rate)),
        format!("Uptime   {} h {:02} min", s.uptime_secs / 3600, s.uptime_secs / 60 % 60),
    ]
}

/// Lists every AMD ADL sensor each GPU reports.
pub fn adl_dump(out: Out) -> Result<()> {
    let Some(a) = adl::Adl::load() else {
        out("AMD ADL (atiadlxx.dll) is not available.");
        return Ok(());
    };
    for ad in &a.adapters {
        out(&format!("Adapter {} on bus {}: {}", ad.index, ad.bus, ad.name));
        match a.query(ad.index) {
            Some(log) => {
                for (i, v) in log.values.iter().enumerate() {
                    if let Some(v) = v {
                        out(&format!("  [{i:3}] {:<26} {v}", adl::sensor_name(i)));
                    }
                }
            }
            None => out("  (no PM log)"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colors_and_sizes() {
        assert_eq!(parse_color("Orange").unwrap(), Rgb(255, 122, 0));
        assert_eq!(parse_color("102030").unwrap(), Rgb(0x10, 0x20, 0x30));
        assert!(parse_color("nope").is_err());
        assert_eq!(parse_size("16x4"), Ok((16, 4)));
        assert!(parse_size("0x4").is_err());
        assert!(parse_size("400x4").is_err());
    }
}
