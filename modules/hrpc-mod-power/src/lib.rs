//! Generic Wall Power Measurement & Fuzzy Inference HRPC Module.

pub mod engine;

use engine::{
    PlatformProfile, PowerTelemetryInput, SupplyMode, WallPathMode, WallPowerEstimate,
    WallPowerTracker,
};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlatformPreset {
    #[default]
    Desktop9800x3d,
    RogAllyX,
    RogFlowZ13,
    GenericDesktop,
    AppleSiliconDesktop,
    ArmSbc,
}

impl PlatformPreset {
    pub fn to_profile(self, psu_rated_w: f32) -> PlatformProfile {
        let mut p = match self {
            PlatformPreset::Desktop9800x3d => PlatformProfile::desktop_9800x3d_rtx5070ti(),
            PlatformPreset::RogAllyX => PlatformProfile::rog_ally_x(),
            PlatformPreset::RogFlowZ13 => PlatformProfile::rog_flow_z13(),
            PlatformPreset::GenericDesktop => PlatformProfile::generic_desktop(),
            PlatformPreset::AppleSiliconDesktop => PlatformProfile::apple_silicon_desktop(),
            PlatformPreset::ArmSbc => PlatformProfile::arm_sbc(),
        };
        if psu_rated_w > 0.0 {
            p.psu_rated_w = psu_rated_w;
        }
        p
    }
}

fn default_true() -> bool {
    true
}

fn parse_supply_mode(s: &str) -> Option<SupplyMode> {
    match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "atx_80plus_gold" | "atxpsu80plusgold" | "gold" => Some(SupplyMode::AtxPsu80PlusGold),
        "atx_80plus_platinum" | "atxpsu80plusplatinum" | "platinum" => {
            Some(SupplyMode::AtxPsu80PlusPlatinum)
        }
        "usb_c_pd" | "usbcpd" | "pd" => Some(SupplyMode::UsbCPd),
        "barrel" | "barrel_adapter" | "barreladapter" => Some(SupplyMode::BarrelAdapter),
        "battery" | "dc" => Some(SupplyMode::Battery),
        _ => None,
    }
}

fn parse_wall_path(s: &str) -> Option<WallPathMode> {
    match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "direct_outlet" | "directoutlet" | "direct" => Some(WallPathMode::DirectOutlet),
        "surge_protector" | "surgeprotector" | "surge" => Some(WallPathMode::SurgeProtector),
        "line_interactive_ups" | "lineinteractiveups" | "ups" => {
            Some(WallPathMode::LineInteractiveUps)
        }
        _ => None,
    }
}

fn parse_preset(s: &str) -> Option<PlatformPreset> {
    match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "desktop_9800x3d" | "desktop9800x3d" | "9800x3d" => Some(PlatformPreset::Desktop9800x3d),
        "rog_ally_x" | "rogallyx" | "ally_x" => Some(PlatformPreset::RogAllyX),
        "rog_flow_z13" | "rogflowz13" | "flow_z13" => Some(PlatformPreset::RogFlowZ13),
        "generic_desktop" | "genericdesktop" | "generic" => Some(PlatformPreset::GenericDesktop),
        "apple_silicon_desktop" | "applesilicondesktop" | "mac_mini" | "apple_silicon" => {
            Some(PlatformPreset::AppleSiliconDesktop)
        }
        "arm_sbc" | "armsbc" | "sbc" | "rpi" => Some(PlatformPreset::ArmSbc),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerModuleConfig {
    pub preset: PlatformPreset,
    pub supply: SupplyMode,
    pub wall_path: WallPathMode,
    pub psu_rated_w: f32,
    pub peripherals_w: f32,
    pub kwh_cost_cents: f32,
    #[serde(default = "default_true")]
    pub allow_fuzzy_inference: bool,
}

impl Default for PowerModuleConfig {
    fn default() -> Self {
        Self {
            preset: PlatformPreset::Desktop9800x3d,
            supply: SupplyMode::AtxPsu80PlusGold,
            wall_path: WallPathMode::SurgeProtector,
            psu_rated_w: 850.0,
            peripherals_w: 8.0,
            kwh_cost_cents: 14.0,
            allow_fuzzy_inference: true,
        }
    }
}

impl PowerModuleConfig {
    pub fn from_hrpc_config(cfg: &hrpc_core::HrpcConfig, default_preset: PlatformPreset) -> Self {
        let mut out = Self {
            preset: default_preset,
            psu_rated_w: default_preset.to_profile(0.0).psu_rated_w,
            peripherals_w: if matches!(
                default_preset,
                PlatformPreset::AppleSiliconDesktop | PlatformPreset::ArmSbc
            ) {
                0.0
            } else {
                8.0
            },
            ..Self::default()
        };
        if let Some(s) = cfg.module_str("power", "preset").and_then(parse_preset) {
            out.preset = s;
            out.psu_rated_w = s.to_profile(0.0).psu_rated_w;
            if s == PlatformPreset::AppleSiliconDesktop {
                out.peripherals_w = 0.0;
            }
        }
        if let Some(s) = cfg
            .module_str("power", "supply_mode")
            .or_else(|| cfg.module_str("power", "supply"))
            .and_then(parse_supply_mode)
        {
            out.supply = s;
        }
        if let Some(w) = cfg.module_str("power", "wall_path").and_then(parse_wall_path) {
            out.wall_path = w;
        }
        if let Some(r) = cfg.module_f64("power", "psu_rated_w")
            && r > 0.0
        {
            out.psu_rated_w = r as f32;
        }
        if let Some(p) = cfg.module_f64("power", "peripherals_w")
            && p >= 0.0
        {
            out.peripherals_w = p as f32;
        }
        if let Some(k) = cfg.module_f64("power", "kwh_cost_cents")
            && k >= 0.0
        {
            out.kwh_cost_cents = k as f32;
        }
        if let Some(f) = cfg.module_bool("power", "allow_fuzzy_inference") {
            out.allow_fuzzy_inference = f;
        }
        out
    }

    pub fn from_toml_strings(
        preset: PlatformPreset,
        supply_mode: &str,
        wall_path: &str,
        psu_rated_w: f32,
    ) -> Self {
        let mut cfg = Self {
            preset,
            allow_fuzzy_inference: true,
            ..Default::default()
        };
        if let Some(s) = parse_supply_mode(supply_mode) {
            cfg.supply = s;
        } else {
            cfg.supply = preset.to_profile(0.0).default_supply;
        }
        if let Some(w) = parse_wall_path(wall_path) {
            cfg.wall_path = w;
        }
        cfg.psu_rated_w = if psu_rated_w > 0.0 {
            psu_rated_w
        } else {
            preset.to_profile(0.0).psu_rated_w
        };
        cfg
    }
}

struct PowerInner {
    cfg: PowerModuleConfig,
    tracker: WallPowerTracker,
    last_estimate: Option<WallPowerEstimate>,
}

/// Shared handle so `telemetry` (or any HAL provider) can feed live sensor watts into `power`.
pub struct PowerModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
    inner: Mutex<PowerInner>,
}

impl PowerModule {
    pub fn new(cfg: PowerModuleConfig) -> Arc<Self> {
        let tracker = WallPowerTracker::new(cfg.preset.to_profile(cfg.psu_rated_w));
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            inner: Mutex::new(PowerInner {
                cfg,
                tracker,
                last_estimate: None,
            }),
        })
    }

    pub fn ingest(&self, mut input: PowerTelemetryInput) -> Option<WallPowerEstimate> {
        if !self.running.load(Ordering::Relaxed) {
            return None;
        }
        let mut inner = self.inner.lock();
        input.supply = inner.cfg.supply;
        input.wall_path = inner.cfg.wall_path;
        if input.allow_fuzzy_inference.is_none() {
            input.allow_fuzzy_inference = Some(inner.cfg.allow_fuzzy_inference);
        }
        if input.peripherals_w <= 0.0 {
            input.peripherals_w = inner.cfg.peripherals_w;
        }
        let est = inner.tracker.update(&input);
        inner.last_estimate = Some(est.clone());
        Some(est)
    }

    pub fn apply_config(&self, cfg: PowerModuleConfig) {
        let mut inner = self.inner.lock();
        inner.tracker = WallPowerTracker::new(cfg.preset.to_profile(cfg.psu_rated_w));
        inner.cfg = cfg;
    }

    /// Updates live supply source (e.g. `UsbCPd` <-> `Battery`) without resetting session Wh.
    pub fn set_supply(&self, supply: SupplyMode) {
        let mut inner = self.inner.lock();
        inner.cfg.supply = supply;
    }

    pub fn is_battery_supply(&self) -> bool {
        self.inner.lock().cfg.supply == SupplyMode::Battery
    }

    pub fn status_json(&self) -> Value {
        let inner = self.inner.lock();
        let est = inner.last_estimate.as_ref().map(|e| {
            let cost_day = e.daily_kwh * (inner.cfg.kwh_cost_cents / 100.0);
            json!({
                "wall_w": e.wall_w,
                "wall_low_w": e.wall_low_w,
                "wall_high_w": e.wall_high_w,
                "confidence": e.confidence.label(),
                "psu_efficiency_pct": e.psu_efficiency * 100.0,
                "end_to_end_efficiency_pct": e.end_to_end_efficiency * 100.0,
                "session_wh": e.session_wh,
                "daily_kwh": e.daily_kwh,
                "projected_daily_cost_usd": cost_day,
                "breakdown": {
                    "apu_w": e.breakdown.apu_w,
                    "dgpu_w": e.breakdown.dgpu_w,
                    "board_and_ram_w": e.breakdown.board_and_ram_w,
                    "fans_w": e.breakdown.fans_w,
                    "peripherals_w": e.breakdown.peripherals_w,
                    "vrm_loss_w": e.breakdown.vrm_loss_w,
                    "cable_and_mobo_loss_w": e.breakdown.cable_and_mobo_loss_w,
                    "psu_loss_w": e.breakdown.psu_loss_w,
                    "outlet_and_cord_loss_w": e.breakdown.outlet_and_cord_loss_w,
                }
            })
        });
        json!({
            "config": inner.cfg,
            "estimate": est,
        })
    }
}

impl HrpcModule for PowerModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "power".into(),
            name: "Wall Power Estimator".into(),
            category: "Power / Telemetry".into(),
            version: "0.1.0".into(),
            description: "Full silicon-to-wall loss-chain wattage estimator (VRM, cable/mobo, PSU/PD, outlet/UPS) with fuzzy thermal/fan inference.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "wall_estimate".into(),
            "topology_config".into(),
            "session_kwh".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Active {
            ModuleState::Active
        } else {
            ModuleState::Standby
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "power.status" => Ok(self.status_json()),
            "power.reset_session" => {
                let mut inner = self.inner.lock();
                inner.tracker = WallPowerTracker::new(inner.cfg.preset.to_profile(inner.cfg.psu_rated_w));
                inner.last_estimate = None;
                Ok(json!({ "reset": true }))
            }
            "power.configure" => {
                let next: PowerModuleConfig = {
                    let cur = self.inner.lock().cfg.clone();
                    serde_json::from_value(params.clone()).unwrap_or_else(|_| {
                        let mut c = cur;
                        if let Some(s) = params.get("supply").and_then(|v| serde_json::from_value(v.clone()).ok()) {
                            c.supply = s;
                        }
                        if let Some(w) = params.get("wall_path").and_then(|v| serde_json::from_value(v.clone()).ok()) {
                            c.wall_path = w;
                        }
                        if let Some(p) = params.get("preset").and_then(|v| serde_json::from_value(v.clone()).ok()) {
                            c.preset = p;
                        }
                        if let Some(r) = params.get("psu_rated_w").and_then(|v| v.as_f64()) {
                            c.psu_rated_w = r as f32;
                        }
                        if let Some(pp) = params.get("peripherals_w").and_then(|v| v.as_f64()) {
                            c.peripherals_w = pp as f32;
                        }
                        if let Some(k) = params.get("kwh_cost_cents").and_then(|v| v.as_f64()) {
                            c.kwh_cost_cents = k as f32;
                        }
                        if let Some(f) = params.get("allow_fuzzy_inference").and_then(|v| v.as_bool()) {
                            c.allow_fuzzy_inference = f;
                        }
                        c
                    })
                };
                self.apply_config(next);
                Ok(self.status_json())
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_wall_power_estimate_runs() {
        let m = PowerModule::new(PowerModuleConfig::default());
        m.start(SlotRole::Active).unwrap();
        let est = m
            .ingest(PowerTelemetryInput {
                apu_package_w: Some(65.0),
                dgpu_power_w: Some(120.0),
                cpu_temp_c: Some(58.0),
                fan_rpms: vec![1200, 900, 2200],
                ..Default::default()
            })
            .unwrap();
        assert!(est.wall_w > 185.0);
        assert!(est.wall_high_w >= est.wall_low_w);
    }

    #[test]
    fn ally_x_fuzzy_power_estimate_runs() {
        let m = PowerModule::new(PowerModuleConfig {
            preset: PlatformPreset::RogAllyX,
            supply: SupplyMode::Battery,
            wall_path: WallPathMode::DirectOutlet,
            psu_rated_w: 100.0,
            peripherals_w: 0.0,
            kwh_cost_cents: 14.0,
            allow_fuzzy_inference: true,
        });
        m.start(SlotRole::Active).unwrap();
        let est = m
            .ingest(PowerTelemetryInput {
                apu_package_w: None,
                cpu_temp_c: Some(62.0),
                fan_rpms: vec![3400],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(est.wall_w, 0.0);
        assert!(est.breakdown.dc_system_w > 5.0);
    }

    #[test]
    fn generic_desktop_650w_rtx4060_config_and_estimate() {
        let toml_raw = r#"
[modules.power]
enabled = true
supply_mode = "atx_80plus_gold"
psu_rated_w = 650.0
wall_path = "surge_protector"
allow_fuzzy_inference = true
"#;
        let hrpc_cfg = hrpc_core::HrpcConfig::from_toml_str(toml_raw).unwrap();
        let pcfg = PowerModuleConfig::from_hrpc_config(&hrpc_cfg, PlatformPreset::GenericDesktop);
        assert_eq!(pcfg.preset, PlatformPreset::GenericDesktop);
        assert_eq!(pcfg.supply, SupplyMode::AtxPsu80PlusGold);
        assert_eq!(pcfg.wall_path, WallPathMode::SurgeProtector);
        assert_eq!(pcfg.psu_rated_w, 650.0);
        assert!(pcfg.allow_fuzzy_inference);

        let m = PowerModule::new(pcfg);
        m.start(SlotRole::Active).unwrap();
        let est = m
            .ingest(PowerTelemetryInput {
                apu_package_w: None,
                dgpu_power_w: Some(55.0),
                configured_tdp_w: Some(65.0),
                cpu_temp_c: Some(50.0),
                cpu_util_pct: Some(15.0),
                ..Default::default()
            })
            .unwrap();
        assert!(est.inferred_apu);
        assert_eq!(est.breakdown.dgpu_w, 55.0);
        assert!(est.wall_w > est.breakdown.dgpu_w);
        assert!(est.wall_high_w > est.wall_low_w);
    }

    #[test]
    fn set_supply_preserves_session_wh() {
        let m = PowerModule::new(PowerModuleConfig::from_toml_strings(
            PlatformPreset::RogAllyX,
            "usb_c_pd",
            "direct_outlet",
            100.0,
        ));
        m.start(SlotRole::Active).unwrap();
        let e1 = m
            .ingest(PowerTelemetryInput {
                apu_package_w: Some(20.0),
                cpu_temp_c: Some(60.0),
                ..Default::default()
            })
            .unwrap();
        assert!(e1.wall_w > 0.0);
        let wh_before = e1.session_wh;

        m.set_supply(SupplyMode::Battery);
        let e2 = m
            .ingest(PowerTelemetryInput {
                apu_package_w: Some(15.0),
                cpu_temp_c: Some(55.0),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(e2.wall_w, 0.0);
        assert!(e2.session_wh >= wh_before);
    }

    #[test]
    fn apple_silicon_desktop_barrel_155w_idle_and_load() {
        let raw = r#"
[modules.power]
enabled = true
supply_mode = "barrel"
psu_rated_w = 155.0
wall_path = "direct_outlet"
allow_fuzzy_inference = true
"#;
        let cfg = hrpc_core::HrpcConfig::from_toml_str(raw).unwrap();
        let pcfg = PowerModuleConfig::from_hrpc_config(&cfg, PlatformPreset::AppleSiliconDesktop);
        assert_eq!(pcfg.preset, PlatformPreset::AppleSiliconDesktop);
        assert_eq!(pcfg.supply, SupplyMode::BarrelAdapter);
        assert_eq!(pcfg.wall_path, WallPathMode::DirectOutlet);
        assert_eq!(pcfg.psu_rated_w, 155.0);

        let m = PowerModule::new(pcfg);
        m.start(SlotRole::Active).unwrap();
        let idle = m
            .ingest(PowerTelemetryInput {
                apu_package_w: None,
                cpu_temp_c: Some(38.0),
                cpu_util_pct: Some(6.0),
                ..Default::default()
            })
            .unwrap();
        assert!(idle.wall_w >= 5.0 && idle.wall_w <= 15.0, "idle wall={}", idle.wall_w);

        let load = m
            .ingest(PowerTelemetryInput {
                apu_package_w: Some(28.0),
                dgpu_power_w: Some(8.0),
                cpu_temp_c: Some(72.0),
                cpu_util_pct: Some(85.0),
                ..Default::default()
            })
            .unwrap();
        assert!(load.wall_w >= 35.0 && load.wall_w <= 60.0, "load wall={}", load.wall_w);
    }
}
