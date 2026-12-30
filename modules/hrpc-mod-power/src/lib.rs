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
}

impl PlatformPreset {
    pub fn to_profile(self, psu_rated_w: f32) -> PlatformProfile {
        let mut p = match self {
            PlatformPreset::Desktop9800x3d => PlatformProfile::desktop_9800x3d_rtx5070ti(),
            PlatformPreset::RogAllyX => PlatformProfile::rog_ally_x(),
            PlatformPreset::RogFlowZ13 => PlatformProfile::rog_flow_z13(),
            PlatformPreset::GenericDesktop => PlatformProfile::generic_desktop(),
        };
        if psu_rated_w > 0.0 {
            p.psu_rated_w = psu_rated_w;
        }
        p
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
        }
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
}
