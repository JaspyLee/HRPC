//! Lightweight HRPC peer discovery (Tailscale + static peers) and transparent RPC routing.

use hrpc_core::StaticPeerConfig;
use hrpc_proto::{NodeManifest, PeerInfo, RpcRequest, RpcResponse, DEFAULT_EDGE_PORT};
use parking_lot::RwLock;
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type PeerTable = Arc<RwLock<Vec<PeerInfo>>>;

static SELF_FLEET_ADDR: RwLock<Option<String>> = RwLock::new(None);
static SELF_FLEET_DNS: RwLock<Option<String>> = RwLock::new(None);
static SELF_SERVE_ROUTES: RwLock<BTreeMap<u16, String>> = RwLock::new(BTreeMap::new());

/// Returns this node's cached fleet (Tailscale) IP address, if discovered.
pub fn cached_self_address() -> Option<String> {
    SELF_FLEET_ADDR.read().clone()
}

/// Returns this node's cached Tailscale MagicDNS hostname (without trailing dot), if discovered.
pub fn cached_self_dns_name() -> Option<String> {
    SELF_FLEET_DNS.read().clone()
}

/// Returns this node's preferred fleet host (MagicDNS name if available, otherwise Tailscale IP).
pub fn cached_self_host() -> Option<String> {
    cached_self_dns_name().or_else(cached_self_address)
}

/// Returns a snapshot of this node's discovered `tailscale serve` HTTPS routes (`local_port -> https://...`).
pub fn cached_self_serve_routes() -> BTreeMap<u16, String> {
    SELF_SERVE_ROUTES.read().clone()
}

/// Returns the trusted Tailscale Serve HTTPS URL for a given local loopback port, if configured.
pub fn cached_self_serve_url(port: u16) -> Option<String> {
    SELF_SERVE_ROUTES.read().get(&port).cloned()
}

/// Parses `Self.TailscaleIPs` from `tailscale status --json`, preferring IPv4.
pub fn parse_tailscale_self_ip(raw_json: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw_json).ok()?;
    let ips = val.pointer("/Self/TailscaleIPs")?.as_array()?;
    let strs: Vec<&str> = ips
        .iter()
        .filter_map(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    strs.iter()
        .find(|s| !s.contains(':'))
        .or_else(|| strs.first())
        .map(|s| (*s).to_string())
}

/// Parses `Self.DNSName` from `tailscale status --json`, trimming any trailing dot.
pub fn parse_tailscale_self_dns(raw_json: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw_json).ok()?;
    let raw = val.pointer("/Self/DNSName")?.as_str()?.trim().trim_end_matches('.');
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

/// Parses `tailscale serve status --json` into `local_port -> https://...` routes.
pub fn parse_tailscale_serve_routes(raw_json: &str) -> BTreeMap<u16, String> {
    let mut routes = BTreeMap::new();
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return routes;
    };
    let Some(web) = val.get("Web").and_then(|v| v.as_object()) else {
        return routes;
    };
    for (host_port, cfg) in web {
        let Some(handlers) = cfg.get("Handlers").and_then(|v| v.as_object()) else {
            continue;
        };
        let (host, ext_port) = match host_port.rsplit_once(':') {
            Some((h, p)) => (h.trim().trim_end_matches('.'), p.trim()),
            None => (host_port.trim().trim_end_matches('.'), "443"),
        };
        if host.is_empty() {
            continue;
        }
        let base_https = if ext_port == "443" {
            format!("https://{host}")
        } else {
            format!("https://{host}:{ext_port}")
        };
        for (mount, h_val) in handlers {
            let Some(proxy) = h_val.get("Proxy").and_then(|v| v.as_str()) else {
                continue;
            };
            let trimmed = proxy
                .trim()
                .trim_start_matches("http://")
                .trim_start_matches("https://");
            let addr_part = trimmed.split('/').next().unwrap_or("");
            if let Some((p_host, p_port_str)) = addr_part.rsplit_once(':')
                && (p_host == "127.0.0.1" || p_host == "localhost" || p_host == "[::1]")
                && let Ok(local_port) = p_port_str.parse::<u16>()
            {
                let suffix = if mount == "/" || mount.is_empty() {
                    "/".to_string()
                } else {
                    format!("/{}", mount.trim_start_matches('/'))
                };
                routes.entry(local_port).or_insert_with(|| format!("{base_https}{suffix}"));
            }
        }
    }
    routes
}

/// Runs a single fast `tailscale status --json` probe to seed `cached_self_address()`.
pub fn refresh_self_address_now() -> Option<String> {
    let _ = discover_tailscale_candidates();
    cached_self_address()
}

pub fn new_peer_table() -> PeerTable {
    Arc::new(RwLock::new(Vec::new()))
}

fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parses `tailscale status --json` output into candidate peer records.
pub fn parse_tailscale_peers(raw_json: &str) -> Vec<PeerInfo> {
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return Vec::new();
    };
    let Some(peers) = val.get("Peer").and_then(|v| v.as_object()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (_key, p) in peers {
        let os = p
            .get("OS")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let online = p.get("Online").and_then(|v| v.as_bool()).unwrap_or(false);
        let name = p
            .get("HostName")
            .and_then(|v| v.as_str())
            .or_else(|| {
                p.get("DNSName")
                    .and_then(|v| v.as_str())
                    .map(|s| s.split('.').next().unwrap_or(s))
            })
            .unwrap_or("peer")
            .to_string();
        let Some(ip) = p
            .get("TailscaleIPs")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.iter().find_map(|x| x.as_str()))
        else {
            continue;
        };

        let dns_name = p
            .get("DNSName")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_end_matches('.').to_string())
            .filter(|s| !s.is_empty());

        out.push(PeerInfo {
            name,
            address: ip.to_string(),
            os,
            online,
            source: "tailscale".to_string(),
            aliases: Vec::new(),
            node_id: None,
            port: DEFAULT_EDGE_PORT,
            rtt_ms: None,
            capabilities: Vec::new(),
            modules: Vec::new(),
            update: None,
            last_seen_epoch_s: if online { Some(epoch_now()) } else { None },
            dns_name,
            serve_routes: BTreeMap::new(),
            tags: Vec::new(),
            hub_priority: None,
        });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn tailscale_cli_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/usr/local/bin/tailscale",
            "/opt/homebrew/bin/tailscale",
            "tailscale",
        ]
    }
    #[cfg(not(target_os = "macos"))]
    {
        &["tailscale"]
    }
}

fn used_serve_https_ports(raw_json: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return ports;
    };
    if let Some(web) = val.get("Web").and_then(|v| v.as_object()) {
        for host_port in web.keys() {
            if let Some((_, p)) = host_port.rsplit_once(':')
                && let Ok(port) = p.trim().parse::<u16>()
                && !ports.contains(&port)
            {
                ports.push(port);
            }
        }
    }
    if let Some(tcp) = val.get("TCP").and_then(|v| v.as_object()) {
        for k in tcp.keys() {
            if let Ok(port) = k.trim().parse::<u16>()
                && !ports.contains(&port)
            {
                ports.push(port);
            }
        }
    }
    ports
}

pub fn pick_available_https_serve_port(raw_json: &str, preferred: Option<u16>) -> Result<u16, String> {
    let used = used_serve_https_ports(raw_json);
    if let Some(p) = preferred {
        if !used.contains(&p) {
            return Ok(p);
        }
        return Err(format!("requested HTTPS serve port {p} is already in use"));
    }
    for candidate in [443u16, 8443u16, 10000u16] {
        if !used.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err("all standard Tailscale Serve HTTPS ports (443, 8443, 10000) are already occupied".into())
}

/// Ensures tailnet-only HTTPS (`tailscale serve`, never `funnel`) is enabled for `local_port`
/// without overwriting any existing HTTPS routes on this machine.
pub fn ensure_https_serve_for_port(
    local_port: u16,
    preferred_https_port: Option<u16>,
) -> Result<(u16, String, BTreeMap<u16, String>), String> {
    let _ = refresh_self_address_now();
    let existing_routes = cached_self_serve_routes();
    if let Some(existing_url) = existing_routes.get(&local_port) {
        let port = existing_url
            .trim_start_matches("https://")
            .split('/')
            .next()
            .and_then(|hp| hp.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()))
            .unwrap_or(443);
        return Ok((port, existing_url.clone(), existing_routes));
    }

    let mut last_err = "tailscale CLI not found".to_string();
    for bin in tailscale_cli_candidates() {
        let mut status_cmd = Command::new(bin);
        status_cmd.args(["serve", "status", "--json"]);
        hrpc_hal::hide_console_command(&mut status_cmd);
        let Ok(s_out) = status_cmd.output() else {
            continue;
        };
        let s_raw = if s_out.status.success() {
            String::from_utf8_lossy(&s_out.stdout).into_owned()
        } else {
            "{}".to_string()
        };
        let chosen = pick_available_https_serve_port(&s_raw, preferred_https_port)?;
        let target = format!("http://127.0.0.1:{local_port}");
        let https_arg = format!("--https={chosen}");
        let mut cmd = Command::new(bin);
        cmd.args(["serve", "--bg", &https_arg, &target]);
        hrpc_hal::hide_console_command(&mut cmd);
        let out = cmd
            .output()
            .map_err(|e| format!("failed to run {bin} serve: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            last_err = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("{bin} serve exited with {}", out.status)
            };
            continue;
        }
        let _ = refresh_self_address_now();
        let updated = cached_self_serve_routes();
        let url = updated.get(&local_port).cloned().unwrap_or_else(|| {
            let host = cached_self_dns_name().unwrap_or_else(hrpc_hal::hostname);
            if chosen == 443 {
                format!("https://{host}/")
            } else {
                format!("https://{host}:{chosen}/")
            }
        });
        return Ok((chosen, url, updated));
    }
    Err(last_err)
}

fn discover_tailscale_candidates() -> Vec<PeerInfo> {
    for bin in tailscale_cli_candidates() {
        let mut cmd = Command::new(bin);
        cmd.args(["status", "--json"]);
        hrpc_hal::hide_console_command(&mut cmd);
        let Ok(output) = cmd.output() else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let Ok(raw) = String::from_utf8(output.stdout) else {
            continue;
        };
        if serde_json::from_str::<Value>(&raw).is_ok() {
            if let Some(self_ip) = parse_tailscale_self_ip(&raw) {
                *SELF_FLEET_ADDR.write() = Some(self_ip);
            }
            if let Some(self_dns) = parse_tailscale_self_dns(&raw) {
                *SELF_FLEET_DNS.write() = Some(self_dns);
            }
            let mut serve_cmd = Command::new(bin);
            serve_cmd.args(["serve", "status", "--json"]);
            hrpc_hal::hide_console_command(&mut serve_cmd);
            if let Ok(s_out) = serve_cmd.output()
                && s_out.status.success()
                && let Ok(s_raw) = String::from_utf8(s_out.stdout)
            {
                *SELF_SERVE_ROUTES.write() = parse_tailscale_serve_routes(&s_raw);
            }
            return parse_tailscale_peers(&raw);
        }
    }
    Vec::new()
}

fn push_unique_alias(peer: &mut PeerInfo, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || peer.name.eq_ignore_ascii_case(trimmed) {
        return;
    }
    if !peer.aliases.iter().any(|a| a.eq_ignore_ascii_case(trimmed)) {
        peer.aliases.push(trimmed.to_string());
    }
}

pub fn merge_static_peers(candidates: &mut Vec<PeerInfo>, static_peers: &[StaticPeerConfig]) {
    for sp in static_peers {
        if let Some(existing) = candidates
            .iter_mut()
            .find(|p| p.address == sp.address && p.port == sp.port)
        {
            push_unique_alias(existing, &sp.name);
            for alias in &sp.aliases {
                push_unique_alias(existing, alias);
            }
        } else {
            let mut peer = PeerInfo {
                name: sp.name.clone(),
                address: sp.address.clone(),
                os: "unknown".into(),
                online: false,
                source: "static".into(),
                aliases: Vec::new(),
                node_id: None,
                port: sp.port,
                rtt_ms: None,
                capabilities: Vec::new(),
                modules: Vec::new(),
                update: None,
                last_seen_epoch_s: None,
                dns_name: None,
                serve_routes: BTreeMap::new(),
                tags: Vec::new(),
                hub_priority: None,
            };
            for alias in &sp.aliases {
                push_unique_alias(&mut peer, alias);
            }
            candidates.push(peer);
        }
    }
}

pub fn spawn_discovery_loop(
    peers: PeerTable,
    enable_tailscale: bool,
    static_peers: Vec<StaticPeerConfig>,
) {
    spawn_discovery_loop_with_hook(peers, enable_tailscale, static_peers, None);
}

type PeerUpdateFingerprint = (String, Option<String>, Vec<String>, Option<String>, Vec<(String, bool)>);

pub fn spawn_discovery_loop_with_hook(
    peers: PeerTable,
    enable_tailscale: bool,
    static_peers: Vec<StaticPeerConfig>,
    on_peer_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
) {
    spawn_discovery_loop_with_notify(
        peers,
        enable_tailscale,
        static_peers,
        on_peer_change,
        Arc::new(tokio::sync::Notify::new()),
    );
}

pub fn spawn_discovery_loop_with_notify(
    peers: PeerTable,
    enable_tailscale: bool,
    static_peers: Vec<StaticPeerConfig>,
    on_peer_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    refresh_notify: Arc<tokio::sync::Notify>,
) {
    spawn_discovery_loop_adaptive(
        peers,
        enable_tailscale,
        static_peers,
        on_peer_change,
        refresh_notify,
        None,
    );
}

pub fn spawn_discovery_loop_adaptive(
    peers: PeerTable,
    enable_tailscale: bool,
    static_peers: Vec<StaticPeerConfig>,
    on_peer_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    refresh_notify: Arc<tokio::sync::Notify>,
    is_busy: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
) {
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1200))
            .build()
            .ok();

        let mut prev_online_ids: Vec<String> = Vec::new();
        let mut prev_fingerprints: Vec<PeerUpdateFingerprint> = Vec::new();

        loop {
            let mut candidates = if enable_tailscale {
                tokio::task::spawn_blocking(discover_tailscale_candidates)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            merge_static_peers(&mut candidates, &static_peers);

            if let Some(ref c) = client {
                for peer in &mut candidates {
                    if peer.source == "tailscale" && !peer.online {
                        continue;
                    }
                    let url = format!("http://{}:{}/hrpc/v1/manifest", peer.address, peer.port);
                    let t0 = Instant::now();
                    if let Ok(resp) = c.get(&url).send().await
                        && resp.status().is_success()
                        && let Ok(manifest) = resp.json::<NodeManifest>().await
                    {
                        peer.online = true;
                        peer.rtt_ms = Some(t0.elapsed().as_millis() as u64);
                        push_unique_alias(peer, &manifest.hostname);
                        peer.node_id = Some(manifest.node_id);
                        peer.os = manifest.os;
                        if let Some(dns) = manifest.fleet_dns_name {
                            push_unique_alias(peer, &dns);
                            if let Some((short, _)) = dns.split_once('.') {
                                push_unique_alias(peer, short);
                            }
                            peer.dns_name = Some(dns);
                        }
                        if !manifest.serve_routes.is_empty() {
                            peer.serve_routes = manifest.serve_routes;
                        }
                        if !manifest.tags.is_empty() {
                            peer.tags = manifest.tags;
                        }
                        peer.hub_priority = manifest.hub_priority;
                        peer.last_seen_epoch_s = Some(epoch_now());
                        peer.capabilities = manifest
                            .modules
                            .iter()
                            .filter(|m| m.enabled)
                            .flat_map(|m| m.capabilities.iter().cloned())
                            .collect();
                        peer.modules = manifest.modules;
                        peer.update = manifest.update;
                    }
                }
            }

            let mut cur_online_ids: Vec<String> = candidates
                .iter()
                .filter(|p| p.online)
                .filter_map(|p| p.node_id.clone())
                .collect();
            cur_online_ids.sort();
            cur_online_ids.dedup();

            let mut cur_fingerprints: Vec<PeerUpdateFingerprint> = candidates
                .iter()
                .filter(|p| p.online)
                .filter_map(|p| {
                    let nid = p.node_id.clone()?;
                    let upd = p.update.as_ref();
                    let mut q = upd
                        .map(|u| u.quarantined_shas.clone())
                        .unwrap_or_default();
                    q.sort();
                    let mut mod_fp: Vec<(String, bool)> = p
                        .modules
                        .iter()
                        .map(|m| (m.id.clone(), m.enabled))
                        .collect();
                    mod_fp.sort();
                    Some((
                        nid,
                        upd.and_then(|u| u.verified_sha.clone()),
                        q,
                        upd.map(|u| u.git_sha.clone()),
                        mod_fp,
                    ))
                })
                .collect();
            cur_fingerprints.sort();

            let was_reconnect = prev_online_ids.is_empty() && !cur_online_ids.is_empty();
            let new_peer = cur_online_ids.iter().any(|id| !prev_online_ids.contains(id));
            let fp_changed = cur_fingerprints != prev_fingerprints;

            *peers.write() = candidates;

            if let Some(ref hook) = on_peer_change
                && (was_reconnect || new_peer || fp_changed)
            {
                hook(was_reconnect);
            }

            prev_online_ids = cur_online_ids;
            prev_fingerprints = cur_fingerprints;
            let sleep_secs = if is_busy.as_ref().is_some_and(|f| f()) {
                180
            } else {
                30
            };
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                _ = refresh_notify.notified() => {}
            }
        }
    });
}

/// Best-effort concurrent ping to every online peer so they immediately re-poll manifests
/// after a local module install, uninstall, enable, or disable.
pub async fn notify_peers_refresh(peers: &PeerTable) {
    let targets: Vec<(String, u16)> = peers
        .read()
        .iter()
        .filter(|p| p.online && p.port > 0)
        .map(|p| (p.address.clone(), p.port))
        .collect();
    if targets.is_empty() {
        return;
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return;
    };
    let mut handles = Vec::with_capacity(targets.len());
    for (addr, port) in targets {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            let url = format!("http://{addr}:{port}/hrpc/v1/peers/notify");
            let _ = c.post(&url).send().await;
        }));
    }
    for h in handles {
        let _ = h.await;
    }
}

pub fn select_peer(peers: &[PeerInfo], target: &str) -> Option<PeerInfo> {
    if let Some(cap) = target.strip_prefix("capability:") {
        return peers
            .iter()
            .find(|p| p.online && p.capabilities.iter().any(|c| c == cap))
            .cloned();
    }
    peers
        .iter()
        .find(|p| {
            p.online
                && (p.name.eq_ignore_ascii_case(target)
                    || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(target))
                    || p.node_id.as_deref() == Some(target)
                    || p.address == target)
        })
        .cloned()
}

pub async fn forward_rpc(peers: &PeerTable, target: &str, method: &str, params: Value) -> RpcResponse {
    let peer = {
        let guard = peers.read();
        select_peer(&guard, target)
    };
    let Some(peer) = peer else {
        return RpcResponse::err(format!("target peer '{target}' is not online with HRPC"));
    };

    let url = format!("http://{}:{}/hrpc/v1/call", peer.address, peer.port);
    let timeout = if method.starts_with("update.")
        || method.starts_with("ai.")
        || method.starts_with("lmrunner.")
        || method.starts_with("oem_updates.")
        || method.starts_with("asus_updates.")
        || method.starts_with("nvidia_updates.")
        || method.starts_with("lvfs_updates.")
        || method.starts_with("bazzite_updates.")
        || method.starts_with("macos_updates.")
        || method.starts_with("mac_gaming.")
    {
        Duration::from_secs(120)
    } else {
        Duration::from_secs(15)
    };
    let client = match reqwest::Client::builder()
        .timeout(timeout)
        .build()
    {
        Ok(c) => c,
        Err(e) => return RpcResponse::err(format!("http client: {e}")),
    };
    let req = RpcRequest {
        target: "local".to_string(),
        method: method.to_string(),
        params,
    };
    match client.post(&url).json(&req).send().await {
        Ok(resp) => match resp.json::<RpcResponse>().await {
            Ok(mut body) => {
                if body.handled_by.is_none() {
                    body.handled_by = Some(peer.name);
                }
                body
            }
            Err(e) => RpcResponse::err(format!("invalid peer response: {e}")),
        },
        Err(e) => RpcResponse::err(format!("peer call failed: {e}")),
    }
}

pub async fn forward_get_bytes(
    peers: &PeerTable,
    target: &str,
    endpoint_path: &str,
    query: &[(&str, &str)],
) -> Result<(u16, String, Vec<u8>), String> {
    let peer = {
        let guard = peers.read();
        select_peer(&guard, target)
    };
    let Some(peer) = peer else {
        return Err(format!("target peer '{target}' is not online with HRPC"));
    };

    let url = format!("http://{}:{}{}", peer.address, peer.port, endpoint_path);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .get(&url)
        .query(query)
        .send()
        .await
        .map_err(|e| format!("peer GET failed: {e}"))?;
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("peer body read failed: {e}"))?
        .to_vec();
    Ok((status, content_type, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tailscale_json_and_matches_capability() {
        let sample = r#"{
            "Peer": {
                "a": {
                    "HostName": "edge-mac",
                    "OS": "macOS",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.10"]
                },
                "b": {
                    "HostName": "handheld",
                    "OS": "linux",
                    "Online": false,
                    "TailscaleIPs": ["100.64.0.11"]
                }
            }
        }"#;
        let mut peers = parse_tailscale_peers(sample);
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].name, "edge-mac");
        peers[0].capabilities.push("openai_compat".into());
        assert_eq!(
            select_peer(&peers, "capability:openai_compat").unwrap().name,
            "edge-mac"
        );
        assert!(select_peer(&peers, "handheld").is_none());
    }

    #[test]
    fn merges_static_peer_aliases_and_matches_manifest_hostname() {
        let mut peers = vec![PeerInfo {
            name: "jaspers-pc".into(),
            address: "100.89.33.22".into(),
            os: "windows".into(),
            online: true,
            source: "tailscale".into(),
            aliases: Vec::new(),
            node_id: Some("hrpc_abc".into()),
            port: DEFAULT_EDGE_PORT,
            rtt_ms: Some(2),
            capabilities: Vec::new(),
            modules: Vec::new(),
            update: None,
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: BTreeMap::new(),
            tags: Vec::new(),
            hub_priority: None,
        }];
        merge_static_peers(
            &mut peers,
            &[StaticPeerConfig {
                name: "pc-9800x3d-5070".into(),
                address: "100.89.33.22".into(),
                port: DEFAULT_EDGE_PORT,
                aliases: vec!["x3d-host".into()],
            }],
        );
        push_unique_alias(&mut peers[0], "JASPERS_PC");
        assert_eq!(peers.len(), 1);
        assert_eq!(
            select_peer(&peers, "pc-9800x3d-5070").unwrap().address,
            "100.89.33.22"
        );
        assert_eq!(
            select_peer(&peers, "jaspers_pc").unwrap().address,
            "100.89.33.22"
        );
        assert_eq!(
            select_peer(&peers, "x3d-host").unwrap().address,
            "100.89.33.22"
        );
    }

    #[test]
    fn forward_get_bytes_errors_for_offline_peer() {
        let peers = new_peer_table();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(forward_get_bytes(
                &peers,
                "nonexistent-peer",
                "/hrpc/v1/ai/preview",
                &[("path", "test.png")],
            ))
            .unwrap_err();
        assert!(err.contains("not online"));
    }

    #[test]
    fn parses_tailscale_self_ipv4() {
        let sample = r#"{
            "Self": { "TailscaleIPs": ["fd7a:115c:a1e0::5901:2191", "100.89.33.22"] }
        }"#;
        assert_eq!(parse_tailscale_self_ip(sample).as_deref(), Some("100.89.33.22"));
        let ipv6_only = r#"{ "Self": { "TailscaleIPs": ["fd7a:115c:a1e0::1"] } }"#;
        assert_eq!(
            parse_tailscale_self_ip(ipv6_only).as_deref(),
            Some("fd7a:115c:a1e0::1")
        );
        assert_eq!(parse_tailscale_self_ip("{}"), None);
    }

    #[test]
    fn parses_tailscale_self_dns_and_serve_routes() {
        let status_json = r#"{
            "Self": { "DNSName": "jaspers-pc.tail56c836.ts.net." }
        }"#;
        assert_eq!(
            parse_tailscale_self_dns(status_json).as_deref(),
            Some("jaspers-pc.tail56c836.ts.net")
        );
        let serve_json = r#"{
            "Web": {
                "jaspers-pc.tail56c836.ts.net:443": {
                    "Handlers": {
                        "/": { "Proxy": "http://127.0.0.1:8188" }
                    }
                },
                "jaspers-pc.tail56c836.ts.net:8443": {
                    "Handlers": {
                        "/": { "Proxy": "http://localhost:8089" }
                    }
                }
            }
        }"#;
        let routes = parse_tailscale_serve_routes(serve_json);
        assert_eq!(
            routes.get(&8188).map(String::as_str),
            Some("https://jaspers-pc.tail56c836.ts.net/")
        );
        assert_eq!(
            routes.get(&8089).map(String::as_str),
            Some("https://jaspers-pc.tail56c836.ts.net:8443/")
        );
    }

    #[test]
    fn pick_available_https_serve_port_avoids_existing_routes() {
        assert_eq!(pick_available_https_serve_port("{}", None).unwrap(), 443);
        let p443 = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"a.ts.net:443":{"Handlers":{}}}}"#;
        assert_eq!(pick_available_https_serve_port(p443, None).unwrap(), 8443);
        let both = r#"{"TCP":{"443":{"HTTPS":true},"8443":{"HTTPS":true}},"Web":{"a.ts.net:443":{},"a.ts.net:8443":{}}}"#;
        assert_eq!(pick_available_https_serve_port(both, None).unwrap(), 10000);
        assert!(pick_available_https_serve_port(both, Some(443)).is_err());
        let all = r#"{"TCP":{"443":{},"8443":{},"10000":{}}}"#;
        assert!(pick_available_https_serve_port(all, None).is_err());
    }
}
