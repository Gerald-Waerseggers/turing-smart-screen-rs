//! Tells whether SignalRGB is running, because it freezes the screen.
//!
//! SignalRGB, a lighting app, lists the PC's serial ports about once a second, with Qt's
//! `QSerialPortInfo`. For every USB serial device, Qt then reads three string descriptors from
//! the device itself. With SignalRGB running, the panel's USB locked up every two minutes on
//! average, each time about 2 ms after such a read (`docs/PROTOCOL.md`, hazard 2). No setting
//! of SignalRGB turns the reads off, and replacing its plugin for the screen made no
//! difference. Closing SignalRGB does.

/// What to say while SignalRGB runs.
pub const ADVICE: &str = "SignalRGB is running. While it runs, the screen freezes every few minutes, more often \
                          while the CPU is busy. Only closing SignalRGB stops that.";

pub fn running() -> bool {
    process_running("SignalRgb.exe")
}

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const INVALID_HANDLE: isize = -1;

#[repr(C)]
struct ProcessEntry32W {
    size: u32,
    usage: u32,
    process_id: u32,
    default_heap_id: usize,
    module_id: u32,
    threads: u32,
    parent_process_id: u32,
    priority_class_base: i32,
    flags: u32,
    exe_file: [u16; 260],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
    fn Process32FirstW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

/// Whether a process with this executable name runs, in any session.
fn process_running(name: &str) -> bool {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE {
            return false;
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.size = size_of::<ProcessEntry32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        let mut found = false;
        while more && !found {
            let len = entry.exe_file.iter().position(|&c| c == 0).unwrap_or(entry.exe_file.len());
            found = String::from_utf16_lossy(&entry.exe_file[..len]).eq_ignore_ascii_case(name);
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_running_processes_by_name() {
        assert_eq!(size_of::<ProcessEntry32W>(), 568);
        let this = std::env::current_exe().unwrap();
        assert!(process_running(&this.file_name().unwrap().to_string_lossy().to_uppercase()));
        assert!(!process_running("no-such-program.exe"));
    }
}
