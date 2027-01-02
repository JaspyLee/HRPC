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

fn has_active_heavy_workload(compute_status: &Value) -> bool {
    if compute_status
        .get("heavy_holder")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    compute_status
        .get("leases")
        .and_then(|v| v.as_array())
        .is_some_and(|leases| {
            leases.iter().any(|l| {
                l.get("tier")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| t.eq_ignore_ascii_case("exclusive_heavy"))
            })
        })
}

fn is_ai_headless_active(av_status: &Value) -> bool {
    if av_status
        .get("ai_headless")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return true;
    }
    if av_status
        .pointer("/auto_panel_off/active")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return false;
    }
    av_status
        .pointer("/builtin_display/powered_off")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn has_active_lmrunner_workload(lm_status: &Value) -> bool {
    if lm_status
        .get("busy")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || lm_status
            .get("keep_awake_active")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return true;
    }
    lm_status
        .get("runners")
        .and_then(|v| v.as_array())
        .is_some_and(|runners| {
            runners.iter().any(|r| {
                r.pointer("/metrics/busy_slots")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    > 0
                    || r.pointer("/metrics/requests_processing")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                        > 0
            })
        })
}

fn has_active_comfy_queue(ai_status: &Value) -> bool {
    ai_status
        .get("active_downloads")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        > 0
        || ai_status
            .pointer("/comfy_stats/queue_running")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            > 0
}

fn resolve_wol_target_name(
    target: &str,
    aliases: &[String],
    wol_targets: &[String],
) -> Option<String> {
    wol_targets
        .iter()
        .find(|entry| {
            entry.eq_ignore_ascii_case(target)
                || aliases.iter().any(|alias| entry.eq_ignore_ascii_case(alias))
        })
        .cloned()
}

#[cfg(test)]
fn is_wol_registered(target: &str, aliases: &[String], wol_targets: &[String]) -> bool {
    resolve_wol_target_name(target, aliases, wol_targets).is_some()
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

    fn target_may_have_module(&self, target: &str, module_id: &str) -> bool {
        if target.eq_ignore_ascii_case("local") || target.eq_ignore_ascii_case(&self.ctx.hostname) {
            return self.ctx.local_has_module(module_id);
        }
        if let Some(peer) = self.ctx.resolve_peer(target) {
            if !peer.modules.is_empty() {
                return EcosystemContext::peer_has_module(&peer, module_id);
            }
        }
        true
    }

    fn fetch_wol_targets(&self, broker: &str) -> Vec<String> {
        self.ctx
            .call_target(broker, "wake_broker.status", json!({}), 2500)
            .ok()
            .and_then(|v| {
                v.get("targets")
                    .and_then(|t| t.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                item.get("name")
                                    .and_then(|n| n.as_str())
                                    .map(str::to_string)
                            })
                            .collect()
                    })
            })
            .unwrap_or_default()
    }

    fn collect_target_aliases(&self, target: &str) -> Vec<String> {
        let mut aliases = Vec::new();
        let is_local = target.eq_ignore_ascii_case("local")
            || target.eq_ignore_ascii_case(&self.ctx.hostname)
            || target == self.ctx.node_id;
        if is_local {
            aliases.push(self.ctx.hostname.clone());
            aliases.push(self.ctx.node_id.clone());
            if let Some(dns) = hrpc_mesh::cached_self_dns_name() {
                if let Some(short) = dns.split('.').next() {
                    aliases.push(short.to_string());
                }
                aliases.push(dns);
            }
        }
        if let Some(p) = self.ctx.resolve_peer(target) {
            aliases.push(p.name);
            aliases.extend(p.aliases);
            if let Some(nid) = p.node_id {
                aliases.push(nid);
            }
            if let Some(d) = p.dns_name {
                if let Some(short) = d.split('.').next() {
                    aliases.push(short.to_string());
                }
                aliases.push(d);
            }
        }
        aliases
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

fn is_peer_tcp_reachable(peer: &hrpc_proto::PeerInfo, timeout: std::time::Duration) -> bool {
    let port = if peer.port == 0 { 7472 } else { peer.port };
    if let Ok(ip) = peer.address.parse::<std::net::IpAddr>() {
        let addr = std::net::SocketAddr::new(ip, port);
        return std::net::TcpStream::connect_timeout(&addr, timeout).is_ok();
    }
    use std::net::ToSocketAddrs;
    let Ok(addrs) = (peer.address.as_str(), port).to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|addr| std::net::TcpStream::connect_timeout(&addr, timeout).is_ok())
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
                let probe_timeout = std::time::Duration::from_millis(600);

                if let Some(c) = cap {
                    if self.ctx.local_has_module(c) {
                        return Ok(json!({ "ok": true, "status": "already_online", "node": self.ctx.hostname, "capability": c }));
                    }
                    if let Some(p) = self.ctx.find_peer_with_module(c)
                        && is_peer_tcp_reachable(&p, probe_timeout)
                    {
                        return Ok(json!({ "ok": true, "status": "already_online", "node": p.name, "capability": c }));
                    }
                }
                if let Some(t) = target {
                    if t.eq_ignore_ascii_case("local") || t.eq_ignore_ascii_case(&self.ctx.hostname) {
                        return Ok(json!({ "ok": true, "status": "already_online", "node": self.ctx.hostname }));
                    }
                    if let Some(p) = self.ctx.resolve_peer(t)
                        && p.online
                        && is_peer_tcp_reachable(&p, probe_timeout)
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
                let wol_targets = self.fetch_wol_targets(&broker);
                let aliases = self.collect_target_aliases(wake_name);
                let resolved_name = resolve_wol_target_name(wake_name, &aliases, &wol_targets)
                    .unwrap_or_else(|| wake_name.to_string());
                let res = self.ctx.call_target(
                    &broker,
                    "wake_broker.wake",
                    json!({ "name": resolved_name }),
                    4000,
                );
                Ok(json!({
                    "ok": res.is_ok(),
                    "status": if res.is_ok() { "waking" } else { "wake_failed" },
                    "broker": if broker == "local" { self.ctx.hostname.clone() } else { broker },
                    "target": resolved_name,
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
                let dry_run = params.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut broker_display: Option<String> = None;
                let mut matched_wol_target: Option<String> = None;
                if !force {
                    let heavy_busy = self
                        .ctx
                        .call_target(target, "compute.status", json!({}), 2000)
                        .ok()
                        .is_some_and(|v| has_active_heavy_workload(&v));
                    if heavy_busy {
                        return Err(format!(
                            "refusing to sleep '{target}': active heavy compute workload detected (pass force=true to override)"
                        ));
                    }

                    if self.target_may_have_module(target, "av")
                        && let Ok(av_st) = self.ctx.call_target(target, "av.status", json!({}), 1500)
                        && is_ai_headless_active(&av_st)
                    {
                        return Err(format!(
                            "refusing to sleep '{target}': AI headless / panel-off mode is active (exit headless or pass force=true to override)"
                        ));
                    }

                    if self.target_may_have_module(target, "lmrunner")
                        && let Ok(lm_st) =
                            self.ctx
                                .call_target(target, "lmrunner.status", json!({}), 1500)
                        && has_active_lmrunner_workload(&lm_st)
                    {
                        return Err(format!(
                            "refusing to sleep '{target}': active LLM inference in lmrunner (pass force=true to override)"
                        ));
                    }

                    if self.target_may_have_module(target, "ai")
                        && let Ok(ai_st) = self.ctx.call_target(target, "ai.status", json!({}), 1500)
                        && has_active_comfy_queue(&ai_st)
                    {
                        return Err(format!(
                            "refusing to sleep '{target}': active ComfyUI render or download in progress (pass force=true to override)"
                        ));
                    }

                    let broker_target = if self.ctx.local_has_module("wake_broker") {
                        Some("local".to_string())
                    } else {
                        self.ctx.find_peer_with_module("wake_broker").map(|p| p.name)
                    };
                    let Some(broker) = broker_target else {
                        return Err(format!(
                            "refusing to sleep '{target}': no online wake_broker to wake it later (pass force=true to override)"
                        ));
                    };
                    let display = if broker == "local" {
                        self.ctx.hostname.clone()
                    } else {
                        broker.clone()
                    };
                    let wol_targets = self.fetch_wol_targets(&broker);
                    let aliases = self.collect_target_aliases(target);
                    let Some(wol_name) = resolve_wol_target_name(target, &aliases, &wol_targets)
                    else {
                        return Err(format!(
                            "refusing to sleep '{target}': not registered in wake_broker '{display}' (cannot be woken via WoL; pass force=true to override)"
                        ));
                    };
                    broker_display = Some(display);
                    matched_wol_target = Some(wol_name);
                }
                if dry_run {
                    return Ok(json!({
                        "ok": true,
                        "dry_run": true,
                        "would_suspend": true,
                        "target": target,
                        "broker": broker_display,
                        "wol_target": matched_wol_target,
                    }));
                }
                let r = self
                    .ctx
                    .call_target(target, "ops.suspend", json!({}), 3000)
                    .or_else(|_| self.ctx.call_target(target, "ops.sleep", json!({}), 3000))?;
                Ok(json!({
                    "ok": true,
                    "target": target,
                    "wol_target": matched_wol_target,
                    "result": r,
                }))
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

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_core::ModuleManager;
    use std::sync::atomic::AtomicUsize;

    struct MockModule {
        id: &'static str,
        handler: Arc<dyn Fn(&str, Value) -> Result<Value, String> + Send + Sync>,
    }

    impl HrpcModule for MockModule {
        fn descriptor(&self) -> ModuleDescriptor {
            basic_descriptor(self.id, self.id, "mock")
        }
        fn capabilities(&self) -> Vec<String> {
            vec![self.id.into()]
        }
        fn state(&self) -> ModuleState {
            ModuleState::Active
        }
        fn start(&self, _role: SlotRole) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            (self.handler)(method, params)
        }
    }

    fn make_orch(
        hostname: &str,
        compute_status: Value,
        wol_targets: Option<Vec<&'static str>>,
        suspend_calls: Arc<AtomicUsize>,
    ) -> Arc<PowerOrchestratorModule> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mgr = Arc::new(ModuleManager::new(SlotRole::Active));
        mgr.register(
            Arc::new(MockModule {
                id: "compute",
                handler: Arc::new(move |m, _| {
                    if m == "compute.status" {
                        Ok(compute_status.clone())
                    } else {
                        Err(format!("unexpected compute rpc {m}"))
                    }
                }),
            }),
            true,
        );
        if let Some(targets) = wol_targets {
            mgr.register(
                Arc::new(MockModule {
                    id: "wake_broker",
                    handler: Arc::new(move |m, _| {
                        if m == "wake_broker.status" {
                            let arr: Vec<Value> =
                                targets.iter().map(|n| json!({ "name": n })).collect();
                            Ok(json!({ "ok": true, "count": arr.len(), "targets": arr }))
                        } else {
                            Err(format!("unexpected wake_broker rpc {m}"))
                        }
                    }),
                }),
                true,
            );
        }
        mgr.register(
            Arc::new(MockModule {
                id: "ops",
                handler: Arc::new(move |m, _| {
                    if m == "ops.suspend" {
                        suspend_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(json!({ "ok": true, "suspending": true }))
                    } else {
                        Err(format!("unexpected ops rpc {m}"))
                    }
                }),
            }),
            true,
        );

        let ctx = EcosystemContext {
            node_id: "n1".into(),
            hostname: hostname.into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            modules: mgr,
            peers: Arc::new(parking_lot::RwLock::new(Vec::new())),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        };
        Arc::new(PowerOrchestratorModule {
            ctx,
            path: None,
            state: Mutex::new(PowerOrchState::default()),
            running: AtomicBool::new(true),
        })
    }

    #[test]
    fn heavy_workload_helper_checks_exclusive_heavy_only() {
        assert!(!has_active_heavy_workload(&json!({
            "heavy_holder": null,
            "leases": []
        })));
        assert!(!has_active_heavy_workload(&json!({
            "heavy_holder": null,
            "leases": [{ "id": "tiny-1", "tier": "always_on_tiny" }]
        })));
        assert!(has_active_heavy_workload(&json!({
            "heavy_holder": "comfyui-render",
            "leases": []
        })));
        assert!(has_active_heavy_workload(&json!({
            "heavy_holder": null,
            "leases": [{ "id": "llm", "tier": "exclusive_heavy" }]
        })));
    }

    #[test]
    fn wol_registered_matches_case_insensitively_with_aliases() {
        let roster = vec!["JASPERS_PC".into(), "mac-mini-m4".into(), "player-2".into()];
        assert!(is_wol_registered("jaspers_pc", &[], &roster));
        assert!(is_wol_registered("local", &["PLAYER-2".into()], &roster));
        assert!(!is_wol_registered("rog-flow-z13", &[], &roster));
        assert!(!is_wol_registered("bazzite", &["rog-ally-x".into()], &roster));
    }

    #[test]
    fn sleep_node_blocks_heavy_workload_and_allows_force() {
        let calls = Arc::new(AtomicUsize::new(0));
        let orch = make_orch(
            "player-2",
            json!({
                "heavy_holder": "comfy-job",
                "leases": [{ "id": "comfy-job", "tier": "exclusive_heavy" }]
            }),
            Some(vec!["player-2"]),
            Arc::clone(&calls),
        );
        let err = orch
            .handle_rpc("power_orchestrator.sleep_node", json!({ "target": "local" }))
            .unwrap_err();
        assert!(err.contains("active heavy compute workload"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let ok = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "force": true }),
            )
            .unwrap();
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sleep_node_blocks_unregistered_wol_and_allows_registered() {
        let calls = Arc::new(AtomicUsize::new(0));
        let unreg = make_orch(
            "rog-flow-z13",
            json!({ "heavy_holder": null, "leases": [] }),
            Some(vec!["JASPERS_PC", "player-2"]),
            Arc::clone(&calls),
        );
        let err = unreg
            .handle_rpc("power_orchestrator.sleep_node", json!({ "target": "local" }))
            .unwrap_err();
        assert!(err.contains("not registered in wake_broker"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let no_broker = make_orch(
            "player-2",
            json!({ "heavy_holder": null, "leases": [] }),
            None,
            Arc::clone(&calls),
        );
        let err2 = no_broker
            .handle_rpc("power_orchestrator.sleep_node", json!({ "target": "local" }))
            .unwrap_err();
        assert!(err2.contains("no online wake_broker"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let forced = unreg
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "force": true }),
            )
            .unwrap();
        assert_eq!(forced["ok"], json!(true));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let reg = make_orch(
            "player-2",
            json!({
                "heavy_holder": null,
                "leases": [{ "id": "tiny", "tier": "always_on_tiny" }]
            }),
            Some(vec!["JASPERS_PC", "mac-mini-m4", "PLAYER-2"]),
            Arc::clone(&calls),
        );
        let ok = reg
            .handle_rpc("power_orchestrator.sleep_node", json!({ "target": "local" }))
            .unwrap();
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    fn make_tailscale_mac_peer(online: bool) -> hrpc_proto::PeerInfo {
        hrpc_proto::PeerInfo {
            name: "Example Mac mini".into(),
            address: "127.0.0.1".into(),
            os: "macos".into(),
            online,
            source: "tailscale".into(),
            aliases: vec![
                "mac-mini-m4".into(),
                "example-mac-mini.example.ts.net".into(),
                "example-mac-mini".into(),
            ],
            node_id: Some("hrpc_test_mac_node".into()),
            port: 1,
            rtt_ms: online.then_some(33),
            capabilities: Vec::new(),
            modules: Vec::new(),
            update: None,
            last_seen_epoch_s: None,
            dns_name: Some("example-mac-mini.example.ts.net".into()),
            serve_routes: std::collections::BTreeMap::new(),
            tags: Vec::new(),
            hub_priority: None,
        }
    }

    #[test]
    fn sleep_node_resolves_tailscale_name_via_peer_aliases_and_supports_dry_run() {
        let calls = Arc::new(AtomicUsize::new(0));
        let orch = make_orch(
            "TEST_DESKTOP",
            json!({ "heavy_holder": null, "leases": [] }),
            Some(vec!["TEST_DESKTOP", "mac-mini-m4", "player-2"]),
            Arc::clone(&calls),
        );
        // Online peer uses loopback port 1 so compute.status fails fast without hitting the network.
        orch.ctx.peers.write().push(make_tailscale_mac_peer(true));

        for query in ["Example Mac mini", "example-mac-mini", "mac-mini-m4"] {
            let res = orch
                .handle_rpc(
                    "power_orchestrator.sleep_node",
                    json!({ "target": query, "dry_run": true }),
                )
                .expect("expected sleep_node dry_run to pass WoL interlock");
            assert_eq!(res["ok"], json!(true));
            assert_eq!(res["dry_run"], json!(true));
            assert_eq!(res["would_suspend"], json!(true));
            assert_eq!(res["wol_target"], json!("mac-mini-m4"));
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }

        let err = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "unregistered-laptop", "dry_run": true }),
            )
            .unwrap_err();
        assert!(err.contains("not registered in wake_broker"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn ensure_awake_resolves_offline_tailscale_name_to_wake_broker_alias() {
        let woke_names = Arc::new(Mutex::new(Vec::<String>::new()));
        let woke_names_cb = Arc::clone(&woke_names);
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mgr = Arc::new(ModuleManager::new(SlotRole::Active));
        mgr.register(
            Arc::new(MockModule {
                id: "wake_broker",
                handler: Arc::new(move |m, p| match m {
                    "wake_broker.status" => Ok(json!({
                        "ok": true,
                        "count": 3,
                        "targets": [
                            { "name": "TEST_DESKTOP" },
                            { "name": "mac-mini-m4" },
                            { "name": "player-2" }
                        ]
                    })),
                    "wake_broker.wake" => {
                        let name = p.get("name").and_then(|v| v.as_str()).unwrap().to_string();
                        woke_names_cb.lock().push(name.clone());
                        Ok(json!({ "ok": true, "target": name }))
                    }
                    _ => Err(format!("unexpected wake_broker rpc {m}")),
                }),
            }),
            true,
        );
        let ctx = EcosystemContext {
            node_id: "n_pc".into(),
            hostname: "TEST_DESKTOP".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            modules: mgr,
            peers: Arc::new(parking_lot::RwLock::new(vec![make_tailscale_mac_peer(false)])),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        };
        let orch = Arc::new(PowerOrchestratorModule {
            ctx,
            path: None,
            state: Mutex::new(PowerOrchState::default()),
            running: AtomicBool::new(true),
        });

        let res = orch
            .handle_rpc(
                "power_orchestrator.ensure_awake",
                json!({ "target": "Example Mac mini" }),
            )
            .unwrap();
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["status"], json!("waking"));
        assert_eq!(res["target"], json!("mac-mini-m4"));
        assert_eq!(woke_names.lock().as_slice(), &["mac-mini-m4".to_string()]);
    }

    fn make_wake_test_orch(peer: hrpc_proto::PeerInfo) -> (Arc<PowerOrchestratorModule>, Arc<Mutex<Vec<String>>>) {
        let woke_names = Arc::new(Mutex::new(Vec::<String>::new()));
        let woke_names_cb = Arc::clone(&woke_names);
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mgr = Arc::new(ModuleManager::new(SlotRole::Active));
        mgr.register(
            Arc::new(MockModule {
                id: "wake_broker",
                handler: Arc::new(move |m, p| match m {
                    "wake_broker.status" => Ok(json!({
                        "ok": true,
                        "count": 3,
                        "targets": [
                            { "name": "TEST_DESKTOP" },
                            { "name": "mac-mini-m4" },
                            { "name": "player-2" }
                        ]
                    })),
                    "wake_broker.wake" => {
                        let name = p.get("name").and_then(|v| v.as_str()).unwrap().to_string();
                        woke_names_cb.lock().push(name.clone());
                        Ok(json!({ "ok": true, "target": name }))
                    }
                    _ => Err(format!("unexpected wake_broker rpc {m}")),
                }),
            }),
            true,
        );
        let ctx = EcosystemContext {
            node_id: "n_pc".into(),
            hostname: "TEST_DESKTOP".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            modules: mgr,
            peers: Arc::new(parking_lot::RwLock::new(vec![peer])),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        };
        let orch = Arc::new(PowerOrchestratorModule {
            ctx,
            path: None,
            state: Mutex::new(PowerOrchState::default()),
            running: AtomicBool::new(true),
        });
        (orch, woke_names)
    }

    #[test]
    fn ensure_awake_wakes_stale_online_peer_when_tcp_unreachable() {
        let (orch, woke_names) = make_wake_test_orch(make_tailscale_mac_peer(true));
        let res = orch
            .handle_rpc(
                "power_orchestrator.ensure_awake",
                json!({ "target": "Example Mac mini" }),
            )
            .unwrap();
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["status"], json!("waking"));
        assert_eq!(res["target"], json!("mac-mini-m4"));
        assert_eq!(woke_names.lock().as_slice(), &["mac-mini-m4".to_string()]);
    }

    #[test]
    fn ensure_awake_returns_already_online_when_peer_tcp_reachable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut peer = make_tailscale_mac_peer(true);
        peer.port = port;
        let (orch, woke_names) = make_wake_test_orch(peer);
        let res = orch
            .handle_rpc(
                "power_orchestrator.ensure_awake",
                json!({ "target": "Example Mac mini" }),
            )
            .unwrap();
        drop(listener);
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["status"], json!("already_online"));
        assert!(woke_names.lock().is_empty());
    }

    #[test]
    fn sleep_node_blocks_ai_headless_lmrunner_and_comfy_workloads() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let av_st = Arc::new(Mutex::new(json!({
            "ai_headless": false,
            "builtin_display": { "powered_off": false }
        })));
        let lm_st = Arc::new(Mutex::new(json!({
            "busy": false,
            "keep_awake_active": false,
            "runners": []
        })));
        let ai_st = Arc::new(Mutex::new(json!({
            "active_downloads": 0,
            "comfy_stats": { "queue_running": 0 }
        })));
        let mgr = Arc::new(ModuleManager::new(SlotRole::Active));
        mgr.register(
            Arc::new(MockModule {
                id: "compute",
                handler: Arc::new(|_, _| Ok(json!({ "heavy_holder": null, "leases": [] }))),
            }),
            true,
        );
        mgr.register(
            Arc::new(MockModule {
                id: "wake_broker",
                handler: Arc::new(|_, _| {
                    Ok(json!({ "ok": true, "targets": [{ "name": "rog-flow-z13" }] }))
                }),
            }),
            true,
        );
        mgr.register(
            Arc::new(MockModule {
                id: "ops",
                handler: Arc::new(|_, _| Ok(json!({ "ok": true, "suspending": true }))),
            }),
            true,
        );
        let av_c = Arc::clone(&av_st);
        mgr.register(
            Arc::new(MockModule {
                id: "av",
                handler: Arc::new(move |_, _| Ok(av_c.lock().clone())),
            }),
            true,
        );
        let lm_c = Arc::clone(&lm_st);
        mgr.register(
            Arc::new(MockModule {
                id: "lmrunner",
                handler: Arc::new(move |_, _| Ok(lm_c.lock().clone())),
            }),
            true,
        );
        let ai_c = Arc::clone(&ai_st);
        mgr.register(
            Arc::new(MockModule {
                id: "ai",
                handler: Arc::new(move |_, _| Ok(ai_c.lock().clone())),
            }),
            true,
        );

        let ctx = EcosystemContext {
            node_id: "n_z13".into(),
            hostname: "rog-flow-z13".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            modules: mgr,
            peers: Arc::new(parking_lot::RwLock::new(Vec::new())),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        };
        let orch = Arc::new(PowerOrchestratorModule {
            ctx,
            path: None,
            state: Mutex::new(PowerOrchState::default()),
            running: AtomicBool::new(true),
        });

        // 1. Idle -> dry_run succeeds
        let ok = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "dry_run": true }),
            )
            .unwrap();
        assert_eq!(ok["would_suspend"], json!(true));

        // 2. AI headless active -> blocked
        *av_st.lock() = json!({
            "ai_headless": true,
            "builtin_display": { "powered_off": true }
        });
        let err = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "dry_run": true }),
            )
            .unwrap_err();
        assert!(err.contains("AI headless"));
        // Auto-idle panel-off (not manual AI headless) still allows fleet sleep when idle
        *av_st.lock() = json!({
            "ai_headless": false,
            "auto_panel_off": { "active": true },
            "builtin_display": { "powered_off": true }
        });
        let auto_ok = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "dry_run": true }),
            )
            .unwrap();
        assert_eq!(auto_ok["would_suspend"], json!(true));
        *av_st.lock() = json!({ "ai_headless": false, "builtin_display": { "powered_off": false } });

        // 3. lmrunner busy -> blocked
        *lm_st.lock() = json!({
            "busy": false,
            "keep_awake_active": false,
            "runners": [{ "id": "gufo", "metrics": { "busy_slots": 1 } }]
        });
        let err2 = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "dry_run": true }),
            )
            .unwrap_err();
        assert!(err2.contains("active LLM inference"));
        *lm_st.lock() = json!({ "busy": false, "keep_awake_active": false, "runners": [] });

        // 4. ComfyUI queue_running -> blocked (unless force=true)
        *ai_st.lock() = json!({ "active_downloads": 0, "comfy_stats": { "queue_running": 1 } });
        let err3 = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "dry_run": true }),
            )
            .unwrap_err();
        assert!(err3.contains("ComfyUI"));
        let forced = orch
            .handle_rpc(
                "power_orchestrator.sleep_node",
                json!({ "target": "local", "dry_run": true, "force": true }),
            )
            .unwrap();
        assert_eq!(forced["would_suspend"], json!(true));
    }
}
