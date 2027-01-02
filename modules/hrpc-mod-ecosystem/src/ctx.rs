//! Shared runtime context and atomic persistence helpers for all 10 ecosystem modules.

use hrpc_core::ModuleManager;
use hrpc_mesh::PeerTable;
use hrpc_proto::PeerInfo;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn epoch_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn state_dir() -> PathBuf {
    hrpc_hal::data_dir().join("state")
}

/// On macOS, keeps heavy spools and rolling journals strictly on `/Volumes/External/hrpc`
/// when the external SSD is mounted so the internal SSD sees zero wear.
pub fn preferred_spool_dir(sub: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let ext = PathBuf::from("/Volumes/External/hrpc");
        if ext.is_dir() {
            return ext.join(sub);
        }
    }
    hrpc_hal::data_dir().join(sub)
}

pub fn load_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_json<T: Serialize>(path: &Path, val: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(val).map_err(|e| format!("serialize json: {e}"))?;
    fs::write(&tmp, body).map_err(|e| format!("write temp {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("commit {}: {e}", path.display()))
}

pub fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

pub fn make_short_id(input: &str) -> String {
    let h = blake3::hash(input.as_bytes()).to_hex();
    h[..12].to_string()
}

pub fn http_client(timeout_ms: u64) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(timeout_ms.max(500)))
        .build()
        .map_err(|e| format!("build http client: {e}"))
}

fn peer_matches_name(p: &PeerInfo, needle: &str) -> bool {
    p.node_id.as_deref() == Some(needle)
        || p.name.eq_ignore_ascii_case(needle)
        || p.address.eq_ignore_ascii_case(needle)
        || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(needle))
        || p.dns_name.as_deref().is_some_and(|d| {
            d.eq_ignore_ascii_case(needle)
                || d.split('.')
                    .next()
                    .is_some_and(|short| short.eq_ignore_ascii_case(needle))
        })
}

/// Shared handle passed to every ecosystem `HrpcModule`.
#[derive(Clone)]
pub struct EcosystemContext {
    pub node_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub modules: Arc<ModuleManager>,
    pub peers: PeerTable,
    pub rt: tokio::runtime::Handle,
    pub is_busy: Arc<dyn Fn() -> bool + Send + Sync>,
    pub is_active: Arc<AtomicBool>,
}

impl EcosystemContext {
    pub fn busy(&self) -> bool {
        (self.is_busy)()
    }

    pub fn active(&self) -> bool {
        self.is_active.load(Ordering::Relaxed)
    }

    pub fn call_local(&self, method: &str, params: Value) -> Result<Value, String> {
        let resp = self.modules.dispatch_rpc(method, params);
        if resp.ok {
            Ok(resp.result)
        } else {
            Err(resp.error.unwrap_or_else(|| format!("rpc {method} failed")))
        }
    }

    pub fn local_enabled_modules(&self) -> Vec<String> {
        self.modules
            .list_statuses()
            .into_iter()
            .filter(|m| m.enabled)
            .map(|m| m.id)
            .collect()
    }

    pub fn local_has_module(&self, id: &str) -> bool {
        self.modules.is_registered(id)
            && self
                .modules
                .list_statuses()
                .iter()
                .any(|m| m.id == id && m.enabled)
    }

    pub fn all_peers(&self) -> Vec<PeerInfo> {
        self.peers.read().clone()
    }

    /// Online peers deduplicated by `node_id` (falling back to lowercase name).
    pub fn online_peers(&self) -> Vec<PeerInfo> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for p in self.peers.read().iter() {
            if !p.online {
                continue;
            }
            if let Some(ref nid) = p.node_id
                && nid == &self.node_id
            {
                continue;
            }
            if p.name.eq_ignore_ascii_case(&self.hostname)
                || p.aliases
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(&self.hostname))
            {
                continue;
            }
            let key = p
                .node_id
                .clone()
                .unwrap_or_else(|| p.name.to_ascii_lowercase());
            if seen.insert(key) {
                out.push(p.clone());
            }
        }
        out
    }

    pub fn resolve_peer(&self, name_or_id: &str) -> Option<PeerInfo> {
        let needle = name_or_id.trim();
        let all = self.peers.read();
        // 1. Exact node_id match (preferring online).
        if let Some(p) = all
            .iter()
            .find(|p| p.online && p.node_id.as_deref() == Some(needle))
        {
            return Some(p.clone());
        }
        // 2. Case-insensitive hostname/alias/dns match preferring online.
        if let Some(p) = all.iter().find(|p| p.online && peer_matches_name(p, needle)) {
            return Some(p.clone());
        }
        // 3. Offline fallback match (useful for wake_broker / doctor).
        all.iter().find(|p| peer_matches_name(p, needle)).cloned()
    }

    pub fn peer_has_module(p: &PeerInfo, module_id: &str) -> bool {
        p.modules.iter().any(|m| m.enabled && m.id == module_id)
    }

    pub fn find_peer_with_module(&self, module_id: &str) -> Option<PeerInfo> {
        self.online_peers()
            .into_iter()
            .find(|p| Self::peer_has_module(p, module_id))
    }

    pub fn call_peer(
        &self,
        peer_name_or_id: &str,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let peer = self
            .resolve_peer(peer_name_or_id)
            .ok_or_else(|| format!("peer '{peer_name_or_id}' not found"))?;
        if !peer.online {
            return Err(format!("peer '{}' is offline", peer.name));
        }
        let url = format!("http://{}:{}/hrpc/v1/call", peer.address, peer.port);
        let body = json!({
            "target": "local",
            "method": method,
            "params": params,
        });
        let do_req = move || -> Result<Value, String> {
            let client = http_client(timeout_ms)?;
            let resp = client
                .post(&url)
                .json(&body)
                .send()
                .map_err(|e| format!("peer call {url} {method}: {e}"))?;
            let v: Value = resp
                .json()
                .map_err(|e| format!("bad peer json from {url}: {e}"))?;
            if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                Ok(v.get("result").cloned().unwrap_or(Value::Null))
            } else {
                Err(v
                    .get("error")
                    .and_then(|x| x.as_str())
                    .unwrap_or("peer rpc failed")
                    .to_string())
            }
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(do_req)
        } else {
            do_req()
        }
    }

    pub fn call_target(
        &self,
        target: &str,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let t = target.trim();
        if t.is_empty()
            || t.eq_ignore_ascii_case("local")
            || t.eq_ignore_ascii_case(&self.hostname)
            || t == self.node_id
        {
            self.call_local(method, params)
        } else {
            self.call_peer(t, method, params, timeout_ms)
        }
    }

    pub fn emit_wire(&self, code: &str, priority: &str, body: &str) {
        let _ = self.call_local(
            "wire.emit",
            json!({
                "code": code,
                "priority": priority,
                "body": truncate_str(body, 180),
                "channel": "system",
            }),
        );
    }

    pub fn post_http_json(
        &self,
        url: &str,
        body: &Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let url_owned = url.to_string();
        let body_owned = body.clone();
        let do_req = move || -> Result<Value, String> {
            let client = http_client(timeout_ms)?;
            let resp = client
                .post(&url_owned)
                .json(&body_owned)
                .send()
                .map_err(|e| format!("POST {url_owned}: {e}"))?;
            let status = resp.status();
            let text = resp
                .text()
                .map_err(|e| format!("read response from {url_owned}: {e}"))?;
            let parsed: Value = serde_json::from_str(&text)
                .unwrap_or_else(|_| json!({ "raw": truncate_str(&text, 2000) }));
            if !status.is_success() {
                return Err(format!("HTTP {status}: {}", truncate_str(&text, 300)));
            }
            Ok(parsed)
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(do_req)
        } else {
            do_req()
        }
    }
}

pub fn basic_descriptor(id: &str, name: &str, description: &str) -> hrpc_proto::ModuleDescriptor {
    hrpc_proto::ModuleDescriptor {
        id: id.to_string(),
        name: name.to_string(),
        category: "ecosystem".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        description: description.to_string(),
        exclusive_hardware: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn make_ctx(peers: Vec<PeerInfo>) -> EcosystemContext {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        EcosystemContext {
            node_id: "self_node".into(),
            hostname: "host-a".into(),
            os: "macos".into(),
            arch: "aarch64".into(),
            modules: Arc::new(ModuleManager::new(hrpc_proto::SlotRole::Active)),
            peers: Arc::new(parking_lot::RwLock::new(peers)),
            rt: rt.handle().clone(),
            is_busy: Arc::new(|| false),
            is_active: Arc::new(AtomicBool::new(true)),
        }
    }

    fn make_mac_peer(online: bool) -> PeerInfo {
        PeerInfo {
            name: "Example Mac mini".into(),
            address: "192.0.2.10".into(),
            os: "macos".into(),
            online,
            source: "tailscale".into(),
            aliases: vec![
                "mac-mini-m4".into(),
                "example-mac-mini.example.ts.net".into(),
                "example-mac-mini".into(),
            ],
            node_id: Some("hrpc_test_mac_node".into()),
            port: 1,
            rtt_ms: online.then_some(33),
            capabilities: Vec::new(),
            modules: Vec::new(),
            update: None,
            last_seen_epoch_s: None,
            dns_name: Some("example-mac-mini.example.ts.net".into()),
            serve_routes: BTreeMap::new(),
            tags: Vec::new(),
            hub_priority: None,
        }
    }

    #[test]
    fn resolve_peer_matches_online_and_offline_by_aliases_dns_name_and_id() {
        for online in [true, false] {
            let ctx = make_ctx(vec![make_mac_peer(online)]);
            for query in [
                "mac-mini-m4",
                "MAC-MINI-M4",
                "Example Mac mini",
                "example-mac-mini.example.ts.net",
                "example-mac-mini",
                "hrpc_test_mac_node",
            ] {
                let resolved = ctx.resolve_peer(query);
                assert!(
                    resolved.is_some(),
                    "expected query '{query}' (online={online}) to resolve peer"
                );
                assert_eq!(resolved.unwrap().node_id.as_deref(), Some("hrpc_test_mac_node"));
            }
            assert!(ctx.resolve_peer("nonexistent-peer").is_none());
        }
    }

    #[test]
    fn online_peers_skips_self_matched_via_alias() {
        let mut self_peer = make_mac_peer(true);
        self_peer.node_id = Some("other_id".into());
        self_peer.aliases.push("host-a".into());
        let ctx = make_ctx(vec![self_peer]);
        assert!(ctx.online_peers().is_empty());
    }
}
