use super::{badge_pill, GlassPanel, PanelContext, PanelScope};
use crate::client::UiSnapshot;
use crate::layout::{render_modular_grid, TileSpec};
use rust_glass::prelude::*;
use serde_json::Value;

const EXT_COLOR: Color = Color::hex(0xA78BFA);
const CIRCUIT_15A_CONTINUOUS_W: f32 = 1440.0;
const BLUETTI_ELITE_300_USABLE_WH: f32 = 2652.7;

#[derive(Default)]
pub struct FleetPanel {
    mesh_draft_msg: String,
}

#[derive(Debug, Clone)]
pub struct NodePowerSample {
    pub name: String,
    pub os: String,
    pub is_external: bool,
    pub supply: String,
    pub confidence: String,
    pub wall_w: f32,
    pub wall_low_w: f32,
    pub wall_high_w: f32,
    pub useful_load_w: f32,
    pub conversion_loss_w: f32,
    pub battery_dc_w: f32,
    pub session_wh: f32,
    pub daily_kwh: f32,
    pub daily_cost_usd: f32,
}

#[derive(Debug, Clone)]
pub struct FleetPowerSummary {
    pub nominal_wall_w: f32,
    pub envelope_low_w: f32,
    pub envelope_high_w: f32,
    pub rss_minus_w: f32,
    pub rss_plus_w: f32,
    pub likely_low_w: f32,
    pub likely_high_w: f32,
    pub total_useful_load_w: f32,
    pub total_conversion_loss_w: f32,
    pub fleet_efficiency_pct: f32,
    pub total_battery_dc_w: f32,
    pub total_daily_kwh: f32,
    pub total_daily_cost_usd: f32,
    pub total_session_wh: f32,
    pub circuit_15a_pct: f32,
    pub bluetti_300_hours: Option<(f32, f32, f32)>,
    pub confidence_label: &'static str,
}

pub(crate) fn parse_node_power_sample(
    name: String,
    os: String,
    is_external: bool,
    val: &Value,
) -> Option<NodePowerSample> {
    let est = val.get("estimate")?;
    let cfg = val.get("config");
    let bd = est.get("breakdown");

    let wall_w = est.get("wall_w").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0) as f32;
    let wall_low_w = est
        .get("wall_low_w")
        .and_then(|v| v.as_f64())
        .unwrap_or(wall_w as f64)
        .max(0.0) as f32;
    let wall_high_w = est
        .get("wall_high_w")
        .and_then(|v| v.as_f64())
        .unwrap_or(wall_w as f64)
        .max(wall_w as f64) as f32;

    let f32_bd = |k: &str| {
        bd.and_then(|b| b.get(k))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .max(0.0) as f32
    };
    let useful_load_w =
        f32_bd("apu_w") + f32_bd("dgpu_w") + f32_bd("board_and_ram_w") + f32_bd("fans_w") + f32_bd("peripherals_w");
    let conversion_loss_w =
        f32_bd("vrm_loss_w") + f32_bd("psu_loss_w") + f32_bd("cable_and_mobo_loss_w") + f32_bd("outlet_and_cord_loss_w");
    let battery_dc_w = if wall_w <= 0.1 {
        useful_load_w + f32_bd("vrm_loss_w") + f32_bd("cable_and_mobo_loss_w")
    } else {
        0.0
    };

    let supply = cfg
        .and_then(|c| c.get("supply").and_then(|v| v.as_str()))
        .unwrap_or("Unknown")
        .to_string();
    let confidence = est
        .get("confidence")
        .and_then(|v| v.as_str())
        .unwrap_or("Fuzzy")
        .to_string();

    Some(NodePowerSample {
        name,
        os,
        is_external,
        supply,
        confidence,
        wall_w,
        wall_low_w,
        wall_high_w,
        useful_load_w,
        conversion_loss_w,
        battery_dc_w,
        session_wh: est.get("session_wh").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        daily_kwh: est.get("daily_kwh").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        daily_cost_usd: est
            .get("projected_daily_cost_usd")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as f32,
    })
}

impl FleetPowerSummary {
    pub fn compute(samples: &[NodePowerSample]) -> Self {
        let mut nominal_wall_w = 0.0f32;
        let mut envelope_low_w = 0.0f32;
        let mut envelope_high_w = 0.0f32;
        let mut rss_minus_sq = 0.0f32;
        let mut rss_plus_sq = 0.0f32;
        let mut total_useful_load_w = 0.0f32;
        let mut total_conversion_loss_w = 0.0f32;
        let mut total_battery_dc_w = 0.0f32;
        let mut total_daily_kwh = 0.0f32;
        let mut total_daily_cost_usd = 0.0f32;
        let mut total_session_wh = 0.0f32;
        let mut direct_cnt = 0usize;
        let mut fuzzy_cnt = 0usize;

        for s in samples {
            nominal_wall_w += s.wall_w;
            envelope_low_w += s.wall_low_w;
            envelope_high_w += s.wall_high_w;
            let dm = (s.wall_w - s.wall_low_w).max(0.0);
            let dp = (s.wall_high_w - s.wall_w).max(0.0);
            rss_minus_sq += dm * dm;
            rss_plus_sq += dp * dp;
            total_useful_load_w += s.useful_load_w;
            total_conversion_loss_w += s.conversion_loss_w;
            total_battery_dc_w += s.battery_dc_w;
            total_daily_kwh += s.daily_kwh;
            total_daily_cost_usd += s.daily_cost_usd;
            total_session_wh += s.session_wh;
            if s.confidence.to_ascii_lowercase().contains("direct") {
                direct_cnt += 1;
            } else {
                fuzzy_cnt += 1;
            }
        }

        let rss_minus_w = rss_minus_sq.sqrt();
        let rss_plus_w = rss_plus_sq.sqrt();
        let likely_low_w = (nominal_wall_w - rss_minus_w).max(0.0);
        let likely_high_w = nominal_wall_w + rss_plus_w;
        let denom = total_useful_load_w + total_conversion_loss_w;
        let fleet_efficiency_pct = if denom > 0.1 {
            (total_useful_load_w / denom * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let circuit_15a_pct = (nominal_wall_w / CIRCUIT_15A_CONTINUOUS_W * 100.0).clamp(0.0, 999.0);
        let bluetti_300_hours = if nominal_wall_w > 1.0 {
            let nom = BLUETTI_ELITE_300_USABLE_WH / nominal_wall_w;
            let lo = BLUETTI_ELITE_300_USABLE_WH / likely_high_w.max(1.0);
            let hi = if likely_low_w > 1.0 {
                BLUETTI_ELITE_300_USABLE_WH / likely_low_w
            } else {
                nom
            };
            Some((nom, lo, hi))
        } else {
            None
        };
        let confidence_label = match (direct_cnt, fuzzy_cnt) {
            (0, _) => "Fuzzy",
            (_, 0) => "Direct",
            _ => "Mixed Fuzzy",
        };

        Self {
            nominal_wall_w,
            envelope_low_w,
            envelope_high_w,
            rss_minus_w,
            rss_plus_w,
            likely_low_w,
            likely_high_w,
            total_useful_load_w,
            total_conversion_loss_w,
            fleet_efficiency_pct,
            total_battery_dc_w,
            total_daily_kwh,
            total_daily_cost_usd,
            total_session_wh,
            circuit_15a_pct,
            bluetti_300_hours,
            confidence_label,
        }
    }
}

pub(crate) fn collect_power_peers(snap: &UiSnapshot) -> Vec<(String, String)> {
    let current_node_id = snap.manifest.as_ref().map(|m| m.node_id.as_str());
    let mut out = Vec::new();
    for p in &snap.peers {
        if !p.online {
            continue;
        }
        if let (Some(pid), Some(cur)) = (p.node_id.as_deref(), current_node_id)
            && pid == cur
        {
            continue;
        }
        if !snap.is_local()
            && (p.name.eq_ignore_ascii_case(&snap.target)
                || p.address == snap.target
                || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(&snap.target)))
        {
            continue;
        }
        let has_power = p.modules.iter().any(|m| m.id == "power" && m.enabled)
            || (p.modules.is_empty() && p.capabilities.iter().any(|c| c == "wall_estimate"));
        if has_power {
            out.push((p.name.clone(), p.os.clone()));
        }
    }
    out.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
    out
}

#[derive(Debug, Clone)]
pub struct FleetEnergySample {
    pub host_name: String,
    pub is_external: bool,
    pub transport: String,
    pub tier_label: String,
    pub tier_id: String,
    pub wan_label: String,
    pub self_powered_rail: bool,
    pub soc_pct: f32,
    pub capacity_wh: f32,
    pub remaining_wh: f32,
    pub grid_present: bool,
    pub ac_input_w: f32,
    pub pv_input_w: f32,
    pub ac_output_w: f32,
    pub dc_output_w: f32,
    pub net_power_w: f32,
    pub eta_minutes: Option<u32>,
    pub last_error: Option<String>,
}

pub(crate) fn parse_energy_status(
    host_name: String,
    is_external: bool,
    val: &Value,
) -> FleetEnergySample {
    let snap = val.get("snapshot");
    let f = |k: &str| {
        snap.and_then(|s| s.get(k))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as f32
    };
    FleetEnergySample {
        host_name,
        is_external,
        transport: snap
            .and_then(|s| s.get("source_transport").and_then(|v| v.as_str()))
            .or_else(|| val.get("transport_mode").and_then(|v| v.as_str()))
            .unwrap_or("—")
            .to_string(),
        tier_label: val
            .get("tier_label")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown Tier")
            .to_string(),
        tier_id: val
            .get("tier")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        wan_label: val
            .get("wan_label")
            .and_then(|v| v.as_str())
            .unwrap_or("—")
            .to_string(),
        self_powered_rail: val
            .pointer("/wan_backup/self_powered_rail")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        soc_pct: f("soc_pct").clamp(0.0, 100.0),
        capacity_wh: f("capacity_wh").max(0.0),
        remaining_wh: f("remaining_wh").max(0.0),
        grid_present: snap
            .and_then(|s| s.get("grid_present").and_then(|v| v.as_bool()))
            .unwrap_or(false),
        ac_input_w: f("ac_input_w"),
        pv_input_w: f("pv_input_w"),
        ac_output_w: f("ac_output_w"),
        dc_output_w: f("dc_output_w"),
        net_power_w: f("net_power_w"),
        eta_minutes: snap
            .and_then(|s| s.get("eta_minutes").and_then(|v| v.as_u64()))
            .map(|m| m as u32),
        last_error: val
            .get("last_error")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    }
}

pub(crate) fn collect_energy_hosts(snap: &UiSnapshot) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    if snap.module_enabled("energy") {
        out.push((None, snap.node_display_name()));
    }
    let current_node_id = snap.manifest.as_ref().map(|m| m.node_id.as_str());
    let mut ext = Vec::new();
    for p in &snap.peers {
        if !p.online {
            continue;
        }
        if let (Some(pid), Some(cur)) = (p.node_id.as_deref(), current_node_id)
            && pid == cur
        {
            continue;
        }
        if !snap.is_local()
            && (p.name.eq_ignore_ascii_case(&snap.target)
                || p.address == snap.target
                || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(&snap.target)))
        {
            continue;
        }
        let has_energy = p.modules.iter().any(|m| m.id == "energy" && m.enabled)
            || (p.modules.is_empty() && p.capabilities.iter().any(|c| c == "energy_telemetry"));
        if has_energy {
            ext.push((Some(p.name.clone()), p.name.clone()));
        }
    }
    ext.sort_by(|a, b| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()));
    out.extend(ext);
    out
}

#[derive(Debug, Clone)]
pub struct FleetLoraStatus {
    pub host_name: String,
    pub is_external: bool,
    pub provider: String,
    pub transport: String,
    pub endpoint: String,
    pub connected: bool,
    pub tx_enabled: bool,
    pub antenna_confirmed: bool,
    pub my_node_id: Option<String>,
    pub neighbor_count: usize,
    pub channel_util_pct: Option<f32>,
    pub air_util_tx_pct: Option<f32>,
    pub packets_rx: u64,
    pub packets_tx: u64,
    pub last_error: Option<String>,
}

pub(crate) fn parse_lora_status(host_name: String, is_external: bool, val: &Value) -> FleetLoraStatus {
    FleetLoraStatus {
        host_name,
        is_external,
        provider: val
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("meshtastic")
            .to_string(),
        transport: val
            .get("transport")
            .and_then(|v| v.as_str())
            .unwrap_or("—")
            .to_string(),
        endpoint: val
            .get("endpoint")
            .and_then(|v| v.as_str())
            .unwrap_or("—")
            .to_string(),
        connected: val
            .get("connected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        tx_enabled: val
            .get("tx_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        antenna_confirmed: val
            .get("antenna_confirmed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        my_node_id: val
            .get("my_node_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        neighbor_count: val
            .get("neighbor_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        channel_util_pct: val
            .get("channel_utilization_pct")
            .and_then(|v| v.as_f64())
            .map(|f| f as f32),
        air_util_tx_pct: val
            .get("air_util_tx_pct")
            .and_then(|v| v.as_f64())
            .map(|f| f as f32),
        packets_rx: val.get("packets_rx").and_then(|v| v.as_u64()).unwrap_or(0),
        packets_tx: val.get("packets_tx").and_then(|v| v.as_u64()).unwrap_or(0),
        last_error: val
            .get("last_error")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    }
}

pub(crate) fn collect_lora_hosts(snap: &UiSnapshot) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    if snap.module_enabled("lora_mesh") {
        out.push((None, snap.node_display_name()));
    }
    let current_node_id = snap.manifest.as_ref().map(|m| m.node_id.as_str());
    let mut ext = Vec::new();
    for p in &snap.peers {
        if !p.online {
            continue;
        }
        if let (Some(pid), Some(cur)) = (p.node_id.as_deref(), current_node_id)
            && pid == cur
        {
            continue;
        }
        if !snap.is_local()
            && (p.name.eq_ignore_ascii_case(&snap.target)
                || p.address == snap.target
                || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(&snap.target)))
        {
            continue;
        }
        let has_lora = p.modules.iter().any(|m| m.id == "lora_mesh" && m.enabled)
            || (p.modules.is_empty()
                && p.capabilities
                    .iter()
                    .any(|c| c == "lora_mesh" || c == "meshtastic"));
        if has_lora {
            ext.push((Some(p.name.clone()), p.name.clone()));
        }
    }
    ext.sort_by(|a, b| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()));
    out.extend(ext);
    out
}

impl FleetPanel {
    fn render_fleet_lora_mesh_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let hosts = collect_lora_hosts(ctx.snap);
        ui.horizontal_wrap(|ui| {
            ui.heading("LoRa Mesh & Station G3");
            ui.space(6.0);
            badge_pill(
                ui,
                &format!("{} radio(s)", hosts.len()),
                Color::hex(0x38BDF8),
            );
        });

        for (target_node, host_name) in hosts {
            let is_ext = target_node.is_some();
            let Some(val) = ctx.snap.rpc_for(target_node.as_deref(), "lora_mesh.status") else {
                ui.horizontal_wrap(|ui| {
                    if is_ext {
                        badge_pill(ui, &format!("Ext. · {host_name}"), EXT_COLOR);
                    } else {
                        badge_pill(ui, &format!("Local · {host_name}"), Color::hex(0x34D399));
                    }
                    ui.space(6.0);
                    ui.caption("Awaiting lora_mesh.status…");
                });
                continue;
            };
            let s = parse_lora_status(host_name, is_ext, val);
            ui.horizontal_wrap(|ui| {
                if s.is_external {
                    badge_pill(ui, &format!("Ext. · {}", s.host_name), EXT_COLOR);
                } else {
                    badge_pill(ui, &format!("Local · {}", s.host_name), Color::hex(0x34D399));
                }
                ui.space(4.0);
                badge_pill(
                    ui,
                    if s.connected { "Connected" } else { "Offline" },
                    if s.connected {
                        Color::hex(0x34D399)
                    } else {
                        Color::hex(0xFBBF24)
                    },
                );
                ui.space(4.0);
                badge_pill(
                    ui,
                    if s.tx_enabled {
                        "TX Armed"
                    } else {
                        "RX Only"
                    },
                    if s.tx_enabled {
                        Color::hex(0x38BDF8)
                    } else {
                        Color::hex(0xFBBF24)
                    },
                );
                if let Some(ref id) = s.my_node_id {
                    ui.space(4.0);
                    badge_pill(ui, id, ui.ctx.theme.accent);
                }
            });
            let cu = s
                .channel_util_pct
                .map(|v| format!("{v:.1}%"))
                .unwrap_or_else(|| "—".into());
            let txu = s
                .air_util_tx_pct
                .map(|v| format!("{v:.1}%"))
                .unwrap_or_else(|| "—".into());
            ui.caption(&format!(
                "{} • {} ({}) • Nodes: {} • Ch Util: {cu} • Air TX: {txu} • RX/TX: {}/{}",
                s.provider, s.transport, s.endpoint, s.neighbor_count, s.packets_rx, s.packets_tx
            ));
            if let Some(ref err) = s.last_error
                && !err.is_empty()
            {
                ui.caption(&format!("Radio note: {err}"));
            }

            if let Some(nodes_val) = ctx.snap.rpc_for(target_node.as_deref(), "lora_mesh.nodes")
                && let Some(arr) = nodes_val.get("nodes").and_then(|v| v.as_array())
                && !arr.is_empty()
            {
                ui.separator();
                for n in arr.iter().take(6) {
                    let name = n
                        .get("long_name")
                        .and_then(|v| v.as_str())
                        .filter(|x| !x.is_empty())
                        .or_else(|| n.get("id_hex").and_then(|v| v.as_str()))
                        .unwrap_or("node");
                    let snr = n
                        .get("snr")
                        .and_then(|v| v.as_f64())
                        .map(|x| format!("SNR {x:.1} dB"))
                        .unwrap_or_else(|| "SNR —".into());
                    let hops = n
                        .get("hops_away")
                        .and_then(|v| v.as_u64())
                        .map(|h| format!("{h} hop"))
                        .unwrap_or_else(|| "direct".into());
                    let bat = n
                        .pointer("/device_metrics/battery_level")
                        .and_then(|v| v.as_u64())
                        .map(|b| if b > 100 { "PWR".into() } else { format!("{b}%") })
                        .unwrap_or_else(|| "—".into());
                    ui.caption(&format!("• {name}  —  {snr}  •  {hops}  •  {bat}"));
                }
            }

            if let Some(msg_val) = ctx.snap.rpc_for(target_node.as_deref(), "lora_mesh.messages")
                && let Some(arr) = msg_val.get("messages").and_then(|v| v.as_array())
                && !arr.is_empty()
            {
                ui.separator();
                for m in arr.iter().rev().take(4).rev() {
                    let who = m
                        .get("from_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("node");
                    let txt = m.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    ui.caption(&format!("{who}: {txt}"));
                }
            }

            ui.horizontal_wrap(|ui| {
                let tw = ctx.display.input_width(ui.available_width(), 0.65);
                ui.add(
                    TextEdit::new(&mut self.mesh_draft_msg)
                        .hint("Broadcast text over LoRa mesh…")
                        .width(tw),
                );
                let send_btn = if s.antenna_confirmed && !self.mesh_draft_msg.trim().is_empty() {
                    ui.prominent_button("Send")
                } else {
                    ui.button("Send")
                };
                if send_btn.clicked() && !self.mesh_draft_msg.trim().is_empty() {
                    let text = self.mesh_draft_msg.trim().to_string();
                    self.mesh_draft_msg.clear();
                    ctx.client.call_rpc_on(
                        target_node.clone(),
                        "lora_mesh.send_text",
                        serde_json::json!({ "text": text }),
                        Some("Sent LoRa mesh message".into()),
                        true,
                    );
                }
            });
        }
    }
}

impl FleetPanel {
    fn render_fleet_energy_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let hosts = collect_energy_hosts(ctx.snap);
        ui.horizontal_wrap(|ui| {
            ui.heading("Bluetti Elite 300 / Off-Grid Energy");
            ui.space(6.0);
            badge_pill(
                ui,
                &format!("{} host(s)", hosts.len()),
                Color::hex(0x34D399),
            );
        });

        for (target_node, host_name) in hosts {
            let is_ext = target_node.is_some();
            let Some(val) = ctx.snap.rpc_for(target_node.as_deref(), "energy.status") else {
                ui.horizontal_wrap(|ui| {
                    if is_ext {
                        badge_pill(ui, &format!("Ext. · {host_name}"), EXT_COLOR);
                    } else {
                        badge_pill(ui, &format!("Local · {host_name}"), Color::hex(0x34D399));
                    }
                    ui.space(6.0);
                    ui.caption("Awaiting energy.status sample…");
                });
                continue;
            };
            let s = parse_energy_status(host_name, is_ext, val);
            let tier_col = if s.tier_id.starts_with("tier1") {
                Color::hex(0x34D399)
            } else if s.tier_id.starts_with("tier2") {
                Color::hex(0x38BDF8)
            } else if s.tier_id.starts_with("tier3") {
                Color::hex(0xFBBF24)
            } else {
                Color::hex(0xFB7185)
            };

            ui.horizontal_wrap(|ui| {
                if s.is_external {
                    badge_pill(ui, &format!("Ext. · {}", s.host_name), EXT_COLOR);
                } else {
                    badge_pill(ui, &format!("Local · {}", s.host_name), Color::hex(0x34D399));
                }
                ui.space(4.0);
                badge_pill(ui, &s.tier_label, tier_col);
                ui.space(4.0);
                badge_pill(ui, &s.transport, ui.ctx.theme.accent);
                if s.self_powered_rail {
                    ui.space(4.0);
                    badge_pill(ui, "12V Protected", Color::hex(0xFBBF24));
                }
            });

            if s.capacity_wh > 0.0 {
                ui.label(&format!(
                    "SoC: {:.0}%  ({:.0} / {:.0} Wh)  •  {}  •  WAN: {}",
                    s.soc_pct,
                    s.remaining_wh,
                    s.capacity_wh,
                    if s.grid_present { "Grid Present" } else { "On Battery" },
                    s.wan_label
                ));
                ui.progress((s.soc_pct / 100.0).clamp(0.0, 1.0));
                let eta_str = s
                    .eta_minutes
                    .map(|m| {
                        let h = m as f32 / 60.0;
                        format!("{h:.1}h")
                    })
                    .unwrap_or_else(|| "—".into());
                ui.secondary(&format!(
                    "AC In {:.0} W  •  Solar PV {:.0} W  •  AC Out {:.0} W  •  12V DC Out {:.0} W  •  Net {:+.0} W  •  ETA {eta_str}",
                    s.ac_input_w, s.pv_input_w, s.ac_output_w, s.dc_output_w, s.net_power_w
                ));
            } else {
                ui.caption("No battery snapshot received yet.");
            }
            if let Some(ref err) = s.last_error {
                ui.caption(&format!("Reader note: {err}"));
            }
        }
    }

    fn render_fleet_power_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let mut samples = Vec::new();
        let mut expected = 0usize;
        let mut pending = Vec::new();

        if ctx.snap.module_enabled("power") {
            expected += 1;
            if let Some(val) = ctx.snap.rpc("power.status")
                && let Some(s) = parse_node_power_sample(
                    ctx.snap.node_display_name(),
                    ctx.snap.node_os().to_string(),
                    false,
                    val,
                )
            {
                samples.push(s);
            } else {
                pending.push(ctx.snap.node_display_name());
            }
        }

        for (peer_name, peer_os) in collect_power_peers(ctx.snap) {
            expected += 1;
            if let Some(val) = ctx.snap.rpc_for(Some(&peer_name), "power.status")
                && let Some(s) = parse_node_power_sample(peer_name.clone(), peer_os, true, val)
            {
                samples.push(s);
            } else {
                pending.push(peer_name);
            }
        }

        let summary = FleetPowerSummary::compute(&samples);
        let conf_col = match summary.confidence_label {
            "Direct" => Color::hex(0x34D399),
            "Mixed Fuzzy" => Color::hex(0x38BDF8),
            _ => Color::hex(0xFBBF24),
        };

        ui.horizontal_wrap(|ui| {
            ui.heading("Fleet Total Fuzzy Power");
            ui.space(6.0);
            badge_pill(
                ui,
                &format!("{:.1} W", summary.nominal_wall_w),
                ui.ctx.theme.accent,
            );
            ui.space(4.0);
            badge_pill(
                ui,
                &format!("{}/{expected} Nodes", samples.len()),
                Color::hex(0x34D399),
            );
            ui.space(4.0);
            badge_pill(ui, summary.confidence_label, conf_col);
        });

        if samples.is_empty() {
            ui.secondary("Waiting for live power.status telemetry across fleet nodes…");
            if !pending.is_empty() {
                ui.caption(&format!("Pending: {}", pending.join(", ")));
            }
            return;
        }

        ui.label(&format!(
            "Likely Fuzzy Band (RSS): {:.0}–{:.0} W  (−{:.0} / +{:.0} W quadrature)",
            summary.likely_low_w,
            summary.likely_high_w,
            summary.rss_minus_w,
            summary.rss_plus_w
        ));
        ui.secondary(&format!(
            "Worst-Case Envelope: {:.0}–{:.0} W  •  Fleet Efficiency: {:.1}%  ({:.0} W load + {:.0} W VRM/PSU/cord loss)",
            summary.envelope_low_w,
            summary.envelope_high_w,
            summary.fleet_efficiency_pct,
            summary.total_useful_load_w,
            summary.total_conversion_loss_w
        ));

        let bluetti_str = summary
            .bluetti_300_hours
            .map(|(nom, lo, hi)| format!("Bluetti 300 ~{nom:.1}h ({lo:.1}–{hi:.1}h)"))
            .unwrap_or_else(|| "Bluetti 300 —".into());
        ui.caption(&format!(
            "{:.2} kWh/day  •  ${:.2}/day  •  Session {:.1} Wh  •  15A Circuit {:.1}%  •  {bluetti_str}",
            summary.total_daily_kwh,
            summary.total_daily_cost_usd,
            summary.total_session_wh,
            summary.circuit_15a_pct
        ));

        if summary.total_battery_dc_w > 0.5 {
            ui.caption(&format!(
                "Unplugged Battery Draw: {:.1} W DC (excluded from wall total)",
                summary.total_battery_dc_w
            ));
        }

        ui.separator();

        samples.sort_by(|a, b| {
            b.wall_w
                .partial_cmp(&a.wall_w)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let total_for_share = summary.nominal_wall_w.max(0.01);
        for s in &samples {
            let share = (s.wall_w / total_for_share).clamp(0.0, 1.0);
            ui.horizontal_wrap(|ui| {
                if s.is_external {
                    badge_pill(ui, "Ext.", EXT_COLOR);
                } else {
                    badge_pill(ui, "Local", Color::hex(0x34D399));
                }
                ui.space(6.0);
                ui.strong(&s.name);
                ui.space(6.0);
                if s.wall_w <= 0.1 && s.battery_dc_w > 0.1 {
                    ui.label(&format!("0 W wall • {:.1} W bat", s.battery_dc_w));
                } else {
                    ui.label(&format!(
                        "{:.1} W  ({:.0}–{:.0} W)",
                        s.wall_w, s.wall_low_w, s.wall_high_w
                    ));
                }
                ui.space(6.0);
                ui.caption(&format!(
                    "{:.0}%  •  {}  •  {}",
                    share * 100.0,
                    s.supply,
                    s.confidence
                ));
            });
            ui.progress(share);
        }

        if !pending.is_empty() {
            ui.caption(&format!("Awaiting sample: {}", pending.join(", ")));
        }
    }

    fn render_fleet_updates_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let upd = ctx.snap.rpc("update.status");
        let local_sha = upd
            .and_then(|v| v.get("git_sha").and_then(|x| x.as_str()))
            .or_else(|| {
                ctx.snap
                    .manifest
                    .as_ref()
                    .and_then(|m| m.update.as_ref())
                    .map(|u| u.git_sha.as_str())
            })
            .unwrap_or("unknown");
        let mode = upd
            .and_then(|v| v.get("mode").and_then(|x| x.as_str()))
            .or_else(|| {
                ctx.snap
                    .manifest
                    .as_ref()
                    .and_then(|m| m.update.as_ref())
                    .map(|u| u.mode.as_str())
            })
            .unwrap_or("notify");
        let state = upd
            .and_then(|v| v.get("state").and_then(|x| x.as_str()))
            .or_else(|| {
                ctx.snap
                    .manifest
                    .as_ref()
                    .and_then(|m| m.update.as_ref())
                    .map(|u| u.state.as_str())
            })
            .unwrap_or("unknown");
        let target = upd
            .and_then(|v| v.get("build_target").and_then(|x| x.as_str()))
            .unwrap_or("—");
        let remote_sha = upd.and_then(|v| v.get("remote_sha").and_then(|x| x.as_str()));
        let remote_tag = upd.and_then(|v| v.get("remote_tag").and_then(|x| x.as_str()));
        let behind = upd.and_then(|v| v.get("commits_behind").and_then(|x| x.as_u64()));
        let dirty = upd
            .and_then(|v| v.get("dirty_tree").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let channel = upd
            .and_then(|v| v.get("channel").and_then(|x| x.as_str()))
            .unwrap_or("auto");
        let has_quarantine = upd
            .and_then(|v| v.get("quarantined_shas").and_then(|x| x.as_object()))
            .is_some_and(|m| !m.is_empty());

        let (state_label, state_col) = update_state_badge(state, behind);
        let mode_col = match mode {
            "canary" => Color::hex(0xFBBF24),
            "quorum_auto" => Color::hex(0x38BDF8),
            _ => Color::hex(0x34D399),
        };

        ui.horizontal_wrap(|ui| {
            ui.heading("Fleet Version & Update Consensus");
            ui.space(6.0);
            badge_pill(ui, local_sha, ui.ctx.theme.accent);
            ui.space(4.0);
            badge_pill(ui, &format!("Mode: {mode}"), mode_col);
            ui.space(4.0);
            badge_pill(ui, &state_label, state_col);
        });

        let mut meta = format!("Target: {target}  •  Channel: {channel}");
        if let Some(tag) = remote_tag {
            meta.push_str(&format!("  •  Release: {tag}"));
        } else if let Some(rs) = remote_sha {
            meta.push_str(&format!("  •  Remote: {rs}"));
        }
        if let Some(n) = behind {
            meta.push_str(&format!("  •  Behind: {n}"));
        }
        if dirty {
            meta.push_str("  •  Dirty tree");
        }
        ui.caption(&meta);

        if let Some(reasons) = upd.and_then(|v| v.get("blocked_reasons").and_then(|x| x.as_array()))
            && !reasons.is_empty()
        {
            let joined: Vec<&str> = reasons.iter().filter_map(|r| r.as_str()).collect();
            ui.horizontal_wrap(|ui| {
                ui.caption("Interlocks:");
                for r in joined {
                    ui.space(4.0);
                    badge_pill(ui, r, Color::hex(0xFBBF24));
                }
            });
        }

        if let Some(err) = upd.and_then(|v| v.get("last_error").and_then(|x| x.as_str()))
            && !err.is_empty()
        {
            ui.caption(&format!("Last check note: {err}"));
        }

        let align = summarize_fleet_versions(ctx.snap);
        if !align.is_empty() {
            ui.separator();
            for row in align {
                ui.horizontal_wrap(|ui| {
                    if row.is_external {
                        badge_pill(ui, "Ext.", EXT_COLOR);
                    } else {
                        badge_pill(ui, "Local", Color::hex(0x34D399));
                    }
                    ui.space(6.0);
                    ui.strong(&row.name);
                    ui.space(6.0);
                    let sha_disp = row.git_sha.as_deref().unwrap_or("—");
                    ui.label(&format!("{sha_disp}  ({})", row.os));
                    if let Some(ref m) = row.mode {
                        ui.space(4.0);
                        ui.caption(m);
                    }
                    if row.is_verified {
                        ui.space(4.0);
                        badge_pill(ui, "Verified", Color::hex(0x34D399));
                    }
                    if row.has_quarantine {
                        ui.space(4.0);
                        badge_pill(ui, "Quarantine", Color::hex(0xEF4444));
                    }
                });
            }
        }

        ui.separator();
        ui.horizontal_wrap(|ui| {
            if ui.prominent_button("Check Now").clicked() {
                ctx.client.call_rpc(
                    "update.check",
                    serde_json::json!({ "fetch": true }),
                    Some("Checked fleet update status".into()),
                    true,
                );
            }
            if ui.button("Apply Update").clicked() {
                ctx.client.call_rpc(
                    "update.apply",
                    serde_json::json!({ "force": true }),
                    Some("Update deploy started".into()),
                    true,
                );
            }
            if ui.button("Mark Verified").clicked() {
                ctx.client.call_rpc(
                    "update.verify_now",
                    serde_json::json!({}),
                    Some("Marked running SHA as verified".into()),
                    true,
                );
            }
            if has_quarantine && ui.button("Clear Quarantine").clicked() {
                ctx.client.call_rpc(
                    "update.clear_quarantine",
                    serde_json::json!({}),
                    Some("Cleared quarantined SHAs".into()),
                    true,
                );
            }
        });
        ui.horizontal_wrap(|ui| {
            ui.caption("Mode:");
            for (id, lbl) in [
                ("notify", "Notify"),
                ("canary", "Canary"),
                ("quorum_auto", "Quorum Auto"),
            ] {
                ui.space(4.0);
                let active = mode.eq_ignore_ascii_case(id);
                let btn = if active {
                    ui.prominent_button(lbl)
                } else {
                    ui.button(lbl)
                };
                if btn.clicked() && !active {
                    ctx.client.call_rpc(
                        "update.set_mode",
                        serde_json::json!({ "mode": id }),
                        Some(format!("Update mode -> {lbl}")),
                        true,
                    );
                }
            }
        });
    }

    fn render_slots_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        ui.horizontal(|ui| {
            ui.heading("Dual-Slot A/B Supervisor");
            ui.space(8.0);
            if let Some(ref e) = ctx.snap.edge {
                let rss_mb = e.total_rss_bytes as f64 / 1_048_576.0;
                badge_pill(
                    ui,
                    &format!("Slot {} • {rss_mb:.1} MB", e.active_slot.as_str().to_uppercase()),
                    Color::hex(0x34D399),
                );
            }
        });

        if let Some(ref e) = ctx.snap.edge {
            ui.caption(&format!(
                "Edge v{} (PID {}, {:.1} MB)  •  Standby: {}  •  {}",
                e.edge_version,
                e.edge_pid,
                e.edge_rss_bytes as f64 / 1_048_576.0,
                e.standby_mode,
                e.listen_addr
            ));
            for s in &e.slots {
                let mb = s.rss_bytes as f64 / 1_048_576.0;
                let hash = s.binary_hash.as_deref().unwrap_or("—");
                let pid_lbl = s
                    .pid
                    .map(|p| format!("PID {p}"))
                    .unwrap_or_else(|| "stopped".into());
                ui.label(&format!(
                    "Slot {} ({})  •  :{}  •  {pid_lbl}  •  Healthy: {}  •  {mb:.1} MB  •  {hash}",
                    s.slot.as_str().to_uppercase(),
                    s.role.as_str(),
                    s.port,
                    s.healthy
                ));
            }
            if let Some(ref ld) = e.last_deploy {
                ui.caption(&format!("Last deploy: {ld}"));
            }
        } else {
            ui.secondary("Edge status unavailable.");
        }

        ui.horizontal_wrap(|ui| {
            if ui.prominent_button("Hot-Swap Slot A ↔ B").clicked() {
                ctx.client.edge_post("/edge/v1/swap", "Hot-swapping slots…");
            }
            if ui.button("Rollback").clicked() {
                ctx.client.edge_post("/edge/v1/rollback", "Rolling back slot…");
            }
        });
    }

    fn render_fleet_oem_updates_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let rows = summarize_fleet_oem_updates(ctx.snap);
        let total_pending: u64 = rows.iter().map(|r| r.pending_count).sum();
        ui.horizontal_wrap(|ui| {
            ui.heading("Firmware & Driver Advisors (Fleet)");
            ui.space(8.0);
            if total_pending > 0 {
                badge_pill(
                    ui,
                    &format!("{total_pending} Pending"),
                    Color::hex(0xFBBF24),
                );
            } else {
                badge_pill(ui, "All Clear", Color::hex(0x34D399));
            }
        });
        ui.secondary(
            "Lightweight read-only firmware, driver, and OS update advisories aggregated across enabled fleet advisor modules.",
        );
        ui.separator();
        for row in rows {
            ui.horizontal_wrap(|ui| {
                if row.is_external {
                    badge_pill(ui, "Ext.", EXT_COLOR);
                } else {
                    badge_pill(ui, "Local", Color::hex(0x34D399));
                }
                ui.space(6.0);
                ui.strong(&row.name);
                ui.space(6.0);
                ui.caption(&format!("{} {} • BIOS {}", row.vendor, row.model, row.bios_version));
                ui.space(6.0);
                if row.loading {
                    badge_pill(ui, "Checking…", Color::hex(0x38BDF8));
                } else if row.pending_count > 0 {
                    let col = if row.bios_pending {
                        Color::hex(0xFB7185)
                    } else {
                        Color::hex(0xFBBF24)
                    };
                    badge_pill(ui, &format!("{} avail", row.pending_count), col);
                } else if row.checked {
                    badge_pill(ui, "Up to date", Color::hex(0x34D399));
                } else {
                    badge_pill(ui, "Not checked", Color::gray(0.6));
                }
                if let Some(ref top) = row.top_pending {
                    ui.space(6.0);
                    ui.caption(top);
                }
                ui.space(6.0);
                if ui.button("Check").clicked() {
                    for aid in &row.advisor_ids {
                        ctx.client.call_rpc_on(
                            row.target_node.clone(),
                            &format!("{aid}.check"),
                            serde_json::json!({ "force": true }),
                            Some(format!("Update check ({aid}) started on {}", row.name)),
                            true,
                        );
                    }
                }
            });
            if !row.advisor_ids.is_empty() {
                ui.caption(&format!("  Advisors: {}", row.advisor_ids.join(", ")));
            }
        }
    }

    fn render_peers_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        ui.horizontal(|ui| {
            ui.heading("Fleet Peers");
            ui.space(8.0);
            badge_pill(
                ui,
                &format!("Target: {}", ctx.snap.target),
                ui.ctx.theme.accent,
            );
            if !ctx.snap.is_local() && ui.button("Return to Local").clicked() {
                ctx.client.set_target("local");
            }
        });
        ui.secondary(
            "Select any online peer to inspect and control its capabilities remotely over HRPC.",
        );

        if ctx.snap.peers.is_empty() {
            ui.secondary("No Tailscale or static peers discovered yet.");
        } else {
            for p in &ctx.snap.peers {
                let is_target = ctx.snap.target.eq_ignore_ascii_case(&p.name);
                ui.horizontal_wrap(|ui| {
                    let status_col = if p.online {
                        Color::hex(0x34D399)
                    } else {
                        Color::gray(0.6)
                    };
                    badge_pill(ui, if p.online { "ONLINE" } else { "OFFLINE" }, status_col);
                    ui.space(6.0);
                    ui.strong(&p.name);
                    ui.space(6.0);
                    let rtt = p
                        .rtt_ms
                        .map(|r| format!("{r}ms"))
                        .unwrap_or_else(|| "—".into());
                    ui.caption(&format!("{} ({}) • {} • {rtt}", p.address, p.os, p.source));
                    ui.space(8.0);
                    if p.online {
                        if let Some(ref u) = p.update {
                            if !u.git_sha.is_empty() && u.git_sha != "unknown" {
                                badge_pill(ui, &u.git_sha, Color::hex(0x38BDF8));
                                ui.space(4.0);
                            }
                            if !u.quarantined_shas.is_empty() {
                                badge_pill(ui, "Quarantine", Color::hex(0xEF4444));
                                ui.space(4.0);
                            }
                        }
                        let btn = if is_target {
                            ui.prominent_button("Active Target")
                        } else {
                            ui.button("Control Peer")
                        };
                        if btn.clicked() && !is_target {
                            ctx.client.set_target(&p.name);
                        }
                    }
                });
                if !p.capabilities.is_empty() {
                    ui.caption(&format!("  Capabilities: {}", p.capabilities.join(", ")));
                }
            }
        }
    }
}

impl GlassPanel for FleetPanel {
    fn id(&self) -> &'static str {
        "fleet"
    }

    fn title(&self) -> &'static str {
        "Fleet"
    }

    fn icon(&self) -> Icon {
        Icon::Wifi
    }

    fn scope(&self) -> PanelScope {
        PanelScope::FleetOverview
    }

    fn is_available(&self, _snap: &UiSnapshot) -> bool {
        true
    }

    fn poll_methods(&self, snap: &UiSnapshot) -> Vec<&'static str> {
        let mut out = Vec::new();
        if snap.module_enabled("energy") {
            out.push("energy.status");
        }
        if snap.module_enabled("lora_mesh") {
            out.push("lora_mesh.status");
            out.push("lora_mesh.nodes");
            out.push("lora_mesh.messages");
        }
        if snap.module_enabled("update") {
            out.push("update.status");
        }
        for aid in UPDATE_ADVISOR_IDS {
            if snap.module_enabled(aid) {
                out.push(advisor_status_method(aid));
            }
        }
        out
    }

    fn targeted_polls(&self, snap: &UiSnapshot) -> Vec<(Option<String>, String)> {
        let mut out: Vec<(Option<String>, String)> = collect_power_peers(snap)
            .into_iter()
            .map(|(name, _)| (Some(name), "power.status".to_string()))
            .collect();
        for (target, _) in collect_energy_hosts(snap) {
            if target.is_some() {
                out.push((target, "energy.status".to_string()));
            }
        }
        for (target, _) in collect_lora_hosts(snap) {
            if target.is_some() {
                out.push((target.clone(), "lora_mesh.status".to_string()));
                out.push((target.clone(), "lora_mesh.nodes".to_string()));
                out.push((target, "lora_mesh.messages".to_string()));
            }
        }
        for host in collect_advisor_hosts(snap) {
            if host.target_node.is_some() {
                for aid in host.advisor_ids {
                    out.push((host.target_node.clone(), format!("{aid}.status")));
                }
            }
        }
        out
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let has_energy = !collect_energy_hosts(ctx.snap).is_empty();
        let has_lora = !collect_lora_hosts(ctx.snap).is_empty();
        let mut specs = Vec::new();
        if has_energy {
            specs.push(TileSpec {
                id: "fleet_energy",
                default_width_frac: 1.0,
                min_width_pt: 360.0,
            });
        }
        if has_lora {
            specs.push(TileSpec {
                id: "fleet_lora_mesh",
                default_width_frac: 1.0,
                min_width_pt: 360.0,
            });
        }
        specs.push(TileSpec {
            id: "fleet_power",
            default_width_frac: 1.0,
            min_width_pt: 360.0,
        });
        if ctx.snap.has_module("update") || ctx.snap.peers.iter().any(|p| p.update.is_some()) {
            specs.push(TileSpec {
                id: "fleet_updates",
                default_width_frac: 1.0,
                min_width_pt: 360.0,
            });
        }
        let has_oem = !collect_advisor_hosts(ctx.snap).is_empty();
        if has_oem {
            specs.push(TileSpec {
                id: "fleet_oem_updates",
                default_width_frac: 1.0,
                min_width_pt: 360.0,
            });
        }
        specs.push(TileSpec {
            id: "slots",
            default_width_frac: 0.5,
            min_width_pt: 320.0,
        });
        specs.push(TileSpec {
            id: "peers",
            default_width_frac: 0.5,
            min_width_pt: 320.0,
        });
        render_modular_grid(ui, ctx, "fleet", &specs, |ui, ctx, id| match id {
            "fleet_energy" => self.render_fleet_energy_card(ui, ctx),
            "fleet_lora_mesh" => self.render_fleet_lora_mesh_card(ui, ctx),
            "fleet_power" => self.render_fleet_power_card(ui, ctx),
            "fleet_updates" => self.render_fleet_updates_card(ui, ctx),
            "fleet_oem_updates" => self.render_fleet_oem_updates_card(ui, ctx),
            "slots" => self.render_slots_card(ui, ctx),
            "peers" => self.render_peers_card(ui, ctx),
            _ => {}
        });
    }
}

const UPDATE_ADVISOR_IDS: &[&str] = &[
    "asus_updates",
    "nvidia_updates",
    "lvfs_updates",
    "bazzite_updates",
    "macos_updates",
    "oem_updates",
];

fn advisor_status_method(id: &str) -> &'static str {
    match id {
        "asus_updates" => "asus_updates.status",
        "nvidia_updates" => "nvidia_updates.status",
        "lvfs_updates" => "lvfs_updates.status",
        "bazzite_updates" => "bazzite_updates.status",
        "macos_updates" => "macos_updates.status",
        _ => "oem_updates.status",
    }
}

struct AdvisorHost {
    display_name: String,
    target_node: Option<String>,
    is_external: bool,
    os: String,
    advisor_ids: Vec<String>,
}

fn collect_advisor_hosts(snap: &UiSnapshot) -> Vec<AdvisorHost> {
    let mut out = Vec::new();
    let local_ids: Vec<String> = UPDATE_ADVISOR_IDS
        .iter()
        .filter(|id| snap.module_enabled(id))
        .map(|s| (*s).to_string())
        .collect();
    if !local_ids.is_empty() {
        let display_name = snap
            .manifest
            .as_ref()
            .map(|m| m.hostname.clone())
            .unwrap_or_else(|| "Local".into());
        let os = snap
            .manifest
            .as_ref()
            .map(|m| m.os.clone())
            .unwrap_or_else(|| hrpc_hal::os_name().into());
        out.push(AdvisorHost {
            display_name,
            target_node: None,
            is_external: false,
            os,
            advisor_ids: local_ids,
        });
    }
    let self_node_id = snap.manifest.as_ref().map(|m| m.node_id.as_str());
    for peer in &snap.peers {
        if !peer.online {
            continue;
        }
        if let (Some(pid), Some(sid)) = (peer.node_id.as_deref(), self_node_id)
            && pid == sid
        {
            continue;
        }
        let ids: Vec<String> = UPDATE_ADVISOR_IDS
            .iter()
            .filter(|id| peer.modules.iter().any(|m| m.id == **id && m.enabled))
            .map(|s| (*s).to_string())
            .collect();
        if !ids.is_empty() {
            out.push(AdvisorHost {
                display_name: peer.name.clone(),
                target_node: Some(peer.name.clone()),
                is_external: true,
                os: peer.os.clone(),
                advisor_ids: ids,
            });
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct FleetOemEntry {
    pub name: String,
    pub target_node: Option<String>,
    pub is_external: bool,
    pub vendor: String,
    pub model: String,
    pub bios_version: String,
    pub pending_count: u64,
    pub bios_pending: bool,
    pub loading: bool,
    pub checked: bool,
    pub top_pending: Option<String>,
    pub advisor_ids: Vec<String>,
}

pub fn summarize_fleet_oem_updates(snap: &UiSnapshot) -> Vec<FleetOemEntry> {
    let hosts = collect_advisor_hosts(snap);
    let mut rows = Vec::with_capacity(hosts.len());
    for h in hosts {
        let mut vendor: Option<String> = None;
        let mut model: Option<String> = None;
        let mut bios_version: Option<String> = None;
        let mut pending_count = 0u64;
        let mut bios_pending = false;
        let mut loading = false;
        let mut checked = false;
        let mut top_bios: Option<String> = None;
        let mut top_other: Option<String> = None;

        for aid in &h.advisor_ids {
            let method = format!("{aid}.status");
            let Some(data) = snap.rpc_for(h.target_node.as_deref(), &method) else {
                continue;
            };
            if vendor.is_none() {
                vendor = data
                    .pointer("/platform/vendor")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
            }
            if model.is_none() {
                model = data
                    .pointer("/platform/model")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
            }
            if bios_version.is_none() {
                bios_version = data
                    .pointer("/platform/bios_version")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
            }
            let p = data.get("pending_count").and_then(|x| x.as_u64()).unwrap_or(0);
            let bp = data.get("bios_pending").and_then(|x| x.as_bool()).unwrap_or(false);
            pending_count += p;
            bios_pending |= bp;
            loading |= data.get("loading").and_then(|x| x.as_bool()).unwrap_or(false);
            checked |= data
                .get("last_checked_epoch_s")
                .and_then(|x| x.as_u64())
                .unwrap_or(0)
                > 0;
            if p > 0
                && let Some(top) = data.get("top_pending").and_then(|x| x.as_str())
            {
                if bp && top_bios.is_none() {
                    top_bios = Some(top.to_string());
                } else if top_other.is_none() {
                    top_other = Some(top.to_string());
                }
            }
        }

        rows.push(FleetOemEntry {
            name: h.display_name,
            target_node: h.target_node,
            is_external: h.is_external,
            vendor: vendor.unwrap_or(h.os),
            model: model.unwrap_or_else(|| "—".into()),
            bios_version: bios_version.unwrap_or_else(|| "—".into()),
            pending_count,
            bios_pending,
            loading,
            checked,
            top_pending: top_bios.or(top_other),
            advisor_ids: h.advisor_ids,
        });
    }
    rows
}

#[derive(Debug, Clone)]
pub struct FleetVersionEntry {
    pub name: String,
    pub os: String,
    pub is_external: bool,
    pub git_sha: Option<String>,
    pub mode: Option<String>,
    pub is_verified: bool,
    pub has_quarantine: bool,
}

fn update_state_badge(state: &str, behind: Option<u64>) -> (String, Color) {
    match state {
        "up_to_date" => ("Up to Date".into(), Color::hex(0x34D399)),
        "update_available" => {
            let lbl = behind
                .map(|n| format!("{n} Behind"))
                .unwrap_or_else(|| "Update Available".into());
            (lbl, Color::hex(0x38BDF8))
        }
        "waiting_quorum" => ("Waiting Quorum".into(), Color::hex(0xFBBF24)),
        "blocked" => ("Blocked".into(), Color::hex(0xFBBF24)),
        "quarantined" => ("Quarantined".into(), Color::hex(0xEF4444)),
        "ready_to_stage" => ("Ready to Stage".into(), Color::hex(0x38BDF8)),
        _ => ("Gossip Ready".into(), Color::gray(0.65)),
    }
}

pub fn summarize_fleet_versions(snap: &UiSnapshot) -> Vec<FleetVersionEntry> {
    let mut rows = Vec::new();
    let local_node_id = snap.manifest.as_ref().map(|m| m.node_id.as_str());
    if let Some(ref m) = snap.manifest {
        let u = m.update.as_ref();
        rows.push(FleetVersionEntry {
            name: m.hostname.clone(),
            os: m.os.clone(),
            is_external: false,
            git_sha: u.map(|x| x.git_sha.clone()),
            mode: u.map(|x| x.mode.clone()),
            is_verified: u.and_then(|x| x.verified_sha.as_ref()).is_some(),
            has_quarantine: u.is_some_and(|x| !x.quarantined_shas.is_empty()),
        });
    }
    let mut peers: Vec<&hrpc_proto::PeerInfo> = snap
        .peers
        .iter()
        .filter(|p| {
            p.online
                && p.update.is_some()
                && p.node_id.as_deref() != local_node_id
        })
        .collect();
    peers.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    for p in peers {
        if let Some(ref u) = p.update {
            rows.push(FleetVersionEntry {
                name: p.name.clone(),
                os: p.os.clone(),
                is_external: true,
                git_sha: Some(u.git_sha.clone()),
                mode: Some(u.mode.clone()),
                is_verified: u.verified_sha.is_some(),
                has_quarantine: !u.quarantined_shas.is_empty(),
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summarize_fleet_oem_updates_lists_local_and_peers() {
        let mut snap = UiSnapshot {
            online: true,
            manifest: Some(hrpc_proto::NodeManifest {
                protocol_version: 1,
                node_id: "self-1".into(),
                hostname: "JASPERS_PC".into(),
                os: "windows".into(),
                arch: "x86_64".into(),
                slot: hrpc_proto::SlotId::A,
                role: hrpc_proto::SlotRole::Active,
                daemon_version: "0.1.0".into(),
                pid: 1,
                rss_bytes: 1024,
                uptime_secs: 60,
                tags: vec![],
                hardware: Default::default(),
                modules: vec![],
                update: None,
                fleet_address: None,
                fleet_dns_name: None,
                serve_routes: Default::default(),
                workload_quiesced: false,
                workload_reason: None,
                hub_priority: None,
            }),
            modules: vec![
                hrpc_proto::ModuleStatus {
                    id: "asus_updates".into(),
                    name: "ASUS Firmware & Driver Advisor".into(),
                    category: "Hardware / Updates".into(),
                    version: "0.2.0".into(),
                    description: String::new(),
                    enabled: true,
                    state: hrpc_proto::ModuleState::Active,
                    exclusive_hardware: false,
                    capabilities: vec!["asus_updates".into(), "update_advisor".into()],
                    last_error: None,
                },
                hrpc_proto::ModuleStatus {
                    id: "nvidia_updates".into(),
                    name: "NVIDIA GPU Driver Advisor".into(),
                    category: "Hardware / Updates".into(),
                    version: "0.2.0".into(),
                    description: String::new(),
                    enabled: true,
                    state: hrpc_proto::ModuleState::Active,
                    exclusive_hardware: false,
                    capabilities: vec!["nvidia_updates".into(), "update_advisor".into()],
                    last_error: None,
                },
            ],
            peers: vec![hrpc_proto::PeerInfo {
                name: "player-2".into(),
                address: "100.87.17.5".into(),
                os: "linux".into(),
                online: true,
                source: "tailscale".into(),
                aliases: vec![],
                node_id: Some("p2-1".into()),
                port: 7472,
                rtt_ms: Some(5),
                capabilities: vec!["lvfs_updates".into(), "update_advisor".into()],
                modules: vec![hrpc_proto::ModuleStatus {
                    id: "lvfs_updates".into(),
                    name: "LVFS Firmware Advisor".into(),
                    category: "OS / Updates".into(),
                    version: "0.2.0".into(),
                    description: String::new(),
                    enabled: true,
                    state: hrpc_proto::ModuleState::Active,
                    exclusive_hardware: false,
                    capabilities: vec!["lvfs_updates".into(), "update_advisor".into()],
                    last_error: None,
                }],
                update: None,
                last_seen_epoch_s: None,
                dns_name: None,
                serve_routes: Default::default(),
                tags: vec![],
                hub_priority: None,
            }],
            ..Default::default()
        };
        snap.rpc_cache.insert(
            "asus_updates.status".into(),
            json!({
                "platform": { "vendor": "ASUS", "model": "B650E-I", "bios_version": "3854" },
                "pending_count": 1,
                "bios_pending": true,
                "loading": false,
                "last_checked_epoch_s": 1000,
                "top_pending": "BIOS 4017"
            }),
        );
        snap.rpc_cache.insert(
            "nvidia_updates.status".into(),
            json!({
                "platform": { "vendor": "ASUS", "model": "B650E-I", "bios_version": "3854" },
                "pending_count": 1,
                "bios_pending": false,
                "loading": false,
                "last_checked_epoch_s": 1000,
                "top_pending": "WHQL Driver 622.00"
            }),
        );
        snap.rpc_cache.insert(
            "player-2::lvfs_updates.status".into(),
            json!({
                "platform": { "vendor": "Dell", "model": "Precision Tower 3430", "bios_version": "1.40.1" },
                "pending_count": 0,
                "bios_pending": false,
                "loading": false,
                "last_checked_epoch_s": 1000
            }),
        );

        let rows = summarize_fleet_oem_updates(&snap);
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].is_external);
        assert_eq!(rows[0].pending_count, 2);
        assert!(rows[0].bios_pending);
        assert_eq!(rows[0].top_pending.as_deref(), Some("BIOS 4017"));
        assert_eq!(rows[0].advisor_ids, vec!["asus_updates", "nvidia_updates"]);
        assert!(rows[1].is_external);
        assert_eq!(rows[1].vendor, "Dell");
        assert!(rows[1].checked);
        assert_eq!(rows[1].advisor_ids, vec!["lvfs_updates"]);
    }

    #[test]
    fn parse_lora_status_extracts_station_g3_telemetry_and_safety_state() {
        let val = json!({
            "provider": "bq_station_g3",
            "transport": "serial",
            "endpoint": "serial:///dev/ttyACM0",
            "connected": true,
            "tx_enabled": false,
            "antenna_confirmed": false,
            "my_node_id": "!a1b2c3d4",
            "neighbor_count": 4,
            "channel_utilization_pct": 6.2,
            "air_util_tx_pct": 1.1,
            "packets_rx": 18,
            "packets_tx": 2
        });
        let s = parse_lora_status("hrpc-rpi".into(), true, &val);
        assert!(s.is_external);
        assert!(s.connected);
        assert!(!s.tx_enabled);
        assert!(!s.antenna_confirmed);
        assert_eq!(s.provider, "bq_station_g3");
        assert_eq!(s.my_node_id.as_deref(), Some("!a1b2c3d4"));
        assert_eq!(s.neighbor_count, 4);
        assert!((s.channel_util_pct.unwrap() - 6.2).abs() < 0.01);
        assert_eq!(s.packets_rx, 18);
    }

    #[test]
    fn summarize_fleet_versions_lists_local_and_online_peers_with_badges() {
        let snap = UiSnapshot {
            online: true,
            manifest: Some(hrpc_proto::NodeManifest {
                protocol_version: 1,
                node_id: "self-1".into(),
                hostname: "pc-x3d".into(),
                os: "windows".into(),
                arch: "x86_64".into(),
                slot: hrpc_proto::SlotId::A,
                role: hrpc_proto::SlotRole::Active,
                daemon_version: "0.1.0".into(),
                pid: 10,
                rss_bytes: 1024,
                uptime_secs: 60,
                tags: vec![],
                hardware: Default::default(),
                modules: vec![],
                update: Some(hrpc_proto::NodeUpdateSummary {
                    mode: "notify".into(),
                    git_sha: "15d96a4".into(),
                    verified_sha: Some("15d96a4".into()),
                    ..Default::default()
                }),
                fleet_address: None,
                fleet_dns_name: None,
                serve_routes: Default::default(),
                workload_quiesced: false,
                workload_reason: None,
                hub_priority: None,
            }),
            peers: vec![
                hrpc_proto::PeerInfo {
                    name: "ally-x".into(),
                    address: "100.64.0.2".into(),
                    os: "linux".into(),
                    online: true,
                    source: "tailscale".into(),
                    aliases: vec![],
                    node_id: Some("ally-1".into()),
                    port: 7472,
                    rtt_ms: Some(4),
                    capabilities: vec![],
                    modules: vec![],
                    update: Some(hrpc_proto::NodeUpdateSummary {
                        mode: "quorum_auto".into(),
                        git_sha: "old0001".into(),
                        quarantined_shas: vec!["bad9999".into()],
                        ..Default::default()
                    }),
                    last_seen_epoch_s: None,
                    dns_name: None,
                    serve_routes: Default::default(),
                    tags: vec![],
                    hub_priority: None,
                },
                hrpc_proto::PeerInfo {
                    name: "self-echo".into(),
                    address: "100.64.0.1".into(),
                    os: "windows".into(),
                    online: true,
                    source: "tailscale".into(),
                    aliases: vec![],
                    node_id: Some("self-1".into()),
                    port: 7472,
                    rtt_ms: Some(1),
                    capabilities: vec![],
                    modules: vec![],
                    update: Some(hrpc_proto::NodeUpdateSummary::default()),
                    last_seen_epoch_s: None,
                    dns_name: None,
                    serve_routes: Default::default(),
                    tags: vec![],
                    hub_priority: None,
                },
            ],
            ..Default::default()
        };

        let rows = summarize_fleet_versions(&snap);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "pc-x3d");
        assert!(!rows[0].is_external);
        assert!(rows[0].is_verified);
        assert_eq!(rows[1].name, "ally-x");
        assert!(rows[1].is_external);
        assert!(rows[1].has_quarantine);
    }

    #[test]
    fn fleet_fuzzy_power_math_computes_rss_envelope_efficiency_and_bluetti_runtime() {
        let samples = vec![
            parse_node_power_sample(
                "x3d".into(),
                "windows".into(),
                false,
                &json!({
                    "config": { "supply": "AtxPsu80PlusGold" },
                    "estimate": {
                        "wall_w": 200.0,
                        "wall_low_w": 170.0,
                        "wall_high_w": 230.0,
                        "confidence": "Fuzzy Inferred",
                        "session_wh": 20.0,
                        "daily_kwh": 4.8,
                        "projected_daily_cost_usd": 0.67,
                        "breakdown": {
                            "apu_w": 60.0, "dgpu_w": 40.0, "board_and_ram_w": 40.0, "fans_w": 2.0, "peripherals_w": 8.0,
                            "vrm_loss_w": 10.0, "psu_loss_w": 32.0, "cable_and_mobo_loss_w": 5.0, "outlet_and_cord_loss_w": 3.0
                        }
                    }
                }),
            )
            .unwrap(),
            parse_node_power_sample(
                "player-2".into(),
                "linux".into(),
                true,
                &json!({
                    "config": { "supply": "AtxPsu80PlusGold" },
                    "estimate": {
                        "wall_w": 100.0,
                        "wall_low_w": 60.0,
                        "wall_high_w": 140.0,
                        "confidence": "Direct Telemetry",
                        "session_wh": 10.0,
                        "daily_kwh": 2.4,
                        "projected_daily_cost_usd": 0.34,
                        "breakdown": {
                            "apu_w": 15.0, "dgpu_w": 30.0, "board_and_ram_w": 25.0, "fans_w": 0.0, "peripherals_w": 5.0,
                            "vrm_loss_w": 5.0, "psu_loss_w": 15.0, "cable_and_mobo_loss_w": 3.0, "outlet_and_cord_loss_w": 2.0
                        }
                    }
                }),
            )
            .unwrap(),
            parse_node_power_sample(
                "ally-bat".into(),
                "linux".into(),
                true,
                &json!({
                    "config": { "supply": "Battery" },
                    "estimate": {
                        "wall_w": 0.0,
                        "wall_low_w": 0.0,
                        "wall_high_w": 0.0,
                        "confidence": "Direct Telemetry",
                        "session_wh": 5.0,
                        "daily_kwh": 0.0,
                        "projected_daily_cost_usd": 0.0,
                        "breakdown": {
                            "apu_w": 12.0, "dgpu_w": 0.0, "board_and_ram_w": 4.0, "fans_w": 2.0, "peripherals_w": 0.0,
                            "vrm_loss_w": 2.0, "psu_loss_w": 0.0, "cable_and_mobo_loss_w": 0.5, "outlet_and_cord_loss_w": 0.0
                        }
                    }
                }),
            )
            .unwrap(),
        ];

        let sum = FleetPowerSummary::compute(&samples);
        assert!((sum.nominal_wall_w - 300.0).abs() < 0.01);
        assert!((sum.envelope_low_w - 230.0).abs() < 0.01);
        assert!((sum.envelope_high_w - 370.0).abs() < 0.01);
        // Quadrature RSS: sqrt(30^2 + 40^2) = 50 W
        assert!((sum.rss_minus_w - 50.0).abs() < 0.01);
        assert!((sum.rss_plus_w - 50.0).abs() < 0.01);
        assert!((sum.likely_low_w - 250.0).abs() < 0.01);
        assert!((sum.likely_high_w - 350.0).abs() < 0.01);
        assert!((sum.total_battery_dc_w - 20.5).abs() < 0.01);
        assert_eq!(sum.confidence_label, "Mixed Fuzzy");
        let (nom_h, lo_h, hi_h) = sum.bluetti_300_hours.unwrap();
        assert!((nom_h - (2652.7 / 300.0)).abs() < 0.02);
        assert!(lo_h < nom_h && nom_h < hi_h);
        assert!((sum.circuit_15a_pct - (300.0 / 1440.0 * 100.0)).abs() < 0.05);
    }

    #[test]
    fn parse_energy_status_extracts_bluetti_snapshot_and_tier() {
        let payload = json!({
            "transport_mode": "auto",
            "tier": "tier4a_dc_wan_lora",
            "tier_label": "T4a DC WAN + LoRa",
            "wan_label": "Outage (Fiber Active)",
            "wan_backup": { "self_powered_rail": true },
            "snapshot": {
                "soc_pct": 14.0,
                "capacity_wh": 3014.4,
                "remaining_wh": 422.0,
                "grid_present": false,
                "ac_input_w": 0.0,
                "pv_input_w": 18.0,
                "ac_output_w": 0.0,
                "dc_output_w": 24.0,
                "net_power_w": -6.0,
                "eta_minutes": 4220,
                "source_transport": "modbus_tcp"
            }
        });
        let s = parse_energy_status("rpi-station-g3".into(), true, &payload);
        assert!(s.is_external);
        assert_eq!(s.host_name, "rpi-station-g3");
        assert_eq!(s.transport, "modbus_tcp");
        assert_eq!(s.tier_id, "tier4a_dc_wan_lora");
        assert!(s.self_powered_rail);
        assert!((s.soc_pct - 14.0).abs() < 0.01);
        assert!((s.dc_output_w - 24.0).abs() < 0.01);
        assert_eq!(s.eta_minutes, Some(4220));
    }
}
