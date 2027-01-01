//! `mesh_clipboard` — Universal Fleet Clipboard & Intent Drop.
//!
//! Encrypted-friendly text/URL/prompt clipboard ring buffer synchronized across
//! fleet nodes and Web Hub/PWA clients, with smart intent detection and secret filtering.

use crate::ctx::{
    basic_descriptor, epoch_now, load_json, make_short_id, save_json, state_dir, truncate_str,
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

const MAX_ENTRIES: usize = 32;
const MAX_CONTENT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IntentAction {
    pub kind: String,
    pub label: String,
    pub target_hint: Option<String>,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: String,
    pub content: String,
    pub content_kind: String, // "url" | "image_data" | "text" | "prompt"
    pub source_node: String,
    pub ts_epoch_s: u64,
    pub pinned: bool,
    pub intents: Vec<IntentAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshClipboardConfig {
    pub privacy_filter: bool,
    pub auto_broadcast: bool,
    pub write_os_on_ingest: bool,
}

impl Default for MeshClipboardConfig {
    fn default() -> Self {
        Self {
            privacy_filter: true,
            auto_broadcast: true,
            write_os_on_ingest: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MeshClipboardState {
    #[serde(default)]
    config: MeshClipboardConfig,
    #[serde(default)]
    entries: Vec<ClipboardEntry>,
}

/// Detects likely sensitive/secret strings (API keys, private keys, tokens) so
/// they are never broadcast across the fleet clipboard by accident.
pub fn looks_sensitive(content: &str) -> bool {
    let t = content.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if t.contains("-----BEGIN ") && t.contains("PRIVATE KEY-----") {
        return true;
    }
    for prefix in [
        "sk-", "pk_live_", "sk_live_", "ghp_", "gho_", "ghu_", "ghs_", "xoxb-", "xoxp-", "tskey-",
        "AIza", "AKIA",
    ] {
        if t.starts_with(prefix) && t.len() >= 20 && !t.contains(' ') {
            return true;
        }
    }
    if lower.contains("1password") && lower.contains("concealed") {
        return true;
    }
    false
}

/// Infers smart one-tap actions from clipboard content.
pub fn detect_intents(content: &str) -> Vec<IntentAction> {
    let t = content.trim();
    let lower = t.to_ascii_lowercase();
    let mut out = Vec::new();

    if lower.starts_with("data:image/") {
        out.push(IntentAction {
            kind: "send_comfy_img2img".into(),
            label: "Spool Image to ComfyUI".into(),
            target_hint: Some("ai".into()),
            value: truncate_str(t, 96),
        });
        return out;
    }

    if lower.starts_with("http://") || lower.starts_with("https://") {
        if lower.contains("civitai.com/models/") || lower.contains("civitai.red/models/") {
            out.push(IntentAction {
                kind: "queue_model_studio".into(),
                label: "Open in Model Studio".into(),
                target_hint: Some("ai".into()),
                value: t.to_string(),
            });
        } else if lower.contains("store.steampowered.com/app/") {
            out.push(IntentAction {
                kind: "check_game_library".into(),
                label: "Check Fleet Save-Sync".into(),
                target_hint: Some("library".into()),
                value: t.to_string(),
            });
        } else if [".png", ".jpg", ".jpeg", ".webp"]
            .iter()
            .any(|ext| lower.split('?').next().unwrap_or(&lower).ends_with(ext))
        {
            out.push(IntentAction {
                kind: "send_comfy_img2img".into(),
                label: "Send Image to ComfyUI".into(),
                target_hint: Some("ai".into()),
                value: t.to_string(),
            });
        }
        out.push(IntentAction {
            kind: "open_url".into(),
            label: "Open URL".into(),
            target_hint: None,
            value: t.to_string(),
        });
        return out;
    }

    if t.len() >= 20
        && (lower.contains("score_9")
            || lower.contains("masterpiece")
            || lower.contains("photorealistic")
            || lower.contains("rim light")
            || lower.contains("cinematic")
            || lower.contains("<lora:"))
    {
        out.push(IntentAction {
            kind: "spool_render".into(),
            label: "Spool Render Prompt".into(),
            target_hint: Some("ai_router".into()),
            value: truncate_str(t, 400),
        });
    }
    out
}

fn classify_content(content: &str) -> String {
    let t = content.trim();
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("data:image/") {
        "image_data".into()
    } else if lower.starts_with("http://") || lower.starts_with("https://") {
        "url".into()
    } else if detect_intents(t).iter().any(|i| i.kind == "spool_render") {
        "prompt".into()
    } else {
        "text".into()
    }
}

fn read_os_clipboard() -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Get-Clipboard -Raw"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("read clipboard: {e}"))?;
        Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("pbpaste")
            .output()
            .map_err(|e| format!("pbpaste: {e}"))?;
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }
    #[cfg(target_os = "linux")]
    {
        let out = std::process::Command::new("wl-paste")
            .arg("-n")
            .output()
            .or_else(|_| {
                std::process::Command::new("xclip")
                    .args(["-selection", "clipboard", "-o"])
                    .output()
            })
            .map_err(|e| format!("clipboard read unavailable: {e}"))?;
        if !out.status.success() {
            return Err("clipboard read failed (headless session?)".into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Err("OS clipboard unsupported on this platform".into())
    }
}

fn write_os_clipboard(content: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::Stdio;
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = std::process::Command::new("clip")
            .stdin(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("write clipboard: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(content.as_bytes());
        }
        let _ = child.wait();
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let mut child = std::process::Command::new("pbcopy")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("pbcopy: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(content.as_bytes());
        }
        let _ = child.wait();
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let mut child = std::process::Command::new("wl-copy")
            .stdin(Stdio::piped())
            .spawn()
            .or_else(|_| {
                std::process::Command::new("xclip")
                    .args(["-selection", "clipboard"])
                    .stdin(Stdio::piped())
                    .spawn()
            })
            .map_err(|e| format!("clipboard write unavailable: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(content.as_bytes());
        }
        let _ = child.wait();
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = content;
        Err("OS clipboard unsupported on this platform".into())
    }
}

pub struct MeshClipboardModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<MeshClipboardState>,
    running: AtomicBool,
}

impl MeshClipboardModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = state_dir().join("mesh_clipboard.json");
        let st: MeshClipboardState = load_json(&p);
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
            state: Mutex::new(MeshClipboardState::default()),
            running: AtomicBool::new(true),
        })
    }

    fn persist(&self, st: &MeshClipboardState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }

    fn insert_entry(&self, content: String, source_node: String, pin: bool) -> Result<ClipboardEntry, String> {
        if content.len() > MAX_CONTENT_BYTES {
            return Err(format!("clipboard item exceeds {} KB limit", MAX_CONTENT_BYTES / 1024));
        }
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err("empty clipboard content".into());
        }
        let mut st = self.state.lock();
        if st.config.privacy_filter && looks_sensitive(trimmed) {
            return Err("skipped sensitive/secret-looking content (privacy_filter enabled)".into());
        }
        let id = make_short_id(&format!("{}:{}:{}", epoch_now(), source_node, trimmed));
        // Deduplicate if identical content is already at index 0.
        if let Some(front) = st.entries.first()
            && front.content == content
        {
            return Ok(front.clone());
        }
        let entry = ClipboardEntry {
            id,
            content_kind: classify_content(&content),
            intents: detect_intents(&content),
            content,
            source_node,
            ts_epoch_s: epoch_now(),
            pinned: pin,
        };
        st.entries.insert(0, entry.clone());
        if st.entries.len() > MAX_ENTRIES {
            let mut keep = Vec::with_capacity(MAX_ENTRIES);
            let mut dropped = st.entries.len() - MAX_ENTRIES;
            for e in st.entries.drain(..).rev() {
                if dropped > 0 && !e.pinned {
                    dropped -= 1;
                    continue;
                }
                keep.push(e);
            }
            keep.reverse();
            st.entries = keep;
        }
        self.persist(&st);
        Ok(entry)
    }
}

impl HrpcModule for MeshClipboardModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "mesh_clipboard",
            "Universal Fleet Clipboard",
            "Cross-OS clipboard ring buffer with smart intent chips and secret filtering.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["mesh_clipboard".into(), "clipboard".into(), "intent_drop".into()]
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
            "mesh_clipboard.status" => {
                let st = self.state.lock();
                let peers_ready = self
                    .ctx
                    .online_peers()
                    .iter()
                    .filter(|p| EcosystemContext::peer_has_module(p, "mesh_clipboard"))
                    .count();
                Ok(json!({
                    "ok": true,
                    "count": st.entries.len(),
                    "max_entries": MAX_ENTRIES,
                    "peers_ready": peers_ready,
                    "latest": st.entries.first(),
                    "config": st.config,
                }))
            }
            "mesh_clipboard.get" => {
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                let st = self.state.lock();
                let items: Vec<_> = st.entries.iter().take(limit.clamp(1, MAX_ENTRIES)).cloned().collect();
                Ok(json!({ "ok": true, "entries": items, "total": st.entries.len() }))
            }
            "mesh_clipboard.push" => {
                let content = params
                    .get("content")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'content'")?
                    .to_string();
                let pin = params.get("pin").and_then(|v| v.as_bool()).unwrap_or(false);
                let write_os = params.get("write_os").and_then(|v| v.as_bool()).unwrap_or(false);
                let broadcast = params
                    .get("broadcast")
                    .and_then(|v| v.as_bool())
                    .unwrap_or_else(|| self.state.lock().config.auto_broadcast);
                let entry = self.insert_entry(content.clone(), self.ctx.hostname.clone(), pin)?;
                let os_written = if write_os {
                    write_os_clipboard(&content).is_ok()
                } else {
                    false
                };
                let mut sent_to = Vec::new();
                if broadcast {
                    for p in self.ctx.online_peers() {
                        if EcosystemContext::peer_has_module(&p, "mesh_clipboard")
                            && self
                                .ctx
                                .call_peer(
                                    &p.name,
                                    "mesh_clipboard.ingest",
                                    json!({
                                        "content": entry.content,
                                        "source_node": entry.source_node,
                                        "pin": entry.pinned,
                                    }),
                                    2500,
                                )
                                .is_ok()
                        {
                            sent_to.push(p.name);
                        }
                    }
                }
                Ok(json!({
                    "ok": true,
                    "entry": entry,
                    "os_written": os_written,
                    "broadcast_peers": sent_to,
                }))
            }
            "mesh_clipboard.ingest" => {
                let content = params
                    .get("content")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'content'")?
                    .to_string();
                let source = params
                    .get("source_node")
                    .and_then(|v| v.as_str())
                    .unwrap_or("remote")
                    .to_string();
                let pin = params.get("pin").and_then(|v| v.as_bool()).unwrap_or(false);
                let entry = self.insert_entry(content.clone(), source, pin)?;
                let write_os = self.state.lock().config.write_os_on_ingest;
                if write_os {
                    let _ = write_os_clipboard(&content);
                }
                Ok(json!({ "ok": true, "entry": entry }))
            }
            "mesh_clipboard.sync_os" => {
                let dir = params.get("direction").and_then(|v| v.as_str()).unwrap_or("pull");
                if dir == "push" {
                    let latest = self
                        .state
                        .lock()
                        .entries
                        .first()
                        .map(|e| e.content.clone())
                        .ok_or("clipboard ring is empty")?;
                    write_os_clipboard(&latest)?;
                    Ok(json!({ "ok": true, "direction": "push", "bytes": latest.len() }))
                } else {
                    let text = read_os_clipboard()?;
                    let entry = self.insert_entry(text, self.ctx.hostname.clone(), false)?;
                    Ok(json!({ "ok": true, "direction": "pull", "entry": entry }))
                }
            }
            "mesh_clipboard.clear" => {
                let include_pinned = params.get("include_pinned").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut st = self.state.lock();
                if include_pinned {
                    st.entries.clear();
                } else {
                    st.entries.retain(|e| e.pinned);
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "remaining": st.entries.len() }))
            }
            "mesh_clipboard.configure" => {
                let mut st = self.state.lock();
                if let Some(b) = params.get("privacy_filter").and_then(|v| v.as_bool()) {
                    st.config.privacy_filter = b;
                }
                if let Some(b) = params.get("auto_broadcast").and_then(|v| v.as_bool()) {
                    st.config.auto_broadcast = b;
                }
                if let Some(b) = params.get("write_os_on_ingest").and_then(|v| v.as_bool()) {
                    st.config.write_os_on_ingest = b;
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "config": st.config }))
            }
            _ => Err(format!("unknown mesh_clipboard method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::EcosystemContext;
    use hrpc_core::ModuleManager;
    use hrpc_proto::SlotRole;

    #[test]
    fn detects_civitai_steam_and_prompt_intents() {
        let c = detect_intents("https://civitai.com/models/123456/cool-lora");
        assert!(c.iter().any(|i| i.kind == "queue_model_studio"));
        let s = detect_intents("https://store.steampowered.com/app/570/Dota_2/");
        assert!(s.iter().any(|i| i.kind == "check_game_library"));
        let p = detect_intents("masterpiece, photorealistic lighting, dramatic rim light portrait");
        assert!(p.iter().any(|i| i.kind == "spool_render"));
    }

    #[test]
    fn filters_sensitive_tokens() {
        assert!(looks_sensitive("sk-1234567890abcdefghijklmnop"));
        assert!(looks_sensitive("-----BEGIN RSA PRIVATE KEY-----\nabc"));
        assert!(!looks_sensitive("https://civitai.com/models/999"));
        assert!(!looks_sensitive("hello fleet"));
    }

    #[test]
    fn push_and_clear_roundtrip() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let ctx = EcosystemContext {
            node_id: "n1".into(),
            hostname: "test-host".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            modules: Arc::new(ModuleManager::new(SlotRole::Active)),
            peers: Arc::new(parking_lot::RwLock::new(Vec::new())),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        };
        let m = MeshClipboardModule::new_in_memory(ctx);
        assert!(m
            .handle_rpc("mesh_clipboard.push", json!({ "content": "sk-abcdefghijklmnopqrstuvwxyz", "broadcast": false }))
            .is_err());
        let ok = m
            .handle_rpc("mesh_clipboard.push", json!({ "content": "https://civitai.com/models/42", "broadcast": false, "pin": true }))
            .unwrap();
        assert_eq!(ok["entry"]["content_kind"], "url");
        let _ = m.handle_rpc("mesh_clipboard.clear", json!({})).unwrap();
        let got = m.handle_rpc("mesh_clipboard.get", json!({})).unwrap();
        assert_eq!(got["total"], 1);
    }
}
