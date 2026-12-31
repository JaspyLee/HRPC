//! Meshtastic-inspired compact binary packet codec for HRPC Fleet Wire.
//!
//! Every `WirePacket` serializes into `<= 195 bytes` (header + payload + IEEE CRC-32),
//! fitting inside a single Meshtastic `<= 199 byte` frame for emergency phone relay.

use serde::{Deserialize, Serialize};

pub const WIRE_MAGIC: [u8; 2] = *b"HW";
pub const WIRE_VERSION: u8 = 1;
pub const MAX_WIRE_NODE_BYTES: usize = 16;
pub const MAX_WIRE_CODE_BYTES: usize = 20;
pub const MAX_WIRE_BODY_BYTES: usize = 136;
/// 16 B header + 3 B lengths + 16 B node + 20 B code + 136 B body + 4 B CRC-32 = 195 B.
pub const MAX_WIRE_PACKET_BYTES: usize = 195;
pub const MAX_LORA_TEXT_BYTES: usize = 200;

const HEADER_LEN: usize = 16; // 2 magic + 1 ver + 1 chan + 1 prio + 1 hops + 1 flags + 1 res + 4 id + 4 ts_u32
const LENGTHS_LEN: usize = 3; // 1 node_len + 1 code_len + 1 body_len
const CRC_LEN: usize = 4;
const FLAG_WANT_ACK: u8 = 0x01;
const FLAG_LORA_ELIGIBLE: u8 = 0x02;
const FLAG_LORA_RELAYED: u8 = 0x04;

fn default_hop_limit() -> u8 {
    3
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireChannel {
    System = 0,
    Alert = 1,
    Update = 2,
    Power = 3,
    Thermal = 4,
    Workload = 5,
    Mesh = 6,
    Operator = 7,
}

impl WireChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Alert => "alert",
            Self::Update => "update",
            Self::Power => "power",
            Self::Thermal => "thermal",
            Self::Workload => "workload",
            Self::Mesh => "mesh",
            Self::Operator => "operator",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Alert => "Alert",
            Self::Update => "Update",
            Self::Power => "Power",
            Self::Thermal => "Thermal",
            Self::Workload => "Workload",
            Self::Mesh => "Mesh",
            Self::Operator => "Operator",
        }
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::System),
            1 => Some(Self::Alert),
            2 => Some(Self::Update),
            3 => Some(Self::Power),
            4 => Some(Self::Thermal),
            5 => Some(Self::Workload),
            6 => Some(Self::Mesh),
            7 => Some(Self::Operator),
            _ => None,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system" | "sys" => Some(Self::System),
            "alert" | "alerts" | "error" | "err" => Some(Self::Alert),
            "update" | "updates" => Some(Self::Update),
            "power" | "energy" | "batt" | "battery" => Some(Self::Power),
            "thermal" | "temp" | "heat" => Some(Self::Thermal),
            "workload" | "ai" | "cui" | "llm" | "compute" => Some(Self::Workload),
            "mesh" | "lora" | "peer" | "peers" => Some(Self::Mesh),
            "operator" | "op" | "msg" | "chat" | "user" => Some(Self::Operator),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WirePriority {
    Info = 0,
    Notice = 1,
    Warning = 2,
    Critical = 3,
    Emergency = 4,
}

impl WirePriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Critical => "critical",
            Self::Emergency => "emergency",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Notice => "NOTE",
            Self::Warning => "WARN",
            Self::Critical => "CRIT",
            Self::Emergency => "EMERG",
        }
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Info),
            1 => Some(Self::Notice),
            2 => Some(Self::Warning),
            3 => Some(Self::Critical),
            4 => Some(Self::Emergency),
            _ => None,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "info" | "i" => Some(Self::Info),
            "notice" | "note" | "n" => Some(Self::Notice),
            "warning" | "warn" | "w" => Some(Self::Warning),
            "critical" | "crit" | "c" => Some(Self::Critical),
            "emergency" | "emerg" | "e" => Some(Self::Emergency),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WirePacket {
    pub id: u32,
    pub from_node: String,
    #[serde(default)]
    pub from_id: String,
    #[serde(default)]
    pub to_node: Option<String>,
    pub channel: WireChannel,
    pub priority: WirePriority,
    #[serde(default = "default_hop_limit")]
    pub hop_limit: u8,
    #[serde(default)]
    pub want_ack: bool,
    #[serde(default)]
    pub lora_eligible: bool,
    pub ts_epoch_s: u64,
    #[serde(default)]
    pub code: String,
    pub body: String,
    #[serde(default)]
    pub lora_relayed: bool,
    #[serde(default)]
    pub acked: bool,
    #[serde(default)]
    pub wire_bytes: usize,
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes without splitting a scalar value.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// Standard IEEE 802.3 CRC-32 (`0xEDB88320`, reflected).
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Encodes a `WirePacket` into the compact `<= 195 B` binary wire representation.
pub fn encode_wire_packet(pkt: &WirePacket) -> Vec<u8> {
    let node_s = truncate_utf8(pkt.from_node.trim(), MAX_WIRE_NODE_BYTES);
    let code_s = truncate_utf8(pkt.code.trim(), MAX_WIRE_CODE_BYTES);
    let body_s = truncate_utf8(pkt.body.trim(), MAX_WIRE_BODY_BYTES);

    let mut flags = 0u8;
    if pkt.want_ack {
        flags |= FLAG_WANT_ACK;
    }
    if pkt.lora_eligible {
        flags |= FLAG_LORA_ELIGIBLE;
    }
    if pkt.lora_relayed {
        flags |= FLAG_LORA_RELAYED;
    }

    let total = HEADER_LEN + LENGTHS_LEN + node_s.len() + code_s.len() + body_s.len() + CRC_LEN;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&WIRE_MAGIC);
    out.push(WIRE_VERSION);
    out.push(pkt.channel as u8);
    out.push(pkt.priority as u8);
    out.push(pkt.hop_limit.min(7));
    out.push(flags);
    out.push(0u8); // reserved
    out.extend_from_slice(&pkt.id.to_le_bytes());
    out.extend_from_slice(&(pkt.ts_epoch_s as u32).to_le_bytes());
    out.push(node_s.len() as u8);
    out.push(code_s.len() as u8);
    out.push(body_s.len() as u8);
    out.extend_from_slice(node_s.as_bytes());
    out.extend_from_slice(code_s.as_bytes());
    out.extend_from_slice(body_s.as_bytes());
    let crc = crc32_ieee(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

/// Decodes and CRC-32-verifies a binary `WirePacket` frame.
pub fn decode_wire_packet(bytes: &[u8]) -> Result<WirePacket, String> {
    if bytes.len() < HEADER_LEN + LENGTHS_LEN + CRC_LEN || bytes.len() > MAX_WIRE_PACKET_BYTES {
        return Err(format!("invalid wire packet length {}", bytes.len()));
    }
    if bytes[0..2] != WIRE_MAGIC {
        return Err("invalid wire packet magic".into());
    }
    if bytes[2] != WIRE_VERSION {
        return Err(format!("unsupported wire packet version {}", bytes[2]));
    }
    let crc_off = bytes.len() - CRC_LEN;
    let expected_crc = crc32_ieee(&bytes[..crc_off]);
    let actual_crc = u32::from_le_bytes([
        bytes[crc_off],
        bytes[crc_off + 1],
        bytes[crc_off + 2],
        bytes[crc_off + 3],
    ]);
    if expected_crc != actual_crc {
        return Err("wire packet CRC-32 mismatch".into());
    }
    let channel = WireChannel::from_u8(bytes[3])
        .ok_or_else(|| format!("unknown wire channel {}", bytes[3]))?;
    let priority = WirePriority::from_u8(bytes[4])
        .ok_or_else(|| format!("unknown wire priority {}", bytes[4]))?;
    let hop_limit = bytes[5].min(7);
    let flags = bytes[6];
    let id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let ts_epoch_s = u64::from(u32::from_le_bytes([
        bytes[12], bytes[13], bytes[14], bytes[15],
    ]));

    let node_len = bytes[16] as usize;
    let code_len = bytes[17] as usize;
    let body_len = bytes[18] as usize;
    if node_len > MAX_WIRE_NODE_BYTES
        || code_len > MAX_WIRE_CODE_BYTES
        || body_len > MAX_WIRE_BODY_BYTES
    {
        return Err("wire packet field exceeds byte cap".into());
    }
    let expected_len = HEADER_LEN + LENGTHS_LEN + node_len + code_len + body_len + CRC_LEN;
    if bytes.len() != expected_len {
        return Err(format!(
            "wire packet length mismatch: got {}, expected {expected_len}",
            bytes.len()
        ));
    }
    let mut off = HEADER_LEN + LENGTHS_LEN;
    let from_node = std::str::from_utf8(&bytes[off..off + node_len])
        .map_err(|e| format!("invalid UTF-8 from_node: {e}"))?
        .to_string();
    off += node_len;
    let code = std::str::from_utf8(&bytes[off..off + code_len])
        .map_err(|e| format!("invalid UTF-8 code: {e}"))?
        .to_string();
    off += code_len;
    let body = std::str::from_utf8(&bytes[off..off + body_len])
        .map_err(|e| format!("invalid UTF-8 body: {e}"))?
        .to_string();

    Ok(WirePacket {
        id,
        from_node,
        from_id: String::new(),
        to_node: None,
        channel,
        priority,
        hop_limit,
        want_ack: (flags & FLAG_WANT_ACK) != 0,
        lora_eligible: (flags & FLAG_LORA_ELIGIBLE) != 0,
        ts_epoch_s,
        code,
        body,
        lora_relayed: (flags & FLAG_LORA_RELAYED) != 0,
        acked: false,
        wire_bytes: bytes.len(),
    })
}

/// Formats a compact, human-readable Meshtastic emergency text message (`<= 200 B` UTF-8).
pub fn format_lora_emergency_text(pkt: &WirePacket) -> String {
    let node = truncate_utf8(pkt.from_node.trim(), MAX_WIRE_NODE_BYTES);
    let code = truncate_utf8(pkt.code.trim(), MAX_WIRE_CODE_BYTES);
    let raw = if code.is_empty() {
        format!("[{}][{}] {}", pkt.priority.short_tag(), node, pkt.body.trim())
    } else {
        format!(
            "[{}][{}] {}: {}",
            pkt.priority.short_tag(),
            node,
            code,
            pkt.body.trim()
        )
    };
    truncate_utf8(&raw, MAX_LORA_TEXT_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_packet_round_trips_within_single_lora_frame_budget() {
        let pkt = WirePacket {
            id: 0x4857_1234,
            from_node: "hrpc-rpi".into(),
            from_id: "node-rpi".into(),
            to_node: None,
            channel: WireChannel::Power,
            priority: WirePriority::Emergency,
            hop_limit: 3,
            want_ack: true,
            lora_eligible: true,
            ts_epoch_s: 1_798_700_000,
            code: "GRID_LOSS".into(),
            body: "Bluetti grid lost - 67% SoC, 22W DC".into(),
            lora_relayed: false,
            acked: false,
            wire_bytes: 0,
        };
        let encoded = encode_wire_packet(&pkt);
        assert!(encoded.len() <= MAX_WIRE_PACKET_BYTES);
        assert!(encoded.len() <= 199);

        let decoded = decode_wire_packet(&encoded).unwrap();
        assert_eq!(decoded.id, pkt.id);
        assert_eq!(decoded.from_node, "hrpc-rpi");
        assert_eq!(decoded.channel, WireChannel::Power);
        assert_eq!(decoded.priority, WirePriority::Emergency);
        assert_eq!(decoded.hop_limit, 3);
        assert!(decoded.want_ack);
        assert!(decoded.lora_eligible);
        assert!(!decoded.lora_relayed);
        assert_eq!(decoded.ts_epoch_s, pkt.ts_epoch_s);
        assert_eq!(decoded.code, "GRID_LOSS");
        assert_eq!(decoded.body, pkt.body);
        assert_eq!(decoded.wire_bytes, encoded.len());
    }

    #[test]
    fn wire_packet_rejects_crc_tamper() {
        let pkt = WirePacket {
            id: 7,
            from_node: "x3d".into(),
            from_id: String::new(),
            to_node: None,
            channel: WireChannel::Alert,
            priority: WirePriority::Warning,
            hop_limit: 2,
            want_ack: false,
            lora_eligible: false,
            ts_epoch_s: 1_700_000_000,
            code: "MOD_ERR".into(),
            body: "ai degraded".into(),
            lora_relayed: false,
            acked: false,
            wire_bytes: 0,
        };
        let mut encoded = encode_wire_packet(&pkt);
        encoded[20] ^= 0x55;
        assert!(decode_wire_packet(&encoded).unwrap_err().contains("CRC-32"));
    }

    #[test]
    fn utf8_truncation_and_max_packet_cap_are_safe() {
        let emoji_body = "🔥".repeat(80); // 320 bytes of multi-byte UTF-8
        let pkt = WirePacket {
            id: 99,
            from_node: "Jasper’s Mac mini super long name".into(),
            from_id: "mac".into(),
            to_node: None,
            channel: WireChannel::Operator,
            priority: WirePriority::Emergency,
            hop_limit: 3,
            want_ack: true,
            lora_eligible: true,
            ts_epoch_s: 1_798_701_000,
            code: "SUPER_LONG_EVENT_CODE_123456".into(),
            body: emoji_body,
            lora_relayed: true,
            acked: false,
            wire_bytes: 0,
        };
        let encoded = encode_wire_packet(&pkt);
        assert_eq!(encoded.len(), MAX_WIRE_PACKET_BYTES);
        let decoded = decode_wire_packet(&encoded).unwrap();
        assert!(decoded.from_node.len() <= MAX_WIRE_NODE_BYTES);
        assert!(decoded.code.len() <= MAX_WIRE_CODE_BYTES);
        assert!(decoded.body.len() <= MAX_WIRE_BODY_BYTES);
        assert!(decoded.lora_relayed);

        let txt = format_lora_emergency_text(&pkt);
        assert!(txt.len() <= MAX_LORA_TEXT_BYTES);
        assert!(txt.starts_with("[EMERG]["));
    }
}
