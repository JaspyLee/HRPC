//! Fleet Wire (`hrpc-mod-wire`): Meshtastic-inspired ecosystem messaging & alert bus.
//!
//! Compact `<= 195 B` binary packets (with CRC-32), hop-limit flooding + dedup across
//! HRPC Tailscale/LAN peers, autonomous edge-triggered watchdog events, persistent
//! state across A/B hot-swaps, and opt-in RF-interlocked Meshtastic emergency phone relay.

use hrpc_core::{HrpcConfig, HrpcModule, ModuleManager};
use hrpc_mesh::PeerTable;
use hrpc_proto::{
    encode_wire_packet, format_lora_emergency_text, truncate_utf8, ModuleDescriptor, ModuleState,
    SlotId, SlotRole, WireChannel, WirePacket, WirePriority, MAX_LORA_TEXT_BYTES,
    MAX_WIRE_BODY_BYTES, MAX_WIRE_CODE_BYTES, MAX_WIRE_NODE_BYTES, MAX_WIRE_PACKET_BYTES,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_PERSISTED_PACKETS: usize = 40;
const LORA_COOLDOWN_SECS: u64 = 30;
const WATCHDOG_COOLDOWN_SECS: u64 = 300;
const WATCHDOG_POLL_SECS: u64 = 15;
const PEER_WARMUP_SECS: u64 = 45;
const OS_UPDATE_WARMUP_SECS: u64 = 60;
const OS_UPDATE_INTERVAL_SECS: u64 = 21_600;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsUpdateSnapshot {
    pub distro: String,
    pub pending_count: u32,
    pub security_count: u32,
    pub critical_packages: Vec<String>,
    pub sample_packages: Vec<String>,
    pub reboot_required: bool,
    pub checked_epoch_s: u64,
    pub supported: bool,
}

const CRITICAL_OS_PREFIXES: &[&str] = &[
    "linux-image",
    "linux-headers",
    "raspi-firmware",
    "tailscale",
    "openssh-server",
    "systemd",
    "bluez",
    "openssl",
    "libc6",
];

pub fn parse_apt_sim_output(stdout: &str) -> (u32, u32, Vec<String>, Vec<String>) {
    let mut pending = 0u32;
    let mut security = 0u32;
    let mut critical = Vec::new();
    let mut sample = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Inst ") else {
            continue;
        };
        let Some(pkg) = rest.split_whitespace().next() else {
            continue;
        };
        pending += 1;
        if trimmed.to_ascii_lowercase().contains("security") {
            security += 1;
        }
        if CRITICAL_OS_PREFIXES.iter().any(|p| pkg.starts_with(p))
            && !critical.iter().any(|existing: &String| existing == pkg)
            && critical.len() < 8
        {
            critical.push(pkg.to_string());
        }
        if sample.len() < 8 {
            sample.push(pkg.to_string());
        }
    }
    (pending, security, critical, sample)
}

#[cfg(target_os = "linux")]
pub fn probe_os_updates() -> OsUpdateSnapshot {
    use std::process::Command;

    let distro = fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|raw| {
            raw.lines()
                .find(|l| l.starts_with("PRETTY_NAME="))
                .map(|l| l.trim_start_matches("PRETTY_NAME=").trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".into());
    let reboot_required = Path::new("/var/run/reboot-required").exists();
    let mut snap = OsUpdateSnapshot {
        distro,
        reboot_required,
        checked_epoch_s: epoch_now(),
        supported: false,
        ..Default::default()
    };
    if let Ok(out) = Command::new("apt-get")
        .args(["-s", "-o", "Debug::NoLocking=1", "upgrade"])
        .output()
        && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let (pending, security, critical, sample) = parse_apt_sim_output(&stdout);
        snap.supported = true;
        snap.pending_count = pending;
        snap.security_count = security;
        snap.critical_packages = critical;
        snap.sample_packages = sample;
    }
    snap
}

#[cfg(not(target_os = "linux"))]
pub fn probe_os_updates() -> OsUpdateSnapshot {
    OsUpdateSnapshot {
        distro: std::env::consts::OS.to_string(),
        checked_epoch_s: epoch_now(),
        supported: false,
        ..Default::default()
    }
}

fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireConfig {
    pub lora_emergency_relay: bool,
    pub min_lora_priority: WirePriority,
    pub lora_target_node: Option<String>,
    pub lora_channel_index: u32,
    pub max_packets: usize,
    pub cpu_warn_c: f32,
    pub cpu_crit_c: f32,
    pub gpu_warn_c: f32,
    pub gpu_crit_c: f32,
}

impl Default for WireConfig {
    fn default() -> Self {
        Self {
            lora_emergency_relay: false,
            min_lora_priority: WirePriority::Emergency,
            lora_target_node: None,
            lora_channel_index: 0,
            max_packets: 160,
            cpu_warn_c: 88.0,
            cpu_crit_c: 95.0,
            gpu_warn_c: 85.0,
            gpu_crit_c: 92.0,
        }
    }
}

impl WireConfig {
    pub fn from_hrpc_config(cfg: &HrpcConfig) -> Self {
        let mut out = Self::default();
        let Some(tbl) = cfg.module_table("wire") else {
            return out;
        };
        if let Some(b) = tbl.get("lora_emergency_relay").and_then(|v| v.as_bool()) {
            out.lora_emergency_relay = b;
        }
        if let Some(s) = tbl
            .get("min_lora_priority")
            .and_then(|v| v.as_str())
            .and_then(WirePriority::parse)
        {
            out.min_lora_priority = s;
        }
        if let Some(s) = tbl
            .get("lora_target_node")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.lora_target_node = Some(s.to_string());
        }
        if let Some(n) = tbl.get("lora_channel_index").and_then(|v| v.as_integer()) {
            out.lora_channel_index = n.clamp(0, 7) as u32;
        }
        if let Some(n) = tbl.get("max_packets").and_then(|v| v.as_integer()) {
            out.max_packets = n.clamp(32, 512) as usize;
        }
        for (k, dst) in [
            ("cpu_warn_c", &mut out.cpu_warn_c),
            ("cpu_crit_c", &mut out.cpu_crit_c),
            ("gpu_warn_c", &mut out.gpu_warn_c),
            ("gpu_crit_c", &mut out.gpu_crit_c),
        ] {
            if let Some(f) = tbl
                .get(k)
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            {
                *dst = (f as f32).clamp(40.0, 120.0);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WirePolicy {
    lora_emergency_relay: bool,
    min_lora_priority: WirePriority,
    lora_target_node: Option<String>,
    lora_channel_index: u32,
}

impl From<&WireConfig> for WirePolicy {
    fn from(c: &WireConfig) -> Self {
        Self {
            lora_emergency_relay: c.lora_emergency_relay,
            min_lora_priority: c.min_lora_priority,
            lora_target_node: c.lora_target_node.clone(),
            lora_channel_index: c.lora_channel_index,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedWireState {
    #[serde(default)]
    policy_override: Option<WirePolicy>,
    #[serde(default)]
    packets: Vec<WirePacket>,
    #[serde(default)]
    next_id: u32,
}

fn save_state_atomic(path: &Path, st: &PersistedWireState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create wire state dir: {e}"))?;
    }
    let body = serde_json::to_string(st).map_err(|e| format!("serialize wire state: {e}"))?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, body).map_err(|e| format!("write wire state tmp: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename wire state: {e}"))
}

fn load_state_or_default(path: &Path) -> PersistedWireState {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

struct WireRuntime {
    policy: WirePolicy,
    packets: VecDeque<WirePacket>,
    seen: HashSet<(String, u32)>,
    next_id: u32,
    last_lora_tx: HashMap<(String, String), Instant>,
    last_lora_status: Option<String>,
    last_sync_epoch_s: Option<u64>,
    last_os_updates: Option<OsUpdateSnapshot>,
}

struct WatchdogState {
    started_at: Instant,
    emitted_startup: bool,
    degraded_mods: HashMap<String, String>,
    cpu_thermal_level: u8,
    gpu_thermal_level: u8,
    batt_level: u8,
    last_grid_present: Option<bool>,
    last_energy_tier: Option<String>,
    bluetti_low_alert: bool,
    last_update_remote: Option<String>,
    seen_quarantined: HashSet<String>,
    peer_online: HashMap<String, bool>,
    last_os_check: Option<Instant>,
    last_os_sig: Option<String>,
    last_reboot_alert: bool,
    cooldowns: HashMap<String, Instant>,
}

impl Default for WatchdogState {
    fn default() -> Self {
        Self {
            started_at: Instant::now(),
            emitted_startup: false,
            degraded_mods: HashMap::new(),
            cpu_thermal_level: 0,
            gpu_thermal_level: 0,
            batt_level: 0,
            last_grid_present: None,
            last_energy_tier: None,
            bluetti_low_alert: false,
            last_update_remote: None,
            seen_quarantined: HashSet::new(),
            peer_online: HashMap::new(),
            last_os_check: None,
            last_os_sig: None,
            last_reboot_alert: false,
            cooldowns: HashMap::new(),
        }
    }
}

impl WatchdogState {
    fn allow(&mut self, key: &str, cooldown_secs: u64) -> bool {
        let now = Instant::now();
        if let Some(last) = self.cooldowns.get(key)
            && now.duration_since(*last) < Duration::from_secs(cooldown_secs)
        {
            return false;
        }
        self.cooldowns.insert(key.to_string(), now);
        true
    }
}

pub struct WireModule {
    cfg: WireConfig,
    modules: Arc<ModuleManager>,
    peers: PeerTable,
    rt_handle: tokio::runtime::Handle,
    node_id: String,
    hostname: String,
    slot: SlotId,
    git_sha: String,
    state_path: PathBuf,
    runtime: Arc<Mutex<WireRuntime>>,
    running: Arc<AtomicBool>,
    role: Mutex<SlotRole>,
    worker: Mutex<Option<JoinHandle<()>>>,
    self_weak: Mutex<Weak<WireModule>>,
}

impl WireModule {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        hrpc_cfg: &HrpcConfig,
        modules: Arc<ModuleManager>,
        peers: PeerTable,
        rt_handle: tokio::runtime::Handle,
        node_id: String,
        hostname: String,
        slot: SlotId,
        git_sha: String,
    ) -> Arc<Self> {
        let state_dir = hrpc_hal::data_dir().join("state");
        let _ = fs::create_dir_all(&state_dir);
        let state_path = state_dir.join("wire_state.json");
        Self::new_with_state_path(
            WireConfig::from_hrpc_config(hrpc_cfg),
            modules,
            peers,
            rt_handle,
            node_id,
            hostname,
            slot,
            git_sha,
            state_path,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_state_path(
        cfg: WireConfig,
        modules: Arc<ModuleManager>,
        peers: PeerTable,
        rt_handle: tokio::runtime::Handle,
        node_id: String,
        hostname: String,
        slot: SlotId,
        git_sha: String,
        state_path: PathBuf,
    ) -> Arc<Self> {
        let persisted = load_state_or_default(&state_path);
        let policy = persisted
            .policy_override
            .clone()
            .unwrap_or_else(|| WirePolicy::from(&cfg));
        let mut packets = VecDeque::new();
        let mut seen = HashSet::new();
        for mut pkt in persisted.packets.into_iter().take(cfg.max_packets) {
            if pkt.wire_bytes == 0 {
                pkt.wire_bytes = encode_wire_packet(&pkt).len();
            }
            let key = (pkt.from_id.clone(), pkt.id);
            if seen.insert(key) {
                packets.push_back(pkt);
            }
        }
        let next_id = persisted.next_id.max(1);

        let arc = Arc::new(Self {
            cfg,
            modules,
            peers,
            rt_handle,
            node_id,
            hostname,
            slot,
            git_sha,
            state_path,
            runtime: Arc::new(Mutex::new(WireRuntime {
                policy,
                packets,
                seen,
                next_id,
                last_lora_tx: HashMap::new(),
                last_lora_status: None,
                last_sync_epoch_s: None,
                last_os_updates: None,
            })),
            running: Arc::new(AtomicBool::new(false)),
            role: Mutex::new(SlotRole::Standby),
            worker: Mutex::new(None),
            self_weak: Mutex::new(Weak::new()),
        });
        *arc.self_weak.lock() = Arc::downgrade(&arc);
        arc
    }

    /// Reconnect/new-peer hook wired into `hrpc_mesh::spawn_discovery_loop_with_hook`.
    pub fn reconnect_hook(self: &Arc<Self>) -> Arc<dyn Fn(bool) + Send + Sync> {
        let me = Arc::clone(self);
        Arc::new(move |_was_reconnect| {
            if *me.role.lock() == SlotRole::Active && me.running.load(Ordering::Relaxed) {
                me.sync_from_peers();
            }
        })
    }

    fn persist_locked(&self, rt: &WireRuntime) {
        let st = PersistedWireState {
            policy_override: Some(rt.policy.clone()),
            packets: rt
                .packets
                .iter()
                .take(MAX_PERSISTED_PACKETS)
                .cloned()
                .collect(),
            next_id: rt.next_id,
        };
        let _ = save_state_atomic(&self.state_path, &st);
    }

    fn normalize_packet(&self, mut pkt: WirePacket) -> WirePacket {
        pkt.from_node = truncate_utf8(pkt.from_node.trim(), MAX_WIRE_NODE_BYTES);
        if pkt.from_node.is_empty() {
            pkt.from_node = "unknown".to_string();
        }
        if pkt.from_id.trim().is_empty() {
            pkt.from_id = pkt.from_node.clone();
        }
        pkt.code = truncate_utf8(pkt.code.trim(), MAX_WIRE_CODE_BYTES);
        pkt.body = truncate_utf8(pkt.body.trim(), MAX_WIRE_BODY_BYTES);
        pkt.hop_limit = pkt.hop_limit.min(7);
        if pkt.ts_epoch_s == 0 {
            pkt.ts_epoch_s = epoch_now();
        }
        pkt.wire_bytes = encode_wire_packet(&pkt).len();
        pkt
    }

    fn record_packet(&self, pkt: WirePacket) -> Option<WirePacket> {
        let pkt = self.normalize_packet(pkt);
        let key = (pkt.from_id.clone(), pkt.id);
        let mut rt = self.runtime.lock();
        if !rt.seen.insert(key) {
            return None;
        }
        rt.packets.push_front(pkt.clone());
        while rt.packets.len() > self.cfg.max_packets {
            if let Some(evicted) = rt.packets.pop_back() {
                rt.seen.remove(&(evicted.from_id, evicted.id));
            }
        }
        self.persist_locked(&rt);
        Some(pkt)
    }

    fn find_lora_peer(&self) -> Option<String> {
        let peers = self.peers.read();
        peers
            .iter()
            .find(|p| {
                p.online
                    && p.node_id.as_deref() != Some(self.node_id.as_str())
                    && (p.capabilities.iter().any(|c| c == "lora_mesh" || c == "bq_station_g3")
                        || p.modules.iter().any(|m| m.id == "lora_mesh" && m.enabled))
            })
            .map(|p| p.name.clone())
    }

    fn has_local_lora(&self) -> bool {
        self.modules
            .list_statuses()
            .iter()
            .any(|m| m.id == "lora_mesh" && m.enabled)
    }

    fn mark_lora_result(&self, from_id: &str, pkt_id: u32, relayed: bool, status: String) {
        let mut rt = self.runtime.lock();
        rt.last_lora_status = Some(status);
        if relayed
            && let Some(p) = rt
                .packets
                .iter_mut()
                .find(|x| x.from_id == from_id && x.id == pkt_id)
        {
            p.lora_relayed = true;
            p.wire_bytes = encode_wire_packet(p).len();
            self.persist_locked(&rt);
        }
    }

    fn try_lora_relay(&self, pkt: &mut WirePacket) {
        let (policy, allowed_by_cooldown) = {
            let mut rt = self.runtime.lock();
            if !rt.policy.lora_emergency_relay
                || !pkt.lora_eligible
                || pkt.priority < rt.policy.min_lora_priority
                || pkt.lora_relayed
            {
                return;
            }
            let ck = (pkt.from_node.clone(), pkt.code.clone());
            let now = Instant::now();
            let cooled = rt
                .last_lora_tx
                .get(&ck)
                .is_none_or(|t| now.duration_since(*t) >= Duration::from_secs(LORA_COOLDOWN_SECS));
            if cooled {
                rt.last_lora_tx.insert(ck, now);
            }
            (rt.policy.clone(), cooled)
        };
        if !allowed_by_cooldown {
            self.mark_lora_result(
                &pkt.from_id,
                pkt.id,
                false,
                format!("LoRa cooldown active for {}:{}", pkt.from_node, pkt.code),
            );
            return;
        }

        let text = format_lora_emergency_text(pkt);
        let mut params = json!({
            "text": text,
            "channel": policy.lora_channel_index,
        });
        if let Some(ref target) = policy.lora_target_node {
            params["to"] = json!(target);
        }

        if self.has_local_lora() {
            let resp = self.modules.dispatch_rpc("lora_mesh.send_text", params);
            if resp.ok {
                pkt.lora_relayed = true;
                self.mark_lora_result(
                    &pkt.from_id,
                    pkt.id,
                    true,
                    format!("Relayed locally via lora_mesh ({} B)", text.len()),
                );
            } else {
                let err = resp.error.unwrap_or_else(|| "lora send failed".into());
                self.mark_lora_result(
                    &pkt.from_id,
                    pkt.id,
                    false,
                    format!("Blocked/failed locally: {err}"),
                );
            }
            return;
        }

        let Some(lora_peer) = self.find_lora_peer() else {
            self.mark_lora_result(
                &pkt.from_id,
                pkt.id,
                false,
                "No online lora_mesh gateway peer".into(),
            );
            return;
        };

        let peers = Arc::clone(&self.peers);
        let runtime = Arc::clone(&self.runtime);
        let state_path = self.state_path.clone();
        let from_id = pkt.from_id.clone();
        let pkt_id = pkt.id;
        let text_len = text.len();
        self.rt_handle.spawn(async move {
            let resp =
                hrpc_mesh::forward_rpc(&peers, &lora_peer, "lora_mesh.send_text", params).await;
            let mut rt = runtime.lock();
            if resp.ok {
                rt.last_lora_status = Some(format!("Relayed via {lora_peer} ({text_len} B)"));
                if let Some(p) = rt
                    .packets
                    .iter_mut()
                    .find(|x| x.from_id == from_id && x.id == pkt_id)
                {
                    p.lora_relayed = true;
                    p.wire_bytes = encode_wire_packet(p).len();
                    let st = PersistedWireState {
                        policy_override: Some(rt.policy.clone()),
                        packets: rt
                            .packets
                            .iter()
                            .take(MAX_PERSISTED_PACKETS)
                            .cloned()
                            .collect(),
                        next_id: rt.next_id,
                    };
                    let _ = save_state_atomic(&state_path, &st);
                }
            } else {
                let err = resp.error.unwrap_or_else(|| "remote lora error".into());
                rt.last_lora_status = Some(format!("Blocked/failed via {lora_peer}: {err}"));
            }
        });
    }

    fn flood_to_peers(&self, pkt: &WirePacket, exclude_node: Option<&str>) {
        if pkt.hop_limit <= 1 {
            return;
        }
        let mut relay_pkt = pkt.clone();
        relay_pkt.hop_limit = relay_pkt.hop_limit.saturating_sub(1);
        let payload = match serde_json::to_value(&relay_pkt) {
            Ok(v) => v,
            Err(_) => return,
        };

        let targets: Vec<String> = self
            .peers
            .read()
            .iter()
            .filter(|p| {
                if !p.online {
                    return false;
                }
                if p.node_id.as_deref() == Some(self.node_id.as_str()) {
                    return false;
                }
                if let Some(ex) = exclude_node
                    && (p.name.eq_ignore_ascii_case(ex)
                        || p.node_id.as_deref() == Some(ex)
                        || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(ex)))
                {
                    return false;
                }
                p.modules.iter().any(|m| m.id == "wire" && m.enabled)
                    || p.capabilities.iter().any(|c| c == "fleet_wire")
            })
            .map(|p| p.name.clone())
            .collect();

        for peer_name in targets {
            let peers = Arc::clone(&self.peers);
            let params = json!({
                "packet": payload,
                "origin_peer": self.hostname,
            });
            self.rt_handle.spawn(async move {
                let _ = hrpc_mesh::forward_rpc(&peers, &peer_name, "wire.ingest", params).await;
            });
        }
    }

    pub fn sync_from_peers(self: &Arc<Self>) {
        let since_epoch_s = {
            let rt = self.runtime.lock();
            rt.packets
                .front()
                .map(|p| p.ts_epoch_s.saturating_sub(60))
                .unwrap_or(0)
        };
        let targets: Vec<String> = self
            .peers
            .read()
            .iter()
            .filter(|p| {
                p.online
                    && p.node_id.as_deref() != Some(self.node_id.as_str())
                    && (p.modules.iter().any(|m| m.id == "wire" && m.enabled)
                        || p.capabilities.iter().any(|c| c == "fleet_wire"))
            })
            .map(|p| p.name.clone())
            .collect();

        for peer_name in targets {
            let peers = Arc::clone(&self.peers);
            let me = Arc::clone(self);
            self.rt_handle.spawn(async move {
                let resp = hrpc_mesh::forward_rpc(
                    &peers,
                    &peer_name,
                    "wire.feed",
                    json!({ "since_epoch_s": since_epoch_s, "limit": 40 }),
                )
                .await;
                if resp.ok
                    && let Some(arr) = resp.result.get("packets").and_then(|v| v.as_array())
                {
                    let mut merged = 0usize;
                    for item in arr.iter().rev() {
                        if let Ok(pkt) = serde_json::from_value::<WirePacket>(item.clone())
                            && me.record_packet(pkt).is_some()
                        {
                            merged += 1;
                        }
                    }
                    if merged > 0 {
                        let mut rt = me.runtime.lock();
                        rt.last_sync_epoch_s = Some(epoch_now());
                    }
                }
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_local(
        self: &Arc<Self>,
        channel: WireChannel,
        priority: WirePriority,
        code: &str,
        body: &str,
        lora_eligible: bool,
        want_ack: bool,
        to_node: Option<String>,
        hop_limit: u8,
    ) -> WirePacket {
        let id = {
            let mut rt = self.runtime.lock();
            let id = rt.next_id;
            rt.next_id = rt.next_id.wrapping_add(1).max(1);
            id
        };
        let pkt = WirePacket {
            id,
            from_node: self.hostname.clone(),
            from_id: self.node_id.clone(),
            to_node,
            channel,
            priority,
            hop_limit: hop_limit.clamp(1, 7),
            want_ack,
            lora_eligible,
            ts_epoch_s: epoch_now(),
            code: code.to_string(),
            body: body.to_string(),
            lora_relayed: false,
            acked: false,
            wire_bytes: 0,
        };
        let mut stored = self.record_packet(pkt.clone()).unwrap_or_else(|| self.normalize_packet(pkt));
        self.try_lora_relay(&mut stored);
        self.flood_to_peers(&stored, None);
        stored
    }

    fn ingest_remote(
        &self,
        pkt: WirePacket,
        origin_peer: Option<&str>,
    ) -> (bool, WirePacket) {
        let Some(mut stored) = self.record_packet(pkt.clone()) else {
            return (false, self.normalize_packet(pkt));
        };
        self.try_lora_relay(&mut stored);
        let exclude = origin_peer.or(Some(stored.from_id.as_str()));
        self.flood_to_peers(&stored, exclude);
        (true, stored)
    }

    fn status_json(&self) -> Value {
        let rt = self.runtime.lock();
        let unread_count = rt.packets.iter().filter(|p| !p.acked).count();
        let emergency_count = rt
            .packets
            .iter()
            .filter(|p| !p.acked && p.priority >= WirePriority::Critical)
            .count();
        let lora_relayed_count = rt.packets.iter().filter(|p| p.lora_relayed).count();
        let lora_host = if self.has_local_lora() {
            Some(self.hostname.clone())
        } else {
            self.find_lora_peer()
        };
        json!({
            "ok": true,
            "node_name": self.hostname,
            "node_id": self.node_id,
            "packet_count": rt.packets.len(),
            "unread_count": unread_count,
            "critical_unread": emergency_count,
            "lora_relayed_count": lora_relayed_count,
            "max_packets": self.cfg.max_packets,
            "max_wire_bytes": MAX_WIRE_PACKET_BYTES,
            "max_lora_text_bytes": MAX_LORA_TEXT_BYTES,
            "lora_emergency_relay": rt.policy.lora_emergency_relay,
            "min_lora_priority": rt.policy.min_lora_priority.as_str(),
            "lora_target_node": rt.policy.lora_target_node,
            "lora_channel_index": rt.policy.lora_channel_index,
            "lora_gateway_host": lora_host,
            "lora_gateway_local": self.has_local_lora(),
            "last_lora_status": rt.last_lora_status,
            "last_sync_epoch_s": rt.last_sync_epoch_s,
            "os_updates": rt.last_os_updates,
            "latest": rt.packets.front(),
        })
    }

    fn emit_os_update_help(&self, snap: &OsUpdateSnapshot) -> Option<WirePacket> {
        let (chan, prio, code, body) = if snap.pending_count > 0 {
            let is_sec = snap.security_count > 0 || !snap.critical_packages.is_empty();
            if is_sec {
                let crit_str = if snap.critical_packages.is_empty() {
                    String::new()
                } else {
                    format!(
                        " [{}]",
                        snap.critical_packages
                            .iter()
                            .take(3)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let non_sec = snap.pending_count.saturating_sub(snap.security_count);
                (
                    WireChannel::Update,
                    WirePriority::Warning,
                    "OS_SEC_HELP",
                    format!(
                        "{} sec + {} OS pkg(s){} — open /setup",
                        snap.security_count, non_sec, crit_str
                    ),
                )
            } else {
                (
                    WireChannel::Update,
                    WirePriority::Notice,
                    "OS_UPD_HELP",
                    format!(
                        "{} core OS updates ready — open /setup to approve",
                        snap.pending_count
                    ),
                )
            }
        } else if snap.reboot_required {
            (
                WireChannel::Alert,
                WirePriority::Warning,
                "OS_REBOOT",
                "Core OS update staged — reboot required (/setup)".to_string(),
            )
        } else {
            return None;
        };

        let id = {
            let mut rt = self.runtime.lock();
            let id = rt.next_id;
            rt.next_id = rt.next_id.wrapping_add(1).max(1);
            id
        };
        let pkt = WirePacket {
            id,
            from_node: self.hostname.clone(),
            from_id: self.node_id.clone(),
            to_node: None,
            channel: chan,
            priority: prio,
            hop_limit: 3,
            want_ack: true,
            lora_eligible: false,
            ts_epoch_s: epoch_now(),
            code: code.to_string(),
            body: truncate_utf8(&body, MAX_WIRE_BODY_BYTES).to_string(),
            lora_relayed: false,
            acked: false,
            wire_bytes: 0,
        };
        let mut stored = self
            .record_packet(pkt.clone())
            .unwrap_or_else(|| self.normalize_packet(pkt));
        self.try_lora_relay(&mut stored);
        self.flood_to_peers(&stored, None);
        Some(stored)
    }

    fn watchdog_tick(self: &Arc<Self>, wd: &mut WatchdogState) {
        if !wd.emitted_startup {
            wd.emitted_startup = true;
            let sha = if self.git_sha.is_empty() || self.git_sha == "unknown" {
                String::new()
            } else {
                format!(" @ {}", self.git_sha)
            };
            self.emit_local(
                WireChannel::System,
                WirePriority::Info,
                "NODE_UP",
                &format!(
                    "Slot {} active{sha}",
                    self.slot.as_str().to_ascii_uppercase()
                ),
                false,
                false,
                None,
                3,
            );
        }

        // 1. Local module health transitions.
        let statuses = self.modules.list_statuses();
        let mut active_degraded = HashSet::new();
        for m in &statuses {
            if !m.enabled || m.id == "wire" {
                continue;
            }
            if m.state == ModuleState::Degraded {
                active_degraded.insert(m.id.clone());
                let err_sig = m.last_error.clone().unwrap_or_else(|| "degraded".into());
                let changed = wd.degraded_mods.get(&m.id) != Some(&err_sig);
                if changed && wd.allow(&format!("mod_err:{}", m.id), WATCHDOG_COOLDOWN_SECS) {
                    wd.degraded_mods.insert(m.id.clone(), err_sig.clone());
                    self.emit_local(
                        WireChannel::Alert,
                        WirePriority::Warning,
                        "MOD_ERR",
                        &format!("{} degraded: {}", m.id, truncate_utf8(&err_sig, 96)),
                        false,
                        true,
                        None,
                        3,
                    );
                }
            }
        }
        let recovered: Vec<String> = wd
            .degraded_mods
            .keys()
            .filter(|id| !active_degraded.contains(*id))
            .cloned()
            .collect();
        for id in recovered {
            wd.degraded_mods.remove(&id);
            self.emit_local(
                WireChannel::Alert,
                WirePriority::Notice,
                "MOD_OK",
                &format!("{id} recovered to active"),
                false,
                false,
                None,
                3,
            );
        }

        // 2. Local telemetry (thermals & portable battery).
        if statuses.iter().any(|m| m.id == "telemetry" && m.enabled) {
            let resp = self.modules.dispatch_rpc("telemetry.snapshot", json!({}));
            if resp.ok {
                let v = resp.result;
                if let Some(cpu_t) = v.pointer("/cpu/temp_c").and_then(|x| x.as_f64()).map(|f| f as f32) {
                    let level = if cpu_t >= self.cfg.cpu_crit_c {
                        2
                    } else if cpu_t >= self.cfg.cpu_warn_c {
                        1
                    } else if cpu_t <= self.cfg.cpu_warn_c - 6.0 {
                        0
                    } else {
                        wd.cpu_thermal_level
                    };
                    if level > wd.cpu_thermal_level && wd.allow("cpu_therm", WATCHDOG_COOLDOWN_SECS) {
                        let (prio, code, lora) = if level == 2 {
                            (WirePriority::Critical, "CPU_CRIT", true)
                        } else {
                            (WirePriority::Warning, "CPU_HOT", false)
                        };
                        self.emit_local(
                            WireChannel::Thermal,
                            prio,
                            code,
                            &format!("CPU {cpu_t:.1} C"),
                            lora,
                            true,
                            None,
                            3,
                        );
                    }
                    wd.cpu_thermal_level = level;
                }
                if let Some(gpu_t) = v.pointer("/gpu/temp_c").and_then(|x| x.as_f64()).map(|f| f as f32) {
                    let level = if gpu_t >= self.cfg.gpu_crit_c {
                        2
                    } else if gpu_t >= self.cfg.gpu_warn_c {
                        1
                    } else if gpu_t <= self.cfg.gpu_warn_c - 6.0 {
                        0
                    } else {
                        wd.gpu_thermal_level
                    };
                    if level > wd.gpu_thermal_level && wd.allow("gpu_therm", WATCHDOG_COOLDOWN_SECS) {
                        let (prio, code, lora) = if level == 2 {
                            (WirePriority::Critical, "GPU_CRIT", true)
                        } else {
                            (WirePriority::Warning, "GPU_HOT", false)
                        };
                        self.emit_local(
                            WireChannel::Thermal,
                            prio,
                            code,
                            &format!("GPU {gpu_t:.1} C"),
                            lora,
                            true,
                            None,
                            3,
                        );
                    }
                    wd.gpu_thermal_level = level;
                }
                let batt_pct = v
                    .pointer("/battery/capacity_pct")
                    .or_else(|| v.pointer("/battery/percent"))
                    .and_then(|x| x.as_f64())
                    .map(|f| f as f32);
                let charging = v
                    .pointer("/battery/charging")
                    .or_else(|| v.pointer("/battery/ac_connected"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                if let Some(pct) = batt_pct {
                    let level = if charging || pct >= 22.0 {
                        0
                    } else if pct <= 8.0 {
                        2
                    } else if pct <= 15.0 {
                        1
                    } else {
                        wd.batt_level
                    };
                    if level > wd.batt_level && wd.allow("batt_low", WATCHDOG_COOLDOWN_SECS) {
                        if level == 2 {
                            self.emit_local(
                                WireChannel::Power,
                                WirePriority::Emergency,
                                "BATT_CRIT",
                                &format!("Battery critical at {pct:.0}% (discharging)"),
                                true,
                                true,
                                None,
                                3,
                            );
                        } else {
                            self.emit_local(
                                WireChannel::Power,
                                WirePriority::Warning,
                                "BATT_LOW",
                                &format!("Battery low at {pct:.0}% (discharging)"),
                                false,
                                true,
                                None,
                                3,
                            );
                        }
                    }
                    wd.batt_level = level;
                }
            }
        }

        // 3. Local Energy Storage (e.g. Bluetti Elite 300 on hrpc-rpi).
        if statuses.iter().any(|m| m.id == "energy" && m.enabled) {
            let resp = self.modules.dispatch_rpc("energy.status", json!({}));
            if resp.ok
                && let Some(snap) = resp.result.get("snapshot").filter(|s| !s.is_null())
            {
                let grid = snap.get("grid_present").and_then(|v| v.as_bool());
                let soc = snap.get("soc_pct").and_then(|v| v.as_f64()).map(|f| f as f32);
                let dc_w = snap.get("dc_output_w").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let ac_w = snap.get("ac_output_w").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let tier = resp
                    .result
                    .get("tier")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let tier_lbl = resp
                    .result
                    .get("tier_label")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");

                if let (Some(prev), Some(cur)) = (wd.last_grid_present, grid)
                    && prev != cur
                {
                    if !cur {
                        let soc_txt = soc.map(|s| format!("{s:.0}% SoC")).unwrap_or_default();
                        self.emit_local(
                            WireChannel::Power,
                            WirePriority::Emergency,
                            "GRID_LOSS",
                            &format!("Grid lost! {soc_txt}, {ac_w:.0}W AC / {dc_w:.0}W DC"),
                            true,
                            true,
                            None,
                            3,
                        );
                    } else {
                        self.emit_local(
                            WireChannel::Power,
                            WirePriority::Notice,
                            "GRID_OK",
                            "AC grid power restored",
                            false,
                            false,
                            None,
                            3,
                        );
                    }
                }
                if grid.is_some() {
                    wd.last_grid_present = grid;
                }
                if let Some(ref t) = tier {
                    if let Some(ref prev_t) = wd.last_energy_tier
                        && prev_t != t
                        && wd.allow("energy_tier", 60)
                    {
                        self.emit_local(
                            WireChannel::Power,
                            WirePriority::Notice,
                            "ENERGY_TIER",
                            &format!("Tier -> {tier_lbl}"),
                            false,
                            false,
                            None,
                            3,
                        );
                    }
                    wd.last_energy_tier = Some(t.clone());
                }
                if let (Some(false), Some(s)) = (grid, soc) {
                    if s <= 20.0 && !wd.bluetti_low_alert && wd.allow("bluetti_low", WATCHDOG_COOLDOWN_SECS) {
                        wd.bluetti_low_alert = true;
                        self.emit_local(
                            WireChannel::Power,
                            WirePriority::Emergency,
                            "BLUETTI_LOW",
                            &format!("Station SoC low: {s:.0}% on battery ({dc_w:.0}W DC)"),
                            true,
                            true,
                            None,
                            3,
                        );
                    } else if s >= 28.0 {
                        wd.bluetti_low_alert = false;
                    }
                } else if grid == Some(true) {
                    wd.bluetti_low_alert = false;
                }
            }
        }

        // 4. Local update gossip & quarantine alerts.
        if statuses.iter().any(|m| m.id == "update" && m.enabled) {
            let resp = self.modules.dispatch_rpc("update.status", json!({}));
            if resp.ok {
                let v = resp.result;
                let behind = v.get("commits_behind").and_then(|x| x.as_u64()).unwrap_or(0);
                let remote = v.get("remote_sha").and_then(|x| x.as_str()).map(|s| s.to_string());
                if behind > 0
                    && let Some(ref rem) = remote
                    && wd.last_update_remote.as_deref() != Some(rem.as_str())
                {
                    wd.last_update_remote = Some(rem.clone());
                    self.emit_local(
                        WireChannel::Update,
                        WirePriority::Notice,
                        "UPDATE_AVAIL",
                        &format!("{rem} available ({behind} commit(s) behind)"),
                        false,
                        false,
                        None,
                        2,
                    );
                }
                if let Some(qobj) = v.get("quarantined_shas").and_then(|x| x.as_object()) {
                    for (sha, reason) in qobj {
                        if wd.seen_quarantined.insert(sha.clone()) {
                            let r = reason.as_str().unwrap_or("health failed");
                            self.emit_local(
                                WireChannel::Update,
                                WirePriority::Critical,
                                "UPDATE_QUAR",
                                &format!("Quarantined {sha}: {}", truncate_utf8(r, 80)),
                                false,
                                true,
                                None,
                                3,
                            );
                        }
                    }
                }
            }
        }

        // 5. HRPC peer online/offline transitions (after 45 s warmup).
        let warmed = wd.started_at.elapsed() >= Duration::from_secs(PEER_WARMUP_SECS);
        let peer_rows: Vec<(String, bool)> = self
            .peers
            .read()
            .iter()
            .filter(|p| {
                p.node_id.is_some()
                    && p.node_id.as_deref() != Some(self.node_id.as_str())
            })
            .map(|p| (p.name.clone(), p.online))
            .collect();
        for (name, online) in peer_rows {
            if let Some(prev) = wd.peer_online.insert(name.clone(), online)
                && prev != online
                && warmed
            {
                if online {
                    self.emit_local(
                        WireChannel::Mesh,
                        WirePriority::Notice,
                        "PEER_UP",
                        &format!("{name} joined fleet"),
                        false,
                        false,
                        None,
                        2,
                    );
                } else {
                    self.emit_local(
                        WireChannel::Mesh,
                        WirePriority::Warning,
                        "PEER_DOWN",
                        &format!("{name} went offline"),
                        false,
                        false,
                        None,
                        2,
                    );
                }
            }
        }
        // 6. Core OS update check (every 6h after 60s warmup; zero-root apt dry-run).
        if wd.started_at.elapsed() >= Duration::from_secs(OS_UPDATE_WARMUP_SECS) {
            let due = wd
                .last_os_check
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(OS_UPDATE_INTERVAL_SECS));
            if due {
                wd.last_os_check = Some(Instant::now());
                let snap = probe_os_updates();
                if snap.supported {
                    let sig = format!("{}:{}:{}", snap.pending_count, snap.security_count, snap.reboot_required);
                    if snap.pending_count > 0 && wd.last_os_sig.as_deref() != Some(sig.as_str()) {
                        let _ = self.emit_os_update_help(&snap);
                        wd.last_os_sig = Some(sig);
                    }
                    if snap.reboot_required && !wd.last_reboot_alert {
                        wd.last_reboot_alert = true;
                        self.emit_local(
                            WireChannel::Alert,
                            WirePriority::Warning,
                            "OS_REBOOT",
                            "Core OS update staged — reboot required (/setup)",
                            false,
                            true,
                            None,
                            3,
                        );
                    } else if !snap.reboot_required {
                        wd.last_reboot_alert = false;
                    }
                }
                self.runtime.lock().last_os_updates = Some(snap);
            }
        }
    }

    fn spawn_worker(self: &Arc<Self>) {
        if self.worker.lock().is_some() {
            return;
        }
        let me = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("hrpc-wire-wd".into())
            .spawn(move || {
                let mut wd = WatchdogState::default();
                while me.running.load(Ordering::Relaxed)
                    && *me.role.lock() == SlotRole::Active
                {
                    me.watchdog_tick(&mut wd);
                    for _ in 0..WATCHDOG_POLL_SECS {
                        if !me.running.load(Ordering::Relaxed)
                            || *me.role.lock() != SlotRole::Active
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            })
            .ok();
        *self.worker.lock() = handle;
    }

    fn stop_worker(&self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
    }
}

impl HrpcModule for WireModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "wire".into(),
            name: "Fleet Wire & Alert Bus".into(),
            category: "Mesh".into(),
            version: "0.1.0".into(),
            description: "Meshtastic-inspired <=195B packet event bus, live Home ticker, peer flood/sync, and opt-in RF-interlocked emergency phone relay.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "fleet_wire".into(),
            "event_ticker".into(),
            "packet_codec".into(),
            "lora_emergency_bridge".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Standby {
            ModuleState::Standby
        } else {
            ModuleState::Active
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::Relaxed);
        if role == SlotRole::Active
            && let Some(me) = self.self_weak.lock().upgrade()
        {
            me.spawn_worker();
            me.sync_from_peers();
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.stop_worker();
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        self.running.store(true, Ordering::Relaxed);
        if let Some(me) = self.self_weak.lock().upgrade() {
            me.spawn_worker();
            me.sync_from_peers();
        }
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        self.stop_worker();
        *self.role.lock() = SlotRole::Standby;
        self.running.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "wire.status" => Ok(self.status_json()),
            "wire.feed" => {
                let limit = params
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(40)
                    .clamp(1, 200) as usize;
                let since = params
                    .get("since_epoch_s")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let chan_filter = params
                    .get("channel")
                    .and_then(|v| v.as_str())
                    .and_then(WireChannel::parse);
                let min_prio = params
                    .get("min_priority")
                    .and_then(|v| v.as_str())
                    .and_then(WirePriority::parse);
                let only_unread = params
                    .get("unread_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let rt = self.runtime.lock();
                let packets: Vec<WirePacket> = rt
                    .packets
                    .iter()
                    .filter(|p| {
                        p.ts_epoch_s >= since
                            && chan_filter.is_none_or(|c| p.channel == c)
                            && min_prio.is_none_or(|mp| p.priority >= mp)
                            && (!only_unread || !p.acked)
                    })
                    .take(limit)
                    .cloned()
                    .collect();
                let unread_count = rt.packets.iter().filter(|p| !p.acked).count();
                Ok(json!({
                    "ok": true,
                    "count": packets.len(),
                    "unread_count": unread_count,
                    "packets": packets,
                }))
            }
            "wire.preview_packet" => {
                let channel = params
                    .get("channel")
                    .and_then(|v| v.as_str())
                    .and_then(WireChannel::parse)
                    .unwrap_or(WireChannel::Operator);
                let priority = params
                    .get("priority")
                    .and_then(|v| v.as_str())
                    .and_then(WirePriority::parse)
                    .unwrap_or(WirePriority::Info);
                let code = params
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("OP_MSG");
                let body = params
                    .get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let pkt = self.normalize_packet(WirePacket {
                    id: 0,
                    from_node: self.hostname.clone(),
                    from_id: self.node_id.clone(),
                    to_node: None,
                    channel,
                    priority,
                    hop_limit: 3,
                    want_ack: priority >= WirePriority::Warning,
                    lora_eligible: priority >= WirePriority::Emergency,
                    ts_epoch_s: epoch_now(),
                    code: code.to_string(),
                    body: body.to_string(),
                    lora_relayed: false,
                    acked: false,
                    wire_bytes: 0,
                });
                let encoded = encode_wire_packet(&pkt);
                let lora_text = format_lora_emergency_text(&pkt);
                Ok(json!({
                    "ok": true,
                    "wire_bytes": encoded.len(),
                    "max_wire_bytes": MAX_WIRE_PACKET_BYTES,
                    "lora_text": lora_text,
                    "lora_text_bytes": lora_text.len(),
                    "max_lora_text_bytes": MAX_LORA_TEXT_BYTES,
                    "fits_single_lora_frame": encoded.len() <= MAX_WIRE_PACKET_BYTES,
                }))
            }
            "wire.emit" => {
                let body = params
                    .get("body")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing non-empty 'body'".to_string())?;
                let channel = params
                    .get("channel")
                    .and_then(|v| v.as_str())
                    .and_then(WireChannel::parse)
                    .unwrap_or(WireChannel::Operator);
                let priority = params
                    .get("priority")
                    .and_then(|v| v.as_str())
                    .and_then(WirePriority::parse)
                    .unwrap_or(WirePriority::Info);
                let code = params
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or(if priority >= WirePriority::Emergency {
                        "EMERG"
                    } else if channel == WireChannel::Operator {
                        "OP_MSG"
                    } else {
                        "EVENT"
                    });
                let lora_eligible = params
                    .get("lora_eligible")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(priority >= WirePriority::Emergency);
                let want_ack = params
                    .get("want_ack")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(priority >= WirePriority::Warning);
                let hop_limit = params
                    .get("hop_limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(3)
                    .clamp(1, 7) as u8;
                let to_node = params
                    .get("to_node")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());

                // Build a temporary Arc-compatible call via emit_inner (no extra clone needed).
                let id = {
                    let mut rt = self.runtime.lock();
                    let id = rt.next_id;
                    rt.next_id = rt.next_id.wrapping_add(1).max(1);
                    id
                };
                let pkt = WirePacket {
                    id,
                    from_node: self.hostname.clone(),
                    from_id: self.node_id.clone(),
                    to_node,
                    channel,
                    priority,
                    hop_limit,
                    want_ack,
                    lora_eligible,
                    ts_epoch_s: epoch_now(),
                    code: code.to_string(),
                    body: body.to_string(),
                    lora_relayed: false,
                    acked: false,
                    wire_bytes: 0,
                };
                let mut stored = self
                    .record_packet(pkt.clone())
                    .unwrap_or_else(|| self.normalize_packet(pkt));
                self.try_lora_relay(&mut stored);
                self.flood_to_peers(&stored, None);
                Ok(json!({ "ok": true, "packet": stored }))
            }
            "wire.ingest" => {
                let raw_pkt = params
                    .get("packet")
                    .cloned()
                    .ok_or_else(|| "missing 'packet' object".to_string())?;
                let pkt: WirePacket = serde_json::from_value(raw_pkt)
                    .map_err(|e| format!("invalid WirePacket: {e}"))?;
                let origin_peer = params.get("origin_peer").and_then(|v| v.as_str());
                let (accepted, stored) = self.ingest_remote(pkt, origin_peer);
                if !accepted {
                    return Ok(json!({ "ok": true, "accepted": false, "duplicate": true }));
                }
                Ok(json!({ "ok": true, "accepted": true, "packet": stored }))
            }
            "wire.ack" => {
                let ack_all = params
                    .get("all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let target_id = params.get("id").and_then(|v| v.as_u64()).map(|n| n as u32);
                let target_from = params.get("from_id").and_then(|v| v.as_str());
                let mut rt = self.runtime.lock();
                let mut acked_count = 0usize;
                for p in rt.packets.iter_mut() {
                    let matched = ack_all
                        || (target_id == Some(p.id)
                            && target_from.is_none_or(|f| p.from_id == f || p.from_node == f));
                    if matched && !p.acked {
                        p.acked = true;
                        acked_count += 1;
                    }
                }
                if acked_count > 0 {
                    self.persist_locked(&rt);
                }
                let unread_count = rt.packets.iter().filter(|p| !p.acked).count();
                Ok(json!({ "ok": true, "acked": acked_count, "unread_count": unread_count }))
            }
            "wire.set_policy" => {
                let mut rt = self.runtime.lock();
                if let Some(b) = params.get("lora_emergency_relay").and_then(|v| v.as_bool()) {
                    rt.policy.lora_emergency_relay = b;
                }
                if let Some(p) = params
                    .get("min_lora_priority")
                    .and_then(|v| v.as_str())
                    .and_then(WirePriority::parse)
                {
                    rt.policy.min_lora_priority = p;
                }
                if let Some(ch) = params.get("lora_channel_index").and_then(|v| v.as_u64()) {
                    rt.policy.lora_channel_index = ch.clamp(0, 7) as u32;
                }
                if let Some(t) = params.get("lora_target_node") {
                    if t.is_null() || t.as_str().is_some_and(|s| s.trim().is_empty()) {
                        rt.policy.lora_target_node = None;
                    } else if let Some(s) = t.as_str() {
                        rt.policy.lora_target_node = Some(s.trim().to_string());
                    }
                }
                self.persist_locked(&rt);
                drop(rt);
                Ok(self.status_json())
            }
            "wire.check_os_updates" => {
                let emit_help = params
                    .get("emit_help")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let snap = probe_os_updates();
                let packet = if emit_help && (snap.pending_count > 0 || snap.reboot_required) {
                    self.emit_os_update_help(&snap)
                } else {
                    None
                };
                let emitted = packet.is_some();
                self.runtime.lock().last_os_updates = Some(snap.clone());
                Ok(json!({
                    "ok": true,
                    "snapshot": snap,
                    "emitted": emitted,
                    "packet": packet,
                }))
            }
            _ => Err(format!("unknown wire method '{method}'")),
        }
    }
}

impl WireModule {
    /// Starts the autonomous watchdog loop (call once after `modules.start_all()`).
    pub fn start_watchdog(self: &Arc<Self>) {
        if *self.role.lock() == SlotRole::Active && self.running.load(Ordering::Relaxed) {
            self.spawn_worker();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockLoraMod {
        allow_tx: bool,
        tx_count: Arc<Mutex<usize>>,
    }

    impl HrpcModule for MockLoraMod {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "lora_mesh".into(),
                name: "Mock LoRa".into(),
                category: "Mesh".into(),
                version: "0.1.0".into(),
                description: "test".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec!["lora_mesh".into()]
        }
        fn state(&self) -> ModuleState {
            ModuleState::Active
        }
        fn start(&self, _role: SlotRole) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
        fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
            if method == "lora_mesh.send_text" {
                if !self.allow_tx {
                    return Err("RX-only mode: antenna_confirmed = false".into());
                }
                *self.tx_count.lock() += 1;
                return Ok(json!({ "ok": true }));
            }
            Err("unknown".into())
        }
    }

    fn temp_state_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hrpc_wire_test_{tag}_{nanos}.json"))
    }

    fn make_module(tag: &str, lora_mod: Option<Arc<dyn HrpcModule>>, cfg: WireConfig) -> (Arc<WireModule>, tokio::runtime::Runtime, PathBuf) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mgr = Arc::new(ModuleManager::with_state_path(SlotRole::Active, None));
        if let Some(lm) = lora_mod {
            mgr.register(lm, true);
        }
        let path = temp_state_path(tag);
        let peers = hrpc_mesh::new_peer_table();
        let m = WireModule::new_with_state_path(
            cfg,
            mgr,
            peers,
            rt.handle().clone(),
            "node-local".into(),
            "jaspers-pc".into(),
            SlotId::A,
            "abc1234".into(),
            path.clone(),
        );
        (m, rt, path)
    }

    #[test]
    fn emit_and_dedup_prevents_duplicates() {
        let (m, _rt, path) = make_module("dedup", None, WireConfig::default());
        let p = m.emit_local(
            WireChannel::System,
            WirePriority::Notice,
            "TEST_EVT",
            "hello mesh",
            false,
            false,
            None,
            3,
        );
        assert!(p.wire_bytes <= MAX_WIRE_PACKET_BYTES);

        let (accepted_dup, _) = m.ingest_remote(p.clone(), Some("peer-a"));
        assert!(!accepted_dup);

        let mut other = p.clone();
        other.id = 42;
        other.from_id = "node-rpi".into();
        other.from_node = "hrpc-rpi".into();
        let (accepted_new, _) = m.ingest_remote(other, Some("hrpc-rpi"));
        assert!(accepted_new);
        assert_eq!(m.status_json()["packet_count"], 2);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn feed_filters_by_channel_priority_and_unread() {
        let (m, _rt, path) = make_module("feed", None, WireConfig::default());
        m.emit_local(WireChannel::System, WirePriority::Info, "SYS", "ok", false, false, None, 3);
        let w = m.emit_local(WireChannel::Power, WirePriority::Warning, "PWR", "low", false, true, None, 3);
        m.emit_local(WireChannel::Update, WirePriority::Notice, "UPD", "new sha", false, false, None, 3);

        let by_chan = m.handle_rpc("wire.feed", json!({ "channel": "power" })).unwrap();
        assert_eq!(by_chan["count"], 1);
        assert_eq!(by_chan["packets"][0]["code"], "PWR");

        let by_prio = m.handle_rpc("wire.feed", json!({ "min_priority": "warning" })).unwrap();
        assert_eq!(by_prio["count"], 1);

        let _ = m.handle_rpc("wire.ack", json!({ "id": w.id, "from_id": w.from_id })).unwrap();
        let unread_warn = m
            .handle_rpc("wire.feed", json!({ "min_priority": "warning", "unread_only": true }))
            .unwrap();
        assert_eq!(unread_warn["count"], 0);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn preview_packet_reports_lora_budget() {
        let (m, _rt, path) = make_module("preview", None, WireConfig::default());
        let res = m
            .handle_rpc(
                "wire.preview_packet",
                json!({
                    "body": "Bluetti grid lost - 67% SoC, 22W DC",
                    "priority": "emergency",
                    "channel": "power",
                    "code": "GRID_LOSS"
                }),
            )
            .unwrap();
        assert_eq!(res["fits_single_lora_frame"], true);
        assert!(res["wire_bytes"].as_u64().unwrap() <= MAX_WIRE_PACKET_BYTES as u64);
        assert!(res["lora_text_bytes"].as_u64().unwrap() <= MAX_LORA_TEXT_BYTES as u64);
        assert!(res["lora_text"].as_str().unwrap().starts_with("[EMERG]"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn lora_emergency_relay_respects_rf_interlock_and_policy() {
        let tx_count = Arc::new(Mutex::new(0usize));
        // 1. Blocked by RX-only antenna_confirmed = false
        let blocked_lora = Arc::new(MockLoraMod {
            allow_tx: false,
            tx_count: Arc::clone(&tx_count),
        });
        let cfg = WireConfig {
            lora_emergency_relay: true,
            ..Default::default()
        };
        let (m_block, _rt1, p1) = make_module("lora_block", Some(blocked_lora), cfg.clone());
        let e1 = m_block.emit_local(
            WireChannel::Power,
            WirePriority::Emergency,
            "GRID_LOSS",
            "grid out",
            true,
            true,
            None,
            3,
        );
        assert!(!e1.lora_relayed);
        assert_eq!(*tx_count.lock(), 0);
        assert!(m_block.status_json()["last_lora_status"]
            .as_str()
            .unwrap()
            .contains("antenna_confirmed"));
        let _ = fs::remove_file(p1);

        // 2. Armed RF allows Emergency relay, skips Info
        let armed_lora = Arc::new(MockLoraMod {
            allow_tx: true,
            tx_count: Arc::clone(&tx_count),
        });
        let (m_ok, _rt2, p2) = make_module("lora_ok", Some(armed_lora), cfg);
        let _info = m_ok.emit_local(
            WireChannel::System,
            WirePriority::Info,
            "INFO_EVT",
            "quiet",
            false,
            false,
            None,
            3,
        );
        assert_eq!(*tx_count.lock(), 0);
        let e2 = m_ok.emit_local(
            WireChannel::Power,
            WirePriority::Emergency,
            "GRID_LOSS",
            "grid out",
            true,
            true,
            None,
            3,
        );
        assert!(e2.lora_relayed);
        assert_eq!(*tx_count.lock(), 1);
        let _ = fs::remove_file(p2);
    }

    #[test]
    fn policy_and_packets_persist_across_restart() {
        let path = temp_state_path("persist");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mgr = Arc::new(ModuleManager::with_state_path(SlotRole::Active, None));
        let peers = hrpc_mesh::new_peer_table();
        let m1 = WireModule::new_with_state_path(
            WireConfig::default(),
            Arc::clone(&mgr),
            Arc::clone(&peers),
            rt.handle().clone(),
            "node-1".into(),
            "host-1".into(),
            SlotId::A,
            "abc1234".into(),
            path.clone(),
        );
        let _ = m1
            .handle_rpc(
                "wire.set_policy",
                json!({ "lora_emergency_relay": true, "min_lora_priority": "critical", "lora_channel_index": 2 }),
            )
            .unwrap();
        m1.emit_local(WireChannel::System, WirePriority::Notice, "BOOT", "hi", false, false, None, 3);
        drop(m1);

        let m2 = WireModule::new_with_state_path(
            WireConfig::default(),
            mgr,
            peers,
            rt.handle().clone(),
            "node-1".into(),
            "host-1".into(),
            SlotId::B,
            "abc1234".into(),
            path.clone(),
        );
        let st = m2.status_json();
        assert_eq!(st["lora_emergency_relay"], true);
        assert_eq!(st["min_lora_priority"], "critical");
        assert_eq!(st["lora_channel_index"], 2);
        assert_eq!(st["packet_count"], 1);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn config_parses_from_hrpc_toml() {
        let raw = r#"
[modules.wire]
enabled = true
lora_emergency_relay = true
min_lora_priority = "critical"
lora_target_node = "!3fb5d308"
lora_channel_index = 1
max_packets = 128
cpu_warn_c = 86.0
"#;
        let cfg = HrpcConfig::from_toml_str(raw).unwrap();
        let wc = WireConfig::from_hrpc_config(&cfg);
        assert!(wc.lora_emergency_relay);
        assert_eq!(wc.min_lora_priority, WirePriority::Critical);
        assert_eq!(wc.lora_target_node.as_deref(), Some("!3fb5d308"));
        assert_eq!(wc.lora_channel_index, 1);
        assert_eq!(wc.max_packets, 128);
        assert!((wc.cpu_warn_c - 86.0).abs() < 0.1);
    }

    #[test]
    fn standby_to_active_promotion_starts_watchdog_and_emits_node_up() {
        let (m, _rt, path) = make_module("promote", None, WireConfig::default());
        m.start(SlotRole::Standby).unwrap();
        assert_eq!(m.status_json()["packet_count"], 0);

        m.acquire_exclusive().unwrap();
        let mut saw_node_up = false;
        for _ in 0..40 {
            if let Ok(feed) = m.handle_rpc("wire.feed", json!({ "limit": 5 }))
                && feed["packets"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|p| p["code"] == "NODE_UP"))
            {
                saw_node_up = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        m.stop().unwrap();
        let _ = fs::remove_file(path);
        assert!(saw_node_up, "Expected NODE_UP after Standby -> Active promotion");
    }

    #[test]
    fn parses_apt_dry_run_security_and_critical_packages() {
        let sample = "\
Reading package lists...
Building dependency tree...
Inst linux-image-6.18.65-rpi-v8 [1] (2 Debian:13/stable [arm64])
Inst openssl [3.4.0-1] (3.4.1-1 Debian-Security:13/stable-security [arm64])
Inst tailscale [1.80.0] (1.82.0 Tailscale:stable [arm64])
Inst curl [8.11.0] (8.11.1 Debian:13/stable [arm64])
Conf linux-image-6.18.65-rpi-v8 (2 Debian:13/stable [arm64])
";
        let (pending, security, critical, sample_pkgs) = parse_apt_sim_output(sample);
        assert_eq!(pending, 4);
        assert_eq!(security, 1);
        assert!(critical.contains(&"linux-image-6.18.65-rpi-v8".to_string()));
        assert!(critical.contains(&"openssl".to_string()));
        assert!(critical.contains(&"tailscale".to_string()));
        assert_eq!(sample_pkgs.len(), 4);
    }

    #[test]
    fn wire_check_os_updates_rpc_returns_valid_snapshot() {
        let mgr = Arc::new(ModuleManager::with_state_path(SlotRole::Active, None));
        let peers = hrpc_mesh::new_peer_table();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let m = WireModule::new(
            &HrpcConfig::default(),
            mgr,
            peers,
            rt.handle().clone(),
            "n1".into(),
            "hrpc-test".into(),
            SlotId::A,
            "test".into(),
        );
        let res = m.handle_rpc("wire.check_os_updates", json!({ "emit_help": false })).unwrap();
        assert_eq!(res["ok"], true);
        assert!(res["snapshot"]["distro"].is_string());
        assert_eq!(res["emitted"], false);
    }
}
