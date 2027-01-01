//! Portable cross-OS save path tokens and central SaveRedirector (NTFS junctions / POSIX symlinks).

use crate::bundle;
use crate::profiles::{self, vault_save_dir};
use crate::spool::validate_id;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedirectRecord {
    pub game_id: String,
    pub profile_id: String,
    pub original_path: String,
    pub canonical_target: String,
    pub link_kind: String, // "junction" | "symlink" | "copy_only"
    pub created_at_utc: String,
    pub active: bool,
}

fn env_var_nonempty(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

pub fn user_home_dir() -> PathBuf {
    env_var_nonempty("USERPROFILE")
        .or_else(|| env_var_nonempty("HOME"))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn local_appdata_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        env_var_nonempty("LOCALAPPDATA").unwrap_or_else(|| user_home_dir().join("AppData\\Local"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        env_var_nonempty("XDG_DATA_HOME")
            .unwrap_or_else(|| user_home_dir().join(".local/share"))
    }
}

pub fn appdata_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        env_var_nonempty("APPDATA").unwrap_or_else(|| user_home_dir().join("AppData\\Roaming"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        env_var_nonempty("XDG_CONFIG_HOME").unwrap_or_else(|| user_home_dir().join(".config"))
    }
}

pub fn documents_dir() -> PathBuf {
    user_home_dir().join("Documents")
}

pub fn saved_games_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        user_home_dir().join("Saved Games")
    }
    #[cfg(not(target_os = "windows"))]
    {
        local_appdata_dir().join("saved-games")
    }
}

pub fn public_documents_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        env_var_nonempty("PUBLIC")
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"))
            .join("Documents")
    }
    #[cfg(not(target_os = "windows"))]
    {
        user_home_dir().join("Public/Documents")
    }
}

pub fn programdata_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        env_var_nonempty("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        local_appdata_dir().join("programdata")
    }
}

/// Expands portable cross-OS save path tokens (`{LOCALAPPDATA}`, `{APPDATA}`, `{DOCUMENTS}`,
/// `{SAVED_GAMES}`, `{USERPROFILE}`, `{PUBLIC_DOCUMENTS}`, `{PROGRAMDATA}`, `{GAME_DIR}`).
pub fn expand_portable_template(
    template: &str,
    game_dir: Option<&Path>,
    proton_prefix: Option<&Path>,
) -> Result<PathBuf, String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err("empty save path template".into());
    }

    let (local_app, roaming_app, docs, saved_games, user_prof, pub_docs, prog_data) =
        if let Some(pfx) = proton_prefix {
            let pfx_user = pfx.join("drive_c/users/steamuser");
            (
                pfx_user.join("AppData/Local"),
                pfx_user.join("AppData/Roaming"),
                pfx_user.join("Documents"),
                pfx_user.join("Saved Games"),
                pfx_user,
                pfx.join("drive_c/users/Public/Documents"),
                pfx.join("drive_c/ProgramData"),
            )
        } else {
            (
                local_appdata_dir(),
                appdata_dir(),
                documents_dir(),
                saved_games_dir(),
                user_home_dir(),
                public_documents_dir(),
                programdata_dir(),
            )
        };

    let mut out = trimmed.to_string();
    let pairs: [(&str, PathBuf); 8] = [
        ("{LOCALAPPDATA}", local_app),
        ("{APPDATA}", roaming_app),
        ("{DOCUMENTS}", docs),
        ("{SAVED_GAMES}", saved_games),
        ("{USERPROFILE}", user_prof),
        ("{PUBLIC_DOCUMENTS}", pub_docs),
        ("{PROGRAMDATA}", prog_data),
        (
            "{GAME_DIR}",
            game_dir.map(Path::to_path_buf).unwrap_or_default(),
        ),
    ];

    for (tok, base) in pairs {
        if out.contains(tok) {
            if tok == "{GAME_DIR}" && game_dir.is_none() {
                return Err("template requires {GAME_DIR} but game install_dir is unset".into());
            }
            let base_str = base.to_string_lossy().to_string();
            out = out.replace(tok, &base_str);
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        out = out.replace('\\', "/");
    }
    #[cfg(target_os = "windows")]
    {
        out = out.replace('/', "\\");
    }

    Ok(PathBuf::from(out))
}

fn strip_prefix_ci<'a>(path: &Path, root: &Path) -> Option<String> {
    let p_str = path.to_string_lossy().replace('\\', "/");
    let r_str = root.to_string_lossy().replace('\\', "/");
    let p_clean = p_str.trim_end_matches('/');
    let r_clean = r_str.trim_end_matches('/');
    if r_clean.is_empty() {
        return None;
    }
    let p_low = p_clean.to_ascii_lowercase();
    let r_low = r_clean.to_ascii_lowercase();
    if p_low == r_low {
        return Some(String::new());
    }
    if p_low.starts_with(&format!("{r_low}/")) {
        return Some(p_clean[r_clean.len() + 1..].to_string());
    }
    None
}

/// Converts a concrete host path into a canonical portable `{TOKEN}/...` template when possible.
pub fn to_portable_template(abs_path: &Path, game_dir: Option<&Path>) -> String {
    let mut candidates: Vec<(&str, PathBuf)> = vec![
        ("{LOCALAPPDATA}", local_appdata_dir()),
        ("{APPDATA}", appdata_dir()),
        ("{SAVED_GAMES}", saved_games_dir()),
        ("{DOCUMENTS}", documents_dir()),
        ("{PUBLIC_DOCUMENTS}", public_documents_dir()),
        ("{PROGRAMDATA}", programdata_dir()),
        ("{USERPROFILE}", user_home_dir()),
    ];
    if let Some(gd) = game_dir {
        candidates.insert(0, ("{GAME_DIR}", gd.to_path_buf()));
    }
    for (tok, root) in candidates {
        if let Some(rel) = strip_prefix_ci(abs_path, &root) {
            return if rel.is_empty() {
                tok.to_string()
            } else {
                format!("{tok}/{rel}")
            };
        }
    }
    abs_path.to_string_lossy().replace('\\', "/")
}

/// Blocks redirecting shared OS/user roots (only leaf title-specific directories may be linked).
pub fn is_protected_shared_root(path: &Path) -> bool {
    let norm = path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if norm.is_empty() || norm == "/" || (norm.len() == 2 && norm.ends_with(':')) {
        return true;
    }
    let protected_roots = [
        local_appdata_dir(),
        local_appdata_dir().join("Low"),
        user_home_dir().join("AppData").join("LocalLow"),
        appdata_dir(),
        user_home_dir(),
        documents_dir(),
        documents_dir().join("My Games"),
        saved_games_dir(),
        public_documents_dir(),
        programdata_dir(),
    ];
    for r in protected_roots {
        let r_norm = r
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        if !r_norm.is_empty() && norm == r_norm {
            return true;
        }
    }
    if norm.ends_with("/appdata")
        || norm.ends_with("/appdata/local")
        || norm.ends_with("/appdata/locallow")
        || norm.ends_with("/appdata/roaming")
        || norm.ends_with("/documents")
        || norm.ends_with("/documents/my games")
        || norm.ends_with("/saved games")
        || norm.ends_with("/library/application support")
    {
        return true;
    }
    false
}

pub fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn create_os_link(expected_path: &Path, target: &Path, mode: &str) -> Result<String, String> {
    if mode.eq_ignore_ascii_case("copy_only") {
        return Ok("copy_only".into());
    }
    if let Some(parent) = expected_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create parent {}: {e}", parent.display()))?;
    }

    #[cfg(target_os = "windows")]
    {
        if mode.eq_ignore_ascii_case("symlink") {
            std::os::windows::fs::symlink_dir(target, expected_path)
                .map_err(|e| format!("windows symlink_dir failed: {e}"))?;
            return Ok("symlink".into());
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &expected_path.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("spawn mklink /J: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let msg = String::from_utf8_lossy(&out.stdout);
            return Err(format!("mklink /J failed: {} {}", msg.trim(), err.trim()));
        }
        Ok("junction".into())
    }

    #[cfg(unix)]
    {
        // Linux Flatpak / Pressure-Vessel sandbox check: if target isn't in STEAM_COMPAT_MOUNTS,
        // warn/fall back cleanly to copy_only instead of breaking sandboxed titles.
        if mode.eq_ignore_ascii_case("auto")
            && (std::env::var_os("FLATPAK_ID").is_some()
                || std::env::var_os("STEAM_COMPAT_MOUNTS").is_some_and(|v| {
                    let s = v.to_string_lossy();
                    !target.to_string_lossy().split(':').any(|_| {
                        s.split(':').any(|m| !m.is_empty() && target.starts_with(m))
                    })
                }))
        {
            return Ok("copy_only".into());
        }
        std::os::unix::fs::symlink(target, expected_path)
            .map_err(|e| format!("posix symlink failed: {e}"))?;
        Ok("symlink".into())
    }
}

fn remove_os_link(path: &Path) -> Result<(), String> {
    if !is_reparse_or_symlink(path) {
        return Err(format!(
            "refusing to remove '{}': not a junction or symlink",
            path.display()
        ));
    }
    #[cfg(target_os = "windows")]
    {
        // CRITICAL: Never call remove_dir_all on a junction; remove_dir removes only the reparse point.
        fs::remove_dir(path)
            .or_else(|_| fs::remove_file(path))
            .map_err(|e| format!("remove link {}: {e}", path.display()))
    }
    #[cfg(unix)]
    {
        fs::remove_file(path).map_err(|e| format!("remove symlink {}: {e}", path.display()))
    }
}

pub fn load_redirects(vault: &Path) -> Vec<RedirectRecord> {
    let path = vault.join("redirects.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_redirects(vault: &Path, records: &[RedirectRecord]) -> Result<(), String> {
    fs::create_dir_all(vault).map_err(|e| format!("mkdir {}: {e}", vault.display()))?;
    let path = vault.join("redirects.json");
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(records)
        .map_err(|e| format!("serialize redirects: {e}"))?;
    fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
    Ok(())
}

pub fn link_save_dir(
    vault: &Path,
    game_id: &str,
    profile_id: &str,
    expected_path: &Path,
    mode: &str,
    exclude_globs: &[String],
    peer_id: &str,
) -> Result<Value, String> {
    let game_id = validate_id(game_id, "game_id")?;
    let profile_id = validate_id(profile_id, "profile_id")?;
    if is_protected_shared_root(expected_path) {
        return Err(format!(
            "protected shared root '{}' cannot be redirected; select a leaf game save directory",
            expected_path.display()
        ));
    }

    let canonical_target = vault_save_dir(vault, profile_id, game_id);
    fs::create_dir_all(&canonical_target)
        .map_err(|e| format!("mkdir {}: {e}", canonical_target.display()))?;

    let mut quarantined_path: Option<PathBuf> = None;

    if is_reparse_or_symlink(expected_path) {
        let same_target =
            fs::canonicalize(expected_path).ok() == fs::canonicalize(&canonical_target).ok();
        if same_target {
            let rec = upsert_redirect_record(vault, game_id, profile_id, expected_path, &canonical_target, mode)?;
            return Ok(json!({
                "ok": true,
                "status": "AlreadyLinked",
                "redirect": rec,
            }));
        }
        remove_os_link(expected_path)?;
    } else if expected_path.exists() {
        let local_scan = bundle::hash_directory(expected_path, exclude_globs).ok();
        let target_scan = bundle::hash_directory(&canonical_target, exclude_globs).ok();
        let local_has_files = local_scan.as_ref().is_some_and(|s| s.file_count > 0);
        let target_has_files = target_scan.as_ref().is_some_and(|s| s.file_count > 0);

        if local_has_files {
            // Always take a pre-link generation snapshot first.
            let _ = profiles::snapshot_save(
                vault,
                profile_id,
                game_id,
                expected_path,
                exclude_globs,
                peer_id,
                true,
            );
            if !target_has_files {
                profiles::copy_dir_tree(expected_path, &canonical_target, exclude_globs)?;
            } else {
                // Veteran save already exists in central vault; move unexpected local folder to quarantine.
                let ts = chrono::Utc::now().timestamp();
                let q_dir = profiles::vault_quarantine_dir(vault, profile_id, game_id)
                    .join(format!("pre_link_{ts}"));
                profiles::copy_dir_tree(expected_path, &q_dir, &[])?;
                quarantined_path = Some(q_dir);
            }
        }
        fs::remove_dir_all(expected_path)
            .map_err(|e| format!("remove physical dir {}: {e}", expected_path.display()))?;
    }

    let link_kind = create_os_link(expected_path, &canonical_target, mode)?;
    if link_kind == "copy_only" {
        profiles::copy_dir_tree(&canonical_target, expected_path, exclude_globs)?;
    }

    let rec = upsert_redirect_record(
        vault,
        game_id,
        profile_id,
        expected_path,
        &canonical_target,
        &link_kind,
    )?;

    Ok(json!({
        "ok": true,
        "status": "Linked",
        "redirect": rec,
        "quarantined_path": quarantined_path,
    }))
}

fn upsert_redirect_record(
    vault: &Path,
    game_id: &str,
    profile_id: &str,
    expected_path: &Path,
    canonical_target: &Path,
    link_kind: &str,
) -> Result<RedirectRecord, String> {
    let mut records = load_redirects(vault);
    records.retain(|r| r.game_id != game_id);
    let rec = RedirectRecord {
        game_id: game_id.to_string(),
        profile_id: profile_id.to_string(),
        original_path: expected_path.to_string_lossy().to_string(),
        canonical_target: canonical_target.to_string_lossy().to_string(),
        link_kind: link_kind.to_string(),
        created_at_utc: chrono::Utc::now().to_rfc3339(),
        active: true,
    };
    records.push(rec.clone());
    save_redirects(vault, &records)?;
    Ok(rec)
}

pub fn unredirect_save_dir(vault: &Path, game_id: &str) -> Result<Value, String> {
    let game_id = validate_id(game_id, "game_id")?;
    let mut records = load_redirects(vault);
    let pos = records
        .iter()
        .position(|r| r.game_id == game_id && r.active)
        .ok_or_else(|| format!("no active redirect for '{game_id}'"))?;

    let rec = records[pos].clone();
    let orig = PathBuf::from(&rec.original_path);
    let target = PathBuf::from(&rec.canonical_target);

    if is_reparse_or_symlink(&orig) {
        remove_os_link(&orig)?;
    }
    if target.is_dir() {
        profiles::copy_dir_tree(&target, &orig, &[])?;
    } else {
        fs::create_dir_all(&orig).map_err(|e| format!("mkdir {}: {e}", orig.display()))?;
    }

    records[pos].active = false;
    save_redirects(vault, &records)?;

    Ok(json!({
        "ok": true,
        "status": "Unredirected",
        "game_id": game_id,
        "restored_path": orig,
    }))
}

pub fn switch_profile_redirect(
    vault: &Path,
    game_id: &str,
    new_profile_id: &str,
    mode: &str,
    exclude_globs: &[String],
    peer_id: &str,
) -> Result<Value, String> {
    let game_id = validate_id(game_id, "game_id")?;
    let new_profile_id = validate_id(new_profile_id, "profile_id")?;
    let records = load_redirects(vault);
    let rec = records
        .iter()
        .find(|r| r.game_id == game_id && r.active)
        .cloned()
        .ok_or_else(|| format!("game '{game_id}' does not have an active save redirect"))?;

    let old_target = PathBuf::from(&rec.canonical_target);
    if old_target.is_dir() {
        let _ = profiles::snapshot_save(
            vault,
            &rec.profile_id,
            game_id,
            &old_target,
            exclude_globs,
            peer_id,
            true,
        );
    }

    let new_target = vault_save_dir(vault, new_profile_id, game_id);
    fs::create_dir_all(&new_target).map_err(|e| format!("mkdir {}: {e}", new_target.display()))?;
    let new_scan = bundle::hash_directory(&new_target, exclude_globs).ok();
    if new_scan.is_none_or(|s| s.file_count == 0) {
        let baseline_bkp = profiles::vault_baseline_dir(vault, game_id).join("baseline.bkp");
        if baseline_bkp.is_file() {
            let _ = bundle::unpack_bundle(&baseline_bkp, &new_target);
        }
    }

    let orig = PathBuf::from(&rec.original_path);
    if is_reparse_or_symlink(&orig) {
        remove_os_link(&orig)?;
    } else if orig.is_dir() && rec.link_kind == "copy_only" {
        fs::remove_dir_all(&orig).map_err(|e| format!("clear copy_only dir: {e}"))?;
    }

    let link_kind = create_os_link(&orig, &new_target, mode)?;
    if link_kind == "copy_only" {
        profiles::copy_dir_tree(&new_target, &orig, exclude_globs)?;
    }
    let updated = upsert_redirect_record(vault, game_id, new_profile_id, &orig, &new_target, &link_kind)?;
    Ok(json!({
        "ok": true,
        "status": "ProfileSwitched",
        "redirect": updated,
    }))
}
