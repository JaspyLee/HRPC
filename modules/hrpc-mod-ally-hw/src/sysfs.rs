//! Linux sysfs, hwmon, DRM, power_supply, firmware-attributes, and save-sandbox helpers
//! for AMD/ASUS handhelds (e.g. ROG Ally X on Bazzite / SteamOS).

#![allow(dead_code)]

use crate::config::FanCurve8;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatterySnapshot {
    pub present: bool,
    pub status: String,
    pub capacity_pct: Option<u32>,
    pub power_w: Option<f32>,
    pub voltage_v: Option<f32>,
    pub energy_wh: Option<f32>,
    pub energy_full_wh: Option<f32>,
    pub charge_limit_pct: Option<u32>,
    pub ac_online: bool,
    pub usb_pd_online: bool,
    pub usb_pd_type: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandheldSensorSnapshot {
    pub cpu_temp_c: Option<f32>,
    pub apu_ppt_w: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_clock_mhz: Option<u32>,
    pub gpu_util_pct: Option<u32>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
    pub fan_rpms: Vec<u32>,
    pub cpu_fan_rpm: Option<u32>,
    pub gpu_fan_rpm: Option<u32>,
    pub battery: BatterySnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TdpBounds {
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TuningStateSnapshot {
    pub backend: String,
    pub platform_profile: Option<String>,
    pub platform_profile_choices: Vec<String>,
    pub epp: Option<String>,
    pub epp_choices: Vec<String>,
    pub ppt_spl_w: Option<u32>,
    pub ppt_sppt_w: Option<u32>,
    pub ppt_fppt_w: Option<u32>,
    pub spl_bounds: Option<TdpBounds>,
    pub sppt_bounds: Option<TdpBounds>,
    pub fppt_bounds: Option<TdpBounds>,
    pub cpu_boost: Option<bool>,
    pub custom_fans_enabled: Option<bool>,
    pub fan_curves_available: bool,
    pub charge_limit_pct: Option<u32>,
    pub mcu_powersave: Option<bool>,
    pub boot_sound: Option<bool>,
    pub panel_overdrive: Option<bool>,
    pub gpu_clock_range: Option<[u32; 4]>,
    pub cpu_scheduler: String,
    pub available_schedulers: Vec<String>,
    pub external_owners: Vec<String>,
    pub system_handheld_services: Vec<String>,
    pub cooperating_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub output: String,
    pub width: u32,
    pub height: u32,
    pub current_hz: u32,
    pub max_hz: u32,
    pub vrr_mode: String,
    pub available_hz: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputControllerInfo {
    pub name: String,
    pub bus: String,
    pub vendor: String,
    pub product: String,
    pub handlers: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveRedirectCheck {
    pub path: String,
    pub runtime: String,
    pub allowed: bool,
    pub recommended_mode: String,
    pub reason: String,
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

fn read_i64(path: &Path) -> Option<i64> {
    read_trimmed(path)?.parse::<i64>().ok()
}

pub fn parse_microwatts_to_w(raw: &str) -> Option<f32> {
    let v = raw.trim().parse::<f64>().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    Some((v / 1_000_000.0) as f32)
}

pub fn parse_millideg_to_c(raw: &str) -> Option<f32> {
    let v = raw.trim().parse::<f64>().ok()?;
    if !v.is_finite() {
        return None;
    }
    Some((v / 1_000.0) as f32)
}

pub fn parse_ucsi_usb_type(raw: &str) -> (bool, String) {
    let s = raw.trim();
    let is_pd = s.contains("[PD]") || s.contains("[PD_PPS]") || s.contains("[PD_DRP]");
    (is_pd, s.to_string())
}

pub fn parse_cpu_model_name(cpuinfo: &str) -> Option<String> {
    for line in cpuinfo.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim() == "model name"
        {
            let name = v.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

pub fn parse_proc_input_controllers(raw: &str) -> Vec<InputControllerInfo> {
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let mut name = String::new();
        let mut bus = String::new();
        let mut vendor = String::new();
        let mut product = String::new();
        let mut handlers = String::new();
        let mut is_js = false;

        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("N: Name=") {
                name = rest.trim().trim_matches('"').to_string();
            } else if let Some(rest) = line.strip_prefix("I: ") {
                for tok in rest.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("Bus=") {
                        bus = v.to_string();
                    } else if let Some(v) = tok.strip_prefix("Vendor=") {
                        vendor = v.to_string();
                    } else if let Some(v) = tok.strip_prefix("Product=") {
                        product = v.to_string();
                    }
                }
            } else if let Some(rest) = line.strip_prefix("H: Handlers=") {
                handlers = rest.trim().to_string();
                if handlers.split_whitespace().any(|h| h.starts_with("js")) {
                    is_js = true;
                }
            }
        }

        if is_js && !name.is_empty() {
            out.push(InputControllerInfo {
                name,
                bus,
                vendor,
                product,
                handlers,
            });
        }
    }
    out
}

pub fn detect_handheld_hardware(tags: &[String]) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let product = read_trimmed(Path::new("/sys/class/dmi/id/product_name"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let board = read_trimmed(Path::new("/sys/class/dmi/id/board_name"))
        .unwrap_or_default()
        .to_ascii_lowercase();

    let dmi_match = product.contains("rog ally")
        || product.contains("rc71l")
        || product.contains("rc72l")
        || board.contains("rc71l")
        || board.contains("rc72l")
        || product.contains("legion go")
        || product.contains("steam deck")
        || product.contains("jupiter")
        || product.contains("galileo");

    if dmi_match {
        return true;
    }

    let has_asus_hw = Path::new("/sys/class/firmware-attributes/asus-armoury").exists()
        || Path::new("/sys/devices/platform/asus-nb-wmi").exists();
    let has_amd_hw = find_hwmon_by_names(&["amdgpu", "k10temp"]).is_some();
    let has_battery = find_battery_dir().is_some();
    let tagged_handheld = tags.iter().any(|t| t.eq_ignore_ascii_case("handheld"));

    (has_asus_hw && has_amd_hw && has_battery) || (tagged_handheld && has_amd_hw && has_battery)
}

pub fn detect_hardware_summary() -> (String, String, String, Vec<String>) {
    let cpu = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| parse_cpu_model_name(&s))
        .unwrap_or_else(|| hrpc_hal::arch_name().to_string());
    let product = read_trimmed(Path::new("/sys/class/dmi/id/product_name"));
    let board_raw = read_trimmed(Path::new("/sys/class/dmi/id/board_name"));
    let board = product
        .or(board_raw)
        .unwrap_or_else(|| format!("{} host", hrpc_hal::os_name()));
    let bios = read_trimmed(Path::new("/sys/class/dmi/id/bios_version")).unwrap_or_default();

    let mut gpus = Vec::new();
    if find_drm_amdgpu_device().is_some() {
        let gpu_label = if cpu.to_ascii_lowercase().contains("z1 extreme") {
            "AMD Radeon 780M (RDNA 3 APU)".to_string()
        } else {
            "AMD AMDGPU (DRM)".to_string()
        };
        gpus.push(gpu_label);
    }
    (cpu, board, bios, gpus)
}

pub fn find_hwmon_by_names(names: &[&str]) -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/hwmon").ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if let Some(name) = read_trimmed(&dir.join("name"))
            && names.iter().any(|n| name.eq_ignore_ascii_case(n))
        {
            return Some(dir);
        }
    }
    None
}

pub fn find_drm_amdgpu_device() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        if dev.join("gpu_busy_percent").exists() || dev.join("mem_info_vram_total").exists() {
            return Some(dev);
        }
    }
    None
}

pub fn find_battery_dir() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(ty) = read_trimmed(&p.join("type"))
            && ty.eq_ignore_ascii_case("Battery")
            && p.join("capacity").exists()
        {
            return Some(p);
        }
    }
    None
}

pub fn read_battery_snapshot() -> BatterySnapshot {
    let mut snap = BatterySnapshot::default();

    if let Some(bat) = find_battery_dir() {
        snap.present = true;
        snap.status = read_trimmed(&bat.join("status")).unwrap_or_else(|| "Unknown".into());
        snap.capacity_pct = read_u64(&bat.join("capacity")).map(|v| v.min(100) as u32);
        snap.power_w = read_trimmed(&bat.join("power_now"))
            .and_then(|s| parse_microwatts_to_w(&s))
            .or_else(|| {
                let curr = read_trimmed(&bat.join("current_now"))?.parse::<f64>().ok()?;
                let volt = read_trimmed(&bat.join("voltage_now"))?.parse::<f64>().ok()?;
                Some(((curr * volt) / 1_000_000_000_000.0) as f32)
            });
        snap.voltage_v = read_trimmed(&bat.join("voltage_now"))
            .and_then(|s| parse_microwatts_to_w(&s));
        snap.energy_wh = read_trimmed(&bat.join("energy_now"))
            .and_then(|s| parse_microwatts_to_w(&s));
        snap.energy_full_wh = read_trimmed(&bat.join("energy_full"))
            .and_then(|s| parse_microwatts_to_w(&s));
        snap.charge_limit_pct =
            read_u64(&bat.join("charge_control_end_threshold")).map(|v| v as u32);
    }

    if let Ok(entries) = fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let ty = read_trimmed(&p.join("type")).unwrap_or_default();
            let online = read_u64(&p.join("online")).unwrap_or(0) == 1;
            if ty.eq_ignore_ascii_case("Mains") && online {
                snap.ac_online = true;
            }
            if (name.starts_with("ucsi-source-psy") || ty.eq_ignore_ascii_case("USB")) && online {
                snap.ac_online = true;
                if let Some(raw_type) = read_trimmed(&p.join("usb_type")) {
                    let (is_pd, desc) = parse_ucsi_usb_type(&raw_type);
                    if is_pd {
                        snap.usb_pd_online = true;
                        snap.usb_pd_type = Some(desc);
                    }
                }
            }
        }
    }

    snap
}

pub fn read_sensors() -> HandheldSensorSnapshot {
    let mut snap = HandheldSensorSnapshot::default();

    if let Some(k10) = find_hwmon_by_names(&["k10temp", "zenpower"]) {
        snap.cpu_temp_c = read_trimmed(&k10.join("temp1_input")).and_then(|s| parse_millideg_to_c(&s));
    }

    if let Some(amd) = find_hwmon_by_names(&["amdgpu"]) {
        snap.gpu_temp_c = read_trimmed(&amd.join("temp1_input")).and_then(|s| parse_millideg_to_c(&s));
        snap.apu_ppt_w = read_trimmed(&amd.join("power1_average"))
            .and_then(|s| parse_microwatts_to_w(&s))
            .or_else(|| {
                read_trimmed(&amd.join("power1_input")).and_then(|s| parse_microwatts_to_w(&s))
            });
        snap.gpu_clock_mhz = read_u64(&amd.join("freq1_input")).map(|hz| (hz / 1_000_000) as u32);
    }

    if snap.cpu_temp_c.is_none() {
        snap.cpu_temp_c = snap.gpu_temp_c;
    }

    if let Some(drm) = find_drm_amdgpu_device() {
        snap.gpu_util_pct = read_u64(&drm.join("gpu_busy_percent")).map(|v| v.min(100) as u32);
        snap.vram_used_mb = read_u64(&drm.join("mem_info_vram_used")).map(|b| b / 1_048_576);
        snap.vram_total_mb = read_u64(&drm.join("mem_info_vram_total")).map(|b| b / 1_048_576);
    }

    if let Some(asus) = find_hwmon_by_names(&["asus"]) {
        let f1 = read_u64(&asus.join("fan1_input")).map(|v| v as u32);
        let f2 = read_u64(&asus.join("fan2_input")).map(|v| v as u32);
        snap.cpu_fan_rpm = f1;
        snap.gpu_fan_rpm = f2;
        if let Some(r) = f1 {
            snap.fan_rpms.push(r);
        }
        if let Some(r) = f2 {
            snap.fan_rpms.push(r);
        }
    }

    snap.battery = read_battery_snapshot();
    snap
}

fn scan_handheld_daemons(include_system_services: bool) -> Vec<String> {
    let mut owners = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return owners;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid_str = name.to_string_lossy();
        if !pid_str.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let comm_path = entry.path().join("comm");
        let Some(comm) = read_trimmed(&comm_path) else {
            continue;
        };
        let lower = comm.to_ascii_lowercase();
        let label = if lower == "hhd" || lower.starts_with("hhd-") {
            Some("hhd")
        } else if lower.contains("g-helper-allyx") {
            Some("g-helper-allyx")
        } else if include_system_services && lower == "powerstation" {
            Some("powerstation")
        } else if include_system_services && lower == "inputplumber" {
            Some("inputplumber")
        } else {
            None
        };
        if let Some(lbl) = label
            && !owners.iter().any(|o| o == lbl)
        {
            owners.push(lbl.to_string());
        }
    }
    owners.sort();
    owners
}

/// Returns conflicting user/daemon TDP & RGB managers (`hhd`, `g-helper-allyx`).
/// Bazzite's stock `powerstation`/`inputplumber` stay informational so HRPC takes
/// full ownership cleanly after `g-helper-allyx` is stopped.
pub fn detect_external_owners() -> Vec<String> {
    scan_handheld_daemons(false)
}

pub fn detect_system_handheld_services() -> Vec<String> {
    scan_handheld_daemons(true)
}

fn armoury_attr_dir(name: &str) -> PathBuf {
    PathBuf::from("/sys/class/firmware-attributes/asus-armoury/attributes").join(name)
}

fn read_armoury_u32(name: &str) -> (Option<u32>, Option<TdpBounds>) {
    let dir = armoury_attr_dir(name);
    let cur = read_i64(&dir.join("current_value")).map(|v| v.max(0) as u32);
    let min = read_i64(&dir.join("min_value")).map(|v| v.max(0) as u32);
    let max = read_i64(&dir.join("max_value")).map(|v| v.max(0) as u32);
    let bounds = match (min, max) {
        (Some(lo), Some(hi)) if hi >= lo => Some(TdpBounds { min: lo, max: hi }),
        _ => None,
    };
    (cur, bounds)
}

fn legacy_wmi_attr(name: &str) -> PathBuf {
    PathBuf::from("/sys/devices/platform/asus-nb-wmi").join(name)
}

pub fn read_tuning_state() -> TuningStateSnapshot {
    let (spl, spl_b) = read_armoury_u32("ppt_pl1_spl");
    let (sppt, sppt_b) = read_armoury_u32("ppt_pl2_sppt");
    let (fppt, fppt_b) = read_armoury_u32("ppt_pl3_fppt");

    let has_armoury = armoury_attr_dir("ppt_pl1_spl").exists();
    let has_wmi = legacy_wmi_attr("ppt_pl1_spl").exists();
    let backend = if has_armoury {
        "asus-armoury + amd-pstate-epp".to_string()
    } else if has_wmi {
        "asus-nb-wmi + amd-pstate-epp".to_string()
    } else {
        "platform_profile + cpufreq".to_string()
    };

    let ppt_spl_w = spl.or_else(|| read_u64(&legacy_wmi_attr("ppt_pl1_spl")).map(|v| v as u32));
    let ppt_sppt_w = sppt.or_else(|| read_u64(&legacy_wmi_attr("ppt_pl2_sppt")).map(|v| v as u32));
    let ppt_fppt_w = fppt.or_else(|| read_u64(&legacy_wmi_attr("ppt_fppt")).map(|v| v as u32));

    let platform_profile = read_trimmed(Path::new("/sys/firmware/acpi/platform_profile"));
    let platform_profile_choices =
        read_trimmed(Path::new("/sys/firmware/acpi/platform_profile_choices"))
            .map(|s| s.split_whitespace().map(|x| x.to_string()).collect())
            .unwrap_or_default();

    let epp_path = Path::new("/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference");
    let epp_choices_path =
        Path::new("/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_available_preferences");
    let epp = read_trimmed(epp_path);
    let epp_choices = read_trimmed(epp_choices_path)
        .map(|s| s.split_whitespace().map(|x| x.to_string()).collect())
        .unwrap_or_default();

    let charge_limit_pct = find_battery_dir()
        .and_then(|b| read_u64(&b.join("charge_control_end_threshold")))
        .map(|v| v as u32);

    let cpu_boost = read_cpu_boost();
    let custom_fans_enabled = read_custom_fans_enabled();
    let fan_curves_available = find_fan_curve_hwmon().is_some();
    let mcu_powersave = read_asus_bool("mcu_powersave");
    let boot_sound = read_asus_bool("boot_sound");
    let panel_overdrive = read_asus_bool("panel_od");
    let gpu_clock_range = read_gpu_clock_range().map(|(a, b, c, d)| [a, b, c, d]);
    let (cpu_scheduler, available_schedulers) = read_cpu_scheduler();

    let external_owners = detect_external_owners();
    let system_handheld_services = detect_system_handheld_services();
    let cooperating_mode = !external_owners.is_empty();

    TuningStateSnapshot {
        backend,
        platform_profile,
        platform_profile_choices,
        epp,
        epp_choices,
        ppt_spl_w,
        ppt_sppt_w,
        ppt_fppt_w,
        spl_bounds: spl_b,
        sppt_bounds: sppt_b,
        fppt_bounds: fppt_b,
        cpu_boost,
        custom_fans_enabled,
        fan_curves_available,
        charge_limit_pct,
        mcu_powersave,
        boot_sound,
        panel_overdrive,
        gpu_clock_range,
        cpu_scheduler,
        available_schedulers,
        external_owners,
        system_handheld_services,
        cooperating_mode,
    }
}

pub fn read_cpu_boost() -> Option<bool> {
    read_u64(Path::new("/sys/devices/system/cpu/cpufreq/boost")).map(|v| v != 0)
}

pub fn write_cpu_boost(enabled: bool) -> Result<(), String> {
    let p = Path::new("/sys/devices/system/cpu/cpufreq/boost");
    if !p.exists() {
        return Err("cpufreq/boost sysfs node not present".into());
    }
    fs::write(p, if enabled { "1\n" } else { "0\n" })
        .map_err(|e| format!("write cpufreq/boost: {e}"))
}

pub fn read_asus_bool(attr: &str) -> Option<bool> {
    let armoury = armoury_attr_dir(attr).join("current_value");
    if let Some(v) = read_u64(&armoury) {
        return Some(v != 0);
    }
    read_u64(&legacy_wmi_attr(attr)).map(|v| v != 0)
}

pub fn write_asus_bool(attr: &str, enabled: bool) -> Result<(), String> {
    let val = if enabled { "1\n" } else { "0\n" };
    let armoury = armoury_attr_dir(attr).join("current_value");
    if armoury.exists() && fs::write(&armoury, val).is_ok() {
        return Ok(());
    }
    let legacy = legacy_wmi_attr(attr);
    if !legacy.exists() {
        return Err(format!("ASUS attribute '{attr}' not present"));
    }
    fs::write(&legacy, val).map_err(|e| format!("write {attr}: {e}"))
}

pub fn find_fan_curve_hwmon() -> Option<PathBuf> {
    find_hwmon_by_names(&["asus_custom_fan_curve"])
}

pub fn read_custom_fans_enabled() -> Option<bool> {
    let dir = find_fan_curve_hwmon()?;
    let p1 = read_u64(&dir.join("pwm1_enable"));
    let p2 = read_u64(&dir.join("pwm2_enable"));
    Some(p1 == Some(1) || p2 == Some(1))
}

pub fn pct_to_pwm_u8(pct: u8) -> u8 {
    (((pct.min(100) as f32) * 2.55).round() as u32).min(255) as u8
}

pub fn write_fan_curve(fan_idx: u8, curve: &FanCurve8, enable: bool) -> Result<(), String> {
    if fan_idx != 1 && fan_idx != 2 {
        return Err("fan_idx must be 1 or 2".into());
    }
    let dir = find_fan_curve_hwmon()
        .ok_or_else(|| "asus_custom_fan_curve hwmon not found".to_string())?;
    let mut prev_temp = 0u8;
    for i in 0..8 {
        let pt = i + 1;
        let t = curve.temps[i].clamp(prev_temp, 110);
        prev_temp = t;
        let pwm = pct_to_pwm_u8(curve.speeds[i]);
        let tp = dir.join(format!("pwm{fan_idx}_auto_point{pt}_temp"));
        let sp = dir.join(format!("pwm{fan_idx}_auto_point{pt}_pwm"));
        fs::write(&tp, format!("{t}\n"))
            .map_err(|e| format!("write {}: {e}", tp.display()))?;
        fs::write(&sp, format!("{pwm}\n"))
            .map_err(|e| format!("write {}: {e}", sp.display()))?;
    }
    let en_path = dir.join(format!("pwm{fan_idx}_enable"));
    fs::write(&en_path, if enable { "1\n" } else { "2\n" })
        .map_err(|e| format!("write {}: {e}", en_path.display()))
}

pub fn restore_factory_fans() -> Result<(), String> {
    let dir = find_fan_curve_hwmon()
        .ok_or_else(|| "asus_custom_fan_curve hwmon not found".to_string())?;
    for fan_idx in [1u8, 2u8] {
        let en_path = dir.join(format!("pwm{fan_idx}_enable"));
        if en_path.exists() {
            fs::write(&en_path, "2\n")
                .map_err(|e| format!("restore {}: {e}", en_path.display()))?;
        }
    }
    Ok(())
}

pub fn parse_od_sclk_range(raw: &str) -> Option<(u32, u32, u32, u32)> {
    let mut cur_min = None;
    let mut cur_max = None;
    let mut range_min = None;
    let mut range_max = None;
    let mut section = "";

    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("OD_SCLK:") {
            section = "sclk";
            continue;
        }
        if t.starts_with("OD_RANGE:") {
            section = "range";
            continue;
        }
        let parse_mhz = |s: &str| -> Option<u32> {
            let digits: String = s
                .trim_end_matches(|c: char| !c.is_ascii_digit())
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            digits.parse::<u32>().ok()
        };
        if section == "sclk" {
            if let Some(rest) = t.strip_prefix("0:") {
                cur_min = parse_mhz(rest);
            } else if let Some(rest) = t.strip_prefix("1:") {
                cur_max = parse_mhz(rest);
            }
        } else if section == "range"
            && let Some(rest) = t.strip_prefix("SCLK:")
        {
            let toks: Vec<&str> = rest.split_whitespace().collect();
            if toks.len() >= 2 {
                range_min = parse_mhz(toks[0]);
                range_max = parse_mhz(toks[1]);
            }
        }
    }

    Some((cur_min?, cur_max?, range_min?, range_max?))
}

pub fn read_gpu_clock_range() -> Option<(u32, u32, u32, u32)> {
    let drm = find_drm_amdgpu_device()?;
    let raw = fs::read_to_string(drm.join("pp_od_clk_voltage")).ok()?;
    parse_od_sclk_range(&raw)
}

pub fn write_gpu_clock(manual: bool, mhz: u32) -> Result<String, String> {
    let drm = find_drm_amdgpu_device()
        .ok_or_else(|| "amdgpu DRM device not found".to_string())?;
    let level_path = drm.join("power_dpm_force_performance_level");
    let od_path = drm.join("pp_od_clk_voltage");
    if !manual {
        if od_path.exists() {
            let _ = fs::write(&od_path, "r\n");
            let _ = fs::write(&od_path, "c\n");
        }
        fs::write(&level_path, "auto\n")
            .map_err(|e| format!("write power_dpm_force_performance_level=auto: {e}"))?;
        return Ok("auto".into());
    }
    let (_, _, rmin, rmax) = read_gpu_clock_range().unwrap_or((800, 2700, 800, 2700));
    let target = mhz.clamp(rmin, rmax);
    fs::write(&level_path, "manual\n")
        .map_err(|e| format!("write power_dpm_force_performance_level=manual: {e}"))?;
    fs::write(&od_path, format!("s 0 {target}\n"))
        .map_err(|e| format!("write od s0={target}: {e}"))?;
    fs::write(&od_path, format!("s 1 {target}\n"))
        .map_err(|e| format!("write od s1={target}: {e}"))?;
    fs::write(&od_path, "c\n").map_err(|e| format!("commit od: {e}"))?;
    Ok(format!("manual@{target}MHz"))
}

pub fn parse_scxctl_get(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() || t.to_ascii_lowercase().contains("no scx") {
        return "default".into();
    }
    for tok in t.split_whitespace() {
        let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        if clean.starts_with("scx_") {
            return clean.trim_start_matches("scx_").to_string();
        }
    }
    if let Some((_, tail)) = t.split_once("running") {
        let first = tail
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        if !first.is_empty() {
            return first.to_string();
        }
    }
    "default".into()
}

pub fn parse_scxctl_list(raw: &str) -> Vec<String> {
    let Some(start) = raw.find('[') else {
        return Vec::new();
    };
    let Some(end) = raw[start..].find(']') else {
        return Vec::new();
    };
    raw[start + 1..start + end]
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn read_cpu_scheduler() -> (String, Vec<String>) {
    let current = Command::new("scxctl")
        .arg("get")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_scxctl_get(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_else(|| "default".into());
    let list = Command::new("scxctl")
        .arg("list")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_scxctl_list(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    (current, list)
}

pub fn set_cpu_scheduler(sched: &str) -> Result<String, String> {
    let s = sched.trim().to_ascii_lowercase();
    if s.is_empty() || s == "default" || s == "none" || s == "stop" {
        let out = Command::new("scxctl")
            .arg("stop")
            .output()
            .map_err(|e| format!("scxctl stop: {e}"))?;
        if out.status.success() {
            return Ok("default".into());
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let clean = s.strip_prefix("scx_").unwrap_or(&s);
    let out = Command::new("scxctl")
        .args(["start", "--sched", clean])
        .output()
        .map_err(|e| format!("scxctl start: {e}"))?;
    if out.status.success() {
        Ok(clean.to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let msg = if err.is_empty() {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        } else {
            err
        };
        Err(format!("scxctl start --sched {clean}: {msg}"))
    }
}

pub fn joystick_rgb_dir() -> PathBuf {
    PathBuf::from("/sys/class/leds/ally:rgb:joystick_rings")
}

pub fn has_joystick_rgb() -> bool {
    joystick_rgb_dir().join("multi_intensity").exists()
}

pub fn pack_rgb_u32(rgb: [u8; 3]) -> u32 {
    ((rgb[0] as u32) << 16) | ((rgb[1] as u32) << 8) | (rgb[2] as u32)
}

pub fn write_joystick_rgb(
    brightness_pct: u8,
    zones_rgb: [[u8; 3]; 4],
    sleep_anim: Option<bool>,
) -> Result<(), String> {
    let dir = joystick_rgb_dir();
    if !dir.exists() {
        return Err("ally:rgb:joystick_rings LED device not present".into());
    }
    let max_b = read_u64(&dir.join("max_brightness")).unwrap_or(255).min(255) as f32;
    let b_val = ((brightness_pct.min(100) as f32 / 100.0) * max_b).round() as u32;
    let packed = format!(
        "{} {} {} {}\n",
        pack_rgb_u32(zones_rgb[0]),
        pack_rgb_u32(zones_rgb[1]),
        pack_rgb_u32(zones_rgb[2]),
        pack_rgb_u32(zones_rgb[3]),
    );
    fs::write(dir.join("multi_intensity"), packed)
        .map_err(|e| format!("write multi_intensity: {e}"))?;
    fs::write(dir.join("brightness"), format!("{b_val}\n"))
        .map_err(|e| format!("write brightness: {e}"))?;
    if let Some(sa) = sleep_anim {
        let sa_path = dir.join("sleep_animation");
        if sa_path.exists() {
            let _ = fs::write(sa_path, if sa { "1\n" } else { "0\n" });
        }
    }
    Ok(())
}

fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ch.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_kscreen_doctor_output(raw: &str) -> Option<DisplayInfo> {
    let cleaned = strip_ansi(raw);
    let mut outputs: Vec<DisplayInfo> = Vec::new();
    let mut cur: Option<DisplayInfo> = None;

    for line in cleaned.lines() {
        let clean = line.trim();
        if let Some(rest) = clean.strip_prefix("Output:") {
            if let Some(prev) = cur.take() {
                outputs.push(prev);
            }
            let toks: Vec<&str> = rest.split_whitespace().collect();
            let name = toks.get(1).copied().unwrap_or("eDP-1").to_string();
            cur = Some(DisplayInfo {
                output: name,
                width: 0,
                height: 0,
                current_hz: 0,
                max_hz: 0,
                vrr_mode: "never".into(),
                available_hz: Vec::new(),
            });
            continue;
        }
        let Some(info) = cur.as_mut() else {
            continue;
        };
        if let Some(rest) = clean.strip_prefix("Modes:") {
            for tok in rest.split_whitespace() {
                let Some((_, mode_part)) = tok.split_once(':') else {
                    continue;
                };
                let is_current = mode_part.contains('*');
                let stripped = mode_part.trim_end_matches(|c: char| c == '*' || c == '!');
                let Some((res, hz_str)) = stripped.split_once('@') else {
                    continue;
                };
                let Some((w_s, h_s)) = res.split_once('x') else {
                    continue;
                };
                let (Ok(w), Ok(h), Ok(hz_f)) = (
                    w_s.parse::<u32>(),
                    h_s.parse::<u32>(),
                    hz_str.parse::<f32>(),
                ) else {
                    continue;
                };
                let hz = hz_f.round() as u32;
                if is_current {
                    info.width = w;
                    info.height = h;
                    info.current_hz = hz;
                }
                if w == info.width && h == info.height || info.width == 0 {
                    if !info.available_hz.contains(&hz) {
                        info.available_hz.push(hz);
                    }
                    if hz > info.max_hz {
                        info.max_hz = hz;
                    }
                }
            }
        } else if let Some(rest) = clean.strip_prefix("Vrr:") {
            info.vrr_mode = rest.trim().to_ascii_lowercase();
        }
    }
    if let Some(prev) = cur.take() {
        outputs.push(prev);
    }

    // Recompute max_hz / available_hz for current resolution if Modes preceded current marker.
    if let Some(mut chosen) = outputs
        .iter()
        .find(|o| o.output.starts_with("eDP"))
        .cloned()
        .or_else(|| outputs.into_iter().next())
    {
        chosen.available_hz.sort_unstable();
        if chosen.max_hz == 0 {
            chosen.max_hz = chosen.current_hz;
        }
        Some(chosen)
    } else {
        None
    }
}

fn detect_wayland_display() -> Option<String> {
    if let Some(wd) = std::env::var_os("WAYLAND_DISPLAY") {
        let s = wd.to_string_lossy().into_owned();
        if !s.is_empty() {
            return Some(s);
        }
    }
    let rt = hrpc_hal::runtime_dir();
    let mut entries: Vec<String> = fs::read_dir(&rt)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("wayland-") && !name.ends_with(".lock") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    entries.sort();
    entries.into_iter().next()
}

fn kscreen_doctor_cmd() -> Command {
    let mut cmd = Command::new("kscreen-doctor");
    if let Some(wd) = detect_wayland_display() {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        cmd.env("XDG_RUNTIME_DIR", hrpc_hal::runtime_dir());
    }
    cmd
}

pub fn read_primary_display() -> Option<DisplayInfo> {
    let out = kscreen_doctor_cmd().arg("-o").output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_kscreen_doctor_output(&String::from_utf8_lossy(&out.stdout))
}

pub fn set_display_hz(output: &str, width: u32, height: u32, hz: u32) -> Result<String, String> {
    let arg = format!("output.{output}.mode.{width}x{height}@{hz}");
    let out = kscreen_doctor_cmd()
        .arg(&arg)
        .output()
        .map_err(|e| format!("kscreen-doctor: {e}"))?;
    if out.status.success() {
        Ok(format!("{width}x{height}@{hz}Hz"))
    } else {
        Err(format!(
            "kscreen-doctor {arg}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

pub fn set_display_vrr(output: &str, vrr: &str) -> Result<String, String> {
    let mode = match vrr.trim().to_ascii_lowercase().as_str() {
        "always" => "always",
        "never" | "off" => "never",
        _ => "automatic",
    };
    let arg = format!("output.{output}.vrr.{mode}");
    let out = kscreen_doctor_cmd()
        .arg(&arg)
        .output()
        .map_err(|e| format!("kscreen-doctor: {e}"))?;
    if out.status.success() {
        Ok(mode.to_string())
    } else {
        Err(format!(
            "kscreen-doctor {arg}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

pub fn is_external_display_connected() -> (bool, Vec<String>) {
    let mut connected = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return (false, connected);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.contains('-') || name.contains("eDP-") || name.contains("Writeback-") {
            continue;
        }
        if let Some(st) = read_trimmed(&entry.path().join("status"))
            && st.eq_ignore_ascii_case("connected")
        {
            connected.push(name);
        }
    }
    connected.sort();
    (!connected.is_empty(), connected)
}

pub fn is_gamescope_session() -> bool {
    if std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
        || std::env::var_os("STEAM_GAMEPADUI").is_some()
    {
        return true;
    }
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        if let Some(comm) = read_trimmed(&entry.path().join("comm")) {
            let l = comm.to_ascii_lowercase();
            if l == "gamescope-session" || l == "gamescope-wl" {
                return true;
            }
        }
    }
    false
}

pub fn switch_session_to_desktop(session: &str) -> Result<String, String> {
    let sess = if session.trim().is_empty() {
        "plasma.desktop"
    } else {
        session.trim()
    };
    if let Ok(out) = Command::new("steamosctl")
        .args(["switch-to-desktop-mode", sess])
        .output()
        && out.status.success()
    {
        return Ok(format!("switched to {sess} via steamosctl"));
    }
    let out = Command::new("steamos-session-select")
        .arg("plasma")
        .output()
        .map_err(|e| format!("steamos-session-select: {e}"))?;
    if out.status.success() {
        Ok("switched to plasma via steamos-session-select".into())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn switch_session_to_gamemode() -> Result<String, String> {
    if let Ok(out) = Command::new("steamosctl")
        .arg("switch-to-game-mode")
        .output()
        && out.status.success()
    {
        return Ok("switched to gamescope via steamosctl".into());
    }
    let out = Command::new("steamos-session-select")
        .arg("gamescope")
        .output()
        .map_err(|e| format!("steamos-session-select: {e}"))?;
    if out.status.success() {
        Ok("switched to gamescope via steamos-session-select".into())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn parse_bluetoothctl_devices(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let Some(rest) = line.trim().strip_prefix("Device ") else {
            continue;
        };
        let Some((mac, name)) = rest.split_once(' ') else {
            continue;
        };
        if mac.contains(':') && !name.trim().is_empty() {
            out.push((mac.trim().to_string(), name.trim().to_string()));
        }
    }
    out
}

pub fn list_bluetooth_connected() -> Vec<(String, String)> {
    Command::new("bluetoothctl")
        .args(["devices", "Connected"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_bluetoothctl_devices(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

pub fn disconnect_bluetooth(mac: &str) -> Result<String, String> {
    let clean = mac.trim();
    if clean.is_empty() || !clean.contains(':') {
        return Err("invalid bluetooth MAC address".into());
    }
    let out = Command::new("bluetoothctl")
        .args(["disconnect", clean])
        .output()
        .map_err(|e| format!("bluetoothctl disconnect: {e}"))?;
    if out.status.success() {
        Ok(format!("disconnected {clean}"))
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn write_platform_profile(profile: &str) -> Result<(), String> {
    let p = Path::new("/sys/firmware/acpi/platform_profile");
    if !p.exists() {
        return Err("platform_profile sysfs node not present".into());
    }
    fs::write(p, format!("{profile}\n")).map_err(|e| format!("write platform_profile '{profile}': {e}"))
}

pub fn write_epp(epp: &str) -> Result<usize, String> {
    let cpu_root = Path::new("/sys/devices/system/cpu");
    let entries = fs::read_dir(cpu_root).map_err(|e| format!("read cpufreq dir: {e}"))?;
    let mut updated = 0usize;
    let mut last_err = None;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cpu") || !name[3..].chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let target = entry.path().join("cpufreq/energy_performance_preference");
        if target.exists() {
            match fs::write(&target, format!("{epp}\n")) {
                Ok(()) => updated += 1,
                Err(e) => last_err = Some(format!("{}: {e}", target.display())),
            }
        }
    }

    if updated > 0 {
        Ok(updated)
    } else {
        Err(last_err.unwrap_or_else(|| "no writable amd_pstate EPP nodes found".into()))
    }
}

fn write_ppt_attr(armoury_name: &str, legacy_name: &str, watts: u32) -> Result<u32, String> {
    let armoury = armoury_attr_dir(armoury_name);
    let (applied, target_path) = if armoury.join("current_value").exists() {
        let (_, bounds) = read_armoury_u32(armoury_name);
        let clamped = if let Some(b) = bounds {
            watts.clamp(b.min, b.max)
        } else {
            watts
        };
        (clamped, armoury.join("current_value"))
    } else {
        let legacy = legacy_wmi_attr(legacy_name);
        if !legacy.exists() {
            return Err(format!("PPT attribute '{armoury_name}' not available"));
        }
        (watts, legacy)
    };
    fs::write(&target_path, format!("{applied}\n"))
        .map_err(|e| format!("write {}={applied}: {e}", target_path.display()))?;
    Ok(applied)
}

pub fn write_tdp(
    spl_w: Option<u32>,
    sppt_w: Option<u32>,
    fppt_w: Option<u32>,
) -> Result<(Option<u32>, Option<u32>, Option<u32>), String> {
    let out_spl = match spl_w {
        Some(w) => Some(write_ppt_attr("ppt_pl1_spl", "ppt_pl1_spl", w)?),
        None => None,
    };
    let out_sppt = match sppt_w {
        Some(w) => Some(write_ppt_attr("ppt_pl2_sppt", "ppt_pl2_sppt", w)?),
        None => None,
    };
    let out_fppt = match fppt_w {
        Some(w) => Some(write_ppt_attr("ppt_pl3_fppt", "ppt_fppt", w)?),
        None => None,
    };
    Ok((out_spl, out_sppt, out_fppt))
}

/// Applies firmware PPT limits and, when `smu_unlock` is enabled and requested watts
/// exceed firmware caps, attempts non-interactive `ryzenadj` SMU override without blocking.
pub fn write_tdp_with_smu(
    spl_w: Option<u32>,
    sppt_w: Option<u32>,
    fppt_w: Option<u32>,
    smu_unlock: bool,
) -> Result<(Option<u32>, Option<u32>, Option<u32>, Option<String>), String> {
    let (a, b, c) = write_tdp(spl_w, sppt_w, fppt_w)?;
    let exceeded = (spl_w.is_some() && spl_w != a)
        || (sppt_w.is_some() && sppt_w != b)
        || (fppt_w.is_some() && fppt_w != c);
    if !smu_unlock || !exceeded {
        return Ok((a, b, c, None));
    }
    let Some(ryzenadj) = ["/usr/bin/ryzenadj", "/usr/local/bin/ryzenadj"]
        .into_iter()
        .find(|p| Path::new(p).exists())
    else {
        return Ok((a, b, c, Some("ryzenadj not installed; capped at firmware limits".into())));
    };
    let stapm = spl_w.or(a).unwrap_or(25).clamp(5, 54) * 1000;
    let slow = sppt_w.or(b).unwrap_or(30).clamp(5, 54) * 1000;
    let fast = fppt_w.or(c).unwrap_or(35).clamp(5, 54) * 1000;

    let mut cmd = if hrpc_hal::is_elevated() {
        let mut cm = Command::new(ryzenadj);
        cm.arg(format!("--stapm-limit={stapm}"))
            .arg(format!("--slow-limit={slow}"))
            .arg(format!("--fast-limit={fast}"));
        cm
    } else {
        // Non-interactive polkit/sudo probe only (never blocks on a TTY prompt).
        let mut cm = Command::new("sudo");
        cm.args(["-n", ryzenadj])
            .arg(format!("--stapm-limit={stapm}"))
            .arg(format!("--slow-limit={slow}"))
            .arg(format!("--fast-limit={fast}"));
        cm
    };
    match cmd.output() {
        Ok(out) if out.status.success() => Ok((
            spl_w.or(a),
            sppt_w.or(b),
            fppt_w.or(c),
            Some(format!("SMU ryzenadj applied ({}/{}W/{}W)", stapm / 1000, slow / 1000, fast / 1000)),
        )),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Ok((
                a,
                b,
                c,
                Some(format!(
                    "SMU unlock skipped (needs polkit/NOPASSWD for ryzenadj); firmware limits active ({err})"
                )),
            ))
        }
        Err(e) => Ok((a, b, c, Some(format!("SMU unlock skipped: {e}")))),
    }
}

pub fn write_charge_limit(percent: u32) -> Result<u32, String> {
    let bat = find_battery_dir().ok_or_else(|| "no battery power_supply found".to_string())?;
    let target = bat.join("charge_control_end_threshold");
    if !target.exists() {
        return Err("charge_control_end_threshold not available".into());
    }
    let val = if percent == 0 { 0 } else { percent.clamp(40, 100) };
    fs::write(&target, format!("{val}\n"))
        .map_err(|e| format!("write charge_control_end_threshold={val}: {e}"))?;
    Ok(val)
}

pub fn list_input_controllers() -> Vec<InputControllerInfo> {
    fs::read_to_string("/proc/bus/input/devices")
        .ok()
        .map(|raw| parse_proc_input_controllers(&raw))
        .unwrap_or_default()
}

/// Checks whether a candidate save directory is safe to redirect with a POSIX symlink.
pub fn evaluate_save_redirect(
    path: &str,
    runtime: &str,
    app_id: Option<&str>,
    home_dir: &Path,
    xdg_data_home: Option<&Path>,
    steam_compat_mounts: Option<&str>,
) -> SaveRedirectCheck {
    let candidate = PathBuf::from(path.trim());
    let rt = runtime.trim().to_ascii_lowercase();
    if path.trim().is_empty() {
        return SaveRedirectCheck {
            path: path.to_string(),
            runtime: rt,
            allowed: false,
            recommended_mode: "copy_only".into(),
            reason: "empty path".into(),
        };
    }

    let mut protected: Vec<PathBuf> = vec![
        home_dir.to_path_buf(),
        home_dir.join("Documents"),
        home_dir.join("Downloads"),
        home_dir.join(".config"),
        home_dir.join(".local"),
        home_dir.join(".local/share"),
        home_dir.join(".var"),
        home_dir.join(".var/app"),
    ];
    if let Some(xdg) = xdg_data_home {
        protected.push(xdg.to_path_buf());
    }

    if protected.iter().any(|p| p == &candidate) {
        return SaveRedirectCheck {
            path: path.to_string(),
            runtime: rt,
            allowed: false,
            recommended_mode: "copy_only".into(),
            reason: "protected shared root directory (redirect leaf title folders only)".into(),
        };
    }

    if rt == "flatpak" {
        let app_ok = app_id
            .map(|id| !id.trim().is_empty())
            .unwrap_or(false)
            && candidate.to_string_lossy().contains(".var/app/");
        return if app_ok {
            SaveRedirectCheck {
                path: path.to_string(),
                runtime: rt,
                allowed: true,
                recommended_mode: "copy_only".into(),
                reason: "Flatpak sandbox may block external symlink targets unless granted via filesystem override; defaulting to copy_only".into(),
            }
        } else {
            SaveRedirectCheck {
                path: path.to_string(),
                runtime: rt,
                allowed: true,
                recommended_mode: "copy_only".into(),
                reason: "Flatpak sandbox visibility unverified; falling back to copy_only".into(),
            }
        };
    }

    if rt == "steam_proton" || rt == "proton" {
        let mounts_str = steam_compat_mounts.unwrap_or("");
        let has_mount_visibility = !mounts_str.trim().is_empty()
            && mounts_str
                .split(':')
                .filter(|m| !m.is_empty())
                .any(|m| candidate.starts_with(m));
        if has_mount_visibility {
            return SaveRedirectCheck {
                path: path.to_string(),
                runtime: rt,
                allowed: true,
                recommended_mode: "symlink".into(),
                reason: "path is exposed inside STEAM_COMPAT_MOUNTS Pressure-Vessel sandbox".into(),
            };
        }
        return SaveRedirectCheck {
            path: path.to_string(),
            runtime: rt,
            allowed: true,
            recommended_mode: "copy_only".into(),
            reason: "STEAM_COMPAT_MOUNTS does not expose symlink target; falling back to copy_only".into(),
        };
    }

    SaveRedirectCheck {
        path: path.to_string(),
        runtime: if rt.is_empty() { "native".into() } else { rt },
        allowed: true,
        recommended_mode: "symlink".into(),
        reason: "native leaf save directory".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_hwmon_units() {
        assert!((parse_microwatts_to_w("19750000").unwrap() - 19.75).abs() < 0.01);
        assert!((parse_millideg_to_c("68500").unwrap() - 68.5).abs() < 0.01);
        assert!(parse_microwatts_to_w("-100").is_none());
    }

    #[test]
    fn detects_usb_c_pd_type() {
        let (pd, label) = parse_ucsi_usb_type("C [PD] PD_PPS");
        assert!(pd);
        assert_eq!(label, "C [PD] PD_PPS");
        let (not_pd, _) = parse_ucsi_usb_type("[C] PD PD_PPS");
        assert!(!not_pd);
    }

    #[test]
    fn parses_proc_input_controllers() {
        let sample = r#"I: Bus=0003 Vendor=0b05 Product=1b4c Version=0111
N: Name="Microsoft X-Box 360 pad"
H: Handlers=event12 js0

I: Bus=0019 Vendor=0000 Product=0001 Version=0000
N: Name="Power Button"
H: Handlers=kbd event0
"#;
        let devs = parse_proc_input_controllers(sample);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].name, "Microsoft X-Box 360 pad");
        assert_eq!(devs[0].vendor, "0b05");
        assert_eq!(devs[0].product, "1b4c");
    }

    #[test]
    fn save_redirect_rejects_protected_roots_and_checks_sandboxes() {
        let home = Path::new("/var/home/user");
        let xdg = Path::new("/var/home/user/.local/share");

        let denied = evaluate_save_redirect(
            "/var/home/user/.local/share",
            "native",
            None,
            home,
            Some(xdg),
            None,
        );
        assert!(!denied.allowed);
        assert_eq!(denied.recommended_mode, "copy_only");

        let docs = evaluate_save_redirect(
            "/var/home/user/Documents",
            "native",
            None,
            home,
            Some(xdg),
            None,
        );
        assert!(!docs.allowed);

        let proton_unmounted = evaluate_save_redirect(
            "/var/home/user/.local/share/Steam/steamapps/compatdata/12345/pfx/drive_c/users/steamuser/AppData/Roaming/GameA",
            "steam_proton",
            None,
            home,
            Some(xdg),
            Some(""),
        );
        assert!(proton_unmounted.allowed);
        assert_eq!(proton_unmounted.recommended_mode, "copy_only");

        let proton_mounted = evaluate_save_redirect(
            "/var/home/user/Games/Saves/GameA",
            "steam_proton",
            None,
            home,
            Some(xdg),
            Some("/var/home/user/Games/Saves:/mnt/other"),
        );
        assert!(proton_mounted.allowed);
        assert_eq!(proton_mounted.recommended_mode, "symlink");

        let flatpak = evaluate_save_redirect(
            "/var/home/user/.var/app/org.retroarch.RetroArch/config/retroarch/saves",
            "flatpak",
            Some("org.retroarch.RetroArch"),
            home,
            Some(xdg),
            None,
        );
        assert!(flatpak.allowed);
        assert_eq!(flatpak.recommended_mode, "copy_only");
    }

    #[test]
    fn parses_kscreen_scx_od_and_bluetooth_outputs() {
        let kscreen = "\x1b[01;32mOutput: \x1b[0;0m1 eDP-1 b89546f1-5f33-42c8-b0bb-d9e4698cb4e3\n\t\x1b[01;32mModes:  \x1b[0;0m1:1920x1080@120.00*!  2:1920x1080@60.00  3:1280x720@60.00\n\t\x1b[01;33mVrr:\x1b[0;0m Never\n";
        let info = parse_kscreen_doctor_output(kscreen).unwrap();
        assert_eq!(info.output, "eDP-1");
        assert_eq!((info.width, info.height), (1920, 1080));
        assert_eq!(info.current_hz, 120);
        assert_eq!(info.max_hz, 120);
        assert_eq!(info.vrr_mode, "never");
        assert_eq!(info.available_hz, vec![60, 120]);

        assert_eq!(parse_scxctl_get("no scx scheduler running"), "default");
        assert_eq!(parse_scxctl_get("running scx_lavd in gaming mode"), "lavd");
        let list = parse_scxctl_list(r#"supported schedulers: ["bpfland", "lavd", "rusty"]"#);
        assert_eq!(list, vec!["bpfland", "lavd", "rusty"]);

        let od = "OD_SCLK:\n0:        800Mhz\n1:       2700Mhz\nOD_RANGE:\nSCLK:     800Mhz       2700Mhz\n";
        assert_eq!(parse_od_sclk_range(od), Some((800, 2700, 800, 2700)));

        let bt = "Device AA:BB:CC:DD:EE:FF DualSense Wireless Controller\n";
        assert_eq!(
            parse_bluetoothctl_devices(bt),
            vec![("AA:BB:CC:DD:EE:FF".into(), "DualSense Wireless Controller".into())]
        );

        assert_eq!(pack_rgb_u32([0x38, 0xBD, 0xF8]), 0x38BDF8);
        assert_eq!(pct_to_pwm_u8(100), 255);
        assert_eq!(pct_to_pwm_u8(0), 0);
    }
}
