//! System metrics without administrator rights: PDH counters (CPU, GPU load, VRAM, network,
//! disk), Win32 (memory, disk space, uptime) and AMD ADL (GPU temperature/clock/power/fan).

pub mod adl;
pub mod pdh;
pub mod win;

use pdh::{Counter, Pdh};
use std::collections::HashMap;

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Total CPU utility in percent (Task Manager's "Utilization").
    pub cpu_load: Option<f32>,
    /// Per logical processor, in percent.
    pub cpu_threads: Vec<f32>,
    /// Effective clock in MHz (base clock x % performance).
    pub cpu_mhz: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub gpu_name: Option<String>,
    pub gpu_load: Option<f32>,
    pub gpu_temp: Option<f32>,
    pub gpu_mhz: Option<f32>,
    pub gpu_power: Option<f32>,
    pub gpu_fan_rpm: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub ram_used: u64,
    pub ram_total: u64,
    /// Bytes per second.
    pub net_down: Option<f64>,
    pub net_up: Option<f64>,
    pub disk_read: Option<f64>,
    pub disk_write: Option<f64>,
    pub disk_used: Option<(u64, u64)>,
    pub uptime_secs: u64,
}

struct Counters {
    pdh: Pdh,
    cpu_total: Option<Counter>,
    cpu_perf: Option<Counter>,
    cpu_base_mhz: Option<Counter>,
    cpu_threads: Option<Counter>,
    gpu_engines: Option<Counter>,
    gpu_memory: Option<Counter>,
    net_down: Option<Counter>,
    net_up: Option<Counter>,
    disk_read: Option<Counter>,
    disk_write: Option<Counter>,
}

pub struct Sensors {
    counters: Option<Counters>,
    adl: Option<adl::Adl>,
    adl_gpu: Option<adl::Adapter>,
    adl_apu: Option<adl::Adapter>,
    vram_total: Option<u64>,
    gpu_name: Option<String>,
}

impl Sensors {
    pub fn new() -> Self {
        let counters = Pdh::open().map(|mut pdh| {
            let c = Counters {
                cpu_total: pdh.add(r"\Processor Information(_Total)\% Processor Utility"),
                cpu_perf: pdh.add(r"\Processor Information(_Total)\% Processor Performance"),
                cpu_base_mhz: pdh.add(r"\Processor Information(_Total)\Processor Frequency"),
                cpu_threads: pdh.add(r"\Processor Information(*)\% Processor Utility"),
                gpu_engines: pdh.add(r"\GPU Engine(*)\Utilization Percentage"),
                gpu_memory: pdh.add(r"\GPU Adapter Memory(*)\Dedicated Usage"),
                net_down: pdh.add(r"\Network Interface(*)\Bytes Received/sec"),
                net_up: pdh.add(r"\Network Interface(*)\Bytes Sent/sec"),
                disk_read: pdh.add(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec"),
                disk_write: pdh.add(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec"),
                pdh,
            };
            c.pdh.collect(); // rate counters need a first sample
            c
        });

        let adl = adl::Adl::load();
        // Discrete GPU: the adapter whose PM log has a hotspot/edge temperature and no CPU
        // temperature; an APU's integrated GPU reports the CPU temperature instead.
        let (mut adl_gpu, mut adl_apu) = (None, None);
        if let Some(a) = &adl {
            for ad in &a.adapters {
                let Some(log) = a.query(ad.index) else { continue };
                let has_gpu_temp = log.get(adl::TEMP_HOTSPOT).or(log.get(adl::TEMP_EDGE)).is_some();
                if log.get(adl::TEMP_CPU).is_some() && adl_apu.is_none() {
                    adl_apu = Some(ad.clone());
                } else if has_gpu_temp && adl_gpu.is_none() && !ad.name.contains("(TM) Graphics") {
                    adl_gpu = Some(ad.clone());
                }
            }
        }

        let largest = win::largest_gpu();
        let gpu_name = adl_gpu.as_ref().map(|a| a.name.clone()).or_else(|| largest.as_ref().map(|(_, n)| n.clone()));
        Self { counters, adl, adl_gpu, adl_apu, vram_total: largest.map(|(b, _)| b), gpu_name }
    }

    pub fn adl(&self) -> Option<&adl::Adl> {
        self.adl.as_ref()
    }

    pub fn sample(&mut self) -> Snapshot {
        let (ram_used, ram_total) = win::memory();
        let mut s = Snapshot {
            ram_used,
            ram_total,
            disk_used: win::disk_usage("C:\\"),
            uptime_secs: win::uptime_secs(),
            gpu_name: self.gpu_name.clone(),
            vram_total: self.vram_total,
            ..Snapshot::default()
        };

        if let Some(c) = &self.counters
            && c.pdh.collect()
        {
            let v = |ctr: Option<Counter>| ctr.and_then(|k| c.pdh.value(k));
            s.cpu_load = v(c.cpu_total).map(|x| x.clamp(0.0, 100.0) as f32);
            if let (Some(perf), Some(base)) = (v(c.cpu_perf), v(c.cpu_base_mhz)) {
                s.cpu_mhz = Some((perf * base / 100.0) as f32);
            }
            if let Some(k) = c.cpu_threads {
                let mut threads: Vec<(usize, f32)> = c
                    .pdh
                    .array(k)
                    .into_iter()
                    .filter_map(|(name, val)| {
                        let (_, idx) = name.split_once(',')?;
                        Some((idx.parse().ok()?, val.clamp(0.0, 100.0) as f32))
                    })
                    .collect();
                threads.sort_by_key(|t| t.0);
                s.cpu_threads = threads.into_iter().map(|t| t.1).collect();
            }
            if let (Some(eng), Some(mem)) = (c.gpu_engines, c.gpu_memory) {
                let (load, used) = gpu_load(&c.pdh.array(eng), &c.pdh.array(mem));
                s.gpu_load = load;
                s.vram_used = used;
            }
            let max = |ctr: Option<Counter>| {
                ctr.map(|k| c.pdh.array(k).into_iter().map(|(_, v)| v).fold(0.0, f64::max))
            };
            // Max, not sum: a VPN adapter mirrors the physical adapter's traffic.
            s.net_down = max(c.net_down);
            s.net_up = max(c.net_up);
            s.disk_read = v(c.disk_read);
            s.disk_write = v(c.disk_write);
        }

        if let Some(a) = &self.adl {
            if let Some(log) = self.adl_gpu.as_ref().and_then(|g| a.query(g.index)) {
                let sane_temp = |t: Option<i32>| t.filter(|&v| (1..=150).contains(&v)).map(|v| v as f32);
                s.gpu_temp = sane_temp(log.get(adl::TEMP_HOTSPOT)).or(sane_temp(log.get(adl::TEMP_EDGE)));
                s.gpu_mhz = log.get(adl::GFX_CLOCK).filter(|&v| v > 0).map(|v| v as f32);
                s.gpu_power = log
                    .get(adl::ASIC_POWER)
                    .or(log.get(adl::BOARD_POWER))
                    .filter(|&v| v > 0)
                    .map(|v| v as f32);
                s.gpu_fan_rpm = log.get(adl::FAN_RPM).filter(|&v| v >= 0).map(|v| v as f32);
                if s.gpu_load.is_none() {
                    s.gpu_load = log.get(adl::GFX_ACTIVITY).map(|v| v.clamp(0, 100) as f32);
                }
            }
            if let Some(log) = self.adl_apu.as_ref().and_then(|g| a.query(g.index)) {
                s.cpu_temp = log.get(adl::TEMP_CPU).filter(|&v| (1..=150).contains(&v)).map(|v| v as f32);
            }
        }
        s
    }
}

impl Default for Sensors {
    fn default() -> Self {
        Self::new()
    }
}

/// GPU load like Task Manager (busiest engine of the adapter) and its dedicated memory use.
/// The adapter is the one using the most dedicated memory, i.e. the discrete GPU.
fn gpu_load(engines: &[(String, f64)], memory: &[(String, f64)]) -> (Option<f32>, Option<u64>) {
    let Some((name, used)) = memory.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else {
        return (None, None);
    };
    let Some(luid) = luid_of(name) else { return (None, Some(*used as u64)) };
    let mut per_engine: HashMap<String, f64> = HashMap::new();
    for (inst, v) in engines {
        if luid_of(inst).is_some_and(|l| l.eq_ignore_ascii_case(luid))
            && let Some(at) = inst.find("_eng_")
        {
            *per_engine.entry(inst[at..].to_ascii_lowercase()).or_default() += v;
        }
    }
    let load = per_engine.values().copied().fold(0.0, f64::max).clamp(0.0, 100.0);
    (Some(load as f32), Some(*used as u64))
}

/// `luid_0x00000000_0x00015648` part of a GPU counter instance name.
fn luid_of(instance: &str) -> Option<&str> {
    let at = instance.find("luid_")?;
    instance.get(at..at + 26)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_load_uses_busiest_engine_of_discrete_adapter() {
        let mem = vec![
            ("luid_0x00000000_0x00015648_phys_0".to_string(), 3.0e9),
            ("luid_0x00000000_0x000179d7_phys_0".to_string(), 1.0e6),
        ];
        let eng = vec![
            ("pid_1_luid_0x00000000_0x00015648_phys_0_eng_0_engtype_3D".to_string(), 20.0),
            ("pid_2_luid_0x00000000_0x00015648_phys_0_eng_0_engtype_3D".to_string(), 15.0),
            ("pid_2_luid_0x00000000_0x00015648_phys_0_eng_4_engtype_VideoDecode".to_string(), 30.0),
            ("pid_3_luid_0x00000000_0x000179d7_phys_0_eng_0_engtype_3D".to_string(), 90.0),
        ];
        let (load, used) = gpu_load(&eng, &mem);
        assert_eq!(load, Some(35.0));
        assert_eq!(used, Some(3_000_000_000));
    }
}
