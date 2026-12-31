//! Generic energy storage, Bluetti Elite 300 register map, and config types.

use hrpc_core::HrpcConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const BLUETTI_ELITE_300_CAPACITY_WH: f32 = 3014.4;
pub const BLUETTI_ELITE_300_AC_MAX_W: f32 = 2400.0;
pub const BLUETTI_ELITE_300_PV_MAX_W: f32 = 1200.0;
pub const BLUETTI_ELITE_300_DC12V_MAX_W: f32 = 360.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnergyTransportKind {
    ModbusTcp,
    BleBridge,
    SerialRtu,
    Mock,
}

impl EnergyTransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ModbusTcp => "modbus_tcp",
            Self::BleBridge => "ble_bridge",
            Self::SerialRtu => "serial_rtu",
            Self::Mock => "mock",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRail {
    Ac,
    Dc12v,
    Usb,
}

impl OutputRail {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ac" | "ac_120v" | "inverter" => Some(Self::Ac),
            "dc" | "dc_12v" | "dc12v" | "xt90" => Some(Self::Dc12v),
            "usb" | "usb_c" | "pd" => Some(Self::Usb),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ac => "ac",
            Self::Dc12v => "dc_12v",
            Self::Usb => "usb",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargeMode {
    Silent,
    Standard,
    Turbo,
}

impl ChargeMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "silent" | "quiet" | "eco" => Some(Self::Silent),
            "standard" | "normal" | "balanced" => Some(Self::Standard),
            "turbo" | "fast" | "boost" => Some(Self::Turbo),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::Standard => "standard",
            Self::Turbo => "turbo",
        }
    }

    pub fn modbus_value(self) -> u16 {
        match self {
            Self::Silent => 1,
            Self::Standard => 0,
            Self::Turbo => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnergyTier {
    Tier1GridSurplus,
    Tier2Conserve,
    Tier3Essential,
    Tier4aDcWanLora,
    Tier4bSurvivalBeacon,
}

impl EnergyTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tier1GridSurplus => "tier1_grid_surplus",
            Self::Tier2Conserve => "tier2_conserve",
            Self::Tier3Essential => "tier3_essential",
            Self::Tier4aDcWanLora => "tier4a_dc_wan_lora",
            Self::Tier4bSurvivalBeacon => "tier4b_survival_beacon",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tier1GridSurplus => "T1 Grid / Solar Surplus",
            Self::Tier2Conserve => "T2 Off-Grid Conserve",
            Self::Tier3Essential => "T3 Off-Grid Essential",
            Self::Tier4aDcWanLora => "T4a DC WAN + LoRa",
            Self::Tier4bSurvivalBeacon => "T4b Survival Beacon",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "t1" | "tier1" | "tier1_grid_surplus" | "grid" => Some(Self::Tier1GridSurplus),
            "2" | "t2" | "tier2" | "tier2_conserve" | "conserve" => Some(Self::Tier2Conserve),
            "3" | "t3" | "tier3" | "tier3_essential" | "essential" => Some(Self::Tier3Essential),
            "4a" | "t4a" | "tier4a" | "tier4a_dc_wan_lora" | "wan" => Some(Self::Tier4aDcWanLora),
            "4b" | "t4b" | "tier4b" | "tier4b_survival_beacon" | "survival" => {
                Some(Self::Tier4bSurvivalBeacon)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WanState {
    GridUp,
    OutageFiberActive,
    OutageFiberDead,
}

impl WanState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GridUp => "grid_up",
            Self::OutageFiberActive => "outage_fiber_active",
            Self::OutageFiberDead => "outage_fiber_dead",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GridUp => "Grid Up",
            Self::OutageFiberActive => "Outage (Fiber Active)",
            Self::OutageFiberDead => "Outage (Fiber Dead)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergySnapshot {
    pub soc_pct: f32,
    pub capacity_wh: f32,
    pub remaining_wh: f32,
    pub grid_present: bool,
    pub ups_on_battery: bool,
    pub ac_input_w: f32,
    pub pv_input_w: f32,
    pub pv_voltage_v: Option<f32>,
    pub pv_current_a: Option<f32>,
    pub ac_output_w: f32,
    pub dc_output_w: f32,
    pub net_power_w: f32,
    pub eta_minutes: Option<u32>,
    pub ac_rail_on: bool,
    pub dc_rail_on: bool,
    pub device_model: String,
    pub source_transport: String,
    pub protocol: String,
    pub sampled_epoch_s: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DcBranchTelemetry {
    pub channel_id: String,
    pub on: bool,
    pub voltage_v: f32,
    pub current_a: f32,
    pub watts: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BluettiRegisterMap {
    pub block_start: u16,
    pub block_count: u16,
    pub reg_soc_pct: u16,
    pub reg_dc_output_w: u16,
    pub reg_ac_output_w: u16,
    pub reg_pv_input_w: u16,
    pub reg_ac_input_w: u16,
    pub reg_ac_input_voltage_dv: Option<u16>,
    pub reg_ac_status: Option<u16>,
    pub reg_dc_status: Option<u16>,
    pub reg_pv_voltage_dv: Option<u16>,
    pub reg_pv_current_da: Option<u16>,
    pub reg_ctrl_ac: u16,
    pub reg_ctrl_dc: u16,
    pub reg_ctrl_charge_mode: u16,
}

impl BluettiRegisterMap {
    /// Bluetti Protocol V2 sparse home block (Elite 300 / AC180P / AC200L / Apex 300 family).
    ///
    /// On live `EL300` hardware, registers `150`/`152` report non-zero state enums (`3`/`4`)
    /// even when AC & DC outputs are OFF, whereas `2011`/`2012` accurately track rail switch
    /// state and `1314` (`0.1 V`) detects `grid_present` even at `0 W` AC draw.
    pub fn elite_300_v2() -> Self {
        Self {
            block_start: 100,
            block_count: 54,
            reg_soc_pct: 102,
            reg_dc_output_w: 140,
            reg_ac_output_w: 142,
            reg_pv_input_w: 144,
            reg_ac_input_w: 146,
            reg_ac_input_voltage_dv: Some(1314),
            reg_ac_status: Some(2011),
            reg_dc_status: Some(2012),
            reg_pv_voltage_dv: None,
            reg_pv_current_da: None,
            reg_ctrl_ac: 2011,
            reg_ctrl_dc: 2012,
            reg_ctrl_charge_mode: 2020,
        }
    }

    /// Legacy Bluetti Protocol V1 contiguous block (AC200M / AC300 / EB3A family).
    pub fn v1_legacy() -> Self {
        Self {
            block_start: 36,
            block_count: 14,
            reg_soc_pct: 43,
            reg_dc_output_w: 39,
            reg_ac_output_w: 38,
            reg_pv_input_w: 36,
            reg_ac_input_w: 37,
            reg_ac_input_voltage_dv: None,
            reg_ac_status: Some(48),
            reg_dc_status: Some(49),
            reg_pv_voltage_dv: None,
            reg_pv_current_da: None,
            reg_ctrl_ac: 3007,
            reg_ctrl_dc: 3008,
            reg_ctrl_charge_mode: 3020,
        }
    }

    pub fn for_protocol(protocol: &str) -> Self {
        if protocol.trim().eq_ignore_ascii_case("v1") {
            Self::v1_legacy()
        } else {
            Self::elite_300_v2()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub tier1_min_soc_pct: f32,
    pub tier2_min_soc_pct: f32,
    pub tier3_min_soc_pct: f32,
    pub hysteresis_pct: f32,
    pub dwell_secs: u64,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            tier1_min_soc_pct: 80.0,
            tier2_min_soc_pct: 40.0,
            tier3_min_soc_pct: 15.0,
            hysteresis_pct: 5.0,
            dwell_secs: 120,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WanBackupConfig {
    pub enabled: bool,
    pub rail: String,
    pub channel_id: String,
    pub self_powered_rail: bool,
    pub probe_targets: Vec<String>,
    pub fiber_down_grace_secs: u64,
    pub reprobe_interval_secs: u64,
    pub wan_min_soc_pct: f32,
    pub allow_auto_power_cycle: bool,
    pub allow_auto_shed: bool,
}

impl Default for WanBackupConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            rail: "dc_12v".to_string(),
            channel_id: "wan_bundle".to_string(),
            self_powered_rail: true,
            probe_targets: vec!["1.1.1.1".to_string(), "8.8.8.8".to_string()],
            fiber_down_grace_secs: 180,
            reprobe_interval_secs: 1800,
            wan_min_soc_pct: 10.0,
            allow_auto_power_cycle: false,
            allow_auto_shed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergyConfig {
    pub provider: String,
    pub transport: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub unit_id: u8,
    pub ble_address: String,
    pub ble_helper_cmd: String,
    pub capacity_wh: f32,
    pub poll_interval_secs: u64,
    pub allow_output_switching: bool,
    pub policy_coordinator: bool,
    pub policy: PolicyConfig,
    pub wan_backup: WanBackupConfig,
}

impl Default for EnergyConfig {
    fn default() -> Self {
        Self {
            provider: "bluetti_elite_300".to_string(),
            transport: "auto".to_string(),
            protocol: "v2".to_string(),
            host: String::new(),
            port: 502,
            unit_id: 1,
            ble_address: String::new(),
            ble_helper_cmd: String::new(),
            capacity_wh: BLUETTI_ELITE_300_CAPACITY_WH,
            poll_interval_secs: 10,
            allow_output_switching: false,
            policy_coordinator: false,
            policy: PolicyConfig::default(),
            wan_backup: WanBackupConfig::default(),
        }
    }
}

impl EnergyConfig {
    pub fn from_hrpc_config(cfg: &HrpcConfig) -> Self {
        let mut out = Self::default();
        let Some(tbl) = cfg.module_table("energy") else {
            return out;
        };

        let get_str = |t: &toml::value::Table, k: &str| {
            t.get(k).and_then(|v| v.as_str()).map(|s| s.to_string())
        };
        let get_u64 = |t: &toml::value::Table, k: &str| {
            t.get(k)
                .and_then(|v| v.as_integer())
                .and_then(|n| u64::try_from(n).ok())
        };
        let get_f32 = |t: &toml::value::Table, k: &str| {
            t.get(k)
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
                .map(|f| f as f32)
        };
        let get_bool = |t: &toml::value::Table, k: &str| t.get(k).and_then(|v| v.as_bool());

        if let Some(s) = get_str(tbl, "provider") {
            out.provider = s;
        }
        if let Some(s) = get_str(tbl, "transport") {
            out.transport = s;
        }
        if let Some(s) = get_str(tbl, "protocol") {
            out.protocol = s;
        }
        if let Some(s) = get_str(tbl, "host") {
            out.host = s;
        }
        if let Some(n) = get_u64(tbl, "port") {
            out.port = n.clamp(1, 65535) as u16;
        }
        if let Some(n) = get_u64(tbl, "unit_id") {
            out.unit_id = n.clamp(1, 247) as u8;
        }
        if let Some(s) = get_str(tbl, "ble_address") {
            out.ble_address = s;
        }
        if let Some(s) = get_str(tbl, "ble_helper_cmd") {
            out.ble_helper_cmd = s;
        }
        if let Some(f) = get_f32(tbl, "capacity_wh")
            && f > 10.0
        {
            out.capacity_wh = f;
        }
        if let Some(n) = get_u64(tbl, "poll_interval_secs") {
            out.poll_interval_secs = n.clamp(2, 600);
        }
        if let Some(b) = get_bool(tbl, "allow_output_switching") {
            out.allow_output_switching = b;
        }
        if let Some(b) = get_bool(tbl, "policy_coordinator") {
            out.policy_coordinator = b;
        }

        if let Some(pt) = tbl.get("policy").and_then(|v| v.as_table()) {
            if let Some(f) = get_f32(pt, "tier1_min_soc_pct") {
                out.policy.tier1_min_soc_pct = f.clamp(10.0, 100.0);
            }
            if let Some(f) = get_f32(pt, "tier2_min_soc_pct") {
                out.policy.tier2_min_soc_pct = f.clamp(5.0, 95.0);
            }
            if let Some(f) = get_f32(pt, "tier3_min_soc_pct") {
                out.policy.tier3_min_soc_pct = f.clamp(2.0, 80.0);
            }
            if let Some(f) = get_f32(pt, "hysteresis_pct") {
                out.policy.hysteresis_pct = f.clamp(0.0, 20.0);
            }
            if let Some(n) = get_u64(pt, "dwell_secs") {
                out.policy.dwell_secs = n.clamp(0, 3600);
            }
        }

        if let Some(wt) = tbl.get("wan_backup").and_then(|v| v.as_table()) {
            if let Some(b) = get_bool(wt, "enabled") {
                out.wan_backup.enabled = b;
            }
            if let Some(s) = get_str(wt, "rail") {
                out.wan_backup.rail = s;
            }
            if let Some(s) = get_str(wt, "channel_id") {
                out.wan_backup.channel_id = s;
            }
            if let Some(b) = get_bool(wt, "self_powered_rail") {
                out.wan_backup.self_powered_rail = b;
            }
            if let Some(arr) = wt.get("probe_targets").and_then(|v| v.as_array()) {
                let targets: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !targets.is_empty() {
                    out.wan_backup.probe_targets = targets;
                }
            }
            if let Some(n) = get_u64(wt, "fiber_down_grace_secs") {
                out.wan_backup.fiber_down_grace_secs = n.clamp(10, 3600);
            }
            if let Some(n) = get_u64(wt, "reprobe_interval_secs") {
                out.wan_backup.reprobe_interval_secs = n.clamp(60, 86400);
            }
            if let Some(f) = get_f32(wt, "wan_min_soc_pct") {
                out.wan_backup.wan_min_soc_pct = f.clamp(0.0, 50.0);
            }
            if let Some(b) = get_bool(wt, "allow_auto_power_cycle") {
                out.wan_backup.allow_auto_power_cycle = b;
            }
            if let Some(b) = get_bool(wt, "allow_auto_shed") {
                out.wan_backup.allow_auto_shed = b;
            }
        }

        out
    }

    pub fn register_map(&self) -> BluettiRegisterMap {
        BluettiRegisterMap::for_protocol(&self.protocol)
    }
}

pub trait EnergyStorageProvider: Send + Sync {
    fn provider_id(&self) -> &'static str;
    fn transport_kind(&self) -> EnergyTransportKind;
    fn poll(&self) -> Result<EnergySnapshot, String>;
    fn set_output_enabled(&self, rail: OutputRail, on: bool) -> Result<(), String>;
    fn set_charge_mode(&self, mode: ChargeMode) -> Result<(), String>;
    fn probe_registers(&self, start: u16, count: u16) -> Result<BTreeMap<u16, u16>, String>;
}

#[allow(dead_code)]
pub trait DcLoadRouter: Send + Sync {
    fn read_branch(&self, channel_id: &str) -> Result<DcBranchTelemetry, String>;
    fn set_branch(&self, channel_id: &str, on: bool) -> Result<(), String>;
    fn cycle_branch(&self, channel_id: &str, off_ms: u64) -> Result<(), String>;
}
