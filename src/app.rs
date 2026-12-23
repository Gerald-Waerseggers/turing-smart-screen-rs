//! High-level modes shared by the CLI and the windowless background binary.

use crate::canvas::{Align, Canvas, Fonts, Rgb};
use crate::cputemp;
use crate::dashboard::{self, Dashboard, Design};
use crate::device::Screen;
use crate::diff::{self, DiffConfig};
use crate::frame::Frame;
use crate::link::{self, ExitAction, Link, LinkConfig, LinkStats};
use crate::protocol::{self, Orientation, rgb565};
use crate::sensors::fps::Fps;
use crate::sensors::{Sensors, Snapshot, win};
use crate::settings::{self, Field, Pinned, Settings};
use crate::shutdown::{self, NamedLock, Power};
use crate::signalrgb;
use crate::theme::Theme;
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The dashboard's single-instance lock (see [`shutdown::single_instance`]).
pub const DASHBOARD_LOCK: &str = "turing-screen-dashboard";
/// Held by a program that needs the screen to itself, such as the settings window's screen
/// tools. A running dashboard then lets go of the screen until the lock goes away, which also
/// happens when that program ends.
pub const PAUSE_LOCK: &str = "turing-screen-pause";
/// Held by the dashboard while it has let go of the screen for [`PAUSE_LOCK`].
pub const PAUSED_LOCK: &str = "turing-screen-paused";
/// After the PC wakes up, the panel gets this long to come back on USB before the dashboard
/// connects again.
const AFTER_WAKE: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 2000 });

/// How often the dashboard tries to start the CPU temperature helper while there is no reading.
const TEMP_HELPER_RETRY: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub port: Option<String>,
    /// Theme, brightness, orientation, render rate (the link skips frames on its own when the
    /// panel cannot keep up), sensor period, exit action and software replug.
    pub settings: Settings,
    /// Settings file to apply at start and follow while running, and the settings it may not
    /// change (those given on the command line).
    pub follow: Option<(PathBuf, Pinned)>,
    /// Report link statistics every 5 s.
    pub stats: bool,
    pub diff: DiffConfig,
    /// Stop after this many seconds (0 runs until stopped).
    pub seconds: u64,
    /// Minimum time between two USB writes.
    pub pace: Duration,
    /// Rest after each bitmap before the next command.
    pub settle: Duration,
    /// Most updates per second (0 = unlimited).
    pub max_rate: f64,
    /// Let go of the screen while another program holds [`PAUSE_LOCK`].
    pub pausable: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            port: None,
            settings: Settings::default(),
            follow: None,
            stats: false,
            diff: DiffConfig::default(),
            seconds: 0,
            pace: crate::device::DEFAULT_PACE,
            settle: Duration::ZERO,
            max_rate: 0.0,
            pausable: true,
        }
    }
}

fn report(prev: &LinkStats, now: &LinkStats, secs: f64, frames: u64) -> String {
    let updates = now.updates - prev.updates;
    let bytes = now.bytes - prev.bytes;
    let rects = now.rects - prev.rects;
    let busy = (now.busy - prev.busy).as_secs_f64();
    let status = match (&now.port, now.connected) {
        (Some(p), true) => format!("on {p}"),
        _ => format!("disconnected ({})", now.last_error.as_deref().unwrap_or("waiting")),
    };
    format!(
        "{status}: rendered {:.1} fps, sent {:.1} updates/s, {:.1} KB/s ({:.0}% link busy), \
         {:.1} rects/update, {} writes, {} bytes received so far",
        frames as f64 / secs,
        updates as f64 / secs,
        bytes as f64 / 1024.0 / secs,
        busy / secs * 100.0,
        if updates > 0 { rects as f64 / updates as f64 } else { 0.0 },
        now.writes,
        now.received,
    )
}

/// Runs the system-monitor dashboard until `quit` is set.
pub fn run_dashboard(opts: &RunOptions, quit: &AtomicBool, log: &mut dyn FnMut(&str)) -> Result<()> {
    // The settings in use: the file's, except those given on the command line.
    let mut cur = opts.settings.clone();
    let mut follow = None;
    if let Some((path, pinned)) = &opts.follow {
        let watch = settings::Watch::new(path.clone());
        match Settings::load_from(path) {
            Ok(Some(file)) => {
                cur.merge(&file, pinned);
                log(&format!("Using the settings in {}", path.display()));
            }
            Ok(None) => {}
            Err(e) => log(&format!("Ignoring the settings file: {e:#}")),
        }
        follow = Some((watch, *pinned));
    }
    if cur.orientation.is_landscape() {
        bail!("the dashboard is laid out in portrait; use --orientation portrait or reverse-portrait");
    }
    let mut dash = Dashboard::new(Fonts::system()?, cur.design(), cur.theme());
    dash.set_classic_theme(cur.theme_for(Design::Classic));
    let mut sensors = Sensors::new();
    let link_config = |cur: &Settings| LinkConfig {
        port: opts.port.clone(),
        brightness: cur.brightness,
        orientation: cur.orientation,
        diff: opts.diff,
        on_exit: cur.on_exit,
        pace: opts.pace,
        settle: opts.settle,
        max_rate: opts.max_rate,
        hello: true,
        replug: cur.replug,
        lights_out: Some(shutdown::lights_out),
    };
    // `None` while another program has the screen (see PAUSE_LOCK); `paused` tells it so.
    let mut link = Some(Link::start(link_config(&cur)));
    let mut paused: Option<NamedLock> = None;
    // What the PC was doing at the last look (see `shutdown::Power`). While it is not in use
    // the screen is off and let go of. Then: when to take it back, and when to make sure that
    // it is still off after the PC woke up by itself.
    let mut power = Power::Awake;
    let mut wake_at: Option<Instant> = None;
    let mut alone_at: Option<Instant> = None;
    log(&format!(
        "Dashboard running at {} fps (sensors every {} ms, {} design, {} theme). Press Ctrl+C to stop.",
        cur.fps,
        cur.sample_ms,
        cur.design().label(),
        cur.theme().label
    ));
    let mut reported_signalrgb: Option<bool> = None;
    report_signalrgb(&mut reported_signalrgb, log);

    let mut next_sample = Instant::now();
    let mut snap = Snapshot::default();
    let mut last = Instant::now();
    let mut window_start = Instant::now();
    let mut window_stats = LinkStats::default();
    let mut window_frames = 0u64;
    let mut reported: Option<(bool, u64)> = None;
    let mut reported_replug: (u64, Option<String>) = (0, None);
    let mut reported_fps: Option<String> = None;
    let mut last_check = Instant::now();
    let mut next_temp_helper = Instant::now();

    let deadline = (opts.seconds > 0).then(|| Instant::now() + Duration::from_secs(opts.seconds));
    while !quit.load(Ordering::Relaxed) && deadline.is_none_or(|d| Instant::now() < d) {
        let now = Instant::now();
        if power != Power::Awake {
            shutdown::look_for_people();
        }
        let before = std::mem::replace(&mut power, shutdown::power());
        if power != before {
            match power {
                // Windows waits about 2 s for this. The link has seen it as well and is turning
                // the screen off already.
                Power::Asleep => {
                    let what = match link.take() {
                        Some(l) => screen_outcome(&l.stop()),
                        None if paused.is_some() => "another program has the screen".to_string(),
                        None => "the screen is still off".to_string(),
                    };
                    log(&format!("The PC is going to sleep; {what}."));
                    shutdown::ready_for_sleep();
                    (wake_at, alone_at) = (None, None);
                }
                // When a person woke the PC, Windows says so right after this.
                Power::Unattended => alone_at = Some(now + AFTER_WAKE),
                Power::Awake if before == Power::Unattended && alone_at.is_none() => {
                    log("Somebody is using the PC again.");
                    wake_at = Some(now);
                }
                Power::Awake => {
                    log("The PC woke up.");
                    (wake_at, alone_at) = (Some(now + AFTER_WAKE), None);
                }
            }
        }
        if alone_at.is_some_and(|t| now >= t) {
            alone_at = None;
            log("The PC woke up by itself; the screen stays off until somebody uses the PC.");
            // The panel keeps its state through a sleep. Should it have restarted, this turns
            // it off again.
            if cur.on_exit == ExitAction::Off
                && paused.is_none()
                && let Err(e) = link::turn_off(None, opts.port.as_deref(), cur.replug)
            {
                log(&format!("Could not make sure that the screen is off: {e:#}"));
            }
        }
        if let Some(link) = &link {
            if now >= next_sample {
                sensors.measure_fps(dash.design() == Design::Gaming);
                snap = sensors.sample();
                // The helper ends with the dashboard, so start it with it. Without the helper's
                // task this does nothing.
                if opts.pausable && snap.cpu_temp.is_none() && now >= next_temp_helper {
                    next_temp_helper = now + TEMP_HELPER_RETRY;
                    std::thread::spawn(cputemp::start);
                }
                report_fps(&snap.fps, &mut reported_fps, log);
                dash.update(&snap);
                next_sample = now + Duration::from_millis(cur.sample_ms.max(100));
            }
            dash.animate((now - last).as_secs_f32());
            link.submit(dash.render(&win::local_time()));
            window_frames += 1;
        } else {
            // Paused or asleep: nothing shows a frame rate.
            sensors.measure_fps(false);
        }
        last = now;

        if last_check.elapsed() >= Duration::from_millis(500) {
            last_check = Instant::now();
            let wanted = opts.pausable && shutdown::instance_running(PAUSE_LOCK);
            let awake = power == Power::Awake && wake_at.is_none_or(|t| Instant::now() >= t);
            // The link stops by itself when the PC goes to sleep. If that was called off before
            // this loop saw it, start a new one.
            if awake && !shutdown::lights_out() && link.as_ref().is_some_and(Link::is_finished) {
                link = None;
            }
            if wanted && let Some(l) = link.take() {
                log("Another program needs the screen; letting go of it.");
                // Leave the screen as it is for that program.
                l.set_on_exit(ExitAction::Keep);
                l.stop();
                paused = NamedLock::hold(PAUSED_LOCK);
                log("Paused.");
            } else if !wanted && awake && link.is_none() {
                paused = None;
                link = Some(Link::start(link_config(&cur)));
                (reported, reported_replug) = (None, (0, None));
                (window_stats, window_start, window_frames) = (LinkStats::default(), Instant::now(), 0);
                next_sample = Instant::now();
                log(if wake_at.take().is_some() { "Taking the screen back." } else { "Resumed." });
            }
            if let Some((watch, pinned)) = follow.as_mut()
                && watch.changed()
            {
                match Settings::load_from(watch.path()) {
                    Ok(Some(file)) => {
                        let changed = cur.merge(&file, pinned);
                        for field in &changed {
                            // A paused dashboard starts its next link with `cur`.
                            match (field, &link) {
                                (Field::Design, _) => dash.set_design(cur.design()),
                                (Field::Theme, _) => {
                                    dash.set_theme(cur.theme());
                                    dash.set_classic_theme(cur.theme_for(Design::Classic));
                                }
                                (Field::SampleMs, _) => next_sample = Instant::now(),
                                (Field::Brightness, Some(l)) => l.set_brightness(cur.brightness),
                                (Field::Orientation, Some(l)) => l.set_orientation(cur.orientation),
                                (Field::OnExit, Some(l)) => l.set_on_exit(cur.on_exit),
                                (Field::Replug, Some(l)) => l.set_replug(cur.replug),
                                _ => {}
                            }
                        }
                        if !changed.is_empty() {
                            let list: Vec<String> = changed.iter().map(|&f| cur.describe(f)).collect();
                            log(&format!("Settings changed: {}", list.join(", ")));
                        }
                    }
                    // Removed: keep the settings in use.
                    Ok(None) => {}
                    Err(e) => log(&format!("Ignoring the changed settings file: {e:#}")),
                }
            }
            if let Some(st) = link.as_ref().map(Link::stats) {
                let state = (st.connected, st.connects);
                if reported != Some(state) && (st.connected || st.last_error.is_some()) {
                    reported = Some(state);
                    if st.connected {
                        log(&format!("Screen connected on {}", st.port.as_deref().unwrap_or("?")));
                    } else {
                        let err = st.last_error.as_deref().unwrap_or("");
                        // With replug on, the next line says what the link did about a lock-up.
                        let hint = if cur.replug { "" } else { replug_hint(err) };
                        // What the PC was doing, to tell what lock-ups coincide with.
                        log(&format!("Screen unavailable, retrying: {err}{hint} [PC: {}]", conditions(&snap)));
                        if let Some(f) = &st.failure_log {
                            log(&format!("After {} writes. The writes before the failure are in {}", st.writes, f.display()));
                        }
                        report_signalrgb(&mut reported_signalrgb, log);
                    }
                }
                let replug_state = (st.replugs, st.replug_note.clone());
                if replug_state != reported_replug {
                    if let Some(note) = &st.replug_note {
                        log(&format!("Panel locked up; {note} (software replugs so far: {}).", st.replugs));
                    }
                    reported_replug = replug_state;
                }
            }
        }

        if opts.stats
            && window_start.elapsed() >= Duration::from_secs(5)
            && let Some(link) = &link
        {
            let st = link.stats();
            log(&report(&window_stats, &st, window_start.elapsed().as_secs_f64(), window_frames));
            window_stats = st;
            window_start = Instant::now();
            window_frames = 0;
        }
        let frame_time = match link {
            Some(_) => Duration::from_secs_f64(1.0 / f64::from(cur.fps.clamp(1, 60))),
            None => Duration::from_millis(100),
        };
        if let Some(rest) = frame_time.checked_sub(now.elapsed()) {
            thread::sleep(rest);
        }
    }
    log("Stopping...");
    let Some(link) = link else {
        log(if paused.is_some() { "Stopped while paused." } else { "Stopped." });
        return Ok(());
    };
    let st = link.stop();
    // A connection clears the error, so one that is still set happened in this connection.
    let screen = screen_outcome(&st);
    match &st.last_error {
        Some(e) => {
            log(&format!("Stopped after {} writes; {screen}; last error: {e}{}", st.writes, replug_hint(e)));
            if let Some(f) = &st.failure_log {
                log(&format!("The writes before the failure are in {}", f.display()));
            }
        }
        None => log(&format!("Stopped cleanly after {} writes; {screen}.", st.writes)),
    }
    Ok(())
}

/// Logs that SignalRGB, which freezes the screen, is running or was closed. Checked at the start
/// and at lock-ups; `last` keeps what was found, so each is logged once.
fn report_signalrgb(last: &mut Option<bool>, log: &mut dyn FnMut(&str)) {
    let running = signalrgb::running();
    match last.replace(running) {
        Some(before) if before == running => {}
        _ if running => log(signalrgb::ADVICE),
        Some(_) => log("SignalRGB is no longer running."),
        None => {}
    }
}

/// Logs each game the Gaming design shows, the switch to Classic when no game is in front, and
/// why it cannot measure any. `last` keeps what was logged, so each is logged once.
fn report_fps(fps: &Fps, last: &mut Option<String>, log: &mut dyn FnMut(&str)) {
    let (key, line) = match fps {
        Fps::Game(g) => {
            (format!("pid {}", g.pid), format!("Gaming: {} is in front ({}, pid {}); showing its frame rate.", g.name, g.api.label(), g.pid))
        }
        Fps::Idle => ("idle".to_string(), "Gaming: no game in front; showing the Classic design.".to_string()),
        Fps::Unavailable(why) => (why.clone(), format!("Gaming: no frame rate: {why}.")),
        Fps::Off => {
            // Another design: log afresh when Gaming is chosen again.
            *last = None;
            return;
        }
    };
    if last.as_deref() != Some(key.as_str()) {
        log(&line);
        *last = Some(key);
    }
}

/// What became of the screen when a link stopped, for the log.
fn screen_outcome(st: &LinkStats) -> String {
    match (&st.turned_off, shutdown::notice()) {
        (None, _) => "left the last picture lit".to_string(),
        (Some(Ok(at)), Some(notice)) => {
            let ms = at.saturating_duration_since(notice).as_millis();
            format!("turned the screen off {ms} ms after Windows announced it")
        }
        (Some(Ok(_)), None) => "turned the screen off".to_string(),
        (Some(Err(e)), _) => format!("could not turn the screen off: {e}"),
    }
}

/// Load, temperatures and power from the latest sensor sample.
fn conditions(s: &Snapshot) -> String {
    let mut parts = Vec::new();
    if let Some(v) = s.cpu_load {
        let peak = s.cpu_threads.iter().copied().fold(0.0, f32::max);
        parts.push(format!("CPU {v:.0} % (busiest thread {peak:.0} %)"));
    }
    if let Some(v) = s.cpu_temp {
        parts.push(format!("CPU {v:.0} \u{00B0}C"));
    }
    if let Some(v) = s.gpu_load {
        parts.push(format!("GPU {v:.0} %"));
    }
    if let Some(v) = s.gpu_temp {
        parts.push(format!("GPU {v:.0} \u{00B0}C"));
    }
    if let Some(v) = s.gpu_power {
        parts.push(format!("GPU {v:.0} W"));
    }
    if let (Some(r), Some(w)) = (s.disk_read, s.disk_write) {
        parts.push(format!("disk {:.1} MB/s", (r + w) / 1024.0 / 1024.0));
    }
    if parts.is_empty() { "no readings".to_string() } else { parts.join(", ") }
}

/// Advice for errors that mean the panel's USB has locked up.
fn replug_hint(err: &str) -> &'static str {
    if err.contains("not functioning") || err.contains("stopped accepting data") {
        " - the panel's USB has locked up; `turing-screen replug` brings it back"
    } else {
        ""
    }
}

/// Measures the panel: raw throughput, the vendor's write pattern, per-command overhead and
/// small-update latency.
/// Stops early, leaving the screen as it is, when `stop` is set.
pub fn bench(port: Option<&str>, quick: bool, stop: &AtomicBool, out: &mut dyn FnMut(&str)) -> Result<()> {
    macro_rules! check_stop {
        () => {
            if stop.load(Ordering::Relaxed) {
                out("Stopped.");
                return Ok(());
            }
        };
    }
    let mut s = Screen::open(port)?;
    out(&format!("Port: {}", s.name()));
    let t = Instant::now();
    let rev = s.hello()?;
    out(&format!("HELLO: {} ({} ms)", rev.describe(), t.elapsed().as_millis()));
    s.screen_on()?;
    s.set_orientation(Orientation::Portrait)?;
    let (w, h) = s.size();
    let full_bytes = 6 + usize::from(w) * usize::from(h) * 2;
    let colors = [rgb565(255, 122, 0), rgb565(24, 26, 30), rgb565(255, 180, 48)];

    // 1. Full frame: header, then all pixels in one write.
    let mut times = Vec::new();
    for i in 0..if quick { 1 } else { 3 } {
        check_stop!();
        let f = Frame::new(w, h, colors[i % colors.len()]);
        let t = Instant::now();
        s.blit(0, 0, w, h, &f.pixels)?;
        times.push(t.elapsed().as_secs_f64());
    }
    let mut sorted = times.clone();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[sorted.len() / 2];
    let rate = full_bytes as f64 / median;
    let each: Vec<String> = times.iter().map(|t| format!("{:.0}", t * 1000.0)).collect();
    out(&format!(
        "Full frame:                     {:7.0} ms  ({:.0} KB/s, {:.2} fps; each: {} ms)",
        median * 1000.0,
        rate / 1024.0,
        1.0 / median,
        each.join(", ")
    ));

    // 2. The vendor app's pattern: width*8-byte chunks, one per 1 ms scheduler tick.
    if !quick {
        check_stop!();
        let f = Frame::new(w, h, colors[1]);
        let mut bytes = Vec::new();
        f.write_rect_le(f.full_rect(), &mut bytes);
        let t = Instant::now();
        s.send(&protocol::bitmap_header(0, 0, w, h))?;
        for chunk in bytes.chunks(usize::from(w) * 8) {
            s.send(chunk)?;
            thread::sleep(Duration::from_millis(1));
        }
        out(&format!("Full frame, vendor chunking:    {:7.0} ms", t.elapsed().as_secs_f64() * 1000.0));
    }

    // 3. Per-command cost: the smallest blit the dashboard sends (16x4, two packets of pixels).
    let n2 = if quick { 100 } else { 300 };
    let t = Instant::now();
    for i in 0..n2 {
        check_stop!();
        let (x, y) = ((i % 20) as u16 * 16, 380 + (i / 20 % 25) as u16 * 4);
        s.blit(x, y, 16, 4, &[colors[2]; 64])?;
    }
    let per_blit = t.elapsed().as_secs_f64() / n2 as f64;
    out(&format!("16x4 blit (header + pixels):    {:7.2} ms each", per_blit * 1000.0));

    // 4. A digit-sized update, the typical dashboard change.
    let n3 = if quick { 30 } else { 120 };
    let mut px = vec![0u16; 24 * 32];
    let t = Instant::now();
    for i in 0..n3 {
        check_stop!();
        px.fill(colors[i % colors.len()]);
        let (x, y) = (16 + (i % 10) as u16 * 29, 40 + (i / 10 % 9) as u16 * 36);
        s.blit(x, y, 24, 32, &px)?;
    }
    let per = t.elapsed().as_secs_f64() / n3 as f64;
    out(&format!("24x32 digit update:             {:7.2} ms each ({:.0} updates/s)", per * 1000.0, 1.0 / per));

    s.blit(0, 0, w, h, &Frame::new(w, h, 0).pixels)?;
    out("Done (screen left black).");
    Ok(())
}

/// Animated demo: a sweeping gauge, a tenths-of-a-second clock and a live link meter.
pub fn demo(port: Option<&str>, fps: u32, seconds: u64, brightness: u8, quit: &AtomicBool, log: &mut dyn FnMut(&str)) -> Result<()> {
    let mut fonts = Fonts::system()?;
    let link = Link::start(LinkConfig {
        port: port.map(str::to_string),
        brightness,
        orientation: Orientation::Portrait,
        diff: DiffConfig::default(),
        on_exit: ExitAction::Keep,
        pace: crate::device::DEFAULT_PACE,
        settle: Duration::ZERO,
        max_rate: 0.0,
        hello: false,
        replug: true,
        lights_out: None,
    });
    let (w, h) = (dashboard::WIDTH, dashboard::HEIGHT);
    let mut cv = Canvas::new(w, h, Rgb::BLACK);
    let start = Instant::now();
    let frame_time = Duration::from_secs_f64(1.0 / f64::from(fps.clamp(1, 60)));
    let (mut meter, mut meter_at, mut meter_stats) = (String::from("measuring..."), Instant::now(), link.stats());
    while !quit.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(seconds) {
        let now = Instant::now();
        let t = start.elapsed().as_secs_f32();
        cv.fill(Rgb::BLACK);
        fonts.draw(&mut cv, 1, 18, 160.0, 40.0, "PARTIAL UPDATE DEMO", Rgb(255, 122, 0), Align::Center, false);
        let v = (t * 0.9).sin() * 0.5 + 0.5;
        cv.arc(160.0, 190.0, 110.0, 16.0, 225.0, 270.0, Rgb(44, 48, 56), true);
        cv.arc(160.0, 190.0, 110.0, 16.0, 225.0, 270.0 * v, Rgb(255, 122, 0), true);
        fonts.draw(&mut cv, 1, 56, 160.0, 210.0, &format!("{:.0}", v * 100.0), Rgb(238, 240, 244), Align::Center, true);
        let lt = win::local_time();
        let clock = format!("{:02}:{:02}:{:02}.{}", lt.hour, lt.minute, lt.second, lt.millis / 100);
        fonts.draw(&mut cv, 0, 40, 160.0, 380.0, &clock, Rgb(238, 240, 244), Align::Center, true);
        let bx = 20.0 + (t * 1.7).sin().abs() * 264.0;
        cv.rounded_rect(bx, 404.0, 16.0, 16.0, 4.0, Rgb(255, 180, 48));
        if meter_at.elapsed() >= Duration::from_secs(1) {
            let st = link.stats();
            let secs = meter_at.elapsed().as_secs_f64();
            meter = format!(
                "{:.0} updates/s  {:.0} KB/s",
                (st.updates - meter_stats.updates) as f64 / secs,
                (st.bytes - meter_stats.bytes) as f64 / 1024.0 / secs
            );
            log(&meter);
            meter_stats = st;
            meter_at = Instant::now();
        }
        fonts.draw(&mut cv, 0, 16, 160.0, 456.0, &meter, Rgb(134, 142, 154), Align::Center, true);
        link.submit(cv.to_frame());
        if let Some(rest) = frame_time.checked_sub(now.elapsed()) {
            thread::sleep(rest);
        }
    }
    link.wait_idle(Duration::from_secs(5));
    link.stop();
    Ok(())
}

/// Renders the dashboard with live sensors to a PNG, optionally simulating `seconds` of
/// running to estimate the link load. Needs no screen.
/// Link pacing for `preview`'s simulation.
#[derive(Clone, Copy, Debug)]
pub struct SimLink {
    pub pace: Duration,
    pub settle: Duration,
    pub max_rate: f64,
}

/// Time the panel needs for one bitmap of `pixel_bytes`: a header write and 2,560-byte pixel
/// writes, each at the panel's measured rate plus the pacing gap, then the settle time.
fn wire_time(pixel_bytes: u64, link: &SimLink) -> Duration {
    let writes = 1 + pixel_bytes.div_ceil(2560);
    let transfer = (6 + pixel_bytes) as f64 / f64::from(protocol::MEASURED_BYTES_PER_SEC);
    Duration::from_secs_f64(transfer) + link.pace * writes as u32 + link.settle
}

#[allow(clippy::too_many_arguments)]
pub fn preview(
    out_path: &Path,
    design: Design,
    theme: Theme,
    classic_theme: Theme,
    seconds: u64,
    fps: u32,
    diff_cfg: DiffConfig,
    link: SimLink,
    stop: &AtomicBool,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let mut dash = Dashboard::new(Fonts::system()?, design, theme);
    dash.set_classic_theme(classic_theme);
    // Its own trace session, so that a running dashboard keeps its own.
    let mut sensors = Sensors::new().with_fps_session(crate::sensors::fps::TOOL_SESSION_NAME);
    sensors.measure_fps(design == Design::Gaming);
    thread::sleep(Duration::from_millis(600));
    dash.update(&sensors.sample());
    dash.settle();
    let first = dash.render(&win::local_time());
    dash.canvas().to_image().save(out_path)?;
    log(&format!("Wrote {}", out_path.display()));
    if seconds == 0 {
        return Ok(());
    }

    // Simulate the link: an update starts only when the previous one is off the wire and the
    // rate cap allows; frames rendered meanwhile are skipped, so their changes merge into the
    // next update, as in `link.rs`.
    let frame_time = Duration::from_secs_f64(1.0 / f64::from(fps.clamp(1, 60)));
    let min_interval = if link.max_rate > 0.0 { Duration::from_secs_f64(1.0 / link.max_rate) } else { Duration::ZERO };
    let mut free_at = Instant::now();
    let mut next_at = Instant::now();
    let mut busy = Duration::ZERO;
    let mut shown = first;
    let (mut total, mut updates, mut frames, mut worst) = (0u64, 0u64, 0u64, 0u64);
    // Bitmaps by pixel-data size: under 512 B, under 2 KB, under 8 KB, larger.
    let mut sizes = [0u64; 4];
    let mut next_sample = Instant::now();
    let mut last = Instant::now();
    let start = Instant::now();
    // Stopping early still reports what was simulated so far.
    while start.elapsed() < Duration::from_secs(seconds) && !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_sample {
            dash.update(&sensors.sample());
            next_sample = now + Duration::from_millis(500);
        }
        dash.animate((now - last).as_secs_f32());
        last = now;
        let frame = dash.render(&win::local_time());
        frames += 1;
        if now >= free_at && now >= next_at {
            let rects = diff::changed_rects(&shown, &frame, &diff_cfg);
            if !rects.is_empty() {
                let bytes = diff::wire_bytes(&rects);
                let t: Duration = rects.iter().map(|r| wire_time(r.area() * 2, &link)).sum();
                free_at = now + t;
                next_at = now + min_interval;
                busy += t;
                updates += 1;
                total += bytes;
                worst = worst.max(bytes);
                for r in &rects {
                    let b = r.area() * 2;
                    sizes[usize::from(b >= 512) + usize::from(b >= 2048) + usize::from(b >= 8192)] += 1;
                }
            }
            shown = frame;
        }
        if let Some(rest) = frame_time.checked_sub(now.elapsed()) {
            thread::sleep(rest);
        }
    }
    let secs = start.elapsed().as_secs_f64();
    let need = total as f64 / secs;
    log(&format!(
        "Simulated {secs:.0} s at {fps} fps: {frames} frames rendered, {updates} updates sent ({:.1}/s), \
         {:.1} KB/s, link busy {:.0}%, worst update {:.1} KB = {:.0} ms on the wire. \
         A full repaint would be {:.0} KB = {:.1} s.",
        updates as f64 / secs,
        need / 1024.0,
        busy.as_secs_f64() / secs * 100.0,
        worst as f64 / 1024.0,
        worst as f64 / f64::from(protocol::MEASURED_BYTES_PER_SEC) * 1000.0,
        (6.0 + f64::from(dashboard::WIDTH) * f64::from(dashboard::HEIGHT) * 2.0) / 1024.0,
        (6.0 + f64::from(dashboard::WIDTH) * f64::from(dashboard::HEIGHT) * 2.0) / f64::from(protocol::MEASURED_BYTES_PER_SEC),
    ));
    let cmds: u64 = sizes.iter().sum();
    log(&format!(
        "Bitmaps: {:.1} per second ({:.1} per update). Under 512 B: {}, 512 B-2 KB: {}, 2-8 KB: {}, \
         8 KB and up: {}. Settings: tile {}, command cost {} B, at least {} pixels.",
        cmds as f64 / secs,
        cmds as f64 / updates.max(1) as f64,
        sizes[0],
        sizes[1],
        sizes[2],
        sizes[3],
        diff_cfg.tile,
        diff_cfg.command_cost,
        diff_cfg.min_pixels,
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Waits up to `timeout` for a log line that starts with `start`.
    fn wait_for_line(lines: &Mutex<Vec<String>>, start: &str, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if lines.lock().unwrap().iter().any(|l| l.starts_with(start)) {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn keeps_the_screen_off_until_somebody_is_back() {
        // A port that does not exist: the link keeps retrying, which is enough here.
        let opts = RunOptions { port: Some("COM250".into()), pausable: false, ..RunOptions::default() };
        let quit = Arc::new(AtomicBool::new(false));
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let (q, l) = (Arc::clone(&quit), Arc::clone(&lines));
        let worker = thread::spawn(move || {
            let mut log = |m: &str| l.lock().unwrap().push(m.to_string());
            run_dashboard(&opts, &q, &mut log)
        });
        if !wait_for_line(&lines, "Dashboard running", Duration::from_secs(10)) {
            // No system fonts (or a similar start-up failure): nothing to test here.
            quit.store(true, Ordering::SeqCst);
            let _ = worker.join();
            return;
        }

        let count = |start: &str| lines.lock().unwrap().iter().filter(|l| l.starts_with(start)).count();
        let sleep = || {
            let started = Instant::now();
            assert!(shutdown::prepare_for_sleep(), "the screen was not off in time");
            // Of that, it spends a second waiting for the missing screen.
            assert!(started.elapsed() < Duration::from_millis(1600), "that took {:?}", started.elapsed());
        };

        // Somebody puts the PC to sleep and wakes it: Windows sends both messages.
        sleep();
        assert!(wait_for_line(&lines, "The PC is going to sleep; could not turn the screen off: opening COM250", Duration::from_secs(1)));
        thread::sleep(Duration::from_millis(700));
        assert_eq!(count("Taking the screen back"), 0);
        shutdown::resumed();
        shutdown::person_is_back();
        assert!(wait_for_line(&lines, "The PC woke up.", Duration::from_secs(1)));
        assert!(wait_for_line(&lines, "Taking the screen back.", Duration::from_secs(3)));
        assert_eq!(count("The PC woke up by itself"), 0);

        // The network card wakes it twice: only the first message comes, and the screen stays off.
        for wakes in 1..=2 {
            sleep();
            shutdown::resumed();
            thread::sleep(AFTER_WAKE + Duration::from_millis(900));
            assert_eq!(count("The PC woke up by itself"), wakes);
            assert_eq!(count("Taking the screen back"), 1, "lit the screen with nobody there");
        }
        // Then somebody moves the mouse.
        shutdown::person_is_back();
        assert!(wait_for_line(&lines, "Somebody is using the PC again.", Duration::from_secs(1)));
        thread::sleep(Duration::from_millis(900));
        assert_eq!(count("Taking the screen back"), 2);

        quit.store(true, Ordering::SeqCst);
        worker.join().unwrap().unwrap();
        let log = lines.lock().unwrap();
        assert!(log.iter().any(|l| l.starts_with("Stopped")), "{log:#?}");
    }
}
