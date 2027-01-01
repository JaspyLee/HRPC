//! Generic, multi-platform configuration for the HRPC Game Library & Save-Sync module.

use hrpc_core::HrpcConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NodeLibraryRole {
    #[serde(alias = "host")]
    CatalogHost,
    BackupReplica,
    #[serde(alias = "client")]
    #[default]
    Member,
    Observer,
}

impl NodeLibraryRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CatalogHost => "catalog_host",
            Self::BackupReplica => "backup_replica",
            Self::Member => "member",
            Self::Observer => "observer",
        }
    }

    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "catalog_host" | "host" => Some(Self::CatalogHost),
            "backup_replica" | "backup" | "replica" => Some(Self::BackupReplica),
            "member" | "client" => Some(Self::Member),
            "observer" | "readonly" | "read_only" => Some(Self::Observer),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemberStoragePolicy {
    #[default]
    InstalledOnly,
    FullMirror,
    None,
}

impl MemberStoragePolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InstalledOnly => "installed_only",
            Self::FullMirror => "full_mirror",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameRootConfig {
    pub id: String,
    pub path: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub platform_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MetadataConfig {
    pub providers_order: Vec<String>,
    pub launchbox_local_enabled: bool,
    pub igdb_client_id: String,
    pub igdb_client_secret: String,
    pub steamgriddb_api_key: String,
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            providers_order: vec![
                "igdb".into(),
                "steamgriddb".into(),
                "steam_store".into(),
            ],
            launchbox_local_enabled: false,
            igdb_client_id: String::new(),
            igdb_client_secret: String::new(),
            steamgriddb_api_key: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    pub role: NodeLibraryRole,
    pub library_host: bool,
    pub catalog_host_peer: String,
    pub backup_targets: Vec<String>,
    pub member_storage_policy: MemberStoragePolicy,
    pub eligible_architectures: Vec<String>,
    pub allow_disparate_arch_transfer: bool,
    pub save_vault_dir: String,
    pub game_roots: Vec<GameRootConfig>,
    pub launchbox_root: String,
    pub launchbox_platforms: Vec<String>,
    #[serde(default)]
    pub rpcs3_root: String,
    pub watched_save_roots: Vec<String>,
    pub metadata: MetadataConfig,

    // Save-sync & safety invariants
    pub default_profile: String,
    pub skip_verified_steam_cloud: bool,
    pub corruption_guard: bool,
    pub min_sync_peers: u64,
    pub require_quorum_agreement: bool,
    pub progress_guard: bool,
    pub first_boot_monitor: bool,
    pub first_boot_observe_secs: u64,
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

impl Default for LibraryConfig {
    fn default() -> Self {
        let local_os = hrpc_hal::os_name();
        let local_arch = hrpc_hal::arch_name();
        let default_role = if is_arch_os_eligible(local_os, local_arch, &["x86_64".into()], false) {
            NodeLibraryRole::Member
        } else {
            NodeLibraryRole::Observer
        };
        let default_policy = match default_role {
            NodeLibraryRole::Observer => MemberStoragePolicy::None,
            _ => MemberStoragePolicy::InstalledOnly,
        };
        Self {
            role: default_role,
            library_host: false,
            catalog_host_peer: String::new(),
            backup_targets: Vec::new(),
            member_storage_policy: default_policy,
            eligible_architectures: vec!["x86_64".into()],
            allow_disparate_arch_transfer: false,
            save_vault_dir: hrpc_hal::data_dir()
                .join("library_vault")
                .to_string_lossy()
                .to_string(),
            game_roots: Vec::new(),
            launchbox_root: String::new(),
            launchbox_platforms: vec!["Windows".into()],
            rpcs3_root: String::new(),
            watched_save_roots: Vec::new(),
            metadata: MetadataConfig::default(),
            default_profile: "owner".into(),
            skip_verified_steam_cloud: true,
            corruption_guard: true,
            min_sync_peers: 2,
            require_quorum_agreement: true,
            progress_guard: true,
            first_boot_monitor: true,
            first_boot_observe_secs: 120,
            first_boot_bkp_archive: true,
            quarantine_on_regression: true,
            auto_redirect_new_saves: true,
            redirect_mode: "auto".into(),
            host_config_isolation: true,
            exclude_shader_caches: true,
            sync_savestates: false,
            save_relay_spool: false,
            spool_dir: None,
            max_spool_gb: 20,
            min_free_disk_gb: 15,
            max_entropy_drop_pct: 25.0,
        }
    }
}

pub fn is_arch_os_eligible(
    os: &str,
    arch: &str,
    eligible_arches: &[String],
    allow_disparate: bool,
) -> bool {
    if allow_disparate {
        return true;
    }
    let os_ok = matches!(os.trim().to_ascii_lowercase().as_str(), "windows" | "linux");
    let arch_norm = arch.trim().to_ascii_lowercase();
    let arch_ok = if eligible_arches.is_empty() {
        arch_norm == "x86_64" || arch_norm == "amd64"
    } else {
        eligible_arches
            .iter()
            .any(|a| a.trim().eq_ignore_ascii_case(&arch_norm))
    };
    os_ok && arch_ok
}

impl LibraryConfig {
    pub fn runtime_path() -> PathBuf {
        hrpc_hal::config_dir().join("library_config.json")
    }

    pub fn vault_path(&self) -> PathBuf {
        let trimmed = self.save_vault_dir.trim();
        if trimmed.is_empty() {
            hrpc_hal::data_dir().join("library_vault")
        } else {
            PathBuf::from(trimmed)
        }
    }

    pub fn is_data_transfer_eligible(&self, os: &str, arch: &str) -> bool {
        is_arch_os_eligible(
            os,
            arch,
            &self.eligible_architectures,
            self.allow_disparate_arch_transfer,
        )
    }

    pub fn is_local_data_transfer_eligible(&self) -> bool {
        self.is_data_transfer_eligible(hrpc_hal::os_name(), hrpc_hal::arch_name())
    }

    pub fn effective_legacy_role(&self) -> &'static str {
        if self.library_host && self.role == NodeLibraryRole::CatalogHost {
            "host"
        } else {
            "client"
        }
    }

    /// Strictly isolated parser for tests and `hrpc.toml`-only initialization.
    /// Never reads `library_config.json` from the live host config directory.
    pub fn from_hrpc_config(cfg: &HrpcConfig) -> Self {
        let mut out = Self::default();
        out.apply_hrpc_toml_overrides(cfg);
        out
    }

    /// Runtime loader used by `hrpcd`: loads `library_config.json` if present,
    /// then enforces any explicit `[modules.library]` safety locks from `hrpc.toml`.
    pub fn load_runtime(cfg: &HrpcConfig) -> Self {
        let mut out = Self::default();
        let path = Self::runtime_path();
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<LibraryConfig>(&raw)
        {
            out = parsed;
        }
        out.apply_hrpc_toml_overrides(cfg);
        out.normalize();
        out
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create config dir {}: {e}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize library_config: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path)
            .map_err(|e| format!("commit {}: {e}", path.display()))?;
        Ok(())
    }

    pub fn normalize(&mut self) {
        self.min_sync_peers = self.min_sync_peers.max(2);
        self.max_spool_gb = self.max_spool_gb.max(1);
        if self.default_profile.trim().is_empty() {
            self.default_profile = "owner".into();
        }
        if self.redirect_mode.trim().is_empty() {
            self.redirect_mode = "auto".into();
        }
        if self.eligible_architectures.is_empty() {
            self.eligible_architectures = vec!["x86_64".into()];
        }
        if self.launchbox_platforms.is_empty() {
            self.launchbox_platforms = vec!["Windows".into()];
        }
        // Only CatalogHost may have library_host = true.
        if self.role != NodeLibraryRole::CatalogHost {
            self.library_host = false;
        }
        // Disparate architectures cannot act as CatalogHost, BackupReplica, or Member for data transfer.
        if !self.is_local_data_transfer_eligible() {
            self.library_host = false;
            self.role = NodeLibraryRole::Observer;
            self.member_storage_policy = MemberStoragePolicy::None;
        }
        if self.role == NodeLibraryRole::BackupReplica
            && self.member_storage_policy == MemberStoragePolicy::None
        {
            self.member_storage_policy = MemberStoragePolicy::FullMirror;
        }
        if self.role == NodeLibraryRole::CatalogHost {
            self.library_host = true;
            self.member_storage_policy = MemberStoragePolicy::FullMirror;
        }
    }

    fn apply_hrpc_toml_overrides(&mut self, cfg: &HrpcConfig) {
        let Some(lib) = cfg.module_table("library") else {
            self.normalize();
            return;
        };
        let save_sync = lib.get("save_sync").and_then(|v| v.as_table());
        let emu = lib.get("emulators").and_then(|v| v.as_table());

        let get_bool = |tbl: Option<&toml::map::Map<String, toml::Value>>, k: &str| {
            tbl.and_then(|t| t.get(k)).and_then(|v| v.as_bool())
        };
        let get_u64 = |tbl: Option<&toml::map::Map<String, toml::Value>>, k: &str| {
            tbl.and_then(|t| t.get(k))
                .and_then(|v| v.as_integer())
                .and_then(|n| u64::try_from(n).ok())
        };
        let get_f64 = |tbl: Option<&toml::map::Map<String, toml::Value>>, k: &str| {
            tbl.and_then(|t| t.get(k))
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
        };

        if let Some(raw_role) = lib.get("role").and_then(|v| v.as_str()) {
            let requested_host = get_bool(Some(lib), "library_host").unwrap_or(false);
            if let Some(parsed_role) = NodeLibraryRole::from_str_lossy(raw_role) {
                if parsed_role == NodeLibraryRole::CatalogHost && requested_host {
                    self.role = NodeLibraryRole::CatalogHost;
                    self.library_host = true;
                } else {
                    self.role = if parsed_role == NodeLibraryRole::CatalogHost {
                        NodeLibraryRole::Member
                    } else {
                        parsed_role
                    };
                    self.library_host = false;
                }
            }
        } else if let Some(false) = get_bool(Some(lib), "library_host") {
            self.library_host = false;
            if self.role == NodeLibraryRole::CatalogHost {
                self.role = NodeLibraryRole::Member;
            }
        }

        if let Some(hp) = lib.get("host_peer").and_then(|v| v.as_str())
            && !hp.trim().is_empty()
        {
            self.catalog_host_peer = hp.trim().to_string();
        }
        if let Some(dp) = lib.get("default_profile").and_then(|v| v.as_str())
            && !dp.trim().is_empty()
        {
            self.default_profile = dp.trim().to_string();
        }
        if let Some(v) = lib.get("save_vault_dir").and_then(|v| v.as_str())
            && !v.trim().is_empty()
        {
            self.save_vault_dir = v.trim().to_string();
        }
        if let Some(b) = get_bool(Some(lib), "skip_verified_steam_cloud") {
            self.skip_verified_steam_cloud = b;
        }
        if let Some(b) = get_bool(save_sync, "corruption_guard") {
            self.corruption_guard = b;
        }
        if let Some(n) = get_u64(save_sync, "min_sync_peers") {
            self.min_sync_peers = n.max(2);
        }
        if let Some(b) = get_bool(save_sync, "require_quorum_agreement") {
            self.require_quorum_agreement = b;
        }
        if let Some(b) = get_bool(save_sync, "progress_guard") {
            self.progress_guard = b;
        }
        if let Some(b) = get_bool(save_sync, "first_boot_monitor") {
            self.first_boot_monitor = b;
        }
        if let Some(n) = get_u64(save_sync, "first_boot_observe_secs") {
            self.first_boot_observe_secs = n.max(10);
        }
        if let Some(b) = get_bool(save_sync, "first_boot_bkp_archive") {
            self.first_boot_bkp_archive = b;
        }
        if let Some(b) = get_bool(save_sync, "quarantine_on_regression") {
            self.quarantine_on_regression = b;
        }
        if let Some(b) = get_bool(save_sync, "auto_redirect_new_saves") {
            self.auto_redirect_new_saves = b;
        }
        if let Some(m) = save_sync
            .and_then(|t| t.get("redirect_mode"))
            .and_then(|v| v.as_str())
            && !m.trim().is_empty()
        {
            self.redirect_mode = m.trim().to_string();
        }
        if let Some(b) = get_bool(save_sync, "host_config_isolation") {
            self.host_config_isolation = b;
        }
        if let Some(b) = get_bool(save_sync, "exclude_shader_caches") {
            self.exclude_shader_caches = b;
        }
        if let Some(b) = get_bool(emu, "sync_savestates") {
            self.sync_savestates = b;
        }
        if let Some(b) = get_bool(save_sync, "save_relay_spool") {
            self.save_relay_spool = b;
        }
        if let Some(sd) = save_sync
            .and_then(|t| t.get("spool_dir"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.spool_dir = Some(PathBuf::from(sd));
        }
        if let Some(n) = get_u64(save_sync, "max_spool_gb") {
            self.max_spool_gb = n.max(1);
        }
        if let Some(n) = get_u64(save_sync, "min_free_disk_gb") {
            self.min_free_disk_gb = n;
        }
        if let Some(f) = get_f64(save_sync, "max_entropy_drop_pct") {
            self.max_entropy_drop_pct = f;
        }
        self.normalize();
    }

    /// Redacted JSON view safe for UI display and RPC responses (never exposes API secrets).
    pub fn to_redacted_json(&self) -> Value {
        json!({
            "role": self.effective_legacy_role(),
            "sync_role": self.role.as_str(),
            "library_host": self.library_host,
            "host_peer": self.catalog_host_peer,
            "catalog_host_peer": self.catalog_host_peer,
            "backup_targets": self.backup_targets,
            "member_storage_policy": self.member_storage_policy.as_str(),
            "eligible_architectures": self.eligible_architectures,
            "allow_disparate_arch_transfer": self.allow_disparate_arch_transfer,
            "local_os": hrpc_hal::os_name(),
            "local_arch": hrpc_hal::arch_name(),
            "data_transfer_eligible": self.is_local_data_transfer_eligible(),
            "save_vault_dir": self.vault_path(),
            "game_roots": self.game_roots,
            "launchbox_root": self.launchbox_root,
            "launchbox_platforms": self.launchbox_platforms,
            "rpcs3_root": self.rpcs3_root,
            "watched_save_roots": self.watched_save_roots,
            "metadata": {
                "providers_order": self.metadata.providers_order,
                "launchbox_local_enabled": self.metadata.launchbox_local_enabled,
                "igdb_configured": !self.metadata.igdb_client_id.trim().is_empty()
                    && !self.metadata.igdb_client_secret.trim().is_empty(),
                "igdb_client_id": self.metadata.igdb_client_id,
                "steamgriddb_configured": !self.metadata.steamgriddb_api_key.trim().is_empty(),
            },
            "default_profile": self.default_profile,
            "skip_verified_steam_cloud": self.skip_verified_steam_cloud,
            "corruption_guard": self.corruption_guard,
            "min_sync_peers": self.min_sync_peers,
            "require_quorum_agreement": self.require_quorum_agreement,
            "progress_guard": self.progress_guard,
            "first_boot_monitor": self.first_boot_monitor,
            "first_boot_observe_secs": self.first_boot_observe_secs,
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
        })
    }
}
