use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;

pub struct FleetPanel;

impl FleetPanel {
    fn render_slots_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        ui.card(|ui| {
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
                    ui.label(&format!(
                        "Slot {} ({})  •  :{}  •  PID {:?}  •  Healthy: {}  •  {mb:.1} MB  •  {hash}",
                        s.slot.as_str().to_uppercase(),
                        s.role.as_str(),
                        s.port,
                        s.pid,
                        s.healthy
                    ));
                }
                if let Some(ref ld) = e.last_deploy {
                    ui.caption(&format!("Last deploy: {ld}"));
                }
            } else {
                ui.secondary("Edge status unavailable.");
            }

            ui.horizontal(|ui| {
                if ui.prominent_button("Hot-Swap Slot A ↔ B").clicked() {
                    ctx.client.edge_post("/edge/v1/swap", "Hot-swapping slots…");
                }
                if ui.button("Rollback").clicked() {
                    ctx.client.edge_post("/edge/v1/rollback", "Rolling back slot…");
                }
            });
        });
    }

    fn render_peers_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        ui.card(|ui| {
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
                    ui.horizontal(|ui| {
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
        });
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

    fn is_available(&self, _snap: &UiSnapshot) -> bool {
        true
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 440.0, 2);
        if cols >= 2 {
            ui.grid(2, 10.0, |ui, col| {
                if col == 0 {
                    self.render_slots_card(ui, ctx);
                } else {
                    self.render_peers_card(ui, ctx);
                }
            });
        } else {
            self.render_slots_card(ui, ctx);
            self.render_peers_card(ui, ctx);
        }
    }
}
