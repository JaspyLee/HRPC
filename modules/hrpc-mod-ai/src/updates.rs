//! CivitAI model update checker with update-type flags, plus ComfyUI whole
//! and individual component (core / frontend / custom_nodes) update manager.

use crate::civitai::{self, CivitaiCard};
use crate::comfy;
use crate::config::AiConfig;
use crate::models::{self, LocalModelItem};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const VALID_MODEL_FLAGS: &[&str] = &[
    "auto",
    "minor_only",
    "allow_base_upgrade",
    "prefer_fp8",
    "pinned",
    "ignored",
];

fn epoch_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUpdatePolicy {
    #[serde(default = "default_flag")]
    pub flag: String,
    #[serde(default)]
    pub note: String,
}

fn default_flag() -> String {
    "auto".into()
}

impl Default for ModelUpdatePolicy {
    fn default() -> Self {
        Self {
            flag: default_flag(),
            note: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUpdateInfo {
    pub rel_path: String,
    pub model_id: u64,
    pub installed_version_id: Option<u64>,
    pub installed_base_model: String,
    pub latest_version_id: u64,
    pub latest_version_name: String,
    pub latest_base_model: String,
    pub latest_published_at: String,
    pub latest_file_name: Option<String>,
    pub latest_file_url: Option<String>,
    pub latest_file_size_kb: f64,
    pub latest_preview_url: Option<String>,
    pub update_available: bool,
    pub update_types: Vec<String>,
    pub policy_flag: String,
    pub checked_at: u64,
    #[serde(default)]
    pub card_presentation: String,
    #[serde(default)]
    pub available_base_models: Vec<String>,
    #[serde(default)]
    pub same_type_update_available: bool,
    #[serde(default)]
    pub other_arch_versions_count: usize,
}

pub type ModelUpdateCache = Arc<Mutex<BTreeMap<String, ModelUpdateInfo>>>;

pub fn new_model_update_cache() -> ModelUpdateCache {
    Arc::new(Mutex::new(BTreeMap::new()))
}

fn flags_store_path() -> PathBuf {
    hrpc_hal::config_dir().join("ai_model_flags.json")
}

pub fn load_model_flags() -> BTreeMap<String, ModelUpdatePolicy> {
    fs::read_to_string(flags_store_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, ModelUpdatePolicy>>(&raw).ok())
        .unwrap_or_default()
}

pub fn set_model_flag(rel_path: &str, flag: &str, note: Option<&str>) -> Result<ModelUpdatePolicy, String> {
    let norm_flag = flag.trim().to_ascii_lowercase();
    if !VALID_MODEL_FLAGS.contains(&norm_flag.as_str()) {
        return Err(format!(
            "invalid update flag '{flag}'; expected one of: {}",
            VALID_MODEL_FLAGS.join(", ")
        ));
    }
    let key = rel_path.replace('\\', "/").trim_matches('/').to_string();
    if key.is_empty() {
        return Err("empty rel_path".into());
    }
    let mut map = load_model_flags();
    let entry = map.entry(key.clone()).or_default();
    entry.flag = norm_flag;
    if let Some(n) = note {
        entry.note = n.to_string();
    }
    let out = entry.clone();
    if out.flag == "auto" && out.note.is_empty() {
        map.remove(&key);
    }
    let p = flags_store_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir config: {e}"))?;
    }
    let body = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
    fs::write(&p, body).map_err(|e| format!("write model flags: {e}"))?;
    Ok(out)
}

fn canonical_base_key(base_model: &str) -> String {
    let low = base_model.trim().to_ascii_lowercase();
    match low.as_str() {
        "" => String::new(),
        "sdxl 1.0" | "sdxl 0.9" | "sdxl" => "sdxl".into(),
        "sd 1.5" | "sd 1.5 lcm" | "sd 1.5 hyper" | "sd15" => "sd15".into(),
        "sd 2.1" | "sd 2.1 768" | "sd21" => "sd21".into(),
        "illustrious" => "illustrious".into(),
        "noobai" => "noobai".into(),
        "pony" => "pony".into(),
        other => other.to_string(),
    }
}

fn has_quant_file(ver: &civitai::CivitaiVersion, installed_name: &str) -> bool {
    let inst_low = installed_name.to_ascii_lowercase();
    if inst_low.contains("fp8") || inst_low.contains("quant") {
        return false;
    }
    ver.files.iter().any(|f| {
        let n = f.name.to_ascii_lowercase();
        f.fp.as_deref().map(|s| s.eq_ignore_ascii_case("fp8")).unwrap_or(false)
            || n.contains("fp8")
            || n.contains("quant")
            || n.contains("pruned")
    })
}

pub fn classify_model_update(
    installed: &LocalModelItem,
    card: &CivitaiCard,
    policy_flag: &str,
) -> ModelUpdateInfo {
    let mut distinct_keys: Vec<String> = Vec::new();
    let mut available_base_models: Vec<String> = Vec::new();
    for v in &card.versions {
        let label = v.base_model.trim();
        if label.is_empty() {
            continue;
        }
        let key = canonical_base_key(label);
        if !distinct_keys.iter().any(|k| k == &key) {
            distinct_keys.push(key);
            available_base_models.push(label.to_string());
        }
    }
    let card_presentation = if distinct_keys.len() >= 2 {
        "multi_type".to_string()
    } else {
        "single_type".to_string()
    };

    let inst_match = installed.version_id.and_then(|vid| {
        card.versions
            .iter()
            .enumerate()
            .find(|(_, v)| v.id == vid)
    });
    let inst_idx = inst_match.map(|(i, _)| i);
    let inst_ver = inst_match.map(|(_, v)| v);

    let inst_base = inst_ver
        .map(|v| v.base_model.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let b = installed.base_model.trim();
            if !b.is_empty() { Some(b) } else { None }
        })
        .or_else(|| {
            if installed.arch != "other" && !installed.arch.trim().is_empty() {
                Some(installed.arch.trim())
            } else {
                None
            }
        })
        .unwrap_or("");
    let inst_key = canonical_base_key(inst_base);
    let inst_arch = models::norm_arch(inst_base);

    let single_key_in_inst_arch = inst_arch != "other"
        && distinct_keys
            .iter()
            .filter(|k| models::norm_arch(k) == inst_arch)
            .count()
            == 1;

    let matches_installed_type = |v: &civitai::CivitaiVersion| -> bool {
        if !inst_key.is_empty() {
            let vk = canonical_base_key(&v.base_model);
            if vk == inst_key {
                return true;
            }
            if inst_key == inst_arch && single_key_in_inst_arch && models::norm_arch(&v.base_model) == inst_arch {
                return true;
            }
            false
        } else {
            card_presentation == "single_type"
        }
    };

    let Some(first_ver) = card.versions.first() else {
        return ModelUpdateInfo {
            rel_path: installed.rel_path.clone(),
            model_id: card.id,
            installed_version_id: installed.version_id,
            installed_base_model: inst_base.to_string(),
            latest_version_id: installed.version_id.unwrap_or(0),
            latest_version_name: String::new(),
            latest_base_model: inst_base.to_string(),
            latest_published_at: String::new(),
            latest_file_name: None,
            latest_file_url: None,
            latest_file_size_kb: 0.0,
            latest_preview_url: None,
            update_available: false,
            update_types: vec!["up_to_date".into(), card_presentation.clone()],
            policy_flag: policy_flag.to_string(),
            checked_at: epoch_s(),
            card_presentation,
            available_base_models,
            same_type_update_available: false,
            other_arch_versions_count: 0,
        };
    };

    let same_match = card
        .versions
        .iter()
        .enumerate()
        .find(|(_, v)| matches_installed_type(v));
    let same_type_update_available = match same_match {
        Some((si, sv)) if sv.id != installed.version_id.unwrap_or(0) => {
            inst_idx.map(|ii| si < ii).unwrap_or(true)
        }
        _ => false,
    };

    let other_arch_versions_count = if card_presentation == "multi_type" {
        if !inst_key.is_empty() {
            distinct_keys.iter().filter(|k| *k != &inst_key).count()
        } else {
            distinct_keys.len().saturating_sub(1)
        }
    } else {
        0
    };

    let mut update_types = Vec::new();
    let mut update_available = false;

    let ver = if same_type_update_available {
        let sv = same_match.map(|(_, v)| v).unwrap_or(first_ver);
        update_types.push("true_update".into());
        update_types.push("new_version".into());
        update_types.push(card_presentation.clone());
        if other_arch_versions_count > 0 {
            update_types.push("other_arch_available".into());
        }
        if has_quant_file(sv, &installed.name) {
            update_types.push("quant_variant".into());
        }
        update_available = !matches!(policy_flag, "pinned" | "ignored");
        sv
    } else if card_presentation == "multi_type" {
        if policy_flag == "allow_base_upgrade" && first_ver.id != installed.version_id.unwrap_or(0) {
            update_types.push("base_upgrade".into());
            update_types.push("new_version".into());
            update_types.push("multi_type".into());
            if other_arch_versions_count > 0 {
                update_types.push("other_arch_available".into());
            }
            if has_quant_file(first_ver, &installed.name) {
                update_types.push("quant_variant".into());
            }
            update_available = true;
            first_ver
        } else {
            if installed.tags.is_empty() || installed.preview_rel.is_none() {
                update_types.push("metadata_refresh".into());
            } else {
                update_types.push("up_to_date".into());
            }
            update_types.push("multi_type".into());
            if other_arch_versions_count > 0 {
                update_types.push("other_arch_available".into());
            }
            same_match.map(|(_, v)| v).or(inst_ver).unwrap_or(first_ver)
        }
    } else {
        if installed.tags.is_empty() || installed.preview_rel.is_none() {
            update_types.push("metadata_refresh".into());
        } else {
            update_types.push("up_to_date".into());
        }
        update_types.push("single_type".into());
        same_match.map(|(_, v)| v).or(inst_ver).unwrap_or(first_ver)
    };

    if policy_flag == "pinned" || policy_flag == "ignored" {
        update_types.push(policy_flag.to_string());
    }

    let picked_file = if policy_flag == "prefer_fp8" {
        ver.files
            .iter()
            .find(|f| {
                f.fp.as_deref().map(|s| s.eq_ignore_ascii_case("fp8")).unwrap_or(false)
                    || f.name.to_ascii_lowercase().contains("fp8")
            })
            .or_else(|| ver.files.iter().find(|f| f.primary))
            .or_else(|| ver.files.first())
    } else {
        ver.files
            .iter()
            .find(|f| f.primary)
            .or_else(|| ver.files.first())
    };

    ModelUpdateInfo {
        rel_path: installed.rel_path.clone(),
        model_id: card.id,
        installed_version_id: installed.version_id,
        installed_base_model: inst_base.to_string(),
        latest_version_id: ver.id,
        latest_version_name: ver.name.clone(),
        latest_base_model: ver.base_model.clone(),
        latest_published_at: ver.published_at.clone(),
        latest_file_name: picked_file.map(|f| f.name.clone()),
        latest_file_url: picked_file.map(|f| f.download_url.clone()),
        latest_file_size_kb: picked_file.map(|f| f.size_kb).unwrap_or(0.0),
        latest_preview_url: ver.preview_url.clone(),
        update_available,
        update_types,
        policy_flag: policy_flag.to_string(),
        checked_at: epoch_s(),
        card_presentation,
        available_base_models,
        same_type_update_available,
        other_arch_versions_count,
    }
}

pub async fn check_model_updates(
    api_key: &str,
    models_dir: &str,
    cache: ModelUpdateCache,
    target_rel: Option<&str>,
    limit: usize,
) -> Result<Value, String> {
    if models_dir.is_empty() {
        return Err("models_dir not configured".into());
    }
    let flags = load_model_flags();
    let cap = limit.clamp(1, 60);
    let local: Vec<LocalModelItem> = models::list_models(models_dir, None, None, None, None, true, 0)
        .into_iter()
        .filter(|m| m.model_id.is_some())
        .filter(|m| target_rel.map(|r| m.rel_path == r).unwrap_or(true))
        .take(cap)
        .collect();

    let mut fetched: HashMap<u64, Result<CivitaiCard, String>> = HashMap::new();
    let mut results = Vec::new();
    let mut errors = Vec::new();

    for item in &local {
        let Some(mid) = item.model_id else { continue };
        if !fetched.contains_key(&mid) {
            let res = civitai::resolve_model(api_key, models_dir, &mid.to_string()).await;
            fetched.insert(mid, res);
        }
        match fetched.get(&mid) {
            Some(Ok(card)) => {
                let flag = flags
                    .get(&item.rel_path)
                    .map(|p| p.flag.as_str())
                    .unwrap_or("auto");
                let info = classify_model_update(item, card, flag);
                cache.lock().insert(item.rel_path.clone(), info.clone());
                results.push(info);
            }
            Some(Err(e)) => errors.push(format!("{}: {e}", item.rel_path)),
            None => {}
        }
    }

    let updates_available = results.iter().filter(|r| r.update_available).count();
    Ok(json!({
        "checked": results.len(),
        "updates_available": updates_available,
        "items": results,
        "errors": errors,
    }))
}

// ============================================================================
// ComfyUI Whole & Individual Component Manager
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct ComfyComponentInfo {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub enabled: bool,
    pub is_git: bool,
    pub path: String,
    pub version: String,
    pub required_version: Option<String>,
    pub branch: String,
    pub commit: String,
    pub remote_url: String,
    pub dirty: bool,
    pub behind_count: Option<u32>,
    pub latest_tag: Option<String>,
    pub has_requirements: bool,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ComfyUpdateJob {
    pub running: bool,
    pub scope: String,
    pub component: Option<String>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub ok: Option<bool>,
    pub current_step: String,
    pub progress_pct: u8,
    pub logs: Vec<String>,
}

pub type ComfyUpdateState = Arc<Mutex<ComfyUpdateJob>>;

pub fn new_comfy_update_state() -> ComfyUpdateState {
    Arc::new(Mutex::new(ComfyUpdateJob::default()))
}

fn run_cmd_capture(program: &str, args: &[&str], cwd: &Path) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd);
    hrpc_hal::hide_console_command(&mut cmd);
    let out = cmd.output().map_err(|e| format!("{program}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else if !stderr.is_empty() {
        Err(stderr)
    } else {
        Err(format!("{program} exited {}", out.status))
    }
}

fn inspect_git_dir(
    id: String,
    kind: &str,
    name: String,
    enabled: bool,
    dir: &Path,
    version_hint: Option<String>,
    check_remote: bool,
) -> ComfyComponentInfo {
    let is_git = dir.join(".git").exists();
    let has_requirements = dir.join("requirements.txt").exists();
    if !is_git {
        return ComfyComponentInfo {
            id,
            kind: kind.into(),
            name,
            enabled,
            is_git: false,
            path: dir.to_string_lossy().into_owned(),
            version: version_hint.unwrap_or_default(),
            required_version: None,
            branch: String::new(),
            commit: String::new(),
            remote_url: String::new(),
            dirty: false,
            behind_count: None,
            latest_tag: None,
            has_requirements,
            status: if enabled { "non_git".into() } else { "disabled".into() },
        };
    }

    let commit = run_cmd_capture("git", &["rev-parse", "--short", "HEAD"], dir).unwrap_or_default();
    let branch =
        run_cmd_capture("git", &["rev-parse", "--abbrev-ref", "HEAD"], dir).unwrap_or_default();
    let tag_exact =
        run_cmd_capture("git", &["describe", "--tags", "--exact-match", "HEAD"], dir).ok();
    let remote_url =
        run_cmd_capture("git", &["remote", "get-url", "origin"], dir).unwrap_or_default();
    let dirty = run_cmd_capture("git", &["status", "--porcelain"], dir)
        .map(|s| !s.is_empty())
        .unwrap_or(false);

    let mut behind_count = None;
    let mut latest_tag = None;
    if check_remote {
        let _ = run_cmd_capture("git", &["fetch", "--tags", "--quiet", "origin"], dir);
        if let Ok(tags_raw) = run_cmd_capture("git", &["tag", "--sort=-v:refname"], dir)
            && let Some(first) = tags_raw.lines().next()
        {
            latest_tag = Some(first.trim().to_string());
        }
        if branch != "HEAD" && !branch.is_empty() {
            if let Ok(cnt) = run_cmd_capture("git", &["rev-list", "--count", "HEAD..@{u}"], dir) {
                behind_count = cnt.parse::<u32>().ok();
            }
        } else if let Some(ref lt) = latest_tag
            && let Ok(cnt) = run_cmd_capture("git", &["rev-list", "--count", &format!("HEAD..{lt}")], dir)
        {
            behind_count = cnt.parse::<u32>().ok();
        }
    }

    let version = version_hint.or(tag_exact.clone()).unwrap_or_else(|| commit.clone());
    let has_tag_update = tag_exact.as_ref().zip(latest_tag.as_ref()).is_some_and(|(a, b)| a != b);
    let status = if !enabled {
        "disabled"
    } else if behind_count.unwrap_or(0) > 0 || has_tag_update {
        "update_available"
    } else if dirty {
        "dirty"
    } else {
        "up_to_date"
    };

    ComfyComponentInfo {
        id,
        kind: kind.into(),
        name,
        enabled,
        is_git: true,
        path: dir.to_string_lossy().into_owned(),
        version,
        required_version: None,
        branch,
        commit,
        remote_url,
        dirty,
        behind_count,
        latest_tag,
        has_requirements,
        status: status.into(),
    }
}

pub fn inspect_components(cfg: &AiConfig, check_remote: bool) -> Value {
    let insp = comfy::inspect_comfy(cfg);
    if !insp.configured {
        return json!({
            "configured": false,
            "components": [],
        });
    }

    let root = Path::new(&insp.root_dir);
    let port = comfy::port_from_url(&cfg.comfy_url, 8188);
    let running = comfy::is_port_open(port);
    let stats = if running {
        comfy::comfy_system_stats(&cfg.comfy_url)
    } else {
        None
    };

    let core_ver = stats
        .as_ref()
        .and_then(|s| s.pointer("/system/comfyui_version").and_then(|v| v.as_str()))
        .map(|s| s.to_string());
    let py_ver = stats
        .as_ref()
        .and_then(|s| s.pointer("/system/python_version").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let torch_ver = stats
        .as_ref()
        .and_then(|s| s.pointer("/system/pytorch_version").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();

    let mut components = Vec::new();
    components.push(inspect_git_dir(
        "core".into(),
        "core",
        "ComfyUI Core".into(),
        true,
        root,
        core_ver,
        check_remote,
    ));

    if let Some(pkgs) = stats
        .as_ref()
        .and_then(|s| s.pointer("/system/comfy_package_versions").and_then(|v| v.as_array()))
    {
        for p in pkgs {
            let pname = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if pname.is_empty() {
                continue;
            }
            let installed = p.get("installed").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let required = p.get("required").and_then(|v| v.as_str()).map(|s| s.to_string());
            let mismatch = required.as_deref().is_some_and(|r| r != installed);
            components.push(ComfyComponentInfo {
                id: format!("pkg:{pname}"),
                kind: "package".into(),
                name: pname.into(),
                enabled: true,
                is_git: false,
                path: insp.python_exe.clone(),
                version: installed,
                required_version: required,
                branch: String::new(),
                commit: String::new(),
                remote_url: String::new(),
                dirty: false,
                behind_count: None,
                latest_tag: None,
                has_requirements: false,
                status: if mismatch { "mismatch".into() } else { "up_to_date".into() },
            });
        }
    }

    if let Ok(entries) = fs::read_dir(root.join("custom_nodes")) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n != "__pycache__" && !n.starts_with('.'))
                        .unwrap_or(false)
            })
            .collect();
        dirs.sort();
        for dir in dirs {
            let raw_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let enabled = !raw_name.ends_with(".disabled");
            let clean_name = raw_name
                .strip_suffix(".disabled")
                .unwrap_or(&raw_name)
                .to_string();
            components.push(inspect_git_dir(
                format!("node:{clean_name}"),
                "custom_node",
                clean_name,
                enabled,
                &dir,
                None,
                check_remote,
            ));
        }
    }

    json!({
        "configured": true,
        "comfy_running": running,
        "root_dir": insp.root_dir,
        "python_exe": insp.python_exe,
        "python_version": py_ver,
        "pytorch_version": torch_ver,
        "components": components,
    })
}

pub fn toggle_custom_node(cfg: &AiConfig, name: &str, enabled: bool) -> Result<Value, String> {
    let clean = name.trim();
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains('\\')
        || clean.contains("..")
        || clean == "__pycache__"
    {
        return Err("invalid custom node name".into());
    }
    let insp = comfy::inspect_comfy(cfg);
    if !insp.configured {
        return Err("ComfyUI is not slotted in".into());
    }
    let nodes_dir = Path::new(&insp.root_dir).join("custom_nodes");
    let base = clean.strip_suffix(".disabled").unwrap_or(clean);
    let enabled_path = nodes_dir.join(base);
    let disabled_path = nodes_dir.join(format!("{base}.disabled"));

    if enabled {
        if enabled_path.exists() {
            return Ok(json!({ "ok": true, "name": base, "enabled": true }));
        }
        if !disabled_path.exists() {
            return Err(format!("custom node '{base}' not found"));
        }
        fs::rename(&disabled_path, &enabled_path).map_err(|e| format!("enable node: {e}"))?;
    } else {
        if disabled_path.exists() {
            return Ok(json!({ "ok": true, "name": base, "enabled": false }));
        }
        if !enabled_path.exists() {
            return Err(format!("custom node '{base}' not found"));
        }
        fs::rename(&enabled_path, &disabled_path).map_err(|e| format!("disable node: {e}"))?;
    }

    Ok(json!({ "ok": true, "name": base, "enabled": enabled }))
}

fn push_job_log(state: &ComfyUpdateState, msg: impl Into<String>, pct: u8) {
    let line = msg.into();
    let mut g = state.lock();
    g.current_step = line.clone();
    g.progress_pct = pct;
    g.logs.push(line);
    if g.logs.len() > 200 {
        let drop_n = g.logs.len() - 200;
        g.logs.drain(0..drop_n);
    }
}

fn update_git_repo(
    dir: &Path,
    label: &str,
    stash_dirty: bool,
    python_exe: Option<&str>,
    state: &ComfyUpdateState,
    pct: u8,
) -> Result<(), String> {
    if !dir.join(".git").exists() {
        push_job_log(state, format!("[{label}] Skipped (not a git repository)"), pct);
        return Ok(());
    }
    let dirty = run_cmd_capture("git", &["status", "--porcelain"], dir)
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if dirty {
        if !stash_dirty {
            return Err(format!("{label} has uncommitted local changes (enable 'Stash dirty' to continue)"));
        }
        push_job_log(state, format!("[{label}] Stashing local modifications..."), pct);
        run_cmd_capture("git", &["stash", "push", "-u", "-m", "hrpc-pre-update"], dir)?;
    }

    push_job_log(state, format!("[{label}] Fetching origin & tags..."), pct);
    run_cmd_capture("git", &["fetch", "--tags", "origin"], dir)?;

    let branch = run_cmd_capture("git", &["rev-parse", "--abbrev-ref", "HEAD"], dir)
        .unwrap_or_else(|_| "HEAD".into());
    if branch == "HEAD" {
        let latest_tag = run_cmd_capture("git", &["tag", "--sort=-v:refname"], dir)
            .ok()
            .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
            .filter(|s| !s.is_empty());
        if let Some(tag) = latest_tag {
            push_job_log(state, format!("[{label}] Checking out release {tag}..."), pct);
            run_cmd_capture("git", &["checkout", &tag], dir)?;
        } else {
            let _ = run_cmd_capture("git", &["pull", "--ff-only"], dir);
        }
    } else {
        push_job_log(state, format!("[{label}] Pulling {branch} (--ff-only)..."), pct);
        let msg = run_cmd_capture("git", &["pull", "--ff-only"], dir)?;
        push_job_log(state, format!("[{label}] {msg}"), pct);
    }

    if let Some(py) = python_exe
        && !py.is_empty()
        && dir.join("requirements.txt").exists()
    {
        push_job_log(state, format!("[{label}] Installing requirements.txt..."), pct);
        run_cmd_capture(py, &["-m", "pip", "install", "-r", "requirements.txt"], dir)?;
    }
    Ok(())
}

pub fn spawn_comfy_update(
    cfg: AiConfig,
    state: ComfyUpdateState,
    scope: String,
    component: Option<String>,
    stash_dirty: bool,
    restart_if_running: bool,
) -> Result<ComfyUpdateJob, String> {
    let insp = comfy::inspect_comfy(&cfg);
    if !insp.configured {
        return Err("ComfyUI is not slotted in".into());
    }
    {
        let mut g = state.lock();
        if g.running {
            return Err("a ComfyUI update is already running".into());
        }
        *g = ComfyUpdateJob {
            running: true,
            scope: scope.clone(),
            component: component.clone(),
            started_at: epoch_s(),
            finished_at: None,
            ok: None,
            current_step: "Starting ComfyUI update...".into(),
            progress_pct: 5,
            logs: vec![format!("Started update (scope={scope})")],
        };
    }

    let snapshot = state.lock().clone();
    let state_bg = Arc::clone(&state);

    std::thread::Builder::new()
        .name("hrpc-comfy-updater".into())
        .spawn(move || {
            let root = PathBuf::from(&insp.root_dir);
            let py = if insp.python_exists {
                Some(insp.python_exe.as_str())
            } else {
                None
            };
            let port = comfy::port_from_url(&cfg.comfy_url, 8188);
            let was_running = comfy::is_port_open(port);

            let run = (|| -> Result<(), String> {
                if restart_if_running && was_running {
                    push_job_log(&state_bg, "Stopping ComfyUI before update...", 10);
                    let msg = comfy::stop_comfy(&cfg)?;
                    push_job_log(&state_bg, format!("ComfyUI stop: {msg}"), 15);
                    std::thread::sleep(std::time::Duration::from_millis(800));
                }

                match scope.as_str() {
                    "core" => {
                        update_git_repo(&root, "ComfyUI Core", stash_dirty, py, &state_bg, 50)?;
                    }
                    "frontend" => {
                        let py_exe = py.ok_or_else(|| "Python executable not found".to_string())?;
                        push_job_log(
                            &state_bg,
                            "Upgrading comfyui-frontend-package, templates & docs...",
                            60,
                        );
                        let out = run_cmd_capture(
                            py_exe,
                            &[
                                "-m",
                                "pip",
                                "install",
                                "--upgrade",
                                "comfyui-frontend-package",
                                "comfyui-workflow-templates",
                                "comfyui-embedded-docs",
                            ],
                            &root,
                        )?;
                        push_job_log(&state_bg, out, 85);
                    }
                    "component" => {
                        let target = component
                            .as_deref()
                            .map(|s| s.strip_prefix("node:").unwrap_or(s))
                            .ok_or_else(|| "missing 'component' name".to_string())?;
                        let node_dir = root.join("custom_nodes").join(target);
                        if !node_dir.exists() {
                            return Err(format!("custom node '{target}' not found"));
                        }
                        update_git_repo(&node_dir, target, stash_dirty, py, &state_bg, 65)?;
                    }
                    _ => {
                        // "all": core + frontend packages + all enabled custom nodes
                        update_git_repo(&root, "ComfyUI Core", stash_dirty, py, &state_bg, 35)?;
                        if let Some(py_exe) = py {
                            push_job_log(&state_bg, "Upgrading ComfyUI frontend packages...", 50);
                            let _ = run_cmd_capture(
                                py_exe,
                                &[
                                    "-m",
                                    "pip",
                                    "install",
                                    "--upgrade",
                                    "comfyui-frontend-package",
                                    "comfyui-workflow-templates",
                                    "comfyui-embedded-docs",
                                ],
                                &root,
                            );
                        }
                        if let Ok(entries) = fs::read_dir(root.join("custom_nodes")) {
                            let dirs: Vec<PathBuf> = entries
                                .filter_map(|e| e.ok().map(|x| x.path()))
                                .filter(|p| {
                                    p.is_dir()
                                        && p.file_name()
                                            .and_then(|n| n.to_str())
                                            .map(|n| {
                                                n != "__pycache__"
                                                    && !n.starts_with('.')
                                                    && !n.ends_with(".disabled")
                                            })
                                            .unwrap_or(false)
                                })
                                .collect();
                            let total = dirs.len().max(1);
                            for (idx, d) in dirs.into_iter().enumerate() {
                                let name = d
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                let pct = 55 + (((idx + 1) * 35) / total) as u8;
                                if let Err(e) =
                                    update_git_repo(&d, &name, stash_dirty, py, &state_bg, pct)
                                {
                                    push_job_log(&state_bg, format!("[{name}] Error: {e}"), pct);
                                }
                            }
                        }
                    }
                }

                if restart_if_running && was_running {
                    push_job_log(&state_bg, "Relaunching ComfyUI...", 95);
                    let msg = comfy::launch_comfy(&cfg)?;
                    push_job_log(&state_bg, msg, 98);
                }
                Ok(())
            })();

            let mut g = state_bg.lock();
            g.running = false;
            g.finished_at = Some(epoch_s());
            g.progress_pct = 100;
            match run {
                Ok(()) => {
                    g.ok = Some(true);
                    g.current_step = "Update completed cleanly".into();
                    g.logs.push("Update finished successfully.".into());
                }
                Err(e) => {
                    g.ok = Some(false);
                    g.current_step = format!("Failed: {e}");
                    g.logs.push(format!("ERROR: {e}"));
                }
            }
        })
        .map_err(|e| format!("spawn comfy updater: {e}"))?;

    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::civitai::{CivitaiFile, CivitaiVersion};

    fn sample_local() -> LocalModelItem {
        LocalModelItem {
            rel_path: "Lora/Illustrious/Style.safetensors".into(),
            category: "Lora".into(),
            name: "Style.safetensors".into(),
            display_name: "Style".into(),
            base_model: "Illustrious".into(),
            arch: "illustrious".into(),
            size_bytes: 1000,
            modified_epoch_s: 0,
            preview_rel: Some("Lora/Illustrious/Style.preview.png".into()),
            model_id: Some(100),
            version_id: Some(10),
            tags: vec!["style".into()],
            nsfw: false,
            description: String::new(),
            trained_words: vec![],
            model_type: "LORA".into(),
            adapter_variant: Some("LoRA".into()),
            comfy_loader_hint: None,
        }
    }

    fn sample_card(ver_id: u64, base: &str, file_name: &str, fp: Option<&str>) -> CivitaiCard {
        CivitaiCard {
            id: 100,
            name: "Style".into(),
            model_type: "LORA".into(),
            creator: "dev".into(),
            nsfw: false,
            downloads: 500,
            rating: 4.9,
            thumbs_up: 0,
            tags: vec!["style".into()],
            description: String::new(),
            installed: true,
            thumb_url: None,
            versions: vec![CivitaiVersion {
                id: ver_id,
                name: "v2.0".into(),
                base_model: base.into(),
                published_at: "2026-12-01".into(),
                description: String::new(),
                trained_words: vec![],
                files: vec![CivitaiFile {
                    id: 1,
                    name: file_name.into(),
                    size_kb: 1024.0,
                    download_url: "https://example.invalid/dl".into(),
                    fp: fp.map(|s| s.into()),
                    format: Some("SafeTensor".into()),
                    primary: true,
                }],
                preview_url: None,
                preview_urls: vec![],
                preview_images: vec![],
                installed: ver_id == 10,
                availability: "Public".into(),
                paid_access: false,
                paid_permanent: false,
                paid_ends_at: None,
                buzz_price: None,
                access_reason: None,
                downloadable: true,
            }],
            paid_access: false,
            paid_permanent: false,
            paid_ends_at: None,
            has_free_version: true,
            model_mode: None,
        }
    }

    fn make_ver(ver_id: u64, name: &str, base: &str, file_name: &str, fp: Option<&str>) -> CivitaiVersion {
        CivitaiVersion {
            id: ver_id,
            name: name.into(),
            base_model: base.into(),
            published_at: "2026-12-01".into(),
            description: String::new(),
            trained_words: vec![],
            files: vec![CivitaiFile {
                id: ver_id,
                name: file_name.into(),
                size_kb: 1024.0,
                download_url: "https://example.invalid/dl".into(),
                fp: fp.map(|s| s.into()),
                format: Some("SafeTensor".into()),
                primary: true,
            }],
            preview_url: None,
            preview_urls: vec![],
            preview_images: vec![],
            installed: ver_id == 10,
            availability: "Public".into(),
            paid_access: false,
            paid_permanent: false,
            paid_ends_at: None,
            buzz_price: None,
            access_reason: None,
            downloadable: true,
        }
    }

    fn card_with_versions(versions: Vec<CivitaiVersion>) -> CivitaiCard {
        CivitaiCard {
            id: 100,
            name: "Style".into(),
            model_type: "LORA".into(),
            creator: "dev".into(),
            nsfw: false,
            downloads: 500,
            rating: 4.9,
            thumbs_up: 0,
            tags: vec!["style".into()],
            description: String::new(),
            installed: true,
            thumb_url: None,
            versions,
            paid_access: false,
            paid_permanent: false,
            paid_ends_at: None,
            has_free_version: true,
            model_mode: None,
        }
    }

    #[test]
    fn classifies_single_and_multi_type_cards_and_true_updates() {
        let local = sample_local();

        // 1. Single-type newer version -> true_update + single_type
        let single_new = card_with_versions(vec![
            make_ver(20, "v2.0", "Illustrious", "style_v2.safetensors", None),
            make_ver(10, "v1.0", "Illustrious", "Style.safetensors", None),
        ]);
        let i1 = classify_model_update(&local, &single_new, "auto");
        assert!(i1.update_available);
        assert!(i1.same_type_update_available);
        assert_eq!(i1.card_presentation, "single_type");
        assert_eq!(i1.latest_version_id, 20);
        assert_eq!(i1.other_arch_versions_count, 0);
        assert!(i1.update_types.contains(&"true_update".to_string()));
        assert!(i1.update_types.contains(&"single_type".to_string()));

        // 2. Single-type same version -> up_to_date + single_type
        let single_same = card_with_versions(vec![
            make_ver(10, "v1.0", "Illustrious", "Style.safetensors", None),
        ]);
        let i2 = classify_model_update(&local, &single_same, "auto");
        assert!(!i2.update_available);
        assert!(!i2.same_type_update_available);
        assert_eq!(i2.card_presentation, "single_type");
        assert!(i2.update_types.contains(&"up_to_date".to_string()));
        assert!(i2.update_types.contains(&"single_type".to_string()));

        // 3. Multi-type card with ONLY other architectures newer
        let multi_other = card_with_versions(vec![
            make_ver(30, "Flux v1", "Flux.1 D", "style_flux_fp8.safetensors", Some("fp8")),
            make_ver(20, "Pony v1", "Pony", "style_pony.safetensors", None),
            make_ver(10, "IL v1", "Illustrious", "Style.safetensors", None),
        ]);
        let i3_auto = classify_model_update(&local, &multi_other, "auto");
        assert!(!i3_auto.update_available);
        assert!(!i3_auto.same_type_update_available);
        assert_eq!(i3_auto.card_presentation, "multi_type");
        assert_eq!(i3_auto.other_arch_versions_count, 2);
        assert!(i3_auto.update_types.contains(&"up_to_date".to_string()));
        assert!(i3_auto.update_types.contains(&"multi_type".to_string()));
        assert!(i3_auto.update_types.contains(&"other_arch_available".to_string()));

        let i3_minor = classify_model_update(&local, &multi_other, "minor_only");
        assert!(!i3_minor.update_available);

        let i3_allow = classify_model_update(&local, &multi_other, "allow_base_upgrade");
        assert!(i3_allow.update_available);
        assert!(!i3_allow.same_type_update_available);
        assert_eq!(i3_allow.latest_version_id, 30);
        assert!(i3_allow.update_types.contains(&"base_upgrade".to_string()));
        assert!(i3_allow.update_types.contains(&"multi_type".to_string()));

        // 4. Multi-type card where SAME downloaded type has newer version buried under another arch
        let multi_buried = card_with_versions(vec![
            make_ver(30, "Flux v1", "Flux.1 D", "style_flux.safetensors", None),
            make_ver(25, "IL v2", "Illustrious", "style_il_v2_fp8.safetensors", Some("fp8")),
            make_ver(20, "Pony v1", "Pony", "style_pony.safetensors", None),
            make_ver(10, "IL v1", "Illustrious", "Style.safetensors", None),
        ]);
        for pol in ["auto", "minor_only", "allow_base_upgrade"] {
            let info = classify_model_update(&local, &multi_buried, pol);
            assert!(info.update_available, "policy {pol} should offer true update");
            assert!(info.same_type_update_available);
            assert_eq!(info.latest_version_id, 25);
            assert_eq!(info.card_presentation, "multi_type");
            assert!(info.update_types.contains(&"true_update".to_string()));
            assert!(info.update_types.contains(&"multi_type".to_string()));
            assert!(info.update_types.contains(&"other_arch_available".to_string()));
            assert!(info.update_types.contains(&"quant_variant".to_string()));
        }
        assert!(!classify_model_update(&local, &multi_buried, "pinned").update_available);
        assert!(!classify_model_update(&local, &multi_buried, "ignored").update_available);

        // 5. Sub-generation distinction (Flux.1 D vs Flux.2 D)
        let mut flux_local = sample_local();
        flux_local.base_model = "Flux.1 D".into();
        flux_local.arch = "flux".into();
        let flux_multi = card_with_versions(vec![
            make_ver(20, "F2", "Flux.2 D", "f2.safetensors", None),
            make_ver(10, "F1", "Flux.1 D", "f1.safetensors", None),
        ]);
        let i5 = classify_model_update(&flux_local, &flux_multi, "auto");
        assert_eq!(i5.card_presentation, "multi_type");
        assert!(!i5.update_available);
        assert!(i5.update_types.contains(&"other_arch_available".to_string()));

        // 6. Missing local base_model recovered via version_id lookup on card
        let mut no_base_local = sample_local();
        no_base_local.base_model = String::new();
        no_base_local.arch = "other".into();
        let i6 = classify_model_update(&no_base_local, &multi_buried, "auto");
        assert!(i6.same_type_update_available);
        assert_eq!(i6.latest_version_id, 25);
        assert_eq!(i6.installed_base_model, "Illustrious");
    }

    #[test]
    fn toggles_custom_node_disabled_suffix_safely() {
        let base = std::env::temp_dir().join(format!("hrpc_node_toggle_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let nodes_dir = base.join("custom_nodes");
        fs::create_dir_all(nodes_dir.join("TestNode")).unwrap();
        fs::write(base.join("main.py"), "# mock").unwrap();

        let mut cfg = AiConfig::default();
        cfg.comfy.root_dir = base.to_string_lossy().into_owned();

        toggle_custom_node(&cfg, "TestNode", false).unwrap();
        assert!(nodes_dir.join("TestNode.disabled").exists());
        assert!(!nodes_dir.join("TestNode").exists());

        toggle_custom_node(&cfg, "TestNode", true).unwrap();
        assert!(nodes_dir.join("TestNode").exists());
        assert!(!nodes_dir.join("TestNode.disabled").exists());

        assert!(toggle_custom_node(&cfg, "../escape", false).is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
