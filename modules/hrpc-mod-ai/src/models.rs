//! Safe local model catalog, sidecar reader, atomic moves, and deterministic Smart Sorter.

use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

pub const ALLOWED_EXTS: &[&str] = &["safetensors", "ckpt", "pt"];
pub const SIDECAR_SUFFIXES: &[&str] = &[
    ".cm-info.json",
    ".civitai.info",
    ".metadata.json",
    ".json",
    ".sha256",
    ".preview.png",
    ".preview.jpg",
    ".preview.jpeg",
    ".preview.webp",
    ".png",
    ".jpg",
    ".jpeg",
    ".webp",
];

const PATH_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b'?')
    .add(b'[')
    .add(b']');

pub fn encode_url_path(rel_posix: &str) -> String {
    rel_posix
        .split('/')
        .map(|seg| utf8_percent_encode(seg, PATH_ENCODE_SET).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

pub fn canonical_base_key(base_model: &str) -> String {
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

pub fn norm_arch(base_model: &str) -> &'static str {
    let b = base_model.to_lowercase();
    for (key, val) in [
        ("illustrious", "illustrious"),
        ("noob", "noobai"),
        ("pony", "pony"),
        ("zimage", "zimage"),
        ("z-image", "zimage"),
        ("anima", "anima"),
        ("krea 2", "krea2"),
        ("krea2", "krea2"),
        ("krea 3", "krea2"),
        ("wan", "wan"),
        ("flux", "flux"),
        ("krea", "krea2"),
        ("chroma", "chroma"),
        ("hidream", "hidream"),
        ("qwen", "qwen"),
        ("ltxv", "ltxv"),
        ("hunyuan", "hunyuan"),
        ("auraflow", "auraflow"),
        ("lumina", "lumina"),
        ("sd 3", "sd3"),
        ("sd 2", "sd21"),
        ("sd 1", "sd15"),
        ("sdxl", "sdxl"),
        ("xl", "sdxl"),
    ] {
        if b.contains(key) {
            return val;
        }
    }
    "other"
}

pub fn arch_folder(arch: &str) -> &'static str {
    match arch {
        "illustrious" => "Illustrious",
        "noobai" => "NoobAI",
        "pony" => "Pony",
        "zimage" => "ZImage",
        "krea2" => "Krea 2",
        "anima" => "Anima",
        "wan" => "Wan",
        "flux" => "Flux",
        "chroma" => "Chroma",
        "hidream" => "HiDream",
        "qwen" => "Qwen",
        "ltxv" => "LTXV",
        "hunyuan" => "Hunyuan",
        "auraflow" => "AuraFlow",
        "lumina" => "Lumina",
        "sdxl" => "SDXL",
        "sd3" => "SD3",
        "sd21" => "SD 2.1",
        "sd15" => "SD 1.5",
        _ => "Unsorted",
    }
}

/// Strictly confines a relative path inside `root` (blocks `..`, `:`, `\0`, and symlink escapes).
pub fn resolve_safe_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.contains('\0') || rel.contains(':') {
        return Err("invalid characters in path".into());
    }
    let normalized = rel.replace('\\', "/");
    let trimmed = normalized.trim_matches('/');
    if trimmed.is_empty() {
        return Err("empty path".into());
    }
    let mut candidate = root.to_path_buf();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err("path traversal blocked".into());
        }
        candidate.push(part);
    }
    let root_canon = fs::canonicalize(root).map_err(|e| format!("root unavailable: {e}"))?;
    let target_canon =
        fs::canonicalize(&candidate).map_err(|_| "file not found".to_string())?;
    if !target_canon.starts_with(&root_canon) || target_canon == root_canon {
        return Err("path escaped root".into());
    }
    Ok(target_canon)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelItem {
    pub rel_path: String,
    pub category: String,
    pub name: String,
    pub display_name: String,
    pub base_model: String,
    pub arch: String,
    pub size_bytes: u64,
    pub modified_epoch_s: u64,
    pub preview_rel: Option<String>,
    pub model_id: Option<u64>,
    pub version_id: Option<u64>,
    pub tags: Vec<String>,
    pub nsfw: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub trained_words: Vec<String>,
    #[serde(default)]
    pub model_type: String,
    #[serde(default)]
    pub adapter_variant: Option<String>,
    #[serde(default)]
    pub comfy_loader_hint: Option<String>,
}

fn find_sidecar_json(model_path: &Path) -> Option<Value> {
    let stem = model_path.file_stem()?.to_string_lossy();
    let parent = model_path.parent()?;
    for suffix in [".cm-info.json", ".civitai.info", ".metadata.json", ".json"] {
        let cand = parent.join(format!("{stem}{suffix}"));
        if cand.exists()
            && let Ok(raw) = fs::read_to_string(&cand)
            && let Ok(v) = serde_json::from_str::<Value>(&raw)
        {
            return Some(v);
        }
    }
    None
}

fn find_preview_rel(models_root: &Path, model_path: &Path) -> Option<String> {
    let stem = model_path.file_stem()?.to_string_lossy();
    let parent = model_path.parent()?;
    for suffix in [
        ".preview.png",
        ".preview.jpg",
        ".preview.jpeg",
        ".preview.webp",
        ".png",
        ".jpg",
        ".jpeg",
        ".webp",
    ] {
        let cand = parent.join(format!("{stem}{suffix}"));
        if cand.exists()
            && let Ok(rel) = cand.strip_prefix(models_root)
        {
            return Some(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    None
}

fn has_delimited_token(hay: &str, token: &str) -> bool {
    let h = hay.as_bytes();
    let t = token.as_bytes();
    if t.is_empty() || h.len() < t.len() {
        return false;
    }
    let mut i = 0;
    while i + t.len() <= h.len() {
        if &h[i..i + t.len()] == t {
            let left_ok = i == 0 || !h[i - 1].is_ascii_alphabetic();
            let right_ok = i + t.len() == h.len() || !h[i + t.len()].is_ascii_alphabetic();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn detect_filename_adapter(rel_posix: &str, name: &str) -> Option<(&'static str, &'static str)> {
    let hay = format!("{} {}", rel_posix, name).to_ascii_lowercase();
    if has_delimited_token(&hay, "dora") {
        return Some(("DoRA", "DoRA"));
    }
    if has_delimited_token(&hay, "loha") {
        return Some(("LyCORIS", "LoHa"));
    }
    if has_delimited_token(&hay, "lokr") || hay.contains("illokr") || hay.contains("_lokr") || hay.contains("-lokr") {
        return Some(("LyCORIS", "LoKr"));
    }
    if has_delimited_token(&hay, "locon") {
        return Some(("LyCORIS", "LoCon"));
    }
    if has_delimited_token(&hay, "dylora") {
        return Some(("LyCORIS", "DyLoRA"));
    }
    if has_delimited_token(&hay, "lycoris") {
        return Some(("LyCORIS", "LyCORIS"));
    }
    if has_delimited_token(&hay, "ia3") {
        return Some(("LyCORIS", "IA3"));
    }
    None
}

pub fn detect_model_type(
    category: &str,
    rel_posix: &str,
    name: &str,
    sidecar: Option<&Value>,
) -> (String, Option<String>) {
    let fn_hint = detect_filename_adapter(rel_posix, name);
    let sc_type = sidecar.and_then(|s| {
        s.get("ModelType")
            .or_else(|| s.get("model_type"))
            .or_else(|| s.get("type"))
            .and_then(|v| v.as_str())
    });
    if let Some(raw) = sc_type.map(str::trim).filter(|s| !s.is_empty()) {
        let low = raw.to_ascii_lowercase();
        match low.as_str() {
            "dora" => return ("DoRA".into(), Some("DoRA".into())),
            "locon" => {
                let var = fn_hint
                    .filter(|(t, _)| *t == "LyCORIS")
                    .map(|(_, v)| v)
                    .unwrap_or("LoCon");
                return ("LyCORIS".into(), Some(var.into()));
            }
            "lycoris" => {
                let var = fn_hint
                    .filter(|(t, _)| *t == "LyCORIS")
                    .map(|(_, v)| v)
                    .unwrap_or("LyCORIS");
                return ("LyCORIS".into(), Some(var.into()));
            }
            "loha" => return ("LyCORIS".into(), Some("LoHa".into())),
            "lokr" => return ("LyCORIS".into(), Some("LoKr".into())),
            "dylora" => return ("LyCORIS".into(), Some("DyLoRA".into())),
            "ia3" => return ("LyCORIS".into(), Some("IA3".into())),
            "lora" => {
                if let Some((t, v)) = fn_hint {
                    return (t.into(), Some(v.into()));
                }
                return ("LORA".into(), Some("LoRA".into()));
            }
            "checkpoint" => return ("Checkpoint".into(), None),
            "vae" => return ("VAE".into(), None),
            "textualinversion" | "embedding" => return ("Embedding".into(), None),
            "controlnet" => return ("ControlNet".into(), None),
            "upscaler" => return ("Upscaler".into(), None),
            "textencoder" | "text_encoder" => return ("TextEncoder".into(), None),
            _ => return (raw.to_string(), None),
        }
    }

    let cat = category.to_ascii_lowercase();
    match cat.as_str() {
        "lycoris" | "locon" => {
            let var = fn_hint
                .filter(|(t, _)| *t == "LyCORIS")
                .map(|(_, v)| v)
                .unwrap_or("LyCORIS");
            ("LyCORIS".into(), Some(var.into()))
        }
        "dora" => ("DoRA".into(), Some("DoRA".into())),
        "lora" | "loras" => {
            if let Some((t, v)) = fn_hint {
                (t.into(), Some(v.into()))
            } else {
                ("LORA".into(), Some("LoRA".into()))
            }
        }
        "stablediffusion" | "checkpoints" | "diffusion_models" | "diffusionmodels" | "unet" => {
            ("Checkpoint".into(), None)
        }
        "vae" | "approxvae" => ("VAE".into(), None),
        "embeddings" => ("Embedding".into(), None),
        "controlnet" => ("ControlNet".into(), None),
        "esrgan" | "realesrgan" | "upscale_models" | "swinir" | "bsrgan" => {
            ("Upscaler".into(), None)
        }
        "textencoders" | "text_encoders" | "clip" => ("TextEncoder".into(), None),
        _ => (category.to_string(), None),
    }
}

pub fn comfy_loader_hint(model_type: &str, adapter_variant: Option<&str>) -> Option<String> {
    match model_type {
        "DoRA" => Some(
            "ComfyUI LoraLoader (DoRA weight-decomposed adapter; prefer 0.6–0.85 strength, avoid >1.0)".into(),
        ),
        "LyCORIS" => Some(format!(
            "ComfyUI LoraLoader (LyCORIS {}; prefer 0.4–0.8 strength, keep combined stack total ~1.0)",
            adapter_variant.unwrap_or("LyCORIS")
        )),
        "LORA" => Some("ComfyUI LoraLoader (standard LoRA; typical 0.6–1.0 strength)".into()),
        _ => None,
    }
}

fn category_matches(folder_cat: &str, model_type: &str, filter: &str) -> bool {
    let cat = folder_cat.to_ascii_lowercase();
    let mt = model_type.to_ascii_lowercase();
    let f = filter.to_ascii_lowercase();
    if cat == f {
        return true;
    }
    match f.as_str() {
        "stablediffusion" | "checkpoints" | "checkpoint" => {
            matches!(
                cat.as_str(),
                "stablediffusion" | "checkpoints" | "diffusion_models" | "diffusionmodels" | "unet"
            )
        }
        "lora" | "loras" | "adapters" => {
            matches!(cat.as_str(), "lora" | "loras" | "lycoris" | "locon" | "dora")
                || matches!(mt.as_str(), "lora" | "lycoris" | "dora")
        }
        "loraonly" | "lora_only" => mt == "lora",
        "lycoris" | "locon" | "loha" | "lokr" => {
            matches!(cat.as_str(), "lycoris" | "locon") || mt == "lycoris"
        }
        "dora" => cat == "dora" || mt == "dora",
        "esrgan" | "upscale_models" => matches!(cat.as_str(), "esrgan" | "upscale_models"),
        "text_encoders" | "textencoders" | "clip" => {
            matches!(cat.as_str(), "text_encoders" | "textencoders" | "clip")
        }
        _ => false,
    }
}

pub fn list_models(
    models_dir: &str,
    category_filter: Option<&str>,
    base_filter: Option<&str>,
    query: Option<&str>,
    sort: Option<&str>,
    desc: bool,
    limit: usize,
) -> Vec<LocalModelItem> {
    if models_dir.is_empty() {
        return Vec::new();
    }
    let root = Path::new(models_dir);
    if !root.exists() {
        return Vec::new();
    }

    let cat_f = category_filter
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let base_f = base_filter
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let q_f = query
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut items = Vec::new();
    for entry in WalkDir::new(root).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !ALLOWED_EXTS.contains(&ext.as_str()) {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        let category = rel_posix.split('/').next().unwrap_or("Other").to_string();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let sidecar = find_sidecar_json(path);
        let (model_type, adapter_variant) =
            detect_model_type(&category, &rel_posix, &name, sidecar.as_ref());
        let loader_hint = comfy_loader_hint(&model_type, adapter_variant.as_deref());
        if let Some(ref cf) = cat_f
            && !category_matches(&category, &model_type, cf)
        {
            continue;
        }
        let display_name = sidecar
            .as_ref()
            .and_then(|s| {
                s.get("ModelName")
                    .or_else(|| s.get("model_name"))
                    .or_else(|| s.get("name"))
                    .and_then(|v| v.as_str())
            })
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&name)
                    .to_string()
            });
        let base_model = sidecar
            .as_ref()
            .and_then(|s| {
                s.get("BaseModel")
                    .or_else(|| s.get("baseModel"))
                    .or_else(|| s.get("base_model"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("")
            .to_string();
        let arch = if !base_model.is_empty() {
            norm_arch(&base_model).to_string()
        } else {
            norm_arch(&rel_posix).to_string()
        };
        if let Some(ref bf) = base_f
            && arch != norm_arch(bf)
            && !base_model.to_ascii_lowercase().contains(bf)
        {
            continue;
        }
        if let Some(ref q) = q_f {
            let hay = format!(
                "{display_name} {name} {rel_posix} {base_model} {model_type} {}",
                adapter_variant.as_deref().unwrap_or("")
            )
            .to_ascii_lowercase();
            if !hay.contains(q) {
                continue;
            }
        }

        let meta = entry.metadata().ok();
        let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified_epoch_s = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let model_id = sidecar.as_ref().and_then(|s| {
            s.get("ModelId")
                .or_else(|| s.get("modelId"))
                .and_then(|v| v.as_u64())
        });
        let version_id = sidecar.as_ref().and_then(|s| {
            s.get("VersionId")
                .or_else(|| s.get("versionId"))
                .or_else(|| s.get("id"))
                .and_then(|v| v.as_u64())
        });
        let tags: Vec<String> = sidecar
            .as_ref()
            .and_then(|s| s.get("Tags").or_else(|| s.get("tags")))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let nsfw = sidecar
            .as_ref()
            .and_then(|s| s.get("Nsfw").or_else(|| s.get("nsfw")))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let description = sidecar
            .as_ref()
            .and_then(|s| {
                s.get("ModelDescription")
                    .or_else(|| s.get("description"))
                    .or_else(|| s.get("Description"))
                    .or_else(|| s.get("notes"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("")
            .to_string();
        let trained_words: Vec<String> = sidecar
            .as_ref()
            .and_then(|s| s.get("TrainedWords").or_else(|| s.get("trainedWords")))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        items.push(LocalModelItem {
            rel_path: rel_posix,
            category,
            name,
            display_name,
            base_model,
            arch,
            size_bytes,
            modified_epoch_s,
            preview_rel: find_preview_rel(root, path),
            model_id,
            version_id,
            tags,
            nsfw,
            description,
            trained_words,
            model_type,
            adapter_variant,
            comfy_loader_hint: loader_hint,
        });
    }

    let sort_key = sort.unwrap_or("newest").to_ascii_lowercase();
    items.sort_by(|a, b| {
        let ord = match sort_key.as_str() {
            "name" => a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()),
            "size" => a.size_bytes.cmp(&b.size_bytes),
            _ => a.modified_epoch_s.cmp(&b.modified_epoch_s),
        };
        if desc { ord.reverse() } else { ord }
    });
    if limit > 0 && items.len() > limit {
        items.truncate(limit);
    }
    items
}

#[derive(Debug, Default, Clone)]
pub struct InstalledCivitaiIndex {
    pub model_ids: HashSet<u64>,
    pub version_ids: HashSet<u64>,
    pub model_bases: std::collections::HashMap<u64, Vec<String>>,
}

pub fn installed_civitai_index(models_dir: &str) -> InstalledCivitaiIndex {
    let mut idx = InstalledCivitaiIndex::default();
    for m in list_models(models_dir, None, None, None, None, true, 0) {
        if let Some(mid) = m.model_id {
            idx.model_ids.insert(mid);
            let label = if !m.base_model.trim().is_empty() {
                m.base_model.trim().to_string()
            } else if m.arch != "other" && !m.arch.trim().is_empty() {
                arch_folder(&m.arch).to_string()
            } else {
                String::new()
            };
            if !label.is_empty() {
                let key = canonical_base_key(&label);
                let entry = idx.model_bases.entry(mid).or_default();
                if !entry.iter().any(|existing| canonical_base_key(existing) == key) {
                    entry.push(label);
                }
            }
        }
        if let Some(vid) = m.version_id {
            idx.version_ids.insert(vid);
        }
    }
    idx
}

pub fn installed_civitai_ids(models_dir: &str) -> (HashSet<u64>, HashSet<u64>) {
    let idx = installed_civitai_index(models_dir);
    (idx.model_ids, idx.version_ids)
}

pub fn list_model_folders(models_dir: &str) -> Vec<String> {
    if models_dir.is_empty() {
        return Vec::new();
    }
    let root = Path::new(models_dir);
    if !root.exists() {
        return Vec::new();
    }
    let mut set = BTreeSet::new();
    for entry in WalkDir::new(root)
        .max_depth(3)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if entry.file_type().is_dir()
            && entry.path() != root
            && let Ok(rel) = entry.path().strip_prefix(root)
        {
            set.insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    set.into_iter().collect()
}

pub fn move_model_bundle(
    models_dir: &str,
    rel_path: &str,
    dest_folder_rel: &str,
) -> Result<Vec<String>, String> {
    let root = Path::new(models_dir);
    let src = resolve_safe_path(root, rel_path)?;
    let filename = src
        .file_name()
        .ok_or_else(|| "missing filename".to_string())?
        .to_string_lossy()
        .to_string();
    let stem = src
        .file_stem()
        .ok_or_else(|| "missing stem".to_string())?
        .to_string_lossy()
        .to_string();

    if dest_folder_rel.contains('\0') || dest_folder_rel.contains(':') || dest_folder_rel.contains("..") {
        return Err("invalid destination folder".into());
    }
    let dest_dir = root.join(dest_folder_rel.trim_matches(&['/', '\\'][..]));
    fs::create_dir_all(&dest_dir).map_err(|e| format!("mkdir dest: {e}"))?;

    let mut moved = Vec::new();
    let dest_main = dest_dir.join(&filename);
    fs::rename(&src, &dest_main).map_err(|e| format!("move model: {e}"))?;
    moved.push(dest_main.to_string_lossy().to_string());

    if let Some(parent) = src.parent() {
        for suffix in SIDECAR_SUFFIXES {
            let side_src = parent.join(format!("{stem}{suffix}"));
            if side_src.exists() {
                let side_dst = dest_dir.join(format!("{stem}{suffix}"));
                if fs::rename(&side_src, &side_dst).is_ok() {
                    moved.push(side_dst.to_string_lossy().to_string());
                }
            }
        }
    }
    Ok(moved)
}

pub fn delete_model_bundle(models_dir: &str, rel_path: &str) -> Result<Vec<String>, String> {
    let root = Path::new(models_dir);
    let src = resolve_safe_path(root, rel_path)?;
    let stem = src
        .file_stem()
        .ok_or_else(|| "missing stem".to_string())?
        .to_string_lossy()
        .to_string();
    let parent = src.parent().map(|p| p.to_path_buf());

    let mut removed = Vec::new();
    fs::remove_file(&src).map_err(|e| format!("delete model: {e}"))?;
    removed.push(src.to_string_lossy().to_string());

    if let Some(p) = parent {
        for suffix in SIDECAR_SUFFIXES {
            let sc = p.join(format!("{stem}{suffix}"));
            if sc.exists() && fs::remove_file(&sc).is_ok() {
                removed.push(sc.to_string_lossy().to_string());
            }
        }
    }
    Ok(removed)
}

pub fn update_model_meta(models_dir: &str, rel_path: &str, patch: &Value) -> Result<Value, String> {
    let root = Path::new(models_dir);
    let src = resolve_safe_path(root, rel_path)?;
    let stem = src
        .file_stem()
        .ok_or_else(|| "missing stem".to_string())?
        .to_string_lossy()
        .to_string();
    let parent = src
        .parent()
        .ok_or_else(|| "missing parent dir".to_string())?;
    let cm_path = parent.join(format!("{stem}.cm-info.json"));
    let mut obj = if cm_path.exists() {
        fs::read_to_string(&cm_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        serde_json::Map::new()
    };

    if let Some(v) = patch.get("display_name").and_then(|x| x.as_str()) {
        obj.insert("ModelName".into(), Value::String(v.to_string()));
    }
    if let Some(v) = patch.get("base_model").and_then(|x| x.as_str()) {
        obj.insert("BaseModel".into(), Value::String(v.to_string()));
    }
    if let Some(v) = patch.get("model_type").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("ModelType".into(), Value::String(v.to_string()));
    }
    if let Some(v) = patch.get("notes").and_then(|x| x.as_str()) {
        obj.insert("Notes".into(), Value::String(v.to_string()));
    }
    if let Some(v) = patch.get("trigger_words") {
        obj.insert("TrainedWords".into(), v.clone());
    }
    if let Some(v) = patch.get("tags") {
        obj.insert("Tags".into(), v.clone());
    }
    if let Some(v) = patch.get("preferred").and_then(|x| x.as_bool()) {
        obj.insert("Preferred".into(), Value::Bool(v));
    }

    let updated = Value::Object(obj);
    let body = serde_json::to_string_pretty(&updated).map_err(|e| e.to_string())?;
    fs::write(&cm_path, body).map_err(|e| format!("write sidecar: {e}"))?;
    Ok(updated)
}

#[derive(Debug, Clone, Serialize)]
pub struct SmartSortMove {
    pub rel_path: String,
    pub display_name: String,
    pub current_folder: String,
    pub dest_folder: String,
    pub reason: String,
}

pub fn classify_theme(item: &LocalModelItem) -> &'static str {
    let text = format!("{} {} {}", item.display_name, item.name, item.tags.join(" "))
        .to_ascii_lowercase();
    let is_adapter = matches!(
        item.category.to_ascii_lowercase().as_str(),
        "lora" | "loras" | "lycoris" | "locon" | "dora"
    ) || matches!(item.model_type.as_str(), "LORA" | "LyCORIS" | "DoRA");
    if is_adapter {
        if item.nsfw || text.contains("nsfw") || text.contains("hentai") {
            "NSFW Concepts"
        } else if text.contains("style") || text.contains("artist") {
            "Artist Styles"
        } else if text.contains("quality") || text.contains("detailer") || text.contains("slider") {
            "Quality Modifiers"
        } else {
            "SFW Concepts"
        }
    } else if text.contains("real") || text.contains("photo") {
        "Realism"
    } else if text.contains("2.5d") || text.contains("semi") {
        "2.5D"
    } else if text.contains("toon") || text.contains("cartoon") {
        "Toon"
    } else {
        "Anime"
    }
}

pub fn smart_audit(models_dir: &str) -> Vec<SmartSortMove> {
    let mut plan = Vec::new();
    for item in list_models(models_dir, None, None, None, Some("name"), false, 0) {
        let is_sortable_cat = matches!(
            item.category.to_ascii_lowercase().as_str(),
            "lora" | "lycoris" | "dora" | "stablediffusion"
        ) || matches!(item.model_type.as_str(), "LyCORIS" | "DoRA");
        if !is_sortable_cat {
            continue;
        }
        let current_folder = item
            .rel_path
            .rsplit_once('/')
            .map(|(f, _)| f.to_string())
            .unwrap_or_default();
        let depth = item.rel_path.matches('/').count();
        if depth >= 3 {
            continue;
        }
        let arch_dir = arch_folder(&item.arch);
        if arch_dir == "Unsorted" {
            continue;
        }
        let theme = classify_theme(&item);
        let dest_folder = if item.model_type == "LyCORIS" || item.category.eq_ignore_ascii_case("LyCORIS") {
            format!("LyCORIS/{arch_dir}/{theme}")
        } else if item.model_type == "DoRA" {
            if item.category.eq_ignore_ascii_case("DoRA") {
                format!("DoRA/{arch_dir}/{theme}")
            } else {
                format!("Lora/{arch_dir}/DoRA")
            }
        } else {
            format!("{}/{arch_dir}/{theme}", item.category)
        };
        if current_folder.eq_ignore_ascii_case(&dest_folder) {
            continue;
        }
        let reason_type = item
            .adapter_variant
            .as_deref()
            .unwrap_or(if item.model_type.is_empty() { item.category.as_str() } else { item.model_type.as_str() });
        plan.push(SmartSortMove {
            rel_path: item.rel_path,
            display_name: item.display_name,
            current_folder,
            dest_folder,
            reason: format!("type={reason_type} base={} theme={theme}", item.arch),
        });
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_arch_maps_common_models() {
        assert_eq!(norm_arch("Illustrious XL"), "illustrious");
        assert_eq!(norm_arch("Pony Diffusion V6"), "pony");
        assert_eq!(norm_arch("Flux.1 D"), "flux");
        assert_eq!(norm_arch("Krea 2 Raw"), "krea2");
        assert_eq!(norm_arch("Anima"), "anima");
        assert_eq!(norm_arch("SDXL 1.0"), "sdxl");
    }

    #[test]
    fn safe_path_blocks_traversal() {
        let root = std::env::temp_dir();
        assert!(resolve_safe_path(&root, "../secret").is_err());
        assert!(resolve_safe_path(&root, "C:\\Windows\\win.ini").is_err());
        assert!(resolve_safe_path(&root, "a\0b").is_err());
    }

    #[test]
    fn smart_theme_classifies_lora_and_checkpoint() {
        let lora = LocalModelItem {
            rel_path: "Lora/detail_enhancer.safetensors".into(),
            category: "Lora".into(),
            name: "detail_enhancer.safetensors".into(),
            display_name: "Detailer Slider".into(),
            base_model: "Illustrious".into(),
            arch: "illustrious".into(),
            size_bytes: 100,
            modified_epoch_s: 0,
            preview_rel: None,
            model_id: None,
            version_id: None,
            tags: vec![],
            nsfw: false,
            description: String::new(),
            trained_words: vec![],
            model_type: "LORA".into(),
            adapter_variant: Some("LoRA".into()),
            comfy_loader_hint: None,
        };
        assert_eq!(classify_theme(&lora), "Quality Modifiers");
    }

    #[test]
    fn detects_dora_and_lycoris_and_guards_false_positives() {
        let sc_locon = serde_json::json!({ "ModelType": "LoCon" });
        assert_eq!(
            detect_model_type("LyCORIS", "LyCORIS/Illustrious/nyalia_loha_v8.safetensors", "nyalia_loha_v8.safetensors", Some(&sc_locon)),
            ("LyCORIS".into(), Some("LoHa".into()))
        );
        assert_eq!(
            detect_model_type("Lora", "Lora/Illustrious/anmi_lokr_v5.safetensors", "anmi_lokr_v5.safetensors", None),
            ("LyCORIS".into(), Some("LoKr".into()))
        );
        assert_eq!(
            detect_model_type("Lora", "Lora/Illustrious/my_dora_v1.safetensors", "my_dora_v1.safetensors", None),
            ("DoRA".into(), Some("DoRA".into()))
        );
        // False-positive guards
        assert_eq!(
            detect_model_type("Lora", "Lora/Illustrious/pandora_style.safetensors", "pandora_style.safetensors", None),
            ("LORA".into(), Some("LoRA".into()))
        );
        assert_eq!(
            detect_model_type("Lora", "Lora/Illustrious/adorable_eyes.safetensors", "adorable_eyes.safetensors", None),
            ("LORA".into(), Some("LoRA".into()))
        );
        assert!(category_matches("LyCORIS", "LyCORIS", "Lora"));
        assert!(category_matches("Lora", "DoRA", "Lora"));
        assert!(category_matches("Lora", "DoRA", "DoRA"));
        assert!(!category_matches("Lora", "DoRA", "LoraOnly"));
        assert!(!category_matches("LyCORIS", "LyCORIS", "LoraOnly"));
    }

    #[test]
    fn smart_audit_routes_lycoris_and_dora_safely() {
        let base = std::env::temp_dir().join(format!("hrpc_smart_adapter_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for rel in [
            "LyCORIS/Illustrious/test_loha.safetensors",
            "Lora/Illustrious/test_dora_v1.safetensors",
        ] {
            let p = base.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"mock").unwrap();
        }
        let moves = smart_audit(&base.to_string_lossy());
        let loha_mv = moves.iter().find(|m| m.rel_path.contains("test_loha")).unwrap();
        assert_eq!(loha_mv.dest_folder, "LyCORIS/Illustrious/SFW Concepts");
        let dora_mv = moves.iter().find(|m| m.rel_path.contains("test_dora_v1")).unwrap();
        assert_eq!(dora_mv.dest_folder, "Lora/Illustrious/DoRA");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn category_filter_matches_comfy_and_sm_aliases() {
        let base = std::env::temp_dir().join(format!("hrpc_models_cat_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for rel in [
            "checkpoints/sdxl_base.safetensors",
            "diffusion_models/flux_klein.safetensors",
            "loras/style_ref.safetensors",
        ] {
            let p = base.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"mock").unwrap();
        }
        let dir = base.to_string_lossy();
        let all = list_models(&dir, Some("All"), None, None, None, true, 0);
        assert_eq!(all.len(), 3);
        let sd = list_models(&dir, Some("StableDiffusion"), None, None, None, true, 0);
        assert_eq!(sd.len(), 2);
        let ckpt = list_models(&dir, Some("checkpoints"), None, None, None, true, 0);
        assert_eq!(ckpt.len(), 2);
        let lora = list_models(&dir, Some("Lora"), None, None, None, true, 0);
        assert_eq!(lora.len(), 1);
        assert_eq!(lora[0].name, "style_ref.safetensors");
        let _ = fs::remove_dir_all(&base);
    }
}
