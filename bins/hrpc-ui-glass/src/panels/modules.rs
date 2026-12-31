use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use hrpc_proto::{ModuleState, ModuleStatus};
use rust_glass::prelude::*;
use serde_json::Value;

#[derive(Default)]
pub struct ModulesPanel {
    inspector_method: String,
    inspector_params: String,
}

impl ModulesPanel {
    fn render_module_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>, m: &ModuleStatus) {
        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.strong(&m.name);
                ui.space(6.0);
                let (label, col) = match m.state {
                    ModuleState::Active => ("ACTIVE", Color::hex(0x34D399)),
                    ModuleState::Standby => ("STANDBY", Color::hex(0x38BDF8)),
                    ModuleState::Stopped => ("STOPPED", Color::gray(0.6)),
                    ModuleState::Degraded => ("DEGRADED", Color::hex(0xFB7185)),
                };
                badge_pill(ui, label, col);
                if m.exclusive_hardware {
                    ui.space(4.0);
                    badge_pill(ui, "EXCL HW", Color::hex(0xFBBF24));
                }
            });
            ui.caption(&format!("{} • v{} • {}", m.id, m.version, m.category));
            if !m.description.is_empty() {
                ui.secondary(&m.description);
            }
            if !m.capabilities.is_empty() {
                ui.caption(&format!("Caps: {}", m.capabilities.join(", ")));
            }
            if let Some(ref err) = m.last_error {
                ui.styled_text(
                    &format!("Error: {err}"),
                    TextStyle::new(ui.ctx.theme.caption_size),
                    Color::hex(0xFB7185),
                );
            }
            ui.horizontal_wrap(|ui| {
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
                if ui.button("Inspect").clicked() {
                    let method = format!("{}.status", m.id);
                    self.inspector_method = method.clone();
                    self.inspector_params = "{}".to_string();
                    ctx.client.custom_rpc(method, Value::Object(Default::default()));
                }
            });
        });
    }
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

        let mods = ctx.snap.active_modules().to_vec();
        if mods.is_empty() {
            ui.card(|ui| {
                ui.secondary("No modules reported yet.");
            });
        } else {
            let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 330.0, 3);
            if cols == 1 {
                for m in &mods {
                    self.render_module_card(ui, ctx, m);
                }
            } else {
                for chunk in mods.chunks(cols) {
                    ui.grid(cols, 10.0, |ui, c| {
                        if let Some(m) = chunk.get(c) {
                            self.render_module_card(ui, ctx, m);
                        }
                    });
                }
            }
        }

        // Generic RPC Inspector — operates any future HRPC module dynamically.
        if self.inspector_params.is_empty() {
            self.inspector_params = "{}".to_string();
        }
        ui.card(|ui| {
            ui.subheading("Generic Module RPC Inspector");
            ui.caption("Call any module method (e.g. energy.status, lora_mesh.status, library.status) on the active target.");
            let avail_w = ui.available_width();
            let field_w = ctx.display.input_width(avail_w, 0.36);
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.inspector_method)
                        .hint("module.method")
                        .width(field_w),
                );
                ui.add(
                    TextEdit::new(&mut self.inspector_params)
                        .hint("{}")
                        .width(field_w),
                );
                if ui.prominent_button("Invoke").clicked()
                    && !self.inspector_method.trim().is_empty()
                {
                    let parsed = serde_json::from_str::<Value>(self.inspector_params.trim())
                        .unwrap_or_else(|_| Value::Object(Default::default()));
                    ctx.client
                        .custom_rpc(self.inspector_method.trim(), parsed);
                }
            });
            if let Some((ref method, ref output)) = ctx.snap.custom_rpc_result {
                ui.caption(&format!("Response for {method}:"));
                ui.label(output);
            }
        });
    }
}
