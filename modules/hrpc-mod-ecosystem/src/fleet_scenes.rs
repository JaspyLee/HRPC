//! `fleet_scenes` — Choreographed Fleet Scenes & One-Tap Rituals.
//!
//! Declarative multi-node rituals (Couch Co-Op, AI Forge, Eco Night, Off-Grid Survival,
//! plus user-defined scenes) resolved dynamically by module capability.

use crate::ctx::{basic_descriptor, epoch_now, load_json, save_json, state_dir, EcosystemContext};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneStep {
    /// Logical target selector: `"self"`, `"capability:<mod>"`, `"all_online"`, or peer name.
    pub target: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub builtin: bool,
    pub steps: Vec<SceneStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneRunRecord {
    pub scene_id: String,
    pub scene_name: String,
    pub ts_epoch_s: u64,
    pub dry_run: bool,
    pub ok_steps: usize,
    pub skipped_steps: usize,
    pub failed_steps: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScenesState {
    #[serde(default)]
    custom_scenes: Vec<SceneDefinition>,
    #[serde(default)]
    history: Vec<SceneRunRecord>,
}

impl Default for ScenesState {
    fn default() -> Self {
        Self {
            custom_scenes: Vec::new(),
            history: Vec::new(),
        }
    }
}

pub fn builtin_scenes() -> Vec<SceneDefinition> {
    vec![
        SceneDefinition {
            id: "couch_coop".into(),
            name: "Couch Co-Op".into(),
            description: "Wake gaming rigs, wake external display, check save-sync, and dim ambient lighting.".into(),
            builtin: true,
            steps: vec![
                SceneStep {
                    target: "self".into(),
                    method: "power_orchestrator.ensure_awake".into(),
                    params: json!({ "capability": "library" }),
                    optional: true,
                },
                SceneStep {
                    target: "capability:av".into(),
                    method: "av.tv_wake".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "capability:library".into(),
                    method: "library.status".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "ambient_aura.pulse".into(),
                    params: json!({ "preset": "cinema_dim", "broadcast": true }),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "wire.emit".into(),
                    params: json!({ "code": "SCENE", "priority": "info", "body": "Scene activated: Couch Co-Op" }),
                    optional: true,
                },
            ],
        },
        SceneDefinition {
            id: "ai_forge".into(),
            name: "AI Forge".into(),
            description: "Wake GPU forge, launch ComfyUI, check local LLM readiness, and signal cyan aura.".into(),
            builtin: true,
            steps: vec![
                SceneStep {
                    target: "self".into(),
                    method: "power_orchestrator.ensure_awake".into(),
                    params: json!({ "capability": "ai" }),
                    optional: true,
                },
                SceneStep {
                    target: "capability:ai".into(),
                    method: "ai.comfy_launch".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "capability:lmrunner".into(),
                    method: "lmrunner.status".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "ambient_aura.pulse".into(),
                    params: json!({ "preset": "forge_ready", "broadcast": true }),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "wire.emit".into(),
                    params: json!({ "code": "SCENE", "priority": "info", "body": "Scene activated: AI Forge" }),
                    optional: true,
                },
            ],
        },
        SceneDefinition {
            id: "eco_night".into(),
            name: "Eco Night".into(),
            description: "Free ComfyUI VRAM, unload idle MLX weights, dim room lights, and shift nodes to silent mode.".into(),
            builtin: true,
            steps: vec![
                SceneStep {
                    target: "capability:ai".into(),
                    method: "ai.comfy_free".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "capability:macos_ai".into(),
                    method: "macos_ai.unload".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "all_online".into(),
                    method: "tuning.set_mode".into(),
                    params: json!({ "mode": "silent" }),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "ambient_aura.pulse".into(),
                    params: json!({ "preset": "presence_away", "broadcast": true }),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "wire.emit".into(),
                    params: json!({ "code": "SCENE", "priority": "info", "body": "Scene activated: Eco Night" }),
                    optional: true,
                },
            ],
        },
        SceneDefinition {
            id: "off_grid_survival".into(),
            name: "Off-Grid Survival".into(),
            description: "Conserve backup battery: free GPU memory, silence desktops, pulse amber aura, and alert mesh.".into(),
            builtin: true,
            steps: vec![
                SceneStep {
                    target: "capability:ai".into(),
                    method: "ai.comfy_free".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "capability:macos_ai".into(),
                    method: "macos_ai.unload".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "all_online".into(),
                    method: "tuning.set_mode".into(),
                    params: json!({ "mode": "silent" }),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "ambient_aura.pulse".into(),
                    params: json!({ "preset": "off_grid", "broadcast": true }),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "wire.emit".into(),
                    params: json!({ "code": "OFFGRID", "priority": "warning", "body": "Off-Grid Survival active — conserving battery" }),
                    optional: true,
                },
            ],
        },
        SceneDefinition {
            id: "ai_headless".into(),
            name: "AI Headless".into(),
            description: "Power off built-in panel via Virtual Display, dim keyboard/rear RGB, hold display-required keep-awake, and verify AI endpoints.".into(),
            builtin: true,
            steps: vec![
                SceneStep {
                    target: "capability:ai_headless".into(),
                    method: "av.ai_headless_enter".into(),
                    params: json!({ "dim_rgb": true }),
                    optional: true,
                },
                SceneStep {
                    target: "capability:lmrunner".into(),
                    method: "lmrunner.status".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "capability:ai".into(),
                    method: "ai.status".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "wire.emit".into(),
                    params: json!({ "code": "SCENE", "priority": "info", "body": "Scene activated: AI Headless" }),
                    optional: true,
                },
            ],
        },
        SceneDefinition {
            id: "ai_headless_exit".into(),
            name: "Exit AI Headless".into(),
            description: "Wake built-in panel, restore keyboard/rear RGB lighting, and release display-required keep-awake.".into(),
            builtin: true,
            steps: vec![
                SceneStep {
                    target: "capability:ai_headless".into(),
                    method: "av.ai_headless_exit".into(),
                    params: json!({}),
                    optional: true,
                },
                SceneStep {
                    target: "self".into(),
                    method: "wire.emit".into(),
                    params: json!({ "code": "SCENE", "priority": "info", "body": "Scene activated: Exit AI Headless" }),
                    optional: true,
                },
            ],
        },
    ]
}

pub struct FleetScenesModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<ScenesState>,
    running: AtomicBool,
}

impl FleetScenesModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = state_dir().join("fleet_scenes.json");
        let st = load_json(&p);
        Arc::new(Self {
            ctx,
            path: Some(p),
            state: Mutex::new(st),
            running: AtomicBool::new(false),
        })
    }

    #[cfg(test)]
    fn new_in_memory(ctx: EcosystemContext) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            path: None,
            state: Mutex::new(ScenesState::default()),
            running: AtomicBool::new(true),
        })
    }

    fn persist(&self, st: &ScenesState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }

    fn all_scenes(&self) -> Vec<SceneDefinition> {
        let mut out = builtin_scenes();
        let st = self.state.lock();
        for c in &st.custom_scenes {
            if let Some(pos) = out.iter().position(|b| b.id == c.id) {
                out[pos] = c.clone();
            } else {
                out.push(c.clone());
            }
        }
        out
    }

    fn resolve_targets(&self, selector: &str) -> Vec<String> {
        if selector == "self" || selector == "local" {
            return vec!["local".into()];
        }
        if selector == "all_online" {
            let mut list = vec!["local".into()];
            for p in self.ctx.online_peers() {
                list.push(p.name);
            }
            return list;
        }
        if let Some(cap) = selector.strip_prefix("capability:") {
            let mut list = Vec::new();
            if self.ctx.local_has_module(cap) {
                list.push("local".into());
            }
            for p in self.ctx.online_peers() {
                if EcosystemContext::peer_has_module(&p, cap) {
                    list.push(p.name);
                }
            }
            return list;
        }
        vec![selector.to_string()]
    }
}

impl HrpcModule for FleetScenesModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "fleet_scenes",
            "Choreographed Fleet Scenes",
            "One-tap multi-node rituals dynamically routed by module capability.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["fleet_scenes".into(), "scenes".into(), "rituals".into()]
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
            "fleet_scenes.status" => {
                let scenes = self.all_scenes();
                let st = self.state.lock();
                Ok(json!({
                    "ok": true,
                    "scene_count": scenes.len(),
                    "last_run": st.history.first(),
                    "scenes": scenes.iter().map(|s| json!({
                        "id": s.id, "name": s.name, "description": s.description, "builtin": s.builtin, "steps": s.steps.len()
                    })).collect::<Vec<_>>(),
                }))
            }
            "fleet_scenes.list" => Ok(json!({ "ok": true, "scenes": self.all_scenes() })),
            "fleet_scenes.history" => {
                let st = self.state.lock();
                Ok(json!({ "ok": true, "history": st.history }))
            }
            "fleet_scenes.activate" => {
                let id = params
                    .get("id")
                    .or_else(|| params.get("scene"))
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'id'")?;
                let dry_run = params.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
                let scene = self
                    .all_scenes()
                    .into_iter()
                    .find(|s| s.id.eq_ignore_ascii_case(id))
                    .ok_or_else(|| format!("unknown scene '{id}'"))?;

                let mut step_results = Vec::new();
                let (mut ok_n, mut skip_n, mut fail_n) = (0usize, 0usize, 0usize);

                for step in &scene.steps {
                    let targets = self.resolve_targets(&step.target);
                    if targets.is_empty() {
                        skip_n += 1;
                        step_results.push(json!({
                            "target": step.target,
                            "method": step.method,
                            "status": "skipped",
                            "note": "no matching online host",
                        }));
                        continue;
                    }
                    for tgt in targets {
                        if dry_run {
                            ok_n += 1;
                            step_results.push(json!({
                                "target": tgt,
                                "method": step.method,
                                "params": step.params,
                                "status": "dry_run",
                            }));
                        } else {
                            match self.ctx.call_target(&tgt, &step.method, step.params.clone(), 4500) {
                                Ok(_) => {
                                    ok_n += 1;
                                    step_results.push(json!({ "target": tgt, "method": step.method, "status": "ok" }));
                                }
                                Err(e) if step.optional => {
                                    skip_n += 1;
                                    step_results.push(json!({ "target": tgt, "method": step.method, "status": "skipped", "note": e }));
                                }
                                Err(e) => {
                                    fail_n += 1;
                                    step_results.push(json!({ "target": tgt, "method": step.method, "status": "failed", "error": e }));
                                }
                            }
                        }
                    }
                }

                let rec = SceneRunRecord {
                    scene_id: scene.id.clone(),
                    scene_name: scene.name.clone(),
                    ts_epoch_s: epoch_now(),
                    dry_run,
                    ok_steps: ok_n,
                    skipped_steps: skip_n,
                    failed_steps: fail_n,
                };
                {
                    let mut st = self.state.lock();
                    st.history.insert(0, rec.clone());
                    st.history.truncate(24);
                    self.persist(&st);
                }

                Ok(json!({
                    "ok": fail_n == 0,
                    "scene": scene.id,
                    "dry_run": dry_run,
                    "summary": rec,
                    "steps": step_results,
                }))
            }
            "fleet_scenes.upsert" => {
                let mut def: SceneDefinition = serde_json::from_value(params)
                    .map_err(|e| format!("invalid scene definition: {e}"))?;
                def.builtin = false;
                if def.id.trim().is_empty() {
                    return Err("scene id required".into());
                }
                let mut st = self.state.lock();
                if let Some(pos) = st.custom_scenes.iter().position(|s| s.id == def.id) {
                    st.custom_scenes[pos] = def.clone();
                } else {
                    st.custom_scenes.push(def.clone());
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "scene": def }))
            }
            "fleet_scenes.delete" => {
                let id = params.get("id").and_then(|v| v.as_str()).ok_or("missing 'id'")?;
                let mut st = self.state.lock();
                let before = st.custom_scenes.len();
                st.custom_scenes.retain(|s| s.id != id);
                self.persist(&st);
                Ok(json!({ "ok": true, "removed": st.custom_scenes.len() != before }))
            }
            _ => Err(format!("unknown fleet_scenes method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_core::ModuleManager;
    use hrpc_proto::SlotRole;

    #[test]
    fn dry_run_activates_builtin_scene() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let ctx = EcosystemContext {
            node_id: "n1".into(),
            hostname: "host".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            modules: Arc::new(ModuleManager::new(SlotRole::Active)),
            peers: Arc::new(parking_lot::RwLock::new(Vec::new())),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        };
        let m = FleetScenesModule::new_in_memory(ctx);
        let r = m
            .handle_rpc("fleet_scenes.activate", json!({ "id": "couch_coop", "dry_run": true }))
            .unwrap();
        assert_eq!(r["ok"], true);
        assert_eq!(r["dry_run"], true);
        assert!(r["steps"].as_array().unwrap().len() >= 4);
    }

    #[test]
    fn dry_run_activates_ai_headless_scenes() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let ctx = EcosystemContext {
            node_id: "n1".into(),
            hostname: "host".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            modules: Arc::new(ModuleManager::new(SlotRole::Active)),
            peers: Arc::new(parking_lot::RwLock::new(Vec::new())),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        };
        let m = FleetScenesModule::new_in_memory(ctx);
        let enter = m
            .handle_rpc("fleet_scenes.activate", json!({ "id": "ai_headless", "dry_run": true }))
            .unwrap();
        assert_eq!(enter["ok"], true);
        let exit = m
            .handle_rpc("fleet_scenes.activate", json!({ "id": "ai_headless_exit", "dry_run": true }))
            .unwrap();
        assert_eq!(exit["ok"], true);
    }
}
