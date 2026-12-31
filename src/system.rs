//! CPU, memory and per-process numbers from /proc and /sys.

use std::fs;

#[derive(Clone, Debug, Default)]
pub struct Sys {
    pub cpu_pct: f64,
    pub cpu_temp: Option<f64>,
    pub cores: usize,
    pub mem_total: u64,
    pub mem_avail: u64,
    pub swap_total: u64,
    pub swap_free: u64,
    pub load1: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Proc {
    /// percent of one core, so 1200 = 12 busy threads
    pub cpu_pct: f64,
    pub rss: u64,
    pub anon: u64,
    pub file: u64,
    pub swap: u64,
    pub threads: u64,
    /// bytes per second read from storage
    pub read_bps: f64,
}

#[derive(Default)]
pub struct SysSampler {
    last: Option<(u64, u64)>,
}

impl SysSampler {
    pub fn sample(&mut self) -> Sys {
        let file = |f: &str| fs::read_to_string(f).unwrap_or_default();
        let mut s = self.of(&file("/proc/stat"), &file("/proc/meminfo"), &file("/proc/loadavg"));
        s.cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        s.cpu_temp = cpu_temp();
        s
    }

    /// From the texts of /proc/stat, /proc/meminfo and /proc/loadavg.
    pub fn of(&mut self, stat: &str, mem: &str, load: &str) -> Sys {
        let mut s = Sys::default();
        let v: Vec<u64> = stat.lines().next().unwrap_or("").split_whitespace().skip(1).take(8).filter_map(|x| x.parse().ok()).collect();
        if v.len() >= 5 {
            let (total, idle) = (v.iter().sum::<u64>(), v[3] + v[4]);
            if let Some((t0, i0)) = self.last {
                let dt = total.saturating_sub(t0) as f64;
                if dt > 0.0 {
                    s.cpu_pct = (100.0 * (1.0 - idle.saturating_sub(i0) as f64 / dt)).clamp(0.0, 100.0);
                }
            }
            self.last = Some((total, idle));
        }
        s.mem_total = kib(mem, "MemTotal:");
        s.mem_avail = kib(mem, "MemAvailable:");
        s.swap_total = kib(mem, "SwapTotal:");
        s.swap_free = kib(mem, "SwapFree:");
        s.load1 = load.split(' ').next().and_then(|l| l.parse().ok()).unwrap_or(0.0);
        s
    }
}

fn cpu_temp() -> Option<f64> {
    for e in fs::read_dir("/sys/class/hwmon").ok()?.flatten() {
        let name = fs::read_to_string(e.path().join("name")).unwrap_or_default();
        if ["k10temp", "coretemp", "zenpower"].contains(&name.trim()) {
            let t: f64 = fs::read_to_string(e.path().join("temp1_input")).ok()?.trim().parse().ok()?;
            return Some(t / 1000.0);
        }
    }
    None
}

/// A "Key:  123 kB" value in bytes.
fn kib(text: &str, key: &str) -> u64 {
    text.lines().find_map(|l| l.strip_prefix(key)).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0) * 1024
}

fn ticks() -> f64 {
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) as f64 }
}

/// Fields of /proc/<pid>/stat from the 3rd on. The 2nd (the name) can hold spaces and brackets.
fn stat_fields(s: &str) -> Option<Vec<String>> {
    Some(s[s.rfind(')')? + 1..].split_whitespace().map(String::from).collect())
}

/// Start in clock ticks since boot. With the pid it names one process for good.
pub fn start_ticks(pid: u32) -> Option<u64> {
    ticks_in(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The same from the text of /proc/<pid>/stat.
pub fn ticks_in(stat: &str) -> Option<u64> {
    stat_fields(stat)?.get(19)?.parse().ok()
}

pub fn start_epoch(start_ticks: u64) -> Option<f64> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let boot: f64 = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
    Some(boot + start_ticks as f64 / ticks())
}

#[derive(Default)]
pub struct ProcSampler {
    last: Option<(std::time::Instant, f64, u64)>,
}

impl ProcSampler {
    pub fn sample(&mut self, pid: u32) -> Option<Proc> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        // unreadable for a process of another user
        let io = fs::read_to_string(format!("/proc/{pid}/io")).unwrap_or_default();
        self.of(&stat, &status, &io)
    }

    /// From the texts of the files of the same names.
    pub fn of(&mut self, stat: &str, st: &str, io: &str) -> Option<Proc> {
        let f = stat_fields(stat)?;
        let cpu_s = (f.get(11)?.parse::<f64>().ok()? + f.get(12)?.parse::<f64>().ok()?) / ticks();
        let read: u64 = io.lines().find_map(|l| l.strip_prefix("read_bytes: ")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        let now = std::time::Instant::now();
        let mut p = Proc {
            rss: kib(st, "VmRSS:"),
            anon: kib(st, "RssAnon:"),
            file: kib(st, "RssFile:") + kib(st, "RssShmem:"),
            swap: kib(st, "VmSwap:"),
            threads: kib(st, "Threads:") / 1024,
            ..Default::default()
        };
        if let Some((t0, c0, r0)) = self.last {
            let dt = (now - t0).as_secs_f64().max(1e-3);
            p.cpu_pct = ((cpu_s - c0) / dt * 100.0).max(0.0);
            p.read_bps = read.saturating_sub(r0) as f64 / dt;
        }
        self.last = Some((now, cpu_s, read));
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_process() {
        let pid = std::process::id();
        let mut s = ProcSampler::default();
        s.sample(pid).unwrap();
        let p = s.sample(pid).unwrap();
        assert!(p.rss > 0 && p.threads > 0);
        let age = crate::now() - start_epoch(start_ticks(pid).unwrap()).unwrap();
        assert!((-2.0..600.0).contains(&age), "age {age}");
    }
}
