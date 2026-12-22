//! Frame rate of the game on the main screen, measured the way PresentMon and the Xbox Game
//! Bar measure it: from the present events that Windows' graphics stack writes to Event
//! Tracing for Windows (ETW). Nothing is injected into the game.
//!
//! * DXGI (Direct3D 10, 11 and 12) and Direct3D 9 log an event for every `Present` call, that
//!   is for every frame the game renders.
//! * Vulkan and OpenGL games present without those runtimes. For a process that logs none of
//!   their events, the graphics kernel's (DxgKrnl) present events are counted instead: on this
//!   PC its `Present` event came once per frame for DXGI programs and for an OpenGL test
//!   window alike.
//!
//! The game is a program in front on the main screen (the window at its centre, or the
//! foreground window when that is on the main screen) that draws frames non-stop, as games do,
//! and that either fills the screen (full screen or borderless) or is in the list of games
//! Windows keeps for the Xbox Game Bar and Game Mode. Other programs draw only when something
//! changes; that list tells a game in a window from them. Once found, the game stays the game
//! while it is in front, through loading screens and menus, until it has been gone from the
//! front for a few seconds or has drawn nothing for ten.
//!
//! A trace session needs administrator rights or membership of the built-in "Performance Log
//! Users" group, which the Xbox Game Bar's FPS widget sets up when asked to.

use super::win::{known_game_paths, wide};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Name of the dashboard's trace session. There is one per PC: starting it again takes it
/// over, which is how a session left by a dashboard that did not stop cleanly is reused.
pub const SESSION_NAME: &str = "turing-screen-fps";
/// The command-line tools' session (`turing-screen fps`, `preview`), so that they do not take
/// the dashboard's over.
pub const TOOL_SESSION_NAME: &str = "turing-screen-fps-tool";

/// 100 ns, the unit of ETW timestamps.
const SECOND: i64 = 10_000_000;
/// Frames further back are forgotten; the average and the lows cover this much.
const WINDOW: i64 = 30 * SECOND;
/// A gap this long is a pause (a loading screen, the game in the background), not a frame.
const PAUSE: i64 = SECOND;
/// A process that presented within this time still counts as presenting. Events reach us up
/// to a second late.
const RECENT: i64 = 2 * SECOND;
/// A program draws non-stop when its frames cover this much time without a gap of
/// [`STEADY_GAP`]. Other programs draw when something changes: a terminal's cursor blinks about
/// twice a second.
const STEADY: i64 = 2 * SECOND;
const STEADY_GAP: i64 = SECOND / 4;
/// The game stays the game this long after it was last in front (the Alt+Tab switcher or the
/// Game Bar over it for a moment)...
const GRACE: i64 = 3 * SECOND;
/// ...and while it drew a frame within this time.
const HOLD: i64 = 10 * SECOND;
/// How often the list of games Windows knows is read again, when it is needed.
const KNOWN_GAMES_EVERY: Duration = Duration::from_secs(30);
/// Programs that can fill the screen and draw non-stop without being games: Windows' desktop
/// and Task View, lock screen, Xbox Game Bar and screenshot overlay, and video players.
const NOT_GAMES: [&str; 14] = [
    "explorer",
    "LockApp",
    "GameBar",
    "ScreenClippingHost",
    "SnippingTool",
    "vlc",
    "mpv",
    "mpc-hc64",
    "mpc-be64",
    "PotPlayerMini64",
    "wmplayer",
    "Video.UI",
    "Microsoft.Media.Player",
    "fladder",
];
/// Pixels a full-screen window may fall short of its monitor by. This program is not DPI aware,
/// so Windows scales both rectangles to it, and they can round apart.
const FILL_SLACK: i32 = 2;

// ---- What the dashboard gets ----------------------------------------------------------------

/// What the Gaming design shows about the game.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Fps {
    /// Not measured: the Gaming design is not shown.
    #[default]
    Off,
    /// Measured, but no game is in front on the main screen.
    Idle,
    /// The game in front on the main screen.
    Game(GameFps),
    /// Windows refused the trace session; why.
    Unavailable(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameFps {
    /// The game's window title, else its program name.
    pub name: String,
    pub pid: u32,
    /// Frames per second over the last second.
    pub fps: f32,
    /// Average over the last 30 seconds.
    pub avg: f32,
    /// Frame rate of the slowest 1% of frames in the last 30 seconds.
    pub low_1: f32,
    /// Frame rate of the slowest 0.1% of frames in the last 30 seconds.
    pub low_01: f32,
    /// Mean frame time over the last second, in milliseconds.
    pub frame_ms: f32,
    /// Slowest frame since the previous sample, in milliseconds.
    pub worst_ms: f32,
    /// Refresh rate of the main screen.
    pub refresh_hz: Option<u32>,
    /// Seconds since the game started.
    pub running_secs: u64,
    pub api: Api,
}

/// Where the frames were counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Api {
    #[default]
    Dxgi,
    D3d9,
    /// The graphics kernel: Vulkan, OpenGL and anything else.
    Kernel,
}

impl Api {
    pub fn label(self) -> &'static str {
        match self {
            Api::Dxgi => "DXGI",
            Api::D3d9 => "D3D9",
            Api::Kernel => "DxgKrnl",
        }
    }
}

/// Whether a program in front on the main screen is taken for the game, and if not, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Game,
    /// It draws no frames.
    NoFrames,
    /// It began drawing less than [`STEADY`] ago.
    Starting,
    /// It draws frames only now and then, as programs do when something changes.
    NotSteady,
    /// It draws non-stop in a window, and Windows does not know it as a game.
    Windowed,
    /// Part of Windows, or a video player.
    NotAGame,
}

impl Verdict {
    pub fn describe(self) -> &'static str {
        match self {
            Verdict::Game => "the game",
            Verdict::NoFrames => "draws no frames",
            Verdict::Starting => "began drawing under two seconds ago",
            Verdict::NotSteady => "draws only now and then",
            Verdict::Windowed => "draws in a window and is not in Windows' list of games",
            Verdict::NotAGame => "part of Windows or a video player",
        }
    }
}

/// A program in front on the main screen, for `turing-screen fps`.
#[derive(Clone, Debug)]
pub struct InFront {
    pub pid: u32,
    /// Its window title, else its program name.
    pub name: String,
    pub fps: Option<f32>,
    pub api: Option<Api>,
    pub verdict: Verdict,
    hwnd: isize,
}

// ---- ETW bindings ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Guid(u32, u16, u16, [u8; 8]);

/// Microsoft-Windows-DXGI.
const DXGI: Guid = Guid(0xCA11_C036, 0x0102, 0x4A2D, [0xA6, 0xAD, 0xF0, 0x3C, 0xFE, 0xD5, 0xD3, 0xC9]);
/// Microsoft-Windows-D3D9.
const D3D9: Guid = Guid(0x783A_CA0A, 0x790E, 0x4D7F, [0x84, 0x51, 0xAA, 0x85, 0x05, 0x11, 0xC6, 0xB9]);
/// Microsoft-Windows-DxgKrnl.
const DXGKRNL: Guid = Guid(0x802E_C45A, 0x1E99, 0x4B83, [0x99, 0x20, 0x87, 0xC9, 0x82, 0x77, 0xBA, 0x9D]);

/// `Present` start events, logged when the game calls `Present`.
const DXGI_PRESENT: u16 = 42;
const D3D9_PRESENT: u16 = 1;
/// DxgKrnl events that come once per frame a program presents: `Present`,
/// `PresentHistoryDetailed` start and `PresentMultiPlaneOverlay`. Each is counted on its own
/// and the busiest one counts, so a frame that logs two of them still counts once.
const KERNEL_PRESENT: &[u16] = &[184, 215, 251];
/// The kernel's other present-path events, enabled too for `turing-screen fps --events`.
const KERNEL_DIAGNOSTIC: &[u16] = &[116, 166, 168, 171, 172, 173, 184, 215, 251, 252, 259, 266, 469, 470];

const WNODE_FLAG_TRACED_GUID: u32 = 0x0002_0000;
const EVENT_TRACE_REAL_TIME_MODE: u32 = 0x0000_0100;
const EVENT_TRACE_USE_MS_FLUSH_TIMER: u32 = 0x0000_0010;
const EVENT_TRACE_CONTROL_STOP: u32 = 1;
const EVENT_TRACE_CONTROL_FLUSH: u32 = 3;
const EVENT_CONTROL_CODE_ENABLE_PROVIDER: u32 = 1;
const PROCESS_TRACE_MODE_REAL_TIME: u32 = 0x0000_0100;
const PROCESS_TRACE_MODE_EVENT_RECORD: u32 = 0x1000_0000;
const EVENT_FILTER_TYPE_EVENT_ID: u32 = 0x8000_0200;
const ENABLE_TRACE_PARAMETERS_VERSION_2: u32 = 2;
const EVENT_HEADER_FLAG_64_BIT_HEADER: u16 = 0x0040;
const TRACE_LEVEL_VERBOSE: u8 = 5;
const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_ALREADY_EXISTS: u32 = 183;

#[repr(C)]
struct WnodeHeader {
    buffer_size: u32,
    provider_id: u32,
    historical_context: u64,
    time_stamp: i64,
    guid: Guid,
    client_context: u32,
    flags: u32,
}

/// `EVENT_TRACE_PROPERTIES`.
#[repr(C)]
struct TraceProperties {
    wnode: WnodeHeader,
    buffer_size: u32,
    minimum_buffers: u32,
    maximum_buffers: u32,
    maximum_file_size: u32,
    log_file_mode: u32,
    flush_timer: u32,
    enable_flags: u32,
    flush_threshold: i32,
    number_of_buffers: u32,
    free_buffers: u32,
    events_lost: u32,
    buffers_written: u32,
    log_buffers_lost: u32,
    real_time_buffers_lost: u32,
    logger_thread_id: isize,
    log_file_name_offset: u32,
    logger_name_offset: u32,
}

/// The properties followed by the room StartTrace and ControlTrace want for the session name.
#[repr(C)]
struct PropertiesBuf {
    props: TraceProperties,
    name: [u16; 128],
}

impl PropertiesBuf {
    fn new() -> Box<Self> {
        // SAFETY: plain integers; all zero is a valid value.
        let mut b: Box<Self> = Box::new(unsafe { std::mem::zeroed() });
        b.props.wnode.buffer_size = size_of::<Self>() as u32;
        b.props.wnode.flags = WNODE_FLAG_TRACED_GUID;
        // Timestamps from the performance counter (QPC); consumers get them as FILETIME.
        b.props.wnode.client_context = 1;
        // Hand events over every 200 ms instead of when a buffer fills.
        b.props.log_file_mode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_USE_MS_FLUSH_TIMER;
        b.props.flush_timer = 200;
        b.props.buffer_size = 64;
        b.props.minimum_buffers = 4;
        b.props.maximum_buffers = 32;
        b.props.logger_name_offset = size_of::<TraceProperties>() as u32;
        b
    }
}

/// `EVENT_TRACE_HEADER`.
#[repr(C)]
struct TraceHeader {
    size: u16,
    field_type_flags: u16,
    version: u32,
    thread_id: u32,
    process_id: u32,
    time_stamp: i64,
    guid: Guid,
    processor_time: u64,
}

/// `EVENT_TRACE`.
#[repr(C)]
struct EventTrace {
    header: TraceHeader,
    instance_id: u32,
    parent_instance_id: u32,
    parent_guid: Guid,
    mof_data: *mut c_void,
    mof_length: u32,
    client_context: u32,
}

/// `TIME_ZONE_INFORMATION`.
#[repr(C)]
struct TimeZone {
    bias: i32,
    standard_name: [u16; 32],
    standard_date: [u16; 8],
    standard_bias: i32,
    daylight_name: [u16; 32],
    daylight_date: [u16; 8],
    daylight_bias: i32,
}

/// `TRACE_LOGFILE_HEADER`.
#[repr(C)]
struct LogfileHeader {
    buffer_size: u32,
    version: u32,
    provider_version: u32,
    number_of_processors: u32,
    end_time: i64,
    timer_resolution: u32,
    maximum_file_size: u32,
    log_file_mode: u32,
    buffers_written: u32,
    log_instance_guid: Guid,
    logger_name: *mut u16,
    log_file_name: *mut u16,
    time_zone: TimeZone,
    boot_time: i64,
    perf_freq: i64,
    start_time: i64,
    reserved_flags: u32,
    buffers_lost: u32,
}

/// `EVENT_TRACE_LOGFILEW`.
#[repr(C)]
struct TraceLogfile {
    log_file_name: *mut u16,
    logger_name: *mut u16,
    current_time: i64,
    buffers_read: u32,
    process_trace_mode: u32,
    current_event: EventTrace,
    logfile_header: LogfileHeader,
    buffer_callback: *mut c_void,
    buffer_size: u32,
    filled: u32,
    events_lost: u32,
    event_record_callback: Option<unsafe extern "system" fn(*mut EventRecord)>,
    is_kernel_trace: u32,
    context: *mut c_void,
}

/// `EVENT_DESCRIPTOR`.
#[repr(C)]
struct EventDescriptor {
    id: u16,
    version: u8,
    channel: u8,
    level: u8,
    opcode: u8,
    task: u16,
    keyword: u64,
}

/// `EVENT_HEADER`.
#[repr(C)]
struct EventHeader {
    size: u16,
    header_type: u16,
    flags: u16,
    event_property: u16,
    thread_id: u32,
    process_id: u32,
    time_stamp: i64,
    provider_id: Guid,
    descriptor: EventDescriptor,
    processor_time: u64,
    activity_id: Guid,
}

/// `EVENT_RECORD`.
#[repr(C)]
struct EventRecord {
    header: EventHeader,
    buffer_context: u32,
    extended_data_count: u16,
    user_data_length: u16,
    extended_data: *mut c_void,
    user_data: *mut c_void,
    user_context: *mut c_void,
}

/// `EVENT_FILTER_DESCRIPTOR`.
#[repr(C)]
struct FilterDescriptor {
    ptr: u64,
    size: u32,
    kind: u32,
}

/// `ENABLE_TRACE_PARAMETERS`.
#[repr(C)]
struct EnableParameters {
    version: u32,
    enable_property: u32,
    control_flags: u32,
    source_id: Guid,
    filters: *const FilterDescriptor,
    filter_count: u32,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn StartTraceW(handle: *mut u64, name: *const u16, props: *mut TraceProperties) -> u32;
    fn ControlTraceW(handle: u64, name: *const u16, props: *mut TraceProperties, code: u32) -> u32;
    #[allow(clippy::too_many_arguments)]
    fn EnableTraceEx2(
        handle: u64,
        provider: *const Guid,
        code: u32,
        level: u8,
        any_keyword: u64,
        all_keyword: u64,
        timeout: u32,
        params: *const EnableParameters,
    ) -> u32;
    fn OpenTraceW(logfile: *mut TraceLogfile) -> u64;
    fn ProcessTrace(handles: *const u64, count: u32, start: *const i64, end: *const i64) -> u32;
    fn CloseTrace(handle: u64) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLastError() -> u32;
    fn GetSystemTimePreciseAsFileTime(time: *mut i64);
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn QueryFullProcessImageNameW(process: isize, flags: u32, name: *mut u16, size: *mut u32) -> i32;
    fn GetProcessTimes(process: isize, creation: *mut i64, exit: *mut i64, kernel: *mut i64, user: *mut i64) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}

/// `RECT`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// `MONITORINFO`.
#[repr(C)]
#[derive(Default)]
struct MonitorInfo {
    size: u32,
    monitor: Rect,
    work: Rect,
    flags: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetSystemMetrics(index: i32) -> i32;
    fn WindowFromPoint(point: Point) -> isize;
    fn GetAncestor(hwnd: isize, flags: u32) -> isize;
    fn GetForegroundWindow() -> isize;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    fn GetWindowTextW(hwnd: isize, text: *mut u16, max: i32) -> i32;
    fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
    fn MonitorFromPoint(point: Point, flags: u32) -> isize;
    fn EnumDisplaySettingsW(device: *const u16, mode: u32, devmode: *mut u8) -> i32;
    fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
    fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    fn IsWindow(hwnd: isize) -> i32;
}

const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const GA_ROOT: u32 = 2;
const MONITOR_DEFAULTTONULL: u32 = 0;
const MONITOR_DEFAULTTOPRIMARY: u32 = 1;
const ENUM_CURRENT_SETTINGS: u32 = 0xFFFF_FFFF;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

fn now() -> i64 {
    let mut t = 0i64;
    // SAFETY: writes one FILETIME.
    unsafe { GetSystemTimePreciseAsFileTime(&mut t) };
    t
}

// ---- The trace session ----------------------------------------------------------------------

/// A real-time trace session and the thread that consumes it. Dropping it stops both.
struct Trace {
    session: u64,
    consumer: u64,
    thread: Option<JoinHandle<()>>,
    /// The `Arc<Mutex<Store>>` lent to the callback.
    context: *const Mutex<Store>,
}

// SAFETY: the context pointer is only used to release the Arc once the consumer has stopped.
unsafe impl Send for Trace {}

impl Trace {
    fn start(store: &Arc<Mutex<Store>>, session_name: &str, diagnostic: bool) -> Result<Self, u32> {
        let name = wide(session_name);
        let mut session = 0u64;
        let mut props = PropertiesBuf::new();
        // SAFETY: valid name and properties buffer.
        let mut rc = unsafe { StartTraceW(&mut session, name.as_ptr(), &mut props.props) };
        if rc == ERROR_ALREADY_EXISTS {
            // Left by a program that did not stop cleanly: take it over.
            stop_session(session_name);
            props = PropertiesBuf::new();
            rc = unsafe { StartTraceW(&mut session, name.as_ptr(), &mut props.props) };
        }
        if rc != 0 {
            return Err(rc);
        }
        let mut trace = Self { session, consumer: INVALID_PROCESSTRACE_HANDLE, thread: None, context: std::ptr::null() };

        // The runtimes' Present events carry the "Events" keyword; DxgKrnl's present paths the
        // "Base" and "Present" ones.
        let rc = trace.enable(&DXGI, 0x2, &[DXGI_PRESENT]);
        if rc != 0 {
            return Err(rc);
        }
        trace.enable(&D3D9, 0x2, &[D3D9_PRESENT]);
        trace.enable(&DXGKRNL, 0x1 | 0x800_0000, if diagnostic { KERNEL_DIAGNOSTIC } else { KERNEL_PRESENT });

        // SAFETY: all zero is a valid EVENT_TRACE_LOGFILEW.
        let mut logfile: TraceLogfile = unsafe { std::mem::zeroed() };
        logfile.logger_name = name.as_ptr().cast_mut();
        logfile.process_trace_mode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.event_record_callback = Some(on_event);
        trace.context = Arc::into_raw(store.clone());
        logfile.context = trace.context.cast_mut().cast();
        // SAFETY: valid logfile; the name is only read during the call.
        let consumer = unsafe { OpenTraceW(&mut logfile) };
        if consumer == INVALID_PROCESSTRACE_HANDLE {
            return Err(unsafe { GetLastError() });
        }
        trace.consumer = consumer;
        trace.thread = Some(
            std::thread::Builder::new()
                .name("fps-trace".into())
                .spawn(move || {
                    // SAFETY: blocks until the session stops or the handle is closed.
                    unsafe { ProcessTrace(&consumer, 1, std::ptr::null(), std::ptr::null()) };
                })
                .map_err(|_| 8u32)?,
        );
        Ok(trace)
    }

    /// Enables `provider`'s events `ids` with any of `keywords`.
    fn enable(&self, provider: &Guid, keywords: u64, ids: &[u16]) -> u32 {
        // EVENT_FILTER_EVENT_ID: FilterIn = 1, Reserved, Count, then the ids.
        let mut filter: Vec<u16> = vec![1, ids.len() as u16];
        filter.extend_from_slice(ids);
        let desc = FilterDescriptor { ptr: filter.as_ptr() as u64, size: (filter.len() * 2) as u32, kind: EVENT_FILTER_TYPE_EVENT_ID };
        let params = EnableParameters {
            version: ENABLE_TRACE_PARAMETERS_VERSION_2,
            enable_property: 0,
            control_flags: 0,
            source_id: Guid::default(),
            filters: &desc,
            filter_count: 1,
        };
        // SAFETY: the filter outlives the call.
        unsafe { EnableTraceEx2(self.session, provider, EVENT_CONTROL_CODE_ENABLE_PROVIDER, TRACE_LEVEL_VERBOSE, keywords, 0, 0, &params) }
    }

    /// Whether events still arrive: false once the session was stopped from outside.
    fn alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Hands buffered events to the consumer now rather than at the next flush.
    fn flush(&self) {
        let mut props = PropertiesBuf::new();
        // SAFETY: valid session handle and properties buffer.
        unsafe { ControlTraceW(self.session, std::ptr::null(), &mut props.props, EVENT_TRACE_CONTROL_FLUSH) };
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        let mut props = PropertiesBuf::new();
        // SAFETY: handles from StartTrace and OpenTrace; ProcessTrace returns once the session
        // stops or its handle closes, after which the callback no longer runs.
        unsafe {
            ControlTraceW(self.session, std::ptr::null(), &mut props.props, EVENT_TRACE_CONTROL_STOP);
            if self.consumer != INVALID_PROCESSTRACE_HANDLE {
                CloseTrace(self.consumer);
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if !self.context.is_null() {
            // SAFETY: from Arc::into_raw in `start`; the consumer thread has ended.
            drop(unsafe { Arc::from_raw(self.context) });
        }
    }
}

/// Stops the trace session `session`, wherever it was started. Returns whether it was running.
pub fn stop_session(session: &str) -> bool {
    let name = wide(session);
    let mut props = PropertiesBuf::new();
    // SAFETY: valid name and properties buffer.
    (unsafe { ControlTraceW(0, name.as_ptr(), &mut props.props, EVENT_TRACE_CONTROL_STOP) }) == 0
}

/// Called by ProcessTrace for every event.
unsafe extern "system" fn on_event(rec: *mut EventRecord) {
    // SAFETY: ETW passes a valid record; its context is the `Mutex<Store>` given to OpenTrace,
    // which is kept alive until the consumer thread ends.
    let rec = unsafe { &*rec };
    let store = unsafe { &*(rec.user_context as *const Mutex<Store>) };
    let h = &rec.header;
    let api = match h.provider_id {
        DXGI => Api::Dxgi,
        D3D9 => Api::D3d9,
        DXGKRNL => Api::Kernel,
        _ => return,
    };
    let id = h.descriptor.id;
    let Ok(mut s) = store.lock() else { return };
    if s.counting {
        *s.counts.entry((h.process_id, api, id)).or_default() += 1;
    }
    let chain = match (api, id) {
        (Api::Dxgi, DXGI_PRESENT) | (Api::D3d9, D3D9_PRESENT) => first_pointer(rec),
        (Api::Kernel, id) if KERNEL_PRESENT.contains(&id) => u64::from(id),
        _ => return,
    };
    s.push(h.process_id, api, chain, h.time_stamp);
}

/// The event's first field: the swap chain, for the runtimes' Present events.
fn first_pointer(rec: &EventRecord) -> u64 {
    let n = if rec.header.flags & EVENT_HEADER_FLAG_64_BIT_HEADER != 0 { 8 } else { 4 };
    if usize::from(rec.user_data_length) < n || rec.user_data.is_null() {
        return 0;
    }
    let mut b = [0u8; 8];
    // SAFETY: the payload holds at least `n` bytes.
    unsafe { std::ptr::copy_nonoverlapping(rec.user_data as *const u8, b.as_mut_ptr(), n) };
    u64::from_le_bytes(b)
}

// ---- Frame times ----------------------------------------------------------------------------

/// Present times, by process, where they were counted and swap chain (for the kernel's, the
/// event id).
#[derive(Default)]
struct Store {
    chains: HashMap<(u32, Api, u64), VecDeque<i64>>,
    /// Events by process, provider and id while `counting` (for `turing-screen fps --events`).
    counts: HashMap<(u32, Api, u16), u32>,
    counting: bool,
}

impl Store {
    fn push(&mut self, pid: u32, api: Api, chain: u64, t: i64) {
        let times = self.chains.entry((pid, api, chain)).or_default();
        // Events from different processors can arrive slightly out of order.
        let at = times.iter().rposition(|&x| x <= t).map_or(0, |i| i + 1);
        times.insert(at, t);
        while times.front().is_some_and(|&f| f < t - WINDOW) {
            times.pop_front();
        }
    }

    /// Forgets processes that stopped presenting.
    fn prune(&mut self, now: i64) {
        self.chains.retain(|_, t| t.back().is_some_and(|&b| b > now - WINDOW));
    }

    /// The present times that count for `pid`: its busiest swap chain (or kernel event) of
    /// those that presented within `within` of `now`. The runtimes' events count frames
    /// exactly, so the kernel's are only used for a process that logs none (Vulkan, OpenGL).
    fn frames_of(&self, pid: u32, now: i64, within: i64) -> Option<(&VecDeque<i64>, Api)> {
        let busiest = |kernel: bool| {
            self.chains
                .iter()
                .filter(|((p, api, _), t)| {
                    *p == pid && (*api == Api::Kernel) == kernel && t.back().is_some_and(|&b| b > now - within)
                })
                .max_by_key(|(_, t)| t.iter().rev().take_while(|&&x| x > now - within).count())
                .map(|((_, api, _), t)| (t, *api))
        };
        busiest(false).or_else(|| busiest(true))
    }

    /// When `pid` last presented, by any of its swap chains: a game makes a new one when its
    /// resolution changes.
    fn last_frame(&self, pid: u32) -> Option<i64> {
        self.chains.iter().filter(|(k, _)| k.0 == pid).filter_map(|(_, t)| t.back().copied()).max()
    }

    /// Every process that presented recently, with where it was counted.
    fn presenting(&self, now: i64) -> Vec<(u32, Api)> {
        let mut pids: Vec<u32> = self.chains.keys().map(|k| k.0).collect();
        pids.sort_unstable();
        pids.dedup();
        pids.into_iter().filter_map(|pid| self.frames_of(pid, now, RECENT).map(|(_, api)| (pid, api))).collect()
    }
}

/// Frame statistics of one swap chain.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Stats {
    fps: f32,
    avg: f32,
    low_1: f32,
    low_01: f32,
    frame_ms: f32,
    worst_ms: f32,
}

/// Statistics of the sorted present times `t`; `worst_ms` covers the frames after `since`.
fn stats(t: &VecDeque<i64>, since: i64) -> Option<Stats> {
    let newest = *t.back()?;
    // The last second, or less while the program has been watched for less.
    let span = (newest - t.front()?).min(SECOND);
    let in_span = t.iter().rev().take_while(|&&x| x > newest - span).count();
    let mut frames: Vec<i64> = Vec::with_capacity(t.len());
    let (mut recent_sum, mut recent_n, mut worst) = (0i64, 0u32, 0i64);
    for (a, b) in t.iter().zip(t.iter().skip(1)) {
        let ft = b - a;
        if ft <= 0 || ft > PAUSE {
            continue;
        }
        frames.push(ft);
        if *b > newest - SECOND {
            recent_sum += ft;
            recent_n += 1;
        }
        if *b > since {
            worst = worst.max(ft);
        }
    }
    if recent_n == 0 {
        return None;
    }
    let total: i64 = frames.iter().sum();
    let per_sec = |n: f64, sum: i64| (n * SECOND as f64 / sum as f64) as f32;
    // Average frame rate of the slowest `share` of frames.
    let mut low = |share: f64| {
        let k = ((frames.len() as f64 * share).ceil() as usize).clamp(1, frames.len());
        let (slower, kth, _) = frames.select_nth_unstable_by(k - 1, |a, b| b.cmp(a));
        per_sec(k as f64, slower.iter().sum::<i64>() + *kth)
    };
    let (low_1, low_01) = (low(0.01), low(0.001));
    // From the mean frame time while frames come steadily; from their number for a program
    // that presents in bursts, whose frames would otherwise read as hundreds per second.
    let fps = if recent_sum >= span / 2 { per_sec(f64::from(recent_n), recent_sum) } else { per_sec(in_span as f64, span) };
    let ms = |ticks: i64| ticks as f32 / 10_000.0;
    Some(Stats {
        fps,
        avg: per_sec(frames.len() as f64, total),
        low_1,
        low_01,
        frame_ms: 1000.0 / fps,
        worst_ms: ms(worst).max(1000.0 / fps),
    })
}

/// Whether the sorted present times `t` show a program drawing non-stop: frames for the last
/// [`STEADY`] without a gap of [`STEADY_GAP`].
fn steady(t: &VecDeque<i64>) -> bool {
    let Some(&newest) = t.back() else { return false };
    let mut later = newest;
    for &x in t.iter().rev().skip(1) {
        if later - x > STEADY_GAP {
            return false;
        }
        if x <= newest - STEADY {
            return true;
        }
        later = x;
    }
    false
}

/// What a program in front is taken for, from its program name, its recent present times,
/// whether its window fills its monitor and whether Windows knows it as a game. The last two
/// are only asked when they decide.
fn verdict(exe: &str, frames: Option<&VecDeque<i64>>, fills: impl FnOnce() -> bool, known: impl FnOnce() -> bool) -> Verdict {
    if NOT_GAMES.iter().any(|n| exe.eq_ignore_ascii_case(n)) {
        return Verdict::NotAGame;
    }
    let Some(t) = frames else { return Verdict::NoFrames };
    if t.back().zip(t.front()).is_some_and(|(newest, oldest)| newest - oldest < STEADY) {
        Verdict::Starting
    } else if !steady(t) {
        Verdict::NotSteady
    } else if fills() || known() {
        Verdict::Game
    } else {
        Verdict::Windowed
    }
}

/// Whether the window rectangle `w` covers the monitor rectangle `m`, as a game in full screen
/// or borderless does. A maximized window leaves out the taskbar.
fn covers(w: Rect, m: Rect) -> bool {
    w.left <= m.left + FILL_SLACK
        && w.top <= m.top + FILL_SLACK
        && w.right >= m.right - FILL_SLACK
        && w.bottom >= m.bottom - FILL_SLACK
}

/// Whether `hwnd` fills the monitor it is on.
fn fills_its_monitor(hwnd: isize) -> bool {
    let mut w = Rect::default();
    let mut info = MonitorInfo { size: size_of::<MonitorInfo>() as u32, ..MonitorInfo::default() };
    // SAFETY: plain Win32 queries into local structs.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        if monitor == 0 || GetWindowRect(hwnd, &mut w) == 0 || GetMonitorInfoW(monitor, &mut info) == 0 {
            return false;
        }
    }
    covers(w, info.monitor)
}

// ---- The game on the main screen ------------------------------------------------------------

/// Processes with a window in front on the main screen, each with that window: the window at
/// the primary monitor's centre and the top-level window holding it, then the foreground
/// window when it is on the primary monitor.
fn main_screen_windows() -> Vec<(u32, isize)> {
    // SAFETY: plain Win32 queries.
    unsafe {
        let center = Point { x: GetSystemMetrics(SM_CXSCREEN) / 2, y: GetSystemMetrics(SM_CYSCREEN) / 2 };
        let mut out: Vec<(u32, isize)> = Vec::new();
        let mut add = |hwnd: isize| {
            let mut pid = 0u32;
            if hwnd != 0 && GetWindowThreadProcessId(hwnd, &mut pid) != 0 && pid != 0 && !out.iter().any(|w| w.0 == pid) {
                out.push((pid, GetAncestor(hwnd, GA_ROOT)));
            }
        };
        let at = WindowFromPoint(center);
        add(at);
        if at != 0 {
            add(GetAncestor(at, GA_ROOT));
        }
        let fg = GetForegroundWindow();
        if fg != 0 && MonitorFromWindow(fg, MONITOR_DEFAULTTONULL) == MonitorFromPoint(center, MONITOR_DEFAULTTOPRIMARY) {
            add(fg);
        }
        out
    }
}

fn window_title(hwnd: isize) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: the buffer holds `len` characters.
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string()
}

/// Refresh rate of the primary monitor.
fn refresh_hz() -> Option<u32> {
    // DEVMODEW: dmSize at 68, dmDisplayFrequency at 184.
    let mut dm = [0u8; 220];
    dm[68..70].copy_from_slice(&220u16.to_le_bytes());
    // SAFETY: a DEVMODEW-sized buffer with dmSize set.
    if unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, dm.as_mut_ptr()) } == 0 {
        return None;
    }
    let hz = u32::from_le_bytes(dm[184..188].try_into().unwrap());
    (hz > 1).then_some(hz)
}

/// A process's program name (without `.exe`), path in lower case and start time.
#[derive(Clone, Debug, Default)]
struct ProcInfo {
    exe: String,
    path: String,
    started: Option<i64>,
}

fn proc_info(pid: u32) -> ProcInfo {
    // SAFETY: the handle is closed before returning; buffers are sized as passed.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h == 0 {
            return ProcInfo::default();
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let path = if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        let file = path.rsplit('\\').next().unwrap_or(&path);
        let exe = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_string();
        let (mut created, mut exited, mut kernel, mut user) = (0i64, 0i64, 0i64, 0i64);
        let started = (GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) != 0).then_some(created);
        CloseHandle(h);
        ProcInfo { exe, path: path.to_lowercase(), started }
    }
}

/// The window title, else the program name.
fn name(title: String, exe: &str) -> String {
    if title.is_empty() { exe.to_string() } else { title }
}

/// The programs Windows knows as games ([`known_game_paths`]), in lower case.
#[derive(Default)]
struct KnownGames {
    paths: HashSet<String>,
    read: Option<Instant>,
}

impl KnownGames {
    /// Whether the program at `path` (in lower case) is one; the list is read again when it is
    /// older than [`KNOWN_GAMES_EVERY`], so a game Windows has just recognized counts soon.
    fn contains(&mut self, path: &str) -> bool {
        if self.read.is_none_or(|t| t.elapsed() >= KNOWN_GAMES_EVERY) {
            self.paths = known_game_paths().iter().map(|p| p.to_lowercase()).collect();
            self.read = Some(Instant::now());
        }
        !path.is_empty() && self.paths.contains(path)
    }
}

/// The game being shown.
#[derive(Clone, Copy, Debug)]
struct Current {
    pid: u32,
    hwnd: isize,
    /// When it was last in front on the main screen, and last sampled.
    seen: i64,
    sampled: i64,
}

impl Current {
    /// Whether it is still the game at `now`: in front within [`GRACE`], a frame within
    /// [`HOLD`] (its last at `last_frame`) and its window still open.
    fn stays(&self, now: i64, last_frame: Option<i64>, window_open: bool) -> bool {
        now - self.seen <= GRACE && last_frame.is_some_and(|t| now - t <= HOLD) && window_open
    }
}

/// Finds the game in front on the main screen and measures its frame rate, while it lives.
pub struct Tracker {
    trace: Trace,
    store: Arc<Mutex<Store>>,
    procs: HashMap<u32, ProcInfo>,
    known: KnownGames,
    game: Option<Current>,
    /// What was in front at the last sample.
    front: Vec<InFront>,
}

impl Tracker {
    /// Starts the trace session `session` ([`SESSION_NAME`] for the dashboard); the error
    /// explains why Windows refused it. With `diagnostic`, the kernel's other present-path
    /// events are enabled too, for [`Self::count_events`].
    pub fn start(session: &str, diagnostic: bool) -> Result<Self, String> {
        let store = Arc::new(Mutex::new(Store::default()));
        let trace = Trace::start(&store, session, diagnostic).map_err(|rc| match rc {
            ERROR_ACCESS_DENIED => "FPS needs the Performance Log Users group".to_string(),
            rc => format!("Windows refused the FPS trace (error {rc})"),
        })?;
        Ok(Self { trace, store, procs: HashMap::new(), known: KnownGames::default(), game: None, front: Vec::new() })
    }

    /// Whether events still arrive: false once the session was stopped from outside, for
    /// example by `logman stop`.
    pub fn alive(&self) -> bool {
        self.trace.alive()
    }

    fn info(&mut self, pid: u32) -> &ProcInfo {
        if self.procs.len() > 64 {
            self.procs.clear();
        }
        self.procs.entry(pid).or_insert_with(|| proc_info(pid))
    }

    /// The frame rate of the game in front on the main screen, if one is.
    pub fn sample(&mut self) -> Fps {
        self.trace.flush();
        let now = now();
        let windows: Vec<(u32, isize, ProcInfo)> =
            main_screen_windows().into_iter().map(|(pid, hwnd)| (pid, hwnd, self.info(pid).clone())).collect();
        let store = Arc::clone(&self.store);
        let mut store = store.lock().unwrap();
        store.prune(now);

        // The game stays the game while it is in front, whatever it draws.
        if let Some(g) = &mut self.game {
            if let Some(w) = windows.iter().find(|w| w.0 == g.pid) {
                (g.seen, g.hwnd) = (now, w.1);
            }
            // SAFETY: IsWindow takes any value.
            let open = unsafe { IsWindow(g.hwnd) } != 0;
            if !g.stays(now, store.last_frame(g.pid), open) {
                self.game = None;
            }
        }
        let current = self.game.map(|g| g.pid);
        self.front = windows
            .iter()
            .map(|(pid, hwnd, info)| {
                let frames = store.frames_of(*pid, now, RECENT);
                let verdict = if current == Some(*pid) {
                    Verdict::Game
                } else {
                    verdict(&info.exe, frames.map(|f| f.0), || fills_its_monitor(*hwnd), || self.known.contains(&info.path))
                };
                InFront {
                    pid: *pid,
                    name: name(window_title(*hwnd), &info.exe),
                    fps: frames.and_then(|(t, _)| stats(t, now)).map(|st| st.fps),
                    api: frames.map(|f| f.1),
                    verdict,
                    hwnd: *hwnd,
                }
            })
            .collect();
        // Else the busiest program in front that passes for a game.
        if self.game.is_none_or(|g| g.seen != now)
            && let Some(f) = self
                .front
                .iter()
                .filter(|f| f.verdict == Verdict::Game)
                .max_by(|a, b| a.fps.unwrap_or(0.0).total_cmp(&b.fps.unwrap_or(0.0)))
        {
            self.game = Some(Current { pid: f.pid, hwnd: f.hwnd, seen: now, sampled: now - SECOND });
        }

        let Some(g) = &mut self.game else {
            return Fps::Idle;
        };
        let (pid, hwnd, since) = (g.pid, g.hwnd, g.sampled);
        g.sampled = now;
        let (mut st, api) = if let Some((t, api)) = store.frames_of(pid, now, RECENT) {
            (stats(t, since).unwrap_or_default(), api)
        } else if let Some((t, api)) = store.frames_of(pid, now, WINDOW) {
            // Paused, as in a loading screen: the average and lows, but no frame rate now.
            (Stats { fps: 0.0, ..stats(t, now).unwrap_or_default() }, api)
        } else {
            (Stats::default(), Api::default())
        };
        drop(store);
        if st.fps == 0.0 {
            // No frame to time either.
            (st.frame_ms, st.worst_ms) = (0.0, 0.0);
        }
        let info = self.info(pid).clone();
        Fps::Game(GameFps {
            name: name(window_title(hwnd), &info.exe),
            pid,
            fps: st.fps,
            avg: st.avg,
            low_1: st.low_1,
            low_01: st.low_01,
            frame_ms: st.frame_ms,
            worst_ms: st.worst_ms,
            refresh_hz: refresh_hz(),
            running_secs: info.started.map_or(0, |s| ((now - s) / SECOND).max(0) as u64),
            api,
        })
    }

    /// The programs in front on the main screen at the last sample, with what each was taken
    /// for.
    pub fn in_front(&self) -> &[InFront] {
        &self.front
    }

    /// Every process presenting now, busiest first: `(pid, program, fps, api)`.
    pub fn rates(&mut self) -> Vec<(u32, String, f32, Api)> {
        let now = now();
        let mut out: Vec<(u32, String, f32, Api)> = {
            let store = self.store.lock().unwrap();
            store
                .presenting(now)
                .into_iter()
                .filter_map(|(pid, _)| {
                    let (t, api) = store.frames_of(pid, now, RECENT)?;
                    Some((pid, String::new(), stats(t, now)?.fps, api))
                })
                .collect()
        };
        for row in &mut out {
            row.1 = self.info(row.0).exe.clone();
        }
        out.sort_by(|a, b| b.2.total_cmp(&a.2));
        out
    }

    /// Counts every enabled event by process, for [`Self::take_counts`].
    pub fn count_events(&self) {
        self.store.lock().unwrap().counting = true;
    }

    /// Events counted since the last call: `(pid, program, "provider:id", count)`.
    pub fn take_counts(&mut self) -> Vec<(u32, String, String, u32)> {
        let counts = std::mem::take(&mut self.store.lock().unwrap().counts);
        let mut out: Vec<(u32, String, String, u32)> = counts
            .into_iter()
            .map(|((pid, api, id), n)| (pid, String::new(), format!("{}:{id}", api.label()), n))
            .collect();
        for row in &mut out {
            row.1 = self.info(row.0).exe.clone();
        }
        out.sort_by(|a, b| (a.0, &a.2).cmp(&(b.0, &b.2)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindings_match_the_windows_layouts() {
        assert_eq!(size_of::<TraceProperties>(), 120);
        assert_eq!(size_of::<EventTrace>(), 88);
        assert_eq!(size_of::<LogfileHeader>(), 280);
        assert_eq!(size_of::<TraceLogfile>(), 448);
        assert_eq!(size_of::<EventRecord>(), 112);
        assert_eq!(size_of::<EnableParameters>(), 48);
        assert_eq!(size_of::<MonitorInfo>(), 40);
    }

    fn times(frame_ms: &[f64]) -> VecDeque<i64> {
        let mut t = 1_000 * SECOND;
        let mut out = VecDeque::from([t]);
        for ms in frame_ms {
            t += (ms * 10_000.0) as i64;
            out.push_back(t);
        }
        out
    }

    #[test]
    fn steady_frames_give_their_rate_everywhere() {
        let st = stats(&times(&[10.0; 300]), 0).unwrap();
        for v in [st.fps, st.avg, st.low_1, st.low_01] {
            assert!((v - 100.0).abs() < 0.01, "{st:?}");
        }
        assert!((st.frame_ms - 10.0).abs() < 0.001 && (st.worst_ms - 10.0).abs() < 0.001, "{st:?}");
    }

    #[test]
    fn lows_average_the_slowest_frames() {
        // 990 frames of 10 ms and 10 of 50 ms: the slowest 1% are the 50 ms ones.
        let mut ft = vec![10.0; 990];
        ft.extend([50.0; 10]);
        let st = stats(&times(&ft), 0).unwrap();
        assert!((st.low_1 - 20.0).abs() < 0.01, "{st:?}");
        assert!((st.low_01 - 20.0).abs() < 0.01, "{st:?}");
        assert!((st.worst_ms - 50.0).abs() < 0.001, "{st:?}");
        assert!(st.avg < 100.0 && st.avg > 90.0, "{st:?}");
    }

    #[test]
    fn a_pause_is_not_a_frame() {
        let mut ft = vec![10.0; 100];
        ft.push(5_000.0);
        ft.extend([10.0; 100]);
        let st = stats(&times(&ft), 0).unwrap();
        assert!((st.low_01 - 100.0).abs() < 0.01, "{st:?}");
    }

    #[test]
    fn late_events_are_put_in_order() {
        let mut s = Store::default();
        for t in [10, 30, 20, 40] {
            s.push(1, Api::Dxgi, 7, t * SECOND / 100);
        }
        let t: Vec<i64> = s.chains[&(1, Api::Dxgi, 7)].iter().copied().collect();
        assert_eq!(t, [10, 20, 30, 40].map(|x| x * SECOND / 100));
    }

    #[test]
    fn runtime_events_win_over_the_kernels() {
        let mut s = Store::default();
        let now = 100 * SECOND;
        for i in 0..60 {
            s.push(5, Api::Kernel, 184, now - SECOND + i * SECOND / 60);
            s.push(5, Api::Dxgi, 9, now - 2 * SECOND + i * SECOND / 30);
        }
        assert_eq!(s.frames_of(5, now, RECENT).map(|f| f.1), Some(Api::Dxgi));
        assert!(s.frames_of(6, now, RECENT).is_none());
    }

    #[test]
    fn two_kernel_events_per_frame_count_once() {
        let mut s = Store::default();
        let now = 100 * SECOND;
        for i in 0..100 {
            let t = now - SECOND + i * SECOND / 100;
            s.push(5, Api::Kernel, 184, t);
            s.push(5, Api::Kernel, 215, t + 100);
        }
        let (times, api) = s.frames_of(5, now, RECENT).unwrap();
        assert_eq!(api, Api::Kernel);
        assert!((stats(times, 0).unwrap().fps - 100.0).abs() < 0.5);
    }

    #[test]
    fn a_game_just_seen_reads_its_rate_at_once() {
        let st = stats(&times(&[1000.0 / 240.0; 70]), 0).unwrap();
        assert!((st.fps - 240.0).abs() < 0.5, "{st:?}");
    }

    /// Present times every `ms` milliseconds for `secs` seconds, up to `end`.
    fn every(ms: f64, secs: f64, end: i64) -> VecDeque<i64> {
        let n = (secs * 1000.0 / ms) as i64;
        (0..=n).map(|i| end - ((n - i) as f64 * ms * 10_000.0) as i64).collect()
    }

    #[test]
    fn games_draw_non_stop_other_programs_now_and_then() {
        let end = 100 * SECOND;
        assert!(steady(&every(1000.0 / 240.0, 3.0, end)));
        assert!(steady(&every(1000.0 / 30.0, 3.0, end)), "a cutscene at 30 FPS");
        assert!(!steady(&every(530.0, 10.0, end)), "a terminal's blinking cursor");
        assert!(!steady(&every(1000.0 / 60.0, 1.5, end)), "not two seconds yet");
        let mut hitch = every(1000.0 / 60.0, 3.0, end);
        hitch.retain(|&t| !(end - 13 * SECOND / 10..end - SECOND).contains(&t));
        assert!(!steady(&hitch), "a 300 ms gap in the last two seconds");
    }

    #[test]
    fn a_game_draws_non_stop_and_fills_the_screen_or_is_known() {
        fn v(exe: &str, frames: Option<&VecDeque<i64>>, fills: bool, known: bool) -> Verdict {
            verdict(exe, frames, || fills, || known)
        }
        let (game, blink) = (every(1000.0 / 144.0, 3.0, 100 * SECOND), every(530.0, 10.0, 100 * SECOND));
        assert_eq!(v("cs2", Some(&game), true, false), Verdict::Game);
        assert_eq!(v("cs2", Some(&game), false, true), Verdict::Game, "a known game in a window");
        assert_eq!(v("turing-screen-settings", Some(&game), false, false), Verdict::Windowed);
        assert_eq!(v("WindowsTerminal", Some(&blink), true, false), Verdict::NotSteady);
        assert_eq!(v("cs2", None, true, true), Verdict::NoFrames);
        assert_eq!(v("cs2", Some(&every(1000.0 / 144.0, 1.5, 100 * SECOND)), true, false), Verdict::Starting);
        assert_eq!(v("explorer", Some(&game), true, false), Verdict::NotAGame, "the desktop");
        assert_eq!(v("VLC", Some(&game), true, false), Verdict::NotAGame, "a film");
    }

    #[test]
    fn only_a_window_over_the_whole_monitor_fills_it() {
        let m = Rect { left: 0, top: 0, right: 3072, bottom: 1728 };
        assert!(covers(m, m), "borderless");
        assert!(covers(Rect { left: 0, top: 1, right: 3071, bottom: 1728 }, m), "rounded a pixel apart");
        // A maximized window hangs over the monitor's edges but leaves out the taskbar.
        assert!(!covers(Rect { left: -8, top: -8, right: 3080, bottom: 1688 }, m));
        assert!(!covers(Rect { left: 100, top: 100, right: 2020, bottom: 1180 }, m), "a window");
    }

    #[test]
    fn the_game_stays_through_loading_screens_and_a_moment_away() {
        let now = 100 * SECOND;
        let game = |seen| Current { pid: 1, hwnd: 1, seen, sampled: seen };
        assert!(game(now).stays(now, Some(now - 9 * SECOND), true), "nine seconds of loading");
        assert!(game(now - 2 * SECOND).stays(now, Some(now), true), "the Alt+Tab switcher for two seconds");
        assert!(!game(now - 4 * SECOND).stays(now, Some(now), true), "four seconds away");
        assert!(!game(now).stays(now, Some(now - 11 * SECOND), true), "nothing drawn for eleven seconds");
        assert!(!game(now).stays(now, Some(now), false), "its window closed");
    }

    #[test]
    fn a_burst_counts_its_frames_not_its_pace() {
        // 15 frames 4 ms apart after five idle seconds: 15 frames in the last second.
        let mut ft = vec![10.0; 50];
        ft.push(5_000.0);
        ft.extend([4.0; 14]);
        let st = stats(&times(&ft), 0).unwrap();
        assert_eq!(st.fps, 15.0, "{st:?}");
    }
}
