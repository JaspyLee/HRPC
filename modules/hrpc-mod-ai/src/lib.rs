//! Generic, hot-pluggable AI / ComfyUI & CivitAI HRPC module.
//!
//! Clean cross-platform Rust rewrite of Stability Matrix's core ComfyUI runner,
//! local model catalog, deterministic Smart Sorter, and CivitAI browser/downloader.

pub mod civitai;
pub mod comfy;
pub mod config;
pub mod models;

use civitai::DownloadMap;
use config::AiConfig;
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::runtime::Handle;

pub struct AiModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
    cfg: Mutex<AiConfig>,
    downloads: DownloadMap,
    rt: Handle,
}

impl AiModule {
    pub fn new(rt: Handle) -> Arc<Self> {
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            cfg: Mutex::new(AiConfig::load()),
            downloads: civitai::new_download_map(),
            rt,
        })
    }

    pub fn resolve_preview_file(&self, rel: &str) -> Result<PathBuf, String> {
        let models_dir = self.cfg.lock().models_dir.clone();
        if models_dir.is_empty() {
            return Err("models_dir not configured".into());
        }
        models::resolve_safe_path(Path::new(&models_dir), rel)
    }

    fn status_json(&self) -> Value {
        let cfg = self.cfg.lock().clone();
        let port = comfy::port_from_url(&cfg.comfy_url, 8188);
        let comfy_running = comfy::is_port_open(port);
        let stats = if comfy_running {
            comfy::comfy_system_stats(&cfg.comfy_url)
        } else {
            None
        };
        let dl_count = self
            .downloads
            .lock()
            .values()
            .filter(|d| d.status == "downloading" || d.status == "starting")
            .count();
        let insp = comfy::inspect_comfy(&cfg);

        json!({
            "configured": insp.configured || !cfg.models_dir.is_empty(),
            "data_dir": cfg.data_dir,
            "models_dir": cfg.models_dir,
            "images_dir": cfg.images_dir,
            "comfy_url": cfg.comfy_url,
            "comfy_running": comfy_running,
            "comfy_stats": stats,
            "comfy_slot": {
                "root_dir": insp.root_dir,
                "python_exists": insp.python_exists,
                "custom_nodes_count": insp.custom_nodes.len(),
                "custom_nodes": insp.custom_nodes,
                "launch_args": insp.launch_args,
                "workflows_count": insp.workflows_count,
            },
            "has_civitai_api_key": !cfg.civitai_api_key.trim().is_empty(),
            "auto_file_downloads": cfg.auto_file_downloads,
            "active_downloads": dl_count,
        })
    }
}

impl HrpcModule for AiModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "ai".into(),
            name: "AI / ComfyUI & CivitAI".into(),
            category: "AI / Models".into(),
            version: "0.1.0".into(),
            description: "Generic ComfyUI lifecycle supervisor, local model catalog, deterministic Smart Sorter, and CivitAI browser/downloader.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "comfyui".into(),
            "models_catalog".into(),
            "civitai_registry".into(),
            "model_downloader".into(),
            "smart_sorter".into(),
        ]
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
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let cfg = self.cfg.lock().clone();
        match method {
            "ai.status" => Ok(self.status_json()),
            "ai.configure" => {
                let mut next = cfg;
                if let Some(v) = params.get("data_dir").and_then(|x| x.as_str()) {
                    next.data_dir = v.to_string();
                }
                if let Some(v) = params.get("models_dir").and_then(|x| x.as_str()) {
                    next.models_dir = v.to_string();
                }
                if let Some(v) = params.get("images_dir").and_then(|x| x.as_str()) {
                    next.images_dir = v.to_string();
                }
                if let Some(v) = params.get("comfy_url").and_then(|x| x.as_str()) {
                    next.comfy_url = v.to_string();
                }
                if let Some(v) = params.get("civitai_api_key").and_then(|x| x.as_str()) {
                    next.civitai_api_key = v.to_string();
                }
                if let Some(v) = params.get("auto_file_downloads").and_then(|x| x.as_bool()) {
                    next.auto_file_downloads = v;
                }
                next.save()?;
                *self.cfg.lock() = next;
                Ok(self.status_json())
            }
            "ai.packages" => Ok(json!({ "packages": comfy::list_packages(&cfg) })),
            "ai.comfy_inspect" => Ok(serde_json::to_value(comfy::inspect_comfy(&cfg)).unwrap_or(Value::Null)),
            "ai.comfy_slot_in" => {
                let path = params
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'path'".to_string())?;
                let import_args = params
                    .get("import_launch_args")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let mut next = cfg;
                let insp = comfy::slot_in_comfy(&mut next, path, import_args)?;
                *self.cfg.lock() = next;
                Ok(serde_json::to_value(insp).unwrap_or(Value::Null))
            }
            "ai.comfy_launch" => Ok(json!({ "message": comfy::launch_comfy(&cfg)? })),
            "ai.comfy_stop" => Ok(json!({ "message": comfy::stop_comfy(&cfg)? })),
            "ai.comfy_interrupt" => Ok(json!({ "message": comfy::interrupt_comfy(&cfg)? })),
            "ai.comfy_free" => Ok(json!({ "message": comfy::free_comfy_vram(&cfg)? })),
            "ai.comfy_logs" => {
                let max_lines = params
                    .get("max_lines")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(120) as usize;
                Ok(comfy::tail_comfy_logs(&cfg, max_lines))
            }
            "ai.models_folders" => Ok(json!({
                "folders": models::list_model_folders(&cfg.models_dir),
            })),
            "ai.models_list" => {
                let category = params.get("category").and_then(|v| v.as_str());
                let base_model = params.get("base_model").and_then(|v| v.as_str());
                let q = params.get("q").and_then(|v| v.as_str());
                let sort = params.get("sort").and_then(|v| v.as_str());
                let desc = params.get("desc").and_then(|v| v.as_bool()).unwrap_or(true);
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(120) as usize;
                let items = models::list_models(&cfg.models_dir, category, base_model, q, sort, desc, limit);
                let mapped: Vec<Value> = items
                    .into_iter()
                    .map(|it| {
                        let preview_url = it
                            .preview_rel
                            .as_deref()
                            .map(|r| format!("/hrpc/v1/ai/preview?path={}", models::encode_url_path(r)));
                        let mut v = serde_json::to_value(it).unwrap_or(Value::Null);
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert("preview_url".into(), json!(preview_url));
                        }
                        v
                    })
                    .collect();
                Ok(json!({ "items": mapped }))
            }
            "ai.models_move" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let dest = params
                    .get("dest_folder")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'dest_folder'".to_string())?;
                let moved = models::move_model_bundle(&cfg.models_dir, rel, dest)?;
                Ok(json!({ "moved": moved }))
            }
            "ai.models_delete" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let removed = models::delete_model_bundle(&cfg.models_dir, rel)?;
                Ok(json!({ "removed": removed }))
            }
            "ai.models_smart_audit" => {
                let plan = models::smart_audit(&cfg.models_dir);
                Ok(json!({ "count": plan.len(), "moves": plan }))
            }
            "ai.models_smart_apply" => {
                let plan = models::smart_audit(&cfg.models_dir);
                let mut applied = 0usize;
                let mut errors = Vec::new();
                for mv in plan {
                    match models::move_model_bundle(&cfg.models_dir, &mv.rel_path, &mv.dest_folder) {
                        Ok(_) => applied += 1,
                        Err(e) => errors.push(format!("{}: {e}", mv.rel_path)),
                    }
                }
                Ok(json!({ "applied": applied, "errors": errors }))
            }
            "ai.civitai_search" => {
                let q = params.get("q").and_then(|v| v.as_str()).map(|s| s.to_string());
                let mt = params.get("model_type").and_then(|v| v.as_str()).map(|s| s.to_string());
                let bm = params.get("base_model").and_then(|v| v.as_str()).map(|s| s.to_string());
                let sort = params.get("sort").and_then(|v| v.as_str()).map(|s| s.to_string());
                let period = params.get("period").and_then(|v| v.as_str()).map(|s| s.to_string());
                let nsfw = params.get("nsfw").and_then(|v| v.as_bool()).unwrap_or(false);
                let page = params.get("page").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(12) as u32;
                self.rt.block_on(civitai::search_models(
                    &cfg.civitai_api_key,
                    &cfg.models_dir,
                    q.as_deref(),
                    mt.as_deref(),
                    bm.as_deref(),
                    sort.as_deref(),
                    period.as_deref(),
                    nsfw,
                    page,
                    limit,
                ))
            }
            "ai.civitai_resolve" => {
                let input = params
                    .get("input")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'input' (URL or model ID)".to_string())?
                    .to_string();
                let card = self.rt.block_on(civitai::resolve_model(
                    &cfg.civitai_api_key,
                    &cfg.models_dir,
                    &input,
                ))?;
                Ok(json!({ "model": card }))
            }
            "ai.civitai_download" => {
                let dl: civitai::DownloadParams =
                    serde_json::from_value(params).map_err(|e| format!("bad download params: {e}"))?;
                let _guard = self.rt.enter();
                let job = civitai::spawn_download(
                    cfg.civitai_api_key,
                    cfg.models_dir,
                    Arc::clone(&self.downloads),
                    dl,
                )?;
                Ok(json!({ "job": job }))
            }
            "ai.downloads" => {
                let list: Vec<_> = self.downloads.lock().values().cloned().collect();
                Ok(json!({ "downloads": list }))
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}
