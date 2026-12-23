//! The temperature of AMD Zen CPUs, through the PawnIO driver.
//!
//! Windows lets no ordinary program read the CPU's temperature. PawnIO (<https://pawnio.eu>) is a
//! signed driver that FanControl and LibreHardwareMonitor use for this; it runs small signed
//! modules and answers administrators only. So a helper, started with administrator rights by a
//! scheduled task, reads the one register once a second and publishes it in shared memory, where
//! the dashboard, which runs without those rights, picks it up. The helper ends by itself when
//! no dashboard runs.

use crate::app::DASHBOARD_LOCK;
use crate::replug::{self, install_dir, is_elevated, output_text, run_elevated, schtasks};
use crate::sensors::win::{self, Library, wide};
use crate::shutdown::instance_running;
use anyhow::{Context, Result, bail, ensure};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub const TASK_NAME: &str = "turing-screen CPU temperature";
pub const HELPER_EXE: &str = "turing-screen-cputemp.exe";

/// Reads AMD's SMN registers on Zen CPUs. See `assets/pawnio/README.md`.
static MODULE: &[u8] = include_bytes!("../assets/pawnio/AMDFamily17.bin");
/// THM_TCON_CUR_TMP: the CPU's control temperature.
const CUR_TMP: u64 = 0x0005_9800;

const MAPPING: &str = r"Local\turing-screen-cpu-temp";
/// Monitoring programs take turns on the register window with this mutex.
const PCI_MUTEX: &str = r"Global\Access_PCI";
const PERIOD: Duration = Duration::from_secs(1);
/// A reading older than this is not shown.
const MAX_AGE_MS: u64 = 5_000;
/// The helper outlives the dashboard by this much, so that a restart keeps it.
const LINGER: Duration = Duration::from_secs(15);

#[repr(C)]
struct SecurityAttributes {
    len: u32,
    descriptor: *mut c_void,
    inherit: i32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileMappingW(file: isize, sa: *const SecurityAttributes, protect: u32, high: u32, low: u32, name: *const u16) -> isize;
    fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn MapViewOfFile(mapping: isize, access: u32, high: u32, low: u32, len: usize) -> *mut c_void;
    fn UnmapViewOfFile(view: *const c_void) -> i32;
    fn CreateMutexW(sa: *const c_void, owner: i32, name: *const u16) -> isize;
    fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
    fn ReleaseMutex(handle: isize) -> i32;
    fn CloseHandle(handle: isize) -> i32;
    fn GetTickCount64() -> u64;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(text: *const u16, revision: u32, out: *mut *mut c_void, len: *mut u32) -> i32;
}

const PAGE_READWRITE: u32 = 4;
const FILE_MAP_WRITE: u32 = 2;
const FILE_MAP_READ: u32 = 4;

/// The CPU temperature in °C, while the helper runs.
pub fn read() -> Option<f32> {
    let name = wide(MAPPING);
    // SAFETY: the view is 8 bytes of a mapping of at least a page, closed before returning.
    let word = unsafe {
        let mapping = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
        if mapping == 0 {
            return None;
        }
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 8);
        CloseHandle(mapping);
        if view.is_null() {
            return None;
        }
        let word = (*view.cast::<AtomicU64>()).load(Ordering::Acquire);
        UnmapViewOfFile(view);
        word
    };
    unpack(word, unsafe { GetTickCount64() })
}

/// One word, so that it is never read half written: the time in ms (48 bits), then tenths of a
/// degree.
fn pack(celsius: f32, now: u64) -> u64 {
    (now << 16) | (celsius * 10.0).round().clamp(0.0, 65_535.0) as u64
}

fn unpack(word: u64, now: u64) -> Option<f32> {
    let age = (now << 16 >> 16).checked_sub(word >> 16)?;
    let celsius = (word & 0xFFFF) as f32 / 10.0;
    (age <= MAX_AGE_MS && (1.0..=150.0).contains(&celsius)).then_some(celsius)
}

/// Bits 21 to 31 count eighths of a degree, from -49 when either range flag is set.
fn celsius(register: u32) -> f32 {
    let shifted = register & 0x8_0000 != 0 || register & 0x3_0000 == 0x3_0000;
    (register >> 21) as f32 * 0.125 - if shifted { 49.0 } else { 0.0 }
}

type Open = unsafe extern "system" fn(*mut isize) -> i32;
type Load = unsafe extern "system" fn(isize, *const u8, usize) -> i32;
type Execute = unsafe extern "system" fn(isize, *const u8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;

struct Pawn {
    _lib: Library,
    execute: Execute,
    handle: isize,
}

impl Pawn {
    fn open() -> Result<Self> {
        let dll = library()?;
        let lib = Library::open(&dll.to_string_lossy()).with_context(|| format!("loading {}", dll.display()))?;
        let symbol = |name: &'static [u8]| lib.symbol(name).context("PawnIOLib.dll lacks a function");
        // SAFETY: the signatures are those of PawnIOLib.h.
        let (open, load, execute) = unsafe {
            (
                std::mem::transmute::<*const c_void, Open>(symbol(b"pawnio_open\0")?),
                std::mem::transmute::<*const c_void, Load>(symbol(b"pawnio_load\0")?),
                std::mem::transmute::<*const c_void, Execute>(symbol(b"pawnio_execute\0")?),
            )
        };
        let mut handle = 0isize;
        let r = unsafe { open(&mut handle) };
        ensure!(r >= 0, "PawnIO did not open (0x{r:08X})");
        let r = unsafe { load(handle, MODULE.as_ptr(), MODULE.len()) };
        ensure!(r >= 0, "PawnIO refused the AMD module (0x{r:08X}); it needs an AMD Zen CPU");
        Ok(Self { _lib: lib, execute, handle })
    }

    fn temperature(&self) -> Result<f32> {
        let (mut out, mut n) = (0u64, 0usize);
        let r = unsafe { (self.execute)(self.handle, c"ioctl_read_smn".as_ptr().cast(), &CUR_TMP, 1, &mut out, 1, &mut n) };
        ensure!(r >= 0 && n == 1, "reading the temperature failed (0x{r:08X})");
        Ok(celsius(out as u32))
    }
}

/// PawnIOLib.dll, from the registry's Program Files: only administrators can change it there.
fn library() -> Result<PathBuf> {
    let dll = install_dir().with_file_name("PawnIO").join("PawnIOLib.dll");
    ensure!(dll.is_file(), "PawnIO is not installed ({} is missing); get it from https://pawnio.eu", dll.display());
    Ok(dll)
}

/// Access rights in SDDL form. Kept for the life of the process.
fn access(sddl: &str) -> Result<SecurityAttributes> {
    let mut descriptor = std::ptr::null_mut();
    let text = wide(sddl);
    let ok = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) };
    ensure!(ok != 0, "building access rights: {}", std::io::Error::last_os_error());
    Ok(SecurityAttributes { len: size_of::<SecurityAttributes>() as u32, descriptor, inherit: 0 })
}

/// What the helper does: publishes the temperature once a second until no dashboard runs.
pub fn serve() -> Result<()> {
    ensure!(is_elevated(), "this needs administrator rights");
    let pawn = Pawn::open()?;
    // Administrators write, signed-in users read.
    let sa = access("D:P(A;;GA;;;BA)(A;;GR;;;IU)")?;
    let name = wide(MAPPING);
    let mapping = unsafe { CreateFileMappingW(-1, &sa, PAGE_READWRITE, 0, 8, name.as_ptr()) };
    ensure!(mapping != 0, "creating the shared memory: {}", std::io::Error::last_os_error());
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 8) };
    ensure!(!view.is_null(), "mapping the shared memory: {}", std::io::Error::last_os_error());
    let word = unsafe { &*view.cast::<AtomicU64>() };
    // Every monitoring program must be able to open this one, whoever made it.
    let sa = access("D:(A;;GA;;;WD)")?;
    let name = wide(PCI_MUTEX);
    let mutex = unsafe { CreateMutexW((&raw const sa).cast(), 0, name.as_ptr()) };
    ensure!(mutex != 0, "opening the PCI mutex: {}", std::io::Error::last_os_error());

    let mut seen = Instant::now();
    let mut failures = 0;
    while seen.elapsed() < LINGER {
        // 0 is ours, 0x80 is ours after its owner died.
        if matches!(unsafe { WaitForSingleObject(mutex, 200) }, 0 | 0x80) {
            let t = pawn.temperature();
            unsafe { ReleaseMutex(mutex) };
            match t {
                Ok(t) => {
                    failures = 0;
                    word.store(pack(t, unsafe { GetTickCount64() }), Ordering::Release);
                }
                Err(e) if failures >= 10 => return Err(e),
                Err(_) => failures += 1,
            }
        }
        thread::sleep(PERIOD);
        if instance_running(DASHBOARD_LOCK) {
            seen = Instant::now();
        }
    }
    Ok(())
}

/// Starts the helper through its task. Fails when that is not set up.
pub fn start() -> Result<()> {
    let out = schtasks(&["/run", "/tn", TASK_NAME])?;
    ensure!(out.status.success(), "starting the CPU temperature task failed: {}", output_text(&out));
    Ok(())
}

pub fn task_installed() -> bool {
    schtasks(&["/query", "/tn", TASK_NAME]).is_ok_and(|o| o.status.success())
}

/// Sets up the helper and its task. Asks for administrator rights (a UAC prompt) unless this
/// process already has them.
pub fn install() -> Result<PathBuf> {
    let helper = install_dir().join(HELPER_EXE);
    if !is_elevated() {
        library()?;
        let code = run_elevated("cpu-temp --install")?;
        ensure!(
            code == 0,
            "the administrator part of the install failed (exit code {code}); run `turing-screen cpu-temp --install` \
             in a terminal opened as administrator to see why"
        );
        ensure!(task_installed(), "the install reported success, but the task is not there");
        return Ok(helper);
    }
    // Fails here, before anything is installed, if this CPU or driver cannot do it.
    let t = Pawn::open()?.temperature()?;
    ensure!((1.0..=150.0).contains(&t), "PawnIO reports an impossible temperature ({t} °C)");
    stop_helper();
    replug::install_task(
        TASK_NAME,
        HELPER_EXE,
        "Reads the CPU temperature for the Turing Smart Screen dashboard, through the PawnIO driver. Started by the \
         dashboard, and ends with it. Remove with: turing-screen cpu-temp --uninstall",
        "PT0S",
    )
}

pub fn uninstall() -> Result<()> {
    if !is_elevated() {
        let code = run_elevated("cpu-temp --uninstall")?;
        ensure!(code == 0, "the administrator part of the removal failed (exit code {code})");
        if task_installed() {
            bail!("the removal reported success, but the task is still there");
        }
        return Ok(());
    }
    stop_helper();
    replug::uninstall_task(TASK_NAME, HELPER_EXE)
}

/// Ends a running helper, whose file could not be replaced otherwise.
fn stop_helper() {
    if schtasks(&["/end", "/tn", TASK_NAME]).is_ok_and(|o| o.status.success()) {
        thread::sleep(Duration::from_millis(500));
    }
}

/// Whether the driver that this needs is there.
pub fn driver_installed() -> bool {
    library().is_ok() && win::reg_string(r"SYSTEM\CurrentControlSet\Services\PawnIO", "ImagePath").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_the_register() {
        assert_eq!(celsius(400 << 21), 50.0);
        assert_eq!(celsius((800 << 21) | 0x8_0000), 51.0);
        assert_eq!(celsius((800 << 21) | 0x3_0000), 51.0);
        assert_eq!(celsius((400 << 21) | 0x1_0000), 50.0);
    }

    #[test]
    fn old_readings_are_not_shown() {
        let word = pack(61.25, 1_000_000);
        assert_eq!(unpack(word, 1_000_900), Some(61.3));
        assert_eq!(unpack(word, 1_006_000), None);
        assert_eq!(unpack(0, 1_000), None);
    }
}
