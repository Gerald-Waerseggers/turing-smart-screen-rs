//! Minimal Performance Data Helper (PDH) bindings - the counters Task Manager uses.

use super::win::wide;

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const FORMAT: u32 = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;

#[repr(C)]
#[derive(Clone, Copy)]
struct FmtValue {
    status: u32,
    _pad: u32,
    value: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FmtItem {
    name: *const u16,
    value: FmtValue,
}

#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(source: *const u16, user: usize, query: *mut isize) -> u32;
    fn PdhAddEnglishCounterW(query: isize, path: *const u16, user: usize, counter: *mut isize) -> u32;
    fn PdhCollectQueryData(query: isize) -> u32;
    fn PdhGetFormattedCounterValue(counter: isize, format: u32, kind: *mut u32, value: *mut FmtValue) -> u32;
    fn PdhGetFormattedCounterArrayW(counter: isize, format: u32, size: *mut u32, count: *mut u32, items: *mut FmtItem) -> u32;
    fn PdhCloseQuery(query: isize) -> u32;
}

/// Valid or new data (`PDH_CSTATUS_VALID_DATA` / `PDH_CSTATUS_NEW_DATA`).
fn valid(status: u32) -> bool {
    status <= 1
}

#[derive(Clone, Copy, Debug)]
pub struct Counter(isize);

pub struct Pdh {
    query: isize,
}

impl Pdh {
    pub fn open() -> Option<Self> {
        let mut q = 0isize;
        (unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut q) } == 0).then_some(Self { query: q })
    }

    /// Adds a counter by its English path; `None` if the counter does not exist here.
    pub fn add(&mut self, path: &str) -> Option<Counter> {
        let p = wide(path);
        let mut c = 0isize;
        (unsafe { PdhAddEnglishCounterW(self.query, p.as_ptr(), 0, &mut c) } == 0).then_some(Counter(c))
    }

    pub fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    pub fn value(&self, c: Counter) -> Option<f64> {
        let mut v = FmtValue { status: 0, _pad: 0, value: 0.0 };
        let rc = unsafe { PdhGetFormattedCounterValue(c.0, FORMAT, std::ptr::null_mut(), &mut v) };
        (rc == 0 && valid(v.status) && v.value.is_finite()).then_some(v.value)
    }

    /// All instances of a wildcard counter as `(instance, value)`.
    pub fn array(&self, c: Counter) -> Vec<(String, f64)> {
        for _ in 0..3 {
            let (mut size, mut count) = (0u32, 0u32);
            let rc = unsafe { PdhGetFormattedCounterArrayW(c.0, FORMAT, &mut size, &mut count, std::ptr::null_mut()) };
            if rc != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
            let rc = unsafe { PdhGetFormattedCounterArrayW(c.0, FORMAT, &mut size, &mut count, buf.as_mut_ptr().cast()) };
            if rc == PDH_MORE_DATA {
                continue; // instances changed between the two calls
            }
            if rc != 0 {
                return Vec::new();
            }
            let items = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<FmtItem>(), count as usize) };
            return items
                .iter()
                .filter(|it| valid(it.value.status) && it.value.value.is_finite() && !it.name.is_null())
                .map(|it| (unsafe { from_wide_ptr(it.name) }, it.value.value))
                .collect();
        }
        Vec::new()
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

unsafe fn from_wide_ptr(p: *const u16) -> String {
    let mut len = 0;
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}
