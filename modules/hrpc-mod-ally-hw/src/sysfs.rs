//! Linux sysfs, hwmon, DRM, power_supply, firmware-attributes, and save-sandbox helpers
//! for AMD/ASUS handhelds (e.g. ROG Ally X on Bazzite / SteamOS).

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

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
    pub charge_limit_pct: Option<u32>,
    pub external_owners: Vec<String>,
    pub cooperating_mode: bool,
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

pub fn detect_external_owners() -> Vec<String> {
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
        } else if lower == "powerstation" {
            Some("powerstation")
        } else if lower.contains("g-helper-allyx") || lower == "g-helper-allyx" {
            Some("g-helper-allyx")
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

    let external_owners = detect_external_owners();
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
        charge_limit_pct,
        external_owners,
        cooperating_mode,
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
}
