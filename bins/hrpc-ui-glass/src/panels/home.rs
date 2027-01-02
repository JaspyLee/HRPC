//! Dynamic ecosystem Home pane featuring the live Fleet Wire ticker,
//! real-time multi-PC status matrix, fleet pulse summary, and RF-interlocked
//! Meshtastic emergency phone relay controls.

use super::fleet::{
    collect_energy_hosts, collect_lora_hosts, collect_power_peers, parse_energy_status,
    parse_lora_status, parse_node_power_sample, FleetPowerSummary,
};
use super::{badge_pill, GlassPanel, PanelContext, PanelScope};
use crate::client::UiSnapshot;
use crate::layout::{render_modular_grid, TileSpec};
use hrpc_proto::{format_lora_emergency_text, WireChannel, WirePacket, WirePriority};
use rust_glass::prelude::*;
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

const EXT_COLOR: Color = Color::hex(0xA78BFA);
const LOCAL_COLOR: Color = Color::hex(0x34D399);
const WARN_COLOR: Color = Color::hex(0xFBBF24);
const CRIT_COLOR: Color = Color::hex(0xFB7185);
const INFO_COLOR: Color = Color::hex(0x38BDF8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TickerFilter {
    All,
    Alerts,
    Updates,
    Power,
    Mesh,
}

impl TickerFilter {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Alerts,
        Self::Updates,
        Self::Power,
        Self::Mesh,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Alerts => "Alerts",
            Self::Updates => "Updates",
            Self::Power => "Power",
            Self::Mesh => "Mesh",
        }
    }

    fn matches(self, pkt: &WirePacket) -> bool {
        match self {
            Self::All => true,
            Self::Alerts => {
                pkt.priority >= WirePriority::Warning
                    || matches!(pkt.channel, WireChannel::Alert | WireChannel::Thermal)
            }
            Self::Updates => pkt.channel == WireChannel::Update,
            Self::Power => pkt.channel == WireChannel::Power,
            Self::Mesh => matches!(pkt.channel, WireChannel::Mesh | WireChannel::Operator),
        }
    }
}

pub struct HomePanel {
    filter: TickerFilter,
    draft_msg: String,
    draft_prio_idx: usize,
}

impl Default for HomePanel {
    fn default() -> Self {
        Self {
            filter: TickerFilter::All,
            draft_msg: String::new(),
            draft_prio_idx: 0,
        }
    }
}

fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn format_age(ts_epoch_s: u64, now_s: u64) -> String {
    if ts_epoch_s == 0 || now_s < ts_epoch_s {
        return "now".into();
    }
    let delta = now_s - ts_epoch_s;
    if delta < 60 {
        format!("{delta}s")
    } else if delta < 3600 {
        format!("{}m", delta / 60)
    } else if delta < 86_400 {
        format!("{}h", delta / 3600)
    } else {
        format!("{}d", delta / 86_400)
    }
}

fn priority_color(prio: WirePriority) -> Color {
    match prio {
        WirePriority::Emergency | WirePriority::Critical => CRIT_COLOR,
        WirePriority::Warning => WARN_COLOR,
        WirePriority::Notice => INFO_COLOR,
        WirePriority::Info => LOCAL_COLOR,
    }
}

fn parse_wire_feed(val: &Value) -> Vec<WirePacket> {
    let Some(arr) = val.get("packets").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| serde_json::from_value::<WirePacket>(item.clone()).ok())
        .collect()
}

fn resolve_wire_host(snap: &UiSnapshot) -> Option<(Option<String>, String)> {
    if snap.module_enabled("wire") {
        return Some((None, snap.node_display_name()));
    }
    let current_node_id = snap.manifest.as_ref().map(|m| m.node_id.as_str());
    snap.peers
        .iter()
        .find(|p| {
            p.online
                && p.node_id.as_deref() != current_node_id
                && (p.modules.iter().any(|m| m.id == "wire" && m.enabled)
                    || p.capabilities.iter().any(|c| c == "fleet_wire"))
        })
        .map(|p| (Some(p.name.clone()), p.name.clone()))
}

fn service_badges_for_caps(caps: &[String]) -> Vec<&'static str> {
    let mut out = Vec::new();
    if caps.iter().any(|c| c == "comfyui") {
        out.push("CUI");
    }
    if caps.iter().any(|c| c == "openai_compat" || c == "lmrunner") {
        out.push("LLM");
    }
    if caps.iter().any(|c| c == "bluetti_elite_300" || c == "energy_telemetry") {
        out.push("Energy");
    }
    if caps.iter().any(|c| c == "lora_mesh" || c == "bq_station_g3") {
        out.push("RF Radio");
    }
    if caps.iter().any(|c| c == "gpu_metal") {
        out.push("Metal");
    }
    if caps.iter().any(|c| c == "pixel_matrix") {
        out.push("RYUO");
    }
    out
}

impl HomePanel {
    fn render_top_ticker(
        &self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        wire_target: Option<&Option<String>>,
        packets: &[WirePacket],
        unread: usize,
        now_s: u64,
    ) {
        let featured = packets
            .iter()
            .filter(|p| !p.acked && p.priority >= WirePriority::Critical)
            .max_by_key(|p| (p.priority, p.ts_epoch_s))
            .or_else(|| packets.first());

        ui.card(|ui| {
            ui.horizontal_wrap(|ui| {
                ui.label("LIVE TICKER");
                if unread > 0 {
                    badge_pill(ui, &format!("{unread} new"), WARN_COLOR);
                } else {
                    badge_pill(ui, "Clear", LOCAL_COLOR);
                }
                if let Some(pkt) = featured {
                    let pcol = priority_color(pkt.priority);
                    badge_pill(ui, pkt.priority.short_tag(), pcol);
                    let is_local = pkt.from_node.eq_ignore_ascii_case(&ctx.snap.node_display_name());
                    badge_pill(
                        ui,
                        &pkt.from_node,
                        if is_local { LOCAL_COLOR } else { EXT_COLOR },
                    );
                    let text = if pkt.code.is_empty() {
                        pkt.body.clone()
                    } else {
                        format!("{}: {}", pkt.code, pkt.body)
                    };
                    ui.label(&text);
                    ui.caption(&format!(
                        "{} · {} B{}",
                        format_age(pkt.ts_epoch_s, now_s),
                        pkt.wire_bytes,
                        if pkt.lora_relayed { " · LoRa RF" } else { "" }
                    ));
                    if !pkt.acked
                        && let Some(target) = wire_target
                        && ui.button("Ack").clicked()
                    {
                        ctx.client.call_rpc_on(
                            target.clone(),
                            "wire.ack",
                            json!({ "id": pkt.id, "from_id": pkt.from_id }),
                            None,
                            true,
                        );
                    }
                } else {
                    ui.caption("No Fleet Wire events received yet — watching all HRPC nodes.");
                }
            });
        });
    }

    fn render_ticker_tile(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        wire_target: Option<&Option<String>>,
        wire_status: Option<&Value>,
        packets: &[WirePacket],
        now_s: u64,
    ) {
        ui.horizontal_wrap(|ui| {
            ui.heading("Fleet Wire");
            ui.space(6.0);
            badge_pill(ui, "<= 195 B pkt", INFO_COLOR);
            let relayed = wire_status
                .and_then(|v| v.get("lora_relayed_count"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if relayed > 0 {
                badge_pill(ui, &format!("{relayed} RF"), EXT_COLOR);
            }
        });

        ui.horizontal_wrap(|ui| {
            for f in TickerFilter::ALL {
                let btn = if self.filter == f {
                    ui.prominent_button(f.label())
                } else {
                    ui.button(f.label())
                };
                if btn.clicked() {
                    self.filter = f;
                }
            }
            if let Some(target) = wire_target
                && ui.button("Ack All").clicked()
            {
                ctx.client.call_rpc_on(
                    target.clone(),
                    "wire.ack",
                    json!({ "all": true }),
                    Some("Acknowledged all Fleet Wire alerts".into()),
                    true,
                );
            }
        });

        ui.space(4.0);

        let local_name = ctx.snap.node_display_name();
        let filtered: Vec<&WirePacket> = packets
            .iter()
            .filter(|p| self.filter.matches(p))
            .take(14)
            .collect();
        if filtered.is_empty() {
            ui.caption("No packets match this filter yet.");
        } else {
            for pkt in filtered {
                let pcol = priority_color(pkt.priority);
                let is_local = pkt.from_node.eq_ignore_ascii_case(&local_name);
                ui.horizontal_wrap(|ui| {
                    badge_pill(ui, pkt.priority.short_tag(), pcol);
                    badge_pill(
                        ui,
                        &pkt.from_node,
                        if is_local { LOCAL_COLOR } else { EXT_COLOR },
                    );
                    ui.caption(pkt.channel.label());
                    if !pkt.code.is_empty() {
                        ui.label(&pkt.code);
                    }
                    ui.label(&pkt.body);
                    ui.caption(&format!(
                        "{} · {}B{}{}",
                        format_age(pkt.ts_epoch_s, now_s),
                        pkt.wire_bytes,
                        if pkt.lora_relayed { " · RF" } else { "" },
                        if pkt.acked { " · ack" } else { "" }
                    ));
                });
            }
        }

        ui.space(6.0);
        ui.separator();
        ui.space(4.0);

        // Broadcast composer with live LoRa emergency text byte preview.
        let prios = [
            ("info", "Info", WirePriority::Info),
            ("warning", "Warn", WirePriority::Warning),
            ("emergency", "Emergency", WirePriority::Emergency),
        ];
        let (prio_key, _prio_lbl, prio_enum) = prios[self.draft_prio_idx.min(prios.len() - 1)];

        ui.horizontal_wrap(|ui| {
            let tw = ctx.display.input_width(ui.available_width(), 0.62);
            ui.add(
                TextEdit::new(&mut self.draft_msg)
                    .hint("Broadcast message across HRPC ecosystem…")
                    .width(tw),
            );
            for (idx, (_k, lbl, _p)) in prios.iter().enumerate() {
                let btn = if self.draft_prio_idx == idx {
                    ui.prominent_button(lbl)
                } else {
                    ui.button(lbl)
                };
                if btn.clicked() {
                    self.draft_prio_idx = idx;
                }
            }
            if let Some(target) = wire_target
                && ui.prominent_button("Broadcast").clicked()
            {
                let msg = self.draft_msg.trim().to_string();
                if !msg.is_empty() {
                    ctx.client.call_rpc_on(
                        target.clone(),
                        "wire.emit",
                        json!({
                            "channel": "operator",
                            "priority": prio_key,
                            "code": if prio_enum >= WirePriority::Emergency { "OP_EMERG" } else { "OP_MSG" },
                            "body": msg,
                            "lora_eligible": prio_enum >= WirePriority::Emergency,
                        }),
                        Some("Broadcast sent to Fleet Wire".into()),
                        true,
                    );
                    self.draft_msg.clear();
                }
            }
        });

        let preview_pkt = WirePacket {
            id: 0,
            from_node: local_name,
            from_id: String::new(),
            to_node: None,
            channel: WireChannel::Operator,
            priority: prio_enum,
            hop_limit: 3,
            want_ack: prio_enum >= WirePriority::Warning,
            lora_eligible: prio_enum >= WirePriority::Emergency,
            ts_epoch_s: now_s,
            code: if prio_enum >= WirePriority::Emergency {
                "OP_EMERG".into()
            } else {
                "OP_MSG".into()
            },
            body: if self.draft_msg.trim().is_empty() {
                "<message>".into()
            } else {
                self.draft_msg.trim().into()
            },
            lora_relayed: false,
            acked: false,
            wire_bytes: 0,
        };
        let lora_preview = format_lora_emergency_text(&preview_pkt);
        ui.caption(&format!(
            "LoRa phone preview ({}/200 B): {}",
            lora_preview.len(),
            lora_preview
        ));

        ui.space(4.0);
        // Emergency Meshtastic relay toggle & live status.
        let relay_on = wire_status
            .and_then(|v| v.get("lora_emergency_relay"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let gw_host = wire_status
            .and_then(|v| v.get("lora_gateway_host"))
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        let last_lora = wire_status
            .and_then(|v| v.get("last_lora_status"))
            .and_then(|v| v.as_str())
            .unwrap_or("RF standby — respects antenna_confirmed interlock");

        ui.horizontal_wrap(|ui| {
            badge_pill(
                ui,
                if relay_on { "Emergency -> RF Radio ON" } else { "Emergency -> RF Radio OFF" },
                if relay_on { WARN_COLOR } else { Color::gray(0.6) },
            );
            ui.caption(&format!("Gateway: {gw_host}"));
            if let Some(target) = wire_target {
                let lbl = if relay_on { "Disable RF Relay" } else { "Enable RF Relay" };
                if ui.button(lbl).clicked() {
                    ctx.client.call_rpc_on(
                        target.clone(),
                        "wire.set_policy",
                        json!({ "lora_emergency_relay": !relay_on }),
                        Some(format!(
                            "Emergency LoRa relay -> {}",
                            if !relay_on { "ON" } else { "OFF" }
                        )),
                        true,
                    );
                }
            }
        });
        ui.caption(last_lora);
    }

    fn render_ecosystem_tile(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let local_name = ctx.snap.node_display_name();
        let current_node_id = ctx.snap.manifest.as_ref().map(|m| m.node_id.as_str());
        let offline_count = ctx
            .snap
            .peers
            .iter()
            .filter(|p| !p.online && p.node_id.is_some())
            .count();

        ui.horizontal_wrap(|ui| {
            ui.heading("Live PC Ecosystem");
            ui.space(6.0);
            let online_hrpc = 1 + ctx
                .snap
                .peers
                .iter()
                .filter(|p| p.online && p.node_id.is_some() && p.node_id.as_deref() != current_node_id)
                .count();
            badge_pill(ui, &format!("{online_hrpc} online"), LOCAL_COLOR);
            if offline_count > 0 {
                badge_pill(ui, &format!("{offline_count} offline"), Color::gray(0.55));
            }
        });

        // Local node row
        let local_caps: Vec<String> = ctx
            .snap
            .active_modules()
            .iter()
            .filter(|m| m.enabled)
            .flat_map(|m| m.capabilities.iter().cloned())
            .collect();
        let local_sha = ctx
            .snap
            .manifest
            .as_ref()
            .and_then(|m| m.update.as_ref())
            .map(|u| u.git_sha.as_str())
            .unwrap_or("—");
        self.render_node_row(
            ui,
            ctx,
            &local_name,
            ctx.snap.node_os(),
            None,
            false,
            ctx.snap.rpc("telemetry.snapshot"),
            ctx.snap.rpc("power.status"),
            &local_caps,
            local_sha,
        );

        // Online HRPC peers
        let mut peers: Vec<_> = ctx
            .snap
            .peers
            .iter()
            .filter(|p| p.online && p.node_id.is_some() && p.node_id.as_deref() != current_node_id)
            .collect();
        peers.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

        for p in peers {
            let p_tel = ctx.snap.rpc_for(Some(&p.name), "telemetry.snapshot");
            let p_pwr = ctx.snap.rpc_for(Some(&p.name), "power.status");
            let p_sha = p
                .update
                .as_ref()
                .map(|u| u.git_sha.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("—");
            self.render_node_row(
                ui,
                ctx,
                &p.name,
                &p.os,
                p.rtt_ms,
                true,
                p_tel,
                p_pwr,
                &p.capabilities,
                p_sha,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node_row(
        &self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        name: &str,
        os: &str,
        rtt_ms: Option<u64>,
        is_external: bool,
        tel: Option<&Value>,
        pwr: Option<&Value>,
        caps: &[String],
        sha: &str,
    ) {
        ui.separator();
        ui.horizontal_wrap(|ui| {
            badge_pill(ui, if is_external { "Ext." } else { "Local" }, if is_external { EXT_COLOR } else { LOCAL_COLOR });
            ui.label(name);
            let meta = if let Some(rtt) = rtt_ms {
                format!("{os} · {rtt}ms · {sha}")
            } else {
                format!("{os} · {sha}")
            };
            ui.caption(&meta);
            if is_external && ui.button("Inspect").clicked() {
                ctx.client.set_target(name);
            }
        });

        let mut parts = Vec::new();
        if let Some(t) = tel {
            if let Some(ct) = t.pointer("/cpu/temp_c").and_then(|v| v.as_f64()) {
                parts.push(format!("CPU {ct:.0}°C"));
            }
            if let Some(cu) = t.pointer("/cpu/util_pct").and_then(|v| v.as_f64()) {
                parts.push(format!("{cu:.0}%"));
            }
            if let Some(gt) = t.pointer("/gpu/temp_c").and_then(|v| v.as_f64()) {
                parts.push(format!("GPU {gt:.0}°C"));
            }
            if let Some(gw) = t.pointer("/gpu/power_w").and_then(|v| v.as_f64()) {
                parts.push(format!("{gw:.0}W"));
            }
        }
        if let Some(wall) = pwr.and_then(|p| p.pointer("/estimate/wall_w")).and_then(|v| v.as_f64()) {
            parts.push(format!("Wall {wall:.0}W"));
        }
        let metrics_line = if parts.is_empty() {
            "Telemetry polling…".to_string()
        } else {
            parts.join(" · ")
        };

        let badges = service_badges_for_caps(caps);
        ui.horizontal_wrap(|ui| {
            ui.caption(&metrics_line);
            for b in badges {
                badge_pill(ui, b, INFO_COLOR);
            }
        });
    }

    fn render_pulse_tile(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        ui.heading("Ecosystem Pulse");

        // 1. Fleet Fuzzy Wall Power
        let mut samples = Vec::new();
        if let Some(local_p) = ctx.snap.rpc("power.status")
            && let Some(s) = parse_node_power_sample(
                ctx.snap.node_display_name(),
                ctx.snap.node_os().to_string(),
                false,
                local_p,
            )
        {
            samples.push(s);
        }
        for (name, os) in collect_power_peers(ctx.snap) {
            if let Some(v) = ctx.snap.rpc_for(Some(&name), "power.status")
                && let Some(s) = parse_node_power_sample(name, os, true, v)
            {
                samples.push(s);
            }
        }
        let summary = FleetPowerSummary::compute(&samples);

        // 2. Energy & LoRa summaries
        let energy_sample = collect_energy_hosts(ctx.snap)
            .into_iter()
            .find_map(|(target, name)| {
                let is_ext = target.is_some();
                let v = ctx.snap.rpc_for(target.as_deref(), "energy.status")?;
                Some(parse_energy_status(name, is_ext, v))
            });
        let lora_sample = collect_lora_hosts(ctx.snap)
            .into_iter()
            .find_map(|(target, name)| {
                let is_ext = target.is_some();
                let v = ctx.snap.rpc_for(target.as_deref(), "lora_mesh.status")?;
                Some(parse_lora_status(name, is_ext, v))
            });

        // 3. SHA alignment
        let local_sha = ctx
            .snap
            .manifest
            .as_ref()
            .and_then(|m| m.update.as_ref())
            .map(|u| u.git_sha.as_str())
            .unwrap_or("—");
        let current_node_id = ctx.snap.manifest.as_ref().map(|m| m.node_id.as_str());
        let online_peers: Vec<_> = ctx
            .snap
            .peers
            .iter()
            .filter(|p| p.online && p.node_id.is_some() && p.node_id.as_deref() != current_node_id)
            .collect();
        let aligned = online_peers
            .iter()
            .filter(|p| p.update.as_ref().is_some_and(|u| u.git_sha == local_sha))
            .count();

        ui.horizontal_wrap(|ui| {
            ui.label(&format!(
                "Total Wall Power: {:.0} W ({:.0}–{:.0} W, {:.0}% of 15A)",
                summary.nominal_wall_w,
                summary.likely_low_w,
                summary.likely_high_w,
                summary.circuit_15a_pct
            ));
            badge_pill(ui, summary.confidence_label, INFO_COLOR);
            badge_pill(
                ui,
                &format!("SHA {local_sha} · {}/{} aligned", aligned + 1, online_peers.len() + 1),
                if aligned == online_peers.len() { LOCAL_COLOR } else { WARN_COLOR },
            );
        });

        ui.horizontal_wrap(|ui| {
            if let Some(en) = energy_sample {
                let eta = en
                    .eta_minutes
                    .map(|m| format!(" · {}h {}m", m / 60, m % 60))
                    .unwrap_or_default();
                let col = if en.grid_present {
                    LOCAL_COLOR
                } else if en.soc_pct <= 25.0 {
                    CRIT_COLOR
                } else {
                    WARN_COLOR
                };
                badge_pill(
                    ui,
                    &format!(
                        "Bluetti {:.0}% ({:.0}W DC / {:.0}W PV){eta}",
                        en.soc_pct, en.dc_output_w, en.pv_input_w
                    ),
                    col,
                );
                ui.caption(&format!("{} · {}", en.tier_label, en.wan_label));
            }
            if let Some(lr) = lora_sample {
                let col = if !lr.connected {
                    CRIT_COLOR
                } else if lr.tx_enabled {
                    LOCAL_COLOR
                } else {
                    WARN_COLOR
                };
                badge_pill(
                    ui,
                    &format!(
                        "RF Radio {} · {} nbrs · RX {} / TX {}",
                        if lr.tx_enabled { "TX Armed" } else { "RX-Only" },
                        lr.neighbor_count,
                        lr.packets_rx,
                        lr.packets_tx
                    ),
                    col,
                );
            }
        });
    }
}

impl GlassPanel for HomePanel {
    fn id(&self) -> &'static str {
        "home"
    }

    fn title(&self) -> &'static str {
        "Home"
    }

    fn icon(&self) -> Icon {
        Icon::Home
    }

    fn scope(&self) -> PanelScope {
        PanelScope::FleetOverview
    }

    fn is_available(&self, _snap: &UiSnapshot) -> bool {
        true
    }

    fn poll_methods(&self, snap: &UiSnapshot) -> Vec<&'static str> {
        let mut methods = vec!["telemetry.snapshot", "power.status"];
        if snap.module_enabled("wire") {
            methods.push("wire.status");
            methods.push("wire.feed");
        }
        if snap.module_enabled("update") {
            methods.push("update.status");
        }
        methods
    }

    fn targeted_polls(&self, snap: &UiSnapshot) -> Vec<(Option<String>, String)> {
        let mut polls = Vec::new();
        for (name, _os) in collect_power_peers(snap) {
            polls.push((Some(name.clone()), "power.status".to_string()));
            polls.push((Some(name), "telemetry.snapshot".to_string()));
        }
        for (target, _name) in collect_energy_hosts(snap) {
            if target.is_some() {
                polls.push((target, "energy.status".to_string()));
            }
        }
        for (target, _name) in collect_lora_hosts(snap) {
            if target.is_some() {
                polls.push((target, "lora_mesh.status".to_string()));
            }
        }
        if !snap.module_enabled("wire")
            && let Some((Some(host), _)) = resolve_wire_host(snap)
        {
            polls.push((Some(host.clone()), "wire.status".to_string()));
            polls.push((Some(host), "wire.feed".to_string()));
        }
        polls
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let now_s = epoch_now();
        let wire_host = resolve_wire_host(ctx.snap);
        let wire_target = wire_host.as_ref().map(|(t, _)| t);
        let wire_status = wire_target.and_then(|t| ctx.snap.rpc_for(t.as_deref(), "wire.status"));
        let wire_feed_val = wire_target.and_then(|t| ctx.snap.rpc_for(t.as_deref(), "wire.feed"));
        let packets = wire_feed_val.map(parse_wire_feed).unwrap_or_default();
        let unread = wire_status
            .and_then(|v| v.get("unread_count"))
            .and_then(|v| v.as_u64())
            .unwrap_or_else(|| packets.iter().filter(|p| !p.acked).count() as u64) as usize;

        self.render_top_ticker(ui, ctx, wire_target, &packets, unread, now_s);
        ui.space(ctx.display.spacing * 0.6);

        let specs = [
            TileSpec {
                id: "home_ticker",
                default_width_frac: 0.58,
                min_width_pt: 340.0,
            },
            TileSpec {
                id: "home_ecosystem",
                default_width_frac: 0.42,
                min_width_pt: 320.0,
            },
            TileSpec {
                id: "home_pulse",
                default_width_frac: 1.0,
                min_width_pt: 320.0,
            },
        ];

        render_modular_grid(ui, ctx, "home", &specs, |ui, ctx, tile_id| match tile_id {
            "home_ticker" => {
                self.render_ticker_tile(ui, ctx, wire_target, wire_status, &packets, now_s);
            }
            "home_ecosystem" => self.render_ecosystem_tile(ui, ctx),
            "home_pulse" => self.render_pulse_tile(ui, ctx),
            _ => {}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_proto::{ModuleState, ModuleStatus};

    fn sample_pkt(id: u32, chan: WireChannel, prio: WirePriority, body: &str) -> WirePacket {
        WirePacket {
            id,
            from_node: "hrpc-rpi".into(),
            from_id: "node-rpi".into(),
            to_node: None,
            channel: chan,
            priority: prio,
            hop_limit: 3,
            want_ack: false,
            lora_eligible: prio >= WirePriority::Emergency,
            ts_epoch_s: 1_798_700_000,
            code: "EVT".into(),
            body: body.into(),
            lora_relayed: false,
            acked: false,
            wire_bytes: 64,
        }
    }

    #[test]
    fn parse_wire_feed_and_filters_work() {
        let val = json!({
            "packets": [
                sample_pkt(1, WireChannel::Power, WirePriority::Emergency, "grid out"),
                sample_pkt(2, WireChannel::Update, WirePriority::Notice, "sha ready"),
                sample_pkt(3, WireChannel::System, WirePriority::Info, "boot"),
            ]
        });
        let pkts = parse_wire_feed(&val);
        assert_eq!(pkts.len(), 3);
        assert!(TickerFilter::Alerts.matches(&pkts[0]));
        assert!(!TickerFilter::Alerts.matches(&pkts[2]));
        assert!(TickerFilter::Updates.matches(&pkts[1]));
        assert!(TickerFilter::Power.matches(&pkts[0]));
        assert!(TickerFilter::All.matches(&pkts[2]));
    }

    #[test]
    fn format_age_handles_seconds_minutes_hours_days() {
        assert_eq!(format_age(100, 100), "0s");
        assert_eq!(format_age(100, 145), "45s");
        assert_eq!(format_age(100, 280), "3m");
        assert_eq!(format_age(100, 7400), "2h");
        assert_eq!(format_age(100, 180_000), "2d");
    }

    #[test]
    fn home_panel_always_available_and_requests_wire_polls() {
        let panel = HomePanel::default();
        let snap = UiSnapshot {
            online: true,
            modules: vec![ModuleStatus {
                id: "wire".into(),
                name: "Fleet Wire".into(),
                category: "Mesh".into(),
                version: "0.1.0".into(),
                description: String::new(),
                enabled: true,
                state: ModuleState::Active,
                exclusive_hardware: false,
                capabilities: vec!["fleet_wire".into()],
                last_error: None,
            }],
            ..Default::default()
        };
        assert!(panel.is_available(&snap));
        let polls = panel.poll_methods(&snap);
        assert!(polls.contains(&"wire.status"));
        assert!(polls.contains(&"wire.feed"));
        assert!(polls.contains(&"telemetry.snapshot"));
        assert!(polls.contains(&"power.status"));
    }
}
