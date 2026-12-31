//! Lightweight client-only `assets` (backup vault mirror) and `library` (save-sync client)
//! modules driven strictly by `hrpc.toml`. Zero background threads and zero host-catalog exposure.

use hrpc_core::{HrpcConfig, HrpcModule};
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct VaultEntry {
    pub id: String,
    pub path: String,
    pub access: String,
    pub delete_mode: String,
    pub tombstone_ttl_days: u64,
}

pub struct AssetsClientModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
    vaults: Vec<VaultEntry>,
}

impl AssetsClientModule {
    pub fn from_config(cfg: &HrpcConfig) -> Arc<Self> {
        let mut vaults = Vec::new();
        if let Some(arr) = cfg
            .module_table("assets")
            .and_then(|t| t.get("vaults"))
            .and_then(|v| v.as_array())
        {
            for item in arr {
                if let Some(tbl) = item.as_table() {
                    let id = tbl
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("vault")
                        .to_string();
                    let path = tbl
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let access = tbl
                        .get("access")
                        .and_then(|v| v.as_str())
                        .unwrap_or("read_write")
                        .to_string();
                    let delete_mode = tbl
                        .get("delete_mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("trash")
                        .to_string();
                    let tombstone_ttl_days = tbl
                        .get("tombstone_ttl_days")
                        .and_then(|v| v.as_integer())
                        .and_then(|n| u64::try_from(n).ok())
                        .unwrap_or(30);
                    vaults.push(VaultEntry {
                        id,
                        path,
                        access,
                        delete_mode,
                        tombstone_ttl_days,
                    });
                }
            }
        }
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            vaults,
        })
    }

    fn vaults_json(&self) -> Value {
        Value::Array(
            self.vaults
                .iter()
                .map(|v| {
                    json!({
                        "id": v.id,
                        "path": v.path,
                        "access": v.access,
                        "delete_mode": v.delete_mode,
                        "tombstone_ttl_days": v.tombstone_ttl_days,
                    })
                })
                .collect(),
        )
    }
}

impl HrpcModule for AssetsClientModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "assets".into(),
            name: "Backup Vault Mirror".into(),
            category: "Storage / Sync".into(),
            version: "0.1.0".into(),
            description: "Client-side backup vault mirror configuration (zero idle threads).".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["vault_mirror".into(), "synced_vaults".into()]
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

    fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
        match method {
            "assets.status" => Ok(json!({
                "mode": "vault_mirror",
                "vault_count": self.vaults.len(),
                "vaults": self.vaults_json(),
            })),
            "assets.vaults" => Ok(json!({ "vaults": self.vaults_json() })),
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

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
}

impl LibraryInvariants {
    pub fn from_config(cfg: &HrpcConfig) -> Self {
        let lib = cfg.module_table("library");
        let save_sync = lib
            .and_then(|t| t.get("save_sync"))
            .and_then(|v| v.as_table());
        let emu = lib
            .and_then(|t| t.get("emulators"))
            .and_then(|v| v.as_table());

        let raw_role = lib
            .and_then(|t| t.get("role"))
            .and_then(|v| v.as_str())
            .unwrap_or("client")
            .to_ascii_lowercase();
        // Safety invariant: library_host is permitted ONLY when role == "host".
        let requested_host = lib
            .and_then(|t| t.get("library_host"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let library_host = requested_host && raw_role == "host";
        let role = if library_host {
            "host".to_string()
        } else {
            "client".to_string()
        };

        let get_bool = |tbl: Option<&toml::map::Map<String, toml::Value>>, k: &str, def: bool| {
            tbl.and_then(|t| t.get(k))
                .and_then(|v| v.as_bool())
                .unwrap_or(def)
        };
        let get_u64 = |tbl: Option<&toml::map::Map<String, toml::Value>>, k: &str, def: u64| {
            tbl.and_then(|t| t.get(k))
                .and_then(|v| v.as_integer())
                .and_then(|n| u64::try_from(n).ok())
                .unwrap_or(def)
        };

        Self {
            role,
            library_host,
            host_peer: lib
                .and_then(|t| t.get("host_peer"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            default_profile: lib
                .and_then(|t| t.get("default_profile"))
                .and_then(|v| v.as_str())
                .unwrap_or("owner")
                .to_string(),
            skip_verified_steam_cloud: get_bool(lib, "skip_verified_steam_cloud", true),
            corruption_guard: get_bool(save_sync, "corruption_guard", true),
            min_sync_peers: get_u64(save_sync, "min_sync_peers", 2).max(2),
            require_quorum_agreement: get_bool(save_sync, "require_quorum_agreement", true),
            progress_guard: get_bool(save_sync, "progress_guard", true),
            first_boot_monitor: get_bool(save_sync, "first_boot_monitor", true),
            first_boot_bkp_archive: get_bool(save_sync, "first_boot_bkp_archive", true),
            quarantine_on_regression: get_bool(save_sync, "quarantine_on_regression", true),
            auto_redirect_new_saves: get_bool(save_sync, "auto_redirect_new_saves", true),
            redirect_mode: save_sync
                .and_then(|t| t.get("redirect_mode"))
                .and_then(|v| v.as_str())
                .unwrap_or("auto")
                .to_string(),
            host_config_isolation: get_bool(save_sync, "host_config_isolation", true),
            exclude_shader_caches: get_bool(save_sync, "exclude_shader_caches", true),
            sync_savestates: get_bool(emu, "sync_savestates", false),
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

pub struct LibraryClientModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
    inv: LibraryInvariants,
}

impl LibraryClientModule {
    pub fn from_config(cfg: &HrpcConfig) -> Arc<Self> {
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            inv: LibraryInvariants::from_config(cfg),
        })
    }
}

impl HrpcModule for LibraryClientModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "library".into(),
            name: "Save-Sync Client".into(),
            category: "Library / Saves".into(),
            version: "0.1.0".into(),
            description: "Client-only save-sync peer enforcing quorum, first-boot, sandbox, and config-isolation invariants (never hosts game catalogs).".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        if self.inv.library_host {
            vec!["library_host".into(), "save_sync_client".into()]
        } else {
            vec![
                "library_client".into(),
                "save_sync_client".into(),
                "quorum_guard".into(),
                "first_boot_guard".into(),
            ]
        }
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

    fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
        match method {
            "library.status" | "library.invariants" => Ok(self.inv.to_json()),
            "library.create_invite" | "library.host_catalog" | "library.expose_catalog" => {
                if !self.inv.library_host {
                    Err("forbidden: library_host is false (client-only save-sync peer)".into())
                } else {
                    Err("host catalog endpoint not implemented in client-only stub".into())
                }
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_client_enforces_invariants_and_blocks_host_rpcs() {
        let raw = r#"
[modules.library]
enabled = true
role = "client"
library_host = true
host_peer = "pc-9800x3d-5070"

[modules.library.save_sync]
min_sync_peers = 1
require_quorum_agreement = true
progress_guard = true
first_boot_monitor = true
first_boot_bkp_archive = true
auto_redirect_new_saves = true
host_config_isolation = true
exclude_shader_caches = true

[modules.library.emulators]
sync_savestates = false
"#;
        let cfg = HrpcConfig::from_toml_str(raw).unwrap();
        let m = LibraryClientModule::from_config(&cfg);
        m.start(SlotRole::Active).unwrap();

        let status = m.handle_rpc("library.status", json!({})).unwrap();
        assert_eq!(status["role"], "client");
        assert_eq!(status["library_host"], false);
        assert_eq!(status["min_sync_peers"], 2);
        assert_eq!(status["host_config_isolation"], true);
        assert_eq!(status["exclude_shader_caches"], true);
        assert_eq!(status["linux_sandbox_check_required"], true);
        assert_eq!(status["sandbox_fallback_mode"], "copy_only");

        let denied = m.handle_rpc("library.create_invite", json!({}));
        assert!(denied.is_err());
        assert!(m.handle_rpc("library.host_catalog", json!({})).is_err());
    }
}
