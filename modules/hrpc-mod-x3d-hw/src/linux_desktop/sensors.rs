//! Generic Linux CPU, thermal (`hwmon`), RAPL, fan, and memory sensor reader.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct LinuxSystemInfo {
    pub manufacturer: String,
    pub model: String,
    pub bios_version: String,
    pub cpu_name: String,
}

impl LinuxSystemInfo {
    pub fn detect() -> Self {
        let manufacturer =
            read_trimmed("/sys/devices/virtual/dmi/id/sys_vendor").unwrap_or_else(|| "Generic".into());
        let product = read_trimmed("/sys/devices/virtual/dmi/id/product_name");
        let board = read_trimmed("/sys/devices/virtual/dmi/id/board_name");
        let dt_model = read_trimmed("/proc/device-tree/model")
            .map(|s| s.trim_end_matches('\0').trim().to_string())
            .filter(|s| !s.is_empty());
        let model = product
            .or(board)
            .or(dt_model)
            .unwrap_or_else(|| format!("{} host", hrpc_hal::os_name()));
        let bios_version =
            read_trimmed("/sys/devices/virtual/dmi/id/bios_version").unwrap_or_default();
        let cpu_name = detect_cpu_name().unwrap_or_else(|| hrpc_hal::arch_name().to_string());

        Self {
            manufacturer,
            model,
            bios_version,
            cpu_name,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LinuxCpuSnapshot {
    pub temp_c: Option<f32>,
    pub util_pct: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub package_w: Option<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct LinuxMemSnapshot {
    pub used_mb: u64,
    pub total_mb: u64,
}

#[derive(Debug, Clone, Copy)]
struct CpuJiffies {
    total: u64,
    idle: u64,
}

pub struct LinuxSensorReader {
    prev_jiffies: Option<CpuJiffies>,
    prev_rapl: Option<(u64, Instant)>,
    rapl_unreadable: bool,
}

impl LinuxSensorReader {
    pub fn new() -> Self {
        let prev_jiffies = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| parse_proc_stat_cpu(&s));
        Self {
            prev_jiffies,
            prev_rapl: None,
            rapl_unreadable: false,
        }
    }

    pub fn read_cpu(&mut self) -> LinuxCpuSnapshot {
        let util_pct = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| parse_proc_stat_cpu(&s))
            .and_then(|cur| {
                let prev = self.prev_jiffies.replace(cur)?;
                compute_cpu_util_pct(prev, cur)
            });

        LinuxCpuSnapshot {
            temp_c: read_cpu_temp_c(),
            util_pct,
            clock_mhz: read_cpu_clock_mhz(),
            package_w: self.read_rapl_watts(),
        }
    }

    pub fn read_fan_rpms(&self) -> Vec<u32> {
        let mut rpms = Vec::new();
        let Ok(entries) = fs::read_dir("/sys/class/hwmon") else {
            return rpms;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let Ok(files) = fs::read_dir(&dir) else {
                continue;
            };
            for f in files.flatten() {
                let fname = f.file_name();
                let s = fname.to_string_lossy();
                if s.starts_with("fan")
                    && s.ends_with("_input")
                    && let Some(raw) = read_trimmed(f.path())
                    && let Ok(rpm) = raw.parse::<u32>()
                    && rpm > 0
                {
                    rpms.push(rpm);
                }
            }
        }
        rpms
    }

    pub fn read_memory(&self) -> LinuxMemSnapshot {
        fs::read_to_string("/proc/meminfo")
            .ok()
            .map(|s| parse_meminfo(&s))
            .unwrap_or_default()
    }

    fn read_rapl_watts(&mut self) -> Option<f32> {
        if self.rapl_unreadable {
            return None;
        }
        let path = "/sys/class/powercap/intel-rapl:0/energy_uj";
        match fs::read_to_string(path) {
            Ok(raw) => {
                let uj: u64 = raw.trim().parse().ok()?;
                let now = Instant::now();
                let prev = self.prev_rapl.replace((uj, now))?;
                let dt = now.saturating_duration_since(prev.1).as_secs_f64();
                if dt < 0.05 || uj < prev.0 {
                    return None;
                }
                let watts = ((uj - prev.0) as f64 / 1_000_000.0) / dt;
                if watts.is_finite() && (0.1..=500.0).contains(&watts) {
                    Some(watts as f32)
                } else {
                    None
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::NotFound | ErrorKind::Unsupported
                ) =>
            {
                // Latch silently so non-root nodes never retry or spam logs.
                self.rapl_unreadable = true;
                None
            }
            Err(_) => None,
        }
    }
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn detect_cpu_name() -> Option<String> {
    let content = fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in content.lines() {
        if let Some((key, val)) = line.split_once(':')
            && key.trim() == "model name"
        {
            let name = val.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn parse_proc_stat_cpu(raw: &str) -> Option<CpuJiffies> {
    let line = raw.lines().find(|l| l.starts_with("cpu "))?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|t| t.parse::<u64>().ok())
        .collect();
    if vals.len() < 4 {
        return None;
    }
    let total: u64 = vals.iter().take(8).sum();
    let idle = vals[3].saturating_add(*vals.get(4).unwrap_or(&0));
    Some(CpuJiffies { total, idle })
}

fn compute_cpu_util_pct(prev: CpuJiffies, cur: CpuJiffies) -> Option<f32> {
    let dt = cur.total.checked_sub(prev.total)?;
    if dt == 0 {
        return None;
    }
    let di = cur.idle.saturating_sub(prev.idle);
    let busy = dt.saturating_sub(di);
    Some(((busy as f64 / dt as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

fn read_cpu_temp_c() -> Option<f32> {
    let entries = fs::read_dir("/sys/class/hwmon").ok()?;
    let mut best: Option<(u8, f32)> = None;

    for entry in entries.flatten() {
        let dir = entry.path();
        let name = read_trimmed(dir.join("name")).unwrap_or_default();
        let prio = match name.as_str() {
            "coretemp" => 4,
            "k10temp" | "zenpower" => 3,
            "cpu_thermal" | "x86_pkg_temp" => 2,
            "acpitz" => 1,
            _ => continue,
        };

        let temp_mc = read_trimmed(dir.join("temp1_input"))
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| *v > 0.0 && *v < 150_000.0);
        if let Some(mc) = temp_mc {
            let c = mc / 1000.0;
            if best.is_none_or(|(bp, _)| prio > bp) {
                best = Some((prio, c));
            }
        }
    }
    best.map(|(_, c)| c)
}

fn read_cpu_clock_mhz() -> Option<u32> {
    if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") {
        let mut sum_khz = 0u64;
        let mut cnt = 0u64;
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if !s.starts_with("cpu") || !s[3..].chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let freq_path = entry.path().join("cpufreq/scaling_cur_freq");
            if let Some(raw) = read_trimmed(freq_path)
                && let Ok(khz) = raw.parse::<u64>()
                && khz > 0
            {
                sum_khz += khz;
                cnt += 1;
            }
        }
        if cnt > 0 {
            return Some(((sum_khz / cnt) / 1000) as u32);
        }
    }

    let content = fs::read_to_string("/proc/cpuinfo").ok()?;
    let mut sum_mhz = 0.0f64;
    let mut cnt = 0u64;
    for line in content.lines() {
        if let Some((key, val)) = line.split_once(':')
            && key.trim() == "cpu MHz"
            && let Ok(mhz) = val.trim().parse::<f64>()
        {
            sum_mhz += mhz;
            cnt += 1;
        }
    }
    if cnt > 0 {
        Some((sum_mhz / cnt as f64).round() as u32)
    } else {
        None
    }
}

fn parse_meminfo(raw: &str) -> LinuxMemSnapshot {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    let used_kb = total_kb.saturating_sub(avail_kb);
    LinuxMemSnapshot {
        used_mb: used_kb / 1024,
        total_mb: total_kb / 1024,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_util_delta_computes_percentage() {
        let s1 = "cpu  1000 0 500 8000 500 0 0 0 0 0\n";
        let s2 = "cpu  1250 0 750 8500 500 0 0 0 0 0\n";
        let j1 = parse_proc_stat_cpu(s1).unwrap();
        let j2 = parse_proc_stat_cpu(s2).unwrap();
        let util = compute_cpu_util_pct(j1, j2).unwrap();
        assert!((util - 50.0).abs() < 0.01, "expected 50%, got {util}");
    }

    #[test]
    fn meminfo_parser_extracts_used_and_total_mb() {
        let sample = "\
MemTotal:       32768000 kB
MemFree:        12000000 kB
MemAvailable:   24576000 kB
";
        let mem = parse_meminfo(sample);
        assert_eq!(mem.total_mb, 32000);
        assert_eq!(mem.used_mb, 8000);
    }
}
