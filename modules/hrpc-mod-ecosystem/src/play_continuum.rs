//! `play_continuum` — One-Tap Game Handoff & Auto-Stream Broker.
//!
//! Resolves whether a game should run locally with synced saves or stream via
//! Moonlight/Sunshine from an awake desktop host matched to the client display profile.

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
pub struct DisplayProfile {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub label: String,
}

pub fn match_display_profile(client_os: &str, client_hint: &str) -> DisplayProfile {
    let os = client_os.trim().to_ascii_lowercase();
    let h = client_hint.trim().to_ascii_lowercase();
    if h.contains("z13") || h.contains("rog_flow") || h.contains("rog-flow") {
        DisplayProfile { width: 2560, height: 1600, hz: 180, label: "Tablet 1600p/180Hz".into() }
    } else if h.contains("ally") || h.contains("bazzite") || h.contains("handheld") {
        DisplayProfile { width: 1920, height: 1080, hz: 120, label: "Handheld 1080p/120Hz".into() }
    } else if h.contains("ipad") || os == "ipados" {
        DisplayProfile { width: 2388, height: 1668, hz: 120, label: "iPad Pro 120Hz".into() }
    } else if h.contains("iphone") || os == "ios" {
        DisplayProfile { width: 1792, height: 828, hz: 60, label: "iPhone 60Hz".into() }
    } else if os == "macos" || h.contains("mac") {
        DisplayProfile { width: 3840, height: 2160, hz: 120, label: "macOS 4K/120Hz".into() }
    } else {
        DisplayProfile { width: 1920, height: 1080, hz: 60, label: "Standard 1080p/60Hz".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSession {
    pub game_title: String,
    pub game_id: Option<String>,
    pub mode: String, // "local_synced" | "moonlight_stream"
    pub host_node: String,
    pub client_node: String,
    pub profile: DisplayProfile,
    pub started_epoch_s: u64,
    pub last_checkpoint_epoch_s: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ContinuumState {
    #[serde(default)]
    prefer_local_when_installed: bool,
    #[serde(default)]
    auto_checkpoint_wire: bool,
    #[serde(default)]
    active_session: Option<ActiveSession>,
    #[serde(default)]
    recent: Vec<ActiveSession>,
}

pub struct PlayContinuumModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<ContinuumState>,
    running: AtomicBool,
}

impl PlayContinuumModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = state_dir().join("play_continuum.json");
        let st = load_json(&p);
        Arc::new(Self {
            ctx,
            path: Some(p),
            state: Mutex::new(st),
            running: AtomicBool::new(false),
        })
    }

    fn persist(&self, st: &ContinuumState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }

    fn best_stream_host(&self) -> (String, String, bool) {
        // Prefer an online desktop node advertising both `library` and `ai`/NVIDIA GPU.
        let mut best: Option<(u32, String, String, bool)> = None;
        if self.ctx.local_has_module("library") && self.ctx.os == "windows" {
            let score = if self.ctx.local_has_module("ai") { 100 } else { 70 };
            best = Some((score, self.ctx.hostname.clone(), "127.0.0.1".into(), true));
        }
        for p in self.ctx.online_peers() {
            if EcosystemContext::peer_has_module(&p, "library") {
                let score = if p.os == "windows" { 90 } else { 60 }
                    + if EcosystemContext::peer_has_module(&p, "ai") { 10 } else { 0 };
                let host_addr = p.dns_name.clone().unwrap_or_else(|| p.address.clone());
                if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
                    best = Some((score, p.name.clone(), host_addr, true));
                }
            }
        }
        if let Some((_, name, addr, online)) = best {
            (name, addr, online)
        } else {
            (self.ctx.hostname.clone(), "127.0.0.1".into(), false)
        }
    }
}

impl HrpcModule for PlayContinuumModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "play_continuum",
            "Play Continuum",
            "One-tap cross-device game handoff, save checkpointing, and auto-matched stream brokering.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["play_continuum".into(), "game_handoff".into(), "stream_broker".into()]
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
            "play_continuum.status" => {
                let st = self.state.lock();
                let (host, addr, online) = self.best_stream_host();
                Ok(json!({
                    "ok": true,
                    "best_stream_host": host,
                    "best_stream_address": addr,
                    "host_online": online,
                    "active_session": st.active_session,
                    "recent_count": st.recent.len(),
                    "prefer_local_when_installed": st.prefer_local_when_installed,
                }))
            }
            "play_continuum.resolve" => {
                let title = params
                    .get("title")
                    .or_else(|| params.get("game"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Selected Game")
                    .to_string();
                let game_id = params.get("game_id").and_then(|v| v.as_str()).map(str::to_string);
                let client_os = params
                    .get("client_os")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.ctx.os);
                let client_node = params
                    .get("client_node")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.ctx.hostname);
                let installed_local = params
                    .get("installed_local")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let profile = match_display_profile(client_os, client_node);
                let (host_name, host_addr, host_online) = self.best_stream_host();
                let mode = if installed_local && !client_os.eq_ignore_ascii_case("ipados") && !client_os.eq_ignore_ascii_case("ios") {
                    "local_synced"
                } else {
                    "moonlight_stream"
                };
                let moonlight_uri = if mode == "moonlight_stream" {
                    Some(format!(
                        "moonlight://{host_addr}/?width={}&height={}&fps={}",
                        profile.width, profile.height, profile.hz
                    ))
                } else {
                    None
                };
                Ok(json!({
                    "ok": true,
                    "game_title": title,
                    "game_id": game_id,
                    "client_node": client_node,
                    "mode": mode,
                    "host_node": host_name,
                    "host_address": host_addr,
                    "host_online": host_online,
                    "needs_wake": !host_online && mode == "moonlight_stream",
                    "display_profile": profile,
                    "moonlight_uri": moonlight_uri,
                }))
            }
            "play_continuum.handoff" => {
                let resolved = self.handle_rpc("play_continuum.resolve", params.clone())?;
                let host = resolved["host_node"].as_str().unwrap_or(&self.ctx.hostname).to_string();
                let needs_wake = resolved["needs_wake"].as_bool().unwrap_or(false);
                if needs_wake {
                    let _ = self.ctx.call_local(
                        "power_orchestrator.ensure_awake",
                        json!({ "capability": "library" }),
                    );
                }
                let profile: DisplayProfile =
                    serde_json::from_value(resolved["display_profile"].clone()).unwrap_or(DisplayProfile {
                        width: 1920, height: 1080, hz: 60, label: "Standard".into(),
                    });
                let sess = ActiveSession {
                    game_title: resolved["game_title"].as_str().unwrap_or("Game").into(),
                    game_id: resolved["game_id"].as_str().map(str::to_string),
                    mode: resolved["mode"].as_str().unwrap_or("moonlight_stream").into(),
                    host_node: host,
                    client_node: resolved["client_node"].as_str().unwrap_or(&self.ctx.hostname).into(),
                    profile,
                    started_epoch_s: epoch_now(),
                    last_checkpoint_epoch_s: None,
                };
                {
                    let mut st = self.state.lock();
                    st.active_session = Some(sess.clone());
                    st.recent.insert(0, sess.clone());
                    st.recent.truncate(12);
                    self.persist(&st);
                }
                Ok(json!({ "ok": true, "session": sess, "plan": resolved }))
            }
            "play_continuum.checkpoint" => {
                let mut st = self.state.lock();
                let title = if let Some(ref mut s) = st.active_session {
                    s.last_checkpoint_epoch_s = Some(epoch_now());
                    s.game_title.clone()
                } else {
                    params
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Active Library")
                        .to_string()
                };
                let wire_it = st.auto_checkpoint_wire;
                self.persist(&st);
                drop(st);
                if wire_it {
                    self.ctx.emit_wire("SAVE_SYNC", "info", &format!("Checkpoint saved: {title}"));
                }
                Ok(json!({ "ok": true, "title": title, "ts_epoch_s": epoch_now() }))
            }
            "play_continuum.configure" => {
                let mut st = self.state.lock();
                if let Some(b) = params.get("prefer_local_when_installed").and_then(|v| v.as_bool()) {
                    st.prefer_local_when_installed = b;
                }
                if let Some(b) = params.get("auto_checkpoint_wire").and_then(|v| v.as_bool()) {
                    st.auto_checkpoint_wire = b;
                }
                self.persist(&st);
                Ok(json!({
                    "ok": true,
                    "prefer_local_when_installed": st.prefer_local_when_installed,
                    "auto_checkpoint_wire": st.auto_checkpoint_wire,
                }))
            }
            _ => Err(format!("unknown play_continuum method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_profile_matches_clients() {
        let z = match_display_profile("windows", "ROG_Flow");
        assert_eq!((z.width, z.height, z.hz), (2560, 1600, 180));
        let a = match_display_profile("linux", "ally-x");
        assert_eq!((a.width, a.height, a.hz), (1920, 1080, 120));
        let m = match_display_profile("macos", "mac-mini");
        assert_eq!((m.width, m.height, m.hz), (3840, 2160, 120));
    }
}
