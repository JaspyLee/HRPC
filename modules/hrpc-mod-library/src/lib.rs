//! Client-only save-sync invariants, encrypted BLAKE3 save-relay spool, and quorum witness.

pub mod spool;

use hrpc_core::{HrpcConfig, HrpcModule};
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use serde_json::{json, Value};
use spool::{GetDeltaRequest, PutDeltaRequest, QuorumAttestRequest, SaveRelaySpool, SpoolConfig};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
        let get_f64 = |tbl: Option<&toml::map::Map<String, toml::Value>>, k: &str, def: f64| {
            tbl.and_then(|t| t.get(k))
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
                .unwrap_or(def)
        };

        let spool_dir = save_sync
            .and_then(|t| t.get("spool_dir"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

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
            save_relay_spool: get_bool(save_sync, "save_relay_spool", false),
            spool_dir,
            max_spool_gb: get_u64(save_sync, "max_spool_gb", 20).max(1),
            min_free_disk_gb: get_u64(save_sync, "min_free_disk_gb", 15),
            max_entropy_drop_pct: get_f64(save_sync, "max_entropy_drop_pct", 25.0),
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
    inv: LibraryInvariants,
    spool: Option<SaveRelaySpool>,
}

impl LibraryModule {
    pub fn from_config(cfg: &HrpcConfig) -> Arc<Self> {
        let inv = LibraryInvariants::from_config(cfg);
        let spool = if inv.save_relay_spool {
            let root = inv
                .spool_dir
                .clone()
                .unwrap_or_else(|| hrpc_hal::data_dir().join("spool"));
            Some(SaveRelaySpool::new(SpoolConfig {
                root,
                max_spool_gb: inv.max_spool_gb,
                min_free_disk_gb: inv.min_free_disk_gb,
                min_sync_peers: inv.min_sync_peers,
                corruption_guard: inv.corruption_guard,
                progress_guard: inv.progress_guard,
                max_entropy_drop_pct: inv.max_entropy_drop_pct,
            }))
        } else {
            None
        };
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            inv,
            spool,
        })
    }

    fn require_spool(&self) -> Result<&SaveRelaySpool, String> {
        self.spool
            .as_ref()
            .ok_or_else(|| "save_relay_spool is disabled in [modules.library.save_sync]".into())
    }
}

impl HrpcModule for LibraryModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "library".into(),
            name: "Save-Sync & Relay Spool".into(),
            category: "Library / Saves".into(),
            version: "0.2.0".into(),
            description: "Client-only save-sync peer with encrypted BLAKE3 save-relay spool and quorum witness (never hosts game catalogs).".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        if self.inv.library_host {
            vec!["library_host".into(), "save_sync_client".into()]
        } else {
            let mut caps = vec![
                "library_client".into(),
                "save_sync_client".into(),
                "quorum_guard".into(),
                "first_boot_guard".into(),
            ];
            if let Some(ref s) = self.spool
                && s.is_available()
            {
                caps.push("save_relay_spool".into());
            }
            caps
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

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "library.status" | "library.invariants" => {
                let mut obj = self.inv.to_json();
                if let Some(ref s) = self.spool
                    && let Some(map) = obj.as_object_mut()
                {
                    map.insert("spool".into(), s.status_json());
                }
                Ok(obj)
            }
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
    use std::fs;

    fn spool_test_config(spool_dir: &std::path::Path, max_spool_gb: u64) -> HrpcConfig {
        let raw = format!(
            r#"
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

        // Tampered digest must be rejected.
        let bad_hash = "0".repeat(64);
        assert!(
            m.handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "elden-ring",
                    "peer_id": "rog-ally-x",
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
                    "peer_id": "rog-ally-x",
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

        // Corrupt the stored blob on disk and verify get_delta detects bit-rot.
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
                    "peer_id": "pc-9800x3d-5070",
                    "revision_seq": 1,
                    "ciphertext_blake3": h1,
                    "non_zero_entropy_bytes": 1000,
                    "payload_hex": p1.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                }),
            )
            .unwrap();
        assert_eq!(r1["status"], "Spooled");

        // Fresh first-boot save must be quarantined rather than overwriting rev 1.
        let p2 = b"fresh-new-game";
        let h2 = blake3::hash(p2).to_hex().to_string();
        let q1 = m
            .handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "pcsx2-gt4",
                    "peer_id": "rog-ally-x",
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

        // Missing/divergent parent_revision_hash must also be quarantined.
        let q2 = m
            .handle_rpc(
                "library.spool_put_delta",
                json!({
                    "profile_id": "owner",
                    "game_id": "pcsx2-gt4",
                    "peer_id": "rog-ally-x",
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
                    "peer_id": "rog-ally-x",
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
                    "peer_id": "mac-mini-m4",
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
                    "peer_id": "player-2",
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
                    "peer_id": "rog-ally-x",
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
                    "peer_id": "rog-ally-x",
                    "revision_seq": 1,
                    "ciphertext_blake3": ok_hash,
                    "payload_hex": "6f6b",
                }),
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&root);
    }
}
