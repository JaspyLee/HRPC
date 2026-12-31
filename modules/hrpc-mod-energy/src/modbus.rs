//! Pure-Rust Modbus TCP + RTU CRC-16 codec and Bluetti register decoder.
//! Zero external C/async/TLS dependencies so static `aarch64-unknown-linux-musl` builds stay tiny.

use crate::types::{BluettiRegisterMap, EnergySnapshot};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MODBUS_TIMEOUT: Duration = Duration::from_millis(1500);

pub fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Standard Modbus RTU CRC-16 (polynomial `0xA001`, little-endian on the wire).
pub fn modbus_crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in bytes {
        crc ^= u16::from(b);
        for _ in 0..8 {
            if (crc & 0x0001) != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// Builds a Modbus RTU Read Holding Registers (FC 0x03) frame with CRC-16 trailer.
pub fn build_rtu_read_holding(unit_id: u8, start: u16, count: u16) -> [u8; 8] {
    let mut frame = [0u8; 8];
    frame[0] = unit_id;
    frame[1] = 0x03;
    let s = start.to_be_bytes();
    let c = count.to_be_bytes();
    frame[2] = s[0];
    frame[3] = s[1];
    frame[4] = c[0];
    frame[5] = c[1];
    let crc = modbus_crc16(&frame[..6]).to_le_bytes();
    frame[6] = crc[0];
    frame[7] = crc[1];
    frame
}

pub fn verify_rtu_crc(frame: &[u8]) -> bool {
    if frame.len() < 4 {
        return false;
    }
    let split = frame.len() - 2;
    let expected = modbus_crc16(&frame[..split]).to_le_bytes();
    frame[split] == expected[0] && frame[split + 1] == expected[1]
}

/// Builds a Modbus TCP Read Holding Registers (FC 0x03) ADU.
pub fn build_tcp_read_holding(tx_id: u16, unit_id: u8, start: u16, count: u16) -> [u8; 12] {
    let mut buf = [0u8; 12];
    buf[0..2].copy_from_slice(&tx_id.to_be_bytes());
    buf[2..4].copy_from_slice(&0u16.to_be_bytes()); // protocol ID = 0
    buf[4..6].copy_from_slice(&6u16.to_be_bytes()); // remaining length
    buf[6] = unit_id;
    buf[7] = 0x03;
    buf[8..10].copy_from_slice(&start.to_be_bytes());
    buf[10..12].copy_from_slice(&count.to_be_bytes());
    buf
}

/// Builds a Modbus TCP Write Single Register (FC 0x06) ADU.
pub fn build_tcp_write_single(tx_id: u16, unit_id: u8, addr: u16, value: u16) -> [u8; 12] {
    let mut buf = [0u8; 12];
    buf[0..2].copy_from_slice(&tx_id.to_be_bytes());
    buf[2..4].copy_from_slice(&0u16.to_be_bytes());
    buf[4..6].copy_from_slice(&6u16.to_be_bytes());
    buf[6] = unit_id;
    buf[7] = 0x06;
    buf[8..10].copy_from_slice(&addr.to_be_bytes());
    buf[10..12].copy_from_slice(&value.to_be_bytes());
    buf
}

/// Parses a Modbus TCP Read Holding Registers (FC 0x03) PDU payload into `(addr -> value)`.
pub fn parse_tcp_read_holding_pdu(start: u16, pdu: &[u8]) -> Result<BTreeMap<u16, u16>, String> {
    if pdu.len() < 2 {
        return Err("modbus response PDU too short".into());
    }
    let fc = pdu[0];
    if fc == 0x83 {
        let code = pdu.get(1).copied().unwrap_or(0);
        return Err(format!("modbus exception 0x{code:02X} reading holding regs at {start}"));
    }
    if fc != 0x03 {
        return Err(format!("unexpected modbus function code 0x{fc:02X}"));
    }
    let byte_count = pdu[1] as usize;
    if byte_count % 2 != 0 || pdu.len() < 2 + byte_count {
        return Err("truncated modbus register payload".into());
    }
    let mut map = BTreeMap::new();
    for i in 0..(byte_count / 2) {
        let off = 2 + i * 2;
        let val = u16::from_be_bytes([pdu[off], pdu[off + 1]]);
        map.insert(start.wrapping_add(i as u16), val);
    }
    Ok(map)
}

fn connect_modbus(host: &str, port: u16) -> Result<TcpStream, String> {
    let addr = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host}:{port}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {host}:{port}"))?;
    let stream = TcpStream::connect_timeout(&addr, MODBUS_TIMEOUT)
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(MODBUS_TIMEOUT));
    let _ = stream.set_write_timeout(Some(MODBUS_TIMEOUT));
    Ok(stream)
}

fn read_mbap_response(stream: &mut TcpStream, expected_tx: u16) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 7];
    stream
        .read_exact(&mut header)
        .map_err(|e| format!("read MBAP header: {e}"))?;
    let tx_id = u16::from_be_bytes([header[0], header[1]]);
    let proto = u16::from_be_bytes([header[2], header[3]]);
    let len = u16::from_be_bytes([header[4], header[5]]) as usize;
    if proto != 0 {
        return Err(format!("invalid modbus protocol id {proto}"));
    }
    if tx_id != expected_tx {
        return Err(format!(
            "modbus tx id mismatch: expected {expected_tx}, got {tx_id}"
        ));
    }
    if len < 2 || len > 256 {
        return Err(format!("invalid modbus frame length {len}"));
    }
    let mut pdu = vec![0u8; len - 1];
    stream
        .read_exact(&mut pdu)
        .map_err(|e| format!("read modbus PDU: {e}"))?;
    Ok(pdu)
}

pub fn modbus_tcp_read_holding(
    host: &str,
    port: u16,
    unit_id: u8,
    start: u16,
    count: u16,
) -> Result<BTreeMap<u16, u16>, String> {
    let clamped = count.clamp(1, 125);
    let mut stream = connect_modbus(host, port)?;
    let tx = 1u16;
    let req = build_tcp_read_holding(tx, unit_id, start, clamped);
    stream
        .write_all(&req)
        .map_err(|e| format!("write modbus request: {e}"))?;
    let pdu = read_mbap_response(&mut stream, tx)?;
    parse_tcp_read_holding_pdu(start, &pdu)
}

pub fn modbus_tcp_write_single(
    host: &str,
    port: u16,
    unit_id: u8,
    addr: u16,
    value: u16,
) -> Result<(), String> {
    let mut stream = connect_modbus(host, port)?;
    let tx = 2u16;
    let req = build_tcp_write_single(tx, unit_id, addr, value);
    stream
        .write_all(&req)
        .map_err(|e| format!("write modbus command: {e}"))?;
    let pdu = read_mbap_response(&mut stream, tx)?;
    if pdu.first().copied() == Some(0x86) {
        let code = pdu.get(1).copied().unwrap_or(0);
        return Err(format!("modbus write exception 0x{code:02X} at reg {addr}"));
    }
    if pdu.first().copied() != Some(0x06) {
        return Err(format!(
            "unexpected modbus write response fc 0x{:02X}",
            pdu.first().copied().unwrap_or(0)
        ));
    }
    Ok(())
}

/// Decodes a holding-register snapshot into a normalized `EnergySnapshot`.
pub fn decode_bluetti_registers(
    regs: &BTreeMap<u16, u16>,
    map: &BluettiRegisterMap,
    capacity_wh: f32,
    transport: &str,
    protocol: &str,
    model: &str,
) -> Result<EnergySnapshot, String> {
    let soc_raw = regs
        .get(&map.reg_soc_pct)
        .copied()
        .ok_or_else(|| format!("missing SoC register {}", map.reg_soc_pct))?;
    let soc_pct = (soc_raw as f32).clamp(0.0, 100.0);
    let dc_output_w = regs.get(&map.reg_dc_output_w).copied().unwrap_or(0) as f32;
    let ac_output_w = regs.get(&map.reg_ac_output_w).copied().unwrap_or(0) as f32;
    let pv_input_w = regs.get(&map.reg_pv_input_w).copied().unwrap_or(0) as f32;
    let ac_input_w = regs.get(&map.reg_ac_input_w).copied().unwrap_or(0) as f32;

    let pv_voltage_v = map
        .reg_pv_voltage_dv
        .and_then(|a| regs.get(&a))
        .map(|&v| v as f32 / 10.0);
    let pv_current_a = map
        .reg_pv_current_da
        .and_then(|a| regs.get(&a))
        .map(|&v| v as f32 / 10.0);

    let ac_rail_on = map
        .reg_ac_status
        .and_then(|a| regs.get(&a))
        .map(|&v| v != 0)
        .unwrap_or(ac_output_w > 0.5)
        || ac_output_w > 0.5;
    let dc_rail_on = map
        .reg_dc_status
        .and_then(|a| regs.get(&a))
        .map(|&v| v != 0)
        .unwrap_or(dc_output_w > 0.5)
        || dc_output_w > 0.5;

    let cap = capacity_wh.max(1.0);
    let remaining_wh = (cap * soc_pct / 100.0).clamp(0.0, cap);
    let net_power_w = (ac_input_w + pv_input_w) - (ac_output_w + dc_output_w);
    let ac_input_v = map
        .reg_ac_input_voltage_dv
        .and_then(|a| regs.get(&a))
        .map(|&v| v as f32 / 10.0);
    let grid_present = ac_input_v.is_some_and(|v| v >= 80.0) || ac_input_w >= 5.0;
    let ups_on_battery = !grid_present && (ac_output_w > 0.5 || dc_output_w > 0.5);
    let eta_minutes = if net_power_w < -5.0 {
        Some(((remaining_wh / (-net_power_w)) * 60.0).round() as u32)
    } else if net_power_w > 5.0 && remaining_wh < cap {
        Some((((cap - remaining_wh) / net_power_w) * 60.0).round() as u32)
    } else {
        None
    };

    Ok(EnergySnapshot {
        soc_pct,
        capacity_wh: cap,
        remaining_wh,
        grid_present,
        ups_on_battery,
        ac_input_w,
        pv_input_w,
        pv_voltage_v,
        pv_current_a,
        ac_output_w,
        dc_output_w,
        net_power_w,
        eta_minutes,
        ac_rail_on,
        dc_rail_on,
        device_model: model.to_string(),
        source_transport: transport.to_string(),
        protocol: protocol.to_string(),
        sampled_epoch_s: epoch_now(),
    })
}
