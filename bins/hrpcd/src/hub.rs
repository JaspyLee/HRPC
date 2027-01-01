//! Centralized HRPC Fleet Hub election & single-request overview API.
//!
//! Deterministic priority election guarantees zero single-point-of-failure:
//! - Explicit `[web] hub_priority = <u32>` in `hrpc.toml` wins first (lower = higher priority).
//! - Default role priority chain:
//!   10 = Primary Hub (`hub-primary` / `z13` / `ai-director` tag or `rog-flow`/`z13` hostname)
//!   20 = Fallback #1 (`hub-fallback` / `rpi` / `headless` / `off-grid` tag or Linux ARM64)
//!   30 = Fallback #2 (`macos`)
//!   40 = Standard desktop/server (`windows`/`linux`)
//!   60 = Handheld / battery (`handheld` / `ally` / `bazzite`)
//!
//! Every node runs the exact same stateless election and serves the Fleet Hub at `/`.
//! Classic single-node view remains at `/node`.

use crate::DaemonState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use hrpc_proto::PeerInfo;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeWebLinks {
    pub base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comfyui: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lmchat: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub games: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mesh: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lite: Option<String>,
    pub modules: String,
    pub node_view: String,
    pub setup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HubChainMember {
    pub node_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    pub online: bool,
    pub is_self: bool,
    pub is_leader: bool,
    pub priority: u32,
    pub rank: usize,
    pub failover_role: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubElection {
    pub leader: Option<HubChainMember>,
    pub is_self_leader: bool,
    pub chain: Vec<HubChainMember>,
}

/// Computes deterministic Hub election priority (lower value = higher priority).
pub fn effective_hub_priority(
    explicit: Option<u32>,
    hostname: &str,
    os: &str,
    arch: &str,
    tags: &[String],
) -> u32 {
    if let Some(p) = explicit
        && p > 0
    {
        return p;
    }
    let h = hostname.trim().to_ascii_lowercase();
    let os_low = os.trim().to_ascii_lowercase();
    let arch_low = arch.trim().to_ascii_lowercase();
    let has_tag = |needle: &str| {
        tags.iter()
            .any(|t| t.trim().eq_ignore_ascii_case(needle))
    };

    if has_tag("hub-primary")
        || has_tag("z13")
        || has_tag("ai-director")
        || h.contains("rog-flow")
        || h.contains("rog_flow")
        || h.contains("z13")
    {
        return 10;
    }
    if has_tag("hub-fallback")
        || has_tag("rpi")
        || has_tag("headless")
        || has_tag("off-grid")
        || (os_low == "linux" && arch_low == "aarch64")
    {
        return 20;
    }
    if os_low == "macos" {
        return 30;
    }
    if has_tag("handheld")
        || has_tag("ally")
        || has_tag("bazzite")
        || h.contains("bazzite")
        || h.contains("ally")
    {
        return 60;
    }
    40
}

fn trim_slash(s: &str) -> &str {
    s.trim_end_matches('/')
}

pub fn resolve_base_url(
    address: &str,
    dns_name: Option<&str>,
    port: u16,
    serve_routes: &BTreeMap<u16, String>,
) -> String {
    if let Some(u) = serve_routes.get(&7472) {
        let clean = trim_slash(u);
        if !clean.is_empty() {
            return clean.to_string();
        }
    }
    let host = dns_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| address.trim());
    if host.is_empty() {
        return String::new();
    }
    format!("http://{host}:{port}")
}

pub fn resolve_node_links(
    address: &str,
    dns_name: Option<&str>,
    port: u16,
    serve_routes: &BTreeMap<u16, String>,
    enabled_mods: &[String],
    target_query: &str,
) -> NodeWebLinks {
    let base = resolve_base_url(address, dns_name, port, serve_routes);
    let host = dns_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| address.trim());
    let has = |id: &str| enabled_mods.iter().any(|m| m == id);

    let comfyui = if has("ai") {
        serve_routes
            .get(&8188)
            .map(|u| format!("{}/", trim_slash(u)))
            .or_else(|| {
                if host.is_empty() {
                    None
                } else {
                    Some(format!("http://{host}:8188/"))
                }
            })
    } else {
        None
    };
    let models = if has("ai") {
        Some(format!("{base}/models"))
    } else {
        None
    };
    let lmchat = if has("lmrunner") {
        serve_routes
            .get(&8089)
            .map(|u| format!("{}/", trim_slash(u)))
            .or_else(|| Some(format!("{base}/proxy/lmchat/")))
    } else {
        None
    };
    let games = if has("library") {
        Some(format!("{base}/games"))
    } else {
        None
    };
    let mesh = if has("lora_mesh") {
        Some(format!("{base}/mesh"))
    } else {
        None
    };
    let lite = if has("lora_mesh") {
        Some(format!("{base}/m"))
    } else {
        None
    };
    let modules = if target_query == "local" {
        "/modules".to_string()
    } else {
        format!("/modules?target={}", urlencoding_simple(target_query))
    };
    let node_view = format!("{base}/node");
    let setup = format!("{base}/setup");

    NodeWebLinks {
        base,
        comfyui,
        models,
        lmchat,
        games,
        mesh,
        lite,
        modules,
        node_view,
        setup,
    }
}

fn urlencoding_simple(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn elect_from_candidates(mut candidates: Vec<HubChainMember>) -> HubElection {
    candidates.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| {
                a.hostname
                    .to_ascii_lowercase()
                    .cmp(&b.hostname.to_ascii_lowercase())
            })
            .then_with(|| a.node_id.cmp(&b.node_id))
    });

    let leader_idx = candidates.iter().position(|c| c.online);
    for (idx, member) in candidates.iter_mut().enumerate() {
        member.rank = idx + 1;
        member.failover_role = if idx == 0 {
            "Primary Hub".to_string()
        } else {
            format!("Fallback #{idx}")
        };
        member.is_leader = leader_idx == Some(idx);
    }

    let leader = leader_idx.map(|i| candidates[i].clone());
    let is_self_leader = leader.as_ref().is_some_and(|l| l.is_self);
    HubElection {
        leader,
        is_self_leader,
        chain: candidates,
    }
}

fn infer_arch(p: &PeerInfo) -> String {
    if p.tags.iter().any(|t| t.eq_ignore_ascii_case("aarch64") || t.eq_ignore_ascii_case("arm64"))
        || p.name.to_ascii_lowercase().contains("rpi")
        || p.os.eq_ignore_ascii_case("macos")
    {
        "aarch64".to_string()
    } else {
        "x86_64".to_string()
    }
}

pub fn is_hrpc_peer(p: &PeerInfo) -> bool {
    p.node_id.is_some() || !p.modules.is_empty() || !p.capabilities.is_empty()
}

pub fn compute_hub_election(st: &DaemonState) -> HubElection {
    let self_addr = hrpc_mesh::cached_self_address().unwrap_or_else(|| "127.0.0.1".into());
    let self_dns = hrpc_mesh::cached_self_dns_name();
    let self_routes = hrpc_mesh::cached_self_serve_routes();
    let self_url = resolve_base_url(
        &self_addr,
        self_dns.as_deref(),
        hrpc_proto::DEFAULT_EDGE_PORT,
        &self_routes,
    );

    let mut candidates = vec![HubChainMember {
        node_id: st.node_id.clone(),
        hostname: st.hostname.clone(),
        os: hrpc_hal::os_name().to_string(),
        arch: hrpc_hal::arch_name().to_string(),
        address: self_addr,
        dns_name: self_dns,
        online: true,
        is_self: true,
        is_leader: false,
        priority: effective_hub_priority(
            st.hub_priority,
            &st.hostname,
            hrpc_hal::os_name(),
            hrpc_hal::arch_name(),
            &st.role_tags,
        ),
        rank: 0,
        failover_role: String::new(),
        url: self_url,
    }];

    for p in st.peers.read().iter() {
        if !is_hrpc_peer(p) {
            continue;
        }
        if p.node_id.as_deref() == Some(st.node_id.as_str()) {
            continue;
        }
        if p.name.eq_ignore_ascii_case(&st.hostname) {
            continue;
        }
        let arch = infer_arch(p);
        let url = resolve_base_url(&p.address, p.dns_name.as_deref(), p.port, &p.serve_routes);
        candidates.push(HubChainMember {
            node_id: p.node_id.clone().unwrap_or_else(|| p.name.clone()),
            hostname: p.name.clone(),
            os: p.os.clone(),
            arch: arch.clone(),
            address: p.address.clone(),
            dns_name: p.dns_name.clone(),
            online: p.online,
            is_self: false,
            is_leader: false,
            priority: effective_hub_priority(
                p.hub_priority,
                &p.name,
                &p.os,
                &arch,
                &p.tags,
            ),
            rank: 0,
            failover_role: String::new(),
            url,
        });
    }

    elect_from_candidates(candidates)
}

pub async fn get_hub_status(State(st): State<Arc<DaemonState>>) -> Json<Value> {
    let election = compute_hub_election(&st);
    Json(json!({
        "ok": true,
        "self_node": st.hostname,
        "self_node_id": st.node_id,
        "self_priority": effective_hub_priority(
            st.hub_priority,
            &st.hostname,
            hrpc_hal::os_name(),
            hrpc_hal::arch_name(),
            &st.role_tags,
        ),
        "is_self_leader": election.is_self_leader,
        "leader": election.leader,
        "chain": election.chain,
    }))
}

pub async fn redirect_to_leader(State(st): State<Arc<DaemonState>>) -> Response {
    let election = compute_hub_election(&st);
    if let Some(ref leader) = election.leader
        && !leader.is_self
        && !leader.url.is_empty()
    {
        return Redirect::temporary(&format!("{}/", trim_slash(&leader.url))).into_response();
    }
    Redirect::temporary("/").into_response()
}

pub async fn get_hub_overview(State(st): State<Arc<DaemonState>>) -> Response {
    let election = compute_hub_election(&st);
    let manifest = st.manifest();
    let peers_snapshot = st.peers.read().clone();
    let (kb_updated_s, kb_nodes, wire_recent, insights) = st.fleet_kb.raw_snapshot();

    let mut members_json = Vec::with_capacity(election.chain.len());
    let mut fleet_wall_w = 0.0f32;
    let mut total_advisors_pending = 0u64;
    let mut degraded_count = 0usize;
    let mut online_count = 0usize;
    let mut wake_host: Option<String> = None;
    let mut energy_host: Option<String> = None;
    let mut energy_soc_pct: Option<f32> = None;
    let mut energy_grid: Option<bool> = None;
    let mut comfy_hosts: Vec<Value> = Vec::new();
    let mut llm_hosts: Vec<Value> = Vec::new();
    let mut games_hosts: Vec<Value> = Vec::new();
    let mut lora_hosts: Vec<Value> = Vec::new();
    let mut eco_map: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for c in &election.chain {
        if c.online {
            online_count += 1;
        }
        let kb = kb_nodes
            .values()
            .find(|r| r.online && r.name.eq_ignore_ascii_case(&c.hostname))
            .or_else(|| kb_nodes.values().find(|r| r.name.eq_ignore_ascii_case(&c.hostname)));

        let (slot, rss_mb, git_sha, update_state, rtt_ms, quiet, quiet_reason, mods_vec, serve_routes, port, addr, dns) =
            if c.is_self {
                let s_routes = manifest.serve_routes.clone();
                let m_list = manifest.modules.clone();
                let u_sha = manifest.update.as_ref().map(|u| u.git_sha.clone());
                let u_st = manifest.update.as_ref().map(|u| u.state.clone());
                (
                    Some(manifest.slot.as_str().to_string()),
                    Some((manifest.rss_bytes as f64 / 1_048_576.0 * 10.0).round() / 10.0),
                    u_sha,
                    u_st,
                    Some(0u64),
                    manifest.workload_quiesced,
                    manifest.workload_reason.clone(),
                    m_list,
                    s_routes,
                    hrpc_proto::DEFAULT_EDGE_PORT,
                    c.address.clone(),
                    c.dns_name.clone(),
                )
            } else {
                let p_opt = peers_snapshot
                    .iter()
                    .find(|p| p.online && p.node_id.as_deref() == Some(c.node_id.as_str()))
                    .or_else(|| peers_snapshot.iter().find(|p| p.node_id.as_deref() == Some(c.node_id.as_str())))
                    .or_else(|| peers_snapshot.iter().find(|p| p.online && p.name.eq_ignore_ascii_case(&c.hostname)))
                    .or_else(|| peers_snapshot.iter().find(|p| p.name.eq_ignore_ascii_case(&c.hostname)));
                let m_list = p_opt.map(|p| p.modules.clone()).unwrap_or_default();
                let s_routes = p_opt.map(|p| p.serve_routes.clone()).unwrap_or_default();
                let u_sha = p_opt.and_then(|p| p.update.as_ref().map(|u| u.git_sha.clone()));
                let u_st = p_opt.and_then(|p| p.update.as_ref().map(|u| u.state.clone()));
                let rtt = p_opt.and_then(|p| p.rtt_ms);
                let prt = p_opt.map(|p| p.port).unwrap_or(hrpc_proto::DEFAULT_EDGE_PORT);
                (
                    None,
                    None,
                    u_sha,
                    u_st,
                    rtt,
                    false,
                    None,
                    m_list,
                    s_routes,
                    prt,
                    c.address.clone(),
                    c.dns_name.clone(),
                )
            };

        let enabled_mods: Vec<String> = mods_vec
            .iter()
            .filter(|m| m.enabled)
            .map(|m| m.id.clone())
            .collect();
        let node_degraded: Vec<String> = mods_vec
            .iter()
            .filter(|m| m.state == hrpc_proto::ModuleState::Degraded)
            .map(|m| m.id.clone())
            .collect();
        degraded_count += node_degraded.len();

        let target_key = if c.is_self {
            "local".to_string()
        } else {
            c.hostname.clone()
        };
        let links = resolve_node_links(
            &addr,
            dns.as_deref(),
            port,
            &serve_routes,
            &enabled_mods,
            &target_key,
        );

        let advisors: Vec<String> = enabled_mods
            .iter()
            .filter(|id| id.ends_with("_updates") || id.as_str() == "oem_updates")
            .cloned()
            .collect();

        if c.online {
            if let Some(w) = kb.and_then(|r| r.wall_w) {
                fleet_wall_w += w;
            }
            if let Some(pend) = kb.and_then(|r| r.oem_pending) {
                total_advisors_pending += pend;
            }
            if wake_host.is_none() && enabled_mods.iter().any(|m| m == "wake_broker") {
                wake_host = Some(target_key.clone());
            }
            if energy_host.is_none() && enabled_mods.iter().any(|m| m == "energy") {
                energy_host = Some(c.hostname.clone());
                energy_soc_pct = kb.and_then(|r| r.energy_soc_pct);
                energy_grid = kb.and_then(|r| r.energy_grid);
            }
            if enabled_mods.iter().any(|m| m == "ai") {
                comfy_hosts.push(json!({
                    "node": c.hostname,
                    "target": target_key,
                    "comfyui": links.comfyui,
                    "models": links.models,
                }));
            }
            if enabled_mods.iter().any(|m| m == "lmrunner" || m == "macos_ai") {
                llm_hosts.push(json!({
                    "node": c.hostname,
                    "target": target_key,
                    "lmchat": links.lmchat,
                    "ready": kb.map(|r| r.llm_ready).unwrap_or(false),
                    "model": kb.and_then(|r| r.llm_model.clone()),
                }));
            }
            if enabled_mods.iter().any(|m| m == "library") {
                games_hosts.push(json!({
                    "node": c.hostname,
                    "target": target_key,
                    "games": links.games,
                    "total": kb.and_then(|r| r.games_total),
                }));
            }
            if enabled_mods.iter().any(|m| m == "lora_mesh") {
                lora_hosts.push(json!({
                    "node": c.hostname,
                    "target": target_key,
                    "mesh": links.mesh,
                    "lite": links.lite,
                    "neighbors": kb.and_then(|r| r.lora_neighbors),
                }));
            }
            for eco_id in [
                "mesh_clipboard",
                "fleet_scenes",
                "ambient_aura",
                "power_orchestrator",
                "ai_router",
                "play_continuum",
                "capture_studio",
                "fleet_historian",
                "fleet_doctor",
                "voice_desk",
            ] {
                if enabled_mods.iter().any(|m| m == eco_id) {
                    eco_map
                        .entry(eco_id.to_string())
                        .or_default()
                        .push(c.hostname.clone());
                }
            }
        }

        members_json.push(json!({
            "node_id": c.node_id,
            "hostname": c.hostname,
            "target": target_key,
            "os": c.os,
            "arch": c.arch,
            "address": c.address,
            "dns_name": c.dns_name,
            "online": c.online,
            "is_self": c.is_self,
            "is_leader": c.is_leader,
            "priority": c.priority,
            "rank": c.rank,
            "failover_role": c.failover_role,
            "rtt_ms": rtt_ms,
            "slot": slot,
            "rss_mb": rss_mb,
            "git_sha": git_sha.or_else(|| kb.and_then(|r| r.git_sha.clone())),
            "update_state": update_state.or_else(|| kb.and_then(|r| r.update_state.clone())),
            "workload_quiesced": quiet,
            "workload_reason": quiet_reason,
            "degraded_modules": node_degraded,
            "advisors": advisors,
            "enabled_modules": enabled_mods,
            "modules_count": mods_vec.len(),
            "telemetry": {
                "cpu_temp_c": kb.and_then(|r| r.cpu_temp_c),
                "cpu_util_pct": kb.and_then(|r| r.cpu_util_pct),
                "gpu_temp_c": kb.and_then(|r| r.gpu_temp_c),
                "gpu_util_pct": kb.and_then(|r| r.gpu_util_pct),
                "ram_used_gb": kb.and_then(|r| r.ram_used_gb),
                "ram_total_gb": kb.and_then(|r| r.ram_total_gb),
                "wall_w": kb.and_then(|r| r.wall_w),
                "advisors_pending": kb.and_then(|r| r.oem_pending),
                "advisors_top": kb.and_then(|r| r.oem_top.clone()),
                "games_total": kb.and_then(|r| r.games_total),
                "lora_neighbors": kb.and_then(|r| r.lora_neighbors),
                "lora_connected": kb.and_then(|r| r.lora_connected),
                "energy_soc_pct": kb.and_then(|r| r.energy_soc_pct),
                "energy_grid": kb.and_then(|r| r.energy_grid),
                "llm_ready": kb.map(|r| r.llm_ready).unwrap_or(false),
                "llm_model": kb.and_then(|r| r.llm_model.clone()),
            },
            "links": links,
        }));
    }

    let body = json!({
        "ok": true,
        "kb_updated_epoch_s": kb_updated_s,
        "self_node": st.hostname,
        "election": election,
        "fleet_totals": {
            "online_count": online_count,
            "total_count": election.chain.len(),
            "degraded_count": degraded_count,
            "fleet_wall_w": (fleet_wall_w * 10.0).round() / 10.0,
            "advisors_pending": total_advisors_pending,
        },
        "shared_services": {
            "comfy_hosts": comfy_hosts,
            "llm_hosts": llm_hosts,
            "games_hosts": games_hosts,
            "lora_hosts": lora_hosts,
            "wake_broker_host": wake_host,
            "energy": {
                "host": energy_host,
                "soc_pct": energy_soc_pct,
                "grid_present": energy_grid,
            },
            "ecosystem": eco_map,
        },
        "members": members_json,
        "insights": insights,
        "wire_recent": wire_recent.into_iter().take(6).collect::<Vec<_>>(),
    });
    (StatusCode::OK, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_member(id: &str, name: &str, os: &str, arch: &str, tags: &[&str], explicit: Option<u32>, online: bool) -> HubChainMember {
        let tag_vec: Vec<String> = tags.iter().map(|s| (*s).to_string()).collect();
        HubChainMember {
            node_id: id.into(),
            hostname: name.into(),
            os: os.into(),
            arch: arch.into(),
            address: "100.64.0.1".into(),
            dns_name: None,
            online,
            is_self: false,
            is_leader: false,
            priority: effective_hub_priority(explicit, name, os, arch, &tag_vec),
            rank: 0,
            failover_role: String::new(),
            url: format!("http://{name}:7472"),
        }
    }

    #[test]
    fn default_election_orders_z13_rpi_mac_desktop_ally() {
        let c = vec![
            mk_member("ally", "bazzite", "linux", "x86_64", &["handheld", "ally-x"], None, true),
            mk_member("pc", "JASPERS_PC", "windows", "x86_64", &["windows"], None, true),
            mk_member("mac", "mac-mini-m4", "macos", "aarch64", &[], None, true),
            mk_member("rpi", "hrpc-rpi", "linux", "aarch64", &["rpi", "headless"], None, true),
            mk_member("z13", "rog-flow-z13", "windows", "x86_64", &["portable", "ai-director"], None, true),
        ];
        let e = elect_from_candidates(c);
        let order: Vec<&str> = e.chain.iter().map(|m| m.hostname.as_str()).collect();
        assert_eq!(order, vec!["rog-flow-z13", "hrpc-rpi", "mac-mini-m4", "JASPERS_PC", "bazzite"]);
        assert_eq!(e.leader.unwrap().hostname, "rog-flow-z13");
        assert_eq!(e.chain[0].failover_role, "Primary Hub");
        assert_eq!(e.chain[1].failover_role, "Fallback #1");
    }

    #[test]
    fn failover_promotes_rpi_then_mac_when_higher_nodes_offline() {
        let c1 = vec![
            mk_member("z13", "rog-flow-z13", "windows", "x86_64", &["z13"], None, false),
            mk_member("rpi", "hrpc-rpi", "linux", "aarch64", &["rpi"], None, true),
            mk_member("mac", "mac-mini-m4", "macos", "aarch64", &[], None, true),
        ];
        assert_eq!(elect_from_candidates(c1).leader.unwrap().hostname, "hrpc-rpi");

        let c2 = vec![
            mk_member("z13", "rog-flow-z13", "windows", "x86_64", &["z13"], None, false),
            mk_member("rpi", "hrpc-rpi", "linux", "aarch64", &["rpi"], None, false),
            mk_member("mac", "mac-mini-m4", "macos", "aarch64", &[], None, true),
        ];
        assert_eq!(elect_from_candidates(c2).leader.unwrap().hostname, "mac-mini-m4");
    }

    #[test]
    fn explicit_priority_override_wins_over_defaults() {
        let c = vec![
            mk_member("z13", "rog-flow-z13", "windows", "x86_64", &["z13"], None, true),
            mk_member("custom", "workstation", "linux", "x86_64", &[], Some(1), true),
        ];
        let e = elect_from_candidates(c);
        assert_eq!(e.leader.unwrap().hostname, "workstation");
    }

    #[test]
    fn resolves_https_serve_routes_and_submodule_links() {
        let mut routes = BTreeMap::new();
        routes.insert(7472, "https://rog-flow.tail56c836.ts.net:8443/".to_string());
        routes.insert(8089, "https://rog-flow.tail56c836.ts.net/".to_string());
        routes.insert(8188, "https://rog-flow.tail56c836.ts.net:8188/".to_string());
        let mods = vec!["ai".into(), "lmrunner".into(), "library".into(), "lora_mesh".into()];
        let links = resolve_node_links(
            "100.104.85.38",
            Some("rog-flow.tail56c836.ts.net"),
            7472,
            &routes,
            &mods,
            "ROG_Flow",
        );
        assert_eq!(links.base, "https://rog-flow.tail56c836.ts.net:8443");
        assert_eq!(links.comfyui.as_deref(), Some("https://rog-flow.tail56c836.ts.net:8188/"));
        assert_eq!(links.lmchat.as_deref(), Some("https://rog-flow.tail56c836.ts.net/"));
        assert_eq!(links.models.as_deref(), Some("https://rog-flow.tail56c836.ts.net:8443/models"));
        assert_eq!(links.games.as_deref(), Some("https://rog-flow.tail56c836.ts.net:8443/games"));
        assert_eq!(links.mesh.as_deref(), Some("https://rog-flow.tail56c836.ts.net:8443/mesh"));
        assert_eq!(links.modules, "/modules?target=ROG_Flow");
    }
}
