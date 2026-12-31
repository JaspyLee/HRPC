//! Persistent Linux handheld configuration (`~/.config/hrpc/ally_hw_config.json`)
//! with automatic, non-destructive first-run migration from `~/.config/g-helper-allyx/config.json`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve8 {
    pub temps: [u8; 8],
    pub speeds: [u8; 8],
}

impl Default for FanCurve8 {
    fn default() -> Self {
        Self {
            temps: [30, 42, 52, 60, 68, 75, 84, 92],
            speeds: [6, 15, 25, 38, 50, 64, 78, 92],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HandheldProfile {
    pub spl_w: u32,
    pub sppt_w: u32,
    pub fppt_w: u32,
    pub epp: String,
    pub cpu_boost: bool,
    pub custom_fans: bool,
    pub cpu_fan: FanCurve8,
    pub gpu_fan: FanCurve8,
}

impl Default for HandheldProfile {
    fn default() -> Self {
        Self {
            spl_w: 17,
            sppt_w: 22,
            fppt_w: 25,
            epp: "balance_performance".into(),
            cpu_boost: true,
            custom_fans: false,
            cpu_fan: FanCurve8::default(),
            gpu_fan: FanCurve8::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuraConfig {
    pub mode: String,
    pub speed: String,
    pub color1: [u8; 3],
    pub color2: [u8; 3],
    pub brightness_pct: u8,
    pub sleep_animation: bool,
    pub mcu_powersave: bool,
    pub boot_sound: bool,
}

impl Default for AuraConfig {
    fn default() -> Self {
        Self {
            mode: "Static".into(),
            speed: "Slow".into(),
            color1: [56, 189, 248],
            color2: [139, 92, 246],
            brightness_pct: 67,
            sleep_animation: false,
            mcu_powersave: true,
            boot_sound: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    pub target_hz: u32,
    pub auto_60hz_on_battery: bool,
    pub vrr_mode: String,
    pub panel_overdrive: bool,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            target_hz: 120,
            auto_60hz_on_battery: true,
            vrr_mode: "automatic".into(),
            panel_overdrive: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BatteryConfig {
    pub charge_limit_pct: u32,
    pub full_charge_once: bool,
}

impl Default for BatteryConfig {
    fn default() -> Self {
        Self {
            charge_limit_pct: 80,
            full_charge_once: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuClockConfig {
    pub manual: bool,
    pub mhz: u32,
}

impl Default for GpuClockConfig {
    fn default() -> Self {
        Self {
            manual: false,
            mhz: 1800,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DockDesktopConfig {
    pub enabled: bool,
    pub switch_on_cold_boot: bool,
    pub return_to_gamemode_on_undock: bool,
    pub debounce_ms: u64,
    pub desktop_session: String,
}

impl Default for DockDesktopConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            switch_on_cold_boot: false,
            return_to_gamemode_on_undock: false,
            debounce_ms: 1200,
            desktop_session: "plasma.desktop".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AllyHwConfig {
    pub active_mode: String,
    pub auto_switch_power: bool,
    pub ac_mode: String,
    pub battery_mode: String,
    pub turbo_full_constant: bool,
    pub smu_unlock_tdp: bool,
    pub profiles: BTreeMap<String, HandheldProfile>,
    pub aura: AuraConfig,
    pub display: DisplayConfig,
    pub battery: BatteryConfig,
    pub gpu_clock: GpuClockConfig,
    pub cpu_scheduler: String,
    pub dock_desktop: DockDesktopConfig,
}

pub fn normalize_mode_key(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "silent" | "eco" | "quiet" | "low-power" => "silent".into(),
        "turbo" | "performance" => "performance".into(),
        _ => "balanced".into(),
    }
}

pub fn mode_label(key: &str) -> &'static str {
    match key {
        "silent" => "Silent",
        "performance" => "Performance",
        _ => "Balanced",
    }
}

fn default_profiles() -> BTreeMap<String, HandheldProfile> {
    let mut map = BTreeMap::new();
    map.insert(
        "silent".into(),
        HandheldProfile {
            spl_w: 10,
            sppt_w: 12,
            fppt_w: 15,
            epp: "power".into(),
            cpu_boost: false,
            custom_fans: false,
            cpu_fan: FanCurve8 {
                temps: [35, 45, 55, 62, 70, 78, 86, 95],
                speeds: [0, 8, 16, 26, 38, 52, 68, 85],
            },
            gpu_fan: FanCurve8 {
                temps: [35, 45, 55, 62, 70, 78, 86, 95],
                speeds: [0, 10, 18, 28, 40, 56, 72, 88],
            },
        },
    );
    map.insert(
        "balanced".into(),
        HandheldProfile {
            spl_w: 17,
            sppt_w: 22,
            fppt_w: 25,
            epp: "balance_performance".into(),
            cpu_boost: true,
            custom_fans: false,
            cpu_fan: FanCurve8 {
                temps: [30, 42, 52, 60, 68, 75, 84, 92],
                speeds: [6, 15, 25, 38, 50, 64, 78, 92],
            },
            gpu_fan: FanCurve8 {
                temps: [30, 42, 52, 60, 68, 75, 84, 92],
                speeds: [8, 18, 28, 42, 56, 70, 84, 96],
            },
        },
    );
    map.insert(
        "performance".into(),
        HandheldProfile {
            spl_w: 25,
            sppt_w: 30,
            fppt_w: 35,
            epp: "performance".into(),
            cpu_boost: true,
            custom_fans: false,
            cpu_fan: FanCurve8 {
                temps: [30, 40, 50, 58, 67, 74, 82, 90],
                speeds: [12, 31, 51, 71, 93, 100, 100, 100],
            },
            gpu_fan: FanCurve8 {
                temps: [30, 41, 51, 59, 66, 73, 80, 90],
                speeds: [15, 32, 49, 68, 87, 99, 100, 100],
            },
        },
    );
    map
}

impl Default for AllyHwConfig {
    fn default() -> Self {
        Self {
            active_mode: "balanced".into(),
            auto_switch_power: true,
            ac_mode: "performance".into(),
            battery_mode: "balanced".into(),
            turbo_full_constant: false,
            smu_unlock_tdp: false,
            profiles: default_profiles(),
            aura: AuraConfig::default(),
            display: DisplayConfig::default(),
            battery: BatteryConfig::default(),
            gpu_clock: GpuClockConfig::default(),
            cpu_scheduler: "default".into(),
            dock_desktop: DockDesktopConfig::default(),
        }
    }
}

fn parse_u8_array8(v: Option<&Value>, fallback: [u8; 8]) -> [u8; 8] {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return fallback;
    };
    if arr.len() < 8 {
        return fallback;
    }
    let mut out = fallback;
    for i in 0..8 {
        if let Some(n) = arr[i].as_u64() {
            out[i] = n.min(255) as u8;
        }
    }
    out
}

fn parse_rgb(v: Option<&Value>, fallback: [u8; 3]) -> [u8; 3] {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return fallback;
    };
    if arr.len() < 3 {
        return fallback;
    }
    let mut out = fallback;
    for i in 0..3 {
        if let Some(n) = arr[i].as_u64() {
            out[i] = n.min(255) as u8;
        }
    }
    out
}

fn brightness_level_to_pct(level: u64) -> u8 {
    match level {
        0 => 0,
        1 => 33,
        2 => 67,
        _ => 100,
    }
}

impl AllyHwConfig {
    pub fn path() -> PathBuf {
        hrpc_hal::config_dir().join("ally_hw_config.json")
    }

    fn legacy_ghelper_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        let p = PathBuf::from(home).join(".config/g-helper-allyx/config.json");
        p.exists().then_some(p)
    }

    pub fn profile(&self, key: &str) -> HandheldProfile {
        let norm = normalize_mode_key(key);
        self.profiles
            .get(&norm)
            .cloned()
            .unwrap_or_else(|| default_profiles().remove(&norm).unwrap_or_default())
    }

    pub fn profile_mut(&mut self, key: &str) -> &mut HandheldProfile {
        let norm = normalize_mode_key(key);
        self.profiles
            .entry(norm.clone())
            .or_insert_with(|| default_profiles().remove(&norm).unwrap_or_default())
    }

    pub fn migrate_from_ghelper_json(raw: &str) -> Result<Self, String> {
        let v: Value =
            serde_json::from_str(raw).map_err(|e| format!("parse legacy g-helper json: {e}"))?;
        let mut cfg = Self::default();

        if let Some(m) = v.get("active_mode").and_then(|x| x.as_str()) {
            cfg.active_mode = normalize_mode_key(m);
        }
        if let Some(b) = v.get("auto_switch_power").and_then(|x| x.as_bool()) {
            cfg.auto_switch_power = b;
        }
        if let Some(m) = v.get("ac_mode").and_then(|x| x.as_str()) {
            cfg.ac_mode = normalize_mode_key(m);
        }
        if let Some(m) = v.get("battery_mode").and_then(|x| x.as_str()) {
            cfg.battery_mode = normalize_mode_key(m);
        }
        if let Some(b) = v.get("turbo_full_constant").and_then(|x| x.as_bool()) {
            cfg.turbo_full_constant = b;
        }
        if let Some(b) = v.get("smu_unlock_tdp").and_then(|x| x.as_bool()) {
            cfg.smu_unlock_tdp = b;
        }

        if let Some(profs) = v.get("profiles").and_then(|x| x.as_array()) {
            let keys = ["silent", "balanced", "performance"];
            for (idx, key) in keys.iter().enumerate() {
                let Some(pv) = profs.get(idx) else {
                    continue;
                };
                let dst = cfg.profile_mut(key);
                if let Some(n) = pv.get("spl_w").and_then(|x| x.as_u64()) {
                    dst.spl_w = n as u32;
                }
                if let Some(n) = pv.get("sppt_w").and_then(|x| x.as_u64()) {
                    dst.sppt_w = n as u32;
                }
                if let Some(n) = pv.get("fppt_w").and_then(|x| x.as_u64()) {
                    dst.fppt_w = n as u32;
                }
                if let Some(s) = pv.get("epp").and_then(|x| x.as_str())
                    && !s.trim().is_empty()
                {
                    dst.epp = s.trim().to_string();
                }
                if let Some(b) = pv.get("cpu_boost").and_then(|x| x.as_bool()) {
                    dst.cpu_boost = b;
                }
                if let Some(b) = pv.get("custom_fans").and_then(|x| x.as_bool()) {
                    dst.custom_fans = b;
                }
                if let Some(cf) = pv.get("cpu_fan") {
                    dst.cpu_fan.temps = parse_u8_array8(cf.get("temps"), dst.cpu_fan.temps);
                    dst.cpu_fan.speeds = parse_u8_array8(cf.get("speeds"), dst.cpu_fan.speeds);
                }
                if let Some(gf) = pv.get("gpu_fan") {
                    dst.gpu_fan.temps = parse_u8_array8(gf.get("temps"), dst.gpu_fan.temps);
                    dst.gpu_fan.speeds = parse_u8_array8(gf.get("speeds"), dst.gpu_fan.speeds);
                }
            }
        }

        if let Some(a) = v.get("aura") {
            if let Some(s) = a.get("mode").and_then(|x| x.as_str()) {
                cfg.aura.mode = s.trim().to_string();
            }
            if let Some(s) = a.get("speed").and_then(|x| x.as_str()) {
                cfg.aura.speed = s.trim().to_string();
            }
            cfg.aura.color1 = parse_rgb(a.get("color1"), cfg.aura.color1);
            cfg.aura.color2 = parse_rgb(a.get("color2"), cfg.aura.color2);
            if let Some(lv) = a.get("brightness").and_then(|x| x.as_u64()) {
                cfg.aura.brightness_pct = brightness_level_to_pct(lv);
            }
            if let Some(b) = a.get("sleep").and_then(|x| x.as_bool()) {
                cfg.aura.sleep_animation = b;
            }
            if let Some(b) = a.get("mcu_powersave").and_then(|x| x.as_bool()) {
                cfg.aura.mcu_powersave = b;
            }
            if let Some(b) = a.get("boot_sound").and_then(|x| x.as_bool()) {
                cfg.aura.boot_sound = b;
            }
        }

        if let Some(d) = v.get("display") {
            if let Some(hz) = d.get("target_hz").and_then(|x| x.as_u64()) {
                cfg.display.target_hz = hz as u32;
            }
            if let Some(b) = d.get("auto_60hz_on_battery").and_then(|x| x.as_bool()) {
                cfg.display.auto_60hz_on_battery = b;
            }
            if let Some(s) = d.get("vrr_mode").and_then(|x| x.as_str()) {
                cfg.display.vrr_mode = s.trim().to_ascii_lowercase();
            }
            if let Some(b) = d.get("panel_overdrive").and_then(|x| x.as_bool()) {
                cfg.display.panel_overdrive = b;
            }
        }

        if let Some(bat) = v.get("battery") {
            if let Some(pct) = bat.get("charge_limit_pct").and_then(|x| x.as_u64()) {
                cfg.battery.charge_limit_pct = if pct == 0 {
                    0
                } else {
                    (pct as u32).clamp(40, 100)
                };
            }
            if let Some(b) = bat.get("full_charge_once").and_then(|x| x.as_bool()) {
                cfg.battery.full_charge_once = b;
            }
        }

        if let Some(dd) = v.get("dock_desktop") {
            if let Some(b) = dd.get("enabled").and_then(|x| x.as_bool()) {
                cfg.dock_desktop.enabled = b;
            }
            if let Some(b) = dd.get("switch_on_cold_boot").and_then(|x| x.as_bool()) {
                cfg.dock_desktop.switch_on_cold_boot = b;
            }
            if let Some(b) = dd.get("return_to_gamemode_on_undock").and_then(|x| x.as_bool()) {
                cfg.dock_desktop.return_to_gamemode_on_undock = b;
            }
            if let Some(ms) = dd.get("debounce_ms").and_then(|x| x.as_u64()) {
                cfg.dock_desktop.debounce_ms = ms.clamp(200, 15_000);
            }
            if let Some(s) = dd.get("desktop_session").and_then(|x| x.as_str())
                && !s.trim().is_empty()
            {
                cfg.dock_desktop.desktop_session = s.trim().to_string();
            }
        }

        Ok(cfg)
    }

    pub fn load_from(path: &Path, legacy_path: Option<&Path>) -> Self {
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(mut cfg) = serde_json::from_str::<Self>(&raw)
        {
            for k in ["silent", "balanced", "performance"] {
                if !cfg.profiles.contains_key(k) {
                    if let Some(p) = default_profiles().remove(k) {
                        cfg.profiles.insert(k.into(), p);
                    }
                }
            }
            return cfg;
        }

        if let Some(lp) = legacy_path
            && let Ok(raw) = fs::read_to_string(lp)
            && let Ok(cfg) = Self::migrate_from_ghelper_json(&raw)
        {
            let _ = cfg.save_to(path);
            return cfg;
        }

        Self::default()
    }

    pub fn load() -> Self {
        let p = Self::path();
        let legacy = Self::legacy_ghelper_path();
        Self::load_from(&p, legacy.as_deref())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| format!("json: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_ghelper_allyx_config() {
        let sample = r#"{
            "active_mode": "Turbo",
            "auto_switch_power": true,
            "turbo_full_constant": true,
            "smu_unlock_tdp": true,
            "battery_mode": "Balanced",
            "ac_mode": "Turbo",
            "profiles": [
                {
                    "spl_w": 10, "sppt_w": 15, "fppt_w": 15,
                    "epp": "power", "cpu_boost": false, "custom_fans": false,
                    "cpu_fan": { "temps": [35,45,55,62,70,78,86,95], "speeds": [0,8,16,26,38,52,68,85] },
                    "gpu_fan": { "temps": [35,45,55,62,70,78,86,95], "speeds": [0,10,18,28,40,56,72,88] }
                },
                {
                    "spl_w": 17, "sppt_w": 22, "fppt_w": 25,
                    "epp": "balance_performance", "cpu_boost": true, "custom_fans": false,
                    "cpu_fan": { "temps": [30,42,52,60,68,75,84,92], "speeds": [6,15,25,38,50,64,78,92] },
                    "gpu_fan": { "temps": [30,42,52,60,68,75,84,92], "speeds": [8,18,28,42,56,70,84,96] }
                },
                {
                    "spl_w": 53, "sppt_w": 53, "fppt_w": 53,
                    "epp": "performance", "cpu_boost": true, "custom_fans": true,
                    "cpu_fan": { "temps": [30,40,50,58,67,74,82,90], "speeds": [12,31,51,71,93,100,100,100] },
                    "gpu_fan": { "temps": [30,41,51,59,66,73,80,90], "speeds": [15,32,49,68,87,99,100,100] }
                }
            ],
            "aura": {
                "mode": "Breathe", "speed": "Slow",
                "color1": [235, 38, 60], "color2": [56, 189, 248],
                "brightness": 1, "sleep": false,
                "mcu_powersave": true, "boot_sound": false
            },
            "display": {
                "target_hz": 120, "auto_60hz_on_battery": true,
                "vrr_mode": "automatic", "panel_overdrive": false
            },
            "battery": { "charge_limit_pct": 80, "full_charge_once": false },
            "dock_desktop": {
                "enabled": true, "switch_on_cold_boot": true,
                "return_to_gamemode_on_undock": false,
                "debounce_ms": 1200, "desktop_session": "plasma.desktop"
            }
        }"#;

        let cfg = AllyHwConfig::migrate_from_ghelper_json(sample).unwrap();
        assert_eq!(cfg.active_mode, "performance");
        assert!(cfg.auto_switch_power);
        assert!(cfg.turbo_full_constant);
        assert!(cfg.smu_unlock_tdp);
        assert_eq!(cfg.ac_mode, "performance");
        assert_eq!(cfg.battery_mode, "balanced");
        assert_eq!(cfg.profile("performance").spl_w, 53);
        assert!(cfg.profile("performance").custom_fans);
        assert!(!cfg.profile("silent").cpu_boost);
        assert_eq!(cfg.aura.mode, "Breathe");
        assert_eq!(cfg.aura.color1, [235, 38, 60]);
        assert_eq!(cfg.aura.brightness_pct, 33);
        assert!(cfg.aura.mcu_powersave);
        assert!(!cfg.aura.boot_sound);
        assert_eq!(cfg.battery.charge_limit_pct, 80);
        assert_eq!(cfg.display.target_hz, 120);
        assert!(cfg.display.auto_60hz_on_battery);
        assert!(cfg.dock_desktop.enabled);
        assert!(cfg.dock_desktop.switch_on_cold_boot);
    }
}
