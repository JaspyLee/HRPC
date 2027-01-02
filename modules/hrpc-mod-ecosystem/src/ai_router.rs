//! `ai_router` — Unified Tiered AI Router & Async Render Spool.
//!
//! Routes OpenAI-compatible chat calls across eco/micro (`macos_ai`) and heavy (`lmrunner`)
//! fleet tiers by prompt complexity, and spools image renders (`ai` / ComfyUI) durably
//! so prompts submitted while the GPU forge is asleep or busy never fail.

use crate::ctx::{
    basic_descriptor, epoch_now, load_json, make_short_id, preferred_spool_dir, save_json,
    EcosystemContext,
};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpoolJob {
    pub id: String,
    pub prompt: String,
    pub negative: String,
    pub preset: String, // "krea2" | "sdxl" | "custom"
    pub width: u32,
    pub height: u32,
    pub steps: u32,
    pub source_capture_id: Option<String>,
    pub status: String, // "queued" | "dispatched" | "done" | "failed" | "cancelled"
    pub created_epoch_s: u64,
    pub target_node: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiRouterConfig {
    pub eco_char_threshold: usize,
    pub prefer_low_power: bool,
    pub wake_forge_on_flush: bool,
}

impl Default for AiRouterConfig {
    fn default() -> Self {
        Self {
            eco_char_threshold: 450,
            prefer_low_power: true,
            wake_forge_on_flush: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AiRouterState {
    #[serde(default)]
    config: AiRouterConfig,
    #[serde(default)]
    spool: Vec<SpoolJob>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TierEndpoint {
    tier: String,
    node: String,
    module: String,
    chat_url: String,
    est_wall_w: u32,
}

fn resolve_lmrunner_chat_url(
    status: Option<&Value>,
    is_local: bool,
    peer_addr: &str,
    peer_port: u16,
) -> String {
    if is_local {
        if let Some(base) = status
            .and_then(|v| v.get("active_openai_url"))
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("{}/chat/completions", base.trim_end_matches('/'));
        }
        return "http://127.0.0.1:7472/proxy/openai/v1/chat/completions".to_string();
    }
    if let Some(base) = status
        .and_then(|v| v.get("fleet_openai_url"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("{}/chat/completions", base.trim_end_matches('/'));
    }
    let port = if peer_port == 0 { 7472 } else { peer_port };
    format!("http://{peer_addr}:{port}/proxy/openai/v1/chat/completions")
}

pub struct AiRouterModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<AiRouterState>,
    running: AtomicBool,
}

impl AiRouterModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = preferred_spool_dir("spool").join("render_spool.json");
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
            state: Mutex::new(AiRouterState::default()),
            running: AtomicBool::new(true),
        })
    }

    fn persist(&self, st: &AiRouterState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }

    fn discover_chat_tiers(&self) -> Vec<TierEndpoint> {
        let mut tiers = Vec::new();

        // Check self + peers for macos_ai (Tier 1 eco MLX) and lmrunner (Tier 2 heavy).
        if self.ctx.local_has_module("macos_ai") {
            tiers.push(TierEndpoint {
                tier: "eco".into(),
                node: self.ctx.hostname.clone(),
                module: "macos_ai".into(),
                chat_url: "http://127.0.0.1:18080/v1/chat/completions".into(),
                est_wall_w: 12,
            });
        }
        if self.ctx.local_has_module("lmrunner") {
            let st = self
                .ctx
                .call_local("lmrunner.status", json!({}))
                .ok();
            tiers.push(TierEndpoint {
                tier: "heavy".into(),
                node: self.ctx.hostname.clone(),
                module: "lmrunner".into(),
                chat_url: resolve_lmrunner_chat_url(st.as_ref(), true, "127.0.0.1", 7472),
                est_wall_w: 45,
            });
        }
        for p in self.ctx.online_peers() {
            if EcosystemContext::peer_has_module(&p, "macos_ai") {
                tiers.push(TierEndpoint {
                    tier: "eco".into(),
                    node: p.name.clone(),
                    module: "macos_ai".into(),
                    chat_url: format!("http://{}:18080/v1/chat/completions", p.address),
                    est_wall_w: 12,
                });
            }
            if EcosystemContext::peer_has_module(&p, "lmrunner") {
                let st = self
                    .ctx
                    .call_peer(&p.name, "lmrunner.status", json!({}), 1800)
                    .ok();
                tiers.push(TierEndpoint {
                    tier: "heavy".into(),
                    node: p.name.clone(),
                    module: "lmrunner".into(),
                    chat_url: resolve_lmrunner_chat_url(st.as_ref(), false, &p.address, p.port),
                    est_wall_w: 45,
                });
            }
        }
        tiers
    }

    fn discover_image_hosts(&self) -> Vec<String> {
        let mut hosts = Vec::new();
        if self.ctx.local_has_module("ai") {
            hosts.push(self.ctx.hostname.clone());
        }
        for p in self.ctx.online_peers() {
            if EcosystemContext::peer_has_module(&p, "ai") {
                hosts.push(p.name);
            }
        }
        hosts
    }

    pub fn enqueue_render(
        &self,
        prompt: String,
        negative: String,
        preset: String,
        width: u32,
        height: u32,
        steps: u32,
        source_capture_id: Option<String>,
    ) -> Result<SpoolJob, String> {
        let p = prompt.trim();
        if p.is_empty() {
            return Err("render prompt cannot be empty".into());
        }
        let job = SpoolJob {
            id: make_short_id(&format!("{}:{}", epoch_now(), p)),
            prompt: p.to_string(),
            negative,
            preset,
            width: width.clamp(256, 2048),
            height: height.clamp(256, 2048),
            steps: steps.clamp(1, 80),
            source_capture_id,
            status: "queued".into(),
            created_epoch_s: epoch_now(),
            target_node: None,
            note: Some("spooled — waiting for idle ComfyUI forge".into()),
        };
        let mut st = self.state.lock();
        st.spool.insert(0, job.clone());
        st.spool.truncate(64);
        self.persist(&st);
        Ok(job)
    }

    pub fn status_json(&self) -> Value {
        let tiers = self.discover_chat_tiers();
        let img_hosts = self.discover_image_hosts();
        let st = self.state.lock();
        let queued = st.spool.iter().filter(|j| j.status == "queued").count();
        json!({
            "ok": true,
            "tiers": tiers,
            "image_hosts": img_hosts,
            "spool_path": self.path.as_ref().map(|p| p.display().to_string()),
            "spool_queued": queued,
            "spool_total": st.spool.len(),
            "config": st.config,
        })
    }

    pub fn route_chat_internal(&self, params: Value) -> Result<Value, String> {
        let requested_tier = params
            .get("tier")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_ascii_lowercase();
        let prompt_str = params
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let messages = if let Some(arr) = params.get("messages").and_then(|v| v.as_array()) {
            json!(arr)
        } else if !prompt_str.trim().is_empty() {
            json!([{ "role": "user", "content": prompt_str }])
        } else {
            return Err("missing 'messages' or 'prompt'".into());
        };
        let max_tokens = params.get("max_tokens").and_then(|v| v.as_u64()).unwrap_or(512);
        let total_chars: usize = messages
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
                    .map(str::len)
                    .sum()
            })
            .unwrap_or(0);

        let cfg = self.state.lock().config.clone();
        let mut tiers = self.discover_chat_tiers();
        if tiers.is_empty() {
            return Err("no online AI chat tiers available (macos_ai / lmrunner)".into());
        }

        let desired = match requested_tier.as_str() {
            "micro" | "eco" => "eco",
            "heavy" => "heavy",
            _ => {
                if cfg.prefer_low_power && total_chars <= cfg.eco_char_threshold {
                    "eco"
                } else {
                    "heavy"
                }
            }
        };
        tiers.sort_by_key(|t| if t.tier == desired { 0 } else { 1 });

        let payload = json!({
            "model": params.get("model").and_then(|v| v.as_str()).unwrap_or("default"),
            "messages": messages,
            "max_tokens": max_tokens,
            "temperature": params.get("temperature").and_then(|v| v.as_f64()).unwrap_or(0.6),
        });

        let mut last_err = String::new();
        for t in tiers {
            match self.ctx.post_http_json(&t.chat_url, &payload, 30_000) {
                Ok(raw) => {
                    let reply = raw
                        .pointer("/choices/0/message/content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    return Ok(json!({
                        "ok": true,
                        "tier_used": t.tier,
                        "host_used": t.node,
                        "est_wall_w": t.est_wall_w,
                        "reply": reply,
                        "usage": raw.get("usage"),
                        "raw": raw,
                    }));
                }
                Err(e) => last_err = format!("{} ({}): {e}", t.node, t.tier),
            }
        }
        Err(format!("all AI tiers failed: {last_err}"))
    }
}

impl HrpcModule for AiRouterModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "ai_router",
            "Tiered AI Router & Render Spool",
            "Routes chat across eco/heavy LLM tiers by complexity and spools ComfyUI renders safely.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["ai_router".into(), "render_spool".into(), "openai_router".into()]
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
            "ai_router.status" => Ok(self.status_json()),
            "ai_router.route_chat" => self.route_chat_internal(params),
            "ai_router.spool_render" => {
                let prompt = params
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'prompt'")?
                    .to_string();
                let negative = params
                    .get("negative")
                    .and_then(|v| v.as_str())
                    .unwrap_or("blurry, watermark, low quality")
                    .to_string();
                let preset = params
                    .get("preset")
                    .and_then(|v| v.as_str())
                    .unwrap_or("krea2")
                    .to_string();
                let width = params.get("width").and_then(|v| v.as_u64()).unwrap_or(1024) as u32;
                let height = params.get("height").and_then(|v| v.as_u64()).unwrap_or(640) as u32;
                let steps = params.get("steps").and_then(|v| v.as_u64()).unwrap_or(10) as u32;
                let src = params
                    .get("source_capture_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let job = self.enqueue_render(prompt, negative, preset, width, height, steps, src)?;
                Ok(json!({ "ok": true, "job": job }))
            }
            "ai_router.spool_list" => {
                let st = self.state.lock();
                Ok(json!({ "ok": true, "jobs": st.spool }))
            }
            "ai_router.spool_cancel" => {
                let id = params.get("id").and_then(|v| v.as_str()).ok_or("missing 'id'")?;
                let mut st = self.state.lock();
                let mut changed = false;
                for j in st.spool.iter_mut() {
                    if j.id == id && j.status == "queued" {
                        j.status = "cancelled".into();
                        j.note = Some("cancelled by user".into());
                        changed = true;
                    }
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "cancelled": changed }))
            }
            "ai_router.spool_flush" => {
                let img_hosts = self.discover_image_hosts();
                let wake_if_asleep = params
                    .get("wake_if_asleep")
                    .and_then(|v| v.as_bool())
                    .unwrap_or_else(|| self.state.lock().config.wake_forge_on_flush);

                if img_hosts.is_empty() {
                    if wake_if_asleep {
                        let _ = self.ctx.call_local(
                            "power_orchestrator.ensure_awake",
                            json!({ "capability": "ai" }),
                        );
                    }
                    return Ok(json!({
                        "ok": true,
                        "flushed": 0,
                        "status": "no_online_forge",
                        "woke_requested": wake_if_asleep,
                    }));
                }

                let target_host = img_hosts[0].clone();
                let tgt_key = if target_host == self.ctx.hostname {
                    "local"
                } else {
                    target_host.as_str()
                };
                let comfy_ok = self
                    .ctx
                    .call_target(tgt_key, "ai.status", json!({}), 2500)
                    .ok()
                    .and_then(|v| v.get("comfy_running").and_then(|b| b.as_bool()))
                    .unwrap_or(false);
                if !comfy_ok {
                    return Ok(json!({
                        "ok": true,
                        "flushed": 0,
                        "target": target_host,
                        "status": "comfy_stopped",
                        "note": "Jobs remain safely queued until ComfyUI is launched.",
                    }));
                }

                let mut flushed = 0usize;
                let mut st = self.state.lock();
                for j in st.spool.iter_mut() {
                    if j.status == "queued" {
                        j.status = "dispatched".into();
                        j.target_node = Some(target_host.clone());
                        j.note = Some(format!("ready on {target_host} (ComfyUI online)"));
                        flushed += 1;
                    }
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "flushed": flushed, "target": target_host, "status": "dispatched" }))
            }
            "ai_router.configure" => {
                let mut st = self.state.lock();
                if let Some(t) = params.get("eco_char_threshold").and_then(|v| v.as_u64()) {
                    st.config.eco_char_threshold = (t as usize).clamp(64, 4096);
                }
                if let Some(b) = params.get("prefer_low_power").and_then(|v| v.as_bool()) {
                    st.config.prefer_low_power = b;
                }
                if let Some(b) = params.get("wake_forge_on_flush").and_then(|v| v.as_bool()) {
                    st.config.wake_forge_on_flush = b;
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "config": st.config }))
            }
            _ => Err(format!("unknown ai_router method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_core::ModuleManager;
    use hrpc_proto::SlotRole;

    #[test]
    fn spool_enqueue_and_cancel_roundtrip() {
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
        let m = AiRouterModule::new_in_memory(ctx);
        let r = m
            .handle_rpc("ai_router.spool_render", json!({ "prompt": "sleek aluminum cube", "preset": "krea2" }))
            .unwrap();
        let id = r["job"]["id"].as_str().unwrap().to_string();
        let c = m.handle_rpc("ai_router.spool_cancel", json!({ "id": id })).unwrap();
        assert_eq!(c["cancelled"], true);
    }

    #[test]
    fn resolve_lmrunner_chat_url_prefers_active_openai_and_proxy() {
        let local_st = json!({ "active_openai_url": "http://127.0.0.1:13305/api/v1" });
        assert_eq!(
            resolve_lmrunner_chat_url(Some(&local_st), true, "127.0.0.1", 7472),
            "http://127.0.0.1:13305/api/v1/chat/completions"
        );
        assert_eq!(
            resolve_lmrunner_chat_url(None, true, "127.0.0.1", 7472),
            "http://127.0.0.1:7472/proxy/openai/v1/chat/completions"
        );
        let peer_st = json!({ "fleet_openai_url": "http://100.104.85.38:7472/proxy/openai/v1" });
        assert_eq!(
            resolve_lmrunner_chat_url(Some(&peer_st), false, "100.104.85.38", 7472),
            "http://100.104.85.38:7472/proxy/openai/v1/chat/completions"
        );
        assert_eq!(
            resolve_lmrunner_chat_url(None, false, "100.104.85.38", 0),
            "http://100.104.85.38:7472/proxy/openai/v1/chat/completions"
        );
    }
}
