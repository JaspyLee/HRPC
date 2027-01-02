//! Dedicated HRPC Module Management Service.
//!
//! Fetches the canonical module catalog from GitHub (`JaspyLee/HRPC@main/modules_catalog.json`)
//! with an embedded offline fallback, scores OS/arch/hardware compatibility against this host,
//! persists user install/remove decisions in `installed_modules.json`, supports live
//! add/delete via `ModuleManager`, and broadcasts instant refresh pings to fleet peers.

use crate::{fleet_kb, sync_dedicated_drop_listener, DaemonState};
use hrpc_core::{HrpcConfig, HrpcModule};
use hrpc_proto::{HardwareSummary, ModuleStatus};
use std::sync::{Arc, Mutex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const EMBEDDED_CATALOG_JSON: &str = include_str!("../../../modules_catalog.json");
const CATALOG_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogClass {
    pub id: String,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleDeepDive {
    pub what_it_does: String,
    pub under_the_hood: String,
    pub fleet_integration: String,
    pub resource_safety: String,
    #[serde(default)]
    pub key_rpcs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogModule {
    pub id: String,
    pub name: String,
    pub class: String,
    pub category: String,
    pub summary: String,
    pub deep_dive: ModuleDeepDive,
    #[serde(default)]
    pub os_support: Vec<String>,
    #[serde(default)]
    pub arch_support: Vec<String>,
    #[serde(default)]
    pub hardware_targets: Vec<String>,
    #[serde(default)]
    pub crate_name: String,
    #[serde(default)]
    pub cargo_feature: String,
    #[serde(default)]
    pub repo_path: String,
    #[serde(default)]
    pub exclusive_hardware: bool,
    #[serde(default)]
    pub core_recommended: bool,
    #[serde(default)]
    pub est_rss_mb: f32,
    #[serde(default)]
    pub web_surface: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub hero_image: String,
    #[serde(default)]
    pub github_hero_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleCatalogDoc {
    pub schema_version: u32,
    pub repo: String,
    pub branch: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub classes: Vec<CatalogClass>,
    pub modules: Vec<CatalogModule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledModulesProfile {
    #[serde(default)]
    pub installed: BTreeSet<String>,
    #[serde(default)]
    pub removed: BTreeSet<String>,
    #[serde(default = "default_repo")]
    pub github_repo: String,
    #[serde(default = "default_branch")]
    pub github_branch: String,
}

fn default_repo() -> String {
    "JaspyLee/HRPC".to_string()
}

fn default_branch() -> String {
    "main".to_string()
}

impl Default for InstalledModulesProfile {
    fn default() -> Self {
        Self {
            installed: BTreeSet::new(),
            removed: BTreeSet::new(),
            github_repo: default_repo(),
            github_branch: default_branch(),
        }
    }
}

impl InstalledModulesProfile {
    pub fn path() -> PathBuf {
        hrpc_hal::data_dir().join("installed_modules.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &std::path::Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| format!("serialize: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body).map_err(|e| format!("write: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("rename: {e}"))
    }
}

struct CachedCatalog {
    fetched_at: Instant,
    synced_epoch_s: u64,
    source: String,
    doc: ModuleCatalogDoc,
}

pub type AdvisorFactory =
    Option<Arc<dyn Fn(&str) -> Option<Arc<dyn HrpcModule>> + Send + Sync>>;

pub struct ModuleService {
    cfg: HrpcConfig,
    boot_handles: Mutex<BTreeMap<String, Arc<dyn HrpcModule>>>,
    profile: Mutex<InstalledModulesProfile>,
    catalog_cache: Mutex<Option<CachedCatalog>>,
    advisor_factory: AdvisorFactory,
}

fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn parse_embedded_catalog() -> Result<ModuleCatalogDoc, String> {
    serde_json::from_str::<ModuleCatalogDoc>(EMBEDDED_CATALOG_JSON)
        .map_err(|e| format!("embedded catalog parse error: {e}"))
}

pub fn is_compiled_in(id: &str) -> bool {
    match id {
        "power" | "compute" | "assets" => true,
        "ai" => cfg!(feature = "ai"),
        "lmrunner" => cfg!(feature = "lmrunner"),
        "library" => cfg!(feature = "library"),
        "energy" => cfg!(feature = "energy"),
        "lora_mesh" => cfg!(feature = "lora-mesh"),
        "wire" => cfg!(feature = "wire"),
        "update" => cfg!(feature = "update"),
        "asus_updates" | "nvidia_updates" | "lvfs_updates" | "bazzite_updates"
        | "macos_updates" => cfg!(feature = "oem-updates"),
        "mesh_clipboard" | "fleet_scenes" | "ambient_aura" | "power_orchestrator"
        | "ai_router" | "play_continuum" | "capture_studio" | "fleet_historian"
        | "fleet_doctor" | "voice_desk" => cfg!(feature = "ecosystem"),
        "telemetry" | "tuning" | "surfaces" | "peripherals" | "av" | "ops" | "ds_bt_mic"
        | "macos_ai" | "mac_gaming" => cfg!(feature = "desktop-hw"),
        "wake_broker" | "net_sentinel" | "ble_beacon" | "gpio_bridge" | "fleet_beacon" => {
            cfg!(feature = "rpi-ext")
        }
        _ => false,
    }
}

pub fn score_host_compatibility(
    entry: &CatalogModule,
    os: &str,
    arch: &str,
    hardware: &HardwareSummary,
    role_tags: &[String],
    has_factory: bool,
) -> (bool, bool, &'static str) {
    let os_low = os.trim().to_ascii_lowercase();
    let arch_low = arch.trim().to_ascii_lowercase();
    let os_ok = entry.os_support.is_empty()
        || entry
            .os_support
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&os_low));
    let arch_ok = entry.arch_support.is_empty()
        || entry
            .arch_support
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&arch_low));

    if !os_ok || !arch_ok {
        return (os_ok, arch_ok, "incompatible");
    }

    let board_low = hardware.board.to_ascii_lowercase();
    let cpu_low = hardware.cpu.to_ascii_lowercase();
    let tags_low: Vec<String> = role_tags.iter().map(|t| t.to_ascii_lowercase()).collect();
    let has_tag = |k: &str| tags_low.iter().any(|t| t == k || t.contains(k));

    let is_asus_rog = board_low.contains("asus")
        || board_low.contains("rog")
        || board_low.contains("flow")
        || board_low.contains("ally")
        || has_tag("rog")
        || has_tag("z13")
        || has_tag("ally");
    let is_handheld = os_low == "linux"
        && (has_tag("handheld") || board_low.contains("ally") || board_low.contains("rc7"));
    let is_apple_silicon = os_low == "macos" && arch_low == "aarch64";
    let is_rpi = os_low == "linux"
        && arch_low == "aarch64"
        && (board_low.contains("raspberry") || board_low.contains("headless") || has_tag("rpi"));
    let is_desktop_x3d = os_low == "windows"
        && (cpu_low.contains("x3d") || cpu_low.contains("9800") || cpu_low.contains("7800"));

    let is_nvidia = hardware
        .gpus
        .iter()
        .any(|g| g.to_ascii_uppercase().contains("NVIDIA"))
        || std::path::Path::new("/proc/driver/nvidia/version").exists();
    let is_bazzite = is_handheld
        || has_tag("bazzite")
        || std::path::Path::new("/run/ostree-booted").exists();
    let is_lvfs = os_low == "linux";

    let specific_match = entry.hardware_targets.iter().any(|t| match t.as_str() {
        "asus_rog" => is_asus_rog,
        "handheld" => is_handheld,
        "apple_silicon" => is_apple_silicon,
        "raspberry_pi" => is_rpi,
        "desktop_x3d" => is_desktop_x3d,
        "nvidia_gpu" => is_nvidia,
        "bazzite" => is_bazzite,
        "lvfs" => is_lvfs,
        _ => false,
    });

    let hw_match = if specific_match {
        "matched"
    } else if entry.hardware_targets.iter().any(|t| t == "generic") {
        "generic"
    } else if has_factory {
        "matched"
    } else {
        "unverified"
    };
    (os_ok, arch_ok, hw_match)
}

impl ModuleService {
    pub fn new(
        cfg: HrpcConfig,
        boot_handles: BTreeMap<String, Arc<dyn HrpcModule>>,
        profile: InstalledModulesProfile,
        advisor_factory: AdvisorFactory,
    ) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            boot_handles: Mutex::new(boot_handles),
            profile: Mutex::new(profile),
            catalog_cache: Mutex::new(None),
            advisor_factory,
        })
    }

    pub fn has_factory(&self, id: &str) -> bool {
        if self
            .boot_handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(id)
        {
            return true;
        }
        if matches!(id, "assets")
            || (cfg!(feature = "energy") && id == "energy")
            || (cfg!(feature = "lora-mesh") && id == "lora_mesh")
        {
            return true;
        }
        if cfg!(feature = "oem-updates")
            && matches!(
                id,
                "asus_updates" | "nvidia_updates" | "lvfs_updates" | "bazzite_updates" | "macos_updates"
            )
            && self.advisor_factory.is_some()
        {
            let os = hrpc_hal::os_name();
            return match id {
                "asus_updates" | "nvidia_updates" => {
                    os.eq_ignore_ascii_case("windows") || os.eq_ignore_ascii_case("linux")
                }
                "lvfs_updates" | "bazzite_updates" => os.eq_ignore_ascii_case("linux"),
                "macos_updates" => os.eq_ignore_ascii_case("macos"),
                _ => false,
            };
        }
        false
    }

    fn get_or_create(&self, id: &str) -> Option<Arc<dyn HrpcModule>> {
        if let Some(m) = self
            .boot_handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
        {
            return Some(Arc::clone(m));
        }
        let created: Option<Arc<dyn HrpcModule>> = match id {
            "assets" => Some(crate::client_modules::AssetsClientModule::from_config(&self.cfg)),
            #[cfg(feature = "energy")]
            "energy" => Some(hrpc_mod_energy::EnergyModule::from_config(&self.cfg)),
            #[cfg(feature = "lora-mesh")]
            "lora_mesh" => Some(hrpc_mod_lora_mesh::LoraMeshModule::from_config(&self.cfg)),
            _ => self.advisor_factory.as_ref().and_then(|f| f(id)),
        };
        if let Some(ref m) = created {
            self.boot_handles
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.to_string(), Arc::clone(m));
        }
        created
    }

    pub fn load_catalog(&self, force_refresh: bool) -> (ModuleCatalogDoc, String, u64) {
        if !force_refresh {
            let guard = self.catalog_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard
                && cached.fetched_at.elapsed() < CATALOG_CACHE_TTL
            {
                return (
                    cached.doc.clone(),
                    cached.source.clone(),
                    cached.synced_epoch_s,
                );
            }
        }

        let (repo, branch) = {
            let p = self.profile.lock().unwrap_or_else(|e| e.into_inner());
            (p.github_repo.clone(), p.github_branch.clone())
        };
        let url = format!("https://raw.githubusercontent.com/{repo}/{branch}/modules_catalog.json");
        let fetched = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(8))
            .user_agent("HRPC/0.1")
            .build()
            .ok()
            .and_then(|c| c.get(&url).send().ok())
            .filter(|r| r.status().is_success())
            .and_then(|r| r.text().ok())
            .and_then(|txt| serde_json::from_str::<ModuleCatalogDoc>(&txt).ok());

        let (doc, source) = match fetched {
            Some(d) => (d, "github".to_string()),
            None => (
                parse_embedded_catalog().unwrap_or_else(|_| ModuleCatalogDoc {
                    schema_version: 1,
                    repo,
                    branch,
                    updated_at: String::new(),
                    classes: Vec::new(),
                    modules: Vec::new(),
                }),
                "embedded".to_string(),
            ),
        };
        let synced = epoch_now();
        *self.catalog_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedCatalog {
            fetched_at: Instant::now(),
            synced_epoch_s: synced,
            source: source.clone(),
            doc: doc.clone(),
        });
        (doc, source, synced)
    }

    pub fn catalog_for_host(&self, st: &DaemonState, force_refresh: bool) -> Value {
        let (doc, source, synced_epoch_s) = self.load_catalog(force_refresh);
        let live_map: BTreeMap<String, ModuleStatus> = st
            .modules
            .list_statuses()
            .into_iter()
            .map(|m| (m.id.clone(), m))
            .collect();
        let peers_snapshot = st.peers.read().clone();
        let os = hrpc_hal::os_name();
        let arch = hrpc_hal::arch_name();
        let (repo, branch) = {
            let p = self.profile.lock().unwrap_or_else(|e| e.into_inner());
            (p.github_repo.clone(), p.github_branch.clone())
        };

        let mut total_est_rss = 0.0f32;
        let mut installed_count = 0usize;
        let mut class_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut items = Vec::with_capacity(doc.modules.len());

        for entry in &doc.modules {
            *class_counts.entry(entry.class.clone()).or_insert(0) += 1;
            let live = live_map.get(&entry.id);
            let installed = live.is_some();
            if installed {
                installed_count += 1;
                if live.map(|m| m.enabled).unwrap_or(false) {
                    total_est_rss += entry.est_rss_mb;
                }
            }
            let compiled = is_compiled_in(&entry.id);
            let has_factory = self.has_factory(&entry.id);
            let (os_ok, arch_ok, hw_match) = score_host_compatibility(
                entry,
                os,
                arch,
                &st.hardware,
                &st.role_tags,
                has_factory,
            );
            let can_install_live = !installed && os_ok && arch_ok && compiled && has_factory;
            let install_note = if installed {
                None
            } else if !os_ok {
                Some(format!(
                    "Built for {} (this host is {os})",
                    entry.os_support.join(", ")
                ))
            } else if !arch_ok {
                Some(format!(
                    "Built for {} (this host is {arch})",
                    entry.arch_support.join(", ")
                ))
            } else if !compiled {
                Some(format!(
                    "Requires Cargo feature '{}' in this binary build",
                    entry.cargo_feature
                ))
            } else if !has_factory {
                Some("Hardware backend not detected on this host".to_string())
            } else {
                None
            };

            let mut fleet_nodes: Vec<String> = Vec::new();
            if live.map(|m| m.enabled).unwrap_or(false) {
                fleet_nodes.push(st.hostname.clone());
            }
            for peer in &peers_snapshot {
                if !peer.online {
                    continue;
                }
                if peer
                    .modules
                    .iter()
                    .any(|m| m.id == entry.id && m.enabled)
                    && !fleet_nodes.iter().any(|n| n.eq_ignore_ascii_case(&peer.name))
                {
                    fleet_nodes.push(peer.name.clone());
                }
            }

            let mut val = serde_json::to_value(entry).unwrap_or(Value::Null);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("installed".into(), json!(installed));
                obj.insert(
                    "enabled".into(),
                    json!(live.map(|m| m.enabled).unwrap_or(false)),
                );
                obj.insert(
                    "state".into(),
                    json!(live.map(|m| m.state.as_str()).unwrap_or("uninstalled")),
                );
                obj.insert(
                    "last_error".into(),
                    json!(live.and_then(|m| m.last_error.clone())),
                );
                obj.insert("compiled_in".into(), json!(compiled));
                obj.insert("os_compatible".into(), json!(os_ok));
                obj.insert("arch_compatible".into(), json!(arch_ok));
                obj.insert("hardware_match".into(), json!(hw_match));
                obj.insert("can_install_live".into(), json!(can_install_live));
                obj.insert("install_note".into(), json!(install_note));
                obj.insert("fleet_nodes_installed".into(), json!(fleet_nodes));
                obj.insert(
                    "github_url".into(),
                    json!(format!(
                        "https://github.com/{repo}/tree/{branch}/{}",
                        entry.repo_path
                    )),
                );
            }
            items.push(val);
        }

        json!({
            "ok": true,
            "source": source,
            "repo": repo,
            "branch": branch,
            "synced_epoch_s": synced_epoch_s,
            "host": {
                "hostname": st.hostname,
                "node_id": st.node_id,
                "os": os,
                "arch": arch,
                "cpu": st.hardware.cpu,
                "board": st.hardware.board,
                "gpus": st.hardware.gpus,
                "tags": st.role_tags,
                "rss_bytes": hrpc_hal::process_rss_bytes(),
                "installed_count": installed_count,
                "total_catalog_count": doc.modules.len(),
                "est_enabled_rss_mb": (total_est_rss * 10.0).round() / 10.0,
            },
            "classes": doc.classes,
            "class_counts": class_counts,
            "modules": items,
        })
    }

    pub fn install_module(&self, st: &Arc<DaemonState>, id: &str) -> Result<ModuleStatus, String> {
        let mod_id = id.trim();
        if mod_id.is_empty() {
            return Err("empty module id".into());
        }
        let status = if st.modules.is_registered(mod_id) {
            st.modules.enable(mod_id)?
        } else {
            let module = self.get_or_create(mod_id).ok_or_else(|| {
                format!(
                    "module '{mod_id}' is not available on this host/build (check OS, hardware, or Cargo feature)"
                )
            })?;
            st.modules.register_and_start(module)?
        };

        {
            let mut p = self.profile.lock().unwrap_or_else(|e| e.into_inner());
            p.installed.insert(mod_id.to_string());
            p.removed.remove(mod_id);
            let _ = p.save();
        }

        sync_dedicated_drop_listener(st);
        emit_wire_notice(st, "MOD_ADD", &format!("Installed module {mod_id}"));
        announce_module_change(st);
        Ok(status)
    }

    pub fn uninstall_module(&self, st: &Arc<DaemonState>, id: &str) -> Result<Value, String> {
        let mod_id = id.trim();
        if mod_id.is_empty() {
            return Err("empty module id".into());
        }
        let removed = st.modules.unregister(mod_id)?;
        {
            let mut p = self.profile.lock().unwrap_or_else(|e| e.into_inner());
            p.removed.insert(mod_id.to_string());
            p.installed.remove(mod_id);
            let _ = p.save();
        }

        sync_dedicated_drop_listener(st);
        if removed {
            emit_wire_notice(st, "MOD_DEL", &format!("Removed module {mod_id}"));
        }
        announce_module_change(st);
        Ok(json!({ "ok": true, "id": mod_id, "removed": removed }))
    }
}

fn emit_wire_notice(st: &Arc<DaemonState>, code: &str, body: &str) {
    if st.modules.is_registered("wire") {
        let _ = st.modules.dispatch_rpc(
            "wire.emit",
            json!({
                "channel": "system",
                "code": code,
                "priority": "notice",
                "body": body,
            }),
        );
    }
}

pub fn announce_module_change(st: &Arc<DaemonState>) {
    let st_clone = Arc::clone(st);
    tokio::spawn(async move {
        fleet_kb::FleetKbHandle::refresh(&st_clone).await;
        hrpc_mesh::notify_peers_refresh(&st_clone.peers).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_parses_all_39_modules_with_valid_classes() {
        let doc = parse_embedded_catalog().expect("parse embedded catalog");
        assert_eq!(doc.modules.len(), 39);
        let mut hw = 0;
        let mut os_c = 0;
        let mut gen_c = 0;
        let mut seen = BTreeSet::new();
        for m in &doc.modules {
            assert!(seen.insert(m.id.clone()), "duplicate module id {}", m.id);
            assert!(!m.summary.is_empty(), "empty summary for {}", m.id);
            assert!(
                !m.deep_dive.what_it_does.is_empty(),
                "empty deep_dive for {}",
                m.id
            );
            match m.class.as_str() {
                "hardware" => hw += 1,
                "os" => os_c += 1,
                "general" => gen_c += 1,
                other => panic!("unexpected class '{other}' for {}", m.id),
            }
        }
        assert_eq!(hw, 11);
        assert_eq!(os_c, 9);
        assert_eq!(gen_c, 19);
    }

    #[test]
    fn profile_persists_install_and_remove_cleanly() {
        let tmp = std::env::temp_dir().join(format!("hrpc_mod_prof_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let p = tmp.join("installed_modules.json");
        let mut prof = InstalledModulesProfile::default();
        prof.installed.insert("assets".into());
        prof.removed.insert("ds_bt_mic".into());
        prof.save_to(&p).unwrap();
        let loaded = InstalledModulesProfile::load_from(&p);
        assert!(loaded.installed.contains("assets"));
        assert!(loaded.removed.contains("ds_bt_mic"));
        assert_eq!(loaded.github_repo, "JaspyLee/HRPC");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hardware_and_os_compatibility_scoring_matches_host() {
        let doc = parse_embedded_catalog().unwrap();
        let mac_ai = doc.modules.iter().find(|m| m.id == "macos_ai").unwrap();
        let win_hw = HardwareSummary {
            cpu: "AMD Ryzen 7 9800X3D".into(),
            board: "ASUS ROG X870".into(),
            ..Default::default()
        };
        let (os_ok, _, hw_m) =
            score_host_compatibility(mac_ai, "windows", "x86_64", &win_hw, &[], false);
        assert!(!os_ok);
        assert_eq!(hw_m, "incompatible");

        let mac_hw = HardwareSummary {
            cpu: "Apple M4".into(),
            board: "Mac16,10".into(),
            ..Default::default()
        };
        let (os_ok2, arch_ok2, hw_m2) =
            score_host_compatibility(mac_ai, "macos", "aarch64", &mac_hw, &[], true);
        assert!(os_ok2 && arch_ok2);
        assert_eq!(hw_m2, "matched");
    }
}
