//! AMD Display Library (atiadlxx.dll) power-management log: GPU temperatures, clocks, power
//! and fan speed without administrator rights.

use super::win::Library;
use std::ffi::c_void;

const ADL_MAX_PATH: usize = 256;
const ADL_PMLOG_MAX_SENSORS: usize = 256;

// ADLSensorType indices.
pub const GFX_CLOCK: usize = 1;
pub const MEM_CLOCK: usize = 2;
pub const TEMP_EDGE: usize = 8;
pub const TEMP_MEM: usize = 9;
pub const FAN_RPM: usize = 14;
pub const FAN_PERCENT: usize = 15;
pub const GFX_ACTIVITY: usize = 19;
pub const ASIC_POWER: usize = 23;
pub const TEMP_HOTSPOT: usize = 27;
pub const TEMP_GFX: usize = 28;
pub const TEMP_SOC: usize = 29;
pub const TEMP_CPU: usize = 32;
pub const CPU_POWER: usize = 33;
pub const CPU_CLOCK: usize = 34;
/// Total board power; RDNA4 cards report this instead of ASIC power.
pub const BOARD_POWER: usize = 73;

/// Human-readable names for the sensor dump.
pub fn sensor_name(i: usize) -> &'static str {
    match i {
        1 => "GFX clock (MHz)",
        2 => "Memory clock (MHz)",
        3 => "SoC clock (MHz)",
        8 => "Edge temperature (C)",
        9 => "Memory temperature (C)",
        10 => "VR VDDC temperature (C)",
        11 => "VR MVDD temperature (C)",
        14 => "Fan (RPM)",
        15 => "Fan (%)",
        16 => "SoC voltage (mV)",
        17 => "SoC power (W)",
        19 => "GFX activity (%)",
        20 => "Memory activity (%)",
        21 => "GFX voltage (mV)",
        22 => "Memory voltage (mV)",
        23 => "ASIC power (W)",
        27 => "Hotspot temperature (C)",
        28 => "GFX temperature (C)",
        29 => "SoC temperature (C)",
        30 => "GFX power (W)",
        32 => "CPU temperature (C)",
        33 => "CPU power (W)",
        34 => "CPU clock (MHz)",
        35 => "Throttler status (bits)",
        40 => "PCIe link speed (gen)",
        41 => "PCIe lanes",
        44 => "Fabric clock (MHz)",
        73 => "Board power (W)",
        _ => "",
    }
}

#[repr(C)]
struct AdapterInfo {
    size: i32,
    adapter_index: i32,
    udid: [u8; ADL_MAX_PATH],
    bus_number: i32,
    device_number: i32,
    function_number: i32,
    vendor_id: i32,
    adapter_name: [u8; ADL_MAX_PATH],
    display_name: [u8; ADL_MAX_PATH],
    present: i32,
    exist: i32,
    driver_path: [u8; ADL_MAX_PATH],
    driver_path_ext: [u8; ADL_MAX_PATH],
    pnp_string: [u8; ADL_MAX_PATH],
    os_display_index: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SensorData {
    supported: i32,
    value: i32,
}

#[repr(C)]
struct PmLogOutput {
    size: i32,
    sensors: [SensorData; ADL_PMLOG_MAX_SENSORS],
}

type Malloc = unsafe extern "system" fn(i32) -> *mut c_void;
type CreateFn = unsafe extern "system" fn(Malloc, i32, *mut *mut c_void) -> i32;
type DestroyFn = unsafe extern "system" fn(*mut c_void) -> i32;
type CountFn = unsafe extern "system" fn(*mut c_void, *mut i32) -> i32;
type InfoFn = unsafe extern "system" fn(*mut c_void, *mut AdapterInfo, i32) -> i32;
type PmLogFn = unsafe extern "system" fn(*mut c_void, i32, *mut PmLogOutput) -> i32;

unsafe extern "system" fn adl_malloc(size: i32) -> *mut c_void {
    let layout = std::alloc::Layout::from_size_align(size.max(1) as usize, 16).expect("ADL allocation size");
    // ADL keeps these buffers for its lifetime; they are intentionally never freed.
    unsafe { std::alloc::alloc_zeroed(layout).cast() }
}

#[derive(Clone, Debug)]
pub struct Adapter {
    pub index: i32,
    pub name: String,
    pub bus: i32,
}

/// One PM-log snapshot: `values[i]` is `Some` when sensor `i` is supported.
#[derive(Clone)]
pub struct PmLog {
    pub values: Vec<Option<i32>>,
}

impl PmLog {
    pub fn get(&self, i: usize) -> Option<i32> {
        self.values.get(i).copied().flatten()
    }
}

pub struct Adl {
    _lib: Library,
    ctx: *mut c_void,
    destroy: DestroyFn,
    pmlog: PmLogFn,
    pub adapters: Vec<Adapter>,
}

// The ADL context is only used from the thread that owns `Sensors`.
unsafe impl Send for Adl {}

impl Adl {
    pub fn load() -> Option<Self> {
        let lib = Library::open("atiadlxx.dll").or_else(|| Library::open("atiadlxy.dll"))?;
        unsafe {
            let create: CreateFn = std::mem::transmute(lib.symbol(b"ADL2_Main_Control_Create\0")?);
            let destroy: DestroyFn = std::mem::transmute(lib.symbol(b"ADL2_Main_Control_Destroy\0")?);
            let count: CountFn = std::mem::transmute(lib.symbol(b"ADL2_Adapter_NumberOfAdapters_Get\0")?);
            let info: InfoFn = std::mem::transmute(lib.symbol(b"ADL2_Adapter_AdapterInfo_Get\0")?);
            let pmlog: PmLogFn = std::mem::transmute(lib.symbol(b"ADL2_New_QueryPMLogData_Get\0")?);

            let mut ctx = std::ptr::null_mut();
            if create(adl_malloc, 1, &mut ctx) != 0 || ctx.is_null() {
                return None;
            }
            let mut n = 0;
            let mut adapters = Vec::new();
            if count(ctx, &mut n) == 0 && n > 0 {
                let mut infos: Vec<AdapterInfo> = (0..n).map(|_| std::mem::zeroed()).collect();
                let bytes = (std::mem::size_of::<AdapterInfo>() * n as usize) as i32;
                if info(ctx, infos.as_mut_ptr(), bytes) == 0 {
                    for a in &infos {
                        if a.present == 0 || adapters.iter().any(|x: &Adapter| x.bus == a.bus_number) {
                            continue;
                        }
                        let end = a.adapter_name.iter().position(|&c| c == 0).unwrap_or(ADL_MAX_PATH);
                        let name = String::from_utf8_lossy(&a.adapter_name[..end]).trim().to_string();
                        adapters.push(Adapter { index: a.adapter_index, name, bus: a.bus_number });
                    }
                }
            }
            Some(Self { _lib: lib, ctx, destroy, pmlog, adapters })
        }
    }

    pub fn query(&self, adapter_index: i32) -> Option<PmLog> {
        let mut out: PmLogOutput = unsafe { std::mem::zeroed() };
        out.size = std::mem::size_of::<PmLogOutput>() as i32;
        if unsafe { (self.pmlog)(self.ctx, adapter_index, &mut out) } != 0 {
            return None;
        }
        Some(PmLog { values: out.sensors.iter().map(|s| (s.supported != 0).then_some(s.value)).collect() })
    }
}

impl Drop for Adl {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.ctx) };
    }
}
