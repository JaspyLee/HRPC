use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;
use serde_json::json;

#[derive(Default)]
pub struct AiPanel {
    slot_path: String,
    show_logs: bool,
}

impl AiPanel {
    fn studio_url(ctx: &PanelContext<'_>, view: &str) -> String {
        let base = ctx.client.base_url();
        if ctx.snap.is_local() {
            format!("{base}/models#{view}")
        } else {
            format!("{base}/models?target={}#{view}", ctx.snap.target)
        }
    }

    fn render_comfy_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let st = ctx.snap.rpc("ai.status");
        let running = st
            .and_then(|v| v.get("comfy_running").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let nodes_cnt = st
            .and_then(|v| {
                v.pointer("/comfy_slot/custom_nodes_count")
                    .and_then(|x| x.as_u64())
            })
            .unwrap_or(0);
        let vram_str = st
            .and_then(|v| v.pointer("/comfy_stats/devices/0"))
            .and_then(|d| {
                let tot = d.get("vram_total")?.as_f64()?;
                let free = d.get("vram_free")?.as_f64()?;
                Some(format!(
                    "  •  VRAM {:.1}/{:.1} GB",
                    (tot - free) / 1_073_741_824.0,
                    tot / 1_073_741_824.0
                ))
            })
            .unwrap_or_default();

        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("ComfyUI Runner");
                ui.space(8.0);
                badge_pill(
                    ui,
                    if running { "ONLINE" } else { "STOPPED" },
                    if running {
                        Color::hex(0x34D399)
                    } else {
                        Color::gray(0.6)
                    },
                );
                ui.space(6.0);
                ui.caption(&format!("{nodes_cnt} custom nodes{vram_str}"));
            });

            ui.horizontal(|ui| {
                if ui.prominent_button("Launch").clicked() {
                    ctx.client.call_rpc(
                        "ai.comfy_launch",
                        json!({}),
                        Some("Launching ComfyUI…".into()),
                        true,
                    );
                }
                if ui.add(Button::new("Stop").tinted(Color::RED)).clicked() {
                    ctx.client.call_rpc(
                        "ai.comfy_stop",
                        json!({}),
                        Some("Stopping ComfyUI…".into()),
                        true,
                    );
                }
                if ui.button("Interrupt").clicked() {
                    ctx.client.call_rpc(
                        "ai.comfy_interrupt",
                        json!({}),
                        Some("Interrupted queue".into()),
                        false,
                    );
                }
                if ui.button("Free VRAM").clicked() {
                    ctx.client.call_rpc(
                        "ai.comfy_free",
                        json!({}),
                        Some("VRAM freed".into()),
                        false,
                    );
                }
                if ui.button("Tail Logs").clicked() {
                    self.show_logs = !self.show_logs;
                    if self.show_logs {
                        ctx.client
                            .call_rpc("ai.comfy_logs", json!({ "max_lines": 40 }), None, false);
                    }
                }
            });

            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.slot_path)
                        .hint("Existing ComfyUI or Data path…")
                        .width(ctx.display.input_width(ui.available_width(), 0.56)),
                );
                if ui.button("Slot In").clicked() && !self.slot_path.trim().is_empty() {
                    ctx.client.call_rpc(
                        "ai.comfy_slot_in",
                        json!({ "path": self.slot_path.trim(), "import_launch_args": true }),
                        Some("ComfyUI slotted in".into()),
                        true,
                    );
                }
            });

            if self.show_logs
                && let Some(logs) = ctx.snap.rpc("ai.comfy_logs")
                && let Some(lines) = logs.get("lines").and_then(|v| v.as_array())
            {
                ui.separator();
                for line in lines.iter().rev().take(10).rev() {
                    if let Some(s) = line.as_str() {
                        ui.caption(s);
                    }
                }
            }
        });
    }

    fn render_studio_card(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let st = ctx.snap.rpc("ai.status");
        let models_dir = st
            .and_then(|v| v.get("models_dir").and_then(|x| x.as_str()))
            .unwrap_or("Unconfigured");

        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("Unified Model Studio");
                ui.space(8.0);
                if let Some(audit) = ctx.snap.rpc("ai.models_smart_audit") {
                    let cnt = audit.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                    badge_pill(
                        ui,
                        &format!("{cnt} sortable"),
                        if cnt > 0 {
                            Color::hex(0xFBBF24)
                        } else {
                            Color::hex(0x34D399)
                        },
                    );
                }
            });
            ui.secondary(
                "Local Library, Outputs Gallery, Smart Sorter, CivitAI Updates & ComfyUI Updater share one unified interface.",
            );
            ui.caption(&format!("Models Dir: {models_dir}"));

            ui.horizontal(|ui| {
                if ui.prominent_button("Open Model Studio ↗").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, "local"));
                }
                if ui.button("Outputs Gallery ↗").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, "images"));
                }
                if ui.button("Smart Sorter ↗").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, "sorter"));
                }
                if ui.button("CivitAI Browser ↗").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, "civitai"));
                }
                if ui.button("ComfyUI Updater ↗").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, "comfy"));
                }
                if ui.button("Quick Audit").clicked() {
                    ctx.client.call_rpc(
                        "ai.models_smart_audit",
                        json!({}),
                        Some("Smart Sort audit updated".into()),
                        false,
                    );
                }
            });

            if let Some(dls) = ctx
                .snap
                .rpc("ai.downloads")
                .and_then(|v| v.get("downloads").and_then(|x| x.as_array()))
                && !dls.is_empty()
            {
                ui.separator();
                for dl in dls.iter().take(4) {
                    let file = dl
                        .get("filename")
                        .and_then(|v| v.as_str())
                        .unwrap_or("download");
                    let status = dl.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let pct = dl
                        .get("progress_pct")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as f32;
                    ui.caption(&format!("{file} ({status} • {pct:.0}%)"));
                    ui.progress((pct / 100.0).clamp(0.0, 1.0));
                }
            }
        });
    }
}

impl GlassPanel for AiPanel {
    fn id(&self) -> &'static str {
        "ai"
    }

    fn title(&self) -> &'static str {
        "AI"
    }

    fn icon(&self) -> Icon {
        Icon::Star
    }

    fn is_available(&self, snap: &UiSnapshot) -> bool {
        snap.module_enabled("ai")
    }

    fn poll_methods(&self, _snap: &UiSnapshot) -> Vec<&'static str> {
        vec!["ai.status", "ai.downloads"]
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        if !ctx.snap.module_enabled("ai") {
            ui.card(|ui| {
                ui.heading("AI Module Disabled");
                ui.secondary(
                    "Enable the 'ai' module to manage ComfyUI, local models, and CivitAI.",
                );
                if ui.prominent_button("Enable AI").clicked() {
                    ctx.client.toggle_module("ai", true);
                }
            });
            return;
        }

        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 440.0, 2);
        if cols >= 2 {
            ui.grid(2, 10.0, |ui, col| {
                if col == 0 {
                    self.render_comfy_card(ui, ctx);
                } else {
                    self.render_studio_card(ui, ctx);
                }
            });
        } else {
            self.render_comfy_card(ui, ctx);
            self.render_studio_card(ui, ctx);
        }
    }
}
