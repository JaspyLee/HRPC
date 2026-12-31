//! Discrete multi-user save profiles, generation snapshots, and corruption audits.

use crate::bundle::{self, BundleSummary, DirScanSummary};
use crate::spool::validate_id;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const AVATAR_PALETTE: &[&str] = &[
    "#10b981", // emerald (Xbox classic)
    "#3b82f6", // blue
    "#a855f7", // purple
    "#f59e0b", // amber
    "#ef4444", // coral red
    "#06b6d4", // cyan
    "#ec4899", // magenta
    "#84cc16", // lime
];

pub fn default_avatar_color(id: &str) -> String {
    let mut h: u32 = 2166136261;
    for b in id.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    AVATAR_PALETTE[(h as usize) % AVATAR_PALETTE.len()].to_string()
}

pub fn default_avatar_badge(display: &str) -> String {
    let chars: String = display
        .trim()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect();
    if chars.is_empty() {
        "PL".into()
    } else {
        chars.to_ascii_uppercase()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub id: String,
    pub display_name: String,
    pub kind: String, // "owner" | "friend" | "coop"
    pub created_at_utc: String,
    #[serde(default)]
    pub avatar_color: String,
    #[serde(default)]
    pub avatar_badge: String,
    #[serde(default)]
    pub home_node: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveManifest {
    pub profile_id: String,
    pub game_id: String,
    pub revision_seq: u64,
    pub parent_revision_hash: Option<String>,
    pub content_blake3: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub non_zero_entropy_bytes: u64,
    pub bundle_path: String,
    pub bundle_blake3: String,
    pub updated_by_peer: String,
    pub updated_at_utc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveAuditReport {
    pub path: PathBuf,
    pub exists: bool,
    pub healthy: bool,
    pub file_count: usize,
    pub total_bytes: u64,
    pub non_zero_entropy_bytes: u64,
    pub zero_byte_files: Vec<String>,
    pub tree_blake3: Option<String>,
    pub warnings: Vec<String>,
}

pub fn vault_save_dir(vault: &Path, profile_id: &str, game_id: &str) -> PathBuf {
    vault.join("profiles").join(profile_id).join(game_id).join("save")
}

pub fn vault_manifest_path(vault: &Path, profile_id: &str, game_id: &str) -> PathBuf {
    vault
        .join("profiles")
        .join(profile_id)
        .join(game_id)
        .join("manifest.json")
}

pub fn vault_host_config_dir(
    vault: &Path,
    profile_id: &str,
    game_id: &str,
    node_id: &str,
) -> PathBuf {
    vault
        .join("profiles")
        .join(profile_id)
        .join(game_id)
        .join("host_configs")
        .join(node_id)
}

pub fn vault_baseline_dir(vault: &Path, game_id: &str) -> PathBuf {
    vault.join("baselines").join(game_id)
}

pub fn vault_generations_dir(vault: &Path, profile_id: &str, game_id: &str) -> PathBuf {
    vault.join("generations").join(profile_id).join(game_id)
}

pub fn vault_quarantine_dir(vault: &Path, profile_id: &str, game_id: &str) -> PathBuf {
    vault.join("quarantine").join(profile_id).join(game_id)
}

static PROFILES_IO_LOCK: Mutex<()> = Mutex::new(());

fn normalize_profile_style(p: &mut ProfileInfo) -> bool {
    let mut changed = false;
    if p.avatar_color.trim().is_empty() {
        p.avatar_color = if p.id == "owner" {
            AVATAR_PALETTE[0].to_string()
        } else {
            default_avatar_color(&p.id)
        };
        changed = true;
    }
    if p.avatar_badge.trim().is_empty() {
        p.avatar_badge = default_avatar_badge(&p.display_name);
        changed = true;
    }
    changed
}

fn load_profiles_unlocked(vault: &Path) -> Vec<ProfileInfo> {
    let path = vault.join("profiles.json");
    let mut profiles: Vec<ProfileInfo> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut dirty = false;
    if !profiles.iter().any(|p| p.id == "owner") {
        profiles.insert(
            0,
            ProfileInfo {
                id: "owner".into(),
                display_name: "Owner".into(),
                kind: "owner".into(),
                created_at_utc: chrono::Utc::now().to_rfc3339(),
                avatar_color: AVATAR_PALETTE[0].to_string(),
                avatar_badge: "OW".into(),
                home_node: None,
            },
        );
        dirty = true;
    }
    for p in &mut profiles {
        if normalize_profile_style(p) {
            dirty = true;
        }
    }
    if dirty {
        let _ = save_profiles_unlocked(vault, &profiles);
    }
    profiles
}

fn save_profiles_unlocked(vault: &Path, profiles: &[ProfileInfo]) -> Result<(), String> {
    fs::create_dir_all(vault).map_err(|e| format!("create vault {}: {e}", vault.display()))?;
    let path = vault.join("profiles.json");
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(profiles)
        .map_err(|e| format!("serialize profiles: {e}"))?;
    fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
    Ok(())
}

pub fn load_profiles(vault: &Path) -> Vec<ProfileInfo> {
    let _g = PROFILES_IO_LOCK.lock();
    load_profiles_unlocked(vault)
}

pub fn save_profiles(vault: &Path, profiles: &[ProfileInfo]) -> Result<(), String> {
    let _g = PROFILES_IO_LOCK.lock();
    save_profiles_unlocked(vault, profiles)
}

pub fn create_profile(
    vault: &Path,
    id: &str,
    display_name: Option<&str>,
    kind: Option<&str>,
) -> Result<ProfileInfo, String> {
    let _g = PROFILES_IO_LOCK.lock();
    let id = validate_id(id, "profile_id")?.to_string();
    let mut profiles = load_profiles_unlocked(vault);
    if profiles.iter().any(|p| p.id == id) {
        return Err(format!("profile '{id}' already exists"));
    }
    let kind_clean = match kind.unwrap_or("friend").trim().to_ascii_lowercase().as_str() {
        "owner" => "owner",
        "coop" => "coop",
        _ => "friend",
    }
    .to_string();
    let display = display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let info = ProfileInfo {
        id: id.clone(),
        display_name: display.clone(),
        kind: kind_clean,
        created_at_utc: chrono::Utc::now().to_rfc3339(),
        avatar_color: default_avatar_color(&id),
        avatar_badge: default_avatar_badge(&display),
        home_node: None,
    };
    profiles.push(info.clone());
    save_profiles_unlocked(vault, &profiles)?;
    Ok(info)
}

/// Idempotently creates a profile entry in `profiles.json` under lock (safe for concurrent logins).
pub fn ensure_profile_exists(
    vault: &Path,
    id: &str,
    display_name: Option<&str>,
    kind: Option<&str>,
) -> Result<ProfileInfo, String> {
    ensure_profile_with_style(vault, id, display_name, kind, None, None, None)
}

pub fn ensure_profile_with_style(
    vault: &Path,
    id: &str,
    display_name: Option<&str>,
    kind: Option<&str>,
    avatar_color: Option<&str>,
    avatar_badge: Option<&str>,
    home_node: Option<&str>,
) -> Result<ProfileInfo, String> {
    let _g = PROFILES_IO_LOCK.lock();
    let id = validate_id(id, "profile_id")?.to_string();
    let mut profiles = load_profiles_unlocked(vault);
    if let Some(existing) = profiles.iter_mut().find(|p| p.id == id) {
        let mut changed = false;
        if let Some(c) = avatar_color.map(str::trim).filter(|s| !s.is_empty())
            && existing.avatar_color != c
        {
            existing.avatar_color = c.to_string();
            changed = true;
        }
        if let Some(b) = avatar_badge.map(str::trim).filter(|s| !s.is_empty())
            && existing.avatar_badge != b
        {
            existing.avatar_badge = b.to_ascii_uppercase();
            changed = true;
        }
        let cloned = existing.clone();
        if changed {
            save_profiles_unlocked(vault, &profiles)?;
        }
        return Ok(cloned);
    }
    let kind_clean = match kind.unwrap_or("friend").trim().to_ascii_lowercase().as_str() {
        "owner" => "owner",
        "coop" => "coop",
        _ => "friend",
    }
    .to_string();
    let display = display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let info = ProfileInfo {
        id: id.clone(),
        display_name: display.clone(),
        kind: kind_clean,
        created_at_utc: chrono::Utc::now().to_rfc3339(),
        avatar_color: avatar_color
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| default_avatar_color(&id)),
        avatar_badge: avatar_badge
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(2).collect::<String>().to_ascii_uppercase())
            .unwrap_or_else(|| default_avatar_badge(&display)),
        home_node: home_node
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    profiles.push(info.clone());
    save_profiles_unlocked(vault, &profiles)?;
    Ok(info)
}

pub fn update_profile(
    vault: &Path,
    id: &str,
    display_name: Option<&str>,
    avatar_color: Option<&str>,
    avatar_badge: Option<&str>,
    kind: Option<&str>,
) -> Result<ProfileInfo, String> {
    let _g = PROFILES_IO_LOCK.lock();
    let id = validate_id(id, "profile_id")?.to_string();
    let mut profiles = load_profiles_unlocked(vault);
    let p = profiles
        .iter_mut()
        .find(|x| x.id == id)
        .ok_or_else(|| format!("profile '{id}' not found"))?;
    if let Some(d) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
        p.display_name = d.to_string();
    }
    if let Some(c) = avatar_color.map(str::trim).filter(|s| !s.is_empty()) {
        p.avatar_color = c.to_string();
    }
    if let Some(b) = avatar_badge.map(str::trim).filter(|s| !s.is_empty()) {
        p.avatar_badge = b.chars().take(2).collect::<String>().to_ascii_uppercase();
    }
    if let Some(k) = kind {
        p.kind = match k.trim().to_ascii_lowercase().as_str() {
            "owner" => "owner",
            "coop" => "coop",
            _ => "friend",
        }
        .to_string();
    }
    let out = p.clone();
    save_profiles_unlocked(vault, &profiles)?;
    Ok(out)
}

/// Removes only the metadata record from `profiles.json` (never deletes saved files).
pub fn remove_profile_entry(vault: &Path, id: &str) -> Result<bool, String> {
    let _g = PROFILES_IO_LOCK.lock();
    let mut profiles = load_profiles_unlocked(vault);
    let before = profiles.len();
    profiles.retain(|p| p.id != id);
    if profiles.len() == before {
        return Ok(false);
    }
    save_profiles_unlocked(vault, &profiles)?;
    Ok(true)
}

pub fn read_manifest(vault: &Path, profile_id: &str, game_id: &str) -> Option<SaveManifest> {
    let path = vault_manifest_path(vault, profile_id, game_id);
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn audit_save_dir(dir: &Path, exclude_globs: &[String]) -> SaveAuditReport {
    if !dir.exists() {
        return SaveAuditReport {
            path: dir.to_path_buf(),
            exists: false,
            healthy: false,
            file_count: 0,
            total_bytes: 0,
            non_zero_entropy_bytes: 0,
            zero_byte_files: Vec::new(),
            tree_blake3: None,
            warnings: vec!["save directory does not exist".into()],
        };
    }
    match bundle::hash_directory(dir, exclude_globs) {
        Ok(DirScanSummary {
            file_count,
            total_bytes,
            non_zero_entropy_bytes,
            zero_byte_files,
            tree_blake3,
        }) => {
            let mut warnings = Vec::new();
            if file_count == 0 {
                warnings.push("save directory contains 0 files".into());
            }
            if !zero_byte_files.is_empty() {
                warnings.push(format!(
                    "{} zero-byte file(s) detected (corruption_guard)",
                    zero_byte_files.len()
                ));
            }
            if file_count > 0 && non_zero_entropy_bytes == 0 {
                warnings.push("save payload is entirely zero-filled".into());
            }
            let healthy = file_count > 0 && zero_byte_files.is_empty() && non_zero_entropy_bytes > 0;
            SaveAuditReport {
                path: dir.to_path_buf(),
                exists: true,
                healthy,
                file_count,
                total_bytes,
                non_zero_entropy_bytes,
                zero_byte_files,
                tree_blake3: Some(tree_blake3),
                warnings,
            }
        }
        Err(e) => SaveAuditReport {
            path: dir.to_path_buf(),
            exists: true,
            healthy: false,
            file_count: 0,
            total_bytes: 0,
            non_zero_entropy_bytes: 0,
            zero_byte_files: Vec::new(),
            tree_blake3: None,
            warnings: vec![e],
        },
    }
}

pub fn copy_dir_tree(src: &Path, dst: &Path, exclude_globs: &[String]) -> Result<(), String> {
    if !src.is_dir() {
        return Err(format!("source '{}' is not a directory", src.display()));
    }
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    for entry in WalkDir::new(src).follow_links(false).into_iter().flatten() {
        let Ok(rel) = entry.path().strip_prefix(src) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let Ok(rel_posix) = bundle::normalize_rel_path(rel) else {
            continue;
        };
        if bundle::matches_any_glob(&rel_posix, exclude_globs) {
            continue;
        }
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("mkdir {}: {e}", target.display()))?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            fs::copy(entry.path(), &target)
                .map_err(|e| format!("copy {} -> {}: {e}", entry.path().display(), target.display()))?;
        }
    }
    Ok(())
}

pub fn snapshot_save(
    vault: &Path,
    profile_id: &str,
    game_id: &str,
    source_dir: &Path,
    exclude_globs: &[String],
    peer_id: &str,
    corruption_guard: bool,
) -> Result<Value, String> {
    let profile_id = validate_id(profile_id, "profile_id")?;
    let game_id = validate_id(game_id, "game_id")?;
    let audit = audit_save_dir(source_dir, exclude_globs);
    if !audit.exists || audit.file_count == 0 {
        return Err(format!(
            "cannot snapshot '{}': no save files found",
            source_dir.display()
        ));
    }
    if corruption_guard && !audit.zero_byte_files.is_empty() {
        return Err(format!(
            "corruption_guard blocked snapshot: zero-byte file(s) {:?}",
            audit.zero_byte_files
        ));
    }

    let prev = read_manifest(vault, profile_id, game_id);
    let rev_seq = prev.as_ref().map(|m| m.revision_seq + 1).unwrap_or(1);
    let parent_hash = prev.as_ref().map(|m| m.content_blake3.clone());
    let tree_hash = audit.tree_blake3.clone().unwrap_or_default();
    let short_hash: String = tree_hash.chars().take(12).collect();
    let ts = chrono::Utc::now().timestamp();
    let gen_path = vault_generations_dir(vault, profile_id, game_id)
        .join(format!("{ts}_{short_hash}.bkp"));

    let summary: BundleSummary =
        bundle::pack_directory(source_dir, game_id, profile_id, exclude_globs, &gen_path)?;

    let canonical_save = vault_save_dir(vault, profile_id, game_id);
    if canonical_save != source_dir {
        let same_canon = fs::canonicalize(&canonical_save).ok() == fs::canonicalize(source_dir).ok();
        if !same_canon {
            copy_dir_tree(source_dir, &canonical_save, exclude_globs)?;
        }
    }

    let manifest = SaveManifest {
        profile_id: profile_id.to_string(),
        game_id: game_id.to_string(),
        revision_seq: rev_seq,
        parent_revision_hash: parent_hash,
        content_blake3: tree_hash.clone(),
        file_count: summary.file_count,
        total_bytes: summary.total_uncompressed_bytes,
        non_zero_entropy_bytes: summary.non_zero_entropy_bytes,
        bundle_path: gen_path.to_string_lossy().to_string(),
        bundle_blake3: summary.archive_blake3.clone(),
        updated_by_peer: peer_id.to_string(),
        updated_at_utc: chrono::Utc::now().to_rfc3339(),
    };

    let m_path = vault_manifest_path(vault, profile_id, game_id);
    if let Some(parent) = m_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp = m_path.with_extension("json.tmp");
    fs::write(
        &tmp,
        serde_json::to_string_pretty(&manifest)
            .unwrap_or_default()
            .as_bytes(),
    )
    .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &m_path).map_err(|e| format!("commit {}: {e}", m_path.display()))?;

    Ok(json!({
        "ok": true,
        "manifest": manifest,
        "bundle_summary": summary,
    }))
}

/// Mirrors an identical `HRPCBK01` save bundle from `source_manifest` into `target_profile_id`
/// (used for `CoopSaveMode::SharedMirror` PC games where one save file holds shared co-op progress).
pub fn mirror_snapshot_to_profile(
    vault: &Path,
    source_manifest: &SaveManifest,
    target_profile_id: &str,
    peer_id: &str,
) -> Result<Value, String> {
    let target_profile = validate_id(target_profile_id, "profile_id")?;
    let game_id = validate_id(&source_manifest.game_id, "game_id")?;
    if target_profile == source_manifest.profile_id {
        return Ok(json!({
            "ok": true,
            "profile_id": target_profile,
            "skipped_same_source": true,
            "manifest": source_manifest,
        }));
    }

    ensure_profile_exists(vault, target_profile, None, Some("friend"))?;

    let src_bundle = PathBuf::from(&source_manifest.bundle_path);
    if !src_bundle.is_file() {
        return Err(format!(
            "source bundle missing for mirror: {}",
            src_bundle.display()
        ));
    }
    let prev = read_manifest(vault, target_profile, game_id);
    let rev_seq = prev.as_ref().map(|m| m.revision_seq + 1).unwrap_or(1);
    let parent_hash = prev.as_ref().map(|m| m.content_blake3.clone());
    let short_hash: String = source_manifest.content_blake3.chars().take(12).collect();
    let ts = chrono::Utc::now().timestamp();
    let gen_dir = vault_generations_dir(vault, target_profile, game_id);
    fs::create_dir_all(&gen_dir).map_err(|e| format!("mkdir {}: {e}", gen_dir.display()))?;
    let dst_bundle = gen_dir.join(format!("{ts}_{short_hash}_mirror.bkp"));
    fs::copy(&src_bundle, &dst_bundle).map_err(|e| {
        format!(
            "copy mirror bundle {} -> {}: {e}",
            src_bundle.display(),
            dst_bundle.display()
        )
    })?;

    let canonical_save = vault_save_dir(vault, target_profile, game_id);
    fs::create_dir_all(&canonical_save)
        .map_err(|e| format!("mkdir {}: {e}", canonical_save.display()))?;
    let _header = bundle::unpack_bundle(&dst_bundle, &canonical_save)?;

    let mirrored = SaveManifest {
        profile_id: target_profile.to_string(),
        game_id: game_id.to_string(),
        revision_seq: rev_seq,
        parent_revision_hash: parent_hash,
        content_blake3: source_manifest.content_blake3.clone(),
        file_count: source_manifest.file_count,
        total_bytes: source_manifest.total_bytes,
        non_zero_entropy_bytes: source_manifest.non_zero_entropy_bytes,
        bundle_path: dst_bundle.to_string_lossy().to_string(),
        bundle_blake3: source_manifest.bundle_blake3.clone(),
        updated_by_peer: peer_id.to_string(),
        updated_at_utc: chrono::Utc::now().to_rfc3339(),
    };
    let m_path = vault_manifest_path(vault, target_profile, game_id);
    if let Some(parent) = m_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp = m_path.with_extension("json.tmp");
    fs::write(
        &tmp,
        serde_json::to_string_pretty(&mirrored)
            .unwrap_or_default()
            .as_bytes(),
    )
    .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &m_path).map_err(|e| format!("commit {}: {e}", m_path.display()))?;

    Ok(json!({
        "ok": true,
        "profile_id": target_profile,
        "mirrored_from": source_manifest.profile_id,
        "manifest": mirrored,
    }))
}
