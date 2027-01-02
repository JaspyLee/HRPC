//! Cross-platform zero-copy LM-Runner / LocalAI HRPC module.
//!
//! - Slots into existing `LM-Runner` / `LocalAI` / `llama-server` / `Gufo` / `Lemonade`
//!   binaries and GGUF model folders zero-copy.
//! - Acquires `Local\GufoTrayIcon` while Active so `gufo-search-bridge.py` (`:8089`) never
//!   respawns legacy `qwen-tray.ps1`, and watches `<root>/gufo-control.txt` seamlessly.
//! - Spawns inference backends, `:8089` bridge, and `:13305` `lemond.exe` detached so active
//!   workloads survive `hrpcd` dual-slot A/B hot-swaps.
//! - Dynamically advertises `openai_compat` on the HRPC mesh whenever a local OpenAI-compatible
//!   backend is online.

pub mod catalog;
pub mod config;
pub mod runtime;

use config::{fits_vram_mode, LmRunnerConfig};
use hrpc_core::{ComputeArbiter, ComputeLeaseRequest, ComputeTier, HrpcModule};
use hrpc_mesh::PeerTable;
use hrpc_proto::{ModuleDescriptor, ModuleState, PeerInfo, SlotRole};
use parking_lot::Mutex;
use runtime::{ActiveWorkload, ControlCommand, ControlMutexGuard, RunnerTelemetry};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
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
    if prefer_local
        && !off_grid
        && let Some(url) = local_openai_url
    {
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
    control_mutex: Mutex<Option<ControlMutexGuard>>,
    watcher_stop: Mutex<Option<Arc<AtomicBool>>>,
    watcher_thread: Mutex<Option<JoinHandle<()>>>,
    slot_tracker: Mutex<HashMap<(u16, i64), (i64, u64, Instant)>>,
    keep_awake_active: AtomicBool,
    busy_active: AtomicBool,
    compute_arbiter: std::sync::OnceLock<Arc<ComputeArbiter>>,
    self_weak: Mutex<std::sync::Weak<LmRunnerModule>>,
    peers: PeerTable,
    rt: Handle,
    http: std::sync::OnceLock<reqwest::blocking::Client>,
}

impl LmRunnerModule {
    pub fn new(rt: Handle, peers: PeerTable) -> Arc<Self> {
        let arc = Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            cfg: Mutex::new(LmRunnerConfig::load()),
            workloads: Mutex::new(Vec::new()),
            openai_compat_active: AtomicBool::new(false),
            last_dispatch: Mutex::new(Vec::new()),
            control_mutex: Mutex::new(None),
            watcher_stop: Mutex::new(None),
            watcher_thread: Mutex::new(None),
            slot_tracker: Mutex::new(HashMap::new()),
            keep_awake_active: AtomicBool::new(false),
            busy_active: AtomicBool::new(false),
            compute_arbiter: std::sync::OnceLock::new(),
            self_weak: Mutex::new(std::sync::Weak::new()),
            peers,
            rt,
            http: std::sync::OnceLock::new(),
        });
        *arc.self_weak.lock() = Arc::downgrade(&arc);
        arc
    }

    pub fn attach_compute_arbiter(&self, arbiter: Arc<ComputeArbiter>) {
        let _ = self.compute_arbiter.set(arbiter);
    }

    fn http(&self) -> &reqwest::blocking::Client {
        self.http.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(900))
                .build()
                .expect("build lmrunner http client")
        })
    }

    fn acquire_control_mutex(&self) {
        if !self.cfg.lock().claim_control_mutex {
            return;
        }
        if self.control_mutex.lock().is_some() {
            return;
        }
        for _ in 0..10 {
            if let Some(g) = runtime::acquire_gufo_tray_mutex() {
                *self.control_mutex.lock() = Some(g);
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn activate_control_plane(&self) {
        self.acquire_control_mutex();
        *self.workloads.lock() = runtime::adopt_live_workloads();
        let cfg = self.cfg.lock().clone();
        if cfg.auto_start_bridge && !cfg.bridge_script.is_empty() {
            let _ = runtime::ensure_bridge(&cfg);
        }
        if !cfg.lemond_bin.is_empty() {
            let _ = runtime::ensure_lemond(&cfg);
        }
        let _ = self.probe_all();

        let Some(me) = self.self_weak.lock().upgrade() else {
            return;
        };
        self.stop_watcher();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        if let Ok(handle) = std::thread::Builder::new()
            .name("hrpc-lmrunner-ctrl".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut tick = 0u64;
                while !stop_bg.load(Ordering::Relaxed) {
                    let root = me.cfg.lock().root_dir.clone();
                    if !root.is_empty() {
                        let ctl_path = Path::new(&root).join("gufo-control.txt");
                        if ctl_path.is_file() {
                            let raw = fs::read_to_string(&ctl_path).unwrap_or_default();
                            let _ = fs::remove_file(&ctl_path);
                            if let Some(cmd) = runtime::parse_control_command(&raw) {
                                me.handle_control_command(cmd);
                            }
                        }
                    }

                    // Keep PC awake & hold ComputeArbiter lease when any LLM slot is actively generating.
                    tick = tick.wrapping_add(1);
                    if tick % 4 == 0 {
                        let tel = me.probe_all();
                        let busy = tel.iter().any(|t| {
                            t.metrics.busy_slots.unwrap_or(0) > 0
                                || t.metrics.requests_processing.unwrap_or(0) > 0
                        });
                        let prev_busy = me.busy_active.swap(busy, Ordering::SeqCst);
                        if let Some(arb) = me.compute_arbiter.get() {
                            if busy {
                                let _ = arb.acquire(ComputeLeaseRequest {
                                    id: "lmrunner-active".into(),
                                    owner_module: "lmrunner".into(),
                                    tier: ComputeTier::ExclusiveHeavy,
                                    reserved_mb: 0,
                                    pid: None,
                                    binary_hash: None,
                                    idle_unload_secs: Some(60),
                                });
                            } else if prev_busy {
                                let _ = arb.release("lmrunner-active");
                            }
                        }

                        let keep_cfg = me.cfg.lock().keep_awake_while_busy;
                        if keep_cfg {
                            if me.keep_awake_active.swap(busy, Ordering::SeqCst) != busy {
                                runtime::set_keep_awake(busy);
                            }
                        } else if me.keep_awake_active.swap(false, Ordering::SeqCst) {
                            runtime::set_keep_awake(false);
                        }
                    }

                    std::thread::sleep(Duration::from_millis(500));
                }
            })
        {
            *self.watcher_stop.lock() = Some(stop);
            *self.watcher_thread.lock() = Some(handle);
        }
    }

    fn stop_watcher(&self) {
        if let Some(s) = self.watcher_stop.lock().take() {
            s.store(true, Ordering::SeqCst);
        }
        if let Some(h) = self.watcher_thread.lock().take() {
            let _ = h.join();
        }
    }

    fn deactivate_control_plane(&self) {
        self.stop_watcher();
        *self.control_mutex.lock() = None;
        if self.busy_active.swap(false, Ordering::SeqCst)
            && let Some(arb) = self.compute_arbiter.get()
        {
            let _ = arb.release("lmrunner-active");
        }
        if self.keep_awake_active.swap(false, Ordering::SeqCst) {
            runtime::set_keep_awake(false);
        }
    }

    fn handle_control_command(&self, cmd: ControlCommand) {
        match cmd {
            ControlCommand::StartGufo(model) => {
                let _ = self.switch_runner("gufo", model.as_deref(), None, None);
            }
            ControlCommand::StopForLemonade => {
                let cfg = self.cfg.lock().clone();
                runtime::stop_halobox(&cfg.root_dir);
                runtime::stop_gufo(&cfg.root_dir, &cfg.gufo_model);
                let mut c = self.cfg.lock();
                c.active_runner = "lemonade".into();
                let _ = c.save();
                runtime::write_shared_state_files(&c);
            }
            ControlCommand::StartHalobox { file, mode } => {
                let _ = self.switch_runner("halobox", Some(&file), mode.as_deref(), None);
            }
            ControlCommand::StartPair => {
                let _ = self.switch_runner("pair", None, None, None);
            }
            ControlCommand::RestartBridge => {
                let cfg = self.cfg.lock().clone();
                runtime::stop_bridge(&cfg);
                std::thread::sleep(Duration::from_millis(300));
                let _ = runtime::ensure_bridge(&cfg);
            }
        }
    }

    fn switch_runner(
        &self,
        target: &str,
        model_opt: Option<&str>,
        mode_opt: Option<&str>,
        backend_opt: Option<&str>,
    ) -> Result<Value, String> {
        let mut cfg = self.cfg.lock().clone();
        if cfg.root_dir.trim().is_empty() {
            return Err("root_dir not configured (run lmrunner.slot_in first)".into());
        }
        let target_low = target.trim().to_ascii_lowercase();
        if let Some(be) = backend_opt
            && matches!(be, "vulkan" | "rocm")
        {
            cfg.lemonade_backend = be.to_string();
        }

        match target_low.as_str() {
            "gufo" => {
                let presets = catalog::scan_gufo_models(&cfg.root_dir, cfg.vram_mode_gb);
                let chosen_key = model_opt
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&cfg.gufo_model)
                    .to_string();
                let preset = presets
                    .iter()
                    .find(|p| p.key.eq_ignore_ascii_case(&chosen_key))
                    .or_else(|| presets.iter().find(|p| p.fits_vram))
                    .ok_or_else(|| format!("no Gufo model found for '{chosen_key}'"))?;
                if !preset.fits_vram {
                    return Err(format!(
                        "{} needs ~{:.0} GB VRAM (current mode: {} GB)",
                        preset.key, preset.est_vram_gb, cfg.vram_mode_gb
                    ));
                }
                runtime::stop_halobox(&cfg.root_dir);
                runtime::unload_lemonade(self.http());
                runtime::stop_gufo(&cfg.root_dir, &cfg.gufo_model);
                cfg.active_runner = "gufo".into();
                cfg.gufo_model = preset.key.clone();
                cfg.save()?;
                runtime::write_shared_state_files(&cfg);
                let wl = runtime::start_gufo(&cfg.root_dir, &cfg.gufo_model, 8080, cfg.large_context)?;
                {
                    let mut list = self.workloads.lock();
                    list.retain(|w| w.runner_id != "gufo" && w.port != 8080);
                    list.push(wl.clone());
                    let _ = runtime::save_workloads(&list);
                }
                *self.cfg.lock() = cfg;
                Ok(json!({ "ok": true, "runner": "gufo", "model": wl.model, "workload": wl }))
            }
            "halobox" => {
                let models = catalog::scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs);
                let chosen_file = model_opt
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        if !cfg.halobox_model.is_empty() {
                            Some(cfg.halobox_model.clone())
                        } else {
                            models.first().and_then(|m| {
                                Path::new(&m.primary_path)
                                    .file_name()
                                    .map(|f| f.to_string_lossy().to_string())
                            })
                        }
                    })
                    .ok_or_else(|| "no halo-box model found".to_string())?;
                let est = catalog::estimate_halobox_vram_gb(&cfg.root_dir, &chosen_file);
                if est > 0.0 && !fits_vram_mode(est, cfg.vram_mode_gb) {
                    return Err(format!(
                        "{chosen_file} needs ~{est:.0} GB VRAM (current mode: {} GB)",
                        cfg.vram_mode_gb
                    ));
                }
                let mode = mode_opt
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| catalog::detect_best_halobox_mode(&cfg.root_dir, &chosen_file));
                runtime::stop_gufo(&cfg.root_dir, &cfg.gufo_model);
                runtime::unload_lemonade(self.http());
                runtime::stop_halobox(&cfg.root_dir);
                cfg.active_runner = "halobox".into();
                cfg.halobox_model = chosen_file.clone();
                cfg.halobox_mode = mode.clone();
                cfg.save()?;
                runtime::write_shared_state_files(&cfg);
                let wl = runtime::start_halobox_script(
                    &cfg.root_dir,
                    "halobox",
                    &chosen_file,
                    &mode,
                    8083,
                )?;
                {
                    let mut list = self.workloads.lock();
                    list.retain(|w| w.runner_id != "halobox" && w.port != 8083);
                    list.push(wl.clone());
                    let _ = runtime::save_workloads(&list);
                }
                *self.cfg.lock() = cfg;
                Ok(json!({ "ok": true, "runner": "halobox", "model": chosen_file, "mode": mode, "workload": wl }))
            }
            "pair" => {
                let hb_dir = Path::new(&cfg.root_dir).join("halobox").join("models");
                let mut hands: Option<String> = None;
                let mut brain: Option<String> = None;
                if let Ok(entries) = fs::read_dir(&hb_dir) {
                    for e in entries.flatten() {
                        let name = e.file_name().to_string_lossy().to_string();
                        let low = name.to_ascii_lowercase();
                        if !low.ends_with(".gguf") || low.contains("mmproj") || low.contains("-00002-of-") {
                            continue;
                        }
                        if hands.is_none() && low.contains("coder") {
                            hands = Some(name.clone());
                        }
                        if brain.is_none() && low.contains("chadrock") {
                            brain = Some(name);
                        }
                    }
                }
                let (Some(h), Some(b)) = (hands, brain) else {
                    return Err("coding pair requires both a Coder and a Chadrock GGUF in halobox\\models".into());
                };
                let est = catalog::estimate_halobox_vram_gb(&cfg.root_dir, &h)
                    + catalog::estimate_halobox_vram_gb(&cfg.root_dir, &b);
                if !fits_vram_mode(est, cfg.vram_mode_gb) {
                    return Err(format!(
                        "coding pair needs ~{est:.0} GB VRAM (current mode: {} GB)",
                        cfg.vram_mode_gb
                    ));
                }
                runtime::stop_gufo(&cfg.root_dir, &cfg.gufo_model);
                runtime::unload_lemonade(self.http());
                runtime::stop_halobox(&cfg.root_dir);
                cfg.active_runner = "pair".into();
                cfg.save()?;
                runtime::write_shared_state_files(&cfg);
                let wl_h = runtime::start_halobox_script(&cfg.root_dir, "pair-hands", &h, "ngram", 8083)?;
                let wl_b = runtime::start_halobox_script(&cfg.root_dir, "pair-brain", &b, "mtp", 8084)?;
                {
                    let mut list = self.workloads.lock();
                    list.retain(|w| w.port != 8083 && w.port != 8084);
                    list.push(wl_h.clone());
                    list.push(wl_b.clone());
                    let _ = runtime::save_workloads(&list);
                }
                *self.cfg.lock() = cfg;
                Ok(json!({ "ok": true, "runner": "pair", "hands": h, "brain": b, "workloads": [wl_h, wl_b] }))
            }
            "lemonade" => {
                runtime::stop_gufo(&cfg.root_dir, &cfg.gufo_model);
                runtime::stop_halobox(&cfg.root_dir);
                let _ = runtime::ensure_lemond(&cfg);
                let chosen = model_opt
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| {
                        if !cfg.lemonade_model.is_empty() {
                            Some(cfg.lemonade_model.clone())
                        } else {
                            runtime::lemonade_list_models(self.http(), cfg.vram_mode_gb)
                                .ok()
                                .and_then(|list| list.into_iter().find(|m| m.fits_vram).map(|m| m.id))
                        }
                    });
                cfg.active_runner = "lemonade".into();
                if let Some(ref m) = chosen {
                    cfg.lemonade_model = m.clone();
                    runtime::lemonade_load_model_async(
                        m.clone(),
                        cfg.lemonade_backend.clone(),
                        cfg.vram_mode_gb,
                    );
                }
                cfg.save()?;
                runtime::write_shared_state_files(&cfg);
                *self.cfg.lock() = cfg;
                Ok(json!({ "ok": true, "runner": "lemonade", "model": chosen }))
            }
            _ => Err(format!(
                "unknown runner '{target}' (gufo|halobox|lemonade|pair)"
            )),
        }
    }

    fn probe_all(&self) -> Vec<RunnerTelemetry> {
        let runners = self.cfg.lock().runners.clone();
        let workloads = self.workloads.lock().clone();
        let mut tracker = self.slot_tracker.lock();
        let mut results = Vec::with_capacity(runners.len());
        let mut any_openai_online = false;

        for r in &runners {
            let managed = workloads
                .iter()
                .find(|w| w.runner_id == r.id || w.port == r.port);
            let tel = runtime::probe_runner(self.http(), r, managed, &mut tracker);
            if tel.online && tel.openai_compat {
                any_openai_online = true;
            }
            results.push(tel);
        }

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

    pub fn bridge_port(&self) -> u16 {
        self.cfg.lock().bridge_port
    }

    /// Resolves an allowlisted loopback-only service alias to its local port for `hrpcd`'s `/proxy/*` route.
    pub fn resolve_proxy_port(&self, service: &str) -> Option<u16> {
        let cfg = self.cfg.lock().clone();
        match service.to_ascii_lowercase().as_str() {
            "lmchat" => Some(cfg.bridge_port),
            "lemonade" => Some(13305),
            "gufo" => cfg
                .runners
                .iter()
                .find(|r| r.id.eq_ignore_ascii_case("gufo"))
                .map(|r| r.port)
                .or(Some(8080)),
            "halobox" => cfg
                .runners
                .iter()
                .find(|r| r.id.eq_ignore_ascii_case("halobox"))
                .map(|r| r.port)
                .or(Some(8083)),
            "openai" => {
                let tel = self.probe_all();
                if let Some(online) = tel.iter().find(|t| t.online && t.openai_compat) {
                    return Some(online.port);
                }
                match cfg.active_runner.to_ascii_lowercase().as_str() {
                    "halobox" => Some(8083),
                    "lemonade" => Some(13305),
                    _ => Some(8080),
                }
            }
            _ => None,
        }
    }

    fn status_json(&self) -> Value {
        let cfg = self.cfg.lock().clone();
        let tel = self.probe_all();
        let active_openai = self.active_local_openai_url(&tel);
        let fleet_addr = hrpc_mesh::cached_self_address();
        let fleet_dns = hrpc_mesh::cached_self_dns_name();
        let fleet_host = hrpc_mesh::cached_self_host();
        let fleet_bridge_url = hrpc_mesh::cached_self_serve_url(cfg.bridge_port)
            .or_else(|| {
                hrpc_mesh::cached_self_serve_url(hrpc_proto::DEFAULT_EDGE_PORT)
                    .map(|base| format!("{}/proxy/lmchat/", base.trim_end_matches('/')))
            })
            .or_else(|| {
                fleet_host
                    .as_deref()
                    .map(|host| format!("http://{host}:7472/proxy/lmchat/"))
            });
        let fleet_openai_url = if active_openai.is_some() {
            hrpc_mesh::cached_self_serve_url(hrpc_proto::DEFAULT_EDGE_PORT)
                .map(|base| format!("{}/proxy/openai/v1", base.trim_end_matches('/')))
                .or_else(|| {
                    fleet_host
                        .as_deref()
                        .map(|host| format!("http://{host}:7472/proxy/openai/v1"))
                })
        } else {
            None
        };
        let models_count = catalog::scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs).len();
        let datasets_count = catalog::scan_datasets(&cfg.datasets_dir).len();
        let bridge_online = runtime::is_port_open("127.0.0.1", cfg.bridge_port);
        let lemond_online = runtime::is_port_open("127.0.0.1", 13305);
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
            "active_runner": cfg.active_runner,
            "vram_mode_gb": cfg.vram_mode_gb,
            "large_context": cfg.large_context,
            "gufo_model": cfg.gufo_model,
            "halobox_model": cfg.halobox_model,
            "halobox_mode": cfg.halobox_mode,
            "lemonade_model": cfg.lemonade_model,
            "lemonade_backend": cfg.lemonade_backend,
            "bridge_port": cfg.bridge_port,
            "bridge_online": bridge_online,
            "bridge_url": format!("http://127.0.0.1:{}/", cfg.bridge_port),
            "fleet_address": fleet_addr,
            "fleet_dns_name": fleet_dns,
            "fleet_bridge_url": fleet_bridge_url,
            "fleet_openai_url": fleet_openai_url,
            "control_mutex_held": self.control_mutex.lock().is_some(),
            "lemond_online": lemond_online,
            "keep_awake_active": self.keep_awake_active.load(Ordering::Relaxed),
            "busy": self.busy_active.load(Ordering::Relaxed),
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
            version: "0.2.0".into(),
            description: "Zero-copy Gufo/halo-box/Lemonade supervisor with Local\\GufoTrayIcon mutex, gufo-control.txt bridge orchestration, live /slots & Prometheus tok/s telemetry, dynamic openai_compat advertisement, and remote LoRA job dispatch.".into(),
            exclusive_hardware: true,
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
            self.activate_control_plane();
        } else {
            self.deactivate_control_plane();
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        // Detached inference backends, bridge, and lemond intentionally survive stop() / slot cutovers.
        self.running.store(false, Ordering::Relaxed);
        self.deactivate_control_plane();
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        if self.running.load(Ordering::Relaxed) {
            self.activate_control_plane();
        } else {
            self.acquire_control_mutex();
            *self.workloads.lock() = runtime::adopt_live_workloads();
            let _ = self.probe_all();
        }
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        // Keep detached inference backends, bridge, and lemond running across A/B slot handoff.
        *self.role.lock() = SlotRole::Standby;
        self.deactivate_control_plane();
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
                if *self.role.lock() == SlotRole::Active {
                    if next.auto_start_bridge && !next.bridge_script.is_empty() {
                        let _ = runtime::ensure_bridge(&next);
                    }
                    if !next.lemond_bin.is_empty() {
                        let _ = runtime::ensure_lemond(&next);
                    }
                }
                *self.cfg.lock() = next;
                let _ = self.probe_all();
                Ok(json!({
                    "report": report,
                    "status": self.status_json(),
                }))
            }
            "lmrunner.switch_runner" => {
                let target = params
                    .get("runner")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'runner' (gufo|halobox|lemonade|pair)".to_string())?;
                let model = params.get("model").and_then(|v| v.as_str());
                let mode = params.get("mode").and_then(|v| v.as_str());
                let backend = params.get("backend").and_then(|v| v.as_str());
                self.switch_runner(target, model, mode, backend)
            }
            "lmrunner.stop_all_llm" => {
                let cfg = self.cfg.lock().clone();
                runtime::stop_gufo(&cfg.root_dir, &cfg.gufo_model);
                runtime::stop_halobox(&cfg.root_dir);
                runtime::unload_lemonade(self.http());
                let _ = self.probe_all();
                Ok(json!({ "ok": true }))
            }
            "lmrunner.bridge_start" => {
                let cfg = self.cfg.lock().clone();
                if params.get("restart").and_then(|v| v.as_bool()).unwrap_or(false) {
                    runtime::stop_bridge(&cfg);
                    std::thread::sleep(Duration::from_millis(300));
                }
                let spawned = runtime::ensure_bridge(&cfg)?;
                let fleet_bridge_url = hrpc_mesh::cached_self_serve_url(cfg.bridge_port)
                    .or_else(|| {
                        hrpc_mesh::cached_self_serve_url(hrpc_proto::DEFAULT_EDGE_PORT)
                            .map(|base| format!("{}/proxy/lmchat/", base.trim_end_matches('/')))
                    })
                    .or_else(|| {
                        hrpc_mesh::cached_self_host()
                            .map(|host| format!("http://{host}:7472/proxy/lmchat/"))
                    });
                Ok(json!({
                    "ok": true,
                    "spawned": spawned,
                    "bridge_url": format!("http://127.0.0.1:{}/", cfg.bridge_port),
                    "fleet_bridge_url": fleet_bridge_url,
                }))
            }
            "lmrunner.bridge_stop" => {
                let cfg = self.cfg.lock().clone();
                runtime::stop_bridge(&cfg);
                Ok(json!({ "ok": true }))
            }
            "lmrunner.set_vram_mode" => {
                let gb = params
                    .get("gb")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "missing 'gb' (64|96)".to_string())?;
                let next_gb = if gb <= 64 { 64 } else { 96 };
                let mut cfg = self.cfg.lock().clone();
                cfg.vram_mode_gb = next_gb;
                cfg.save()?;
                runtime::write_shared_state_files(&cfg);
                *self.cfg.lock() = cfg;
                Ok(json!({ "ok": true, "vram_mode_gb": next_gb }))
            }
            "lmrunner.set_large_context" => {
                let enabled = params
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| "missing 'enabled'".to_string())?;
                let mut cfg = self.cfg.lock().clone();
                cfg.large_context = enabled;
                cfg.save()?;
                runtime::write_shared_state_files(&cfg);
                *self.cfg.lock() = cfg;
                Ok(json!({ "ok": true, "large_context": enabled }))
            }
            "lmrunner.gufo_models" => {
                let cfg = self.cfg.lock().clone();
                let list = catalog::scan_gufo_models(&cfg.root_dir, cfg.vram_mode_gb);
                Ok(json!({
                    "vram_mode_gb": cfg.vram_mode_gb,
                    "active_model": cfg.gufo_model,
                    "models": list,
                }))
            }
            "lmrunner.lemonade_models" => {
                let cfg = self.cfg.lock().clone();
                let list = runtime::lemonade_list_models(self.http(), cfg.vram_mode_gb)?;
                Ok(json!({
                    "vram_mode_gb": cfg.vram_mode_gb,
                    "backend": cfg.lemonade_backend,
                    "online": runtime::is_port_open("127.0.0.1", 13305),
                    "models": list,
                }))
            }
            "lmrunner.lemonade_load" => {
                let model = params
                    .get("model")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'model'".to_string())?;
                let backend = params.get("backend").and_then(|v| v.as_str());
                self.switch_runner("lemonade", Some(model), None, backend)
            }
            "lmrunner.lemonade_unload" => {
                runtime::unload_lemonade(self.http());
                Ok(json!({ "ok": true }))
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
                if let Some(v) = params.get("auto_start_bridge").and_then(|x| x.as_bool()) {
                    next.auto_start_bridge = v;
                }
                if let Some(v) = params.get("keep_awake_while_busy").and_then(|x| x.as_bool()) {
                    next.keep_awake_while_busy = v;
                }
                next.save()?;
                *self.cfg.lock() = next;
                Ok(self.status_json())
            }
            "lmrunner.models" => {
                let cfg = self.cfg.lock().clone();
                let models = catalog::scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs);
                let tel = self.probe_all();
                let loaded: Vec<String> = tel.iter().flat_map(|t| t.loaded_models.clone()).collect();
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
                    .or_else(|| cfg.runners.iter().find(|r| r.id == runner_id).map(|r| r.port))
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
                let decision =
                    select_llm_route(local_url.as_deref(), &peers, &eco, prefer_local, off_grid);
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
                let rpc_params = params.get("params").cloned().unwrap_or_else(|| json!({}));
                let preempt = params
                    .get("preempt_comfy")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let dataset_id = params
                    .get("dataset_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let require_compiled = params
                    .get("require_compiled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let dataset_meta = if let Some(ref did) = dataset_id {
                    let ds_list = catalog::scan_datasets(&cfg.datasets_dir);
                    let found = ds_list
                        .into_iter()
                        .find(|d| d.id.eq_ignore_ascii_case(did) || d.name.eq_ignore_ascii_case(did));
                    if let Some(ref d) = found
                        && require_compiled
                        && !d.compiled
                    {
                        return Err(format!("dataset '{}' is not compiled into bundle.zip yet", d.name));
                    }
                    found.map(|d| {
                        json!({
                            "id": d.id,
                            "name": d.name,
                            "target_arch": d.target_arch,
                            "image_count": d.image_count,
                            "compiled": d.compiled,
                            "bundle_path": d.bundle_path,
                        })
                    })
                } else {
                    None
                };

                let mut preempt_resp: Option<Value> = None;
                if preempt {
                    let r = self.rt.block_on(hrpc_mesh::forward_rpc(
                        &self.peers,
                        &target_peer,
                        "ai.comfy_free",
                        json!({}),
                    ));
                    preempt_resp = Some(serde_json::to_value(r).unwrap_or(Value::Null));
                }

                let resp = self.rt.block_on(hrpc_mesh::forward_rpc(
                    &self.peers,
                    &target_peer,
                    &rpc_method,
                    rpc_params,
                ));
                let entry = json!({
                    "ts": chrono::Utc::now().to_rfc3339(),
                    "peer": target_peer,
                    "method": rpc_method,
                    "dataset_id": dataset_id,
                    "dataset": dataset_meta,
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
                    "dataset": dataset_meta,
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
            modules: Vec::new(),
            update: None,
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: Default::default(),
            tags: Vec::new(),
            hub_priority: None,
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
    fn dynamic_openai_compat_capability_and_exclusive_flag() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let peers = hrpc_mesh::new_peer_table();
        let m = LmRunnerModule::new(rt.handle().clone(), peers);
        assert!(m.descriptor().exclusive_hardware);
        assert!(!m.capabilities().iter().any(|c| c == "openai_compat"));
        m.openai_compat_active.store(true, Ordering::Relaxed);
        assert!(m.capabilities().iter().any(|c| c == "openai_compat"));
    }

    #[test]
    fn vram_mode_fit_gating() {
        assert!(fits_vram_mode(92.0, 96));
        assert!(!fits_vram_mode(92.0, 64));
        assert!(fits_vram_mode(44.0, 64));
        assert!(fits_vram_mode(60.0, 64));
        assert!(!fits_vram_mode(64.0, 64));
    }
}
