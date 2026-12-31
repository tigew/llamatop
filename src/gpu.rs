//! NVIDIA GPU numbers through NVML (no nvidia-smi processes).

use nvml_wrapper::Nvml;
use nvml_wrapper::bitmasks::device::ThrottleReasons;
use nvml_wrapper::enum_wrappers::device::{Clock, PcieUtilCounter, TemperatureSensor};
use nvml_wrapper::enums::device::UsedGpuMemory;
use std::collections::HashMap;

#[derive(Clone, Debug, Default)]
pub struct Gpu {
    pub name: String,
    pub util: u32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub temp: Option<u32>,
    pub power_w: Option<f64>,
    pub power_limit_w: Option<f64>,
    pub fan: Option<u32>,
    pub clock: Option<u32>,
    pub mem_clock: Option<u32>,
    pub pcie: Option<(u32, u32)>,
    /// bytes per second to and from the card
    pub pcie_rx: Option<u64>,
    pub pcie_tx: Option<u64>,
    /// why the card holds its clocks down, and whether that is a problem
    pub throttle: Option<(&'static str, bool)>,
    pub procs: HashMap<u32, u64>,
}

pub struct GpuSampler {
    nvml: Result<Nvml, String>,
}

impl GpuSampler {
    pub fn new() -> Self {
        // the plain libnvidia-ml.so only comes with some driver packages
        let nvml = Nvml::init().or_else(|_| Nvml::builder().lib_path("libnvidia-ml.so.1".as_ref()).init()).map_err(|e| format!("no NVIDIA GPU data: {e}"));
        Self { nvml }
    }

    pub fn sample(&self) -> Result<Vec<Gpu>, String> {
        let nvml = self.nvml.as_ref().map_err(Clone::clone)?;
        let n = nvml.device_count().map_err(|e| e.to_string())?;
        Ok((0..n).filter_map(|i| nvml.device_by_index(i).ok()).map(read).collect())
    }
}

fn read(d: nvml_wrapper::Device) -> Gpu {
    let mem = d.memory_info().ok();
    let mut procs = HashMap::new();
    for p in [d.running_compute_processes(), d.running_graphics_processes()].into_iter().flatten().flatten() {
        if let UsedGpuMemory::Used(b) = p.used_gpu_memory {
            // a process in both lists reports the same total twice
            let e = procs.entry(p.pid).or_insert(0);
            *e = b.max(*e);
        }
    }
    Gpu {
        name: d.name().unwrap_or_default().replace("NVIDIA ", "").replace("GeForce ", ""),
        util: d.utilization_rates().map_or(0, |u| u.gpu),
        mem_used: mem.as_ref().map_or(0, |m| m.used),
        mem_total: mem.as_ref().map_or(0, |m| m.total),
        temp: d.temperature(TemperatureSensor::Gpu).ok(),
        power_w: d.power_usage().ok().map(|m| m as f64 / 1000.0),
        power_limit_w: d.enforced_power_limit().ok().map(|m| m as f64 / 1000.0),
        fan: d.fan_speed(0).ok(),
        clock: d.clock_info(Clock::Graphics).ok(),
        mem_clock: d.clock_info(Clock::Memory).ok(),
        pcie: d.current_pcie_link_gen().ok().zip(d.current_pcie_link_width().ok()),
        // NVML gives KB/s, measured over 20 ms
        pcie_rx: d.pcie_throughput(PcieUtilCounter::Receive).ok().map(|k| k as u64 * 1000),
        pcie_tx: d.pcie_throughput(PcieUtilCounter::Send).ok().map(|k| k as u64 * 1000),
        throttle: d.current_throttle_reasons().ok().and_then(throttle),
        procs,
    }
}

/// A line of nvidia-smi, with the fields that `far.sh` asks for. `procs`: memory of each process.
pub fn from_smi(l: &str, procs: &HashMap<u32, u64>) -> Option<Gpu> {
    let v: Vec<&str> = l.split(',').map(str::trim).collect();
    if v.len() != 13 {
        return None;
    }
    let n = |i: usize| v[i].parse::<f64>().ok();
    let int = |i: usize| n(i).map(|x| x as u32);
    let bits = u64::from_str_radix(v[12].trim_start_matches("0x"), 16).ok();
    Some(Gpu {
        name: crate::logs::sanitize(v[0]).replace("NVIDIA ", "").replace("GeForce ", ""),
        util: int(1).unwrap_or(0),
        mem_used: n(2).unwrap_or(0.0) as u64 * (1 << 20),
        mem_total: n(3).unwrap_or(0.0) as u64 * (1 << 20),
        temp: int(4),
        power_w: n(5),
        power_limit_w: n(6),
        fan: int(7),
        clock: int(8),
        mem_clock: int(9),
        pcie: int(10).zip(int(11)),
        throttle: bits.and_then(|b| throttle(ThrottleReasons::from_bits_truncate(b))),
        procs: procs.clone(),
        ..Default::default()
    })
}

fn throttle(r: ThrottleReasons) -> Option<(&'static str, bool)> {
    if r.contains(ThrottleReasons::HW_THERMAL_SLOWDOWN) {
        Some(("too hot, clocks halved", true))
    } else if r.contains(ThrottleReasons::SW_THERMAL_SLOWDOWN) {
        Some(("thermal limit", true))
    } else if r.contains(ThrottleReasons::HW_POWER_BRAKE_SLOWDOWN) {
        Some(("power supply brake", true))
    } else if r.contains(ThrottleReasons::HW_SLOWDOWN) {
        Some(("hardware slowdown", true))
    } else if r.contains(ThrottleReasons::SW_POWER_CAP) {
        Some(("power cap", false))
    } else {
        None
    }
}
