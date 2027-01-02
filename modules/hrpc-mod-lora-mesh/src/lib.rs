//! Generic Off-Grid LoRa Mesh Module (`hrpc-mod-lora-mesh`).
//!
//! Pure-Rust, zero-C-dependency implementation targeting:
//! - **B&Q Station G3** (ESP32-S3 `BQESP32V1M` Attached Mode via USB Serial `/dev/ttyACM0` or TCP `:4403`)
//! - Any **Meshtastic** radio implementing the `0x94 0xC3` protobuf stream protocol
//! - Compact `< 200 B` keyed-BLAKE3-authenticated HRPC-over-LoRa micro-RPC bridge
//! - Strict RF safety interlock (`antenna_confirmed = false` blocks TX while allowing RX)

pub mod micro_rpc;
pub mod proto;
pub mod transport;
pub mod types;

pub use micro_rpc::{decode_micro_rpc, encode_micro_rpc, MicroRpcFrame, MicroRpcFrameType};
pub use types::{
    LoraMeshConfig, MeshDeviceMetrics, MeshEnvMetrics, MeshNodeInfo, MeshPosition, MeshTextMessage,
};

use hrpc_core::{HrpcConfig, HrpcModule};
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use proto::{
    decode_admin_passkey_and_display, decode_from_radio, decode_position, decode_telemetry,
    decode_user_info, encode_admin_get_display_config, encode_admin_set_display_config,
    encode_to_radio_heartbeat, encode_to_radio_packet, encode_to_radio_want_config,
    patch_display_screen_on_secs, FromRadioEvent, StreamDeframer, BROADCAST_ADDR, PORT_ADMIN,
    PORT_NODEINFO, PORT_POSITION, PORT_PRIVATE_APP, PORT_TELEMETRY, PORT_TEXT_MESSAGE,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use transport::RadioTransport;

const MAX_MESSAGES: usize = 100;
const MAX_MICRO_RPCS: usize = 50;

struct MeshRuntime {
    connected: bool,
    endpoint_active: String,
    my_node_num: Option<u32>,
    config_complete: bool,
    reboot_count: u32,
    nodes: BTreeMap<u32, MeshNodeInfo>,
    messages: VecDeque<MeshTextMessage>,
    micro_rpcs: VecDeque<MicroRpcFrame>,
    oled_lines: Vec<String>,
    local_admin_queue: VecDeque<Vec<u8>>,
    display_config_raw: Option<Vec<u8>>,
    saved_screen_on_secs: Option<u32>,
    admin_session_passkey: Option<Vec<u8>>,
    screen_off: bool,
    tx_queue: VecDeque<Vec<u8>>,
    next_packet_id: u32,
    next_seq: u16,
    last_error: Option<String>,
    last_rx_epoch_s: Option<i64>,
    packets_rx: u64,
    packets_tx: u64,
}

impl Default for MeshRuntime {
    fn default() -> Self {
        Self {
            connected: false,
            endpoint_active: String::new(),
            my_node_num: None,
            config_complete: false,
            reboot_count: 0,
            nodes: BTreeMap::new(),
            messages: VecDeque::new(),
            micro_rpcs: VecDeque::new(),
            oled_lines: Vec::new(),
            local_admin_queue: VecDeque::new(),
            display_config_raw: None,
            saved_screen_on_secs: None,
            admin_session_passkey: None,
            screen_off: false,
            tx_queue: VecDeque::new(),
            next_packet_id: 0x4852_0001,
            next_seq: 1,
            last_error: None,
            last_rx_epoch_s: None,
            packets_rx: 0,
            packets_tx: 0,
        }
    }
}

pub struct LoraMeshModule {
    cfg: LoraMeshConfig,
    runtime: Arc<Mutex<MeshRuntime>>,
    running: Arc<AtomicBool>,
    role: Mutex<SlotRole>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl LoraMeshModule {
    pub fn from_config(hrpc_cfg: &HrpcConfig) -> Arc<Self> {
        Self::new(LoraMeshConfig::from_hrpc_config(hrpc_cfg))
    }

    pub fn new(cfg: LoraMeshConfig) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            runtime: Arc::new(Mutex::new(MeshRuntime::default())),
            running: Arc::new(AtomicBool::new(false)),
            role: Mutex::new(SlotRole::Standby),
            worker: Mutex::new(None),
        })
    }

    fn current_channel_util(rt: &MeshRuntime) -> Option<f32> {
        let local = rt.my_node_num.and_then(|n| rt.nodes.get(&n));
        local
            .and_then(|n| n.device_metrics.as_ref())
            .and_then(|dm| dm.channel_utilization)
    }

    fn current_air_tx_util(rt: &MeshRuntime) -> Option<f32> {
        let local = rt.my_node_num.and_then(|n| rt.nodes.get(&n));
        local
            .and_then(|n| n.device_metrics.as_ref())
            .and_then(|dm| dm.air_util_tx)
    }

    fn ingest_event(rt: &mut MeshRuntime, ev: FromRadioEvent, psk: Option<&[u8; 32]>) {
        let now_s = chrono::Utc::now().timestamp();
        match ev {
            FromRadioEvent::MyInfo {
                my_node_num,
                reboot_count,
            } => {
                rt.my_node_num = Some(my_node_num);
                rt.reboot_count = reboot_count;
                rt.last_rx_epoch_s = Some(now_s);
            }
            FromRadioEvent::NodeInfo(ni) => {
                let entry = rt.nodes.entry(ni.num).or_insert_with(|| MeshNodeInfo {
                    num: ni.num,
                    id_hex: MeshNodeInfo::format_id(ni.num),
                    ..Default::default()
                });
                if !ni.id_hex.is_empty() {
                    entry.id_hex = ni.id_hex;
                }
                if !ni.long_name.is_empty() {
                    entry.long_name = ni.long_name;
                }
                if !ni.short_name.is_empty() {
                    entry.short_name = ni.short_name;
                }
                if ni.hw_model != 0 {
                    entry.hw_model = ni.hw_model;
                }
                if ni.snr.is_some() {
                    entry.snr = ni.snr;
                }
                if ni.hops_away.is_some() {
                    entry.hops_away = ni.hops_away;
                }
                if ni.last_heard != 0 {
                    entry.last_heard = ni.last_heard;
                }
                if ni.position.is_some() {
                    entry.position = ni.position;
                }
                if ni.device_metrics.is_some() {
                    entry.device_metrics = ni.device_metrics;
                }
                entry.via_mqtt = ni.via_mqtt;
                rt.last_rx_epoch_s = Some(now_s);
            }
            FromRadioEvent::Packet(pkt) => {
                rt.packets_rx += 1;
                rt.last_rx_epoch_s = Some(now_s);
                let node_name = {
                    let entry = rt.nodes.entry(pkt.from).or_insert_with(|| MeshNodeInfo {
                        num: pkt.from,
                        id_hex: MeshNodeInfo::format_id(pkt.from),
                        ..Default::default()
                    });
                    if pkt.rx_snr.is_some() {
                        entry.snr = pkt.rx_snr;
                    }
                    if pkt.rx_rssi.is_some() {
                        entry.rssi = pkt.rx_rssi;
                    }
                    if pkt.rx_time != 0 {
                        entry.last_heard = pkt.rx_time;
                    }
                    if !entry.long_name.is_empty() {
                        entry.long_name.clone()
                    } else if !entry.short_name.is_empty() {
                        entry.short_name.clone()
                    } else {
                        entry.id_hex.clone()
                    }
                };
                match pkt.portnum {
                    PORT_TEXT_MESSAGE => {
                        let text = String::from_utf8_lossy(&pkt.payload).into_owned();
                        rt.messages.push_back(MeshTextMessage {
                            id: pkt.id,
                            from_num: pkt.from,
                            from_id: MeshNodeInfo::format_id(pkt.from),
                            from_name: node_name,
                            to_num: pkt.to,
                            channel: pkt.channel,
                            text,
                            rx_snr: pkt.rx_snr,
                            rx_rssi: pkt.rx_rssi,
                            timestamp_epoch_s: now_s,
                            outgoing: false,
                        });
                        while rt.messages.len() > MAX_MESSAGES {
                            rt.messages.pop_front();
                        }
                    }
                    PORT_POSITION => {
                        if let Ok(pos) = decode_position(&pkt.payload)
                            && let Some(entry) = rt.nodes.get_mut(&pkt.from)
                        {
                            entry.position = Some(pos);
                        }
                    }
                    PORT_NODEINFO => {
                        if let Ok((id, long_name, short_name, hw)) = decode_user_info(&pkt.payload)
                            && let Some(entry) = rt.nodes.get_mut(&pkt.from)
                        {
                            if !id.is_empty() {
                                entry.id_hex = id;
                            }
                            if !long_name.is_empty() {
                                entry.long_name = long_name;
                            }
                            if !short_name.is_empty() {
                                entry.short_name = short_name;
                            }
                            if hw != 0 {
                                entry.hw_model = hw;
                            }
                        }
                    }
                    PORT_TELEMETRY => {
                        if let Ok((dev, env)) = decode_telemetry(&pkt.payload)
                            && let Some(entry) = rt.nodes.get_mut(&pkt.from)
                        {
                            if dev.is_some() {
                                entry.device_metrics = dev;
                            }
                            if env.is_some() {
                                entry.env_metrics = env;
                            }
                        }
                    }
                    PORT_PRIVATE_APP => {
                        if let Ok(frame) = decode_micro_rpc(&pkt.payload, psk) {
                            rt.micro_rpcs.push_back(frame);
                            while rt.micro_rpcs.len() > MAX_MICRO_RPCS {
                                rt.micro_rpcs.pop_front();
                            }
                        }
                    }
                    PORT_ADMIN => {
                        let (pk, disp) = decode_admin_passkey_and_display(&pkt.payload);
                        if pk.is_some() {
                            rt.admin_session_passkey = pk;
                        }
                        if disp.is_some() {
                            rt.display_config_raw = disp;
                        }
                    }
                    _ => {}
                }
            }
            FromRadioEvent::DisplayConfig(raw) => {
                rt.display_config_raw = Some(raw);
            }
            FromRadioEvent::ConfigComplete(_) => {
                rt.config_complete = true;
                rt.last_rx_epoch_s = Some(now_s);
                if rt.admin_session_passkey.is_none()
                    && let Some(my_num) = rt.my_node_num
                {
                    let pkt_id = rt.next_packet_id;
                    rt.next_packet_id = rt.next_packet_id.wrapping_add(1);
                    rt.local_admin_queue
                        .push_back(encode_admin_get_display_config(my_num, pkt_id));
                }
            }
            FromRadioEvent::Rebooted(true) => {
                rt.config_complete = false;
            }
            _ => {}
        }
    }

    fn spawn_worker(&self) {
        let mut guard = self.worker.lock();
        if guard.is_some() {
            return;
        }
        let cfg = self.cfg.clone();
        let runtime = Arc::clone(&self.runtime);
        let running = Arc::clone(&self.running);
        let psk = cfg.psk_key_32();
        let handle = std::thread::Builder::new()
            .name("hrpc-lora-mesh".into())
            .spawn(move || {
                while running.load(Ordering::Relaxed) {
                    let mut tr: Box<dyn RadioTransport> =
                        match transport::open_transport(&cfg.transport, &cfg.endpoint) {
                            Ok(t) => t,
                            Err(e) => {
                                {
                                    let mut rt = runtime.lock();
                                    rt.connected = false;
                                    rt.last_error = Some(e);
                                }
                                for _ in 0..20 {
                                    if !running.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(250));
                                }
                                continue;
                            }
                        };

                    {
                        let mut rt = runtime.lock();
                        rt.connected = true;
                        rt.endpoint_active = tr.endpoint_label();
                        rt.config_complete = false;
                        rt.last_error = None;
                    }

                    if let Err(e) = tr.send_frame(&encode_to_radio_want_config(0x4852_5043)) {
                        let mut rt = runtime.lock();
                        rt.connected = false;
                        rt.last_error = Some(e);
                        continue;
                    }

                    let mut deframer = StreamDeframer::new();
                    let mut buf = [0u8; 512];
                    let mut last_hb = Instant::now();

                    while running.load(Ordering::Relaxed) {
                        // Drain local-only USB-serial admin frames first (zero RF TX; do not bump packets_tx).
                        let pending_admin: Vec<Vec<u8>> = {
                            let mut rt = runtime.lock();
                            rt.local_admin_queue.drain(..).collect()
                        };
                        let mut broken = false;
                        for pkt in pending_admin {
                            if let Err(e) = tr.send_frame(&pkt) {
                                let mut rt = runtime.lock();
                                rt.last_error = Some(e);
                                broken = true;
                                break;
                            }
                        }
                        if broken {
                            break;
                        }

                        // Drain queued outbound TX packets first.
                        let pending: Vec<Vec<u8>> = {
                            let mut rt = runtime.lock();
                            rt.tx_queue.drain(..).collect()
                        };
                        for pkt in pending {
                            if let Err(e) = tr.send_frame(&pkt) {
                                let mut rt = runtime.lock();
                                rt.last_error = Some(e);
                                broken = true;
                                break;
                            }
                            runtime.lock().packets_tx += 1;
                        }
                        if broken {
                            break;
                        }

                        if last_hb.elapsed() >= Duration::from_secs(30) {
                            if let Err(e) = tr.send_frame(&encode_to_radio_heartbeat()) {
                                runtime.lock().last_error = Some(e);
                                break;
                            }
                            last_hb = Instant::now();
                        }

                        match tr.recv_bytes(&mut buf) {
                            Ok(0) => {}
                            Ok(n) => {
                                let frames = deframer.push(&buf[..n]);
                                if !frames.is_empty() {
                                    let mut rt = runtime.lock();
                                    for f in frames {
                                        if let Ok(ev) = decode_from_radio(&f) {
                                            Self::ingest_event(&mut rt, ev, psk.as_ref());
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                runtime.lock().last_error = Some(e);
                                break;
                            }
                        }
                    }

                    runtime.lock().connected = false;
                    if running.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_secs(3));
                    }
                }
            })
            .ok();
        *guard = handle;
    }

    fn stop_worker(&self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
        self.runtime.lock().connected = false;
    }

    fn check_tx_allowed(&self, rt: &MeshRuntime, bypass_util: bool) -> Result<(), String> {
        if !self.cfg.antenna_confirmed {
            return Err(
                "RF TX locked: confirm external SMA antenna is attached and supply <= 19V DC / 15V USB-C PD, then set antenna_confirmed = true in [modules.lora_mesh]"
                    .into(),
            );
        }
        if !bypass_util
            && let Some(util) = Self::current_channel_util(rt)
            && util > self.cfg.max_channel_util_pct
        {
            return Err(format!(
                "RF duty-cycle guard: channel utilization {util:.1}% exceeds limit {:.1}%",
                self.cfg.max_channel_util_pct
            ));
        }
        Ok(())
    }

    fn status_json(&self) -> Value {
        let rt = self.runtime.lock();
        let local_node = rt.my_node_num.and_then(|n| rt.nodes.get(&n));
        let mut advisories = Vec::new();
        if !self.cfg.antenna_confirmed {
            advisories.push(
                "RX-only mode: attach matched SMA antenna and set antenna_confirmed = true to enable TX.",
            );
        }
        if self.cfg.provider == "bq_station_g3" {
            advisories.push(
                "Station G3 power: use 15V USB-C PD motherboard port or 9-19V DC5521 (never exceed 19V).",
            );
        }
        json!({
            "provider": self.cfg.provider,
            "protocol": self.cfg.protocol,
            "transport": self.cfg.transport,
            "endpoint": if rt.endpoint_active.is_empty() { &self.cfg.endpoint } else { &rt.endpoint_active },
            "connected": rt.connected,
            "config_complete": rt.config_complete,
            "antenna_confirmed": self.cfg.antenna_confirmed,
            "tx_enabled": self.cfg.antenna_confirmed,
            "micro_rpc_enabled": self.cfg.micro_rpc_enabled,
            "channel_index": self.cfg.channel_index,
            "max_channel_util_pct": self.cfg.max_channel_util_pct,
            "my_node_num": rt.my_node_num,
            "my_node_id": rt.my_node_num.map(MeshNodeInfo::format_id),
            "my_node_name": local_node.map(|n| &n.long_name),
            "reboot_count": rt.reboot_count,
            "neighbor_count": rt.nodes.len(),
            "channel_utilization_pct": Self::current_channel_util(&rt),
            "air_util_tx_pct": Self::current_air_tx_util(&rt),
            "position": local_node.and_then(|n| n.position.as_ref()),
            "env_metrics": local_node.and_then(|n| n.env_metrics.as_ref()),
            "packets_rx": rt.packets_rx,
            "packets_tx": rt.packets_tx,
            "last_rx_epoch_s": rt.last_rx_epoch_s,
            "oled_lines": rt.oled_lines,
            "screen_off": rt.screen_off,
            "saved_screen_on_secs": rt.saved_screen_on_secs,
            "has_display_config": rt.display_config_raw.is_some(),
            "has_admin_passkey": rt.admin_session_passkey.is_some(),
            "advisories": advisories,
            "last_error": rt.last_error,
            "available_serial_ports": transport::probe_serial_ports(),
        })
    }
}

impl HrpcModule for LoraMeshModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "lora_mesh".into(),
            name: "Meshtastic LoRa Radio".into(),
            category: "Off-Grid / RF Mesh".into(),
            version: "0.2.0".into(),
            description: "Pure-Rust Meshtastic radio bridge (USB Serial / TCP :4403 / BLE / Mock), live RF/SNR/GPS telemetry, text chat, OLED mirror, and keyed-BLAKE3 <200B micro-RPC.".into(),
            exclusive_hardware: !self.cfg.transport.eq_ignore_ascii_case("mock"),
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec![
            "lora_mesh".into(),
            "meshtastic".into(),
            "offgrid_comms".into(),
        ];
        if self.cfg.provider == "bq_station_g3" {
            caps.push("bq_station_g3".into());
        }
        if self.cfg.micro_rpc_enabled {
            caps.push("micro_rpc".into());
        }
        if self.cfg.antenna_confirmed {
            caps.push("rf_tx_armed".into());
        }
        caps
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            return ModuleState::Stopped;
        }
        if *self.role.lock() == SlotRole::Standby {
            return ModuleState::Standby;
        }
        let rt = self.runtime.lock();
        if rt.connected {
            ModuleState::Active
        } else {
            ModuleState::Degraded
        }
    }

    fn last_error(&self) -> Option<String> {
        self.runtime.lock().last_error.clone()
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::Relaxed);
        if role == SlotRole::Active {
            self.spawn_worker();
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
        self.spawn_worker();
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
        self.running.store(true, Ordering::Relaxed);
        self.runtime.lock().connected = false;
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "lora_mesh.status" => Ok(self.status_json()),
            "lora_mesh.nodes" => {
                let mut list: Vec<MeshNodeInfo> =
                    self.runtime.lock().nodes.values().cloned().collect();
                list.sort_by(|a, b| {
                    b.last_heard
                        .cmp(&a.last_heard)
                        .then_with(|| a.num.cmp(&b.num))
                });
                Ok(json!({ "nodes": list }))
            }
            "lora_mesh.messages" => {
                let rt = self.runtime.lock();
                Ok(json!({
                    "messages": rt.messages,
                    "micro_rpcs": rt.micro_rpcs,
                }))
            }
            "lora_mesh.probe_ports" => {
                Ok(json!({ "ports": transport::probe_serial_ports() }))
            }
            "lora_mesh.display_push" => {
                let lines: Vec<String> = params
                    .get("lines")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.chars().take(24).collect()))
                            .take(4)
                            .collect()
                    })
                    .unwrap_or_default();
                self.runtime.lock().oled_lines = lines.clone();
                Ok(json!({ "ok": true, "lines": lines }))
            }
            "lora_mesh.set_screen" => {
                let on = if let Some(off) = params.get("off").and_then(|v| v.as_bool()) {
                    !off
                } else {
                    params.get("on").and_then(|v| v.as_bool()).unwrap_or(false)
                };
                let req_secs = params
                    .get("screen_on_secs")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32);

                let mut rt = self.runtime.lock();
                if !rt.connected {
                    return Err("Meshtastic radio is not connected".into());
                }
                let my_num = rt
                    .my_node_num
                    .ok_or_else(|| "local Meshtastic node num not yet received".to_string())?;
                let target_secs = if on {
                    req_secs.or(rt.saved_screen_on_secs).unwrap_or(600)
                } else {
                    req_secs.unwrap_or(1).max(1)
                };
                let (patched, prev_secs) = patch_display_screen_on_secs(
                    rt.display_config_raw.as_deref().unwrap_or(&[]),
                    target_secs,
                );
                if !on && rt.saved_screen_on_secs.is_none() {
                    rt.saved_screen_on_secs = prev_secs.filter(|&s| s > 1).or(Some(600));
                }
                rt.display_config_raw = Some(patched.clone());
                rt.screen_off = !on;
                let pkt_id = rt.next_packet_id;
                rt.next_packet_id = rt.next_packet_id.wrapping_add(1);
                let frame = encode_admin_set_display_config(
                    my_num,
                    &patched,
                    rt.admin_session_passkey.as_deref(),
                    pkt_id,
                );
                // Strictly local USB-serial admin frame (to = my_node_num, hop_limit = 0): no RF TX check.
                rt.local_admin_queue.push_back(frame);
                Ok(json!({
                    "ok": true,
                    "on": on,
                    "screen_off": !on,
                    "screen_on_secs": target_secs,
                    "saved_screen_on_secs": rt.saved_screen_on_secs,
                    "my_node_id": MeshNodeInfo::format_id(my_num),
                    "local_serial_only": true,
                    "rf_tx": false,
                }))
            }
            "lora_mesh.send_text" => {
                let text = params
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing non-empty 'text'".to_string())?;
                if text.len() > 228 {
                    return Err(format!("text too long ({} bytes; max 228)", text.len()));
                }
                let to = match params.get("to") {
                    Some(v) if v.is_u64() => v.as_u64().unwrap() as u32,
                    Some(v) if v.as_str().is_some_and(|s| s.starts_with('!')) => {
                        u32::from_str_radix(&v.as_str().unwrap()[1..], 16)
                            .map_err(|e| format!("invalid node id: {e}"))?
                    }
                    _ => BROADCAST_ADDR,
                };
                let channel = params
                    .get("channel")
                    .and_then(|v| v.as_u64())
                    .map(|c| c as u32)
                    .unwrap_or(self.cfg.channel_index);

                let mut rt = self.runtime.lock();
                self.check_tx_allowed(&rt, false)?;
                let pkt_id = rt.next_packet_id;
                rt.next_packet_id = rt.next_packet_id.wrapping_add(1);
                let frame = encode_to_radio_packet(
                    to,
                    channel,
                    PORT_TEXT_MESSAGE,
                    text.as_bytes(),
                    pkt_id,
                    to != BROADCAST_ADDR,
                    3,
                );
                rt.tx_queue.push_back(frame);
                let my_num = rt.my_node_num.unwrap_or(0);
                rt.messages.push_back(MeshTextMessage {
                    id: pkt_id,
                    from_num: my_num,
                    from_id: MeshNodeInfo::format_id(my_num),
                    from_name: "local".into(),
                    to_num: to,
                    channel,
                    text: text.to_string(),
                    rx_snr: None,
                    rx_rssi: None,
                    timestamp_epoch_s: chrono::Utc::now().timestamp(),
                    outgoing: true,
                });
                while rt.messages.len() > MAX_MESSAGES {
                    rt.messages.pop_front();
                }
                Ok(json!({ "ok": true, "packet_id": pkt_id, "to": to, "channel": channel }))
            }
            "lora_mesh.send_micro_rpc" => {
                if !self.cfg.micro_rpc_enabled {
                    return Err("micro_rpc_enabled = false in [modules.lora_mesh]".into());
                }
                let kind_str = params
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'kind'".to_string())?;
                let kind = MicroRpcFrameType::parse(kind_str)
                    .ok_or_else(|| format!("unknown micro-RPC kind '{kind_str}'"))?;
                let body = params
                    .get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .as_bytes();
                let to = params
                    .get("to")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as u32)
                    .unwrap_or(BROADCAST_ADDR);
                let psk = self.cfg.psk_key_32();
                let mut rt = self.runtime.lock();
                self.check_tx_allowed(&rt, kind == MicroRpcFrameType::EnergyAlert)?;
                let seq = rt.next_seq;
                rt.next_seq = rt.next_seq.wrapping_add(1);
                let wire_body = encode_micro_rpc(kind, seq, body, psk.as_ref())?;
                let pkt_id = rt.next_packet_id;
                rt.next_packet_id = rt.next_packet_id.wrapping_add(1);
                let frame = encode_to_radio_packet(
                    to,
                    self.cfg.channel_index,
                    PORT_PRIVATE_APP,
                    &wire_body,
                    pkt_id,
                    false,
                    3,
                );
                rt.tx_queue.push_back(frame);
                Ok(json!({
                    "ok": true,
                    "packet_id": pkt_id,
                    "seq": seq,
                    "bytes": wire_body.len(),
                    "authenticated": psk.is_some(),
                }))
            }
            _ => Err(format!("unknown lora_mesh method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{
        encode_mock_config_complete, encode_mock_incoming_packet, encode_mock_my_info,
        encode_mock_node_info, frame_encode,
    };

    #[test]
    fn stream_deframer_skips_esp32_boot_noise_and_reassembles_split_frames() {
        let mut deframer = StreamDeframer::new();
        let f1 = frame_encode(&encode_mock_my_info(0x1122_3344, 3)).unwrap();
        let f2 = frame_encode(&encode_mock_config_complete(42)).unwrap();

        let mut noisy = b"ESP-ROM:esp32s3-20210327\r\nBuild:Mar 27 2021\r\n".to_vec();
        noisy.extend_from_slice(&f1);
        noisy.extend_from_slice(&f2[..3]);

        let out1 = deframer.push(&noisy);
        assert_eq!(out1.len(), 1);
        assert_eq!(
            decode_from_radio(&out1[0]).unwrap(),
            FromRadioEvent::MyInfo {
                my_node_num: 0x1122_3344,
                reboot_count: 3
            }
        );

        let out2 = deframer.push(&f2[3..]);
        assert_eq!(out2.len(), 1);
        assert_eq!(
            decode_from_radio(&out2[0]).unwrap(),
            FromRadioEvent::ConfigComplete(42)
        );
    }

    #[test]
    fn proto_decodes_node_info_and_text_packet() {
        let ni_raw =
            encode_mock_node_info(0xDEAD_BEEF, "Station G3", "STG3", 9.25, 100, 6.5, 1.2, 0);
        let FromRadioEvent::NodeInfo(ni) = decode_from_radio(&ni_raw).unwrap() else {
            panic!("expected NodeInfo");
        };
        assert_eq!(ni.num, 0xDEAD_BEEF);
        assert_eq!(ni.id_hex, "!deadbeef");
        assert_eq!(ni.long_name, "Station G3");
        assert_eq!(ni.short_name, "STG3");
        assert_eq!(ni.hops_away, Some(0));
        assert_eq!(ni.device_metrics.unwrap().channel_utilization, Some(6.5));

        let pkt_raw = encode_mock_incoming_packet(
            0xDEAD_BEEF,
            BROADCAST_ADDR,
            PORT_TEXT_MESSAGE,
            b"hello mesh",
            77,
            8.5,
            -70,
        );
        let FromRadioEvent::Packet(pkt) = decode_from_radio(&pkt_raw).unwrap() else {
            panic!("expected Packet");
        };
        assert_eq!(pkt.from, 0xDEAD_BEEF);
        assert_eq!(pkt.to, BROADCAST_ADDR);
        assert_eq!(pkt.portnum, PORT_TEXT_MESSAGE);
        assert_eq!(pkt.payload, b"hello mesh");
        assert_eq!(pkt.rx_rssi, Some(-70));
    }

    #[test]
    fn micro_rpc_enforces_size_and_policy_command_mac() {
        let key = [0x42u8; 32];
        let body = b"shed_tier3";
        let wire =
            encode_micro_rpc(MicroRpcFrameType::PolicyCommand, 7, body, Some(&key)).unwrap();
        assert!(wire.len() < 200);
        let decoded = decode_micro_rpc(&wire, Some(&key)).unwrap();
        assert_eq!(decoded.kind, MicroRpcFrameType::PolicyCommand);
        assert_eq!(decoded.seq, 7);
        assert!(decoded.authenticated);
        assert_eq!(decoded.body, body);

        // Unsigned PolicyCommand rejected on both encode & decode
        assert!(encode_micro_rpc(MicroRpcFrameType::PolicyCommand, 1, body, None).is_err());
        let unsigned_beacon =
            encode_micro_rpc(MicroRpcFrameType::HealthBeacon, 2, b"ok", None).unwrap();
        let mut forged = unsigned_beacon.clone();
        forged[3] = MicroRpcFrameType::PolicyCommand as u8;
        assert!(decode_micro_rpc(&forged, Some(&key)).is_err());

        // Tampered signed frame fails MAC
        let mut tampered = wire.clone();
        tampered[8] ^= 0xFF;
        assert!(decode_micro_rpc(&tampered, Some(&key)).is_err());
        // Oversized body rejected
        assert!(encode_micro_rpc(MicroRpcFrameType::QueryRequest, 1, &[0u8; 161], None).is_err());
    }

    #[test]
    fn rf_safety_interlock_blocks_tx_until_antenna_confirmed() {
        let mod_safe = LoraMeshModule::new(LoraMeshConfig {
            transport: "mock".into(),
            antenna_confirmed: false,
            ..Default::default()
        });
        let err = mod_safe
            .handle_rpc("lora_mesh.send_text", json!({ "text": "test" }))
            .unwrap_err();
        assert!(err.contains("antenna_confirmed"));

        let mod_armed = LoraMeshModule::new(LoraMeshConfig {
            transport: "mock".into(),
            antenna_confirmed: true,
            ..Default::default()
        });
        let res = mod_armed
            .handle_rpc("lora_mesh.send_text", json!({ "text": "test ok" }))
            .unwrap();
        assert_eq!(res["ok"], true);
    }

    #[test]
    fn duty_cycle_guard_blocks_non_emergency_tx_when_channel_busy() {
        let m = LoraMeshModule::new(LoraMeshConfig {
            transport: "mock".into(),
            antenna_confirmed: true,
            max_channel_util_pct: 20.0,
            micro_rpc_enabled: true,
            ..Default::default()
        });
        {
            let mut rt = m.runtime.lock();
            rt.my_node_num = Some(1);
            rt.nodes.insert(
                1,
                MeshNodeInfo {
                    num: 1,
                    device_metrics: Some(MeshDeviceMetrics {
                        channel_utilization: Some(35.0),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
        }
        assert!(m
            .handle_rpc("lora_mesh.send_text", json!({ "text": "noisy" }))
            .is_err());
        // EnergyAlert is permitted to bypass duty-cycle throttling.
        let alert = m
            .handle_rpc(
                "lora_mesh.send_micro_rpc",
                json!({ "kind": "energy_alert", "body": "soc=12" }),
            )
            .unwrap();
        assert_eq!(alert["ok"], true);
    }

    #[test]
    fn patch_display_screen_on_secs_preserves_other_fields() {
        // field 1 (varint 600) + field 3 (varint 1, gps_format/bool)
        let orig = [0x08, 0xD8, 0x04, 0x18, 0x01];
        let (patched, prev) = patch_display_screen_on_secs(&orig, 1);
        assert_eq!(prev, Some(600));
        assert_eq!(patched, vec![0x18, 0x01, 0x08, 0x01]);

        let (restored, prev2) = patch_display_screen_on_secs(&patched, prev.unwrap());
        assert_eq!(prev2, Some(1));
        assert_eq!(restored, vec![0x18, 0x01, 0x08, 0xD8, 0x04]);
    }

    #[test]
    fn set_screen_works_in_rx_only_mode_without_rf_tx() {
        let m = LoraMeshModule::new(LoraMeshConfig {
            transport: "mock".into(),
            antenna_confirmed: false,
            ..Default::default()
        });
        {
            let mut rt = m.runtime.lock();
            rt.connected = true;
            rt.my_node_num = Some(0x3FB5_D308);
            rt.display_config_raw = Some(vec![0x08, 0xAC, 0x02, 0x18, 0x01]); // screen_on_secs=300
        }
        let off = m
            .handle_rpc("lora_mesh.set_screen", json!({ "on": false }))
            .unwrap();
        assert_eq!(off["ok"], true);
        assert_eq!(off["screen_off"], true);
        assert_eq!(off["screen_on_secs"], 1);
        assert_eq!(off["saved_screen_on_secs"], 300);
        assert_eq!(off["local_serial_only"], true);
        assert_eq!(off["rf_tx"], false);
        {
            let rt = m.runtime.lock();
            assert_eq!(rt.packets_tx, 0);
            assert_eq!(rt.local_admin_queue.len(), 1);
            assert!(rt.tx_queue.is_empty());
        }
        let on = m
            .handle_rpc("lora_mesh.set_screen", json!({ "on": true }))
            .unwrap();
        assert_eq!(on["ok"], true);
        assert_eq!(on["screen_off"], false);
        assert_eq!(on["screen_on_secs"], 300);
        assert_eq!(m.runtime.lock().packets_tx, 0);
    }

    #[test]
    fn mock_transport_standby_active_standby_lifecycle_works() {
        let m = LoraMeshModule::new(LoraMeshConfig {
            transport: "mock".into(),
            antenna_confirmed: true,
            ..Default::default()
        });
        // Standby slot never starts worker or opens radio.
        m.start(SlotRole::Standby).unwrap();
        assert_eq!(m.state(), ModuleState::Standby);
        assert!(!m.runtime.lock().connected);

        // Promote to Active -> ingests mock MyNodeInfo, neighbors, and text message.
        m.acquire_exclusive().unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(m.state(), ModuleState::Active);
        let st = m.handle_rpc("lora_mesh.status", json!({})).unwrap();
        assert_eq!(st["connected"], true);
        assert!(st["neighbor_count"].as_u64().unwrap() >= 2);
        let msgs = m.handle_rpc("lora_mesh.messages", json!({})).unwrap();
        assert!(!msgs["messages"].as_array().unwrap().is_empty());

        // Yield back to Standby -> cleanly stops worker & disconnects.
        m.yield_exclusive().unwrap();
        assert_eq!(m.state(), ModuleState::Standby);
        assert!(!m.runtime.lock().connected);
        m.stop().unwrap();
    }

    #[test]
    fn config_parses_from_hrpc_toml() {
        let raw = r#"
[modules.lora_mesh]
enabled = true
provider = "bq_station_g3"
transport = "serial"
endpoint = "/dev/ttyACM0"
channel_index = 2
micro_rpc_enabled = true
max_channel_util_pct = 18.5
antenna_confirmed = false
oled_status_mirror = true
"#;
        let hcfg = HrpcConfig::from_toml_str(raw).unwrap();
        let cfg = LoraMeshConfig::from_hrpc_config(&hcfg);
        assert_eq!(cfg.provider, "bq_station_g3");
        assert_eq!(cfg.transport, "serial");
        assert_eq!(cfg.endpoint, "/dev/ttyACM0");
        assert_eq!(cfg.channel_index, 2);
        assert!(cfg.micro_rpc_enabled);
        assert!(!cfg.antenna_confirmed);
        assert!(cfg.oled_status_mirror);
        assert!((cfg.max_channel_util_pct - 18.5).abs() < 0.01);
    }
}
