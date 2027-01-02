//! Pure, zero-IO protocol types shared across `hrpc-edge`, `hrpcd`, `hrpc-tray`, `hrpcctl`, and peers.

pub mod surface_sync;
pub mod wire;

pub use surface_sync::{
    SurfaceSyncFrame, SURFACE_SYNC_FLAG_ACTIVE, SURFACE_SYNC_FLAG_FIRE, SURFACE_SYNC_FLAG_FLASH,
    SURFACE_SYNC_FRAME_BYTES, SURFACE_SYNC_MAGIC, SURFACE_SYNC_MULTICAST_IPV4, SURFACE_SYNC_PORT,
};
pub use wire::{
    decode_wire_packet, encode_wire_packet, format_lora_emergency_text, truncate_utf8,
    WireChannel, WirePacket, WirePriority, MAX_LORA_TEXT_BYTES, MAX_WIRE_BODY_BYTES,
    MAX_WIRE_CODE_BYTES, MAX_WIRE_NODE_BYTES, MAX_WIRE_PACKET_BYTES, WIRE_MAGIC, WIRE_VERSION,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_EDGE_PORT: u16 = 7472;
pub const DEFAULT_SLOT_A_PORT: u16 = 7473;
pub const DEFAULT_SLOT_B_PORT: u16 = 7474;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlotId {
    A,
    B,
}

impl SlotId {
    pub fn other(self) -> Self {
        match self {
            SlotId::A => SlotId::B,
            SlotId::B => SlotId::A,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SlotId::A => "a",
            SlotId::B => "b",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "a" => Some(SlotId::A),
            "b" => Some(SlotId::B),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlotRole {
    Active,
    Standby,
}

impl SlotRole {
    pub fn as_str(self) -> &'static str {
        match self {
            SlotRole::Active => "active",
            SlotRole::Standby => "standby",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Some(SlotRole::Active),
            "standby" => Some(SlotRole::Standby),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModuleState {
    Active,
    Standby,
    Stopped,
    Degraded,
}

impl ModuleState {
    pub fn as_str(self) -> &'static str {
        match self {
            ModuleState::Active => "active",
            ModuleState::Standby => "standby",
            ModuleState::Stopped => "stopped",
            ModuleState::Degraded => "degraded",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleDescriptor {
    pub id: String,
    pub name: String,
    pub category: String,
    pub version: String,
    pub description: String,
    #[serde(default)]
    pub exclusive_hardware: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleStatus {
    pub id: String,
    pub name: String,
    pub category: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
    pub state: ModuleState,
    pub exclusive_hardware: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HardwareSummary {
    #[serde(default)]
    pub cpu: String,
    #[serde(default)]
    pub board: String,
    #[serde(default)]
    pub bios: String,
    #[serde(default)]
    pub gpus: Vec<String>,
    #[serde(default)]
    pub is_admin: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeUpdateSummary {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub git_sha: String,
    #[serde(default)]
    pub binary_hash: String,
    #[serde(default)]
    pub build_target: String,
    #[serde(default)]
    pub repo_head_sha: Option<String>,
    #[serde(default)]
    pub remote_sha: Option<String>,
    #[serde(default)]
    pub remote_tag: Option<String>,
    #[serde(default)]
    pub commits_behind: Option<u32>,
    #[serde(default)]
    pub dirty_tree: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub verified_sha: Option<String>,
    #[serde(default)]
    pub verified_since_epoch_s: Option<u64>,
    #[serde(default)]
    pub quarantined_shas: Vec<String>,
    #[serde(default)]
    pub blocked_reasons: Vec<String>,
    #[serde(default)]
    pub last_checked_epoch_s: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeManifest {
    pub protocol_version: u32,
    pub node_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub slot: SlotId,
    pub role: SlotRole,
    pub daemon_version: String,
    pub pid: u32,
    pub rss_bytes: u64,
    pub uptime_secs: u64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub hardware: HardwareSummary,
    #[serde(default)]
    pub modules: Vec<ModuleStatus>,
    #[serde(default)]
    pub update: Option<NodeUpdateSummary>,
    #[serde(default)]
    pub fleet_address: Option<String>,
    #[serde(default)]
    pub fleet_dns_name: Option<String>,
    #[serde(default)]
    pub serve_routes: BTreeMap<u16, String>,
    #[serde(default)]
    pub workload_quiesced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_priority: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    #[serde(default = "default_target")]
    pub target: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

fn default_target() -> String {
    "local".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub ok: bool,
    #[serde(default)]
    pub handled_by: Option<String>,
    #[serde(default)]
    pub result: Value,
    #[serde(default)]
    pub error: Option<String>,
}

impl RpcResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            handled_by: None,
            result,
            error: None,
        }
    }

    pub fn ok_from(node: impl Into<String>, result: Value) -> Self {
        Self {
            ok: true,
            handled_by: Some(node.into()),
            result,
            error: None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            handled_by: None,
            result: Value::Null,
            error: Some(msg.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub name: String,
    pub address: String,
    pub os: String,
    pub online: bool,
    pub source: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub rtt_ms: Option<u64>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub modules: Vec<ModuleStatus>,
    #[serde(default)]
    pub update: Option<NodeUpdateSummary>,
    #[serde(default)]
    pub last_seen_epoch_s: Option<u64>,
    #[serde(default)]
    pub dns_name: Option<String>,
    #[serde(default)]
    pub serve_routes: BTreeMap<u16, String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_priority: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotRuntimeInfo {
    pub slot: SlotId,
    pub role: SlotRole,
    pub port: u16,
    pub pid: Option<u32>,
    pub running: bool,
    pub healthy: bool,
    pub rss_bytes: u64,
    pub binary_path: String,
    pub binary_hash: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeStatus {
    pub protocol_version: u32,
    pub edge_version: String,
    pub edge_pid: u32,
    pub edge_rss_bytes: u64,
    pub total_rss_bytes: u64,
    pub listen_addr: String,
    pub active_slot: SlotId,
    pub standby_mode: String,
    pub uptime_secs: u64,
    pub slots: Vec<SlotRuntimeInfo>,
    #[serde(default)]
    pub last_deploy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployRequest {
    pub binary_path: String,
    #[serde(default = "default_true")]
    pub sync_both: bool,
    #[serde(default)]
    pub deploy_sha: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployResponse {
    pub ok: bool,
    pub active_slot: SlotId,
    pub synced_both: bool,
    pub deployed_hash: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleToggleRequest {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_round_trip() {
        assert_eq!(SlotId::A.other(), SlotId::B);
        assert_eq!(SlotId::B.other(), SlotId::A);
        assert_eq!(SlotId::parse("A"), Some(SlotId::A));
        assert_eq!(SlotId::parse("b"), Some(SlotId::B));
        assert_eq!(SlotId::parse("x"), None);
    }

    #[test]
    fn rpc_frame_json_round_trip() {
        let req = RpcRequest {
            target: "capability:wall_estimate".into(),
            method: "power.status".into(),
            params: serde_json::json!({ "verbose": true }),
        };
        let s = serde_json::to_string(&req).unwrap();
        let back: RpcRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(back.target, req.target);
        assert_eq!(back.method, req.method);
        assert_eq!(back.params["verbose"], true);
    }

    #[test]
    fn edge_status_serde() {
        let st = EdgeStatus {
            protocol_version: PROTOCOL_VERSION,
            edge_version: "0.1.0".into(),
            edge_pid: 123,
            edge_rss_bytes: 4_000_000,
            total_rss_bytes: 20_000_000,
            listen_addr: "0.0.0.0:7472".into(),
            active_slot: SlotId::A,
            standby_mode: "warm".into(),
            uptime_secs: 42,
            slots: vec![],
            last_deploy: None,
        };
        let json = serde_json::to_string(&st).unwrap();
        let back: EdgeStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(back.active_slot, SlotId::A);
        assert_eq!(back.total_rss_bytes, 20_000_000);
    }

    #[test]
    fn peer_info_aliases_default() {
        let legacy = r#"{
            "name": "jaspers-pc",
            "address": "100.89.33.22",
            "os": "windows",
            "online": true,
            "source": "tailscale"
        }"#;
        let peer: PeerInfo = serde_json::from_str(legacy).unwrap();
        assert!(peer.aliases.is_empty());
        assert!(peer.modules.is_empty());
        assert!(peer.update.is_none());
        assert_eq!(peer.name, "jaspers-pc");
    }

    #[test]
    fn update_summary_backwards_compat_and_round_trip() {
        let legacy_manifest = r#"{
            "protocol_version": 1,
            "node_id": "hrpc_1234567890",
            "hostname": "old-node",
            "os": "linux",
            "arch": "x86_64",
            "slot": "a",
            "role": "active",
            "daemon_version": "0.1.0",
            "pid": 100,
            "rss_bytes": 1024,
            "uptime_secs": 5
        }"#;
        let m: NodeManifest = serde_json::from_str(legacy_manifest).unwrap();
        assert!(m.update.is_none());

        let summary = NodeUpdateSummary {
            mode: "quorum_auto".into(),
            git_sha: "abc1234".into(),
            binary_hash: "deadbeef0123".into(),
            build_target: "x86_64-pc-windows-msvc".into(),
            repo_head_sha: Some("abc1234".into()),
            remote_sha: Some("def5678".into()),
            remote_tag: Some("v0.2.0".into()),
            commits_behind: Some(2),
            dirty_tree: false,
            state: "waiting_quorum".into(),
            verified_sha: Some("abc1234".into()),
            verified_since_epoch_s: Some(1_700_000_000),
            quarantined_shas: vec!["bad0001".into()],
            blocked_reasons: vec!["on_battery".into()],
            last_checked_epoch_s: Some(1_700_000_100),
            last_error: None,
        };
        let raw = serde_json::to_string(&summary).unwrap();
        let back: NodeUpdateSummary = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, summary);
    }
}
