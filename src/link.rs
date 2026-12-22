//! Background link to the panel.
//!
//! The vendor app queues every widget update and drains the queue chunk by chunk, so a slow
//! panel builds a backlog of stale images. Here the renderer only ever replaces the *pending*
//! frame: the link thread diffs the newest frame against what the panel currently shows,
//! sends just the changed rectangles, and repeats. Intermediate frames are skipped
//! automatically when the panel is busy, so latency never grows.
//!
//! Every rectangle goes out as two writes, the header and then its pixels, so the header has a
//! USB packet to itself and the pixels start in the next one. The firmware ignores a command
//! that starts mid-packet and does not draw pixels that share the header's packet (see
//! `docs/PROTOCOL.md`), so updates are never batched into one write.
//!
//! The panel obeys no command until the bitmap it is receiving is complete, and a full frame
//! takes 2.4 s. Large rectangles therefore go out in strips, so that the link can turn the
//! screen off within a quarter of a second whenever the PC sleeps or shuts down.

use crate::device::{self, STRIP_BYTES, Screen};
use crate::replug;
use crate::diff::{self, DiffConfig};
use crate::frame::{Frame, Rect};
use crate::protocol::Orientation;
use anyhow::Context as _;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What to do with the screen when the link stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExitAction {
    /// Leave the last frame lit.
    Keep,
    /// Turn it off (see [`Screen::turn_off`]). Settings from before call this `dim` too.
    #[serde(alias = "dim")]
    #[value(alias = "dim")]
    Off,
}

#[derive(Clone, Debug)]
pub struct LinkConfig {
    /// Serial port, or `None` to auto-detect.
    pub port: Option<String>,
    pub brightness: u8,
    pub orientation: Orientation,
    pub diff: DiffConfig,
    pub on_exit: ExitAction,
    /// Minimum time between two USB writes.
    pub pace: Duration,
    /// Rest after each bitmap before the next command.
    pub settle: Duration,
    /// Most updates per second (0 = as fast as the panel takes them). Fewer updates merge
    /// more changes into each, so the panel gets fewer, larger bitmaps.
    pub max_rate: f64,
    /// Send HELLO on the first connection (costs ~1 s on the Turing 3.5").
    pub hello: bool,
    /// Power-cycle the panel's USB port when it locks up, if this process may (see
    /// [`crate::replug`]).
    pub replug: bool,
    /// Checked ten times a second. Once it returns true the link stops and applies the exit
    /// action by itself: a power event leaves little time, and the rest of the program may be
    /// busy.
    pub lights_out: Option<fn() -> bool>,
}

#[derive(Clone, Debug, Default)]
pub struct LinkStats {
    pub connected: bool,
    pub port: Option<String>,
    /// Updates (one or more rectangles) written to the panel.
    pub updates: u64,
    pub rects: u64,
    /// Write calls (two per rectangle: header, then pixels).
    pub writes: u64,
    /// Bytes the panel sent back.
    pub received: u64,
    pub bytes: u64,
    /// Time spent writing.
    pub busy: Duration,
    pub connects: u64,
    pub last_error: Option<String>,
    /// File with the writes leading up to the last write failure.
    pub failure_log: Option<std::path::PathBuf>,
    /// Software replugs after lock-ups.
    pub replugs: u64,
    /// What the last software replug did, or why there was none.
    pub replug_note: Option<String>,
    /// Set when the link stopped with [`ExitAction::Off`]: when the screen went off, or why it
    /// could not be turned off.
    pub turned_off: Option<Result<Instant, String>>,
}

/// One write call, kept for diagnosing a panel that stops responding.
struct WriteRecord {
    index: u64,
    at: Duration,
    rect: Rect,
    bytes: usize,
    took: Duration,
}

const HISTORY: usize = 32;

/// Retry interval while the panel's USB is locked up. Reopening cannot succeed until the panel
/// is replugged (or recovers by itself after many minutes), so there is no point hammering it.
const LOCKED_RETRY: Duration = Duration::from_secs(15);
/// How long a software replug may take to bring the panel back on USB.
const REPLUG_TIMEOUT: Duration = Duration::from_secs(5);
/// Quick reconnect attempts after a software replug, before it counts as a new lock-up.
const AFTER_REPLUG_TRIES: u32 = 4;
const AFTER_REPLUG_RETRY: Duration = Duration::from_millis(1500);
/// Wait before trying again when software replug is not available.
const NO_REPLUG_RECHECK: Duration = Duration::from_secs(300);
/// How long [`turn_off`] waits for a panel that is coming back on USB.
const TURN_OFF_WAIT: Duration = Duration::from_secs(1);
/// How often [`LinkConfig::lights_out`] is checked while there is nothing to send.
const LIGHTS_OUT_POLL: Duration = Duration::from_millis(100);

/// Wait before the next software replug after `n` replugs without a successful update in
/// between: a panel that locks up again at once is not replugged in a tight loop.
fn replug_backoff(n: u32) -> Duration {
    Duration::from_secs(match n {
        0 | 1 => 20,
        2 => 60,
        _ => 300,
    })
}

/// Recovery from lock-ups by software replug (see [`crate::replug`]).
struct Recovery {
    enabled: bool,
    /// Earliest next software replug.
    replug_at: Instant,
    /// Replugs since the last successful update.
    in_a_row: u32,
    /// Quick reconnect attempts left after a replug.
    quick_tries: u32,
    /// The last attempt found software replug unavailable (not set up, or failed).
    unavailable: bool,
}

impl Recovery {
    fn new(enabled: bool) -> Self {
        Self { enabled, replug_at: Instant::now(), in_a_row: 0, quick_tries: 0, unavailable: false }
    }

    /// After a lock-up error: replugs the panel when that is allowed, and returns how long to
    /// wait before connecting again.
    fn after_lockup(&mut self, shared: &Shared) -> Duration {
        if self.quick_tries > 0 {
            self.quick_tries -= 1;
            return AFTER_REPLUG_RETRY;
        }
        let now = Instant::now();
        if !self.enabled || now < self.replug_at {
            return LOCKED_RETRY;
        }
        let before = replug::arrival_time();
        let started = Instant::now();
        let result = replug::request().map(|m| (m, replug::wait_for_arrival(before, REPLUG_TIMEOUT)));
        let mut st = shared.state.lock().unwrap();
        match result {
            Ok((method, back)) => {
                self.unavailable = false;
                self.in_a_row += 1;
                self.quick_tries = AFTER_REPLUG_TRIES;
                self.replug_at = now + replug_backoff(self.in_a_row);
                st.stats.replugs += 1;
                st.stats.replug_note = Some(if back {
                    format!(
                        "power-cycled its USB port {}; back on USB after {:.1} s",
                        method.describe(),
                        started.elapsed().as_secs_f64()
                    )
                } else {
                    format!("asked for a power-cycle of its USB port {}, but it has not come back", method.describe())
                });
                if back { Duration::from_millis(500) } else { AFTER_REPLUG_RETRY }
            }
            Err(e) => {
                self.unavailable = true;
                self.replug_at = now + NO_REPLUG_RECHECK;
                st.stats.replug_note = Some(format!("cannot replug it by software: {e:#}"));
                LOCKED_RETRY
            }
        }
    }

    fn succeeded(&mut self) {
        self.in_a_row = 0;
        self.quick_tries = 0;
        if self.unavailable {
            // It may have been set up since; try it at the next lock-up.
            self.unavailable = false;
            self.replug_at = Instant::now();
        }
    }
}

/// Whether `e` is the lock-up described in `docs/PROTOCOL.md` (hazard 2): the panel stays
/// enumerated but fails every write and open with Windows error 31.
fn is_lockup(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>().is_some_and(|io| io.raw_os_error() == Some(31))
            || c.to_string().contains("not functioning")
    })
}

struct State {
    pending: Option<Frame>,
    quit: bool,
    sending: bool,
    stats: LinkStats,
    control: Control,
}

/// Setting changes for a running link, applied before its next update.
#[derive(Default)]
struct Control {
    brightness: Option<u8>,
    orientation: Option<Orientation>,
    on_exit: Option<ExitAction>,
    replug: Option<bool>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

pub struct Link {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Link {
    pub fn start(cfg: LinkConfig) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                pending: None,
                quit: false,
                sending: false,
                stats: LinkStats::default(),
                control: Control::default(),
            }),
            wake: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("screen-link".into())
            .spawn(move || worker(&worker_shared, &cfg))
            .expect("spawning the screen link thread");
        Self { shared, worker: Some(worker) }
    }

    /// Hands the newest frame to the link, replacing any frame not yet started.
    pub fn submit(&self, frame: Frame) {
        let mut st = self.shared.state.lock().unwrap();
        st.pending = Some(frame);
        self.shared.wake.notify_one();
    }

    pub fn stats(&self) -> LinkStats {
        self.shared.state.lock().unwrap().stats.clone()
    }

    /// Sets the backlight with the next update, and on every later connection.
    pub fn set_brightness(&self, percent: u8) {
        self.control(|c| c.brightness = Some(percent.min(100)));
    }

    /// Turns the picture with the next update (redrawing all of it), and on later connections.
    pub fn set_orientation(&self, orientation: Orientation) {
        self.control(|c| c.orientation = Some(orientation));
    }

    /// Changes what happens to the backlight when the link stops.
    pub fn set_on_exit(&self, action: ExitAction) {
        self.control(|c| c.on_exit = Some(action));
    }

    /// Turns software replugs after lock-ups on or off.
    pub fn set_replug(&self, on: bool) {
        self.control(|c| c.replug = Some(on));
    }

    fn control(&self, change: impl FnOnce(&mut Control)) {
        change(&mut self.shared.state.lock().unwrap().control);
        self.shared.wake.notify_one();
    }

    /// Whether the link has stopped by itself (see [`LinkConfig::lights_out`]).
    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// True when nothing is pending or being written.
    pub fn is_idle(&self) -> bool {
        let st = self.shared.state.lock().unwrap();
        st.pending.is_none() && !st.sending
    }

    /// Waits until the link is idle or `timeout` elapses.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if self.is_idle() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// Finishes the bitmap in progress, applies the exit action and stops. Returns the final
    /// statistics.
    pub fn stop(mut self) -> LinkStats {
        self.shutdown();
        self.stats()
    }

    fn shutdown(&mut self) {
        if let Some(handle) = self.worker.take() {
            self.shared.state.lock().unwrap().quit = true;
            self.shared.wake.notify_all();
            let _ = handle.join();
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn connect(cfg: &LinkConfig, hello: bool) -> anyhow::Result<Screen> {
    let mut screen = Screen::open(cfg.port.as_deref())?;
    screen.set_pace(cfg.pace);
    screen.set_settle(cfg.settle);
    screen.initialize(cfg.brightness, cfg.orientation, hello)?;
    Ok(screen)
}

/// Turns the panel dark: through `screen`, or by opening `port` just for that when there is no
/// connection or it broke. Waits a second for a panel that is not on USB, as it may be on its
/// way back. When the panel's USB has locked up and `replug` allows it, its port is
/// power-cycled first.
pub fn turn_off(screen: Option<Screen>, port: Option<&str>, replug: bool) -> anyhow::Result<()> {
    if let Some(mut s) = screen
        && s.turn_off().is_ok()
    {
        return Ok(());
    }
    let mut may_replug = replug;
    let mut give_up = Instant::now() + TURN_OFF_WAIT;
    loop {
        let Err(e) = Screen::turn_off_now(port) else { return Ok(()) };
        if may_replug && is_lockup(&e) {
            let before = replug::arrival_time();
            replug::request().context("the screen's USB has locked up")?;
            replug::wait_for_arrival(before, REPLUG_TIMEOUT);
            // Its serial port appears a moment after the panel does.
            (may_replug, give_up) = (false, Instant::now() + TURN_OFF_WAIT);
        } else if Instant::now() >= give_up {
            return Err(e);
        } else {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Cuts rectangles of more than [`STRIP_BYTES`] into strips of at most that, top to bottom.
fn strips(rects: Vec<Rect>) -> Vec<Rect> {
    let mut out = Vec::with_capacity(rects.len());
    for r in rects {
        // Rows are counted in fours, the grid of the diff, unless the height is not on it.
        let unit = if r.h.is_multiple_of(4) { 4 } else { 1 };
        let units = u32::from(r.h / unit);
        let most = (STRIP_BYTES as u32 / (u32::from(r.w) * 2 * u32::from(unit))).max(1);
        let n = units.div_ceil(most);
        let edge = |i: u32| r.y + (units * i / n) as u16 * unit;
        out.extend((0..n).map(|i| Rect::new(r.x, edge(i), r.w, edge(i + 1) - edge(i))));
    }
    out
}

/// Draws the rectangles of `frame` (a header write, then pixel writes), recording each in
/// `history`. Returns the result, bytes sent and write calls made.
fn transmit(
    s: &mut Screen,
    frame: &Frame,
    rects: &[Rect],
    history: &mut std::collections::VecDeque<WriteRecord>,
    epoch: Instant,
    total_writes: u64,
    stopping: &dyn Fn() -> bool,
) -> (anyhow::Result<()>, u64, u64) {
    let mut buf = Vec::with_capacity(4096);
    let mut bytes = 0u64;
    let start = s.writes();
    for (i, r) in rects.iter().enumerate() {
        // The link is stopping: what was sent is whole bitmaps, and the rest no longer matters.
        if i > 0 && stopping() {
            break;
        }
        buf.clear();
        frame.write_rect_le(*r, &mut buf);
        let at = epoch.elapsed();
        let index = total_writes + (s.writes() - start);
        let t = Instant::now();
        let result = s.bitmap(r.x, r.y, r.w, r.h, &buf);
        if history.len() == HISTORY {
            history.pop_front();
        }
        history.push_back(WriteRecord { index, at, rect: *r, bytes: 6 + buf.len(), took: t.elapsed() });
        if let Err(e) = result {
            return (Err(e), bytes, s.writes() - start);
        }
        bytes += 6 + buf.len() as u64;
    }
    (Ok(()), bytes, s.writes() - start)
}

/// Saves the recent write history next to the session marker and returns the file.
fn save_history(history: &std::collections::VecDeque<WriteRecord>, error: &str) -> Option<std::path::PathBuf> {
    use std::fmt::Write as _;
    let mut text = format!("Write failure: {error}\n\nLast {} writes (index, time since start, rect x,y wxh, bytes, write time):\n", history.len());
    for w in history {
        let _ = writeln!(
            text,
            "#{:<7} {:>9.3} s  {:>3},{:>3} {:>3}x{:<3} {:>7} B  {:>8.2} ms",
            w.index,
            w.at.as_secs_f64(),
            w.rect.x,
            w.rect.y,
            w.rect.w,
            w.rect.h,
            w.bytes,
            w.took.as_secs_f64() * 1000.0
        );
    }
    let path = std::env::temp_dir().join("turing-screen-failure.txt");
    std::fs::write(&path, text).ok().map(|_| path)
}

fn worker(shared: &Shared, cfg: &LinkConfig) {
    // Live setting changes (see `Control`) update this copy.
    let mut cfg = cfg.clone();
    let mut screen: Option<Screen> = None;
    // What the panel shows right now; `None` means unknown, so the next update is full.
    let mut shown: Option<Frame> = None;
    let mut retry_at = Instant::now();
    // Earliest start of the next update, from `max_rate`.
    let mut next_at = Instant::now();
    let min_interval =
        if cfg.max_rate > 0.0 { Duration::from_secs_f64(1.0 / cfg.max_rate) } else { Duration::ZERO };
    let mut first = true;
    // After a lock-up: replug by software when possible, otherwise retry slowly, but at once
    // when the port vanishes and comes back (a replug).
    let mut recovery = Recovery::new(cfg.replug);
    let mut locked = false;
    let mut port_gone = false;
    let mut next_presence_check = Instant::now();
    let epoch = Instant::now();
    let mut history = std::collections::VecDeque::with_capacity(HISTORY);
    // Setting changes still to send to the connected panel (a new connection sets them up).
    let (mut send_brightness, mut send_orientation) = (false, false);
    let lights_out = cfg.lights_out;
    let lights_out = move || lights_out.is_some_and(|f| f());

    loop {
        let frame = {
            let mut st = shared.state.lock().unwrap();
            loop {
                if st.quit || lights_out() {
                    break None;
                }
                if screen.is_none() && locked && Instant::now() >= next_presence_check {
                    next_presence_check = Instant::now() + Duration::from_millis(500);
                    drop(st);
                    let present = device::port_present(cfg.port.as_deref());
                    st = shared.state.lock().unwrap();
                    if !present {
                        port_gone = true;
                    } else if port_gone {
                        // Replugged, by hand or by software. The session marker stays: a
                        // software replug resets the panel's USB, not necessarily its firmware,
                        // so the next open reboots it.
                        port_gone = false;
                        locked = false;
                        retry_at = Instant::now();
                    }
                }
                let gate = if screen.is_some() { next_at } else { retry_at };
                if Instant::now() >= gate && let Some(f) = st.pending.take() {
                    st.sending = true;
                    break Some(f);
                }
                let wait = if st.pending.is_some() {
                    gate.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))
                } else {
                    Duration::from_millis(500)
                };
                let wait = if screen.is_none() && locked { wait.min(Duration::from_millis(500)) } else { wait };
                let wait = if cfg.lights_out.is_some() { wait.min(LIGHTS_OUT_POLL) } else { wait };
                st = shared.wake.wait_timeout(st, wait).unwrap().0;
            }
        };
        let Some(frame) = frame else { break };

        let control = std::mem::take(&mut shared.state.lock().unwrap().control);
        if let Some(on) = control.replug {
            cfg.replug = on;
            recovery.enabled = on;
        }
        if let Some(action) = control.on_exit {
            cfg.on_exit = action;
        }
        if let Some(b) = control.brightness.filter(|&b| b != cfg.brightness) {
            cfg.brightness = b;
            send_brightness = true;
        }
        if let Some(o) = control.orientation.filter(|&o| o != cfg.orientation) {
            cfg.orientation = o;
            send_orientation = true;
        }

        if screen.is_none() {
            match connect(&cfg, first && cfg.hello) {
                Ok(s) => {
                    locked = false;
                    let mut st = shared.state.lock().unwrap();
                    st.stats.connected = true;
                    st.stats.port = Some(s.name().to_string());
                    st.stats.connects += 1;
                    st.stats.last_error = None;
                    screen = Some(s);
                    shown = None;
                    first = false;
                    (send_brightness, send_orientation) = (false, false);
                }
                Err(e) => {
                    let mut st = shared.state.lock().unwrap();
                    st.stats.connected = false;
                    st.stats.last_error = Some(format!("{e:#}"));
                    if st.pending.is_none() {
                        st.pending = Some(frame);
                    }
                    st.sending = false;
                    drop(st);
                    let wait = if is_lockup(&e) {
                        locked = true;
                        recovery.after_lockup(shared)
                    } else {
                        Duration::from_secs(2)
                    };
                    retry_at = Instant::now() + wait;
                    continue;
                }
            }
        }
        let Some(s) = screen.as_mut() else { continue };
        if send_orientation {
            // The panel addresses its memory the other way round: redraw all of it.
            shown = None;
        }

        let rects = strips(match &shown {
            Some(prev) if prev.width == frame.width && prev.height == frame.height => {
                diff::changed_rects(prev, &frame, &cfg.diff)
            }
            _ => vec![frame.full_rect()],
        });
        if rects.is_empty() && !send_brightness {
            shared.state.lock().unwrap().sending = false;
            continue;
        }

        let started = Instant::now();
        next_at = started + min_interval;
        let total = shared.state.lock().unwrap().stats.writes;
        let before = s.writes();
        let mut result = Ok(());
        if send_brightness {
            result = s.set_brightness(cfg.brightness);
        }
        if result.is_ok() && send_orientation {
            result = s.set_orientation(cfg.orientation);
        }
        let (result, bytes, writes) = match result {
            Ok(()) => {
                (send_brightness, send_orientation) = (false, false);
                let commands = s.writes() - before;
                let stopping = || lights_out() || shared.state.lock().unwrap().quit;
                let (result, bytes, writes) =
                    transmit(s, &frame, &rects, &mut history, epoch, total + commands, &stopping);
                (result, bytes, writes + commands)
            }
            Err(e) => (Err(e), 0, s.writes() - before),
        };
        let elapsed = started.elapsed();

        let mut st = shared.state.lock().unwrap();
        st.sending = false;
        match result {
            Ok(()) => {
                st.stats.updates += u64::from(!rects.is_empty());
                st.stats.rects += rects.len() as u64;
                st.stats.writes += writes;
                st.stats.bytes += bytes;
                st.stats.received = s.bytes_read();
                st.stats.busy += elapsed;
                drop(st);
                shown = Some(frame);
                recovery.succeeded();
            }
            Err(e) => {
                let msg = format!("{e:#}");
                st.stats.connected = false;
                st.stats.writes += writes;
                st.stats.failure_log = save_history(&history, &msg);
                st.stats.last_error = Some(msg);
                if st.pending.is_none() {
                    st.pending = Some(frame);
                }
                drop(st);
                screen = None;
                shown = None;
                locked = is_lockup(&e);
                port_gone = false;
                let wait = if locked { recovery.after_lockup(shared) } else { Duration::from_secs(1) };
                retry_at = Instant::now() + wait;
            }
        }
    }

    // An exit action set just before stopping, with no frame since to pick it up.
    if let Some(action) = std::mem::take(&mut shared.state.lock().unwrap().control).on_exit {
        cfg.on_exit = action;
    }
    if cfg.on_exit == ExitAction::Off {
        let result = turn_off(screen, cfg.port.as_deref(), cfg.replug);
        shared.state.lock().unwrap().stats.turned_off =
            Some(result.map(|()| Instant::now()).map_err(|e| format!("{e:#}")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn strips_cover_the_same_pixels_in_bounded_pieces() {
        for r in [
            Rect::new(0, 0, 320, 480),
            Rect::new(4, 8, 40, 400),
            Rect::new(0, 100, 320, 100),
            Rect::new(0, 3, 320, 95),
            Rect::new(16, 4, 16, 4),
        ] {
            let cut = strips(vec![r]);
            assert!(cut.iter().all(|s| s.x == r.x && s.w == r.w && s.h > 0), "{cut:?}");
            assert!(cut.iter().all(|s| s.area() * 2 <= STRIP_BYTES as u64), "{cut:?}");
            assert!(cut.windows(2).all(|p| p[0].bottom() == p[1].y), "{cut:?}");
            assert_eq!((cut[0].y, cut[cut.len() - 1].bottom()), (r.y, r.bottom()));
            assert!(!r.h.is_multiple_of(4) || cut.iter().all(|s| s.h.is_multiple_of(4)), "{cut:?}");
        }
        assert_eq!(strips(vec![Rect::new(0, 0, 320, 480)]).len(), 10);
        assert_eq!(strips(vec![Rect::new(16, 4, 16, 4), Rect::new(0, 8, 320, 48)]).len(), 2);
    }

    #[test]
    fn stops_by_itself_when_the_lights_go_out() {
        static OUT: AtomicBool = AtomicBool::new(false);
        // A port that does not exist, so nothing is sent.
        let link = Link::start(LinkConfig {
            port: Some("COM251".into()),
            brightness: 50,
            orientation: Orientation::Portrait,
            diff: DiffConfig::default(),
            on_exit: ExitAction::Off,
            pace: Duration::ZERO,
            settle: Duration::ZERO,
            max_rate: 0.0,
            hello: false,
            replug: true,
            lights_out: Some(|| OUT.load(Ordering::SeqCst)),
        });
        thread::sleep(Duration::from_millis(50));
        assert!(!link.is_finished());
        OUT.store(true, Ordering::SeqCst);
        let told = Instant::now();
        while !link.is_finished() && told.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        // It notices within 100 ms, waits a second for the screen, and says that it is not there.
        let limit = TURN_OFF_WAIT + Duration::from_millis(500);
        assert!(told.elapsed() < limit, "stopping took {:?}", told.elapsed());
        assert!(matches!(link.stop().turned_off, Some(Err(e)) if e.contains("COM251")));
    }
}
