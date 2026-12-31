//! Zero-copy LM-Runner / LocalAI discovery, multi-shard GGUF catalog, and LoRA dataset scanner.

use crate::config::{fits_vram_mode, LmRunnerConfig, RunnerManifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize)]
pub struct SlotInReport {
    pub root_dir: String,
    pub llama_server_bin: String,
    pub bridge_script: String,
    pub lemond_bin: String,
    pub runners_found: usize,
    pub model_dirs: Vec<String>,
    pub sidecar_dirs: Vec<String>,
    pub models_found: usize,
    pub gufo_models_found: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct GufoModelPreset {
    pub key: String,
    pub label: String,
    pub served_id: String,
    pub path: String,
    pub est_vram_gb: f64,
    pub fits_vram: bool,
    pub npu_ready: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GgufModelEntry {
    pub id: String,
    pub name: String,
    pub primary_path: String,
    pub dir: String,
    pub shards: usize,
    pub total_bytes: u64,
    pub size_gb: f64,
    pub quant: String,
    pub quant_tier: String,
    pub tool_calling: String,
    pub has_mmproj: bool,
    pub has_mtp_sidecar: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DatasetSummary {
    pub id: String,
    pub name: String,
    pub target_arch: String,
    pub lora_type: String,
    pub caption_mode: String,
    pub trigger_word: String,
    pub image_count: usize,
    pub approved_count: usize,
    pub captioned_count: usize,
    pub compiled: bool,
    pub bundle_path: Option<String>,
}

fn push_unique(vec: &mut Vec<String>, path: &Path) {
    let s = path.to_string_lossy().to_string();
    if !vec.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
        vec.push(s);
    }
}

fn find_llama_server(root: &Path) -> Option<PathBuf> {
    let exe = if cfg!(target_os = "windows") {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let candidates = [
        root.join("halobox").join("vulkan").join(exe),
        root.join("halobox").join("rocm").join(exe),
        root.join("vulkan").join(exe),
        root.join("rocm").join(exe),
        root.join("bin").join(exe),
        root.join(exe),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

fn is_sidecar_filename(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.contains("mmproj") || low.starts_with("mtp-") || low.contains("-mtp-") || low.contains("dflash")
}

fn split_shard_key(file_name: &str) -> (String, Option<(usize, usize)>) {
    // Matches `<base>-00001-of-00003.gguf`
    if let Some(stem) = file_name.strip_suffix(".gguf")
        && let Some((left, total_s)) = stem.rsplit_once("-of-")
        && let Some((base, idx_s)) = left.rsplit_once('-')
        && idx_s.len() == 5
        && total_s.len() == 5
        && let (Ok(idx), Ok(total)) = (idx_s.parse::<usize>(), total_s.parse::<usize>())
    {
        return (base.to_string(), Some((idx, total)));
    }
    let stem = file_name
        .strip_suffix(".gguf")
        .or_else(|| file_name.strip_suffix(".GGUF"))
        .unwrap_or(file_name);
    (stem.to_string(), None)
}

pub fn classify_quant(name: &str) -> (String, &'static str, &'static str) {
    let upper = name.to_ascii_uppercase();
    let known = [
        "UD-Q8_K_XL", "UD-Q6_K_XL", "UD-Q5_K_XL", "UD-Q4_K_XL",
        "ROCMFP4", "MXFP4_MOE", "MXFP4",
        "Q8_K_P", "Q8_0", "Q6_K_P", "Q6_K", "Q5_K_P", "Q5_K_L", "Q5_K_M", "Q5_K_S",
        "Q4_K_XL", "Q4_K_P", "Q4_K_L", "Q4_K_M", "Q4_K_S", "Q4_0", "Q4_1",
        "Q3_K_XL", "Q3_K_L", "Q3_K_M", "Q3_K_S", "Q2_K",
        "IQ4_NL", "IQ4_XS", "IQ3_M", "IQ3_S", "IQ3_XS", "IQ3_XXS", "IQ2_M", "IQ2_S", "IQ1_M",
        "BF16", "F16", "FP8", "FP4",
    ];
    let Some(q) = known.iter().find(|k| upper.contains(*k)) else {
        return ("unknown".to_string(), "ok", "unknown");
    };
    let (tier, tc) = match *q {
        q if q.starts_with("IQ1") || q.starts_with("IQ2") || q.starts_with("Q2_") || q == "IQ3_XXS" || q == "IQ3_XS" => {
            ("warn", "degraded")
        }
        q if q.starts_with("IQ3") || q.starts_with("Q3_") => ("caution", "fair"),
        "UD-Q4_K_XL" | "UD-Q5_K_XL" | "UD-Q6_K_XL" | "UD-Q8_K_XL" | "Q4_K_XL" | "Q4_K_P"
        | "Q5_K_M" | "Q5_K_L" | "Q5_K_P" | "Q6_K" | "Q6_K_P" | "Q8_0" | "Q8_K_P" | "BF16"
        | "F16" | "FP8" | "ROCMFP4" | "MXFP4" | "MXFP4_MOE" => ("great", "strong"),
        _ => ("ok", "good"),
    };
    (q.to_string(), tier, tc)
}

fn find_lemond(root: &Path) -> Option<PathBuf> {
    let exe = if cfg!(target_os = "windows") {
        "lemond.exe"
    } else {
        "lemond"
    };
    let lem_dir = root.join("lemonade");
    if !lem_dir.is_dir() {
        return None;
    }
    for entry in WalkDir::new(&lem_dir).max_depth(3).follow_links(false).into_iter().flatten() {
        if entry.file_type().is_file()
            && entry.file_name().to_string_lossy().eq_ignore_ascii_case(exe)
        {
            return Some(entry.into_path());
        }
    }
    None
}

fn find_bridge_python(root: &Path) -> Option<String> {
    let candidates = [
        root.join("mcp-venv").join("Scripts").join("python.exe"),
        root.join("mcp-venv").join("bin").join("python"),
        root.join(".venv").join("Scripts").join("python.exe"),
        root.join(".venv").join("bin").join("python"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c.to_string_lossy().to_string());
        }
    }
    Some(if cfg!(target_os = "windows") {
        "python.exe".to_string()
    } else {
        "python3".to_string()
    })
}

/// Scans installed Gufo preset GGUFs under `<root_dir>/gufo-models/` zero-copy.
pub fn scan_gufo_models(root_dir: &str, vram_mode_gb: u32) -> Vec<GufoModelPreset> {
    if root_dir.trim().is_empty() {
        return Vec::new();
    }
    let root = Path::new(root_dir);
    let gdir = root.join("gufo-models");
    let npu_k = root.join("gufo").join("npu-tools").join("runtime_k").is_dir();
    let npu_mk = root.join("gufo").join("npu-tools").join("runtime_mk").is_dir();

    let specs: &[(&str, &str, &str, &str, f64, bool)] = &[
        (
            "qwen36heretic",
            "Qwen3.6-35B-A3B Heretic Q4_K_XL (+ NPU + DFlash2/MTP)",
            "qwen36-35b-heretic",
            "qwen36-35b-heretic/Qwen3.6-35B-A3B-heretic.Q4_K_XL.gguf",
            30.0,
            npu_k,
        ),
        (
            "qwen4",
            "Unsloth Qwen4-35B-A3B UD-Q4_K_XL (+ Vision + MTP)",
            "qwen4-35b",
            "qwen4-35b/UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf",
            44.0,
            npu_mk,
        ),
        (
            "qwen4heretic",
            "Qwen4-35B-A3B Heretic UD-Q4_K_XL (+ Vision + MTP)",
            "qwen4-35b-heretic",
            "qwen4-35b-heretic/UD-Q4_K_XL/Qwen4-35B-A3B-Uncensored-Heretic-UD-Q4_K_XL-00001-of-00002.gguf",
            44.0,
            npu_mk,
        ),
        (
            "qwen4q6",
            "Qwen4-35B-A3B Uncensored UD-Q6_K_XL (+ Vision + DFlash2)",
            "qwen4-35b-q6",
            "qwen4-35b-q6/unsloth/UD-Q6_K_XL/Qwen4-35B-A3B-UD-Q6_K_XL-00001-of-00002.gguf",
            44.0,
            false,
        ),
        (
            "nemochonk",
            "NemoChonk 95B Heretic UD-Q4_K_XL (+ Vision + MTP)",
            "nemochonk-95b-heretic",
            "nemochonk-95b-heretic/UD-Q4_K_XL/NemoChonk-Nano-95B-A7B-Heretic-Uncensored-UD-Q4_K_XL-00001-of-00002.gguf",
            64.0,
            false,
        ),
        (
            "flashnext",
            "Unsloth Qwen3.8-Flash-Next UD-Q4_K_XL",
            "flash-next",
            "flash-next/UD-Q4_K_XL/Qwen3.8-Flash-Next-UD-Q4_K_XL-00001-of-00003.gguf",
            92.0,
            false,
        ),
        (
            "orca",
            "NeosQ Qwen3.8-Flash-Next-Uncensored UD-Q4_K_XL (+ NPU + DFlash2)",
            "flash-next-uncensored",
            "flash-next-uncensored-ud/Qwen3.8-Flash-Next-Uncensored-UD-Q4_K_XL-00003-of-00003.gguf",
            92.0,
            npu_k || npu_mk,
        ),
    ];

    let mut out = Vec::new();
    for &(key, label, served_id, rel, est, npu_ready) in specs {
        let p = gdir.join(rel);
        let exists = p.is_file() || (key == "flashnext" && gdir.is_dir());
        if !exists {
            continue;
        }
        out.push(GufoModelPreset {
            key: key.to_string(),
            label: label.to_string(),
            served_id: served_id.to_string(),
            path: p.to_string_lossy().to_string(),
            est_vram_gb: est,
            fits_vram: fits_vram_mode(est, vram_mode_gb),
            npu_ready,
        });
    }
    out
}

/// Estimates VRAM requirement (GB) for a halo-box GGUF file (matching `qwen-tray.ps1`).
pub fn estimate_halobox_vram_gb(root_dir: &str, file: &str) -> f64 {
    if file.trim().is_empty() {
        return 0.0;
    }
    let dir = Path::new(root_dir).join("halobox").join("models");
    let path = dir.join(file);
    if !path.is_file() {
        return 0.0;
    }
    let low = file.to_ascii_lowercase();
    let mut bytes = 0u64;
    if low.contains("flash-next") && low.ends_with("-00001-of-00002.gguf") {
        bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    } else if let Some((base, Some(_))) = Some(split_shard_key(file))
        && file.contains("-of-")
        && let Ok(entries) = fs::read_dir(&dir)
    {
        for e in entries.flatten() {
            let fn_s = e.file_name().to_string_lossy().to_string();
            if let (eb, Some(_)) = split_shard_key(&fn_s)
                && eb.eq_ignore_ascii_case(&base)
            {
                bytes = bytes.saturating_add(e.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    } else {
        bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    }

    let size_gb = bytes as f64 / 1_073_741_824.0;
    let is_ssm = fs_header_contains(&path, b".ssm.", 4 * 1024 * 1024);
    let kv = if low.contains("flash-next") {
        9.0
    } else if is_ssm || low.contains("qwen4") {
        6.5
    } else {
        (size_gb * 0.45).clamp(2.0, 12.0) + 1.5
    };
    ((size_gb + kv) * 10.0).round() / 10.0
}

/// Detects the best speculative decoding mode (`dflash`, `mtp`, or `ngram`) for a halo-box model.
pub fn detect_best_halobox_mode(root_dir: &str, file: &str) -> String {
    let root = Path::new(root_dir);
    let path = root.join("halobox").join("models").join(file);
    if !path.is_file() {
        return "mtp".to_string();
    }
    let mut has_mtp = fs_header_contains(&path, b"nextn_predict_layers", 8 * 1024 * 1024);
    let low = file.to_ascii_lowercase();
    if !has_mtp
        && (low.contains("muse-glimmer") || low.contains("muse_glimmer") || low.contains("muse glimmer"))
        && root
            .join("halobox")
            .join("mtp")
            .join("dflash-Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf")
            .is_file()
    {
        return "dflash".to_string();
    }
    if !has_mtp
        && low.contains("flash-next")
        && root
            .join("halobox")
            .join("mtp")
            .join("mtp-Qwen3.8-Flash-Next-Q4_0.gguf")
            .is_file()
    {
        has_mtp = true;
    } else if !has_mtp
        && low.contains("qwen4")
        && root
            .join("halobox")
            .join("mtp")
            .join("mtp-Qwen4-35B-A3B-Q8_0.gguf")
            .is_file()
    {
        has_mtp = true;
    }
    if has_mtp {
        "mtp".to_string()
    } else {
        "ngram".to_string()
    }
}

fn fs_header_contains(path: &Path, needle: &[u8], max_bytes: usize) -> bool {
    if needle.is_empty() || max_bytes < needle.len() {
        return false;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let overlap = needle.len() - 1;
    let chunk_size = 64 * 1024;
    let mut buf = vec![0u8; chunk_size + overlap];
    let mut carry = 0usize;
    let mut scanned = 0usize;

    while scanned < max_bytes {
        let to_read = chunk_size.min(max_bytes - scanned);
        let Ok(n) = f.read(&mut buf[carry..carry + to_read]) else {
            return false;
        };
        if n == 0 {
            break;
        }
        let filled = carry + n;
        if buf[..filled].windows(needle.len()).any(|w| w == needle) {
            return true;
        }
        scanned += n;
        if filled >= overlap {
            buf.copy_within(filled - overlap..filled, 0);
            carry = overlap;
        } else {
            carry = filled;
        }
    }
    false
}

/// Zero-copy slot-in of an existing LM-Runner / LocalAI / llama.cpp directory.
/// Reads manifests, state files, and discovers binaries & GGUF folders without copying or modifying any files.
pub fn slot_in(cfg: &mut LmRunnerConfig, root_path: &Path) -> Result<SlotInReport, String> {
    if !root_path.exists() {
        return Err(format!("path does not exist: {}", root_path.display()));
    }
    let root = root_path
        .canonicalize()
        .unwrap_or_else(|_| root_path.to_path_buf());
    let root_clean = root
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(|s| s.to_string())
        .unwrap_or_else(|| root.to_string_lossy().to_string());
    let root_p = Path::new(&root_clean);

    cfg.root_dir = root_clean.clone();

    // Load declarative runner manifests from <root>/runners/*.json
    let mut loaded_runners = Vec::new();
    let runners_dir = root_p.join("runners");
    if runners_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&runners_dir)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()).map(|s| s.eq_ignore_ascii_case("json")).unwrap_or(false)
                && let Ok(raw) = fs::read_to_string(&p)
                && let Ok(mut manifest) = serde_json::from_str::<RunnerManifest>(&raw)
                && !manifest.id.trim().is_empty()
            {
                // Resolve relative models_dir zero-copy against root
                if !manifest.models_dir.is_empty() && Path::new(&manifest.models_dir).is_relative() {
                    let abs = root_p.join(&manifest.models_dir);
                    manifest.models_dir = abs.to_string_lossy().to_string();
                }
                loaded_runners.push(manifest);
            }
        }
    }
    loaded_runners.sort_by(|a, b| a.id.cmp(&b.id));
    if !loaded_runners.is_empty() {
        cfg.runners = loaded_runners;
    }

    // Discover llama-server binary zero-copy
    if let Some(bin) = find_llama_server(root_p) {
        cfg.llama_server_bin = bin.to_string_lossy().to_string();
    }

    // Discover gufo-search-bridge.py, Python venv, and lemond.exe zero-copy
    let bridge_cand = root_p.join("gufo-search-bridge.py");
    if bridge_cand.is_file() {
        cfg.bridge_script = bridge_cand.to_string_lossy().to_string();
        if let Some(py) = find_bridge_python(root_p) {
            cfg.bridge_python = py;
        }
    }
    if let Some(lem) = find_lemond(root_p) {
        cfg.lemond_bin = lem.to_string_lossy().to_string();
    }

    // Read-only import of existing shared tray/chat state files if present
    if let Ok(raw) = fs::read_to_string(root_p.join("vram-mode.txt")) {
        let trimmed = raw.trim();
        if trimmed == "64" {
            cfg.vram_mode_gb = 64;
        } else if trimmed == "96" {
            cfg.vram_mode_gb = 96;
        }
    }
    if let Ok(raw) = fs::read_to_string(root_p.join("context-mode.txt")) {
        cfg.large_context = raw.trim().eq_ignore_ascii_case("large");
    }
    if let Ok(raw) = fs::read_to_string(root_p.join("model.txt")) {
        let m = raw.trim();
        if !m.is_empty() {
            cfg.gufo_model = m.to_string();
        }
    }
    if let Ok(raw) = fs::read_to_string(root_p.join("runner.txt")) {
        let parts: Vec<&str> = raw.trim().split('|').collect();
        if let Some(&r) = parts.first()
            && matches!(r, "gufo" | "lemonade" | "halobox" | "pair")
        {
            cfg.active_runner = r.to_string();
        }
        if let Some(&lm) = parts.get(1)
            && !lm.is_empty()
        {
            cfg.lemonade_model = lm.to_string();
        }
        if let Some(&be) = parts.get(2)
            && matches!(be, "vulkan" | "rocm")
        {
            cfg.lemonade_backend = be.to_string();
        }
        if let Some(&hb) = parts.get(3)
            && !hb.is_empty()
        {
            cfg.halobox_model = hb.to_string();
        }
        if let Some(&hm) = parts.get(4)
            && matches!(hm, "mtp" | "dflash" | "dflash2" | "ngram" | "plain")
        {
            cfg.halobox_mode = hm.to_string();
        }
    }

    // Discover GGUF model & sidecar directories zero-copy
    let mut model_dirs = Vec::new();
    let mut sidecar_dirs = Vec::new();
    let known_model_subs = [
        "halobox/models",
        "gufo-models",
        "lemonade-data/extra",
        "models",
    ];
    for sub in known_model_subs {
        let cand = root_p.join(sub);
        if cand.is_dir() {
            push_unique(&mut model_dirs, &cand);
        }
    }
    for r in &cfg.runners {
        if !r.kind.eq_ignore_ascii_case("comfyui") && !r.models_dir.is_empty() {
            let p = Path::new(&r.models_dir);
            if p.is_dir() {
                push_unique(&mut model_dirs, p);
            }
        }
    }
    if model_dirs.is_empty() {
        push_unique(&mut model_dirs, root_p);
    }

    for sub in ["halobox/mmproj", "halobox/mtp", "mmproj", "mtp"] {
        let cand = root_p.join(sub);
        if cand.is_dir() {
            push_unique(&mut sidecar_dirs, &cand);
        }
    }

    cfg.model_dirs = model_dirs;
    cfg.sidecar_dirs = sidecar_dirs;

    // Auto-detect Datasets folder if present nearby and not yet configured
    if cfg.datasets_dir.trim().is_empty() {
        let ds_cand = root_p.join("Datasets");
        if ds_cand.is_dir() {
            cfg.datasets_dir = ds_cand.to_string_lossy().to_string();
        } else if let Some(prof) = std::env::var_os("USERPROFILE") {
            let docs_ds = PathBuf::from(prof)
                .join("Documents")
                .join("LM-Runner")
                .join("Datasets");
            if docs_ds.is_dir() {
                cfg.datasets_dir = docs_ds.to_string_lossy().to_string();
            }
        }
    }

    let models = scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs);
    let gufo_models = scan_gufo_models(&cfg.root_dir, cfg.vram_mode_gb);
    Ok(SlotInReport {
        root_dir: cfg.root_dir.clone(),
        llama_server_bin: cfg.llama_server_bin.clone(),
        bridge_script: cfg.bridge_script.clone(),
        lemond_bin: cfg.lemond_bin.clone(),
        runners_found: cfg.runners.len(),
        model_dirs: cfg.model_dirs.clone(),
        sidecar_dirs: cfg.sidecar_dirs.clone(),
        models_found: models.len(),
        gufo_models_found: gufo_models.len(),
    })
}

/// Scans configured GGUF folders zero-copy and groups multi-shard models cleanly.
pub fn scan_gguf_models(model_dirs: &[String], sidecar_dirs: &[String]) -> Vec<GgufModelEntry> {
    let mut sidecar_names = Vec::new();
    for dir in model_dirs.iter().chain(sidecar_dirs.iter()) {
        let p = Path::new(dir);
        if !p.is_dir() {
            continue;
        }
        for entry in WalkDir::new(p).max_depth(3).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy();
            if fname.to_ascii_lowercase().ends_with(".gguf") && is_sidecar_filename(&fname) {
                sidecar_names.push(fname.to_ascii_lowercase());
            }
        }
    }

    struct Group {
        primary_path: PathBuf,
        dir: String,
        name: String,
        shards: usize,
        total_bytes: u64,
    }

    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for dir in model_dirs {
        let p = Path::new(dir);
        if !p.is_dir() {
            continue;
        }
        for entry in WalkDir::new(p).max_depth(3).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_string();
            if !fname.to_ascii_lowercase().ends_with(".gguf") || is_sidecar_filename(&fname) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let (base, shard_info) = split_shard_key(&fname);
            let parent = entry
                .path()
                .parent()
                .map(|d| d.to_string_lossy().to_string())
                .unwrap_or_default();
            let key = format!("{}::{}", parent.to_ascii_lowercase(), base.to_ascii_lowercase());
            let entry_grp = groups.entry(key).or_insert_with(|| Group {
                primary_path: entry.path().to_path_buf(),
                dir: parent.clone(),
                name: base.clone(),
                shards: 0,
                total_bytes: 0,
            });
            entry_grp.total_bytes = entry_grp.total_bytes.saturating_add(meta.len());
            entry_grp.shards = entry_grp.shards.saturating_add(1);
            if let Some((idx, _)) = shard_info
                && idx == 1
            {
                entry_grp.primary_path = entry.path().to_path_buf();
            }
        }
    }

    let mut out: Vec<GgufModelEntry> = groups
        .into_values()
        .map(|g| {
            let low_name = g.name.to_ascii_lowercase();
            let has_mmproj = sidecar_names.iter().any(|s| {
                s.contains("mmproj")
                    && (low_name.split('-').next().is_some_and(|tok| tok.len() >= 4 && s.contains(tok)))
            });
            let has_mtp = sidecar_names.iter().any(|s| {
                s.contains("mtp")
                    && (low_name.split('-').next().is_some_and(|tok| tok.len() >= 4 && s.contains(tok)))
            });
            let (quant, tier, tc) = classify_quant(&g.name);
            let size_gb = ((g.total_bytes as f64 / 1_073_741_824.0) * 100.0).round() / 100.0;
            GgufModelEntry {
                id: g.name.clone(),
                name: g.name,
                primary_path: g.primary_path.to_string_lossy().to_string(),
                dir: g.dir,
                shards: g.shards,
                total_bytes: g.total_bytes,
                size_gb,
                quant,
                quant_tier: tier.to_string(),
                tool_calling: tc.to_string(),
                has_mmproj,
                has_mtp_sidecar: has_mtp,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

#[derive(Deserialize)]
struct RawDatasetMeta {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    target_arch: String,
    #[serde(default)]
    lora_type: String,
    #[serde(default)]
    caption_mode: String,
    #[serde(default)]
    trigger_word: String,
    #[serde(default)]
    items: Vec<serde_json::Value>,
    #[serde(default)]
    compiled: serde_json::Value,
}

/// Scans an existing LoRA Datasets directory (e.g. from LM-Runner) zero-copy.
pub fn scan_datasets(datasets_dir: &str) -> Vec<DatasetSummary> {
    if datasets_dir.trim().is_empty() {
        return Vec::new();
    }
    let root = Path::new(datasets_dir);
    if !root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let d = entry.path();
        if !d.is_dir() {
            continue;
        }
        let mp = d.join("dataset.json");
        if !mp.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&mp) else {
            continue;
        };
        let Ok(m) = serde_json::from_str::<RawDatasetMeta>(&raw) else {
            continue;
        };
        let approved = m
            .items
            .iter()
            .filter(|it| it.get("approved").and_then(|v| v.as_bool()).unwrap_or(true))
            .count();
        let captioned = m
            .items
            .iter()
            .filter(|it| {
                it.get("caption")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
            })
            .count();
        let bundle = d.join("compiled").join("bundle.zip");
        let compiled = bundle.is_file()
            || m.compiled
                .get("bundle_zip")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
        out.push(DatasetSummary {
            id: if m.id.is_empty() {
                d.file_name().unwrap_or_default().to_string_lossy().to_string()
            } else {
                m.id
            },
            name: m.name,
            target_arch: m.target_arch,
            lora_type: m.lora_type,
            caption_mode: m.caption_mode,
            trigger_word: m.trigger_word,
            image_count: m.items.len(),
            approved_count: approved,
            captioned_count: captioned,
            compiled,
            bundle_path: if bundle.is_file() {
                Some(bundle.to_string_lossy().to_string())
            } else {
                None
            },
        });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_multishard_gguf_and_ignores_sidecars() {
        let tmp = std::env::temp_dir().join(format!("hrpc_lmrunner_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let models = tmp.join("halobox/models");
        let mtp = tmp.join("halobox/mtp");
        let runners = tmp.join("runners");
        fs::create_dir_all(&models).unwrap();
        fs::create_dir_all(&mtp).unwrap();
        fs::create_dir_all(&runners).unwrap();

        fs::write(models.join("Qwen3.8-Flash-Next-UD-Q4_K_XL-00001-of-00002.gguf"), vec![0u8; 64]).unwrap();
        fs::write(models.join("Qwen3.8-Flash-Next-UD-Q4_K_XL-00002-of-00002.gguf"), vec![0u8; 64]).unwrap();
        fs::write(models.join("Demo-Model-Q4_K_M.gguf"), vec![0u8; 32]).unwrap();
        fs::write(mtp.join("mtp-Qwen3.8-Flash-Next-Q4_0.gguf"), vec![0u8; 16]).unwrap();
        fs::write(mtp.join("Qwen4-35B-A3B-DFlash2-Q4_K_M.gguf"), vec![0u8; 16]).unwrap();
        fs::write(models.join("Qwen3.6-35B-A3B-DFlash2-Q8_0.gguf"), vec![0u8; 16]).unwrap();
        fs::write(
            runners.join("halobox.json"),
            r#"{"id":"halobox","name":"halo-box","port":8083,"health_path":"/health","api_prefix":"/v1","capabilities":["openai"],"models_dir":"halobox/models"}"#,
        )
        .unwrap();

        let mut cfg = LmRunnerConfig::default();
        let rep = slot_in(&mut cfg, &tmp).unwrap();
        assert_eq!(rep.runners_found, 1);
        assert_eq!(rep.models_found, 2);

        let list = scan_gguf_models(&cfg.model_dirs, &cfg.sidecar_dirs);
        let flash = list.iter().find(|m| m.name.contains("Flash-Next")).unwrap();
        assert_eq!(flash.shards, 2);
        assert_eq!(flash.total_bytes, 128);
        assert_eq!(flash.quant, "UD-Q4_K_XL");
        assert_eq!(flash.quant_tier, "great");
        assert!(flash.has_mtp_sidecar);
        assert!(flash.primary_path.ends_with("00001-of-00002.gguf"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
