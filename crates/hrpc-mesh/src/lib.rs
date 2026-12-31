//! Lightweight HRPC peer discovery (Tailscale + static peers) and transparent RPC routing.

use hrpc_core::StaticPeerConfig;
use hrpc_proto::{NodeManifest, PeerInfo, RpcRequest, RpcResponse, DEFAULT_EDGE_PORT};
use parking_lot::RwLock;
use serde_json::Value;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type PeerTable = Arc<RwLock<Vec<PeerInfo>>>;

static SELF_FLEET_ADDR: RwLock<Option<String>> = RwLock::new(None);

/// Returns this node's cached fleet (Tailscale) IP address, if discovered.
pub fn cached_self_address() -> Option<String> {
    SELF_FLEET_ADDR.read().clone()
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
        });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn discover_tailscale_candidates() -> Vec<PeerInfo> {
    #[cfg(target_os = "macos")]
    let bins = [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/usr/local/bin/tailscale",
        "/opt/homebrew/bin/tailscale",
        "tailscale",
    ];
    #[cfg(not(target_os = "macos"))]
    let bins = ["tailscale"];

    for bin in bins {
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

type PeerUpdateFingerprint = (String, Option<String>, Vec<String>, Option<String>);

pub fn spawn_discovery_loop_with_hook(
    peers: PeerTable,
    enable_tailscale: bool,
    static_peers: Vec<StaticPeerConfig>,
    on_peer_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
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
                    Some((
                        nid,
                        upd.and_then(|u| u.verified_sha.clone()),
                        q,
                        upd.map(|u| u.git_sha.clone()),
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
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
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
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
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
}
