//! Wire-exact Meshtastic stream framing (`0x94 0xC3`) and pure-Rust Protobuf3 codec.
//! Zero `prost`/`protoc` dependency for fast cross-compiles and tiny static `musl` binaries.

use crate::types::{MeshDeviceMetrics, MeshEnvMetrics, MeshNodeInfo, MeshPosition};

pub const STREAM_START1: u8 = 0x94;
pub const STREAM_START2: u8 = 0xC3;
pub const MAX_FRAME_LEN: usize = 2048;

pub const BROADCAST_ADDR: u32 = 0xFFFF_FFFF;
pub const PORT_TEXT_MESSAGE: u32 = 1;
pub const PORT_POSITION: u32 = 3;
pub const PORT_NODEINFO: u32 = 4;
pub const PORT_ADMIN: u32 = 6;
pub const PORT_TELEMETRY: u32 = 67;
pub const PORT_PRIVATE_APP: u32 = 256;
pub const CONFIG_TYPE_DISPLAY: u32 = 4;

/// Wraps a serialized `ToRadio` protobuf payload in Meshtastic's 4-byte stream header.
pub fn frame_encode(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(format!(
            "Meshtastic frame too large: {} bytes (max {MAX_FRAME_LEN})",
            payload.len()
        ));
    }
    let len = payload.len() as u16;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.push(STREAM_START1);
    out.push(STREAM_START2);
    out.push((len >> 8) as u8);
    out.push((len & 0xFF) as u8);
    out.extend_from_slice(payload);
    Ok(out)
}

/// Incremental deframer skipping ASCII ESP32 boot/log lines until `0x94 0xC3`.
#[derive(Default)]
pub struct StreamDeframer {
    buf: Vec<u8>,
}

impl StreamDeframer {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut frames = Vec::new();
        loop {
            let Some(start) = self
                .buf
                .windows(2)
                .position(|w| w[0] == STREAM_START1 && w[1] == STREAM_START2)
            else {
                // Keep trailing 0x94 in case header straddles two reads.
                if self.buf.last() == Some(&STREAM_START1) {
                    self.buf.drain(..self.buf.len() - 1);
                } else {
                    self.buf.clear();
                }
                break;
            };
            if start > 0 {
                self.buf.drain(..start);
            }
            if self.buf.len() < 4 {
                break;
            }
            let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            if len == 0 || len > MAX_FRAME_LEN {
                // False sync marker inside serial noise — advance past 0x94 0xC3 and keep scanning.
                self.buf.drain(..2);
                continue;
            }
            if self.buf.len() < 4 + len {
                break;
            }
            let payload = self.buf[4..4 + len].to_vec();
            self.buf.drain(..4 + len);
            frames.push(payload);
        }
        frames
    }
}

// --- Protobuf3 Wire Primitives ---

fn write_varint(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn write_tag(out: &mut Vec<u8>, field_num: u32, wire_type: u8) {
    write_varint(out, ((field_num as u64) << 3) | (wire_type as u64));
}

fn write_uint32(out: &mut Vec<u8>, field_num: u32, val: u32) {
    if val != 0 {
        write_tag(out, field_num, 0);
        write_varint(out, val as u64);
    }
}

fn write_bool(out: &mut Vec<u8>, field_num: u32, val: bool) {
    if val {
        write_tag(out, field_num, 0);
        out.push(1);
    }
}

fn write_fixed32(out: &mut Vec<u8>, field_num: u32, val: u32) {
    if val != 0 {
        write_tag(out, field_num, 5);
        out.extend_from_slice(&val.to_le_bytes());
    }
}

fn write_bytes(out: &mut Vec<u8>, field_num: u32, data: &[u8]) {
    write_tag(out, field_num, 2);
    write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        if *pos >= buf.len() {
            return Err("truncated varint".into());
        }
        let b = buf[*pos];
        *pos += 1;
        result |= ((b & 0x7F) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift >= 64 {
            return Err("varint overflow".into());
        }
    }
}

fn read_fixed32(buf: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > buf.len() {
        return Err("truncated fixed32".into());
    }
    let val = u32::from_le_bytes([buf[*pos], buf[*pos + 1], buf[*pos + 2], buf[*pos + 3]]);
    *pos += 4;
    Ok(val)
}

fn read_len_delim<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = read_varint(buf, pos)? as usize;
    if *pos + len > buf.len() {
        return Err("truncated length-delimited field".into());
    }
    let slice = &buf[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

fn skip_field(buf: &[u8], pos: &mut usize, wire_type: u8) -> Result<(), String> {
    match wire_type {
        0 => {
            let _ = read_varint(buf, pos)?;
            Ok(())
        }
        1 => {
            if *pos + 8 > buf.len() {
                return Err("truncated fixed64".into());
            }
            *pos += 8;
            Ok(())
        }
        2 => {
            let _ = read_len_delim(buf, pos)?;
            Ok(())
        }
        5 => {
            let _ = read_fixed32(buf, pos)?;
            Ok(())
        }
        other => Err(format!("unsupported protobuf wire type {other}")),
    }
}

// --- ToRadio Encoders ---

pub fn encode_to_radio_want_config(config_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    write_tag(&mut out, 3, 0);
    write_varint(&mut out, config_id as u64);
    out
}

pub fn encode_to_radio_heartbeat() -> Vec<u8> {
    let mut out = Vec::with_capacity(4);
    write_bytes(&mut out, 7, &[]);
    out
}

pub fn encode_to_radio_packet(
    to: u32,
    channel: u32,
    portnum: u32,
    payload: &[u8],
    packet_id: u32,
    want_ack: bool,
    hop_limit: u32,
) -> Vec<u8> {
    let mut data_msg = Vec::with_capacity(8 + payload.len());
    write_uint32(&mut data_msg, 1, portnum);
    write_bytes(&mut data_msg, 2, payload);

    let mut pkt = Vec::with_capacity(32 + data_msg.len());
    write_fixed32(&mut pkt, 2, to);
    write_uint32(&mut pkt, 3, channel);
    write_bytes(&mut pkt, 4, &data_msg);
    write_fixed32(&mut pkt, 6, packet_id);
    write_uint32(&mut pkt, 9, hop_limit);
    write_bool(&mut pkt, 10, want_ack);

    let mut to_radio = Vec::with_capacity(4 + pkt.len());
    write_bytes(&mut to_radio, 1, &pkt);
    to_radio
}

// --- FromRadio Decoders ---

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedMeshPacket {
    pub from: u32,
    pub to: u32,
    pub channel: u32,
    pub id: u32,
    pub rx_time: u32,
    pub rx_snr: Option<f32>,
    pub rx_rssi: Option<i32>,
    pub hop_limit: u32,
    pub hop_start: u32,
    pub portnum: u32,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FromRadioEvent {
    MyInfo { my_node_num: u32, reboot_count: u32 },
    NodeInfo(MeshNodeInfo),
    DisplayConfig(Vec<u8>),
    Packet(DecodedMeshPacket),
    ConfigComplete(u32),
    Rebooted(bool),
    Other(u32),
}

fn decode_user(buf: &[u8]) -> Result<(String, String, String, u32), String> {
    let (mut id, mut long_name, mut short_name, mut hw_model) =
        (String::new(), String::new(), String::new(), 0u32);
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 2) => id = String::from_utf8_lossy(read_len_delim(buf, &mut pos)?).into_owned(),
            (2, 2) => {
                long_name = String::from_utf8_lossy(read_len_delim(buf, &mut pos)?).into_owned()
            }
            (3, 2) => {
                short_name = String::from_utf8_lossy(read_len_delim(buf, &mut pos)?).into_owned()
            }
            (5, 0) => hw_model = read_varint(buf, &mut pos)? as u32,
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok((id, long_name, short_name, hw_model))
}

pub fn decode_position(buf: &[u8]) -> Result<MeshPosition, String> {
    let mut p = MeshPosition::default();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 5) => p.lat = Some((read_fixed32(buf, &mut pos)? as i32) as f64 * 1e-7),
            (2, 5) => p.lon = Some((read_fixed32(buf, &mut pos)? as i32) as f64 * 1e-7),
            (3, 0) => p.altitude_m = Some(read_varint(buf, &mut pos)? as i32),
            (4, 5) => p.time = read_fixed32(buf, &mut pos)?,
            (19, 0) => p.sats_in_view = Some(read_varint(buf, &mut pos)? as u32),
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok(p)
}

pub fn decode_device_metrics(buf: &[u8]) -> Result<MeshDeviceMetrics, String> {
    let mut m = MeshDeviceMetrics::default();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 0) => m.battery_level = Some(read_varint(buf, &mut pos)? as u32),
            (2, 5) => m.voltage = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            (3, 5) => m.channel_utilization = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            (4, 5) => m.air_util_tx = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            (5, 0) => m.uptime_secs = Some(read_varint(buf, &mut pos)? as u32),
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok(m)
}

pub fn decode_env_metrics(buf: &[u8]) -> Result<MeshEnvMetrics, String> {
    let mut m = MeshEnvMetrics::default();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 5) => m.temperature_c = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            (2, 5) => m.relative_humidity = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            (3, 5) => m.barometric_pressure_hpa = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok(m)
}

pub fn decode_telemetry(buf: &[u8]) -> Result<(Option<MeshDeviceMetrics>, Option<MeshEnvMetrics>), String> {
    let (mut dev, mut env) = (None, None);
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (2, 2) => dev = Some(decode_device_metrics(read_len_delim(buf, &mut pos)?)?),
            (3, 2) => env = Some(decode_env_metrics(read_len_delim(buf, &mut pos)?)?),
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok((dev, env))
}

pub fn decode_user_info(buf: &[u8]) -> Result<(String, String, String, u32), String> {
    decode_user(buf)
}

fn decode_my_info(buf: &[u8]) -> Result<(u32, u32), String> {
    let (mut num, mut reboots) = (0u32, 0u32);
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 0) => num = read_varint(buf, &mut pos)? as u32,
            (8, 0) => reboots = read_varint(buf, &mut pos)? as u32,
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok((num, reboots))
}

fn decode_node_info(buf: &[u8]) -> Result<MeshNodeInfo, String> {
    let mut info = MeshNodeInfo::default();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 0) => info.num = read_varint(buf, &mut pos)? as u32,
            (2, 2) => {
                let (id, long_name, short_name, hw) =
                    decode_user(read_len_delim(buf, &mut pos)?)?;
                info.id_hex = id;
                info.long_name = long_name;
                info.short_name = short_name;
                info.hw_model = hw;
            }
            (3, 2) => info.position = Some(decode_position(read_len_delim(buf, &mut pos)?)?),
            (4, 5) => info.snr = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            (5, 5) => info.last_heard = read_fixed32(buf, &mut pos)?,
            (6, 2) => {
                info.device_metrics = Some(decode_device_metrics(read_len_delim(buf, &mut pos)?)?)
            }
            (8, 0) => info.via_mqtt = read_varint(buf, &mut pos)? != 0,
            (9, 0) => info.hops_away = Some(read_varint(buf, &mut pos)? as u32),
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    if info.id_hex.is_empty() && info.num != 0 {
        info.id_hex = MeshNodeInfo::format_id(info.num);
    }
    Ok(info)
}

fn decode_data(buf: &[u8]) -> Result<(u32, Vec<u8>), String> {
    let (mut portnum, mut payload) = (0u32, Vec::new());
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 0) => portnum = read_varint(buf, &mut pos)? as u32,
            (2, 2) => payload = read_len_delim(buf, &mut pos)?.to_vec(),
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok((portnum, payload))
}

fn decode_mesh_packet(buf: &[u8]) -> Result<DecodedMeshPacket, String> {
    let mut p = DecodedMeshPacket {
        from: 0,
        to: 0,
        channel: 0,
        id: 0,
        rx_time: 0,
        rx_snr: None,
        rx_rssi: None,
        hop_limit: 0,
        hop_start: 0,
        portnum: 0,
        payload: Vec::new(),
    };
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (1, 5) => p.from = read_fixed32(buf, &mut pos)?,
            (2, 5) => p.to = read_fixed32(buf, &mut pos)?,
            (3, 0) => p.channel = read_varint(buf, &mut pos)? as u32,
            (4, 2) => {
                let (port, body) = decode_data(read_len_delim(buf, &mut pos)?)?;
                p.portnum = port;
                p.payload = body;
            }
            (6, 5) => p.id = read_fixed32(buf, &mut pos)?,
            (7, 5) => p.rx_time = read_fixed32(buf, &mut pos)?,
            (8, 5) => p.rx_snr = Some(f32::from_bits(read_fixed32(buf, &mut pos)?)),
            (9, 0) => p.hop_limit = read_varint(buf, &mut pos)? as u32,
            (12, 0) => p.rx_rssi = Some(read_varint(buf, &mut pos)? as i32),
            (15, 0) => p.hop_start = read_varint(buf, &mut pos)? as u32,
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok(p)
}

pub fn decode_from_radio(buf: &[u8]) -> Result<FromRadioEvent, String> {
    let mut pos = 0;
    let mut last_field = 0u32;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        last_field = field;
        match (field, wt) {
            (2, 2) => {
                return Ok(FromRadioEvent::Packet(decode_mesh_packet(
                    read_len_delim(buf, &mut pos)?,
                )?));
            }
            (3, 2) => {
                let (my_node_num, reboot_count) = decode_my_info(read_len_delim(buf, &mut pos)?)?;
                return Ok(FromRadioEvent::MyInfo {
                    my_node_num,
                    reboot_count,
                });
            }
            (4, 2) => {
                return Ok(FromRadioEvent::NodeInfo(decode_node_info(
                    read_len_delim(buf, &mut pos)?,
                )?));
            }
            (5, 2) => {
                let cfg_bytes = read_len_delim(buf, &mut pos)?;
                if let Some(display) = extract_display_from_config(cfg_bytes) {
                    return Ok(FromRadioEvent::DisplayConfig(display));
                }
            }
            (7, 0) => {
                return Ok(FromRadioEvent::ConfigComplete(
                    read_varint(buf, &mut pos)? as u32,
                ));
            }
            (8, 0) => {
                return Ok(FromRadioEvent::Rebooted(read_varint(buf, &mut pos)? != 0));
            }
            _ => skip_field(buf, &mut pos, wt)?,
        }
    }
    Ok(FromRadioEvent::Other(last_field))
}

fn extract_display_from_config(buf: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos).ok()?;
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (5, 2) => {
                return read_len_delim(buf, &mut pos).ok().map(|b| b.to_vec());
            }
            _ => skip_field(buf, &mut pos, wt).ok()?,
        }
    }
    None
}

/// Extracts `session_passkey` (field 101) and `DisplayConfig` (inside `get_config_response` field 6 -> 5)
/// from a Meshtastic `AdminMessage`.
pub fn decode_admin_passkey_and_display(buf: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let mut passkey = None;
    let mut display = None;
    let mut pos = 0;
    while pos < buf.len() {
        let Ok(tag) = read_varint(buf, &mut pos) else {
            break;
        };
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        match (field, wt) {
            (6, 2) => {
                if let Ok(cfg_bytes) = read_len_delim(buf, &mut pos)
                    && let Some(d) = extract_display_from_config(cfg_bytes)
                {
                    display = Some(d);
                }
            }
            (101, 2) => {
                if let Ok(pk) = read_len_delim(buf, &mut pos) {
                    passkey = Some(pk.to_vec());
                }
            }
            _ => {
                if skip_field(buf, &mut pos, wt).is_err() {
                    break;
                }
            }
        }
    }
    (passkey, display)
}

/// Preserves all existing `DisplayConfig` fields verbatim while updating field 1 (`screen_on_secs`).
/// Returns `(patched_display_proto, previous_screen_on_secs)`.
pub fn patch_display_screen_on_secs(
    existing_display_proto: &[u8],
    screen_on_secs: u32,
) -> (Vec<u8>, Option<u32>) {
    let mut out = Vec::with_capacity(existing_display_proto.len() + 8);
    let mut prev_secs: Option<u32> = None;
    let mut pos = 0;
    while pos < existing_display_proto.len() {
        let start = pos;
        let Ok(tag) = read_varint(existing_display_proto, &mut pos) else {
            break;
        };
        let (field, wt) = ((tag >> 3) as u32, (tag & 0x7) as u8);
        if field == 1 && wt == 0 {
            if let Ok(v) = read_varint(existing_display_proto, &mut pos) {
                prev_secs = Some(v as u32);
            } else {
                break;
            }
        } else if skip_field(existing_display_proto, &mut pos, wt).is_ok() {
            out.extend_from_slice(&existing_display_proto[start..pos]);
        } else {
            break;
        }
    }
    write_uint32(&mut out, 1, screen_on_secs);
    (out, prev_secs)
}

/// Local-only (`to = my_node_num, hop_limit = 0, want_ack = false`) `AdminMessage.get_config_request = DISPLAY_CONFIG`.
pub fn encode_admin_get_display_config(my_node_num: u32, packet_id: u32) -> Vec<u8> {
    let mut admin = Vec::with_capacity(8);
    write_uint32(&mut admin, 5, CONFIG_TYPE_DISPLAY);
    encode_to_radio_packet(my_node_num, 0, PORT_ADMIN, &admin, packet_id, false, 0)
}

/// Local-only (`to = my_node_num, hop_limit = 0, want_ack = false`) `AdminMessage.set_config.display`.
pub fn encode_admin_set_display_config(
    my_node_num: u32,
    display_proto: &[u8],
    session_passkey: Option<&[u8]>,
    packet_id: u32,
) -> Vec<u8> {
    let mut cfg = Vec::with_capacity(display_proto.len() + 4);
    write_bytes(&mut cfg, 5, display_proto);

    let mut admin = Vec::with_capacity(cfg.len() + 16);
    write_bytes(&mut admin, 34, &cfg);
    if let Some(pk) = session_passkey
        && !pk.is_empty()
    {
        write_bytes(&mut admin, 101, pk);
    }
    encode_to_radio_packet(my_node_num, 0, PORT_ADMIN, &admin, packet_id, false, 0)
}

// --- Test / Mock Builders (also used by `MockRadioTransport`) ---

pub fn encode_mock_my_info(my_node_num: u32, reboot_count: u32) -> Vec<u8> {
    let mut inner = Vec::new();
    write_uint32(&mut inner, 1, my_node_num);
    write_uint32(&mut inner, 8, reboot_count);
    let mut out = Vec::new();
    write_bytes(&mut out, 3, &inner);
    out
}

pub fn encode_mock_node_info(
    num: u32,
    long_name: &str,
    short_name: &str,
    snr: f32,
    battery_level: u32,
    channel_util: f32,
    air_tx: f32,
    hops_away: u32,
) -> Vec<u8> {
    let id = MeshNodeInfo::format_id(num);
    let mut user = Vec::new();
    write_bytes(&mut user, 1, id.as_bytes());
    write_bytes(&mut user, 2, long_name.as_bytes());
    write_bytes(&mut user, 3, short_name.as_bytes());
    write_uint32(&mut user, 5, 62); // STATION_G3 / generic id

    let mut dm = Vec::new();
    write_uint32(&mut dm, 1, battery_level);
    write_fixed32(&mut dm, 3, channel_util.to_bits());
    write_fixed32(&mut dm, 4, air_tx.to_bits());

    let mut ni = Vec::new();
    write_uint32(&mut ni, 1, num);
    write_bytes(&mut ni, 2, &user);
    write_fixed32(&mut ni, 4, snr.to_bits());
    write_bytes(&mut ni, 6, &dm);
    // `hops_away` is an optional proto3 field: write tag even when value is 0 (direct neighbor).
    write_tag(&mut ni, 9, 0);
    write_varint(&mut ni, hops_away as u64);

    let mut out = Vec::new();
    write_bytes(&mut out, 4, &ni);
    out
}

pub fn encode_mock_incoming_packet(
    from: u32,
    to: u32,
    portnum: u32,
    payload: &[u8],
    id: u32,
    rx_snr: f32,
    rx_rssi: i32,
) -> Vec<u8> {
    let mut data = Vec::new();
    write_uint32(&mut data, 1, portnum);
    write_bytes(&mut data, 2, payload);

    let mut pkt = Vec::new();
    write_fixed32(&mut pkt, 1, from);
    write_fixed32(&mut pkt, 2, to);
    write_bytes(&mut pkt, 4, &data);
    write_fixed32(&mut pkt, 6, id);
    write_fixed32(&mut pkt, 8, rx_snr.to_bits());
    if rx_rssi != 0 {
        write_tag(&mut pkt, 12, 0);
        write_varint(&mut pkt, rx_rssi as u64);
    }

    let mut out = Vec::new();
    write_bytes(&mut out, 2, &pkt);
    out
}

pub fn encode_mock_config_complete(config_id: u32) -> Vec<u8> {
    let mut out = Vec::new();
    write_tag(&mut out, 7, 0);
    write_varint(&mut out, config_id as u64);
    out
}
