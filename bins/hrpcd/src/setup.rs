//! Fail-closed Setup & Auth HTTP backend for `hrpc-rpi-os` (`/setup` & `/hrpc/v1/setup/*`).
//!
//! Security model:
//! - Read-only `GET /hrpc/v1/setup/status` never exposes secrets (passwords, auth keys, tokens).
//! - Every mutating endpoint enforces a constant-time match against `<data_dir>/state/setup_token`
//!   via the `x-hrpc-setup-token` header (or JSON `"token"` field). If the token file is absent
//!   or empty, all writes fail closed with HTTP `403 Forbidden`.
//! - Sensitive payloads (Wi-Fi passwords, Tailscale auth keys) are passed to `hrpc-os-ctl` over
//!   stdin JSON only — never on command-line `argv`.

use crate::DaemonState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
#[cfg(feature = "web")]
use axum::response::Html;
use axum::response::{IntoResponse, Response};
use axum::Json;
use hrpc_core::HrpcConfig;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

const ALLOWED_KEY_PREFIXES: &[&str] = &[
    "ssh-ed25519 ",
    "ssh-rsa ",
    "ecdsa-sha2-nistp256 ",
    "ecdsa-sha2-nistp384 ",
    "ecdsa-sha2-nistp521 ",
    "sk-ssh-ed25519@openssh.com ",
    "sk-ecdsa-sha2-nistp256@openssh.com ",
];

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let max = a.len().max(b.len());
    let mut diff: u8 = (a.len() != b.len()) as u8;
    for i in 0..max {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= ba ^ bb;
    }
    diff == 0
}

fn setup_token_path() -> PathBuf {
    hrpc_hal::data_dir().join("state").join("setup_token")
}

fn verify_token_against(expected_opt: Option<&str>, provided: &str) -> Result<(), (StatusCode, String)> {
    let expected = expected_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                "setup writes disabled (missing setup_token)".to_string(),
            )
        })?;
    let got = provided.trim();
    if got.is_empty() || !ct_eq(expected.as_bytes(), got.as_bytes()) {
        return Err((
            StatusCode::FORBIDDEN,
            "invalid setup unlock token".to_string(),
        ));
    }
    Ok(())
}

fn check_auth(headers: &HeaderMap, body: &Value) -> Result<(), Response> {
    let provided = headers
        .get("x-hrpc-setup-token")
        .and_then(|v| v.to_str().ok())
        .or_else(|| body.get("token").and_then(|v| v.as_str()))
        .unwrap_or("");
    let expected = fs::read_to_string(setup_token_path()).ok();
    verify_token_against(expected.as_deref(), provided).map_err(|(code, msg)| {
        (code, Json(json!({ "ok": false, "error": msg }))).into_response()
    })
}

pub fn validate_ssh_pubkey(raw: &str) -> Result<String, String> {
    let line = raw.trim();
    if line.is_empty() {
        return Err("SSH public key is empty".into());
    }
    if line.contains('\n') || line.contains('\r') || line.chars().any(|c| c.is_control()) {
        return Err("SSH public key must be a single line with no control characters".into());
    }
    if line.len() > 8192 {
        return Err("SSH public key is too long".into());
    }
    if !ALLOWED_KEY_PREFIXES.iter().any(|p| line.starts_with(p)) {
        return Err("unsupported SSH public key type".into());
    }
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 2 {
        return Err("malformed SSH public key (missing key body)".into());
    }
    let key_b64 = parts[1];
    if key_b64.len() < 32
        || !key_b64
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
    {
        return Err("invalid base64 key material".into());
    }
    Ok(line.to_string())
}

pub fn validate_hostname(raw: &str) -> Result<String, String> {
    let h = raw.trim().to_ascii_lowercase();
    if h.is_empty() || h.len() > 63 {
        return Err("hostname must be 1-63 characters".into());
    }
    if h.starts_with('-') || h.ends_with('-') {
        return Err("hostname cannot start or end with a hyphen".into());
    }
    if !h.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err("hostname may contain only lowercase letters, digits, and hyphens".into());
    }
    Ok(h)
}

pub fn patch_hrpc_toml(raw: &str, patch: &Value) -> Result<String, String> {
    let mut root: toml::map::Map<String, toml::Value> = if raw.trim().is_empty() {
        toml::map::Map::new()
    } else {
        toml::from_str(raw).map_err(|e| format!("parse hrpc.toml failed: {e}"))?
    };

    fn ensure_table<'a>(
        map: &'a mut toml::map::Map<String, toml::Value>,
        key: &str,
    ) -> &'a mut toml::map::Map<String, toml::Value> {
        let entry = map
            .entry(key.to_string())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if !entry.is_table() {
            *entry = toml::Value::Table(toml::map::Map::new());
        }
        entry.as_table_mut().unwrap()
    }

    if let Some(hn) = patch.get("hostname").and_then(|v| v.as_str()) {
        let valid = validate_hostname(hn)?;
        ensure_table(&mut root, "node")
            .insert("name".into(), toml::Value::String(valid));
    }

    if let Some(mode) = patch.get("standby_mode").and_then(|v| v.as_str()) {
        let m = mode.trim().to_ascii_lowercase();
        if m != "cold" && m != "warm" {
            return Err("standby_mode must be 'cold' or 'warm'".into());
        }
        ensure_table(&mut root, "slots").insert("standby_mode".into(), toml::Value::String(m));
    }

    if let Some(web_en) = patch.get("web_enabled").and_then(|v| v.as_bool()) {
        ensure_table(&mut root, "web").insert("enabled".into(), toml::Value::Boolean(web_en));
    }

    if let Some(en) = patch.get("energy").and_then(|v| v.as_object()) {
        let mods = ensure_table(&mut root, "modules");
        let tbl = ensure_table(mods, "energy");
        tbl.entry("provider")
            .or_insert_with(|| toml::Value::String("bluetti_elite_300".into()));
        if let Some(b) = en.get("enabled").and_then(|v| v.as_bool()) {
            tbl.insert("enabled".into(), toml::Value::Boolean(b));
        }
        if let Some(t) = en.get("transport").and_then(|v| v.as_str()) {
            if matches!(t, "auto" | "modbus_tcp" | "ble") {
                tbl.insert("transport".into(), toml::Value::String(t.into()));
            }
        }
        if let Some(h) = en.get("host").and_then(|v| v.as_str()) {
            tbl.insert("host".into(), toml::Value::String(h.trim().into()));
        }
        if let Some(p) = en.get("port").and_then(|v| v.as_u64()) {
            tbl.insert("port".into(), toml::Value::Integer(p.clamp(1, 65535) as i64));
        }
        if let Some(mac) = en.get("ble_address").and_then(|v| v.as_str()) {
            tbl.insert(
                "ble_address".into(),
                toml::Value::String(mac.trim().to_ascii_uppercase()),
            );
        }
        if let Some(sw) = en.get("allow_output_switching").and_then(|v| v.as_bool()) {
            tbl.insert("allow_output_switching".into(), toml::Value::Boolean(sw));
        }
        let self_rail = en
            .get("self_powered_rail")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let wan = ensure_table(tbl, "wan_backup");
        wan.insert("self_powered_rail".into(), toml::Value::Boolean(self_rail));
    }

    if let Some(lora) = patch.get("lora_mesh").and_then(|v| v.as_object()) {
        let mods = ensure_table(&mut root, "modules");
        let tbl = ensure_table(mods, "lora_mesh");
        tbl.entry("provider")
            .or_insert_with(|| toml::Value::String("bq_station_g3".into()));
        if let Some(b) = lora.get("enabled").and_then(|v| v.as_bool()) {
            tbl.insert("enabled".into(), toml::Value::Boolean(b));
        }
        if let Some(proto) = lora.get("protocol").and_then(|v| v.as_str()) {
            if matches!(proto, "meshtastic" | "meshcore") {
                tbl.insert("protocol".into(), toml::Value::String(proto.into()));
            }
        }
        if let Some(tr) = lora.get("transport").and_then(|v| v.as_str()) {
            if matches!(tr, "serial" | "local_daemon" | "tcp" | "ble") {
                tbl.insert("transport".into(), toml::Value::String(tr.into()));
            }
        }
        if let Some(ep) = lora.get("endpoint").and_then(|v| v.as_str()) {
            tbl.insert("endpoint".into(), toml::Value::String(ep.trim().into()));
        }
        if let Some(u) = lora.get("max_channel_util_pct").and_then(|v| v.as_f64()) {
            tbl.insert(
                "max_channel_util_pct".into(),
                toml::Value::Float(u.clamp(1.0, 100.0)),
            );
        }
        if let Some(mr) = lora.get("micro_rpc_enabled").and_then(|v| v.as_bool()) {
            tbl.insert("micro_rpc_enabled".into(), toml::Value::Boolean(mr));
        }
        if let Some(ant) = lora.get("antenna_confirmed").and_then(|v| v.as_bool()) {
            tbl.insert("antenna_confirmed".into(), toml::Value::Boolean(ant));
        }
    }

    // Hard safety invariant: RPi nodes never host the game library catalog.
    {
        let mods = ensure_table(&mut root, "modules");
        let lib = ensure_table(mods, "library");
        lib.insert("library_host".into(), toml::Value::Boolean(false));
    }

    toml::to_string_pretty(&toml::Value::Table(root))
        .map_err(|e| format!("serialize hrpc.toml failed: {e}"))
}

fn save_toml_patch(patch: &Value) -> Result<(), String> {
    let path = HrpcConfig::path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config dir failed: {e}"))?;
    }
    let raw = fs::read_to_string(&path).unwrap_or_default();
    let updated = patch_hrpc_toml(&raw, patch)?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, updated).map_err(|e| format!("write hrpc.toml failed: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("rename hrpc.toml failed: {e}"))
}

#[cfg(target_os = "linux")]
fn run_os_ctl(subcmd: &str, stdin_json: Option<&Value>) -> Result<Value, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("sudo")
        .args(["-n", "/usr/local/sbin/hrpc-os-ctl", subcmd])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run hrpc-os-ctl {subcmd}: {e}"))?;

    if let Some(payload) = stdin_json
        && let Some(mut stdin) = child.stdin.take()
    {
        let bytes = serde_json::to_vec(payload).map_err(|e| format!("JSON encode error: {e}"))?;
        let _ = stdin.write_all(&bytes);
    }
    drop(child.stdin.take());

    let out = child
        .wait_with_output()
        .map_err(|e| format!("wait hrpc-os-ctl failed: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();

    if let Ok(v) = serde_json::from_str::<Value>(&stdout) {
        if out.status.success() && v.get("ok").and_then(|x| x.as_bool()).unwrap_or(true) {
            return Ok(v);
        }
        let err = v
            .get("error")
            .and_then(|x| x.as_str())
            .unwrap_or("command failed")
            .to_string();
        return Err(err);
    }
    if out.status.success() {
        Ok(json!({ "ok": true, "output": stdout }))
    } else {
        Err(if !stderr.is_empty() { stderr } else { stdout })
    }
}

#[cfg(not(target_os = "linux"))]
fn run_os_ctl(subcmd: &str, _stdin_json: Option<&Value>) -> Result<Value, String> {
    Err(format!(
        "hrpc-os-ctl '{subcmd}' is only supported on Linux hrpc-rpi-os nodes"
    ))
}

#[cfg(target_os = "linux")]
fn probe_system_info() -> Value {
    use std::process::Command;

    let model = fs::read_to_string("/proc/device-tree/model")
        .ok()
        .map(|s| s.trim_end_matches('\0').trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{} {}", hrpc_hal::os_name(), hrpc_hal::arch_name()));

    let os_pretty = fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|raw| {
            raw.lines()
                .find(|l| l.starts_with("PRETTY_NAME="))
                .map(|l| l.trim_start_matches("PRETTY_NAME=").trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".into());

    let (mut mem_total_mb, mut mem_avail_mb) = (0u64, 0u64);
    if let Ok(raw) = fs::read_to_string("/proc/meminfo") {
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                mem_total_mb = rest.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0) / 1024;
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                mem_avail_mb = rest.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0) / 1024;
            }
        }
    }
    let mem_used_mb = mem_total_mb.saturating_sub(mem_avail_mb);

    let cpu_temp_c = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .map(|m| m / 1000.0);

    let disk_free_mb = Command::new("df")
        .args(["-Pm", "/"])
        .output()
        .ok()
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.lines()
                .nth(1)
                .and_then(|l| l.split_whitespace().nth(3))
                .and_then(|n| n.parse::<u64>().ok())
        });

    json!({
        "model": model,
        "hostname": hrpc_hal::hostname(),
        "os_pretty": os_pretty,
        "mem_total_mb": mem_total_mb,
        "mem_used_mb": mem_used_mb,
        "cpu_temp_c": cpu_temp_c,
        "disk_free_mb": disk_free_mb,
    })
}

#[cfg(not(target_os = "linux"))]
fn probe_system_info() -> Value {
    json!({
        "model": format!("{} {}", hrpc_hal::os_name(), hrpc_hal::arch_name()),
        "hostname": hrpc_hal::hostname(),
        "os_pretty": hrpc_hal::os_name(),
        "mem_total_mb": 0,
        "mem_used_mb": 0,
        "cpu_temp_c": Value::Null,
        "disk_free_mb": Value::Null,
    })
}

#[cfg(target_os = "linux")]
fn probe_network() -> Value {
    use std::process::Command;

    let mut wifi_ip = String::new();
    let mut lan_ip = String::new();
    if let Ok(out) = Command::new("ip").args(["-j", "-4", "addr"]).output()
        && let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout)
    {
        for iface in arr {
            let name = iface.get("ifname").and_then(|v| v.as_str()).unwrap_or("");
            let ip = iface
                .get("addr_info")
                .and_then(|v| v.as_array())
                .and_then(|infos| {
                    infos.iter().find_map(|i| {
                        (i.get("family").and_then(|f| f.as_str()) == Some("inet"))
                            .then(|| i.get("local").and_then(|l| l.as_str()).map(String::from))
                            .flatten()
                    })
                });
            if let Some(ip) = ip {
                if name.starts_with("wl") && wifi_ip.is_empty() {
                    wifi_ip = ip;
                } else if name.starts_with('e') && lan_ip.is_empty() {
                    lan_ip = ip;
                }
            }
        }
    }

    let mut default_route = String::new();
    if let Ok(out) = Command::new("ip").args(["-j", "route", "show", "default"]).output()
        && let Ok(mut arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout)
    {
        arr.sort_by_key(|r| r.get("metric").and_then(|m| m.as_u64()).unwrap_or(9999));
        if let Some(first) = arr.first() {
            let dev = first.get("dev").and_then(|v| v.as_str()).unwrap_or("?");
            let gw = first.get("gateway").and_then(|v| v.as_str()).unwrap_or("?");
            let metric = first.get("metric").and_then(|v| v.as_u64()).unwrap_or(0);
            default_route = format!("{dev} via {gw} (metric {metric})");
        }
    }

    let mut wifi_ssid = String::new();
    let mut wifi_signal: Option<u32> = None;
    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "ACTIVE,SSID,SIGNAL", "device", "wifi"])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(rest) = line.strip_prefix("yes:") {
                let parts: Vec<&str> = rest.split(':').collect();
                if parts.len() >= 2 {
                    wifi_signal = parts.last().and_then(|s| s.parse::<u32>().ok());
                    wifi_ssid = parts[..parts.len() - 1].join(":").replace("\\:", ":");
                }
                break;
            }
        }
    }

    json!({
        "wifi_ip": if wifi_ip.is_empty() { Value::Null } else { Value::String(wifi_ip) },
        "lan_ip": if lan_ip.is_empty() { Value::Null } else { Value::String(lan_ip) },
        "default_route": default_route,
        "wifi_ssid": if wifi_ssid.is_empty() { Value::Null } else { Value::String(wifi_ssid) },
        "wifi_signal": wifi_signal,
    })
}

#[cfg(not(target_os = "linux"))]
fn probe_network() -> Value {
    json!({
        "wifi_ip": Value::Null,
        "lan_ip": Value::Null,
        "default_route": "",
        "wifi_ssid": Value::Null,
        "wifi_signal": Value::Null,
    })
}

#[cfg(target_os = "linux")]
fn probe_tailscale() -> Value {
    use std::process::Command;

    let Ok(out) = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
    else {
        return json!({ "installed": false, "backend_state": "NotInstalled" });
    };
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
        return json!({ "installed": true, "backend_state": "Stopped" });
    };
    let backend_state = v
        .get("BackendState")
        .and_then(|x| x.as_str())
        .unwrap_or("Unknown");
    let auth_url = v.get("AuthURL").and_then(|x| x.as_str()).unwrap_or("");
    let self_node = v.get("Self");
    let tailscale_ip = self_node
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(|a| a.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .find(|ip| ip.contains('.'))
        })
        .unwrap_or("");
    let magic_dns = self_node
        .and_then(|s| s.get("DNSName"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim_end_matches('.');
    let peer_count = v
        .get("Peer")
        .and_then(|p| p.as_object())
        .map(|m| {
            m.values()
                .filter(|p| p.get("Online").and_then(|o| o.as_bool()).unwrap_or(false))
                .count()
        })
        .unwrap_or(0);

    json!({
        "installed": true,
        "backend_state": backend_state,
        "auth_url": if auth_url.is_empty() { Value::Null } else { Value::String(auth_url.into()) },
        "tailscale_ip": if tailscale_ip.is_empty() { Value::Null } else { Value::String(tailscale_ip.into()) },
        "magic_dns": if magic_dns.is_empty() { Value::Null } else { Value::String(magic_dns.into()) },
        "peer_count": peer_count,
    })
}

#[cfg(not(target_os = "linux"))]
fn probe_tailscale() -> Value {
    json!({ "installed": false, "backend_state": "Unsupported" })
}

fn ssh_auth_keys_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ssh").join("authorized_keys"))
}

fn probe_ssh_keys() -> Value {
    let mut keys = Vec::new();
    if let Some(p) = ssh_auth_keys_path()
        && let Ok(raw) = fs::read_to_string(&p)
    {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() < 2 {
                continue;
            }
            let comment = if parts.len() >= 3 {
                parts[2..].join(" ")
            } else {
                String::new()
            };
            let body = parts[1];
            let fp = if body.len() > 20 {
                format!("{}…{}", &body[..10], &body[body.len() - 8..])
            } else {
                body.to_string()
            };
            keys.push(json!({
                "type": parts[0],
                "fingerprint": fp,
                "comment": comment,
            }));
        }
    }
    json!({ "keys": keys })
}

#[cfg(target_os = "linux")]
fn probe_buses() -> Value {
    let has_prefix = |prefix: &str| {
        fs::read_dir("/dev")
            .ok()
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with(prefix))
            })
            .unwrap_or(false)
    };
    let mut serial_usb = Vec::new();
    if let Ok(rd) = fs::read_dir("/dev") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("ttyACM") || name.starts_with("ttyUSB") {
                serial_usb.push(format!("/dev/{name}"));
            }
        }
    }
    serial_usb.sort();
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    let tmpfs_tmp = mounts.lines().any(|l| {
        let mut c = l.split_whitespace();
        c.next() == Some("tmpfs") && c.next() == Some("/tmp")
    });
    let tmpfs_log = mounts.lines().any(|l| {
        let mut c = l.split_whitespace();
        c.next() == Some("tmpfs") && c.next() == Some("/var/log")
    });
    json!({
        "spi": has_prefix("spidev"),
        "i2c": has_prefix("i2c-"),
        "uart": std::path::Path::new("/dev/serial0").exists(),
        "ble": std::path::Path::new("/sys/class/bluetooth/hci0").exists(),
        "watchdog": std::path::Path::new("/dev/watchdog").exists(),
        "serial_usb": serial_usb,
        "tmpfs_tmp": tmpfs_tmp,
        "tmpfs_log": tmpfs_log,
    })
}

#[cfg(not(target_os = "linux"))]
fn probe_buses() -> Value {
    json!({
        "spi": false, "i2c": false, "uart": false, "ble": false,
        "watchdog": false, "serial_usb": [], "tmpfs_tmp": false, "tmpfs_log": false,
    })
}

fn sanitized_config_summary() -> Value {
    let cfg = HrpcConfig::load();
    let en = cfg.module_table("energy");
    let lora = cfg.module_table("lora_mesh");
    let en_wan = en
        .and_then(|t| t.get("wan_backup"))
        .and_then(|v| v.as_table());

    json!({
        "standby_mode": cfg.standby_mode,
        "web_enabled": cfg.web_enabled,
        "energy": {
            "enabled": en.and_then(|t| t.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(false),
            "transport": en.and_then(|t| t.get("transport")).and_then(|v| v.as_str()).unwrap_or("auto"),
            "host": en.and_then(|t| t.get("host")).and_then(|v| v.as_str()).unwrap_or(""),
            "port": en.and_then(|t| t.get("port")).and_then(|v| v.as_integer()).unwrap_or(502),
            "ble_address": en.and_then(|t| t.get("ble_address")).and_then(|v| v.as_str()).unwrap_or(""),
            "allow_output_switching": en.and_then(|t| t.get("allow_output_switching")).and_then(|v| v.as_bool()).unwrap_or(false),
            "self_powered_rail": en_wan.and_then(|t| t.get("self_powered_rail")).and_then(|v| v.as_bool()).unwrap_or(true),
        },
        "lora_mesh": {
            "enabled": lora.and_then(|t| t.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(false),
            "protocol": lora.and_then(|t| t.get("protocol")).and_then(|v| v.as_str()).unwrap_or("meshtastic"),
            "transport": lora.and_then(|t| t.get("transport")).and_then(|v| v.as_str()).unwrap_or("serial"),
            "endpoint": lora.and_then(|t| t.get("endpoint")).and_then(|v| v.as_str()).unwrap_or(""),
            "max_channel_util_pct": lora.and_then(|t| t.get("max_channel_util_pct")).and_then(|v| v.as_float()).unwrap_or(20.0),
            "micro_rpc_enabled": lora.and_then(|t| t.get("micro_rpc_enabled")).and_then(|v| v.as_bool()).unwrap_or(false),
            "antenna_confirmed": lora.and_then(|t| t.get("antenna_confirmed")).and_then(|v| v.as_bool()).unwrap_or(false),
        },
    })
}

pub async fn serve_setup(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::SETUP_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

pub async fn get_setup_status(State(st): State<Arc<DaemonState>>) -> Json<Value> {
    let manifest = st.manifest();
    let peers = st.peers.read().clone();
    let (system, network, tailscale, ssh, buses, config) =
        tokio::task::spawn_blocking(|| {
            (
                probe_system_info(),
                probe_network(),
                probe_tailscale(),
                probe_ssh_keys(),
                probe_buses(),
                sanitized_config_summary(),
            )
        })
        .await
        .unwrap_or_default();

    Json(json!({
        "ok": true,
        "system": system,
        "network": network,
        "tailscale": tailscale,
        "ssh": ssh,
        "buses": buses,
        "config": config,
        "manifest": manifest,
        "peers": peers,
    }))
}

pub async fn post_setup_verify(headers: HeaderMap, body: Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body.0) {
        return resp;
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

fn os_ctl_response(subcmd: &'static str, payload: Option<Value>) -> Response {
    match run_os_ctl(subcmd, payload.as_ref()) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

pub async fn post_wifi_scan(headers: HeaderMap, body: Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body.0) {
        return resp;
    }
    tokio::task::spawn_blocking(|| os_ctl_response("wifi-scan", None))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_wifi_connect(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(move || os_ctl_response("wifi-connect", Some(body)))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_tailscale_install(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(|| os_ctl_response("tailscale-install", None))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_tailscale_login(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(move || os_ctl_response("tailscale-login", Some(body)))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_tailscale_logout(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(|| os_ctl_response("tailscale-down", None))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_ssh_add_key(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    let raw_key = body.get("public_key").and_then(|v| v.as_str()).unwrap_or("");
    let valid = match validate_ssh_pubkey(raw_key) {
        Ok(k) => k,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e })))
                .into_response();
        }
    };
    let Some(path) = ssh_auth_keys_path() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "HOME is not set" })),
        )
            .into_response();
    };
    let res = (|| -> Result<bool, String> {
        let dir = path.parent().ok_or("invalid authorized_keys path")?;
        fs::create_dir_all(dir).map_err(|e| format!("create .ssh failed: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        let existing = fs::read_to_string(&path).unwrap_or_default();
        if existing.lines().any(|l| l.trim() == valid) {
            return Ok(false);
        }
        let mut next = existing;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(&valid);
        next.push('\n');
        fs::write(&path, next).map_err(|e| format!("write authorized_keys failed: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(true)
    })();
    match res {
        Ok(added) => (StatusCode::OK, Json(json!({ "ok": true, "added": added }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

pub async fn post_set_hostname(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    let raw = body.get("hostname").and_then(|v| v.as_str()).unwrap_or("");
    let valid = match validate_hostname(raw) {
        Ok(h) => h,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e })))
                .into_response();
        }
    };
    let payload = json!({ "hostname": valid });
    let os_res = tokio::task::spawn_blocking(move || run_os_ctl("set-hostname", Some(&payload)))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    if let Err(e) = os_res {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response();
    }
    let patch = json!({ "hostname": valid });
    if let Err(e) = save_toml_patch(&patch) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response();
    }
    (StatusCode::OK, Json(json!({ "ok": true, "hostname": valid }))).into_response()
}

pub async fn post_ble_scan(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(|| os_ctl_response("ble-scan", None))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_config_save(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    match save_toml_patch(&body) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

pub async fn post_reboot(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(|| os_ctl_response("reboot", None))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_os_update_check(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(|| os_ctl_response("os-update-check", None))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

pub async fn post_os_update_apply(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(resp) = check_auth(&headers, &body) {
        return resp;
    }
    tokio::task::spawn_blocking(|| os_ctl_response("os-update-apply", None))
        .await
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":e.to_string()}))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_and_fail_closed_token() {
        assert!(ct_eq(b"HRPC-ABCD-1234", b"HRPC-ABCD-1234"));
        assert!(!ct_eq(b"HRPC-ABCD-1234", b"HRPC-ABCD-1235"));
        assert!(!ct_eq(b"HRPC-ABCD", b"HRPC-ABCD-1234"));
        assert!(verify_token_against(None, "anything").is_err());
        assert!(verify_token_against(Some("   "), "   ").is_err());
        assert!(verify_token_against(Some("HRPC-1111-2222"), "HRPC-1111-3333").is_err());
        assert!(verify_token_against(Some("HRPC-1111-2222\n"), "HRPC-1111-2222").is_ok());
    }

    #[test]
    fn validates_ssh_keys_and_hostnames() {
        let good = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl test@host";
        assert!(validate_ssh_pubkey(good).is_ok());
        assert!(validate_ssh_pubkey(&format!("{good}\ncommand=\"id\"")).is_err());
        assert!(validate_ssh_pubkey("ssh-dss AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl").is_err());
        assert!(validate_ssh_pubkey("ssh-ed25519 short").is_err());

        assert_eq!(validate_hostname("HRPC-RPi-01").unwrap(), "hrpc-rpi-01");
        assert!(validate_hostname("-bad").is_err());
        assert!(validate_hostname("bad_host").is_err());
        assert!(validate_hostname("bad;rm -rf /").is_err());
    }

    #[test]
    fn patch_toml_preserves_safety_invariants() {
        let base = r#"
[node]
name = "hrpc-rpi"
[slots]
standby_mode = "cold"
"#;
        let out = patch_hrpc_toml(
            base,
            &json!({
                "standby_mode": "warm",
                "energy": {
                    "enabled": true,
                    "transport": "auto",
                    "host": "192.168.0.50",
                    "allow_output_switching": false,
                    "self_powered_rail": true
                },
                "lora_mesh": {
                    "enabled": true,
                    "protocol": "meshtastic",
                    "transport": "serial",
                    "endpoint": "/dev/ttyACM0",
                    "antenna_confirmed": false
                }
            }),
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&out).unwrap();
        assert_eq!(parsed["slots"]["standby_mode"].as_str(), Some("warm"));
        assert_eq!(parsed["modules"]["library"]["library_host"].as_bool(), Some(false));
        assert_eq!(parsed["modules"]["energy"]["allow_output_switching"].as_bool(), Some(false));
        assert_eq!(parsed["modules"]["energy"]["wan_backup"]["self_powered_rail"].as_bool(), Some(true));
        assert_eq!(parsed["modules"]["lora_mesh"]["antenna_confirmed"].as_bool(), Some(false));
    }
}
