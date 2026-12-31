//! Discrete multi-user save profiles, generation snapshots, and corruption audits.

use crate::bundle::{self, BundleSummary, DirScanSummary};
use crate::spool::validate_id;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub id: String,
    pub display_name: String,
    pub kind: String, // "owner" | "friend" | "coop"
    pub created_at_utc: String,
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

fn load_profiles_unlocked(vault: &Path) -> Vec<ProfileInfo> {
    let path = vault.join("profiles.json");
    let mut profiles: Vec<ProfileInfo> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if !profiles.iter().any(|p| p.id == "owner") {
        profiles.insert(
            0,
            ProfileInfo {
                id: "owner".into(),
                display_name: "Owner".into(),
                kind: "owner".into(),
                created_at_utc: chrono::Utc::now().to_rfc3339(),
            },
        );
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
    let info = ProfileInfo {
        id: id.clone(),
        display_name: display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_string(),
        kind: kind_clean,
        created_at_utc: chrono::Utc::now().to_rfc3339(),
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
    let _g = PROFILES_IO_LOCK.lock();
    let id = validate_id(id, "profile_id")?.to_string();
    let mut profiles = load_profiles_unlocked(vault);
    if let Some(existing) = profiles.iter().find(|p| p.id == id) {
        return Ok(existing.clone());
    }
    let kind_clean = match kind.unwrap_or("friend").trim().to_ascii_lowercase().as_str() {
        "owner" => "owner",
        "coop" => "coop",
        _ => "friend",
    }
    .to_string();
    let info = ProfileInfo {
        id: id.clone(),
        display_name: display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_string(),
        kind: kind_clean,
        created_at_utc: chrono::Utc::now().to_rfc3339(),
    };
    profiles.push(info.clone());
    save_profiles_unlocked(vault, &profiles)?;
    Ok(info)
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
