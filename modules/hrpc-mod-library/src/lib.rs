//! Generic HRPC Game Catalog, Sandboxed First-Boot Priming, Save-Sync Vault & Relay Spool.

pub mod bundle;
pub mod carry;
pub mod catalog;
pub mod config;
pub mod lobby;
pub mod metadata;
pub mod portal;
pub mod primer;
pub mod profiles;
pub mod redirect;
pub mod rpcs3;
pub mod spool;

use catalog::{CatalogData, GameEntry, ReadinessStage};
use config::{GameRootConfig, LibraryConfig, MemberStoragePolicy, NodeLibraryRole};
use hrpc_core::{HrpcConfig, HrpcModule};
use hrpc_mesh::PeerTable;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::{Mutex as FastMutex, RwLock};
use primer::{PrimingMode, PrimingSession};
use serde_json::{json, Value};
use spool::{
    GetDeltaRequest, PutDeltaRequest, QuorumAttestRequest, SaveRelaySpool, SpoolConfig,
    validate_id,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Backwards-compatible view of `[modules.library]` invariants.
#[derive(Debug, Clone)]
pub struct LibraryInvariants {
    pub role: String,
    pub library_host: bool,
    pub host_peer: String,
    pub default_profile: String,
    pub skip_verified_steam_cloud: bool,
    pub corruption_guard: bool,
    pub min_sync_peers: u64,
    pub require_quorum_agreement: bool,
    pub progress_guard: bool,
    pub first_boot_monitor: bool,
    pub first_boot_bkp_archive: bool,
    pub quarantine_on_regression: bool,
    pub auto_redirect_new_saves: bool,
    pub redirect_mode: String,
    pub host_config_isolation: bool,
    pub exclude_shader_caches: bool,
    pub sync_savestates: bool,
    pub save_relay_spool: bool,
    pub spool_dir: Option<PathBuf>,
    pub max_spool_gb: u64,
    pub min_free_disk_gb: u64,
    pub max_entropy_drop_pct: f64,
}

impl LibraryInvariants {
    pub fn from_config(cfg: &HrpcConfig) -> Self {
        let lc = LibraryConfig::from_hrpc_config(cfg);
        Self::from_library_config(&lc)
    }

    pub fn from_library_config(lc: &LibraryConfig) -> Self {
        Self {
            role: lc.effective_legacy_role().to_string(),
            library_host: lc.library_host,
            host_peer: lc.catalog_host_peer.clone(),
            default_profile: lc.default_profile.clone(),
            skip_verified_steam_cloud: lc.skip_verified_steam_cloud,
            corruption_guard: lc.corruption_guard,
            min_sync_peers: lc.min_sync_peers,
            require_quorum_agreement: lc.require_quorum_agreement,
            progress_guard: lc.progress_guard,
            first_boot_monitor: lc.first_boot_monitor,
            first_boot_bkp_archive: lc.first_boot_bkp_archive,
            quarantine_on_regression: lc.quarantine_on_regression,
            auto_redirect_new_saves: lc.auto_redirect_new_saves,
            redirect_mode: lc.redirect_mode.clone(),
            host_config_isolation: lc.host_config_isolation,
            exclude_shader_caches: lc.exclude_shader_caches,
            sync_savestates: lc.sync_savestates,
            save_relay_spool: lc.save_relay_spool,
            spool_dir: lc.spool_dir.clone(),
            max_spool_gb: lc.max_spool_gb,
            min_free_disk_gb: lc.min_free_disk_gb,
            max_entropy_drop_pct: lc.max_entropy_drop_pct,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "role": self.role,
            "library_host": self.library_host,
            "host_peer": self.host_peer,
            "default_profile": self.default_profile,
            "skip_verified_steam_cloud": self.skip_verified_steam_cloud,
            "corruption_guard": self.corruption_guard,
            "min_sync_peers": self.min_sync_peers,
            "require_quorum_agreement": self.require_quorum_agreement,
            "progress_guard": self.progress_guard,
            "first_boot_monitor": self.first_boot_monitor,
            "first_boot_bkp_archive": self.first_boot_bkp_archive,
            "quarantine_on_regression": self.quarantine_on_regression,
            "auto_redirect_new_saves": self.auto_redirect_new_saves,
            "redirect_mode": self.redirect_mode,
            "host_config_isolation": self.host_config_isolation,
            "exclude_shader_caches": self.exclude_shader_caches,
            "sync_savestates": self.sync_savestates,
            "save_relay_spool": self.save_relay_spool,
            "spool_dir": self.spool_dir,
            "max_spool_gb": self.max_spool_gb,
            "linux_sandbox_check_required": true,
            "sandbox_env_vars": ["STEAM_COMPAT_MOUNTS", "FLATPAK_ID"],
            "sandbox_fallback_mode": "copy_only",
            "protected_roots_blocked": [
                "$XDG_DATA_HOME",
                "Documents",
                "%APPDATA%",
                "My Games",
                "~/Library/Application Support"
            ],
        })
    }
}

pub struct LibraryModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
    cfg: RwLock<LibraryConfig>,
    persist_runtime: bool,
    catalog: RwLock<CatalogData>,
    portal: RwLock<portal::PortalData>,
    seats: RwLock<lobby::SeatState>,
    lobby: RwLock<lobby::LanLobbySession>,
    drop_sessions: FastMutex<BTreeMap<String, portal::FriendSession>>,
    priming_sessions: FastMutex<BTreeMap<String, PrimingSession>>,
    spool: Option<SaveRelaySpool>,
    peers: Option<PeerTable>,
    node_id: String,
    hostname: String,
    rt: Option<tokio::runtime::Handle>,
}

impl LibraryModule {
    /// Strictly isolated constructor for unit tests and `hrpc.toml`-only checks.
    /// Never reads `library_config.json` from the live host.
    pub fn from_config(cfg: &HrpcConfig) -> Arc<Self> {
        let lc = LibraryConfig::from_hrpc_config(cfg);
        Self::build(lc, false, None, "test-node".into(), cfg.node_name.clone(), None)
    }

    /// Full runtime constructor used by `hrpcd`.
    pub fn new(
        cfg: &HrpcConfig,
        peers: PeerTable,
        node_id: String,
        hostname: String,
        rt: tokio::runtime::Handle,
    ) -> Arc<Self> {
        let lc = LibraryConfig::load_runtime(cfg);
        Self::build(lc, true, Some(peers), node_id, hostname, Some(rt))
    }

    fn build(
        lc: LibraryConfig,
        persist_runtime: bool,
        peers: Option<PeerTable>,
        node_id: String,
        hostname: String,
        rt: Option<tokio::runtime::Handle>,
    ) -> Arc<Self> {
        let spool = if lc.save_relay_spool {
            let root = lc
                .spool_dir
                .clone()
                .unwrap_or_else(|| hrpc_hal::data_dir().join("spool"));
            Some(SaveRelaySpool::new(SpoolConfig {
                root,
                max_spool_gb: lc.max_spool_gb,
                min_free_disk_gb: lc.min_free_disk_gb,
                min_sync_peers: lc.min_sync_peers,
                corruption_guard: lc.corruption_guard,
                progress_guard: lc.progress_guard,
                max_entropy_drop_pct: lc.max_entropy_drop_pct,
            }))
        } else {
            None
        };

        let cat = if persist_runtime {
            catalog::load_catalog(&lc.vault_path())
        } else {
            CatalogData::default()
        };
        let port = if persist_runtime {
            portal::PortalData::load(&lc.vault_path())
        } else {
            portal::PortalData::default()
        };
        let sessions = if persist_runtime {
            portal::load_sessions(&lc.vault_path())
        } else {
            BTreeMap::new()
        };
        let seats = if persist_runtime {
            lobby::SeatState::load(&hrpc_hal::data_dir().join("active_seats.json"))
        } else {
            lobby::SeatState::default()
        };
        let lan_lobby = if persist_runtime {
            lobby::LanLobbySession::load(&lc.vault_path())
        } else {
            lobby::LanLobbySession::default()
        };

        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            cfg: RwLock::new(lc),
            persist_runtime,
            catalog: RwLock::new(cat),
            portal: RwLock::new(port),
            seats: RwLock::new(seats),
            lobby: RwLock::new(lan_lobby),
            drop_sessions: FastMutex::new(sessions),
            priming_sessions: FastMutex::new(BTreeMap::new()),
            spool,
            peers,
            node_id,
            hostname,
            rt,
        })
    }

    fn require_spool(&self) -> Result<&SaveRelaySpool, String> {
        self.spool
            .as_ref()
            .ok_or_else(|| "save_relay_spool is disabled in [modules.library.save_sync]".into())
    }

    fn require_host(&self) -> Result<(), String> {
        let lc = self.cfg.read();
        if !lc.library_host || lc.role != NodeLibraryRole::CatalogHost {
            return Err(
                "forbidden: this node is not the designated catalog_host (library_host=false)"
                    .into(),
            );
        }
        Ok(())
    }

    fn save_catalog_if_persistent(&self) -> Result<(), String> {
        if !self.persist_runtime {
            return Ok(());
        }
        let vault = self.cfg.read().vault_path();
        let cat = self.catalog.read();
        catalog::save_catalog(&vault, &cat)
    }

    /// Resolves local cover/backdrop/logo image file for `/hrpc/v1/library/artwork`.
    pub fn resolve_artwork_file(&self, game_id: &str, kind: &str) -> Result<PathBuf, String> {
        let cat = self.catalog.read();
        let game = cat
            .games
            .get(game_id)
            .ok_or_else(|| format!("game '{game_id}' not found"))?;
        let raw = match kind.trim().to_ascii_lowercase().as_str() {
            "backdrop" | "bg" | "fanart" => game.metadata.backdrop_local_path.as_deref(),
            "logo" | "clear_logo" => game.metadata.clear_logo_local_path.as_deref(),
            _ => game.metadata.cover_local_path.as_deref(),
        }
        .ok_or_else(|| format!("no local {kind} artwork for '{game_id}'"))?;

        let path = PathBuf::from(raw);
        let canon = fs::canonicalize(&path).map_err(|_| "artwork file missing".to_string())?;
        if !canon.is_file() {
            return Err("artwork is not a file".into());
        }
        let lc = self.cfg.read();
        let allowed = [
            lc.vault_path().join("artwork"),
            lc.vault_path().join("metadata_cache"),
        ];
        let ok = allowed.iter().any(|root| {
            fs::canonicalize(root)
                .ok()
                .is_some_and(|r| canon.starts_with(r))
        });
        if !ok {
            return Err("artwork path outside HRPC vault artwork store".into());
        }
        Ok(canon)
    }

    fn status_payload(&self) -> Value {
        let lc = self.cfg.read().clone();
        let inv = LibraryInvariants::from_library_config(&lc);
        let mut obj = inv.to_json();
        let cat = self.catalog.read();
        let total = cat.games.len();
        let installed = cat.games.values().filter(|g| g.installed_on_host).count();
        let primed = cat.games.values().filter(|g| g.checklist.primed).count();
        let ready = cat
            .games
            .values()
            .filter(|g| g.readiness == ReadinessStage::Ready)
            .count();
        if let Some(map) = obj.as_object_mut() {
            map.insert("sync_role".into(), json!(lc.role.as_str()));
            map.insert("catalog_host_peer".into(), json!(lc.catalog_host_peer));
            map.insert("backup_targets".into(), json!(lc.backup_targets));
            map.insert(
                "member_storage_policy".into(),
                json!(lc.member_storage_policy.as_str()),
            );
            map.insert(
                "data_transfer_eligible".into(),
                json!(lc.is_local_data_transfer_eligible()),
            );
            map.insert("save_vault_dir".into(), json!(lc.vault_path()));
            map.insert("launchbox_root".into(), json!(lc.launchbox_root));
            map.insert(
                "sandboxie_available".into(),
                json!(primer::detect_sandboxie_start_exe().is_some()),
            );
            map.insert(
                "catalog_summary".into(),
                json!({
                    "total": total,
                    "installed": installed,
                    "primed": primed,
                    "ready": ready,
                    "last_scan_utc": cat.last_scan_utc,
                }),
            );
            if let Some(ref s) = self.spool {
                map.insert("spool".into(), s.status_json());
            }
        }
        obj
    }

    fn rpc_config_set(&self, params: Value) -> Result<Value, String> {
        let mut lc = self.cfg.write();
        if let Some(r) = params.get("role").and_then(|v| v.as_str()) {
            let parsed = NodeLibraryRole::from_str_lossy(r)
                .ok_or_else(|| format!("invalid role '{r}'"))?;
            lc.role = parsed;
            if parsed == NodeLibraryRole::CatalogHost {
                lc.library_host = true;
            } else {
                lc.library_host = false;
            }
        }
        if let Some(b) = params.get("library_host").and_then(|v| v.as_bool()) {
            lc.library_host = b && lc.role == NodeLibraryRole::CatalogHost;
        }
        if let Some(hp) = params.get("catalog_host_peer").and_then(|v| v.as_str()) {
            lc.catalog_host_peer = hp.trim().to_string();
        }
        if let Some(arr) = params.get("backup_targets").and_then(|v| v.as_array()) {
            lc.backup_targets = arr
                .iter()
                .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .collect();
        }
        if let Some(pol) = params.get("member_storage_policy").and_then(|v| v.as_str()) {
            lc.member_storage_policy = match pol.trim().to_ascii_lowercase().as_str() {
                "full_mirror" => MemberStoragePolicy::FullMirror,
                "none" => MemberStoragePolicy::None,
                _ => MemberStoragePolicy::InstalledOnly,
            };
        }
        if let Some(v) = params.get("save_vault_dir").and_then(|v| v.as_str()) {
            lc.save_vault_dir = v.trim().to_string();
        }
        if let Some(v) = params.get("launchbox_root").and_then(|v| v.as_str()) {
            lc.launchbox_root = v.trim().to_string();
        }
        if let Some(v) = params.get("rpcs3_root").and_then(|v| v.as_str()) {
            lc.rpcs3_root = v.trim().to_string();
        }
        if let Some(arr) = params.get("launchbox_platforms").and_then(|v| v.as_array()) {
            let list: Vec<String> = arr
                .iter()
                .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .collect();
            if !list.is_empty() {
                lc.launchbox_platforms = list;
            }
        }
        if let Some(arr) = params.get("watched_save_roots").and_then(|v| v.as_array()) {
            lc.watched_save_roots = arr
                .iter()
                .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .collect();
        }
        if let Some(arr) = params.get("game_roots").and_then(|v| v.as_array()) {
            let mut roots = Vec::new();
            for item in arr {
                if let Some(s) = item.as_str() {
                    let p = s.trim();
                    if !p.is_empty() {
                        roots.push(GameRootConfig {
                            id: catalog::slugify_id(p),
                            path: p.to_string(),
                            label: p.to_string(),
                            platform_hint: None,
                        });
                    }
                } else if let Ok(gr) = serde_json::from_value::<GameRootConfig>(item.clone()) {
                    roots.push(gr);
                }
            }
            lc.game_roots = roots;
        }
        if let Some(meta) = params.get("metadata").and_then(|v| v.as_object()) {
            if let Some(b) = meta.get("launchbox_local_enabled").and_then(|v| v.as_bool()) {
                lc.metadata.launchbox_local_enabled = b;
            }
            if let Some(s) = meta.get("igdb_client_id").and_then(|v| v.as_str()) {
                lc.metadata.igdb_client_id = s.trim().to_string();
            }
            if let Some(s) = meta.get("igdb_client_secret").and_then(|v| v.as_str()) {
                lc.metadata.igdb_client_secret = s.trim().to_string();
            }
            if let Some(s) = meta.get("steamgriddb_api_key").and_then(|v| v.as_str()) {
                lc.metadata.steamgriddb_api_key = s.trim().to_string();
            }
        }
        let old_vault = lc.vault_path();
        lc.normalize();
        let new_vault = lc.vault_path();
        let config_json = lc.to_redacted_json();
        if self.persist_runtime {
            lc.save_to(&LibraryConfig::runtime_path())?;
        }
        drop(lc);
        if self.persist_runtime && new_vault != old_vault {
            *self.catalog.write() = catalog::load_catalog(&new_vault);
            *self.portal.write() = portal::PortalData::load(&new_vault);
            *self.drop_sessions.lock() = portal::load_sessions(&new_vault);
            *self.lobby.write() = lobby::LanLobbySession::load(&new_vault);
        }
        Ok(json!({ "ok": true, "config": config_json }))
    }

    fn rpc_scan_launchbox(&self, params: Value) -> Result<Value, String> {
        self.require_host()?;
        let lc = self.cfg.read().clone();
        let lb_root_str = params
            .get("launchbox_root")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&lc.launchbox_root);
        if lb_root_str.is_empty() {
            return Err("launchbox_root is not configured".into());
        }
        let lb_root = PathBuf::from(lb_root_str);
        if !lb_root.join("Data").join("Platforms").is_dir() {
            return Err(format!(
                "LaunchBox Data/Platforms directory not found under '{}'",
                lb_root.display()
            ));
        }

        let platforms: Vec<String> = params
            .get("platforms")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| lc.launchbox_platforms.clone());

        let emulators = catalog::parse_emulators_xml(&lb_root);
        let mut all_scanned = Vec::new();
        let mut scanned_platforms = Vec::new();

        for plat in &platforms {
            let xml_path = lb_root.join("Data").join("Platforms").join(format!("{plat}.xml"));
            if !xml_path.is_file() {
                continue;
            }
            let items =
                catalog::parse_launchbox_platform_xml(&xml_path, &lb_root, &emulators, &self.hostname)?;
            scanned_platforms.push(json!({ "platform": plat, "entries": items.len() }));
            all_scanned.extend(items);
        }

        let (added, updated, total) = {
            let mut cat = self.catalog.write();
            let (a, u) = catalog::merge_scanned_entries(&mut cat, all_scanned, &self.hostname);
            // Copy any imported artwork directly into HRPC's own vault store so external folders are never needed.
            let _mig = metadata::migrate_external_artwork_to_vault(&lc.vault_path(), &mut cat);
            (a, u, cat.games.len())
        };
        self.save_catalog_if_persistent()?;

        Ok(json!({
            "ok": true,
            "platforms_scanned": scanned_platforms,
            "added": added,
            "updated": updated,
            "total_catalog_games": total,
        }))
    }

    fn rpc_scan_roots(&self) -> Result<Value, String> {
        self.require_host()?;
        let lc = self.cfg.read().clone();
        let discovered = {
            let cat = self.catalog.read();
            catalog::scan_unlisted_game_roots(&lc.game_roots, &cat.games, &self.hostname)
        };
        let count = discovered.len();
        {
            let mut cat = self.catalog.write();
            catalog::merge_scanned_entries(&mut cat, discovered, &self.hostname);
        }
        self.save_catalog_if_persistent()?;
        Ok(json!({
            "ok": true,
            "discovered_unlisted": count,
            "total_catalog_games": self.catalog.read().games.len(),
        }))
    }

    fn rpc_catalog_list(&self, params: Value) -> Result<Value, String> {
        let q = params
            .get("q")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let platform = params
            .get("platform")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let readiness = params
            .get("readiness")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let runtime = params
            .get("runtime")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let installed_only = params
            .get("installed_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let cat = self.catalog.read();
        let mut items: Vec<&GameEntry> = cat
            .games
            .values()
            .filter(|g| {
                if installed_only && !g.installed_on_host {
                    return false;
                }
                if !platform.is_empty() && g.platform.to_ascii_lowercase() != platform {
                    return false;
                }
                if !q.is_empty()
                    && !g.title.to_ascii_lowercase().contains(&q)
                    && !g.source.to_ascii_lowercase().contains(&q)
                    && !g.metadata.developer.to_ascii_lowercase().contains(&q)
                {
                    return false;
                }
                if !readiness.is_empty() {
                    let st = serde_json::to_value(g.readiness)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    if st != readiness {
                        return false;
                    }
                }
                if !runtime.is_empty() {
                    let rt_s = serde_json::to_value(g.runtime_kind)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    if rt_s != runtime {
                        return false;
                    }
                }
                true
            })
            .collect();

        // Installed & Ready games first, then alphabetical.
        items.sort_by(|a, b| {
            let a_ready = (a.readiness == ReadinessStage::Ready) as u8;
            let b_ready = (b.readiness == ReadinessStage::Ready) as u8;
            b_ready
                .cmp(&a_ready)
                .then_with(|| b.installed_on_host.cmp(&a.installed_on_host))
                .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
        });

        Ok(json!({
            "ok": true,
            "count": items.len(),
            "last_scan_utc": cat.last_scan_utc,
            "games": items,
        }))
    }

    fn rpc_game_update(&self, params: Value) -> Result<Value, String> {
        self.require_host()?;
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let updated = {
            let mut cat = self.catalog.write();
            let g = cat
                .games
                .get_mut(game_id)
                .ok_or_else(|| format!("game '{game_id}' not found"))?;
            if let Some(pol) = params.get("save_sync_policy").and_then(|v| v.as_str()) {
                g.save_sync_policy = pol.trim().to_string();
            }
            if let Some(notes) = params.get("notes").and_then(|v| v.as_str()) {
                g.notes = notes.to_string();
            }
            if let Some(spec) = params.get("save_spec") {
                let parsed: catalog::SavePathSpec = serde_json::from_value(spec.clone())
                    .map_err(|e| format!("invalid save_spec: {e}"))?;
                g.checklist.save_located = !parsed.canonical_template.trim().is_empty();
                g.save_spec = Some(parsed);
            }
            g.readiness = g.checklist.compute_stage();
            g.updated_at_utc = chrono::Utc::now().to_rfc3339();
            g.clone()
        };
        self.save_catalog_if_persistent()?;
        Ok(json!({ "ok": true, "game": updated }))
    }

    fn rpc_prime_start(&self, params: Value) -> Result<Value, String> {
        self.require_host()?;
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let mode = params
            .get("mode")
            .and_then(|v| v.as_str())
            .map(PrimingMode::from_str_lossy)
            .unwrap_or(PrimingMode::EnvSandbox);

        let lc = self.cfg.read().clone();
        let game = self
            .catalog
            .read()
            .games
            .get(game_id)
            .cloned()
            .ok_or_else(|| format!("game '{game_id}' not found"))?;

        let target_save_path = params.get("target_save_path").and_then(|v| v.as_str());
        let sess = primer::start_priming_session(
            &lc.vault_path(),
            &game,
            mode,
            &lc.watched_save_roots,
            target_save_path,
        )?;
        let pid = sess.pid;
        let sandbox_dir = sess.sandbox_dir.clone();
        let stashed_save = sess.stashed_save.clone();
        self.priming_sessions
            .lock()
            .insert(game_id.to_string(), sess);

        if let Some(g) = self.catalog.write().games.get_mut(game_id) {
            g.readiness = ReadinessStage::Priming;
        }
        let _ = self.save_catalog_if_persistent();

        Ok(json!({
            "ok": true,
            "game_id": game_id,
            "mode": mode,
            "pid": pid,
            "sandbox_dir": sandbox_dir,
            "stashed_save": stashed_save,
        }))
    }

    fn rpc_prime_status(&self, params: Value) -> Result<Value, String> {
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let mut guard = self.priming_sessions.lock();
        let sess = guard
            .get_mut(game_id)
            .ok_or_else(|| format!("no active priming session for '{game_id}'"))?;
        Ok(primer::session_live_preview(sess))
    }

    fn rpc_prime_finish(&self, params: Value) -> Result<Value, String> {
        self.require_host()?;
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let selected_save_path = params.get("selected_save_path").and_then(|v| v.as_str());
        let force_capture = params
            .get("force_capture")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let relearn = params
            .get("relearn")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let config_excludes: Vec<String> = params
            .get("config_excludes")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let mut sess = self
            .priming_sessions
            .lock()
            .remove(game_id)
            .ok_or_else(|| format!("no active priming session for '{game_id}'"))?;

        let vault = self.cfg.read().vault_path();
        let res = {
            let mut cat = self.catalog.write();
            match cat.games.get_mut(game_id) {
                Some(game) => primer::finish_priming_session(
                    &vault,
                    &mut sess,
                    game,
                    selected_save_path,
                    config_excludes,
                    force_capture,
                    relearn,
                ),
                None => Err(format!("game '{game_id}' not found")),
            }
        };
        let res = match res {
            Ok(v) => v,
            Err(e) => {
                self.priming_sessions
                    .lock()
                    .insert(game_id.to_string(), sess);
                return Err(e);
            }
        };
        self.save_catalog_if_persistent()?;
        Ok(res)
    }

    fn rpc_save_redirect(&self, params: Value) -> Result<Value, String> {
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let lc = self.cfg.read().clone();
        let profile_id = params
            .get("profile_id")
            .and_then(|v| v.as_str())
            .unwrap_or(&lc.default_profile);

        let game = self
            .catalog
            .read()
            .games
            .get(game_id)
            .cloned()
            .ok_or_else(|| format!("game '{game_id}' not found"))?;

        let expected_path = if let Some(explicit) = params
            .get("expected_path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            PathBuf::from(explicit)
        } else if let Some(ref spec) = game.save_spec {
            let gd = game.install_dir.as_deref().map(PathBuf::from);
            redirect::expand_portable_template(&spec.canonical_template, gd.as_deref(), None)?
        } else {
            return Err("game has no save_spec; run sandbox priming or set save_spec first".into());
        };

        let mut excludes = bundle::default_shader_excludes();
        if let Some(ref spec) = game.save_spec {
            excludes.extend(spec.config_exclude_globs.clone());
        }

        let res = redirect::link_save_dir(
            &lc.vault_path(),
            game_id,
            profile_id,
            &expected_path,
            &lc.redirect_mode,
            &excludes,
            &self.hostname,
        )?;

        {
            let mut cat = self.catalog.write();
            if let Some(g) = cat.games.get_mut(game_id) {
                g.checklist.save_located = true;
                g.checklist.redirect_linked = true;
                g.readiness = g.checklist.compute_stage();
                g.updated_at_utc = chrono::Utc::now().to_rfc3339();
            }
        }
        self.save_catalog_if_persistent()?;
        Ok(res)
    }

    fn rpc_save_snapshot(&self, params: Value) -> Result<Value, String> {
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let lc = self.cfg.read().clone();
        let profile_id = params
            .get("profile_id")
            .and_then(|v| v.as_str())
            .unwrap_or(&lc.default_profile);

        let game = self
            .catalog
            .read()
            .games
            .get(game_id)
            .cloned()
            .ok_or_else(|| format!("game '{game_id}' not found"))?;

        let source_dir = if let Some(explicit) = params
            .get("source_dir")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            PathBuf::from(explicit)
        } else {
            let vault_dir = profiles::vault_save_dir(&lc.vault_path(), profile_id, game_id);
            if vault_dir.is_dir() {
                vault_dir
            } else if let Some(ref spec) = game.save_spec {
                let gd = game.install_dir.as_deref().map(PathBuf::from);
                redirect::expand_portable_template(&spec.canonical_template, gd.as_deref(), None)?
            } else {
                return Err("no save directory or save_spec configured for game".into());
            }
        };

        let mut excludes = bundle::default_shader_excludes();
        if let Some(ref spec) = game.save_spec {
            excludes.extend(spec.config_exclude_globs.clone());
        }

        let res = profiles::snapshot_save(
            &lc.vault_path(),
            profile_id,
            game_id,
            &source_dir,
            &excludes,
            &self.hostname,
            lc.corruption_guard,
        )?;

        {
            let mut cat = self.catalog.write();
            if let Some(g) = cat.games.get_mut(game_id) {
                g.checklist.save_located = true;
                g.checklist.compressed_archived = true;
                g.latest_save_blake3 = res["manifest"]["content_blake3"]
                    .as_str()
                    .map(str::to_string);
                g.latest_revision = res["manifest"]["revision_seq"].as_u64().unwrap_or(0);
                g.readiness = g.checklist.compute_stage();
                g.updated_at_utc = chrono::Utc::now().to_rfc3339();
            }
        }
        self.save_catalog_if_persistent()?;
        Ok(res)
    }

    fn rpc_verify_launch(&self, params: Value) -> Result<Value, String> {
        self.require_host()?;
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let confirm_loaded = params
            .get("confirm_loaded")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let lc = self.cfg.read().clone();
        let profile_id = params
            .get("profile_id")
            .and_then(|v| v.as_str())
            .unwrap_or(&lc.default_profile);

        let game = self
            .catalog
            .read()
            .games
            .get(game_id)
            .cloned()
            .ok_or_else(|| format!("game '{game_id}' not found"))?;

        let vault_save = profiles::vault_save_dir(&lc.vault_path(), profile_id, game_id);
        let audit = profiles::audit_save_dir(&vault_save, &bundle::default_shader_excludes());
        if !audit.healthy {
            return Err(format!(
                "cannot verify launch: save audit unhealthy ({:?})",
                audit.warnings
            ));
        }

        if confirm_loaded {
            let updated = {
                let mut cat = self.catalog.write();
                let g = cat.games.get_mut(game_id).unwrap();
                g.checklist.launch_verified = true;
                g.readiness = g.checklist.compute_stage();
                g.updated_at_utc = chrono::Utc::now().to_rfc3339();
                g.clone()
            };
            self.save_catalog_if_persistent()?;
            return Ok(json!({
                "ok": true,
                "status": "VerifiedLoaded",
                "readiness": updated.readiness,
                "checklist": updated.checklist,
            }));
        }

        let exe = game
            .executable_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .ok_or_else(|| "no local executable_path to launch".to_string())?;

        let mut cmd = std::process::Command::new(&exe);
        if let Some(ref gd) = game.install_dir {
            let p = Path::new(gd);
            if p.is_dir() {
                cmd.current_dir(p);
            }
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("spawn '{}' for verify_launch: {e}", exe.display()))?;
        Ok(json!({
            "ok": true,
            "status": "LaunchedForVerification",
            "pid": child.id(),
            "audit": audit,
            "next_step": "Confirm existing save loads cleanly, then call library.verify_launch with confirm_loaded=true",
        }))
    }

    fn rpc_save_push_backup(&self, params: Value) -> Result<Value, String> {
        let game_id = params
            .get("game_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing game_id".to_string())?;
        let lc = self.cfg.read().clone();
        let profile_id = params
            .get("profile_id")
            .and_then(|v| v.as_str())
            .unwrap_or(&lc.default_profile);

        let manifest = profiles::read_manifest(&lc.vault_path(), profile_id, game_id)
            .ok_or_else(|| "no save manifest yet; run library.save_snapshot first".to_string())?;
        let bundle_bytes = fs::read(&manifest.bundle_path)
            .map_err(|e| format!("read bundle {}: {e}", manifest.bundle_path))?;
        let b64 = encode_b64(&bundle_bytes);

        let targets: Vec<String> = params
            .get("targets")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| lc.backup_targets.clone());
        if targets.is_empty() {
            return Err("no backup_targets configured".into());
        }
        let peers = self
            .peers
            .as_ref()
            .ok_or_else(|| "peer table unavailable".to_string())?;
        let rt = self
            .rt
            .as_ref()
            .ok_or_else(|| "tokio runtime unavailable".to_string())?;

        let game = self
            .catalog
            .read()
            .games
            .get(game_id)
            .cloned()
            .ok_or_else(|| format!("game '{game_id}' not found"))?;

        let mut results = Vec::new();
        let mut synced_ok = Vec::new();
        let snapshot_peers = peers.read().clone();

        for target in targets {
            // Exclude disparate architectures (macOS / ARM / RPi) from binary/save data transfer.
            if let Some(pi) = hrpc_mesh::select_peer(&snapshot_peers, &target)
                && (pi.os.eq_ignore_ascii_case("macos")
                    || pi.capabilities.iter().any(|c| c == "library_observer"))
                && !lc.allow_disparate_arch_transfer
            {
                results.push(json!({
                    "target": target,
                    "ok": false,
                    "skipped": true,
                    "reason": "disparate architecture observer excluded from data transfer",
                }));
                continue;
            }

            let payload = json!({
                "profile_id": profile_id,
                "game_id": game_id,
                "game": game,
                "manifest": manifest,
                "bundle_b64": b64,
                "source_peer": self.hostname,
            });
            let resp = rt.block_on(hrpc_mesh::forward_rpc(
                peers,
                &target,
                "library.save_receive_bundle",
                payload,
            ));
            if resp.ok {
                synced_ok.push(target.clone());
            }
            results.push(json!({
                "target": target,
                "ok": resp.ok,
                "error": resp.error,
                "result": resp.result,
            }));
        }

        if !synced_ok.is_empty() {
            {
                let mut cat = self.catalog.write();
                if let Some(g) = cat.games.get_mut(game_id) {
                    g.checklist.fleet_synced = true;
                    for p in &synced_ok {
                        if !g.synced_peers.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                            g.synced_peers.push(p.clone());
                        }
                    }
                    g.readiness = g.checklist.compute_stage();
                    g.updated_at_utc = chrono::Utc::now().to_rfc3339();
                }
            }
            self.save_catalog_if_persistent()?;
        }

        Ok(json!({
            "ok": !synced_ok.is_empty(),
            "synced_peers": synced_ok,
            "results": results,
        }))
    }

    fn rpc_save_receive_bundle(&self, params: Value) -> Result<Value, String> {
        let lc = self.cfg.read().clone();
        if !lc.is_local_data_transfer_eligible() || lc.role == NodeLibraryRole::Observer {
            return Err(format!(
                "forbidden: node '{}' ({}/{}) is an observer excluded from data transfer",
                self.hostname,
                hrpc_hal::os_name(),
                hrpc_hal::arch_name()
            ));
        }

        let game_id = validate_id(
            params
                .get("game_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing game_id".to_string())?,
            "game_id",
        )?
        .to_string();
        let profile_id = validate_id(
            params
                .get("profile_id")
                .and_then(|v| v.as_str())
                .unwrap_or(&lc.default_profile),
            "profile_id",
        )?
        .to_string();
        let allow_new_transfer = params
            .get("allow_new_transfer")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if lc.member_storage_policy == MemberStoragePolicy::InstalledOnly && !allow_new_transfer {
            let installed_here = self
                .catalog
                .read()
                .games
                .get(&game_id)
                .is_some_and(|g| g.installed_on_host);
            if !installed_here {
                return Err(format!(
                    "member_storage_policy=installed_only: '{game_id}' is not installed/transferred to '{}'",
                    self.hostname
                ));
            }
        }

        let bundle_b64 = params
            .get("bundle_b64")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing bundle_b64".to_string())?;
        let raw_bytes = decode_b64(bundle_b64)?;
        let expected_b3 = params["manifest"]["bundle_blake3"].as_str();

        let vault = lc.vault_path();
        let gen_dir = profiles::vault_generations_dir(&vault, &profile_id, &game_id);
        fs::create_dir_all(&gen_dir).map_err(|e| format!("mkdir {}: {e}", gen_dir.display()))?;
        let ts = chrono::Utc::now().timestamp();
        let rx_bkp = gen_dir.join(format!("rx_{ts}.bkp"));
        fs::write(&rx_bkp, &raw_bytes).map_err(|e| format!("write rx bundle: {e}"))?;

        let header = bundle::verify_bundle(&rx_bkp, expected_b3)?;
        let dest_save = profiles::vault_save_dir(&vault, &profile_id, &game_id);
        if dest_save.is_dir() {
            let _ = profiles::snapshot_save(
                &vault,
                &profile_id,
                &game_id,
                &dest_save,
                &[],
                &self.hostname,
                false,
            );
        }
        bundle::unpack_bundle(&rx_bkp, &dest_save)?;

        if let Ok(game_entry) = serde_json::from_value::<GameEntry>(params["game"].clone()) {
            let mut cat = self.catalog.write();
            cat.games.insert(game_id.clone(), game_entry);
        }
        self.save_catalog_if_persistent()?;

        Ok(json!({
            "ok": true,
            "received_on": self.hostname,
            "sync_role": lc.role.as_str(),
            "game_id": game_id,
            "profile_id": profile_id,
            "files": header.files.len(),
            "total_uncompressed_bytes": header.total_uncompressed_bytes,
        }))
    }

    fn rpc_fleet_heartbeat(&self) -> Value {
        let lc = self.cfg.read().clone();
        let cat = self.catalog.read();
        let mut nodes = vec![json!({
            "name": self.hostname,
            "node_id": self.node_id,
            "os": hrpc_hal::os_name(),
            "arch": hrpc_hal::arch_name(),
            "online": true,
            "sync_role": lc.role.as_str(),
            "data_transfer_eligible": lc.is_local_data_transfer_eligible(),
            "local": true,
        })];

        let mut eligible_online = usize::from(lc.is_local_data_transfer_eligible());
        let mut observers_online = usize::from(!lc.is_local_data_transfer_eligible());

        if let Some(ref peers) = self.peers {
            for p in peers.read().iter() {
                let has_lib = p.modules.iter().any(|m| m.id == "library");
                if !has_lib {
                    continue;
                }
                let is_obs = p.os.eq_ignore_ascii_case("macos")
                    || p.capabilities.iter().any(|c| c == "library_observer");
                let is_host = p.capabilities.iter().any(|c| c == "library_host");
                let is_backup = p
                    .capabilities
                    .iter()
                    .any(|c| c == "library_backup_replica")
                    || lc
                        .backup_targets
                        .iter()
                        .any(|b| b.eq_ignore_ascii_case(&p.name));
                let role_lbl = if is_host {
                    "catalog_host"
                } else if is_obs {
                    "observer"
                } else if is_backup {
                    "backup_replica"
                } else {
                    "member"
                };
                if p.online {
                    if is_obs {
                        observers_online += 1;
                    } else {
                        eligible_online += 1;
                    }
                }
                nodes.push(json!({
                    "name": p.name,
                    "node_id": p.node_id,
                    "os": p.os,
                    "online": p.online,
                    "rtt_ms": p.rtt_ms,
                    "sync_role": role_lbl,
                    "data_transfer_eligible": !is_obs,
                    "local": false,
                }));
            }
        }

        let total = cat.games.len();
        let installed = cat.games.values().filter(|g| g.installed_on_host).count();
        let primed = cat.games.values().filter(|g| g.checklist.primed).count();
        let ready = cat
            .games
            .values()
            .filter(|g| g.readiness == ReadinessStage::Ready)
            .count();

        json!({
            "ok": true,
            "local_role": lc.role.as_str(),
            "backup_targets": lc.backup_targets,
            "min_sync_peers": lc.min_sync_peers,
            "eligible_online_count": eligible_online,
            "observers_online_count": observers_online,
            "quorum_met": (eligible_online as u64) >= lc.min_sync_peers,
            "catalog_counts": {
                "total": total,
                "installed": installed,
                "primed": primed,
                "ready": ready,
            },
            "nodes": nodes,
        })
    }

    fn save_portal_if_persistent(&self) -> Result<(), String> {
        if !self.persist_runtime {
            return Ok(());
        }
        let vault = self.cfg.read().vault_path();
        self.portal.read().save(&vault)
    }

    fn save_seats_if_persistent(&self) {
        if !self.persist_runtime {
            return;
        }
        let path = hrpc_hal::data_dir().join("active_seats.json");
        let _ = self.seats.read().save(&path);
    }

    fn save_lobby_if_persistent(&self) {
        if !self.persist_runtime {
            return;
        }
        let vault = self.cfg.read().vault_path();
        let _ = self.lobby.read().save(&vault);
    }

    fn local_tailscale_ip(&self) -> Option<String> {
        hrpc_mesh::cached_self_address().filter(|s| !s.trim().is_empty())
    }

    fn local_drop_urls(&self, settings: &portal::PortalSettings) -> Value {
        let lan_ip = portal::detect_primary_lan_ip();
        let ts_ip = self.local_tailscale_ip();
        portal::build_local_drop_urls(
            settings,
            lan_ip.as_deref(),
            ts_ip.as_deref(),
            &self.hostname,
        )
    }

    pub fn portal_is_lan_only(&self) -> bool {
        self.portal.read().settings.lan_only
    }

    pub fn portal_is_enabled(&self) -> bool {
        self.portal.read().settings.enabled
    }

    pub fn portal_dedicated_bind(&self) -> Option<String> {
        let p = self.portal.read();
        if !p.settings.enabled {
            return None;
        }
        let b = p.settings.dedicated_bind.trim();
        if b.is_empty() {
            None
        } else {
            Some(b.to_string())
        }
    }

    pub fn portal_public_info(&self) -> Value {
        let p = self.portal.read();
        let urls = self.local_drop_urls(&p.settings);
        let lob = self.lobby.read();
        json!({
            "ok": true,
            "enabled": p.settings.enabled,
            "lan_only": p.settings.lan_only,
            "portal_name": p.settings.portal_name,
            "allow_friend_save_sync": p.settings.allow_friend_save_sync,
            "host_name": self.hostname,
            "lan_ip": urls["lan_ip"],
            "recommended_drop_url": urls["recommended_drop_url"],
            "lobby_active": lob.active,
            "lobby_game_title": if lob.active { Value::String(lob.game_title.clone()) } else { Value::Null },
        })
    }

    pub fn portal_export_friend_profile_container(
        &self,
        token: &str,
    ) -> Result<(String, Vec<u8>), String> {
        let (profile_id, allowed_games) = {
            let p = self.portal.read();
            let sessions = self.drop_sessions.lock();
            let acct = portal::validate_session(&p, &sessions, token)?;
            let cat = self.catalog.read();
            let ids: Vec<String> = cat
                .games
                .values()
                .filter(|g| acct.can_access_game(g))
                .map(|g| g.id.clone())
                .collect();
            (acct.profile_id.clone(), ids)
        };
        self.export_profile_container_bytes(&profile_id, &allowed_games)
    }

    pub fn export_profile_container_bytes(
        &self,
        profile_id: &str,
        game_ids: &[String],
    ) -> Result<(String, Vec<u8>), String> {
        let vault = self.cfg.read().vault_path();
        let cat = self.catalog.read();
        let tmp_zip = std::env::temp_dir().join(format!(
            "hrpc_container_{}_{}.hrpcpack.zip",
            profile_id,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let res = carry::export_profile_container(
            &vault,
            &cat,
            profile_id,
            game_ids,
            &self.hostname,
            &tmp_zip,
        );
        drop(cat);
        let _ = res?;
        let bytes = fs::read(&tmp_zip).map_err(|e| format!("read container: {e}"))?;
        let _ = fs::remove_file(&tmp_zip);
        Ok((format!("{profile_id}-profile.hrpcpack.zip"), bytes))
    }

    pub fn portal_lobby_status(&self, token: &str) -> Result<Value, String> {
        let p = self.portal.read();
        let sessions = self.drop_sessions.lock();
        let _acct = portal::validate_session(&p, &sessions, token)?;
        drop(sessions);
        drop(p);
        let mut v = self.lobby.read().to_json();
        v["ok"] = json!(true);
        Ok(v)
    }

    pub fn portal_lobby_report_ready(
        &self,
        token: &str,
        ready: bool,
        parity_code: Option<&str>,
        machine: Option<&str>,
    ) -> Result<Value, String> {
        let (profile_id, display_name, avatar_color) = {
            let p = self.portal.read();
            let sessions = self.drop_sessions.lock();
            let acct = portal::validate_session(&p, &sessions, token)?;
            let color = if acct.avatar_color.trim().is_empty() {
                profiles::default_avatar_color(&acct.profile_id)
            } else {
                acct.avatar_color.clone()
            };
            (acct.profile_id.clone(), acct.display_name.clone(), color)
        };
        let mut lob = self.lobby.write();
        if !lob.active {
            return Err("no active LAN session lobby right now".into());
        }
        let key = format!("drop:{profile_id}");
        let entry = lob.upsert_participant(
            &key,
            &display_name,
            &profile_id,
            &avatar_color,
            machine.unwrap_or("LAN Drop Device"),
            None,
            parity_code,
            ready,
        );
        let out = lob.to_json();
        drop(lob);
        self.save_lobby_if_persistent();
        Ok(json!({ "ok": true, "participant": entry, "lobby": out }))
    }

    pub fn portal_login(&self, username: &str, passcode: &str) -> Result<(String, Value), String> {
        let vault = self.cfg.read().vault_path();
        let cat = self.catalog.read();
        let (sess, friend_json) = {
            let mut p = self.portal.write();
            let mut sessions = self.drop_sessions.lock();
            portal::authenticate_and_ensure_stub(
                &mut p,
                &vault,
                &cat,
                username,
                passcode,
                &mut sessions,
            )?
        };
        drop(cat);
        let _ = self.save_portal_if_persistent();
        self.save_sessions_if_persistent();
        Ok((
            sess.token.clone(),
            json!({
                "ok": true,
                "token": sess.token,
                "expires_at_epoch_s": sess.expires_at_epoch_s,
                "friend": friend_json,
            }),
        ))
    }

    fn save_sessions_if_persistent(&self) {
        if !self.persist_runtime {
            return;
        }
        let vault = self.cfg.read().vault_path();
        let sessions = self.drop_sessions.lock();
        let _ = portal::save_sessions(&vault, &sessions);
    }

    pub fn portal_logout(&self, token: &str) {
        self.drop_sessions.lock().remove(token.trim());
        self.save_sessions_if_persistent();
    }

    pub fn portal_me(&self, token: &str) -> Result<Value, String> {
        let p = self.portal.read();
        let sessions = self.drop_sessions.lock();
        let acct = portal::validate_session(&p, &sessions, token)?;
        Ok(json!({
            "ok": true,
            "portal_name": p.settings.portal_name,
            "allow_friend_save_sync": p.settings.allow_friend_save_sync,
            "friend": acct.to_redacted_json(),
        }))
    }

    pub fn portal_list_games(&self, token: &str) -> Result<Value, String> {
        let p = self.portal.read();
        let sessions = self.drop_sessions.lock();
        let acct = portal::validate_session(&p, &sessions, token)?;
        let cat = self.catalog.read();
        let mut games = Vec::new();
        for g in cat.games.values() {
            if !acct.can_access_game(g) {
                continue;
            }
            let (file_count, total_bytes, parity) = if let Some(ref dir) = g.install_dir {
                match portal::list_game_files(&g.id, &g.title, Path::new(dir), false) {
                    Ok(m) => (m.file_count, m.total_bytes, g.parity_fingerprint.clone().unwrap_or(m.parity_code)),
                    Err(_) => (0, 0, g.parity_fingerprint.clone().unwrap_or_default()),
                }
            } else {
                (0, 0, g.parity_fingerprint.clone().unwrap_or_default())
            };
            games.push(json!({
                "id": g.id,
                "title": g.title,
                "platform": g.platform,
                "runtime_kind": g.runtime_kind,
                "developer": g.metadata.developer,
                "genre": g.metadata.genre,
                "description": g.metadata.description,
                "has_cover": g.metadata.cover_local_path.is_some(),
                "file_count": file_count,
                "total_bytes": total_bytes,
                "parity_code": parity,
                "readiness": g.readiness,
                "has_save_slot": p.settings.allow_friend_save_sync && g.save_spec.is_some(),
            }));
        }
        Ok(json!({ "ok": true, "games": games }))
    }

    fn require_friend_game(&self, token: &str, game_id: &str) -> Result<(String, String, GameEntry), String> {
        let p = self.portal.read();
        let sessions = self.drop_sessions.lock();
        let acct = portal::validate_session(&p, &sessions, token)?;
        let cat = self.catalog.read();
        let g = cat
            .games
            .get(game_id)
            .ok_or_else(|| format!("game '{game_id}' not found"))?;
        if !acct.can_access_game(g) {
            return Err("forbidden: game is not shared with your account".into());
        }
        Ok((acct.username.clone(), acct.profile_id.clone(), g.clone()))
    }

    pub fn portal_game_files(&self, token: &str, game_id: &str) -> Result<Value, String> {
        let (_, _, g) = self.require_friend_game(token, game_id)?;
        let dir = g
            .install_dir
            .as_deref()
            .ok_or_else(|| "game has no install directory on host".to_string())?;
        let man = portal::list_game_files(&g.id, &g.title, Path::new(dir), false)?;
        Ok(json!({ "ok": true, "manifest": man }))
    }

    pub fn portal_game_manifest(&self, token: &str, game_id: &str) -> Result<Value, String> {
        let (_, _, g) = self.require_friend_game(token, game_id)?;
        let dir = g
            .install_dir
            .as_deref()
            .ok_or_else(|| "game has no install directory on host".to_string())?;
        let man = portal::list_game_files(&g.id, &g.title, Path::new(dir), false)?;
        Ok(serde_json::to_value(man).unwrap_or_else(|_| json!({ "ok": false })))
    }

    pub fn portal_resolve_file(
        &self,
        token: &str,
        game_id: &str,
        rel_path: &str,
    ) -> Result<(PathBuf, String), String> {
        let (username, _, g) = self.require_friend_game(token, game_id)?;
        let dir = g
            .install_dir
            .as_deref()
            .ok_or_else(|| "game has no install directory on host".to_string())?;
        let resolved = portal::resolve_game_file(Path::new(dir), rel_path)?;
        if let Some(acct) = self.portal.write().friends.get_mut(&username) {
            acct.download_count = acct.download_count.saturating_add(1);
        }
        let _ = self.save_portal_if_persistent();
        Ok(resolved)
    }

    pub fn portal_resolve_artwork(
        &self,
        token: &str,
        game_id: &str,
        kind: &str,
    ) -> Result<PathBuf, String> {
        let (_, _, _) = self.require_friend_game(token, game_id)?;
        self.resolve_artwork_file(game_id, kind)
    }

    pub fn portal_get_friend_save(
        &self,
        token: &str,
        game_id: &str,
    ) -> Result<(PathBuf, String), String> {
        let (username, profile_id, _) = self.require_friend_game(token, game_id)?;
        if !self.portal.read().settings.allow_friend_save_sync {
            return Err("friend save sync is disabled by host".into());
        }
        let vault = self.cfg.read().vault_path();
        if let Some(man) = profiles::read_manifest(&vault, &profile_id, game_id) {
            let p = PathBuf::from(&man.bundle_path);
            if p.is_file() {
                return Ok((p, format!("{game_id}-{username}.bkp")));
            }
        }
        let save_dir = profiles::vault_save_dir(&vault, &profile_id, game_id);
        if save_dir.is_dir()
            && bundle::hash_directory(&save_dir, &bundle::default_shader_excludes())
                .is_ok_and(|s| s.file_count > 0)
        {
            let tmp_bkp = profiles::vault_generations_dir(&vault, &profile_id, game_id)
                .join(format!("export_{}.bkp", chrono::Utc::now().timestamp()));
            let _ = bundle::pack_directory(
                &save_dir,
                game_id,
                &profile_id,
                &bundle::default_shader_excludes(),
                &tmp_bkp,
            )?;
            return Ok((tmp_bkp, format!("{game_id}-{username}.bkp")));
        }
        let base_bkp = profiles::vault_baseline_dir(&vault, game_id).join("baseline.bkp");
        if base_bkp.is_file() {
            return Ok((base_bkp, format!("{game_id}-{username}-baseline.bkp")));
        }
        Err("no save bundle available yet for your profile".into())
    }

    pub fn portal_put_friend_save(
        &self,
        token: &str,
        game_id: &str,
        bytes: &[u8],
    ) -> Result<Value, String> {
        let (username, profile_id, _) = self.require_friend_game(token, game_id)?;
        let (portal_ok, user_ok) = {
            let p = self.portal.read();
            let u = p
                .friends
                .get(&username)
                .is_some_and(|a| a.allow_save_upload);
            (p.settings.allow_friend_save_sync, u)
        };
        if !portal_ok || !user_ok {
            return Err("save upload is disabled for your account".into());
        }
        if bytes.is_empty() {
            return Err("empty save bundle rejected".into());
        }
        if bytes.len() > 128 * 1024 * 1024 {
            return Err("save bundle exceeds 128 MiB limit".into());
        }
        let vault = self.cfg.read().vault_path();
        let gen_dir = profiles::vault_generations_dir(&vault, &profile_id, game_id);
        fs::create_dir_all(&gen_dir).map_err(|e| format!("mkdir {}: {e}", gen_dir.display()))?;
        let rx_path = gen_dir.join(format!("friend_up_{}.bkp", chrono::Utc::now().timestamp()));
        fs::write(&rx_path, bytes).map_err(|e| format!("write upload: {e}"))?;
        let header = bundle::verify_bundle(&rx_path, None)?;
        let dest = profiles::vault_save_dir(&vault, &profile_id, game_id);
        if dest.is_dir() {
            let _ = profiles::snapshot_save(&vault, &profile_id, game_id, &dest, &[], &username, false);
        }
        bundle::unpack_bundle(&rx_path, &dest)?;
        Ok(json!({
            "ok": true,
            "profile_id": profile_id,
            "game_id": game_id,
            "files": header.files.len(),
            "total_uncompressed_bytes": header.total_uncompressed_bytes,
        }))
    }

    pub fn portal_render_applet(
        &self,
        token: &str,
        os: &str,
        fallback_base_url: &str,
        game_id: Option<&str>,
    ) -> Result<(String, String), String> {
        let p = self.portal.read();
        let sessions = self.drop_sessions.lock();
        let acct = portal::validate_session(&p, &sessions, token)?;
        let base_url = if !p.settings.public_base_url.trim().is_empty() {
            p.settings.public_base_url.trim()
        } else {
            fallback_base_url.trim()
        };
        let is_unix = matches!(
            os.trim().to_ascii_lowercase().as_str(),
            "linux" | "macos" | "darwin" | "unix" | "sh"
        );
        if is_unix {
            Ok((
                "hrpc-drop-manager.sh".into(),
                portal::render_unix_applet_sh(base_url, &acct.username, game_id),
            ))
        } else {
            Ok((
                "hrpc-drop-manager.ps1".into(),
                portal::render_windows_applet_ps1(base_url, &acct.username, game_id),
            ))
        }
    }
}

use std::path::Path;

fn encode_b64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_b64(raw: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = raw.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte '{}'", b as char)),
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for quad in clean.chunks_exact(4) {
        let a = val(quad[0])?;
        let b = val(quad[1])?;
        let c = if quad[2] == b'=' { 0 } else { val(quad[2])? };
        let d = if quad[3] == b'=' { 0 } else { val(quad[3])? };
        let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | (d as u32);
        out.push((n >> 16) as u8);
        if quad[2] != b'=' {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if quad[3] != b'=' {
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

impl HrpcModule for LibraryModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "library".into(),
            name: "Game Library & Save-Sync".into(),
            category: "Library / Saves".into(),
            version: "0.3.0".into(),
            description: "Generic multi-platform game catalog, sandboxed first-boot priming, centralized profile save vault, and fleet sync.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let lc = self.cfg.read();
        let mut caps = if lc.library_host && lc.role == NodeLibraryRole::CatalogHost {
            vec![
                "library_host".into(),
                "game_catalog".into(),
                "save_sync_host".into(),
                "quorum_guard".into(),
                "first_boot_guard".into(),
                "sandbox_primer".into(),
            ]
        } else if !lc.is_local_data_transfer_eligible() || lc.role == NodeLibraryRole::Observer {
            vec![
                "library_observer".into(),
                "library_client".into(),
                "save_sync_client".into(),
                "quorum_guard".into(),
                "first_boot_guard".into(),
            ]
        } else if lc.role == NodeLibraryRole::BackupReplica {
            vec![
                "library_client".into(),
                "library_backup_replica".into(),
                "save_sync_client".into(),
                "quorum_guard".into(),
                "first_boot_guard".into(),
            ]
        } else {
            vec![
                "library_client".into(),
                "save_sync_client".into(),
                "quorum_guard".into(),
                "first_boot_guard".into(),
            ]
        };
        if let Some(ref s) = self.spool
            && s.is_available()
        {
            caps.push("save_relay_spool".into());
        }
        caps
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            ModuleState::Stopped
        } else if *self.role.lock().unwrap_or_else(|e| e.into_inner()) == SlotRole::Active {
            ModuleState::Active
        } else {
            ModuleState::Standby
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock().unwrap_or_else(|e| e.into_inner()) = role;
        self.running.store(true, Ordering::Relaxed);
        if role == SlotRole::Active && self.persist_runtime {
            let _ = primer::recover_orphaned_stashes(&self.cfg.read().vault_path());
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock().unwrap_or_else(|e| e.into_inner()) = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock().unwrap_or_else(|e| e.into_inner()) = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "library.status" | "library.invariants" => Ok(self.status_payload()),
            "library.config_get" => Ok(json!({
                "ok": true,
                "config": self.cfg.read().to_redacted_json(),
            })),
            "library.config_set" => self.rpc_config_set(params),
            "library.platforms_list" => {
                let lc = self.cfg.read();
                let root = params
                    .get("launchbox_root")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&lc.launchbox_root);
                let plats = if root.trim().is_empty() {
                    Vec::new()
                } else {
                    catalog::list_available_platforms(Path::new(root), &lc.launchbox_platforms)
                };
                Ok(json!({ "ok": true, "platforms": plats }))
            }
            "library.scan_launchbox" | "library.import_external_catalog" => {
                self.rpc_scan_launchbox(params)
            }
            "library.rpcs3_status" => {
                let lc = self.cfg.read().clone();
                let root = rpcs3::detect_rpcs3_root(&lc.rpcs3_root);
                let vault = lc.vault_path();
                let mut pmap = rpcs3::Rpcs3ProfileMap::load(&vault);
                let (exe, rpcn, users) = if let Some(ref r) = root {
                    pmap.ensure_default_owner(r);
                    let _ = pmap.save(&vault);
                    (
                        Some(rpcs3::rpcs3_exe_path(r)),
                        rpcs3::read_rpcn_summary(r),
                        rpcs3::list_rpcs3_users(r),
                    )
                } else {
                    (None, json!({ "configured": false }), Vec::new())
                };
                let ps3_count = self
                    .catalog
                    .read()
                    .games
                    .values()
                    .filter(|g| {
                        g.emulator_hint
                            .as_ref()
                            .is_some_and(|h| h.emulator_id.eq_ignore_ascii_case("rpcs3"))
                    })
                    .count();
                Ok(json!({
                    "ok": true,
                    "detected": root.is_some(),
                    "rpcs3_root": root,
                    "rpcs3_exe": exe,
                    "ps3_game_count": ps3_count,
                    "rpcn": rpcn,
                    "users": users,
                    "profile_mappings": pmap.mappings.values().collect::<Vec<_>>(),
                }))
            }
            "library.rpcs3_scan" => {
                self.require_host()?;
                let configured = self.cfg.read().rpcs3_root.clone();
                let raw_root = params
                    .get("rpcs3_root")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&configured);
                let root = rpcs3::detect_rpcs3_root(raw_root)
                    .ok_or_else(|| "RPCS3 installation not found; specify rpcs3_root".to_string())?;
                let vault = self.cfg.read().vault_path();
                let (scanned, summary) = rpcs3::scan_rpcs3_library(&root, &vault, &self.hostname)?;
                let (added, updated, total) = {
                    let mut cat = self.catalog.write();
                    let (a, u) = catalog::merge_scanned_entries(&mut cat, scanned, &self.hostname);
                    for g in cat.games.values_mut() {
                        if g.emulator_hint
                            .as_ref()
                            .is_some_and(|h| h.emulator_id == "rpcs3")
                            && g.seat_save_paths.is_empty()
                        {
                            g.coop_save_mode = catalog::CoopSaveMode::SharedMirror;
                        }
                    }
                    (a, u, cat.games.len())
                };
                {
                    let mut lc = self.cfg.write();
                    lc.rpcs3_root = root.to_string_lossy().to_string();
                    if self.persist_runtime {
                        let _ = lc.save_to(&LibraryConfig::runtime_path());
                    }
                }
                self.save_catalog_if_persistent()?;
                let mut out = summary;
                out["added"] = json!(added);
                out["updated"] = json!(updated);
                out["total_catalog_games"] = json!(total);
                Ok(out)
            }
            "library.rpcs3_profile_provision" => {
                let lc = self.cfg.read().clone();
                let root = rpcs3::detect_rpcs3_root(&lc.rpcs3_root)
                    .ok_or_else(|| "RPCS3 not found".to_string())?;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile_id".to_string())?;
                let rpcn_npid = params.get("rpcn_npid").and_then(|v| v.as_str());
                let vault = lc.vault_path();
                let disp = profiles::load_profiles(&vault)
                    .into_iter()
                    .find(|p| p.id == profile_id)
                    .map(|p| p.display_name)
                    .unwrap_or_else(|| profile_id.to_string());
                let binding =
                    rpcs3::provision_rpcs3_user(&root, &vault, profile_id, &disp, rpcn_npid)?;
                Ok(json!({ "ok": true, "binding": binding }))
            }
            "library.rpcs3_save_sync" => {
                let lc = self.cfg.read().clone();
                let root = rpcs3::detect_rpcs3_root(&lc.rpcs3_root)
                    .ok_or_else(|| "RPCS3 not found".to_string())?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&lc.default_profile);
                let dir = params
                    .get("direction")
                    .and_then(|v| v.as_str())
                    .unwrap_or("to_vault");
                let (tid, coop_mode) = self
                    .catalog
                    .read()
                    .games
                    .get(game_id)
                    .and_then(|g| {
                        g.emulator_hint
                            .as_ref()
                            .and_then(|h| h.title_id.clone())
                            .map(|tid| (tid, g.coop_save_mode))
                    })
                    .ok_or_else(|| format!("game '{game_id}' has no RPCS3 title_id"))?;
                let vault = lc.vault_path();
                if dir.eq_ignore_ascii_case("to_rpcs3") {
                    rpcs3::restore_rpcs3_game_saves_from_vault(&root, &vault, profile_id, game_id, &tid)
                } else {
                    let mut res = rpcs3::sync_rpcs3_game_saves_to_vault(
                        &root,
                        &vault,
                        profile_id,
                        game_id,
                        &tid,
                        &self.hostname,
                        lc.corruption_guard,
                    )?;
                    if let Some(g) = self.catalog.write().games.get_mut(game_id) {
                        g.checklist.save_located = true;
                        g.checklist.compressed_archived = true;
                        g.readiness = g.checklist.compute_stage();
                    }
                    let _ = self.save_catalog_if_persistent();
                    let mirror_seated = params
                        .get("mirror_seated")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let mut mirrored = Vec::new();
                    if mirror_seated && coop_mode == catalog::CoopSaveMode::SharedMirror {
                        let src_manifest: profiles::SaveManifest =
                            serde_json::from_value(res["manifest"].clone())
                                .map_err(|e| format!("parse source manifest: {e}"))?;
                        let mut seat_map: BTreeMap<u8, String> = BTreeMap::new();
                        if let Some(obj) = params.get("seats").and_then(|v| v.as_object()) {
                            for (k, v) in obj {
                                if let (Ok(s), Some(pid)) = (k.parse::<u8>(), v.as_str()) {
                                    seat_map.insert(s, pid.to_string());
                                }
                            }
                        } else {
                            for s in self.seats.read().seats.values() {
                                seat_map.insert(s.seat, s.profile_id.clone());
                            }
                        }
                        let mut seen = std::collections::BTreeSet::new();
                        seen.insert(profile_id.to_string());
                        for (seat_num, pid) in &seat_map {
                            if !seen.insert(pid.clone()) {
                                continue;
                            }
                            let mr = profiles::mirror_snapshot_to_profile(
                                &vault,
                                &src_manifest,
                                pid,
                                &self.hostname,
                            )?;
                            mirrored.push(json!({
                                "seat": seat_num,
                                "profile_id": pid,
                                "result": mr,
                            }));
                        }
                        res["coop_save_mode"] = json!("shared_mirror");
                        res["mirrored_count"] = json!(mirrored.len());
                        res["mirrored"] = json!(mirrored);
                    } else {
                        let mode_str = match coop_mode {
                            catalog::CoopSaveMode::SharedMirror => "shared_mirror",
                            catalog::CoopSaveMode::PerSeatSlots => "per_seat_slots",
                        };
                        res["coop_save_mode"] = json!(mode_str);
                        res["mirrored_count"] = json!(0);
                        res["mirrored"] = json!(mirrored);
                    }
                    Ok(res)
                }
            }
            "library.rpcs3_launch" => {
                let lc = self.cfg.read().clone();
                let root = rpcs3::detect_rpcs3_root(&lc.rpcs3_root)
                    .ok_or_else(|| "RPCS3 not found".to_string())?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&lc.default_profile);
                let fullscreen = params
                    .get("fullscreen")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let tid = self
                    .catalog
                    .read()
                    .games
                    .get(game_id)
                    .and_then(|g| g.emulator_hint.as_ref().and_then(|h| h.title_id.clone()))
                    .ok_or_else(|| format!("game '{game_id}' has no RPCS3 title_id"))?;
                rpcs3::launch_rpcs3_for_profile(&root, &lc.vault_path(), profile_id, &tid, fullscreen)
            }
            "library.recomp_detect_pairs" => {
                let pairs = rpcs3::detect_recomp_pairs(&self.catalog.read());
                Ok(json!({ "ok": true, "count": pairs.len(), "pairs": pairs }))
            }
            "library.recomp_port_save" => {
                let source_id = params
                    .get("source_game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing source_game_id".to_string())?;
                let target_id = params
                    .get("target_game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing target_game_id".to_string())?;
                let lc = self.cfg.read().clone();
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&lc.default_profile);
                let strategy = params
                    .get("strategy")
                    .and_then(|v| v.as_str())
                    .unwrap_or("direct_payload");
                let custom_dest = params
                    .get("custom_dest_dir")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                let (src_g, dst_g) = {
                    let cat = self.catalog.read();
                    let s = cat
                        .games
                        .get(source_id)
                        .cloned()
                        .ok_or_else(|| format!("source game '{source_id}' not found"))?;
                    let d = cat
                        .games
                        .get(target_id)
                        .cloned()
                        .ok_or_else(|| format!("target game '{target_id}' not found"))?;
                    (s, d)
                };
                let root = rpcs3::detect_rpcs3_root(&lc.rpcs3_root);
                let res = rpcs3::port_save_to_recomp(
                    &lc.vault_path(),
                    root.as_deref(),
                    &src_g,
                    &dst_g,
                    profile_id,
                    strategy,
                    custom_dest.as_deref(),
                    &self.hostname,
                )?;
                if let Some(sg) = self.catalog.write().games.get_mut(source_id)
                    && let Some(ref mut eh) = sg.emulator_hint
                {
                    eh.recomp_linked_game_id = Some(target_id.to_string());
                }
                let _ = self.save_catalog_if_persistent();
                Ok(res)
            }
            "library.scan_roots" => self.rpc_scan_roots(),
            "library.catalog_list" => self.rpc_catalog_list(params),
            "library.game_get" => {
                let id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let game = self
                    .catalog
                    .read()
                    .games
                    .get(id)
                    .cloned()
                    .ok_or_else(|| format!("game '{id}' not found"))?;
                Ok(json!({ "ok": true, "game": game }))
            }
            "library.game_update" => self.rpc_game_update(params),
            "library.profiles_list" => {
                let vault = self.cfg.read().vault_path();
                Ok(json!({ "ok": true, "profiles": profiles::load_profiles(&vault) }))
            }
            "library.profile_create" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile id".to_string())?;
                let display = params.get("display_name").and_then(|v| v.as_str());
                let kind = params.get("kind").and_then(|v| v.as_str());
                let avatar_color = params.get("avatar_color").and_then(|v| v.as_str());
                let avatar_badge = params.get("avatar_badge").and_then(|v| v.as_str());
                let vault = self.cfg.read().vault_path();
                let info = profiles::ensure_profile_with_style(
                    &vault,
                    id,
                    display,
                    kind,
                    avatar_color,
                    avatar_badge,
                    Some(&self.hostname),
                )?;
                Ok(json!({ "ok": true, "profile": info }))
            }
            "library.profile_update" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile id".to_string())?;
                let display = params.get("display_name").and_then(|v| v.as_str());
                let avatar_color = params.get("avatar_color").and_then(|v| v.as_str());
                let avatar_badge = params.get("avatar_badge").and_then(|v| v.as_str());
                let kind = params.get("kind").and_then(|v| v.as_str());
                let vault = self.cfg.read().vault_path();
                let info = profiles::update_profile(
                    &vault,
                    id,
                    display,
                    avatar_color,
                    avatar_badge,
                    kind,
                )?;
                // Sync style back to matching FriendAccount if one exists.
                if let Some(uname) = id.strip_prefix("friend-") {
                    let mut changed = false;
                    if let Some(acct) = self.portal.write().friends.get_mut(uname) {
                        acct.display_name = info.display_name.clone();
                        acct.avatar_color = info.avatar_color.clone();
                        acct.avatar_badge = info.avatar_badge.clone();
                        changed = true;
                    }
                    if changed {
                        let _ = self.save_portal_if_persistent();
                    }
                }
                Ok(json!({ "ok": true, "profile": info }))
            }
            "library.profile_delete" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile id".to_string())?
                    .trim();
                if id.eq_ignore_ascii_case("owner") {
                    return Err("cannot delete the primary owner profile".into());
                }
                let vault = self.cfg.read().vault_path();
                let removed = profiles::remove_profile_entry(&vault, id)?;
                self.seats.write().sign_out(None, Some(id));
                self.save_seats_if_persistent();
                Ok(json!({ "ok": true, "removed": removed, "id": id }))
            }
            "library.seats_status" => Ok(self.seats.read().to_json(&self.hostname)),
            "library.seat_sign_in" => {
                let seat = params
                    .get("seat")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1) as u8;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile_id".to_string())?
                    .trim()
                    .to_string();
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let vault = self.cfg.read().vault_path();
                let local_prof = profiles::load_profiles(&vault)
                    .into_iter()
                    .find(|p| p.id == profile_id);
                let (disp, color, badge, kind) = if let Some(p) = local_prof {
                    (
                        params
                            .get("display_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&p.display_name)
                            .to_string(),
                        params
                            .get("avatar_color")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&p.avatar_color)
                            .to_string(),
                        params
                            .get("avatar_badge")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&p.avatar_badge)
                            .to_string(),
                        p.kind,
                    )
                } else {
                    (
                        params
                            .get("display_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&profile_id)
                            .to_string(),
                        params
                            .get("avatar_color")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        params
                            .get("avatar_badge")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        "friend".to_string(),
                    )
                };
                let entry = self.seats.write().sign_in(
                    seat,
                    &profile_id,
                    &disp,
                    &color,
                    &badge,
                    &kind,
                    game_id,
                )?;
                self.save_seats_if_persistent();
                // Reflect local seat sign-in into active lobby on host.
                {
                    let mut lob = self.lobby.write();
                    if lob.active {
                        let key = format!("host:{}:p{seat}", self.hostname);
                        let target_p = lob.target_parity_code.clone();
                        lob.upsert_participant(
                            &key,
                            &entry.display_name,
                            &entry.profile_id,
                            &entry.avatar_color,
                            &self.hostname,
                            Some(seat),
                            target_p.as_deref(),
                            seat == 1,
                        );
                        drop(lob);
                        self.save_lobby_if_persistent();
                    }
                }
                Ok(json!({
                    "ok": true,
                    "seat": entry,
                    "seats": self.seats.read().to_json(&self.hostname)["seats"],
                }))
            }
            "library.seat_sign_out" => {
                let seat = params
                    .get("seat")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u8);
                let profile_id = params.get("profile_id").and_then(|v| v.as_str());
                let removed = self.seats.write().sign_out(seat, profile_id);
                self.save_seats_if_persistent();
                Ok(json!({
                    "ok": true,
                    "removed": removed,
                    "seats": self.seats.read().to_json(&self.hostname)["seats"],
                }))
            }
            "library.fleet_presence" => {
                let mut nodes = vec![json!({
                    "hostname": self.hostname,
                    "local": true,
                    "seats": self.seats.read().to_json(&self.hostname)["seats"],
                })];
                if let (Some(peers), Some(rt)) = (&self.peers, &self.rt) {
                    let snapshot = peers.read().clone();
                    for p in snapshot.iter() {
                        if !p.online || p.name.eq_ignore_ascii_case(&self.hostname) {
                            continue;
                        }
                        if !p.modules.iter().any(|m| m.id.eq_ignore_ascii_case("library")) {
                            continue;
                        }
                        let resp = rt.block_on(hrpc_mesh::forward_rpc(
                            peers,
                            &p.name,
                            "library.seats_status",
                            json!({}),
                        ));
                        if resp.ok {
                            let seats_val = resp
                                .result
                                .get("seats")
                                .cloned()
                                .unwrap_or_else(|| json!([]));
                            nodes.push(json!({
                                "hostname": p.name,
                                "os": p.os,
                                "local": false,
                                "seats": seats_val,
                            }));
                        }
                    }
                }
                let active_drop: Vec<Value> = self
                    .drop_sessions
                    .lock()
                    .values()
                    .filter(|s| s.expires_at_epoch_s > chrono::Utc::now().timestamp())
                    .map(|s| json!({ "username": s.username, "profile_id": s.profile_id }))
                    .collect();
                Ok(json!({
                    "ok": true,
                    "nodes": nodes,
                    "active_drop_sessions": active_drop,
                }))
            }
            "library.coop_save_config_set" => {
                self.require_host()?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let updated = {
                    let mut cat = self.catalog.write();
                    let g = cat
                        .games
                        .get_mut(game_id)
                        .ok_or_else(|| format!("game '{game_id}' not found"))?;
                    if let Some(mode_raw) = params.get("coop_save_mode").and_then(|v| v.as_str()) {
                        g.coop_save_mode = match mode_raw.trim().to_ascii_lowercase().as_str() {
                            "per_seat_slots" | "emulator" | "per_seat" => {
                                catalog::CoopSaveMode::PerSeatSlots
                            }
                            _ => catalog::CoopSaveMode::SharedMirror,
                        };
                    }
                    if let Some(obj) = params.get("seat_save_paths").and_then(|v| v.as_object()) {
                        for (k, v) in obj {
                            if let Ok(seat_num) = k.trim().parse::<u8>()
                                && (1..=4).contains(&seat_num)
                            {
                                let path_str = v.as_str().unwrap_or("").trim();
                                if path_str.is_empty() {
                                    g.seat_save_paths.remove(&seat_num);
                                } else {
                                    g.seat_save_paths.insert(seat_num, path_str.to_string());
                                }
                            }
                        }
                    }
                    g.updated_at_utc = chrono::Utc::now().to_rfc3339();
                    g.clone()
                };
                self.save_catalog_if_persistent()?;
                Ok(json!({ "ok": true, "game": updated }))
            }
            "library.coop_sync_seats" => {
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let action = params
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("snapshot")
                    .trim()
                    .to_ascii_lowercase();
                let lc = self.cfg.read().clone();
                let vault = lc.vault_path();
                let game = self
                    .catalog
                    .read()
                    .games
                    .get(game_id)
                    .cloned()
                    .ok_or_else(|| format!("game '{game_id}' not found"))?;
                let excludes = bundle::default_shader_excludes();

                // Build ordered (seat, profile_id) list from explicit params or active local seats.
                let mut seat_map: BTreeMap<u8, String> = BTreeMap::new();
                if let Some(obj) = params.get("seat_profiles").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Ok(s) = k.parse::<u8>()
                            && (1..=4).contains(&s)
                            && let Some(pid) = v.as_str().map(str::trim).filter(|x| !x.is_empty())
                        {
                            seat_map.insert(s, pid.to_string());
                        }
                    }
                } else {
                    for s in self.seats.read().seats.values() {
                        seat_map.insert(s.seat, s.profile_id.clone());
                    }
                }
                if seat_map.is_empty() {
                    seat_map.insert(1, lc.default_profile.clone());
                }

                match game.coop_save_mode {
                    catalog::CoopSaveMode::SharedMirror => {
                        let p1_profile = seat_map
                            .get(&1)
                            .cloned()
                            .or_else(|| seat_map.values().next().cloned())
                            .unwrap_or_else(|| lc.default_profile.clone());
                        if action == "mount" {
                            let res = redirect::switch_profile_redirect(
                                &vault,
                                game_id,
                                &p1_profile,
                                &lc.redirect_mode,
                                &excludes,
                                &self.hostname,
                            )?;
                            return Ok(json!({
                                "ok": true,
                                "coop_save_mode": "shared_mirror",
                                "action": "mount",
                                "primary_profile": p1_profile,
                                "result": res,
                            }));
                        }
                        // Snapshot once from P1's active save directory, then mirror identical bundle to all other seated profiles.
                        let src_dir = game
                            .save_spec
                            .as_ref()
                            .and_then(|s| s.windows_override.as_deref().or(Some(&s.canonical_template)))
                            .filter(|s| !s.trim().is_empty())
                            .map(PathBuf::from)
                            .filter(|p| p.is_dir())
                            .unwrap_or_else(|| profiles::vault_save_dir(&vault, &p1_profile, game_id));
                        let snap = profiles::snapshot_save(
                            &vault,
                            &p1_profile,
                            game_id,
                            &src_dir,
                            &excludes,
                            &self.hostname,
                            lc.corruption_guard,
                        )?;
                        let src_manifest: profiles::SaveManifest =
                            serde_json::from_value(snap["manifest"].clone())
                                .map_err(|e| format!("parse source manifest: {e}"))?;
                        let mut mirrored = Vec::new();
                        for (seat_num, pid) in &seat_map {
                            if pid == &p1_profile {
                                continue;
                            }
                            let mr = profiles::mirror_snapshot_to_profile(
                                &vault,
                                &src_manifest,
                                pid,
                                &self.hostname,
                            )?;
                            mirrored.push(json!({
                                "seat": seat_num,
                                "profile_id": pid,
                                "result": mr,
                            }));
                        }
                        Ok(json!({
                            "ok": true,
                            "coop_save_mode": "shared_mirror",
                            "action": "snapshot",
                            "source_profile": p1_profile,
                            "content_blake3": src_manifest.content_blake3,
                            "mirrored_count": mirrored.len(),
                            "mirrored": mirrored,
                        }))
                    }
                    catalog::CoopSaveMode::PerSeatSlots => {
                        let mut seat_results = Vec::new();
                        for (seat_num, pid) in &seat_map {
                            let Some(raw_slot_path) = game.seat_save_paths.get(seat_num) else {
                                seat_results.push(json!({
                                    "seat": seat_num,
                                    "profile_id": pid,
                                    "ok": false,
                                    "skipped": true,
                                    "reason": format!("no seat_save_paths[{seat_num}] configured"),
                                }));
                                continue;
                            };
                            let slot_path = PathBuf::from(raw_slot_path);
                            if action == "mount" {
                                let slot_key = format!("{game_id}-p{seat_num}");
                                let res = redirect::link_save_dir(
                                    &vault,
                                    &slot_key,
                                    pid,
                                    &slot_path,
                                    &lc.redirect_mode,
                                    &excludes,
                                    &self.hostname,
                                );
                                seat_results.push(json!({
                                    "seat": seat_num,
                                    "profile_id": pid,
                                    "slot_path": raw_slot_path,
                                    "ok": res.is_ok(),
                                    "result": res.as_ref().ok(),
                                    "error": res.as_ref().err(),
                                }));
                            } else {
                                let res = profiles::snapshot_save(
                                    &vault,
                                    pid,
                                    game_id,
                                    &slot_path,
                                    &excludes,
                                    &self.hostname,
                                    lc.corruption_guard,
                                );
                                seat_results.push(json!({
                                    "seat": seat_num,
                                    "profile_id": pid,
                                    "slot_path": raw_slot_path,
                                    "ok": res.is_ok(),
                                    "result": res.as_ref().ok(),
                                    "error": res.as_ref().err(),
                                }));
                            }
                        }
                        Ok(json!({
                            "ok": true,
                            "coop_save_mode": "per_seat_slots",
                            "action": action,
                            "seats": seat_results,
                        }))
                    }
                }
            }
            "library.profile_export_bundle" => {
                self.require_host()?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile_id".to_string())?;
                let vault = self.cfg.read().vault_path();
                let manifest = profiles::read_manifest(&vault, profile_id, game_id)
                    .ok_or_else(|| format!("no save bundle for ({profile_id}, {game_id})"))?;
                let bytes = fs::read(&manifest.bundle_path)
                    .map_err(|e| format!("read bundle {}: {e}", manifest.bundle_path))?;
                Ok(json!({
                    "ok": true,
                    "profile_id": profile_id,
                    "game_id": game_id,
                    "manifest": manifest,
                    "bundle_b64": encode_b64(&bytes),
                }))
            }
            "library.profile_roam_pull" => {
                let lc = self.cfg.read().clone();
                if lc.role == NodeLibraryRole::Observer || !lc.is_local_data_transfer_eligible() {
                    return Err("roaming save pull disabled on observer node".into());
                }
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile_id".to_string())?;
                let host_peer = params
                    .get("host_peer")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&lc.catalog_host_peer);
                if host_peer.trim().is_empty() {
                    return Err("catalog_host_peer not configured".into());
                }
                let peers = self
                    .peers
                    .as_ref()
                    .ok_or_else(|| "peer table unavailable".to_string())?;
                let rt = self
                    .rt
                    .as_ref()
                    .ok_or_else(|| "tokio runtime unavailable".to_string())?;
                let resp = rt.block_on(hrpc_mesh::forward_rpc(
                    peers,
                    host_peer,
                    "library.profile_export_bundle",
                    json!({ "profile_id": profile_id, "game_id": game_id }),
                ));
                if !resp.ok {
                    return Err(resp.error.unwrap_or_else(|| "host export failed".into()));
                }
                let payload = resp.result;
                self.rpc_save_receive_bundle(json!({
                    "profile_id": profile_id,
                    "game_id": game_id,
                    "manifest": payload["manifest"],
                    "bundle_b64": payload["bundle_b64"],
                    "source_peer": host_peer,
                }))
            }
            "library.lobby_status" => {
                let mut v = self.lobby.read().to_json();
                v["ok"] = json!(true);
                Ok(v)
            }
            "library.lobby_start" => {
                self.require_host()?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let mode = params
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("lan_link");
                let join_address = params
                    .get("join_address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let notes = params
                    .get("notes")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let auto_share = params
                    .get("auto_enable_share")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(!mode.eq_ignore_ascii_case("couch_coop"));

                let (title, parity) = {
                    let mut cat = self.catalog.write();
                    let g = cat
                        .games
                        .get_mut(game_id)
                        .ok_or_else(|| format!("game '{game_id}' not found"))?;
                    if auto_share && g.share_policy != catalog::SharePolicy::InviteAllowed {
                        g.share_policy = catalog::SharePolicy::InviteAllowed;
                    }
                    if g.parity_fingerprint.is_none()
                        && let Some(ref dir) = g.install_dir
                        && let Ok(man) =
                            portal::list_game_files(&g.id, &g.title, Path::new(dir), false)
                    {
                        g.parity_fingerprint = Some(man.parity_code);
                    }
                    (g.title.clone(), g.parity_fingerprint.clone())
                };
                self.save_catalog_if_persistent()?;
                let lan_ip = portal::detect_primary_lan_ip().unwrap_or_default();
                let final_join = if join_address.trim().is_empty() && !lan_ip.is_empty() {
                    lan_ip.clone()
                } else {
                    join_address.to_string()
                };
                {
                    let mut lob = self.lobby.write();
                    lob.start(
                        mode,
                        game_id,
                        &title,
                        &self.hostname,
                        &lan_ip,
                        &final_join,
                        parity.clone(),
                        notes,
                    );
                    for s in self.seats.read().seats.values() {
                        let key = format!("host:{}:p{}", self.hostname, s.seat);
                        lob.upsert_participant(
                            &key,
                            &s.display_name,
                            &s.profile_id,
                            &s.avatar_color,
                            &self.hostname,
                            Some(s.seat),
                            parity.as_deref(),
                            true,
                        );
                    }
                }
                self.save_lobby_if_persistent();
                let mut v = self.lobby.read().to_json();
                v["ok"] = json!(true);
                Ok(v)
            }
            "library.lobby_ready" => {
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("owner");
                let display_name = params
                    .get("display_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(profile_id);
                let avatar_color = params
                    .get("avatar_color")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let machine = params
                    .get("machine")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.hostname);
                let seat = params
                    .get("seat")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u8);
                let parity = params.get("parity_code").and_then(|v| v.as_str());
                let ready = params
                    .get("ready")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let mut lob = self.lobby.write();
                if !lob.active {
                    return Err("no active LAN lobby session".into());
                }
                let key = format!("peer:{machine}:{profile_id}");
                let entry = lob.upsert_participant(
                    &key,
                    display_name,
                    profile_id,
                    avatar_color,
                    machine,
                    seat,
                    parity,
                    ready,
                );
                let out = lob.to_json();
                drop(lob);
                self.save_lobby_if_persistent();
                Ok(json!({ "ok": true, "participant": entry, "lobby": out }))
            }
            "library.lobby_stop" => {
                self.require_host()?;
                self.lobby.write().stop();
                self.save_lobby_if_persistent();
                Ok(json!({ "ok": true, "active": false }))
            }
            "library.usb_drives_list" => Ok(json!({
                "ok": true,
                "drives": carry::detect_removable_roots(),
            })),
            "library.profile_container_export" => {
                self.require_host()?;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("owner");
                let game_ids: Vec<String> = params
                    .get("game_ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let vault = self.cfg.read().vault_path();
                let dest = params
                    .get("dest_path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        vault
                            .join("exports")
                            .join(format!("{profile_id}-profile.hrpcpack.zip"))
                    });
                let cat = self.catalog.read();
                carry::export_profile_container(
                    &vault,
                    &cat,
                    profile_id,
                    &game_ids,
                    &self.hostname,
                    &dest,
                )
            }
            "library.profile_container_import" => {
                let src = params
                    .get("source_path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing source_path".to_string())?;
                let profile_override = params.get("profile_id").and_then(|v| v.as_str());
                let lc = self.cfg.read().clone();
                carry::import_profile_container(
                    &lc.vault_path(),
                    Path::new(src),
                    profile_override,
                    &self.hostname,
                    lc.corruption_guard,
                )
            }
            "library.usb_carry_export" => {
                self.require_host()?;
                let dest_dir = params
                    .get("dest_dir")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing dest_dir".to_string())?;
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("owner");
                let copy_game_files = params
                    .get("copy_game_files")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let game_ids: Vec<String> = params
                    .get("game_ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let vault = self.cfg.read().vault_path();
                let cat = self.catalog.read();
                carry::export_usb_carry_pack(
                    &vault,
                    &cat,
                    profile_id,
                    &game_ids,
                    Path::new(dest_dir),
                    copy_game_files,
                    &self.hostname,
                )
            }
            "library.prime_start" => self.rpc_prime_start(params),
            "library.prime_status" => self.rpc_prime_status(params),
            "library.prime_finish" => self.rpc_prime_finish(params),
            "library.prime_cancel" => {
                let id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let vault = self.cfg.read().vault_path();
                if let Some(mut s) = self.priming_sessions.lock().remove(id) {
                    if let Some(ref mut ch) = s.child {
                        let _ = ch.kill();
                    }
                    if let Some(ref sb) = s.sandbox_dir {
                        let _ = fs::remove_dir_all(sb);
                    }
                    if let Some(rec) = s.stashed_save.take() {
                        let _ = primer::restore_stashed_save_dir(&vault, &rec);
                    }
                }
                if let Some(g) = self.catalog.write().games.get_mut(id) {
                    g.readiness = g.checklist.compute_stage();
                }
                let _ = self.save_catalog_if_persistent();
                Ok(json!({ "ok": true, "cancelled": id }))
            }
            "library.verify_launch" => self.rpc_verify_launch(params),
            "library.save_snapshot" => self.rpc_save_snapshot(params),
            "library.save_audit" => {
                let lc = self.cfg.read().clone();
                let path = if let Some(p) = params
                    .get("path")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    PathBuf::from(p)
                } else {
                    let game_id = params
                        .get("game_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing path or game_id".to_string())?;
                    let profile_id = params
                        .get("profile_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&lc.default_profile);
                    profiles::vault_save_dir(&lc.vault_path(), profile_id, game_id)
                };
                Ok(json!({
                    "ok": true,
                    "audit": profiles::audit_save_dir(&path, &bundle::default_shader_excludes()),
                }))
            }
            "library.save_redirect" => self.rpc_save_redirect(params),
            "library.save_unredirect" => {
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let vault = self.cfg.read().vault_path();
                let res = redirect::unredirect_save_dir(&vault, game_id)?;
                if let Some(g) = self.catalog.write().games.get_mut(game_id) {
                    g.checklist.redirect_linked = false;
                    g.readiness = g.checklist.compute_stage();
                }
                self.save_catalog_if_persistent()?;
                Ok(res)
            }
            "library.redirects_list" => {
                let vault = self.cfg.read().vault_path();
                Ok(json!({ "ok": true, "redirects": redirect::load_redirects(&vault) }))
            }
            "library.save_switch_profile" => {
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let new_profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing profile_id".to_string())?;
                let lc = self.cfg.read().clone();
                redirect::switch_profile_redirect(
                    &lc.vault_path(),
                    game_id,
                    new_profile_id,
                    &lc.redirect_mode,
                    &bundle::default_shader_excludes(),
                    &self.hostname,
                )
            }
            "library.restore_baseline" => {
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let lc = self.cfg.read().clone();
                let profile_id = params
                    .get("profile_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&lc.default_profile);
                let vault = lc.vault_path();
                let bkp = profiles::vault_baseline_dir(&vault, game_id).join("baseline.bkp");
                if !bkp.is_file() {
                    return Err(format!("no immutable baseline.bkp found for '{game_id}'"));
                }
                let dest = profiles::vault_save_dir(&vault, profile_id, game_id);
                if dest.is_dir() {
                    let _ = profiles::snapshot_save(
                        &vault,
                        profile_id,
                        game_id,
                        &dest,
                        &[],
                        &self.hostname,
                        false,
                    );
                }
                let header = bundle::unpack_bundle(&bkp, &dest)?;
                Ok(json!({
                    "ok": true,
                    "restored_to": dest,
                    "files": header.files.len(),
                }))
            }
            "library.save_push_backup" => self.rpc_save_push_backup(params),
            "library.save_receive_bundle" => self.rpc_save_receive_bundle(params),
            "library.metadata_providers" => {
                Ok(metadata::providers_status_json(&self.cfg.read()))
            }
            "library.metadata_enrich" => {
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let lc = self.cfg.read().clone();
                let rt = self
                    .rt
                    .as_ref()
                    .ok_or_else(|| "tokio runtime unavailable for metadata fetch".to_string())?;
                let mut game = self
                    .catalog
                    .read()
                    .games
                    .get(game_id)
                    .cloned()
                    .ok_or_else(|| format!("game '{game_id}' not found"))?;
                let res = metadata::enrich_game_blocking(rt, &lc, &mut game)?;
                self.catalog.write().games.insert(game_id.to_string(), game);
                self.save_catalog_if_persistent()?;
                Ok(res)
            }
            "library.artwork_migrate_vault" => {
                self.require_host()?;
                let vault = self.cfg.read().vault_path();
                let res = {
                    let mut cat = self.catalog.write();
                    metadata::migrate_external_artwork_to_vault(&vault, &mut cat)
                };
                self.save_catalog_if_persistent()?;
                Ok(res)
            }
            "library.artwork_set_url" => {
                self.require_host()?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let kind = params
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("cover");
                let url = params
                    .get("url")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing url".to_string())?;
                let rt = self
                    .rt
                    .as_ref()
                    .ok_or_else(|| "tokio runtime unavailable".to_string())?;
                let vault = self.cfg.read().vault_path();
                let saved = metadata::import_artwork_from_url_blocking(rt, &vault, game_id, kind, url)?;
                let mut cat = self.catalog.write();
                let g = cat
                    .games
                    .get_mut(game_id)
                    .ok_or_else(|| format!("game '{game_id}' not found"))?;
                let saved_str = saved.to_string_lossy().to_string();
                match kind.trim().to_ascii_lowercase().as_str() {
                    "backdrop" | "bg" | "fanart" | "hero" => {
                        g.metadata.backdrop_local_path = Some(saved_str.clone());
                    }
                    "logo" | "clear_logo" => {
                        g.metadata.clear_logo_local_path = Some(saved_str.clone());
                    }
                    _ => {
                        g.metadata.cover_local_path = Some(saved_str.clone());
                    }
                }
                g.metadata.provider = "custom".into();
                g.metadata.updated_at_utc = Some(chrono::Utc::now().to_rfc3339());
                g.updated_at_utc = chrono::Utc::now().to_rfc3339();
                drop(cat);
                self.save_catalog_if_persistent()?;
                Ok(json!({ "ok": true, "game_id": game_id, "kind": kind, "path": saved_str }))
            }
            "library.artwork_clear" => {
                self.require_host()?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let kind = params
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("all")
                    .trim()
                    .to_ascii_lowercase();
                let mut cat = self.catalog.write();
                let g = cat
                    .games
                    .get_mut(game_id)
                    .ok_or_else(|| format!("game '{game_id}' not found"))?;
                let clear_one = |slot: &mut Option<String>| {
                    if let Some(p) = slot.take() {
                        let _ = fs::remove_file(p);
                    }
                };
                if kind == "all" || kind == "cover" {
                    clear_one(&mut g.metadata.cover_local_path);
                }
                if kind == "all" || kind == "backdrop" || kind == "bg" {
                    clear_one(&mut g.metadata.backdrop_local_path);
                }
                if kind == "all" || kind == "logo" || kind == "clear_logo" {
                    clear_one(&mut g.metadata.clear_logo_local_path);
                }
                g.updated_at_utc = chrono::Utc::now().to_rfc3339();
                drop(cat);
                self.save_catalog_if_persistent()?;
                Ok(json!({ "ok": true, "game_id": game_id, "cleared": kind }))
            }
            "library.artwork_fetch_missing" => {
                self.require_host()?;
                let limit = params
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(25)
                    .clamp(1, 100) as usize;
                let lc = self.cfg.read().clone();
                let rt = self
                    .rt
                    .as_ref()
                    .ok_or_else(|| "tokio runtime unavailable".to_string())?;
                let targets: Vec<GameEntry> = self
                    .catalog
                    .read()
                    .games
                    .values()
                    .filter(|g| g.metadata.cover_local_path.is_none())
                    .take(limit)
                    .cloned()
                    .collect();
                let mut updated_count = 0usize;
                for mut g in targets {
                    if metadata::enrich_game_blocking(rt, &lc, &mut g).is_ok()
                        && g.metadata.cover_local_path.is_some()
                    {
                        self.catalog.write().games.insert(g.id.clone(), g);
                        updated_count += 1;
                    }
                }
                if updated_count > 0 {
                    self.save_catalog_if_persistent()?;
                }
                Ok(json!({ "ok": true, "updated_count": updated_count }))
            }
            "library.fleet_heartbeat" => Ok(self.rpc_fleet_heartbeat()),
            "library.spool_status" => match self.spool {
                Some(ref s) => Ok(s.status_json()),
                None => Ok(json!({ "enabled": false, "available": false })),
            },
            "library.spool_put_delta" => {
                let req: PutDeltaRequest = serde_json::from_value(params)
                    .map_err(|e| format!("invalid library.spool_put_delta params: {e}"))?;
                self.require_spool()?.put_delta(req)
            }
            "library.spool_get_delta" => {
                let req: GetDeltaRequest = serde_json::from_value(params)
                    .map_err(|e| format!("invalid library.spool_get_delta params: {e}"))?;
                self.require_spool()?.get_delta(req)
            }
            "library.spool_list" => {
                let entries = self.require_spool()?.list_entries()?;
                Ok(json!({ "entries": entries }))
            }
            "library.quorum_attest" => {
                let req: QuorumAttestRequest = serde_json::from_value(params)
                    .map_err(|e| format!("invalid library.quorum_attest params: {e}"))?;
                self.require_spool()?.quorum_attest(req)
            }
            "library.portal_status" => {
                self.require_host()?;
                let shared = self
                    .catalog
                    .read()
                    .games
                    .values()
                    .filter(|g| g.share_policy == catalog::SharePolicy::InviteAllowed)
                    .count();
                let p = self.portal.read();
                let mut v = p.to_admin_json(shared);
                let urls = self.local_drop_urls(&p.settings);
                v["lan_ip"] = urls["lan_ip"].clone();
                v["lan_urls"] = urls["lan_urls"].clone();
                v["tailscale_url"] = urls["tailscale_url"].clone();
                v["isolated_port"] = urls["isolated_port"].clone();
                v["recommended_drop_url"] = urls["recommended_drop_url"].clone();
                v["lobby"] = self.lobby.read().to_json();
                Ok(v)
            }
            "library.portal_config_set" => {
                self.require_host()?;
                {
                    let mut p = self.portal.write();
                    if let Some(b) = params.get("enabled").and_then(|v| v.as_bool()) {
                        p.settings.enabled = b;
                    }
                    if let Some(b) = params.get("lan_only").and_then(|v| v.as_bool()) {
                        p.settings.lan_only = b;
                    }
                    if let Some(s) = params.get("portal_name").and_then(|v| v.as_str()) {
                        let t = s.trim();
                        if !t.is_empty() {
                            p.settings.portal_name = t.to_string();
                        }
                    }
                    if let Some(s) = params.get("public_base_url").and_then(|v| v.as_str()) {
                        p.settings.public_base_url = s.trim().trim_end_matches('/').to_string();
                    }
                    if let Some(s) = params.get("dedicated_bind").and_then(|v| v.as_str()) {
                        p.settings.dedicated_bind = s.trim().to_string();
                    }
                    if let Some(b) = params.get("allow_friend_save_sync").and_then(|v| v.as_bool()) {
                        p.settings.allow_friend_save_sync = b;
                    }
                    if let Some(h) = params.get("session_ttl_hours").and_then(|v| v.as_u64()) {
                        p.settings.session_ttl_hours = h.clamp(1, 720);
                    }
                }
                self.save_portal_if_persistent()?;
                let shared = self
                    .catalog
                    .read()
                    .games
                    .values()
                    .filter(|g| g.share_policy == catalog::SharePolicy::InviteAllowed)
                    .count();
                let p = self.portal.read();
                let mut v = p.to_admin_json(shared);
                let urls = self.local_drop_urls(&p.settings);
                v["lan_ip"] = urls["lan_ip"].clone();
                v["lan_urls"] = urls["lan_urls"].clone();
                v["tailscale_url"] = urls["tailscale_url"].clone();
                v["isolated_port"] = urls["isolated_port"].clone();
                v["recommended_drop_url"] = urls["recommended_drop_url"].clone();
                Ok(v)
            }
            "library.friends_list" => {
                self.require_host()?;
                let friends: Vec<Value> = self
                    .portal
                    .read()
                    .friends
                    .values()
                    .map(|f| f.to_redacted_json())
                    .collect();
                Ok(json!({ "ok": true, "friends": friends }))
            }
            "library.friend_create" => {
                self.require_host()?;
                let username = params
                    .get("username")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing username".to_string())?;
                let display_name = params.get("display_name").and_then(|v| v.as_str());
                let passcode = params.get("passcode").and_then(|v| v.as_str());
                let allow_save_upload = params
                    .get("allow_save_upload")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let ttl_days = params.get("ttl_days").and_then(|v| v.as_u64());
                let allowed_game_ids: Vec<String> = params
                    .get("allowed_game_ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let create_stub_now = params
                    .get("create_stub_now")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let avatar_color = params
                    .get("avatar_color")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let avatar_badge = params
                    .get("avatar_badge")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let vault = self.cfg.read().vault_path();
                let (acct, plain_pass) = {
                    let mut p = self.portal.write();
                    let (mut redacted, pass) = portal::create_friend_in_vault(
                        &mut p,
                        Some(&vault),
                        username,
                        display_name,
                        passcode,
                        allowed_game_ids,
                        allow_save_upload,
                        ttl_days,
                    )?;
                    let norm_u = username.trim().to_ascii_lowercase();
                    if let Some(acct_mut) = p.friends.get_mut(&norm_u) {
                        if let Some(c) = avatar_color {
                            acct_mut.avatar_color = c.to_string();
                        }
                        if let Some(b) = avatar_badge {
                            acct_mut.avatar_badge =
                                b.chars().take(2).collect::<String>().to_ascii_uppercase();
                        }
                        if create_stub_now {
                            let cat = self.catalog.read();
                            portal::ensure_friend_profile_stub(&vault, &cat, acct_mut)?;
                        }
                        redacted = acct_mut.to_redacted_json();
                    }
                    (redacted, pass)
                };
                self.save_portal_if_persistent()?;
                Ok(json!({
                    "ok": true,
                    "friend": acct,
                    "passcode": plain_pass,
                    "invite_path": acct["invite_path"],
                }))
            }
            "library.friend_ensure_stub" => {
                self.require_host()?;
                let username = params
                    .get("username")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing username".to_string())?
                    .trim()
                    .to_ascii_lowercase();
                let vault = self.cfg.read().vault_path();
                let cat = self.catalog.read();
                let (stub_info, updated) = {
                    let mut p = self.portal.write();
                    let acct = p
                        .friends
                        .get_mut(&username)
                        .ok_or_else(|| format!("friend '{username}' not found"))?;
                    let s = portal::ensure_friend_profile_stub(&vault, &cat, acct)?;
                    (s, acct.to_redacted_json())
                };
                drop(cat);
                self.save_portal_if_persistent()?;
                Ok(json!({ "ok": true, "stub": stub_info, "friend": updated }))
            }
            "library.friend_update" => {
                self.require_host()?;
                let username = params
                    .get("username")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing username".to_string())?
                    .trim()
                    .to_ascii_lowercase();
                let mut rotated_pass: Option<String> = None;
                let updated = {
                    let mut p = self.portal.write();
                    let acct = p
                        .friends
                        .get_mut(&username)
                        .ok_or_else(|| format!("friend '{username}' not found"))?;
                    if let Some(d) = params.get("display_name").and_then(|v| v.as_str()) {
                        acct.display_name = d.trim().to_string();
                    }
                    if let Some(en) = params.get("enabled").and_then(|v| v.as_bool()) {
                        acct.enabled = en;
                    }
                    if let Some(up) = params.get("allow_save_upload").and_then(|v| v.as_bool()) {
                        acct.allow_save_upload = up;
                    }
                    if let Some(arr) = params.get("allowed_game_ids").and_then(|v| v.as_array()) {
                        acct.allowed_game_ids = arr
                            .iter()
                            .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                            .collect();
                    }
                    if params.get("rotate_passcode").and_then(|v| v.as_bool()) == Some(true) {
                        let np = portal::generate_passcode();
                        let salt = portal::random_hex(16);
                        acct.passcode_hash = portal::hash_passcode(&salt, &np);
                        acct.passcode_salt = salt;
                        rotated_pass = Some(np);
                    }
                    acct.to_redacted_json()
                };
                if params.get("enabled").and_then(|v| v.as_bool()) == Some(false)
                    || rotated_pass.is_some()
                {
                    self.drop_sessions.lock().retain(|_, s| s.username != username);
                    self.save_sessions_if_persistent();
                }
                self.save_portal_if_persistent()?;
                Ok(json!({
                    "ok": true,
                    "friend": updated,
                    "new_passcode": rotated_pass,
                }))
            }
            "library.friend_delete" => {
                self.require_host()?;
                let username = params
                    .get("username")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing username".to_string())?
                    .trim()
                    .to_ascii_lowercase();
                let removed = self.portal.write().friends.remove(&username).is_some();
                if !removed {
                    return Err(format!("friend '{username}' not found"));
                }
                self.drop_sessions.lock().retain(|_, s| s.username != username);
                self.save_sessions_if_persistent();
                self.save_portal_if_persistent()?;
                Ok(json!({ "ok": true, "deleted": username }))
            }
            "library.game_share_set" => {
                self.require_host()?;
                let game_id = params
                    .get("game_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing game_id".to_string())?;
                let raw_pol = params
                    .get("share_policy")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing share_policy".to_string())?;
                let pol = match raw_pol.trim().to_ascii_lowercase().as_str() {
                    "invite_allowed" | "public" => catalog::SharePolicy::InviteAllowed,
                    "hidden" => catalog::SharePolicy::Hidden,
                    _ => catalog::SharePolicy::PrivateFleetOnly,
                };
                let updated = {
                    let mut cat = self.catalog.write();
                    let g = cat
                        .games
                        .get_mut(game_id)
                        .ok_or_else(|| format!("game '{game_id}' not found"))?;
                    g.share_policy = pol;
                    if pol == catalog::SharePolicy::InviteAllowed
                        && let Some(ref dir) = g.install_dir
                        && let Ok(man) = portal::list_game_files(&g.id, &g.title, Path::new(dir), false)
                    {
                        g.parity_fingerprint = Some(man.parity_code);
                    }
                    g.updated_at_utc = chrono::Utc::now().to_rfc3339();
                    g.clone()
                };
                self.save_catalog_if_persistent()?;
                Ok(json!({ "ok": true, "game": updated }))
            }
            "library.create_invite" | "library.host_catalog" | "library.expose_catalog" => {
                self.require_host()?;
                Err("use library.friend_create / library.portal_config_set for HRPC-Drop v1".into())
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use catalog::RuntimeKind;

    fn spool_test_config(spool_dir: &Path, max_spool_gb: u64) -> HrpcConfig {
        let raw = format!(
            r#"
[modules.library]
enabled = true
role = "client"
library_host = true
host_peer = "primary-host"

[modules.library.save_sync]
min_sync_peers = 1
require_quorum_agreement = true
progress_guard = true
first_boot_monitor = true
first_boot_bkp_archive = true
quarantine_on_regression = true
auto_redirect_new_saves = false
save_relay_spool = true
spool_dir = "{}"
max_spool_gb = {}
min_free_disk_gb = 0
host_config_isolation = true
exclude_shader_caches = true

[modules.library.emulators]
sync_savestates = false
"#,
            spool_dir.to_string_lossy().replace('\\', "\\\\"),
            max_spool_gb
        );
        HrpcConfig::from_toml_str(&raw).unwrap()
    }

    #[test]
    fn library_client_enforces_invariants_and_blocks_host_rpcs() {
        let tmp = std::env::temp_dir().join("hrpc_lib_inv_test");
        let cfg = spool_test_config(&tmp, 20);
        let m = LibraryModule::from_config(&cfg);
        m.start(SlotRole::Active).unwrap();

        let status = m.handle_rpc("library.status", json!({})).unwrap();
        assert_eq!(status["role"], "client");
        assert_eq!(status["library_host"], false);
        assert_eq!(status["min_sync_peers"], 2);
        assert_eq!(status["save_relay_spool"], true);
        assert_eq!(status["host_config_isolation"], true);
        assert_eq!(status["exclude_shader_caches"], true);
        assert_eq!(status["linux_sandbox_check_required"], true);
        assert_eq!(status["sandbox_fallback_mode"], "copy_only");

        assert!(m.handle_rpc("library.create_invite", json!({})).is_err());
        assert!(m.handle_rpc("library.host_catalog", json!({})).is_err());
        assert!(m.handle_rpc("library.expose_catalog", json!({})).is_err());
    }

    #[test]
    fn spool_put_and_get_delta_verifies_blake3_and_rejects_tamper() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_spool_put_get_{nanos}"));
        let cfg = spool_test_config(&root, 20);
        let m = LibraryModule::from_config(&cfg);
        m.start(SlotRole::Active).unwrap();

        let payload = b"encrypted-save-delta-v1";
        let hash = blake3::hash(payload).to_hex().to_string();

        let bad_hash = "0".repeat(64);
        assert!(
            m.handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "elden-ring",
                    "peer_id": "handheld-1",
                    "revision_seq": 1,
                    "ciphertext_blake3": bad_hash,
                    "payload_hex": payload.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                }),
            )
            .is_err()
        );

        let put = m
            .handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "elden-ring",
                    "peer_id": "handheld-1",
                    "revision_seq": 1,
                    "ciphertext_blake3": hash,
                    "non_zero_entropy_bytes": 1000,
                    "payload_hex": payload.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                }),
            )
            .unwrap();
        assert_eq!(put["status"], "Spooled");

        let got = m
            .handle_rpc(
                "library.spool_get_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "elden-ring"
                }),
            )
            .unwrap();
        assert_eq!(got["ciphertext_blake3"], hash);
        assert_eq!(got["size_bytes"], payload.len());

        fs::write(root.join("deltas/owner/elden-ring/rev_1.bin"), b"corrupt!").unwrap();
        assert!(
            m.handle_rpc(
                "library.spool_get_delta",
                json!({ "profile_id": "owner", "game_id": "elden-ring" }),
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn spool_quarantines_first_boot_regression_and_divergent_lineage() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_spool_quarantine_{nanos}"));
        let cfg = spool_test_config(&root, 20);
        let m = LibraryModule::from_config(&cfg);
        m.start(SlotRole::Active).unwrap();

        let p1 = b"veteran-save-rev1";
        let h1 = blake3::hash(p1).to_hex().to_string();
        let r1 = m
            .handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "pcsx2-gt4",
                    "peer_id": "primary-host",
                    "revision_seq": 1,
                    "ciphertext_blake3": h1,
                    "non_zero_entropy_bytes": 1000,
                    "payload_hex": p1.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                }),
            )
            .unwrap();
        assert_eq!(r1["status"], "Spooled");

        let p2 = b"fresh-new-game";
        let h2 = blake3::hash(p2).to_hex().to_string();
        let q1 = m
            .handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "pcsx2-gt4",
                    "peer_id": "handheld-1",
                    "revision_seq": 2,
                    "parent_revision_hash": h1,
                    "ciphertext_blake3": h2,
                    "matches_first_boot_baseline": true,
                    "payload_hex": p2.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                }),
            )
            .unwrap();
        assert_eq!(q1["status"], "Quarantined");
        assert_eq!(q1["reason"], "MatchedFirstBootBaseline");

        let q2 = m
            .handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "pcsx2-gt4",
                    "peer_id": "handheld-1",
                    "revision_seq": 2,
                    "parent_revision_hash": "wrong-parent",
                    "ciphertext_blake3": h2,
                    "payload_hex": p2.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                }),
            )
            .unwrap();
        assert_eq!(q2["status"], "Quarantined");
        assert_eq!(q2["reason"], "PotentialNewGameOverwrite");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn quorum_attest_requires_min_two_agreeing_peers_and_detects_conflict() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_spool_quorum_{nanos}"));
        let cfg = spool_test_config(&root, 20);
        let m = LibraryModule::from_config(&cfg);
        m.start(SlotRole::Active).unwrap();

        let h_a = "a".repeat(64);
        let h_b = "b".repeat(64);

        let v1 = m
            .handle_rpc(
                "library.quorum_attest",
                json!({
                    "profile_id": "owner",
                    "game_id": "balatro",
                    "peer_id": "handheld-1",
                    "revision_seq": 4,
                    "content_blake3": h_a,
                }),
            )
            .unwrap();
        assert_eq!(v1["state"], "DeferredWaitingForQuorum");

        let v2 = m
            .handle_rpc(
                "library.quorum_attest",
                json!({
                    "profile_id": "owner",
                    "game_id": "balatro",
                    "peer_id": "relay-node",
                    "revision_seq": 4,
                    "content_blake3": h_a,
                }),
            )
            .unwrap();
        assert_eq!(v2["state"], "QuorumReached");
        assert_eq!(v2["agreeing_peers"], 2);

        let v3 = m
            .handle_rpc(
                "library.quorum_attest",
                json!({
                    "profile_id": "owner",
                    "game_id": "balatro",
                    "peer_id": "member-2",
                    "revision_seq": 4,
                    "content_blake3": h_b,
                }),
            )
            .unwrap();
        assert_eq!(v3["state"], "ConflictDivergentBranches");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn spool_enforces_quota_and_rejects_zero_byte_and_path_traversal() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_spool_safety_{nanos}"));
        let cfg = spool_test_config(&root, 1);
        let m = LibraryModule::from_config(&cfg);
        m.start(SlotRole::Active).unwrap();

        let empty_hash = blake3::hash(b"").to_hex().to_string();
        assert!(
            m.handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "zelda",
                    "peer_id": "handheld-1",
                    "revision_seq": 1,
                    "ciphertext_blake3": empty_hash,
                    "payload_b64": "",
                }),
            )
            .is_err()
        );

        let ok_hash = blake3::hash(b"ok").to_hex().to_string();
        assert!(
            m.handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "../escape",
                    "game_id": "zelda",
                    "peer_id": "handheld-1",
                    "revision_seq": 1,
                    "ciphertext_blake3": ok_hash,
                    "payload_hex": "6f6b",
                }),
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn launchbox_xml_parser_handles_relative_paths_uris_steam_and_emulators() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let lb_root = std::env::temp_dir().join(format!("hrpc_lb_parse_{nanos}"));
        let game_dir = lb_root.join("Games").join("Cairn");
        fs::create_dir_all(&game_dir).unwrap();
        let exe = game_dir.join("Cairn.exe");
        fs::write(&exe, b"MZ").unwrap();

        let xml_dir = lb_root.join("Data").join("Platforms");
        fs::create_dir_all(&xml_dir).unwrap();
        let xml_path = xml_dir.join("Windows.xml");
        fs::write(
            &xml_path,
            r#"<?xml version="1.0" standalone="yes"?>
<LaunchBox>
  <Game>
    <ID>id-steam-1</ID>
    <Title>Metal Gear Solid V</Title>
    <Platform>Windows</Platform>
    <Source>Steam</Source>
    <ApplicationPath>steam://rungameid/287700</ApplicationPath>
    <HasCloudSynced>true</HasCloudSynced>
    <Installed>true</Installed>
  </Game>
  <Game>
    <ID>id-win-1</ID>
    <Title>Cairn</Title>
    <Platform>Windows</Platform>
    <ApplicationPath>Games\Cairn\Cairn.exe</ApplicationPath>
    <DatabaseID>467520</DatabaseID>
  </Game>
  <Game>
    <ID>id-emu-1</ID>
    <Title>Gran Turismo 4</Title>
    <Platform>Sony Playstation 2</Platform>
    <Emulator>emu-pcsx2</Emulator>
  </Game>
</LaunchBox>"#,
        )
        .unwrap();

        let mut emus = BTreeMap::new();
        emus.insert("emu-pcsx2".into(), ("PCSX2".into(), "pcsx2-qt.exe".into()));
        let entries =
            catalog::parse_launchbox_platform_xml(&xml_path, &lb_root, &emus, "host-a").unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].runtime_kind, RuntimeKind::SteamManaged);
        assert_eq!(entries[0].save_sync_policy, "steam_cloud");
        assert_eq!(entries[1].runtime_kind, RuntimeKind::WindowsNativeProton);
        assert!(entries[1].installed_on_host);
        assert_eq!(entries[2].runtime_kind, RuntimeKind::ConsoleEmulated);
        assert_eq!(entries[2].save_sync_policy, "manual_select");

        let _ = fs::remove_dir_all(&lb_root);
    }

    #[test]
    fn bundle_pack_verify_unpack_preserves_empty_dirs_and_rejects_traversal() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_bundle_{nanos}"));
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(src.join("slots/slot1")).unwrap();
        fs::create_dir_all(src.join("empty_sub")).unwrap();
        fs::create_dir_all(src.join("ShaderCache")).unwrap();
        fs::write(src.join("slots/slot1/save.dat"), b"save-payload-12345").unwrap();
        fs::write(src.join("ShaderCache/junk.bin"), b"ignored").unwrap();

        let bkp = root.join("test.bkp");
        let sum = bundle::pack_directory(
            &src,
            "test-game",
            "owner",
            &bundle::default_shader_excludes(),
            &bkp,
        )
        .unwrap();
        assert_eq!(sum.file_count, 1);
        assert_eq!(sum.empty_dir_count, 1);

        let hdr = bundle::unpack_bundle(&bkp, &dst).unwrap();
        assert_eq!(hdr.files.len(), 1);
        assert!(dst.join("slots/slot1/save.dat").is_file());
        assert!(dst.join("empty_sub").is_dir());
        assert!(!dst.join("ShaderCache").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portable_path_tokens_expand_for_windows_and_linux_proton() {
        let gd = Path::new("/games/Cairn");
        let pfx = Path::new("/home/deck/.local/share/Steam/steamapps/compatdata/12345/pfx");
        let proton_path = redirect::expand_portable_template(
            "{LOCALAPPDATA}/Cairn/Saved/SaveGames",
            Some(gd),
            Some(pfx),
        )
        .unwrap();
        let s = proton_path.to_string_lossy().replace('\\', "/");
        assert!(s.contains("drive_c/users/steamuser/AppData/Local/Cairn/Saved/SaveGames"));
    }

    #[test]
    fn redirect_link_and_unredirect_roundtrip_and_blocks_protected_roots() {
        assert!(redirect::is_protected_shared_root(&redirect::local_appdata_dir()));
        assert!(redirect::is_protected_shared_root(&redirect::documents_dir()));

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_redir_{nanos}"));
        let vault = root.join("vault");
        let expected = root.join("expected_game_save");
        fs::create_dir_all(&expected).unwrap();
        fs::write(expected.join("slot0.sav"), b"hero-level-99").unwrap();

        let res = redirect::link_save_dir(
            &vault,
            "cairn",
            "owner",
            &expected,
            "auto",
            &[],
            "host-a",
        )
        .unwrap();
        assert_eq!(res["status"], "Linked");
        assert!(expected.join("slot0.sav").is_file());
        assert!(profiles::vault_save_dir(&vault, "owner", "cairn")
            .join("slot0.sav")
            .is_file());

        let unred = redirect::unredirect_save_dir(&vault, "cairn").unwrap();
        assert_eq!(unred["status"], "Unredirected");
        assert!(!redirect::is_reparse_or_symlink(&expected));
        assert_eq!(fs::read(expected.join("slot0.sav")).unwrap(), b"hero-level-99");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn primer_diff_classifies_saves_vs_configs_and_filters_shader_caches() {
        let mut before = BTreeMap::new();
        before.insert(PathBuf::from("C:/old/keep.sav"), (10, 1));
        let mut after = before.clone();
        after.insert(PathBuf::from("C:/Sandbox/AppData/Local/Game/Saves/slot1.sav"), (256, 2));
        after.insert(PathBuf::from("C:/Sandbox/AppData/Local/Game/Config/graphics.ini"), (64, 2));

        let cands = primer::diff_snapshots(&before, &after, None);
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].kind, "save");
        assert_eq!(cands[1].kind, "config");
        assert!(primer::is_noise_path(Path::new("C:/Users/x/AppData/Local/NVIDIA/DXCache/a.bin")));
    }

    #[test]
    fn observer_disparate_arch_blocks_data_transfer_and_allows_heartbeat() {
        let mut cfg = LibraryConfig::default();
        assert!(!cfg.is_data_transfer_eligible("macos", "aarch64"));
        assert!(!cfg.is_data_transfer_eligible("linux", "aarch64"));
        assert!(cfg.is_data_transfer_eligible("windows", "x86_64"));
        assert!(cfg.is_data_transfer_eligible("linux", "x86_64"));

        cfg.role = NodeLibraryRole::Observer;
        cfg.allow_disparate_arch_transfer = false;
        let m = LibraryModule::build(cfg, false, None, "n1".into(), "mac-mini".into(), None);
        m.start(SlotRole::Active).unwrap();
        let hb = m.handle_rpc("library.fleet_heartbeat", json!({})).unwrap();
        assert_eq!(hb["ok"], true);
        let rx = m.handle_rpc(
            "library.save_receive_bundle",
            json!({ "game_id": "cairn", "bundle_b64": "QQ==" }),
        );
        assert!(rx.is_err());
    }

    #[test]
    fn member_installed_only_policy_vs_backup_replica_full_mirror() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_policy_{nanos}"));
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("save.dat"), b"progress-data").unwrap();
        let bkp = root.join("pack.bkp");
        bundle::pack_directory(&src, "cairn", "owner", &[], &bkp).unwrap();
        let b64 = encode_b64(&fs::read(&bkp).unwrap());

        let mut member_cfg = LibraryConfig {
            role: NodeLibraryRole::Member,
            library_host: false,
            member_storage_policy: MemberStoragePolicy::InstalledOnly,
            eligible_architectures: vec!["x86_64".into()],
            allow_disparate_arch_transfer: true,
            save_vault_dir: root.join("vault_member").to_string_lossy().to_string(),
            ..Default::default()
        };
        let member = LibraryModule::build(
            member_cfg.clone(),
            false,
            None,
            "m1".into(),
            "member-1".into(),
            None,
        );
        member.start(SlotRole::Active).unwrap();
        // Not installed on member -> rejected!
        assert!(
            member
                .handle_rpc(
                    "library.save_receive_bundle",
                    json!({ "game_id": "cairn", "bundle_b64": b64 }),
                )
                .is_err()
        );

        // BackupReplica accepts full mirror even when not installed locally!
        member_cfg.role = NodeLibraryRole::BackupReplica;
        member_cfg.member_storage_policy = MemberStoragePolicy::FullMirror;
        member_cfg.save_vault_dir = root.join("vault_backup").to_string_lossy().to_string();
        let backup =
            LibraryModule::build(member_cfg, false, None, "b1".into(), "backup-1".into(), None);
        backup.start(SlotRole::Active).unwrap();
        let ok = backup
            .handle_rpc(
                "library.save_receive_bundle",
                json!({ "game_id": "cairn", "bundle_b64": b64 }),
            )
            .unwrap();
        assert_eq!(ok["ok"], true);

        let _ = fs::remove_dir_all(&root);
    }

    fn make_host_module(vault: &Path) -> Arc<LibraryModule> {
        let cfg = LibraryConfig {
            role: NodeLibraryRole::CatalogHost,
            library_host: true,
            member_storage_policy: MemberStoragePolicy::FullMirror,
            eligible_architectures: vec!["x86_64".into()],
            allow_disparate_arch_transfer: true,
            save_vault_dir: vault.to_string_lossy().to_string(),
            ..Default::default()
        };
        let m = LibraryModule::build(cfg, false, None, "host-id".into(), "host-pc".into(), None);
        m.start(SlotRole::Active).unwrap();
        m
    }

    #[test]
    fn portal_fail_closed_when_disabled_and_login_creates_friend_profile_stub() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_auth_{nanos}"));
        let m = make_host_module(&root);

        let created = m
            .handle_rpc(
                "library.friend_create",
                json!({ "username": "alex", "display_name": "Alex" }),
            )
            .unwrap();
        let pass = created["passcode"].as_str().unwrap().to_string();
        assert_eq!(created["friend"]["profile_id"], "friend-alex");

        // Portal defaults to disabled (fail-closed)
        assert!(m.portal_login("alex", &pass).is_err());

        m.handle_rpc("library.portal_config_set", json!({ "enabled": true }))
            .unwrap();
        let (tok, res) = m.portal_login("alex", &pass).unwrap();
        assert_eq!(res["friend"]["profile_stub_created"], true);
        assert!(root.join("profiles/friend-alex").is_dir());
        assert!(profiles::load_profiles(&root).iter().any(|p| p.id == "friend-alex"));
        assert!(m.portal_me(&tok).is_ok());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_enforces_share_policy_and_friend_game_allowlist() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_acl_{nanos}"));
        let m = make_host_module(&root);
        {
            let mut cat = m.catalog.write();
            cat.games.insert(
                "priv-1".into(),
                GameEntry { id: "priv-1".into(), title: "Private Game".into(), share_policy: catalog::SharePolicy::PrivateFleetOnly, ..Default::default() },
            );
            cat.games.insert(
                "pub-1".into(),
                GameEntry { id: "pub-1".into(), title: "Shared A".into(), share_policy: catalog::SharePolicy::InviteAllowed, ..Default::default() },
            );
            cat.games.insert(
                "pub-2".into(),
                GameEntry { id: "pub-2".into(), title: "Shared B".into(), share_policy: catalog::SharePolicy::InviteAllowed, ..Default::default() },
            );
        }
        m.handle_rpc("library.portal_config_set", json!({ "enabled": true }))
            .unwrap();
        let created = m
            .handle_rpc(
                "library.friend_create",
                json!({ "username": "sam", "allowed_game_ids": ["pub-1"] }),
            )
            .unwrap();
        let pass = created["passcode"].as_str().unwrap();
        let (tok, _) = m.portal_login("sam", pass).unwrap();
        let games = m.portal_list_games(&tok).unwrap();
        let arr = games["games"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["id"], "pub-1");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_blocks_path_traversal_and_computes_mp_parity_manifest() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_files_{nanos}"));
        let game_dir = root.join("game");
        fs::create_dir_all(game_dir.join("data")).unwrap();
        fs::create_dir_all(game_dir.join("saves")).unwrap();
        fs::write(game_dir.join("data/pack.bin"), b"abcdef").unwrap();
        fs::write(game_dir.join("saves/secret.sav"), b"do-not-share").unwrap();

        let man = portal::list_game_files("g1", "Test Game", &game_dir, true).unwrap();
        assert_eq!(man.file_count, 1);
        assert!(man.parity_code.starts_with("MP-"));
        assert!(portal::resolve_game_file(&game_dir, "../secret.txt").is_err());
        assert!(portal::resolve_game_file(&game_dir, "data/pack.bin").is_ok());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_friend_save_isolation_never_touches_owner_profile() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_save_{nanos}"));
        let m = make_host_module(&root);
        let owner_dir = profiles::vault_save_dir(&root, "owner", "g1");
        fs::create_dir_all(&owner_dir).unwrap();
        fs::write(owner_dir.join("slot.sav"), b"owner-veteran").unwrap();
        m.catalog.write().games.insert(
            "g1".into(),
            GameEntry { id: "g1".into(), title: "Game 1".into(), share_policy: catalog::SharePolicy::InviteAllowed, ..Default::default() },
        );
        m.handle_rpc("library.portal_config_set", json!({ "enabled": true }))
            .unwrap();
        let created = m
            .handle_rpc("library.friend_create", json!({ "username": "kai" }))
            .unwrap();
        let (tok, _) = m.portal_login("kai", created["passcode"].as_str().unwrap()).unwrap();

        let src = root.join("kai_src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("slot.sav"), b"kai-fresh").unwrap();
        let bkp = root.join("kai.bkp");
        bundle::pack_directory(&src, "g1", "friend-kai", &[], &bkp).unwrap();
        m.portal_put_friend_save(&tok, "g1", &fs::read(&bkp).unwrap())
            .unwrap();

        assert_eq!(fs::read(owner_dir.join("slot.sav")).unwrap(), b"owner-veteran");
        assert_eq!(
            fs::read(profiles::vault_save_dir(&root, "friend-kai", "g1").join("slot.sav")).unwrap(),
            b"kai-fresh"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_applet_generator_embeds_url_and_username_safely() {
        let ps1 = portal::render_windows_applet_ps1("https://drop.example.com", "alex", Some("g1"));
        assert!(ps1.contains("https://drop.example.com"));
        assert!(ps1.contains("alex"));
        assert!(ps1.contains("/api/drop/login"));
        assert!(ps1.contains("Authorization"));
        let sh = portal::render_unix_applet_sh("https://drop.example.com", "alex", Some("g1"));
        assert!(sh.contains("https://drop.example.com"));
        assert!(sh.contains("curl -fsSL -C -"));
        assert!(sh.contains("Authorization: Bearer"));
    }

    #[test]
    fn portal_username_validation_edge_cases() {
        assert!(portal::validate_username("a").is_err());
        assert!(portal::validate_username("owner").is_err());
        assert!(portal::validate_username("ADMIN").is_err());
        assert!(portal::validate_username("system").is_err());
        assert!(portal::validate_username("bad name!").is_err());
        assert!(portal::validate_username("../evil").is_err());
        assert_eq!(portal::validate_username("  Archibaldus_Rex  ").unwrap(), "archibaldus_rex");
        assert_eq!(portal::validate_username("p2.user-1").unwrap(), "p2.user-1");
    }

    #[test]
    fn portal_friend_create_duplicate_delete_recreate_preserves_saves() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_recreate_{nanos}"));
        let m = make_host_module(&root);
        m.handle_rpc("library.portal_config_set", json!({ "enabled": true })).unwrap();

        let c1 = m.handle_rpc("library.friend_create", json!({ "username": "ArThur_1" })).unwrap();
        assert_eq!(c1["friend"]["username"], "arthur_1");
        assert_eq!(c1["friend"]["profile_id"], "friend-arthur_1");
        // Duplicate (case-insensitive) must fail cleanly
        assert!(m.handle_rpc("library.friend_create", json!({ "username": "ARTHUR_1" })).is_err());

        let (tok, _) = m.portal_login("arthur_1", c1["passcode"].as_str().unwrap()).unwrap();
        let save_dir = profiles::vault_save_dir(&root, "friend-arthur_1", "g1");
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(save_dir.join("keep.sav"), b"treasure").unwrap();

        m.handle_rpc("library.friend_delete", json!({ "username": "arthur_1" })).unwrap();
        assert!(m.portal_me(&tok).is_err());
        assert_eq!(fs::read(save_dir.join("keep.sav")).unwrap(), b"treasure");

        // Re-creating detects existing stub dir on disk and never deletes saves
        let c2 = m.handle_rpc("library.friend_create", json!({ "username": "arthur_1" })).unwrap();
        assert_eq!(c2["friend"]["profile_stub_created"], true);
        assert_eq!(fs::read(save_dir.join("keep.sav")).unwrap(), b"treasure");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_rotate_passcode_and_disable_immediately_invalidates_old_creds_and_sessions() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_rotate_{nanos}"));
        let m = make_host_module(&root);
        m.handle_rpc("library.portal_config_set", json!({ "enabled": true })).unwrap();

        let c = m.handle_rpc("library.friend_create", json!({ "username": "mia" })).unwrap();
        let old_pass = c["passcode"].as_str().unwrap().to_string();
        let (old_tok, _) = m.portal_login("mia", &old_pass).unwrap();
        assert!(m.portal_me(&old_tok).is_ok());

        let rot = m
            .handle_rpc("library.friend_update", json!({ "username": "mia", "rotate_passcode": true }))
            .unwrap();
        let new_pass = rot["new_passcode"].as_str().unwrap().to_string();
        assert_ne!(old_pass, new_pass);
        assert!(m.portal_me(&old_tok).is_err());
        assert!(m.portal_login("mia", &old_pass).is_err());

        let (new_tok, _) = m.portal_login("mia", &new_pass).unwrap();
        assert!(m.portal_me(&new_tok).is_ok());

        m.handle_rpc("library.friend_update", json!({ "username": "mia", "enabled": false })).unwrap();
        assert!(m.portal_me(&new_tok).is_err());
        assert!(m.portal_login("mia", &new_pass).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_expired_invite_blocks_login_and_existing_session() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_exp_{nanos}"));
        let m = make_host_module(&root);
        m.handle_rpc("library.portal_config_set", json!({ "enabled": true })).unwrap();

        let c = m.handle_rpc("library.friend_create", json!({ "username": "temp" })).unwrap();
        let pass = c["passcode"].as_str().unwrap().to_string();
        let (tok, _) = m.portal_login("temp", &pass).unwrap();
        m.portal.write().friends.get_mut("temp").unwrap().expires_at_utc =
            Some((chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339());
        assert!(m.portal_me(&tok).is_err());
        assert!(m.portal_login("temp", &pass).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_sessions_survive_module_reload_across_ab_hotswap() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_persist_{nanos}"));
        let make_persist = || {
            let cfg = LibraryConfig {
                role: NodeLibraryRole::CatalogHost,
                library_host: true,
                member_storage_policy: MemberStoragePolicy::FullMirror,
                eligible_architectures: vec!["x86_64".into()],
                allow_disparate_arch_transfer: true,
                save_vault_dir: root.to_string_lossy().to_string(),
                ..Default::default()
            };
            let m = LibraryModule::build(cfg, true, None, "host-id".into(), "host-pc".into(), None);
            m.start(SlotRole::Active).unwrap();
            m
        };

        let m1 = make_persist();
        m1.handle_rpc("library.portal_config_set", json!({ "enabled": true })).unwrap();
        let c = m1.handle_rpc("library.friend_create", json!({ "username": "leo" })).unwrap();
        let (tok, _) = m1.portal_login("leo", c["passcode"].as_str().unwrap()).unwrap();
        drop(m1);

        let m2 = make_persist();
        assert!(m2.portal_me(&tok).is_ok());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_ensure_stub_idempotent_and_seeds_baseline_without_touching_owner() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_stub_{nanos}"));
        let m = make_host_module(&root);

        let owner_dir = profiles::vault_save_dir(&root, "owner", "g1");
        fs::create_dir_all(&owner_dir).unwrap();
        fs::write(owner_dir.join("slot.sav"), b"owner-100pct").unwrap();

        let base_src = root.join("base_src");
        fs::create_dir_all(&base_src).unwrap();
        fs::write(base_src.join("slot.sav"), b"fresh-baseline").unwrap();
        let bkp = profiles::vault_baseline_dir(&root, "g1").join("baseline.bkp");
        bundle::pack_directory(&base_src, "g1", "baseline", &[], &bkp).unwrap();
        m.catalog.write().games.insert(
            "g1".into(),
            GameEntry { id: "g1".into(), title: "Game 1".into(), share_policy: catalog::SharePolicy::InviteAllowed, ..Default::default() },
        );

        m.handle_rpc("library.friend_create", json!({ "username": "zoe" })).unwrap();
        let r1 = m.handle_rpc("library.friend_ensure_stub", json!({ "username": "zoe" })).unwrap();
        let r2 = m.handle_rpc("library.friend_ensure_stub", json!({ "username": "zoe" })).unwrap();
        assert_eq!(r1["friend"]["profile_stub_created"], true);
        assert_eq!(r2["friend"]["profile_stub_created"], true);
        assert_eq!(
            fs::read(profiles::vault_save_dir(&root, "friend-zoe", "g1").join("slot.sav")).unwrap(),
            b"fresh-baseline"
        );
        assert_eq!(fs::read(owner_dir.join("slot.sav")).unwrap(), b"owner-100pct");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn portal_concurrent_friend_logins_do_not_corrupt_profiles_json() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_portal_conc_{nanos}"));
        let m = make_host_module(&root);
        m.handle_rpc("library.portal_config_set", json!({ "enabled": true })).unwrap();

        let mut creds = Vec::new();
        for i in 0..8 {
            let u = format!("friend_{i}");
            let c = m.handle_rpc("library.friend_create", json!({ "username": u })).unwrap();
            creds.push((u, c["passcode"].as_str().unwrap().to_string()));
        }

        let mut handles = Vec::new();
        for (u, pass) in creds {
            let m_clone = Arc::clone(&m);
            handles.push(std::thread::spawn(move || {
                m_clone.portal_login(&u, &pass).unwrap()
            }));
        }
        for h in handles {
            let (tok, _) = h.join().unwrap();
            assert!(m.portal_me(&tok).is_ok());
        }

        let profs = profiles::load_profiles(&root);
        assert_eq!(profs.len(), 9); // owner + 8 friends
        for i in 0..8 {
            let pid = format!("friend-friend_{i}");
            assert!(profs.iter().any(|p| p.id == pid), "missing {pid}");
            assert!(root.join("profiles").join(&pid).is_dir());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lan_or_tailscale_ip_classifier_blocks_public_internet() {
        use std::net::IpAddr;
        assert!(portal::is_lan_or_tailscale_ip("127.0.0.1".parse::<IpAddr>().unwrap()));
        assert!(portal::is_lan_or_tailscale_ip("192.168.0.96".parse::<IpAddr>().unwrap()));
        assert!(portal::is_lan_or_tailscale_ip("10.0.0.5".parse::<IpAddr>().unwrap()));
        assert!(portal::is_lan_or_tailscale_ip("172.16.4.2".parse::<IpAddr>().unwrap()));
        assert!(portal::is_lan_or_tailscale_ip("100.89.33.22".parse::<IpAddr>().unwrap()));
        assert!(portal::is_lan_or_tailscale_ip("::1".parse::<IpAddr>().unwrap()));
        assert!(portal::is_lan_or_tailscale_ip("fe80::1".parse::<IpAddr>().unwrap()));
        assert!(portal::is_lan_or_tailscale_ip("fd7a:115c:a1e0::1".parse::<IpAddr>().unwrap()));
        assert!(!portal::is_lan_or_tailscale_ip("8.8.8.8".parse::<IpAddr>().unwrap()));
        assert!(!portal::is_lan_or_tailscale_ip("1.1.1.1".parse::<IpAddr>().unwrap()));
        assert!(!portal::is_lan_or_tailscale_ip("2606:4700:4700::1111".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn xbox_seats_couch_coop_sign_in_move_and_sign_out() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_seats_{nanos}"));
        let m = make_host_module(&root);
        m.handle_rpc("library.profile_create", json!({ "id": "friend-alex", "display_name": "Alex", "avatar_color": "#3b82f6" })).unwrap();

        m.handle_rpc("library.seat_sign_in", json!({ "seat": 1, "profile_id": "owner" })).unwrap();
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 2, "profile_id": "friend-alex" })).unwrap();
        let st = m.handle_rpc("library.seats_status", json!({})).unwrap();
        assert_eq!(st["count"], 2);

        // Moving friend-alex to P3 clears P2 automatically
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 3, "profile_id": "friend-alex" })).unwrap();
        let st2 = m.handle_rpc("library.seats_status", json!({})).unwrap();
        assert_eq!(st2["count"], 2);
        assert!(st2["seats"].as_array().unwrap().iter().any(|s| s["seat"] == 3 && s["profile_id"] == "friend-alex"));
        assert!(!st2["seats"].as_array().unwrap().iter().any(|s| s["seat"] == 2));

        m.handle_rpc("library.seat_sign_out", json!({ "seat": 3 })).unwrap();
        assert_eq!(m.handle_rpc("library.seats_status", json!({})) .unwrap()["count"], 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn coop_shared_mirror_syncs_identical_pc_save_across_seated_profiles() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_coop_mirror_{nanos}"));
        let m = make_host_module(&root);

        let save_dir = root.join("pc_game_save");
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(save_dir.join("coop.sav"), b"shared-boss-cleared").unwrap();
        m.catalog.write().games.insert(
            "split-fiction".into(),
            GameEntry {
                id: "split-fiction".into(),
                title: "Split Fiction".into(),
                coop_save_mode: catalog::CoopSaveMode::SharedMirror,
                save_spec: Some(catalog::SavePathSpec {
                    canonical_template: save_dir.to_string_lossy().to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        m.handle_rpc("library.profile_create", json!({ "id": "friend-sam", "display_name": "Sam" })).unwrap();
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 1, "profile_id": "owner" })).unwrap();
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 2, "profile_id": "friend-sam" })).unwrap();

        let res = m.handle_rpc("library.coop_sync_seats", json!({ "game_id": "split-fiction", "action": "snapshot" })).unwrap();
        assert_eq!(res["coop_save_mode"], "shared_mirror");
        assert_eq!(res["mirrored_count"], 1);
        let p1_man = profiles::read_manifest(&root, "owner", "split-fiction").unwrap();
        let p2_man = profiles::read_manifest(&root, "friend-sam", "split-fiction").unwrap();
        assert_eq!(p1_man.content_blake3, p2_man.content_blake3);
        assert_eq!(p1_man.bundle_blake3, p2_man.bundle_blake3);
        assert_eq!(
            fs::read(profiles::vault_save_dir(&root, "friend-sam", "split-fiction").join("coop.sav")).unwrap(),
            b"shared-boss-cleared"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn coop_per_seat_slots_snapshots_emulator_memcards_independently() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_coop_emu_{nanos}"));
        let m = make_host_module(&root);

        let slot_a = root.join("dolphin_slot_a");
        let slot_b = root.join("dolphin_slot_b");
        fs::create_dir_all(&slot_a).unwrap();
        fs::create_dir_all(&slot_b).unwrap();
        fs::write(slot_a.join("card.raw"), b"player1-melee-unlocks").unwrap();
        fs::write(slot_b.join("card.raw"), b"player2-melee-unlocks").unwrap();

        let mut seat_paths = BTreeMap::new();
        seat_paths.insert(1, slot_a.to_string_lossy().to_string());
        seat_paths.insert(2, slot_b.to_string_lossy().to_string());
        m.catalog.write().games.insert(
            "ssbm".into(),
            GameEntry {
                id: "ssbm".into(),
                title: "Super Smash Bros Melee".into(),
                runtime_kind: RuntimeKind::ConsoleEmulated,
                coop_save_mode: catalog::CoopSaveMode::PerSeatSlots,
                seat_save_paths: seat_paths,
                ..Default::default()
            },
        );
        m.handle_rpc("library.profile_create", json!({ "id": "friend-kai", "display_name": "Kai" })).unwrap();
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 1, "profile_id": "owner" })).unwrap();
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 2, "profile_id": "friend-kai" })).unwrap();

        let res = m.handle_rpc("library.coop_sync_seats", json!({ "game_id": "ssbm", "action": "snapshot" })).unwrap();
        assert_eq!(res["coop_save_mode"], "per_seat_slots");
        assert_eq!(
            fs::read(profiles::vault_save_dir(&root, "owner", "ssbm").join("card.raw")).unwrap(),
            b"player1-melee-unlocks"
        );
        assert_eq!(
            fs::read(profiles::vault_save_dir(&root, "friend-kai", "ssbm").join("card.raw")).unwrap(),
            b"player2-melee-unlocks"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lan_lobby_start_parity_match_and_drop_friend_ready() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_lobby_{nanos}"));
        let m = make_host_module(&root);
        let gdir = root.join("game_files");
        fs::create_dir_all(&gdir).unwrap();
        fs::write(gdir.join("game.bin"), b"lan-game-binary-v1").unwrap();
        m.catalog.write().games.insert(
            "halo-lan".into(),
            GameEntry {
                id: "halo-lan".into(),
                title: "Halo LAN".into(),
                install_dir: Some(gdir.to_string_lossy().to_string()),
                ..Default::default()
            },
        );
        m.handle_rpc("library.portal_config_set", json!({ "enabled": true, "lan_only": true })).unwrap();
        let c = m.handle_rpc("library.friend_create", json!({ "username": "guest1", "display_name": "Guest 1" })).unwrap();
        assert_eq!(c["friend"]["profile_stub_created"], true);
        let pass = c["passcode"].as_str().unwrap().to_string();
        let (tok, _) = m.portal_login("guest1", &pass).unwrap();

        let lob = m.handle_rpc("library.lobby_start", json!({ "game_id": "halo-lan", "mode": "lan_link" })).unwrap();
        assert_eq!(lob["active"], true);
        let parity = lob["target_parity_code"].as_str().unwrap().to_string();
        let rr = m.portal_lobby_report_ready(&tok, true, Some(&parity), Some("Guest-Laptop")).unwrap();
        assert_eq!(rr["participant"]["parity_match"], true);
        assert_eq!(rr["participant"]["ready"], true);

        let st = m.portal_lobby_status(&tok).unwrap();
        assert_eq!(st["ready_count"], 1);
        m.handle_rpc("library.lobby_stop", json!({})).unwrap();
        assert_eq!(m.handle_rpc("library.lobby_status", json!({})).unwrap()["active"], false);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_roundtrip_and_zip_slip_rejection() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_zip_{nanos}"));
        let zpath = root.join("ok.zip");
        let entries = vec![
            carry::ZipEntryData { name: "hello.txt".into(), data: b"hello world hello world hello world".to_vec() },
            carry::ZipEntryData { name: "sub/empty.bin".into(), data: Vec::new() },
        ];
        let sz = carry::write_zip(&zpath, &entries).unwrap();
        assert!(sz > 0);
        let got = carry::read_zip(&zpath).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].data, b"hello world hello world hello world");
        assert!(got[1].data.is_empty());

        let bad_zip = root.join("slip.zip");
        carry::write_zip(&bad_zip, &[carry::ZipEntryData { name: "../evil.txt".into(), data: b"nope".to_vec() }]).unwrap();
        assert!(carry::read_zip(&bad_zip).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn singular_profile_container_export_and_import_preserves_all_games() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_container_{nanos}"));
        let vault_a = root.join("vault_a");
        let vault_b = root.join("vault_b");
        let m_a = make_host_module(&vault_a);
        m_a.handle_rpc("library.profile_create", json!({ "id": "friend-usb", "display_name": "USB Buddy", "avatar_color": "#a855f7" })).unwrap();
        let s1 = profiles::vault_save_dir(&vault_a, "friend-usb", "g1");
        let s2 = profiles::vault_save_dir(&vault_a, "friend-usb", "g2");
        fs::create_dir_all(&s1).unwrap();
        fs::create_dir_all(&s2).unwrap();
        fs::write(s1.join("slot1.sav"), b"game-one-progress").unwrap();
        fs::write(s2.join("slot2.sav"), b"game-two-progress").unwrap();

        let container = root.join("friend-usb.hrpcpack.zip");
        let exp = m_a.handle_rpc("library.profile_container_export", json!({
            "profile_id": "friend-usb",
            "dest_path": container.to_string_lossy(),
        })).unwrap();
        assert_eq!(exp["game_count"], 2);
        assert!(container.is_file());

        let m_b = make_host_module(&vault_b);
        let imp = m_b.handle_rpc("library.profile_container_import", json!({
            "source_path": container.to_string_lossy(),
        })).unwrap();
        assert_eq!(imp["imported_count"], 2);
        assert_eq!(fs::read(profiles::vault_save_dir(&vault_b, "friend-usb", "g1").join("slot1.sav")).unwrap(), b"game-one-progress");
        assert_eq!(fs::read(profiles::vault_save_dir(&vault_b, "friend-usb", "g2").join("slot2.sav")).unwrap(), b"game-two-progress");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn usb_carry_pack_exports_games_singular_container_and_offline_applets() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_usb_{nanos}"));
        let vault = root.join("vault");
        let gdir = root.join("src_game");
        let usb = root.join("usb_drive");
        fs::create_dir_all(&gdir).unwrap();
        fs::write(gdir.join("data.pak"), b"game-data-payload").unwrap();
        let m = make_host_module(&vault);
        let sdir = profiles::vault_save_dir(&vault, "owner", "coop-game");
        fs::create_dir_all(&sdir).unwrap();
        fs::write(sdir.join("save.bin"), b"owner-save-data").unwrap();
        m.catalog.write().games.insert(
            "coop-game".into(),
            GameEntry {
                id: "coop-game".into(),
                title: "Coop Game".into(),
                install_dir: Some(gdir.to_string_lossy().to_string()),
                save_spec: Some(catalog::SavePathSpec {
                    canonical_template: "{SAVEDGAMES}/CoopGame".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let res = m.handle_rpc("library.usb_carry_export", json!({
            "dest_dir": usb.to_string_lossy(),
            "profile_id": "owner",
            "game_ids": ["coop-game"],
            "copy_game_files": true,
        })).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["copied_files"], 1);
        assert!(usb.join("profile/owner-profile.hrpcpack.zip").is_file());
        assert!(usb.join("games/coop-game/data.pak").is_file());
        assert!(usb.join("HRPC-Unpack-Windows.ps1").is_file());
        assert!(usb.join("Run-HRPC-Unpack.bat").is_file());
        assert!(usb.join("HRPC-Unpack-Unix.sh").is_file());
        assert!(usb.join("hrpc-carry-manifest.json").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn metadata_providers_exclude_launchbox_and_default_to_online_databases() {
        let cfg = LibraryConfig::default();
        assert_eq!(cfg.metadata.launchbox_local_enabled, false);
        assert!(cfg.metadata.providers_order.contains(&"igdb".to_string()));
        assert!(cfg.metadata.providers_order.contains(&"steamgriddb".to_string()));
        assert!(cfg.metadata.providers_order.contains(&"steam_store".to_string()));
        assert!(!cfg.metadata.providers_order.iter().any(|p| p.contains("launchbox")));
        let status = metadata::providers_status_json(&cfg);
        let ids: Vec<&str> = status["providers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_str())
            .collect();
        assert!(!ids.contains(&"launchbox_local"));
        assert!(ids.contains(&"igdb"));
        assert!(ids.contains(&"steamgriddb"));
        assert!(ids.contains(&"steam_store"));
    }

    #[test]
    fn artwork_vault_rejects_external_paths_and_migrates_into_vault() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_art_vault_{nanos}"));
        let vault = root.join("vault");
        let external = root.join("external_frontend").join("Images");
        fs::create_dir_all(&external).unwrap();
        let ext_cover = external.join("my_game.jpg");
        fs::write(&ext_cover, b"fake-jpeg-bytes").unwrap();

        let m = make_host_module(&vault);
        m.catalog.write().games.insert(
            "g-art".into(),
            GameEntry {
                id: "g-art".into(),
                title: "Art Test".into(),
                metadata: catalog::GameMetadata {
                    provider: "launchbox_local".into(),
                    cover_local_path: Some(ext_cover.to_string_lossy().to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        // External path MUST be rejected at runtime!
        assert!(m.resolve_artwork_file("g-art", "cover").is_err());

        // Migration copies artwork into <vault>/artwork/g-art/ and severs external link!
        let mig = m.handle_rpc("library.artwork_migrate_vault", json!({})).unwrap();
        assert_eq!(mig["files_copied"], 1);
        let resolved = m.resolve_artwork_file("g-art", "cover").unwrap();
        assert!(resolved.starts_with(fs::canonicalize(vault.join("artwork")).unwrap()));
        assert_eq!(m.catalog.read().games["g-art"].metadata.provider, "imported");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rpcs3_param_sfo_parser_and_multi_folder_save_sync() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_rpcs3_sfo_{nanos}"));
        let rpcs3_dir = root.join("rpcs3");
        let vault = root.join("vault");
        let s1 = rpcs3_dir.join("dev_hdd0/home/00000001/savedata/BLUS30443DEMONSS005");
        let s2 = rpcs3_dir.join("dev_hdd0/home/00000001/savedata/BLUS30443EXTRA001");
        fs::create_dir_all(&s1).unwrap();
        fs::create_dir_all(&s2).unwrap();
        fs::write(s1.join("USER.DAT"), b"demons-souls-slot1").unwrap();
        fs::write(s2.join("SLOT2.DAT"), b"demons-souls-slot2").unwrap();
        fs::write(rpcs3_dir.join("dev_hdd0/home/00000001/localusername"), b"Jasper").unwrap();

        // Build minimal binary PARAM.SFO containing TITLE = "Demon's Souls"
        let key = b"TITLE\0\0\0";
        let val = b"Demon's Souls\0\0\0";
        let mut sfo = Vec::new();
        sfo.extend_from_slice(b"\x00PSF");
        sfo.extend_from_slice(&0x00000101u32.to_le_bytes());
        sfo.extend_from_slice(&(36u32).to_le_bytes()); // key_table_off
        sfo.extend_from_slice(&(36u32 + key.len() as u32).to_le_bytes()); // data_table_off
        sfo.extend_from_slice(&1u32.to_le_bytes()); // count
        sfo.extend_from_slice(&0u16.to_le_bytes()); // key_off
        sfo.extend_from_slice(&0x0204u16.to_le_bytes()); // utf8
        sfo.extend_from_slice(&(14u32).to_le_bytes()); // dlen
        sfo.extend_from_slice(&(val.len() as u32).to_le_bytes()); // dmax
        sfo.extend_from_slice(&0u32.to_le_bytes()); // data_off
        sfo.extend_from_slice(key);
        sfo.extend_from_slice(val);
        let sfo_path = root.join("PARAM.SFO");
        fs::write(&sfo_path, &sfo).unwrap();
        assert_eq!(rpcs3::parse_param_sfo(&sfo_path).get("TITLE").map(String::as_str), Some("Demon's Souls"));

        let res = rpcs3::sync_rpcs3_game_saves_to_vault(
            &rpcs3_dir,
            &vault,
            "owner",
            "ps3-blus30443",
            "BLUS30443",
            "host-a",
            true,
        )
        .unwrap();
        assert_eq!(res["save_folders"].as_array().unwrap().len(), 2);
        assert_eq!(
            fs::read(profiles::vault_save_dir(&vault, "owner", "ps3-blus30443").join("BLUS30443DEMONSS005/USER.DAT")).unwrap(),
            b"demons-souls-slot1"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rpcs3_profile_provisioning_allocates_uid_and_copies_exdata() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_rpcs3_prof_{nanos}"));
        let rpcs3_dir = root.join("rpcs3");
        let vault = root.join("vault");
        let ex0 = rpcs3_dir.join("dev_hdd0/home/00000001/exdata");
        fs::create_dir_all(&ex0).unwrap();
        fs::write(rpcs3_dir.join("dev_hdd0/home/00000001/localusername"), b"Jasper").unwrap();
        fs::write(ex0.join("UP0001-TEST00001.rap"), b"rap-license-123").unwrap();

        let b = rpcs3::provision_rpcs3_user(&rpcs3_dir, &vault, "friend-alex", "Alex", Some("Alex_RPCN")).unwrap();
        assert_eq!(b.rpcs3_user_id, "00000002");
        assert_eq!(b.rpcn_npid.as_deref(), Some("Alex_RPCN"));
        assert_eq!(
            fs::read_to_string(rpcs3_dir.join("dev_hdd0/home/00000002/localusername")).unwrap(),
            "Alex"
        );
        assert!(rpcs3_dir.join("dev_hdd0/home/00000002/exdata/UP0001-TEST00001.rap").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recomp_pair_detection_and_direct_payload_port_strips_ps3_metadata() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_recomp_{nanos}"));
        let vault = root.join("vault");
        let ps3_save = profiles::vault_save_dir(&vault, "owner", "ps3-blus30443").join("BLUS30443DEMONSS005");
        fs::create_dir_all(&ps3_save).unwrap();
        fs::write(ps3_save.join("PARAM.SFO"), b"sfo-meta").unwrap();
        fs::write(ps3_save.join("PARAM.PFD"), b"pfd-meta").unwrap();
        fs::write(ps3_save.join("ICON0.PNG"), b"icon-meta").unwrap();
        fs::write(ps3_save.join("1.DAT"), b"real-hero-save").unwrap();

        let src_game = GameEntry {
            id: "ps3-blus30443".into(),
            title: "Demon's Souls".into(),
            platform: "PlayStation 3".into(),
            runtime_kind: RuntimeKind::ConsoleEmulated,
            emulator_hint: Some(catalog::EmulatorHint {
                emulator_name: "RPCS3".into(),
                emulator_id: "rpcs3".into(),
                title_id: Some("BLUS30443".into()),
                save_folders: vec!["BLUS30443DEMONSS005".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        let dst_game = GameEntry {
            id: "dir-demons-souls-recomp".into(),
            title: "Demon's Souls Recompiled".into(),
            platform: "Windows".into(),
            source: "SSD Root (pc)".into(),
            runtime_kind: RuntimeKind::WindowsNativeProton,
            ..Default::default()
        };
        let mut cat = CatalogData::default();
        cat.games.insert(src_game.id.clone(), src_game.clone());
        cat.games.insert(dst_game.id.clone(), dst_game.clone());

        let pairs = rpcs3::detect_recomp_pairs(&cat);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0]["target_game_id"], "dir-demons-souls-recomp");

        let port_dest = root.join("recomp_saves");
        let res = rpcs3::port_save_to_recomp(
            &vault,
            None,
            &src_game,
            &dst_game,
            "owner",
            "direct_payload",
            Some(&port_dest),
            "host-a",
        )
        .unwrap();
        assert_eq!(res["receipt"]["files_ported"], 1);
        assert_eq!(res["receipt"]["metadata_files_stripped"], 3);
        assert_eq!(fs::read(port_dest.join("1.DAT")).unwrap(), b"real-hero-save");
        assert!(!port_dest.join("PARAM.SFO").exists());
        assert!(vault.join("profiles/owner/dir-demons-souls-recomp/recomp_port_receipt.json").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rpcs3_save_sync_mirrors_to_seated_profiles_and_isolates_solo() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_rpcs3_mirror_{nanos}"));
        let rpcs3_dir = root.join("rpcs3");
        let vault = root.join("vault");
        let save_dir = rpcs3_dir.join("dev_hdd0/home/00000001/savedata/BLUS30443DEMONSS005");
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(rpcs3::rpcs3_exe_path(&rpcs3_dir), b"fake-rpcs3").unwrap();
        fs::write(rpcs3_dir.join("dev_hdd0/home/00000001/localusername"), b"Owner").unwrap();
        fs::write(save_dir.join("USER.DAT"), b"solo-progress-v1").unwrap();

        let m = make_host_module(&vault);
        {
            let mut lc = m.cfg.write();
            lc.rpcs3_root = rpcs3_dir.to_string_lossy().to_string();
        }
        m.catalog.write().games.insert(
            "ps3-blus30443".into(),
            GameEntry {
                id: "ps3-blus30443".into(),
                title: "Demon's Souls".into(),
                platform: "PlayStation 3".into(),
                source: "RPCS3".into(),
                runtime_kind: RuntimeKind::ConsoleEmulated,
                coop_save_mode: catalog::CoopSaveMode::SharedMirror,
                emulator_hint: Some(catalog::EmulatorHint {
                    emulator_name: "RPCS3".into(),
                    emulator_id: "rpcs3".into(),
                    title_id: Some("BLUS30443".into()),
                    save_folders: vec!["BLUS30443DEMONSS005".into()],
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        m.handle_rpc("library.profile_create", json!({ "id": "friend_a", "display_name": "Friend A" })).unwrap();
        m.handle_rpc("library.profile_create", json!({ "id": "friend_b", "display_name": "Friend B" })).unwrap();

        // Solo: only owner seated -> zero mirroring to friend_a / friend_b.
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 1, "profile_id": "owner" })).unwrap();
        let solo = m
            .handle_rpc(
                "library.rpcs3_save_sync",
                json!({ "game_id": "ps3-blus30443", "profile_id": "owner", "direction": "to_vault" }),
            )
            .unwrap();
        assert_eq!(solo["coop_save_mode"], "shared_mirror");
        assert_eq!(solo["mirrored_count"], 0);
        assert_eq!(profiles::read_manifest(&vault, "owner", "ps3-blus30443").unwrap().revision_seq, 1);
        assert!(profiles::read_manifest(&vault, "friend_a", "ps3-blus30443").is_none());
        assert!(profiles::read_manifest(&vault, "friend_b", "ps3-blus30443").is_none());

        // Couch co-op: owner (P1) + friend_a (P2) seated -> mirrors to friend_a only; friend_b stays untouched.
        m.handle_rpc("library.seat_sign_in", json!({ "seat": 2, "profile_id": "friend_a" })).unwrap();
        fs::write(save_dir.join("USER.DAT"), b"couch-coop-progress-v2-longer").unwrap();
        let coop = m
            .handle_rpc(
                "library.rpcs3_save_sync",
                json!({ "game_id": "ps3-blus30443", "profile_id": "owner", "direction": "to_vault" }),
            )
            .unwrap();
        assert_eq!(coop["coop_save_mode"], "shared_mirror");
        assert_eq!(coop["mirrored_count"], 1);
        let p1_man = profiles::read_manifest(&vault, "owner", "ps3-blus30443").unwrap();
        let p2_man = profiles::read_manifest(&vault, "friend_a", "ps3-blus30443").unwrap();
        assert_eq!(p1_man.content_blake3, p2_man.content_blake3);
        assert_eq!(
            fs::read(profiles::vault_save_dir(&vault, "friend_a", "ps3-blus30443").join("BLUS30443DEMONSS005/USER.DAT")).unwrap(),
            b"couch-coop-progress-v2-longer"
        );
        assert!(profiles::read_manifest(&vault, "friend_b", "ps3-blus30443").is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn primer_normalizes_slashes_maps_sandbox_and_preserves_session_on_error() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_primer_fix_{nanos}"));
        let vault = root.join("vault");
        let sb = vault.join("sandbox/demo-game_1");
        let save_dir = sb.join("AppData/Local/DemoGame/Saves");
        fs::create_dir_all(&save_dir).unwrap();
        let before = BTreeMap::new();
        fs::write(save_dir.join("slot1.sav"), b"demo-save-payload").unwrap();
        let mut after = BTreeMap::new();
        after.insert(save_dir.join("slot1.sav"), (17, 2));

        let cands = primer::diff_snapshots_with_sandbox(&before, &after, None, Some(&sb));
        assert_eq!(cands.len(), 1);
        let cand = &cands[0];
        assert!(cand.path.contains('/') && !cand.path.contains('\\'));
        assert_eq!(cand.portable_template, "{LOCALAPPDATA}/DemoGame/Saves");

        let m = make_host_module(&vault);
        m.catalog.write().games.insert(
            "demo-game".into(),
            GameEntry {
                id: "demo-game".into(),
                title: "Demo Game".into(),
                platform: "Windows".into(),
                runtime_kind: RuntimeKind::WindowsNativeProton,
                ..Default::default()
            },
        );
        m.priming_sessions.lock().insert(
            "demo-game".into(),
            PrimingSession {
                game_id: "demo-game".into(),
                mode: PrimingMode::EnvSandbox,
                sandbox_dir: Some(sb.clone()),
                game_dir: None,
                watch_roots: vec![sb.clone()],
                before,
                child: None,
                pid: None,
                started_at_utc: "2027-01-01T00:00:00Z".into(),
                stashed_save: None,
                expected_save_dir: None,
            },
        );

        let bad = m.handle_rpc(
            "library.prime_finish",
            json!({ "game_id": "demo-game", "selected_save_path": "C:BadPathNoSlashes", "force_capture": true }),
        );
        assert!(bad.is_err());
        assert!(m.priming_sessions.lock().contains_key("demo-game"));

        let ok = m
            .handle_rpc(
                "library.prime_finish",
                json!({ "game_id": "demo-game", "selected_save_path": cand.path, "force_capture": true }),
            )
            .unwrap();
        assert_eq!(ok["ok"], true);
        let cat = m.catalog.read();
        let g = &cat.games["demo-game"];
        assert!(g.checklist.primed);
        assert_eq!(
            g.save_spec.as_ref().unwrap().canonical_template,
            "{LOCALAPPDATA}/DemoGame/Saves"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn primer_clean_room_stashes_existing_save_captures_fresh_baseline_and_restores_real_save() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_primer_clean_{nanos}"));
        let vault = root.join("vault");
        let real_save_dir = root.join("PublicDocs/Steam/RUNE/12345");
        fs::create_dir_all(&real_save_dir).unwrap();
        fs::write(real_save_dir.join("real_progress.sav"), b"100-hours-veteran-save").unwrap();

        let rec = primer::stash_existing_save_dir(&vault, "demo-clean", &real_save_dir).unwrap();
        assert!(!real_save_dir.exists());
        assert!(rec.stashed_path.is_dir());

        // Simulated game boots clean, sees no old save, creates a fresh start save.
        fs::create_dir_all(&real_save_dir).unwrap();
        fs::write(real_save_dir.join("fresh_start.sav"), b"brand-new-game").unwrap();

        let m = make_host_module(&vault);
        m.catalog.write().games.insert(
            "demo-clean".into(),
            GameEntry {
                id: "demo-clean".into(),
                title: "Demo Clean".into(),
                platform: "Windows".into(),
                runtime_kind: RuntimeKind::WindowsNativeProton,
                ..Default::default()
            },
        );
        m.priming_sessions.lock().insert(
            "demo-clean".into(),
            PrimingSession {
                game_id: "demo-clean".into(),
                mode: PrimingMode::CleanRoom,
                sandbox_dir: None,
                game_dir: None,
                watch_roots: vec![root.join("PublicDocs")],
                before: BTreeMap::new(),
                child: None,
                pid: None,
                started_at_utc: "2027-01-01T00:00:00Z".into(),
                stashed_save: Some(rec),
                expected_save_dir: Some(real_save_dir.clone()),
            },
        );

        let res = m
            .handle_rpc(
                "library.prime_finish",
                json!({ "game_id": "demo-clean", "force_capture": true, "relearn": true }),
            )
            .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["restored_real_save"], true);
        // Real veteran save is restored and temporary fresh save is replaced.
        assert_eq!(
            fs::read(real_save_dir.join("real_progress.sav")).unwrap(),
            b"100-hours-veteran-save"
        );
        assert!(!real_save_dir.join("fresh_start.sav").exists());
        // Baseline archive contains ONLY the fresh start save.
        let bkp_path = PathBuf::from(res["baseline"]["bkp_archive_path"].as_str().unwrap());
        let hdr = bundle::verify_bundle(&bkp_path, None).unwrap();
        assert_eq!(hdr.files.len(), 1);
        assert_eq!(hdr.files[0].rel_path, "fresh_start.sav");

        // Crash recovery test: orphan stash restores cleanly.
        let orphan_rec = primer::stash_existing_save_dir(&vault, "demo-clean", &real_save_dir).unwrap();
        assert!(!real_save_dir.exists());
        assert_eq!(primer::recover_orphaned_stashes(&vault), 1);
        assert!(real_save_dir.join("real_progress.sav").is_file());
        assert!(!orphan_rec.stashed_path.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
