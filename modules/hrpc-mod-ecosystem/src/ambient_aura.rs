//! `ambient_aura` — Ambient Room Presence & Peripheral Feedback.
//!
//! Coordinates subtle color/brightness signals across `surfaces`, `peripherals`,
//! and `gpio_bridge`, honoring quiet hours and workload quiescing.

use crate::ctx::{basic_descriptor, epoch_now, load_json, save_json, state_dir, EcosystemContext};
use chrono::Timelike;
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuraConfig {
    pub ble_presence_dim: bool,
    pub quiet_start_hour: u32,
    pub quiet_end_hour: u32,
    pub haptic_chime: bool,
}

impl Default for AuraConfig {
    fn default() -> Self {
        Self {
            ble_presence_dim: true,
            quiet_start_hour: 23,
            quiet_end_hour: 7,
            haptic_chime: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuraSignal {
    pub preset: String,
    pub hex: String,
    pub brightness_pct: u8,
    pub ts_epoch_s: u64,
    pub source_node: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuraState {
    #[serde(default)]
    config: AuraConfig,
    #[serde(default = "default_presence")]
    presence_state: String,
    #[serde(default)]
    last_signal: Option<AuraSignal>,
}

fn default_presence() -> String {
    "home".into()
}

impl Default for AuraState {
    fn default() -> Self {
        Self {
            config: AuraConfig::default(),
            presence_state: default_presence(),
            last_signal: None,
        }
    }
}

pub fn preset_palette(preset: &str) -> (&'static str, u8, &'static str) {
    match preset.trim().to_ascii_lowercase().as_str() {
        "render_done" | "emerald" => ("#34D399", 80, "static"),
        "alert_warn" | "amber" => ("#FBBF24", 85, "breathe"),
        "off_grid" => ("#F59E0B", 50, "breathe"),
        "cinema_dim" | "cinema" => ("#1E1B4B", 10, "static"),
        "forge_ready" | "cyan" => ("#38BDF8", 75, "static"),
        "presence_away" | "away" => ("#000000", 0, "static"),
        "presence_home" | "home" => ("#38BDF8", 65, "static"),
        _ => ("#A78BFA", 60, "static"),
    }
}

fn in_quiet_hours(hour: u32, start: u32, end: u32) -> bool {
    if start == end {
        return false;
    }
    if start < end {
        hour >= start && hour < end
    } else {
        hour >= start || hour < end
    }
}

pub struct AmbientAuraModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<AuraState>,
    running: AtomicBool,
}

impl AmbientAuraModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = state_dir().join("ambient_aura.json");
        let st = load_json(&p);
        Arc::new(Self {
            ctx,
            path: Some(p),
            state: Mutex::new(st),
            running: AtomicBool::new(false),
        })
    }

    fn persist(&self, st: &AuraState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }

    fn apply_local_surface(&self, hex: &str, brightness_pct: u8, mode: &str) -> bool {
        if !self.ctx.local_has_module("surfaces") {
            return false;
        }
        let mut touched = false;
        if self
            .ctx
            .call_local(
                "surfaces.set_aura",
                json!({ "mode": mode, "color": hex, "brightness_pct": brightness_pct }),
            )
            .is_ok()
        {
            touched = true;
        }
        if brightness_pct == 0 {
            let _ = self.ctx.call_local("surfaces.set_matrix", json!({ "enabled": false }));
        }
        touched
    }
}

impl HrpcModule for AmbientAuraModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "ambient_aura",
            "Ambient Aura & Presence",
            "Subtle room-wide lighting and peripheral feedback bridged across fleet devices.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["ambient_aura".into(), "presence_lighting".into()]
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
            "ambient_aura.status" => {
                let st = self.state.lock();
                let surface_nodes = self
                    .ctx
                    .online_peers()
                    .into_iter()
                    .filter(|p| EcosystemContext::peer_has_module(p, "surfaces"))
                    .map(|p| p.name)
                    .collect::<Vec<_>>();
                Ok(json!({
                    "ok": true,
                    "presence_state": st.presence_state,
                    "last_signal": st.last_signal,
                    "config": st.config,
                    "local_surface": self.ctx.local_has_module("surfaces"),
                    "peer_surfaces": surface_nodes,
                    "presets": ["render_done", "alert_warn", "off_grid", "cinema_dim", "forge_ready", "presence_away", "presence_home"],
                }))
            }
            "ambient_aura.pulse" => {
                let preset = params
                    .get("preset")
                    .and_then(|v| v.as_str())
                    .unwrap_or("forge_ready")
                    .to_string();
                let (default_hex, default_bri, mode) = preset_palette(&preset);
                let hex = params
                    .get("hex")
                    .and_then(|v| v.as_str())
                    .unwrap_or(default_hex)
                    .to_string();
                let bri = params
                    .get("brightness_pct")
                    .and_then(|v| v.as_u64())
                    .map(|v| v.min(100) as u8)
                    .unwrap_or(default_bri);
                let broadcast = params.get("broadcast").and_then(|v| v.as_bool()).unwrap_or(false);
                let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                let critical = matches!(preset.as_str(), "off_grid" | "alert_warn");

                let quiet_now = {
                    let st = self.state.lock();
                    in_quiet_hours(
                        chrono::Local::now().hour(),
                        st.config.quiet_start_hour,
                        st.config.quiet_end_hour,
                    )
                };
                let suppressed = !force && !critical && (quiet_now || self.ctx.busy()) && bri > 15;

                let sig = AuraSignal {
                    preset: preset.clone(),
                    hex: hex.clone(),
                    brightness_pct: if suppressed { 0 } else { bri },
                    ts_epoch_s: epoch_now(),
                    source_node: params
                        .get("source_node")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&self.ctx.hostname)
                        .to_string(),
                };
                {
                    let mut st = self.state.lock();
                    st.last_signal = Some(sig.clone());
                    if preset == "presence_away" || preset == "away" {
                        st.presence_state = "away".into();
                    } else if preset == "presence_home" || preset == "home" {
                        st.presence_state = "home".into();
                    }
                    self.persist(&st);
                }

                let mut applied_nodes = Vec::new();
                if !suppressed && self.apply_local_surface(&hex, bri, mode) {
                    applied_nodes.push(self.ctx.hostname.clone());
                }
                if broadcast && !suppressed {
                    for p in self.ctx.online_peers() {
                        if EcosystemContext::peer_has_module(&p, "ambient_aura")
                            && self
                                .ctx
                                .call_peer(
                                    &p.name,
                                    "ambient_aura.pulse",
                                    json!({
                                        "preset": preset,
                                        "hex": hex,
                                        "brightness_pct": bri,
                                        "broadcast": false,
                                        "force": force,
                                        "source_node": self.ctx.hostname,
                                    }),
                                    2500,
                                )
                                .is_ok()
                        {
                            applied_nodes.push(p.name);
                        }
                    }
                }
                Ok(json!({
                    "ok": true,
                    "suppressed": suppressed,
                    "signal": sig,
                    "applied_nodes": applied_nodes,
                }))
            }
            "ambient_aura.set_presence" => {
                let state_str = params
                    .get("state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("home")
                    .to_ascii_lowercase();
                let preset = if state_str == "away" {
                    "presence_away"
                } else {
                    "presence_home"
                };
                {
                    let mut st = self.state.lock();
                    st.presence_state = state_str.clone();
                    self.persist(&st);
                }
                self.handle_rpc(
                    "ambient_aura.pulse",
                    json!({ "preset": preset, "broadcast": params.get("broadcast").and_then(|v| v.as_bool()).unwrap_or(true) }),
                )
            }
            "ambient_aura.configure" => {
                let mut st = self.state.lock();
                if let Some(b) = params.get("ble_presence_dim").and_then(|v| v.as_bool()) {
                    st.config.ble_presence_dim = b;
                }
                if let Some(b) = params.get("haptic_chime").and_then(|v| v.as_bool()) {
                    st.config.haptic_chime = b;
                }
                if let Some(h) = params.get("quiet_start_hour").and_then(|v| v.as_u64()) {
                    st.config.quiet_start_hour = (h % 24) as u32;
                }
                if let Some(h) = params.get("quiet_end_hour").and_then(|v| v.as_u64()) {
                    st.config.quiet_end_hour = (h % 24) as u32;
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "config": st.config }))
            }
            _ => Err(format!("unknown ambient_aura method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_handles_midnight_wrap() {
        assert!(in_quiet_hours(23, 23, 7));
        assert!(in_quiet_hours(3, 23, 7));
        assert!(!in_quiet_hours(12, 23, 7));
        assert!(!in_quiet_hours(7, 23, 7));
    }
}
