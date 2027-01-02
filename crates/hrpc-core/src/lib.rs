//! Core HRPC runtime: `HrpcModule` trait, crash-isolated `ModuleManager`, `HrpcConfig`, and `NodeIdentity`.

pub mod compute;
pub mod surface_sync;

pub use compute::{
    ComputeArbiter, ComputeConfig, ComputeLease, ComputeLeaseRequest, ComputeModule, ComputeTier,
};

use hrpc_proto::{ModuleDescriptor, ModuleState, ModuleStatus, RpcResponse, SlotRole};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;

/// Any hot-pluggable capability inside `hrpcd`.
pub trait HrpcModule: Send + Sync {
    fn descriptor(&self) -> ModuleDescriptor;
    fn capabilities(&self) -> Vec<String>;
    fn state(&self) -> ModuleState;
    fn last_error(&self) -> Option<String> {
        None
    }

    /// Starts the module. When `role == SlotRole::Standby`, modules carrying exclusive
    /// hardware handles must validate configuration without grabbing those handles.
    fn start(&self, role: SlotRole) -> Result<(), String>;
    fn stop(&self) -> Result<(), String>;

    /// Called when this daemon slot transitions `Standby -> Active`.
    fn acquire_exclusive(&self) -> Result<(), String> {
        Ok(())
    }

    /// Called when this daemon slot transitions `Active -> Standby` during A/B cutover.
    fn yield_exclusive(&self) -> Result<(), String> {
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaticPeerConfig {
    pub name: String,
    pub address: String,
    #[serde(default = "default_edge_port")]
    pub port: u16,
    #[serde(default)]
    pub aliases: Vec<String>,
}

fn default_edge_port() -> u16 {
    hrpc_proto::DEFAULT_EDGE_PORT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HrpcConfig {
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_slot_a_port")]
    pub slot_a_port: u16,
    #[serde(default = "default_slot_b_port")]
    pub slot_b_port: u16,
    #[serde(default = "default_standby_mode")]
    pub standby_mode: String,
    #[serde(default = "default_rollback_secs")]
    pub rollback_window_secs: u64,
    #[serde(default = "default_true")]
    pub tailscale_discovery: bool,
    #[serde(default = "default_true")]
    pub mdns_discovery: bool,
    #[serde(default = "default_true")]
    pub web_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_priority: Option<u32>,
    #[serde(default)]
    pub static_peers: Vec<StaticPeerConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub modules_config: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
struct RawNodeSection {
    name: Option<String>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct RawMeshDiscoverySection {
    tailscale: Option<bool>,
    mdns: Option<bool>,
    #[serde(default)]
    static_peers: Vec<StaticPeerConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct RawMeshSection {
    listen: Option<String>,
    #[serde(default)]
    static_peers: Vec<StaticPeerConfig>,
    #[serde(default)]
    discovery: Option<RawMeshDiscoverySection>,
}

#[derive(Debug, Default, Deserialize)]
struct RawSlotsSection {
    slot_a_port: Option<u16>,
    slot_b_port: Option<u16>,
    standby_mode: Option<String>,
    rollback_window_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct RawWebSection {
    enabled: Option<bool>,
    hub_priority: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct RawHrpcConfig {
    // Legacy flat keys
    node_name: Option<String>,
    tags: Option<Vec<String>>,
    listen: Option<String>,
    slot_a_port: Option<u16>,
    slot_b_port: Option<u16>,
    standby_mode: Option<String>,
    rollback_window_secs: Option<u64>,
    tailscale_discovery: Option<bool>,
    mdns_discovery: Option<bool>,
    web_enabled: Option<bool>,
    #[serde(default)]
    static_peers: Vec<StaticPeerConfig>,
    // Canonical nested sections
    node: Option<RawNodeSection>,
    mesh: Option<RawMeshSection>,
    slots: Option<RawSlotsSection>,
    web: Option<RawWebSection>,
    #[serde(default)]
    modules: BTreeMap<String, toml::Value>,
}

fn default_listen() -> String {
    format!("0.0.0.0:{}", hrpc_proto::DEFAULT_EDGE_PORT)
}
fn default_slot_a_port() -> u16 {
    hrpc_proto::DEFAULT_SLOT_A_PORT
}
fn default_slot_b_port() -> u16 {
    hrpc_proto::DEFAULT_SLOT_B_PORT
}
fn default_standby_mode() -> String {
    "warm".to_string()
}
fn default_rollback_secs() -> u64 {
    10
}
fn default_true() -> bool {
    true
}

impl Default for HrpcConfig {
    fn default() -> Self {
        Self {
            node_name: hrpc_hal::hostname(),
            tags: vec![hrpc_hal::os_name().to_string(), hrpc_hal::arch_name().to_string()],
            listen: default_listen(),
            slot_a_port: default_slot_a_port(),
            slot_b_port: default_slot_b_port(),
            standby_mode: default_standby_mode(),
            rollback_window_secs: default_rollback_secs(),
            tailscale_discovery: true,
            mdns_discovery: true,
            web_enabled: true,
            hub_priority: None,
            static_peers: Vec::new(),
            modules_config: BTreeMap::new(),
        }
    }
}

impl HrpcConfig {
    pub fn path() -> PathBuf {
        hrpc_hal::config_dir().join("hrpc.toml")
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let parsed: RawHrpcConfig = toml::from_str(raw)?;
        let mut cfg = Self::default();

        // Apply legacy flat fields first.
        if let Some(n) = parsed.node_name {
            cfg.node_name = n;
        }
        if let Some(t) = parsed.tags {
            cfg.tags = t;
        }
        if let Some(l) = parsed.listen {
            cfg.listen = l;
        }
        if let Some(p) = parsed.slot_a_port {
            cfg.slot_a_port = p;
        }
        if let Some(p) = parsed.slot_b_port {
            cfg.slot_b_port = p;
        }
        if let Some(s) = parsed.standby_mode {
            cfg.standby_mode = s;
        }
        if let Some(r) = parsed.rollback_window_secs {
            cfg.rollback_window_secs = r;
        }
        if let Some(ts) = parsed.tailscale_discovery {
            cfg.tailscale_discovery = ts;
        }
        if let Some(mdns) = parsed.mdns_discovery {
            cfg.mdns_discovery = mdns;
        }
        if let Some(we) = parsed.web_enabled {
            cfg.web_enabled = we;
        }
        cfg.static_peers.extend(parsed.static_peers);

        // Apply canonical nested sections on top.
        if let Some(node) = parsed.node {
            if let Some(n) = node.name {
                cfg.node_name = n;
            }
            if let Some(t) = node.tags {
                cfg.tags = t;
            }
        }
        if let Some(mesh) = parsed.mesh {
            if let Some(l) = mesh.listen {
                cfg.listen = l;
            }
            cfg.static_peers.extend(mesh.static_peers);
            if let Some(disc) = mesh.discovery {
                if let Some(ts) = disc.tailscale {
                    cfg.tailscale_discovery = ts;
                }
                if let Some(mdns) = disc.mdns {
                    cfg.mdns_discovery = mdns;
                }
                cfg.static_peers.extend(disc.static_peers);
            }
        }
        if let Some(slots) = parsed.slots {
            if let Some(p) = slots.slot_a_port {
                cfg.slot_a_port = p;
            }
            if let Some(p) = slots.slot_b_port {
                cfg.slot_b_port = p;
            }
            if let Some(s) = slots.standby_mode {
                cfg.standby_mode = s;
            }
            if let Some(r) = slots.rollback_window_secs {
                cfg.rollback_window_secs = r;
            }
        }
        if let Some(web) = parsed.web {
            if let Some(en) = web.enabled {
                cfg.web_enabled = en;
            }
            if let Some(p) = web.hub_priority {
                cfg.hub_priority = Some(p);
            }
        }
        if !parsed.modules.is_empty() {
            cfg.modules_config = parsed.modules;
        }

        if cfg.node_name.trim().is_empty() {
            cfg.node_name = hrpc_hal::hostname();
        }
        Ok(cfg)
    }

    pub fn load() -> Self {
        let p = Self::path();
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(cfg) = Self::from_toml_str(&raw)
        {
            return cfg;
        }
        Self::default()
    }

    pub fn has_module_config(&self) -> bool {
        !self.modules_config.is_empty()
    }

    pub fn module_table(&self, id: &str) -> Option<&toml::map::Map<String, toml::Value>> {
        self.modules_config.get(id)?.as_table()
    }

    pub fn module_enabled(&self, id: &str) -> Option<bool> {
        self.module_table(id)?.get("enabled")?.as_bool()
    }

    pub fn default_module_enabled(&self, id: &str, fallback: bool) -> bool {
        if let Some(explicit) = self.module_enabled(id) {
            explicit
        } else if self.has_module_config() {
            false
        } else {
            fallback
        }
    }

    pub fn module_str(&self, id: &str, key: &str) -> Option<&str> {
        self.module_table(id)?.get(key)?.as_str()
    }

    pub fn module_bool(&self, id: &str, key: &str) -> Option<bool> {
        self.module_table(id)?.get(key)?.as_bool()
    }

    pub fn module_f64(&self, id: &str, key: &str) -> Option<f64> {
        let v = self.module_table(id)?.get(key)?;
        v.as_float().or_else(|| v.as_integer().map(|i| i as f64))
    }

    pub fn module_u64(&self, id: &str, key: &str) -> Option<u64> {
        let v = self.module_table(id)?.get(key)?;
        v.as_integer()
            .and_then(|i| u64::try_from(i).ok())
            .or_else(|| v.as_float().filter(|f| *f >= 0.0).map(|f| f as u64))
    }
}

pub fn load_or_create_node_id() -> String {
    let dir = hrpc_hal::data_dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("node_id");
    if let Ok(raw) = fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if trimmed.starts_with("hrpc_") && trimmed.len() >= 13 {
            return trimmed.to_string();
        }
    }
    let seed = format!(
        "{}-{}-{}-{}",
        hrpc_hal::hostname(),
        hrpc_hal::os_name(),
        hrpc_hal::arch_name(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let hash = blake3::hash(seed.as_bytes()).to_hex();
    let id = format!("hrpc_{}", &hash[..16]);
    let _ = fs::write(&path, &id);
    id
}

struct RegisteredModule {
    module: Arc<dyn HrpcModule>,
    enabled: bool,
    panic_error: Option<String>,
}

/// Manages hot-pluggable modules with crash isolation and dual-slot lease handoff.
pub struct ModuleManager {
    role: RwLock<SlotRole>,
    modules: RwLock<BTreeMap<String, RegisteredModule>>,
    state_path: Option<PathBuf>,
    persisted_enabled: Mutex<BTreeMap<String, bool>>,
}

impl ModuleManager {
    pub fn new(initial_role: SlotRole) -> Self {
        let state_path = Some(hrpc_hal::data_dir().join("modules_state.json"));
        Self::with_state_path(initial_role, state_path)
    }

    pub fn with_state_path(initial_role: SlotRole, state_path: Option<PathBuf>) -> Self {
        let persisted_enabled = state_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, bool>>(&raw).ok())
            .unwrap_or_default();

        Self {
            role: RwLock::new(initial_role),
            modules: RwLock::new(BTreeMap::new()),
            state_path,
            persisted_enabled: Mutex::new(persisted_enabled),
        }
    }

    pub fn role(&self) -> SlotRole {
        *self.role.read()
    }

    pub fn register(&self, module: Arc<dyn HrpcModule>, default_enabled: bool) {
        let desc = module.descriptor();
        let enabled = self
            .persisted_enabled
            .lock()
            .get(&desc.id)
            .copied()
            .unwrap_or(default_enabled);

        self.modules.write().insert(
            desc.id,
            RegisteredModule {
                module,
                enabled,
                panic_error: None,
            },
        );
    }

    fn persist_enabled_state(&self) {
        let Some(ref path) = self.state_path else {
            return;
        };
        let map: BTreeMap<String, bool> = self
            .modules
            .read()
            .iter()
            .map(|(k, v)| (k.clone(), v.enabled))
            .collect();
        *self.persisted_enabled.lock() = map.clone();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&map) {
            let _ = fs::write(path, json);
        }
    }

    pub fn start_all(&self) {
        let role = self.role();
        let ids: Vec<String> = self.modules.read().keys().cloned().collect();
        for id in ids {
            let maybe_mod = self.modules.read().get(&id).and_then(|entry| {
                if entry.enabled {
                    Some(Arc::clone(&entry.module))
                } else {
                    None
                }
            });
            if let Some(m) = maybe_mod {
                let res = catch_unwind(AssertUnwindSafe(|| m.start(role)));
                let mut map = self.modules.write();
                if let Some(entry) = map.get_mut(&id) {
                    match res {
                        Ok(Ok(())) => entry.panic_error = None,
                        Ok(Err(e)) => entry.panic_error = Some(e),
                        Err(_) => {
                            entry.panic_error =
                                Some(format!("module '{id}' panicked during start (isolated)"));
                        }
                    }
                }
            }
        }
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = self.modules.read().keys().cloned().collect();
        for id in ids.into_iter().rev() {
            let maybe_mod = self
                .modules
                .read()
                .get(&id)
                .map(|entry| Arc::clone(&entry.module));
            if let Some(m) = maybe_mod {
                let _ = catch_unwind(AssertUnwindSafe(|| m.stop()));
            }
        }
    }

    pub fn enable(&self, id: &str) -> Result<ModuleStatus, String> {
        let role = self.role();
        let module = {
            let mut map = self.modules.write();
            let entry = map
                .get_mut(id)
                .ok_or_else(|| format!("unknown module '{id}'"))?;
            entry.enabled = true;
            entry.panic_error = None;
            Arc::clone(&entry.module)
        };
        self.persist_enabled_state();

        let res = catch_unwind(AssertUnwindSafe(|| module.start(role)));
        {
            let mut map = self.modules.write();
            if let Some(entry) = map.get_mut(id) {
                match res {
                    Ok(Ok(())) => entry.panic_error = None,
                    Ok(Err(e)) => entry.panic_error = Some(e.clone()),
                    Err(_) => {
                        entry.panic_error =
                            Some(format!("module '{id}' panicked during enable (isolated)"));
                    }
                }
            }
        }

        self.status_of(id)
            .ok_or_else(|| format!("unknown module '{id}'"))
    }

    pub fn disable(&self, id: &str) -> Result<ModuleStatus, String> {
        let module = {
            let mut map = self.modules.write();
            let entry = map
                .get_mut(id)
                .ok_or_else(|| format!("unknown module '{id}'"))?;
            entry.enabled = false;
            entry.panic_error = None;
            Arc::clone(&entry.module)
        };
        self.persist_enabled_state();

        let res = catch_unwind(AssertUnwindSafe(|| module.stop()));
        if let Err(_) = res {
            let mut map = self.modules.write();
            if let Some(entry) = map.get_mut(id) {
                entry.panic_error =
                    Some(format!("module '{id}' panicked during stop (isolated)"));
            }
        }

        self.status_of(id)
            .ok_or_else(|| format!("unknown module '{id}'"))
    }

    pub fn restart(&self, id: &str) -> Result<ModuleStatus, String> {
        let _ = self.disable(id)?;
        self.enable(id)
    }

    pub fn is_registered(&self, id: &str) -> bool {
        self.modules.read().contains_key(id)
    }

    pub fn snapshot_handles(&self) -> BTreeMap<String, Arc<dyn HrpcModule>> {
        self.modules
            .read()
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(&v.module)))
            .collect()
    }

    /// Removes a module prior to `start_all()` without invoking `stop()`.
    pub fn remove_before_start(&self, id: &str) -> Option<Arc<dyn HrpcModule>> {
        self.modules.write().remove(id).map(|entry| entry.module)
    }

    /// Registers a module as enabled, persists its state, and starts it on the current slot role.
    pub fn register_and_start(&self, module: Arc<dyn HrpcModule>) -> Result<ModuleStatus, String> {
        let role = self.role();
        let id = module.descriptor().id;
        self.modules.write().insert(
            id.clone(),
            RegisteredModule {
                module: Arc::clone(&module),
                enabled: true,
                panic_error: None,
            },
        );
        self.persist_enabled_state();

        let res = catch_unwind(AssertUnwindSafe(|| module.start(role)));
        {
            let mut map = self.modules.write();
            if let Some(entry) = map.get_mut(&id) {
                match res {
                    Ok(Ok(())) => entry.panic_error = None,
                    Ok(Err(e)) => entry.panic_error = Some(e),
                    Err(_) => {
                        entry.panic_error =
                            Some(format!("module '{id}' panicked during install (isolated)"));
                    }
                }
            }
        }
        self.status_of(&id)
            .ok_or_else(|| format!("module '{id}' failed to register"))
    }

    /// Stops (panic-isolated) and removes a module from this daemon's active registry.
    pub fn unregister(&self, id: &str) -> Result<bool, String> {
        let removed = self.modules.write().remove(id);
        let Some(entry) = removed else {
            return Ok(false);
        };
        let _ = catch_unwind(AssertUnwindSafe(|| entry.module.stop()));
        self.persist_enabled_state();
        Ok(true)
    }

    /// Cooperative handoff `Active -> Standby`: releases exclusive hardware leases.
    pub fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.write() = SlotRole::Standby;
        let ids: Vec<String> = self.modules.read().keys().cloned().collect();
        let mut errs = Vec::new();
        for id in ids.into_iter().rev() {
            let maybe_mod = self.modules.read().get(&id).and_then(|e| {
                if e.enabled {
                    Some(Arc::clone(&e.module))
                } else {
                    None
                }
            });
            if let Some(m) = maybe_mod {
                match catch_unwind(AssertUnwindSafe(|| m.yield_exclusive())) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => errs.push(format!("{id}: {e}")),
                    Err(_) => errs.push(format!("{id}: panicked during yield_exclusive")),
                }
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("; "))
        }
    }

    /// Cooperative handoff `Standby -> Active`: acquires exclusive hardware leases.
    pub fn assume_active(&self) -> Result<(), String> {
        *self.role.write() = SlotRole::Active;
        let ids: Vec<String> = self.modules.read().keys().cloned().collect();
        let mut errs = Vec::new();
        for id in ids {
            let maybe_mod = self.modules.read().get(&id).and_then(|e| {
                if e.enabled {
                    Some(Arc::clone(&e.module))
                } else {
                    None
                }
            });
            if let Some(m) = maybe_mod {
                match catch_unwind(AssertUnwindSafe(|| m.acquire_exclusive())) {
                    Ok(Ok(())) => {
                        if let Some(entry) = self.modules.write().get_mut(&id) {
                            entry.panic_error = None;
                        }
                    }
                    Ok(Err(e)) => {
                        if let Some(entry) = self.modules.write().get_mut(&id) {
                            entry.panic_error = Some(e.clone());
                        }
                        errs.push(format!("{id}: {e}"));
                    }
                    Err(_) => {
                        let msg = format!("{id}: panicked during acquire_exclusive");
                        if let Some(entry) = self.modules.write().get_mut(&id) {
                            entry.panic_error = Some(msg.clone());
                        }
                        errs.push(msg);
                    }
                }
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("; "))
        }
    }

    pub fn status_of(&self, id: &str) -> Option<ModuleStatus> {
        let map = self.modules.read();
        let entry = map.get(id)?;
        Some(build_status(entry))
    }

    pub fn list_statuses(&self) -> Vec<ModuleStatus> {
        self.modules.read().values().map(build_status).collect()
    }

    pub fn dispatch_rpc(&self, method: &str, params: Value) -> RpcResponse {
        if method == "core.ping" {
            return RpcResponse::ok(serde_json::json!({
                "pong": true,
                "role": self.role().as_str(),
                "rss_bytes": hrpc_hal::process_rss_bytes(),
                "ts": chrono::Utc::now().to_rfc3339(),
            }));
        }
        if method == "core.modules" {
            return RpcResponse::ok(
                serde_json::to_value(self.list_statuses()).unwrap_or(Value::Null),
            );
        }

        let Some((module_id, _)) = method.split_once('.') else {
            return RpcResponse::err(format!("invalid RPC method '{method}' (expected '<module>.<op>')"));
        };

        let (module, enabled) = {
            let map = self.modules.read();
            let Some(entry) = map.get(module_id) else {
                return RpcResponse::err(format!("module '{module_id}' is not registered"));
            };
            (Arc::clone(&entry.module), entry.enabled)
        };

        if !enabled {
            return RpcResponse::err(format!("module '{module_id}' is currently disabled (hot-plug it on first)"));
        }

        match catch_unwind(AssertUnwindSafe(|| module.handle_rpc(method, params))) {
            Ok(Ok(val)) => RpcResponse::ok(val),
            Ok(Err(e)) => RpcResponse::err(e),
            Err(_) => {
                let msg = format!("module '{module_id}' panicked during '{method}' (isolated)");
                if let Some(entry) = self.modules.write().get_mut(module_id) {
                    entry.panic_error = Some(msg.clone());
                }
                RpcResponse::err(msg)
            }
        }
    }
}

fn build_status(entry: &RegisteredModule) -> ModuleStatus {
    let desc = entry.module.descriptor();
    let state = if entry.panic_error.is_some() {
        ModuleState::Degraded
    } else if !entry.enabled {
        ModuleState::Stopped
    } else {
        entry.module.state()
    };
    let last_error = entry.panic_error.clone().or_else(|| entry.module.last_error());
    ModuleStatus {
        id: desc.id,
        name: desc.name,
        category: desc.category,
        version: desc.version,
        description: desc.description,
        enabled: entry.enabled,
        state,
        exclusive_hardware: desc.exclusive_hardware,
        capabilities: entry.module.capabilities(),
        last_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DummyMod {
        id: &'static str,
        running: AtomicBool,
        held: AtomicBool,
        should_panic: AtomicBool,
    }

    impl HrpcModule for DummyMod {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: self.id.into(),
                name: self.id.into(),
                category: "Test".into(),
                version: "0.1.0".into(),
                description: "test".into(),
                exclusive_hardware: true,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec!["test_cap".into()]
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if self.held.load(Ordering::Relaxed) {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            self.running.store(true, Ordering::Relaxed);
            self.held.store(role == SlotRole::Active, Ordering::Relaxed);
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            self.held.store(false, Ordering::Relaxed);
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            self.held.store(true, Ordering::Relaxed);
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            self.held.store(false, Ordering::Relaxed);
            Ok(())
        }
        fn handle_rpc(&self, _method: &str, _params: Value) -> Result<Value, String> {
            if self.should_panic.load(Ordering::Relaxed) {
                panic!("boom");
            }
            Ok(serde_json::json!({ "held": self.held.load(Ordering::Relaxed) }))
        }
    }

    #[test]
    fn hot_plug_and_lease_handoff() {
        let mgr = ModuleManager::with_state_path(SlotRole::Standby, None);
        let m = Arc::new(DummyMod {
            id: "dummy",
            running: AtomicBool::new(false),
            held: AtomicBool::new(false),
            should_panic: AtomicBool::new(false),
        });
        mgr.register(m.clone(), true);
        mgr.start_all();
        assert_eq!(mgr.status_of("dummy").unwrap().state, ModuleState::Standby);
        assert!(!m.held.load(Ordering::Relaxed));

        mgr.assume_active().unwrap();
        assert_eq!(mgr.status_of("dummy").unwrap().state, ModuleState::Active);
        assert!(m.held.load(Ordering::Relaxed));

        mgr.yield_exclusive().unwrap();
        assert_eq!(mgr.status_of("dummy").unwrap().state, ModuleState::Standby);
        assert!(!m.held.load(Ordering::Relaxed));

        mgr.disable("dummy").unwrap();
        assert_eq!(mgr.status_of("dummy").unwrap().state, ModuleState::Stopped);
        assert!(!mgr.dispatch_rpc("dummy.ping", Value::Null).ok);

        mgr.enable("dummy").unwrap();
        assert!(mgr.dispatch_rpc("dummy.ping", Value::Null).ok);
    }

    #[test]
    fn panic_is_isolated() {
        let mgr = ModuleManager::with_state_path(SlotRole::Active, None);
        let m = Arc::new(DummyMod {
            id: "boom",
            running: AtomicBool::new(false),
            held: AtomicBool::new(false),
            should_panic: AtomicBool::new(true),
        });
        mgr.register(m, true);
        mgr.start_all();
        let resp = mgr.dispatch_rpc("boom.crash", Value::Null);
        assert!(!resp.ok);
        assert_eq!(mgr.status_of("boom").unwrap().state, ModuleState::Degraded);
    }

    #[test]
    fn parses_nested_node_example_toml() {
        let raw = r#"
[node]
name = "pc-i7-8700-4060"
tags = ["desktop", "gpu", "secondary-worker", "vault-mirror", "wol-target"]

[mesh]
listen = "0.0.0.0:7472"
trust_mode = "both"

[mesh.discovery]
tailscale = true
mdns = true

[slots]
slot_a_port = 7473
slot_b_port = 7474
standby_mode = "warm"
rollback_window_secs = 10

[web]
enabled = false

[modules.telemetry]
enabled = true
idle_interval_ms = 5000
active_interval_ms = 1000

[modules.power]
enabled = true
supply_mode = "atx_80plus_gold"
psu_rated_w = 650.0
wall_path = "surge_protector"
allow_fuzzy_inference = true

[modules.tuning]
enabled = true
default_profile = "balanced"

[modules.assets]
enabled = true

[modules.library]
enabled = true
role = "client"
library_host = false
host_peer = "pc-9800x3d-5070"

[modules.ops]
enabled = true
allow_service_control = false
"#;
        let cfg = HrpcConfig::from_toml_str(raw).unwrap();
        assert_eq!(cfg.node_name, "pc-i7-8700-4060");
        assert_eq!(cfg.tags.len(), 5);
        assert_eq!(cfg.listen, "0.0.0.0:7472");
        assert_eq!(cfg.slot_a_port, 7473);
        assert_eq!(cfg.slot_b_port, 7474);
        assert_eq!(cfg.standby_mode, "warm");
        assert_eq!(cfg.rollback_window_secs, 10);
        assert!(cfg.tailscale_discovery);
        assert!(cfg.mdns_discovery);
        assert!(!cfg.web_enabled);
        assert!(cfg.default_module_enabled("telemetry", false));
        assert!(cfg.default_module_enabled("power", false));
        assert!(cfg.default_module_enabled("tuning", false));
        assert!(cfg.default_module_enabled("ops", false));
        assert!(cfg.default_module_enabled("assets", false));
        assert!(cfg.default_module_enabled("library", false));
        assert!(!cfg.default_module_enabled("ai", true));
        assert!(!cfg.default_module_enabled("surfaces", true));
        assert!(!cfg.default_module_enabled("ds_bt_mic", true));
        assert!(!cfg.default_module_enabled("av", true));
        assert_eq!(cfg.module_str("power", "supply_mode"), Some("atx_80plus_gold"));
        assert_eq!(cfg.module_f64("power", "psu_rated_w"), Some(650.0));
        assert_eq!(cfg.module_bool("library", "library_host"), Some(false));
        assert_eq!(cfg.module_u64("telemetry", "active_interval_ms"), Some(1000));
    }

    #[test]
    fn parses_legacy_flat_toml() {
        let raw = r#"
node_name = "legacy-box"
listen = "127.0.0.1:7472"
slot_a_port = 7501
slot_b_port = 7502
tailscale_discovery = false
"#;
        let cfg = HrpcConfig::from_toml_str(raw).unwrap();
        assert_eq!(cfg.node_name, "legacy-box");
        assert_eq!(cfg.listen, "127.0.0.1:7472");
        assert_eq!(cfg.slot_a_port, 7501);
        assert_eq!(cfg.slot_b_port, 7502);
        assert!(!cfg.tailscale_discovery);
        assert!(cfg.mdns_discovery);
        assert!(cfg.web_enabled);
        assert!(!cfg.has_module_config());
        assert!(cfg.default_module_enabled("ai", true));
        assert!(!cfg.default_module_enabled("ds_bt_mic", false));
    }

    #[test]
    fn parses_rog_ally_x_node_example_toml() {
        let raw = include_str!("../../../subprojects/nodes/rog-ally-x/hrpc.node.example.toml");
        let cfg = HrpcConfig::from_toml_str(raw).unwrap();
        assert_eq!(cfg.node_name, "rog-ally-x");
        assert!(cfg.tags.iter().any(|t| t == "handheld"));
        assert_eq!(cfg.module_u64("telemetry", "idle_interval_ms"), Some(10_000));
        assert_eq!(cfg.module_str("power", "supply_mode"), Some("usb_c_pd"));
        assert_eq!(cfg.module_f64("power", "psu_rated_w"), Some(100.0));
        assert_eq!(cfg.module_str("library", "role"), Some("client"));
        assert_eq!(cfg.module_bool("library", "library_host"), Some(false));
        assert_eq!(cfg.module_str("library", "host_peer"), Some("pc-9800x3d-5070"));
        let skip = cfg
            .module_table("library")
            .and_then(|t| t.get("overlays"))
            .and_then(|v| v.get("skip_tags"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert_eq!(skip.len(), 1);
        assert_eq!(skip[0].as_str(), Some("hd_textures"));
    }

    #[test]
    fn register_unregister_and_reinstall_lifecycle() {
        let tmp = std::env::temp_dir().join(format!("hrpc_core_unreg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let state_path = tmp.join("modules_state.json");
        let mgr = ModuleManager::with_state_path(SlotRole::Active, Some(state_path.clone()));
        let m = Arc::new(DummyMod {
            id: "alpha",
            running: AtomicBool::new(false),
            held: AtomicBool::new(false),
            should_panic: AtomicBool::new(false),
        });
        assert!(!mgr.is_registered("alpha"));
        let st = mgr.register_and_start(Arc::clone(&m) as Arc<dyn HrpcModule>).unwrap();
        assert!(mgr.is_registered("alpha"));
        assert!(st.enabled);
        assert_eq!(st.state, ModuleState::Active);
        assert!(m.running.load(Ordering::SeqCst));

        assert!(mgr.unregister("alpha").unwrap());
        assert!(!mgr.is_registered("alpha"));
        assert!(!m.running.load(Ordering::SeqCst));
        assert!(!mgr.unregister("alpha").unwrap());

        // Reinstall cleanly
        let st2 = mgr.register_and_start(Arc::clone(&m) as Arc<dyn HrpcModule>).unwrap();
        assert!(mgr.is_registered("alpha"));
        assert_eq!(st2.state, ModuleState::Active);
        assert!(m.running.load(Ordering::SeqCst));

        let _ = mgr.remove_before_start("alpha");
        assert!(!mgr.is_registered("alpha"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
