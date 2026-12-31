//! Cross-platform zero-copy LM-Runner / LocalAI HRPC module.
//!
//! - Slots into existing `LM-Runner` / `LocalAI` / `llama-server` binaries and GGUF model folders zero-copy.
//! - Spawns inference backends detached so active models survive `hrpcd` dual-slot A/B hot-swaps.
//! - Dynamically advertises `openai_compat` on the HRPC mesh whenever a local OpenAI-compatible backend is online.
//! - Exposes live tok/s + KV cache telemetry, model load/unload RPCs, and remote LoRA/dataset job dispatch
//!   (defaulting to `pc-9800x3d-5070` with eco LLM fallback to `mac-mini-m4`).

pub mod catalog;
pub mod config;
pub mod runtime;

use config::LmRunnerConfig;
use hrpc_core::HrpcModule;
use hrpc_mesh::PeerTable;
use hrpc_proto::{ModuleDescriptor, ModuleState, PeerInfo, SlotRole};
use parking_lot::Mutex;
use runtime::{ActiveWorkload, RunnerTelemetry};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LlmRouteDecision {
    pub target: String,
    pub endpoint: Option<String>,
    pub reason: String,
}

/// Pure routing helper selecting local active OpenAI backend, eco fallback peer, or any mesh peer.
pub fn select_llm_route(
    local_openai_url: Option<&str>,
    peers: &[PeerInfo],
    eco_fallback_peer: &str,
    prefer_local: bool,
    off_grid: bool,
) -> LlmRouteDecision {
    if prefer_local && !off_grid && let Some(url) = local_openai_url {
        return LlmRouteDecision {
            target: "local".into(),
            endpoint: Some(url.to_string()),
            reason: "Active local OpenAI-compatible backend".into(),
        };
    }

    if let Some(eco) = hrpc_mesh::select_peer(peers, eco_fallback_peer) {
        return LlmRouteDecision {
            target: eco.name,
            endpoint: Some(format!("http://{}:{}", eco.address, eco.port)),
            reason: if off_grid {
                "Off-grid eco LLM fallback".into()
            } else {
                "Configured eco fallback peer".into()
            },
        };
    }

    if let Some(mesh_peer) = hrpc_mesh::select_peer(peers, "capability:openai_compat") {
        return LlmRouteDecision {
            target: mesh_peer.name,
            endpoint: Some(format!("http://{}:{}", mesh_peer.address, mesh_peer.port)),
            reason: "Mesh peer advertising capability:openai_compat".into(),
        };
    }

    if let Some(url) = local_openai_url {
        return LlmRouteDecision {
            target: "local".into(),
            endpoint: Some(url.to_string()),
            reason: "Local fallback (no remote eco peer online)".into(),
        };
    }

    LlmRouteDecision {
        target: "none".into(),
        endpoint: None,
        reason: "No local or remote OpenAI-compatible LLM endpoint available".into(),
    }
}

pub struct LmRunnerModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
    cfg: Mutex<LmRunnerConfig>,
    workloads: Mutex<Vec<ActiveWorkload>>,
    openai_compat_active: AtomicBool,
    last_dispatch: Mutex<Vec<Value>>,
    peers: PeerTable,
    rt: Handle,
    http: reqwest::blocking::Client,
}

impl LmRunnerModule {
    pub fn new(rt: Handle, peers: PeerTable) -> Arc<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(900))
            .build()
            .expect("build lmrunner http client");
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            cfg: Mutex::new(LmRunnerConfig::load()),
            workloads: Mutex::new(Vec::new()),
            openai_compat_active: AtomicBool::new(false),
            last_dispatch: Mutex::new(Vec::new()),
            peers,
            rt,
            http,
        })
    }

    fn probe_all(&self) -> Vec<RunnerTelemetry> {
        let runners = self.cfg.lock().runners.clone();
        let workloads = self.workloads.lock().clone();
        let mut results = Vec::with_capacity(runners.len());
        let mut any_openai_online = false;

        for r in &runners {
            let managed = workloads.iter().find(|w| w.runner_id == r.id || w.port == r.port);
            let tel = runtime::probe_runner(&self.http, r, managed);
            if tel.online && tel.openai_compat {
                any_openai_online = true;
            }
            results.push(tel);
        }

        // Also check any detached workload whose runner isn't in `runners`
        for wl in &workloads {
            if !results.iter().any(|t| t.port == wl.port) {
                let online = runtime::is_port_open("127.0.0.1", wl.port);
                if online {
                    any_openai_online = true;
                }
                results.push(RunnerTelemetry {
                    id: wl.runner_id.clone(),
                    name: wl.runner_id.clone(),
                    port: wl.port,
                    endpoint_url: wl.endpoint_url.clone(),
                    openai_compat: true,
                    online,
                    managed_pid: if runtime::is_pid_alive(wl.pid) {
                        Some(wl.pid)
                    } else {
                        None
                    },
                    loaded_models: vec![wl.model.clone()],
                    metrics: runtime::LlamaMetrics::default(),
                });
            }
        }

        self.openai_compat_active
            .store(any_openai_online, Ordering::Relaxed);
        results
    }

    fn active_local_openai_url(&self, telemetry: &[RunnerTelemetry]) -> Option<String> {
        telemetry
            .iter()
            .find(|t| t.online && t.openai_compat)
            .map(|t| t.endpoint_url.clone())
    }

    fn status_json(&self) -> Value {
        let cfg = self.cfg.lock().clone();
        let tel = self.probe_all();
        let active_openai = self.active_local_openai_url(&tel);
        let models_count = catalog::scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs).len();
        let datasets_count = catalog::scan_datasets(&cfg.datasets_dir).len();
        let history = self.last_dispatch.lock().clone();
        json!({
            "configured": !cfg.root_dir.is_empty() || !cfg.model_dirs.is_empty(),
            "root_dir": cfg.root_dir,
            "llama_server_bin": cfg.llama_server_bin,
            "model_dirs": cfg.model_dirs,
            "datasets_dir": cfg.datasets_dir,
            "preferred_trainer_peer": cfg.preferred_trainer_peer,
            "eco_fallback_peer": cfg.eco_fallback_peer,
            "off_grid_offload": cfg.off_grid_offload,
            "openai_compat_active": active_openai.is_some(),
            "active_openai_url": active_openai,
            "models_count": models_count,
            "datasets_count": datasets_count,
            "runners": tel,
            "managed_workloads": self.workloads.lock().clone(),
            "recent_dispatches": history,
        })
    }
}

impl HrpcModule for LmRunnerModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "lmrunner".into(),
            name: "LM-Runner / Local LLM".into(),
            category: "AI / Models".into(),
            version: "0.1.0".into(),
            description: "Zero-copy llama-server/LocalAI supervisor with detached A/B-safe execution, live tok/s & KV telemetry, dynamic openai_compat advertisement, and remote LoRA job dispatch.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec![
            "lmrunner".into(),
            "gguf_catalog".into(),
            "model_loader".into(),
            "lora_dispatcher".into(),
        ];
        if self.openai_compat_active.load(Ordering::Relaxed) {
            caps.push("openai_compat".into());
        }
        caps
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
        if role == SlotRole::Active {
            *self.workloads.lock() = runtime::adopt_live_workloads();
            let _ = self.probe_all();
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        // Detached inference backends intentionally survive stop() / slot cutovers.
        self.running.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        *self.workloads.lock() = runtime::adopt_live_workloads();
        let _ = self.probe_all();
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        // Keep detached inference backends running across A/B slot handoff.
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "lmrunner.status" => Ok(self.status_json()),
            "lmrunner.telemetry" => {
                let tel = self.probe_all();
                Ok(json!({
                    "openai_compat_active": self.openai_compat_active.load(Ordering::Relaxed),
                    "runners": tel,
                }))
            }
            "lmrunner.slot_in" => {
                let path = params
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'path'".to_string())?;
                let mut next = self.cfg.lock().clone();
                let report = catalog::slot_in(&mut next, Path::new(path))?;
                next.save()?;
                *self.cfg.lock() = next;
                let _ = self.probe_all();
                Ok(json!({
                    "report": report,
                    "status": self.status_json(),
                }))
            }
            "lmrunner.configure" => {
                let mut next = self.cfg.lock().clone();
                if let Some(v) = params.get("root_dir").and_then(|x| x.as_str()) {
                    next.root_dir = v.to_string();
                }
                if let Some(v) = params.get("llama_server_bin").and_then(|x| x.as_str()) {
                    next.llama_server_bin = v.to_string();
                }
                if let Some(v) = params.get("datasets_dir").and_then(|x| x.as_str()) {
                    next.datasets_dir = v.to_string();
                }
                if let Some(v) = params.get("preferred_trainer_peer").and_then(|x| x.as_str()) {
                    next.preferred_trainer_peer = v.to_string();
                }
                if let Some(v) = params.get("eco_fallback_peer").and_then(|x| x.as_str()) {
                    next.eco_fallback_peer = v.to_string();
                }
                if let Some(v) = params.get("off_grid_offload").and_then(|x| x.as_bool()) {
                    next.off_grid_offload = v;
                }
                next.save()?;
                *self.cfg.lock() = next;
                Ok(self.status_json())
            }
            "lmrunner.models" => {
                let cfg = self.cfg.lock().clone();
                let models = catalog::scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs);
                let tel = self.probe_all();
                let loaded: Vec<String> = tel
                    .iter()
                    .flat_map(|t| t.loaded_models.clone())
                    .collect();
                Ok(json!({
                    "count": models.len(),
                    "loaded": loaded,
                    "models": models,
                }))
            }
            "lmrunner.load" => {
                let cfg = self.cfg.lock().clone();
                let model_req = params
                    .get("model")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'model'".to_string())?;
                let runner_id = params
                    .get("runner")
                    .and_then(|v| v.as_str())
                    .unwrap_or("halobox");
                let port = params
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .map(|p| p as u16)
                    .or_else(|| {
                        cfg.runners
                            .iter()
                            .find(|r| r.id == runner_id)
                            .map(|r| r.port)
                    })
                    .unwrap_or(8083);
                let ctx_len = params
                    .get("context")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(65536);
                let mode = params
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("plain");

                let model_path = {
                    let direct = Path::new(model_req);
                    if direct.is_file() {
                        direct.to_path_buf()
                    } else {
                        let list = catalog::scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs);
                        let matched = list
                            .iter()
                            .find(|m| {
                                m.id.eq_ignore_ascii_case(model_req)
                                    || m.name.eq_ignore_ascii_case(model_req)
                                    || m.primary_path.eq_ignore_ascii_case(model_req)
                            })
                            .ok_or_else(|| format!("model not found: '{model_req}'"))?;
                        Path::new(&matched.primary_path).to_path_buf()
                    }
                };

                let bin_path = params
                    .get("bin")
                    .and_then(|v| v.as_str())
                    .map(Path::new)
                    .unwrap_or_else(|| Path::new(&cfg.llama_server_bin));
                if !bin_path.is_file() {
                    return Err(format!(
                        "llama-server binary not found: '{}' (run lmrunner.slot_in first)",
                        bin_path.display()
                    ));
                }

                let alias = model_path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let mut args = vec![
                    "-m".into(),
                    model_path.to_string_lossy().to_string(),
                    "--alias".into(),
                    alias.clone(),
                    "--host".into(),
                    "127.0.0.1".into(),
                    "--port".into(),
                    port.to_string(),
                    "-c".into(),
                    ctx_len.to_string(),
                    "-ngl".into(),
                    "999".into(),
                    "--metrics".into(),
                ];
                match mode.to_ascii_lowercase().as_str() {
                    "mtp" => {
                        args.extend(["--spec-type".into(), "draft-mtp".into()]);
                    }
                    "ngram" => {
                        args.extend(["--spec-type".into(), "ngram-mod".into()]);
                    }
                    _ => {}
                }

                let wl = runtime::spawn_detached(
                    runner_id,
                    bin_path,
                    &args,
                    bin_path.parent(),
                    port,
                    &alias,
                )?;
                {
                    let mut list = self.workloads.lock();
                    list.retain(|w| w.runner_id != runner_id && w.port != port);
                    list.push(wl.clone());
                    let _ = runtime::save_workloads(&list);
                }
                Ok(json!({ "ok": true, "workload": wl }))
            }
            "lmrunner.unload" => {
                let runner_id = params.get("runner").and_then(|v| v.as_str());
                let pid_req = params.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32);
                let mut stopped = Vec::new();
                let mut errs = Vec::new();

                let targets: Vec<ActiveWorkload> = {
                    let list = self.workloads.lock();
                    list.iter()
                        .filter(|w| {
                            pid_req.is_some_and(|p| w.pid == p)
                                || runner_id.is_some_and(|r| w.runner_id == r)
                        })
                        .cloned()
                        .collect()
                };

                if targets.is_empty()
                    && let Some(p) = pid_req
                {
                    match runtime::stop_pid(p) {
                        Ok(()) => stopped.push(p),
                        Err(e) => errs.push(e),
                    }
                } else {
                    for t in &targets {
                        match runtime::stop_pid(t.pid) {
                            Ok(()) => stopped.push(t.pid),
                            Err(e) => errs.push(format!("{}: {e}", t.runner_id)),
                        }
                    }
                    let mut list = self.workloads.lock();
                    list.retain(|w| !stopped.contains(&w.pid));
                    let _ = runtime::save_workloads(&list);
                }

                let _ = self.probe_all();
                Ok(json!({
                    "ok": !stopped.is_empty() || errs.is_empty(),
                    "stopped_pids": stopped,
                    "errors": errs,
                }))
            }
            "lmrunner.logs" => {
                let runner_id = params
                    .get("runner")
                    .and_then(|v| v.as_str())
                    .unwrap_or("halobox");
                let max_lines = params
                    .get("max_lines")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(80) as usize;
                let log_path = runtime::log_file_path(runner_id);
                let lines = runtime::tail_log(&log_path.to_string_lossy(), max_lines);
                Ok(json!({
                    "runner": runner_id,
                    "log_path": log_path.to_string_lossy(),
                    "lines": lines,
                }))
            }
            "lmrunner.datasets" => {
                let cfg = self.cfg.lock().clone();
                let datasets = catalog::scan_datasets(&cfg.datasets_dir);
                Ok(json!({
                    "datasets_dir": cfg.datasets_dir,
                    "count": datasets.len(),
                    "datasets": datasets,
                }))
            }
            "lmrunner.route_llm" => {
                let prefer_local = params
                    .get("prefer_local")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let off_grid = params
                    .get("off_grid")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let tel = self.probe_all();
                let local_url = self.active_local_openai_url(&tel);
                let eco = self.cfg.lock().eco_fallback_peer.clone();
                let peers = self.peers.read().clone();
                let decision = select_llm_route(
                    local_url.as_deref(),
                    &peers,
                    &eco,
                    prefer_local,
                    off_grid,
                );
                Ok(serde_json::to_value(decision).unwrap_or(Value::Null))
            }
            "lmrunner.dispatch_job" => {
                let cfg = self.cfg.lock().clone();
                let target_peer = params
                    .get("peer")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&cfg.preferred_trainer_peer)
                    .to_string();
                let rpc_method = params
                    .get("method")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ai.status")
                    .to_string();
                let rpc_params = params
                    .get("params")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let preempt = params
                    .get("preempt_comfy")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let dataset_id = params
                    .get("dataset_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let mut preempt_resp: Option<Value> = None;
                if preempt {
                    let r = self
                        .rt
                        .block_on(hrpc_mesh::forward_rpc(&self.peers, &target_peer, "ai.comfy_free", json!({})));
                    preempt_resp = Some(serde_json::to_value(r).unwrap_or(Value::Null));
                }

                let resp = self
                    .rt
                    .block_on(hrpc_mesh::forward_rpc(&self.peers, &target_peer, &rpc_method, rpc_params));
                let entry = json!({
                    "ts": chrono::Utc::now().to_rfc3339(),
                    "peer": target_peer,
                    "method": rpc_method,
                    "dataset_id": dataset_id,
                    "ok": resp.ok,
                    "handled_by": resp.handled_by,
                    "error": resp.error,
                });
                {
                    let mut h = self.last_dispatch.lock();
                    h.insert(0, entry);
                    h.truncate(20);
                }
                Ok(json!({
                    "ok": resp.ok,
                    "target_peer": target_peer,
                    "handled_by": resp.handled_by,
                    "preempt_result": preempt_resp,
                    "result": resp.result,
                    "error": resp.error,
                }))
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_peer(name: &str, addr: &str, caps: &[&str]) -> PeerInfo {
        PeerInfo {
            name: name.into(),
            address: addr.into(),
            os: "macos".into(),
            online: true,
            source: "tailscale".into(),
            aliases: Vec::new(),
            node_id: None,
            port: 7472,
            rtt_ms: Some(3),
            capabilities: caps.iter().map(|s| s.to_string()).collect(),
            last_seen_epoch_s: None,
        }
    }

    #[test]
    fn route_llm_prefers_local_then_eco_fallback_off_grid() {
        let peers = vec![
            fake_peer("mac-mini-m4", "100.126.242.66", &["openai_compat"]),
            fake_peer("pc-9800x3d-5070", "100.89.33.22", &["comfyui"]),
        ];

        let on_grid = select_llm_route(
            Some("http://127.0.0.1:8083/v1"),
            &peers,
            "mac-mini-m4",
            true,
            false,
        );
        assert_eq!(on_grid.target, "local");

        let off_grid = select_llm_route(
            Some("http://127.0.0.1:8083/v1"),
            &peers,
            "mac-mini-m4",
            true,
            true,
        );
        assert_eq!(off_grid.target, "mac-mini-m4");

        let no_local = select_llm_route(None, &peers, "mac-mini-m4", true, false);
        assert_eq!(no_local.target, "mac-mini-m4");
    }

    #[test]
    fn dynamic_openai_compat_capability_toggle() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let peers = hrpc_mesh::new_peer_table();
        let m = LmRunnerModule::new(rt.handle().clone(), peers);
        assert!(!m.capabilities().iter().any(|c| c == "openai_compat"));
        m.openai_compat_active.store(true, Ordering::Relaxed);
        assert!(m.capabilities().iter().any(|c| c == "openai_compat"));
    }
}
