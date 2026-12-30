use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use hrpc_proto::ModuleState;
use rust_glass::prelude::*;
use serde_json::Value;

#[derive(Default)]
pub struct ModulesPanel {
    inspector_method: String,
    inspector_params: String,
}

impl GlassPanel for ModulesPanel {
    fn id(&self) -> &'static str {
        "modules"
    }

    fn title(&self) -> &'static str {
        "Modules"
    }

    fn icon(&self) -> Icon {
        Icon::Layers
    }

    fn is_available(&self, _snap: &UiSnapshot) -> bool {
        true
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("Hot-Pluggable Modules");
                ui.space(8.0);
                if ui.button("Refresh").clicked() {
                    ctx.client.refresh_now();
                }
            });
            ui.secondary(
                "Enable, disable, or restart any module live without interrupting peer connections or detached workloads.",
            );
        });

        let mods = ctx.snap.active_modules();
        if mods.is_empty() {
            ui.card(|ui| {
                ui.secondary("No modules reported yet.");
            });
        } else {
            for m in mods {
                ui.card(|ui| {
                    ui.horizontal(|ui| {
                        ui.strong(&m.name);
                        ui.space(6.0);
                        ui.caption(&format!("{} • v{}", m.id, m.version));
                        ui.space(8.0);
                        let (label, col) = match m.state {
                            ModuleState::Active => ("ACTIVE", Color::hex(0x34D399)),
                            ModuleState::Standby => ("STANDBY", Color::hex(0x38BDF8)),
                            ModuleState::Stopped => ("STOPPED", Color::gray(0.6)),
                            ModuleState::Degraded => ("DEGRADED", Color::hex(0xFB7185)),
                        };
                        badge_pill(ui, label, col);
                        if m.exclusive_hardware {
                            ui.space(4.0);
                            badge_pill(ui, "EXCLUSIVE HW", Color::hex(0xFBBF24));
                        }
                    });
                    if !m.description.is_empty() {
                        ui.secondary(&m.description);
                    }
                    if !m.capabilities.is_empty() {
                        ui.caption(&format!("Capabilities: {}", m.capabilities.join(", ")));
                    }
                    if let Some(ref err) = m.last_error {
                        ui.styled_text(
                            &format!("Last error: {err}"),
                            TextStyle::new(ui.ctx.theme.caption_size),
                            Color::hex(0xFB7185),
                        );
                    }
                    ui.horizontal(|ui| {
                        let next_lbl = if m.enabled { "Disable" } else { "Enable" };
                        let resp = if m.enabled {
                            ui.button(next_lbl)
                        } else {
                            ui.prominent_button(next_lbl)
                        };
                        if resp.clicked() {
                            ctx.client.toggle_module(&m.id, !m.enabled);
                        }
                        if ui.button("Restart").clicked() {
                            ctx.client.restart_module(&m.id);
                        }
                        if ui.button("Inspect .status").clicked() {
                            let method = format!("{}.status", m.id);
                            self.inspector_method = method.clone();
                            self.inspector_params = "{}".to_string();
                            ctx.client.custom_rpc(method, Value::Object(Default::default()));
                        }
                    });
                });
            }
        }

        // Generic RPC Inspector — lets any future HRPC module be operated before dedicated UI exists.
        if self.inspector_params.is_empty() {
            self.inspector_params = "{}".to_string();
        }
        ui.card(|ui| {
            ui.subheading("Generic Module RPC Inspector");
            ui.caption("Call any module method (e.g. energy.status, lora_mesh.status, library.status) on the active target.");
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.inspector_method)
                        .hint("module.method")
                        .width(240.0),
                );
                ui.add(
                    TextEdit::new(&mut self.inspector_params)
                        .hint("{}")
                        .width(240.0),
                );
                if ui.prominent_button("Invoke").clicked() && !self.inspector_method.trim().is_empty() {
                    let parsed = serde_json::from_str::<Value>(self.inspector_params.trim())
                        .unwrap_or_else(|_| Value::Object(Default::default()));
                    ctx.client.custom_rpc(self.inspector_method.trim(), parsed);
                }
            });
            if let Some((ref method, ref output)) = ctx.snap.custom_rpc_result {
                ui.caption(&format!("Response for {method}:"));
                ui.label(output);
            }
        });
    }
}
