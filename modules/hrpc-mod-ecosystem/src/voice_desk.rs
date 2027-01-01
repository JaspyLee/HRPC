//! `voice_desk` — Local Push-to-Talk Voice Companion.
//!
//! Deterministic zero-latency local intent router translating natural transcripts
//! into fleet actions (scenes, power queries, wakes, renders, diagnostics, digests,
//! broadcasts), with optional local Whisper endpoint config and DualSense Mute PTT.

use crate::ctx::{basic_descriptor, epoch_now, load_json, save_json, state_dir, EcosystemContext};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ParsedVoiceIntent {
    pub intent: String,
    pub method: String,
    pub params: Value,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceDeskConfig {
    pub whisper_url: Option<String>,
    pub ptt_button: String,
    pub use_ds_bt_mic: bool,
}

impl Default for VoiceDeskConfig {
    fn default() -> Self {
        Self {
            whisper_url: None,
            ptt_button: "mute".into(),
            use_ds_bt_mic: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceHistoryItem {
    pub ts_epoch_s: u64,
    pub transcript: String,
    pub intent: String,
    pub ok: bool,
    pub summary: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct VoiceState {
    #[serde(default)]
    config: VoiceDeskConfig,
    #[serde(default)]
    history: Vec<VoiceHistoryItem>,
}

/// Deterministic local intent parser (zero cloud, <1ms).
pub fn parse_voice_intent(raw: &str) -> ParsedVoiceIntent {
    let t = raw.trim();
    let lower = t.to_ascii_lowercase();

    if lower.contains("couch co-op") || lower.contains("couch coop") || lower.contains("movie night") {
        return ParsedVoiceIntent {
            intent: "scene.couch_coop".into(),
            method: "fleet_scenes.activate".into(),
            params: json!({ "id": "couch_coop" }),
            confidence: 0.95,
        };
    }
    if lower.contains("ai forge") || lower.contains("start comfy") {
        return ParsedVoiceIntent {
            intent: "scene.ai_forge".into(),
            method: "fleet_scenes.activate".into(),
            params: json!({ "id": "ai_forge" }),
            confidence: 0.95,
        };
    }
    if lower.contains("eco night") || lower.contains("goodnight") || lower.contains("sleep fleet") {
        return ParsedVoiceIntent {
            intent: "scene.eco_night".into(),
            method: "fleet_scenes.activate".into(),
            params: json!({ "id": "eco_night" }),
            confidence: 0.93,
        };
    }
    if lower.contains("off grid") || lower.contains("off-grid") || lower.contains("blackout") {
        return ParsedVoiceIntent {
            intent: "scene.off_grid_survival".into(),
            method: "fleet_scenes.activate".into(),
            params: json!({ "id": "off_grid_survival" }),
            confidence: 0.95,
        };
    }
    if lower.contains("free vram") || lower.contains("clear vram") {
        return ParsedVoiceIntent {
            intent: "ai.free_vram".into(),
            method: "ai.comfy_free".into(),
            params: json!({}),
            confidence: 0.94,
        };
    }
    if lower.contains("battery") || lower.contains("bluetti") || lower.contains("watts") || lower.contains("power") {
        return ParsedVoiceIntent {
            intent: "power.evaluate".into(),
            method: "power_orchestrator.evaluate".into(),
            params: json!({}),
            confidence: 0.88,
        };
    }
    if lower.contains("doctor") || lower.contains("diagnose") || lower.contains("health") {
        return ParsedVoiceIntent {
            intent: "fleet.diagnose".into(),
            method: "fleet_doctor.diagnose".into(),
            params: json!({}),
            confidence: 0.9,
        };
    }
    if lower.contains("digest") || lower.contains("daily brief") || lower.contains("fleet summary") {
        return ParsedVoiceIntent {
            intent: "fleet.digest".into(),
            method: "fleet_historian.digest".into(),
            params: json!({}),
            confidence: 0.9,
        };
    }
    if let Some(rest) = lower.strip_prefix("wake ") {
        let tgt = rest.trim();
        return ParsedVoiceIntent {
            intent: "power.wake".into(),
            method: "power_orchestrator.ensure_awake".into(),
            params: json!({ "target": tgt }),
            confidence: 0.9,
        };
    }
    for prefix in ["generate ", "render ", "krea "] {
        if lower.starts_with(prefix) {
            let prompt = t[prefix.len()..].trim();
            return ParsedVoiceIntent {
                intent: "ai.spool_render".into(),
                method: "ai_router.spool_render".into(),
                params: json!({ "prompt": prompt, "preset": "krea2" }),
                confidence: 0.87,
            };
        }
    }
    for prefix in ["broadcast ", "announce ", "tell fleet "] {
        if lower.starts_with(prefix) {
            let msg = t[prefix.len()..].trim();
            return ParsedVoiceIntent {
                intent: "wire.broadcast".into(),
                method: "wire.emit".into(),
                params: json!({ "code": "VOICE", "priority": "info", "body": msg }),
                confidence: 0.88,
            };
        }
    }

    ParsedVoiceIntent {
        intent: "ai.chat".into(),
        method: "ai_router.route_chat".into(),
        params: json!({ "tier": "auto", "prompt": t, "max_tokens": 220 }),
        confidence: 0.5,
    }
}

pub struct VoiceDeskModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<VoiceState>,
    running: AtomicBool,
}

impl VoiceDeskModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = state_dir().join("voice_desk.json");
        let st = load_json(&p);
        Arc::new(Self {
            ctx,
            path: Some(p),
            state: Mutex::new(st),
            running: AtomicBool::new(false),
        })
    }

    fn persist(&self, st: &VoiceState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }
}

impl HrpcModule for VoiceDeskModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "voice_desk",
            "Voice Desk",
            "100% local push-to-talk voice intent router for fleet scenes, power queries, and renders.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["voice_desk".into(), "ptt_companion".into()]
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
            "voice_desk.status" => {
                let st = self.state.lock();
                Ok(json!({
                    "ok": true,
                    "config": st.config,
                    "ds_bt_mic_available": self.ctx.local_has_module("ds_bt_mic"),
                    "history_count": st.history.len(),
                    "last": st.history.first(),
                }))
            }
            "voice_desk.parse_intent" => {
                let text = params
                    .get("transcript")
                    .or_else(|| params.get("text"))
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'transcript'")?;
                let parsed = parse_voice_intent(text);
                Ok(json!({ "ok": true, "parsed": parsed }))
            }
            "voice_desk.command" => {
                let text = params
                    .get("transcript")
                    .or_else(|| params.get("text"))
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'transcript'")?;
                let dry_run = params.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
                let parsed = parse_voice_intent(text);
                let exec = if dry_run {
                    Ok(json!({ "dry_run": true, "would_call": parsed.method, "params": parsed.params }))
                } else {
                    self.ctx.call_local(&parsed.method, parsed.params.clone())
                };
                let (ok, summary) = match &exec {
                    Ok(v) => (
                        true,
                        v.get("reply")
                            .and_then(|s| s.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("executed {}", parsed.intent)),
                    ),
                    Err(e) => (false, e.clone()),
                };
                {
                    let mut st = self.state.lock();
                    st.history.insert(
                        0,
                        VoiceHistoryItem {
                            ts_epoch_s: epoch_now(),
                            transcript: text.to_string(),
                            intent: parsed.intent.clone(),
                            ok,
                            summary: summary.clone(),
                        },
                    );
                    st.history.truncate(20);
                    self.persist(&st);
                }
                match exec {
                    Ok(result) => Ok(json!({ "ok": true, "parsed": parsed, "result": result, "summary": summary })),
                    Err(e) => Ok(json!({ "ok": false, "parsed": parsed, "error": e, "summary": summary })),
                }
            }
            "voice_desk.history" => {
                let st = self.state.lock();
                Ok(json!({ "ok": true, "history": st.history }))
            }
            "voice_desk.configure" => {
                let mut st = self.state.lock();
                if let Some(u) = params.get("whisper_url") {
                    st.config.whisper_url = u.as_str().filter(|s| !s.trim().is_empty()).map(str::to_string);
                }
                if let Some(b) = params.get("ptt_button").and_then(|v| v.as_str()) {
                    st.config.ptt_button = b.to_string();
                }
                if let Some(b) = params.get("use_ds_bt_mic").and_then(|v| v.as_bool()) {
                    st.config.use_ds_bt_mic = b;
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "config": st.config }))
            }
            _ => Err(format!("unknown voice_desk method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_core_fleet_voice_intents() {
        assert_eq!(parse_voice_intent("Start Couch Co-Op please").intent, "scene.couch_coop");
        assert_eq!(parse_voice_intent("Goodnight, sleep fleet").intent, "scene.eco_night");
        assert_eq!(parse_voice_intent("How is the Bluetti battery?").intent, "power.evaluate");
        assert_eq!(parse_voice_intent("wake forge").intent, "power.wake");
        assert_eq!(parse_voice_intent("render sleek obsidian cube").intent, "ai.spool_render");
        assert_eq!(parse_voice_intent("tell fleet dinner is ready").intent, "wire.broadcast");
    }
}
