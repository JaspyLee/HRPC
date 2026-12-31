//! Generic Linux indirect thermal-envelope control (RAPL PL1/PL2, TCC Offset, `intel_pstate`),
//! guarded BIOS max-fan override (`firmware-attributes/*/FanCtrlOvrd`), and guarded opt-in
//! experimental `dell_smm` PWM diagnostic probe with mandatory auto-revert safety interlocks.

use hrpc_core::HrpcConfig;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

const SMM_HIGH_TEMP_REVERT_C: f32 = 82.0;
const SMM_PROBE_MAX_START_TEMP_C: f32 = 70.0;
const SMM_ZERO_PWM_MAX_TEMP_C: f32 = 60.0;
const SMM_DISCRETE_PWMS: [u8; 3] = [0, 128, 255];

#[derive(Debug, Clone, Copy)]
pub struct ThermalControlConfig {
    pub apply_thermal_envelope: bool,
    pub allow_bios_fan_override: bool,
    pub experimental_smm_fan: bool,
}

impl Default for ThermalControlConfig {
    fn default() -> Self {
        Self {
            apply_thermal_envelope: true,
            allow_bios_fan_override: false,
            experimental_smm_fan: false,
        }
    }
}

impl ThermalControlConfig {
    pub fn from_hrpc_config(cfg: &HrpcConfig) -> Self {
        Self {
            apply_thermal_envelope: cfg
                .module_bool("tuning", "apply_thermal_envelope")
                .unwrap_or(true),
            allow_bios_fan_override: cfg
                .module_bool("tuning", "allow_bios_fan_override")
                .unwrap_or(false),
            experimental_smm_fan: cfg
                .module_bool("tuning", "experimental_smm_fan")
                .unwrap_or(false),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ThermalEnvelopePatch {
    pub pl1_watts: Option<u32>,
    pub pl2_watts: Option<u32>,
    pub tcc_max_temp_c: Option<u32>,
    pub no_turbo: Option<bool>,
    pub max_perf_pct: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct ThermalApplyReport {
    pub applied: Vec<String>,
    pub skipped: Vec<String>,
}

struct RaplPaths {
    dir: PathBuf,
    pl1_uw: PathBuf,
    pl2_uw: Option<PathBuf>,
    energy_uj: Option<PathBuf>,
    max_pl1_w: u32,
    max_pl2_w: u32,
}

struct TccPaths {
    cur_state: PathBuf,
    max_state: u32,
    tjmax_c: u32,
}

struct PstatePaths {
    no_turbo: PathBuf,
    max_perf_pct: PathBuf,
    min_perf_pct: u32,
    hwp_dynamic_boost: Option<PathBuf>,
}

struct BiosFanOverridePaths {
    driver: String,
    current_value: PathBuf,
    default_value: Option<String>,
    possible_values: Vec<String>,
}

struct SmmFanPaths {
    pwm_enable: PathBuf,
    pwm: PathBuf,
    fan_input: Option<PathBuf>,
    fan_max: Option<PathBuf>,
}

pub struct LinuxThermalControl {
    cfg: ThermalControlConfig,
    rapl: Option<RaplPaths>,
    tcc: Option<TccPaths>,
    pstate: Option<PstatePaths>,
    bios_override: Option<BiosFanOverridePaths>,
    smm: Option<SmmFanPaths>,
    smm_manual_active: AtomicBool,
}

impl Drop for LinuxThermalControl {
    fn drop(&mut self) {
        self.revert_experimental_smm_to_auto();
    }
}

impl LinuxThermalControl {
    pub fn detect(cfg: ThermalControlConfig) -> Self {
        Self {
            cfg,
            rapl: detect_rapl(),
            tcc: detect_tcc_offset(),
            pstate: detect_intel_pstate(),
            bios_override: detect_bios_fan_override(),
            smm: detect_dell_smm(),
            smm_manual_active: AtomicBool::new(false),
        }
    }

    pub fn apply_on_mode_change(&self) -> bool {
        self.cfg.apply_thermal_envelope
    }

    pub fn capabilities(&self) -> Vec<String> {
        let mut caps = Vec::new();
        if self.rapl.is_some() || self.tcc.is_some() || self.pstate.is_some() {
            caps.push("thermal_envelope".into());
        }
        if self.rapl.is_some() {
            caps.push("rapl_power_cap".into());
        }
        if self.tcc.is_some() {
            caps.push("tcc_temp_cap".into());
        }
        if self.pstate.is_some() {
            caps.push("pstate_cap".into());
        }
        if self.cfg.allow_bios_fan_override && self.bios_override.is_some() {
            caps.push("fan_override_max".into());
        }
        if self.cfg.experimental_smm_fan && self.smm.is_some() {
            caps.push("fan_pwm_experimental".into());
        }
        caps
    }

    pub fn preset_for_mode(&self, mode_key: &str) -> ThermalEnvelopePatch {
        let (max_pl1, max_pl2) = self
            .rapl
            .as_ref()
            .map(|r| (r.max_pl1_w, r.max_pl2_w))
            .unwrap_or((65, 122));
        let tjmax_c = self.tcc.as_ref().map(|t| t.tjmax_c).unwrap_or(100);
        preset_for_mode(mode_key, max_pl1, max_pl2, tjmax_c)
    }

    pub fn status_json(&self) -> Value {
        let rapl_json = match &self.rapl {
            Some(r) => {
                let pl1_w = read_u64(&r.pl1_uw).map(|uw| (uw as f64 / 1_000_000.0).round() as u32);
                let pl2_w = r
                    .pl2_uw
                    .as_ref()
                    .and_then(|p| read_u64(p))
                    .map(|uw| (uw as f64 / 1_000_000.0).round() as u32);
                let energy_readable = r
                    .energy_uj
                    .as_ref()
                    .is_some_and(|p| fs::read_to_string(p).is_ok());
                json!({
                    "available": true,
                    "path": r.dir.to_string_lossy(),
                    "pl1_watts": pl1_w,
                    "pl1_max_watts": r.max_pl1_w,
                    "pl1_min_watts": 15,
                    "pl2_watts": pl2_w,
                    "pl2_max_watts": r.max_pl2_w,
                    "energy_uj_readable": energy_readable,
                    "writable": is_writable(&r.pl1_uw),
                })
            }
            None => json!({ "available": false }),
        };

        let tcc_json = match &self.tcc {
            Some(t) => {
                let offset = read_u32(&t.cur_state).unwrap_or(0);
                let effective_temp_c = t.tjmax_c.saturating_sub(offset);
                let min_temp_c = t.tjmax_c.saturating_sub(t.max_state.min(45)).max(55);
                json!({
                    "available": true,
                    "path": t.cur_state.to_string_lossy(),
                    "tjmax_c": t.tjmax_c,
                    "offset": offset,
                    "max_state": t.max_state,
                    "target_temp_c": effective_temp_c,
                    "min_temp_c": min_temp_c,
                    "writable": is_writable(&t.cur_state),
                })
            }
            None => json!({ "available": false }),
        };

        let pstate_json = match &self.pstate {
            Some(p) => {
                let no_turbo = read_u32(&p.no_turbo).map(|v| v != 0);
                let max_perf_pct = read_u32(&p.max_perf_pct);
                let hwp_boost = p
                    .hwp_dynamic_boost
                    .as_ref()
                    .and_then(|path| read_u32(path))
                    .map(|v| v != 0);
                json!({
                    "available": true,
                    "no_turbo": no_turbo,
                    "max_perf_pct": max_perf_pct,
                    "min_perf_pct": p.min_perf_pct.max(30),
                    "hwp_dynamic_boost": hwp_boost,
                    "writable": is_writable(&p.no_turbo) || is_writable(&p.max_perf_pct),
                })
            }
            None => json!({ "available": false }),
        };

        let bios_json = match &self.bios_override {
            Some(b) => {
                let current = read_trimmed(&b.current_value);
                let readable = current.is_some();
                let writable = is_writable(&b.current_value);
                json!({
                    "available": true,
                    "allowed": self.cfg.allow_bios_fan_override,
                    "driver": b.driver,
                    "path": b.current_value.to_string_lossy(),
                    "readable": readable,
                    "writable": writable,
                    "current_value": current,
                    "default_value": b.default_value,
                    "possible_values": b.possible_values,
                    "note": "All-or-nothing BIOS override (forces 100% fan speed; may require reboot).",
                })
            }
            None => json!({
                "available": false,
                "allowed": self.cfg.allow_bios_fan_override,
            }),
        };

        let smm_json = match &self.smm {
            Some(s) => json!({
                "available": true,
                "allowed": self.cfg.experimental_smm_fan,
                "writable": is_writable(&s.pwm_enable) && is_writable(&s.pwm),
                "manual_active": self.smm_manual_active.load(Ordering::Relaxed),
                "pwm1_enable": read_u32(&s.pwm_enable),
                "pwm1": read_u32(&s.pwm),
                "fan1_rpm": s.fan_input.as_ref().and_then(|p| read_u32(p)),
                "fan1_max_rpm": s.fan_max.as_ref().and_then(|p| read_u32(p)),
                "discrete_pwms": SMM_DISCRETE_PWMS,
                "safety_revert_temp_c": SMM_HIGH_TEMP_REVERT_C,
                "note": "Experimental SMM 0x01a3 control; auto-reverts to BIOS auto (2) at >=82°C or on stop/swap.",
            }),
            None => json!({
                "available": false,
                "allowed": self.cfg.experimental_smm_fan,
            }),
        };

        json!({
            "apply_thermal_envelope": self.cfg.apply_thermal_envelope,
            "thermald_active": is_systemd_active("thermald.service"),
            "rapl": rapl_json,
            "tcc": tcc_json,
            "intel_pstate": pstate_json,
            "bios_fan_override": bios_json,
            "smm_experimental": smm_json,
            "hint": "Install packaging/linux/99-hrpc-thermal.rules + hrpc-thermal.conf (or tuned profiles) for unprivileged RAPL/TCC/pstate control.",
        })
    }

    pub fn apply_envelope(&self, patch: &ThermalEnvelopePatch) -> ThermalApplyReport {
        let mut report = ThermalApplyReport::default();

        let mut applied_pl1 = None;
        if let Some(req_pl1) = patch.pl1_watts {
            if let Some(ref r) = self.rapl {
                let target_w = clamp_pl1_watts(req_pl1, r.max_pl1_w);
                applied_pl1 = Some(target_w);
                let uw = (target_w as u64) * 1_000_000;
                match write_sysfs(&r.pl1_uw, &uw.to_string()) {
                    Ok(()) => report.applied.push(format!("RAPL PL1 -> {target_w}W")),
                    Err(e) => report.skipped.push(format!("RAPL PL1: {e}")),
                }
            } else {
                report.skipped.push("RAPL PL1 unavailable".into());
            }
        }

        if let Some(req_pl2) = patch.pl2_watts {
            if let Some(ref r) = self.rapl {
                if let Some(ref pl2_path) = r.pl2_uw {
                    let cur_pl1 = applied_pl1
                        .or_else(|| {
                            read_u64(&r.pl1_uw)
                                .map(|uw| (uw as f64 / 1_000_000.0).round() as u32)
                        })
                        .unwrap_or(r.max_pl1_w);
                    let target_w = clamp_pl2_watts(req_pl2, cur_pl1, r.max_pl2_w);
                    let uw = (target_w as u64) * 1_000_000;
                    match write_sysfs(pl2_path, &uw.to_string()) {
                        Ok(()) => report.applied.push(format!("RAPL PL2 -> {target_w}W")),
                        Err(e) => report.skipped.push(format!("RAPL PL2: {e}")),
                    }
                } else {
                    report.skipped.push("RAPL PL2 unavailable".into());
                }
            } else {
                report.skipped.push("RAPL PL2 unavailable".into());
            }
        }

        if let Some(req_temp_c) = patch.tcc_max_temp_c {
            if let Some(ref t) = self.tcc {
                let (offset, eff_c) =
                    temp_ceiling_to_tcc_offset(req_temp_c, t.tjmax_c, t.max_state);
                match write_sysfs(&t.cur_state, &offset.to_string()) {
                    Ok(()) => report
                        .applied
                        .push(format!("TCC ceiling -> {eff_c}°C (offset {offset})")),
                    Err(e) => report.skipped.push(format!("TCC Offset: {e}")),
                }
            } else {
                report.skipped.push("TCC Offset unavailable".into());
            }
        }

        if let Some(no_turbo) = patch.no_turbo {
            if let Some(ref p) = self.pstate {
                let val = if no_turbo { "1" } else { "0" };
                match write_sysfs(&p.no_turbo, val) {
                    Ok(()) => report.applied.push(format!(
                        "intel_pstate turbo -> {}",
                        if no_turbo { "disabled" } else { "enabled" }
                    )),
                    Err(e) => report.skipped.push(format!("intel_pstate no_turbo: {e}")),
                }
            } else {
                report.skipped.push("intel_pstate unavailable".into());
            }
        }

        if let Some(req_pct) = patch.max_perf_pct {
            if let Some(ref p) = self.pstate {
                let pct = clamp_max_perf_pct(req_pct, p.min_perf_pct);
                match write_sysfs(&p.max_perf_pct, &pct.to_string()) {
                    Ok(()) => report
                        .applied
                        .push(format!("intel_pstate max_perf_pct -> {pct}%")),
                    Err(e) => report
                        .skipped
                        .push(format!("intel_pstate max_perf_pct: {e}")),
                }
            } else {
                report.skipped.push("intel_pstate unavailable".into());
            }
        }

        report
    }

    pub fn set_bios_fan_override(&self, enabled: bool) -> Result<Value, String> {
        if !self.cfg.allow_bios_fan_override {
            return Err(
                "allow_bios_fan_override is disabled in hrpc.toml (explicit opt-in required)"
                    .into(),
            );
        }
        let b = self
            .bios_override
            .as_ref()
            .ok_or_else(|| "BIOS FanCtrlOvrd firmware attribute unavailable".to_string())?;
        let val = if enabled { "Enabled" } else { "Disabled" };
        write_sysfs(&b.current_value, val)?;
        Ok(json!({
            "fan_override": val,
            "path": b.current_value.to_string_lossy(),
            "warning": "All-or-nothing BIOS override forces 100% fan speed and may require a reboot to apply.",
        }))
    }

    pub fn probe_smm_fan(&self, cpu_temp_c: Option<f32>) -> Result<Value, String> {
        if !self.cfg.experimental_smm_fan {
            return Err(
                "experimental_smm_fan is disabled in hrpc.toml (explicit opt-in required)".into(),
            );
        }
        let s = self
            .smm
            .as_ref()
            .ok_or_else(|| "dell_smm hwmon device not found".to_string())?;
        let temp = cpu_temp_c
            .ok_or_else(|| "CPU temperature unavailable — refusing SMM fan probe".to_string())?;
        if temp >= SMM_PROBE_MAX_START_TEMP_C {
            return Err(format!(
                "CPU temp {temp:.1}°C >= {SMM_PROBE_MAX_START_TEMP_C:.0}°C — wait until cooler before probing SMM fan"
            ));
        }

        struct AutoRevertGuard<'a>(&'a LinuxThermalControl);
        impl Drop for AutoRevertGuard<'_> {
            fn drop(&mut self) {
                self.0.revert_experimental_smm_to_auto();
            }
        }
        let _guard = AutoRevertGuard(self);

        let before = json!({
            "pwm1_enable": read_u32(&s.pwm_enable),
            "pwm1": read_u32(&s.pwm),
            "fan1_rpm": s.fan_input.as_ref().and_then(|p| read_u32(p)),
        });

        write_sysfs(&s.pwm_enable, "1")?;
        self.smm_manual_active.store(true, Ordering::Relaxed);

        let mut steps = Vec::new();
        for pwm in [128u8, 255u8] {
            write_sysfs(&s.pwm, &pwm.to_string())?;
            thread::sleep(Duration::from_millis(1500));
            let read_enable = read_u32(&s.pwm_enable);
            let read_pwm = read_u32(&s.pwm);
            let read_rpm = s.fan_input.as_ref().and_then(|p| read_u32(p));
            steps.push(json!({
                "requested_pwm": pwm,
                "readback_pwm1_enable": read_enable,
                "readback_pwm1": read_pwm,
                "fan1_rpm": read_rpm,
            }));
        }

        let ec_overrode_manual = steps.iter().any(|st| {
            st.get("readback_pwm1_enable").and_then(|v| v.as_u64()) != Some(1)
                || st.get("readback_pwm1") != st.get("requested_pwm")
        });

        drop(_guard);

        Ok(json!({
            "before": before,
            "steps": steps,
            "ec_overrode_manual": ec_overrode_manual,
            "reverted_to_auto": true,
            "after_pwm1_enable": read_u32(&s.pwm_enable),
        }))
    }

    pub fn set_smm_fan(
        &self,
        mode: &str,
        pwm: Option<u8>,
        cpu_temp_c: Option<f32>,
    ) -> Result<Value, String> {
        let s = self
            .smm
            .as_ref()
            .ok_or_else(|| "dell_smm hwmon device not found".to_string())?;
        match mode.trim().to_ascii_lowercase().as_str() {
            "auto" | "bios" => {
                write_sysfs(&s.pwm_enable, "2")?;
                self.smm_manual_active.store(false, Ordering::Relaxed);
                Ok(json!({
                    "mode": "auto",
                    "pwm1_enable": read_u32(&s.pwm_enable),
                    "manual_active": false,
                }))
            }
            "manual" => {
                let req_pwm = pwm.ok_or_else(|| "missing 'pwm' (allowed: 0, 128, 255)".to_string())?;
                let validated =
                    validate_smm_manual_request(self.cfg.experimental_smm_fan, req_pwm, cpu_temp_c)?;
                write_sysfs(&s.pwm_enable, "1")?;
                if let Err(e) = write_sysfs(&s.pwm, &validated.to_string()) {
                    let _ = write_sysfs(&s.pwm_enable, "2");
                    return Err(e);
                }
                self.smm_manual_active.store(true, Ordering::Relaxed);
                Ok(json!({
                    "mode": "manual",
                    "pwm": validated,
                    "readback_pwm1_enable": read_u32(&s.pwm_enable),
                    "readback_pwm1": read_u32(&s.pwm),
                    "fan1_rpm": s.fan_input.as_ref().and_then(|p| read_u32(p)),
                    "manual_active": true,
                    "safety_revert_temp_c": SMM_HIGH_TEMP_REVERT_C,
                }))
            }
            other => Err(format!("unknown SMM fan mode '{other}' (expected auto|manual)")),
        }
    }

    pub fn watchdog_check(&self, cpu_temp_c: Option<f32>) -> Option<String> {
        if !self.smm_manual_active.load(Ordering::Relaxed) {
            return None;
        }
        if cpu_temp_c.is_none_or(|t| t >= SMM_HIGH_TEMP_REVERT_C) {
            self.revert_experimental_smm_to_auto();
            let temp_desc = cpu_temp_c
                .map(|t| format!("{t:.1}°C"))
                .unwrap_or_else(|| "unknown".into());
            return Some(format!(
                "SAFETY: reverted experimental dell_smm fan to BIOS auto (CPU temp {temp_desc})"
            ));
        }
        None
    }

    pub fn revert_experimental_smm_to_auto(&self) {
        if self.smm_manual_active.swap(false, Ordering::SeqCst)
            && let Some(ref s) = self.smm
        {
            let _ = write_sysfs(&s.pwm_enable, "2");
        }
    }
}

pub fn clamp_pl1_watts(req: u32, max_w: u32) -> u32 {
    req.clamp(15, max_w.max(15))
}

pub fn clamp_pl2_watts(req: u32, pl1_w: u32, max_pl2_w: u32) -> u32 {
    let hi = max_pl2_w.max(pl1_w);
    req.clamp(pl1_w, hi)
}

pub fn temp_ceiling_to_tcc_offset(target_c: u32, tjmax_c: u32, max_state: u32) -> (u32, u32) {
    let min_c = 55u32.min(tjmax_c);
    let clamped_c = target_c.clamp(min_c, tjmax_c);
    let max_offset = max_state.min(45);
    let offset = tjmax_c.saturating_sub(clamped_c).min(max_offset);
    let effective_c = tjmax_c.saturating_sub(offset);
    (offset, effective_c)
}

pub fn clamp_max_perf_pct(req: u32, min_pct: u32) -> u32 {
    let lo = min_pct.max(30).min(100);
    req.clamp(lo, 100)
}

pub fn validate_smm_manual_request(
    experimental_enabled: bool,
    pwm: u8,
    cpu_temp_c: Option<f32>,
) -> Result<u8, String> {
    if !experimental_enabled {
        return Err(
            "experimental_smm_fan is disabled in hrpc.toml (explicit opt-in required)".into(),
        );
    }
    if !SMM_DISCRETE_PWMS.contains(&pwm) {
        return Err(format!(
            "invalid discrete pwm={pwm} (allowed: 0, 128, 255)"
        ));
    }
    let temp = cpu_temp_c
        .ok_or_else(|| "CPU temp >= 82°C or unknown — refusing manual SMM fan override".to_string())?;
    if temp >= SMM_HIGH_TEMP_REVERT_C {
        return Err(format!(
            "CPU temp {temp:.1}°C >= {SMM_HIGH_TEMP_REVERT_C:.0}°C — refusing manual SMM fan override"
        ));
    }
    if pwm == 0 && temp >= SMM_ZERO_PWM_MAX_TEMP_C {
        return Err(format!(
            "refusing pwm=0 above {SMM_ZERO_PWM_MAX_TEMP_C:.0}°C (current {temp:.1}°C)"
        ));
    }
    Ok(pwm)
}

pub fn preset_for_mode(
    mode_key: &str,
    max_pl1_w: u32,
    max_pl2_w: u32,
    tjmax_c: u32,
) -> ThermalEnvelopePatch {
    match mode_key.trim().to_ascii_lowercase().as_str() {
        "silent" => {
            let pl1 = clamp_pl1_watts(30, max_pl1_w);
            let pl2 = clamp_pl2_watts(45, pl1, max_pl2_w);
            ThermalEnvelopePatch {
                pl1_watts: Some(pl1),
                pl2_watts: Some(pl2),
                tcc_max_temp_c: Some(75.min(tjmax_c)),
                no_turbo: Some(true),
                max_perf_pct: Some(75),
            }
        }
        "balanced" => {
            let pl1 = clamp_pl1_watts(50, max_pl1_w);
            let pl2 = clamp_pl2_watts(85, pl1, max_pl2_w);
            ThermalEnvelopePatch {
                pl1_watts: Some(pl1),
                pl2_watts: Some(pl2),
                tcc_max_temp_c: Some(85.min(tjmax_c)),
                no_turbo: Some(false),
                max_perf_pct: Some(100),
            }
        }
        _ => ThermalEnvelopePatch {
            pl1_watts: Some(max_pl1_w),
            pl2_watts: Some(max_pl2_w),
            tcc_max_temp_c: Some(tjmax_c),
            no_turbo: Some(false),
            max_perf_pct: Some(100),
        },
    }
}

fn detect_rapl() -> Option<RaplPaths> {
    for base in [
        "/sys/class/powercap/intel-rapl:0",
        "/sys/class/powercap/amd-rapl:0",
    ] {
        let dir = PathBuf::from(base);
        let pl1_uw = dir.join("constraint_0_power_limit_uw");
        if !pl1_uw.exists() {
            continue;
        }
        let max_pl1_w = read_u64(&dir.join("constraint_0_max_power_uw"))
            .or_else(|| read_u64(&pl1_uw))
            .map(|uw| (uw as f64 / 1_000_000.0).round() as u32)
            .filter(|&w| w > 0)
            .unwrap_or(65);
        let pl2_path = dir.join("constraint_1_power_limit_uw");
        let pl2_uw = pl2_path.exists().then_some(pl2_path);
        let cur_pl2_w = pl2_uw
            .as_ref()
            .and_then(|p| read_u64(p))
            .map(|uw| (uw as f64 / 1_000_000.0).round() as u32)
            .unwrap_or(max_pl1_w);
        let raw_max_pl2 = read_u64(&dir.join("constraint_1_max_power_uw"))
            .map(|uw| (uw as f64 / 1_000_000.0).round() as u32)
            .unwrap_or(0);
        let max_pl2_w = if raw_max_pl2 > 0 {
            raw_max_pl2
        } else {
            cur_pl2_w.max(max_pl1_w)
        };
        let energy_path = dir.join("energy_uj");
        let energy_uj = energy_path.exists().then_some(energy_path);
        return Some(RaplPaths {
            dir,
            pl1_uw,
            pl2_uw,
            energy_uj,
            max_pl1_w,
            max_pl2_w,
        });
    }
    None
}

fn detect_tcc_offset() -> Option<TccPaths> {
    let entries = fs::read_dir("/sys/class/thermal").ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if read_trimmed(dir.join("type")).as_deref() != Some("TCC Offset") {
            continue;
        }
        let cur_state = dir.join("cur_state");
        if !cur_state.exists() {
            continue;
        }
        let max_state = read_u32(&dir.join("max_state")).unwrap_or(63);
        let tjmax_c = detect_coretemp_tjmax_c().unwrap_or(100);
        return Some(TccPaths {
            cur_state,
            max_state,
            tjmax_c,
        });
    }
    None
}

fn detect_coretemp_tjmax_c() -> Option<u32> {
    let entries = fs::read_dir("/sys/class/hwmon").ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if read_trimmed(dir.join("name")).as_deref() == Some("coretemp") {
            let crit_mc = read_u32(&dir.join("temp1_crit"))?;
            let c = crit_mc / 1000;
            if (70..=115).contains(&c) {
                return Some(c);
            }
        }
    }
    None
}

fn detect_intel_pstate() -> Option<PstatePaths> {
    let dir = Path::new("/sys/devices/system/cpu/intel_pstate");
    if read_trimmed(dir.join("status")).as_deref() != Some("active") {
        return None;
    }
    let no_turbo = dir.join("no_turbo");
    let max_perf_pct = dir.join("max_perf_pct");
    if !no_turbo.exists() || !max_perf_pct.exists() {
        return None;
    }
    let min_perf_pct = read_u32(&dir.join("min_perf_pct")).unwrap_or(17);
    let hwp = dir.join("hwp_dynamic_boost");
    Some(PstatePaths {
        no_turbo,
        max_perf_pct,
        min_perf_pct,
        hwp_dynamic_boost: hwp.exists().then_some(hwp),
    })
}

fn detect_bios_fan_override() -> Option<BiosFanOverridePaths> {
    let entries = fs::read_dir("/sys/class/firmware-attributes").ok()?;
    for entry in entries.flatten() {
        let driver = entry.file_name().to_string_lossy().to_string();
        let attr_dir = entry.path().join("attributes").join("FanCtrlOvrd");
        let cur = attr_dir.join("current_value");
        if !cur.exists() {
            continue;
        }
        let default_value = read_trimmed(attr_dir.join("default_value"));
        let possible_values = read_trimmed(attr_dir.join("possible_values"))
            .map(|s| {
                s.split(';')
                    .map(|p| p.trim())
                    .filter(|p| !p.is_empty())
                    .map(|p| p.to_string())
                    .collect()
            })
            .unwrap_or_default();
        return Some(BiosFanOverridePaths {
            driver,
            current_value: cur,
            default_value,
            possible_values,
        });
    }
    None
}

fn detect_dell_smm() -> Option<SmmFanPaths> {
    let entries = fs::read_dir("/sys/class/hwmon").ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if read_trimmed(dir.join("name")).as_deref() != Some("dell_smm") {
            continue;
        }
        let pwm_enable = dir.join("pwm1_enable");
        let pwm = dir.join("pwm1");
        if !pwm_enable.exists() || !pwm.exists() {
            continue;
        }
        let fan_in = dir.join("fan1_input");
        let fan_mx = dir.join("fan1_max");
        return Some(SmmFanPaths {
            pwm_enable,
            pwm,
            fan_input: fan_in.exists().then_some(fan_in),
            fan_max: fan_mx.exists().then_some(fan_mx),
        });
    }
    None
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

fn read_u32(path: &Path) -> Option<u32> {
    read_trimmed(path)?.parse::<u32>().ok()
}

fn is_writable(path: &Path) -> bool {
    OpenOptions::new().write(true).open(path).is_ok()
}

fn write_sysfs(path: &Path, val: &str) -> Result<(), String> {
    fs::write(path, val).map_err(|e| format!("{} ({e})", path.display()))
}

fn is_systemd_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", unit])
        .output()
        .ok()
        .is_some_and(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_rapl_tcc_and_pstate_safely() {
        assert_eq!(clamp_pl1_watts(5, 65), 15);
        assert_eq!(clamp_pl1_watts(100, 65), 65);
        assert_eq!(clamp_pl2_watts(20, 50, 122), 50);
        assert_eq!(clamp_pl2_watts(200, 50, 122), 122);

        assert_eq!(temp_ceiling_to_tcc_offset(85, 100, 63), (15, 85));
        assert_eq!(temp_ceiling_to_tcc_offset(30, 100, 63), (45, 55));
        assert_eq!(temp_ceiling_to_tcc_offset(120, 100, 63), (0, 100));

        assert_eq!(clamp_max_perf_pct(10, 17), 30);
        assert_eq!(clamp_max_perf_pct(150, 17), 100);
    }

    #[test]
    fn smm_safety_interlocks_block_unsafe_zero_and_high_temp() {
        assert!(validate_smm_manual_request(false, 128, Some(45.0)).is_err());
        assert!(validate_smm_manual_request(true, 64, Some(45.0)).is_err());
        assert!(validate_smm_manual_request(true, 255, None).is_err());
        assert!(validate_smm_manual_request(true, 255, Some(82.0)).is_err());
        assert!(validate_smm_manual_request(true, 0, Some(60.0)).is_err());

        assert_eq!(validate_smm_manual_request(true, 0, Some(52.0)).unwrap(), 0);
        assert_eq!(
            validate_smm_manual_request(true, 128, Some(70.0)).unwrap(),
            128
        );
        assert_eq!(
            validate_smm_manual_request(true, 255, Some(81.5)).unwrap(),
            255
        );
    }

    #[test]
    fn profile_presets_match_expected_thermal_envelopes() {
        let silent = preset_for_mode("silent", 65, 122, 100);
        assert_eq!(silent.pl1_watts, Some(30));
        assert_eq!(silent.pl2_watts, Some(45));
        assert_eq!(silent.tcc_max_temp_c, Some(75));
        assert_eq!(silent.no_turbo, Some(true));
        assert_eq!(silent.max_perf_pct, Some(75));

        let balanced = preset_for_mode("balanced", 65, 122, 100);
        assert_eq!(balanced.pl1_watts, Some(50));
        assert_eq!(balanced.pl2_watts, Some(85));
        assert_eq!(balanced.tcc_max_temp_c, Some(85));
        assert_eq!(balanced.no_turbo, Some(false));
        assert_eq!(balanced.max_perf_pct, Some(100));

        let turbo = preset_for_mode("turbo", 65, 122, 100);
        assert_eq!(turbo.pl1_watts, Some(65));
        assert_eq!(turbo.pl2_watts, Some(122));
        assert_eq!(turbo.tcc_max_temp_c, Some(100));
    }
}
