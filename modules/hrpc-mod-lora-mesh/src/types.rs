//! Types and configuration for `hrpc-mod-lora-mesh`.

use hrpc_core::HrpcConfig;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoraMeshConfig {
    pub provider: String,
    pub protocol: String,
    pub transport: String,
    pub endpoint: String,
    pub channel_index: u32,
    pub micro_rpc_enabled: bool,
    pub micro_rpc_psk_hex: String,
    pub beacon_interval_secs: u64,
    pub max_channel_util_pct: f32,
    /// Safety interlock: must be explicitly `true` only after verifying an SMA antenna is attached.
    pub antenna_confirmed: bool,
    pub oled_status_mirror: bool,
}

impl Default for LoraMeshConfig {
    fn default() -> Self {
        Self {
            provider: "bq_station_g3".to_string(),
            protocol: "meshtastic".to_string(),
            transport: "serial".to_string(),
            endpoint: "auto".to_string(),
            channel_index: 0,
            micro_rpc_enabled: false,
            micro_rpc_psk_hex: String::new(),
            beacon_interval_secs: 900,
            max_channel_util_pct: 25.0,
            antenna_confirmed: false,
            oled_status_mirror: false,
        }
    }
}

impl LoraMeshConfig {
    pub fn from_hrpc_config(cfg: &HrpcConfig) -> Self {
        let mut out = Self::default();
        if let Some(v) = cfg.module_str("lora_mesh", "provider") {
            let t = v.trim();
            if !t.is_empty() {
                out.provider = t.to_string();
            }
        }
        if let Some(v) = cfg.module_str("lora_mesh", "protocol") {
            let t = v.trim();
            if !t.is_empty() {
                out.protocol = t.to_string();
            }
        }
        if let Some(v) = cfg.module_str("lora_mesh", "transport") {
            let t = v.trim();
            if !t.is_empty() {
                out.transport = t.to_ascii_lowercase();
            }
        }
        if let Some(v) = cfg.module_str("lora_mesh", "endpoint") {
            let t = v.trim();
            if !t.is_empty() {
                out.endpoint = t.to_string();
            } else if out.transport == "local_daemon" {
                out.endpoint = "127.0.0.1:4403".to_string();
            }
        } else if out.transport == "local_daemon" {
            out.endpoint = "127.0.0.1:4403".to_string();
        }
        if let Some(v) = cfg.module_u64("lora_mesh", "channel_index") {
            out.channel_index = (v as u32).min(7);
        }
        if let Some(v) = cfg.module_bool("lora_mesh", "micro_rpc_enabled") {
            out.micro_rpc_enabled = v;
        }
        if let Some(v) = cfg.module_str("lora_mesh", "micro_rpc_psk_hex") {
            out.micro_rpc_psk_hex = v.trim().to_string();
        }
        if let Some(v) = cfg.module_u64("lora_mesh", "beacon_interval_secs") {
            out.beacon_interval_secs = v.max(60);
        }
        if let Some(v) = cfg.module_f64("lora_mesh", "max_channel_util_pct") {
            out.max_channel_util_pct = (v as f32).clamp(1.0, 95.0);
        }
        if let Some(v) = cfg.module_bool("lora_mesh", "antenna_confirmed") {
            out.antenna_confirmed = v;
        }
        if let Some(v) = cfg.module_bool("lora_mesh", "oled_status_mirror") {
            out.oled_status_mirror = v;
        }
        out
    }

    pub fn psk_key_32(&self) -> Option<[u8; 32]> {
        let clean: String = self
            .micro_rpc_psk_hex
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if clean.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        for i in 0..32 {
            let b = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16).ok()?;
            out[i] = b;
        }
        Some(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MeshPosition {
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub altitude_m: Option<i32>,
    pub sats_in_view: Option<u32>,
    pub time: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MeshDeviceMetrics {
    pub battery_level: Option<u32>,
    pub voltage: Option<f32>,
    pub channel_utilization: Option<f32>,
    pub air_util_tx: Option<f32>,
    pub uptime_secs: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MeshEnvMetrics {
    pub temperature_c: Option<f32>,
    pub relative_humidity: Option<f32>,
    pub barometric_pressure_hpa: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MeshNodeInfo {
    pub num: u32,
    pub id_hex: String,
    pub long_name: String,
    pub short_name: String,
    pub hw_model: u32,
    pub snr: Option<f32>,
    pub rssi: Option<i32>,
    pub hops_away: Option<u32>,
    pub via_mqtt: bool,
    pub last_heard: u32,
    pub position: Option<MeshPosition>,
    pub device_metrics: Option<MeshDeviceMetrics>,
    pub env_metrics: Option<MeshEnvMetrics>,
}

impl MeshNodeInfo {
    pub fn format_id(num: u32) -> String {
        format!("!{num:08x}")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshTextMessage {
    pub id: u32,
    pub from_num: u32,
    pub from_id: String,
    pub from_name: String,
    pub to_num: u32,
    pub channel: u32,
    pub text: String,
    pub rx_snr: Option<f32>,
    pub rx_rssi: Option<i32>,
    pub timestamp_epoch_s: i64,
    pub outgoing: bool,
}
