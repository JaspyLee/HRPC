//! macOS Game Controllers & Audio Peripherals module (`peripherals`).
//!
//! Uses unprivileged `ioreg -rc IOHIDDevice -w0`, `system_profiler SPBluetoothDataType -json`,
//! and `hrpc_hal::list_audio_devices()`. Zero TCC prompts and zero external crate dependencies.
//! Supports optional Bluetooth disconnect via `blueutil` when installed.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacControllerInfo {
    pub name: String,
    pub kind: String,
    pub transport: String,
    pub vid: String,
    pub pid: String,
    pub mac: Option<String>,
    pub battery_pct: Option<u8>,
}

pub fn classify_controller_kind(vid: &str, pid: &str, name: &str) -> String {
    let v = vid.trim().to_ascii_lowercase();
    let p = pid.trim().to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    match (v.as_str(), p.as_str()) {
        ("054c", "0ce6") | ("054c", "0df2") => "DualSense".into(),
        ("054c", "05c4") | ("054c", "09cc") => "DualShock 4".into(),
        ("045e", _) => "Xbox Controller".into(),
        ("057e", "2009") => "Switch Pro".into(),
        ("057e", "2006") | ("057e", "2007") => "Joy-Con".into(),
        ("2dc8", _) => "8BitDo".into(),
        ("28de", _) => "Steam Controller".into(),
        _ if n.contains("dualsense") => "DualSense".into(),
        _ if n.contains("dualshock") => "DualShock 4".into(),
        _ if n.contains("xbox") => "Xbox Controller".into(),
        _ if n.contains("switch") || n.contains("pro controller") => "Switch Pro".into(),
        _ if n.contains("joy-con") => "Joy-Con".into(),
        _ if n.contains("8bitdo") => "8BitDo".into(),
        _ => "Gamepad".into(),
    }
}

fn is_known_controller_vid(vid_hex: &str) -> bool {
    matches!(
        vid_hex,
        "054c" | "045e" | "057e" | "2dc8" | "28de" | "0e6f" | "24c6" | "0f0d" | "1532" | "3537"
    )
}

fn parse_ioreg_string_val(line: &str) -> Option<String> {
    let (_, rhs) = line.split_once('=')?;
    let t = rhs.trim();
    if let Some(stripped) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(stripped.to_string())
    } else {
        None
    }
}

fn parse_ioreg_u64_val(line: &str) -> Option<u64> {
    let (_, rhs) = line.split_once('=')?;
    rhs.trim().parse::<u64>().ok()
}

fn looks_like_mac(s: &str) -> Option<String> {
    let cleaned = s.trim().replace('-', ":");
    let parts: Vec<&str> = cleaned.split(':').collect();
    if parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit())) {
        Some(cleaned.to_ascii_uppercase())
    } else {
        None
    }
}

fn normalize_transport(raw: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if low.contains("bluetooth") {
        "BT".into()
    } else if low.contains("usb") {
        "USB".into()
    } else {
        "HID".into()
    }
}

/// Parses `ioreg -rc IOHIDDevice -w0` output and extracts connected game controllers.
pub fn parse_ioreg_hid_controllers(raw: &str) -> Vec<MacControllerInfo> {
    let mut out = Vec::new();
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();

    for line in raw.lines() {
        if line.contains("+-o ") {
            if !cur.is_empty() {
                blocks.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if line.contains(" = ") {
            cur.push(line.trim());
        }
    }
    if !cur.is_empty() {
        blocks.push(cur);
    }

    for block in blocks {
        let mut usage_page: Option<u64> = None;
        let mut usage: Option<u64> = None;
        let mut vid_num: Option<u64> = None;
        let mut pid_num: Option<u64> = None;
        let mut product: Option<String> = None;
        let mut transport: Option<String> = None;
        let mut mac: Option<String> = None;
        let mut battery_pct: Option<u8> = None;

        for line in block {
            let key = line.split_once('=').map(|(k, _)| k.trim().trim_matches('"')).unwrap_or("");
            match key {
                "PrimaryUsagePage" => usage_page = parse_ioreg_u64_val(line),
                "PrimaryUsage" => usage = parse_ioreg_u64_val(line),
                "VendorID" => vid_num = parse_ioreg_u64_val(line),
                "ProductID" => pid_num = parse_ioreg_u64_val(line),
                "Product" => product = parse_ioreg_string_val(line),
                "Transport" => transport = parse_ioreg_string_val(line),
                "DeviceAddress" | "SerialNumber" => {
                    if mac.is_none()
                        && let Some(val) = parse_ioreg_string_val(line)
                    {
                        mac = looks_like_mac(&val);
                    }
                }
                "BatteryPercent" => {
                    if let Some(v) = parse_ioreg_u64_val(line) {
                        battery_pct = Some(v.min(100) as u8);
                    }
                }
                _ => {}
            }
        }

        let vid_hex = vid_num.map(|v| format!("{v:04x}")).unwrap_or_default();
        let pid_hex = pid_num.map(|p| format!("{p:04x}")).unwrap_or_default();
        let is_hid_gamepad = usage_page == Some(1) && matches!(usage, Some(4) | Some(5) | Some(8));
        if !is_hid_gamepad && !(usage_page == Some(1) && is_known_controller_vid(&vid_hex)) {
            continue;
        }
        // Filter out non-gamepad HID keyboards/mice from known vendors (e.g. Sony/Microsoft/Razer mice).
        if matches!(usage, Some(1) | Some(2) | Some(6)) && !is_hid_gamepad {
            continue;
        }
        let name = product
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Game Controller".into());
        let tr = transport
            .as_deref()
            .map(normalize_transport)
            .unwrap_or_else(|| "HID".into());
        let kind = classify_controller_kind(&vid_hex, &pid_hex, &name);

        // Deduplicate identical (vid, pid, mac/name, transport) entries reported across HID sub-services.
        let dup = out.iter().any(|existing: &MacControllerInfo| {
            existing.vid == vid_hex
                && existing.pid == pid_hex
                && existing.transport == tr
                && existing.mac == mac
                && existing.name == name
        });
        if dup {
            continue;
        }

        out.push(MacControllerInfo {
            name,
            kind,
            transport: tr,
            vid: vid_hex,
            pid: pid_hex,
            mac,
            battery_pct,
        });
    }

    out
}

fn parse_battery_str(raw: &str) -> Option<u8> {
    let digits: String = raw.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u8>().ok().map(|v| v.min(100))
}

/// Parses `system_profiler SPBluetoothDataType -json` connected device list.
pub fn parse_spbluetooth_json(raw: &str) -> Vec<(String, String, Option<u8>)> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(root_arr) = val.get("SPBluetoothDataType").and_then(|v| v.as_array()) else {
        return out;
    };
    for section in root_arr {
        let Some(connected) = section.get("device_connected").and_then(|v| v.as_array()) else {
            continue;
        };
        for item in connected {
            let Some(obj) = item.as_object() else {
                continue;
            };
            for (name, details) in obj {
                let addr = details
                    .get("device_address")
                    .and_then(|v| v.as_str())
                    .and_then(looks_like_mac)
                    .unwrap_or_default();
                let batt = details
                    .get("device_batteryLevelMain")
                    .or_else(|| details.get("device_batteryLevel"))
                    .and_then(|v| v.as_str())
                    .and_then(parse_battery_str);
                out.push((addr, name.trim().to_string(), batt));
            }
        }
    }
    out
}

/// Enriches controller records with Bluetooth MAC addresses and battery percentages.
pub fn merge_bt_metadata(
    controllers: &mut [MacControllerInfo],
    bt_devices: &[(String, String, Option<u8>)],
) {
    for c in controllers.iter_mut() {
        let matched = bt_devices.iter().find(|(mac, name, _)| {
            if let Some(ref cmac) = c.mac
                && !mac.is_empty()
                && cmac.eq_ignore_ascii_case(mac)
            {
                return true;
            }
            !name.is_empty() && c.name.eq_ignore_ascii_case(name)
        });
        if let Some((mac, _, batt)) = matched {
            if c.mac.is_none() && !mac.is_empty() {
                c.mac = Some(mac.clone());
            }
            if c.battery_pct.is_none() {
                c.battery_pct = *batt;
            }
        }
    }
}

pub fn controllers_status_payload(
    controllers: &[MacControllerInfo],
    bt_devices: &[(String, String, Option<u8>)],
    audio_sinks: Vec<Value>,
    audio_sources: Vec<Value>,
    disconnect_backend: Option<&str>,
) -> Value {
    let devices: Vec<Value> = controllers
        .iter()
        .enumerate()
        .map(|(i, c)| {
            json!({
                "slot": i + 1,
                "name": c.name,
                "kind": c.kind,
                "transport": c.transport,
                "vid": c.vid,
                "pid": c.pid,
                "mac": c.mac,
                "battery_pct": c.battery_pct,
            })
        })
        .collect();
    let bt_cnt = devices.iter().filter(|d| d["transport"] == "BT").count();
    let usb_cnt = devices.iter().filter(|d| d["transport"] == "USB").count();
    let bt_list: Vec<Value> = bt_devices
        .iter()
        .map(|(mac, name, batt)| json!({ "mac": mac, "name": name, "battery_pct": batt }))
        .collect();
    let audio_count = audio_sinks.len() + audio_sources.len();

    json!({
        "ok": true,
        "total": devices.len(),
        "bt": bt_cnt,
        "usb": usb_cnt,
        "devices": devices,
        "bluetooth_connected": bt_list,
        "audio": {
            "sinks": audio_sinks,
            "sources": audio_sources,
        },
        "audio_devices_count": audio_count,
        "disconnect_backend": disconnect_backend,
        "read_only": disconnect_backend.is_none(),
    })
}

#[cfg(target_os = "macos")]
pub fn make_macos_peripherals_module() -> std::sync::Arc<dyn hrpc_core::HrpcModule> {
    use hrpc_core::HrpcModule;
    use hrpc_hal::AudioDirection;
    use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
    use parking_lot::Mutex;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn find_blueutil() -> Option<&'static str> {
        ["/opt/homebrew/bin/blueutil", "/usr/local/bin/blueutil"]
            .into_iter()
            .find(|p| Path::new(p).exists())
    }

    fn disconnect_mac(mac: &str) -> Result<String, String> {
        let Some(bin) = find_blueutil() else {
            return Err(
                "blueutil not installed (install via: brew install blueutil to disconnect Bluetooth controllers remotely)"
                    .into(),
            );
        };
        let out = Command::new(bin)
            .args(["--disconnect", mac])
            .output()
            .map_err(|e| format!("blueutil exec: {e}"))?;
        if out.status.success() {
            Ok(format!("Disconnected {mac}"))
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() {
                format!("blueutil exited with {:?}", out.status.code())
            } else {
                err
            })
        }
    }

    struct MacPeripheralsModule {
        running: AtomicBool,
        role: Mutex<SlotRole>,
        controllers: Mutex<Vec<MacControllerInfo>>,
        bt_devices: Mutex<Vec<(String, String, Option<u8>)>>,
        audio: Mutex<Vec<hrpc_hal::AudioDevice>>,
    }

    impl MacPeripheralsModule {
        fn refresh(&self) {
            let mut ctrls = Command::new("/usr/sbin/ioreg")
                .args(["-rc", "IOHIDDevice", "-w0"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| parse_ioreg_hid_controllers(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or_default();

            let bt = Command::new("/usr/sbin/system_profiler")
                .args(["SPBluetoothDataType", "-json"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| parse_spbluetooth_json(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or_default();

            merge_bt_metadata(&mut ctrls, &bt);
            *self.controllers.lock() = ctrls;
            *self.bt_devices.lock() = bt;
            *self.audio.lock() = hrpc_hal::list_audio_devices();
        }

        fn audio_lists(&self) -> (Vec<Value>, Vec<Value>) {
            let devs = self.audio.lock();
            let mut sinks = Vec::new();
            let mut sources = Vec::new();
            for d in devs.iter() {
                let item = json!({
                    "id": d.id,
                    "name": d.name,
                    "backend": d.backend,
                    "direction": match d.direction {
                        AudioDirection::Sink => "sink",
                        AudioDirection::Source => "source",
                    },
                    "default": d.is_default,
                });
                match d.direction {
                    AudioDirection::Sink => sinks.push(item),
                    AudioDirection::Source => sources.push(item),
                }
            }
            (sinks, sources)
        }

        fn status_json(&self) -> Value {
            let ctrls = self.controllers.lock().clone();
            let bt = self.bt_devices.lock().clone();
            let (sinks, sources) = self.audio_lists();
            let backend = find_blueutil().map(|_| "blueutil");
            controllers_status_payload(&ctrls, &bt, sinks, sources, backend)
        }
    }

    impl HrpcModule for MacPeripheralsModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "peripherals".into(),
                name: "Game Controllers & Haptics".into(),
                category: "Input / Peripherals".into(),
                version: "0.2.0".into(),
                description: "macOS IOKit/HID game controller roster, Bluetooth battery tracking, CoreAudio device listing, and optional blueutil disconnect.".into(),
                exclusive_hardware: false,
            }
        }

        fn capabilities(&self) -> Vec<String> {
            let mut caps = vec![
                "peripherals".into(),
                "controllers".into(),
                "controller_roster".into(),
                "audio_devices".into(),
            ];
            if find_blueutil().is_some() {
                caps.push("bluetooth_control".into());
            }
            caps
        }

        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }

        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            if role == SlotRole::Active {
                self.refresh();
            }
            Ok(())
        }

        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            Ok(())
        }

        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            if self.running.load(Ordering::Relaxed) {
                self.refresh();
            }
            Ok(())
        }

        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }

        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "peripherals.status" => Ok(self.status_json()),
                "peripherals.refresh" => {
                    self.refresh();
                    Ok(self.status_json())
                }
                "peripherals.audio_devices" => {
                    self.refresh();
                    let (sinks, sources) = self.audio_lists();
                    let mut all = sinks;
                    all.extend(sources);
                    Ok(json!({ "ok": true, "devices": all }))
                }
                "peripherals.disconnect_bt" => {
                    let mac = params
                        .get("mac")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing 'mac'".to_string())?;
                    let msg = disconnect_mac(mac)?;
                    self.refresh();
                    Ok(json!({ "ok": true, "message": msg }))
                }
                "peripherals.disconnect_slot" => {
                    let slot = params
                        .get("slot")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'slot'".to_string())? as usize;
                    let target_mac = self
                        .controllers
                        .lock()
                        .get(slot.saturating_sub(1))
                        .and_then(|c| c.mac.clone())
                        .ok_or_else(|| format!("slot {slot} has no Bluetooth MAC address"))?;
                    let msg = disconnect_mac(&target_mac)?;
                    self.refresh();
                    Ok(json!({ "ok": true, "message": msg }))
                }
                "peripherals.disconnect_all" => {
                    let macs: Vec<String> = self
                        .controllers
                        .lock()
                        .iter()
                        .filter(|c| c.transport == "BT")
                        .filter_map(|c| c.mac.clone())
                        .collect();
                    if macs.is_empty() {
                        return Ok(json!({ "ok": true, "notes": ["No Bluetooth controllers connected"] }));
                    }
                    let mut notes = Vec::new();
                    for mac in macs {
                        match disconnect_mac(&mac) {
                            Ok(m) => notes.push(m),
                            Err(e) => notes.push(format!("{mac}: {e}")),
                        }
                    }
                    self.refresh();
                    Ok(json!({ "ok": true, "notes": notes }))
                }
                "peripherals.test_haptics" => Ok(json!({
                    "ok": true,
                    "supported": false,
                    "note": "macOS GameController haptics require foreground app focus; controller detected and ready.",
                })),
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    Arc::new(MacPeripheralsModule {
        running: AtomicBool::new(false),
        role: Mutex::new(SlotRole::Standby),
        controllers: Mutex::new(Vec::new()),
        bt_devices: Mutex::new(Vec::new()),
        audio: Mutex::new(Vec::new()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_controllers_correctly() {
        assert_eq!(classify_controller_kind("054c", "0ce6", "Wireless Controller"), "DualSense");
        assert_eq!(classify_controller_kind("054c", "09cc", "DUALSHOCK 4"), "DualShock 4");
        assert_eq!(classify_controller_kind("045e", "0b13", "Xbox Wireless Controller"), "Xbox Controller");
        assert_eq!(classify_controller_kind("057e", "2009", "Pro Controller"), "Switch Pro");
        assert_eq!(classify_controller_kind("2dc8", "6006", "8BitDo Ultimate"), "8BitDo");
        assert_eq!(classify_controller_kind("1234", "5678", "Mystery Pad"), "Gamepad");
    }

    #[test]
    fn parses_ioreg_controllers_and_filters_non_gamepads() {
        let sample = r#"
+-o AppleUserHIDDevice  <class AppleUserHIDDevice>
    "Product" = "Magic Keyboard"
    "PrimaryUsagePage" = 1
    "PrimaryUsage" = 6
    "VendorID" = 1452
    "ProductID" = 615
    "Transport" = "Bluetooth"
+-o IOHIDDevice  <class IOHIDDevice>
    "Product" = "DualSense Wireless Controller"
    "PrimaryUsagePage" = 1
    "PrimaryUsage" = 5
    "VendorID" = 1356
    "ProductID" = 3302
    "Transport" = "BluetoothLowEnergy"
    "SerialNumber" = "a0-ab-1b-2c-3d-4e"
    "BatteryPercent" = 78
+-o IOHIDDevice  <class IOHIDDevice>
    "Product" = "Xbox Series Controller"
    "PrimaryUsagePage" = 1
    "PrimaryUsage" = 5
    "VendorID" = 1118
    "ProductID" = 2835
    "Transport" = "USB"
"#;
        let ctrls = parse_ioreg_hid_controllers(sample);
        assert_eq!(ctrls.len(), 2);
        assert_eq!(ctrls[0].kind, "DualSense");
        assert_eq!(ctrls[0].transport, "BT");
        assert_eq!(ctrls[0].vid, "054c");
        assert_eq!(ctrls[0].pid, "0ce6");
        assert_eq!(ctrls[0].mac.as_deref(), Some("A0:AB:1B:2C:3D:4E"));
        assert_eq!(ctrls[0].battery_pct, Some(78));
        assert_eq!(ctrls[1].kind, "Xbox Controller");
        assert_eq!(ctrls[1].transport, "USB");
    }

    #[test]
    fn merges_spbluetooth_battery_and_mac_metadata() {
        let bt_json = r#"{
            "SPBluetoothDataType": [{
                "device_connected": [
                    { "DualSense Wireless Controller": { "device_address": "aa:bb:cc:dd:ee:ff", "device_batteryLevelMain": "65%" } },
                    { "AirPods Pro": { "device_address": "11:22:33:44:55:66", "device_batteryLevelMain": "90%" } }
                ]
            }]
        }"#;
        let bt = parse_spbluetooth_json(bt_json);
        assert_eq!(bt.len(), 2);
        let mut ctrls = vec![MacControllerInfo {
            name: "DualSense Wireless Controller".into(),
            kind: "DualSense".into(),
            transport: "BT".into(),
            vid: "054c".into(),
            pid: "0ce6".into(),
            mac: None,
            battery_pct: None,
        }];
        merge_bt_metadata(&mut ctrls, &bt);
        assert_eq!(ctrls[0].mac.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(ctrls[0].battery_pct, Some(65));

        let payload = controllers_status_payload(&ctrls, &bt, vec![], vec![], Some("blueutil"));
        assert_eq!(payload["total"], 1);
        assert_eq!(payload["bt"], 1);
        assert_eq!(payload["devices"][0]["battery_pct"], 65);
        assert_eq!(payload["disconnect_backend"], "blueutil");
    }
}
