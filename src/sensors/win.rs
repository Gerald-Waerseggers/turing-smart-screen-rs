//! Thin Win32 bindings for memory, uptime, disk space, local time, registry and DLL loading.

use std::ffi::c_void;

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

/// Local wall-clock time (Win32 `SYSTEMTIME`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day_of_week: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub millis: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    fn GetTickCount64() -> u64;
    fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
    fn GetLocalTime(time: *mut LocalTime);
    fn LoadLibraryW(name: *const u16) -> isize;
    fn GetProcAddress(module: isize, name: *const u8) -> *const c_void;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(
        key: isize,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn RegOpenKeyExW(key: isize, subkey: *const u16, options: u32, access: u32, result: *mut isize) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn RegEnumKeyExW(
        key: isize,
        index: u32,
        name: *mut u16,
        name_len: *mut u32,
        reserved: *mut u32,
        class: *mut u16,
        class_len: *mut u32,
        written: *mut i64,
    ) -> i32;
    fn RegCloseKey(key: isize) -> i32;
}

const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
const KEY_READ: u32 = 0x0002_0019;
const RRF_RT_REG_SZ: u32 = 0x0000_0002;
const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
const RRF_RT_ANY: u32 = 0x0000_FFFF;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `(used, total)` physical memory in bytes.
pub fn memory() -> (u64, u64) {
    let mut m = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return (0, 0);
    }
    (m.total_phys - m.avail_phys, m.total_phys)
}

pub fn uptime_secs() -> u64 {
    let ms = unsafe { GetTickCount64() };
    ms / 1000
}

/// `(used, total)` bytes of the volume containing `root` (e.g. `C:\`).
pub fn disk_usage(root: &str) -> Option<(u64, u64)> {
    let path = wide(root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut avail, &mut total, &mut free) } == 0 || total == 0 {
        return None;
    }
    Some((total - free, total))
}

pub fn local_time() -> LocalTime {
    let mut t = LocalTime::default();
    unsafe { GetLocalTime(&mut t) };
    t
}

fn reg_u64(subkey: &str, value: &str) -> Option<u64> {
    let (sk, v) = (wide(subkey), wide(value));
    let mut data = [0u8; 8];
    let mut size = data.len() as u32;
    let rc = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, sk.as_ptr(), v.as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut size)
    };
    (rc == 0 && size > 0).then(|| u64::from_le_bytes(data))
}

/// A REG_SZ value under `HKEY_LOCAL_MACHINE`.
pub fn reg_string(subkey: &str, value: &str) -> Option<String> {
    string_value(HKEY_LOCAL_MACHINE, subkey, value)
}

/// A REG_SZ value of `subkey` under the open key `key`, of up to 1,023 characters.
fn string_value(key: isize, subkey: &str, value: &str) -> Option<String> {
    let (sk, v) = (wide(subkey), wide(value));
    let mut data = vec![0u16; 1024];
    let mut size = (data.len() * 2) as u32;
    // SAFETY: `data` holds `size` bytes.
    let rc = unsafe { RegGetValueW(key, sk.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut size) };
    if rc != 0 {
        return None;
    }
    let len = data.iter().position(|&c| c == 0).unwrap_or(data.len());
    Some(String::from_utf16_lossy(&data[..len]))
}

/// A REG_DWORD value of `subkey` under the open key `key`.
fn dword_value(key: isize, subkey: &str, value: &str) -> Option<u32> {
    let (sk, v) = (wide(subkey), wide(value));
    let mut data = 0u32;
    let mut size = 4u32;
    // SAFETY: `data` holds `size` bytes.
    let rc = unsafe { RegGetValueW(key, sk.as_ptr(), v.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&raw mut data).cast(), &mut size) };
    (rc == 0).then_some(data)
}

/// The programs Windows knows as games: the paths that its game list, which the Xbox Game Bar
/// and Game Mode use, has matched to a game the user ran (`HKCU\System\GameConfigStore\Children`,
/// `MatchedExeFullPath`). The list is not documented, so it may be empty.
pub fn known_game_paths() -> Vec<String> {
    let path = wide(r"System\GameConfigStore\Children");
    let mut key = 0isize;
    // SAFETY: plain registry reads; the key is closed below.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut key) } != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let null = std::ptr::null_mut();
        // SAFETY: `name` holds `len` characters; the other outputs are not wanted.
        if unsafe { RegEnumKeyExW(key, index, name.as_mut_ptr(), &mut len, null, null.cast(), null, std::ptr::null_mut()) } != 0 {
            break;
        }
        let child = String::from_utf16_lossy(&name[..len as usize]);
        // The matched games have Type 1; entries of any other type are left out.
        if dword_value(key, &child, "Type").is_some_and(|t| t != 1) {
            continue;
        }
        if let Some(exe) = string_value(key, &child, "MatchedExeFullPath").filter(|p| !p.is_empty()) {
            out.push(exe);
        }
    }
    // SAFETY: opened above.
    unsafe { RegCloseKey(key) };
    out
}

/// Display adapter with the most dedicated memory: `(bytes, name)`.
pub fn largest_gpu() -> Option<(u64, String)> {
    const CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    (0..32)
        .filter_map(|i| {
            let key = format!(r"{CLASS}\{i:04}");
            let bytes = reg_u64(&key, "HardwareInformation.qwMemorySize")?;
            let name = reg_string(&key, "DriverDesc").unwrap_or_default();
            Some((bytes, name))
        })
        .max_by_key(|(b, _)| *b)
        .filter(|(b, _)| *b > 0)
}

/// Loaded DLL; exported symbols are looked up with [`Library::symbol`].
pub struct Library(isize);

impl Library {
    pub fn open(name: &str) -> Option<Self> {
        let w = wide(name);
        let h = unsafe { LoadLibraryW(w.as_ptr()) };
        (h != 0).then_some(Self(h))
    }

    /// Address of an exported symbol (`name` must be NUL-terminated).
    pub fn symbol(&self, name: &[u8]) -> Option<*const c_void> {
        debug_assert_eq!(name.last(), Some(&0));
        let p = unsafe { GetProcAddress(self.0, name.as_ptr()) };
        (!p.is_null()).then_some(p)
    }
}
