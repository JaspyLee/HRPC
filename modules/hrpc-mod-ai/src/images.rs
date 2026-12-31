//! Outputs image gallery, fast pure-Rust PNG ComfyUI metadata parser,
//! model-tag cross-linking, and image organization (stars, tags, move, delete).

use crate::models::{self, LocalModelItem};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp"];
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_TEXT_CHUNK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ImageMetaRecord {
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsedModelTag {
    pub raw_name: String,
    pub display_name: String,
    pub role: String,
    pub strength: Option<f32>,
    pub local_rel_path: Option<String>,
    pub model_id: Option<u64>,
    pub found_locally: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ComfySettingsSummary {
    pub denoise: Option<f64>,
    pub clip_skip: Option<i64>,
    pub guidance: Option<f64>,
    pub shift: Option<f64>,
    pub latent_width: Option<u64>,
    pub latent_height: Option<u64>,
    pub batch_size: Option<u64>,
    pub upscaler: Option<String>,
    pub scale_by: Option<f64>,
    pub upscale_method: Option<String>,
    pub sampler_passes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WiringCategoryCount {
    pub category: String,
    pub count: usize,
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WiringLayoutSummary {
    pub family: String,
    pub subfamilies: Vec<String>,
    pub node_count: usize,
    pub link_count: usize,
    pub sampler_passes: usize,
    pub categories: Vec<WiringCategoryCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageItem {
    pub rel_path: String,
    pub folder: String,
    pub filename: String,
    pub size_bytes: u64,
    pub modified_epoch_s: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub image_url: String,
    pub models: Vec<UsedModelTag>,
    pub positive_prompt: String,
    pub negative_prompt: String,
    pub seed: Option<u64>,
    pub steps: Option<u64>,
    pub cfg: Option<f64>,
    pub sampler: Option<String>,
    pub scheduler: Option<String>,
    pub has_workflow: bool,
    pub starred: bool,
    pub user_tags: Vec<String>,
    #[serde(default)]
    pub comfy_settings: ComfySettingsSummary,
    #[serde(default)]
    pub wiring_layout: Option<WiringLayoutSummary>,
    #[serde(default)]
    pub wiring_family: String,
    #[serde(default)]
    pub wiring_subfamilies: Vec<String>,
}

fn meta_store_path() -> PathBuf {
    hrpc_hal::config_dir().join("ai_image_tags.json")
}

pub fn load_image_meta_map() -> BTreeMap<String, ImageMetaRecord> {
    fs::read_to_string(meta_store_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, ImageMetaRecord>>(&raw).ok())
        .unwrap_or_default()
}

fn save_image_meta_map(map: &BTreeMap<String, ImageMetaRecord>) -> Result<(), String> {
    let p = meta_store_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir config: {e}"))?;
    }
    let body = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    fs::write(&p, body).map_err(|e| format!("write image tags: {e}"))
}

pub fn set_image_meta(
    rel_path: &str,
    starred: Option<bool>,
    tags: Option<Vec<String>>,
) -> Result<ImageMetaRecord, String> {
    let key = rel_path.replace('\\', "/").trim_matches('/').to_string();
    if key.is_empty() {
        return Err("empty rel_path".into());
    }
    let mut map = load_image_meta_map();
    let rec = map.entry(key.clone()).or_default();
    if let Some(s) = starred {
        rec.starred = s;
    }
    if let Some(t) = tags {
        let mut clean = Vec::new();
        let mut seen = BTreeSet::new();
        for item in t {
            let trimmed = item.trim().to_string();
            if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
                clean.push(trimmed);
            }
        }
        rec.tags = clean;
    }
    let out = rec.clone();
    if !out.starred && out.tags.is_empty() {
        map.remove(&key);
    }
    save_image_meta_map(&map)?;
    Ok(out)
}

/// Fast pure-Rust PNG scanner: reads `IHDR`, `tEXt`, and uncompressed `iTXt` chunks
/// while seeking directly past `IDAT` pixel payloads.
pub fn read_png_info(path: &Path) -> (Option<(u32, u32)>, HashMap<String, String>) {
    let mut texts = HashMap::new();
    let Ok(mut f) = File::open(path) else {
        return (None, texts);
    };
    let mut sig = [0u8; 8];
    if f.read_exact(&mut sig).is_err() || &sig != PNG_MAGIC {
        return (None, texts);
    }

    let mut dims = None;
    let mut hdr = [0u8; 8];
    while f.read_exact(&mut hdr).is_ok() {
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let ctype = [hdr[4], hdr[5], hdr[6], hdr[7]];

        if &ctype == b"IEND" {
            break;
        }
        if &ctype == b"IHDR" && len >= 8 && len <= 1024 {
            let mut buf = vec![0u8; len];
            if f.read_exact(&mut buf).is_err() {
                break;
            }
            let w = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let h = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
            dims = Some((w, h));
            if f.seek(SeekFrom::Current(4)).is_err() {
                break;
            }
            continue;
        }

        if (&ctype == b"tEXt" || &ctype == b"iTXt") && len <= MAX_TEXT_CHUNK_BYTES {
            let mut buf = vec![0u8; len];
            if f.read_exact(&mut buf).is_err() {
                break;
            }
            if f.seek(SeekFrom::Current(4)).is_err() {
                break;
            }
            if &ctype == b"tEXt" {
                if let Some(nul) = buf.iter().position(|&b| b == 0) {
                    let key = String::from_utf8_lossy(&buf[..nul]).to_string();
                    let val = String::from_utf8_lossy(&buf[nul + 1..]).to_string();
                    texts.insert(key, val);
                }
            } else if let Some(nul1) = buf.iter().position(|&b| b == 0) {
                let key = String::from_utf8_lossy(&buf[..nul1]).to_string();
                if nul1 + 3 <= buf.len() {
                    let comp_flag = buf[nul1 + 1];
                    if comp_flag == 0 {
                        let rest = &buf[nul1 + 3..];
                        if let Some(nul2) = rest.iter().position(|&b| b == 0) {
                            let rest2 = &rest[nul2 + 1..];
                            if let Some(nul3) = rest2.iter().position(|&b| b == 0) {
                                let val = String::from_utf8_lossy(&rest2[nul3 + 1..]).to_string();
                                texts.insert(key, val);
                            }
                        }
                    }
                }
            }
            continue;
        }

        if f.seek(SeekFrom::Current(len as i64 + 4)).is_err() {
            break;
        }
    }

    (dims, texts)
}

#[derive(Default)]
struct ParsedMeta {
    models: Vec<(String, String, Option<f32>)>,
    positive_prompt: String,
    negative_prompt: String,
    seed: Option<u64>,
    steps: Option<u64>,
    cfg: Option<f64>,
    sampler: Option<String>,
    scheduler: Option<String>,
    settings: ComfySettingsSummary,
}

fn push_unique_model(
    out: &mut Vec<(String, String, Option<f32>)>,
    role: &str,
    raw_name: &str,
    strength: Option<f32>,
) {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return;
    }
    if out
        .iter()
        .any(|(r, n, _)| r == role && n.eq_ignore_ascii_case(trimmed))
    {
        return;
    }
    out.push((role.to_string(), trimmed.to_string(), strength));
}

fn looks_like_model_file(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.ends_with(".safetensors") || lower.ends_with(".ckpt") || lower.ends_with(".pt")
}

fn extract_from_prompt_json(prompt: &Value, parsed: &mut ParsedMeta) {
    let Some(nodes) = prompt.as_object() else {
        return;
    };
    let mut text_candidates: Vec<(String, String)> = Vec::new();
    let mut keys: Vec<&String> = nodes.keys().collect();
    keys.sort_by_key(|k| k.parse::<u64>().unwrap_or(u64::MAX));

    for k in keys {
        let Some(node) = nodes.get(k) else {
            continue;
        };
        let class_type = node
            .get("class_type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let Some(inputs) = node.get("inputs").and_then(|v| v.as_object()) else {
            continue;
        };

        for (ikey, ival) in inputs {
            let ilow = ikey.to_ascii_lowercase();
            if let Some(s) = ival.as_str() {
                if ilow == "ckpt_name" || ilow == "unet_name" || ilow == "diffusion_model" {
                    push_unique_model(&mut parsed.models, "checkpoint", s, None);
                } else if ilow == "lora_name" || ilow.starts_with("lora_name_") {
                    let suffix = ilow.strip_prefix("lora_name").unwrap_or("");
                    let strength = inputs
                        .get(&format!("strength_model{suffix}"))
                        .or_else(|| inputs.get("strength_model"))
                        .or_else(|| inputs.get(&format!("strength{suffix}")))
                        .or_else(|| inputs.get("strength"))
                        .and_then(|v| v.as_f64())
                        .map(|f| f as f32);
                    push_unique_model(&mut parsed.models, "lora", s, strength);
                } else if ilow == "vae_name" {
                    push_unique_model(&mut parsed.models, "vae", s, None);
                } else if ilow == "clip_name" || ilow.starts_with("clip_name") {
                    push_unique_model(&mut parsed.models, "clip", s, None);
                } else if ilow == "control_net_name" {
                    push_unique_model(&mut parsed.models, "controlnet", s, None);
                } else if ilow == "model_name"
                    && (class_type.contains("upscale") || class_type.contains("esrgan"))
                {
                    push_unique_model(&mut parsed.models, "upscaler", s, None);
                } else if (class_type.contains("cliptextencode")
                    || class_type.contains("primitivestring")
                    || ilow == "text"
                    || ilow == "positive"
                    || ilow == "negative")
                    && !s.trim().is_empty()
                {
                    text_candidates.push((ilow, s.trim().to_string()));
                }
            } else if let Some(obj) = ival.as_object() {
                // rgthree Power Lora Loader format: { "on": true, "lora": "...", "strength": 0.8 }
                let is_on = obj.get("on").and_then(|v| v.as_bool()).unwrap_or(true);
                if is_on
                    && let Some(lora_str) = obj.get("lora").and_then(|v| v.as_str())
                {
                    let strength = obj
                        .get("strength")
                        .and_then(|v| v.as_f64())
                        .map(|f| f as f32);
                    push_unique_model(&mut parsed.models, "lora", lora_str, strength);
                }
            }
        }

        if parsed.steps.is_none()
            && let Some(st) = inputs.get("steps").and_then(|v| v.as_u64())
        {
            parsed.steps = Some(st);
        }
        if parsed.cfg.is_none()
            && let Some(cfg) = inputs.get("cfg").and_then(|v| v.as_f64())
        {
            parsed.cfg = Some(cfg);
        }
        if parsed.sampler.is_none()
            && let Some(smp) = inputs.get("sampler_name").and_then(|v| v.as_str())
        {
            parsed.sampler = Some(smp.to_string());
        }
        if parsed.scheduler.is_none()
            && let Some(sch) = inputs.get("scheduler").and_then(|v| v.as_str())
        {
            parsed.scheduler = Some(sch.to_string());
        }
        if parsed.seed.is_none()
            && let Some(sd) = inputs
                .get("seed")
                .or_else(|| inputs.get("noise_seed"))
                .and_then(|v| v.as_u64())
        {
            parsed.seed = Some(sd);
        }
        if parsed.settings.denoise.is_none()
            && let Some(dn) = inputs.get("denoise").and_then(|v| v.as_f64())
        {
            parsed.settings.denoise = Some(dn);
        }
        if parsed.settings.clip_skip.is_none()
            && let Some(cs) = inputs.get("stop_at_clip_layer").and_then(|v| v.as_i64())
        {
            parsed.settings.clip_skip = Some(cs);
        }
        if parsed.settings.guidance.is_none()
            && (class_type.contains("fluxguidance") || inputs.contains_key("guidance"))
            && let Some(g) = inputs.get("guidance").and_then(|v| v.as_f64())
        {
            parsed.settings.guidance = Some(g);
        }
        if parsed.settings.shift.is_none()
            && (class_type.contains("modelsampling") || class_type.contains("auraflow"))
            && let Some(sh) = inputs.get("shift").and_then(|v| v.as_f64())
        {
            parsed.settings.shift = Some(sh);
        }
        if class_type.contains("emptylatent") || class_type.contains("emptysd3latent") || class_type.contains("emptyflux") {
            if parsed.settings.latent_width.is_none() {
                parsed.settings.latent_width = inputs.get("width").and_then(|v| v.as_u64());
            }
            if parsed.settings.latent_height.is_none() {
                parsed.settings.latent_height = inputs.get("height").and_then(|v| v.as_u64());
            }
            if parsed.settings.batch_size.is_none() {
                parsed.settings.batch_size = inputs.get("batch_size").and_then(|v| v.as_u64());
            }
        }
        if (class_type.contains("upscale") || class_type.contains("imagescaleby"))
            && parsed.settings.scale_by.is_none()
            && let Some(sb) = inputs.get("scale_by").or_else(|| inputs.get("upscale_by")).and_then(|v| v.as_f64())
        {
            parsed.settings.scale_by = Some(sb);
        }
        if (class_type.contains("upscale") || class_type.contains("imagescale"))
            && parsed.settings.upscale_method.is_none()
            && let Some(um) = inputs.get("upscale_method").and_then(|v| v.as_str())
        {
            parsed.settings.upscale_method = Some(um.to_string());
        }
        if (class_type.contains("upscalemodelloader") || class_type.contains("esrgan"))
            && parsed.settings.upscaler.is_none()
            && let Some(mn) = inputs.get("model_name").and_then(|v| v.as_str())
        {
            parsed.settings.upscaler = Some(mn.to_string());
        }
        if matches!(
            class_type.as_str(),
            "ksampler"
                | "ksampleradvanced"
                | "samplercustom"
                | "samplercustomadvanced"
                | "facedetailer"
                | "detailerforeach"
                | "detailerforeachdebug"
                | "ultimatesdupscale"
                | "ultimatesdupscaleno_upscale"
        ) {
            parsed.settings.sampler_passes += 1;
        }
    }

    for (key, txt) in text_candidates {
        let low = txt.to_ascii_lowercase();
        let looks_neg = key == "negative"
            || low.contains("worst quality")
            || low.contains("lowres")
            || low.contains("bad anatomy");
        if looks_neg && parsed.negative_prompt.is_empty() {
            parsed.negative_prompt = txt;
        } else if parsed.positive_prompt.is_empty() {
            parsed.positive_prompt = txt;
        } else if parsed.negative_prompt.is_empty() {
            parsed.negative_prompt = txt;
        }
    }
}

fn extract_from_workflow_json(workflow: &Value, parsed: &mut ParsedMeta) {
    let Some(nodes) = workflow.get("nodes").and_then(|v| v.as_array()) else {
        return;
    };
    for node in nodes {
        let ntype = node
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let Some(widgets) = node.get("widgets_values").and_then(|v| v.as_array()) else {
            continue;
        };
        for w in widgets {
            if let Some(s) = w.as_str()
                && looks_like_model_file(s)
            {
                let role = if ntype.contains("lora") {
                    "lora"
                } else if ntype.contains("vae") {
                    "vae"
                } else if ntype.contains("upscale") {
                    "upscaler"
                } else if ntype.contains("control") {
                    "controlnet"
                } else {
                    "checkpoint"
                };
                push_unique_model(&mut parsed.models, role, s, None);
            } else if let Some(obj) = w.as_object()
                && obj.get("on").and_then(|v| v.as_bool()).unwrap_or(false)
                && let Some(lora_s) = obj.get("lora").and_then(|v| v.as_str())
            {
                let strength = obj
                    .get("strength")
                    .and_then(|v| v.as_f64())
                    .map(|f| f as f32);
                push_unique_model(&mut parsed.models, "lora", lora_s, strength);
            }
        }
    }
}

fn match_local_model<'a>(raw_name: &str, catalog: &'a [LocalModelItem]) -> Option<&'a LocalModelItem> {
    let clean = raw_name.replace('\\', "/");
    let base = clean.rsplit('/').next().unwrap_or(&clean).to_ascii_lowercase();
    let stem = Path::new(&base)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&base)
        .to_ascii_lowercase();

    catalog.iter().find(|m| {
        let m_base = m.name.to_ascii_lowercase();
        let m_stem = Path::new(&m.name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&m.name)
            .to_ascii_lowercase();
        m_base == base || m_stem == stem
    })
}

fn classify_node_category(class_type: &str) -> &'static str {
    let ct = class_type.to_ascii_lowercase();
    if ct.contains("video") || ct.contains("wan") || ct.contains("ltxv") || ct.contains("audio") || ct.contains("vhs_") || ct.contains("hunyuan") {
        "Video & Audio"
    } else if ct.contains("detailer") || ct.contains("upscale") || ct.contains("esrgan") || ct.contains("seethrough") {
        "Detailers & Upscale"
    } else if ct.contains("controlnet") || ct.contains("ipadapter") || ct.contains("fluxguidance") || ct.contains("attention") || ct.contains("freeu") || ct.contains("pag") || ct.contains("regional") {
        "ControlNet & Guidance"
    } else if ct.contains("ksampler") || ct.contains("samplercustom") || ct.contains("samplerselect") || ct.contains("scheduler") || ct.contains("guider") || ct.contains("noise") {
        "Sampling"
    } else if ct.contains("cliptext") || ct.contains("conditioning") || ct.contains("wildcard") || ct.contains("prompt") {
        "Conditioning"
    } else if ct.contains("loader") || ct.contains("load") || ct.contains("gguf") || ct.contains("clipsetlastlayer") || ct.contains("modelsampling") {
        "Loaders"
    } else if ct.contains("latent") || ct.contains("vae") || ct.contains("image") && (ct.contains("scale") || ct.contains("crop") || ct.contains("composite") || ct.contains("mask")) {
        "Latent & Image"
    } else if ct.contains("save") || ct.contains("preview") || ct.contains("post") || ct.contains("color") || ct.contains("blend") || ct.contains("grain") {
        "Post & Save"
    } else {
        "Utility"
    }
}

fn analyze_wiring_layout(
    prompt: Option<&Value>,
    workflow: Option<&Value>,
    parsed: &ParsedMeta,
) -> Option<WiringLayoutSummary> {
    let mut node_types: Vec<String> = Vec::new();
    let mut link_count = 0usize;

    if let Some(nodes) = prompt.and_then(|v| v.as_object()) {
        for node in nodes.values() {
            if let Some(ct) = node.get("class_type").and_then(|v| v.as_str()) {
                node_types.push(ct.to_string());
            }
            if let Some(inputs) = node.get("inputs").and_then(|v| v.as_object()) {
                for iv in inputs.values() {
                    if let Some(arr) = iv.as_array()
                        && arr.len() == 2
                        && arr[0].is_string()
                        && arr[1].is_u64()
                    {
                        link_count += 1;
                    }
                }
            }
        }
    }
    if node_types.is_empty()
        && let Some(nodes) = workflow.and_then(|v| v.get("nodes")).and_then(|v| v.as_array())
    {
        for node in nodes {
            if let Some(ct) = node.get("type").and_then(|v| v.as_str()) {
                node_types.push(ct.to_string());
            }
        }
    }
    if link_count == 0
        && let Some(links) = workflow.and_then(|v| v.get("links")).and_then(|v| v.as_array())
    {
        link_count = links.len();
    }
    if node_types.is_empty() {
        return None;
    }

    let joined = node_types.join(" ").to_ascii_lowercase();
    let lora_count = parsed.models.iter().filter(|m| m.0 == "lora").count();
    let has_video = joined.contains("video") || joined.contains("vhs_") || joined.contains("wan") || joined.contains("ltxv") || joined.contains("svd");
    let has_inpaint = joined.contains("inpaint") || joined.contains("setlatentnoisemask") || joined.contains("outpaint") || joined.contains("cropandstitch");
    let has_controlnet = joined.contains("controlnet");
    let has_ipadapter = joined.contains("ipadapter");
    let has_detailer = joined.contains("facedetailer") || joined.contains("detailerforeach") || joined.contains("samloader") || joined.contains("ultralytics");
    let has_upscale_model = joined.contains("upscalemodelloader") || joined.contains("esrgan") || joined.contains("imageupscalewithmodel") || joined.contains("ultimatesdupscale");
    let has_latent_upscale = joined.contains("latentupscale");
    let has_img2img = joined.contains("vaeencode") && !joined.contains("emptylatent") && !joined.contains("emptysd3latent") && !joined.contains("emptyflux");
    let has_audio_3d = joined.contains("audio") || joined.contains("hunyuan3d") || joined.contains("trellis") || joined.contains("mesh");
    let has_tiled = joined.contains("tiled") || joined.contains("tile");
    let has_regional = joined.contains("regional") || joined.contains("condsetmask") || joined.contains("couple");
    let has_flux_guidance = joined.contains("fluxguidance") || parsed.settings.guidance.is_some();
    let has_shift = joined.contains("modelsamplingauraflow") || joined.contains("modelsamplingsd3") || parsed.settings.shift.is_some();
    let has_gguf = joined.contains("gguf");
    let has_wildcard = joined.contains("wildcard") || joined.contains("dynamicprompt");
    let has_seg = joined.contains("segment") || joined.contains("sam2") || joined.contains("samloader") || joined.contains("mask");
    let has_freeu_pag = joined.contains("freeu") || joined.contains("perturbedattention") || joined.contains("sag");
    let has_post = joined.contains("color") || joined.contains("sharpen") || joined.contains("grain") || joined.contains("lut");
    let has_sdxl_ill = joined.contains("sdxl") || parsed.models.iter().any(|m| {
        let low = m.1.to_ascii_lowercase();
        low.contains("illustrious") || low.contains("noob") || low.contains("pony") || low.contains("sdxl")
    });

    let family = if has_video {
        "Video Generation"
    } else if has_audio_3d {
        "Audio / 3D / Multimodal"
    } else if has_inpaint {
        "Inpainting / Outpainting"
    } else if has_controlnet {
        "ControlNet / Guided"
    } else if has_img2img {
        "Image-to-Image / Edit"
    } else if has_upscale_model && parsed.settings.sampler_passes == 0 {
        "Upscale / Restoration"
    } else {
        "Text-to-Image"
    }
    .to_string();

    let mut subfamilies = Vec::new();
    let mut push_sf = |cond: bool, label: &str| {
        if cond && !subfamilies.iter().any(|s: &String| s == label) {
            subfamilies.push(label.to_string());
        }
    };
    push_sf(parsed.settings.sampler_passes >= 2 || has_latent_upscale, "Hires Fix / Multi-Pass");
    push_sf(has_detailer, "FaceDetailer / Impact Pack");
    push_sf(has_controlnet, "ControlNet");
    push_sf(has_ipadapter, "IP-Adapter");
    push_sf(has_regional, "Regional / Attention");
    push_sf(has_tiled, "Tiled VAE / Diffusion");
    push_sf(has_upscale_model, "Model Upscaler");
    push_sf(has_latent_upscale, "Latent Upscale");
    push_sf(has_flux_guidance, "Flux / Guidance");
    push_sf(has_shift, "AuraFlow / SD3 Shift");
    push_sf(has_sdxl_ill, "SDXL / Illustrious");
    push_sf(has_video, "Wan / Video");
    push_sf(has_gguf, "GGUF / Quantized");
    push_sf(parsed.settings.clip_skip.is_some(), "CLIP Skip");
    push_sf(has_freeu_pag, "FreeU / PAG / SAG");
    push_sf(lora_count >= 2, "Multi-LoRA Stack");
    push_sf(has_wildcard, "Wildcards / Dynamic");
    push_sf(has_seg, "Masking / Segmentation");
    push_sf(has_post, "Post-Processing");

    let mut cat_map: BTreeMap<&'static str, BTreeSet<String>> = BTreeMap::new();
    let mut cat_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for nt in &node_types {
        let cat = classify_node_category(nt);
        *cat_counts.entry(cat).or_insert(0) += 1;
        cat_map.entry(cat).or_default().insert(nt.clone());
    }
    let mut categories: Vec<WiringCategoryCount> = cat_counts
        .into_iter()
        .map(|(cat, count)| WiringCategoryCount {
            category: cat.to_string(),
            count,
            nodes: cat_map
                .remove(cat)
                .map(|s| s.into_iter().take(12).collect())
                .unwrap_or_default(),
        })
        .collect();
    categories.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.category.cmp(&b.category)));

    Some(WiringLayoutSummary {
        family,
        subfamilies,
        node_count: node_types.len(),
        link_count,
        sampler_passes: parsed.settings.sampler_passes,
        categories,
    })
}

pub(crate) fn analyze_comfy_graph(
    prompt: Option<&Value>,
    workflow: Option<&Value>,
) -> (ComfySettingsSummary, Option<WiringLayoutSummary>) {
    let mut parsed = ParsedMeta::default();
    if let Some(p) = prompt {
        extract_from_prompt_json(p, &mut parsed);
    }
    if let Some(w) = workflow {
        extract_from_workflow_json(w, &mut parsed);
    }
    let wiring = analyze_wiring_layout(prompt, workflow, &parsed);
    (parsed.settings, wiring)
}

fn build_image_item(
    images_root: &Path,
    path: &Path,
    catalog: &[LocalModelItem],
    meta_map: &BTreeMap<String, ImageMetaRecord>,
) -> Option<ImageItem> {
    let rel = path.strip_prefix(images_root).ok()?;
    let rel_posix = rel.to_string_lossy().replace('\\', "/");
    let folder = rel_posix
        .rsplit_once('/')
        .map(|(f, _)| f.to_string())
        .unwrap_or_default();
    let filename = path.file_name()?.to_string_lossy().to_string();
    let fmeta = fs::metadata(path).ok();
    let size_bytes = fmeta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified_epoch_s = fmeta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let (dims, texts) = if ext == "png" {
        read_png_info(path)
    } else {
        (None, HashMap::new())
    };

    let mut parsed = ParsedMeta::default();
    let has_workflow = texts.contains_key("prompt") || texts.contains_key("workflow");
    let prompt_val = texts
        .get("prompt")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let workflow_val = texts
        .get("workflow")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    if let Some(ref v) = prompt_val {
        extract_from_prompt_json(v, &mut parsed);
    }
    if parsed.models.is_empty()
        && let Some(ref v) = workflow_val
    {
        extract_from_workflow_json(v, &mut parsed);
    }
    let wiring_layout = analyze_wiring_layout(prompt_val.as_ref(), workflow_val.as_ref(), &parsed);
    let wiring_family = wiring_layout
        .as_ref()
        .map(|w| w.family.clone())
        .unwrap_or_default();
    let wiring_subfamilies = wiring_layout
        .as_ref()
        .map(|w| w.subfamilies.clone())
        .unwrap_or_default();

    let models = parsed
        .models
        .into_iter()
        .map(|(role, raw_name, strength)| {
            let local = match_local_model(&raw_name, catalog);
            let fallback_disp = Path::new(&raw_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&raw_name)
                .to_string();
            UsedModelTag {
                raw_name,
                display_name: local
                    .map(|m| m.display_name.clone())
                    .unwrap_or(fallback_disp),
                role,
                strength,
                local_rel_path: local.map(|m| m.rel_path.clone()),
                model_id: local.and_then(|m| m.model_id),
                found_locally: local.is_some(),
            }
        })
        .collect();

    let rec = meta_map.get(&rel_posix);
    Some(ImageItem {
        image_url: format!("/hrpc/v1/ai/image?path={}", models::encode_url_path(&rel_posix)),
        rel_path: rel_posix,
        folder,
        filename,
        size_bytes,
        modified_epoch_s,
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
        models,
        positive_prompt: parsed.positive_prompt,
        negative_prompt: parsed.negative_prompt,
        seed: parsed.seed,
        steps: parsed.steps,
        cfg: parsed.cfg,
        sampler: parsed.sampler,
        scheduler: parsed.scheduler,
        has_workflow,
        starred: rec.map(|r| r.starred).unwrap_or(false),
        user_tags: rec.map(|r| r.tags.clone()).unwrap_or_default(),
        comfy_settings: parsed.settings,
        wiring_layout,
        wiring_family,
        wiring_subfamilies,
    })
}

pub fn list_image_folders(images_dir: &str) -> Vec<String> {
    if images_dir.is_empty() {
        return Vec::new();
    }
    let root = Path::new(images_dir);
    if !root.exists() {
        return Vec::new();
    }
    let mut folders = BTreeSet::new();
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
            folders.insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    folders.into_iter().collect()
}

#[allow(clippy::too_many_arguments)]
pub fn list_images(
    images_dir: &str,
    models_dir: &str,
    folder: Option<&str>,
    query: Option<&str>,
    model_tag: Option<&str>,
    starred_only: bool,
    sort: Option<&str>,
    limit: usize,
    offset: usize,
) -> (usize, Vec<ImageItem>) {
    if images_dir.is_empty() {
        return (0, Vec::new());
    }
    let root = Path::new(images_dir);
    if !root.exists() {
        return (0, Vec::new());
    }

    let catalog = models::list_models(models_dir, None, None, None, None, true, 0);
    let meta_map = load_image_meta_map();

    let folder_f = folder
        .map(|s| s.trim().replace('\\', "/").trim_matches('/').to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let q_f = query
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let tag_f = model_tag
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
        if !IMAGE_EXTS.contains(&ext.as_str()) {
            continue;
        }
        let Some(item) = build_image_item(root, path, &catalog, &meta_map) else {
            continue;
        };
        if starred_only && !item.starred {
            continue;
        }
        if let Some(ref ff) = folder_f
            && item.folder.to_ascii_lowercase() != *ff
        {
            continue;
        }
        if let Some(ref tf) = tag_f {
            let matched = item.models.iter().any(|m| {
                m.raw_name.to_ascii_lowercase().contains(tf)
                    || m.display_name.to_ascii_lowercase().contains(tf)
                    || m.local_rel_path
                        .as_deref()
                        .map(|r| r.to_ascii_lowercase().contains(tf))
                        .unwrap_or(false)
            });
            if !matched {
                continue;
            }
        }
        if let Some(ref q) = q_f {
            let model_hay: String = item
                .models
                .iter()
                .map(|m| format!("{} {}", m.display_name, m.raw_name))
                .collect::<Vec<_>>()
                .join(" ");
            let hay = format!(
                "{} {} {} {} {} {} {}",
                item.rel_path,
                item.positive_prompt,
                item.negative_prompt,
                item.user_tags.join(" "),
                item.wiring_family,
                item.wiring_subfamilies.join(" "),
                model_hay
            )
            .to_ascii_lowercase();
            if !hay.contains(q) {
                continue;
            }
        }
        items.push(item);
    }

    let sort_key = sort.unwrap_or("newest").to_ascii_lowercase();
    items.sort_by(|a, b| match sort_key.as_str() {
        "oldest" => a.modified_epoch_s.cmp(&b.modified_epoch_s),
        "name" => a.filename.to_lowercase().cmp(&b.filename.to_lowercase()),
        "size" => b.size_bytes.cmp(&a.size_bytes),
        _ => b.modified_epoch_s.cmp(&a.modified_epoch_s),
    });

    let total = items.len();
    let start = offset.min(total);
    let end = if limit == 0 {
        total
    } else {
        (start + limit).min(total)
    };
    (total, items[start..end].to_vec())
}

pub fn image_detail(images_dir: &str, models_dir: &str, rel_path: &str) -> Result<Value, String> {
    if images_dir.is_empty() {
        return Err("images_dir not configured".into());
    }
    let root = Path::new(images_dir);
    let target = models::resolve_safe_path(root, rel_path)?;
    let catalog = models::list_models(models_dir, None, None, None, None, true, 0);
    let meta_map = load_image_meta_map();
    let item = build_image_item(root, &target, &catalog, &meta_map)
        .ok_or_else(|| "could not inspect image".to_string())?;
    let (_, texts) = if target
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.eq_ignore_ascii_case("png"))
        .unwrap_or(false)
    {
        read_png_info(&target)
    } else {
        (None, HashMap::new())
    };
    Ok(json!({
        "item": item,
        "prompt_json": texts.get("prompt").cloned(),
        "workflow_json": texts.get("workflow").cloned(),
        "parameters_text": texts.get("parameters").cloned(),
    }))
}

pub fn move_image(images_dir: &str, rel_path: &str, dest_folder: &str) -> Result<String, String> {
    let root = Path::new(images_dir);
    let src = models::resolve_safe_path(root, rel_path)?;
    if dest_folder.contains('\0') || dest_folder.contains(':') || dest_folder.contains("..") {
        return Err("invalid destination folder".into());
    }
    let filename = src
        .file_name()
        .ok_or_else(|| "missing filename".to_string())?
        .to_string_lossy()
        .to_string();
    let dest_dir = root.join(dest_folder.trim_matches(&['/', '\\'][..]));
    fs::create_dir_all(&dest_dir).map_err(|e| format!("mkdir dest: {e}"))?;
    let dest_file = dest_dir.join(&filename);
    fs::rename(&src, &dest_file).map_err(|e| format!("move image: {e}"))?;

    if let (Some(parent), Some(stem)) = (src.parent(), src.file_stem()) {
        let side_json = parent.join(format!("{}.json", stem.to_string_lossy()));
        if side_json.exists() {
            let _ = fs::rename(
                &side_json,
                dest_dir.join(format!("{}.json", stem.to_string_lossy())),
            );
        }
    }

    let new_rel = dest_file
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or(filename);

    // Migrate star/tag metadata to new relative key if present
    let old_key = rel_path.replace('\\', "/").trim_matches('/').to_string();
    let mut map = load_image_meta_map();
    if let Some(rec) = map.remove(&old_key) {
        map.insert(new_rel.clone(), rec);
        let _ = save_image_meta_map(&map);
    }

    Ok(new_rel)
}

pub fn delete_image(images_dir: &str, rel_path: &str, permanent: bool) -> Result<Vec<String>, String> {
    let root = Path::new(images_dir);
    let src = models::resolve_safe_path(root, rel_path)?;
    let mut removed = Vec::new();
    if permanent {
        fs::remove_file(&src).map_err(|e| format!("delete image: {e}"))?;
    } else {
        hrpc_hal::trash_delete(&src).map_err(|e| format!("trash image: {e}"))?;
    }
    removed.push(src.to_string_lossy().to_string());

    if let (Some(parent), Some(stem)) = (src.parent(), src.file_stem()) {
        let side_json = parent.join(format!("{}.json", stem.to_string_lossy()));
        if side_json.exists() {
            let side_ok = if permanent {
                fs::remove_file(&side_json).is_ok()
            } else {
                hrpc_hal::trash_delete(&side_json).is_ok()
            };
            if side_ok {
                removed.push(side_json.to_string_lossy().to_string());
            }
        }
    }

    let key = rel_path.replace('\\', "/").trim_matches('/').to_string();
    let mut map = load_image_meta_map();
    if map.remove(&key).is_some() {
        let _ = save_image_meta_map(&map);
    }

    Ok(removed)
}

pub fn batch_delete_images(images_dir: &str, rel_paths: &[String], permanent: bool) -> Value {
    let mut deleted = 0usize;
    let mut failed = 0usize;
    let mut errors = Vec::new();
    for rel in rel_paths.iter().take(2000) {
        match delete_image(images_dir, rel, permanent) {
            Ok(_) => deleted += 1,
            Err(e) => {
                failed += 1;
                if errors.len() < 20 {
                    errors.push(format!("{rel}: {e}"));
                }
            }
        }
    }
    json!({
        "ok": failed == 0,
        "deleted": deleted,
        "failed": failed,
        "permanent": permanent,
        "errors": errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_png_chunk(buf: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
        buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
        buf.extend_from_slice(ctype);
        buf.extend_from_slice(data);
        buf.extend_from_slice(&[0, 0, 0, 0]);
    }

    #[test]
    fn parses_comfy_png_chunks_and_links_local_models() {
        let base = std::env::temp_dir().join(format!("hrpc_img_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let img_dir = base.join("Images/rog-flow");
        let mdl_dir = base.join("Models/Lora/Flux");
        let cfg_dir = base.join("Cfg");
        fs::create_dir_all(&img_dir).unwrap();
        fs::create_dir_all(&mdl_dir).unwrap();
        fs::create_dir_all(&cfg_dir).unwrap();

        fs::write(mdl_dir.join("HeroStyle.safetensors"), b"mock").unwrap();
        fs::write(
            mdl_dir.join("HeroStyle.cm-info.json"),
            r#"{"ModelId":778899,"ModelName":"Hero Style Flux","BaseModel":"Flux.1 D"}"#,
        )
        .unwrap();

        let prompt_json = json!({
            "1": { "class_type": "CheckpointLoaderSimple", "inputs": { "ckpt_name": "flux1-dev.safetensors" } },
            "2": { "class_type": "LoraLoader", "inputs": { "lora_name": "Flux\\HeroStyle.safetensors", "strength_model": 0.85 } },
            "3": { "class_type": "Power Lora Loader (rgthree)", "inputs": { "lora_1": { "on": true, "lora": "ExtraDetail.safetensors", "strength": 0.45 } } },
            "4": { "class_type": "VAELoader", "inputs": { "vae_name": "ae.safetensors" } },
            "5": { "class_type": "CLIPTextEncode", "inputs": { "text": "cyberpunk fox in neon rain" } },
            "6": { "class_type": "CLIPTextEncode", "inputs": { "text": "worst quality, blurry" } },
            "7": { "class_type": "KSampler", "inputs": { "seed": 424242, "steps": 24, "cfg": 3.5, "sampler_name": "euler", "scheduler": "simple" } }
        });

        let mut png = Vec::new();
        png.extend_from_slice(PNG_MAGIC);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&1024u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&1536u32.to_be_bytes());
        push_png_chunk(&mut png, b"IHDR", &ihdr);
        let mut text = b"prompt\0".to_vec();
        text.extend_from_slice(prompt_json.to_string().as_bytes());
        push_png_chunk(&mut png, b"tEXt", &text);
        push_png_chunk(&mut png, b"IEND", &[]);
        fs::write(img_dir.join("test_gen.png"), &png).unwrap();

        let _cfg_guard = crate::test_env::ConfigDirGuard::new(&cfg_dir);

        let rec = set_image_meta(
            "rog-flow/test_gen.png",
            Some(true),
            Some(vec!["hero".into(), "neon".into(), "HERO".into()]),
        )
        .unwrap();
        assert!(rec.starred);
        assert_eq!(rec.tags, vec!["hero", "neon"]);

        let (total, items) = list_images(
            &base.join("Images").to_string_lossy(),
            &base.join("Models").to_string_lossy(),
            None,
            None,
            None,
            false,
            None,
            50,
            0,
        );
        assert_eq!(total, 1);
        let it = &items[0];
        assert_eq!(it.width, Some(1024));
        assert_eq!(it.height, Some(1536));
        assert_eq!(it.seed, Some(424242));
        assert_eq!(it.steps, Some(24));
        assert_eq!(it.positive_prompt, "cyberpunk fox in neon rain");
        assert_eq!(it.negative_prompt, "worst quality, blurry");
        assert_eq!(it.models.len(), 4);

        let hero = it.models.iter().find(|m| m.role == "lora" && m.found_locally).unwrap();
        assert_eq!(hero.display_name, "Hero Style Flux");
        assert_eq!(hero.model_id, Some(778899));
        assert_eq!(hero.local_rel_path.as_deref(), Some("Lora/Flux/HeroStyle.safetensors"));
        assert!((hero.strength.unwrap() - 0.85).abs() < 0.01);
        assert_eq!(it.wiring_family, "Text-to-Image");
        assert!(it.wiring_subfamilies.iter().any(|s| s == "Multi-LoRA Stack"));
        assert_eq!(it.comfy_settings.sampler_passes, 1);

        let batch = batch_delete_images(
            &base.join("Images").to_string_lossy(),
            &["rog-flow/test_gen.png".into(), "../bad.png".into()],
            true,
        );
        assert_eq!(batch["deleted"], 1);
        assert_eq!(batch["failed"], 1);
        assert_eq!(batch["permanent"], true);

        drop(_cfg_guard);
        let _ = fs::remove_dir_all(&base);
    }
}
