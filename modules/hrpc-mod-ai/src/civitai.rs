//! Clean CivitAI API v1 search, URL resolver (com/red/green), and streaming model downloader.

use crate::models;
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CivitaiFile {
    pub id: u64,
    pub name: String,
    pub size_kb: f64,
    pub download_url: String,
    pub fp: Option<String>,
    pub format: Option<String>,
    pub primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CivitaiPreviewImage {
    pub id: Option<u64>,
    pub url: String,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub nsfw_level: Option<Value>,
    #[serde(default)]
    pub has_meta: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CivitaiVersion {
    pub id: u64,
    pub name: String,
    pub base_model: String,
    pub published_at: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub trained_words: Vec<String>,
    pub files: Vec<CivitaiFile>,
    pub preview_url: Option<String>,
    #[serde(default)]
    pub preview_urls: Vec<String>,
    #[serde(default)]
    pub preview_images: Vec<CivitaiPreviewImage>,
    pub installed: bool,
    #[serde(default)]
    pub availability: String,
    #[serde(default)]
    pub paid_access: bool,
    #[serde(default)]
    pub paid_permanent: bool,
    #[serde(default)]
    pub paid_ends_at: Option<String>,
    #[serde(default)]
    pub buzz_price: Option<u64>,
    #[serde(default)]
    pub access_reason: Option<String>,
    #[serde(default = "default_true")]
    pub downloadable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CivitaiCard {
    pub id: u64,
    pub name: String,
    pub model_type: String,
    pub creator: String,
    pub nsfw: bool,
    pub downloads: u64,
    pub rating: f64,
    #[serde(default)]
    pub thumbs_up: u64,
    pub tags: Vec<String>,
    #[serde(default)]
    pub description: String,
    pub installed: bool,
    pub thumb_url: Option<String>,
    pub versions: Vec<CivitaiVersion>,
    #[serde(default)]
    pub paid_access: bool,
    #[serde(default)]
    pub paid_permanent: bool,
    #[serde(default)]
    pub paid_ends_at: Option<String>,
    #[serde(default)]
    pub has_free_version: bool,
    #[serde(default)]
    pub model_mode: Option<String>,
    #[serde(default)]
    pub card_presentation: String,
    #[serde(default)]
    pub available_base_models: Vec<String>,
    #[serde(default)]
    pub installed_base_models: Vec<String>,
    #[serde(default)]
    pub installed_type_compat: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadJob {
    pub id: String,
    pub filename: String,
    pub dest_folder: String,
    #[serde(default)]
    pub model_name: Option<String>,
    pub model_id: Option<u64>,
    pub version_id: Option<u64>,
    pub status: String,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    #[serde(default)]
    pub bytes_per_sec: u64,
    pub error: Option<String>,
    pub started_at: u64,
    #[serde(default)]
    pub finished_at: Option<u64>,
}

pub type DownloadMap = Arc<Mutex<BTreeMap<String, DownloadJob>>>;
pub type CancelFlagMap = Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>;

pub fn new_download_map() -> DownloadMap {
    Arc::new(Mutex::new(BTreeMap::new()))
}

pub fn new_cancel_map() -> CancelFlagMap {
    Arc::new(Mutex::new(BTreeMap::new()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CivitaiPreset {
    pub name: String,
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub model_type: String,
    #[serde(default)]
    pub base_model: String,
    #[serde(default)]
    pub sort: String,
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub nsfw: bool,
}

fn presets_path() -> std::path::PathBuf {
    hrpc_hal::config_dir().join("civitai_presets.json")
}

pub fn list_presets() -> Vec<CivitaiPreset> {
    fs::read_to_string(presets_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_preset(preset: CivitaiPreset) -> Result<Vec<CivitaiPreset>, String> {
    let name = preset.name.trim();
    if name.is_empty() {
        return Err("preset name cannot be empty".into());
    }
    let mut list = list_presets();
    list.retain(|p| !p.name.eq_ignore_ascii_case(name));
    list.insert(0, preset);
    list.truncate(40);
    let p = presets_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?;
    fs::write(p, body).map_err(|e| e.to_string())?;
    Ok(list)
}

pub fn delete_preset(name: &str) -> Result<Vec<CivitaiPreset>, String> {
    let mut list = list_presets();
    list.retain(|p| !p.name.eq_ignore_ascii_case(name.trim()));
    let p = presets_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?;
    fs::write(p, body).map_err(|e| e.to_string())?;
    Ok(list)
}

fn epoch_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parses a CivitAI URL (`civitai.com`, `civitai.red`, `civitai.green`) or numeric ID into `(model_id, optional version_id)`.
pub fn parse_civitai_input(input: &str) -> Result<(u64, Option<u64>), String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty model URL or ID".into());
    }
    if let Ok(id) = trimmed.parse::<u64>() {
        return Ok((id, None));
    }

    let lower = trimmed.to_ascii_lowercase();
    if !lower.contains("civitai.com")
        && !lower.contains("civitai.red")
        && !lower.contains("civitai.green")
    {
        return Err("URL must be a civitai.com / civitai.red / civitai.green link or numeric ID".into());
    }

    let model_id = trimmed
        .split("/models/")
        .nth(1)
        .and_then(|rest| {
            rest.split(|c: char| !c.is_ascii_digit())
                .find(|s| !s.is_empty())
        })
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| "could not find /models/<id> in CivitAI URL".to_string())?;

    let version_id = trimmed
        .split("modelVersionId=")
        .nth(1)
        .and_then(|rest| {
            rest.split(|c: char| !c.is_ascii_digit())
                .find(|s| !s.is_empty())
        })
        .and_then(|s| s.parse::<u64>().ok());

    Ok((model_id, version_id))
}

fn extract_civitai_image_id(im: &Value, url: &str) -> Option<u64> {
    if let Some(id) = im.get("id").and_then(|v| v.as_u64()) {
        return Some(id);
    }
    let no_frag = url.split('#').next().unwrap_or(url);
    let no_q = no_frag.split('?').next().unwrap_or(no_frag);
    let last = no_q.rsplit('/').next()?;
    let stem = last.split('.').next()?;
    if !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit()) {
        return stem.parse::<u64>().ok();
    }
    None
}

fn is_future_rfc3339(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    chrono::DateTime::parse_from_rfc3339(trimmed)
        .map(|dt| dt.with_timezone(&chrono::Utc) > chrono::Utc::now())
        .unwrap_or(true)
}

fn short_date(s: &str) -> &str {
    let trimmed = s.trim();
    if trimmed.len() >= 10 && trimmed.is_ascii() {
        &trimmed[..10]
    } else {
        trimmed
    }
}

fn parse_version_access(
    item: &Value,
    v: &Value,
    files: &[CivitaiFile],
) -> (String, bool, bool, Option<String>, Option<u64>, Option<String>, bool) {
    let availability = v
        .get("availability")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let mut paid_access = false;
    let mut paid_permanent = false;
    let mut paid_ends_at: Option<String> = None;
    let mut buzz_price: Option<u64> = None;
    let mut access_reason: Option<String> = None;
    let mut downloadable = true;

    // Primary CivitAI API v1 signal: modelVersions[].paidAccess
    if let Some(pa) = v.get("paidAccess") {
        if let Some(b) = pa.as_bool() {
            if b {
                paid_access = true;
            }
        } else if let Some(obj) = pa.as_object() {
            let perm = obj
                .get("permanent")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let ends = obj
                .get("endsAt")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if perm {
                paid_access = true;
                paid_permanent = true;
                paid_ends_at = ends;
            } else if let Some(ref ts) = ends {
                if is_future_rfc3339(ts) {
                    paid_access = true;
                    paid_ends_at = Some(ts.clone());
                }
            }
        }
    }

    // Legacy / secondary availability & Early Access signals
    if availability.eq_ignore_ascii_case("EarlyAccess") {
        paid_access = true;
    } else if availability.eq_ignore_ascii_case("Private")
        || availability.eq_ignore_ascii_case("Unsearchable")
    {
        downloadable = false;
        access_reason = Some(format!("Version is {availability} on CivitAI"));
    }

    if let Some(ea_ends) = v
        .get("earlyAccessEndsAt")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if is_future_rfc3339(ea_ends) {
            paid_access = true;
            if paid_ends_at.is_none() {
                paid_ends_at = Some(ea_ends.to_string());
            }
        }
    }

    if let Some(cfg) = v.get("earlyAccessConfig").and_then(|x| x.as_object()) {
        for k in ["downloadPrice", "price", "buzzPrice"] {
            if let Some(p) = cfg.get(k).and_then(|x| x.as_u64()).filter(|&n| n > 0) {
                buzz_price = Some(p);
                break;
            }
        }
        let charge_dl = cfg
            .get("chargeForDownload")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let ea_future = v
            .get("earlyAccessEndsAt")
            .and_then(|x| x.as_str())
            .map(is_future_rfc3339)
            .unwrap_or(false);
        if charge_dl && (ea_future || paid_ends_at.is_none()) {
            paid_access = true;
        }
    }

    if let Some(fee) = v.get("licensingFee").and_then(|x| x.as_u64()).filter(|&n| n > 0) {
        paid_access = true;
        if buzz_price.is_none() {
            buzz_price = Some(fee);
        }
    }

    if let Some(uc) = v
        .get("usageControl")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if uc.eq_ignore_ascii_case("Generation") || uc.eq_ignore_ascii_case("Internal") {
            downloadable = false;
            access_reason = Some("On-site generation only (not downloadable)".into());
        }
    }

    if let Some(mode) = item
        .get("mode")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if mode.eq_ignore_ascii_case("Archived") || mode.eq_ignore_ascii_case("TakenDown") {
            downloadable = false;
            access_reason = Some(format!("Model {mode} on CivitAI"));
        }
    }

    if downloadable && !files.iter().any(|f| !f.download_url.trim().is_empty()) {
        downloadable = false;
        if access_reason.is_none() {
            access_reason = Some("No downloadable file listed".into());
        }
    }

    if paid_access && downloadable && access_reason.is_none() {
        let price_sfx = buzz_price
            .map(|p| format!(" ({p} Buzz)"))
            .unwrap_or_default();
        let reason = if paid_permanent {
            format!("Requires Buzz purchase on CivitAI{price_sfx}")
        } else if let Some(ref ts) = paid_ends_at {
            format!("Early Access — Buzz required until {}{price_sfx}", short_date(ts))
        } else {
            format!("Early Access / Buzz purchase required{price_sfx}")
        };
        access_reason = Some(reason);
    }

    (
        availability,
        paid_access,
        paid_permanent,
        paid_ends_at,
        buzz_price,
        access_reason,
        downloadable,
    )
}

fn base_models_compatible(a: &str, b: &str, distinct_keys: &[String]) -> bool {
    let ka = models::canonical_base_key(a);
    let kb = models::canonical_base_key(b);
    if ka.is_empty() || kb.is_empty() {
        return false;
    }
    if ka == kb {
        return true;
    }
    let aa = models::norm_arch(a);
    let ab = models::norm_arch(b);
    if aa != "other"
        && aa == ab
        && (ka == aa || kb == ab)
        && distinct_keys
            .iter()
            .filter(|k| models::norm_arch(k) == aa)
            .count()
            <= 1
    {
        return true;
    }
    false
}

fn parse_model_card(
    item: &Value,
    installed: &models::InstalledCivitaiIndex,
    viewed_base_filter: Option<&str>,
) -> Option<CivitaiCard> {
    let id = item.get("id")?.as_u64()?;
    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("Model").to_string();
    let model_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let creator = item
        .pointer("/creator/username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let nsfw = item.get("nsfw").and_then(|v| v.as_bool()).unwrap_or(false);
    let downloads = item
        .pointer("/stats/downloadCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let rating = item
        .pointer("/stats/rating")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let thumbs_up = item
        .pointer("/stats/thumbsUpCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let tags = item
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let description = item
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut versions = Vec::new();
    let mut thumb_url = None;
    if let Some(vers) = item.get("modelVersions").and_then(|v| v.as_array()) {
        for v in vers {
            let vid = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            let vname = v.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let base_model = v
                .get("baseModel")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let published_at = v
                .get("publishedAt")
                .or_else(|| v.get("createdAt"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let ver_description = v
                .get("description")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let trained_words: Vec<String> = v
                .get("trainedWords")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|w| w.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let preview_images: Vec<CivitaiPreviewImage> = v
                .get("images")
                .and_then(|x| x.as_array())
                .map(|imgs| {
                    let mut out: Vec<CivitaiPreviewImage> = Vec::new();
                    for im in imgs {
                        let ty = im.get("type").and_then(|t| t.as_str()).unwrap_or("");
                        let Some(u) = im.get("url").and_then(|u| u.as_str()).map(str::trim) else {
                            continue;
                        };
                        if u.is_empty() {
                            continue;
                        }
                        let ul = u.to_ascii_lowercase();
                        if ty.eq_ignore_ascii_case("video") || ul.ends_with(".mp4") || ul.ends_with(".webm") {
                            continue;
                        }
                        if !out.iter().any(|e| e.url == u) {
                            out.push(CivitaiPreviewImage {
                                id: extract_civitai_image_id(im, u),
                                url: u.to_string(),
                                width: im.get("width").and_then(|x| x.as_u64()),
                                height: im.get("height").and_then(|x| x.as_u64()),
                                nsfw_level: im.get("nsfwLevel").cloned(),
                                has_meta: im.get("hasMeta").and_then(|x| x.as_bool()).unwrap_or(false),
                            });
                        }
                        if out.len() >= 20 {
                            break;
                        }
                    }
                    if out.is_empty() {
                        for im in imgs {
                            if let Some(u) = im.get("url").and_then(|u| u.as_str()).map(str::trim)
                                && !u.is_empty()
                            {
                                out.push(CivitaiPreviewImage {
                                    id: extract_civitai_image_id(im, u),
                                    url: u.to_string(),
                                    width: im.get("width").and_then(|x| x.as_u64()),
                                    height: im.get("height").and_then(|x| x.as_u64()),
                                    nsfw_level: im.get("nsfwLevel").cloned(),
                                    has_meta: im.get("hasMeta").and_then(|x| x.as_bool()).unwrap_or(false),
                                });
                                break;
                            }
                        }
                    }
                    out
                })
                .unwrap_or_default();
            let preview_urls: Vec<String> = preview_images.iter().map(|p| p.url.clone()).collect();
            let preview_url = preview_urls.first().cloned();
            if thumb_url.is_none() {
                thumb_url = preview_url.clone();
            }
            let files: Vec<CivitaiFile> = v
                .get("files")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|f| {
                            Some(CivitaiFile {
                                id: f.get("id")?.as_u64()?,
                                name: f.get("name")?.as_str()?.to_string(),
                                size_kb: f.get("sizeKB").and_then(|x| x.as_f64()).unwrap_or(0.0),
                                download_url: f
                                    .get("downloadUrl")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                fp: f
                                    .pointer("/metadata/fp")
                                    .and_then(|x| x.as_str())
                                    .map(|s| s.to_string()),
                                format: f
                                    .pointer("/metadata/format")
                                    .and_then(|x| x.as_str())
                                    .map(|s| s.to_string()),
                                primary: f.get("primary").and_then(|x| x.as_bool()).unwrap_or(false),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            let (
                availability,
                paid_access,
                paid_permanent,
                paid_ends_at,
                buzz_price,
                access_reason,
                downloadable,
            ) = parse_version_access(item, v, &files);

            versions.push(CivitaiVersion {
                id: vid,
                name: vname,
                base_model,
                published_at,
                description: ver_description,
                trained_words,
                files,
                preview_url,
                preview_urls,
                preview_images,
                installed: installed.version_ids.contains(&vid),
                availability,
                paid_access,
                paid_permanent,
                paid_ends_at,
                buzz_price,
                access_reason,
                downloadable,
            });
        }
    }

    let first_ver = versions.first();
    let paid_access = first_ver.map(|v| v.paid_access).unwrap_or(false)
        || (!versions.is_empty() && versions.iter().all(|v| v.paid_access));
    let paid_permanent = first_ver.map(|v| v.paid_permanent).unwrap_or(false);
    let paid_ends_at = first_ver.and_then(|v| v.paid_ends_at.clone());
    let has_free_version = versions.iter().any(|v| v.downloadable && !v.paid_access);
    let model_mode = item
        .get("mode")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut distinct_keys: Vec<String> = Vec::new();
    let mut available_base_models: Vec<String> = Vec::new();
    for v in &versions {
        let label = v.base_model.trim();
        if label.is_empty() {
            continue;
        }
        let key = models::canonical_base_key(label);
        if !distinct_keys.iter().any(|k| k == &key) {
            distinct_keys.push(key);
            available_base_models.push(label.to_string());
        }
    }
    let mut installed_base_models: Vec<String> = Vec::new();
    let mut push_inst_base = |label: &str| {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = models::canonical_base_key(trimmed);
        if !installed_base_models
            .iter()
            .any(|b| models::canonical_base_key(b) == key)
        {
            installed_base_models.push(trimmed.to_string());
        }
    };
    for v in versions.iter().filter(|v| v.installed) {
        push_inst_base(&v.base_model);
    }
    if let Some(bases) = installed.model_bases.get(&id) {
        for b in bases {
            push_inst_base(b);
        }
    }

    let is_installed = installed.model_ids.contains(&id);
    // CivitAI strips non-matching entries from modelVersions[] when baseModels=... is passed.
    // Merge installed_base_models so filtered views still detect multi-type mismatches!
    if is_installed {
        for ib in &installed_base_models {
            let key = models::canonical_base_key(ib);
            if !key.is_empty() && !distinct_keys.iter().any(|k| k == &key) {
                distinct_keys.push(key);
                available_base_models.push(ib.clone());
            }
        }
    }
    let card_presentation = if distinct_keys.len() >= 2 {
        "multi_type".to_string()
    } else {
        "single_type".to_string()
    };

    let clean_filter = viewed_base_filter
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("All"));
    let viewed_ver = if let Some(bm) = clean_filter {
        versions
            .iter()
            .find(|v| base_models_compatible(&v.base_model, bm, &distinct_keys))
            .or_else(|| versions.first())
    } else {
        versions.first()
    };
    let viewed_base = viewed_ver
        .map(|v| v.base_model.trim())
        .filter(|s| !s.is_empty())
        .or(clean_filter);

    let has_base_mismatch = is_installed
        && !installed_base_models.is_empty()
        && viewed_base
            .map(|vb| {
                !installed_base_models
                    .iter()
                    .any(|ib| base_models_compatible(ib, vb, &distinct_keys))
            })
            .unwrap_or(false);

    let installed_type_compat = if is_installed && (card_presentation == "multi_type" || has_base_mismatch) {
        if viewed_ver.map(|v| v.installed).unwrap_or(false) {
            Some("compatible".to_string())
        } else if installed_base_models.is_empty() || viewed_base.is_none() {
            Some("unknown".to_string())
        } else if has_base_mismatch {
            Some("incompatible".to_string())
        } else {
            Some("compatible".to_string())
        }
    } else {
        None
    };

    Some(CivitaiCard {
        id,
        name,
        model_type,
        creator,
        nsfw,
        downloads,
        rating,
        thumbs_up,
        tags,
        description,
        installed: is_installed,
        thumb_url,
        versions,
        paid_access,
        paid_permanent,
        paid_ends_at,
        has_free_version,
        model_mode,
        card_presentation,
        available_base_models,
        installed_base_models,
        installed_type_compat,
    })
}

fn http_client(api_key: &str) -> Result<reqwest::Client, String> {
    let mut headers = reqwest::header::HeaderMap::new();
    if !api_key.trim().is_empty()
        && let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", api_key.trim()))
    {
        headers.insert(reqwest::header::AUTHORIZATION, val);
    }
    reqwest::Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(20))
        .user_agent("HRPC/0.1")
        .build()
        .map_err(|e| e.to_string())
}

fn download_http_client(api_key: &str) -> Result<reqwest::Client, String> {
    let mut headers = reqwest::header::HeaderMap::new();
    if !api_key.trim().is_empty()
        && let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", api_key.trim()))
    {
        headers.insert(reqwest::header::AUTHORIZATION, val);
    }
    reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(90))
        .user_agent("HRPC/0.1")
        .build()
        .map_err(|e| e.to_string())
}

pub(crate) fn build_authenticated_download_url(raw_url: &str, api_key: &str) -> String {
    let key = api_key.trim();
    if key.is_empty() {
        return raw_url.to_string();
    }
    let Ok(mut url) = reqwest::Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    let is_civitai = url
        .host_str()
        .map(|h| {
            let hl = h.to_ascii_lowercase();
            matches!(hl.as_str(), "civitai.com" | "civitai.red" | "civitai.green")
                || hl.ends_with(".civitai.com")
                || hl.ends_with(".civitai.red")
                || hl.ends_with(".civitai.green")
        })
        .unwrap_or(false);
    if is_civitai && !url.query_pairs().any(|(k, _)| k.eq_ignore_ascii_case("token")) {
        url.query_pairs_mut().append_pair("token", key);
    }
    url.to_string()
}

fn redact_key(msg: String, api_key: &str) -> String {
    let key = api_key.trim();
    if key.is_empty() {
        return msg;
    }
    let mut out = msg.replace(key, "[REDACTED]");
    let encoded = percent_encoding::utf8_percent_encode(
        key,
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    if !encoded.is_empty() && encoded != key {
        out = out.replace(&encoded, "[REDACTED]");
    }
    out
}

pub(crate) fn fallback_enums() -> Value {
    let active_base_models = vec![
        "Illustrious",
        "NoobAI",
        "Pony",
        "Pony V7",
        "Anima",
        "Anima Turbo",
        "Krea 2",
        "Krea 2 Turbo",
        "Krea 3",
        "ZImageTurbo",
        "ZImageBase",
        "Flux.1 D",
        "Flux.1 S",
        "Flux.1 Krea",
        "Flux.1 Kontext",
        "Flux.2 D",
        "Flux.2 Klein 9B",
        "Flux.2 Klein 9B-base",
        "Flux.2 Klein 4B",
        "Flux.2 Klein 4B-base",
        "Flux.3",
        "Flux.3 Klein",
        "Flux 3 Video",
        "SDXL 1.0",
        "SDXL Lightning",
        "SDXL Hyper",
        "SDXL Turbo",
        "SD 1.5",
        "SD 1.5 LCM",
        "SD 1.5 Hyper",
        "SD 2.1",
        "SD 3",
        "SD 3.5 Large",
        "SD 3.5 Large Turbo",
        "SD 3.5 Medium",
        "Chroma",
        "HiDream",
        "HiDream-O1",
        "Qwen",
        "Qwen 2",
        "Qwen 2.1",
        "Qwen 2.1 Turbo",
        "Qwen 3",
        "AuraFlow",
        "Lumina",
        "Kolors",
        "PixArt a",
        "PixArt E",
        "Ernie",
        "Ernie Turbo",
        "Wan Video",
        "Wan Video 1.3B t2v",
        "Wan Video 14B t2v",
        "Wan Video 14B i2v 480p",
        "Wan Video 14B i2v 720p",
        "Wan Video 2.2 TI2V-5B",
        "Wan Video 2.2 I2V-A14B",
        "Wan Video 2.2 T2V-A14B",
        "Wan Video 2.5 T2V",
        "Wan Video 2.5 I2V",
        "Wan Image 2.7",
        "Wan Video 2.7",
        "Wan Video 3.0",
        "LTXV",
        "LTXV2",
        "LTXV 2.3",
        "LTXV 2.5",
        "Hunyuan 1",
        "Hunyuan Video",
        "Mochi",
        "CogVideoX",
        "SVD",
        "SVD XT",
        "ACE Audio",
        "Hunyuan3D",
        "Trellis.2",
        "Upscaler",
        "Other",
    ];
    let model_types = vec![
        "Checkpoint",
        "LORA",
        "LoCon",
        "DoRA",
        "TextualInversion",
        "VAE",
        "Controlnet",
        "Upscaler",
        "TextEncoder",
        "UNet",
        "CLIPVision",
        "MotionModule",
        "Workflows",
        "ComfyWorkflows",
        "Wildcards",
        "Poses",
        "Detection",
        "Hypernetwork",
        "Other",
    ];
    json!({
        "source": "fallback",
        "active_base_models": active_base_models,
        "base_models": active_base_models,
        "model_types": model_types,
    })
}

fn enums_cache() -> &'static Mutex<Option<(Instant, Value)>> {
    static CACHE: OnceLock<Mutex<Option<(Instant, Value)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn extract_string_array(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|it| it.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub async fn fetch_enums(api_key: &str) -> Value {
    const TTL: Duration = Duration::from_secs(6 * 3600);
    if let Some((ts, val)) = enums_cache().lock().as_ref()
        && ts.elapsed() < TTL
    {
        return val.clone();
    }

    if let Ok(client) = http_client(api_key)
        && let Ok(resp) = client
            .get("https://civitai.com/api/v1/enums")
            .timeout(Duration::from_secs(12))
            .send()
            .await
        && resp.status().is_success()
        && let Ok(body) = resp.json::<Value>().await
    {
        let active_base = extract_string_array(&body, "ActiveBaseModel");
        let all_base = extract_string_array(&body, "BaseModel");
        let model_types = extract_string_array(&body, "ModelType");
        if !all_base.is_empty() || !active_base.is_empty() {
            let val = json!({
                "source": "live",
                "active_base_models": if active_base.is_empty() { all_base.clone() } else { active_base },
                "base_models": if all_base.is_empty() { extract_string_array(&body, "ActiveBaseModel") } else { all_base },
                "model_types": if model_types.is_empty() { fallback_enums()["model_types"].clone() } else { json!(model_types) },
            });
            *enums_cache().lock() = Some((Instant::now(), val.clone()));
            return val;
        }
    }

    fallback_enums()
}

pub(crate) fn extract_next_cursor(meta: Option<&Value>) -> Option<String> {
    let m = meta?;
    if let Some(nc) = m.get("nextCursor") {
        if let Some(s) = nc.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        } else if let Some(n) = nc.as_u64() {
            return Some(n.to_string());
        } else if let Some(n) = nc.as_i64() {
            return Some(n.to_string());
        }
    }
    if let Some(np) = m.get("nextPage").and_then(|v| v.as_str())
        && let Ok(parsed) = reqwest::Url::parse(np)
        && let Some((_, val)) = parsed.query_pairs().find(|(k, v)| k == "cursor" && !v.trim().is_empty())
    {
        return Some(val.into_owned());
    }
    None
}

pub(crate) fn expand_civitai_search_types(model_type: &str) -> Vec<&str> {
    let trimmed = model_type.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("All") {
        return Vec::new();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "lora" => vec!["LORA", "LoCon", "DoRA"],
        "lora_only" | "loraonly" => vec!["LORA"],
        "lycoris" | "locon" => vec!["LoCon"],
        "dora" => vec!["DoRA"],
        _ => vec![trimmed],
    }
}

pub async fn search_models(
    api_key: &str,
    models_dir: &str,
    q: Option<&str>,
    model_type: Option<&str>,
    base_model: Option<&str>,
    sort: Option<&str>,
    period: Option<&str>,
    nsfw: bool,
    page: u32,
    cursor: Option<&str>,
    limit: u32,
) -> Result<Value, String> {
    let client = http_client(api_key)?;
    let mut url = reqwest::Url::parse("https://civitai.com/api/v1/models")
        .map_err(|e| e.to_string())?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("limit", &limit.clamp(1, 50).to_string());
        qp.append_pair("nsfw", if nsfw { "true" } else { "false" });
        let q_trimmed = q.map(str::trim).filter(|s| !s.is_empty());
        let cursor_trimmed = cursor.map(str::trim).filter(|s| !s.is_empty());
        if let Some(query) = q_trimmed {
            qp.append_pair("query", query);
        }
        if let Some(cur) = cursor_trimmed {
            qp.append_pair("cursor", cur);
        } else if q_trimmed.is_none() && page > 1 {
            qp.append_pair("page", &page.to_string());
        }
        if let Some(mt) = model_type {
            for ty in expand_civitai_search_types(mt) {
                qp.append_pair("types", ty);
            }
        }
        if let Some(bm) = base_model.filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("All")) {
            qp.append_pair("baseModels", bm.trim());
        }
        if let Some(s) = sort.filter(|s| !s.trim().is_empty()) {
            qp.append_pair("sort", s.trim());
        }
        if let Some(p) = period.filter(|s| !s.trim().is_empty()) {
            qp.append_pair("period", p.trim());
        }
    }

    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("CivitAI HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let meta = body.get("metadata");
    let next_cursor = extract_next_cursor(meta);
    let installed_idx = models::installed_civitai_index(models_dir);
    let base_filter = base_model.filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("All"));
    let items: Vec<CivitaiCard> = body
        .get("items")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|it| parse_model_card(it, &installed_idx, base_filter))
                .collect()
        })
        .unwrap_or_default();

    Ok(json!({
        "items": items,
        "metadata": meta.cloned().unwrap_or(Value::Null),
        "next_cursor": next_cursor,
    }))
}

pub async fn resolve_model(
    api_key: &str,
    models_dir: &str,
    input: &str,
) -> Result<CivitaiCard, String> {
    let (model_id, _ver_id) = parse_civitai_input(input)?;
    fetch_model_by_id(api_key, models_dir, model_id).await
}

pub async fn fetch_model_by_id(
    api_key: &str,
    models_dir: &str,
    model_id: u64,
) -> Result<CivitaiCard, String> {
    let client = http_client(api_key)?;
    let url = format!("https://civitai.com/api/v1/models/{model_id}");
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("CivitAI HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let installed_idx = models::installed_civitai_index(models_dir);
    parse_model_card(&body, &installed_idx, None)
        .ok_or_else(|| "failed to parse CivitAI model response".into())
}

pub async fn fetch_model_by_hash(
    api_key: &str,
    models_dir: &str,
    hash: &str,
) -> Result<CivitaiCard, String> {
    let clean = hash.trim();
    if clean.is_empty() || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid hex hash".into());
    }
    let client = http_client(api_key)?;
    let url = format!("https://civitai.com/api/v1/model-versions/by-hash/{clean}");
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("CivitAI hash lookup HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let model_id = body
        .get("modelId")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "modelId missing from CivitAI hash response".to_string())?;
    fetch_model_by_id(api_key, models_dir, model_id).await
}

pub async fn fetch_model_images(
    api_key: &str,
    model_id: u64,
    model_version_id: Option<u64>,
    sort: Option<&str>,
    period: Option<&str>,
    nsfw: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> Result<Value, String> {
    let client = http_client(api_key)?;
    let mut url = reqwest::Url::parse("https://civitai.com/api/v1/images")
        .map_err(|e| e.to_string())?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("modelId", &model_id.to_string());
        if let Some(vid) = model_version_id {
            qp.append_pair("modelVersionId", &vid.to_string());
        }
        qp.append_pair("limit", &limit.clamp(1, 50).to_string());
        if let Some(s) = sort.map(str::trim).filter(|s| !s.is_empty()) {
            qp.append_pair("sort", s);
        }
        if let Some(p) = period.map(str::trim).filter(|s| !s.is_empty()) {
            qp.append_pair("period", p);
        }
        if let Some(n) = nsfw.map(str::trim).filter(|s| !s.is_empty()) {
            qp.append_pair("nsfw", n);
        }
        if let Some(c) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
            qp.append_pair("cursor", c);
        }
    }

    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("CivitAI images HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let meta = body.get("metadata");
    let next_cursor = extract_next_cursor(meta);
    let mut items = Vec::new();
    if let Some(arr) = body.get("items").and_then(|v| v.as_array()) {
        for it in arr {
            let Some(u) = it.get("url").and_then(|v| v.as_str()).map(str::trim) else {
                continue;
            };
            if u.is_empty() {
                continue;
            }
            let ul = u.to_ascii_lowercase();
            let media_ty = it.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if media_ty.eq_ignore_ascii_case("video") || ul.ends_with(".mp4") || ul.ends_with(".webm") {
                continue;
            }
            let imeta = it.get("meta").unwrap_or(&Value::Null);
            let norm_meta = json!({
                "prompt": imeta.get("prompt").and_then(|v| v.as_str()).unwrap_or(""),
                "negative_prompt": imeta.get("negativePrompt").and_then(|v| v.as_str()).unwrap_or(""),
                "sampler": imeta.get("sampler").and_then(|v| v.as_str()),
                "scheduler": imeta.get("scheduler").and_then(|v| v.as_str()),
                "steps": imeta.get("steps").and_then(|v| v.as_u64()),
                "cfg": imeta.get("cfgScale").and_then(|v| v.as_f64()),
                "seed": imeta.get("seed").and_then(|v| v.as_u64()),
                "denoise": imeta.get("denoise").or_else(|| imeta.get("Denoising strength")).and_then(|v| v.as_f64()),
                "clip_skip": imeta.get("clipSkip").or_else(|| imeta.get("Clip skip")).and_then(|v| v.as_u64()),
                "engine": imeta.get("engine").and_then(|v| v.as_str()),
                "size": imeta.get("Size").or_else(|| imeta.get("size")).and_then(|v| v.as_str()),
                "model": imeta.get("Model").and_then(|v| v.as_str()),
            });
            items.push(json!({
                "id": it.get("id").and_then(|v| v.as_u64()).unwrap_or(0),
                "url": u,
                "width": it.get("width").and_then(|v| v.as_u64()),
                "height": it.get("height").and_then(|v| v.as_u64()),
                "username": it.get("username").and_then(|v| v.as_str()).unwrap_or(""),
                "base_model": it.get("baseModel").and_then(|v| v.as_str()),
                "post_id": it.get("postId").and_then(|v| v.as_u64()),
                "nsfw_level": it.get("nsfwLevel").cloned().unwrap_or(Value::Null),
                "stats": it.get("stats").cloned().unwrap_or(Value::Null),
                "meta": norm_meta,
            }));
        }
    }

    Ok(json!({
        "items": items,
        "next_cursor": next_cursor,
        "metadata": meta.cloned().unwrap_or(Value::Null),
    }))
}

fn val_as_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(|x| {
        x.as_f64()
            .or_else(|| x.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })
}

fn val_as_u64(v: Option<&Value>) -> Option<u64> {
    v.and_then(|x| {
        x.as_u64()
            .or_else(|| x.as_i64().and_then(|i| if i >= 0 { Some(i as u64) } else { None }))
            .or_else(|| x.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    })
}

fn val_as_seed(v: Option<&Value>) -> Option<Value> {
    let x = v?;
    if let Some(u) = x.as_u64() {
        Some(json!(u))
    } else if let Some(i) = x.as_i64() {
        Some(json!(i))
    } else if let Some(s) = x.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(json!(s))
    } else {
        None
    }
}

fn norm_match_token(s: &str) -> String {
    let clean = s.replace('\\', "/");
    let base = clean.rsplit('/').next().unwrap_or(&clean).to_ascii_lowercase();
    base.strip_suffix(".safetensors")
        .or_else(|| base.strip_suffix(".ckpt"))
        .or_else(|| base.strip_suffix(".pt"))
        .or_else(|| base.strip_suffix(".bin"))
        .or_else(|| base.strip_suffix(".gguf"))
        .unwrap_or(&base)
        .to_string()
}

pub(crate) fn parse_civitai_generation_data(
    body: &Value,
    local_models: &[crate::models::LocalModelItem],
) -> Value {
    let d = body
        .pointer("/result/data/json")
        .or_else(|| body.get("data"))
        .unwrap_or(body);
    let process = d.get("process").and_then(|v| v.as_str()).unwrap_or("");
    let tools: Vec<String> = d
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    t.get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| t.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    let techniques: Vec<String> = d
        .get("techniques")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    t.get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| t.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                })
                .collect()
        })
        .unwrap_or_default();

    let imeta = d.get("meta").unwrap_or(&Value::Null);
    let add_resources = imeta.get("additionalResources").and_then(|v| v.as_array());

    let match_local = |mid: Option<u64>, vid: Option<u64>, name: &str| -> Option<&crate::models::LocalModelItem> {
        if let Some(v) = vid {
            if let Some(hit) = local_models.iter().find(|m| m.version_id == Some(v)) {
                return Some(hit);
            }
        }
        if let Some(m_id) = mid {
            if let Some(hit) = local_models.iter().find(|m| m.model_id == Some(m_id)) {
                return Some(hit);
            }
        }
        let tok = norm_match_token(name);
        if tok.len() >= 3 {
            local_models.iter().find(|m| {
                let mt = norm_match_token(&m.name);
                let md = norm_match_token(&m.display_name);
                mt == tok || md == tok
            })
        } else {
            None
        }
    };

    let mut resources: Vec<Value> = Vec::new();
    let mut seen_res = HashSet::new();
    if let Some(arr) = d.get("resources").and_then(|v| v.as_array()) {
        for r in arr {
            let model_id = val_as_u64(r.get("modelId"));
            let version_id = val_as_u64(r.get("versionId").or_else(|| r.get("modelVersionId")));
            let model_name = r
                .get("modelName")
                .or_else(|| r.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if model_name.is_empty() && model_id.is_none() {
                continue;
            }
            let version_name = r
                .get("versionName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let model_type = r
                .get("modelType")
                .or_else(|| r.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let base_model = r
                .get("baseModel")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut strength = val_as_f64(r.get("strength"));
            if strength.is_none() {
                if let Some(adds) = add_resources {
                    let vn_low = version_name.to_ascii_lowercase();
                    let mn_low = model_name.to_ascii_lowercase();
                    let is_lora = model_type.eq_ignore_ascii_case("lora")
                        || model_type.eq_ignore_ascii_case("locon")
                        || model_type.eq_ignore_ascii_case("dora");
                    for a in adds {
                        let an = a.get("name").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
                        let at = a.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        let ast = val_as_f64(a.get("strength").or_else(|| a.get("weight")));
                        if ast.is_none() {
                            continue;
                        }
                        if (!an.is_empty() && (mn_low.contains(&an) || (!vn_low.is_empty() && an.contains(&vn_low))))
                            || (is_lora && at.eq_ignore_ascii_case("lora") && adds.len() == 1)
                        {
                            strength = ast;
                            break;
                        }
                    }
                }
            }
            let key = format!("{}:{}:{}", model_id.unwrap_or(0), version_id.unwrap_or(0), model_name.to_ascii_lowercase());
            if !seen_res.insert(key) {
                continue;
            }
            let local_hit = match_local(model_id, version_id, &model_name);
            resources.push(json!({
                "model_id": model_id,
                "version_id": version_id,
                "model_name": model_name,
                "version_name": version_name,
                "model_type": model_type,
                "base_model": base_model,
                "strength": strength,
                "found_locally": local_hit.is_some(),
                "local_rel_path": local_hit.map(|m| m.rel_path.clone()),
            }));
        }
    }

    if resources.is_empty() {
        if let Some(c_res) = imeta.get("civitaiResources").and_then(|v| v.as_array()) {
            for r in c_res {
                let model_id = val_as_u64(r.get("modelId"));
                let version_id = val_as_u64(r.get("modelVersionId").or_else(|| r.get("versionId")));
                let model_name = r
                    .get("modelName")
                    .or_else(|| r.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let model_type = r.get("type").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let strength = val_as_f64(r.get("weight").or_else(|| r.get("strength")));
                let local_hit = match_local(model_id, version_id, &model_name);
                if model_name.is_empty() && model_id.is_none() {
                    continue;
                }
                resources.push(json!({
                    "model_id": model_id,
                    "version_id": version_id,
                    "model_name": if model_name.is_empty() { format!("Model #{}", model_id.unwrap_or(0)) } else { model_name },
                    "version_name": r.get("versionName").and_then(|v| v.as_str()).unwrap_or(""),
                    "model_type": model_type,
                    "base_model": "",
                    "strength": strength,
                    "found_locally": local_hit.is_some(),
                    "local_rel_path": local_hit.map(|m| m.rel_path.clone()),
                }));
            }
        }
        if let Some(adds) = add_resources {
            for a in adds {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                if name.is_empty() {
                    continue;
                }
                let ty = a.get("type").and_then(|v| v.as_str()).unwrap_or("LORA").trim().to_string();
                let strength = val_as_f64(a.get("strength").or_else(|| a.get("weight")));
                let local_hit = match_local(None, None, &name);
                resources.push(json!({
                    "model_id": Value::Null,
                    "version_id": Value::Null,
                    "model_name": name,
                    "version_name": "",
                    "model_type": ty,
                    "base_model": "",
                    "strength": strength,
                    "found_locally": local_hit.is_some(),
                    "local_rel_path": local_hit.map(|m| m.rel_path.clone()),
                }));
            }
        }
        if resources.is_empty() {
            if let Some(model_str) = imeta.get("Model").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                let local_hit = match_local(None, None, model_str);
                resources.push(json!({
                    "model_id": Value::Null,
                    "version_id": Value::Null,
                    "model_name": model_str,
                    "version_name": "",
                    "model_type": "Checkpoint",
                    "base_model": "",
                    "strength": Value::Null,
                    "found_locally": local_hit.is_some(),
                    "local_rel_path": local_hit.map(|m| m.rel_path.clone()),
                }));
            }
        }
    }

    let comfy_parsed_owned: Option<Value> = match imeta.get("comfy") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(Value::Object(_)) => imeta.get("comfy").cloned(),
        _ => None,
    };
    let (comfy_prompt, comfy_workflow) = match comfy_parsed_owned.as_ref() {
        Some(cv) => {
            let p = cv.get("prompt").and_then(|v| match v {
                Value::Object(_) => Some(v.clone()),
                Value::String(s) => serde_json::from_str::<Value>(s).ok(),
                _ => None,
            });
            let w = cv.get("workflow").and_then(|v| match v {
                Value::Object(_) => Some(v.clone()),
                Value::String(s) => serde_json::from_str::<Value>(s).ok(),
                _ => None,
            });
            if p.is_none() && w.is_none() && cv.get("nodes").is_some() {
                (None, Some(cv.clone()))
            } else if p.is_none() && w.is_none() && cv.is_object() {
                (Some(cv.clone()), None)
            } else {
                (p, w)
            }
        }
        None => (None, None),
    };
    let (comfy_settings, wiring_layout) = if comfy_prompt.is_some() || comfy_workflow.is_some() {
        let (cs, wl) = crate::images::analyze_comfy_graph(comfy_prompt.as_ref(), comfy_workflow.as_ref());
        (Some(cs), wl)
    } else {
        (None, None)
    };
    let workflow_json: Option<String> = comfy_workflow
        .as_ref()
        .or(comfy_prompt.as_ref())
        .and_then(|v| serde_json::to_string_pretty(v).ok())
        .filter(|s| s.len() <= 512 * 1024);

    let width = val_as_u64(imeta.get("width"));
    let height = val_as_u64(imeta.get("height"));
    let size = imeta
        .get("Size")
        .or_else(|| imeta.get("size"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .or_else(|| match (width, height) {
            (Some(w), Some(h)) => Some(format!("{w}×{h}")),
            _ => None,
        });
    let vaes: Vec<String> = imeta
        .get("vaes")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(ToString::to_string)).collect())
        .unwrap_or_default();
    let models_arr: Vec<String> = imeta
        .get("models")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(ToString::to_string)).collect())
        .unwrap_or_default();

    let norm_meta = json!({
        "prompt": imeta.get("prompt").and_then(|v| v.as_str()).unwrap_or(""),
        "negative_prompt": imeta.get("negativePrompt").and_then(|v| v.as_str()).unwrap_or(""),
        "sampler": imeta.get("sampler").and_then(|v| v.as_str()),
        "scheduler": imeta.get("scheduler").and_then(|v| v.as_str()),
        "steps": val_as_u64(imeta.get("steps")),
        "cfg": val_as_f64(imeta.get("cfgScale")),
        "seed": val_as_seed(imeta.get("seed")),
        "denoise": val_as_f64(imeta.get("denoise").or_else(|| imeta.get("Denoising strength"))),
        "clip_skip": val_as_u64(imeta.get("clipSkip").or_else(|| imeta.get("Clip skip"))),
        "engine": imeta.get("engine").and_then(|v| v.as_str()),
        "model": imeta.get("Model").and_then(|v| v.as_str()),
        "size": size,
        "width": width,
        "height": height,
        "vaes": vaes,
        "models": models_arr,
    });

    json!({
        "ok": true,
        "process": process,
        "tools": tools,
        "techniques": techniques,
        "resources": resources,
        "meta": norm_meta,
        "comfy_settings": comfy_settings,
        "wiring_layout": wiring_layout,
        "workflow_json": workflow_json,
    })
}

pub async fn fetch_image_generation_data(
    api_key: &str,
    models_dir: &str,
    image_id: u64,
) -> Result<Value, String> {
    let client = http_client(api_key)?;
    let input_json = json!({ "json": { "id": image_id } }).to_string();
    let mut url = reqwest::Url::parse("https://civitai.com/api/trpc/image.getGenerationData")
        .map_err(|e| e.to_string())?;
    url.query_pairs_mut().append_pair("input", &input_json);

    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Ok(json!({
            "ok": false,
            "image_id": image_id,
            "auth_required": true,
            "error": "CivitAI API key required for extended generation metadata (configure in Settings)."
        }));
    }
    if !status.is_success() {
        return Err(format!("CivitAI generation data HTTP {}", status.as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let local_models = if !models_dir.is_empty() {
        crate::models::list_models(models_dir, None, None, None, None, false, 10_000)
    } else {
        Vec::new()
    };
    let mut parsed = parse_civitai_generation_data(&body, &local_models);
    if let Some(obj) = parsed.as_object_mut() {
        obj.insert("image_id".into(), json!(image_id));
    }
    Ok(parsed)
}

#[derive(Debug, Clone, Deserialize)]
pub struct DownloadParams {
    pub download_url: String,
    pub filename: String,
    pub dest_folder: String,
    #[serde(default)]
    pub model_id: Option<u64>,
    #[serde(default)]
    pub version_id: Option<u64>,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub base_model: Option<String>,
    #[serde(default)]
    pub preview_url: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub nsfw: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub trained_words: Vec<String>,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub replace_old_rel: Option<String>,
}

struct CancelGuard {
    map: CancelFlagMap,
    id: String,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.map.lock().remove(&self.id);
    }
}

pub(crate) fn classify_download_http_error(status: u16, body: &str, has_api_key: bool) -> String {
    let trimmed = body.trim();
    let parsed: Option<Value> = serde_json::from_str(trimmed).ok();
    let err_field = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let msg_field = parsed
        .as_ref()
        .and_then(|v| v.get("message"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let deadline_field = parsed
        .as_ref()
        .and_then(|v| v.get("deadline"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");

    let detail = if !msg_field.is_empty() {
        msg_field.to_string()
    } else if !err_field.is_empty() {
        err_field.to_string()
    } else if !trimmed.is_empty() && !trimmed.starts_with('<') {
        trimmed.chars().take(180).collect::<String>()
    } else {
        String::new()
    };

    let combined = format!("{err_field} {msg_field} {}", trimmed.chars().take(400).collect::<String>())
        .to_ascii_lowercase();
    let is_paid_gate = status == 402
        || combined.contains("early access")
        || combined.contains("buzz")
        || combined.contains("purchase")
        || combined.contains("paid")
        || combined.contains("payment")
        || combined.contains("tier")
        || combined.contains("subscription");

    if is_paid_gate {
        let dl_suffix = if !deadline_field.is_empty() {
            format!(" until {}", short_date(deadline_field))
        } else {
            String::new()
        };
        let extra = if !msg_field.is_empty() && !msg_field.eq_ignore_ascii_case("early access") {
            format!(" ({msg_field})")
        } else {
            String::new()
        };
        return format!(
            "Purchase / Buzz required on CivitAI (Early Access{dl_suffix}) — unlock on CivitAI first, then retry with your API key{extra}"
        );
    }

    if status == 401 || status == 403 {
        if !has_api_key {
            return format!(
                "HTTP {status} — CivitAI requires an API key for this download (add it in Settings)"
            );
        }
        let reason = if !detail.is_empty() {
            detail
        } else {
            "access denied".into()
        };
        return format!(
            "HTTP {status} — CivitAI denied download ({reason}; model may require Buzz purchase, Early Access, or creator permission)"
        );
    }

    if !detail.is_empty() {
        format!("HTTP {status} — {detail}")
    } else {
        format!("HTTP {status}")
    }
}

pub fn cancel_download(downloads: &DownloadMap, cancel_flags: &CancelFlagMap, id: &str) -> Result<bool, String> {
    if let Some(flag) = cancel_flags.lock().get(id) {
        flag.store(true, Ordering::SeqCst);
    }
    if let Some(job) = downloads.lock().get_mut(id) {
        if job.status == "starting" || job.status == "downloading" {
            job.status = "cancelled".into();
            job.error = Some("cancelled by user".into());
            job.bytes_per_sec = 0;
            job.finished_at = Some(epoch_s());
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn cancel_all_downloads(downloads: &DownloadMap, cancel_flags: &CancelFlagMap) -> usize {
    for flag in cancel_flags.lock().values() {
        flag.store(true, Ordering::SeqCst);
    }
    let now = epoch_s();
    let mut cancelled = 0usize;
    for job in downloads.lock().values_mut() {
        if job.status == "starting" || job.status == "downloading" {
            job.status = "cancelled".into();
            job.error = Some("cancelled by user".into());
            job.bytes_per_sec = 0;
            job.finished_at = Some(now);
            cancelled += 1;
        }
    }
    cancelled
}

pub fn clear_finished_downloads(downloads: &DownloadMap) -> usize {
    let mut map = downloads.lock();
    let before = map.len();
    map.retain(|_, job| job.status == "starting" || job.status == "downloading");
    before.saturating_sub(map.len())
}

fn finish_job_error(downloads: &DownloadMap, id: &str, err_msg: String) {
    if let Some(j) = downloads.lock().get_mut(id) {
        if j.status != "cancelled" {
            j.status = "error".into();
            j.error = Some(err_msg);
        }
        j.bytes_per_sec = 0;
        j.finished_at = Some(epoch_s());
    }
}

pub fn spawn_download(
    api_key: String,
    models_dir: String,
    downloads: DownloadMap,
    cancel_flags: CancelFlagMap,
    params: DownloadParams,
) -> Result<DownloadJob, String> {
    if models_dir.is_empty() {
        return Err("ai_config.models_dir is not configured".into());
    }
    if params.filename.contains('/') || params.filename.contains('\\') || params.filename.contains("..") {
        return Err("invalid filename".into());
    }
    if params.dest_folder.contains("..") || params.dest_folder.contains(':') || params.dest_folder.contains('\0') {
        return Err("invalid destination folder".into());
    }
    let id = format!("dl_{}_{}", epoch_s(), downloads.lock().len() + 1);
    let job = DownloadJob {
        id: id.clone(),
        filename: params.filename.clone(),
        dest_folder: params.dest_folder.clone(),
        model_name: params.model_name.clone(),
        model_id: params.model_id,
        version_id: params.version_id,
        status: "starting".into(),
        bytes_downloaded: 0,
        total_bytes: 0,
        bytes_per_sec: 0,
        error: None,
        started_at: epoch_s(),
        finished_at: None,
    };
    downloads.lock().insert(id.clone(), job.clone());
    let cancel_flag = Arc::new(AtomicBool::new(false));
    cancel_flags.lock().insert(id.clone(), Arc::clone(&cancel_flag));

    let downloads_bg = Arc::clone(&downloads);
    let cancel_bg = Arc::clone(&cancel_flags);
    let has_api_key = !api_key.trim().is_empty();
    tokio::spawn(async move {
        let _cancel_guard = CancelGuard {
            map: cancel_bg,
            id: id.clone(),
        };

        let dest_dir = Path::new(&models_dir).join(params.dest_folder.trim_matches(&['/', '\\'][..]));
        if let Err(e) = tokio::fs::create_dir_all(&dest_dir).await {
            finish_job_error(&downloads_bg, &id, format!("mkdir: {e}"));
            return;
        }
        let part_path = dest_dir.join(format!("{}.part", params.filename));
        let final_path = dest_dir.join(&params.filename);

        let client = match download_http_client(&api_key) {
            Ok(c) => c,
            Err(e) => {
                finish_job_error(&downloads_bg, &id, redact_key(e, &api_key));
                return;
            }
        };

        let dl_url = build_authenticated_download_url(&params.download_url, &api_key);
        let resp = match client.get(&dl_url).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let status = r.status().as_u16();
                let body = r.text().await.unwrap_or_default();
                let snippet: String = body.chars().take(1024).collect();
                let safe_body = redact_key(snippet, &api_key);
                let err_msg = classify_download_http_error(status, &safe_body, has_api_key);
                finish_job_error(&downloads_bg, &id, err_msg);
                return;
            }
            Err(e) => {
                finish_job_error(&downloads_bg, &id, redact_key(e.to_string(), &api_key));
                return;
            }
        };

        // Guard against HTTP 200 HTML/JSON login or purchase gates being saved as corrupt model files.
        let ct_lower = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ct_lower.starts_with("text/html") || ct_lower.starts_with("application/json") {
            let mut body_buf = Vec::new();
            let mut preview_stream = resp.bytes_stream();
            while body_buf.len() < 4096 {
                match preview_stream.next().await {
                    Some(Ok(chunk)) => {
                        let take = (4096 - body_buf.len()).min(chunk.len());
                        body_buf.extend_from_slice(&chunk[..take]);
                    }
                    _ => break,
                }
            }
            let safe_body = redact_key(String::from_utf8_lossy(&body_buf).into_owned(), &api_key);
            let err_msg = if ct_lower.starts_with("application/json") {
                classify_download_http_error(200, &safe_body, has_api_key)
            } else {
                "CivitAI returned a login/purchase page instead of a model file — check your API key or purchase status on CivitAI".into()
            };
            finish_job_error(&downloads_bg, &id, err_msg);
            return;
        }

        let total = resp.content_length().unwrap_or(0);
        if let Some(j) = downloads_bg.lock().get_mut(&id) {
            if cancel_flag.load(Ordering::SeqCst) || j.status == "cancelled" {
                j.bytes_per_sec = 0;
                j.finished_at = Some(epoch_s());
                return;
            }
            j.status = "downloading".into();
            j.total_bytes = total;
        }

        let mut file = match tokio::fs::File::create(&part_path).await {
            Ok(f) => f,
            Err(e) => {
                finish_job_error(&downloads_bg, &id, format!("create file: {e}"));
                return;
            }
        };

        let mut stream = resp.bytes_stream();
        let mut received = 0u64;
        let mut last_tick = Instant::now();
        let mut last_bytes = 0u64;
        while let Some(chunk) = stream.next().await {
            if cancel_flag.load(Ordering::SeqCst) {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                if let Some(j) = downloads_bg.lock().get_mut(&id) {
                    j.status = "cancelled".into();
                    j.error = Some("cancelled by user".into());
                    j.bytes_per_sec = 0;
                    j.finished_at = Some(epoch_s());
                }
                return;
            }
            match chunk {
                Ok(bytes) => {
                    if let Err(e) = file.write_all(&bytes).await {
                        drop(file);
                        let _ = tokio::fs::remove_file(&part_path).await;
                        finish_job_error(&downloads_bg, &id, format!("write: {e}"));
                        return;
                    }
                    received += bytes.len() as u64;
                    let elapsed = last_tick.elapsed();
                    let update_speed = elapsed >= Duration::from_millis(350)
                        || (last_bytes == 0 && received > 0 && elapsed >= Duration::from_millis(150));
                    if let Some(j) = downloads_bg.lock().get_mut(&id) {
                        j.bytes_downloaded = received;
                        if update_speed && elapsed.as_secs_f64() > 0.0 {
                            let inst_bps = ((received.saturating_sub(last_bytes)) as f64 / elapsed.as_secs_f64()) as u64;
                            j.bytes_per_sec = if j.bytes_per_sec == 0 {
                                inst_bps
                            } else {
                                (j.bytes_per_sec.saturating_mul(3) + inst_bps.saturating_mul(7)) / 10
                            };
                            last_tick = Instant::now();
                            last_bytes = received;
                        }
                    }
                }
                Err(e) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    finish_job_error(&downloads_bg, &id, redact_key(e.to_string(), &api_key));
                    return;
                }
            }
        }
        if cancel_flag.load(Ordering::SeqCst) {
            drop(file);
            let _ = tokio::fs::remove_file(&part_path).await;
            if let Some(j) = downloads_bg.lock().get_mut(&id) {
                j.status = "cancelled".into();
                j.error = Some("cancelled by user".into());
                j.bytes_per_sec = 0;
                j.finished_at = Some(epoch_s());
            }
            return;
        }
        let _ = file.flush().await;
        drop(file);

        if let Err(e) = tokio::fs::rename(&part_path, &final_path).await {
            let _ = tokio::fs::remove_file(&part_path).await;
            finish_job_error(&downloads_bg, &id, format!("rename: {e}"));
            return;
        }

        if let Some(old_rel) = params.replace_old_rel.as_deref() {
            if let Ok(old_abs) = models::resolve_safe_path(Path::new(&models_dir), old_rel)
                && old_abs != final_path
            {
                let _ = models::delete_model_bundle(&models_dir, old_rel);
            }
        }

        // Write .cm-info.json sidecar so local model catalog & Smart Sorter recognize it immediately.
        let stem = Path::new(&params.filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&params.filename);
        let sidecar_path = dest_dir.join(format!("{stem}.cm-info.json"));
        let mut sidecar = json!({
            "ModelId": params.model_id,
            "VersionId": params.version_id,
            "ModelName": params.model_name.unwrap_or_else(|| stem.to_string()),
            "BaseModel": params.base_model.unwrap_or_default(),
            "Tags": params.tags,
            "Nsfw": params.nsfw,
            "ModelDescription": params.description.unwrap_or_default(),
            "TrainedWords": params.trained_words,
        });
        if let Some(mt) = params.model_type.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && let Some(obj) = sidecar.as_object_mut()
        {
            obj.insert("ModelType".into(), json!(mt));
        }
        let _ = tokio::fs::write(&sidecar_path, serde_json::to_string_pretty(&sidecar).unwrap_or_default()).await;

        // Best-effort preview thumbnail download.
        if let Some(purl) = params.preview_url
            && let Ok(pr) = client.get(&purl).send().await
            && pr.status().is_success()
            && let Ok(pbytes) = pr.bytes().await
        {
            let ext = if purl.to_ascii_lowercase().contains(".webp") {
                "webp"
            } else if purl.to_ascii_lowercase().contains(".jpg") || purl.to_ascii_lowercase().contains(".jpeg") {
                "jpg"
            } else {
                "png"
            };
            let _ = tokio::fs::write(dest_dir.join(format!("{stem}.preview.{ext}")), pbytes).await;
        }

        if let Some(j) = downloads_bg.lock().get_mut(&id) {
            j.status = "complete".into();
            j.bytes_downloaded = received;
            if j.total_bytes == 0 {
                j.total_bytes = received;
            }
            j.bytes_per_sec = 0;
            j.finished_at = Some(epoch_s());
        }
    });

    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_civitai_urls_across_domains() {
        assert_eq!(parse_civitai_input("123456").unwrap(), (123456, None));
        assert_eq!(
            parse_civitai_input("https://civitai.com/models/98765/cool-lora?modelVersionId=4455").unwrap(),
            (98765, Some(4455))
        );
        assert_eq!(
            parse_civitai_input("https://civitai.red/models/22222/test").unwrap(),
            (22222, None)
        );
        assert_eq!(
            parse_civitai_input("https://civitai.green/models/33333").unwrap(),
            (33333, None)
        );
        assert!(parse_civitai_input("https://example.com/models/123").is_err());
    }

    #[test]
    fn civitai_presets_roundtrip() {
        let base = std::env::temp_dir().join(format!("hrpc_civ_presets_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let _guard = crate::test_env::ConfigDirGuard::new(&base);

        let saved = save_preset(CivitaiPreset {
            name: "Illustrious LoRAs".into(),
            q: "style".into(),
            model_type: "LORA".into(),
            base_model: "Illustrious".into(),
            sort: "Most Downloaded".into(),
            period: "Month".into(),
            nsfw: false,
        })
        .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(list_presets().len(), 1);
        let after = delete_preset("Illustrious LoRAs").unwrap();
        assert!(after.is_empty());
        drop(_guard);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn build_authenticated_download_url_appends_token_only_on_civitai_hosts() {
        assert_eq!(
            build_authenticated_download_url("https://civitai.com/api/download/models/123", "secret_key"),
            "https://civitai.com/api/download/models/123?token=secret_key"
        );
        assert_eq!(
            build_authenticated_download_url(
                "https://civitai.red/api/download/models/123?type=Model",
                "secret_key"
            ),
            "https://civitai.red/api/download/models/123?type=Model&token=secret_key"
        );
        assert_eq!(
            build_authenticated_download_url(
                "https://cdn.civitai.green/file.safetensors",
                "secret_key"
            ),
            "https://cdn.civitai.green/file.safetensors?token=secret_key"
        );
        assert_eq!(
            build_authenticated_download_url(
                "https://civitai.com/api/download/models/123?token=already",
                "secret_key"
            ),
            "https://civitai.com/api/download/models/123?token=already"
        );
        assert_eq!(
            build_authenticated_download_url("https://huggingface.co/model.safetensors", "secret_key"),
            "https://huggingface.co/model.safetensors"
        );
        assert_eq!(
            build_authenticated_download_url("https://civitai.com/api/download/models/123", "   "),
            "https://civitai.com/api/download/models/123"
        );
    }

    #[test]
    fn redact_key_hides_api_key_in_errors() {
        let msg = redact_key(
            "request failed for https://civitai.com/api/download/models/1?token=abc+123/xyz".into(),
            "abc+123/xyz",
        );
        assert!(!msg.contains("abc+123/xyz"));
        assert!(msg.contains("[REDACTED]"));

        let enc = redact_key(
            "request failed for https://civitai.com/api/download/models/1?token=abc%2B123%2Fxyz".into(),
            "abc+123/xyz",
        );
        assert!(!enc.contains("abc%2B123%2Fxyz"));
        assert!(enc.contains("[REDACTED]"));
    }

    #[test]
    fn fallback_enums_contains_modern_base_models() {
        let val = fallback_enums();
        let list: Vec<&str> = val["base_models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for expected in [
            "Illustrious",
            "Anima",
            "Krea 2",
            "ZImageTurbo",
            "Flux.2 D",
            "Wan Video 2.2 T2V-A14B",
            "Chroma",
            "Qwen",
            "HiDream",
        ] {
            assert!(list.contains(&expected), "missing base model {expected}");
        }
    }

    #[test]
    fn extract_next_cursor_handles_string_number_and_next_page_url() {
        let s = json!({ "nextCursor": "1290|13686|1540768" });
        assert_eq!(extract_next_cursor(Some(&s)).as_deref(), Some("1290|13686|1540768"));

        let n = json!({ "nextCursor": 3 });
        assert_eq!(extract_next_cursor(Some(&n)).as_deref(), Some("3"));

        let u = json!({
            "nextPage": "https://civitai.com/api/v1/models?limit=16&cursor=980%7C9155%7C1118763"
        });
        assert_eq!(extract_next_cursor(Some(&u)).as_deref(), Some("980|9155|1118763"));

        let empty = json!({ "nextCursor": "" });
        assert_eq!(extract_next_cursor(Some(&empty)), None);
        assert_eq!(extract_next_cursor(None), None);
    }

    #[test]
    fn parse_model_card_extracts_description_and_trained_words() {
        let raw = json!({
            "id": 42,
            "name": "Test LoRA",
            "type": "LORA",
            "description": "<p>日本語の説明</p>",
            "creator": { "username": "alice" },
            "stats": { "downloadCount": 123, "thumbsUpCount": 9 },
            "tags": ["anime"],
            "modelVersions": [{
                "id": 99,
                "name": "v1.0",
                "baseModel": "Illustrious",
                "description": "<p>ver note</p>",
                "trainedWords": ["heroine_style", "sharp_lines"],
                "images": [{ "url": "https://image.civitai.com/x/df3dbb66-1cbc-483b-bf22-c40450110df7/original=true/153988171.jpeg", "type": "image", "width": 1024, "height": 1536, "nsfwLevel": 1, "hasMeta": true }],
                "files": []
            }]
        });
        let card = parse_model_card(&raw, &models::InstalledCivitaiIndex::default(), None).unwrap();
        assert_eq!(card.description, "<p>日本語の説明</p>");
        assert_eq!(card.thumbs_up, 9);
        assert_eq!(card.versions[0].description, "<p>ver note</p>");
        assert_eq!(card.versions[0].trained_words, vec!["heroine_style", "sharp_lines"]);
        assert_eq!(card.versions[0].preview_images.len(), 1);
        assert_eq!(card.versions[0].preview_images[0].id, Some(153988171));
        assert_eq!(card.versions[0].preview_images[0].width, Some(1024));
        assert_eq!(card.versions[0].preview_images[0].height, Some(1536));
        assert!(card.versions[0].preview_images[0].has_meta);
    }

    #[test]
    fn parses_civitai_trpc_comfy_generation_data() {
        let mut nodes = serde_json::Map::new();
        for i in 1..=16u32 {
            let ct = match i {
                1 => "UNETLoader",
                2 => "KSampler",
                3 => "CLIPLoader",
                4 => "EmptyLatentImage",
                5 => "VAEDecode",
                6 => "VAELoader",
                7 => "CLIPTextEncode",
                8 => "CLIPTextEncode",
                9 => "LoraLoader",
                16 => "SaveImage",
                _ => "UtilityNode",
            };
            let inputs = match i {
                2 => json!({ "steps": 30, "cfg": 4.5, "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0, "seed": 92001441500010u64, "model": ["1", 0] }),
                4 => json!({ "width": 1024, "height": 1536, "batch_size": 1 }),
                9 => json!({ "lora_name": "ANIFR_V2.5PB.safetensors", "strength_model": 1.0 }),
                _ => json!({}),
            };
            nodes.insert(i.to_string(), json!({ "class_type": ct, "inputs": inputs }));
        }
        let body = json!({
            "result": {
                "data": {
                    "json": {
                        "process": "comfy",
                        "tools": [{ "id": 86, "name": "ComfyUI" }],
                        "techniques": [],
                        "resources": [
                            {
                                "modelId": 2458426,
                                "versionId": 2945208,
                                "modelName": "Anima",
                                "versionName": "base-v1.0",
                                "modelType": "Checkpoint",
                                "baseModel": "Anima",
                                "strength": null
                            },
                            {
                                "modelId": 3048873,
                                "versionId": 3541291,
                                "modelName": "[Anima//MOSS]AniFrame // Anime Through the Lens",
                                "versionName": "Ani V2.5PB",
                                "modelType": "LORA",
                                "baseModel": "Anima",
                                "strength": null
                            }
                        ],
                        "meta": {
                            "prompt": "masterpiece, seaside",
                            "negativePrompt": "worst quality",
                            "cfgScale": 4.5,
                            "steps": 30,
                            "sampler": "Euler",
                            "scheduler": "simple",
                            "denoise": 1,
                            "seed": 92001441500010u64,
                            "engine": "ComfyUI",
                            "width": 1024,
                            "height": 1536,
                            "Model": "ANIMA\\anima_baseV10",
                            "vaes": ["qwen_image_vae.safetensors"],
                            "additionalResources": [
                                { "name": "anima/TEST/anifr/ANIFR_V2.5PB", "type": "lora", "strength": 1.0 }
                            ],
                            "comfy": { "prompt": Value::Object(nodes) }
                        }
                    }
                }
            }
        });
        let out = parse_civitai_generation_data(&body, &[]);
        assert_eq!(out["ok"], true);
        assert_eq!(out["process"], "comfy");
        assert_eq!(out["tools"], json!(["ComfyUI"]));
        assert_eq!(out["resources"].as_array().unwrap().len(), 2);
        assert_eq!(out["resources"][1]["strength"], json!(1.0));
        assert_eq!(out["meta"]["prompt"], "masterpiece, seaside");
        assert_eq!(out["meta"]["negative_prompt"], "worst quality");
        assert_eq!(out["meta"]["cfg"], 4.5);
        assert_eq!(out["meta"]["steps"], 30);
        assert_eq!(out["meta"]["sampler"], "Euler");
        assert_eq!(out["meta"]["scheduler"], "simple");
        assert_eq!(out["meta"]["denoise"], 1.0);
        assert_eq!(out["meta"]["seed"], 92001441500010u64);
        assert_eq!(out["wiring_layout"]["node_count"], 16);
        assert!(out["workflow_json"].as_str().unwrap().contains("KSampler"));
    }

    #[test]
    fn expands_lora_search_to_include_locon_and_dora() {
        assert_eq!(expand_civitai_search_types("LORA"), vec!["LORA", "LoCon", "DoRA"]);
        assert_eq!(expand_civitai_search_types("lora_only"), vec!["LORA"]);
        assert_eq!(expand_civitai_search_types("LyCORIS"), vec!["LoCon"]);
        assert_eq!(expand_civitai_search_types("DoRA"), vec!["DoRA"]);
        assert_eq!(expand_civitai_search_types("Checkpoint"), vec!["Checkpoint"]);
        assert!(expand_civitai_search_types("All").is_empty());
    }

    #[test]
    fn parse_model_card_detects_paid_early_access_and_unavailable_versions() {
        let perm_raw = json!({
            "id": 3101680,
            "name": "Permanent Paid",
            "type": "LORA",
            "modelVersions": [{
                "id": 3543626,
                "name": "v1",
                "baseModel": "Krea 2",
                "availability": "Public",
                "paidAccess": { "permanent": true, "endsAt": null },
                "files": [{ "id": 1, "name": "a.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/3543626" }]
            }]
        });
        let perm = parse_model_card(&perm_raw, &models::InstalledCivitaiIndex::default(), None).unwrap();
        assert!(perm.paid_access);
        assert!(perm.paid_permanent);
        assert!(!perm.has_free_version);
        assert!(perm.versions[0].paid_access);
        assert!(perm.versions[0].paid_permanent);
        assert!(perm.versions[0].downloadable);
        assert!(perm.versions[0].access_reason.as_deref().unwrap_or("").contains("Buzz purchase"));

        let timed_raw = json!({
            "id": 2249315,
            "name": "Timed EA with Free Old Ver",
            "type": "LORA",
            "modelVersions": [
                {
                    "id": 3541385,
                    "name": "v2",
                    "baseModel": "Krea 2",
                    "availability": "Public",
                    "paidAccess": { "permanent": false, "endsAt": "2099-01-16T17:00:00.000Z" },
                    "earlyAccessConfig": { "downloadPrice": 250, "chargeForDownload": true },
                    "files": [{ "id": 1, "name": "v2.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/3541385" }]
                },
                {
                    "id": 11111,
                    "name": "v1",
                    "baseModel": "Krea 2",
                    "availability": "Public",
                    "paidAccess": null,
                    "files": [{ "id": 2, "name": "v1.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/11111" }]
                }
            ]
        });
        let timed = parse_model_card(&timed_raw, &models::InstalledCivitaiIndex::default(), None).unwrap();
        assert!(timed.paid_access);
        assert!(!timed.paid_permanent);
        assert!(timed.has_free_version);
        assert_eq!(timed.versions[0].buzz_price, Some(250));
        assert!(timed.versions[0].access_reason.as_deref().unwrap_or("").contains("2099-01-16"));
        assert!(!timed.versions[1].paid_access);

        let expired_raw = json!({
            "id": 77,
            "name": "Expired EA",
            "type": "LORA",
            "modelVersions": [{
                "id": 88,
                "name": "v1",
                "baseModel": "Illustrious",
                "availability": "Public",
                "paidAccess": { "permanent": false, "endsAt": "2020-01-01T00:00:00.000Z" },
                "files": [{ "id": 3, "name": "x.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/88" }]
            }]
        });
        let exp = parse_model_card(&expired_raw, &models::InstalledCivitaiIndex::default(), None).unwrap();
        assert!(!exp.paid_access);
        assert!(exp.has_free_version);

        let unavail_raw = json!({
            "id": 99,
            "name": "Archived Model",
            "mode": "Archived",
            "type": "Checkpoint",
            "modelVersions": [{
                "id": 100,
                "name": "v1",
                "baseModel": "SDXL",
                "availability": "Public",
                "files": []
            }]
        });
        let unavail = parse_model_card(&unavail_raw, &models::InstalledCivitaiIndex::default(), None).unwrap();
        assert_eq!(unavail.model_mode.as_deref(), Some("Archived"));
        assert!(!unavail.versions[0].downloadable);
        assert!(!unavail.has_free_version);
        assert!(unavail.versions[0].access_reason.as_deref().unwrap_or("").contains("Archived"));

        let gen_only_raw = json!({
            "id": 101,
            "name": "Gen Only",
            "type": "LORA",
            "modelVersions": [{
                "id": 102,
                "name": "v1",
                "baseModel": "Illustrious",
                "usageControl": "Generation",
                "files": [{ "id": 4, "name": "g.safetensors", "sizeKB": 10.0, "downloadUrl": "https://civitai.com/api/download/models/102" }]
            }]
        });
        let gen_only = parse_model_card(&gen_only_raw, &models::InstalledCivitaiIndex::default(), None).unwrap();
        assert!(!gen_only.versions[0].downloadable);
        assert!(gen_only.versions[0].access_reason.as_deref().unwrap_or("").contains("generation only"));
    }

    #[test]
    fn classify_download_http_error_distinguishes_early_access_buzz_from_missing_key() {
        let ea = classify_download_http_error(
            403,
            r#"{"error":"Early Access","deadline":"2027-01-16T17:00:00.000Z","message":"This asset is in Early Access. You can use Buzz access it now!"}"#,
            true,
        );
        assert!(ea.contains("Purchase / Buzz required"));
        assert!(ea.contains("2027-01-16"));
        assert!(!ea.contains("add it in Settings"));

        let no_key = classify_download_http_error(
            401,
            r#"{"error":"Unauthorized","message":"login required"}"#,
            false,
        );
        assert!(no_key.contains("API key"));

        let with_key = classify_download_http_error(
            403,
            r#"{"error":"Forbidden","message":"creator disabled"}"#,
            true,
        );
        assert!(with_key.contains("denied download"));
        assert!(with_key.contains("creator disabled"));
        assert!(!with_key.contains("add it in Settings"));
    }

    #[test]
    fn cancel_all_and_clear_finished_downloads_work_cleanly() {
        let downloads = new_download_map();
        let flags = new_cancel_map();
        let f1 = Arc::new(AtomicBool::new(false));
        let f2 = Arc::new(AtomicBool::new(false));
        flags.lock().insert("a".into(), Arc::clone(&f1));
        flags.lock().insert("b".into(), Arc::clone(&f2));
        downloads.lock().insert(
            "a".into(),
            DownloadJob {
                id: "a".into(),
                filename: "a.safetensors".into(),
                dest_folder: "Lora".into(),
                model_name: Some("Model A".into()),
                model_id: Some(1),
                version_id: Some(10),
                status: "downloading".into(),
                bytes_downloaded: 50,
                total_bytes: 100,
                bytes_per_sec: 1024,
                error: None,
                started_at: 100,
                finished_at: None,
            },
        );
        downloads.lock().insert(
            "b".into(),
            DownloadJob {
                id: "b".into(),
                filename: "b.safetensors".into(),
                dest_folder: "Lora".into(),
                model_name: None,
                model_id: None,
                version_id: None,
                status: "starting".into(),
                bytes_downloaded: 0,
                total_bytes: 0,
                bytes_per_sec: 0,
                error: None,
                started_at: 101,
                finished_at: None,
            },
        );
        downloads.lock().insert(
            "c".into(),
            DownloadJob {
                id: "c".into(),
                filename: "c.safetensors".into(),
                dest_folder: "Lora".into(),
                model_name: None,
                model_id: None,
                version_id: None,
                status: "complete".into(),
                bytes_downloaded: 200,
                total_bytes: 200,
                bytes_per_sec: 0,
                error: None,
                started_at: 90,
                finished_at: Some(95),
            },
        );

        let cancelled = cancel_all_downloads(&downloads, &flags);
        assert_eq!(cancelled, 2);
        assert!(f1.load(Ordering::SeqCst));
        assert!(f2.load(Ordering::SeqCst));
        assert_eq!(downloads.lock()["a"].status, "cancelled");
        assert_eq!(downloads.lock()["a"].bytes_per_sec, 0);
        assert!(downloads.lock()["a"].finished_at.is_some());
        assert_eq!(downloads.lock()["b"].status, "cancelled");
        assert_eq!(downloads.lock()["c"].status, "complete");

        let cleared = clear_finished_downloads(&downloads);
        assert_eq!(cleared, 3);
        assert!(downloads.lock().is_empty());
    }

    #[test]
    fn parse_model_card_flags_multi_type_installed_compatibility() {
        let multi_raw = json!({
            "id": 500,
            "name": "Multi Style LoRA",
            "type": "LORA",
            "modelVersions": [
                {
                    "id": 501,
                    "name": "v2 Illustrious",
                    "baseModel": "Illustrious",
                    "files": [{ "id": 1, "name": "ill.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/501" }]
                },
                {
                    "id": 502,
                    "name": "v1 Pony",
                    "baseModel": "Pony",
                    "files": [{ "id": 2, "name": "pony.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/502" }]
                },
                {
                    "id": 503,
                    "name": "v1 SDXL",
                    "baseModel": "SDXL 1.0",
                    "files": [{ "id": 3, "name": "sdxl.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/503" }]
                }
            ]
        });

        let mut idx = models::InstalledCivitaiIndex::default();
        idx.model_ids.insert(500);
        idx.version_ids.insert(502);
        idx.model_bases.insert(500, vec!["Pony".into()]);

        let ill_view = parse_model_card(&multi_raw, &idx, Some("Illustrious")).unwrap();
        assert_eq!(ill_view.card_presentation, "multi_type");
        assert_eq!(ill_view.available_base_models, vec!["Illustrious", "Pony", "SDXL 1.0"]);
        assert!(ill_view.installed);
        assert_eq!(ill_view.installed_base_models, vec!["Pony"]);
        assert_eq!(ill_view.installed_type_compat.as_deref(), Some("incompatible"));

        let pony_view = parse_model_card(&multi_raw, &idx, Some("Pony")).unwrap();
        assert_eq!(pony_view.installed_type_compat.as_deref(), Some("compatible"));

        // Single-type card should not emit multi-type compat flag.
        let single_raw = json!({
            "id": 600,
            "name": "Single Style LoRA",
            "type": "LORA",
            "modelVersions": [
                {
                    "id": 601,
                    "name": "v1",
                    "baseModel": "Illustrious",
                    "files": [{ "id": 1, "name": "s.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/601" }]
                }
            ]
        });
        let mut s_idx = models::InstalledCivitaiIndex::default();
        s_idx.model_ids.insert(600);
        s_idx.version_ids.insert(601);
        s_idx.model_bases.insert(600, vec!["Illustrious".into()]);
        let single_view = parse_model_card(&single_raw, &s_idx, Some("Illustrious")).unwrap();
        assert_eq!(single_view.card_presentation, "single_type");
        assert_eq!(single_view.installed_type_compat, None);
    }

    #[test]
    fn parse_model_card_detects_mismatch_when_civitai_strips_filtered_versions() {
        // CivitAI strips non-Illustrious entries from modelVersions[] when baseModels=Illustrious is queried.
        let filtered_raw = json!({
            "id": 200255,
            "name": "Hands XL + Pony + Illustrious",
            "type": "LORA",
            "modelVersions": [
                {
                    "id": 9001,
                    "name": "v2 Illustrious",
                    "baseModel": "Illustrious",
                    "files": [{ "id": 1, "name": "ill.safetensors", "sizeKB": 100.0, "downloadUrl": "https://civitai.com/api/download/models/9001" }]
                }
            ]
        });

        let mut idx = models::InstalledCivitaiIndex::default();
        idx.model_ids.insert(200255);
        idx.version_ids.insert(7001); // Pony version installed locally
        idx.model_bases.insert(200255, vec!["Pony".into()]);

        let view = parse_model_card(&filtered_raw, &idx, Some("Illustrious")).unwrap();
        assert_eq!(view.card_presentation, "multi_type");
        assert!(view.installed);
        assert_eq!(view.installed_base_models, vec!["Pony"]);
        assert_eq!(view.available_base_models, vec!["Illustrious", "Pony"]);
        assert_eq!(view.installed_type_compat.as_deref(), Some("incompatible"));
    }
}
