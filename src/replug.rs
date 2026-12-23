//! Software replug: power-cycles the screen's USB port, which brings back a panel whose USB has
//! locked up (`docs/PROTOCOL.md`, hazard 2) without touching its cable.
//!
//! The parent hub's driver does this on request (`IOCTL_USB_HUB_CYCLE_PORT`): the screen drops
//! off USB and enumerates again, as if it had been replugged. Windows grants the request only
//! to administrators. So that the dashboard needs neither administrator rights nor a UAC
//! prompt at every lock-up, `turing-screen replug --install` sets up, once, a scheduled task
//! that runs `turing-screen-replug.exe` with administrator rights when started. The helper is
//! copied to `C:\Program Files\turing-screen`, where only administrators can change it, and
//! takes no arguments: all it can do is cycle the port that holds the screen.
//!
//! A cycle resets the panel's USB, not necessarily its firmware, which may still be waiting
//! for the rest of a bitmap. The session marker of [`crate::device`] stays, so the next
//! [`crate::device::Screen::open`] reboots the panel as after any unclean session.

use crate::protocol;
use crate::sensors::win;
use anyhow::{Context, Result, bail, ensure};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Name of the scheduled task that runs the helper with administrator rights.
pub const TASK_NAME: &str = "turing-screen replug";
/// File name of the helper the task runs.
pub const HELPER_EXE: &str = "turing-screen-replug.exe";

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct DevPropKey {
    fmtid: Guid,
    pid: u32,
}

/// `GUID_DEVINTERFACE_USB_HUB`
const USB_HUB_INTERFACE: Guid =
    Guid { data1: 0xf18a_0e88, data2: 0xc30c, data3: 0x11d0, data4: [0x88, 0x15, 0x00, 0xa0, 0xc9, 0x06, 0xbe, 0xd8] };
/// `DEVPKEY_Device_LastArrivalDate` (a FILETIME)
const LAST_ARRIVAL: DevPropKey = DevPropKey {
    fmtid: Guid { data1: 0x83da_6326, data2: 0x97a6, data3: 0x4088, data4: [0x94, 0x53, 0xa1, 0x92, 0x3f, 0x57, 0x3b, 0x29] },
    pid: 102,
};

const CM_GETIDLIST_FILTER_ENUMERATOR: u32 = 0x0000_0001;
const CM_GETIDLIST_FILTER_PRESENT: u32 = 0x0000_0100;
const CM_DRP_ADDRESS: u32 = 0x0000_001D;
const CR_BUFFER_SMALL: u32 = 0x1A;
const MAX_DEVICE_ID_LEN: usize = 200;

const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;
const INVALID_HANDLE: isize = -1;
const IOCTL_USB_HUB_CYCLE_PORT: u32 = 0x0022_0444;
const IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX: u32 = 0x0022_0448;

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER: u32 = 1;
const TOKEN_ELEVATION: u32 = 20;

const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
const SEE_MASK_NOASYNC: u32 = 0x0000_0100;
const SW_HIDE: i32 = 0;
const INFINITE: u32 = 0xFFFF_FFFF;
const ERROR_CANCELLED: i32 = 1223;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[repr(C)]
struct ShellExecuteInfoW {
    size: u32,
    mask: u32,
    hwnd: isize,
    verb: *const u16,
    file: *const u16,
    parameters: *const u16,
    directory: *const u16,
    show: i32,
    inst_app: isize,
    id_list: *mut c_void,
    class: *const u16,
    hkey_class: isize,
    hot_key: u32,
    icon_or_monitor: isize,
    process: isize,
}

#[link(name = "cfgmgr32")]
unsafe extern "system" {
    fn CM_Get_Device_ID_List_SizeW(len: *mut u32, filter: *const u16, flags: u32) -> u32;
    fn CM_Get_Device_ID_ListW(filter: *const u16, buffer: *mut u16, len: u32, flags: u32) -> u32;
    fn CM_Locate_DevNodeW(devinst: *mut u32, id: *const u16, flags: u32) -> u32;
    fn CM_Get_Parent(parent: *mut u32, devinst: u32, flags: u32) -> u32;
    fn CM_Get_Device_IDW(devinst: u32, buffer: *mut u16, len: u32, flags: u32) -> u32;
    fn CM_Get_DevNode_Registry_PropertyW(
        devinst: u32,
        property: u32,
        kind: *mut u32,
        buffer: *mut c_void,
        len: *mut u32,
        flags: u32,
    ) -> u32;
    fn CM_Get_DevNode_PropertyW(
        devinst: u32,
        key: *const DevPropKey,
        kind: *mut u32,
        buffer: *mut u8,
        len: *mut u32,
        flags: u32,
    ) -> u32;
    fn CM_Get_Device_Interface_List_SizeW(len: *mut u32, class: *const Guid, id: *const u16, flags: u32) -> u32;
    fn CM_Get_Device_Interface_ListW(class: *const Guid, id: *const u16, buffer: *mut u16, len: u32, flags: u32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        flags: u32,
        template: isize,
    ) -> isize;
    fn DeviceIoControl(
        handle: isize,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(handle: isize) -> i32;
    fn GetCurrentProcess() -> isize;
    fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
    fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
    fn GetSystemDirectoryW(buffer: *mut u16, len: u32) -> u32;
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
    fn GetTokenInformation(token: isize, class: u32, info: *mut c_void, len: u32, returned: *mut u32) -> i32;
    fn ConvertSidToStringSidW(sid: *const c_void, out: *mut *mut u16) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteExW(info: *mut ShellExecuteInfoW) -> i32;
}

struct Handle(isize);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn cr(code: u32, what: &str) -> Result<()> {
    if code == 0 { Ok(()) } else { bail!("{what} failed (CONFIGRET {code:#x})") }
}

/// Splits a list of NUL-terminated strings (ending in an empty one) into strings.
fn multi_sz(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

/// The screen as the Windows device tree knows it.
#[derive(Debug, Clone)]
pub struct UsbScreen {
    /// Device instance ID, e.g. `USB\VID_1A86&PID_5722\USB35INCHIPSV2`.
    pub instance_id: String,
    devinst: u32,
    /// Device instance ID of the hub the screen is plugged into.
    pub hub_id: String,
    /// Port number on that hub.
    pub port: u32,
}

/// Finds the screen (USB `1A86:5722`) in the device tree, with its hub and port.
pub fn find_screen() -> Result<UsbScreen> {
    let prefix = format!("USB\\VID_{:04X}&PID_{:04X}\\", protocol::USB_VID, protocol::USB_PID);
    let filter = win::wide("USB");
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let mut ids = Vec::new();
    for _ in 0..4 {
        let mut len = 0u32;
        cr(unsafe { CM_Get_Device_ID_List_SizeW(&mut len, filter.as_ptr(), flags) }, "listing USB devices")?;
        let mut buf = vec![0u16; len as usize + 64];
        let code = unsafe { CM_Get_Device_ID_ListW(filter.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, flags) };
        if code == CR_BUFFER_SMALL {
            continue; // a device arrived in between
        }
        cr(code, "listing USB devices")?;
        ids = multi_sz(&buf);
        break;
    }
    let instance_id = ids
        .into_iter()
        .find(|id| id.to_ascii_uppercase().starts_with(&prefix))
        .context("the Turing screen (USB 1A86:5722) is not on USB")?;

    let mut devinst = 0u32;
    let wide_id = win::wide(&instance_id);
    cr(unsafe { CM_Locate_DevNodeW(&mut devinst, wide_id.as_ptr(), 0) }, "locating the screen's device node")?;
    let mut parent = 0u32;
    cr(unsafe { CM_Get_Parent(&mut parent, devinst, 0) }, "finding the screen's USB hub")?;
    let mut buf = [0u16; MAX_DEVICE_ID_LEN + 1];
    cr(unsafe { CM_Get_Device_IDW(parent, buf.as_mut_ptr(), buf.len() as u32, 0) }, "reading the hub's ID")?;
    let hub_id = multi_sz(&buf).into_iter().next().context("the screen's hub has no ID")?;
    let mut port = 0u32;
    let mut len = 4u32;
    let mut kind = 0u32;
    cr(
        unsafe {
            CM_Get_DevNode_Registry_PropertyW(devinst, CM_DRP_ADDRESS, &mut kind, (&raw mut port).cast(), &mut len, 0)
        },
        "reading the screen's port number",
    )?;
    Ok(UsbScreen { instance_id, devinst, hub_id, port })
}

/// When the screen last enumerated on USB (a FILETIME), to tell when a replug has happened.
/// `None` while it is not on USB.
pub fn arrival_time() -> Option<u64> {
    let screen = find_screen().ok()?;
    let (mut kind, mut value, mut len) = (0u32, [0u8; 8], 8u32);
    let code =
        unsafe { CM_Get_DevNode_PropertyW(screen.devinst, &LAST_ARRIVAL, &mut kind, value.as_mut_ptr(), &mut len, 0) };
    (code == 0 && len == 8).then(|| u64::from_le_bytes(value))
}

/// Waits until the screen has enumerated again after `before` (see [`arrival_time`]).
pub fn wait_for_arrival(before: Option<u64>, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(t) = arrival_time()
            && Some(t) != before
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn hub_interface(hub_id: &str) -> Result<String> {
    let id = win::wide(hub_id);
    let mut len = 0u32;
    cr(
        unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &USB_HUB_INTERFACE, id.as_ptr(), 0) },
        "finding the hub's interface",
    )?;
    let mut buf = vec![0u16; len as usize];
    cr(
        unsafe { CM_Get_Device_Interface_ListW(&USB_HUB_INTERFACE, id.as_ptr(), buf.as_mut_ptr(), len, 0) },
        "finding the hub's interface",
    )?;
    multi_sz(&buf).into_iter().next().context("the screen's hub has no USB hub interface")
}

fn ioctl(hub: &Handle, code: u32, buf: &mut [u8]) -> std::io::Result<u32> {
    let mut returned = 0u32;
    let len = buf.len() as u32;
    let ptr = buf.as_mut_ptr();
    let ok = unsafe { DeviceIoControl(hub.0, code, ptr.cast(), len, ptr.cast(), len, &mut returned, std::ptr::null_mut()) };
    if ok != 0 { Ok(returned) } else { Err(std::io::Error::last_os_error()) }
}

/// What the hub driver reports on the screen's port.
#[derive(Debug, Clone, Copy)]
pub struct PortStatus {
    pub vid: u16,
    pub pid: u16,
    pub address: u16,
    /// `USB_CONNECTION_STATUS`: 1 = connected.
    pub status: u32,
}

fn open_hub(screen: &UsbScreen) -> Result<Handle> {
    let path = win::wide(&hub_interface(&screen.hub_id)?);
    let h = unsafe {
        CreateFileW(path.as_ptr(), GENERIC_WRITE, FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, 0)
    };
    if h == INVALID_HANDLE {
        return Err(std::io::Error::last_os_error()).context("opening the screen's USB hub");
    }
    Ok(Handle(h))
}

fn port_status(hub: &Handle, port: u32) -> Result<PortStatus> {
    // USB_NODE_CONNECTION_INFORMATION_EX, packed: port, device descriptor (VID at 12, PID at
    // 14), configuration, speed, is-hub, address (25), open pipes, status (31), pipes.
    let mut info = [0u8; 512];
    info[..4].copy_from_slice(&port.to_le_bytes());
    ioctl(hub, IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX, &mut info)
        .context("reading the port's connection information from the hub")?;
    let u16_at = |i: usize| u16::from_le_bytes([info[i], info[i + 1]]);
    Ok(PortStatus {
        vid: u16_at(12),
        pid: u16_at(14),
        address: u16_at(25),
        status: u32::from_le_bytes([info[31], info[32], info[33], info[34]]),
    })
}

/// Reads what the hub reports on the screen's port. Needs no administrator rights.
pub fn screen_port_status() -> Result<(UsbScreen, PortStatus)> {
    let screen = find_screen()?;
    let hub = open_hub(&screen)?;
    let status = port_status(&hub, screen.port)?;
    Ok((screen, status))
}

/// Power-cycles the hub port that holds the screen, as if it had been replugged. Needs
/// administrator rights. Refuses if the hub reports another device on that port.
pub fn cycle_port() -> Result<UsbScreen> {
    ensure!(is_elevated(), "power-cycling a USB port needs administrator rights");
    let screen = find_screen()?;
    let hub = open_hub(&screen)?;
    let status = port_status(&hub, screen.port)?;
    ensure!(
        (status.vid, status.pid) == (protocol::USB_VID, protocol::USB_PID),
        "port {} of the hub holds {:04X}:{:04X}, not the screen; not cycling it",
        screen.port,
        status.vid,
        status.pid
    );
    // USB_CYCLE_PORT_PARAMS: port, then a status the hub driver fills in.
    let mut params = [0u8; 8];
    params[..4].copy_from_slice(&screen.port.to_le_bytes());
    ioctl(&hub, IOCTL_USB_HUB_CYCLE_PORT, &mut params).context("power-cycling the screen's USB port")?;
    Ok(screen)
}

/// Whether this process runs with administrator rights (elevated).
pub fn is_elevated() -> bool {
    let mut token = 0isize;
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let token = Handle(token);
    let (mut elevated, mut len) = (0u32, 0u32);
    let ok = unsafe { GetTokenInformation(token.0, TOKEN_ELEVATION, (&raw mut elevated).cast(), 4, &mut len) };
    ok != 0 && elevated != 0
}

/// SID of the user this process runs as, e.g. `S-1-5-21-...`.
fn user_sid() -> Result<String> {
    let mut token = 0isize;
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error()).context("opening the process token");
    }
    let token = Handle(token);
    // TOKEN_USER: a pointer to the SID (into this buffer), then its attributes.
    let mut buf = [0u64; 64];
    let mut len = 0u32;
    if unsafe { GetTokenInformation(token.0, TOKEN_USER, buf.as_mut_ptr().cast(), 512, &mut len) } == 0 {
        return Err(std::io::Error::last_os_error()).context("reading the process user");
    }
    let sid = buf[0] as usize as *const c_void;
    let mut text: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(std::io::Error::last_os_error()).context("formatting the user's SID");
    }
    let s = unsafe {
        let n = (0..).take_while(|&i| *text.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text.cast());
        s
    };
    Ok(s)
}

fn system32(file: &str) -> PathBuf {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let dir = if n > 0 && n < buf.len() {
        PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    } else {
        PathBuf::from(r"C:\Windows\System32")
    };
    dir.join(file)
}

/// Runs `schtasks.exe` from System32 without a console window.
pub(crate) fn schtasks(args: &[&str]) -> Result<Output> {
    Command::new(system32("schtasks.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("running schtasks.exe")
}

pub(crate) fn output_text(o: &Output) -> String {
    let text = if o.stderr.is_empty() { &o.stdout } else { &o.stderr };
    String::from_utf8_lossy(text).trim().to_string()
}

/// Whether the replug task is set up.
pub fn task_installed() -> bool {
    schtasks(&["/query", "/tn", TASK_NAME]).is_ok_and(|o| o.status.success())
}

/// Folder the helper is installed in. Taken from the registry rather than `%ProgramFiles%`,
/// which the user can override, so that the elevated task never runs a file the user can
/// change.
pub fn install_dir() -> PathBuf {
    win::reg_string(r"SOFTWARE\Microsoft\Windows\CurrentVersion", "ProgramFilesDir")
        .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from)
        .join("turing-screen")
}

/// How a replug was carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// This process runs as administrator and cycled the port itself.
    Direct,
    /// The scheduled task was started; it cycles the port within about a second.
    Task,
}

impl Method {
    pub fn describe(self) -> &'static str {
        match self {
            Method::Direct => "directly, as administrator",
            Method::Task => "through the scheduled task",
        }
    }
}

/// Starts a software replug of the screen: directly when this process runs as administrator,
/// otherwise through the scheduled task. The screen then drops off USB and enumerates again
/// within a second or two (see [`wait_for_arrival`]).
pub fn request() -> Result<Method> {
    if is_elevated() {
        cycle_port()?;
        return Ok(Method::Direct);
    }
    let out = schtasks(&["/run", "/tn", TASK_NAME])?;
    if out.status.success() {
        return Ok(Method::Task);
    }
    if !task_installed() {
        bail!("software replug is not set up; run `turing-screen replug --install` once (it asks for administrator rights)");
    }
    bail!("starting the replug task failed: {}", output_text(&out))
}

/// Runs this executable again with administrator rights (a UAC prompt) and `args`, without a
/// window, and returns its exit code.
pub(crate) fn run_elevated(args: &str) -> Result<u32> {
    let exe = std::env::current_exe().context("finding this executable")?;
    let (verb, file, params) = (win::wide("runas"), win::wide(&exe.to_string_lossy()), win::wide(args));
    let mut info = ShellExecuteInfoW {
        size: size_of::<ShellExecuteInfoW>() as u32,
        mask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: 0,
        verb: verb.as_ptr(),
        file: file.as_ptr(),
        parameters: params.as_ptr(),
        directory: std::ptr::null(),
        show: SW_HIDE,
        inst_app: 0,
        id_list: std::ptr::null_mut(),
        class: std::ptr::null(),
        hkey_class: 0,
        hot_key: 0,
        icon_or_monitor: 0,
        process: 0,
    };
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_CANCELLED) {
            bail!("administrator rights were not granted (the UAC prompt was declined)");
        }
        return Err(e).context("asking for administrator rights");
    }
    ensure!(info.process != 0, "the elevated process did not start");
    let process = Handle(info.process);
    let mut code = 1u32;
    unsafe {
        WaitForSingleObject(process.0, INFINITE);
        GetExitCodeProcess(process.0, &mut code);
    }
    Ok(code)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Task definition: on demand only (no triggers), as the installing user, with administrator
/// rights, one instance, for at most `limit` (`PT0S`: no limit).
fn task_xml(user_sid: &str, exe: &Path, dir: &Path, about: &str, limit: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>turing-screen</Author>
    <Description>{about}</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>{limit}</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{exe}"</Command>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        about = xml_escape(about),
        sid = xml_escape(user_sid),
        exe = xml_escape(&exe.display().to_string()),
        dir = xml_escape(&dir.display().to_string()),
    )
}

/// Sets up the replug task. Asks for administrator rights (a UAC prompt) unless this process
/// already has them. Returns the installed helper.
pub fn install() -> Result<PathBuf> {
    if !is_elevated() {
        let code = run_elevated("replug --install")?;
        ensure!(
            code == 0,
            "the administrator part of the install failed (exit code {code}); run `turing-screen replug --install` \
             in a terminal opened as administrator to see why"
        );
        ensure!(task_installed(), "the install reported success, but the task is not there");
        return Ok(install_dir().join(HELPER_EXE));
    }
    install_task(
        TASK_NAME,
        HELPER_EXE,
        "Power-cycles the USB port of the Turing Smart Screen when its USB locks up, as if it had been unplugged and \
         plugged back in. Started on demand by turing-screen. Remove with: turing-screen replug --uninstall",
        "PT1M",
    )
}

/// Copies the helper `exe` from next to this executable to [`install_dir`] and sets up the task
/// that runs it. Needs administrator rights.
pub(crate) fn install_task(task: &str, exe: &str, about: &str, limit: &str) -> Result<PathBuf> {
    let source = std::env::current_exe()?.with_file_name(exe);
    ensure!(source.is_file(), "{} is missing; build it with `cargo build --release`", source.display());
    let dir = install_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let helper = dir.join(exe);
    std::fs::copy(&source, &helper).with_context(|| format!("copying the helper to {}", helper.display()))?;

    // schtasks reads task XML as UTF-16. The file goes in the install folder, which only
    // administrators can write.
    let xml_path = dir.join("task.xml");
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(task_xml(&user_sid()?, &helper, &dir, about, limit).encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::write(&xml_path, bytes).with_context(|| format!("writing {}", xml_path.display()))?;
    let out = schtasks(&["/create", "/tn", task, "/xml", &xml_path.to_string_lossy(), "/f"]);
    let _ = std::fs::remove_file(&xml_path);
    let out = out?;
    ensure!(out.status.success(), "creating the scheduled task failed: {}", output_text(&out));
    Ok(helper)
}

/// Removes the replug task and its helper. Asks for administrator rights unless this process
/// already has them.
pub fn uninstall() -> Result<()> {
    if !is_elevated() {
        let code = run_elevated("replug --uninstall")?;
        ensure!(code == 0, "the administrator part of the removal failed (exit code {code})");
        ensure!(!task_installed(), "the removal reported success, but the task is still there");
        return Ok(());
    }
    uninstall_task(TASK_NAME, HELPER_EXE)
}

/// Removes a task and its helper. Needs administrator rights.
pub(crate) fn uninstall_task(task: &str, exe: &str) -> Result<()> {
    if schtasks(&["/query", "/tn", task])?.status.success() {
        let out = schtasks(&["/delete", "/tn", task, "/f"])?;
        ensure!(out.status.success(), "deleting the scheduled task failed: {}", output_text(&out));
    }
    let dir = install_dir();
    let helper = dir.join(exe);
    if helper.exists() {
        std::fs::remove_file(&helper).with_context(|| format!("deleting {}", helper.display()))?;
    }
    let _ = std::fs::remove_dir(&dir); // only if empty
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multi_sz() {
        let buf: Vec<u16> = "a\0bc\0\0".encode_utf16().collect();
        assert_eq!(multi_sz(&buf), ["a", "bc"]);
        assert!(multi_sz(&[0, 0]).is_empty());
    }

    #[test]
    fn task_xml_escapes_and_runs_on_demand_only() {
        let xml = task_xml("S-1-5-21-1", Path::new(r"C:\Program Files\a&b\x.exe"), Path::new(r"C:\Program Files\a&b"), "x < y", "PT1M");
        assert!(xml.contains(r#"<Command>"C:\Program Files\a&amp;b\x.exe"</Command>"#));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<Description>x &lt; y</Description>"));
        assert!(!xml.contains("<Triggers>"));
    }

    #[test]
    fn shell_execute_info_has_the_win64_layout() {
        assert_eq!(size_of::<ShellExecuteInfoW>(), 112);
    }
}
