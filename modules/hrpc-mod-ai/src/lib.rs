//! Generic, hot-pluggable AI / ComfyUI & CivitAI HRPC module.
//!
//! Clean cross-platform Rust rewrite of Stability Matrix's core ComfyUI runner,
//! local model catalog, deterministic Smart Sorter, and CivitAI browser/downloader.

pub mod civitai;
pub mod comfy;
pub mod config;
pub mod images;
pub mod models;
pub mod trainer;
pub mod translate;
pub mod updates;
pub mod workflows;

#[cfg(test)]
pub(crate) mod test_env {
    use parking_lot::{Mutex, MutexGuard};
    use std::ffi::OsString;
    use std::path::Path;

    static CONFIG_DIR_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct ConfigDirGuard {
        _lock: MutexGuard<'static, ()>,
        prev: Option<OsString>,
    }

    impl ConfigDirGuard {
        pub(crate) fn new(dir: &Path) -> Self {
            let lock = CONFIG_DIR_LOCK.lock();
            let prev = std::env::var_os("HRPC_CONFIG_DIR");
            unsafe {
                std::env::set_var("HRPC_CONFIG_DIR", dir);
            }
            Self { _lock: lock, prev }
        }
    }

    impl Drop for ConfigDirGuard {
        fn drop(&mut self) {
            unsafe {
                match self.prev.take() {
                    Some(v) => std::env::set_var("HRPC_CONFIG_DIR", v),
                    None => std::env::remove_var("HRPC_CONFIG_DIR"),
                }
            }
        }
    }
}

use civitai::{CancelFlagMap, DownloadMap};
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
    cancel_flags: CancelFlagMap,
    model_updates: updates::ModelUpdateCache,
    comfy_update: updates::ComfyUpdateState,
    rt: Handle,
}

impl AiModule {
    pub fn new(rt: Handle) -> Arc<Self> {
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            cfg: Mutex::new(AiConfig::load()),
            downloads: civitai::new_download_map(),
            cancel_flags: civitai::new_cancel_map(),
            model_updates: updates::new_model_update_cache(),
            comfy_update: updates::new_comfy_update_state(),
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

    pub fn resolve_image_file(&self, rel: &str) -> Result<PathBuf, String> {
        let dir = {
            let cfg = self.cfg.lock();
            if !cfg.images_dir.is_empty() {
                cfg.images_dir.clone()
            } else if !cfg.comfy.root_dir.is_empty() {
                Path::new(&cfg.comfy.root_dir)
                    .join("output")
                    .to_string_lossy()
                    .into_owned()
            } else {
                String::new()
            }
        };
        if dir.is_empty() {
            return Err("images_dir not configured".into());
        }
        models::resolve_safe_path(Path::new(&dir), rel)
    }

    pub fn comfy_port(&self) -> u16 {
        comfy::port_from_url(&self.cfg.lock().comfy_url, 8188)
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
        let fleet_comfy_url = hrpc_mesh::cached_self_serve_url(port).or_else(|| {
            hrpc_mesh::cached_self_host().map(|host| format!("http://{host}:{port}"))
        });

        json!({
            "configured": insp.configured || !cfg.models_dir.is_empty(),
            "data_dir": cfg.data_dir,
            "models_dir": cfg.models_dir,
            "images_dir": cfg.images_dir,
            "comfy_url": cfg.comfy_url,
            "fleet_comfy_url": fleet_comfy_url,
            "comfy_port": port,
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
            "outputs_gallery".into(),
            "model_updates".into(),
            "comfy_updater".into(),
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
            "ai.comfy_log_files" => Ok(json!({ "files": comfy::list_comfy_log_files(&cfg) })),
            "ai.comfy_logs" => {
                let max_lines = params
                    .get("max_lines")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(120) as usize;
                let file = params.get("file").and_then(|v| v.as_str());
                Ok(comfy::tail_comfy_logs(&cfg, max_lines, file))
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
                let update_filter = params
                    .get("update_filter")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty() && s != "all");

                let items = models::list_models(&cfg.models_dir, category, base_model, q, sort, desc, 0);
                let flags = updates::load_model_flags();
                let updates_cache = self.model_updates.lock().clone();

                let mut mapped: Vec<Value> = Vec::new();
                for it in items {
                    let flag = flags
                        .get(&it.rel_path)
                        .map(|p| p.flag.clone())
                        .unwrap_or_else(|| "auto".into());
                    let uinfo = updates_cache.get(&it.rel_path).cloned();
                    if let Some(ref uf) = update_filter {
                        let keep = match uf.as_str() {
                            "updates" => uinfo.as_ref().is_some_and(|u| u.update_available),
                            "pinned" | "ignored" => flag == *uf,
                            other => uinfo
                                .as_ref()
                                .is_some_and(|u| u.update_types.iter().any(|t| t == other)),
                        };
                        if !keep {
                            continue;
                        }
                    }

                    let preview_url = it
                        .preview_rel
                        .as_deref()
                        .map(|r| format!("/hrpc/v1/ai/preview?path={}", models::encode_url_path(r)));
                    let mut v = serde_json::to_value(&it).unwrap_or(Value::Null);
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("preview_url".into(), json!(preview_url));
                        obj.insert("update_flag".into(), json!(flag));
                        obj.insert("update_info".into(), json!(uinfo));
                    }
                    mapped.push(v);
                    if limit > 0 && mapped.len() >= limit {
                        break;
                    }
                }
                Ok(json!({ "items": mapped }))
            }
            "ai.models_set_flag" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let flag = params
                    .get("flag")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'flag'".to_string())?;
                let note = params.get("note").and_then(|v| v.as_str());
                let pol = updates::set_model_flag(rel, flag, note)?;
                if let Some(u) = self.model_updates.lock().get_mut(rel) {
                    u.policy_flag = pol.flag.clone();
                    if pol.flag == "pinned" || pol.flag == "ignored" {
                        u.update_available = false;
                    }
                }
                Ok(json!({ "ok": true, "policy": pol }))
            }
            "ai.models_check_updates" => {
                let rel = params.get("rel_path").and_then(|v| v.as_str()).map(|s| s.to_string());
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
                self.rt.block_on(updates::check_model_updates(
                    &cfg.civitai_api_key,
                    &cfg.models_dir,
                    Arc::clone(&self.model_updates),
                    rel.as_deref(),
                    limit,
                ))
            }
            "ai.models_updates" => {
                let items: Vec<_> = self.model_updates.lock().values().cloned().collect();
                let avail = items.iter().filter(|u| u.update_available).count();
                Ok(json!({ "updates_available": avail, "items": items }))
            }
            "ai.models_apply_update" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let replace_old = params
                    .get("replace_old")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let cached = self
                    .model_updates
                    .lock()
                    .get(rel)
                    .cloned()
                    .ok_or_else(|| "check updates for this model first".to_string())?;
                if !cached.update_available {
                    return Err("no actionable update available under current policy".into());
                }
                let dl_url = cached
                    .latest_file_url
                    .ok_or_else(|| "no download URL for latest version".to_string())?;
                let fname = cached
                    .latest_file_name
                    .ok_or_else(|| "no filename for latest version".to_string())?;
                let dest_folder = rel
                    .rsplit_once('/')
                    .map(|(f, _)| f.to_string())
                    .unwrap_or_else(|| "Lora".into());
                let local_item = models::list_models(&cfg.models_dir, None, None, None, None, true, 0)
                    .into_iter()
                    .find(|m| m.rel_path == rel);
                let dl = civitai::DownloadParams {
                    download_url: dl_url,
                    filename: fname,
                    dest_folder,
                    model_id: Some(cached.model_id),
                    version_id: Some(cached.latest_version_id),
                    model_name: local_item.as_ref().map(|m| m.display_name.clone()),
                    base_model: Some(cached.latest_base_model),
                    preview_url: cached.latest_preview_url,
                    tags: local_item.as_ref().map(|m| m.tags.clone()).unwrap_or_default(),
                    nsfw: false,
                    description: None,
                    trained_words: Vec::new(),
                    model_type: local_item
                        .as_ref()
                        .map(|m| m.model_type.clone())
                        .filter(|s| !s.is_empty()),
                    replace_old_rel: if replace_old { Some(rel.to_string()) } else { None },
                };
                let _guard = self.rt.enter();
                let job = civitai::spawn_download(
                    cfg.civitai_api_key,
                    cfg.models_dir,
                    Arc::clone(&self.downloads),
                    Arc::clone(&self.cancel_flags),
                    dl,
                )?;
                Ok(json!({ "job": job }))
            }
            "ai.images_folders" => {
                let dir = if !cfg.images_dir.is_empty() {
                    cfg.images_dir.clone()
                } else if !cfg.comfy.root_dir.is_empty() {
                    Path::new(&cfg.comfy.root_dir)
                        .join("output")
                        .to_string_lossy()
                        .into_owned()
                } else {
                    String::new()
                };
                Ok(json!({ "folders": images::list_image_folders(&dir) }))
            }
            "ai.images_list" => {
                let dir = if !cfg.images_dir.is_empty() {
                    cfg.images_dir.clone()
                } else if !cfg.comfy.root_dir.is_empty() {
                    Path::new(&cfg.comfy.root_dir)
                        .join("output")
                        .to_string_lossy()
                        .into_owned()
                } else {
                    String::new()
                };
                let folder = params.get("folder").and_then(|v| v.as_str());
                let q = params.get("q").and_then(|v| v.as_str());
                let model_tag = params.get("model_tag").and_then(|v| v.as_str());
                let starred_only = params
                    .get("starred_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let sort = params.get("sort").and_then(|v| v.as_str());
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(60) as usize;
                let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let (total, items) = images::list_images(
                    &dir,
                    &cfg.models_dir,
                    folder,
                    q,
                    model_tag,
                    starred_only,
                    sort,
                    limit,
                    offset,
                );
                Ok(json!({ "total": total, "items": items }))
            }
            "ai.images_detail" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let dir = if !cfg.images_dir.is_empty() {
                    cfg.images_dir.clone()
                } else {
                    Path::new(&cfg.comfy.root_dir)
                        .join("output")
                        .to_string_lossy()
                        .into_owned()
                };
                images::image_detail(&dir, &cfg.models_dir, rel)
            }
            "ai.images_set_meta" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let starred = params.get("starred").and_then(|v| v.as_bool());
                let tags = params.get("tags").and_then(|v| v.as_array()).map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                });
                let rec = images::set_image_meta(rel, starred, tags)?;
                Ok(json!({ "ok": true, "meta": rec }))
            }
            "ai.images_move" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let dest = params
                    .get("dest_folder")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'dest_folder'".to_string())?;
                let new_rel = images::move_image(&cfg.images_dir, rel, dest)?;
                Ok(json!({ "ok": true, "new_rel_path": new_rel }))
            }
            "ai.images_delete" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let permanent = params
                    .get("permanent")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let dir = if !cfg.images_dir.is_empty() {
                    cfg.images_dir.clone()
                } else {
                    Path::new(&cfg.comfy.root_dir)
                        .join("output")
                        .to_string_lossy()
                        .into_owned()
                };
                let removed = images::delete_image(&dir, rel, permanent)?;
                Ok(json!({ "ok": true, "removed": removed, "permanent": permanent }))
            }
            "ai.images_batch_delete" => {
                let rels: Vec<String> = params
                    .get("rel_paths")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                if rels.is_empty() {
                    return Err("missing 'rel_paths' array".into());
                }
                let permanent = params
                    .get("permanent")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let dir = if !cfg.images_dir.is_empty() {
                    cfg.images_dir.clone()
                } else {
                    Path::new(&cfg.comfy.root_dir)
                        .join("output")
                        .to_string_lossy()
                        .into_owned()
                };
                Ok(images::batch_delete_images(&dir, &rels, permanent))
            }
            "ai.comfy_components" => {
                let check_remote = params
                    .get("check_remote")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                Ok(updates::inspect_components(&cfg, check_remote))
            }
            "ai.comfy_component_toggle" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'name'".to_string())?;
                let enabled = params
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| "missing 'enabled'".to_string())?;
                updates::toggle_custom_node(&cfg, name, enabled)
            }
            "ai.comfy_update" => {
                let scope = params
                    .get("scope")
                    .and_then(|v| v.as_str())
                    .unwrap_or("all")
                    .to_string();
                let component = params
                    .get("component")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let stash_dirty = params
                    .get("stash_dirty")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let restart = params
                    .get("restart_if_running")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let job = updates::spawn_comfy_update(
                    cfg,
                    Arc::clone(&self.comfy_update),
                    scope,
                    component,
                    stash_dirty,
                    restart,
                )?;
                Ok(json!({ "job": job }))
            }
            "ai.comfy_update_status" => Ok(json!({ "job": self.comfy_update.lock().clone() })),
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
            "ai.models_set_meta" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                let updated = models::update_model_meta(&cfg.models_dir, rel, &params)?;
                Ok(json!({ "ok": true, "meta": updated }))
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
            "ai.civitai_enums" => Ok(self.rt.block_on(civitai::fetch_enums(&cfg.civitai_api_key))),
            "ai.civitai_search" => {
                let q = params.get("q").and_then(|v| v.as_str()).map(|s| s.to_string());
                let mt = params.get("model_type").and_then(|v| v.as_str()).map(|s| s.to_string());
                let bm = params.get("base_model").and_then(|v| v.as_str()).map(|s| s.to_string());
                let sort = params.get("sort").and_then(|v| v.as_str()).map(|s| s.to_string());
                let period = params.get("period").and_then(|v| v.as_str()).map(|s| s.to_string());
                let nsfw = params.get("nsfw").and_then(|v| v.as_bool()).unwrap_or(false);
                let page = params.get("page").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                let cursor = params.get("cursor").and_then(|v| v.as_str()).map(|s| s.to_string());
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
                    cursor.as_deref(),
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
                    Arc::clone(&self.cancel_flags),
                    dl,
                )?;
                Ok(json!({ "job": job }))
            }
            "ai.downloads" => {
                let mut list: Vec<_> = self.downloads.lock().values().cloned().collect();
                list.sort_by(|a, b| {
                    let a_active = a.status == "starting" || a.status == "downloading";
                    let b_active = b.status == "starting" || b.status == "downloading";
                    b_active
                        .cmp(&a_active)
                        .then_with(|| b.started_at.cmp(&a.started_at))
                });
                Ok(json!({ "downloads": list }))
            }
            "ai.downloads_cancel" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing download 'id'".to_string())?;
                let cancelled = civitai::cancel_download(&self.downloads, &self.cancel_flags, id)?;
                Ok(json!({ "ok": true, "cancelled": cancelled }))
            }
            "ai.downloads_cancel_all" => {
                let cancelled = civitai::cancel_all_downloads(&self.downloads, &self.cancel_flags);
                Ok(json!({ "ok": true, "cancelled": cancelled }))
            }
            "ai.downloads_clear" => {
                let cleared = civitai::clear_finished_downloads(&self.downloads);
                Ok(json!({ "ok": true, "cleared": cleared }))
            }
            "ai.civitai_by_id" => {
                let id = params
                    .get("model_id")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "missing 'model_id'".to_string())?;
                let card = self.rt.block_on(civitai::fetch_model_by_id(
                    &cfg.civitai_api_key,
                    &cfg.models_dir,
                    id,
                ))?;
                Ok(json!({ "model": card }))
            }
            "ai.civitai_by_hash" => {
                let hash = params
                    .get("hash")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'hash'".to_string())?;
                let card = self.rt.block_on(civitai::fetch_model_by_hash(
                    &cfg.civitai_api_key,
                    &cfg.models_dir,
                    hash,
                ))?;
                Ok(json!({ "model": card }))
            }
            "ai.civitai_model_images" => {
                let model_id = params
                    .get("model_id")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "missing 'model_id'".to_string())?;
                let ver_id = params.get("model_version_id").and_then(|v| v.as_u64());
                let sort = params.get("sort").and_then(|v| v.as_str()).map(|s| s.to_string());
                let period = params.get("period").and_then(|v| v.as_str()).map(|s| s.to_string());
                let nsfw = params.get("nsfw").and_then(|v| v.as_str()).map(|s| s.to_string());
                let cursor = params.get("cursor").and_then(|v| v.as_str()).map(|s| s.to_string());
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(24) as u32;
                self.rt.block_on(civitai::fetch_model_images(
                    &cfg.civitai_api_key,
                    model_id,
                    ver_id,
                    sort.as_deref(),
                    period.as_deref(),
                    nsfw.as_deref(),
                    cursor.as_deref(),
                    limit,
                ))
            }
            "ai.civitai_image_meta" => {
                let image_id = params
                    .get("image_id")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "missing 'image_id'".to_string())?;
                self.rt.block_on(civitai::fetch_image_generation_data(
                    &cfg.civitai_api_key,
                    &cfg.models_dir,
                    image_id,
                ))
            }
            "ai.civitai_presets_list" => Ok(json!({ "presets": civitai::list_presets() })),
            "ai.civitai_presets_save" => {
                let preset: civitai::CivitaiPreset =
                    serde_json::from_value(params).map_err(|e| format!("bad preset: {e}"))?;
                Ok(json!({ "presets": civitai::save_preset(preset)? }))
            }
            "ai.civitai_presets_delete" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'name'".to_string())?;
                Ok(json!({ "presets": civitai::delete_preset(name)? }))
            }
            "ai.workflows_list" => Ok(json!({ "workflows": workflows::list_workflows(&cfg) })),
            "ai.workflows_content" => {
                let rel = params
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rel_path'".to_string())?;
                workflows::read_workflow_content(&cfg, rel)
            }
            "ai.translate" => {
                let text = params
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'text'".to_string())?;
                let tl = params
                    .get("target_lang")
                    .and_then(|v| v.as_str())
                    .unwrap_or("en");
                let (translated, detected_lang) = translate::translate_text(text, tl)?;
                Ok(json!({ "ok": true, "translated": translated, "detected_lang": detected_lang }))
            }
            "ai.translate_batch" => {
                let texts: Vec<String> = params
                    .get("texts")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let tl = params
                    .get("target_lang")
                    .and_then(|v| v.as_str())
                    .unwrap_or("en");
                Ok(json!({ "items": translate::translate_batch(&texts, tl) }))
            }
            "ai.trainer_status" => Ok(trainer::trainer_status(&cfg)),
            "ai.trainer_config" => {
                if params.as_object().is_some_and(|o| !o.is_empty()) {
                    let mut tc = trainer::load_trainer_config();
                    if let Some(v) = params.get("sd_scripts_dir").and_then(|x| x.as_str()) {
                        tc.sd_scripts_dir = v.to_string();
                    }
                    if let Some(v) = params.get("musubi_dir").and_then(|x| x.as_str()) {
                        tc.musubi_dir = v.to_string();
                    }
                    if let Some(v) = params.get("ai_toolkit_dir").and_then(|x| x.as_str()) {
                        tc.ai_toolkit_dir = v.to_string();
                    }
                    if let Some(v) = params.get("datasets_dir").and_then(|x| x.as_str()) {
                        tc.datasets_dir = v.to_string();
                    }
                    if let Some(v) = params.get("output_dir").and_then(|x| x.as_str()) {
                        tc.output_dir = v.to_string();
                    }
                    if let Some(v) = params.get("python_path").and_then(|x| x.as_str()) {
                        tc.python_path = v.to_string();
                    }
                    if let Some(v) = params.get("default_backend").and_then(|x| x.as_str()) {
                        tc.default_backend = v.to_string();
                    }
                    trainer::save_trainer_config(&tc)?;
                }
                Ok(trainer::trainer_status(&cfg))
            }
            "ai.trainer_jobs" => Ok(json!({ "jobs": trainer::load_trainer_jobs() })),
            "ai.trainer_start" => {
                let job = trainer::start_trainer_job(&params)?;
                Ok(json!({ "job": job }))
            }
            "ai.trainer_cancel" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'id'".to_string())?;
                Ok(json!({ "job": trainer::cancel_trainer_job(id)? }))
            }
            "ai.trainer_delete" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'id'".to_string())?;
                Ok(json!({ "deleted": trainer::delete_trainer_job(id)? }))
            }
            "ai.trainer_promote" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'id'".to_string())?;
                let dest = trainer::promote_trainer_output(&cfg, id)?;
                Ok(json!({ "ok": true, "dest": dest }))
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}
