//! Signed `< 200 B` HRPC-over-LoRa micro-RPC binary codec using keyed BLAKE3 authentication.

use serde::{Deserialize, Serialize};

pub const MICRO_RPC_MAGIC: [u8; 2] = *b"HR";
pub const MICRO_RPC_VERSION: u8 = 1;
pub const MAX_BODY_BYTES: usize = 160;
pub const MAX_FRAME_BYTES: usize = 199;
const HEADER_LEN: usize = 8; // 2 magic + 1 ver + 1 type + 2 seq + 1 flags + 1 len
const TAG_LEN: usize = 16;
const FLAG_SIGNED: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicroRpcFrameType {
    HealthBeacon = 0x01,
    EnergyAlert = 0x02,
    PolicyCommand = 0x03,
    QueryRequest = 0x04,
    QueryReply = 0x05,
    Ack = 0x06,
}

impl MicroRpcFrameType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0x01 => Some(Self::HealthBeacon),
            0x02 => Some(Self::EnergyAlert),
            0x03 => Some(Self::PolicyCommand),
            0x04 => Some(Self::QueryRequest),
            0x05 => Some(Self::QueryReply),
            0x06 => Some(Self::Ack),
            _ => None,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "health_beacon" | "beacon" => Some(Self::HealthBeacon),
            "energy_alert" | "energy" => Some(Self::EnergyAlert),
            "policy_command" | "policy" => Some(Self::PolicyCommand),
            "query_request" | "query" => Some(Self::QueryRequest),
            "query_reply" | "reply" => Some(Self::QueryReply),
            "ack" => Some(Self::Ack),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicroRpcFrame {
    pub kind: MicroRpcFrameType,
    pub seq: u16,
    pub authenticated: bool,
    pub body: Vec<u8>,
}

fn compute_tag(header_and_body: &[u8], key: &[u8; 32]) -> [u8; TAG_LEN] {
    let hash = blake3::keyed_hash(key, header_and_body);
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&hash.as_bytes()[..TAG_LEN]);
    tag
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn encode_micro_rpc(
    kind: MicroRpcFrameType,
    seq: u16,
    body: &[u8],
    psk_key: Option<&[u8; 32]>,
) -> Result<Vec<u8>, String> {
    if body.len() > MAX_BODY_BYTES {
        return Err(format!(
            "micro-RPC body too large: {} bytes (max {MAX_BODY_BYTES})",
            body.len()
        ));
    }
    if kind == MicroRpcFrameType::PolicyCommand && psk_key.is_none() {
        return Err("PolicyCommand micro-RPC requires a 32-byte micro_rpc_psk_hex".into());
    }
    let flags = if psk_key.is_some() { FLAG_SIGNED } else { 0 };
    let total = HEADER_LEN + body.len() + if psk_key.is_some() { TAG_LEN } else { 0 };
    if total > MAX_FRAME_BYTES {
        return Err(format!("micro-RPC frame exceeds {MAX_FRAME_BYTES} bytes"));
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&MICRO_RPC_MAGIC);
    out.push(MICRO_RPC_VERSION);
    out.push(kind as u8);
    out.extend_from_slice(&seq.to_le_bytes());
    out.push(flags);
    out.push(body.len() as u8);
    out.extend_from_slice(body);
    if let Some(key) = psk_key {
        let tag = compute_tag(&out, key);
        out.extend_from_slice(&tag);
    }
    Ok(out)
}

pub fn decode_micro_rpc(
    bytes: &[u8],
    psk_key: Option<&[u8; 32]>,
) -> Result<MicroRpcFrame, String> {
    if bytes.len() < HEADER_LEN || bytes.len() > MAX_FRAME_BYTES {
        return Err(format!("invalid micro-RPC frame length {}", bytes.len()));
    }
    if bytes[0..2] != MICRO_RPC_MAGIC {
        return Err("invalid micro-RPC magic".into());
    }
    if bytes[2] != MICRO_RPC_VERSION {
        return Err(format!("unsupported micro-RPC version {}", bytes[2]));
    }
    let kind = MicroRpcFrameType::from_u8(bytes[3])
        .ok_or_else(|| format!("unknown micro-RPC frame type 0x{:02x}", bytes[3]))?;
    let seq = u16::from_le_bytes([bytes[4], bytes[5]]);
    let flags = bytes[6];
    let signed = (flags & FLAG_SIGNED) != 0;
    let body_len = bytes[7] as usize;
    if body_len > MAX_BODY_BYTES {
        return Err("micro-RPC body length exceeds limit".into());
    }
    let expected_len = HEADER_LEN + body_len + if signed { TAG_LEN } else { 0 };
    if bytes.len() != expected_len {
        return Err(format!(
            "micro-RPC length mismatch: got {}, expected {expected_len}",
            bytes.len()
        ));
    }
    let mut authenticated = false;
    if signed {
        let key = psk_key.ok_or_else(|| "signed micro-RPC received without local PSK".to_string())?;
        let header_and_body = &bytes[..HEADER_LEN + body_len];
        let tag = &bytes[HEADER_LEN + body_len..];
        let expected_tag = compute_tag(header_and_body, key);
        if !constant_time_eq(tag, &expected_tag) {
            return Err("micro-RPC MAC verification failed".into());
        }
        authenticated = true;
    } else if kind == MicroRpcFrameType::PolicyCommand {
        return Err("rejecting unsigned PolicyCommand micro-RPC frame".into());
    }

    Ok(MicroRpcFrame {
        kind,
        seq,
        authenticated,
        body: bytes[HEADER_LEN..HEADER_LEN + body_len].to_vec(),
    })
}
