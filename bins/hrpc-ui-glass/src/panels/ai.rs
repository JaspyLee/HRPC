use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;
use serde_json::json;

const MODEL_CATS: &[&str] = &[
    "All",
    "Lora",
    "StableDiffusion",
    "VAE",
    "Embeddings",
    "ESRGAN",
];

const CIV_TYPES: &[&str] = &["All", "LORA", "Checkpoint", "TextualInversion", "VAE"];

#[derive(Default)]
pub struct AiPanel {
    slot_path: String,
    model_query: String,
    model_cat_idx: usize,
    civitai_query: String,
    civitai_type_idx: usize,
    civitai_nsfw: bool,
    show_logs: bool,
    initial_fetched: bool,
}

impl AiPanel {
    fn render_local_models(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let limit = ctx.display.list_limit(18, 12, 8);
        ui.card(|ui| {
            ui.subheading("Local Models & Smart Sorter");
            let q_w = ctx.display.input_width(ui.available_width(), 0.42);
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.model_query)
                        .hint("Filter local models…")
                        .width(q_w),
                );
                ComboBox::new(&mut self.model_cat_idx, MODEL_CATS)
                    .width(150.0)
                    .show(ui);
                if ui.prominent_button("Search").clicked() {
                    let cat = MODEL_CATS.get(self.model_cat_idx).copied().unwrap_or("All");
                    ctx.client.call_rpc(
                        "ai.models_list",
                        json!({
                            "q": self.model_query,
                            "category": cat,
                            "limit": limit,
                        }),
                        None,
                        false,
                    );
                }
                if ui.button("Smart Sort").clicked() {
                    ctx.client.call_rpc(
                        "ai.models_smart_audit",
                        json!({}),
                        Some("Smart Sort audited".into()),
                        false,
                    );
                }
            });

            if let Some(audit) = ctx.snap.rpc("ai.models_smart_audit") {
                let cnt = audit.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                ui.horizontal(|ui| {
                    ui.caption(&format!("Smart Sort proposed moves: {cnt}"));
                    if cnt > 0 && ui.prominent_button("Apply Moves").clicked() {
                        ctx.client.call_rpc(
                            "ai.models_smart_apply",
                            json!({}),
                            Some("Smart Sort applied".into()),
                            true,
                        );
                    }
                });
            }

            if let Some(items) = ctx
                .snap
                .rpc("ai.models_list")
                .and_then(|v| v.get("items").and_then(|x| x.as_array()))
            {
                if items.is_empty() {
                    ui.secondary("No matching models found.");
                } else {
                    for item in items.iter().take(limit) {
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("model");
                        let cat = item.get("category").and_then(|v| v.as_str()).unwrap_or("");
                        let base = item.get("base_model").and_then(|v| v.as_str()).unwrap_or("");
                        let size_mb = item
                            .get("size_bytes")
                            .and_then(|v| v.as_u64())
                            .map(|b| b as f64 / 1_048_576.0)
                            .unwrap_or(0.0);
                        ui.caption(&format!("{name}  [{cat} • {base} • {size_mb:.0} MB]"));
                    }
                }
            }
        });
    }

    fn render_civitai(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let limit = ctx.display.list_limit(10, 7, 5);
        ui.card(|ui| {
            ui.subheading("CivitAI Browser & Downloader");
            let q_w = ctx.display.input_width(ui.available_width(), 0.45);
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.civitai_query)
                        .hint("Search term or CivitAI URL / ID…")
                        .width(q_w),
                );
                ComboBox::new(&mut self.civitai_type_idx, CIV_TYPES)
                    .width(140.0)
                    .show(ui);
                ui.checkbox(&mut self.civitai_nsfw, "NSFW");
                if ui.prominent_button("Go").clicked() && !self.civitai_query.trim().is_empty() {
                    let q = self.civitai_query.trim();
                    if q.contains("civitai.") || q.chars().all(|c| c.is_ascii_digit()) {
                        ctx.client.call_rpc(
                            "ai.civitai_resolve",
                            json!({ "input": q }),
                            Some("Resolved CivitAI model".into()),
                            false,
                        );
                    } else {
                        let mt = CIV_TYPES.get(self.civitai_type_idx).copied().unwrap_or("All");
                        ctx.client.call_rpc(
                            "ai.civitai_search",
                            json!({
                                "q": q,
                                "model_type": mt,
                                "nsfw": self.civitai_nsfw,
                                "limit": limit,
                            }),
                            None,
                            false,
                        );
                    }
                }
            });

            if let Some(dls) = ctx
                .snap
                .rpc("ai.downloads")
                .and_then(|v| v.get("downloads").and_then(|x| x.as_array()))
                && !dls.is_empty()
            {
                for dl in dls.iter().take(4) {
                    let file = dl.get("filename").and_then(|v| v.as_str()).unwrap_or("download");
                    let status = dl.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let pct = dl.get("progress_pct").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                    ui.caption(&format!("{file} ({status} • {pct:.0}%)"));
                    ui.progress((pct / 100.0).clamp(0.0, 1.0));
                }
            }

            if let Some(model) = ctx.snap.rpc("ai.civitai_resolve").and_then(|v| v.get("model")) {
                render_civitai_card(ui, ctx, model);
            } else if let Some(items) = ctx
                .snap
                .rpc("ai.civitai_search")
                .and_then(|v| v.get("items").and_then(|x| x.as_array()))
            {
                for model in items.iter().take(limit) {
                    render_civitai_card(ui, ctx, model);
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
        snap.has_module("ai")
    }

    fn poll_methods(&self, _snap: &UiSnapshot) -> Vec<&'static str> {
        vec!["ai.status", "ai.downloads"]
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        if !ctx.snap.module_enabled("ai") {
            ui.card(|ui| {
                ui.heading("AI Module Disabled");
                ui.secondary("Enable the 'ai' module to manage ComfyUI, local models, and CivitAI.");
                if ui.prominent_button("Enable AI").clicked() {
                    ctx.client.toggle_module("ai", true);
                }
            });
            return;
        }

        if !self.initial_fetched && ctx.snap.online {
            self.initial_fetched = true;
            ctx.client.call_rpc("ai.models_list", json!({ "limit": 24 }), None, false);
        }

        let st = ctx.snap.rpc("ai.status");
        let running = st
            .and_then(|v| v.get("comfy_running").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let nodes_cnt = st
            .and_then(|v| v.pointer("/comfy_slot/custom_nodes_count").and_then(|x| x.as_u64()))
            .unwrap_or(0);
        let models_dir = st
            .and_then(|v| v.get("models_dir").and_then(|x| x.as_str()))
            .unwrap_or("Unconfigured");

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
                ui.caption(&format!("{nodes_cnt} custom nodes  •  Models: {models_dir}"));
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
                        ctx.client.call_rpc("ai.comfy_logs", json!({ "max_lines": 40 }), None, false);
                    }
                }
                ui.add(
                    TextEdit::new(&mut self.slot_path)
                        .hint("Existing ComfyUI or Data path…")
                        .width(ctx.display.input_width(ui.available_width(), 0.28)),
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
                for line in lines.iter().rev().take(12).rev() {
                    if let Some(s) = line.as_str() {
                        ui.caption(s);
                    }
                }
            }
        });

        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 440.0, 2);
        if cols >= 2 {
            ui.grid(2, 10.0, |ui, col| {
                if col == 0 {
                    self.render_local_models(ui, ctx);
                } else {
                    self.render_civitai(ui, ctx);
                }
            });
        } else {
            self.render_local_models(ui, ctx);
            self.render_civitai(ui, ctx);
        }
    }
}

fn render_civitai_card(ui: &mut Ui, ctx: &mut PanelContext<'_>, model: &serde_json::Value) {
    let name = model.get("name").and_then(|v| v.as_str()).unwrap_or("Model");
    let mtype = model.get("model_type").and_then(|v| v.as_str()).unwrap_or("");
    let base = model.get("base_model").and_then(|v| v.as_str()).unwrap_or("");
    let dl_url = model.get("download_url").and_then(|v| v.as_str()).unwrap_or("");
    let file_name = model
        .get("file_name")
        .and_then(|v| v.as_str())
        .unwrap_or("model.safetensors");
    let folder = model
        .get("target_folder")
        .and_then(|v| v.as_str())
        .unwrap_or("Lora");

    ui.horizontal(|ui| {
        ui.label(&format!("{name} [{mtype} • {base}]"));
        ui.space(8.0);
        if !dl_url.is_empty() && ui.button("Download").clicked() {
            ctx.client.call_rpc(
                "ai.civitai_download",
                json!({
                    "download_url": dl_url,
                    "filename": file_name,
                    "folder": folder,
                }),
                Some(format!("Downloading {file_name}…")),
                true,
            );
        }
    });
}
