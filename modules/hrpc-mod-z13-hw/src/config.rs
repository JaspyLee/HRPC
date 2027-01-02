//! Portable configuration types for ASUS ROG Flow Z13 / laptop hardware control.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Minimum and maximum APU PPT watts supported on GZ302E platforms.
pub const MIN_WATTS: u32 = 5;
pub const MAX_WATTS: u32 = 93;

/// Base ASUS ACPI performance modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum PerformanceMode {
    Balanced = 0,
    Turbo = 1,
    Silent = 2,
}

impl PerformanceMode {
    pub const ALL: [PerformanceMode; 3] = [
        PerformanceMode::Silent,
        PerformanceMode::Balanced,
        PerformanceMode::Turbo,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PerformanceMode::Silent => "Silent",
            PerformanceMode::Balanced => "Balanced",
            PerformanceMode::Turbo => "Turbo",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            PerformanceMode::Balanced => "balanced",
            PerformanceMode::Turbo => "turbo",
            PerformanceMode::Silent => "silent",
        }
    }

    pub fn acpi_id(self) -> i32 {
        self as i32
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "silent" | "eco" => Some(PerformanceMode::Silent),
            "balanced" => Some(PerformanceMode::Balanced),
            "turbo" | "performance" => Some(PerformanceMode::Turbo),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PowerSource {
    #[default]
    Battery,
    Barrel,
    UsbC,
}

impl PowerSource {
    pub fn key(self) -> &'static str {
        match self {
            PowerSource::Battery => "battery",
            PowerSource::Barrel => "barrel",
            PowerSource::UsbC => "usb_c_pd",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PowerSource::Battery => "Battery",
            PowerSource::Barrel => "AC Adapter",
            PowerSource::UsbC => "USB-C PD",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuMode {
    #[default]
    Standard,
    Eco,
    Optimized,
}

impl GpuMode {
    pub fn key(self) -> &'static str {
        match self {
            GpuMode::Standard => "standard",
            GpuMode::Eco => "eco",
            GpuMode::Optimized => "optimized",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            GpuMode::Standard => "Standard",
            GpuMode::Eco => "Eco",
            GpuMode::Optimized => "Optimized",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" => Some(GpuMode::Standard),
            "eco" => Some(GpuMode::Eco),
            "optimized" | "auto" => Some(GpuMode::Optimized),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AuraMode {
    #[default]
    Static = 0,
    Breathe = 1,
    ColorCycle = 2,
    Rainbow = 3,
    Strobe = 10,
    SurfaceSync = 250,
}

impl AuraMode {
    pub const ALL: [AuraMode; 6] = [
        AuraMode::Static,
        AuraMode::Breathe,
        AuraMode::ColorCycle,
        AuraMode::Rainbow,
        AuraMode::Strobe,
        AuraMode::SurfaceSync,
    ];

    pub fn key(self) -> &'static str {
        match self {
            AuraMode::Static => "Static",
            AuraMode::Breathe => "Breathe",
            AuraMode::ColorCycle => "ColorCycle",
            AuraMode::Rainbow => "Rainbow",
            AuraMode::Strobe => "Strobe",
            AuraMode::SurfaceSync => "SurfaceSync",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AuraMode::Static => "Static",
            AuraMode::Breathe => "Breathe",
            AuraMode::ColorCycle => "Color Cycle",
            AuraMode::Rainbow => "Rainbow",
            AuraMode::Strobe => "Strobe",
            AuraMode::SurfaceSync => "Surface Sync",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
            "static" => Some(AuraMode::Static),
            "breathe" | "breathing" => Some(AuraMode::Breathe),
            "colorcycle" | "cycle" => Some(AuraMode::ColorCycle),
            "rainbow" => Some(AuraMode::Rainbow),
            "strobe" => Some(AuraMode::Strobe),
            "surfacesync" | "ryuosync" | "sync" => Some(AuraMode::SurfaceSync),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AuraSpeed {
    Slow = 0,
    #[default]
    Normal = 1,
    Fast = 2,
}

impl AuraSpeed {
    pub const ALL: [AuraSpeed; 3] = [AuraSpeed::Slow, AuraSpeed::Normal, AuraSpeed::Fast];

    pub fn wire_byte(self) -> u8 {
        match self {
            AuraSpeed::Slow => 0xE1,
            AuraSpeed::Normal => 0xEB,
            AuraSpeed::Fast => 0xF5,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AuraSpeed::Slow => "Slow",
            AuraSpeed::Normal => "Normal",
            AuraSpeed::Fast => "Fast",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "slow" => Some(AuraSpeed::Slow),
            "normal" | "medium" => Some(AuraSpeed::Normal),
            "fast" => Some(AuraSpeed::Fast),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuraPowerConfig {
    pub keyboard_awake: bool,
    pub keyboard_boot: bool,
    pub keyboard_sleep: bool,
    pub keyboard_shutdown: bool,
    pub rear_awake: bool,
    pub rear_boot: bool,
    pub rear_sleep: bool,
    pub rear_shutdown: bool,
}

impl Default for AuraPowerConfig {
    fn default() -> Self {
        Self {
            keyboard_awake: true,
            keyboard_boot: true,
            keyboard_sleep: false,
            keyboard_shutdown: false,
            rear_awake: true,
            rear_boot: true,
            rear_sleep: false,
            rear_shutdown: false,
        }
    }
}

/// 8-point BIOS fan curve: 8 temperatures (°C) + 8 fan speeds (%).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve {
    pub temps: [u8; 8],
    pub speeds: [u8; 8],
}

impl FanCurve {
    pub fn to_acpi_bytes(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&self.temps);
        for i in 0..8 {
            out[8 + i] = self.speeds[i].min(100);
        }
        out
    }

    pub fn from_acpi_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 16 || bytes[0..16].iter().all(|&b| b == 0) {
            return None;
        }
        let mut temps = [0u8; 8];
        let mut speeds = [0u8; 8];
        temps.copy_from_slice(&bytes[0..8]);
        speeds.copy_from_slice(&bytes[8..16]);
        let mut curve = Self { temps, speeds };
        curve.normalize(false);
        Some(curve)
    }

    pub fn normalize(&mut self, clamp_grid: bool) {
        let mut prev_t = 20u8;
        for i in 0..8 {
            let mut t = self.temps[i].clamp(20, 105);
            if clamp_grid {
                let min_x = (30 + (i as u8) * 10).min(100);
                let max_x = (min_x + 10).min(105);
                t = t.clamp(min_x, max_x);
            } else if i > 0 && t <= prev_t {
                t = prev_t.saturating_add(4).min(105);
            }
            self.temps[i] = t;
            self.speeds[i] = self.speeds[i].min(100);
            prev_t = t;
        }
    }

    pub fn default_cpu(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Turbo => Self {
                temps: [30, 63, 68, 72, 76, 80, 84, 98],
                speeds: [17, 26, 34, 41, 52, 67, 81, 90],
            },
            PerformanceMode::Silent => Self {
                temps: [30, 49, 59, 66, 71, 80, 90, 100],
                speeds: [0, 0, 3, 12, 20, 28, 34, 41],
            },
            PerformanceMode::Balanced => Self {
                temps: [58, 61, 64, 68, 72, 77, 81, 98],
                speeds: [8, 17, 22, 26, 34, 41, 48, 69],
            },
        }
    }

    pub fn default_gpu(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Turbo => Self {
                temps: [30, 63, 68, 72, 76, 80, 84, 98],
                speeds: [22, 31, 38, 45, 57, 71, 85, 95],
            },
            PerformanceMode::Silent => Self {
                temps: [30, 49, 59, 66, 71, 80, 90, 100],
                speeds: [0, 0, 4, 17, 27, 35, 40, 45],
            },
            PerformanceMode::Balanced => Self {
                temps: [58, 61, 64, 68, 72, 77, 81, 98],
                speeds: [12, 22, 29, 31, 38, 45, 52, 74],
            },
        }
    }
}

/// Clamps `(spl, sppt, fppt)` safely into hardware bounds while keeping `spl <= sppt <= fppt`.
pub fn clamp_tdp_triplet(spl: u32, sppt: u32, fppt: u32) -> (u32, u32, u32) {
    let s = spl.clamp(MIN_WATTS, MAX_WATTS);
    let sp = sppt.clamp(s, MAX_WATTS);
    let fp = fppt.clamp(sp, MAX_WATTS);
    (s, sp, fp)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SideButtonAction {
    #[default]
    ToggleWindow,
    CyclePerformance,
    ToggleRefreshRate,
    ToggleBuiltInDisplay,
    ToggleBacklight,
    None,
}

impl SideButtonAction {
    pub const ALL: [SideButtonAction; 6] = [
        SideButtonAction::ToggleWindow,
        SideButtonAction::CyclePerformance,
        SideButtonAction::ToggleRefreshRate,
        SideButtonAction::ToggleBuiltInDisplay,
        SideButtonAction::ToggleBacklight,
        SideButtonAction::None,
    ];

    pub fn key(self) -> &'static str {
        match self {
            SideButtonAction::ToggleWindow => "toggle_window",
            SideButtonAction::CyclePerformance => "cycle_performance",
            SideButtonAction::ToggleRefreshRate => "toggle_refresh_rate",
            SideButtonAction::ToggleBuiltInDisplay => "toggle_builtin_display",
            SideButtonAction::ToggleBacklight => "toggle_backlight",
            SideButtonAction::None => "none",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SideButtonAction::ToggleWindow => "Toggle UI",
            SideButtonAction::CyclePerformance => "Cycle Mode",
            SideButtonAction::ToggleRefreshRate => "Toggle Hz",
            SideButtonAction::ToggleBuiltInDisplay => "Toggle Panel",
            SideButtonAction::ToggleBacklight => "Backlight",
            SideButtonAction::None => "Off",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
            "toggle_window" | "togglewindow" | "ui" | "window" => Some(Self::ToggleWindow),
            "cycle_performance" | "cycleperformance" | "cycle_mode" | "mode" => {
                Some(Self::CyclePerformance)
            }
            "toggle_refresh_rate" | "togglerefreshrate" | "toggle_hz" | "hz" => {
                Some(Self::ToggleRefreshRate)
            }
            "toggle_builtin_display"
            | "togglebuiltindisplay"
            | "toggle_panel"
            | "panel"
            | "display" => Some(Self::ToggleBuiltInDisplay),
            "toggle_backlight" | "togglebacklight" | "backlight" => Some(Self::ToggleBacklight),
            "none" | "off" | "disabled" => Some(Self::None),
            _ => None,
        }
    }
}

/// Clamps battery charge cap percentage safely to ASUS EC bounds (`40..=100`).
pub fn clamp_battery_limit(limit: u8) -> u8 {
    limit.clamp(40, 100)
}

/// Clamps CPU Curve Optimizer undervolt steps safely (`-40..=0`).
pub fn clamp_cpu_undervolt(v: i32) -> i32 {
    v.clamp(-40, 0)
}

/// Clamps iGPU Curve Optimizer undervolt steps safely (`-30..=0`).
pub fn clamp_igpu_undervolt(v: i32) -> i32 {
    v.clamp(-30, 0)
}

/// Clamps CPU thermal limit safely (`60..=95` °C).
pub fn clamp_temp_limit(v: u32) -> u32 {
    v.clamp(60, 95)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeProfile {
    pub apply_power: bool,
    pub spl_watts: u32,
    pub sppt_watts: u32,
    pub fppt_watts: u32,
    pub apply_smu: bool,
    pub cpu_undervolt: i32,
    pub igpu_undervolt: i32,
    pub cpu_temp_limit: u32,
    pub apply_fans: bool,
    pub cpu_fan: FanCurve,
    pub gpu_fan: FanCurve,
    pub hysteresis_up: u8,
    pub hysteresis_down: u8,
    pub cpu_boost: i32,
}

impl Default for ModeProfile {
    fn default() -> Self {
        Self::default_for(PerformanceMode::Balanced)
    }
}

impl ModeProfile {
    pub fn default_for(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Silent => Self {
                apply_power: true,
                spl_watts: 35,
                sppt_watts: 45,
                fppt_watts: 55,
                apply_smu: false,
                cpu_undervolt: 0,
                igpu_undervolt: 0,
                cpu_temp_limit: 95,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                gpu_fan: FanCurve::default_gpu(mode),
                hysteresis_up: 4,
                hysteresis_down: 4,
                cpu_boost: 0,
            },
            PerformanceMode::Balanced => Self {
                apply_power: true,
                spl_watts: 50,
                sppt_watts: 62,
                fppt_watts: 84,
                apply_smu: false,
                cpu_undervolt: 0,
                igpu_undervolt: 0,
                cpu_temp_limit: 95,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                gpu_fan: FanCurve::default_gpu(mode),
                hysteresis_up: 4,
                hysteresis_down: 4,
                cpu_boost: 4,
            },
            PerformanceMode::Turbo => Self {
                apply_power: true,
                spl_watts: 70,
                sppt_watts: 80,
                fppt_watts: 93,
                apply_smu: false,
                cpu_undervolt: 0,
                igpu_undervolt: 0,
                cpu_temp_limit: 95,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                gpu_fan: FanCurve::default_gpu(mode),
                hysteresis_up: 4,
                hysteresis_down: 4,
                cpu_boost: 2,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Z13Config {
    pub active_mode: PerformanceMode,
    pub mode_on_battery: PerformanceMode,
    pub mode_on_barrel: PerformanceMode,
    pub mode_on_usbc: PerformanceMode,
    pub separate_usbc_profile: bool,
    pub gpu_mode: GpuMode,
    pub profiles: BTreeMap<String, ModeProfile>,
    pub charge_limit: u8,
    pub charge_full_once: bool,
    pub auto_refresh_rate: bool,
    pub min_refresh_rate: u32,
    pub max_refresh_rate: u32,
    pub overdrive: bool,
    pub keyboard_brightness: u8,
    pub aura_mode: AuraMode,
    pub aura_speed: AuraSpeed,
    pub aura_color1: [u8; 3],
    pub aura_color2: [u8; 3],
    pub rear_mode: AuraMode,
    pub rear_color: [u8; 3],
    pub aura_power: AuraPowerConfig,
    pub fn_lock: bool,
    pub boot_sound: bool,
    pub status_led: bool,
    pub side_button_action: SideButtonAction,
    pub keep_awake: bool,
    pub auto_panel_off_on_ac_idle: bool,
    pub auto_panel_off_timeout_secs: u32,
    pub auto_panel_off_dim_rgb: bool,
}

impl Default for Z13Config {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        for mode in PerformanceMode::ALL {
            profiles.insert(mode.key().to_string(), ModeProfile::default_for(mode));
        }
        Self {
            active_mode: PerformanceMode::Balanced,
            mode_on_battery: PerformanceMode::Silent,
            mode_on_barrel: PerformanceMode::Turbo,
            mode_on_usbc: PerformanceMode::Balanced,
            separate_usbc_profile: true,
            gpu_mode: GpuMode::Standard,
            profiles,
            charge_limit: 80,
            charge_full_once: false,
            auto_refresh_rate: true,
            min_refresh_rate: 60,
            max_refresh_rate: 180,
            overdrive: true,
            keyboard_brightness: 2,
            aura_mode: AuraMode::Static,
            aura_speed: AuraSpeed::Normal,
            aura_color1: [255, 32, 32],
            aura_color2: [0, 180, 255],
            rear_mode: AuraMode::Static,
            rear_color: [255, 32, 32],
            aura_power: AuraPowerConfig::default(),
            fn_lock: false,
            boot_sound: false,
            status_led: true,
            side_button_action: SideButtonAction::ToggleWindow,
            keep_awake: false,
            auto_panel_off_on_ac_idle: true,
            auto_panel_off_timeout_secs: 0,
            auto_panel_off_dim_rgb: true,
        }
    }
}

impl Z13Config {
    pub fn path() -> PathBuf {
        hrpc_hal::config_dir().join("z13_hw.json")
    }

    pub fn ensure_profiles(&mut self) {
        for mode in PerformanceMode::ALL {
            self.profiles
                .entry(mode.key().to_string())
                .or_insert_with(|| ModeProfile::default_for(mode));
        }
        self.charge_limit = clamp_battery_limit(self.charge_limit);
        self.keyboard_brightness = self.keyboard_brightness.min(3);
    }

    pub fn profile(&self, mode: PerformanceMode) -> &ModeProfile {
        self.profiles
            .get(mode.key())
            .expect("profiles initialized for all modes")
    }

    pub fn profile_mut(&mut self, mode: PerformanceMode) -> &mut ModeProfile {
        self.ensure_profiles();
        self.profiles
            .get_mut(mode.key())
            .expect("profiles initialized for all modes")
    }

    /// Parses a legacy `GHelper-Z13/config.json` read-only without modifying it.
    pub fn import_legacy_json(raw: &str) -> Result<Self, String> {
        let clean = raw.trim_start_matches('\u{FEFF}');
        let mut cfg: Z13Config =
            serde_json::from_str(clean).map_err(|e| format!("parse legacy z13 config: {e}"))?;
        cfg.ensure_profiles();
        Ok(cfg)
    }

    fn legacy_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("GHelper-Z13").join("config.json"))
    }

    pub fn load() -> Self {
        let p = Self::path();
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(mut cfg) = serde_json::from_str::<Self>(raw.trim_start_matches('\u{FEFF}'))
        {
            cfg.ensure_profiles();
            return cfg;
        }

        // One-time read-only import from legacy GHelper-Z13 config if present.
        if let Some(lp) = Self::legacy_path()
            && lp.exists()
            && let Ok(raw) = fs::read_to_string(&lp)
            && let Ok(cfg) = Self::import_legacy_json(&raw)
        {
            let _ = cfg.save();
            return cfg;
        }

        Self::default()
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| format!("json: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &body).map_err(|e| format!("write tmp: {e}"))?;
        fs::rename(&tmp, path)
            .or_else(|_| fs::write(path, &body))
            .map_err(|e| format!("save: {e}"))
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fan_curve_acpi_round_trip_and_normalize() {
        let mut c = FanCurve::default_cpu(PerformanceMode::Balanced);
        let bytes = c.to_acpi_bytes();
        let parsed = FanCurve::from_acpi_bytes(&bytes).unwrap();
        assert_eq!(parsed, c);

        c.temps = [50, 48, 40, 60, 60, 70, 90, 120];
        c.speeds = [10, 20, 30, 40, 50, 60, 80, 140];
        c.normalize(false);
        assert!(c.temps.windows(2).all(|w| w[1] > w[0]));
        assert_eq!(c.speeds[7], 100);
    }

    #[test]
    fn tdp_and_battery_clamping() {
        assert_eq!(clamp_tdp_triplet(1, 20, 150), (MIN_WATTS, 20, MAX_WATTS));
        assert_eq!(clamp_tdp_triplet(60, 40, 50), (60, 60, 60));
        assert_eq!(clamp_battery_limit(10), 40);
        assert_eq!(clamp_battery_limit(80), 80);
        assert_eq!(clamp_battery_limit(120), 100);
    }

    #[test]
    fn z13_config_legacy_import_preserves_profiles() {
        let legacy = r#"{
            "active_mode": "Turbo",
            "mode_on_battery": "Silent",
            "mode_on_barrel": "Turbo",
            "mode_on_usbc": "Balanced",
            "separate_usbc_profile": true,
            "charge_limit": 80,
            "auto_refresh_rate": true,
            "min_refresh_rate": 48,
            "max_refresh_rate": 180,
            "overdrive": true,
            "keyboard_brightness": 2,
            "aura_mode": "Static",
            "aura_speed": "Normal",
            "aura_color1": [255, 32, 32],
            "rear_mode": "Static",
            "rear_color": [255, 32, 32],
            "profiles": {
                "turbo": {
                    "apply_power": true,
                    "spl_watts": 93,
                    "sppt_watts": 93,
                    "fppt_watts": 93,
                    "apply_fans": false,
                    "cpu_fan": { "temps": [30,63,68,72,76,80,84,98], "speeds": [17,26,34,41,52,67,81,90] },
                    "gpu_fan": { "temps": [30,63,68,72,76,80,84,98], "speeds": [22,31,38,45,57,71,85,95] },
                    "hysteresis_up": 4,
                    "hysteresis_down": 4,
                    "cpu_boost": 4
                }
            }
        }"#;
        let cfg = Z13Config::import_legacy_json(legacy).unwrap();
        assert_eq!(cfg.active_mode, PerformanceMode::Turbo);
        assert_eq!(cfg.charge_limit, 80);
        assert_eq!(cfg.min_refresh_rate, 48);
        assert_eq!(cfg.max_refresh_rate, 180);
        assert_eq!(cfg.profile(PerformanceMode::Turbo).spl_watts, 93);
        assert_eq!(cfg.profile(PerformanceMode::Silent).spl_watts, 35);
    }

    #[test]
    fn side_button_and_smu_clamping() {
        assert_eq!(
            SideButtonAction::parse("toggle_builtin_display"),
            Some(SideButtonAction::ToggleBuiltInDisplay)
        );
        assert_eq!(
            SideButtonAction::parse("CyclePerformance"),
            Some(SideButtonAction::CyclePerformance)
        );
        assert_eq!(SideButtonAction::parse("off"), Some(SideButtonAction::None));
        assert_eq!(SideButtonAction::parse("bogus"), None);

        assert_eq!(clamp_cpu_undervolt(-60), -40);
        assert_eq!(clamp_cpu_undervolt(5), 0);
        assert_eq!(clamp_cpu_undervolt(-20), -20);
        assert_eq!(clamp_igpu_undervolt(-45), -30);
        assert_eq!(clamp_igpu_undervolt(10), 0);
        assert_eq!(clamp_temp_limit(40), 60);
        assert_eq!(clamp_temp_limit(105), 95);
        assert_eq!(clamp_temp_limit(85), 85);
    }

    #[test]
    fn legacy_import_ignores_tv_wake_and_imports_smu_and_side_button() {
        let legacy = r#"{
            "active_mode": "Balanced",
            "side_button_action": "ToggleBuiltInDisplay",
            "keep_awake": true,
            "tv_wake": { "enabled": true, "mac": "AA:BB:CC:DD:EE:FF" },
            "profiles": {
                "balanced": {
                    "apply_power": true,
                    "spl_watts": 60,
                    "sppt_watts": 70,
                    "fppt_watts": 85,
                    "apply_smu": true,
                    "cpu_undervolt": -18,
                    "igpu_undervolt": -10,
                    "cpu_temp_limit": 88
                }
            }
        }"#;
        let cfg = Z13Config::import_legacy_json(legacy).unwrap();
        assert_eq!(cfg.side_button_action, SideButtonAction::ToggleBuiltInDisplay);
        assert!(cfg.keep_awake);
        let p = cfg.profile(PerformanceMode::Balanced);
        assert!(p.apply_smu);
        assert_eq!(p.cpu_undervolt, -18);
        assert_eq!(p.igpu_undervolt, -10);
        assert_eq!(p.cpu_temp_limit, 88);
    }

    #[test]
    fn auto_panel_off_defaults_and_roundtrip() {
        let def = Z13Config::default();
        assert!(def.auto_panel_off_on_ac_idle);
        assert_eq!(def.auto_panel_off_timeout_secs, 0);
        assert!(def.auto_panel_off_dim_rgb);

        let raw = serde_json::to_string(&def).unwrap();
        let parsed: Z13Config = serde_json::from_str(&raw).unwrap();
        assert!(parsed.auto_panel_off_on_ac_idle);
        assert_eq!(parsed.auto_panel_off_timeout_secs, 0);
        assert!(parsed.auto_panel_off_dim_rgb);
    }
}
