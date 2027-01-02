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

#[cfg(feature = "library")]
#[allow(unused_imports)]
pub use hrpc_mod_library::LibraryModule as LibraryClientModule;

#[cfg(all(test, feature = "library"))]
mod tests {
    use super::*;
    use hrpc_proto::SlotRole;

    #[test]
    fn library_client_enforces_invariants_and_blocks_host_rpcs() {
        let raw = r#"
[modules.library]
enabled = true
role = "client"
library_host = true
host_peer = "primary-gaming-pc"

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
