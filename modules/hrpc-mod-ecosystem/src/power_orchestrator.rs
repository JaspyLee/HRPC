//! `power_orchestrator` — Wake-on-Intent, Auto-Sleep & Circuit Governor.
//!
//! Monitors total fleet wattage against a configurable circuit limit and backup battery SoC,
//! flags idle-waste desktops, and brokers Wake-on-LAN via any online `wake_broker` node.

use crate::ctx::{basic_descriptor, load_json, save_json, state_dir, EcosystemContext};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerOrchestratorConfig {
    pub circuit_limit_w: f32,
    pub warn_pct: f32,
    pub off_grid_shed_soc_pct: f32,
    pub idle_waste_threshold_w: f32,
    pub auto_sleep_enabled: bool,
    pub idle_sleep_mins: u32,
    pub kwh_rate_usd: f32,
}

impl Default for PowerOrchestratorConfig {
    fn default() -> Self {
        Self {
            circuit_limit_w: 1440.0,
            warn_pct: 80.0,
            off_grid_shed_soc_pct: 35.0,
            idle_waste_threshold_w: 80.0,
            auto_sleep_enabled: false,
            idle_sleep_mins: 45,
            kwh_rate_usd: 0.14,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PowerOrchState {
    #[serde(default)]
    config: PowerOrchestratorConfig,
}

pub struct PowerOrchestratorModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<PowerOrchState>,
    running: AtomicBool,
}

impl PowerOrchestratorModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = state_dir().join("power_orchestrator.json");
        let st = load_json(&p);
        Arc::new(Self {
            ctx,
            path: Some(p),
            state: Mutex::new(st),
            running: AtomicBool::new(false),
        })
    }

    fn persist(&self, st: &PowerOrchState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }

    pub fn evaluate(&self) -> Value {
        let cfg = self.state.lock().config.clone();
        let mut nodes = Vec::new();
        let mut total_w = 0.0f32;
        let mut idle_waste_w = 0.0f32;
        let mut idle_waste_nodes = Vec::new();
        let mut energy_grid: Option<bool> = None;
        let mut energy_soc: Option<f32> = None;
        let mut wake_broker: Option<String> = None;

        // Inspect local + online peers
        let mut targets: Vec<(String, bool, bool, bool, bool)> = vec![(
            "local".into(),
            self.ctx.local_has_module("power"),
            self.ctx.local_has_module("telemetry"),
            self.ctx.local_has_module("energy"),
            self.ctx.local_has_module("wake_broker"),
        )];
        for p in self.ctx.online_peers() {
            targets.push((
                p.name.clone(),
                EcosystemContext::peer_has_module(&p, "power"),
                EcosystemContext::peer_has_module(&p, "telemetry"),
                EcosystemContext::peer_has_module(&p, "energy"),
                EcosystemContext::peer_has_module(&p, "wake_broker"),
            ));
        }

        for (tgt, has_pwr, has_tel, has_en, has_wb) in targets {
            let display_name = if tgt == "local" {
                self.ctx.hostname.clone()
            } else {
                tgt.clone()
            };
            if has_wb && wake_broker.is_none() {
                wake_broker = Some(display_name.clone());
            }
            let wall_w = if has_pwr {
                self.ctx
                    .call_target(&tgt, "power.status", json!({}), 2200)
                    .ok()
                    .and_then(|v| v.pointer("/estimate/wall_w").and_then(|x| x.as_f64()))
                    .map(|x| x as f32)
            } else {
                None
            };
            let gpu_pct = if has_tel {
                self.ctx
                    .call_target(&tgt, "telemetry.snapshot", json!({}), 2200)
                    .ok()
                    .and_then(|v| v.pointer("/gpu/util_pct").and_then(|x| x.as_f64()))
                    .map(|x| x as f32)
            } else {
                None
            };
            if has_en && energy_soc.is_none() {
                if let Ok(en) = self.ctx.call_target(&tgt, "energy.status", json!({}), 2200) {
                    energy_soc = en
                        .pointer("/snapshot/soc_pct")
                        .and_then(|x| x.as_f64())
                        .map(|x| x as f32);
                    energy_grid = en
                        .pointer("/snapshot/grid_present")
                        .and_then(|x| x.as_bool());
                }
            }
            let w = wall_w.unwrap_or(0.0);
            total_w += w;
            let is_idle_waste = w >= cfg.idle_waste_threshold_w && gpu_pct.unwrap_or(0.0) <= 3.0;
            if is_idle_waste {
                idle_waste_w += w;
                idle_waste_nodes.push(display_name.clone());
            }
            nodes.push(json!({
                "node": display_name,
                "online": true,
                "wall_w": (w * 10.0).round() / 10.0,
                "gpu_util_pct": gpu_pct,
                "idle_waste": is_idle_waste,
            }));
        }

        // Include offline peers so UI can show 1-tap Wake buttons.
        for p in self.ctx.all_peers() {
            if !p.online {
                nodes.push(json!({
                    "node": p.name,
                    "online": false,
                    "wall_w": 0.0,
                    "idle_waste": false,
                    "can_wake": wake_broker.is_some(),
                }));
            }
        }

        let circuit_pct = if cfg.circuit_limit_w > 0.0 {
            (total_w / cfg.circuit_limit_w * 100.0 * 10.0).round() / 10.0
        } else {
            0.0
        };
        let headroom_w = ((cfg.circuit_limit_w - total_w).max(0.0) * 10.0).round() / 10.0;
        let monthly_idle_cost = (idle_waste_w / 1000.0) * 24.0 * 30.0 * cfg.kwh_rate_usd;

        let mut recommendations = Vec::new();
        if circuit_pct >= cfg.warn_pct {
            recommendations.push(format!(
                "Circuit load at {circuit_pct:.1}% ({total_w:.0}W / {:.0}W) — defer heavy GPU bursts.",
                cfg.circuit_limit_w
            ));
        }
        if energy_grid == Some(false) {
            if let Some(soc) = energy_soc {
                if soc <= cfg.off_grid_shed_soc_pct {
                    recommendations.push(format!(
                        "Off-grid battery low ({soc:.1}%) — activate Off-Grid Survival scene."
                    ));
                } else {
                    recommendations.push(format!(
                        "Running off-grid ({soc:.1}% SoC) — sleep idle desktops to extend runtime."
                    ));
                }
            }
        }
        if !idle_waste_nodes.is_empty() {
            recommendations.push(format!(
                "Idle desktops drawing ~{idle_waste_w:.0}W (${monthly_idle_cost:.2}/mo): {}.",
                idle_waste_nodes.join(", ")
            ));
        }

        json!({
            "ok": true,
            "total_wall_w": (total_w * 10.0).round() / 10.0,
            "circuit_limit_w": cfg.circuit_limit_w,
            "circuit_pct": circuit_pct,
            "headroom_w": headroom_w,
            "idle_waste_w": (idle_waste_w * 10.0).round() / 10.0,
            "idle_waste_nodes": idle_waste_nodes,
            "est_monthly_idle_cost_usd": (monthly_idle_cost * 100.0).round() / 100.0,
            "energy_grid": energy_grid,
            "energy_soc_pct": energy_soc,
            "wake_broker": wake_broker,
            "nodes": nodes,
            "recommendations": recommendations,
            "config": cfg,
        })
    }
}

impl HrpcModule for PowerOrchestratorModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "power_orchestrator",
            "Power Orchestrator",
            "Wake-on-Intent brokering, idle-waste detection, and 15A circuit / battery governance.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["power_orchestrator".into(), "wake_on_intent".into(), "circuit_governor".into()]
    }

    fn state(&self) -> ModuleState {
        if self.running.load(Ordering::Relaxed) {
            ModuleState::Active
        } else {
            ModuleState::Stopped
        }
    }

    fn start(&self, _role: SlotRole) -> Result<(), String> {
        self.running.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "power_orchestrator.status" | "power_orchestrator.evaluate" => Ok(self.evaluate()),
            "power_orchestrator.ensure_awake" => {
                let target = params.get("target").and_then(|v| v.as_str()).map(str::trim);
                let cap = params.get("capability").and_then(|v| v.as_str()).map(str::trim);

                if let Some(c) = cap {
                    if self.ctx.local_has_module(c) {
                        return Ok(json!({ "ok": true, "status": "already_online", "node": self.ctx.hostname, "capability": c }));
                    }
                    if let Some(p) = self.ctx.find_peer_with_module(c) {
                        return Ok(json!({ "ok": true, "status": "already_online", "node": p.name, "capability": c }));
                    }
                }
                if let Some(t) = target {
                    if t.eq_ignore_ascii_case("local") || t.eq_ignore_ascii_case(&self.ctx.hostname) {
                        return Ok(json!({ "ok": true, "status": "already_online", "node": self.ctx.hostname }));
                    }
                    if let Some(p) = self.ctx.resolve_peer(t)
                        && p.online
                    {
                        return Ok(json!({ "ok": true, "status": "already_online", "node": p.name }));
                    }
                }

                let broker_target = if self.ctx.local_has_module("wake_broker") {
                    Some("local".to_string())
                } else {
                    self.ctx.find_peer_with_module("wake_broker").map(|p| p.name)
                };
                let Some(broker) = broker_target else {
                    return Ok(json!({
                        "ok": false,
                        "status": "no_wake_broker",
                        "message": "No online wake_broker node available to send Wake-on-LAN."
                    }));
                };
                let wake_name = target.or(cap).unwrap_or("unknown");
                let res = self
                    .ctx
                    .call_target(&broker, "wake_broker.wake", json!({ "name": wake_name }), 4000);
                Ok(json!({
                    "ok": res.is_ok(),
                    "status": if res.is_ok() { "waking" } else { "wake_failed" },
                    "broker": if broker == "local" { self.ctx.hostname.clone() } else { broker },
                    "target": wake_name,
                    "eta_secs": 15,
                    "detail": res.err(),
                }))
            }
            "power_orchestrator.sleep_node" => {
                let target = params
                    .get("target")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'target'")?;
                let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                if !force {
                    let quiet = self
                        .ctx
                        .call_target(target, "compute.quiesce_status", json!({}), 2000)
                        .ok()
                        .and_then(|v| v.get("quiesced").and_then(|b| b.as_bool()))
                        .unwrap_or(false);
                    if quiet {
                        return Err(format!("refusing to sleep '{target}': active workload detected (pass force=true to override)"));
                    }
                }
                let r = self
                    .ctx
                    .call_target(target, "ops.suspend", json!({}), 3000)
                    .or_else(|_| self.ctx.call_target(target, "ops.sleep", json!({}), 3000))?;
                Ok(json!({ "ok": true, "target": target, "result": r }))
            }
            "power_orchestrator.configure" => {
                let mut st = self.state.lock();
                if let Some(w) = params.get("circuit_limit_w").and_then(|v| v.as_f64()) {
                    st.config.circuit_limit_w = (w as f32).clamp(200.0, 4800.0);
                }
                if let Some(p) = params.get("warn_pct").and_then(|v| v.as_f64()) {
                    st.config.warn_pct = (p as f32).clamp(20.0, 99.0);
                }
                if let Some(s) = params.get("off_grid_shed_soc_pct").and_then(|v| v.as_f64()) {
                    st.config.off_grid_shed_soc_pct = (s as f32).clamp(5.0, 90.0);
                }
                if let Some(t) = params.get("idle_waste_threshold_w").and_then(|v| v.as_f64()) {
                    st.config.idle_waste_threshold_w = (t as f32).clamp(20.0, 500.0);
                }
                if let Some(b) = params.get("auto_sleep_enabled").and_then(|v| v.as_bool()) {
                    st.config.auto_sleep_enabled = b;
                }
                if let Some(m) = params.get("idle_sleep_mins").and_then(|v| v.as_u64()) {
                    st.config.idle_sleep_mins = (m as u32).clamp(5, 480);
                }
                if let Some(r) = params.get("kwh_rate_usd").and_then(|v| v.as_f64()) {
                    st.config.kwh_rate_usd = (r as f32).clamp(0.01, 2.0);
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "config": st.config }))
            }
            _ => Err(format!("unknown power_orchestrator method: {method}")),
        }
    }
}
