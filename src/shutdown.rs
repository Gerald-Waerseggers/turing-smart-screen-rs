//! Graceful shutdown and sleep on Windows.
//!
//! A bitmap transfer cut short leaves the panel treating every later byte as pixels. So on
//! Ctrl+C, a closed console window, logoff or shutdown, the program stops rendering, lets the
//! link finish its current bitmap and applies the exit action (the screen off, by default)
//! before Windows ends the process. The panel runs on USB power, which stays on while the PC
//! sleeps, so the dashboard does the same before a sleep.
//!
//! After a sleep the screen stays off until somebody uses the PC. A network card or a timer
//! can wake a PC every few minutes all night; Windows then leaves the monitors off and goes
//! back to sleep after two minutes. It tells the two kinds of wake-up apart: every one is
//! announced with `PBT_APMRESUMEAUTOMATIC`, and `PBT_APMRESUMESUSPEND` follows only once a
//! person is there.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

static QUIT: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
/// The current [`Power`].
static POWER: AtomicU8 = AtomicU8::new(Power::Awake as u8);
/// Set once the dashboard has turned the screen off for the sleep.
static DARK: AtomicBool = AtomicBool::new(false);
/// When the power state last changed. Held during each change, as the events come from two
/// threads.
static MOMENTS: Mutex<Moments> = Mutex::new(Moments { notice: None, awake_at_notice: Duration::ZERO, resumed: None });

/// Windows allows 5 s for close, logoff and shutdown handlers; keep a margin.
const GRACE: Duration = Duration::from_millis(4500);
/// Windows allows about 2 s to get ready for sleep; keep a margin.
const SLEEP_GRACE: Duration = Duration::from_millis(1800);
/// A PC that has been awake this long since it was going to sleep did not go to sleep, or did
/// not say that it woke up. Going to sleep takes up to 10 s.
const SLEEP_FALLBACK: Duration = Duration::from_secs(30);

/// What the PC is doing, as far as the screen is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    /// In use.
    Awake,
    /// Going to sleep, or asleep.
    Asleep,
    /// Woken up by something other than a person, and nobody has used it since.
    Unattended,
}

struct Moments {
    /// When Windows announced the sleep, logoff or shutdown.
    notice: Option<Instant>,
    /// [`time_awake`] at the notice of a sleep.
    awake_at_notice: Duration,
    /// When the PC woke up.
    resumed: Option<Instant>,
}

/// Set when the program should stop.
pub fn quit_flag() -> &'static AtomicBool {
    &QUIT
}

pub fn request_quit() {
    QUIT.store(true, Ordering::SeqCst);
}

/// Call once cleanup (link stopped, screen released) is complete.
pub fn mark_done() {
    DONE.store(true, Ordering::SeqCst);
}

pub fn wait_done(timeout: Duration) -> bool {
    wait_for(&DONE, timeout)
}

/// What the PC is doing. Always [`Power::Awake`] in programs that do not run
/// [`run_session_listener`].
pub fn power() -> Power {
    match POWER.load(Ordering::SeqCst) {
        p if p == Power::Asleep as u8 => Power::Asleep,
        p if p == Power::Unattended as u8 => Power::Unattended,
        _ => Power::Awake,
    }
}

/// Whether the screen should be off: the program is stopping, or the PC is not in use.
pub fn lights_out() -> bool {
    QUIT.load(Ordering::SeqCst) || power() != Power::Awake
}

/// When Windows announced the sleep, logoff or shutdown in progress.
pub fn notice() -> Option<Instant> {
    moments().notice
}

/// Call once the screen is off for the sleep: Windows waits for this, briefly.
pub fn ready_for_sleep() {
    DARK.store(true, Ordering::SeqCst);
}

fn moments() -> std::sync::MutexGuard<'static, Moments> {
    MOMENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The PC is about to sleep: tells the dashboard, then waits (briefly) until the screen is
/// off. Returns whether it was in time.
pub(crate) fn prepare_for_sleep() -> bool {
    {
        let mut m = moments();
        // Every sleep is announced more than once: to the callback, then to the window.
        if power() != Power::Asleep {
            *m = Moments { notice: Some(Instant::now()), awake_at_notice: time_awake(), resumed: None };
            DARK.store(false, Ordering::SeqCst);
            POWER.store(Power::Asleep as u8, Ordering::SeqCst);
        }
    }
    wait_for(&DARK, SLEEP_GRACE)
}

/// The PC is awake again, whatever woke it.
pub(crate) fn resumed() {
    let mut m = moments();
    if power() == Power::Asleep {
        m.resumed = Some(Instant::now());
        POWER.store(Power::Unattended as u8, Ordering::SeqCst);
    }
}

/// Somebody is using the PC.
pub(crate) fn person_is_back() {
    let mut m = moments();
    m.notice = None;
    POWER.store(Power::Awake as u8, Ordering::SeqCst);
}

/// Call now and then while the PC is not [`Power::Awake`]. Catches what the messages may miss:
/// a sleep that was called off, and a key press or mouse movement after a wake-up.
pub fn look_for_people() {
    let (awake_at_notice, resumed_at) = {
        let m = moments();
        (m.awake_at_notice, m.resumed)
    };
    match power() {
        Power::Asleep if time_awake().saturating_sub(awake_at_notice) >= SLEEP_FALLBACK => resumed(),
        Power::Unattended => {
            // Input from just after the wake-up counts, input from before the sleep does not.
            let margin = Duration::from_millis(100);
            if let (Some(woke), Some(idle)) = (resumed_at, since_input())
                && idle + margin < woke.elapsed()
            {
                person_is_back();
            }
        }
        _ => {}
    }
}

/// Time the PC has spent awake since it started.
fn time_awake() -> Duration {
    let mut ticks = 0u64;
    unsafe { QueryUnbiasedInterruptTime(&mut ticks) };
    Duration::from_nanos(ticks.saturating_mul(100))
}

/// How long ago a key was pressed or the mouse moved.
fn since_input() -> Option<Duration> {
    if cfg!(test) {
        return None; // somebody may well be using the PC while the tests run
    }
    let mut last = LastInputInfo { size: size_of::<LastInputInfo>() as u32, time: 0 };
    let ok = unsafe { GetLastInputInfo(&mut last) } != 0;
    ok.then(|| Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(last.time))))
}

fn wait_for(flag: &AtomicBool, timeout: Duration) -> bool {
    let start = Instant::now();
    while !flag.load(Ordering::SeqCst) {
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;

#[repr(C)]
struct WndClassW {
    style: u32,
    wnd_proc: Option<unsafe extern "system" fn(isize, u32, usize, isize) -> isize>,
    cls_extra: i32,
    wnd_extra: i32,
    instance: isize,
    icon: isize,
    cursor: isize,
    background: isize,
    menu_name: *const u16,
    class_name: *const u16,
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: [i32; 2],
    private: u32,
}

#[repr(C)]
struct LastInputInfo {
    size: u32,
    /// Milliseconds since Windows started, as [`GetTickCount`] counts them.
    time: u32,
}

/// `DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS`
#[repr(C)]
struct PowerSubscription {
    callback: unsafe extern "system" fn(isize, u32, *mut c_void) -> u32,
    context: isize,
}

#[link(name = "powrprof")]
unsafe extern "system" {
    fn PowerRegisterSuspendResumeNotification(flags: u32, recipient: *const PowerSubscription, handle: *mut isize) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryUnbiasedInterruptTime(ticks: *mut u64) -> i32;
    fn GetTickCount() -> u32;
    fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
    fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> isize;
    fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn CloseHandle(handle: isize) -> i32;
    fn GetLastError() -> u32;
    fn GetModuleHandleW(name: *const u16) -> isize;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(class: *const WndClassW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *mut c_void,
    ) -> isize;
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn SetTimer(hwnd: isize, id: usize, ms: u32, func: *const c_void) -> usize;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn RegisterSuspendResumeNotification(recipient: isize, flags: u32) -> isize;
    fn GetLastInputInfo(info: *mut LastInputInfo) -> i32;
}

const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_ACCESS_DENIED: u32 = 5;
const SYNCHRONIZE: u32 = 0x0010_0000;
const CTRL_CLOSE_EVENT: u32 = 2;
const WM_QUERYENDSESSION: u32 = 0x0011;
const WM_ENDSESSION: u32 = 0x0016;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMSUSPEND: usize = 0x0004;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const DEVICE_NOTIFY_WINDOW_HANDLE: u32 = 0;
const DEVICE_NOTIFY_CALLBACK: u32 = 2;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn console_handler(kind: u32) -> i32 {
    if QUIT.swap(true, Ordering::SeqCst) && kind < CTRL_CLOSE_EVENT {
        // Second Ctrl+C: the user insists. The next session reboots the panel if needed.
        std::process::exit(130);
    }
    if kind >= CTRL_CLOSE_EVENT {
        // Close, logoff and shutdown end the process as soon as this returns.
        wait_done(GRACE);
    }
    1
}

/// Handles Ctrl+C, Ctrl+Break, console close, logoff and shutdown by requesting a clean stop.
pub fn install_console_handler() {
    unsafe {
        SetConsoleCtrlHandler(Some(console_handler), 1);
    }
}

/// Returns `false` if another process already holds the named instance lock.
pub fn single_instance(name: &str) -> bool {
    let n = wide(&format!("Local\\{name}"));
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, n.as_ptr()) };
    // The handle is intentionally kept open for the life of the process.
    !(handle != 0 && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS)
}

/// A named lock that other processes see with [`instance_running`], held until dropped.
pub struct NamedLock(isize);

impl NamedLock {
    /// Holds `Local\{name}`; `None` when Windows refuses to create it.
    pub fn hold(name: &str) -> Option<Self> {
        let n = wide(&format!("Local\\{name}"));
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, n.as_ptr()) };
        (handle != 0).then_some(Self(handle))
    }
}

impl Drop for NamedLock {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Whether a process in this session holds the [`single_instance`] lock called `name`.
pub fn instance_running(name: &str) -> bool {
    let n = wide(&format!("Local\\{name}"));
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, n.as_ptr()) };
    if handle == 0 {
        // A lock made by an elevated process may exist without letting us open it.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    unsafe { CloseHandle(handle) };
    true
}

/// Acts on a sleep or wake-up message, from the callback or the window.
fn power_event(event: usize) {
    match event {
        PBT_APMSUSPEND => {
            prepare_for_sleep();
        }
        PBT_APMRESUMEAUTOMATIC => resumed(),
        // Follows the other one when a person woke the PC, or once somebody uses it.
        PBT_APMRESUMESUSPEND => person_is_back(),
        _ => {}
    }
}

static POWER_SUBSCRIPTION: PowerSubscription = PowerSubscription { callback: power_callback, context: 0 };

unsafe extern "system" fn power_callback(_context: isize, event: u32, _setting: *mut c_void) -> u32 {
    power_event(event as usize);
    0
}

unsafe extern "system" fn session_wnd_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                moments().notice = Some(Instant::now());
                request_quit();
                wait_done(GRACE);
            }
            0
        }
        WM_POWERBROADCAST => {
            power_event(wparam);
            1
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Runs a hidden window that receives logoff, shutdown, sleep and wake-up notifications.
/// Blocks until [`mark_done`] has been called. A console program needs it too: sleep comes to
/// windows only, and once a console program has loaded user32, so do logoff and shutdown.
pub fn run_session_listener() {
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class_name = wide("TuringScreenSession");
        let class = WndClassW {
            style: 0,
            wnd_proc: Some(session_wnd_proc),
            cls_extra: 0,
            wnd_extra: 0,
            instance,
            icon: 0,
            cursor: 0,
            background: 0,
            menu_name: std::ptr::null(),
            class_name: class_name.as_ptr(),
        };
        RegisterClassW(&class);
        // The callback hears about a sleep first, up to 5 s before the window does, which
        // leaves more time to turn the screen off.
        let mut handle = 0isize;
        let called =
            PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, &POWER_SUBSCRIPTION, &mut handle) == 0;
        let title = wide("turing-screen");
        let hwnd = CreateWindowExW(0, class_name.as_ptr(), title.as_ptr(), 0, 0, 0, 0, 0, 0, 0, instance, std::ptr::null_mut());
        if hwnd == 0 {
            wait_done(Duration::MAX);
            return;
        }
        // Sleep and wake-up are also broadcast to top-level windows, except on PCs with modern
        // standby. Those need one of the two registrations.
        if !called {
            RegisterSuspendResumeNotification(hwnd, DEVICE_NOTIFY_WINDOW_HANDLE);
        }
        SetTimer(hwnd, 1, 250, std::ptr::null());
        let mut msg: Msg = std::mem::zeroed();
        while !DONE.load(Ordering::SeqCst) && GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
