//! Command-line front end for the Turing Smart Screen 3.5" driver.

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use turing_screen::cli::{RunArgs, design_parser, parse_orientation, theme_parser};
use turing_screen::device::Screen;
use turing_screen::diff::DiffConfig;
use turing_screen::protocol::Orientation;
use turing_screen::sensors::Sensors;
use turing_screen::settings::{self, Settings};
use turing_screen::{app, cputemp, dashboard, replug, shutdown, theme, tools};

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
    /// Turn the screen on.
    On,
    /// Turn the screen off.
    Off,
    /// Firmware clear to white.
    Clear,
    /// Firmware fill to black.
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
    /// Show the CPU temperature. It needs the PawnIO driver, an AMD Zen CPU, and a helper that
    /// `--install` sets up once.
    CpuTemp {
        /// Set up the helper and the scheduled task that runs it with administrator rights
        /// while the dashboard runs. Asks for administrator rights once.
        #[arg(long, conflicts_with = "uninstall")]
        install: bool,
        /// Remove both.
        #[arg(long)]
        uninstall: bool,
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
    /// Print the frame rate of the game in front on the main screen, as the Gaming design
    /// shows it, and of every other program presenting frames. Needs administrator rights or
    /// the Performance Log Users group.
    Fps {
        /// Also count the present events each program logs, by provider and event id.
        #[arg(long)]
        events: bool,
        /// Stop after this many seconds (0 = at Ctrl+C).
        #[arg(long, default_value_t = 0)]
        seconds: u64,
    },
    /// Diagnostic: send bitmaps of one size at random places until the panel fails.
    Stress {
        /// Bitmap size in pixels, WxH.
        #[arg(long, default_value = "16x4", value_parser = tools::parse_size)]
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
        /// Dashboard design [default: from the settings file, else classic].
        #[arg(long, ignore_case = true, value_parser = design_parser())]
        design: Option<String>,
        /// Color theme [default: the design's from the settings file, else its own].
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
            if !shutdown::single_instance(app::DASHBOARD_LOCK) {
                bail!("another turing-screen dashboard is already running");
            }
            // Hears sleep and wake-up, which only windows get, and shutdown.
            std::thread::spawn(shutdown::run_session_listener);
            app::run_dashboard(&args.options(cli.port.clone()), shutdown::quit_flag(), &mut out)
        }
        Cmd::List => tools::list(&mut out),
        Cmd::Info => tools::info(port, &mut out),
        Cmd::Bench { quick } => app::bench(port, quick, shutdown::quit_flag(), &mut out),
        Cmd::Demo { fps, seconds, brightness } => {
            app::demo(port, fps, seconds, brightness, shutdown::quit_flag(), &mut out)
        }
        Cmd::Image { path, fill, orientation } => tools::show_image(port, &path, fill, orientation, None, &mut out),
        Cmd::Fill { color } => tools::fill(port, tools::parse_color(&color)?, None, &mut out),
        Cmd::Brightness { percent } => Screen::open(port)?.set_brightness(percent),
        Cmd::On => Screen::open(port)?.screen_on(),
        Cmd::Off => Screen::open(port)?.screen_off(),
        Cmd::Clear => tools::clear_white(port, None),
        Cmd::Black => tools::to_black(port, None),
        Cmd::Reset => tools::reset(port, &mut out),
        Cmd::Replug { install, uninstall, status } => replug_cmd(install, uninstall, status, &mut out),
        Cmd::CpuTemp { install, uninstall } => cpu_temp(install, uninstall, &mut out),
        Cmd::Sensors { adl_dump, watch } => sensors(adl_dump, watch, &mut out),
        Cmd::Fps { events, seconds } => fps(events, seconds, &mut out),
        Cmd::Stress { size, seconds, gap_ms, pause_ms } => {
            tools::stress(port, size, seconds, gap_ms, pause_ms, shutdown::quit_flag(), &mut out)
        }
        Cmd::Preview { out: path, design, theme, simulate, fps, command_cost, min_pixels, tile, gap_ms, settle_ms, max_rate } => {
            let file = settings::path().and_then(|p| Settings::load_from(&p).ok().flatten()).unwrap_or_default();
            let design = design.as_deref().and_then(dashboard::by_name).unwrap_or_else(|| file.design());
            let theme = theme.as_deref().and_then(theme::by_name).unwrap_or_else(|| file.theme_for(design));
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
            let classic_theme = file.theme_for(dashboard::Design::Classic);
            app::preview(&path, design, theme, classic_theme, simulate, fps, cfg, link, shutdown::quit_flag(), &mut out)
        }
    }
}

fn replug_cmd(install: bool, uninstall: bool, status: bool, out: tools::Out) -> Result<()> {
    if install {
        let helper = replug::install()?;
        out(&format!(
            "Installed {} and the scheduled task \"{}\", which runs it with administrator rights when started.",
            helper.display(),
            replug::TASK_NAME
        ));
        out("`turing-screen replug` and the dashboard can now replug the screen without a UAC prompt.");
        out("Remove both with `turing-screen replug --uninstall`.");
        return Ok(());
    }
    if uninstall {
        replug::uninstall()?;
        out(&format!("Removed the scheduled task \"{}\" and {}.", replug::TASK_NAME, replug::install_dir().display()));
        return Ok(());
    }
    if status {
        return tools::replug_status(out);
    }
    tools::replug_now(out)
}

fn cpu_temp(install: bool, uninstall: bool, out: tools::Out) -> Result<()> {
    if uninstall {
        cputemp::uninstall()?;
        out(&format!("Removed the scheduled task \"{}\" and its helper.", cputemp::TASK_NAME));
        return Ok(());
    }
    if install {
        let helper = cputemp::install()?;
        out(&format!("Installed {} and the scheduled task \"{}\".", helper.display(), cputemp::TASK_NAME));
        out("Remove both with `turing-screen cpu-temp --uninstall`.");
        if !replug::is_elevated() {
            cputemp::start()?;
            thread::sleep(Duration::from_millis(2500));
        }
    }
    match cputemp::read() {
        Some(t) => out(&format!("CPU temperature: {t:.1} °C")),
        None if !cputemp::driver_installed() => out("No reading: the PawnIO driver is not installed (https://pawnio.eu)."),
        None if !cputemp::task_installed() => out("No reading: run `turing-screen cpu-temp --install` once."),
        None => out("No reading right now. The helper runs only while the dashboard does."),
    }
    Ok(())
}

fn sensors(adl_dump: bool, watch: bool, out: tools::Out) -> Result<()> {
    if adl_dump {
        return tools::adl_dump(out);
    }
    let mut sensors = Sensors::new();
    let quit = shutdown::quit_flag();
    // Rate counters need two samples.
    thread::sleep(Duration::from_millis(1000));
    loop {
        for line in tools::describe_snapshot(&sensors.sample()) {
            out(&line);
        }
        if !watch || quit.load(Ordering::Relaxed) {
            return Ok(());
        }
        out("");
        thread::sleep(Duration::from_millis(1000));
        if quit.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
}

fn fps(events: bool, seconds: u64, out: tools::Out) -> Result<()> {
    use turing_screen::sensors::fps::{Fps, TOOL_SESSION_NAME, Tracker};
    // Its own session, so that a running dashboard keeps its own.
    let mut tracker = Tracker::start(TOOL_SESSION_NAME, events).map_err(anyhow::Error::msg)?;
    if events {
        tracker.count_events();
    }
    let quit = shutdown::quit_flag();
    let start = std::time::Instant::now();
    while !quit.load(Ordering::Relaxed) {
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(100));
            if quit.load(Ordering::Relaxed) {
                return Ok(());
            }
        }
        match tracker.sample() {
            Fps::Game(g) => out(&format!(
                "Main screen: {} (pid {}, {}): {:.0} FPS, average {:.0}, 1% low {:.0}, 0.1% low {:.0}, {:.2} ms, slowest {:.2} ms, {} Hz screen, running {} s",
                g.name,
                g.pid,
                g.api.label(),
                g.fps,
                g.avg,
                g.low_1,
                g.low_01,
                g.frame_ms,
                g.worst_ms,
                g.refresh_hz.unwrap_or(0),
                g.running_secs
            )),
            Fps::Idle => out("Main screen: no game in front (the screen shows Classic)"),
            other => out(&format!("{other:?}")),
        }
        for f in tracker.in_front() {
            let rate = match (f.fps, f.api) {
                (Some(fps), Some(api)) => format!("{fps:.0} FPS, {}", api.label()),
                _ => "no frames".to_string(),
            };
            out(&format!("  In front: {} (pid {}, {rate}): {}", f.name, f.pid, f.verdict.describe()));
        }
        for (pid, exe, fps, api) in tracker.rates() {
            out(&format!("  {fps:7.1} FPS  {exe} (pid {pid}, {})", api.label()));
        }
        if events {
            let mut by_pid: Vec<(u32, String, Vec<String>)> = Vec::new();
            for (pid, exe, event, n) in tracker.take_counts() {
                match by_pid.last_mut() {
                    Some(last) if last.0 == pid => last.2.push(format!("{event} x{n}")),
                    _ => by_pid.push((pid, exe, vec![format!("{event} x{n}")])),
                }
            }
            for (pid, exe, list) in by_pid {
                out(&format!("    {exe} ({pid}): {}", list.join(", ")));
            }
        }
        out("");
        if seconds > 0 && start.elapsed() >= Duration::from_secs(seconds) {
            break;
        }
    }
    Ok(())
}
