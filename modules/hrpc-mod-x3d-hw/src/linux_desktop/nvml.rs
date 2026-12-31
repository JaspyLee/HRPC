//! Zero-bloat Linux NVIDIA GPU telemetry & power-limit control via `nvidia-smi`.
//!
//! Avoids `dlopen(libnvidia-ml.so.1)` inside `hrpcd` because newer NVIDIA open-kernel drivers
//! (e.g. 620.x on RTX 4060) pull `libcuda.so` + ~20 MB of anonymous buffers into every calling
//! process (`+27 MB` RSS per A/B slot). Running `nvidia-smi` externally (~35 ms per poll) keeps
//! both `hrpcd` slots under ~10 MB RSS while still reporting live power, clocks, VRAM, and caps.

use std::process::Command;

#[derive(Debug, Clone)]
pub struct LinuxGpuTelemetry {
    pub name: String,
    pub temp_c: Option<f32>,
    pub fan_percent: Option<u32>,
    pub power_w: Option<f32>,
    pub power_limit_w: u32,
    pub min_power_w: u32,
    pub max_power_w: u32,
    pub core_clock_mhz: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    pub vram_used_mb: Option<u32>,
    pub vram_total_mb: Option<u32>,
    pub utilization_pct: Option<u32>,
}

#[derive(Debug, Clone)]
struct GpuStaticInfo {
    name: String,
    min_w: u32,
    max_w: u32,
}

pub struct LinuxGpuControl {
    info: Option<GpuStaticInfo>,
}

impl LinuxGpuControl {
    pub fn new() -> Self {
        Self {
            info: probe_nvidia_smi(),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.info.is_some()
    }

    pub fn info_summary(&self) -> Option<(String, u32, u32)> {
        let i = self.info.as_ref()?;
        Some((i.name.clone(), i.min_w, i.max_w))
    }

    pub fn read_telemetry(&self) -> Option<LinuxGpuTelemetry> {
        let info = self.info.as_ref()?;
        let out = Command::new("nvidia-smi")
            .args([
                "-i",
                "0",
                "--query-gpu=name,temperature.gpu,fan.speed,power.draw,power.limit,power.min_limit,power.max_limit,clocks.current.graphics,clocks.current.memory,memory.used,memory.total,utilization.gpu",
                "--format=csv,noheader,nounits",
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let line = String::from_utf8(out.stdout).ok()?;
        let mut tel = parse_nvidia_smi_csv(&line, info)?;
        if tel.power_w.is_none() {
            tel.power_w = query_power_samples_w();
        }
        Some(tel)
    }

    pub fn set_power_limit_watts(&self, watts: u32) -> Result<u32, String> {
        let info = self
            .info
            .as_ref()
            .ok_or_else(|| "NVIDIA GPU unavailable".to_string())?;
        let clamped = watts.clamp(info.min_w, info.max_w);
        let out = Command::new("nvidia-smi")
            .args(["-i", "0", "-pl", &clamped.to_string()])
            .output()
            .map_err(|e| format!("failed to run nvidia-smi: {e}"))?;
        if out.status.success() {
            Ok(clamped)
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let msg = if !stderr.is_empty() { stderr } else { stdout };
            Err(format!("nvidia-smi -pl {clamped} failed: {msg}"))
        }
    }
}

fn probe_nvidia_smi() -> Option<GpuStaticInfo> {
    let out = Command::new("nvidia-smi")
        .args([
            "-i",
            "0",
            "--query-gpu=name,power.min_limit,power.max_limit",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let line = text.lines().next()?.trim();
    let cols: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if cols.is_empty() || cols[0].is_empty() {
        return None;
    }
    let min_w = cols
        .get(1)
        .and_then(|s| parse_opt_f32(s))
        .map(|v| v.round() as u32)
        .filter(|&v| v > 0)
        .unwrap_or(70);
    let max_w = cols
        .get(2)
        .and_then(|s| parse_opt_f32(s))
        .map(|v| v.round() as u32)
        .filter(|&v| v >= min_w && v > 0)
        .unwrap_or(450);

    Some(GpuStaticInfo {
        name: cols[0].to_string(),
        min_w,
        max_w,
    })
}

fn parse_opt_f32(s: &str) -> Option<f32> {
    let t = s.trim();
    if t.is_empty() || t.starts_with('[') || t.eq_ignore_ascii_case("N/A") {
        return None;
    }
    t.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_opt_u32(s: &str) -> Option<u32> {
    parse_opt_f32(s).filter(|&v| v >= 0.0).map(|v| v.round() as u32)
}

fn parse_nvidia_smi_csv(raw: &str, fallback: &GpuStaticInfo) -> Option<LinuxGpuTelemetry> {
    let line = raw.lines().next()?.trim();
    let cols: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if cols.len() < 12 {
        return None;
    }

    let name = if cols[0].is_empty() {
        fallback.name.clone()
    } else {
        cols[0].to_string()
    };
    let min_power_w = parse_opt_u32(cols[5])
        .filter(|&v| v > 0)
        .unwrap_or(fallback.min_w);
    let max_power_w = parse_opt_u32(cols[6])
        .filter(|&v| v >= min_power_w && v > 0)
        .unwrap_or(fallback.max_w);
    let power_limit_w = parse_opt_u32(cols[4]).unwrap_or(max_power_w);

    Some(LinuxGpuTelemetry {
        name,
        temp_c: parse_opt_f32(cols[1]),
        fan_percent: parse_opt_u32(cols[2]),
        power_w: parse_opt_f32(cols[3]).filter(|&w| w > 0.0 && w < 2000.0),
        power_limit_w,
        min_power_w,
        max_power_w,
        core_clock_mhz: parse_opt_u32(cols[7]),
        mem_clock_mhz: parse_opt_u32(cols[8]),
        vram_used_mb: parse_opt_u32(cols[9]),
        vram_total_mb: parse_opt_u32(cols[10]),
        utilization_pct: parse_opt_u32(cols[11]),
    })
}

fn query_power_samples_w() -> Option<f32> {
    let out = Command::new("nvidia-smi")
        .args(["-i", "0", "-q", "-d", "POWER"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    parse_power_samples_w(&text)
}

fn parse_power_samples_w(text: &str) -> Option<f32> {
    let mut in_samples = false;
    let mut avg_w = None;
    let mut max_w = None;
    let mut min_w = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "Power Samples" {
            in_samples = true;
            continue;
        }
        if !in_samples {
            continue;
        }
        // Exit section at the next top-level heading that does not contain ':'.
        if !trimmed.is_empty() && !line.starts_with("        ") && !trimmed.contains(':') {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_end_matches('W').trim();
            match key {
                "Avg" => avg_w = parse_opt_f32(val),
                "Max" => max_w = parse_opt_f32(val),
                "Min" => min_w = parse_opt_f32(val),
                "GPU Memory Power Readings" | "Module Power Readings" => break,
                _ => {}
            }
        }
    }

    avg_w
        .or(max_w)
        .or(min_w)
        .filter(|&w| w > 0.0 && w < 2000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi_csv_with_na_power() {
        let fb = GpuStaticInfo {
            name: "NVIDIA".into(),
            min_w: 90,
            max_w: 115,
        };
        let csv = "NVIDIA GeForce RTX 4060, 47.86, 36, [N/A], 115.00, 90.00, 115.00, 210, 405, 977, 8188, 2";
        let t = parse_nvidia_smi_csv(csv, &fb).unwrap();
        assert_eq!(t.name, "NVIDIA GeForce RTX 4060");
        assert!((t.temp_c.unwrap() - 47.86).abs() < 0.01);
        assert_eq!(t.fan_percent, Some(36));
        assert!(t.power_w.is_none());
        assert_eq!(t.power_limit_w, 115);
        assert_eq!(t.min_power_w, 90);
        assert_eq!(t.max_power_w, 115);
        assert_eq!(t.core_clock_mhz, Some(210));
        assert_eq!(t.mem_clock_mhz, Some(405));
        assert_eq!(t.vram_used_mb, Some(977));
        assert_eq!(t.vram_total_mb, Some(8188));
        assert_eq!(t.utilization_pct, Some(2));
    }

    #[test]
    fn parses_nvidia_smi_power_samples_avg() {
        let block = "\
    GPU Power Readings
        Average Power Draw                             : N/A
        Instantaneous Power Draw                       : N/A
    Power Samples
        Duration                                       : 2.36 sec
        Number of Samples                              : 119
        Max                                            : 56.90 W
        Min                                            : 52.79 W
        Avg                                            : 53.19 W
    GPU Memory Power Readings
        Average Power Draw                             : N/A
";
        let w = parse_power_samples_w(block).unwrap();
        assert!((w - 53.19).abs() < 0.01);
    }
}
