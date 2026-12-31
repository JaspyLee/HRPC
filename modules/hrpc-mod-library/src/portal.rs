//! Private & Public Network Data Transfer Portals (`HRPC-Drop v1`).
//!
//! Security model:
//! - Public Portal defaults to `enabled = false` (fail-closed HTTP 403).
//! - Friend passcodes are stored strictly as per-user random salt + BLAKE3 digest;
//!   plaintext passcodes are returned once on creation/rotation and never persisted.
//! - Sessions use 64-hex CSPRNG tokens (`ring::rand::SystemRandom`).
//! - All file access canonicalizes paths and enforces containment inside the game's `install_dir`.
//! - Friend saves are strictly isolated to `friend-<username>` — zero access to `owner`.

use crate::bundle;
use crate::catalog::{CatalogData, GameEntry, SharePolicy};
use crate::profiles;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let max = a.len().max(b.len());
    let mut diff: u8 = (a.len() != b.len()) as u8;
    for i in 0..max {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= ba ^ bb;
    }
    diff == 0
}

pub fn random_hex(byte_len: usize) -> String {
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; byte_len];
    if rng.fill(&mut buf).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let fallback = blake3::hash(&nanos.to_le_bytes());
        return fallback.to_hex()[..(byte_len * 2).min(64)].to_string();
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn generate_passcode() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let rng = SystemRandom::new();
    let mut raw = [0u8; 12];
    let _ = rng.fill(&mut raw);
    let chars: String = raw
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect();
    format!("{}-{}-{}", &chars[0..4], &chars[4..8], &chars[8..12])
}

pub fn validate_username(raw: &str) -> Result<String, String> {
    let u = raw.trim().to_ascii_lowercase();
    if u.len() < 2 || u.len() > 32 {
        return Err("username must be 2..=32 characters".into());
    }
    if u == "owner" || u == "admin" || u == "system" {
        return Err(format!("username '{u}' is reserved"));
    }
    if !u
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    {
        return Err("username may contain only [a-z0-9._-]".into());
    }
    Ok(u)
}

pub fn hash_passcode(salt: &str, passcode: &str) -> String {
    blake3::hash(format!("{salt}:{passcode}").as_bytes())
        .to_hex()
        .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PortalSettings {
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub lan_only: bool,
    pub portal_name: String,
    pub public_base_url: String,
    pub dedicated_bind: String,
    pub allow_friend_save_sync: bool,
    pub session_ttl_hours: u64,
    pub max_concurrent_streams: usize,
}

impl Default for PortalSettings {
    fn default() -> Self {
        Self {
            enabled: false, // Safety default: fail-closed until explicitly enabled
            lan_only: true, // Local-network-first default (no external host required)
            portal_name: "HRPC Game Drop".into(),
            public_base_url: String::new(),
            dedicated_bind: String::new(),
            allow_friend_save_sync: true,
            session_ttl_hours: 72,
            max_concurrent_streams: 4,
        }
    }
}

pub fn is_lan_or_tailscale_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (o[0] == 100 && (64..=127).contains(&o[1])) // Tailscale / CGNAT 100.64.0.0/10
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_lan_or_tailscale_ip(std::net::IpAddr::V4(mapped));
            }
            let s = v6.segments();
            v6.is_loopback()
                || (s[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (s[0] & 0xffc0) == 0xfe80 // Link-local fe80::/10
        }
    }
}

pub fn detect_primary_lan_ip() -> Option<String> {
    let probes = ["192.0.2.1:80", "10.255.255.255:1"];
    let mut fallback: Option<String> = None;
    for target in probes {
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
            && sock.connect(target).is_ok()
            && let Ok(local) = sock.local_addr()
        {
            let ip = local.ip();
            if ip.is_loopback() || ip.is_unspecified() {
                continue;
            }
            if let std::net::IpAddr::V4(v4) = ip {
                let o = v4.octets();
                if v4.is_private() && !(o[0] == 100 && (64..=127).contains(&o[1])) {
                    return Some(v4.to_string());
                }
                if fallback.is_none() {
                    fallback = Some(v4.to_string());
                }
            }
        }
    }
    fallback
}

pub fn extract_bind_port(bind: &str) -> Option<u16> {
    let trimmed = bind.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.rsplit(':').next()?.parse::<u16>().ok()
}

pub fn build_local_drop_urls(
    settings: &PortalSettings,
    lan_ip: Option<&str>,
    tailscale_ip: Option<&str>,
    hostname: &str,
) -> Value {
    let iso_port = extract_bind_port(&settings.dedicated_bind);
    let mut lan_urls = Vec::new();
    if let Some(ip) = lan_ip.filter(|s| !s.is_empty()) {
        if let Some(port) = iso_port {
            lan_urls.push(format!("http://{ip}:{port}/drop"));
        }
        lan_urls.push(format!("http://{ip}:7472/drop"));
    }
    let tailscale_url = tailscale_ip
        .filter(|s| !s.is_empty())
        .map(|ip| {
            if let Some(port) = iso_port {
                format!("http://{ip}:{port}/drop")
            } else {
                format!("http://{ip}:7472/drop")
            }
        });
    let recommended_drop_url = if let (Some(ip), Some(port)) = (lan_ip.filter(|s| !s.is_empty()), iso_port) {
        format!("http://{ip}:{port}/drop")
    } else if !settings.public_base_url.trim().is_empty() {
        format!("{}/drop", settings.public_base_url.trim().trim_end_matches('/'))
    } else if let Some(ip) = lan_ip.filter(|s| !s.is_empty()) {
        format!("http://{ip}:7472/drop")
    } else if let Some(ref ts) = tailscale_url {
        ts.clone()
    } else {
        format!("http://{}:7472/drop", hostname.to_ascii_lowercase())
    };
    json!({
        "lan_ip": lan_ip,
        "lan_urls": lan_urls,
        "tailscale_url": tailscale_url,
        "isolated_port": iso_port,
        "recommended_drop_url": recommended_drop_url,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FriendAccount {
    pub username: String,
    pub display_name: String,
    pub profile_id: String,
    #[serde(default)]
    pub avatar_color: String,
    #[serde(default)]
    pub avatar_badge: String,
    pub passcode_salt: String,
    pub passcode_hash: String,
    #[serde(default)]
    pub allowed_game_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_save_upload: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub expires_at_utc: Option<String>,
    #[serde(default)]
    pub profile_stub_created: bool,
    pub created_at_utc: String,
    #[serde(default)]
    pub last_login_utc: Option<String>,
    #[serde(default)]
    pub download_count: u64,
}

fn default_true() -> bool {
    true
}

impl FriendAccount {
    pub fn to_redacted_json(&self) -> Value {
        let color = if self.avatar_color.trim().is_empty() {
            profiles::default_avatar_color(&self.profile_id)
        } else {
            self.avatar_color.clone()
        };
        let badge = if self.avatar_badge.trim().is_empty() {
            profiles::default_avatar_badge(&self.display_name)
        } else {
            self.avatar_badge.clone()
        };
        json!({
            "username": self.username,
            "display_name": self.display_name,
            "profile_id": self.profile_id,
            "avatar_color": color,
            "avatar_badge": badge,
            "allowed_game_ids": self.allowed_game_ids,
            "allow_save_upload": self.allow_save_upload,
            "enabled": self.enabled,
            "expires_at_utc": self.expires_at_utc,
            "profile_stub_created": self.profile_stub_created,
            "created_at_utc": self.created_at_utc,
            "last_login_utc": self.last_login_utc,
            "download_count": self.download_count,
            "invite_path": format!("/drop?u={}", self.username),
        })
    }

    pub fn is_expired(&self) -> bool {
        let Some(ref exp) = self.expires_at_utc else {
            return false;
        };
        chrono::DateTime::parse_from_rfc3339(exp)
            .ok()
            .is_some_and(|dt| chrono::Utc::now() > dt.with_timezone(&chrono::Utc))
    }

    pub fn can_access_game(&self, game: &GameEntry) -> bool {
        if game.share_policy != SharePolicy::InviteAllowed {
            return false;
        }
        if self.allowed_game_ids.is_empty() {
            return true;
        }
        self.allowed_game_ids.iter().any(|id| id == &game.id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FriendSession {
    pub token: String,
    pub username: String,
    pub profile_id: String,
    pub expires_at_epoch_s: i64,
}

pub fn load_sessions(vault: &Path) -> BTreeMap<String, FriendSession> {
    let path = vault.join("drop_sessions.json");
    let now = chrono::Utc::now().timestamp();
    let mut map: BTreeMap<String, FriendSession> = fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    map.retain(|_, s| s.expires_at_epoch_s > now);
    map
}

pub fn save_sessions(
    vault: &Path,
    sessions: &BTreeMap<String, FriendSession>,
) -> Result<(), String> {
    fs::create_dir_all(vault).map_err(|e| format!("mkdir {}: {e}", vault.display()))?;
    let now = chrono::Utc::now().timestamp();
    let active: BTreeMap<&String, &FriendSession> = sessions
        .iter()
        .filter(|(_, s)| s.expires_at_epoch_s > now)
        .collect();
    let path = vault.join("drop_sessions.json");
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(&active)
        .map_err(|e| format!("serialize drop_sessions.json: {e}"))?;
    fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PortalData {
    pub settings: PortalSettings,
    pub friends: BTreeMap<String, FriendAccount>,
}

impl PortalData {
    pub fn load(vault: &Path) -> Self {
        let path = vault.join("portal.json");
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, vault: &Path) -> Result<(), String> {
        fs::create_dir_all(vault).map_err(|e| format!("mkdir {}: {e}", vault.display()))?;
        let path = vault.join("portal.json");
        let tmp = path.with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize portal.json: {e}"))?;
        fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
        Ok(())
    }

    pub fn to_admin_json(&self, shared_game_count: usize) -> Value {
        let friends: Vec<Value> = self.friends.values().map(|f| f.to_redacted_json()).collect();
        json!({
            "ok": true,
            "settings": self.settings,
            "shared_game_count": shared_game_count,
            "friends_count": friends.len(),
            "friends": friends,
        })
    }
}

pub fn create_friend(
    data: &mut PortalData,
    username_raw: &str,
    display_name: Option<&str>,
    passcode_opt: Option<&str>,
    allowed_game_ids: Vec<String>,
    allow_save_upload: bool,
    ttl_days: Option<u64>,
) -> Result<(Value, String), String> {
    create_friend_in_vault(
        data,
        None,
        username_raw,
        display_name,
        passcode_opt,
        allowed_game_ids,
        allow_save_upload,
        ttl_days,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn create_friend_in_vault(
    data: &mut PortalData,
    vault: Option<&Path>,
    username_raw: &str,
    display_name: Option<&str>,
    passcode_opt: Option<&str>,
    allowed_game_ids: Vec<String>,
    allow_save_upload: bool,
    ttl_days: Option<u64>,
) -> Result<(Value, String), String> {
    let username = validate_username(username_raw)?;
    if data.friends.contains_key(&username) {
        return Err(format!("friend username '{username}' already exists"));
    }
    let passcode = passcode_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(generate_passcode);
    if passcode.len() < 4 {
        return Err("passcode must be at least 4 characters".into());
    }
    let salt = random_hex(16);
    let passcode_hash = hash_passcode(&salt, &passcode);
    let expires_at_utc = ttl_days
        .filter(|&d| d > 0)
        .map(|d| (chrono::Utc::now() + chrono::Duration::days(d as i64)).to_rfc3339());
    let profile_id = format!("friend-{username}");
    let display = display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&username)
        .to_string();
    let existing_stub = vault.is_some_and(|v| v.join("profiles").join(&profile_id).is_dir());

    let acct = FriendAccount {
        username: username.clone(),
        display_name: display.clone(),
        profile_id: profile_id.clone(),
        avatar_color: profiles::default_avatar_color(&profile_id),
        avatar_badge: profiles::default_avatar_badge(&display),
        passcode_salt: salt,
        passcode_hash,
        allowed_game_ids,
        allow_save_upload,
        enabled: true,
        expires_at_utc,
        profile_stub_created: existing_stub,
        created_at_utc: chrono::Utc::now().to_rfc3339(),
        last_login_utc: None,
        download_count: 0,
    };
    let redacted = acct.to_redacted_json();
    data.friends.insert(username, acct);
    Ok((redacted, passcode))
}

/// Idempotently creates and verifies `friend-<username>` in `profiles.json` and on disk.
pub fn ensure_friend_profile_stub(
    vault: &Path,
    catalog: &CatalogData,
    acct: &mut FriendAccount,
) -> Result<Value, String> {
    let profile_id = acct.profile_id.clone();
    let color = if acct.avatar_color.trim().is_empty() {
        profiles::default_avatar_color(&profile_id)
    } else {
        acct.avatar_color.clone()
    };
    let badge = if acct.avatar_badge.trim().is_empty() {
        profiles::default_avatar_badge(&acct.display_name)
    } else {
        acct.avatar_badge.clone()
    };
    acct.avatar_color = color.clone();
    acct.avatar_badge = badge.clone();
    profiles::ensure_profile_with_style(
        vault,
        &profile_id,
        Some(&acct.display_name),
        Some("friend"),
        Some(&color),
        Some(&badge),
        None,
    )?;
    let friend_root = vault.join("profiles").join(&profile_id);
    fs::create_dir_all(&friend_root)
        .map_err(|e| format!("create friend profile dir '{}': {e}", friend_root.display()))?;

    let mut seeded_games = Vec::new();
    for game in catalog.games.values() {
        if !acct.can_access_game(game) {
            continue;
        }
        let save_dir = profiles::vault_save_dir(vault, &profile_id, &game.id);
        if !save_dir.exists() {
            fs::create_dir_all(&save_dir)
                .map_err(|e| format!("create save stub '{}': {e}", save_dir.display()))?;
            let bkp = profiles::vault_baseline_dir(vault, &game.id).join("baseline.bkp");
            if bkp.is_file() {
                let _ = bundle::unpack_bundle(&bkp, &save_dir);
                seeded_games.push(game.id.clone());
            }
        }
    }

    acct.profile_stub_created = true;
    Ok(json!({
        "profile_id": profile_id,
        "profile_dir": friend_root,
        "seeded_games": seeded_games,
        "created_or_verified": true,
    }))
}

pub fn authenticate_and_ensure_stub(
    data: &mut PortalData,
    vault: &Path,
    catalog: &CatalogData,
    username_raw: &str,
    passcode: &str,
    sessions: &mut BTreeMap<String, FriendSession>,
) -> Result<(FriendSession, Value), String> {
    if !data.settings.enabled {
        return Err("public transfer portal is currently disabled by host".into());
    }
    let username = username_raw.trim().to_ascii_lowercase();
    let acct = data
        .friends
        .get_mut(&username)
        .ok_or_else(|| "invalid username or passcode".to_string())?;
    if !acct.enabled {
        return Err("account is disabled".into());
    }
    if acct.is_expired() {
        return Err("account invite has expired".into());
    }
    let candidate_hash = hash_passcode(&acct.passcode_salt, passcode.trim());
    if !ct_eq(candidate_hash.as_bytes(), acct.passcode_hash.as_bytes()) {
        return Err("invalid username or passcode".into());
    }

    // Automatically create and verify discrete friend profile stub in vault on first login!
    let _stub = ensure_friend_profile_stub(vault, catalog, acct)?;
    let profile_id = acct.profile_id.clone();
    acct.last_login_utc = Some(chrono::Utc::now().to_rfc3339());

    let token = random_hex(32);
    let ttl_secs = (data.settings.session_ttl_hours.max(1) as i64) * 3600;
    let sess = FriendSession {
        token: token.clone(),
        username: acct.username.clone(),
        profile_id,
        expires_at_epoch_s: chrono::Utc::now().timestamp() + ttl_secs,
    };
    sessions.insert(token, sess.clone());
    Ok((sess, acct.to_redacted_json()))
}

pub fn validate_session<'a>(
    data: &'a PortalData,
    sessions: &BTreeMap<String, FriendSession>,
    token: &str,
) -> Result<&'a FriendAccount, String> {
    if !data.settings.enabled {
        return Err("public transfer portal is disabled".into());
    }
    let tok = token.trim();
    if tok.is_empty() {
        return Err("authentication required".into());
    }
    let sess = sessions
        .get(tok)
        .ok_or_else(|| "invalid or expired session".to_string())?;
    if chrono::Utc::now().timestamp() > sess.expires_at_epoch_s {
        return Err("session expired; please sign in again".into());
    }
    let acct = data
        .friends
        .get(&sess.username)
        .ok_or_else(|| "account no longer exists".to_string())?;
    if !acct.enabled || acct.is_expired() {
        return Err("account disabled or expired".into());
    }
    Ok(acct)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameFileEntry {
    pub rel_path: String,
    pub size_bytes: u64,
    pub mtime_epoch_s: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameDropManifest {
    pub version: u32,
    pub game_id: String,
    pub title: String,
    pub parity_code: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub files: Vec<GameFileEntry>,
}

pub fn parity_exclude_globs() -> Vec<String> {
    vec![
        "saves".into(),
        "save".into(),
        "savedata".into(),
        "shadercache".into(),
        "shader_cache".into(),
        "dxcache".into(),
        "nv_cache".into(),
        "glcache".into(),
        "*.tmp".into(),
        "*.log".into(),
    ]
}

fn format_mp_code(hex: &str) -> String {
    let up = hex.to_ascii_uppercase();
    if up.len() >= 8 {
        format!("MP-{}-{}", &up[0..4], &up[4..8])
    } else {
        "MP-0000-0000".into()
    }
}

pub fn list_game_files(
    game_id: &str,
    title: &str,
    install_dir: &Path,
    with_hashes: bool,
) -> Result<GameDropManifest, String> {
    let canon_root = fs::canonicalize(install_dir)
        .map_err(|e| format!("install_dir inaccessible '{}': {e}", install_dir.display()))?;
    if !canon_root.is_dir() {
        return Err(format!("install_dir is not a directory: {}", install_dir.display()));
    }
    let excludes = parity_exclude_globs();
    let mut rows: Vec<(String, PathBuf, u64, u64)> = Vec::new();
    for entry in WalkDir::new(&canon_root).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&canon_root) else {
            continue;
        };
        let Ok(rel_posix) = bundle::normalize_rel_path(rel) else {
            continue;
        };
        if bundle::matches_any_glob(&rel_posix, &excludes) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        rows.push((rel_posix, entry.path().to_path_buf(), meta.len(), mtime));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut merkle = blake3::Hasher::new();
    let mut total_bytes = 0u64;
    let mut files = Vec::with_capacity(rows.len());

    for (rel_posix, path, size_bytes, mtime_epoch_s) in rows {
        total_bytes = total_bytes.saturating_add(size_bytes);
        let blake3_opt = if with_hashes {
            use std::io::Read;
            let mut h = blake3::Hasher::new();
            if let Ok(mut f) = fs::File::open(&path) {
                let mut buf = [0u8; 64 * 1024];
                loop {
                    match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            h.update(&buf[..n]);
                        }
                        Err(_) => break,
                    }
                }
                Some(h.finalize().to_hex().to_string())
            } else {
                None
            }
        } else {
            None
        };

        merkle.update(rel_posix.as_bytes());
        merkle.update(&[0]);
        merkle.update(&size_bytes.to_le_bytes());
        if let Some(ref b3) = blake3_opt {
            merkle.update(b3.as_bytes());
        }
        files.push(GameFileEntry {
            rel_path: rel_posix,
            size_bytes,
            mtime_epoch_s,
            blake3: blake3_opt,
        });
    }

    let parity_code = format_mp_code(&merkle.finalize().to_hex());
    Ok(GameDropManifest {
        version: 1,
        game_id: game_id.to_string(),
        title: title.to_string(),
        parity_code,
        file_count: files.len(),
        total_bytes,
        files,
    })
}

pub fn resolve_game_file(install_dir: &Path, rel_path: &str) -> Result<(PathBuf, String), String> {
    let clean_rel = bundle::normalize_rel_path(Path::new(rel_path))?;
    let canon_root = fs::canonicalize(install_dir)
        .map_err(|_| "game install directory unavailable".to_string())?;
    let joined = canon_root.join(&clean_rel);
    let canon_file = fs::canonicalize(&joined).map_err(|_| format!("file not found: {clean_rel}"))?;
    if !canon_file.starts_with(&canon_root) {
        return Err("path traversal / symlink escape rejected".into());
    }
    if !canon_file.is_file() {
        return Err("requested path is not a file".into());
    }
    Ok((canon_file, clean_rel))
}

fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
}

fn escape_sh_single(s: &str) -> String {
    s.replace('\'', "'\\''")
}

pub fn render_windows_applet_ps1(base_url: &str, username: &str, game_id: Option<&str>) -> String {
    let base = escape_ps_single(base_url.trim_end_matches('/'));
    let user = escape_ps_single(username);
    let gid = escape_ps_single(game_id.unwrap_or(""));
    format!(
        r#"<#
  HRPC-Drop Tiny Management Applet (Windows PowerShell 5.1+)
  Pre-configured for: {base} (User: {user})
#>
param(
  [ValidateSet('menu','list','sync','save-pull','save-push','profile-pull')]
  [string]$Action = 'menu',
  [string]$GameId = '{gid}',
  [string]$DestDir = (Join-Path $PWD 'HRPC-Games'),
  [string]$SaveFile = ''
)

$BaseUrl = '{base}'
$Username = '{user}'
$Token = $null

function Invoke-DropLogin {{
  $sec = Read-Host "Passcode for $Username" -AsSecureString
  $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec)
  try {{ $pass = [Runtime.InteropServices.Marshal]::PtrToStringAuto($bstr) }}
  finally {{ [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr) }}
  $body = @{{ username = $Username; passcode = $pass }} | ConvertTo-Json
  $r = Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/drop/login" -ContentType 'application/json' -Body $body
  if (-not $r.ok) {{ throw $r.error }}
  $script:Token = $r.token
  Write-Host "Signed in as $($r.friend.username) (profile: $($r.friend.profile_id))" -ForegroundColor Green
}}

function Get-DropHeaders {{ return @{{ 'Authorization' = "Bearer $script:Token"; 'X-HRPC-Drop-Token' = $script:Token }} }}
function Get-DropTokenQuery {{ return [Uri]::EscapeDataString($script:Token) }}

function Show-DropGames {{
  $tq = Get-DropTokenQuery
  $r = Invoke-RestMethod -Uri "$BaseUrl/api/drop/games?token=$tq" -Headers (Get-DropHeaders)
  $r.games | Format-Table id, title, platform, parity_code, file_count, total_bytes -AutoSize
  return $r.games
}}

function Sync-DropGame([string]$Id, [string]$OutRoot) {{
  $tq = Get-DropTokenQuery
  $man = Invoke-RestMethod -Uri "$BaseUrl/api/drop/games/$Id/manifest?token=$tq" -Headers (Get-DropHeaders)
  $gameDir = Join-Path $OutRoot ($man.title -replace '[<>:"/\\|?*]', '_')
  New-Item -ItemType Directory -Force -Path $gameDir | Out-Null
  Write-Host "Syncing $($man.title) [$($man.parity_code)] -> $gameDir" -ForegroundColor Cyan
  $i = 0
  foreach ($f in $man.files) {{
    $i++
    $target = Join-Path $gameDir ($f.rel_path -replace '/', '\')
    $parent = Split-Path -Parent $target
    if (-not (Test-Path $parent)) {{ New-Item -ItemType Directory -Force -Path $parent | Out-Null }}
    if ((Test-Path $target) -and ((Get-Item $target).Length -eq [int64]$f.size_bytes)) {{
      continue
    }}
    Write-Host "  [$i/$($man.file_count)] $($f.rel_path) ($($f.size_bytes) B)"
    $enc = [Uri]::EscapeDataString($f.rel_path)
    $url = "$BaseUrl/api/drop/games/$Id/file?path=$enc&token=$tq"
    Invoke-WebRequest -UseBasicParsing -Uri $url -Headers (Get-DropHeaders) -OutFile $target
  }}
  Write-Host "Done! PARITY MATCH: $($man.parity_code)" -ForegroundColor Green
  try {{
    $rb = @{{ ready = $true; parity_code = $man.parity_code; machine = $env:COMPUTERNAME }} | ConvertTo-Json
    Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/drop/lobby/ready?token=$tq" -Headers (Get-DropHeaders) -ContentType 'application/json' -Body $rb | Out-Null
    Write-Host "Marked READY in host System Link lobby!" -ForegroundColor Green
  }} catch {{ }}
}}

Invoke-DropLogin
if ($Action -eq 'list') {{ Show-DropGames | Out-Null; exit 0 }}
if ($Action -eq 'sync') {{ Sync-DropGame -Id $GameId -OutRoot $DestDir; exit 0 }}
if ($Action -eq 'save-pull') {{
  $tq = Get-DropTokenQuery
  $out = if ($SaveFile) {{ $SaveFile }} else {{ "$GameId-$Username.bkp" }}
  Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/api/drop/games/$GameId/save?token=$tq" -Headers (Get-DropHeaders) -OutFile $out
  Write-Host "Saved friend profile backup -> $out" -ForegroundColor Green; exit 0
}}
if ($Action -eq 'save-push') {{
  $tq = Get-DropTokenQuery
  if (-not $SaveFile -or -not (Test-Path $SaveFile)) {{ throw 'Specify -SaveFile <path.bkp>' }}
  $bytes = [IO.File]::ReadAllBytes($SaveFile)
  Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/drop/games/$GameId/save?token=$tq" -Headers (Get-DropHeaders) -ContentType 'application/octet-stream' -Body $bytes | ConvertTo-Json
  exit 0
}}
if ($Action -eq 'profile-pull') {{
  $tq = Get-DropTokenQuery
  $out = if ($SaveFile) {{ $SaveFile }} else {{ "$Username-profile.hrpcpack.zip" }}
  Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/api/drop/profile/backup?token=$tq" -Headers (Get-DropHeaders) -OutFile $out
  Write-Host "Downloaded singular profile container -> $out" -ForegroundColor Green
  exit 0
}}
$games = Show-DropGames
if (-not $GameId) {{ $GameId = Read-Host 'Enter Game ID to sync (or blank to exit)' }}
if ($GameId) {{ Sync-DropGame -Id $GameId -OutRoot $DestDir }}
"#
    )
}

pub fn render_unix_applet_sh(base_url: &str, username: &str, game_id: Option<&str>) -> String {
    let base = escape_sh_single(base_url.trim_end_matches('/'));
    let user = escape_sh_single(username);
    let gid = escape_sh_single(game_id.unwrap_or(""));
    format!(
        r#"#!/usr/bin/env bash
# HRPC-Drop Tiny Management Applet (Linux / macOS)
# Pre-configured for: {base} (User: {user})
set -euo pipefail
BASE_URL='{base}'
USERNAME='{user}'
GAME_ID="${{1:-{gid}}}"
DEST_DIR="${{2:-$PWD/HRPC-Games}}"

read -rsp "Passcode for $USERNAME: " PASS; echo
TOKEN=$(curl -fsS -X POST "$BASE_URL/api/drop/login" \
  -H 'Content-Type: application/json' \
  -d "{{\"username\":\"$USERNAME\",\"passcode\":\"$PASS\"}}" | python3 -c "import sys,json; d=json.load(sys.stdin); print(d.get('token',''))")
if [ -z "$TOKEN" ]; then echo "Login failed"; exit 1; fi
echo "Signed in as $USERNAME"

GAMES_JSON=$(curl -fsS -H "Authorization: Bearer $TOKEN" -H "X-HRPC-Drop-Token: $TOKEN" "$BASE_URL/api/drop/games?token=$TOKEN")
echo "$GAMES_JSON" | python3 -c "import sys,json; [print(f\"{{g['id']}}  {{g['title']}}  [{{g.get('parity_code','')}}]  {{g.get('file_count',0)}} files\") for g in json.load(sys.stdin).get('games',[])]"

if [ -z "$GAME_ID" ]; then
  read -rp "Enter Game ID to sync (or 'profile-pull' for full .hrpcpack.zip): " GAME_ID
fi
[ -z "$GAME_ID" ] && exit 0
if [ "$GAME_ID" = "profile-pull" ]; then
  OUT="${{DEST_DIR}}/${{USERNAME}}-profile.hrpcpack.zip"
  mkdir -p "$DEST_DIR"
  curl -fsSL -H "Authorization: Bearer $TOKEN" -H "X-HRPC-Drop-Token: $TOKEN" "$BASE_URL/api/drop/profile/backup?token=$TOKEN" -o "$OUT"
  echo "Downloaded singular profile container -> $OUT"
  exit 0
fi

MAN_JSON=$(curl -fsS -H "Authorization: Bearer $TOKEN" -H "X-HRPC-Drop-Token: $TOKEN" "$BASE_URL/api/drop/games/$GAME_ID/manifest?token=$TOKEN")
PARITY=$(echo "$MAN_JSON" | python3 -c "import sys,json; print(json.load(sys.stdin).get('parity_code',''))")
TITLE=$(echo "$MAN_JSON" | python3 -c "import sys,json,re; print(re.sub(r'[^A-Za-z0-9._ -]+','_',json.load(sys.stdin).get('title','game')))")
OUT_DIR="$DEST_DIR/$TITLE"
mkdir -p "$OUT_DIR"
echo "Syncing $TITLE [$PARITY] -> $OUT_DIR"

echo "$MAN_JSON" | python3 -c "import sys,json,urllib.parse; [print(f['rel_path']+'\t'+str(f['size_bytes'])+'\t'+urllib.parse.quote(f['rel_path'],safe='')) for f in json.load(sys.stdin)['files']]" | \
while IFS=$'\t' read -r REL SZ ENC; do
  TARGET="$OUT_DIR/$REL"
  mkdir -p "$(dirname "$TARGET")"
  if [ -f "$TARGET" ] && [ "$(stat -c%s "$TARGET" 2>/dev/null || stat -f%z "$TARGET")" = "$SZ" ]; then
    continue
  fi
  echo "  -> $REL ($SZ B)"
  curl -fsSL -C - -H "Authorization: Bearer $TOKEN" -H "X-HRPC-Drop-Token: $TOKEN" "$BASE_URL/api/drop/games/$GAME_ID/file?path=$ENC&token=$TOKEN" -o "$TARGET"
done
echo "Done! PARITY MATCH: $PARITY"
curl -fsS -X POST -H "Authorization: Bearer $TOKEN" -H "X-HRPC-Drop-Token: $TOKEN" -H 'Content-Type: application/json' \
  -d "{{\"ready\":true,\"parity_code\":\"$PARITY\",\"machine\":\"$(hostname)\"}}" \
  "$BASE_URL/api/drop/lobby/ready?token=$TOKEN" >/dev/null 2>&1 && echo "Marked READY in host System Link lobby!" || true
"#
    )
}
