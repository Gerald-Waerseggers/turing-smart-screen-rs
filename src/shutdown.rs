//! Graceful shutdown and sleep on Windows.
//!
//! A bitmap transfer cut short leaves the panel treating every later byte as pixels. So on
//! Ctrl+C, a closed console window, logoff or shutdown, the program stops rendering, lets the
//! link finish its current bitmap and applies the exit action (the backlight off, by default)
//! before Windows ends the process. The panel runs on USB power, which stays on while the PC
//! sleeps, so before a sleep the dashboard does the same and lets go of the screen, and takes
//! it back once the PC has woken up.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static QUIT: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
/// Set from the moment the PC starts going to sleep until it has woken up.
static ASLEEP: AtomicBool = AtomicBool::new(false);
/// Set once the dashboard has let go of the screen for the sleep.
static DARK: AtomicBool = AtomicBool::new(false);

/// Windows allows 5 s for close, logoff and shutdown handlers; keep a margin.
const GRACE: Duration = Duration::from_millis(4500);
/// Windows allows about 2 s to get ready for sleep; keep a margin.
const SLEEP_GRACE: Duration = Duration::from_millis(1800);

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

/// Whether the PC is going to sleep, or has not said yet that it woke up. Only programs that
/// run [`run_session_listener`] hear about sleep.
pub fn sleeping() -> bool {
    ASLEEP.load(Ordering::SeqCst)
}

/// Call once the screen has been let go of for the sleep: Windows waits for this, briefly.
pub fn ready_for_sleep() {
    DARK.store(true, Ordering::SeqCst);
}

/// Marks the PC awake again.
pub fn woke_up() {
    ASLEEP.store(false, Ordering::SeqCst);
}

/// The PC is about to sleep: tells the dashboard, then waits (briefly) until it has let go of
/// the screen. Returns whether it did in time.
pub(crate) fn prepare_for_sleep() -> bool {
    // It may come twice: broadcast, and through the registration in `run_session_listener`.
    if !ASLEEP.load(Ordering::SeqCst) {
        DARK.store(false, Ordering::SeqCst);
        ASLEEP.store(true, Ordering::SeqCst);
    }
    wait_for(&DARK, SLEEP_GRACE)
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

#[link(name = "kernel32")]
unsafe extern "system" {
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

unsafe extern "system" fn session_wnd_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                request_quit();
                wait_done(GRACE);
            }
            0
        }
        WM_POWERBROADCAST => {
            match wparam {
                PBT_APMSUSPEND => {
                    prepare_for_sleep();
                }
                // The second comes only when a person woke the PC.
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => woke_up(),
                _ => {}
            }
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
        let title = wide("turing-screen");
        let hwnd = CreateWindowExW(0, class_name.as_ptr(), title.as_ptr(), 0, 0, 0, 0, 0, 0, 0, instance, std::ptr::null_mut());
        if hwnd == 0 {
            wait_done(Duration::MAX);
            return;
        }
        // Sleep and wake-up are broadcast to top-level windows; registering also covers PCs
        // with modern standby.
        RegisterSuspendResumeNotification(hwnd, DEVICE_NOTIFY_WINDOW_HANDLE);
        SetTimer(hwnd, 1, 250, std::ptr::null());
        let mut msg: Msg = std::mem::zeroed();
        while !DONE.load(Ordering::SeqCst) && GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
