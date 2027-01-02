//! Raspberry Pi-exclusive `Ext.` fleet modules for `hrpc-rpi-os`.
//!
//! Provides five ultra-lightweight, always-on capabilities that desktop, laptop,
//! handheld, and mobile HRPC peers can invoke remotely over the mesh:
//! - `wake_broker`: Layer-2 Wake-on-LAN relay & LAN ARP scanner
//! - `net_sentinel`: Always-on WAN liveness watchdog, RTT history & uplink monitor
//! - `ble_beacon`: Bluetooth LE radar & off-grid device presence watchlist
//! - `gpio_bridge`: I2C/SPI/GPIO bus inventory, chip ID scan, ACT LED signaling & brownout check
//! - `fleet_beacon`: Persistent universal clipboard, alert feed & 24/7 save-sync quorum witness

use hrpc_core::{HrpcConfig, HrpcModule, ModuleManager};
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
const MAX_ALERTS: usize = 50;
const MAX_PROBE_HISTORY: usize = 60;

/// Detects whether this host is a Raspberry Pi via `/proc/device-tree/model`.
pub fn is_rpi_hardware() -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = fs::read_to_string("/proc/device-tree/model") {
            let m = raw.trim_end_matches('\0').to_ascii_lowercase();
            return m.contains("raspberry pi");
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Registers the five RPi-exclusive `Ext.` modules when running on Raspberry Pi
/// hardware or when explicitly configured in `hrpc.toml`.
pub fn register_rpi_ext_modules(mgr: &ModuleManager, cfg: &HrpcConfig) -> bool {
    let any_configured = ["wake_broker", "net_sentinel", "ble_beacon", "gpio_bridge", "fleet_beacon"]
        .iter()
        .any(|id| cfg.module_table(id).is_some());
    if !is_rpi_hardware() && !any_configured {
        return false;
    }

    let state_dir = hrpc_hal::data_dir().join("state");
    let _ = fs::create_dir_all(&state_dir);

    let wake_default = cfg.module_enabled("wake_broker").unwrap_or(true);
    let net_default = cfg.module_enabled("net_sentinel").unwrap_or(true);
    let ble_default = cfg.module_enabled("ble_beacon").unwrap_or(true);
    let gpio_default = cfg.module_enabled("gpio_bridge").unwrap_or(true);
    let beacon_default = cfg.module_enabled("fleet_beacon").unwrap_or(true);

    mgr.register(
        Arc::new(WakeBrokerModule::new(state_dir.join("wake_targets.json"))),
        wake_default,
    );
    mgr.register(Arc::new(NetSentinelModule::new()), net_default);
    mgr.register(
        Arc::new(BleBeaconModule::new(state_dir.join("ble_watch.json"))),
        ble_default,
    );
    mgr.register(Arc::new(GpioBridgeModule::new()), gpio_default);
    mgr.register(
        Arc::new(FleetBeaconModule::new(state_dir.join("fleet_beacon.json"))),
        beacon_default,
    );
    true
}

fn save_json_atomic<T: Serialize>(path: &Path, val: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
    }
    let body = serde_json::to_string_pretty(val).map_err(|e| format!("serialize failed: {e}"))?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, body).map_err(|e| format!("write failed: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename failed: {e}"))
}

fn load_json_or_default<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

// ============================================================================
// 1. wake_broker — Layer-2 Wake-on-LAN Relay & ARP Scanner
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WakeTarget {
    name: String,
    mac: String,
    #[serde(default = "default_broadcast")]
    broadcast: String,
    #[serde(default = "default_wol_port")]
    port: u16,
}

fn default_broadcast() -> String {
    "255.255.255.255".to_string()
}

fn default_wol_port() -> u16 {
    9
}

pub fn parse_mac(raw: &str) -> Result<[u8; 6], String> {
    let hex: String = raw
        .chars()
        .filter(|c| *c != ':' && *c != '-' && *c != '.' && !c.is_whitespace())
        .collect();
    if hex.len() != 12 {
        return Err(format!("invalid MAC address '{raw}' (expected 6 hex octets)"));
    }
    let mut out = [0u8; 6];
    for i in 0..6 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("invalid hex byte in MAC '{raw}'"))?;
    }
    Ok(out)
}

pub fn format_mac(bytes: &[u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    )
}

pub fn build_magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0xFFu8; 102];
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&mac);
    }
    pkt
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LanBindIface {
    iface: String,
    ip: String,
    broadcast: Option<String>,
}

struct WolDispatchReport {
    mac: String,
    emit_interfaces: Vec<String>,
    packets_sent: usize,
    bursts: usize,
}

#[cfg(any(target_os = "linux", test))]
fn is_excluded_wol_iface(iface: &str) -> bool {
    let lower = iface.to_ascii_lowercase();
    lower == "lo"
        || lower.starts_with("tailscale")
        || lower.starts_with("wg")
        || lower.starts_with("tun")
        || lower.starts_with("tap")
        || lower.starts_with("docker")
        || lower.starts_with("podman")
        || lower.starts_with("virbr")
        || lower.starts_with("veth")
        || lower.starts_with("cni")
        || lower.starts_with("flannel")
        || lower.starts_with("br-")
}

#[cfg(any(target_os = "linux", test))]
fn is_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    if ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
    {
        return false;
    }
    let octets = ip.octets();
    // Exclude Tailscale CGNAT 100.64.0.0/10.
    !(octets[0] == 100 && (octets[1] & 0xC0) == 64)
}

#[cfg(any(target_os = "linux", test))]
fn parse_ip_v4_lan_bind_addrs(stdout: &str) -> Vec<LanBindIface> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for line in stdout.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 4 {
            continue;
        }
        let raw_iface = tokens[1].split('@').next().unwrap_or(tokens[1]);
        if raw_iface.is_empty() || is_excluded_wol_iface(raw_iface) {
            continue;
        }
        let Some(inet_pos) = tokens.iter().position(|&t| t == "inet") else {
            continue;
        };
        let Some(cidr) = tokens.get(inet_pos + 1) else {
            continue;
        };
        let ip_str = cidr.split('/').next().unwrap_or(cidr);
        let Ok(ip) = ip_str.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if !is_lan_ipv4(ip) {
            continue;
        }
        let broadcast = tokens
            .iter()
            .position(|&t| t == "brd")
            .and_then(|pos| tokens.get(pos + 1))
            .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok())
            .map(|b| b.to_string());
        let key = (raw_iface.to_string(), ip.to_string());
        if seen.insert(key) {
            out.push(LanBindIface {
                iface: raw_iface.to_string(),
                ip: ip.to_string(),
                broadcast,
            });
        }
    }
    out
}

fn discover_lan_ipv4_ifaces() -> Vec<LanBindIface> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("ip")
            .args(["-4", "-o", "addr", "show", "up", "scope", "global"])
            .output()
            && out.status.success()
        {
            return parse_ip_v4_lan_bind_addrs(&String::from_utf8_lossy(&out.stdout));
        }
        Vec::new()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

fn send_wol_packet(mac_str: &str, broadcast: &str, port: u16) -> Result<WolDispatchReport, String> {
    let mac = parse_mac(mac_str)?;
    let pkt = build_magic_packet(mac);
    let discovered = discover_lan_ipv4_ifaces();
    let bind_entries = if discovered.is_empty() {
        vec![LanBindIface {
            iface: "default".into(),
            ip: "0.0.0.0".into(),
            broadcast: None,
        }]
    } else {
        discovered
    };

    const BURSTS: usize = 3;
    let mut emit_interfaces = Vec::new();
    let mut packets_sent = 0usize;
    let mut last_err: Option<String> = None;

    for entry in &bind_entries {
        let bind_addr = format!("{}:0", entry.ip);
        let sock = match UdpSocket::bind(&bind_addr) {
            Ok(s) => s,
            Err(e) => {
                last_err = Some(format!("UDP bind {bind_addr} failed: {e}"));
                continue;
            }
        };
        if let Err(e) = sock.set_broadcast(true) {
            last_err = Some(format!("SO_BROADCAST on {bind_addr} failed: {e}"));
            continue;
        }

        let mut dests = vec![format!("{broadcast}:{port}")];
        if let Some(ref brd) = entry.broadcast
            && brd != broadcast
        {
            let d = format!("{brd}:{port}");
            if !dests.contains(&d) {
                dests.push(d);
            }
        }
        if entry.ip != "0.0.0.0" && broadcast != "255.255.255.255" {
            let limited = format!("255.255.255.255:{port}");
            if !dests.contains(&limited) {
                dests.push(limited);
            }
        }

        let mut iface_sent = 0usize;
        for burst in 0..BURSTS {
            for dest in &dests {
                match sock.send_to(&pkt, dest) {
                    Ok(_) => {
                        packets_sent += 1;
                        iface_sent += 1;
                    }
                    Err(e) => {
                        last_err = Some(format!("send WoL packet from {bind_addr} to {dest} failed: {e}"));
                    }
                }
            }
            if burst + 1 < BURSTS {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        if iface_sent > 0 {
            emit_interfaces.push(format!("{} ({})", entry.ip, entry.iface));
        }
    }

    if packets_sent == 0 {
        return Err(last_err
            .unwrap_or_else(|| format!("send WoL packet to {broadcast}:{port} failed")));
    }

    Ok(WolDispatchReport {
        mac: format_mac(&mac),
        emit_interfaces,
        packets_sent,
        bursts: BURSTS,
    })
}

fn read_arp_table() -> Vec<Value> {
    #[cfg(target_os = "linux")]
    {
        let Ok(raw) = fs::read_to_string("/proc/net/arp") else {
            return Vec::new();
        };
        raw.lines()
            .skip(1)
            .filter_map(|line| {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 6 {
                    return None;
                }
                let mac = cols[3];
                if mac == "00:00:00:00:00:00" {
                    return None;
                }
                Some(json!({
                    "ip": cols[0],
                    "flags": cols[2],
                    "mac": mac.to_ascii_uppercase(),
                    "iface": cols[5],
                }))
            })
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

struct WakeBrokerModule {
    state_path: PathBuf,
    targets: Mutex<BTreeMap<String, WakeTarget>>,
    running: AtomicBool,
    role: Mutex<SlotRole>,
}

impl WakeBrokerModule {
    fn new(state_path: PathBuf) -> Self {
        let targets: BTreeMap<String, WakeTarget> = load_json_or_default(&state_path);
        Self {
            state_path,
            targets: Mutex::new(targets),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }
    }
}

impl HrpcModule for WakeBrokerModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "wake_broker".into(),
            name: "Wake-on-LAN Broker".into(),
            category: "network".into(),
            version: "0.1.0".into(),
            description: "Always-on Layer-2 Wake-on-LAN magic packet relay and LAN ARP scanner.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "wol_magic_packet".into(),
            "arp_scan".into(),
            "wake_roster".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::SeqCst) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Active {
            ModuleState::Active
        } else {
            ModuleState::Standby
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let sub = method.strip_prefix("wake_broker.").unwrap_or(method);
        match sub {
            "status" => {
                let list: Vec<WakeTarget> = self.targets.lock().values().cloned().collect();
                Ok(json!({ "ok": true, "targets": list, "count": list.len() }))
            }
            "register" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "name is required".to_string())?;
                let mac_raw = params
                    .get("mac")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "mac is required".to_string())?;
                let mac = format_mac(&parse_mac(mac_raw)?);
                let broadcast = params
                    .get("broadcast")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(default_broadcast);
                let port = params
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .map(|p| p.clamp(1, 65535) as u16)
                    .unwrap_or_else(default_wol_port);
                let key = name.to_ascii_lowercase();
                let target = WakeTarget {
                    name,
                    mac,
                    broadcast,
                    port,
                };
                let mut map = self.targets.lock();
                map.insert(key, target.clone());
                save_json_atomic(&self.state_path, &*map)?;
                Ok(json!({ "ok": true, "target": target }))
            }
            "remove" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "name is required".to_string())?
                    .trim()
                    .to_ascii_lowercase();
                let mut map = self.targets.lock();
                let removed = map.remove(&name).is_some();
                save_json_atomic(&self.state_path, &*map)?;
                Ok(json!({ "ok": true, "removed": removed }))
            }
            "wake" => {
                let (mac, broadcast, port, label) =
                    if let Some(mac_raw) = params.get("mac").and_then(|v| v.as_str()) {
                        let bc = params
                            .get("broadcast")
                            .and_then(|v| v.as_str())
                            .unwrap_or("255.255.255.255")
                            .to_string();
                        let port = params
                            .get("port")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(9) as u16;
                        (mac_raw.to_string(), bc, port, mac_raw.to_string())
                    } else if let Some(name) = params.get("name").and_then(|v| v.as_str()) {
                        let map = self.targets.lock();
                        let t = map
                            .get(&name.trim().to_ascii_lowercase())
                            .ok_or_else(|| format!("unknown wake target '{name}'"))?
                            .clone();
                        (t.mac, t.broadcast, t.port, t.name)
                    } else {
                        return Err("provide 'name' or 'mac'".into());
                    };
                let report = send_wol_packet(&mac, &broadcast, port)?;
                Ok(json!({
                    "ok": true,
                    "target": label,
                    "mac": report.mac,
                    "broadcast": broadcast,
                    "port": port,
                    "bursts": report.bursts,
                    "emit_interfaces": report.emit_interfaces,
                    "packets_sent": report.packets_sent,
                }))
            }
            "scan_arp" => {
                let entries = read_arp_table();
                Ok(json!({ "ok": true, "entries": entries, "count": entries.len() }))
            }
            _ => Err(format!("unknown wake_broker method '{method}'")),
        }
    }
}

// ============================================================================
// 2. net_sentinel — Always-On WAN Watchdog, RTT History & Uplink Monitor
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProbeSample {
    ts: String,
    target: String,
    reachable: bool,
    rtt_ms: Option<u32>,
    uplink: String,
}

fn detect_default_uplink() -> String {
    #[cfg(target_os = "linux")]
    {
        let Ok(raw) = fs::read_to_string("/proc/net/route") else {
            return "unknown".into();
        };
        let mut best: Option<(u32, String)> = None;
        for line in raw.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 7 {
                continue;
            }
            if cols[1] == "00000000" {
                let metric: u32 = cols[6].parse().unwrap_or(9999);
                let iface = cols[0].to_string();
                if best.as_ref().is_none_or(|(m, _)| metric < *m) {
                    best = Some((metric, iface));
                }
            }
        }
        match best {
            Some((metric, iface)) if iface.starts_with("wl") => format!("wifi:{iface}(m{metric})"),
            Some((metric, iface)) if iface.starts_with('e') => format!("lan:{iface}(m{metric})"),
            Some((metric, iface)) => format!("{iface}(m{metric})"),
            None => "offline".into(),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        "unknown".into()
    }
}

fn tcp_probe(host: &str, port: u16, timeout: Duration) -> (bool, Option<u32>) {
    let addr_str = format!("{host}:{port}");
    let Ok(addr) = addr_str.parse::<SocketAddr>() else {
        return (false, None);
    };
    let start = Instant::now();
    match TcpStream::connect_timeout(&addr, timeout) {
        Ok(_) => (true, Some(start.elapsed().as_millis() as u32)),
        Err(_) => (false, None),
    }
}

struct NetSentinelState {
    last_sample: Option<ProbeSample>,
    last_reachable: Option<bool>,
    history: VecDeque<ProbeSample>,
    outages: VecDeque<Value>,
}

struct NetSentinelModule {
    inner: Arc<Mutex<NetSentinelState>>,
    running: AtomicBool,
    role: Mutex<SlotRole>,
    stop: Mutex<Option<Arc<AtomicBool>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl NetSentinelModule {
    fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(NetSentinelState {
                last_sample: None,
                last_reachable: None,
                history: VecDeque::new(),
                outages: VecDeque::new(),
            })),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            stop: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    fn run_probe(inner: &Arc<Mutex<NetSentinelState>>, host: &str, port: u16) -> ProbeSample {
        let uplink = detect_default_uplink();
        let (ok, rtt_ms) = tcp_probe(host, port, Duration::from_secs(3));
        let sample = ProbeSample {
            ts: chrono::Utc::now().to_rfc3339(),
            target: format!("{host}:{port}"),
            reachable: ok,
            rtt_ms,
            uplink: uplink.clone(),
        };
        let mut st = inner.lock();
        if let Some(prev) = st.last_reachable
            && prev != ok
        {
            if st.outages.len() >= 25 {
                st.outages.pop_front();
            }
            st.outages.push_back(json!({
                "ts": sample.ts,
                "event": if ok { "wan_recovered" } else { "wan_lost" },
                "target": sample.target,
                "uplink": uplink,
            }));
        }
        st.last_reachable = Some(ok);
        st.last_sample = Some(sample.clone());
        if st.history.len() >= MAX_PROBE_HISTORY {
            st.history.pop_front();
        }
        st.history.push_back(sample.clone());
        sample
    }

    fn start_worker(&self) {
        self.stop_worker();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&stop_flag);
        let inner = Arc::clone(&self.inner);
        let handle = std::thread::Builder::new()
            .name("hrpc-net-sentinel".into())
            .spawn(move || {
                // Initial probe immediately, then every 60s
                let _ = Self::run_probe(&inner, "1.1.1.1", 443);
                while !flag_clone.load(Ordering::Relaxed) {
                    for _ in 0..60 {
                        if flag_clone.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    let s = Self::run_probe(&inner, "1.1.1.1", 443);
                    if !s.reachable && !flag_clone.load(Ordering::Relaxed) {
                        let _ = Self::run_probe(&inner, "8.8.8.8", 443);
                    }
                }
            })
            .ok();
        *self.stop.lock() = Some(stop_flag);
        *self.worker.lock() = handle;
    }

    fn stop_worker(&self) {
        if let Some(f) = self.stop.lock().take() {
            f.store(true, Ordering::Relaxed);
        }
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
    }
}

impl HrpcModule for NetSentinelModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "net_sentinel".into(),
            name: "Net Sentinel".into(),
            category: "network".into(),
            version: "0.1.0".into(),
            description: "Always-on WAN liveness watchdog, RTT history, and Wi-Fi/LAN uplink monitor.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "wan_watchdog".into(),
            "latency_probe".into(),
            "outage_history".into(),
            "uplink_monitor".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::SeqCst) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Active {
            ModuleState::Active
        } else {
            ModuleState::Standby
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::SeqCst);
        if role == SlotRole::Active {
            self.start_worker();
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.stop_worker();
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        if self.running.load(Ordering::SeqCst) {
            self.start_worker();
        }
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        self.stop_worker();
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let sub = method.strip_prefix("net_sentinel.").unwrap_or(method);
        match sub {
            "status" => {
                let st = self.inner.lock();
                Ok(json!({
                    "ok": true,
                    "uplink": detect_default_uplink(),
                    "last": st.last_sample,
                    "samples": st.history.len(),
                    "outages": st.outages.len(),
                }))
            }
            "probe" => {
                let host = params
                    .get("host")
                    .and_then(|v| v.as_str())
                    .unwrap_or("1.1.1.1");
                let port = params
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .map(|p| p.clamp(1, 65535) as u16)
                    .unwrap_or(443);
                let sample = Self::run_probe(&self.inner, host, port);
                Ok(json!({ "ok": true, "sample": sample }))
            }
            "history" => {
                let st = self.inner.lock();
                let history: Vec<ProbeSample> = st.history.iter().cloned().collect();
                let outages: Vec<Value> = st.outages.iter().cloned().collect();
                Ok(json!({ "ok": true, "history": history, "outages": outages }))
            }
            _ => Err(format!("unknown net_sentinel method '{method}'")),
        }
    }
}

// ============================================================================
// 3. ble_beacon — Bluetooth LE Radar & Off-Grid Presence Watchlist
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BleWatchEntry {
    name: String,
    mac: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BleDevice {
    mac: String,
    name: String,
    tag: Option<String>,
    last_seen: String,
}

#[cfg(target_os = "linux")]
fn classify_ble_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("bluetti") || lower.contains("el300") || lower.contains("elite") {
        Some("bluetti_energy".into())
    } else if lower.contains("meshtastic") || lower.contains("station") || lower.contains("meshcore") {
        Some("lora_mesh".into())
    } else {
        None
    }
}

fn has_ble_adapter() -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/sys/class/bluetooth/hci0").exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn run_ble_scan() -> Result<Vec<BleDevice>, String> {
    #[cfg(target_os = "linux")]
    {
        let out = Command::new("sudo")
            .args(["-n", "/usr/local/sbin/hrpc-os-ctl", "ble-scan"])
            .output()
            .or_else(|_| Command::new("bluetoothctl").args(["devices"]).output())
            .map_err(|e| format!("BLE scan failed: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let now = chrono::Utc::now().to_rfc3339();
        if let Ok(v) = serde_json::from_str::<Value>(text.trim())
            && let Some(arr) = v.get("devices").and_then(|d| d.as_array())
        {
            return Ok(arr
                .iter()
                .filter_map(|d| {
                    let mac = d.get("mac")?.as_str()?.to_ascii_uppercase();
                    let name = d
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string();
                    let tag = classify_ble_name(&name);
                    Some(BleDevice {
                        mac,
                        name,
                        tag,
                        last_seen: now.clone(),
                    })
                })
                .collect());
        }
        let mut devs = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Device ") {
                let mut parts = rest.splitn(2, ' ');
                if let Some(mac) = parts.next() {
                    let name = parts.next().unwrap_or("").trim().to_string();
                    let tag = classify_ble_name(&name);
                    devs.push(BleDevice {
                        mac: mac.to_ascii_uppercase(),
                        name,
                        tag,
                        last_seen: now.clone(),
                    });
                }
            }
        }
        Ok(devs)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("BLE scan is only supported on Linux".into())
    }
}

struct BleBeaconModule {
    watch_path: PathBuf,
    watch: Mutex<BTreeMap<String, BleWatchEntry>>,
    last_devices: Mutex<Vec<BleDevice>>,
    running: AtomicBool,
    role: Mutex<SlotRole>,
}

impl BleBeaconModule {
    fn new(watch_path: PathBuf) -> Self {
        let watch = load_json_or_default(&watch_path);
        Self {
            watch_path,
            watch: Mutex::new(watch),
            last_devices: Mutex::new(Vec::new()),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }
    }
}

impl HrpcModule for BleBeaconModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "ble_beacon".into(),
            name: "BLE Radar & Presence".into(),
            category: "radio".into(),
            version: "0.1.0".into(),
            description: "Bluetooth LE scanner and presence watchlist for Bluetti, Station G3, and nearby beacons.".into(),
            exclusive_hardware: true,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "ble_radar".into(),
            "presence_watch".into(),
            "offgrid_device_discovery".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::SeqCst) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Active {
            ModuleState::Active
        } else {
            ModuleState::Standby
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let sub = method.strip_prefix("ble_beacon.").unwrap_or(method);
        match sub {
            "status" => Ok(json!({
                "ok": true,
                "adapter_present": has_ble_adapter(),
                "watch_count": self.watch.lock().len(),
                "cached_devices": self.last_devices.lock().len(),
            })),
            "scan" => {
                if *self.role.lock() != SlotRole::Active {
                    return Err("ble_beacon is in standby mode; cannot claim exclusive BLE adapter".into());
                }
                let devs = run_ble_scan()?;
                *self.last_devices.lock() = devs.clone();
                Ok(json!({ "ok": true, "devices": devs, "count": devs.len() }))
            }
            "watch" => {
                let mac = params
                    .get("mac")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "mac is required".to_string())?
                    .trim()
                    .to_ascii_uppercase();
                let remove = params
                    .get("remove")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let mut map = self.watch.lock();
                if remove {
                    map.remove(&mac);
                } else {
                    let name = params
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&mac)
                        .to_string();
                    map.insert(mac.clone(), BleWatchEntry { name, mac });
                }
                save_json_atomic(&self.watch_path, &*map)?;
                Ok(json!({ "ok": true, "watchlist": map.values().collect::<Vec<_>>() }))
            }
            "presence" => {
                let devs = self.last_devices.lock();
                let map = self.watch.lock();
                let items: Vec<Value> = map
                    .values()
                    .map(|w| {
                        let found = devs.iter().find(|d| d.mac == w.mac);
                        json!({
                            "name": w.name,
                            "mac": w.mac,
                            "present": found.is_some(),
                            "last_seen": found.map(|d| d.last_seen.clone()),
                        })
                    })
                    .collect();
                Ok(json!({ "ok": true, "watchlist": items }))
            }
            _ => Err(format!("unknown ble_beacon method '{method}'")),
        }
    }
}

// ============================================================================
// 4. gpio_bridge — I2C/SPI/GPIO Bus Inventory, ACT LED & Brownout Check
// ============================================================================

fn glob_dev_prefix(dir: &str, prefix: &str) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(prefix) {
                Some(format!("{dir}/{name}"))
            } else {
                None
            }
        })
        .collect();
    out.sort();
    out
}

fn known_i2c_hint(addr: &str) -> Option<&'static str> {
    match addr.to_ascii_lowercase().as_str() {
        "0x3c" | "0x3d" => Some("SSD1306/SH1106 OLED"),
        "0x40" | "0x41" | "0x44" | "0x45" => Some("INA219/INA226 power monitor"),
        "0x48" | "0x49" => Some("ADS1115 ADC / TMP102"),
        "0x50" | "0x57" => Some("EEPROM / AT24C32"),
        "0x68" => Some("DS3231 RTC / MPU6050 IMU"),
        "0x76" | "0x77" => Some("BME280/BMP280 env sensor"),
        _ => None,
    }
}

fn read_throttled() -> Option<Value> {
    #[cfg(target_os = "linux")]
    {
        let out = Command::new("vcgencmd")
            .arg("get_throttled")
            .output()
            .ok()?;
        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let hex = raw.split('=').nth(1)?.trim().trim_start_matches("0x");
        let bits = u32::from_str_radix(hex, 16).ok()?;
        Some(json!({
            "raw": raw,
            "undervoltage_now": (bits & 0x1) != 0,
            "freq_capped_now": (bits & 0x2) != 0,
            "throttled_now": (bits & 0x4) != 0,
            "undervoltage_seen": (bits & 0x10000) != 0,
            "throttled_seen": (bits & 0x40000) != 0,
        }))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn set_led_pattern(pattern: &str) -> Result<String, String> {
    let trigger = match pattern.trim().to_ascii_lowercase().as_str() {
        "heartbeat" => "heartbeat",
        "blink" | "alert" => "timer",
        "solid" | "on" => "default-on",
        "off" => "none",
        other => return Err(format!("unknown LED pattern '{other}' (use heartbeat|blink|solid|off|alert)")),
    };
    #[cfg(target_os = "linux")]
    {
        for base in ["/sys/class/leds/ACT", "/sys/class/leds/led0"] {
            let p = Path::new(base).join("trigger");
            if p.exists() && fs::write(&p, trigger).is_ok() {
                return Ok(trigger.to_string());
            }
        }
        let out = Command::new("sudo")
            .args(["-n", "/usr/local/sbin/hrpc-os-ctl", "led-signal", trigger])
            .output()
            .map_err(|e| format!("failed to drive ACT LED: {e}"))?;
        if out.status.success() {
            Ok(trigger.to_string())
        } else {
            Err("no writable ACT LED or hrpc-os-ctl permission".into())
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = trigger;
        Err("LED control is only supported on Linux Raspberry Pi".into())
    }
}

struct GpioBridgeModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
}

impl GpioBridgeModule {
    fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }
    }
}

impl HrpcModule for GpioBridgeModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "gpio_bridge".into(),
            name: "GPIO / I2C / SPI Bridge".into(),
            category: "hardware".into(),
            version: "0.1.0".into(),
            description: "Hardware bus inventory, I2C chip scanner, ACT LED signaling, and brownout detector.".into(),
            exclusive_hardware: true,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "i2c_scan".into(),
            "spi_detect".into(),
            "led_signal".into(),
            "bus_inventory".into(),
            "power_brownout_check".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::SeqCst) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Active {
            ModuleState::Active
        } else {
            ModuleState::Standby
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let sub = method.strip_prefix("gpio_bridge.").unwrap_or(method);
        match sub {
            "status" | "pin_info" => {
                let i2c = glob_dev_prefix("/dev", "i2c-");
                let spi = glob_dev_prefix("/dev", "spidev");
                let gpio = glob_dev_prefix("/dev", "gpiochip");
                let mut serial = glob_dev_prefix("/dev", "ttyACM");
                serial.extend(glob_dev_prefix("/dev", "ttyUSB"));
                let temp_c = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
                    .ok()
                    .and_then(|s| s.trim().parse::<f32>().ok())
                    .map(|m| m / 1000.0);
                Ok(json!({
                    "ok": true,
                    "i2c_buses": i2c,
                    "spi_devices": spi,
                    "gpio_chips": gpio,
                    "usb_serial": serial,
                    "soc_temp_c": temp_c,
                    "throttled": read_throttled(),
                }))
            }
            "i2c_scan" => {
                let bus = params.get("bus").and_then(|v| v.as_u64()).unwrap_or(1);
                if bus > 16 {
                    return Err("invalid I2C bus number".into());
                }
                let out = Command::new("i2cdetect")
                    .args(["-y", &bus.to_string()])
                    .output()
                    .map_err(|e| format!("i2cdetect unavailable: {e}"))?;
                if !out.status.success() {
                    return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
                }
                let text = String::from_utf8_lossy(&out.stdout);
                let mut addrs = Vec::new();
                for line in text.lines().skip(1) {
                    let Some((_, rest)) = line.split_once(':') else {
                        continue;
                    };
                    for tok in rest.split_whitespace() {
                        if tok.len() == 2 && tok.chars().all(|c| c.is_ascii_hexdigit()) {
                            let addr = format!("0x{}", tok.to_ascii_lowercase());
                            addrs.push(json!({
                                "address": addr,
                                "hint": known_i2c_hint(&addr),
                            }));
                        }
                    }
                }
                Ok(json!({ "ok": true, "bus": bus, "devices": addrs }))
            }
            "led_signal" => {
                let pattern = params
                    .get("pattern")
                    .and_then(|v| v.as_str())
                    .unwrap_or("heartbeat");
                let applied = set_led_pattern(pattern)?;
                Ok(json!({ "ok": true, "pattern": pattern, "trigger": applied }))
            }
            _ => Err(format!("unknown gpio_bridge method '{method}'")),
        }
    }
}

// ============================================================================
// 5. fleet_beacon — Universal Clipboard, Alert Feed & Quorum Witness
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ClipboardEntry {
    text: String,
    sender: String,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FleetAlert {
    id: u64,
    from: String,
    level: String,
    title: String,
    body: String,
    ts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QuorumRecord {
    title_id: String,
    peer: String,
    rev_hash: String,
    ts: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FleetBeaconData {
    clipboard: ClipboardEntry,
    alerts: VecDeque<FleetAlert>,
    next_alert_id: u64,
    quorum: BTreeMap<String, QuorumRecord>,
}

struct FleetBeaconModule {
    state_path: PathBuf,
    data: Mutex<FleetBeaconData>,
    running: AtomicBool,
    role: Mutex<SlotRole>,
}

impl FleetBeaconModule {
    fn new(state_path: PathBuf) -> Self {
        let data = load_json_or_default(&state_path);
        Self {
            state_path,
            data: Mutex::new(data),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }
    }
}

impl HrpcModule for FleetBeaconModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "fleet_beacon".into(),
            name: "Fleet Beacon & Witness".into(),
            category: "mesh".into(),
            version: "0.1.0".into(),
            description: "24/7 universal clipboard, alert dead-drop, and save-sync quorum witness.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "fleet_clipboard".into(),
            "fleet_alerts".into(),
            "quorum_witness".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::SeqCst) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Active {
            ModuleState::Active
        } else {
            ModuleState::Standby
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let sub = method.strip_prefix("fleet_beacon.").unwrap_or(method);
        match sub {
            "status" => {
                let d = self.data.lock();
                Ok(json!({
                    "ok": true,
                    "clipboard_bytes": d.clipboard.text.len(),
                    "clipboard_sender": d.clipboard.sender,
                    "alerts_count": d.alerts.len(),
                    "quorum_entries": d.quorum.len(),
                }))
            }
            "clipboard_set" => {
                let text = params
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "text is required".to_string())?;
                if text.len() > MAX_CLIPBOARD_BYTES {
                    return Err(format!(
                        "clipboard payload {} bytes exceeds {} byte limit",
                        text.len(),
                        MAX_CLIPBOARD_BYTES
                    ));
                }
                let sender = params
                    .get("sender")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let mut d = self.data.lock();
                d.clipboard = ClipboardEntry {
                    text: text.to_string(),
                    sender,
                    updated_at: chrono::Utc::now().to_rfc3339(),
                };
                save_json_atomic(&self.state_path, &*d)?;
                Ok(json!({ "ok": true, "bytes": text.len(), "updated_at": d.clipboard.updated_at }))
            }
            "clipboard_get" => {
                let d = self.data.lock();
                Ok(json!({ "ok": true, "clipboard": d.clipboard }))
            }
            "notify" => {
                let title = params
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "title is required".to_string())?;
                let body = params
                    .get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let from = params
                    .get("from")
                    .and_then(|v| v.as_str())
                    .unwrap_or("peer")
                    .to_string();
                let level = params
                    .get("level")
                    .and_then(|v| v.as_str())
                    .unwrap_or("info")
                    .to_string();
                let mut d = self.data.lock();
                d.next_alert_id += 1;
                let alert = FleetAlert {
                    id: d.next_alert_id,
                    from,
                    level,
                    title,
                    body,
                    ts: chrono::Utc::now().to_rfc3339(),
                };
                if d.alerts.len() >= MAX_ALERTS {
                    d.alerts.pop_front();
                }
                d.alerts.push_back(alert.clone());
                save_json_atomic(&self.state_path, &*d)?;
                Ok(json!({ "ok": true, "alert": alert }))
            }
            "alerts" => {
                let d = self.data.lock();
                Ok(json!({ "ok": true, "alerts": d.alerts.iter().cloned().collect::<Vec<_>>() }))
            }
            "clear_alerts" => {
                let mut d = self.data.lock();
                d.alerts.clear();
                save_json_atomic(&self.state_path, &*d)?;
                Ok(json!({ "ok": true }))
            }
            "quorum_heartbeat" => {
                let title_id = params
                    .get("title_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "title_id is required".to_string())?;
                let peer = params
                    .get("peer")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "peer is required".to_string())?
                    .to_string();
                let rev_hash = params
                    .get("rev_hash")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "rev_hash is required".to_string())?
                    .to_string();
                let rec = QuorumRecord {
                    title_id: title_id.clone(),
                    peer: peer.clone(),
                    rev_hash,
                    ts: chrono::Utc::now().to_rfc3339(),
                };
                let key = format!("{title_id}::{peer}");
                let mut d = self.data.lock();
                d.quorum.insert(key, rec.clone());
                save_json_atomic(&self.state_path, &*d)?;
                Ok(json!({ "ok": true, "record": rec }))
            }
            "quorum_list" => {
                let filter = params.get("title_id").and_then(|v| v.as_str());
                let d = self.data.lock();
                let records: Vec<QuorumRecord> = d
                    .quorum
                    .values()
                    .filter(|r| filter.is_none_or(|f| r.title_id == f))
                    .cloned()
                    .collect();
                Ok(json!({ "ok": true, "records": records, "count": records.len() }))
            }
            _ => Err(format!("unknown fleet_beacon method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("hrpc_rpi_ext_test_{}_{}", std::process::id(), name))
    }

    #[test]
    fn parses_multi_homed_lan_ifaces_and_filters_vpn_virtual() {
        let sample = "\
1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever
2: eth0    inet 192.168.0.121/24 brd 192.168.0.255 scope global dynamic noprefixroute eth0\\       valid_lft 86000sec preferred_lft 86000sec
3: wlan0    inet 192.168.0.118/24 brd 192.168.0.255 scope global dynamic noprefixroute wlan0\\       valid_lft 86000sec preferred_lft 86000sec
4: tailscale0    inet 100.113.20.102/32 scope global tailscale0\\       valid_lft forever preferred_lft forever
5: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0\\       valid_lft forever preferred_lft forever
6: veth1234@if2    inet 172.18.0.2/16 scope global veth1234\\       valid_lft forever preferred_lft forever
7: eth1    inet 169.254.1.2/16 scope link eth1\\       valid_lft forever preferred_lft forever
";
        let ifaces = parse_ip_v4_lan_bind_addrs(sample);
        assert_eq!(
            ifaces,
            vec![
                LanBindIface {
                    iface: "eth0".into(),
                    ip: "192.168.0.121".into(),
                    broadcast: Some("192.168.0.255".into()),
                },
                LanBindIface {
                    iface: "wlan0".into(),
                    ip: "192.168.0.118".into(),
                    broadcast: Some("192.168.0.255".into()),
                },
            ]
        );
    }

    #[test]
    fn wol_magic_packet_layout_and_mac_parsing() {
        let mac = parse_mac("aa:bb-cc:dd:ee:ff").unwrap();
        assert_eq!(mac, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(format_mac(&mac), "AA:BB:CC:DD:EE:FF");
        assert!(parse_mac("not-a-mac").is_err());

        let pkt = build_magic_packet(mac);
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..6 + (i + 1) * 6], &mac);
        }
    }

    #[test]
    fn wake_broker_persists_roster() {
        let p = temp_path("wake.json");
        let _ = fs::remove_file(&p);
        let m = WakeBrokerModule::new(p.clone());
        m.start(SlotRole::Active).unwrap();
        m.handle_rpc(
            "register",
            json!({ "name": "jaspers-pc", "mac": "c8:7f:54:06:db:30" }),
        )
        .unwrap();
        let st = m.handle_rpc("status", json!({})).unwrap();
        assert_eq!(st["count"], 1);
        assert_eq!(m.handle_rpc("wake_broker.status", json!({})).unwrap()["count"], 1);
        let m2 = WakeBrokerModule::new(p.clone());
        assert_eq!(m2.handle_rpc("status", json!({})).unwrap()["count"], 1);
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn fleet_beacon_clipboard_alerts_and_quorum() {
        let p = temp_path("beacon.json");
        let _ = fs::remove_file(&p);
        let m = FleetBeaconModule::new(p.clone());
        m.start(SlotRole::Active).unwrap();

        let big = "x".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert!(m.handle_rpc("clipboard_set", json!({ "text": big })).is_err());

        m.handle_rpc(
            "clipboard_set",
            json!({ "text": "hello fleet", "sender": "rog-flow" }),
        )
        .unwrap();
        let cb = m.handle_rpc("clipboard_get", json!({})).unwrap();
        assert_eq!(cb["clipboard"]["text"], "hello fleet");
        assert_eq!(
            m.handle_rpc("fleet_beacon.clipboard_get", json!({})).unwrap()["clipboard"]["text"],
            "hello fleet"
        );

        for i in 0..60 {
            m.handle_rpc("notify", json!({ "title": format!("t{i}"), "from": "test" }))
                .unwrap();
        }
        let alerts = m.handle_rpc("alerts", json!({})).unwrap();
        assert_eq!(alerts["alerts"].as_array().unwrap().len(), MAX_ALERTS);

        m.handle_rpc(
            "quorum_heartbeat",
            json!({ "title_id": "elden-ring", "peer": "jaspers-pc", "rev_hash": "abc123" }),
        )
        .unwrap();
        let q = m.handle_rpc("quorum_list", json!({ "title_id": "elden-ring" })).unwrap();
        assert_eq!(q["count"], 1);

        let m2 = FleetBeaconModule::new(p.clone());
        assert_eq!(
            m2.handle_rpc("clipboard_get", json!({})).unwrap()["clipboard"]["text"],
            "hello fleet"
        );
        let _ = fs::remove_file(&p);
    }
}
