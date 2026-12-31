use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;
use serde_json::json;

#[derive(Default)]
pub struct LmRunnerPanel {
    slot_path: String,
    datasets_path: String,
    selected_runner: String,
    off_grid_mode: bool,
}

impl LmRunnerPanel {
    fn render_endpoints_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let st = ctx.snap.rpc("lmrunner.status");
        let compat = st
            .and_then(|v| v.get("openai_compat_active").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let active_url = st
            .and_then(|v| v.get("active_openai_url").and_then(|x| x.as_str()))
            .unwrap_or("None active");
        let bin = st
            .and_then(|v| v.get("llama_server_bin").and_then(|x| x.as_str()))
            .unwrap_or("Not slotted in");

        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("Inference Endpoints");
                ui.space(8.0);
                badge_pill(
                    ui,
                    if compat { "OPENAI COMPAT" } else { "IDLE" },
                    if compat {
                        Color::hex(0x34D399)
                    } else {
                        Color::gray(0.6)
                    },
                );
            });
            ui.secondary(&format!("Active URL: {active_url}"));
            ui.caption(&format!("Server Binary (zero-copy): {bin}"));

            if let Some(runners) = st.and_then(|v| v.get("runners").and_then(|x| x.as_array())) {
                ui.separator();
                if runners.is_empty() {
                    ui.caption("No runner manifests loaded yet. Slot in your existing LocalAI/LM-Runner directory below.");
                }
                for r in runners {
                    let id = r.get("id").and_then(|x| x.as_str()).unwrap_or("runner");
                    let name = r.get("name").and_then(|x| x.as_str()).unwrap_or(id);
                    let port = r.get("port").and_then(|x| x.as_u64()).unwrap_or(0);
                    let online = r.get("online").and_then(|x| x.as_bool()).unwrap_or(false);
                    let pid = r.get("managed_pid").and_then(|x| x.as_u64());
                    let tok_s = r
                        .pointer("/metrics/predicted_tok_per_sec")
                        .and_then(|x| x.as_f64())
                        .map(|t| format!("{t:.1} tok/s"))
                        .unwrap_or_else(|| "—".into());
                    let pp_s = r
                        .pointer("/metrics/prompt_tok_per_sec")
                        .and_then(|x| x.as_f64())
                        .map(|t| format!("{t:.0} pp/s"))
                        .unwrap_or_else(|| "—".into());
                    let kv = r
                        .pointer("/metrics/kv_cache_usage_ratio")
                        .and_then(|x| x.as_f64())
                        .map(|k| format!("{:.0}% KV", k * 100.0))
                        .unwrap_or_else(|| "—".into());

                    ui.horizontal(|ui| {
                        badge_pill(
                            ui,
                            if online { "UP" } else { "OFF" },
                            if online {
                                Color::hex(0x34D399)
                            } else {
                                Color::gray(0.6)
                            },
                        );
                        ui.space(6.0);
                        ui.label(&format!("{name} (:{port})  •  {tok_s}  •  {pp_s}  •  {kv}"));
                        if let Some(p) = pid
                            && ui.add(Button::new("Unload").tinted(Color::RED)).clicked()
                        {
                            ctx.client.call_rpc(
                                "lmrunner.unload",
                                json!({ "pid": p, "runner": id }),
                                Some(format!("Stopped {name} (PID {p})")),
                                true,
                            );
                        }
                    });
                }
            }

            ui.separator();
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.slot_path)
                        .hint("Existing LocalAI / LM-Runner path (zero-copy)…")
                        .width(ctx.display.input_width(ui.available_width(), 0.58)),
                );
                if ui.prominent_button("Slot In").clicked() && !self.slot_path.trim().is_empty() {
                    ctx.client.call_rpc(
                        "lmrunner.slot_in",
                        json!({ "path": self.slot_path.trim() }),
                        Some("Slotted in zero-copy!".into()),
                        true,
                    );
                }
            });
        });
    }

    fn render_dispatcher_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let st = ctx.snap.rpc("lmrunner.status");
        let ds_resp = ctx.snap.rpc("lmrunner.datasets");
        let trainer = st
            .and_then(|v| v.get("preferred_trainer_peer").and_then(|x| x.as_str()))
            .unwrap_or("pc-9800x3d-5070");
        let eco = st
            .and_then(|v| v.get("eco_fallback_peer").and_then(|x| x.as_str()))
            .unwrap_or("mac-mini-m4");
        let ds_count = ds_resp
            .and_then(|v| v.get("count").and_then(|x| x.as_u64()))
            .unwrap_or(0);

        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("Remote Job Dispatcher");
                ui.space(8.0);
                badge_pill(
                    ui,
                    if self.off_grid_mode { "OFF-GRID ECO" } else { "GRID / PD" },
                    if self.off_grid_mode {
                        Color::hex(0xFBBF24)
                    } else {
                        Color::hex(0x38BDF8)
                    },
                );
            });
            ui.secondary(&format!("Trainer Peer: {trainer}  •  Eco LLM Fallback: {eco}"));
            ui.caption(&format!("Local LoRA Datasets: {ds_count}"));

            ui.horizontal(|ui| {
                if ui
                    .button(if self.off_grid_mode {
                        "Switch to Grid Mode"
                    } else {
                        "Simulate Off-Grid"
                    })
                    .clicked()
                {
                    self.off_grid_mode = !self.off_grid_mode;
                    ctx.client.call_rpc(
                        "lmrunner.route_llm",
                        json!({ "prefer_local": true, "off_grid": self.off_grid_mode }),
                        Some("Updated LLM route".into()),
                        false,
                    );
                }
                if ui.prominent_button("Probe Trainer").clicked() {
                    ctx.client.call_rpc(
                        "lmrunner.dispatch_job",
                        json!({ "peer": trainer, "method": "ai.status", "params": {} }),
                        Some(format!("Probed {trainer}")),
                        true,
                    );
                }
                if ui.button("Resolve Route").clicked() {
                    ctx.client.call_rpc(
                        "lmrunner.route_llm",
                        json!({ "prefer_local": true, "off_grid": self.off_grid_mode }),
                        Some("LLM route resolved".into()),
                        false,
                    );
                }
            });

            if let Some(route) = ctx.snap.rpc("lmrunner.route_llm") {
                let target = route.get("target").and_then(|v| v.as_str()).unwrap_or("—");
                let reason = route.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                ui.caption(&format!("Route → {target} ({reason})"));
            }

            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.datasets_path)
                        .hint("Datasets directory path…")
                        .width(ctx.display.input_width(ui.available_width(), 0.58)),
                );
                if ui.button("Set Datasets").clicked() && !self.datasets_path.trim().is_empty() {
                    ctx.client.call_rpc(
                        "lmrunner.configure",
                        json!({ "datasets_dir": self.datasets_path.trim() }),
                        Some("Datasets directory updated".into()),
                        true,
                    );
                }
            });

            if let Some(dispatches) = st
                .and_then(|v| v.get("recent_dispatches").and_then(|x| x.as_array()))
                && !dispatches.is_empty()
            {
                ui.separator();
                for d in dispatches.iter().take(4) {
                    let peer = d.get("peer").and_then(|v| v.as_str()).unwrap_or("");
                    let method = d.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let ok = d.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    ui.caption(&format!(
                        "{} → {peer}.{method} ({})",
                        if ok { "OK" } else { "ERR" },
                        d.get("handled_by").and_then(|v| v.as_str()).unwrap_or("—")
                    ));
                }
            }
        });
    }

    fn render_models_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let mresp = ctx.snap.rpc("lmrunner.models");
        let models = mresp
            .and_then(|v| v.get("models").and_then(|x| x.as_array()))
            .cloned()
            .unwrap_or_default();
        let count = models.len();
        let limit = ctx.display.list_limit(20, 12, 8);

        if self.selected_runner.is_empty() {
            self.selected_runner = "halobox".to_string();
        }

        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("Zero-Copy GGUF Models");
                ui.space(8.0);
                badge_pill(ui, &format!("{count} models"), ui.ctx.theme.accent);
            });
            if models.is_empty() {
                ui.secondary("No GGUF models discovered yet.");
            } else {
                for m in models.iter().take(limit) {
                    let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("model");
                    let size = m.get("size_gb").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let shards = m.get("shards").and_then(|v| v.as_u64()).unwrap_or(1);
                    let quant = m.get("quant").and_then(|v| v.as_str()).unwrap_or("unknown");
                    let mtp = m.get("has_mtp_sidecar").and_then(|v| v.as_bool()).unwrap_or(false);
                    ui.horizontal(|ui| {
                        ui.label(&format!(
                            "{name}  •  {size:.1} GB  •  {quant}  •  {shards} shard(s){}",
                            if mtp { " • MTP" } else { "" }
                        ));
                        if ui.button("Load Detached").clicked() {
                            ctx.client.call_rpc(
                                "lmrunner.load",
                                json!({
                                    "model": name,
                                    "runner": self.selected_runner,
                                    "mode": if mtp { "mtp" } else { "ngram" }
                                }),
                                Some(format!("Loading {name} detached…")),
                                true,
                            );
                        }
                    });
                }
            }
        });
    }
}

impl GlassPanel for LmRunnerPanel {
    fn id(&self) -> &'static str {
        "lmrunner"
    }

    fn title(&self) -> &'static str {
        "LLM"
    }

    fn icon(&self) -> Icon {
        Icon::Flash
    }

    fn is_available(&self, snap: &UiSnapshot) -> bool {
        snap.has_module("lmrunner")
    }

    fn poll_methods(&self, _snap: &UiSnapshot) -> Vec<&'static str> {
        vec!["lmrunner.status", "lmrunner.models", "lmrunner.datasets"]
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        if !ctx.snap.module_enabled("lmrunner") {
            ui.card(|ui| {
                ui.heading("LM-Runner Module Disabled");
                ui.secondary(
                    "Enable the 'lmrunner' module for zero-copy GGUF serving, telemetry, and remote job dispatch.",
                );
                if ui.prominent_button("Enable LM-Runner").clicked() {
                    ctx.client.toggle_module("lmrunner", true);
                }
            });
            return;
        }

        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 440.0, 2);
        if cols >= 2 {
            ui.grid(2, 10.0, |ui, col| {
                if col == 0 {
                    self.render_endpoints_card(ui, ctx);
                } else {
                    self.render_dispatcher_card(ui, ctx);
                }
            });
        } else {
            self.render_endpoints_card(ui, ctx);
            self.render_dispatcher_card(ui, ctx);
        }

        self.render_models_card(ui, ctx);
    }
}
