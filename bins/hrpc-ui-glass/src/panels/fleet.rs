use super::{badge_pill, GlassPanel, PanelContext, PanelScope};
use crate::client::UiSnapshot;
use crate::layout::{render_modular_grid, TileSpec};
use rust_glass::prelude::*;
use serde_json::Value;

const EXT_COLOR: Color = Color::hex(0xA78BFA);
const CIRCUIT_15A_CONTINUOUS_W: f32 = 1440.0;
const BLUETTI_ELITE_300_USABLE_WH: f32 = 2652.7;

pub struct FleetPanel;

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

fn parse_node_power_sample(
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

fn collect_power_peers(snap: &UiSnapshot) -> Vec<(String, String)> {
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

impl FleetPanel {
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

    fn targeted_polls(&self, snap: &UiSnapshot) -> Vec<(Option<String>, String)> {
        collect_power_peers(snap)
            .into_iter()
            .map(|(name, _)| (Some(name), "power.status".to_string()))
            .collect()
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        const SPECS: &[TileSpec] = &[
            TileSpec {
                id: "fleet_power",
                default_width_frac: 1.0,
                min_width_pt: 360.0,
            },
            TileSpec {
                id: "slots",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
            TileSpec {
                id: "peers",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
        ];
        render_modular_grid(ui, ctx, "fleet", SPECS, |ui, ctx, id| match id {
            "fleet_power" => self.render_fleet_power_card(ui, ctx),
            "slots" => self.render_slots_card(ui, ctx),
            "peers" => self.render_peers_card(ui, ctx),
            _ => {}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
}
