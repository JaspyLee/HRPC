use crossbeam_channel::{unbounded, Receiver, Sender};
use hrpc_proto::{EdgeStatus, ModuleStatus, NodeManifest, PeerInfo, RpcRequest, RpcResponse};
use parking_lot::Mutex;
use rust_glass::Waker;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetModuleHost {
    pub target_node: Option<String>,
    pub display_name: String,
    pub os: String,
    pub is_external: bool,
    pub has_active_capability: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UiSnapshot {
    pub online: bool,
    pub last_error: Option<String>,
    pub edge: Option<EdgeStatus>,
    pub manifest: Option<NodeManifest>,
    pub modules: Vec<ModuleStatus>,
    pub peers: Vec<PeerInfo>,
    pub target: String,
    pub rpc_cache: HashMap<String, Value>,
    pub custom_rpc_result: Option<(String, String)>,
}

impl UiSnapshot {
    pub fn is_local(&self) -> bool {
        self.target.is_empty() || self.target.eq_ignore_ascii_case("local")
    }

    pub fn active_modules(&self) -> &[ModuleStatus] {
        if self.is_local() {
            &self.modules
        } else if let Some(ref m) = self.manifest {
            &m.modules
        } else {
            &self.modules
        }
    }

    pub fn has_module(&self, id: &str) -> bool {
        self.active_modules().iter().any(|m| m.id == id)
    }

    pub fn module_enabled(&self, id: &str) -> bool {
        self.active_modules()
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.enabled)
            .unwrap_or(false)
    }

    pub fn has_capability(&self, cap: &str) -> bool {
        self.active_modules()
            .iter()
            .filter(|m| m.enabled)
            .any(|m| m.capabilities.iter().any(|c| c == cap))
    }

    pub fn rpc(&self, method: &str) -> Option<&Value> {
        self.rpc_cache.get(method)
    }

    pub fn rpc_cache_key(target_node: Option<&str>, method: &str) -> String {
        match target_node {
            Some(node) if !node.trim().is_empty() && !node.eq_ignore_ascii_case("local") => {
                format!("{node}::{method}")
            }
            _ => method.to_string(),
        }
    }

    pub fn rpc_for(&self, target_node: Option<&str>, method: &str) -> Option<&Value> {
        let key = Self::rpc_cache_key(target_node, method);
        self.rpc_cache.get(&key)
    }

    pub fn fleet_hosts_for_module(&self, module_id: &str, primary_cap: &str) -> Vec<FleetModuleHost> {
        let mut out = Vec::new();
        if self.module_enabled(module_id) {
            out.push(FleetModuleHost {
                target_node: None,
                display_name: self.node_display_name(),
                os: self.node_os().to_string(),
                is_external: false,
                has_active_capability: self.has_capability(primary_cap),
            });
        }

        let current_node_id = self.manifest.as_ref().map(|m| m.node_id.as_str());
        let mut ext_peers: Vec<&PeerInfo> = self
            .peers
            .iter()
            .filter(|p| {
                if !p.online {
                    return false;
                }
                if let (Some(pid), Some(cur)) = (p.node_id.as_deref(), current_node_id)
                    && pid == cur
                {
                    return false;
                }
                if !self.is_local()
                    && (p.name.eq_ignore_ascii_case(&self.target)
                        || p.address == self.target
                        || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(&self.target)))
                {
                    return false;
                }
                let has_enabled_mod = p.modules.iter().any(|m| m.id == module_id && m.enabled);
                let legacy_cap_match = p.modules.is_empty()
                    && p.capabilities
                        .iter()
                        .any(|c| c == module_id || c == primary_cap);
                has_enabled_mod || legacy_cap_match
            })
            .collect();

        ext_peers.sort_by(|a, b| {
            let a_cap = a.capabilities.iter().any(|c| c == primary_cap);
            let b_cap = b.capabilities.iter().any(|c| c == primary_cap);
            b_cap
                .cmp(&a_cap)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        for p in ext_peers {
            out.push(FleetModuleHost {
                target_node: Some(p.name.clone()),
                display_name: p.name.clone(),
                os: p.os.clone(),
                is_external: true,
                has_active_capability: p.capabilities.iter().any(|c| c == primary_cap),
            });
        }

        out
    }

    pub fn has_fleet_module(&self, module_id: &str, primary_cap: &str) -> bool {
        !self.fleet_hosts_for_module(module_id, primary_cap).is_empty()
    }

    pub fn node_display_name(&self) -> String {
        if !self.is_local() {
            return self.target.clone();
        }
        self.manifest
            .as_ref()
            .map(|m| m.hostname.clone())
            .unwrap_or_else(|| hrpc_hal::hostname())
    }

    pub fn node_os(&self) -> &str {
        self.manifest
            .as_ref()
            .map(|m| m.os.as_str())
            .unwrap_or_else(|| hrpc_hal::os_name())
    }

    pub fn node_tags(&self) -> &[String] {
        self.manifest
            .as_ref()
            .map(|m| m.tags.as_slice())
            .unwrap_or(&[])
    }

    /// Resolves `(fleet_host_or_ip, edge_port)` for either an explicit remote host target,
    /// the top-bar active peer target, or the local node's advertised `fleet_dns_name` / `fleet_address`.
    pub fn resolve_fleet_host(&self, host_target: Option<&str>) -> Option<(String, u16)> {
        let lookup = host_target
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("local"))
            .or_else(|| {
                if self.is_local() {
                    None
                } else {
                    Some(self.target.trim())
                }
            });
        if let Some(target) = lookup {
            if let Some(peer) = self.peers.iter().find(|p| {
                p.name.eq_ignore_ascii_case(target)
                    || p.address == target
                    || p.dns_name.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(target))
                    || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(target))
            }) {
                let port = if peer.port == 0 {
                    hrpc_proto::DEFAULT_EDGE_PORT
                } else {
                    peer.port
                };
                let host = peer
                    .dns_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&peer.address)
                    .to_string();
                return Some((host, port));
            }
            return None;
        }
        self.manifest
            .as_ref()
            .and_then(|m| {
                m.fleet_dns_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        m.fleet_address
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
            })
            .map(|h| (h.to_string(), hrpc_proto::DEFAULT_EDGE_PORT))
    }

    /// Returns a trusted Tailscale Serve HTTPS URL for a local service port on the target host, if configured.
    pub fn resolve_serve_url(&self, host_target: Option<&str>, port: u16) -> Option<String> {
        let lookup = host_target
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("local"))
            .or_else(|| {
                if self.is_local() {
                    None
                } else {
                    Some(self.target.trim())
                }
            });
        if let Some(target) = lookup {
            return self
                .peers
                .iter()
                .find(|p| {
                    p.name.eq_ignore_ascii_case(target)
                        || p.address == target
                        || p.dns_name.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(target))
                        || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(target))
                })
                .and_then(|p| p.serve_routes.get(&port).cloned());
        }
        self.manifest
            .as_ref()
            .and_then(|m| m.serve_routes.get(&port).cloned())
    }

    /// Rewrites loopback URLs (`http://127.0.0.1:PORT/...` or `http://localhost:PORT/...`)
    /// to a trusted Tailscale Serve HTTPS route if available, or MagicDNS / Tailscale IP otherwise.
    pub fn rewrite_loopback_url(&self, raw_url: &str, host_target: Option<&str>) -> String {
        for (scheme, host) in [
            ("http://", "127.0.0.1"),
            ("http://", "localhost"),
            ("https://", "127.0.0.1"),
            ("https://", "localhost"),
        ] {
            let prefix = format!("{scheme}{host}");
            if let Some(rest) = raw_url.strip_prefix(&prefix)
                && (rest.is_empty() || rest.starts_with(':') || rest.starts_with('/') || rest.starts_with('?'))
            {
                if let Some(after_colon) = rest.strip_prefix(':') {
                    let port_end = after_colon
                        .find(|c: char| !c.is_ascii_digit())
                        .unwrap_or(after_colon.len());
                    if port_end > 0
                        && let Ok(port) = after_colon[..port_end].parse::<u16>()
                        && let Some(serve_base) = self.resolve_serve_url(host_target, port)
                    {
                        let tail = &after_colon[port_end..];
                        let base = serve_base.trim_end_matches('/');
                        return if tail.is_empty() || tail == "/" {
                            format!("{base}/")
                        } else {
                            format!("{base}{tail}")
                        };
                    }
                }
                let Some((addr, _)) = self.resolve_fleet_host(host_target) else {
                    return raw_url.to_string();
                };
                let formatted_addr = if addr.contains(':') && !addr.starts_with('[') {
                    format!("[{addr}]")
                } else {
                    addr
                };
                return format!("{scheme}{formatted_addr}{rest}");
            }
        }
        raw_url.to_string()
    }

    /// Returns `http://<fleet_ip>:<edge_port>` when known, else `fallback_local_base`.
    pub fn fleet_edge_base_url(&self, host_target: Option<&str>, fallback_local_base: &str) -> String {
        if let Some((addr, port)) = self.resolve_fleet_host(host_target) {
            let host = if addr.contains(':') {
                format!("[{addr}]")
            } else {
                addr
            };
            format!("http://{host}:{port}")
        } else {
            fallback_local_base.trim_end_matches('/').to_string()
        }
    }

    /// Builds a fleet-reachable URL via the target node's allowlisted `/proxy/{service}` route.
    pub fn fleet_proxy_url(
        &self,
        host_target: Option<&str>,
        service: &str,
        suffix: &str,
        fallback_local_base: &str,
    ) -> String {
        format!(
            "{}/proxy/{service}{suffix}",
            self.fleet_edge_base_url(host_target, fallback_local_base)
        )
    }
}

#[derive(Debug, Clone)]
pub enum UiAction {
    RefreshNow,
    SetTarget(String),
    CallRpc {
        target_node: Option<String>,
        method: String,
        params: Value,
        toast_ok: Option<String>,
        refresh_after: bool,
    },
    CustomRpc {
        target_node: Option<String>,
        method: String,
        params: Value,
    },
    ToggleModule {
        target_node: Option<String>,
        id: String,
        enabled: bool,
    },
    RestartModule {
        target_node: Option<String>,
        id: String,
    },
    EdgePost {
        path: String,
        label: String,
    },
}

#[derive(Clone)]
pub struct ClientHandle {
    pub snapshot: Arc<Mutex<UiSnapshot>>,
    pub toasts: Receiver<String>,
    base_url: String,
    tx: Sender<UiAction>,
    active_polls: Arc<Mutex<Vec<(Option<String>, String)>>>,
    fast_poll_method: Arc<Mutex<Option<String>>>,
    poll_interval_ms: Arc<AtomicU64>,
    waker: Arc<Mutex<Option<Waker>>>,
    stop: Arc<AtomicBool>,
}

impl ClientHandle {
    pub fn spawn(base_url: String, initial_target: String, initial_poll_ms: u64) -> Self {
        let snapshot = Arc::new(Mutex::new(UiSnapshot {
            target: if initial_target.trim().is_empty() {
                "local".to_string()
            } else {
                initial_target
            },
            ..Default::default()
        }));
        let (tx, rx) = unbounded::<UiAction>();
        let (toast_tx, toast_rx) = unbounded::<String>();
        let active_polls = Arc::new(Mutex::new(Vec::<(Option<String>, String)>::new()));
        let fast_poll_method = Arc::new(Mutex::new(None::<String>));
        let poll_interval_ms = Arc::new(AtomicU64::new(initial_poll_ms.max(500)));
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (wake_poll_tx, wake_poll_rx) = unbounded::<()>();

        let base_poll = base_url.trim_end_matches('/').to_string();
        let snap_poll = Arc::clone(&snapshot);
        let polls_ref = Arc::clone(&active_polls);
        let interval_ref = Arc::clone(&poll_interval_ms);
        let waker_poll = Arc::clone(&waker);
        let stop_poll = Arc::clone(&stop);

        std::thread::Builder::new()
            .name("hrpc-ui-poll".into())
            .spawn(move || {
                let Ok(client) = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_millis(2400))
                    .build()
                else {
                    return;
                };
                while !stop_poll.load(Ordering::Relaxed) {
                    let target = snap_poll.lock().target.clone();
                    let extra_methods = polls_ref.lock().clone();
                    refresh_snapshot(&client, &base_poll, &snap_poll, &target, &extra_methods);
                    if let Some(w) = waker_poll.lock().as_ref() {
                        w.wake();
                    }
                    let base_ms = interval_ref.load(Ordering::Relaxed).clamp(500, 10000);
                    let quiesced = snap_poll
                        .lock()
                        .manifest
                        .as_ref()
                        .is_some_and(|m| m.workload_quiesced);
                    let ms = if quiesced { base_ms.max(8000) } else { base_ms };
                    let _ = wake_poll_rx.recv_timeout(Duration::from_millis(ms));
                }
            })
            .ok();

        let base_fast = base_url.trim_end_matches('/').to_string();
        let snap_fast = Arc::clone(&snapshot);
        let fast_ref = Arc::clone(&fast_poll_method);
        let waker_fast = Arc::clone(&waker);
        let stop_fast = Arc::clone(&stop);

        std::thread::Builder::new()
            .name("hrpc-ui-fast-poll".into())
            .spawn(move || {
                let Ok(client) = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_millis(900))
                    .build()
                else {
                    return;
                };
                while !stop_fast.load(Ordering::Relaxed) {
                    let method_opt = fast_ref.lock().clone();
                    let Some(method) = method_opt else {
                        std::thread::sleep(Duration::from_millis(250));
                        continue;
                    };
                    let (online, target, quiesced) = {
                        let s = snap_fast.lock();
                        (
                            s.online,
                            s.target.clone(),
                            s.manifest.as_ref().is_some_and(|m| m.workload_quiesced),
                        )
                    };
                    if online
                        && let Ok(val) = call_rpc(&client, &base_fast, &target, &method, json!({}))
                    {
                        snap_fast.lock().rpc_cache.insert(method, val);
                        if let Some(w) = waker_fast.lock().as_ref() {
                            w.wake();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(if quiesced { 750 } else { 95 }));
                }
            })
            .ok();

        let base_act = base_url.trim_end_matches('/').to_string();
        let snap_act = Arc::clone(&snapshot);
        let polls_act = Arc::clone(&active_polls);
        let waker_act = Arc::clone(&waker);
        let stop_act = Arc::clone(&stop);

        std::thread::Builder::new()
            .name("hrpc-ui-actions".into())
            .spawn(move || {
                let Ok(client) = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(20))
                    .build()
                else {
                    return;
                };
                while !stop_act.load(Ordering::Relaxed) {
                    let Ok(action) = rx.recv_timeout(Duration::from_millis(200)) else {
                        continue;
                    };
                    let mut should_refresh = false;
                    match action {
                        UiAction::RefreshNow => {
                            should_refresh = true;
                        }
                        UiAction::SetTarget(next) => {
                            let clean = if next.trim().is_empty() {
                                "local".to_string()
                            } else {
                                next
                            };
                            {
                                let mut s = snap_act.lock();
                                s.target = clean.clone();
                                s.rpc_cache.clear();
                                s.manifest = None;
                            }
                            let _ = toast_tx.send(format!("Target switched to {clean}"));
                            should_refresh = true;
                        }
                        UiAction::CallRpc {
                            target_node,
                            method,
                            params,
                            toast_ok,
                            refresh_after,
                        } => {
                            let (_node_base, eff_target, is_remote) = {
                                let s = snap_act.lock();
                                resolve_target_endpoint(&base_act, &s, target_node.as_deref())
                            };
                            match call_rpc(&client, &base_act, &eff_target, &method, params) {
                                Ok(val) => {
                                    let cache_key = UiSnapshot::rpc_cache_key(
                                        target_node.as_deref(),
                                        &method,
                                    );
                                    snap_act.lock().rpc_cache.insert(cache_key, val);
                                    if let Some(msg) = toast_ok {
                                        if is_remote {
                                            let _ = toast_tx.send(format!("{msg} ({eff_target})"));
                                        } else {
                                            let _ = toast_tx.send(msg);
                                        }
                                    }
                                    should_refresh = refresh_after;
                                }
                                Err(e) => {
                                    let _ = toast_tx.send(format!("{method}: {e}"));
                                }
                            }
                        }
                        UiAction::CustomRpc {
                            target_node,
                            method,
                            params,
                        } => {
                            let (_node_base, eff_target, is_remote) = {
                                let s = snap_act.lock();
                                resolve_target_endpoint(&base_act, &s, target_node.as_deref())
                            };
                            let out = match call_rpc(&client, &base_act, &eff_target, &method, params) {
                                Ok(val) => {
                                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                                }
                                Err(e) => format!("Error: {e}"),
                            };
                            let label = if is_remote {
                                format!("{eff_target} :: {method}")
                            } else {
                                method
                            };
                            snap_act.lock().custom_rpc_result = Some((label, out));
                            should_refresh = true;
                        }
                        UiAction::ToggleModule {
                            target_node,
                            id,
                            enabled,
                        } => {
                            let (node_base, eff_target, is_remote) = {
                                let s = snap_act.lock();
                                resolve_target_endpoint(&base_act, &s, target_node.as_deref())
                            };
                            let url = format!("{node_base}/hrpc/v1/modules/{id}/toggle");
                            match client.post(&url).json(&json!({ "enabled": enabled })).send() {
                                Ok(r) if r.status().is_success() => {
                                    let state_s = if enabled { "enabled" } else { "disabled" };
                                    if is_remote {
                                        refresh_peer_manifest(&client, &node_base, &eff_target, &snap_act);
                                        let _ = toast_tx.send(format!("Module '{id}' {state_s} on {eff_target}"));
                                    } else {
                                        let _ = toast_tx.send(format!("Module '{id}' {state_s}"));
                                    }
                                    should_refresh = true;
                                }
                                Ok(r) => {
                                    let _ = toast_tx.send(format!("Toggle '{id}' HTTP {}", r.status()));
                                }
                                Err(e) => {
                                    let _ = toast_tx.send(format!("Toggle '{id}': {e}"));
                                }
                            }
                        }
                        UiAction::RestartModule { target_node, id } => {
                            let (node_base, eff_target, is_remote) = {
                                let s = snap_act.lock();
                                resolve_target_endpoint(&base_act, &s, target_node.as_deref())
                            };
                            let url = format!("{node_base}/hrpc/v1/modules/{id}/toggle");
                            match client
                                .post(&url)
                                .json(&json!({ "action": "restart" }))
                                .send()
                            {
                                Ok(r) if r.status().is_success() => {
                                    if is_remote {
                                        refresh_peer_manifest(&client, &node_base, &eff_target, &snap_act);
                                        let _ = toast_tx.send(format!("Module '{id}' restarted on {eff_target}"));
                                    } else {
                                        let _ = toast_tx.send(format!("Module '{id}' restarted"));
                                    }
                                    should_refresh = true;
                                }
                                Ok(r) => {
                                    let _ = toast_tx.send(format!("Restart '{id}' HTTP {}", r.status()));
                                }
                                Err(e) => {
                                    let _ = toast_tx.send(format!("Restart '{id}': {e}"));
                                }
                            }
                        }
                        UiAction::EdgePost { path, label } => {
                            let url = format!("{base_act}{path}");
                            match client.post(&url).json(&json!({})).send() {
                                Ok(r) => {
                                    let body: Value = r.json().unwrap_or(Value::Null);
                                    let msg = body
                                        .get("message")
                                        .and_then(|v| v.as_str())
                                        .map(|s| s.to_string())
                                        .unwrap_or(label);
                                    let _ = toast_tx.send(msg);
                                    should_refresh = true;
                                }
                                Err(e) => {
                                    let _ = toast_tx.send(format!("{label}: {e}"));
                                }
                            }
                        }
                    }

                    if should_refresh {
                        let target = snap_act.lock().target.clone();
                        let extra = polls_act.lock().clone();
                        refresh_snapshot(&client, &base_act, &snap_act, &target, &extra);
                        let _ = wake_poll_tx.try_send(());
                    }
                    if let Some(w) = waker_act.lock().as_ref() {
                        w.wake();
                    }
                }
            })
            .ok();

        Self {
            snapshot,
            toasts: toast_rx,
            base_url: base_url.trim_end_matches('/').to_string(),
            tx,
            active_polls,
            fast_poll_method,
            poll_interval_ms,
            waker,
            stop,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn attach_waker(&self, waker: Option<Waker>) {
        *self.waker.lock() = waker;
    }

    pub fn set_poll_interval_ms(&self, ms: u64) {
        self.poll_interval_ms.store(ms.max(500), Ordering::Relaxed);
    }

    pub fn set_active_polls(&self, methods: Vec<(Option<String>, String)>) {
        *self.active_polls.lock() = methods;
    }

    pub fn set_fast_poll(&self, method: Option<String>) {
        *self.fast_poll_method.lock() = method;
    }

    pub fn refresh_now(&self) {
        let _ = self.tx.try_send(UiAction::RefreshNow);
    }

    pub fn set_target(&self, target: impl Into<String>) {
        let _ = self.tx.try_send(UiAction::SetTarget(target.into()));
    }

    pub fn call_rpc(
        &self,
        method: impl Into<String>,
        params: Value,
        toast_ok: Option<String>,
        refresh_after: bool,
    ) {
        self.call_rpc_on(None, method, params, toast_ok, refresh_after);
    }

    pub fn call_rpc_on(
        &self,
        target_node: Option<String>,
        method: impl Into<String>,
        params: Value,
        toast_ok: Option<String>,
        refresh_after: bool,
    ) {
        let _ = self.tx.try_send(UiAction::CallRpc {
            target_node,
            method: method.into(),
            params,
            toast_ok,
            refresh_after,
        });
    }

    #[allow(dead_code)]
    pub fn custom_rpc(&self, method: impl Into<String>, params: Value) {
        self.custom_rpc_on(None, method, params);
    }

    pub fn custom_rpc_on(
        &self,
        target_node: Option<String>,
        method: impl Into<String>,
        params: Value,
    ) {
        let _ = self.tx.try_send(UiAction::CustomRpc {
            target_node,
            method: method.into(),
            params,
        });
    }

    pub fn toggle_module(&self, id: impl Into<String>, enabled: bool) {
        self.toggle_module_on(None, id, enabled);
    }

    pub fn toggle_module_on(
        &self,
        target_node: Option<String>,
        id: impl Into<String>,
        enabled: bool,
    ) {
        let _ = self.tx.try_send(UiAction::ToggleModule {
            target_node,
            id: id.into(),
            enabled,
        });
    }

    #[allow(dead_code)]
    pub fn restart_module(&self, id: impl Into<String>) {
        self.restart_module_on(None, id);
    }

    pub fn restart_module_on(&self, target_node: Option<String>, id: impl Into<String>) {
        let _ = self.tx.try_send(UiAction::RestartModule {
            target_node,
            id: id.into(),
        });
    }

    pub fn edge_post(&self, path: impl Into<String>, label: impl Into<String>) {
        let _ = self.tx.try_send(UiAction::EdgePost {
            path: path.into(),
            label: label.into(),
        });
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn mock(initial: UiSnapshot) -> (Self, Receiver<UiAction>) {
        let (tx, rx) = unbounded::<UiAction>();
        let (_toast_tx, toast_rx) = unbounded::<String>();
        let handle = Self {
            snapshot: Arc::new(Mutex::new(initial)),
            toasts: toast_rx,
            base_url: "http://127.0.0.1:0".to_string(),
            tx,
            active_polls: Arc::new(Mutex::new(Vec::new())),
            fast_poll_method: Arc::new(Mutex::new(None)),
            poll_interval_ms: Arc::new(AtomicU64::new(5000)),
            waker: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
        };
        (handle, rx)
    }
}

fn resolve_target_endpoint(
    base: &str,
    snap: &UiSnapshot,
    target_node: Option<&str>,
) -> (String, String, bool) {
    let eff = target_node.unwrap_or(snap.target.as_str()).trim();
    if eff.is_empty() || eff.eq_ignore_ascii_case("local") {
        return (base.to_string(), "local".to_string(), false);
    }
    if let Some(p) = snap.peers.iter().find(|p| {
        p.name.eq_ignore_ascii_case(eff)
            || p.address == eff
            || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(eff))
    }) {
        let port = if p.port == 0 { 7472 } else { p.port };
        return (format!("http://{}:{port}", p.address), p.name.clone(), true);
    }
    (base.to_string(), eff.to_string(), false)
}

fn refresh_peer_manifest(
    client: &reqwest::blocking::Client,
    node_base: &str,
    peer_name: &str,
    shared: &Arc<Mutex<UiSnapshot>>,
) {
    if let Ok(resp) = client.get(format!("{node_base}/hrpc/v1/manifest")).send()
        && resp.status().is_success()
        && let Ok(manifest) = resp.json::<NodeManifest>()
    {
        let caps: Vec<String> = manifest
            .modules
            .iter()
            .filter(|m| m.enabled)
            .flat_map(|m| m.capabilities.iter().cloned())
            .collect();
        let mut s = shared.lock();
        if let Some(p) = s.peers.iter_mut().find(|p| {
            p.name.eq_ignore_ascii_case(peer_name)
                || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(peer_name))
        }) {
            p.capabilities = caps;
            p.modules = manifest.modules;
        }
    }
}

fn call_rpc(
    client: &reqwest::blocking::Client,
    base: &str,
    target: &str,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let req = RpcRequest {
        target: target.to_string(),
        method: method.to_string(),
        params,
    };
    let resp = client
        .post(format!("{base}/hrpc/v1/call"))
        .json(&req)
        .send()
        .map_err(|e| format!("{e}"))?;
    let body: RpcResponse = resp.json().map_err(|e| format!("bad JSON: {e}"))?;
    if body.ok {
        Ok(body.result)
    } else {
        Err(body.error.unwrap_or_else(|| "RPC failed".into()))
    }
}

fn refresh_snapshot(
    client: &reqwest::blocking::Client,
    base: &str,
    shared: &Arc<Mutex<UiSnapshot>>,
    target: &str,
    extra_methods: &[(Option<String>, String)],
) {
    let edge = match client.get(format!("{base}/edge/v1/status")).send() {
        Ok(r) if r.status().is_success() => r.json::<EdgeStatus>().ok(),
        Ok(r) => {
            let mut s = shared.lock();
            s.online = false;
            s.last_error = Some(format!("Edge HTTP {}", r.status()));
            return;
        }
        Err(e) => {
            let mut s = shared.lock();
            s.online = false;
            s.last_error = Some(format!("Edge offline: {e}"));
            return;
        }
    };

    let peers: Vec<PeerInfo> = client
        .get(format!("{base}/hrpc/v1/peers"))
        .send()
        .ok()
        .and_then(|r| r.json().ok())
        .unwrap_or_default();

    let is_local = target.is_empty() || target.eq_ignore_ascii_case("local");
    let peer_addr = if is_local {
        base.to_string()
    } else {
        peers
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(target) || p.address == target)
            .map(|p| {
                let port = if p.port == 0 { 7472 } else { p.port };
                format!("http://{}:{port}", p.address)
            })
            .unwrap_or_else(|| base.to_string())
    };

    let manifest: Option<NodeManifest> = client
        .get(format!("{peer_addr}/hrpc/v1/manifest"))
        .send()
        .ok()
        .and_then(|r| r.json().ok());

    let modules: Vec<ModuleStatus> = if is_local {
        client
            .get(format!("{base}/hrpc/v1/modules"))
            .send()
            .ok()
            .and_then(|r| r.json().ok())
            .unwrap_or_default()
    } else {
        manifest
            .as_ref()
            .map(|m| m.modules.clone())
            .unwrap_or_default()
    };

    let is_mod_on = |id: &str| modules.iter().any(|m| m.id == id && m.enabled);
    let mut fetched: Vec<(String, Value)> = Vec::new();

    if is_mod_on("telemetry")
        && let Ok(v) = call_rpc(client, base, target, "telemetry.snapshot", json!({}))
    {
        fetched.push(("telemetry.snapshot".into(), v));
    }
    if is_mod_on("power")
        && let Ok(v) = call_rpc(client, base, target, "power.status", json!({}))
    {
        fetched.push(("power.status".into(), v));
    }
    if is_mod_on("tuning")
        && let Ok(v) = call_rpc(client, base, target, "tuning.status", json!({}))
    {
        fetched.push(("tuning.status".into(), v));
    }

    for (target_node, method) in extra_methods {
        let cache_key = UiSnapshot::rpc_cache_key(target_node.as_deref(), method);
        if fetched.iter().any(|(k, _)| k == &cache_key) {
            continue;
        }
        match target_node {
            None => {
                let mod_prefix = method.split('.').next().unwrap_or("");
                if !mod_prefix.is_empty() && !is_mod_on(mod_prefix) {
                    continue;
                }
                if let Ok(v) = call_rpc(client, base, target, method, json!({})) {
                    fetched.push((cache_key, v));
                }
            }
            Some(peer_name) => {
                if let Ok(v) = call_rpc(client, base, peer_name, method, json!({})) {
                    fetched.push((cache_key, v));
                }
            }
        }
    }

    let mut s = shared.lock();
    s.online = true;
    s.last_error = None;
    s.edge = edge;
    s.manifest = manifest;
    s.modules = modules;
    s.peers = peers;
    for (k, v) in fetched {
        s.rpc_cache.insert(k, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_peer(name: &str, addr: &str) -> PeerInfo {
        PeerInfo {
            name: name.into(),
            address: addr.into(),
            os: "windows".into(),
            online: true,
            source: "tailscale".into(),
            aliases: vec![],
            node_id: Some("peer-1".into()),
            port: hrpc_proto::DEFAULT_EDGE_PORT,
            rtt_ms: Some(5),
            capabilities: vec![],
            modules: vec![],
            update: None,
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: Default::default(),
            tags: vec![],
            hub_priority: None,
        }
    }

    #[test]
    fn rewrites_loopback_urls_to_remote_peer_and_local_fleet_address() {
        let mut rog_serve = std::collections::BTreeMap::new();
        rog_serve.insert(8188, "https://rog-flow.tail56c836.ts.net/".to_string());
        let mut rog = sample_peer("ROG_Flow", "100.104.85.38");
        rog.dns_name = Some("rog-flow.tail56c836.ts.net".into());
        rog.serve_routes = rog_serve;

        let snap = UiSnapshot {
            online: true,
            target: "local".into(),
            manifest: Some(NodeManifest {
                protocol_version: 1,
                node_id: "self-1".into(),
                hostname: "JASPERS_PC".into(),
                os: "windows".into(),
                arch: "x86_64".into(),
                slot: hrpc_proto::SlotId::A,
                role: hrpc_proto::SlotRole::Active,
                daemon_version: "0.1.0".into(),
                pid: 1,
                rss_bytes: 1024,
                uptime_secs: 1,
                tags: vec![],
                hardware: Default::default(),
                modules: vec![],
                update: None,
                fleet_address: Some("100.89.33.22".into()),
                fleet_dns_name: Some("jaspers-pc.tail56c836.ts.net".into()),
                serve_routes: Default::default(),
                workload_quiesced: false,
                workload_reason: None,
                hub_priority: None,
            }),
            peers: vec![rog],
            ..Default::default()
        };

        assert_eq!(
            snap.rewrite_loopback_url("http://127.0.0.1:8188", Some("ROG_Flow")),
            "https://rog-flow.tail56c836.ts.net/"
        );
        assert_eq!(
            snap.rewrite_loopback_url("http://localhost:8188/", None),
            "http://jaspers-pc.tail56c836.ts.net:8188/"
        );
        assert_eq!(
            snap.fleet_proxy_url(Some("ROG_Flow"), "lmchat", "/", "http://127.0.0.1:7472"),
            "http://rog-flow.tail56c836.ts.net:7472/proxy/lmchat/"
        );
        assert_eq!(
            snap.fleet_proxy_url(None, "openai", "/v1", "http://127.0.0.1:7472"),
            "http://jaspers-pc.tail56c836.ts.net:7472/proxy/openai/v1"
        );

        let fallback = UiSnapshot::default();
        assert_eq!(
            fallback.fleet_edge_base_url(None, "http://127.0.0.1:7472/"),
            "http://127.0.0.1:7472"
        );
    }
}
