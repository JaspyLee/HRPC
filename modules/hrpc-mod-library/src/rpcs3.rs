//! Generic RPCS3 (PlayStation 3) Library Scanner, Profile Bridge (`--user-id`),
//! RPCN Online Status Reader (no secrets!), and PS3 → Native Recomp Save-Porting Engine.

use crate::catalog::{
    CatalogData, CoopSaveMode, EmulatorHint, GameEntry, GameMetadata, ReadinessChecklist,
    RuntimeKind, SavePathSpec,
};
use crate::metadata;
use crate::profiles;
use crate::spool::validate_id;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// PS3 container metadata files stripped when porting raw save payloads to native PC recomps.
const PS3_CONTAINER_META_FILES: &[&str] = &[
    "PARAM.SFO",
    "PARAM.PFD",
    "ICON0.PNG",
    "ICON1.PAM",
    "PIC1.PNG",
    "SND0.AT3",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rpcs3User {
    pub user_id: String, // 8-digit e.g. "00000001"
    pub local_username: String,
    pub savedata_count: usize,
    pub trophy_count: usize,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rpcs3ProfileBinding {
    pub hrpc_profile_id: String,
    pub rpcs3_user_id: String,
    pub local_username: String,
    #[serde(default)]
    pub rpcn_npid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Rpcs3ProfileMap {
    pub mappings: BTreeMap<String, Rpcs3ProfileBinding>,
}

impl Rpcs3ProfileMap {
    pub fn load(vault: &Path) -> Self {
        let p = vault.join("rpcs3_profiles.json");
        fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, vault: &Path) -> Result<(), String> {
        fs::create_dir_all(vault).map_err(|e| format!("mkdir {}: {e}", vault.display()))?;
        let path = vault.join("rpcs3_profiles.json");
        let tmp = path.with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize rpcs3_profiles.json: {e}"))?;
        fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
        Ok(())
    }

    pub fn ensure_default_owner(&mut self, rpcs3_root: &Path) {
        if self.mappings.contains_key("owner") {
            return;
        }
        let users = list_rpcs3_users(rpcs3_root);
        let default_user = users
            .iter()
            .find(|u| u.user_id == "00000001")
            .or_else(|| users.first());
        let (uid, uname) = if let Some(u) = default_user {
            (u.user_id.clone(), u.local_username.clone())
        } else {
            ("00000001".to_string(), "Owner".to_string())
        };
        let rpcn_npid = read_rpcn_summary(rpcs3_root)["npid"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.mappings.insert(
            "owner".into(),
            Rpcs3ProfileBinding {
                hrpc_profile_id: "owner".into(),
                rpcs3_user_id: uid,
                local_username: uname,
                rpcn_npid,
            },
        );
    }
}

/// Pure-Rust parser for Sony PS3 `PARAM.SFO` files (`\0PSF` binary format).
pub fn parse_param_sfo(path: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(data) = fs::read(path) else {
        return out;
    };
    if data.len() < 20 || &data[0..4] != b"\x00PSF" {
        return out;
    }
    let key_off = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let data_off = u32::from_le_bytes([data[12], data[13], data[14], data[15]]) as usize;
    let count = u32::from_le_bytes([data[16], data[17], data[18], data[19]]) as usize;
    for i in 0..count {
        let base = 20 + i * 16;
        if base + 16 > data.len() {
            break;
        }
        let k_rel = u16::from_le_bytes([data[base], data[base + 1]]) as usize;
        let fmt = u16::from_le_bytes([data[base + 2], data[base + 3]]);
        let d_len = u32::from_le_bytes([data[base + 4], data[base + 5], data[base + 6], data[base + 7]]) as usize;
        let d_rel = u32::from_le_bytes([data[base + 12], data[base + 13], data[base + 14], data[base + 15]]) as usize;
        let k_start = key_off + k_rel;
        if k_start >= data.len() {
            continue;
        }
        let Some(k_nul) = data[k_start..].iter().position(|&b| b == 0) else {
            continue;
        };
        let key = String::from_utf8_lossy(&data[k_start..k_start + k_nul]).to_string();
        if fmt == 0x0204 {
            let d_start = data_off + d_rel;
            let d_end = (d_start + d_len).min(data.len());
            if d_start <= d_end {
                let raw = &data[d_start..d_end];
                let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                let val = String::from_utf8_lossy(&raw[..end])
                    .replace('\n', " ")
                    .trim()
                    .to_string();
                out.insert(key, val);
            }
        }
    }
    out
}

pub fn rpcs3_exe_path(root: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        root.join("rpcs3.exe")
    }
    #[cfg(not(target_os = "windows"))]
    {
        let bin = root.join("rpcs3");
        if bin.is_file() {
            bin
        } else {
            root.join("rpcs3.AppImage")
        }
    }
}

pub fn detect_rpcs3_root(configured: &str) -> Option<PathBuf> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if rpcs3_exe_path(&p).is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "windows")]
    let candidates: Vec<PathBuf> = vec![
        PathBuf::from(r"D:\LaunchBox\Emulators\RPCS3"),
        PathBuf::from(r"D:\Emulators\RPCS3"),
        PathBuf::from(r"C:\Emulators\RPCS3"),
        PathBuf::from(r"P:\Emulators\RPCS3"),
    ];
    #[cfg(not(target_os = "windows"))]
    let candidates: Vec<PathBuf> = {
        let home = std::env::var("HOME").unwrap_or_default();
        vec![
            PathBuf::from(format!("{home}/Emulators/RPCS3")),
            PathBuf::from(format!("{home}/.config/rpcs3")),
            PathBuf::from(format!("{home}/Applications/rpcs3")),
        ]
    };
    candidates.into_iter().find(|p| rpcs3_exe_path(p).is_file())
}

/// Reads ONLY non-secret RPCN metadata (`Host`, `NPID`) and global Net status.
/// Password and Token are strictly ignored and never returned.
pub fn read_rpcn_summary(rpcs3_root: &Path) -> Value {
    let mut host = String::new();
    let mut npid = String::new();
    if let Ok(raw) = fs::read_to_string(rpcs3_root.join("config").join("rpcn.yml")) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(v) = trimmed.strip_prefix("Host:") {
                host = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("NPID:") {
                npid = v.trim().to_string();
            }
            // Intentionally NEVER read Password: or Token:
        }
    }
    let mut global_psn = "Disconnected".to_string();
    let mut global_net = "Disconnected".to_string();
    if let Ok(raw) = fs::read_to_string(rpcs3_root.join("config").join("config.yml")) {
        let (n, p) = parse_net_status_from_yml(&raw);
        if let Some(x) = n {
            global_net = x;
        }
        if let Some(x) = p {
            global_psn = x;
        }
    }
    json!({
        "configured": !npid.is_empty(),
        "host": host,
        "npid": npid,
        "global_internet_enabled": global_net,
        "global_psn_status": global_psn,
        "note": "Each PC joining RPCN online play needs its own unique NPID; local couch co-op shares one PC.",
    })
}

fn parse_net_status_from_yml(raw: &str) -> (Option<String>, Option<String>) {
    let mut net_en = None;
    let mut psn = None;
    for line in raw.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Internet enabled:") {
            net_en = Some(v.trim().trim_matches('"').to_string());
        } else if let Some(v) = t.strip_prefix("PSN status:") {
            psn = Some(v.trim().trim_matches('"').to_string());
        }
    }
    (net_en, psn)
}

pub fn read_game_rpcn_enabled(rpcs3_root: &Path, title_id: &str) -> bool {
    let custom = rpcs3_root
        .join("config")
        .join("custom_configs")
        .join(format!("config_{title_id}.yml"));
    let src = if custom.is_file() {
        custom
    } else {
        rpcs3_root.join("config").join("config.yml")
    };
    let Ok(raw) = fs::read_to_string(src) else {
        return false;
    };
    let (net_en, psn) = parse_net_status_from_yml(&raw);
    psn.is_some_and(|p| p.eq_ignore_ascii_case("RPCN"))
        && net_en.is_some_and(|n| n.eq_ignore_ascii_case("Connected"))
}

pub fn list_rpcs3_users(rpcs3_root: &Path) -> Vec<Rpcs3User> {
    let home = rpcs3_root.join("dev_hdd0").join("home");
    let mut users = Vec::new();
    let Ok(rd) = fs::read_dir(&home) else {
        return users;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let uid = entry.file_name().to_string_lossy().to_string();
        if uid.len() != 8 || !uid.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let uname = fs::read_to_string(p.join("localusername"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| format!("User {uid}"));
        let savedata_count = fs::read_dir(p.join("savedata"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir() && !e.file_name().to_string_lossy().starts_with("_hrpc_"))
            .count();
        let trophy_count = fs::read_dir(p.join("trophy"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .count();
        users.push(Rpcs3User {
            user_id: uid,
            local_username: uname,
            savedata_count,
            trophy_count,
            path: p,
        });
    }
    users.sort_by(|a, b| a.user_id.cmp(&b.user_id));
    users
}

fn find_title_id_in_bytes(bytes: &[u8]) -> Option<String> {
    // Check ASCII/UTF-8 and UTF-16LE bytes for standard 4-letter + 5-digit Sony Title IDs.
    let mut ascii = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() {
            ascii.push(b as char);
        } else {
            ascii.push(' ');
        }
    }
    for tok in ascii.split_whitespace() {
        if tok.len() >= 9 {
            let bs = tok.as_bytes();
            for i in 0..=bs.len() - 9 {
                let s = &tok[i..i + 9];
                if s.bytes().take(4).all(|c| c.is_ascii_uppercase())
                    && s.bytes().skip(4).all(|c| c.is_ascii_digit())
                    && (s.starts_with("BL")
                        || s.starts_with("BC")
                        || s.starts_with("NP")
                        || s.starts_with("MR"))
                {
                    return Some(s.to_string());
                }
            }
        }
    }
    // UTF-16LE collapsed scan
    let mut u16_str = String::new();
    for pair in bytes.chunks_exact(2) {
        if pair[1] == 0 && pair[0].is_ascii_alphanumeric() {
            u16_str.push(pair[0] as char);
        } else {
            u16_str.push(' ');
        }
    }
    for tok in u16_str.split_whitespace() {
        if tok.len() >= 9 {
            let bs = tok.as_bytes();
            for i in 0..=bs.len() - 9 {
                let s = &tok[i..i + 9];
                if s.bytes().take(4).all(|c| c.is_ascii_uppercase())
                    && s.bytes().skip(4).all(|c| c.is_ascii_digit())
                    && (s.starts_with("BL")
                        || s.starts_with("BC")
                        || s.starts_with("NP")
                        || s.starts_with("MR"))
                {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn discover_rpcs3_shortcuts(rpcs3_root: &Path) -> BTreeMap<String, PathBuf> {
    let mut by_tid = BTreeMap::new();
    let mut dirs = vec![rpcs3_root.join("games").join("shortcuts")];
    #[cfg(target_os = "windows")]
    if let Ok(appdata) = std::env::var("APPDATA") {
        dirs.push(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\RPCS3"));
    }
    #[cfg(not(target_os = "windows"))]
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    for dir in dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let ext = p
                .extension()
                .and_then(|x| x.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if ext != "lnk" && ext != "desktop" {
                continue;
            }
            let name = p.file_stem().and_then(|x| x.to_str()).unwrap_or("");
            if name.eq_ignore_ascii_case("rpcs3") {
                continue;
            }
            if let Ok(raw) = fs::read(&p)
                && let Some(tid) = find_title_id_in_bytes(&raw)
            {
                by_tid.entry(tid).or_insert(p);
            }
        }
    }
    by_tid
}

fn find_matching_savedata_folders(rpcs3_root: &Path, user_id: &str, title_id: &str) -> Vec<String> {
    let sroot = rpcs3_root
        .join("dev_hdd0")
        .join("home")
        .join(user_id)
        .join("savedata");
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(&sroot) else {
        return out;
    };
    let upper_tid = title_id.to_ascii_uppercase();
    for e in rd.flatten() {
        if !e.path().is_dir() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("_hrpc_") {
            continue;
        }
        if name.to_ascii_uppercase().contains(&upper_tid) {
            out.push(name);
        }
    }
    out.sort();
    out
}

fn clean_ps3_title(raw: &str) -> String {
    raw.replace('\u{2122}', "")
        .replace('\u{00ae}', "")
        .replace(" (FW1.80)", "")
        .trim()
        .to_string()
}

pub fn scan_rpcs3_library(
    rpcs3_root: &Path,
    vault: &Path,
    host_name: &str,
) -> Result<(Vec<GameEntry>, Value), String> {
    let exe = rpcs3_exe_path(rpcs3_root);
    if !exe.is_file() {
        return Err(format!("rpcs3 executable not found under '{}'", rpcs3_root.display()));
    }
    let mut pmap = Rpcs3ProfileMap::load(vault);
    pmap.ensure_default_owner(rpcs3_root);
    let _ = pmap.save(vault);
    let primary_uid = pmap
        .mappings
        .get("owner")
        .map(|b| b.rpcs3_user_id.clone())
        .unwrap_or_else(|| "00000001".into());

    // 1. Parse config/games.yml (disc/ISO/folder entries)
    let mut disc_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    if let Ok(raw) = fs::read_to_string(rpcs3_root.join("config").join("games.yml")) {
        for line in raw.lines() {
            if let Some((tid, p)) = line.split_once(':') {
                let tid_c = tid.trim().to_ascii_uppercase();
                let p_c = p.trim().trim_matches('"');
                if tid_c.len() == 9 && !p_c.is_empty() {
                    disc_paths.insert(tid_c, PathBuf::from(p_c));
                }
            }
        }
    }

    // 2. Scan dev_hdd0/game/* with PARAM.SFO + USRDIR/EBOOT.BIN
    let mut hdd_entries: BTreeMap<String, (String, String, PathBuf)> = BTreeMap::new();
    let hdd_game_dir = rpcs3_root.join("dev_hdd0").join("game");
    if let Ok(rd) = fs::read_dir(&hdd_game_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let tid = e.file_name().to_string_lossy().to_ascii_uppercase();
            if tid.len() != 9 || !p.join("USRDIR").join("EBOOT.BIN").is_file() {
                continue;
            }
            let sfo = parse_param_sfo(&p.join("PARAM.SFO"));
            if sfo.is_empty() {
                continue;
            }
            let title = sfo.get("TITLE").cloned().unwrap_or_else(|| tid.clone());
            let cat = sfo.get("CATEGORY").cloned().unwrap_or_default();
            hdd_entries.insert(tid, (title, cat, p));
        }
    }

    let shortcuts = discover_rpcs3_shortcuts(rpcs3_root);
    let mut all_tids: BTreeSet<String> = BTreeSet::new();
    all_tids.extend(disc_paths.keys().cloned());
    all_tids.extend(hdd_entries.keys().cloned());

    let mut entries = Vec::new();
    let mut shortcuts_matched = 0usize;
    let mut saves_matched = 0usize;
    let mut rpcn_count = 0usize;
    let mut art_copied = 0usize;

    for tid in all_tids {
        let disc_opt = disc_paths.get(&tid);
        let hdd_opt = hdd_entries.get(&tid);

        // Prefer disc PARAM.SFO title over GD "Update"/"DLC" title when both exist.
        let mut title = String::new();
        let mut art_src_dir: Option<PathBuf> = None;
        let mut install_dir: Option<String> = None;

        if let Some(dpath) = disc_opt {
            install_dir = Some(dpath.to_string_lossy().to_string());
            let sfo_path = dpath.join("PS3_GAME").join("PARAM.SFO");
            if sfo_path.is_file() {
                let sfo = parse_param_sfo(&sfo_path);
                if let Some(t) = sfo.get("TITLE") {
                    title = clean_ps3_title(t);
                }
                art_src_dir = Some(dpath.join("PS3_GAME"));
            } else {
                title = clean_ps3_title(
                    dpath
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&tid),
                );
            }
        }
        if let Some((htitle, _cat, hpath)) = hdd_opt {
            if install_dir.is_none() {
                install_dir = Some(hpath.to_string_lossy().to_string());
            }
            if title.is_empty() || title.eq_ignore_ascii_case(&tid) {
                title = clean_ps3_title(htitle);
            }
            if art_src_dir.is_none() {
                art_src_dir = Some(hpath.clone());
            }
        }
        if title.is_empty() {
            title = tid.clone();
        }

        let game_id = format!("ps3-{}", tid.to_ascii_lowercase());
        let shortcut_path = shortcuts
            .get(&tid)
            .map(|p| p.to_string_lossy().to_string());
        if shortcut_path.is_some() {
            shortcuts_matched += 1;
        }
        let save_folders = find_matching_savedata_folders(rpcs3_root, &primary_uid, &tid);
        if !save_folders.is_empty() {
            saves_matched += 1;
        }
        let rpcn_enabled = read_game_rpcn_enabled(rpcs3_root, &tid);
        if rpcn_enabled {
            rpcn_count += 1;
        }

        // Copy native PS3 ICON0.PNG / PIC1.PNG into HRPC's owned vault artwork store.
        let mut cover_local_path = None;
        let mut backdrop_local_path = None;
        if let Some(adir) = art_src_dir {
            let icon = adir.join("ICON0.PNG");
            if icon.is_file()
                && let Ok(p) = metadata::import_artwork_into_vault(vault, &game_id, "cover", &icon)
            {
                cover_local_path = Some(p.to_string_lossy().to_string());
                art_copied += 1;
            }
            let pic1 = adir.join("PIC1.PNG");
            if pic1.is_file()
                && let Ok(p) = metadata::import_artwork_into_vault(vault, &game_id, "backdrop", &pic1)
            {
                backdrop_local_path = Some(p.to_string_lossy().to_string());
            }
        }

        let first_save = save_folders.first().cloned().unwrap_or_else(|| tid.clone());
        let canonical_save_tpl = rpcs3_root
            .join("dev_hdd0")
            .join("home")
            .join(&primary_uid)
            .join("savedata")
            .join(&first_save)
            .to_string_lossy()
            .to_string();

        let save_located = !save_folders.is_empty();
        let checklist = ReadinessChecklist {
            save_located,
            ..Default::default()
        };

        entries.push(GameEntry {
            id: game_id,
            title,
            platform: "PlayStation 3".into(),
            source: "RPCS3".into(),
            runtime_kind: RuntimeKind::ConsoleEmulated,
            install_dir,
            executable_path: Some(exe.to_string_lossy().to_string()),
            launch_uri: shortcut_path.clone(),
            command_line: format!("--user-id {primary_uid} --no-gui \"%RPCS3_GAMEID%:{tid}\""),
            installed_on_host: true,
            steam_cloud_detected: false,
            save_sync_policy: "hrpc_sync".into(),
            coop_save_mode: CoopSaveMode::PerSeatSlots,
            save_spec: Some(SavePathSpec {
                canonical_template: canonical_save_tpl.clone(),
                windows_override: Some(canonical_save_tpl),
                link_mode: "copy".into(),
                config_exclude_globs: Vec::new(),
                hand_selected: true,
                ..Default::default()
            }),
            emulator_hint: Some(EmulatorHint {
                emulator_name: "RPCS3".into(),
                emulator_id: "rpcs3".into(),
                linux_counterpart: Some("rpcs3".into()),
                requires_manual_save_selection: false,
                title_id: Some(tid.clone()),
                shortcut_path,
                save_folders,
                rpcn_enabled,
                recomp_linked_game_id: None,
            }),
            readiness: checklist.compute_stage(),
            checklist,
            installed_peers: vec![host_name.to_string()],
            metadata: GameMetadata {
                provider: "rpcs3_local".into(),
                cover_local_path,
                backdrop_local_path,
                ..Default::default()
            },
            ..Default::default()
        });
    }

    let summary = json!({
        "ok": true,
        "rpcs3_root": rpcs3_root,
        "rpcs3_exe": exe,
        "primary_user_id": primary_uid,
        "games_found": entries.len(),
        "shortcuts_matched": shortcuts_matched,
        "games_with_saves": saves_matched,
        "rpcn_enabled_games": rpcn_count,
        "artwork_imported": art_copied,
    });
    Ok((entries, summary))
}

/// Allocates a dedicated 8-digit RPCS3 user account (`00000002`+) for an HRPC Gamer Profile,
/// preserving existing `00000001` untouched and copying `.rap` licenses from `00000001/exdata/`.
pub fn provision_rpcs3_user(
    rpcs3_root: &Path,
    vault: &Path,
    hrpc_profile_id: &str,
    display_name: &str,
    rpcn_npid: Option<&str>,
) -> Result<Rpcs3ProfileBinding, String> {
    let pid = validate_id(hrpc_profile_id, "profile_id")?;
    let mut pmap = Rpcs3ProfileMap::load(vault);
    pmap.ensure_default_owner(rpcs3_root);

    if let Some(existing) = pmap.mappings.get_mut(pid) {
        if let Some(npid) = rpcn_npid.map(str::trim).filter(|s| !s.is_empty()) {
            existing.rpcn_npid = Some(npid.to_string());
        }
        let out = existing.clone();
        pmap.save(vault)?;
        return Ok(out);
    }

    let home = rpcs3_root.join("dev_hdd0").join("home");
    fs::create_dir_all(&home).map_err(|e| format!("mkdir {}: {e}", home.display()))?;
    let mut used: BTreeSet<u32> = list_rpcs3_users(rpcs3_root)
        .into_iter()
        .filter_map(|u| u.user_id.parse::<u32>().ok())
        .collect();
    for b in pmap.mappings.values() {
        if let Ok(n) = b.rpcs3_user_id.parse::<u32>() {
            used.insert(n);
        }
    }
    let mut next_id = 1u32;
    while used.contains(&next_id) {
        next_id += 1;
    }
    let uid_str = format!("{next_id:08}");
    let user_dir = home.join(&uid_str);
    for sub in ["savedata", "trophy", "exdata", "etc", "community", "http"] {
        fs::create_dir_all(user_dir.join(sub))
            .map_err(|e| format!("mkdir {}: {e}", user_dir.join(sub).display()))?;
    }
    let clean_name = if display_name.trim().is_empty() {
        pid
    } else {
        display_name.trim()
    };
    fs::write(user_dir.join("localusername"), clean_name.as_bytes())
        .map_err(|e| format!("write localusername: {e}"))?;

    // Copy .rap / license files from 00000001/exdata so installed PKG games remain licensed for this user.
    let src_exdata = home.join("00000001").join("exdata");
    if src_exdata.is_dir() {
        for e in fs::read_dir(&src_exdata).into_iter().flatten().flatten() {
            if e.path().is_file() {
                let dst = user_dir.join("exdata").join(e.file_name());
                if !dst.exists() {
                    let _ = fs::copy(e.path(), dst);
                }
            }
        }
    }

    let binding = Rpcs3ProfileBinding {
        hrpc_profile_id: pid.to_string(),
        rpcs3_user_id: uid_str,
        local_username: clean_name.to_string(),
        rpcn_npid: rpcn_npid
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    pmap.mappings.insert(pid.to_string(), binding.clone());
    pmap.save(vault)?;
    Ok(binding)
}

/// Syncs ALL `savedata/<TITLEID>*` folders between RPCS3's user home and the HRPC vault.
pub fn sync_rpcs3_game_saves_to_vault(
    rpcs3_root: &Path,
    vault: &Path,
    hrpc_profile_id: &str,
    game_id: &str,
    title_id: &str,
    peer_id: &str,
    corruption_guard: bool,
) -> Result<Value, String> {
    let mut pmap = Rpcs3ProfileMap::load(vault);
    pmap.ensure_default_owner(rpcs3_root);
    let uid = pmap
        .mappings
        .get(hrpc_profile_id)
        .map(|b| b.rpcs3_user_id.clone())
        .ok_or_else(|| format!("profile '{hrpc_profile_id}' is not mapped to an RPCS3 user yet"))?;
    let folders = find_matching_savedata_folders(rpcs3_root, &uid, title_id);
    if folders.is_empty() {
        return Err(format!(
            "no RPCS3 savedata folders found matching '{title_id}' for user {uid}"
        ));
    }
    let sroot = rpcs3_root
        .join("dev_hdd0")
        .join("home")
        .join(&uid)
        .join("savedata");
    let stage = std::env::temp_dir().join(format!(
        "hrpc_rpcs3_sync_{}_{}_{}",
        hrpc_profile_id,
        title_id,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    for folder in &folders {
        profiles::copy_dir_tree(&sroot.join(folder), &stage.join(folder), &[])?;
    }
    let snap = profiles::snapshot_save(
        vault,
        hrpc_profile_id,
        game_id,
        &stage,
        &[],
        peer_id,
        corruption_guard,
    );
    let _ = fs::remove_dir_all(&stage);
    let mut val = snap?;
    val["rpcs3_user_id"] = json!(uid);
    val["save_folders"] = json!(folders);
    Ok(val)
}

pub fn restore_rpcs3_game_saves_from_vault(
    rpcs3_root: &Path,
    vault: &Path,
    hrpc_profile_id: &str,
    game_id: &str,
    title_id: &str,
) -> Result<Value, String> {
    let mut pmap = Rpcs3ProfileMap::load(vault);
    pmap.ensure_default_owner(rpcs3_root);
    let uid = pmap
        .mappings
        .get(hrpc_profile_id)
        .map(|b| b.rpcs3_user_id.clone())
        .ok_or_else(|| format!("profile '{hrpc_profile_id}' is not mapped to an RPCS3 user yet"))?;
    let src_vault = profiles::vault_save_dir(vault, hrpc_profile_id, game_id);
    if !src_vault.is_dir() {
        return Err(format!(
            "no vault save found for ({hrpc_profile_id}, {game_id})"
        ));
    }
    let sroot = rpcs3_root
        .join("dev_hdd0")
        .join("home")
        .join(&uid)
        .join("savedata");
    fs::create_dir_all(&sroot).map_err(|e| format!("mkdir {}: {e}", sroot.display()))?;

    let existing = find_matching_savedata_folders(rpcs3_root, &uid, title_id);
    let ts = chrono::Utc::now().timestamp();
    let backup_root = sroot.join(format!("_hrpc_backup_{ts}"));
    for folder in &existing {
        let _ = profiles::copy_dir_tree(&sroot.join(folder), &backup_root.join(folder), &[]);
    }
    profiles::copy_dir_tree(&src_vault, &sroot, &[])?;
    Ok(json!({
        "ok": true,
        "rpcs3_user_id": uid,
        "restored_to": sroot,
        "backed_up_existing": !existing.is_empty(),
        "backup_dir": if existing.is_empty() { None } else { Some(backup_root) },
    }))
}

pub fn launch_rpcs3_for_profile(
    rpcs3_root: &Path,
    vault: &Path,
    hrpc_profile_id: &str,
    title_id: &str,
    fullscreen: bool,
) -> Result<Value, String> {
    let exe = rpcs3_exe_path(rpcs3_root);
    if !exe.is_file() {
        return Err(format!("rpcs3 executable missing: {}", exe.display()));
    }
    let mut pmap = Rpcs3ProfileMap::load(vault);
    pmap.ensure_default_owner(rpcs3_root);
    let uid = pmap
        .mappings
        .get(hrpc_profile_id)
        .map(|b| b.rpcs3_user_id.clone())
        .unwrap_or_else(|| "00000001".into());
    let mut cmd = std::process::Command::new(&exe);
    cmd.current_dir(rpcs3_root)
        .arg("--user-id")
        .arg(&uid)
        .arg("--no-gui");
    if fullscreen {
        cmd.arg("--fullscreen");
    }
    cmd.arg(format!("%RPCS3_GAMEID%:{title_id}"));
    let child = cmd.spawn().map_err(|e| format!("spawn rpcs3: {e}"))?;
    Ok(json!({
        "ok": true,
        "pid": child.id(),
        "rpcs3_user_id": uid,
        "title_id": title_id,
    }))
}

/// Normalizes game titles so `"Demon's Souls"` matches `"Demon's Souls Recompiled"`, etc.
pub fn normalize_recomp_base_title(title: &str) -> String {
    let lower = title
        .to_ascii_lowercase()
        .replace(['™', '®', ':', '-', '_', '\'', '’', '(', ')', '[', ']'], " ");
    let stop_words = [
        "recompiled",
        "recomp",
        "pc",
        "port",
        "edition",
        "digital",
        "hd",
        "remastered",
        "remaster",
        "update",
        "dlc",
        "trial",
        "usa",
        "the",
    ];
    lower
        .split_whitespace()
        .filter(|w| !stop_words.contains(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Detects PS3/emulated games paired with native PC recompilations in the catalog.
pub fn detect_recomp_pairs(catalog: &CatalogData) -> Vec<Value> {
    let emu_games: Vec<&GameEntry> = catalog
        .games
        .values()
        .filter(|g| g.runtime_kind == RuntimeKind::ConsoleEmulated)
        .collect();
    let native_games: Vec<&GameEntry> = catalog
        .games
        .values()
        .filter(|g| g.runtime_kind != RuntimeKind::ConsoleEmulated)
        .collect();

    let mut pairs = Vec::new();
    for eg in &emu_games {
        let base_e = normalize_recomp_base_title(&eg.title);
        if base_e.len() < 3 {
            continue;
        }
        let linked = eg
            .emulator_hint
            .as_ref()
            .and_then(|h| h.recomp_linked_game_id.as_deref());
        for ng in &native_games {
            let explicit = linked == Some(ng.id.as_str());
            let base_n = normalize_recomp_base_title(&ng.title);
            let title_match = base_e == base_n
                && (ng.title.to_ascii_lowercase().contains("recomp")
                    || ng.source.to_ascii_lowercase().contains("recomp"));
            if explicit || title_match {
                pairs.push(json!({
                    "source_game_id": eg.id,
                    "source_title": eg.title,
                    "source_platform": eg.platform,
                    "source_title_id": eg.emulator_hint.as_ref().and_then(|h| h.title_id.clone()),
                    "has_source_saves": eg.checklist.save_located
                        || eg.emulator_hint.as_ref().is_some_and(|h| !h.save_folders.is_empty()),
                    "target_game_id": ng.id,
                    "target_title": ng.title,
                    "target_platform": ng.platform,
                    "match_kind": if explicit { "explicit_link" } else { "auto_title" },
                }));
            }
        }
    }
    pairs
}

/// Safely ports an emulated PS3 save into a native PC recomp save directory + vault snapshot.
/// Strategies:
/// - `"direct_payload"`: strips PS3 container metadata (`PARAM.SFO`, `PARAM.PFD`, `ICON0.PNG`, etc.)
/// - `"preserve_full_tree"`: copies full `savedata/<TITLEID>*` tree for `cellSaveData`-compatible recomps
#[allow(clippy::too_many_arguments)]
pub fn port_save_to_recomp(
    vault: &Path,
    rpcs3_root: Option<&Path>,
    source_game: &GameEntry,
    target_game: &GameEntry,
    profile_id: &str,
    strategy: &str,
    custom_dest_dir: Option<&Path>,
    peer_id: &str,
) -> Result<Value, String> {
    let profile_id = validate_id(profile_id, "profile_id")?;
    let strat = if strategy.eq_ignore_ascii_case("preserve_full_tree") {
        "preserve_full_tree"
    } else {
        "direct_payload"
    };

    // 1. Pull source save into vault if it lives in RPCS3 and isn't synced yet.
    let source_vault_dir = profiles::vault_save_dir(vault, profile_id, &source_game.id);
    if !source_vault_dir.is_dir()
        && let Some(root) = rpcs3_root
        && let Some(tid) = source_game
            .emulator_hint
            .as_ref()
            .and_then(|h| h.title_id.as_deref())
    {
        let _ = sync_rpcs3_game_saves_to_vault(
            root,
            vault,
            profile_id,
            &source_game.id,
            tid,
            peer_id,
            false,
        )?;
    }
    if !source_vault_dir.is_dir() {
        return Err(format!(
            "source save not found in vault for ({profile_id}, {})",
            source_game.id
        ));
    }

    // 2. Determine target destination directory (custom override, target save_spec, or target vault dir).
    let target_vault_dir = profiles::vault_save_dir(vault, profile_id, &target_game.id);
    let dest_dir = custom_dest_dir
        .map(PathBuf::from)
        .or_else(|| {
            target_game
                .save_spec
                .as_ref()
                .and_then(|s| s.windows_override.as_deref().or(Some(&s.canonical_template)))
                .filter(|s| !s.trim().is_empty() && !s.contains('{'))
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| target_vault_dir.clone());

    // 3. Back up any pre-existing target saves before overwriting.
    let mut backup_dir_opt: Option<PathBuf> = None;
    if dest_dir.is_dir()
        && fs::read_dir(&dest_dir).is_ok_and(|mut d| d.next().is_some())
        && dest_dir != target_vault_dir
    {
        let ts = chrono::Utc::now().timestamp();
        let bak = vault
            .join("quarantine")
            .join(profile_id)
            .join(&target_game.id)
            .join(format!("pre_recomp_port_{ts}"));
        let _ = profiles::copy_dir_tree(&dest_dir, &bak, &[]);
        backup_dir_opt = Some(bak);
    }

    let excludes: Vec<String> = if strat == "direct_payload" {
        PS3_CONTAINER_META_FILES
            .iter()
            .map(|s| s.to_string())
            .collect()
    } else {
        Vec::new()
    };

    // 4. Copy into staging dir first, then commit to dest_dir and snapshot into target vault!
    let stage = std::env::temp_dir().join(format!(
        "hrpc_recomp_port_{}_{}_{}",
        profile_id,
        target_game.id,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let mut files_ported = 0usize;
    let mut skipped_meta = 0usize;
    for entry in walkdir::WalkDir::new(&source_vault_dir)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&source_vault_dir) else {
            continue;
        };
        let fname = entry.file_name().to_string_lossy().to_ascii_uppercase();
        if excludes.iter().any(|ex| ex == &fname) {
            skipped_meta += 1;
            continue;
        }
        // In direct_payload mode, flatten one top-level PS3 savedata folder if present.
        let out_rel = if strat == "direct_payload" {
            let mut comps = rel.components();
            let first = comps.next();
            let rest: PathBuf = comps.collect();
            if first.is_some() && !rest.as_os_str().is_empty() {
                rest
            } else {
                rel.to_path_buf()
            }
        } else {
            rel.to_path_buf()
        };
        let dst_file = stage.join(&out_rel);
        if let Some(parent) = dst_file.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::copy(entry.path(), &dst_file).map_err(|e| {
            format!(
                "copy ported save {} -> {}: {e}",
                entry.path().display(),
                dst_file.display()
            )
        })?;
        files_ported += 1;
    }

    if files_ported == 0 {
        let _ = fs::remove_dir_all(&stage);
        return Err("no save payload files remained after stripping PS3 container metadata".into());
    }

    if dest_dir != target_vault_dir {
        profiles::copy_dir_tree(&stage, &dest_dir, &[])?;
    }
    let snap = profiles::snapshot_save(
        vault,
        profile_id,
        &target_game.id,
        &stage,
        &[],
        peer_id,
        false,
    )?;
    let _ = fs::remove_dir_all(&stage);

    let receipt = json!({
        "ported_at_utc": chrono::Utc::now().to_rfc3339(),
        "source_game_id": source_game.id,
        "source_title": source_game.title,
        "target_game_id": target_game.id,
        "target_title": target_game.title,
        "profile_id": profile_id,
        "strategy": strat,
        "files_ported": files_ported,
        "metadata_files_stripped": skipped_meta,
        "dest_dir": dest_dir,
        "backup_dir": backup_dir_opt,
        "manifest": snap["manifest"],
    });
    let receipt_path = vault
        .join("profiles")
        .join(profile_id)
        .join(&target_game.id)
        .join("recomp_port_receipt.json");
    if let Some(parent) = receipt_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(
        &receipt_path,
        serde_json::to_string_pretty(&receipt).unwrap_or_default(),
    );
    Ok(json!({
        "ok": true,
        "receipt": receipt,
        "receipt_path": receipt_path,
    }))
}
