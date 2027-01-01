//! Live, lightweight, in-RAM Fleet Knowledge Base (`kb`).
//!
//! - Zero SSD writes, `< 128 KB` RAM budget, Active slot only.
//! - Refreshes every 30s concurrently across local node + online peers (2s per-call timeout).
//! - Keeps a 60-minute rolling trend ring (1-min buckets, max 60 points/node).
//! - Renders unambiguous explicit `key=value` units (`micro` / `standard` / `full`) so small
//!   4B / E4B local models never confuse units (e.g. `lora_neighbors=52` vs `wall_w=11`).

use crate::{DaemonState, remote_target};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::future::join_all;
use hrpc_proto::RpcResponse;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_TREND_POINTS: usize = 60;
const TREND_BUCKET_SECS: u64 = 55;
const MAX_WIRE_RECENT: usize = 20;
const MICRO_MAX_CHARS: usize = 1400;
const STANDARD_MAX_CHARS: usize = 5000;
const FULL_MAX_CHARS: usize = 14_000;

fn now_epoch_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendPoint {
    pub ts_epoch_s: u64,
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub wall_w: Option<f32>,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NodeTrendSummary {
    pub samples: usize,
    pub avg_wall_w: Option<f32>,
    pub peak_wall_w: Option<f32>,
    pub avg_cpu_c: Option<f32>,
    pub peak_cpu_c: Option<f32>,
    pub peak_gpu_c: Option<f32>,
    pub uptime_pct: f32,
    pub offline_flaps: usize,
    pub est_window_wh: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NodeKbRecord {
    pub name: String,
    pub os: String,
    pub online: bool,
    pub is_local: bool,
    pub rtt_ms: Option<u64>,
    pub git_sha: Option<String>,
    pub update_state: Option<String>,
    pub remote_tag: Option<String>,
    pub cpu_temp_c: Option<f32>,
    pub cpu_util_pct: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_util_pct: Option<f32>,
    pub ram_used_gb: Option<f32>,
    pub ram_total_gb: Option<f32>,
    pub wall_w: Option<f32>,
    pub oem_pending: Option<u64>,
    pub oem_top: Option<String>,
    pub games_total: Option<u64>,
    pub games_primed: Option<u64>,
    pub games_ready: Option<u64>,
    pub energy_soc_pct: Option<f32>,
    pub energy_grid: Option<bool>,
    pub energy_dc_w: Option<f32>,
    pub energy_ac_w: Option<f32>,
    pub lora_connected: Option<bool>,
    pub lora_neighbors: Option<u64>,
    pub lora_tx_enabled: Option<bool>,
    pub lora_ch_util_pct: Option<f32>,
    pub llm_ready: bool,
    pub llm_provider: Option<String>,
    pub llm_model: Option<String>,
    pub active_modules: Vec<String>,
    pub trend: NodeTrendSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbInsight {
    pub severity: String, // "critical" | "warn" | "info"
    pub code: String,
    pub node: String,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct FleetKbState {
    pub updated_epoch_s: u64,
    pub nodes: BTreeMap<String, NodeKbRecord>,
    pub trends: BTreeMap<String, VecDeque<TrendPoint>>,
    pub wire_recent: Vec<Value>,
    pub insights: Vec<KbInsight>,
}

pub struct FleetKbHandle {
    inner: RwLock<FleetKbState>,
}

#[derive(Debug, Deserialize, Default)]
pub struct KbQuery {
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub topics: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
}

impl Default for FleetKbHandle {
    fn default() -> Self {
        Self::new()
    }
}

fn f32_at(v: &Value, ptr: &str) -> Option<f32> {
    v.pointer(ptr)
        .and_then(|x| x.as_f64())
        .map(|n| n as f32)
        .filter(|n| n.is_finite())
}

fn u64_at(v: &Value, ptr: &str) -> Option<u64> {
    v.pointer(ptr).and_then(|x| x.as_u64())
}

fn bool_at(v: &Value, ptr: &str) -> Option<bool> {
    v.pointer(ptr).and_then(|x| x.as_bool())
}

fn str_at(v: &Value, ptr: &str) -> Option<String> {
    v.pointer(ptr)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn trunc_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars().take(max.saturating_sub(3)) {
        out.push(ch);
    }
    out.push_str("...");
    out
}

pub fn summarize_trend(ring: &VecDeque<TrendPoint>) -> NodeTrendSummary {
    if ring.is_empty() {
        return NodeTrendSummary::default();
    }
    let mut wall_sum = 0.0f64;
    let mut wall_n = 0usize;
    let mut peak_wall: Option<f32> = None;
    let mut cpu_sum = 0.0f64;
    let mut cpu_n = 0usize;
    let mut peak_cpu: Option<f32> = None;
    let mut peak_gpu: Option<f32> = None;
    let mut online_n = 0usize;
    let mut flaps = 0usize;
    let mut prev_online: Option<bool> = None;

    for pt in ring {
        if pt.online {
            online_n += 1;
        }
        if let Some(prev) = prev_online
            && prev != pt.online
        {
            flaps += 1;
        }
        prev_online = Some(pt.online);
        if let Some(w) = pt.wall_w {
            wall_sum += w as f64;
            wall_n += 1;
            peak_wall = Some(peak_wall.map_or(w, |p| p.max(w)));
        }
        if let Some(c) = pt.cpu_temp_c {
            cpu_sum += c as f64;
            cpu_n += 1;
            peak_cpu = Some(peak_cpu.map_or(c, |p| p.max(c)));
        }
        if let Some(g) = pt.gpu_temp_c {
            peak_gpu = Some(peak_gpu.map_or(g, |p| p.max(g)));
        }
    }

    let avg_wall = if wall_n > 0 {
        Some((wall_sum / wall_n as f64) as f32)
    } else {
        None
    };
    let avg_cpu = if cpu_n > 0 {
        Some((cpu_sum / cpu_n as f64) as f32)
    } else {
        None
    };
    let est_wh = if let (Some(avg), Some(first), Some(last)) = (avg_wall, ring.front(), ring.back())
    {
        let span_h = (last.ts_epoch_s.saturating_sub(first.ts_epoch_s)) as f32 / 3600.0;
        if span_h > 0.0 {
            Some(avg * span_h)
        } else {
            None
        }
    } else {
        None
    };

    NodeTrendSummary {
        samples: ring.len(),
        avg_wall_w: avg_wall,
        peak_wall_w: peak_wall,
        avg_cpu_c: avg_cpu,
        peak_cpu_c: peak_cpu,
        peak_gpu_c: peak_gpu,
        uptime_pct: (online_n as f32 / ring.len() as f32) * 100.0,
        offline_flaps: flaps,
        est_window_wh: est_wh,
    }
}

pub fn push_trend_point(
    trends: &mut BTreeMap<String, VecDeque<TrendPoint>>,
    name: &str,
    pt: TrendPoint,
) {
    let ring = trends.entry(name.to_string()).or_default();
    if let Some(last) = ring.back()
        && pt.ts_epoch_s.saturating_sub(last.ts_epoch_s) < TREND_BUCKET_SECS
        && last.online == pt.online
    {
        return;
    }
    ring.push_back(pt);
    while ring.len() > MAX_TREND_POINTS {
        ring.pop_front();
    }
}

pub fn compute_insights(nodes: &BTreeMap<String, NodeKbRecord>, wire_recent: &[Value]) -> Vec<KbInsight> {
    let mut out = Vec::new();
    for n in nodes.values() {
        if !n.online {
            out.push(KbInsight {
                severity: "info".into(),
                code: "OFFLINE_PEER".into(),
                node: n.name.clone(),
                message: format!("node={} status=offline", n.name),
            });
            continue;
        }
        if let Some(c) = n.cpu_temp_c
            && c >= 82.0
        {
            out.push(KbInsight {
                severity: if c >= 92.0 { "critical" } else { "warn" }.into(),
                code: "HOT_CPU".into(),
                node: n.name.clone(),
                message: format!("node={} cpu_c={c:.0}", n.name),
            });
        }
        if let Some(g) = n.gpu_temp_c
            && g >= 82.0
        {
            out.push(KbInsight {
                severity: if g >= 90.0 { "critical" } else { "warn" }.into(),
                code: "HOT_GPU".into(),
                node: n.name.clone(),
                message: format!("node={} gpu_c={g:.0}", n.name),
            });
        }
        if let Some(w) = n.wall_w
            && w >= 250.0
        {
            out.push(KbInsight {
                severity: "info".into(),
                code: "HIGH_POWER".into(),
                node: n.name.clone(),
                message: format!("node={} wall_w={w:.0}", n.name),
            });
        }
        if let Some(pend) = n.oem_pending
            && pend > 0
        {
            let top = n.oem_top.as_deref().unwrap_or("");
            out.push(KbInsight {
                severity: "warn".into(),
                code: "OEM_UPDATES".into(),
                node: n.name.clone(),
                message: if top.is_empty() {
                    format!("node={} oem_pending={pend}", n.name)
                } else {
                    format!("node={} oem_pending={pend} top={}", n.name, trunc_chars(top, 52))
                },
            });
        }
        if n.update_state.as_deref() == Some("update_available") {
            out.push(KbInsight {
                severity: "warn".into(),
                code: "HRPC_UPDATE".into(),
                node: n.name.clone(),
                message: format!(
                    "node={} hrpc_sha={} update_target={}",
                    n.name,
                    n.git_sha.as_deref().unwrap_or("unknown"),
                    n.remote_tag.as_deref().unwrap_or("latest")
                ),
            });
        }
        if let (Some(primed), Some(ready)) = (n.games_primed, n.games_ready)
            && primed > ready
        {
            out.push(KbInsight {
                severity: "info".into(),
                code: "UNLINKED_PRIMED_GAMES".into(),
                node: n.name.clone(),
                message: format!("node={} games_primed={primed} games_ready={ready}", n.name),
            });
        }
        if n.energy_grid == Some(false) {
            out.push(KbInsight {
                severity: "warn".into(),
                code: "ENERGY_OFF_GRID".into(),
                node: n.name.clone(),
                message: format!(
                    "node={} energy_grid=off bluetti_soc_pct={}",
                    n.name,
                    n.energy_soc_pct
                        .map(|s| format!("{s:.0}"))
                        .unwrap_or_else(|| "na".into())
                ),
            });
        }
        if n.llm_ready {
            out.push(KbInsight {
                severity: "info".into(),
                code: "LLM_READY".into(),
                node: n.name.clone(),
                message: format!(
                    "node={} llm_provider={} llm_model={}",
                    n.name,
                    n.llm_provider.as_deref().unwrap_or("openai"),
                    n.llm_model.as_deref().unwrap_or("default")
                ),
            });
        }
    }
    let crit_wire = wire_recent
        .iter()
        .filter(|p| {
            matches!(
                p.get("priority").and_then(|x| x.as_str()),
                Some("critical") | Some("emergency")
            )
        })
        .count();
    if crit_wire > 0 {
        out.push(KbInsight {
            severity: "critical".into(),
            code: "WIRE_CRITICAL".into(),
            node: "fleet".into(),
            message: format!("wire_critical_pkts={crit_wire}"),
        });
    }
    out
}

fn topic_enabled(topics: &str, name: &str) -> bool {
    let t = topics.trim().to_ascii_lowercase();
    if t.is_empty() || t == "all" || t == "*" {
        return true;
    }
    t.split(',').map(str::trim).any(|item| item == name)
}

async fn call_node_rpc(
    st: &DaemonState,
    is_local: bool,
    peer_name: &str,
    method: &str,
    params: Value,
) -> Option<Value> {
    let fut = async {
        let resp: RpcResponse = if is_local {
            let mgr = Arc::clone(&st.modules);
            let m = method.to_string();
            tokio::task::spawn_blocking(move || mgr.dispatch_rpc(&m, params))
                .await
                .unwrap_or_else(|e| RpcResponse::err(format!("join: {e}")))
        } else {
            hrpc_mesh::forward_rpc(&st.peers, peer_name, method, params).await
        };
        if resp.ok { Some(resp.result) } else { None }
    };
    tokio::time::timeout(Duration::from_secs(2), fut)
        .await
        .ok()
        .flatten()
}

fn parse_node_record(
    mut rec: NodeKbRecord,
    tel: Option<Value>,
    pwr: Option<Value>,
    oem: Option<Value>,
    upd: Option<Value>,
    lib: Option<Value>,
    en: Option<Value>,
    lora: Option<Value>,
    lm: Option<Value>,
    mac_ai: Option<Value>,
) -> NodeKbRecord {
    if let Some(t) = tel {
        rec.cpu_temp_c = f32_at(&t, "/cpu/temp_c");
        rec.cpu_util_pct = f32_at(&t, "/cpu/util_pct");
        rec.gpu_temp_c = f32_at(&t, "/gpu/temp_c");
        rec.gpu_util_pct = f32_at(&t, "/gpu/util_pct");
        if let Some(used_mb) = f32_at(&t, "/memory/used_mb") {
            rec.ram_used_gb = Some(used_mb / 1024.0);
        }
        if let Some(total_mb) = f32_at(&t, "/memory/total_mb") {
            rec.ram_total_gb = Some(total_mb / 1024.0);
        }
    }
    if let Some(p) = pwr {
        rec.wall_w = f32_at(&p, "/estimate/wall_w");
    }
    if let Some(o) = oem {
        rec.oem_pending = u64_at(&o, "/pending_count");
        rec.oem_top = str_at(&o, "/top_pending");
    }
    if let Some(u) = upd {
        rec.git_sha = str_at(&u, "/git_sha");
        rec.update_state = str_at(&u, "/state");
        rec.remote_tag = str_at(&u, "/remote_tag");
    }
    if let Some(l) = lib {
        rec.games_total = u64_at(&l, "/catalog_summary/total");
        rec.games_primed = u64_at(&l, "/catalog_summary/primed");
        rec.games_ready = u64_at(&l, "/catalog_summary/ready");
    }
    if let Some(e) = en {
        rec.energy_soc_pct = f32_at(&e, "/snapshot/soc_pct").or_else(|| f32_at(&e, "/soc_pct"));
        rec.energy_grid = bool_at(&e, "/snapshot/grid_present").or_else(|| bool_at(&e, "/grid_present"));
        rec.energy_dc_w = f32_at(&e, "/snapshot/dc_output_w").or_else(|| f32_at(&e, "/dc_output_w"));
        rec.energy_ac_w = f32_at(&e, "/snapshot/ac_output_w").or_else(|| f32_at(&e, "/ac_output_w"));
    }
    if let Some(lr) = lora {
        rec.lora_connected = bool_at(&lr, "/connected");
        rec.lora_neighbors = u64_at(&lr, "/neighbor_count");
        rec.lora_tx_enabled = bool_at(&lr, "/tx_enabled");
        rec.lora_ch_util_pct = f32_at(&lr, "/channel_utilization_pct");
    }
    if let Some(lmr) = lm
        && bool_at(&lmr, "/active_openai_url").is_none()
        && str_at(&lmr, "/fleet_openai_url").is_some()
    {
        rec.llm_ready = true;
        rec.llm_provider = Some("lmrunner".into());
        rec.llm_model = str_at(&lmr, "/active_model").or_else(|| str_at(&lmr, "/model"));
    }
    if !rec.llm_ready
        && let Some(mai) = mac_ai
        && bool_at(&mai, "/server_running").unwrap_or(false)
    {
        rec.llm_ready = true;
        rec.llm_provider = Some("macos_ai".into());
        rec.llm_model = str_at(&mai, "/active_model");
    }
    rec
}

const UPDATE_ADVISOR_IDS: &[&str] = &[
    "asus_updates",
    "nvidia_updates",
    "lvfs_updates",
    "bazzite_updates",
    "macos_updates",
    "oem_updates",
];

fn merge_advisor_statuses(responses: Vec<Value>) -> Option<Value> {
    if responses.is_empty() {
        return None;
    }
    let mut pending_total = 0u64;
    let mut top_bios: Option<String> = None;
    let mut top_other: Option<String> = None;
    for v in &responses {
        let pend = u64_at(v, "/pending_count").unwrap_or(0);
        pending_total += pend;
        if pend > 0
            && let Some(top) = str_at(v, "/top_pending")
        {
            if bool_at(v, "/bios_pending").unwrap_or(false) && top_bios.is_none() {
                top_bios = Some(top);
            } else if top_other.is_none() {
                top_other = Some(top);
            }
        }
    }
    Some(json!({
        "pending_count": pending_total,
        "top_pending": top_bios.or(top_other),
    }))
}

async fn poll_single_node(
    st: &DaemonState,
    name: String,
    os: String,
    is_local: bool,
    rtt_ms: Option<u64>,
    enabled_mods: Vec<String>,
) -> NodeKbRecord {
    let has = |id: &str| enabled_mods.iter().any(|m| m == id);
    let rec = NodeKbRecord {
        name: name.clone(),
        os,
        online: true,
        is_local,
        rtt_ms,
        active_modules: enabled_mods.clone(),
        ..Default::default()
    };

    let (tel, pwr, oem, upd, lib, en, lora, lm, mac_ai) = tokio::join!(
        async {
            if has("telemetry") {
                call_node_rpc(st, is_local, &name, "telemetry.snapshot", json!({})).await
            } else {
                None
            }
        },
        async {
            if has("power") {
                call_node_rpc(st, is_local, &name, "power.status", json!({})).await
            } else {
                None
            }
        },
        async {
            let mut res = Vec::new();
            for aid in UPDATE_ADVISOR_IDS {
                if has(aid)
                    && let Some(v) =
                        call_node_rpc(st, is_local, &name, &format!("{aid}.status"), json!({})).await
                {
                    res.push(v);
                }
            }
            merge_advisor_statuses(res)
        },
        async {
            if has("update") {
                call_node_rpc(st, is_local, &name, "update.status", json!({})).await
            } else {
                None
            }
        },
        async {
            if has("library") {
                call_node_rpc(st, is_local, &name, "library.status", json!({})).await
            } else {
                None
            }
        },
        async {
            if has("energy") {
                call_node_rpc(st, is_local, &name, "energy.status", json!({})).await
            } else {
                None
            }
        },
        async {
            if has("lora_mesh") {
                call_node_rpc(st, is_local, &name, "lora_mesh.status", json!({})).await
            } else {
                None
            }
        },
        async {
            if has("lmrunner") {
                call_node_rpc(st, is_local, &name, "lmrunner.status", json!({})).await
            } else {
                None
            }
        },
        async {
            if has("macos_ai") {
                call_node_rpc(st, is_local, &name, "macos_ai.status", json!({})).await
            } else {
                None
            }
        },
    );

    parse_node_record(rec, tel, pwr, oem, upd, lib, en, lora, lm, mac_ai)
}

impl FleetKbHandle {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(FleetKbState::default()),
        }
    }

    pub fn raw_snapshot(&self) -> (u64, BTreeMap<String, NodeKbRecord>, Vec<Value>, Vec<KbInsight>) {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        (
            g.updated_epoch_s,
            g.nodes.clone(),
            g.wire_recent.clone(),
            g.insights.clone(),
        )
    }

    pub async fn refresh(st: &DaemonState) {
        let now = now_epoch_s();
        let local_mods: Vec<String> = st
            .modules
            .list_statuses()
            .into_iter()
            .filter(|m| m.enabled)
            .map(|m| m.id)
            .collect();

        let peers_snapshot = st.peers.read().clone();
        let mut tasks = Vec::new();
        tasks.push(poll_single_node(
            st,
            st.hostname.clone(),
            hrpc_hal::os_name().to_string(),
            true,
            Some(0),
            local_mods,
        ));
        let mut offline_records = Vec::new();
        for p in peers_snapshot {
            // Skip unnamed iOS client stubs with no HRPC capabilities.
            if p.name.eq_ignore_ascii_case("localhost") && p.capabilities.is_empty() {
                continue;
            }
            if p.online && !p.modules.is_empty() {
                let mods: Vec<String> = p
                    .modules
                    .iter()
                    .filter(|m| m.enabled)
                    .map(|m| m.id.clone())
                    .collect();
                tasks.push(poll_single_node(st, p.name, p.os, false, p.rtt_ms, mods));
            } else if !p.online {
                offline_records.push(NodeKbRecord {
                    name: p.name,
                    os: p.os,
                    online: false,
                    ..Default::default()
                });
            }
        }

        let wire_fut = call_node_rpc(st, true, &st.hostname, "wire.feed", json!({ "limit": MAX_WIRE_RECENT }));
        let (mut records, wire_val) = tokio::join!(join_all(tasks), wire_fut);
        records.extend(offline_records);

        let wire_recent = wire_val
            .and_then(|v| v.get("packets").and_then(|a| a.as_array()).cloned())
            .unwrap_or_default();

        let mut guard = st.fleet_kb.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.updated_epoch_s = now;
        guard.wire_recent = wire_recent;
        let mut next_nodes = BTreeMap::new();
        for mut rec in records {
            push_trend_point(
                &mut guard.trends,
                &rec.name,
                TrendPoint {
                    ts_epoch_s: now,
                    cpu_temp_c: rec.cpu_temp_c,
                    gpu_temp_c: rec.gpu_temp_c,
                    wall_w: rec.wall_w,
                    online: rec.online,
                },
            );
            if let Some(ring) = guard.trends.get(&rec.name) {
                rec.trend = summarize_trend(ring);
            }
            next_nodes.insert(rec.name.clone(), rec);
        }
        guard.nodes = next_nodes;
        guard.insights = compute_insights(&guard.nodes, &guard.wire_recent);
    }

    pub fn render_text(&self, tier: &str, topics: &str) -> String {
        let state = self.inner.read().unwrap_or_else(|e| e.into_inner());
        render_state_text(&state, tier, topics)
    }

    pub fn status_json(&self) -> Value {
        let state = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let now = now_epoch_s();
        let online_count = state.nodes.values().filter(|n| n.online).count();
        let fleet_wall_w: f32 = state
            .nodes
            .values()
            .filter(|n| n.online)
            .filter_map(|n| n.wall_w)
            .sum();
        let trend_samples: usize = state.trends.values().map(|r| r.len()).sum();
        let ram_bytes_est = state.nodes.len() * 768
            + trend_samples * std::mem::size_of::<TrendPoint>()
            + state.wire_recent.len() * 256
            + state.insights.len() * 128;
        json!({
            "ok": true,
            "updated_epoch_s": state.updated_epoch_s,
            "age_secs": if state.updated_epoch_s == 0 { Value::Null } else { json!(now.saturating_sub(state.updated_epoch_s)) },
            "node_count": state.nodes.len(),
            "online_count": online_count,
            "fleet_wall_w": (fleet_wall_w * 10.0).round() / 10.0,
            "insight_count": state.insights.len(),
            "trend_samples_total": trend_samples,
            "ram_bytes_est": ram_bytes_est,
            "tiers": ["micro", "standard", "full"],
            "topics": ["all", "fleet", "thermals", "power", "energy", "lora", "updates", "games", "ai", "wire"],
        })
    }

    pub fn snapshot_json(&self, tier: &str, topics: &str) -> Value {
        let state = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let text = render_state_text(&state, tier, topics);
        let nodes: Vec<&NodeKbRecord> = state.nodes.values().collect();
        json!({
            "ok": true,
            "updated_epoch_s": state.updated_epoch_s,
            "tier": tier,
            "topics": topics,
            "node_count": nodes.len(),
            "text": text,
            "insights": state.insights,
            "nodes": nodes,
            "wire_recent": state.wire_recent,
        })
    }

    pub fn insights_json(&self) -> Value {
        let state = self.inner.read().unwrap_or_else(|e| e.into_inner());
        json!({
            "ok": true,
            "updated_epoch_s": state.updated_epoch_s,
            "count": state.insights.len(),
            "insights": state.insights,
        })
    }
}

pub fn render_state_text(state: &FleetKbState, tier: &str, topics: &str) -> String {
    let tier_norm = tier.trim().to_ascii_lowercase();
    let (max_chars, is_micro, is_full) = match tier_norm.as_str() {
        "micro" => (MICRO_MAX_CHARS, true, false),
        "full" => (FULL_MAX_CHARS, false, true),
        _ => (STANDARD_MAX_CHARS, false, false),
    };

    let t_fleet = topic_enabled(topics, "fleet");
    let t_therm = topic_enabled(topics, "thermals");
    let t_power = topic_enabled(topics, "power");
    let t_energy = topic_enabled(topics, "energy");
    let t_lora = topic_enabled(topics, "lora");
    let t_upd = topic_enabled(topics, "updates");
    let t_games = topic_enabled(topics, "games");
    let t_ai = topic_enabled(topics, "ai");
    let t_wire = topic_enabled(topics, "wire");

    let online_n = state.nodes.values().filter(|n| n.online).count();
    let offline_n = state.nodes.len().saturating_sub(online_n);
    let fleet_w: f32 = state
        .nodes
        .values()
        .filter(|n| n.online)
        .filter_map(|n| n.wall_w)
        .sum();
    let mut lines = Vec::new();
    lines.push(format!(
        "HRPC_KB tier={tier_norm} nodes_online={online_n} nodes_offline={offline_n} fleet_wall_w={fleet_w:.0} insights={}",
        state.insights.len()
    ));

    for n in state.nodes.values() {
        if !n.online {
            if t_fleet && !is_micro {
                lines.push(format!("NODE {} status=offline os={}", n.name, n.os));
            }
            continue;
        }
        let mut kv = vec![format!("NODE {}", n.name)];
        if t_fleet {
            kv.push(format!("os={}", n.os));
            if let Some(ref sha) = n.git_sha {
                kv.push(format!("hrpc_sha={sha}"));
            }
            if let Some(rtt) = n.rtt_ms
                && !n.is_local
            {
                kv.push(format!("rtt_ms={rtt}"));
            }
        }
        if t_therm {
            if let Some(c) = n.cpu_temp_c {
                kv.push(format!("cpu_c={c:.0}"));
            }
            if let Some(u) = n.cpu_util_pct
                && !is_micro
            {
                kv.push(format!("cpu_pct={u:.0}"));
            }
            if let Some(gc) = n.gpu_temp_c {
                kv.push(format!("gpu_c={gc:.0}"));
            }
            if let Some(gu) = n.gpu_util_pct
                && !is_micro
            {
                kv.push(format!("gpu_pct={gu:.0}"));
            }
            if let (Some(used), Some(total)) = (n.ram_used_gb, n.ram_total_gb)
                && !is_micro
            {
                kv.push(format!("ram_gb={used:.1}/{total:.0}"));
            }
        }
        if t_power {
            if let Some(w) = n.wall_w {
                kv.push(format!("wall_w={w:.0}"));
            }
            if !is_micro && n.trend.samples >= 2 {
                if let Some(avg) = n.trend.avg_wall_w {
                    kv.push(format!("avg_wall_w={avg:.0}"));
                }
                if let Some(peak) = n.trend.peak_cpu_c {
                    kv.push(format!("peak_cpu_c={peak:.0}"));
                }
                kv.push(format!("trend_samples={}", n.trend.samples));
            }
        }
        if t_energy {
            if let Some(soc) = n.energy_soc_pct {
                kv.push(format!("bluetti_soc_pct={soc:.0}"));
            }
            if let Some(grid) = n.energy_grid {
                kv.push(format!("energy_grid={}", if grid { "on" } else { "off" }));
            }
            if !is_micro {
                if let Some(dc) = n.energy_dc_w {
                    kv.push(format!("dc_w={dc:.0}"));
                }
                if let Some(ac) = n.energy_ac_w {
                    kv.push(format!("ac_w={ac:.0}"));
                }
            }
        }
        if t_lora {
            if let Some(cnt) = n.lora_neighbors {
                kv.push(format!("lora_neighbors={cnt}"));
            }
            if let Some(tx) = n.lora_tx_enabled {
                kv.push(format!("lora_mode={}", if tx { "tx" } else { "rx_only" }));
            }
            if !is_micro
                && let Some(cu) = n.lora_ch_util_pct
            {
                kv.push(format!("lora_ch_util_pct={cu:.1}"));
            }
        }
        if t_upd
            && let Some(p) = n.oem_pending
            && p > 0
        {
            kv.push(format!("oem_pending={p}"));
            if is_full
                && let Some(ref top) = n.oem_top
            {
                kv.push(format!("oem_top=\"{}\"", trunc_chars(top, 64)));
            }
        }
        if t_games
            && !is_micro
            && let Some(total) = n.games_total
            && total > 0
        {
            kv.push(format!(
                "games_total={total} games_primed={} games_ready={}",
                n.games_primed.unwrap_or(0),
                n.games_ready.unwrap_or(0)
            ));
        }
        if t_ai && n.llm_ready {
            kv.push(format!(
                "llm_ready={} llm_model={}",
                n.llm_provider.as_deref().unwrap_or("yes"),
                n.llm_model.as_deref().unwrap_or("default")
            ));
        }
        if is_full && !n.active_modules.is_empty() {
            kv.push(format!("modules={}", n.active_modules.join(",")));
        }
        lines.push(kv.join(" "));
    }

    if !state.insights.is_empty() {
        let cap = if is_micro { 3 } else if is_full { 16 } else { 8 };
        let insight_matches_topic = |code: &str| match code {
            "HOT_CPU" | "HOT_GPU" => t_therm,
            "HIGH_POWER" => t_power,
            "OFFLINE_PEER" => t_fleet,
            "OEM_UPDATES" | "HRPC_UPDATE" => t_upd,
            "UNLINKED_PRIMED_GAMES" => t_games,
            "ENERGY_OFF_GRID" => t_energy,
            "WIRE_CRITICAL" => t_wire,
            "LLM_READY" => t_ai,
            _ => true,
        };
        for ins in state
            .insights
            .iter()
            .filter(|ins| insight_matches_topic(&ins.code))
            .take(cap)
        {
            lines.push(format!(
                "INSIGHT severity={} code={} {}",
                ins.severity, ins.code, ins.message
            ));
        }
    }

    if t_wire && !is_micro && !state.wire_recent.is_empty() {
        let cap = if is_full { 12 } else { 5 };
        for pkt in state.wire_recent.iter().take(cap) {
            let from = str_at(pkt, "/from_node").unwrap_or_else(|| "?".into());
            let code = str_at(pkt, "/code").unwrap_or_else(|| "MSG".into());
            let prio = str_at(pkt, "/priority").unwrap_or_else(|| "info".into());
            let body = trunc_chars(&str_at(pkt, "/body").unwrap_or_default(), 72);
            lines.push(format!("WIRE from={from} prio={prio} code={code} body=\"{body}\""));
        }
    }

    let joined = lines.join("\n");
    trunc_chars(&joined, max_chars)
}

pub async fn serve_kb_json(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<KbQuery>,
) -> Response {
    if let Some(ref raw_target) = q.target
        && let Some(target) = remote_target(&st, raw_target)
    {
        let resp = hrpc_mesh::forward_rpc(
            &st.peers,
            &target,
            "kb.snapshot",
            json!({
                "tier": q.tier.as_deref().unwrap_or("standard"),
                "topics": q.topics.as_deref().unwrap_or("all"),
            }),
        )
        .await;
        return Json(resp).into_response();
    }
    let tier = q.tier.as_deref().unwrap_or("standard");
    let topics = q.topics.as_deref().unwrap_or("all");
    Json(st.fleet_kb.snapshot_json(tier, topics)).into_response()
}

pub async fn serve_kb_txt(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<KbQuery>,
) -> Response {
    if let Some(ref raw_target) = q.target
        && let Some(target) = remote_target(&st, raw_target)
    {
        let resp = hrpc_mesh::forward_rpc(
            &st.peers,
            &target,
            "kb.snapshot",
            json!({
                "tier": q.tier.as_deref().unwrap_or("standard"),
                "topics": q.topics.as_deref().unwrap_or("all"),
            }),
        )
        .await;
        let text = resp
            .result
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            text,
        )
            .into_response();
    }
    let tier = q.tier.as_deref().unwrap_or("standard");
    let topics = q.topics.as_deref().unwrap_or("all");
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        st.fleet_kb.render_text(tier, topics),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kb_render_uses_explicit_units_and_respects_tier_and_topic_budgets() {
        let mut st = FleetKbState::default();
        st.updated_epoch_s = 1000;
        st.nodes.insert(
            "hrpc-rpi".into(),
            NodeKbRecord {
                name: "hrpc-rpi".into(),
                os: "linux".into(),
                online: true,
                cpu_temp_c: Some(53.0),
                wall_w: Some(4.0),
                lora_connected: Some(true),
                lora_neighbors: Some(52),
                lora_tx_enabled: Some(false),
                energy_soc_pct: Some(68.0),
                energy_grid: Some(true),
                ..Default::default()
            },
        );
        st.nodes.insert(
            "mac-mini-m4".into(),
            NodeKbRecord {
                name: "mac-mini-m4".into(),
                os: "macos".into(),
                online: true,
                cpu_temp_c: Some(38.0),
                wall_w: Some(11.0),
                oem_pending: Some(33),
                oem_top: Some("Homebrew 33 outdated".into()),
                ..Default::default()
            },
        );
        st.insights = compute_insights(&st.nodes, &[]);

        let micro = render_state_text(&st, "micro", "all");
        assert!(micro.len() <= MICRO_MAX_CHARS);
        assert!(micro.contains("lora_neighbors=52"));
        assert!(micro.contains("wall_w=11"));
        assert!(micro.contains("oem_pending=33"));
        assert!(micro.contains("lora_mode=rx_only"));

        let only_lora = render_state_text(&st, "standard", "lora");
        assert!(only_lora.contains("lora_neighbors=52"));
        assert!(!only_lora.contains("oem_pending="));
    }

    #[test]
    fn kb_trends_and_insights_detect_hot_node_updates_and_offline_peers() {
        let mut trends = BTreeMap::new();
        for i in 0..75u64 {
            push_trend_point(
                &mut trends,
                "hot-box",
                TrendPoint {
                    ts_epoch_s: 1000 + i * 60,
                    cpu_temp_c: Some(70.0 + (i % 20) as f32),
                    gpu_temp_c: Some(65.0),
                    wall_w: Some(100.0 + i as f32),
                    online: true,
                },
            );
        }
        assert_eq!(trends["hot-box"].len(), MAX_TREND_POINTS);
        let sum = summarize_trend(&trends["hot-box"]);
        assert_eq!(sum.samples, MAX_TREND_POINTS);
        assert!(sum.peak_cpu_c.unwrap() >= 88.0);
        assert!(sum.avg_wall_w.unwrap() > 130.0);

        let mut nodes = BTreeMap::new();
        nodes.insert(
            "hot-box".into(),
            NodeKbRecord {
                name: "hot-box".into(),
                os: "windows".into(),
                online: true,
                cpu_temp_c: Some(88.0),
                oem_pending: Some(2),
                ..Default::default()
            },
        );
        nodes.insert(
            "ally-x".into(),
            NodeKbRecord {
                name: "ally-x".into(),
                os: "linux".into(),
                online: false,
                ..Default::default()
            },
        );
        let insights = compute_insights(&nodes, &[]);
        assert!(insights.iter().any(|i| i.code == "HOT_CPU"));
        assert!(insights.iter().any(|i| i.code == "OEM_UPDATES"));
        assert!(insights.iter().any(|i| i.code == "OFFLINE_PEER"));
    }
}
