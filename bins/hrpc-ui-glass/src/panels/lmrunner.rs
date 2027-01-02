use super::{
    badge_pill, render_service_host_strip, select_service_host, GlassPanel, PanelContext,
    PanelScope,
};
use crate::client::{FleetModuleHost, UiSnapshot};
use crate::layout::{render_modular_grid, TileSpec};
use rust_glass::prelude::*;
use serde_json::json;

#[derive(Default)]
pub struct LmRunnerPanel {
    selected_host: Option<String>,
    slot_path: String,
    datasets_path: String,
    selected_runner: String,
    off_grid_mode: bool,
}

impl LmRunnerPanel {
    fn active_host(&self, snap: &UiSnapshot) -> Option<FleetModuleHost> {
        let hosts = snap.fleet_hosts_for_module("lmrunner", "openai_compat");
        select_service_host(&hosts, Some(&self.selected_host)).cloned()
    }

    fn render_endpoints_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        host_target: Option<&str>,
    ) {
        let st = ctx.snap.rpc_for(host_target, "lmrunner.status");
        let target_owned = || host_target.map(str::to_string);
        let compat = st
            .and_then(|v| v.get("openai_compat_active").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let active_url = st
            .and_then(|v| v.get("fleet_openai_url").and_then(|x| x.as_str()))
            .map(|s| s.to_string())
            .or_else(|| {
                if compat {
                    Some(ctx.snap.fleet_proxy_url(
                        host_target,
                        "openai",
                        "/v1",
                        ctx.client.base_url(),
                    ))
                } else {
                    st.and_then(|v| v.get("active_openai_url").and_then(|x| x.as_str()))
                        .map(|u| ctx.snap.rewrite_loopback_url(u, host_target))
                }
            })
            .unwrap_or_else(|| "None active".into());
        let bin = st
            .and_then(|v| v.get("llama_server_bin").and_then(|x| x.as_str()))
            .unwrap_or("Not slotted in");
        let active_runner = st
            .and_then(|v| v.get("active_runner").and_then(|x| x.as_str()))
            .unwrap_or("gufo");
        let bridge_online = st
            .and_then(|v| v.get("bridge_online").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let bridge_url = st
            .and_then(|v| v.get("fleet_bridge_url").and_then(|x| x.as_str()))
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                ctx.snap
                    .fleet_proxy_url(host_target, "lmchat", "/", ctx.client.base_url())
            });
        let mutex_held = st
            .and_then(|v| v.get("control_mutex_held").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let vram_gb = st
            .and_then(|v| v.get("vram_mode_gb").and_then(|x| x.as_u64()))
            .unwrap_or(96);
        let large_ctx = st
            .and_then(|v| v.get("large_context").and_then(|x| x.as_bool()))
            .unwrap_or(false);

        {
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
                ui.space(4.0);
                badge_pill(
                    ui,
                    if bridge_online { "BRIDGE UP" } else { "BRIDGE OFF" },
                    if bridge_online {
                        Color::hex(0x38BDF8)
                    } else {
                        Color::gray(0.6)
                    },
                );
                ui.space(4.0);
                badge_pill(
                    ui,
                    if mutex_held { "OWNED" } else { "INACTIVE" },
                    if mutex_held {
                        Color::hex(0x34D399)
                    } else {
                        Color::hex(0xFBBF24)
                    },
                );
            });
            ui.secondary(&format!("Active URL: {active_url}"));
            ui.caption(&format!("LM Chat URL: {bridge_url}"));
            ui.caption(&format!("Server Binary (zero-copy): {bin}"));

            ui.horizontal_wrap(|ui| {
                ui.caption("Runner:");
                for (key, lbl) in [
                    ("gufo", "Gufo"),
                    ("halobox", "halo-box"),
                    ("lemonade", "Lemonade"),
                    ("pair", "Coding Pair"),
                ] {
                    let btn = if active_runner.eq_ignore_ascii_case(key) {
                        ui.prominent_button(lbl)
                    } else {
                        ui.button(lbl)
                    };
                    if btn.clicked() {
                        ctx.client.call_rpc_on(
                            target_owned(),
                            "lmrunner.switch_runner",
                            json!({ "runner": key }),
                            Some(format!("Switching runner -> {lbl}")),
                            true,
                        );
                    }
                }
                if ui.add(Button::new("Stop Active LLM").tinted(Color::RED)).clicked() {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.stop_all_llm",
                        json!({}),
                        Some("Stopped active LLM backend".into()),
                        true,
                    );
                }
            });

            ui.horizontal_wrap(|ui| {
                if ui.button("Open LM Chat ↗").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(&bridge_url);
                }
                if ui.button(if bridge_online { "Restart Bridge" } else { "Start Bridge" }).clicked() {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.bridge_start",
                        json!({ "restart": bridge_online }),
                        Some("Search bridge starting…".into()),
                        true,
                    );
                }
                if bridge_online && ui.button("Stop Bridge").clicked() {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.bridge_stop",
                        json!({}),
                        Some("Search bridge stopped".into()),
                        true,
                    );
                }
            });

            ui.horizontal_wrap(|ui| {
                ui.caption("VRAM Profile:");
                for gb in [64u64, 96u64] {
                    let lbl = format!("{gb} GB");
                    let btn = if vram_gb == gb {
                        ui.prominent_button(&lbl)
                    } else {
                        ui.button(&lbl)
                    };
                    if btn.clicked() {
                        ctx.client.call_rpc_on(
                            target_owned(),
                            "lmrunner.set_vram_mode",
                            json!({ "gb": gb }),
                            Some(format!("VRAM profile -> {gb} GB")),
                            true,
                        );
                    }
                }
                if ui
                    .button(if large_ctx {
                        "409k Context: ON"
                    } else {
                        "409k Context: OFF"
                    })
                    .clicked()
                {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.set_large_context",
                        json!({ "enabled": !large_ctx }),
                        Some(format!("409k context -> {}", !large_ctx)),
                        true,
                    );
                }
            });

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
                        .or_else(|| r.pointer("/metrics/slot_tok_per_sec").and_then(|x| x.as_f64()))
                        .map(|t| format!("{t:.1} tok/s"))
                        .unwrap_or_else(|| "—".into());
                    let slots_s = match (
                        r.pointer("/metrics/busy_slots").and_then(|x| x.as_u64()),
                        r.pointer("/metrics/total_slots").and_then(|x| x.as_u64()),
                    ) {
                        (Some(b), Some(t)) => format!("{b}/{t} slots"),
                        _ => "—".into(),
                    };
                    let kv = r
                        .pointer("/metrics/kv_cache_usage_ratio")
                        .and_then(|x| x.as_f64())
                        .map(|k| format!("{:.0}% KV", k * 100.0))
                        .unwrap_or_else(|| "—".into());

                    let raw_ep = r
                        .get("endpoint_url")
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    let runner_fleet_url = if id.eq_ignore_ascii_case("comfyui") || id.eq_ignore_ascii_case("comfy") {
                        ctx.snap.rewrite_loopback_url(raw_ep, host_target)
                    } else {
                        ctx.snap.fleet_proxy_url(host_target, id, "/", ctx.client.base_url())
                    };

                    ui.horizontal_wrap(|ui| {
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
                        ui.label(&format!("{name} (:{port})  •  {tok_s}  •  {slots_s}  •  {kv}"));
                        if online && ui.button("Open ↗").clicked() {
                            let _ = hrpc_hal::open_url_in_browser(&runner_fleet_url);
                        }
                        if let Some(p) = pid
                            && ui.add(Button::new("Unload").tinted(Color::RED)).clicked()
                        {
                            ctx.client.call_rpc_on(
                                target_owned(),
                                "lmrunner.unload",
                                json!({ "pid": p, "runner": id }),
                                Some(format!("Stopped {name} (PID {p})")),
                                true,
                            );
                        }
                    });
                    if online {
                        ui.caption(&format!("  {runner_fleet_url}"));
                    }
                }
            }

            ui.separator();
            ui.horizontal_wrap(|ui| {
                ui.add(
                    TextEdit::new(&mut self.slot_path)
                        .hint("Existing LocalAI / LM-Runner path (zero-copy)…")
                        .width(ctx.display.input_width(ui.available_width(), 0.58)),
                );
                if ui.prominent_button("Slot In").clicked() && !self.slot_path.trim().is_empty() {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.slot_in",
                        json!({ "path": self.slot_path.trim() }),
                        Some("Slotted in zero-copy!".into()),
                        true,
                    );
                }
            });
        }
    }

    fn render_dispatcher_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        host_target: Option<&str>,
    ) {
        let st = ctx.snap.rpc_for(host_target, "lmrunner.status");
        let ds_resp = ctx.snap.rpc_for(host_target, "lmrunner.datasets");
        let target_owned = || host_target.map(str::to_string);
        let trainer = st
            .and_then(|v| v.get("preferred_trainer_peer").and_then(|x| x.as_str()))
            .unwrap_or("auto");
        let eco = st
            .and_then(|v| v.get("eco_fallback_peer").and_then(|x| x.as_str()))
            .unwrap_or("mac-mini-m4");
        let ds_count = ds_resp
            .and_then(|v| v.get("count").and_then(|x| x.as_u64()))
            .unwrap_or(0);

        {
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
            ui.caption(&format!("Local AI LoRA Adapter Datasets: {ds_count}"));

            ui.horizontal_wrap(|ui| {
                if ui
                    .button(if self.off_grid_mode {
                        "Switch to Grid Mode"
                    } else {
                        "Simulate Off-Grid"
                    })
                    .clicked()
                {
                    self.off_grid_mode = !self.off_grid_mode;
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.route_llm",
                        json!({ "prefer_local": true, "off_grid": self.off_grid_mode }),
                        Some("Updated LLM route".into()),
                        false,
                    );
                }
                if ui.prominent_button("Probe Trainer").clicked() {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.dispatch_job",
                        json!({ "peer": trainer, "method": "ai.status", "params": {} }),
                        Some(format!("Probed {trainer}")),
                        true,
                    );
                }
                if ui.button("Resolve Route").clicked() {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.route_llm",
                        json!({ "prefer_local": true, "off_grid": self.off_grid_mode }),
                        Some("LLM route resolved".into()),
                        false,
                    );
                }
            });

            if let Some(route) = ctx.snap.rpc_for(host_target, "lmrunner.route_llm") {
                let target = route.get("target").and_then(|v| v.as_str()).unwrap_or("—");
                let reason = route.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                ui.caption(&format!("Route → {target} ({reason})"));
            }

            ui.horizontal_wrap(|ui| {
                ui.add(
                    TextEdit::new(&mut self.datasets_path)
                        .hint("Datasets directory path…")
                        .width(ctx.display.input_width(ui.available_width(), 0.58)),
                );
                if ui.button("Set Datasets").clicked() && !self.datasets_path.trim().is_empty() {
                    ctx.client.call_rpc_on(
                        target_owned(),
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
        }
    }

    fn render_presets_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        host_target: Option<&str>,
    ) {
        let gresp = ctx.snap.rpc_for(host_target, "lmrunner.gufo_models");
        let target_owned = || host_target.map(str::to_string);
        let gufo_presets = gresp
            .and_then(|v| v.get("models").and_then(|x| x.as_array()))
            .cloned()
            .unwrap_or_default();
        let active_gufo = gresp
            .and_then(|v| v.get("active_model").and_then(|x| x.as_str()))
            .unwrap_or("");

        ui.horizontal(|ui| {
            ui.heading("Quick Presets");
            ui.space(8.0);
            badge_pill(
                ui,
                &format!("{} presets", gufo_presets.len()),
                ui.ctx.theme.accent,
            );
        });
        for p in &gufo_presets {
            let key = p.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let label = p.get("label").and_then(|v| v.as_str()).unwrap_or(key);
            let est = p.get("est_vram_gb").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let fits = p.get("fits_vram").and_then(|v| v.as_bool()).unwrap_or(true);
            let is_act = key.eq_ignore_ascii_case(active_gufo);
            ui.separator();
            ui.horizontal_wrap(|ui| {
                ui.strong(label);
                ui.space(6.0);
                ui.caption(&format!("(~{est:.0} GB)"));
            });
            ui.horizontal_wrap(|ui| {
                badge_pill(
                    ui,
                    if fits { "FITS" } else { ">VRAM" },
                    if fits {
                        Color::hex(0x34D399)
                    } else {
                        Color::hex(0xFBBF24)
                    },
                );
                ui.space(6.0);
                let btn = if is_act {
                    ui.prominent_button("Active")
                } else {
                    ui.button("Switch")
                };
                if btn.clicked() && fits {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "lmrunner.switch_runner",
                        json!({ "runner": "gufo", "model": key }),
                        Some(format!("Loading preset {key}…")),
                        true,
                    );
                }
                if !key.is_empty() && key != label {
                    ui.space(6.0);
                    ui.caption(key);
                }
            });
        }
    }

    fn render_models_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        host_target: Option<&str>,
    ) {
        let mresp = ctx.snap.rpc_for(host_target, "lmrunner.models");
        let target_owned = || host_target.map(str::to_string);
        let models = mresp
            .and_then(|v| v.get("models").and_then(|x| x.as_array()))
            .cloned()
            .unwrap_or_default();
        let count = models.len();
        let limit = ctx.display.list_limit(20, 12, 8);

        if self.selected_runner.is_empty() {
            self.selected_runner = "halobox".to_string();
        }

        {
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
                    ui.separator();
                    ui.strong(name);
                    ui.horizontal_wrap(|ui| {
                        if ui.button("Load Detached").clicked() {
                            ctx.client.call_rpc_on(
                                target_owned(),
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
                        ui.space(6.0);
                        badge_pill(ui, quant, Color::hex(0x38BDF8));
                        if mtp {
                            ui.space(4.0);
                            badge_pill(ui, "MTP", Color::hex(0xA78BFA));
                        }
                        ui.space(6.0);
                        ui.caption(&format!("{size:.1} GB  •  {shards} shard(s)"));
                    });
                }
            }
        }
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

    fn scope(&self) -> PanelScope {
        PanelScope::FleetService
    }

    fn is_available(&self, snap: &UiSnapshot) -> bool {
        snap.has_fleet_module("lmrunner", "openai_compat")
    }

    fn poll_methods(&self, snap: &UiSnapshot) -> Vec<&'static str> {
        if self.active_host(snap).is_some_and(|h| !h.is_external) {
            vec![
                "lmrunner.status",
                "lmrunner.gufo_models",
                "lmrunner.models",
                "lmrunner.datasets",
            ]
        } else {
            Vec::new()
        }
    }

    fn targeted_polls(&self, snap: &UiSnapshot) -> Vec<(Option<String>, String)> {
        if let Some(host) = self.active_host(snap)
            && host.target_node.is_some()
        {
            vec![
                (host.target_node.clone(), "lmrunner.status".into()),
                (host.target_node.clone(), "lmrunner.gufo_models".into()),
                (host.target_node.clone(), "lmrunner.models".into()),
                (host.target_node, "lmrunner.datasets".into()),
            ]
        } else {
            Vec::new()
        }
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let hosts = ctx.snap.fleet_hosts_for_module("lmrunner", "openai_compat");
        if hosts.is_empty() {
            ui.card(|ui| {
                ui.heading("LM-Runner Module Disabled");
                ui.secondary(
                    "Enable the 'lmrunner' module locally or bring an LLM peer online for zero-copy GGUF serving, telemetry, and remote job dispatch.",
                );
                if ui.prominent_button("Enable LM-Runner Locally").clicked() {
                    ctx.client.toggle_module("lmrunner", true);
                }
            });
            return;
        }

        let host_target = render_service_host_strip(
            ui,
            "LLM Host",
            &hosts,
            &mut self.selected_host,
        )
        .and_then(|h| h.target_node);

        let has_presets = ctx
            .snap
            .rpc_for(host_target.as_deref(), "lmrunner.gufo_models")
            .and_then(|v| v.get("models").and_then(|x| x.as_array()))
            .is_some_and(|arr| !arr.is_empty());
        let mut specs = vec![
            TileSpec {
                id: "endpoints",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
            TileSpec {
                id: "dispatcher",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
        ];
        if has_presets {
            specs.push(TileSpec {
                id: "presets",
                default_width_frac: 0.5,
                min_width_pt: 300.0,
            });
        }
        specs.push(TileSpec {
            id: "models",
            default_width_frac: if has_presets { 0.5 } else { 1.0 },
            min_width_pt: 340.0,
        });

        render_modular_grid(ui, ctx, "lmrunner", &specs, |ui, ctx, id| match id {
            "endpoints" => self.render_endpoints_card(ui, ctx, host_target.as_deref()),
            "dispatcher" => self.render_dispatcher_card(ui, ctx, host_target.as_deref()),
            "presets" => self.render_presets_card(ui, ctx, host_target.as_deref()),
            "models" => self.render_models_card(ui, ctx, host_target.as_deref()),
            _ => {}
        });
    }
}
