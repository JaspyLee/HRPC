//! `capture_studio` — Fleet Screenshot, Clip & Creative Vault.
//!
//! Incrementally indexes screenshots/clips/AI outputs from OS-appropriate folders,
//! supports tagging/starring and safe ID-based streaming (zero path traversal), and
//! routes any capture straight to `ai_router` for remixing or auto-tagging.

use crate::ctx::{
    basic_descriptor, epoch_now, load_json, make_short_id, save_json, state_dir, EcosystemContext,
};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use walkdir::WalkDir;

const MAX_INDEXED: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureItem {
    pub id: String,
    pub path: String,
    pub filename: String,
    pub source: String, // "steam" | "comfyui" | "rpcs3" | "gamescope" | "desktop" | "custom"
    pub mime: String,
    pub size_bytes: u64,
    pub modified_epoch_s: u64,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CaptureConfig {
    #[serde(default)]
    watch_dirs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CaptureState {
    #[serde(default)]
    config: CaptureConfig,
    #[serde(default)]
    items: Vec<CaptureItem>,
    #[serde(default)]
    last_scan_epoch_s: Option<u64>,
}

fn default_watch_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    if let Some(h) = home {
        #[cfg(target_os = "windows")]
        {
            dirs.push(h.join("Pictures").join("Screenshots"));
            dirs.push(h.join("Videos").join("Captures"));
        }
        #[cfg(target_os = "macos")]
        {
            dirs.push(h.join("Desktop"));
            dirs.push(h.join("Pictures"));
            let ext = PathBuf::from("/Volumes/External/hrpc/captures");
            if ext.is_dir() {
                dirs.push(ext);
            }
        }
        #[cfg(target_os = "linux")]
        {
            dirs.push(h.join("Pictures").join("Screenshots"));
            dirs.push(h.join("Videos"));
        }
    }
    dirs.into_iter().filter(|d| d.is_dir()).collect()
}

fn detect_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "mp4" => Some("video/mp4"),
        _ => None,
    }
}

fn infer_source(path: &Path) -> String {
    let s = path.to_string_lossy().to_ascii_lowercase();
    if s.contains("comfy") || s.contains("stability matrix") || s.contains("text2img") {
        "comfyui".into()
    } else if s.contains("steam") {
        "steam".into()
    } else if s.contains("rpcs3") {
        "rpcs3".into()
    } else if s.contains("gamescope") {
        "gamescope".into()
    } else {
        "desktop".into()
    }
}

pub struct CaptureStudioModule {
    ctx: EcosystemContext,
    path: Option<PathBuf>,
    state: Mutex<CaptureState>,
    running: AtomicBool,
}

impl CaptureStudioModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let p = state_dir().join("capture_studio_index.json");
        let st = load_json(&p);
        Arc::new(Self {
            ctx,
            path: Some(p),
            state: Mutex::new(st),
            running: AtomicBool::new(false),
        })
    }

    fn persist(&self, st: &CaptureState) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, st);
        }
    }

    /// Strict ID-only lookup used by `hrpcd` `/hrpc/v1/captures/file/{id}` (zero path traversal).
    pub fn resolve_indexed_path(&self, id: &str) -> Option<(PathBuf, String)> {
        let clean = id.trim();
        let st = self.state.lock();
        st.items
            .iter()
            .find(|it| it.id == clean)
            .map(|it| (PathBuf::from(&it.path), it.mime.clone()))
            .filter(|(p, _)| p.is_file())
    }

    fn run_scan(&self, force: bool) -> Result<Value, String> {
        if !force && self.ctx.busy() {
            return Ok(json!({ "ok": true, "skipped": true, "reason": "workload_busy" }));
        }
        let custom_dirs: Vec<PathBuf> = self
            .state
            .lock()
            .config
            .watch_dirs
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .collect();
        let mut dirs = default_watch_dirs();
        for d in custom_dirs {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }

        let prev_meta: HashMap<String, (bool, Vec<String>)> = self
            .state
            .lock()
            .items
            .iter()
            .map(|it| (it.id.clone(), (it.starred, it.tags.clone())))
            .collect();

        let mut found = Vec::new();
        for root in &dirs {
            for entry in WalkDir::new(root)
                .max_depth(3)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let p = entry.path();
                let Some(mime) = detect_mime(p) else {
                    continue;
                };
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let path_str = p.to_string_lossy().to_string();
                let id = make_short_id(&path_str);
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let (starred, tags) = prev_meta.get(&id).cloned().unwrap_or_default();
                found.push(CaptureItem {
                    id,
                    filename: p.file_name().and_then(|n| n.to_str()).unwrap_or("file").into(),
                    source: infer_source(p),
                    mime: mime.into(),
                    size_bytes: meta.len(),
                    modified_epoch_s: modified,
                    path: path_str,
                    starred,
                    tags,
                });
                if found.len() >= MAX_INDEXED * 2 {
                    break;
                }
            }
        }
        found.sort_by(|a, b| b.modified_epoch_s.cmp(&a.modified_epoch_s));
        found.truncate(MAX_INDEXED);
        let count = found.len();
        let mut st = self.state.lock();
        st.items = found;
        st.last_scan_epoch_s = Some(epoch_now());
        self.persist(&st);
        Ok(json!({
            "ok": true,
            "indexed": count,
            "watch_dirs_scanned": dirs.len(),
        }))
    }
}

impl HrpcModule for CaptureStudioModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "capture_studio",
            "Capture Studio",
            "Unified screenshot, clip, and creative vault with tagging and ComfyUI remix handoff.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["capture_studio".into(), "media_vault".into()]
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
            "capture_studio.status" => {
                let st = self.state.lock();
                let starred = st.items.iter().filter(|i| i.starred).count();
                Ok(json!({
                    "ok": true,
                    "count": st.items.len(),
                    "starred": starred,
                    "last_scan_epoch_s": st.last_scan_epoch_s,
                    "watch_dirs": default_watch_dirs().into_iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    "custom_watch_dirs": st.config.watch_dirs,
                }))
            }
            "capture_studio.scan" => {
                let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                self.run_scan(force)
            }
            "capture_studio.list" => {
                let source = params.get("source").and_then(|v| v.as_str()).map(str::to_ascii_lowercase);
                let starred_only = params.get("starred").and_then(|v| v.as_bool()).unwrap_or(false);
                let tag = params.get("tag").and_then(|v| v.as_str()).map(str::to_ascii_lowercase);
                let q = params.get("query").and_then(|v| v.as_str()).map(str::to_ascii_lowercase);
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(48) as usize;
                let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;

                let st = self.state.lock();
                let filtered: Vec<_> = st
                    .items
                    .iter()
                    .filter(|i| !starred_only || i.starred)
                    .filter(|i| source.as_deref().map(|s| s.is_empty() || i.source == s).unwrap_or(true))
                    .filter(|i| {
                        tag.as_deref()
                            .map(|t| t.is_empty() || i.tags.iter().any(|x| x.eq_ignore_ascii_case(t)))
                            .unwrap_or(true)
                    })
                    .filter(|i| {
                        q.as_deref()
                            .map(|needle| needle.is_empty() || i.filename.to_ascii_lowercase().contains(needle))
                            .unwrap_or(true)
                    })
                    .collect();
                let total = filtered.len();
                let page: Vec<_> = filtered
                    .into_iter()
                    .skip(offset)
                    .take(limit.clamp(1, 200))
                    .map(|i| json!({
                        "id": i.id,
                        "filename": i.filename,
                        "source": i.source,
                        "mime": i.mime,
                        "size_bytes": i.size_bytes,
                        "modified_epoch_s": i.modified_epoch_s,
                        "starred": i.starred,
                        "tags": i.tags,
                        "url": format!("/hrpc/v1/captures/file/{}", i.id),
                    }))
                    .collect();
                Ok(json!({ "ok": true, "total": total, "items": page }))
            }
            "capture_studio.star" => {
                let id = params.get("id").and_then(|v| v.as_str()).ok_or("missing 'id'")?;
                let mut st = self.state.lock();
                let mut next_val = None;
                for i in st.items.iter_mut() {
                    if i.id == id {
                        i.starred = params.get("starred").and_then(|v| v.as_bool()).unwrap_or(!i.starred);
                        next_val = Some(i.starred);
                        break;
                    }
                }
                let starred = next_val.ok_or("capture not found")?;
                self.persist(&st);
                Ok(json!({ "ok": true, "id": id, "starred": starred }))
            }
            "capture_studio.tag" => {
                let id = params.get("id").and_then(|v| v.as_str()).ok_or("missing 'id'")?;
                let tags: Vec<String> = params
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .ok_or("missing 'tags' array")?;
                let mut st = self.state.lock();
                let mut found = false;
                for i in st.items.iter_mut() {
                    if i.id == id {
                        i.tags = tags.clone();
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Err("capture not found".into());
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "id": id, "tags": tags }))
            }
            "capture_studio.send_to_comfy" => {
                let id = params.get("id").and_then(|v| v.as_str()).ok_or("missing 'id'")?;
                let filename = self
                    .state
                    .lock()
                    .items
                    .iter()
                    .find(|i| i.id == id)
                    .map(|i| i.filename.clone())
                    .ok_or("capture not found")?;
                let prompt = params
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("high-resolution crisp remix and enhancement of {filename}"));
                self.ctx.call_local(
                    "ai_router.spool_render",
                    json!({
                        "prompt": prompt,
                        "preset": params.get("preset").and_then(|v| v.as_str()).unwrap_or("krea2"),
                        "source_capture_id": id,
                    }),
                )
            }
            "capture_studio.auto_tag" => {
                let id = params.get("id").and_then(|v| v.as_str()).ok_or("missing 'id'")?;
                let (filename, source) = self
                    .state
                    .lock()
                    .items
                    .iter()
                    .find(|i| i.id == id)
                    .map(|i| (i.filename.clone(), i.source.clone()))
                    .ok_or("capture not found")?;
                let ask = format!(
                    "Return 3 short comma-separated lowercase tags for a media capture named '{filename}' from source '{source}'. Only output tags."
                );
                let tags = self
                    .ctx
                    .call_local("ai_router.route_chat", json!({ "tier": "micro", "prompt": ask, "max_tokens": 32 }))
                    .ok()
                    .and_then(|r| r.get("reply").and_then(|s| s.as_str()).map(str::to_string))
                    .map(|s| {
                        s.split(',')
                            .map(|t| t.trim().to_ascii_lowercase())
                            .filter(|t| !t.is_empty() && t.len() <= 24)
                            .take(5)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| vec![source]);
                let _ = self.handle_rpc("capture_studio.tag", json!({ "id": id, "tags": tags }))?;
                Ok(json!({ "ok": true, "id": id, "tags": tags }))
            }
            "capture_studio.configure" => {
                let mut st = self.state.lock();
                if let Some(arr) = params.get("watch_dirs").and_then(|v| v.as_array()) {
                    st.config.watch_dirs = arr.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                }
                self.persist(&st);
                Ok(json!({ "ok": true, "config": st.config }))
            }
            _ => Err(format!("unknown capture_studio method: {method}")),
        }
    }
}
