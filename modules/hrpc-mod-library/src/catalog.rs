//! Generic Game Catalog, LaunchBox XML Scanner, SSD Folder Scanner, and Readiness State.

use crate::bundle;
use crate::config::GameRootConfig;
use quick_xml::events::Event;
use quick_xml::Reader;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    SteamManaged,
    WindowsNativeProton,
    ConsoleEmulated,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStage {
    #[default]
    Discovered,
    Priming,
    Primed,
    Linked,
    Synced,
    Ready,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ReadinessChecklist {
    pub primed: bool,
    pub save_located: bool,
    pub compressed_archived: bool,
    pub redirect_linked: bool,
    pub fleet_synced: bool,
    pub launch_verified: bool,
}

impl ReadinessChecklist {
    pub fn compute_stage(&self) -> ReadinessStage {
        if self.primed
            && self.save_located
            && self.compressed_archived
            && self.redirect_linked
            && self.fleet_synced
            && self.launch_verified
        {
            ReadinessStage::Ready
        } else if self.fleet_synced && self.redirect_linked {
            ReadinessStage::Synced
        } else if self.redirect_linked {
            ReadinessStage::Linked
        } else if self.primed {
            ReadinessStage::Primed
        } else {
            ReadinessStage::Discovered
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SavePathSpec {
    pub canonical_template: String,
    pub windows_override: Option<String>,
    pub linux_proton_override: Option<String>,
    pub linux_native_override: Option<String>,
    pub proton_appid: Option<String>,
    pub link_mode: String,
    pub config_exclude_globs: Vec<String>,
    pub hand_selected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EmulatorHint {
    pub emulator_name: String,
    pub emulator_id: String,
    pub linux_counterpart: Option<String>,
    pub requires_manual_save_selection: bool,
    pub title_id: Option<String>,
    pub shortcut_path: Option<String>,
    #[serde(default)]
    pub save_folders: Vec<String>,
    #[serde(default)]
    pub rpcn_enabled: bool,
    #[serde(default)]
    pub recomp_linked_game_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GameMetadata {
    pub provider: String,
    pub launchbox_db_id: Option<String>,
    pub igdb_id: Option<u64>,
    pub steamgriddb_id: Option<u64>,
    pub steam_app_id: Option<String>,
    pub developer: String,
    pub publisher: String,
    pub genre: String,
    pub release_date: String,
    pub description: String,
    pub cover_local_path: Option<String>,
    pub cover_url: Option<String>,
    pub backdrop_local_path: Option<String>,
    pub backdrop_url: Option<String>,
    pub clear_logo_local_path: Option<String>,
    pub updated_at_utc: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SharePolicy {
    #[default]
    PrivateFleetOnly,
    InviteAllowed,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CoopSaveMode {
    /// Standard PC games: single active save mirrored identically across seated co-op profiles.
    #[default]
    SharedMirror,
    /// Console emulators: each seated player (`P1`–`P4`) maps to their own memory card / slot dir.
    PerSeatSlots,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GameEntry {
    pub id: String,
    pub title: String,
    pub platform: String,
    pub source: String,
    pub runtime_kind: RuntimeKind,
    pub install_dir: Option<String>,
    pub executable_path: Option<String>,
    pub launch_uri: Option<String>,
    pub command_line: String,
    pub installed_on_host: bool,
    pub steam_cloud_detected: bool,
    pub save_sync_policy: String, // "hrpc_sync" | "steam_cloud" | "manual_select" | "excluded"
    pub share_policy: SharePolicy,
    pub parity_fingerprint: Option<String>,
    pub coop_save_mode: CoopSaveMode,
    #[serde(default)]
    pub seat_save_paths: BTreeMap<u8, String>,
    pub save_spec: Option<SavePathSpec>,
    pub emulator_hint: Option<EmulatorHint>,
    pub readiness: ReadinessStage,
    pub checklist: ReadinessChecklist,
    pub baseline_blake3: Option<String>,
    pub latest_save_blake3: Option<String>,
    pub latest_revision: u64,
    pub installed_peers: Vec<String>,
    pub synced_peers: Vec<String>,
    pub metadata: GameMetadata,
    pub notes: String,
    pub updated_at_utc: String,
}

impl Default for GameEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            platform: "Windows".into(),
            source: String::new(),
            runtime_kind: RuntimeKind::Unknown,
            install_dir: None,
            executable_path: None,
            launch_uri: None,
            command_line: String::new(),
            installed_on_host: false,
            steam_cloud_detected: false,
            save_sync_policy: "hrpc_sync".into(),
            share_policy: SharePolicy::PrivateFleetOnly,
            parity_fingerprint: None,
            coop_save_mode: CoopSaveMode::SharedMirror,
            seat_save_paths: BTreeMap::new(),
            save_spec: None,
            emulator_hint: None,
            readiness: ReadinessStage::Discovered,
            checklist: ReadinessChecklist::default(),
            baseline_blake3: None,
            latest_save_blake3: None,
            latest_revision: 0,
            installed_peers: Vec::new(),
            synced_peers: Vec::new(),
            metadata: GameMetadata::default(),
            notes: String::new(),
            updated_at_utc: chrono::Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CatalogData {
    pub version: u32,
    pub last_scan_utc: Option<String>,
    pub games: BTreeMap<String, GameEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformFileSummary {
    pub name: String,
    pub xml_path: String,
    pub size_bytes: u64,
    pub enabled: bool,
}

pub fn slugify_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "game".into()
    } else if trimmed.len() > 80 {
        trimmed[..80].trim_matches('-').to_string()
    } else {
        trimmed
    }
}

pub fn sanitize_launchbox_artwork_stem(title: &str) -> String {
    title
        .chars()
        .map(|c| match c {
            ':' | '\'' | '/' | '\\' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn resolve_launchbox_artwork(
    launchbox_root: &Path,
    platform: &str,
    title: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let images_root = launchbox_root.join("Images").join(platform);
    if !images_root.is_dir() {
        return (None, None, None);
    }
    let stem = sanitize_launchbox_artwork_stem(title);
    let cover_dirs = [
        "Box - Front",
        "Steam Poster",
        "Poster",
        "Box - 3D",
        "Epic Games Poster",
        "GOG Poster",
        "Origin Poster",
    ];
    let bg_dirs = [
        "Fanart - Background",
        "Steam Banner",
        "Amazon Background",
        "Origin Background",
    ];
    let logo_dirs = ["Clear Logo"];

    let cover = find_artwork_in_folders(&images_root, &cover_dirs, &stem);
    let backdrop = find_artwork_in_folders(&images_root, &bg_dirs, &stem);
    let logo = find_artwork_in_folders(&images_root, &logo_dirs, &stem);
    (cover, backdrop, logo)
}

fn find_artwork_in_folders(images_root: &Path, folders: &[&str], stem: &str) -> Option<String> {
    let subdirs = ["", "North America", "United States", "World", "Europe"];
    let exts = ["jpg", "png", "webp", "jpeg"];
    for folder in folders {
        let base = images_root.join(folder);
        if !base.is_dir() {
            continue;
        }
        for sub in subdirs {
            let dir = if sub.is_empty() {
                base.clone()
            } else {
                base.join(sub)
            };
            if !dir.is_dir() {
                continue;
            }
            for suffix in ["-01", "-02", ""] {
                for ext in exts {
                    let cand = dir.join(format!("{stem}{suffix}.{ext}"));
                    if cand.is_file() {
                        return Some(cand.to_string_lossy().to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn list_available_platforms(
    launchbox_root: &Path,
    enabled_platforms: &[String],
) -> Vec<PlatformFileSummary> {
    let dir = launchbox_root.join("Data").join("Platforms");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("xml") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else {
            continue;
        };
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let enabled = enabled_platforms
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(&name));
        out.push(PlatformFileSummary {
            name,
            xml_path: path.to_string_lossy().to_string(),
            size_bytes,
            enabled,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn parse_emulators_xml(launchbox_root: &Path) -> BTreeMap<String, (String, String)> {
    let path = launchbox_root.join("Data").join("Emulators.xml");
    let Ok(raw) = fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    let mut reader = Reader::from_str(&raw);
    reader.config_mut().trim_text(true);
    let mut in_emu = false;
    let mut cur_tag = String::new();
    let mut id = String::new();
    let mut title = String::new();
    let mut app_path = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "Emulator" {
                    in_emu = true;
                    id.clear();
                    title.clear();
                    app_path.clear();
                } else if in_emu {
                    cur_tag = name;
                }
            }
            Ok(Event::Text(e)) if in_emu => {
                let val = e.decode().map(|s| s.into_owned()).unwrap_or_default();
                match cur_tag.as_str() {
                    "ID" => id = val,
                    "Title" => title = val,
                    "ApplicationPath" => app_path = val,
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "Emulator" && in_emu {
                    in_emu = false;
                    if !id.is_empty() && !title.is_empty() {
                        map.insert(id.clone(), (title.clone(), app_path.clone()));
                    }
                }
                cur_tag.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    map
}

fn resolve_launchbox_path(launchbox_root: &Path, raw_path: &str) -> Option<PathBuf> {
    let p = raw_path.trim();
    if p.is_empty() || p.contains("://") {
        return None;
    }
    #[cfg(not(target_os = "windows"))]
    let norm = p.replace('\\', "/");
    #[cfg(target_os = "windows")]
    let norm = p.to_string();
    let path = Path::new(&norm);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        Some(bundle_clean_join(launchbox_root, &norm))
    }
}

fn bundle_clean_join(base: &Path, rel: &str) -> PathBuf {
    let joined = base.join(rel);
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::ParentDir => {
                stack.pop();
            }
            std::path::Component::CurDir => {}
            other => stack.push(other.as_os_str().to_os_string()),
        }
    }
    let mut out = PathBuf::new();
    for part in stack {
        out.push(part);
    }
    out
}

fn infer_linux_emulator_counterpart(title: &str) -> Option<String> {
    let low = title.to_ascii_lowercase();
    if low.contains("dolphin") {
        Some("dolphin-emu (Flatpak / Linux)".into())
    } else if low.contains("pcsx2") {
        Some("pcsx2-qt (Flatpak / AppImage)".into())
    } else if low.contains("rpcs3") {
        Some("rpcs3 (Flatpak / AppImage)".into())
    } else if low.contains("duckstation") {
        Some("duckstation-qt (Flatpak / AppImage)".into())
    } else if low.contains("cemu") {
        Some("cemu (Flatpak / Linux)".into())
    } else if low.contains("ppsspp") {
        Some("PPSSPPSDL (Flatpak / Linux)".into())
    } else if low.contains("retroarch") {
        Some("retroarch (Linux / Steam)".into())
    } else if low.contains("ryujinx") || low.contains("eden") || low.contains("citron") || low.contains("sudachi") {
        Some("Linux AppImage / Flatpak counterpart".into())
    } else if low.contains("shadps4") {
        Some("shadPS4 (Linux AppImage)".into())
    } else if low.contains("xemu") {
        Some("xemu (Flatpak / Linux)".into())
    } else {
        None
    }
}

pub fn parse_launchbox_platform_xml(
    xml_path: &Path,
    launchbox_root: &Path,
    emulators: &BTreeMap<String, (String, String)>,
    host_name: &str,
) -> Result<Vec<GameEntry>, String> {
    let raw = fs::read_to_string(xml_path)
        .map_err(|e| format!("read LaunchBox XML {}: {e}", xml_path.display()))?;
    let fallback_platform = xml_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Windows")
        .to_string();

    let mut reader = Reader::from_str(&raw);
    reader.config_mut().trim_text(true);

    let mut games = Vec::new();
    let mut in_game = false;
    let mut cur_tag = String::new();
    let mut fields: BTreeMap<String, String> = BTreeMap::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "Game" {
                    in_game = true;
                    fields.clear();
                } else if in_game {
                    cur_tag = name;
                }
            }
            Ok(Event::Text(e)) if in_game && !cur_tag.is_empty() => {
                let val = e.decode().map(|s| s.into_owned()).unwrap_or_default();
                fields.entry(cur_tag.clone()).or_default().push_str(&val);
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "Game" && in_game {
                    in_game = false;
                    if let Some(entry) =
                        build_entry_from_fields(&fields, &fallback_platform, launchbox_root, emulators, host_name)
                    {
                        games.push(entry);
                    }
                }
                cur_tag.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML parse error in {}: {e}", xml_path.display())),
            _ => {}
        }
    }
    Ok(games)
}

fn build_entry_from_fields(
    f: &BTreeMap<String, String>,
    fallback_platform: &str,
    launchbox_root: &Path,
    emulators: &BTreeMap<String, (String, String)>,
    host_name: &str,
) -> Option<GameEntry> {
    let title = f.get("Title").map(|s| s.trim().to_string()).filter(|s| !s.is_empty())?;
    let platform = f
        .get("Platform")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_platform.to_string());
    let app_path_raw = f.get("ApplicationPath").map(|s| s.trim()).unwrap_or("");
    let source = f.get("Source").map(|s| s.trim().to_string()).unwrap_or_default();
    let emu_id = f.get("Emulator").map(|s| s.trim().to_string()).unwrap_or_default();
    let lb_id = f.get("ID").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let db_id = f
        .get("DatabaseID")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let has_cloud = f
        .get("HasCloudSynced")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let installed_flag = f
        .get("Installed")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));

    let mut launch_uri = None;
    let mut executable_path = None;
    let mut install_dir = None;
    let mut path_exists = false;
    let mut steam_app_id = None;

    if let Some(rest) = app_path_raw.strip_prefix("steam://rungameid/") {
        steam_app_id = Some(rest.trim().to_string());
        launch_uri = Some(app_path_raw.to_string());
        path_exists = installed_flag;
    } else if app_path_raw.contains("://") {
        launch_uri = Some(app_path_raw.to_string());
        path_exists = installed_flag;
    } else if let Some(resolved) = resolve_launchbox_path(launchbox_root, app_path_raw) {
        path_exists = resolved.exists();
        executable_path = Some(resolved.to_string_lossy().to_string());
        if let Some(parent) = resolved.parent() {
            install_dir = Some(parent.to_string_lossy().to_string());
        }
    }

    let is_steam = steam_app_id.is_some()
        || source.eq_ignore_ascii_case("Steam")
        || app_path_raw.to_ascii_lowercase().contains("steamapps\\common")
        || app_path_raw.to_ascii_lowercase().contains("steamapps/common");
    let is_console = !emu_id.is_empty() || !platform.eq_ignore_ascii_case("Windows");

    let (runtime_kind, save_sync_policy) = if is_console {
        (RuntimeKind::ConsoleEmulated, "manual_select".to_string())
    } else if is_steam {
        (
            RuntimeKind::SteamManaged,
            if has_cloud || steam_app_id.is_some() {
                "steam_cloud".to_string()
            } else {
                "hrpc_sync".to_string()
            },
        )
    } else {
        (RuntimeKind::WindowsNativeProton, "hrpc_sync".to_string())
    };

    let emulator_hint = if !emu_id.is_empty() {
        let (emu_name, _) = emulators
            .get(&emu_id)
            .cloned()
            .unwrap_or_else(|| (emu_id.clone(), String::new()));
        let linux_counterpart = infer_linux_emulator_counterpart(&emu_name);
        Some(EmulatorHint {
            emulator_name: emu_name,
            emulator_id: emu_id,
            linux_counterpart,
            requires_manual_save_selection: true,
            ..Default::default()
        })
    } else if runtime_kind == RuntimeKind::ConsoleEmulated {
        Some(EmulatorHint {
            emulator_name: platform.clone(),
            emulator_id: slugify_id(&platform),
            linux_counterpart: None,
            requires_manual_save_selection: true,
            ..Default::default()
        })
    } else {
        None
    };

    let (cover_local_path, backdrop_local_path, clear_logo_local_path) =
        resolve_launchbox_artwork(launchbox_root, &platform, &title);

    let id = lb_id
        .map(|raw| format!("lb-{}", slugify_id(&raw)))
        .unwrap_or_else(|| format!("{}-{}", slugify_id(&platform), slugify_id(&title)));

    let installed_peers = if path_exists {
        vec![host_name.to_string()]
    } else {
        Vec::new()
    };

    let coop_save_mode = if runtime_kind == RuntimeKind::ConsoleEmulated {
        CoopSaveMode::PerSeatSlots
    } else {
        CoopSaveMode::SharedMirror
    };

    Some(GameEntry {
        id,
        title,
        platform,
        source,
        runtime_kind,
        install_dir,
        executable_path,
        launch_uri,
        command_line: f.get("CommandLine").map(|s| s.trim().to_string()).unwrap_or_default(),
        installed_on_host: path_exists,
        steam_cloud_detected: has_cloud || steam_app_id.is_some(),
        save_sync_policy,
        share_policy: SharePolicy::PrivateFleetOnly,
        parity_fingerprint: None,
        coop_save_mode,
        seat_save_paths: BTreeMap::new(),
        save_spec: None,
        emulator_hint,
        readiness: ReadinessStage::Discovered,
        checklist: ReadinessChecklist::default(),
        baseline_blake3: None,
        latest_save_blake3: None,
        latest_revision: 0,
        installed_peers,
        synced_peers: Vec::new(),
        metadata: GameMetadata {
            provider: "launchbox_local".into(),
            launchbox_db_id: db_id,
            igdb_id: None,
            steamgriddb_id: None,
            steam_app_id,
            developer: f.get("Developer").map(|s| s.trim().to_string()).unwrap_or_default(),
            publisher: f.get("Publisher").map(|s| s.trim().to_string()).unwrap_or_default(),
            genre: f.get("Genre").map(|s| s.trim().to_string()).unwrap_or_default(),
            release_date: f
                .get("ReleaseDate")
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            description: f.get("Notes").map(|s| s.trim().to_string()).unwrap_or_default(),
            cover_local_path,
            cover_url: None,
            backdrop_local_path,
            backdrop_url: None,
            clear_logo_local_path,
            updated_at_utc: Some(chrono::Utc::now().to_rfc3339()),
        },
        notes: String::new(),
        updated_at_utc: chrono::Utc::now().to_rfc3339(),
    })
}

pub fn scan_unlisted_game_roots(
    roots: &[GameRootConfig],
    existing: &BTreeMap<String, GameEntry>,
    host_name: &str,
) -> Vec<GameEntry> {
    let known_dirs: BTreeSet<String> = existing
        .values()
        .filter_map(|g| g.install_dir.as_ref())
        .map(|p| p.replace('\\', "/").to_ascii_lowercase())
        .collect();
    let skip_names = [
        "gamesave",
        "saves",
        "_commonredist",
        "redist",
        "directx",
        "steamapps",
    ];
    let mut discovered = Vec::new();
    for root in roots {
        let root_path = Path::new(&root.path);
        if !root_path.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(root_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()).map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') || skip_names.contains(&name.to_ascii_lowercase().as_str()) {
                continue;
            }
            let dir_norm = p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
            if known_dirs.iter().any(|k| k.starts_with(&dir_norm)) {
                continue;
            }
            let exe = find_primary_exe(&p);
            let platform = root
                .platform_hint
                .clone()
                .unwrap_or_else(|| "Windows".into());
            let id = format!("dir-{}", slugify_id(&name));
            if existing.contains_key(&id) {
                continue;
            }
            discovered.push(GameEntry {
                id,
                title: name,
                platform,
                source: format!("SSD Root ({})", root.id),
                runtime_kind: RuntimeKind::WindowsNativeProton,
                install_dir: Some(p.to_string_lossy().to_string()),
                executable_path: exe,
                installed_on_host: true,
                installed_peers: vec![host_name.to_string()],
                save_sync_policy: "hrpc_sync".into(),
                ..Default::default()
            });
        }
    }
    discovered
}

fn find_primary_exe(dir: &Path) -> Option<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    let mut best: Option<(u64, PathBuf)> = None;
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|x| x.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "exe" {
            continue;
        }
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if name.contains("unins") || name.contains("crash") || name.contains("redist") {
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        if best.as_ref().is_none_or(|(b_sz, _)| size > *b_sz) {
            best = Some((size, p));
        }
    }
    best.map(|(_, p)| p.to_string_lossy().to_string())
}

pub fn load_catalog(vault: &Path) -> CatalogData {
    let path = vault.join("catalog.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| CatalogData {
            version: 1,
            last_scan_utc: None,
            games: BTreeMap::new(),
        })
}

pub fn save_catalog(vault: &Path, data: &CatalogData) -> Result<(), String> {
    fs::create_dir_all(vault).map_err(|e| format!("mkdir {}: {e}", vault.display()))?;
    let path = vault.join("catalog.json");
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(data)
        .map_err(|e| format!("serialize catalog: {e}"))?;
    fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
    Ok(())
}

pub fn merge_scanned_entries(
    catalog: &mut CatalogData,
    scanned: Vec<GameEntry>,
    host_name: &str,
) -> (usize, usize) {
    let mut added = 0usize;
    let mut updated = 0usize;
    for item in scanned {
        if let Some(existing) = catalog.games.get_mut(&item.id) {
            existing.title = item.title;
            existing.platform = item.platform;
            existing.source = item.source;
            existing.runtime_kind = item.runtime_kind;
            existing.install_dir = item.install_dir;
            existing.executable_path = item.executable_path;
            existing.launch_uri = item.launch_uri;
            existing.command_line = item.command_line;
            existing.installed_on_host = item.installed_on_host;
            existing.steam_cloud_detected = item.steam_cloud_detected;
            if existing.installed_on_host
                && !existing
                    .installed_peers
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(host_name))
            {
                existing.installed_peers.push(host_name.to_string());
            }
            if existing.metadata.cover_local_path.is_none() {
                existing.metadata.cover_local_path = item.metadata.cover_local_path;
            }
            if existing.metadata.backdrop_local_path.is_none() {
                existing.metadata.backdrop_local_path = item.metadata.backdrop_local_path;
            }
            if existing.metadata.clear_logo_local_path.is_none() {
                existing.metadata.clear_logo_local_path = item.metadata.clear_logo_local_path;
            }
            if existing.metadata.description.is_empty() {
                existing.metadata.description = item.metadata.description;
            }
            if existing.metadata.developer.is_empty() {
                existing.metadata.developer = item.metadata.developer;
            }
            if existing.metadata.genre.is_empty() {
                existing.metadata.genre = item.metadata.genre;
            }
            existing.readiness = existing.checklist.compute_stage();
            existing.updated_at_utc = chrono::Utc::now().to_rfc3339();
            updated += 1;
        } else {
            catalog.games.insert(item.id.clone(), item);
            added += 1;
        }
    }
    catalog.last_scan_utc = Some(chrono::Utc::now().to_rfc3339());
    let _ = bundle::default_shader_excludes();
    (added, updated)
}
