//! Bluetti Elite 300 dual-transport provider (pure-Rust Modbus TCP + optional BLE bridge)
//! and deterministic mock simulator for testing/off-grid policy dry runs.

use crate::modbus::{
    decode_bluetti_registers, epoch_now, modbus_tcp_read_holding, modbus_tcp_write_single,
};
use crate::types::{
    ChargeMode, EnergyConfig, EnergySnapshot, EnergyStorageProvider, EnergyTransportKind,
    OutputRail, BLUETTI_ELITE_300_CAPACITY_WH,
};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct MockEnergyState {
    pub soc_pct: f32,
    pub capacity_wh: f32,
    pub ac_input_w: f32,
    pub pv_input_w: f32,
    pub ac_output_w: f32,
    pub dc_output_w: f32,
    pub grid_present: Option<bool>,
    pub ac_rail_on: bool,
    pub dc_rail_on: bool,
    pub charge_mode: ChargeMode,
}

impl Default for MockEnergyState {
    fn default() -> Self {
        Self {
            soc_pct: 92.0,
            capacity_wh: BLUETTI_ELITE_300_CAPACITY_WH,
            ac_input_w: 180.0,
            pv_input_w: 120.0,
            ac_output_w: 145.0,
            dc_output_w: 24.0,
            grid_present: Some(true),
            ac_rail_on: true,
            dc_rail_on: true,
            charge_mode: ChargeMode::Standard,
        }
    }
}

pub struct MockEnergyProvider {
    state: Arc<Mutex<MockEnergyState>>,
}

impl MockEnergyProvider {
    pub fn new(state: Arc<Mutex<MockEnergyState>>) -> Self {
        Self { state }
    }

    pub fn shared_default() -> (Self, Arc<Mutex<MockEnergyState>>) {
        let s = Arc::new(Mutex::new(MockEnergyState::default()));
        (Self::new(Arc::clone(&s)), s)
    }
}

impl EnergyStorageProvider for MockEnergyProvider {
    fn provider_id(&self) -> &'static str {
        "bluetti_elite_300_mock"
    }

    fn transport_kind(&self) -> EnergyTransportKind {
        EnergyTransportKind::Mock
    }

    fn poll(&self) -> Result<EnergySnapshot, String> {
        let st = self.state.lock().clone();
        let cap = st.capacity_wh.max(1.0);
        let soc = st.soc_pct.clamp(0.0, 100.0);
        let remaining_wh = (cap * soc / 100.0).clamp(0.0, cap);
        let ac_out = if st.ac_rail_on { st.ac_output_w } else { 0.0 };
        let dc_out = if st.dc_rail_on { st.dc_output_w } else { 0.0 };
        let net = (st.ac_input_w + st.pv_input_w) - (ac_out + dc_out);
        let grid_present = st.grid_present.unwrap_or(st.ac_input_w >= 5.0);
        let ups_on_battery = !grid_present && (ac_out > 0.5 || dc_out > 0.5);
        let eta_minutes = if net < -5.0 {
            Some(((remaining_wh / (-net)) * 60.0).round() as u32)
        } else if net > 5.0 && remaining_wh < cap {
            Some((((cap - remaining_wh) / net) * 60.0).round() as u32)
        } else {
            None
        };

        Ok(EnergySnapshot {
            soc_pct: soc,
            capacity_wh: cap,
            remaining_wh,
            grid_present,
            ups_on_battery,
            ac_input_w: st.ac_input_w,
            pv_input_w: st.pv_input_w,
            pv_voltage_v: if st.pv_input_w > 0.5 { Some(36.4) } else { Some(0.0) },
            pv_current_a: if st.pv_input_w > 0.5 {
                Some(st.pv_input_w / 36.4)
            } else {
                Some(0.0)
            },
            ac_output_w: ac_out,
            dc_output_w: dc_out,
            net_power_w: net,
            eta_minutes,
            ac_rail_on: st.ac_rail_on,
            dc_rail_on: st.dc_rail_on,
            device_model: "Bluetti Elite 300 (Mock)".to_string(),
            source_transport: "mock".to_string(),
            protocol: "mock".to_string(),
            sampled_epoch_s: epoch_now(),
        })
    }

    fn set_output_enabled(&self, rail: OutputRail, on: bool) -> Result<(), String> {
        let mut st = self.state.lock();
        match rail {
            OutputRail::Ac => st.ac_rail_on = on,
            OutputRail::Dc12v => st.dc_rail_on = on,
            OutputRail::Usb => {}
        }
        Ok(())
    }

    fn set_charge_mode(&self, mode: ChargeMode) -> Result<(), String> {
        self.state.lock().charge_mode = mode;
        Ok(())
    }

    fn probe_registers(&self, start: u16, count: u16) -> Result<BTreeMap<u16, u16>, String> {
        let st = self.state.lock();
        let mut out = BTreeMap::new();
        for i in 0..count.clamp(1, 64) {
            let addr = start.wrapping_add(i);
            let val = match addr {
                102 => st.soc_pct.round() as u16,
                140 => st.dc_output_w.round() as u16,
                142 => st.ac_output_w.round() as u16,
                144 => st.pv_input_w.round() as u16,
                146 => st.ac_input_w.round() as u16,
                150 => u16::from(st.ac_rail_on),
                152 => u16::from(st.dc_rail_on),
                1314 => if st.grid_present.unwrap_or(st.ac_input_w >= 5.0) {
                    1200
                } else {
                    0
                },
                2011 => u16::from(st.ac_rail_on),
                2012 => u16::from(st.dc_rail_on),
                _ => 0,
            };
            out.insert(addr, val);
        }
        Ok(out)
    }
}

pub struct BluettiElite300Provider {
    cfg: EnergyConfig,
}

impl BluettiElite300Provider {
    pub fn new(cfg: EnergyConfig) -> Self {
        Self { cfg }
    }

    fn poll_modbus(&self) -> Result<EnergySnapshot, String> {
        let host = self.cfg.host.trim();
        if host.is_empty() {
            return Err("modbus_tcp host not configured".into());
        }
        let map = self.cfg.register_map();
        let mut regs = modbus_tcp_read_holding(
            host,
            self.cfg.port,
            self.cfg.unit_id,
            map.block_start,
            map.block_count,
        )?;
        let block_end = map.block_start.saturating_add(map.block_count);
        let in_block = |r: u16| r >= map.block_start && r < block_end;

        // Best-effort reads for EL300 auxiliary registers outside the primary home block.
        if let Some(r) = map.reg_ac_input_voltage_dv
            && !in_block(r)
            && let Ok(extra) = modbus_tcp_read_holding(host, self.cfg.port, self.cfg.unit_id, r, 1)
        {
            regs.extend(extra);
        }
        match (map.reg_ac_status, map.reg_dc_status) {
            (Some(a), Some(b)) if !in_block(a) && !in_block(b) && b == a.saturating_add(1) => {
                if let Ok(extra) =
                    modbus_tcp_read_holding(host, self.cfg.port, self.cfg.unit_id, a, 2)
                {
                    regs.extend(extra);
                }
            }
            (ac, dc) => {
                for r in [ac, dc].into_iter().flatten() {
                    if !in_block(r)
                        && let Ok(extra) =
                            modbus_tcp_read_holding(host, self.cfg.port, self.cfg.unit_id, r, 1)
                    {
                        regs.extend(extra);
                    }
                }
            }
        }
        decode_bluetti_registers(
            &regs,
            &map,
            self.cfg.capacity_wh,
            "modbus_tcp",
            &self.cfg.protocol,
            "Bluetti Elite 300",
        )
    }

    /// Invokes an optional external BLE bridge helper (`ble_helper_cmd`) that prints either
    /// a normalized `EnergySnapshot` JSON object or a `{ "registers": { "102": 84, ... } }` map.
    /// Keeps `hrpcd` pure-Rust with zero BlueZ/D-Bus/OpenSSL linkage on `aarch64-unknown-linux-musl`.
    fn poll_ble_bridge(&self) -> Result<EnergySnapshot, String> {
        let cmd_raw = self.cfg.ble_helper_cmd.trim();
        if cmd_raw.is_empty() {
            return Err(if self.cfg.ble_address.trim().is_empty() {
                "ble_address / ble_helper_cmd not configured".into()
            } else {
                "ble_helper_cmd not configured for off-grid BLE GATT bridge".into()
            });
        }
        let mut parts = cmd_raw.split_whitespace();
        let bin = parts
            .next()
            .ok_or_else(|| "empty ble_helper_cmd".to_string())?;
        let mut cmd = Command::new(bin);
        for arg in parts {
            cmd.arg(arg);
        }
        if !self.cfg.ble_address.trim().is_empty() {
            cmd.arg("--address").arg(self.cfg.ble_address.trim());
        }
        hrpc_hal::hide_console_command(&mut cmd);
        let out = cmd
            .output()
            .map_err(|e| format!("spawn ble_helper_cmd '{bin}': {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("ble_helper_cmd exited {}: {}", out.status, err.trim()));
        }
        let val: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("invalid JSON from ble_helper_cmd: {e}"))?;

        if val.get("soc_pct").is_some()
            && let Ok(mut snap) = serde_json::from_value::<EnergySnapshot>(val.clone())
        {
            snap.source_transport = "ble_bridge".to_string();
            snap.sampled_epoch_s = epoch_now();
            return Ok(snap);
        }
        if let Some(obj) = val.get("registers").and_then(|v| v.as_object()) {
            let mut regs = BTreeMap::new();
            for (k, v) in obj {
                if let (Ok(addr), Some(num)) = (k.parse::<u16>(), v.as_u64()) {
                    regs.insert(addr, num as u16);
                }
            }
            return decode_bluetti_registers(
                &regs,
                &self.cfg.register_map(),
                self.cfg.capacity_wh,
                "ble_bridge",
                &self.cfg.protocol,
                "Bluetti Elite 300",
            );
        }
        Err("ble_helper_cmd JSON missing 'soc_pct' or 'registers'".into())
    }
}

impl EnergyStorageProvider for BluettiElite300Provider {
    fn provider_id(&self) -> &'static str {
        "bluetti_elite_300"
    }

    fn transport_kind(&self) -> EnergyTransportKind {
        match self.cfg.transport.trim().to_ascii_lowercase().as_str() {
            "ble" | "ble_gatt" | "ble_bridge" => EnergyTransportKind::BleBridge,
            "serial" | "rtu" => EnergyTransportKind::SerialRtu,
            _ => EnergyTransportKind::ModbusTcp,
        }
    }

    fn poll(&self) -> Result<EnergySnapshot, String> {
        match self.cfg.transport.trim().to_ascii_lowercase().as_str() {
            "ble" | "ble_gatt" | "ble_bridge" => self.poll_ble_bridge(),
            "modbus_tcp" | "modbus" | "tcp" => self.poll_modbus(),
            _ => {
                // "auto": prefer zero-cloud Modbus TCP over LAN, fall back seamlessly to BLE bridge.
                match self.poll_modbus() {
                    Ok(snap) => Ok(snap),
                    Err(tcp_err) => match self.poll_ble_bridge() {
                        Ok(snap) => Ok(snap),
                        Err(ble_err) => Err(format!("modbus_tcp: {tcp_err}; ble_bridge: {ble_err}")),
                    },
                }
            }
        }
    }

    fn set_output_enabled(&self, rail: OutputRail, on: bool) -> Result<(), String> {
        let host = self.cfg.host.trim();
        if host.is_empty() {
            return Err("output switching requires a configured modbus_tcp host".into());
        }
        let map = self.cfg.register_map();
        let reg = match rail {
            OutputRail::Ac => map.reg_ctrl_ac,
            OutputRail::Dc12v => map.reg_ctrl_dc,
            OutputRail::Usb => return Err("USB rail switching not mapped for Bluetti V2".into()),
        };
        modbus_tcp_write_single(host, self.cfg.port, self.cfg.unit_id, reg, u16::from(on))
    }

    fn set_charge_mode(&self, mode: ChargeMode) -> Result<(), String> {
        let host = self.cfg.host.trim();
        if host.is_empty() {
            return Err("charge mode write requires a configured modbus_tcp host".into());
        }
        let map = self.cfg.register_map();
        modbus_tcp_write_single(
            host,
            self.cfg.port,
            self.cfg.unit_id,
            map.reg_ctrl_charge_mode,
            mode.modbus_value(),
        )
    }

    fn probe_registers(&self, start: u16, count: u16) -> Result<BTreeMap<u16, u16>, String> {
        let host = self.cfg.host.trim();
        if host.is_empty() {
            return Err("probe_registers requires a configured modbus_tcp host".into());
        }
        modbus_tcp_read_holding(
            host,
            self.cfg.port,
            self.cfg.unit_id,
            start,
            count.clamp(1, 64),
        )
    }
}
