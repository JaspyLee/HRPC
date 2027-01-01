//! Ultra-lightweight, zero-JS, LoRa-native micro-portal (`/m`, `/m.txt`, `/m/nodes.txt`, `POST /m/send`).
//!
//! Pure Rust with zero extra dependencies â€” compiles and serves even with `--no-default-features --features rpi-minimal`.

use crate::DaemonState;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use hrpc_proto::NodeManifest;
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_BEACON_BYTES: usize = 220;

fn call_mod(st: &DaemonState, method: &str) -> Option<Value> {
    let resp = st.modules.dispatch_rpc(method, json!({}));
    if resp.ok { Some(resp.result) } else { None }
}

fn trunc_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn decode_hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    Some((hex(hi)? << 4) | hex(lo)?)
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Some(b) = decode_hex_byte(bytes[i + 1], bytes[i + 2]) {
                    out.push(b);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_form_urlencoded(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (url_decode(k), url_decode(v))
        })
        .collect()
}

fn short_tier(raw: &str) -> &str {
    match raw {
        "tier1_grid_surplus" => "T1",
        "tier2_conserve" => "T2",
        "tier3_essential" => "T3",
        "tier4a_dc_wan_lora" => "T4a",
        "tier4b_survival_beacon" => "T4b",
        _ => "?",
    }
}

fn short_wan(raw: &str) -> &str {
    match raw {
        "grid_up" => "GridOK",
        "outage_fiber_active" => "FiberOK",
        "outage_fiber_dead" => "FiberDEAD",
        _ => "?",
    }
}

fn format_beacon_txt(
    node_name: &str,
    rss_bytes: u64,
    energy: Option<&Value>,
    lora: Option<&Value>,
    net: Option<&Value>,
) -> String {
    let rss_mb = (rss_bytes as f64 / (1024.0 * 1024.0)).round() as u64;
    let mut parts = vec![format!("HRPC {node_name} {rss_mb}MB")];

    if let Some(en) = energy {
        if let Some(snap) = en.get("snapshot").filter(|v| v.is_object()) {
            let soc = snap.get("soc_pct").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
            let wh = snap.get("remaining_wh").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
            let dc = snap.get("dc_output_w").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
            let ac = snap.get("ac_output_w").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
            let pv = snap.get("pv_input_w").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
            let grid = if snap.get("grid_present").and_then(|v| v.as_bool()).unwrap_or(false) {
                "ON"
            } else {
                "OFF"
            };
            let tier = short_tier(en.get("tier").and_then(|v| v.as_str()).unwrap_or(""));
            let mut seg = format!("EL300 {soc}% {wh}Wh DC:{dc}W");
            if ac > 0 {
                seg.push_str(&format!(" AC:{ac}W"));
            }
            if pv > 0 {
                seg.push_str(&format!(" PV:{pv}W"));
            }
            seg.push_str(&format!(" G:{grid} {tier}"));
            parts.push(seg);
        } else {
            parts.push("EL300 --".to_string());
        }
    }

    if let Some(lr) = lora {
        let id = lr.get("my_node_id").and_then(|v| v.as_str()).unwrap_or("?");
        let n = lr.get("neighbor_count").and_then(|v| v.as_u64()).unwrap_or(0);
        let rx = lr.get("packets_rx").and_then(|v| v.as_u64()).unwrap_or(0);
        let util = lr
            .get("channel_utilization_pct")
            .and_then(|v| v.as_f64())
            .map(|u| format!("U:{}%", u.round() as i64))
            .unwrap_or_else(|| "U:--".into());
        let tx = if lr.get("tx_enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
            "TX"
        } else {
            "RX"
        };
        let conn = if lr.get("connected").and_then(|v| v.as_bool()).unwrap_or(false) {
            ""
        } else {
            "OFF "
        };
        parts.push(format!("{conn}G3 {id} {n}n {rx}rx {util} {tx}"));
    }

    if let Some(en) = energy {
        let wan = short_wan(en.get("wan_state").and_then(|v| v.as_str()).unwrap_or(""));
        parts.push(format!("WAN:{wan}"));
    } else if let Some(ns) = net {
        let up = if ns.get("wan_ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            "OK"
        } else {
            "DOWN"
        };
        parts.push(format!("WAN:{up}"));
    }

    let joined = parts.join(" | ");
    trunc_utf8(&joined, MAX_BEACON_BYTES).to_string()
}

fn append_os_update_token(base: &str, wire: Option<&Value>) -> String {
    let Some(osu) = wire.and_then(|w| w.get("os_updates")).filter(|v| v.is_object()) else {
        return base.to_string();
    };
    let pending = osu.get("pending_count").and_then(|v| v.as_u64()).unwrap_or(0);
    let sec = osu.get("security_count").and_then(|v| v.as_u64()).unwrap_or(0);
    let reb = osu.get("reboot_required").and_then(|v| v.as_bool()).unwrap_or(false);
    if pending == 0 && !reb {
        return base.to_string();
    }
    let tok = if sec > 0 {
        format!("OS:{sec}s/{pending}u{}", if reb { "!" } else { "" })
    } else if pending > 0 {
        format!("OS:{pending}u{}", if reb { "!" } else { "" })
    } else {
        "OS:REB!".to_string()
    };
    let joined = format!("{base} | {tok}");
    trunc_utf8(&joined, MAX_BEACON_BYTES).to_string()
}

fn format_nodes_txt(nodes_res: Option<&Value>, limit: usize) -> String {
    let Some(arr) = nodes_res
        .and_then(|v| v.get("nodes"))
        .and_then(|v| v.as_array())
    else {
        return "no lora_mesh nodes\n".to_string();
    };
    if arr.is_empty() {
        return "0 nodes\n".to_string();
    }
    let mut out = String::new();
    for n in arr.iter().take(limit) {
        let id = n.get("id_hex").and_then(|v| v.as_str()).unwrap_or("?");
        let raw_name = n
            .get("short_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| n.get("long_name").and_then(|v| v.as_str()))
            .unwrap_or("-");
        let clean_name = raw_name.replace(['\n', '\r'], " ");
        let name = trunc_utf8(clean_name.trim(), 10);
        let hops = n
            .get("hops_away")
            .and_then(|v| v.as_u64())
            .map(|h| format!("h:{h}"))
            .unwrap_or_else(|| "h:?".into());
        let rssi = n
            .get("rssi")
            .and_then(|v| v.as_i64())
            .map(|r| format!("{r}dBm"))
            .unwrap_or_else(|| "--".into());
        let snr = n
            .get("snr")
            .and_then(|v| v.as_f64())
            .map(|s| format!("{s:+.1}dB"))
            .unwrap_or_else(|| "--".into());
        let pos = n
            .get("position")
            .and_then(|p| {
                let lat = p.get("lat")?.as_f64()?;
                let lon = p.get("lon")?.as_f64()?;
                Some(format!(" {lat:.2},{lon:.2}"))
            })
            .unwrap_or_default();
        out.push_str(&format!("{id} {name:<10} {hops} {rssi:>6} {snr:>6}{pos}\n"));
    }
    out
}

fn format_uptime(secs: u64) -> String {
    if secs >= 86400 {
        format!("{}d{}h", secs / 86400, (secs % 86400) / 3600)
    } else if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

fn render_lite_html(
    manifest: &NodeManifest,
    energy: Option<&Value>,
    lora: Option<&Value>,
    nodes: Option<&Value>,
    msgs: Option<&Value>,
    notice: Option<(&str, bool)>,
) -> String {
    let rss_mb = manifest.rss_bytes as f64 / (1024.0 * 1024.0);
    let up = format_uptime(manifest.uptime_secs);
    let mut h = String::with_capacity(2800);
    h.push_str(
        "<!doctype html><html lang=en><head><meta charset=utf-8>\
<meta name=viewport content=\"width=device-width,initial-scale=1\">\
<title>HRPC /m</title>\
<style>body{background:#060913;color:#eef2ff;font:12.5px/1.38 monospace;margin:8px;max-width:680px}\
a{color:#7dd3fc}pre{background:#0d1426;border:1px solid #24304d;padding:6px;overflow-x:auto;margin:4px 0}\
input,button{background:#0d1426;color:#eef2ff;border:1px solid #35476e;padding:4px 6px;font:inherit}\
button{background:#16324f}b{color:#38bdf8}.ok{color:#6ee7b7}.er{color:#fda4af}</style></head><body>",
    );

    h.push_str(&format!(
        "<div><b>{}</b> {:.1}MB up:{} | <a href=/m>R</a> <a href=/m/ai>AI</a> <a href=/m.txt>txt</a> <a href=/m/nodes.txt>nodes</a> <a href=/mesh>Full</a> <a href=/setup>Setup</a></div>",
        escape_html(&manifest.hostname),
        rss_mb,
        up
    ));

    if let Some((msg, ok)) = notice {
        let cls = if ok { "ok" } else { "er" };
        h.push_str(&format!("<div class={cls}>{}</div>", escape_html(msg)));
    }

    h.push_str("<pre>");
    if let Some(en) = energy {
        if let Some(snap) = en.get("snapshot").filter(|v| v.is_object()) {
            let soc = snap.get("soc_pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let wh = snap.get("remaining_wh").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let ac_in = snap.get("ac_input_w").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let pv = snap.get("pv_input_w").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let ac = snap.get("ac_output_w").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let dc = snap.get("dc_output_w").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let grid = if snap.get("grid_present").and_then(|v| v.as_bool()).unwrap_or(false) {
                "ON"
            } else {
                "OFF"
            };
            let tier = short_tier(en.get("tier").and_then(|v| v.as_str()).unwrap_or(""));
            let wan = short_wan(en.get("wan_state").and_then(|v| v.as_str()).unwrap_or(""));
            h.push_str(&format!(
                "EL300 {soc:.0}% {wh:.0}Wh G:{grid} {tier} WAN:{wan}\nIN  AC:{ac_in:.0}W PV:{pv:.0}W | OUT AC:{ac:.0}W DC:{dc:.0}W\n"
            ));
        } else {
            h.push_str("EL300 awaiting poll\n");
        }
    } else {
        h.push_str("EL300 not active\n");
    }

    if let Some(lr) = lora {
        let id = lr.get("my_node_id").and_then(|v| v.as_str()).unwrap_or("?");
        let st_lbl = if lr.get("connected").and_then(|v| v.as_bool()).unwrap_or(false) {
            "UP"
        } else {
            "DOWN"
        };
        let n = lr.get("neighbor_count").and_then(|v| v.as_u64()).unwrap_or(0);
        let rx = lr.get("packets_rx").and_then(|v| v.as_u64()).unwrap_or(0);
        let tx = lr.get("packets_tx").and_then(|v| v.as_u64()).unwrap_or(0);
        let util = lr
            .get("channel_utilization_pct")
            .and_then(|v| v.as_f64())
            .map(|u| format!("{u:.1}%"))
            .unwrap_or_else(|| "--".into());
        let armed = if lr.get("tx_enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
            "TX"
        } else {
            "RX-ONLY"
        };
        h.push_str(&format!(
            "G3 {} {st_lbl} {n}n {rx}rx/{tx}tx U:{util} {armed}",
            escape_html(id)
        ));
    } else {
        h.push_str("G3 not active");
    }
    h.push_str("</pre>");

    h.push_str("<b>Nodes</b><pre>");
    h.push_str(&escape_html(format_nodes_txt(nodes, 8).trim_end()));
    h.push_str("</pre>");

    h.push_str("<b>Messages</b><pre>");
    let msg_arr = msgs
        .and_then(|v| v.get("messages"))
        .and_then(|v| v.as_array());
    if let Some(arr) = msg_arr
        && !arr.is_empty()
    {
        let start = arr.len().saturating_sub(8);
        for m in &arr[start..] {
            let dir = if m.get("outgoing").and_then(|v| v.as_bool()).unwrap_or(false) {
                ">"
            } else {
                "<"
            };
            let from = m
                .get("from_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| m.get("from_id").and_then(|v| v.as_str()))
                .unwrap_or("?");
            let txt = m.get("text").and_then(|v| v.as_str()).unwrap_or("");
            h.push_str(&format!(
                "{dir}{} {}\n",
                escape_html(trunc_utf8(from, 10)),
                escape_html(trunc_utf8(txt, 80))
            ));
        }
    } else {
        h.push_str("none");
    }
    h.push_str("</pre>");

    h.push_str(
        "<form method=post action=/m/send>\
<input name=to size=9 placeholder=!id/all> \
<input name=ch type=number min=0 max=7 value=0 style=width:3.2em> \
<input name=text maxlength=228 placeholder=msg style=width:52%> \
<button type=submit>Send</button></form>",
    );
    if let Some(em) = manifest.modules.iter().find(|m| m.id == "energy") {
        let (val, lbl) = if em.enabled { ("0", "Pause EL300") } else { ("1", "Resume EL300") };
        h.push_str(&format!(
            "<form method=post action=/m/energy style=margin-top:6px>\
<input type=hidden name=enabled value={val}>\
<button type=submit>{lbl}</button></form>"
        ));
    }
    h.push_str("</body></html>");
    h
}

pub async fn serve_beacon_txt(State(st): State<Arc<DaemonState>>) -> Response {
    let manifest = st.manifest();
    let energy = call_mod(&st, "energy.status");
    let lora = call_mod(&st, "lora_mesh.status");
    let net = call_mod(&st, "net_sentinel.status");
    let wire = call_mod(&st, "wire.status");
    let base = format_beacon_txt(
        &manifest.hostname,
        manifest.rss_bytes,
        energy.as_ref(),
        lora.as_ref(),
        net.as_ref(),
    );
    let txt = append_os_update_token(&base, wire.as_ref());
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        txt,
    )
        .into_response()
}

pub async fn serve_nodes_txt(State(st): State<Arc<DaemonState>>) -> Response {
    let nodes = call_mod(&st, "lora_mesh.nodes");
    let txt = format_nodes_txt(nodes.as_ref(), 16);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        txt,
    )
        .into_response()
}

pub async fn serve_lite_html(State(st): State<Arc<DaemonState>>) -> Response {
    let manifest = st.manifest();
    let energy = call_mod(&st, "energy.status");
    let lora = call_mod(&st, "lora_mesh.status");
    let nodes = call_mod(&st, "lora_mesh.nodes");
    let msgs = call_mod(&st, "lora_mesh.messages");
    let html = render_lite_html(
        &manifest,
        energy.as_ref(),
        lora.as_ref(),
        nodes.as_ref(),
        msgs.as_ref(),
        None,
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

pub async fn post_lite_send(State(st): State<Arc<DaemonState>>, body: Bytes) -> Response {
    let form_str = String::from_utf8_lossy(&body);
    let pairs = decode_form_urlencoded(&form_str);
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.trim().to_string())
            .unwrap_or_default()
    };
    let to_raw = get("to");
    let ch: u64 = get("ch").parse().unwrap_or(0).min(7);
    let text = get("text");

    let mut params = json!({ "text": text, "channel": ch });
    if !to_raw.is_empty() && !to_raw.eq_ignore_ascii_case("all") && to_raw != "^all" {
        params["to"] = json!(to_raw);
    }

    let resp = st.modules.dispatch_rpc("lora_mesh.send_text", params);
    let notice = if resp.ok {
        let pid = resp
            .result
            .get("packet_id")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        (format!("Sent pkt #{pid}"), true)
    } else {
        (
            resp.error.unwrap_or_else(|| "TX failed".to_string()),
            false,
        )
    };

    let manifest = st.manifest();
    let energy = call_mod(&st, "energy.status");
    let lora = call_mod(&st, "lora_mesh.status");
    let nodes = call_mod(&st, "lora_mesh.nodes");
    let msgs = call_mod(&st, "lora_mesh.messages");
    let html = render_lite_html(
        &manifest,
        energy.as_ref(),
        lora.as_ref(),
        nodes.as_ref(),
        msgs.as_ref(),
        Some((&notice.0, notice.1)),
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

// =========================================================================
// Lite /m/ai <-> LMChat Mesh AI Command Window (zero-JS, rpi-minimal safe)
// =========================================================================

pub const MAX_MESH_AI_BRIEF_BYTES: usize = 195;

#[derive(Debug, Clone)]
pub struct MeshAiEntry {
    pub prompt: String,
    pub brief: String,
    pub model: String,
    pub llm_host: String,
    pub trace: Vec<String>,
    pub relayed: bool,
}

#[derive(Debug, Clone)]
pub struct FleetLlmTarget {
    pub host_label: String,
    pub base_v1_url: String,
    pub model: String,
}

pub fn strip_think_tags(raw: &str) -> String {
    let mut s = raw.to_string();
    // Strip Qwen/DeepSeek <think>...</think> blocks (closed or unclosed).
    loop {
        let Some(start) = s.find("<think>") else {
            break;
        };
        if let Some(rel_end) = s[start..].find("</think>") {
            let end = start + rel_end + "</think>".len();
            s.replace_range(start..end, "");
        } else {
            s.truncate(start);
            break;
        }
    }
    // Strip Gemma-4 <|channel>thought...<channel|> blocks (closed or unclosed).
    loop {
        let Some(start) = s.find("<|channel>thought") else {
            break;
        };
        if let Some(rel_end) = s[start..].find("<channel|>") {
            let end = start + rel_end + "<channel|>".len();
            s.replace_range(start..end, "");
        } else {
            s.truncate(start);
            break;
        }
    }
    // Strip stray closing tags if present.
    s = s.replace("</think>", "").replace("<channel|>", "");
    // Strip leading plain-text "Thinking Process:" preamble if followed by a clear final answer separator.
    let trimmed = s.trim_start();
    if trimmed.starts_with("Thinking Process:") {
        for sep in ["\n\nFinal Answer:", "\nFinal Answer:", "\n\nAnswer:", "\n\n---", "\n\n* ", "\n\n- "] {
            if let Some(idx) = trimmed.rfind(sep) {
                let tail = trimmed[idx + sep.len()..].trim();
                if !tail.is_empty() {
                    return if sep.contains("* ") || sep.contains("- ") {
                        trimmed[idx + 2..].trim().to_string()
                    } else {
                        tail.to_string()
                    };
                }
            }
        }
    }
    s.trim().to_string()
}

pub fn compact_lora_brief(raw: &str) -> String {
    let cleaned = strip_think_tags(raw);
    let single_line: String = cleaned
        .replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    trunc_utf8(&single_line, MAX_MESH_AI_BRIEF_BYTES).to_string()
}

pub fn parse_tool_call(raw: &str) -> Option<(String, String, Value)> {
    let cleaned = strip_think_tags(raw);
    let start = cleaned.find('{')?;
    let end = cleaned.rfind('}')?;
    if end <= start {
        return None;
    }
    let val: Value = serde_json::from_str(&cleaned[start..=end]).ok()?;
    let tool = val.get("tool").or_else(|| val.get("cmd"))?;
    let target = tool
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("local")
        .trim()
        .to_string();
    let method = tool
        .get("method")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    let params = tool.get("params").cloned().unwrap_or_else(|| json!({}));
    Some((target, method, params))
}

pub fn is_allowed_ai_rpc(method: &str, params: &Value, allow_actions: bool) -> Result<(), String> {
    let m = method.trim();
    const READ_ALLOW: &[&str] = &[
        "telemetry.snapshot",
        "power.status",
        "energy.status",
        "lora_mesh.status",
        "lora_mesh.nodes",
        "lora_mesh.messages",
        "asus_updates.status",
        "nvidia_updates.status",
        "lvfs_updates.status",
        "bazzite_updates.status",
        "macos_updates.status",
        "mac_gaming.status",
        "oem_updates.status",
        "update.status",
        "wire.status",
        "wire.feed",
        "ai.status",
        "lmrunner.status",
        "net_sentinel.status",
        "wake_broker.status",
        "ble_beacon.status",
        "kb.status",
        "kb.snapshot",
        "kb.insights",
        "modules.list",
        "ops.status",
    ];
    if READ_ALLOW.contains(&m) {
        return Ok(());
    }
    if !allow_actions {
        return Err(format!("'{m}' blocked: actions disabled for this query"));
    }
    match m {
        "tuning.set_mode" => {
            let mode = params.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(
                mode.to_ascii_lowercase().as_str(),
                "silent" | "balanced" | "turbo"
            ) {
                Ok(())
            } else {
                Err("tuning.set_mode only allows silent|balanced|turbo".into())
            }
        }
        "ops.keep_awake" | "ai.comfy_stop" | "ai.comfy_free" | "lmrunner.stop_all_llm"
        | "wake_broker.wake" | "wire.emit" => Ok(()),
        _ => Err(format!("'{m}' is denied by Mesh AI safety policy")),
    }
}

async fn execute_ai_fleet_command(
    st: &DaemonState,
    target: &str,
    method: &str,
    params: Value,
    allow_actions: bool,
) -> String {
    let mut safe_params = params;
    if method == "wire.emit"
        && let Some(obj) = safe_params.as_object_mut()
    {
        obj.insert("priority".into(), json!("notice"));
    }
    if let Err(e) = is_allowed_ai_rpc(method, &safe_params, allow_actions) {
        return json!({ "ok": false, "error": e }).to_string();
    }
    let is_local = target.is_empty()
        || target.eq_ignore_ascii_case("local")
        || target.eq_ignore_ascii_case(&st.hostname)
        || target == st.node_id;

    let resp = if is_local {
        if method == "modules.list" {
            let mods = st.modules.list_statuses();
            hrpc_proto::RpcResponse::ok(serde_json::to_value(mods).unwrap_or(Value::Null))
        } else if method == "kb.status" {
            hrpc_proto::RpcResponse::ok(st.fleet_kb.status_json())
        } else if method == "kb.insights" {
            hrpc_proto::RpcResponse::ok(st.fleet_kb.insights_json())
        } else if method == "kb.snapshot" {
            let tier = safe_params.get("tier").and_then(|v| v.as_str()).unwrap_or("micro");
            let topics = safe_params.get("topics").and_then(|v| v.as_str()).unwrap_or("all");
            hrpc_proto::RpcResponse::ok(st.fleet_kb.snapshot_json(tier, topics))
        } else {
            let mgr = Arc::clone(&st.modules);
            let m_owned = method.to_string();
            tokio::task::spawn_blocking(move || mgr.dispatch_rpc(&m_owned, safe_params))
                .await
                .unwrap_or_else(|e| hrpc_proto::RpcResponse::err(format!("join: {e}")))
        }
    } else {
        hrpc_mesh::forward_rpc(&st.peers, target, method, safe_params).await
    };

    let raw = if resp.ok {
        serde_json::to_string(&resp.result).unwrap_or_else(|_| "{}".into())
    } else {
        json!({ "ok": false, "error": resp.error }).to_string()
    };
    trunc_utf8(&raw, 1200).to_string()
}

pub async fn discover_fleet_llm(st: &DaemonState) -> Option<FleetLlmTarget> {
    let local_mods = st.modules.list_statuses();
    let has_local_lmrunner = local_mods
        .iter()
        .any(|m| m.id == "lmrunner" && m.enabled && m.capabilities.iter().any(|c| c == "openai_compat"));
    let has_local_macos_ai = local_mods
        .iter()
        .any(|m| m.id == "macos_ai" && m.enabled && m.capabilities.iter().any(|c| c == "openai_compat"));
    let (host_label, base_v1_url) = if has_local_lmrunner {
        (
            st.hostname.clone(),
            "http://127.0.0.1:7472/proxy/openai/v1".to_string(),
        )
    } else if has_local_macos_ai {
        (
            st.hostname.clone(),
            "http://127.0.0.1:7472/proxy/macos_ai/v1".to_string(),
        )
    } else {
        let peers = st.peers.read();
        let peer = peers
            .iter()
            .find(|p| {
                p.online
                    && p.capabilities.iter().any(|c| c == "openai_compat")
                    && p.modules.iter().any(|m| m.id == "lmrunner" && m.enabled)
            })
            .or_else(|| {
                peers
                    .iter()
                    .find(|p| p.online && p.capabilities.iter().any(|c| c == "openai_compat"))
            })?
            .clone();
        let port = if peer.port == 0 { 7472 } else { peer.port };
        let use_macos_ai = peer
            .modules
            .iter()
            .any(|m| m.id == "macos_ai" && m.enabled && m.capabilities.iter().any(|c| c == "openai_compat"))
            && !peer.modules.iter().any(|m| m.id == "lmrunner" && m.enabled);
        let suffix = if use_macos_ai {
            "proxy/macos_ai/v1"
        } else {
            "proxy/openai/v1"
        };
        (peer.name, format!("http://{}:{port}/{suffix}", peer.address))
    };

    let model = match st
        .proxy_client
        .get(format!("{base_v1_url}/models"))
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| {
                v.get("data")?
                    .as_array()?
                    .first()?
                    .get("id")?
                    .as_str()
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "default".into()),
        _ => "default".into(),
    };

    Some(FleetLlmTarget {
        host_label,
        base_v1_url,
        model,
    })
}

pub async fn run_mesh_ai_agent(
    st: &DaemonState,
    user_prompt: &str,
    allow_actions: bool,
) -> Result<MeshAiEntry, String> {
    let llm = discover_fleet_llm(st)
        .await
        .ok_or_else(|| "No active OpenAI-compatible LLM runner found on fleet".to_string())?;

    let mut peer_lines = vec![format!("- {} (local, {})", st.hostname, hrpc_hal::os_name())];
    for p in st.peers.read().iter().filter(|p| p.online) {
        let mods: Vec<&str> = p
            .modules
            .iter()
            .filter(|m| m.enabled)
            .map(|m| m.id.as_str())
            .collect();
        peer_lines.push(format!("- {} ({}) [{}]", p.name, p.os, mods.join(",")));
    }

    let kb_micro = st.fleet_kb.render_text("micro", "all");
    let kb_block = if kb_micro.is_empty() {
        String::new()
    } else {
        format!("\nLive Fleet KB (explicit key=value units):\n{kb_micro}\n")
    };
    let sys_prompt = format!(
        "You are HRPC Mesh AI over an ultra-low-bandwidth LoRa link.\n\
Online fleet nodes:\n{}\n{}\
Allowed read RPCs: kb.status, kb.snapshot, kb.insights, telemetry.snapshot, power.status, energy.status, lora_mesh.status, lora_mesh.nodes, asus_updates.status, nvidia_updates.status, lvfs_updates.status, bazzite_updates.status, macos_updates.status, mac_gaming.status, oem_updates.status, update.status, wire.status, wire.feed, ai.status, lmrunner.status, modules.list, ops.status.\n\
{}\n\
RULES:\n\
1) To inspect a node or run an allowed command, reply ONLY with JSON: {{\"tool\":{{\"target\":\"<node_name|local>\",\"method\":\"<rpc>\",\"params\":{{}}}}}}\n\
2) Otherwise reply with a concise telegraphic plain-text brief STRICTLY <= 195 bytes (no markdown, no backticks).",
        peer_lines.join("\n"),
        kb_block,
        if allow_actions {
            "Allowed safe actions: tuning.set_mode(silent|balanced|turbo), ops.keep_awake, ai.comfy_stop, ai.comfy_free, lmrunner.stop_all_llm, wake_broker.wake, wire.emit."
        } else {
            "Actions are disabled (read-only mode)."
        }
    );

    let mut messages = vec![
        json!({ "role": "system", "content": sys_prompt }),
        json!({ "role": "user", "content": user_prompt }),
    ];
    let mut trace = Vec::new();
    let chat_url = format!("{}/chat/completions", llm.base_v1_url);

    for _step in 0..4 {
        let resp = st
            .proxy_client
            .post(&chat_url)
            .timeout(std::time::Duration::from_secs(60))
            .json(&json!({
                "model": llm.model,
                "messages": messages,
                "max_tokens": 1024,
                "temperature": 0.2,
                "stream": false,
                "chat_template_kwargs": { "enable_thinking": false }
            }))
            .send()
            .await
            .map_err(|e| format!("LLM request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("LLM HTTP {}", resp.status().as_u16()));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("LLM JSON parse: {e}"))?;
        let content = body
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if let Some((target, method, params)) = parse_tool_call(&content) {
            let out = execute_ai_fleet_command(st, &target, &method, params, allow_actions).await;
            trace.push(format!("{target}.{method} -> {}", trunc_utf8(&out, 140)));
            messages.push(json!({ "role": "assistant", "content": content }));
            messages.push(json!({
                "role": "user",
                "content": format!("Tool result ({target}.{method}): {out}\nNow reply with the final <= 195 byte brief (or call another tool if needed).")
            }));
            continue;
        }

        let brief = compact_lora_brief(&content);
        if brief.is_empty() {
            return Err("LLM returned empty brief".into());
        }
        return Ok(MeshAiEntry {
            prompt: user_prompt.to_string(),
            brief,
            model: llm.model,
            llm_host: llm.host_label,
            trace,
            relayed: false,
        });
    }

    Err("LLM exceeded max tool steps without producing final brief".into())
}

pub async fn dispatch_lora_text(
    st: &DaemonState,
    to: Option<&str>,
    channel: u64,
    text: &str,
) -> Result<u64, String> {
    let mut params = json!({
        "text": trunc_utf8(text, MAX_MESH_AI_BRIEF_BYTES),
        "channel": channel.min(7),
    });
    if let Some(dest) = to.map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all") && *s != "^all") {
        params["to"] = json!(dest);
    }
    let has_local_lora = st
        .modules
        .list_statuses()
        .iter()
        .any(|m| m.id == "lora_mesh" && m.enabled);
    let resp = if has_local_lora {
        let mgr = Arc::clone(&st.modules);
        tokio::task::spawn_blocking(move || mgr.dispatch_rpc("lora_mesh.send_text", params))
            .await
            .map_err(|e| format!("join: {e}"))?
    } else {
        let lora_peer = st
            .peers
            .read()
            .iter()
            .find(|p| p.online && p.modules.iter().any(|m| m.id == "lora_mesh" && m.enabled))
            .map(|p| p.name.clone())
            .ok_or_else(|| "No active lora_mesh node online".to_string())?;
        hrpc_mesh::forward_rpc(&st.peers, &lora_peer, "lora_mesh.send_text", params).await
    };
    if resp.ok {
        Ok(resp.result.get("packet_id").and_then(|v| v.as_u64()).unwrap_or(0))
    } else {
        Err(resp.error.unwrap_or_else(|| "LoRa TX blocked/failed".into()))
    }
}

fn render_lite_ai_html(
    manifest: &NodeManifest,
    llm: Option<&FleetLlmTarget>,
    lora: Option<&Value>,
    auto_bridge: bool,
    history: &[MeshAiEntry],
    notice: Option<(&str, bool)>,
) -> String {
    let mut h = String::with_capacity(3200);
    h.push_str(
        "<!doctype html><html lang=en><head><meta charset=utf-8>\
<meta name=viewport content=\"width=device-width,initial-scale=1\">\
<title>HRPC /m/ai</title>\
<style>body{background:#060913;color:#eef2ff;font:12.5px/1.38 monospace;margin:8px;max-width:720px}\
a{color:#7dd3fc}pre{background:#0d1426;border:1px solid #24304d;padding:6px;overflow-x:auto;margin:4px 0;white-space:pre-wrap}\
input,button{background:#0d1426;color:#eef2ff;border:1px solid #35476e;padding:5px 7px;font:inherit}\
button{background:#16324f;cursor:pointer}b{color:#38bdf8}.ok{color:#6ee7b7}.er{color:#fda4af}</style></head><body>",
    );
    h.push_str(&format!(
        "<div><b>{} /m/ai</b> | <a href=/m>Lite /m</a> <a href=/mesh>Full /mesh</a> <a href=/m/ai>Refresh</a></div>",
        escape_html(&manifest.hostname)
    ));
    if let Some((msg, ok)) = notice {
        let cls = if ok { "ok" } else { "er" };
        h.push_str(&format!("<div class={cls}>{}</div>", escape_html(msg)));
    }
    let llm_line = match llm {
        Some(t) => format!("LLM: {} @ {}", escape_html(&t.model), escape_html(&t.host_label)),
        None => "LLM: NONE ONLINE".into(),
    };
    let tx_armed = lora
        .and_then(|v| v.get("tx_enabled").and_then(|x| x.as_bool()))
        .unwrap_or(false);
    let lora_line = match lora {
        Some(l) => format!(
            "G3: {} ({})",
            escape_html(l.get("my_node_id").and_then(|v| v.as_str()).unwrap_or("?")),
            if tx_armed { "TX ARMED" } else { "RX-ONLY" }
        ),
        None => "G3: REMOTE/OFF".into(),
    };
    h.push_str(&format!("<pre>{llm_line} | {lora_line}</pre>"));

    h.push_str(
        "<form method=post action=/m/ai/ask style=margin:6px 0>\
<input name=prompt placeholder=\"Ask fleet LLM (e.g. power on Jaspers_PC & EL300)...\" style=width:68% required> \
<label><input type=checkbox name=actions value=1>Act</label> \
<button type=submit>Ask</button></form>",
    );

    h.push_str(&format!(
        "<form method=post action=/m/ai/autobridge style=margin:4px 0>\
<input type=hidden name=enabled value={}> \
<button type=submit>{}</button> <span style=color:#94a3b8>(@ai/?ai LoRa DM auto-reply; requires TX armed)</span></form>",
        if auto_bridge { "0" } else { "1" },
        if auto_bridge { "Disable @ai LoRa Bridge" } else { "Enable @ai LoRa Bridge" }
    ));

    if history.is_empty() {
        h.push_str("<pre>No Mesh AI queries yet.</pre>");
    } else {
        for (idx, item) in history.iter().enumerate() {
            h.push_str("<pre>");
            h.push_str(&format!(
                "Q: {}\nA ({} B | {} @ {}): {}\n",
                escape_html(&item.prompt),
                item.brief.len(),
                escape_html(&item.model),
                escape_html(&item.llm_host),
                escape_html(&item.brief)
            ));
            for t in &item.trace {
                h.push_str(&format!("  [tool] {}\n", escape_html(t)));
            }
            h.push_str("</pre>");
            h.push_str(&format!(
                "<form method=post action=/m/ai/relay style=margin-bottom:8px>\
<input type=hidden name=idx value={idx}> \
<input name=to size=10 placeholder=!id/all> \
<input name=ch type=number min=0 max=7 value=0 style=width:3em> \
<button type=submit>Send Brief to Meshy{}</button></form>",
                if item.relayed { " (Sent)" } else { "" }
            ));
        }
    }
    h.push_str("</body></html>");
    h
}

pub async fn serve_lite_ai_html(State(st): State<Arc<DaemonState>>) -> Response {
    let manifest = st.manifest();
    let llm = discover_fleet_llm(&st).await;
    let lora = call_mod(&st, "lora_mesh.status");
    let auto_b = st.mesh_ai_auto_bridge.load(std::sync::atomic::Ordering::Relaxed);
    let hist = st.mesh_ai_history.lock().unwrap().clone();
    let html = render_lite_ai_html(&manifest, llm.as_ref(), lora.as_ref(), auto_b, &hist, None);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

pub async fn post_lite_ai_ask(State(st): State<Arc<DaemonState>>, body: Bytes) -> Response {
    let form_str = String::from_utf8_lossy(&body);
    let pairs = decode_form_urlencoded(&form_str);
    let prompt = pairs
        .iter()
        .find(|(k, _)| k == "prompt")
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default();
    let allow_actions = pairs.iter().any(|(k, v)| k == "actions" && v == "1");

    let notice = if prompt.is_empty() {
        ("Prompt cannot be empty".to_string(), false)
    } else {
        match run_mesh_ai_agent(&st, &prompt, allow_actions).await {
            Ok(entry) => {
                let b = entry.brief.len();
                let mut hist = st.mesh_ai_history.lock().unwrap();
                hist.insert(0, entry);
                hist.truncate(12);
                (format!("Brief ready ({b}/{MAX_MESH_AI_BRIEF_BYTES} B)"), true)
            }
            Err(e) => (e, false),
        }
    };

    let manifest = st.manifest();
    let llm = discover_fleet_llm(&st).await;
    let lora = call_mod(&st, "lora_mesh.status");
    let auto_b = st.mesh_ai_auto_bridge.load(std::sync::atomic::Ordering::Relaxed);
    let hist = st.mesh_ai_history.lock().unwrap().clone();
    let html = render_lite_ai_html(
        &manifest,
        llm.as_ref(),
        lora.as_ref(),
        auto_b,
        &hist,
        Some((&notice.0, notice.1)),
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

pub async fn post_lite_ai_relay(State(st): State<Arc<DaemonState>>, body: Bytes) -> Response {
    let form_str = String::from_utf8_lossy(&body);
    let pairs = decode_form_urlencoded(&form_str);
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.trim().to_string())
            .unwrap_or_default()
    };
    let idx: usize = get("idx").parse().unwrap_or(0);
    let to = get("to");
    let ch: u64 = get("ch").parse().unwrap_or(0).min(7);

    let brief_opt = st
        .mesh_ai_history
        .lock()
        .unwrap()
        .get(idx)
        .map(|e| e.brief.clone());
    let notice = match brief_opt {
        Some(brief) => match dispatch_lora_text(&st, Some(&to), ch, &brief).await {
            Ok(pid) => {
                if let Some(item) = st.mesh_ai_history.lock().unwrap().get_mut(idx) {
                    item.relayed = true;
                }
                (format!("Relayed brief to Meshy (pkt #{pid})"), true)
            }
            Err(e) => (e, false),
        },
        None => ("No brief at that index".to_string(), false),
    };

    let manifest = st.manifest();
    let llm = discover_fleet_llm(&st).await;
    let lora = call_mod(&st, "lora_mesh.status");
    let auto_b = st.mesh_ai_auto_bridge.load(std::sync::atomic::Ordering::Relaxed);
    let hist = st.mesh_ai_history.lock().unwrap().clone();
    let html = render_lite_ai_html(
        &manifest,
        llm.as_ref(),
        lora.as_ref(),
        auto_b,
        &hist,
        Some((&notice.0, notice.1)),
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

pub async fn post_lite_ai_autobridge(State(st): State<Arc<DaemonState>>, body: Bytes) -> Response {
    let form_str = String::from_utf8_lossy(&body);
    let pairs = decode_form_urlencoded(&form_str);
    let en = pairs.iter().any(|(k, v)| k == "enabled" && v == "1");
    st.mesh_ai_auto_bridge
        .store(en, std::sync::atomic::Ordering::Relaxed);
    let notice = (
        if en {
            "@ai LoRa auto-bridge enabled (still requires TX armed)"
        } else {
            "@ai LoRa auto-bridge disabled"
        },
        true,
    );
    let manifest = st.manifest();
    let llm = discover_fleet_llm(&st).await;
    let lora = call_mod(&st, "lora_mesh.status");
    let hist = st.mesh_ai_history.lock().unwrap().clone();
    let html = render_lite_ai_html(&manifest, llm.as_ref(), lora.as_ref(), en, &hist, Some(notice));
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

pub async fn post_lite_energy_toggle(State(st): State<Arc<DaemonState>>, body: Bytes) -> Response {
    let form_str = String::from_utf8_lossy(&body);
    let pairs = decode_form_urlencoded(&form_str);
    let raw = pairs
        .iter()
        .find(|(k, _)| k == "enabled")
        .map(|(_, v)| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let enable = matches!(raw.as_str(), "1" | "true" | "on" | "yes");
    let mgr = Arc::clone(&st.modules);
    let res = tokio::task::spawn_blocking(move || {
        if enable {
            mgr.enable("energy")
        } else {
            mgr.disable("energy")
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("join error: {e}")));
    let notice = match res {
        Ok(_) => (
            if enable { "EL300 resumed" } else { "EL300 paused" }.to_string(),
            true,
        ),
        Err(e) => (e, false),
    };
    let manifest = st.manifest();
    let energy = if enable { call_mod(&st, "energy.status") } else { None };
    let lora = call_mod(&st, "lora_mesh.status");
    let nodes = call_mod(&st, "lora_mesh.nodes");
    let msgs = call_mod(&st, "lora_mesh.messages");
    let html = render_lite_html(
        &manifest,
        energy.as_ref(),
        lora.as_ref(),
        nodes.as_ref(),
        msgs.as_ref(),
        Some((&notice.0, notice.1)),
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_proto::{HardwareSummary, SlotId, SlotRole, PROTOCOL_VERSION};

    fn sample_manifest() -> NodeManifest {
        NodeManifest {
            protocol_version: PROTOCOL_VERSION,
            node_id: "test".into(),
            hostname: "hrpc-rpi".into(),
            os: "linux".into(),
            arch: "aarch64".into(),
            slot: SlotId::B,
            role: SlotRole::Active,
            daemon_version: "0.1.0".into(),
            pid: 1,
            rss_bytes: 11 * 1024 * 1024,
            uptime_secs: 3720,
            tags: vec![],
            hardware: HardwareSummary::default(),
            modules: vec![],
            update: None,
            fleet_address: None,
            fleet_dns_name: None,
            serve_routes: Default::default(),
            workload_quiesced: false,
            workload_reason: None,
            hub_priority: None,
        }
    }

    #[test]
    fn url_decode_and_html_escape_safety() {
        let pairs = decode_form_urlencoded("to=%213fb5d308&ch=2&text=hi+there%21");
        assert_eq!(pairs[0], ("to".into(), "!3fb5d308".into()));
        assert_eq!(pairs[1], ("ch".into(), "2".into()));
        assert_eq!(pairs[2], ("text".into(), "hi there!".into()));
        assert_eq!(
            escape_html("<script>alert(\"x\" & 'y')</script>"),
            "&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;"
        );
    }

    #[test]
    fn beacon_txt_fits_single_lora_packet() {
        let en = json!({
            "snapshot": {
                "soc_pct": 68.0, "remaining_wh": 2049.8,
                "dc_output_w": 21.0, "ac_output_w": 120.0, "pv_input_w": 340.0,
                "grid_present": false
            },
            "tier": "tier2_conserve",
            "wan_state": "outage_fiber_active"
        });
        let lr = json!({
            "my_node_id": "!3fb5d308", "connected": true, "neighbor_count": 24,
            "packets_rx": 43, "channel_utilization_pct": 20.0, "tx_enabled": false
        });
        let txt = format_beacon_txt("hrpc-rpi", 11 * 1024 * 1024, Some(&en), Some(&lr), None);
        assert!(txt.len() <= MAX_BEACON_BYTES, "len={}", txt.len());
        assert!(txt.contains("EL300 68%"));
        assert!(txt.contains("!3fb5d308"));
        assert!(txt.contains("WAN:FiberOK"));

        // Even with absurdly long node name, UTF-8 boundary truncation stays <= 220 bytes.
        let long_name = "Ã©".repeat(200);
        let clamped = format_beacon_txt(&long_name, 0, Some(&en), Some(&lr), None);
        assert!(clamped.len() <= MAX_BEACON_BYTES);
    }

    #[test]
    fn lite_html_is_tiny_and_zero_js() {
        let en = json!({
            "snapshot": {
                "soc_pct": 68.0, "remaining_wh": 2049.8, "ac_input_w": 0.0,
                "pv_input_w": 0.0, "ac_output_w": 0.0, "dc_output_w": 21.0, "grid_present": false
            },
            "tier": "tier2_conserve",
            "wan_state": "outage_fiber_active"
        });
        let lr = json!({
            "my_node_id": "!3fb5d308", "connected": true, "neighbor_count": 24,
            "packets_rx": 43, "packets_tx": 0, "channel_utilization_pct": 20.0, "tx_enabled": false
        });
        let nodes = json!({
            "nodes": (0..10).map(|i| json!({
                "id_hex": format!("!0000000{i}"), "short_name": format!("N{i}<x>"),
                "hops_away": i % 3, "rssi": -76 - i, "snr": 5.5,
                "position": { "lat": 47.63, "lon": -122.29 }
            })).collect::<Vec<_>>()
        });
        let msgs = json!({
            "messages": (0..10).map(|i| json!({
                "outgoing": i % 2 == 0, "from_name": format!("U{i}"),
                "text": format!("msg {i} <script>bad()</script>")
            })).collect::<Vec<_>>()
        });
        let html = render_lite_html(
            &sample_manifest(),
            Some(&en),
            Some(&lr),
            Some(&nodes),
            Some(&msgs),
            None,
        );
        assert!(!html.to_ascii_lowercase().contains("<script"));
        assert!(!html.contains("N0<x>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.len() < 4096, "html len {} >= 4096", html.len());
    }

    #[test]
    fn ai_allowlist_blocks_dangerous_rpcs() {
        assert!(is_allowed_ai_rpc("power.status", &json!({}), false).is_ok());
        assert!(is_allowed_ai_rpc("energy.status", &json!({}), false).is_ok());
        assert!(is_allowed_ai_rpc("tuning.set_mode", &json!({"mode":"silent"}), false).is_err());
        assert!(is_allowed_ai_rpc("tuning.set_mode", &json!({"mode":"silent"}), true).is_ok());
        assert!(is_allowed_ai_rpc("tuning.set_mode", &json!({"mode":"turbo"}), true).is_ok());
        assert!(is_allowed_ai_rpc("tuning.set_mode", &json!({"mode":"overvolt"}), true).is_err());
        // Hard denylist always rejected even with allow_actions = true
        assert!(is_allowed_ai_rpc("energy.set_ac_output", &json!({}), true).is_err());
        assert!(is_allowed_ai_rpc("lora_mesh.set_tx", &json!({}), true).is_err());
        assert!(is_allowed_ai_rpc("lora_mesh.send_text", &json!({}), true).is_err());
        assert!(is_allowed_ai_rpc("setup.reboot", &json!({}), true).is_err());
        assert!(is_allowed_ai_rpc("update.apply", &json!({}), true).is_err());
    }

    #[test]
    fn strip_think_tags_and_compact_brief() {
        let raw = "<think>long reasoning\nstep 2</think>  EL300: 68% 2050Wh DC:21W | PC: 94W  ";
        let out = compact_lora_brief(raw);
        assert_eq!(out, "EL300: 68% 2050Wh DC:21W | PC: 94W");
        assert!(out.len() <= MAX_MESH_AI_BRIEF_BYTES);

        let huge = "A".repeat(400);
        assert_eq!(compact_lora_brief(&huge).len(), MAX_MESH_AI_BRIEF_BYTES);
    }

    #[test]
    fn strip_think_tags_handles_gemma4_channel_and_qwen_think() {
        let g4 = "<|channel>thought\nchecking nodes...\n<channel|>mac-mini-m4 wall_w=11 cpu_c=38";
        assert_eq!(strip_think_tags(g4), "mac-mini-m4 wall_w=11 cpu_c=38");
        let unclosed_g4 = "ok<|channel>thought\ndangling...";
        assert_eq!(strip_think_tags(unclosed_g4), "ok");
        let preamble = "Thinking Process: analyzing telemetry\n\nFinal Answer: Fleet nominal, 5 online.";
        assert_eq!(strip_think_tags(preamble), "Fleet nominal, 5 online.");
    }

    #[test]
    fn parse_tool_call_json() {
        let msg = "<think>need data</think>{\"tool\":{\"target\":\"Jaspers_PC\",\"method\":\"power.status\",\"params\":{}}}";
        let (target, method, _params) = parse_tool_call(msg).unwrap();
        assert_eq!(target, "Jaspers_PC");
        assert_eq!(method, "power.status");
        assert!(parse_tool_call("EL300 at 68%").is_none());
    }
}
