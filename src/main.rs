//! Command-line front end for the Turing Smart Screen 3.5" driver.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};
use turing_screen::canvas::Rgb;
use turing_screen::cli::{RunArgs, parse_orientation, theme_parser};
use turing_screen::device::{self, Screen};
use turing_screen::diff::DiffConfig;
use turing_screen::frame::Frame;
use turing_screen::protocol::{self, Orientation, SubRevision};
use turing_screen::sensors::{Sensors, Snapshot, adl};
use turing_screen::settings::{self, Settings};
use turing_screen::{app, replug, shutdown, theme};

#[derive(Parser)]
#[command(name = "turing-screen", version, about)]
struct Cli {
    /// Serial port of the screen, e.g. COM3. Found by its USB ID when omitted.
    #[arg(long, global = true)]
    port: Option<String>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the system-monitor dashboard (the default).
    Run(RunArgs),
    /// List serial ports and show which one is the screen.
    List,
    /// Identify the connected screen.
    Info,
    /// Measure the panel's throughput and update latency.
    Bench {
        /// Fewer repetitions.
        #[arg(long)]
        quick: bool,
    },
    /// Animated demo of partial updates.
    Demo {
        #[arg(long, default_value_t = 30)]
        fps: u32,
        #[arg(long, default_value_t = 60)]
        seconds: u64,
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u8).range(0..=100))]
        brightness: u8,
    },
    /// Show a PNG or JPEG image.
    Image {
        path: PathBuf,
        /// Crop to fill the screen instead of letterboxing.
        #[arg(long)]
        fill: bool,
        #[arg(long, default_value = "portrait", value_parser = parse_orientation)]
        orientation: Orientation,
    },
    /// Fill the screen with one color: a name or hex, e.g. `fill ff7a00`.
    Fill { color: String },
    /// Set the backlight brightness in percent.
    Brightness {
        #[arg(value_parser = clap::value_parser!(u8).range(0..=100))]
        percent: u8,
    },
    /// Turn the backlight on.
    On,
    /// Turn the backlight off (SCREEN_OFF). On the test unit the panel then stopped answering
    /// on USB until replugged; `brightness 0` is the safe alternative.
    Off,
    /// Firmware clear to white.
    Clear,
    /// Firmware fill to black (the vendor marks it untested).
    Black,
    /// Reboot the panel. Also recovers it when it is stuck mid-transfer.
    Reset,
    /// Power-cycle the screen's USB port, as if it had been unplugged and plugged back in.
    /// Brings back a panel whose USB has locked up. Needs administrator rights, or the
    /// scheduled task that `--install` sets up once.
    Replug {
        /// Set up the scheduled task that lets turing-screen and its dashboard replug the
        /// screen without administrator rights. Asks for administrator rights once.
        #[arg(long, conflicts_with_all = ["uninstall", "status"])]
        install: bool,
        /// Remove that task and its helper.
        #[arg(long, conflicts_with = "status")]
        uninstall: bool,
        /// Only report the screen's USB port and whether replug is set up.
        #[arg(long)]
        status: bool,
    },
    /// Print the sensor readings the dashboard uses.
    Sensors {
        /// List every AMD ADL sensor each GPU reports.
        #[arg(long)]
        adl_dump: bool,
        /// Keep printing every second.
        #[arg(long)]
        watch: bool,
    },
    /// Diagnostic: send bitmaps of one size at random places until the panel fails.
    Stress {
        /// Bitmap size in pixels, WxH.
        #[arg(long, default_value = "16x4", value_parser = parse_size)]
        size: (u16, u16),
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 180)]
        seconds: u64,
        /// Minimum gap between writes in milliseconds.
        #[arg(long, default_value_t = 1.0)]
        gap_ms: f64,
        /// Extra pause after each bitmap in milliseconds.
        #[arg(long, default_value_t = 0.0)]
        pause_ms: f64,
    },
    /// Render the dashboard to a PNG without a screen.
    Preview {
        #[arg(default_value = "preview.png")]
        out: PathBuf,
        /// Color theme [default: from the settings file, else ember].
        #[arg(long, ignore_case = true, value_parser = theme_parser())]
        theme: Option<String>,
        /// Also run the dashboard for this many seconds and report the link load it needs.
        #[arg(long, default_value_t = 0)]
        simulate: u64,
        #[arg(long, default_value_t = 20)]
        fps: u32,
        /// Override the diff engine's per-command cost, in bytes.
        #[arg(long)]
        command_cost: Option<u32>,
        /// Override the smallest bitmap the diff engine sends, in pixels.
        #[arg(long)]
        min_pixels: Option<u32>,
        /// Override the diff engine's tile edge, in pixels.
        #[arg(long)]
        tile: Option<u16>,
        /// Simulated gap between writes, in milliseconds.
        #[arg(long, default_value_t = 1.0)]
        gap_ms: f64,
        /// Simulated rest after each bitmap, in milliseconds.
        #[arg(long, default_value_t = 0.0)]
        settle_ms: f64,
        /// Simulated cap on updates per second (0 = none).
        #[arg(long, default_value_t = 0.0)]
        max_rate: f64,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    shutdown::install_console_handler();
    let result = dispatch(cli);
    shutdown::mark_done();
    result
}

fn dispatch(cli: Cli) -> Result<()> {
    let port = cli.port.as_deref();
    let mut out = |m: &str| println!("{m}");
    match cli.command.unwrap_or_else(|| Cmd::Run(RunArgs::default())) {
        Cmd::Run(args) => {
            if !shutdown::single_instance("turing-screen-dashboard") {
                bail!("another turing-screen dashboard is already running");
            }
            app::run_dashboard(&args.options(cli.port.clone()), shutdown::quit_flag(), &mut out)
        }
        Cmd::List => list(),
        Cmd::Info => info(port),
        Cmd::Bench { quick } => app::bench(port, quick, &mut out),
        Cmd::Demo { fps, seconds, brightness } => {
            app::demo(port, fps, seconds, brightness, shutdown::quit_flag(), &mut out)
        }
        Cmd::Image { path, fill, orientation } => show_image(port, &path, fill, orientation),
        Cmd::Fill { color } => fill(port, &color),
        Cmd::Brightness { percent } => Screen::open(port)?.set_brightness(percent),
        Cmd::On => Screen::open(port)?.screen_on(),
        Cmd::Off => Screen::open(port)?.screen_off(),
        Cmd::Clear => Screen::open(port)?.clear_white(),
        Cmd::Black => Screen::open(port)?.to_black(),
        Cmd::Reset => reset(port),
        Cmd::Replug { install, uninstall, status } => replug_cmd(install, uninstall, status),
        Cmd::Sensors { adl_dump, watch } => sensors(adl_dump, watch),
        Cmd::Stress { size, seconds, gap_ms, pause_ms } => stress(port, size, seconds, gap_ms, pause_ms),
        Cmd::Preview { out: path, theme, simulate, fps, command_cost, min_pixels, tile, gap_ms, settle_ms, max_rate } => {
            let theme = match theme.as_deref().and_then(theme::by_name) {
                Some(t) => t,
                None => settings::path()
                    .and_then(|p| Settings::load_from(&p).ok().flatten())
                    .map(|s| s.theme())
                    .unwrap_or_default(),
            };
            let d = DiffConfig::default();
            let cfg = DiffConfig {
                command_cost: command_cost.unwrap_or(d.command_cost),
                min_pixels: min_pixels.unwrap_or(d.min_pixels),
                tile: tile.unwrap_or(d.tile),
                ..d
            };
            let link = app::SimLink {
                pace: Duration::from_secs_f64(gap_ms.clamp(0.0, 100.0) / 1000.0),
                settle: Duration::from_secs_f64(settle_ms.clamp(0.0, 1000.0) / 1000.0),
                max_rate,
            };
            app::preview(&path, theme, simulate, fps, cfg, link, &mut out)
        }
    }
}

fn list() -> Result<()> {
    let ports = device::list_ports()?;
    if ports.is_empty() {
        println!("No serial ports found.");
    }
    for p in &ports {
        let usb = p.usb.map_or("-".to_string(), |(v, d)| format!("USB {v:04X}:{d:04X}"));
        let mark = if p.is_screen() { "  <- Turing Smart Screen" } else { "" };
        println!(
            "{:<6} {:<14} serial {:<16} {}{mark}",
            p.name,
            usb,
            p.serial.as_deref().unwrap_or("-"),
            p.product.as_deref().unwrap_or("")
        );
    }
    if !ports.iter().any(|p| p.is_screen()) {
        println!("The screen (USB 1A86:5722) is not connected.");
    }
    Ok(())
}

fn info(port: Option<&str>) -> Result<()> {
    let mut s = Screen::open(port)?;
    let t = Instant::now();
    let rev = s.hello()?;
    let ms = t.elapsed().as_millis();
    println!("Port:    {}", s.name());
    match rev {
        SubRevision::Turing35 => println!("Model:   {} after {ms} ms", rev.describe()),
        _ => println!("Model:   {} (replied in {ms} ms)", rev.describe()),
    }
    println!(
        "Panel:   {}x{} RGB565, about {} KB/s, so a full frame takes {:.1} s",
        protocol::NATIVE_WIDTH,
        protocol::NATIVE_HEIGHT,
        protocol::MEASURED_BYTES_PER_SEC / 1000,
        (6.0 + f64::from(protocol::NATIVE_WIDTH) * f64::from(protocol::NATIVE_HEIGHT) * 2.0)
            / f64::from(protocol::MEASURED_BYTES_PER_SEC)
    );
    Ok(())
}

fn parse_color(s: &str) -> Result<Rgb> {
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

fn fill(port: Option<&str>, color: &str) -> Result<()> {
    let c = parse_color(color)?;
    let mut s = Screen::open(port)?;
    s.screen_on()?;
    s.set_orientation(Orientation::Portrait)?;
    let (w, h) = s.size();
    s.blit(0, 0, w, h, &Frame::new(w, h, c.to_565()).pixels)
}

fn show_image(port: Option<&str>, path: &Path, fill: bool, orientation: Orientation) -> Result<()> {
    let (w, h) = orientation.size();
    let frame = Frame::load_image(path, w, h, fill)?;
    let mut s = Screen::open(port)?;
    s.screen_on()?;
    s.set_orientation(orientation)?;
    let t = Instant::now();
    s.blit(0, 0, w, h, &frame.pixels)?;
    println!("Shown in {:.1} s", t.elapsed().as_secs_f64());
    Ok(())
}

fn reset(port: Option<&str>) -> Result<()> {
    let s = Screen::open(port)?;
    println!("Rebooting the panel on {}...", s.name());
    let t = Instant::now();
    let r = s.reboot();
    match (r.dropped_off, r.port) {
        (true, Some(p)) => println!("Rebooted; back on {p} after {:.1} s.", t.elapsed().as_secs_f64()),
        (true, None) => println!("The panel dropped off USB and has not come back yet."),
        (false, _) => println!("The panel did not drop off USB, so it may not have rebooted."),
    }
    Ok(())
}

fn replug_cmd(install: bool, uninstall: bool, status: bool) -> Result<()> {
    if install {
        let helper = replug::install()?;
        println!(
            "Installed {} and the scheduled task \"{}\", which runs it with administrator rights when started.",
            helper.display(),
            replug::TASK_NAME
        );
        println!("`turing-screen replug` and the dashboard can now replug the screen without a UAC prompt.");
        println!("Remove both with `turing-screen replug --uninstall`.");
        return Ok(());
    }
    if uninstall {
        replug::uninstall()?;
        println!("Removed the scheduled task \"{}\" and {}.", replug::TASK_NAME, replug::install_dir().display());
        return Ok(());
    }
    if status {
        match replug::screen_port_status() {
            Ok((screen, p)) => {
                println!("Screen: {} on port {} of {}", screen.instance_id, screen.port, screen.hub_id);
                println!(
                    "Hub reports: {:04X}:{:04X} at address {}, connection status {}",
                    p.vid, p.pid, p.address, p.status
                );
            }
            Err(e) => println!("Screen: {e:#}"),
        }
        match device::find_screen_port()? {
            Some(name) => match serialport::new(&name, protocol::BAUD).timeout(Duration::from_secs(2)).open() {
                Ok(_) => println!("{name}: opens, so its USB is responding"),
                Err(e) if e.to_string().contains("Access is denied") => {
                    println!("{name}: in use by another program (a dashboard or Turing System Monitor?)")
                }
                Err(e) => println!("{name}: {e}"),
            },
            None => println!("No serial port for the screen."),
        }
        println!("This process runs as administrator: {}", if replug::is_elevated() { "yes" } else { "no" });
        if replug::task_installed() {
            println!("Replug task: installed ({})", replug::install_dir().join(replug::HELPER_EXE).display());
        } else {
            println!("Replug task: not installed (`turing-screen replug --install` sets it up)");
        }
        return Ok(());
    }
    let before = replug::arrival_time();
    let t = Instant::now();
    let method = replug::request()?;
    println!("Power-cycling the screen's USB port {}...", method.describe());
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
        Some(p) => println!("Back on USB after {back:.1} s, as {p}."),
        None => println!("Back on USB after {back:.1} s, but its serial port has not appeared yet."),
    }
    Ok(())
}

fn parse_size(s: &str) -> Result<(u16, u16), String> {
    let (w, h) = s.split_once(['x', 'X']).ok_or("expected WxH, e.g. 16x4")?;
    let w: u16 = w.trim().parse().map_err(|_| "bad width")?;
    let h: u16 = h.trim().parse().map_err(|_| "bad height")?;
    if w == 0 || h == 0 || w > protocol::NATIVE_WIDTH || h > protocol::NATIVE_HEIGHT {
        return Err(format!("size must be within {}x{}", protocol::NATIVE_WIDTH, protocol::NATIVE_HEIGHT));
    }
    Ok((w, h))
}

/// Sends bitmaps of one size, at random 4-pixel-aligned places and in random colors, as fast
/// as the pacing allows, and stops at the first failure. Then checks whether the port can be
/// opened again from this process.
fn stress(port: Option<&str>, (w, h): (u16, u16), seconds: u64, gap_ms: f64, pause_ms: f64) -> Result<()> {
    let mut s = Screen::open(port)?;
    s.set_pace(Duration::from_secs_f64(gap_ms.clamp(0.0, 100.0) / 1000.0));
    s.initialize(70, Orientation::Portrait, false)?;
    let (sw, sh) = s.size();
    let name = s.name().to_string();
    let quit = shutdown::quit_flag();
    let mut rng = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos() as u64 | 1;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut px = vec![0u8; usize::from(w) * usize::from(h) * 2];
    let pause = Duration::from_secs_f64(pause_ms.clamp(0.0, 1000.0) / 1000.0);
    println!(
        "Stressing {name} with {w}x{h} bitmaps ({} bytes each), {gap_ms} ms gaps, {pause_ms} ms pause, up to {seconds} s.",
        px.len()
    );
    let start = Instant::now();
    let mut report = start;
    let mut count = 0u64;
    while !quit.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(seconds) {
        let x = (next() % u64::from((sw - w) / 4 + 1)) as u16 * 4;
        let y = (next() % u64::from((sh - h) / 4 + 1)) as u16 * 4;
        let c = (next() as u16).to_le_bytes();
        for p in px.as_chunks_mut::<2>().0 {
            *p = c;
        }
        if let Err(e) = s.bitmap(x, y, w, h, &px) {
            println!(
                "FAILED after {count} bitmaps and {} writes, {:.1} s in, at {}: {e:#}",
                s.writes(),
                start.elapsed().as_secs_f64(),
                clock()
            );
            drop(s);
            thread::sleep(Duration::from_secs(1));
            match serialport::new(&name, protocol::BAUD).timeout(Duration::from_secs(2)).open() {
                Ok(_) => println!("Reopening {name} from this process 1 s later: ok"),
                Err(e) => println!("Reopening {name} from this process 1 s later: {e}"),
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
            println!("{t:6.1} s: {count} bitmaps ({:.0}/s), {} writes", count as f64 / t, s.writes());
        }
    }
    let t = start.elapsed().as_secs_f64();
    println!("No failure: {count} bitmaps in {t:.1} s ({:.0}/s), {} writes.", count as f64 / t, s.writes());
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

fn print_snapshot(s: &Snapshot) {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    println!(
        "CPU      {} load   {} effective clock   {} temperature",
        opt(s.cpu_load, |v| format!("{v:.1} %")),
        opt(s.cpu_mhz, |v| format!("{:.2} GHz", v / 1000.0)),
        opt(s.cpu_temp, |v| format!("{v:.0} C"))
    );
    let threads: Vec<String> = s.cpu_threads.iter().map(|v| format!("{v:.0}")).collect();
    println!("Threads  [{}] %", threads.join(" "));
    println!(
        "GPU      {}: {} load   {} temperature   {} clock   {} power   {} fan",
        s.gpu_name.as_deref().unwrap_or("?"),
        opt(s.gpu_load, |v| format!("{v:.0} %")),
        opt(s.gpu_temp, |v| format!("{v:.0} C")),
        opt(s.gpu_mhz, |v| format!("{v:.0} MHz")),
        opt(s.gpu_power, |v| format!("{v:.0} W")),
        opt(s.gpu_fan_rpm, |v| format!("{v:.0} rpm"))
    );
    println!(
        "VRAM     {} of {}",
        opt(s.vram_used, |v| format!("{:.2} GB", v as f64 / GB)),
        opt(s.vram_total, |v| format!("{:.1} GB", v as f64 / GB))
    );
    println!("RAM      {:.1} of {:.1} GB", s.ram_used as f64 / GB, s.ram_total as f64 / GB);
    println!("Disk C:  {}", opt(s.disk_used, |(u, t)| format!("{:.0} of {:.0} GB", u as f64 / GB, t as f64 / GB)));
    println!(
        "Disk IO  {} read   {} write",
        opt(s.disk_read, rate),
        opt(s.disk_write, rate)
    );
    println!("Network  {} down   {} up", opt(s.net_down, rate), opt(s.net_up, rate));
    println!("Uptime   {} h {:02} min", s.uptime_secs / 3600, s.uptime_secs / 60 % 60);
}

fn sensors(adl_dump: bool, watch: bool) -> Result<()> {
    let mut sensors = Sensors::new();
    if adl_dump {
        let Some(a) = sensors.adl() else {
            println!("AMD ADL (atiadlxx.dll) is not available.");
            return Ok(());
        };
        for ad in &a.adapters {
            println!("Adapter {} on bus {}: {}", ad.index, ad.bus, ad.name);
            match a.query(ad.index) {
                Some(log) => {
                    for (i, v) in log.values.iter().enumerate() {
                        if let Some(v) = v {
                            println!("  [{i:3}] {:<26} {v}", adl::sensor_name(i));
                        }
                    }
                }
                None => println!("  (no PM log)"),
            }
        }
        return Ok(());
    }
    // Rate counters need two samples.
    thread::sleep(Duration::from_millis(1000));
    loop {
        print_snapshot(&sensors.sample());
        if !watch || shutdown::quit_flag().load(Ordering::Relaxed) {
            return Ok(());
        }
        println!();
        thread::sleep(Duration::from_millis(1000));
        if shutdown::quit_flag().load(Ordering::Relaxed) {
            return Ok(());
        }
    }
}
