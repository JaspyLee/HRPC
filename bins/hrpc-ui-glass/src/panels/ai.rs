use super::{badge_pill, render_service_host_strip, select_service_host, GlassPanel, PanelContext, PanelScope};
use crate::client::{FleetModuleHost, UiSnapshot};
use crate::layout::{render_modular_grid, TileSpec};
use rust_glass::prelude::*;
use serde_json::json;

#[derive(Default)]
pub struct AiPanel {
    selected_host: Option<String>,
    slot_path: String,
    civitai_key_input: String,
    show_logs: bool,
}

impl AiPanel {
    fn active_host(&self, snap: &UiSnapshot) -> Option<FleetModuleHost> {
        let hosts = snap.fleet_hosts_for_module("ai", "comfyui");
        select_service_host(&hosts, Some(&self.selected_host)).cloned()
    }

    fn studio_url(ctx: &PanelContext<'_>, host_target: Option<&str>, view: &str) -> String {
        if let Some(serve_base) = ctx.snap.resolve_serve_url(host_target, 7472) {
            return format!("{}/models#{view}", serve_base.trim_end_matches('/'));
        }
        if let Some((addr, port)) = ctx.snap.resolve_fleet_host(host_target) {
            let host = if addr.contains(':') {
                format!("[{addr}]")
            } else {
                addr
            };
            return format!("http://{host}:{port}/models#{view}");
        }
        let base = ctx.client.base_url();
        if let Some(host) = host_target {
            format!("{base}/models?target={host}#{view}")
        } else if ctx.snap.is_local() {
            format!("{base}/models#{view}")
        } else {
            format!("{base}/models?target={}#{view}", ctx.snap.target)
        }
    }

    fn render_comfy_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        host_target: Option<&str>,
    ) {
        let st = ctx.snap.rpc_for(host_target, "ai.status");
        let target_owned = || host_target.map(str::to_string);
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

        let raw_comfy_url = st
            .and_then(|v| v.get("comfy_url").and_then(|x| x.as_str()))
            .unwrap_or("http://127.0.0.1:8188");
        let comfy_fleet_url = st
            .and_then(|v| v.get("fleet_comfy_url").and_then(|x| x.as_str()))
            .map(str::to_string)
            .unwrap_or_else(|| ctx.snap.rewrite_loopback_url(raw_comfy_url, host_target));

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
        ui.caption(&format!("WebUI: {comfy_fleet_url}"));

        ui.horizontal_wrap(|ui| {
            if ui.button("Open ComfyUI ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&comfy_fleet_url);
            }
            if ui.prominent_button("Launch").clicked() {
                ctx.client.call_rpc_on(
                    target_owned(),
                    "ai.comfy_launch",
                    json!({}),
                    Some("Launching ComfyUI…".into()),
                    true,
                );
            }
            if ui.add(Button::new("Stop").tinted(Color::RED)).clicked() {
                ctx.client.call_rpc_on(
                    target_owned(),
                    "ai.comfy_stop",
                    json!({}),
                    Some("Stopping ComfyUI…".into()),
                    true,
                );
            }
            if ui.button("Interrupt").clicked() {
                ctx.client.call_rpc_on(
                    target_owned(),
                    "ai.comfy_interrupt",
                    json!({}),
                    Some("Interrupted queue".into()),
                    false,
                );
            }
            if ui.button("Free VRAM").clicked() {
                ctx.client.call_rpc_on(
                    target_owned(),
                    "ai.comfy_free",
                    json!({}),
                    Some("VRAM freed".into()),
                    false,
                );
            }
            if ui.button("Tail Logs").clicked() {
                self.show_logs = !self.show_logs;
                if self.show_logs {
                    ctx.client.call_rpc_on(
                        target_owned(),
                        "ai.comfy_logs",
                        json!({ "max_lines": 40 }),
                        None,
                        false,
                    );
                }
            }
        });

        ui.horizontal_wrap(|ui| {
            ui.add(
                TextEdit::new(&mut self.slot_path)
                    .hint("Existing ComfyUI or Data path…")
                    .width(ctx.display.input_width(ui.available_width(), 0.56)),
            );
            if ui.button("Slot In").clicked() && !self.slot_path.trim().is_empty() {
                ctx.client.call_rpc_on(
                    target_owned(),
                    "ai.comfy_slot_in",
                    json!({ "path": self.slot_path.trim(), "import_launch_args": true }),
                    Some("ComfyUI slotted in".into()),
                    true,
                );
            }
        });

        if self.show_logs
            && let Some(logs) = ctx.snap.rpc_for(host_target, "ai.comfy_logs")
            && let Some(lines) = logs.get("lines").and_then(|v| v.as_array())
        {
            ui.separator();
            for line in lines.iter().rev().take(10).rev() {
                if let Some(s) = line.as_str() {
                    ui.caption(s);
                }
            }
        }
    }

    fn render_studio_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        host_target: Option<&str>,
    ) {
        let st = ctx.snap.rpc_for(host_target, "ai.status");
        let models_dir = st
            .and_then(|v| v.get("models_dir").and_then(|x| x.as_str()))
            .unwrap_or("Unconfigured");

        ui.horizontal(|ui| {
            ui.heading("Unified Model Studio");
            ui.space(8.0);
            if let Some(audit) = ctx.snap.rpc_for(host_target, "ai.models_smart_audit") {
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

        ui.horizontal_wrap(|ui| {
            if ui.prominent_button("Open Model Studio ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, host_target, "local"));
            }
            if ui.button("Outputs Gallery ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, host_target, "images"));
            }
            if ui.button("Smart Sorter ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, host_target, "sorter"));
            }
            if ui.button("CivitAI Browser ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, host_target, "civitai"));
            }
            if ui.button("ComfyUI Updater ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, host_target, "comfy"));
            }
            if ui.button("Workflows ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, host_target, "workflows"));
            }
            if ui.button("AI LoRA Adapter Trainer ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser(&Self::studio_url(ctx, host_target, "trainer"));
            }
            if ui.button("Quick Audit").clicked() {
                ctx.client.call_rpc_on(
                    host_target.map(str::to_string),
                    "ai.models_smart_audit",
                    json!({}),
                    Some("Smart Sort audit updated".into()),
                    false,
                );
            }
        });

        let has_civitai_key = st
            .and_then(|v| v.get("has_civitai_api_key").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        ui.separator();
        ui.horizontal(|ui| {
            ui.caption("CivitAI API Key");
            ui.space(6.0);
            badge_pill(
                ui,
                if has_civitai_key { "SET" } else { "MISSING" },
                if has_civitai_key {
                    Color::hex(0x34D399)
                } else {
                    Color::hex(0xFBBF24)
                },
            );
        });
        ui.horizontal_wrap(|ui| {
            ui.add(
                TextEdit::new(&mut self.civitai_key_input)
                    .password()
                    .hint("Paste CivitAI API key…")
                    .width(ctx.display.input_width(ui.available_width(), 0.56)),
            );
            if ui.prominent_button("Save Key").clicked()
                && !self.civitai_key_input.trim().is_empty()
            {
                ctx.client.call_rpc_on(
                    host_target.map(str::to_string),
                    "ai.configure",
                    json!({ "civitai_api_key": self.civitai_key_input.trim() }),
                    Some("CivitAI API key saved".into()),
                    true,
                );
                self.civitai_key_input.clear();
            }
            if has_civitai_key
                && ui.add(Button::new("Clear").tinted(Color::RED)).clicked()
            {
                ctx.client.call_rpc_on(
                    host_target.map(str::to_string),
                    "ai.configure",
                    json!({ "civitai_api_key": "" }),
                    Some("CivitAI API key cleared".into()),
                    true,
                );
            }
            if ui.button("Get Key ↗").clicked() {
                let _ = hrpc_hal::open_url_in_browser("https://civitai.com/user/account");
            }
        });

        if let Some(dls) = ctx
            .snap
            .rpc_for(host_target, "ai.downloads")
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
    }
}

impl GlassPanel for AiPanel {
    fn id(&self) -> &'static str {
        "ai"
    }

    fn title(&self) -> &'static str {
        "CUI"
    }

    fn icon(&self) -> Icon {
        Icon::Star
    }

    fn scope(&self) -> PanelScope {
        PanelScope::FleetService
    }

    fn is_available(&self, snap: &UiSnapshot) -> bool {
        snap.has_fleet_module("ai", "comfyui")
    }

    fn poll_methods(&self, snap: &UiSnapshot) -> Vec<&'static str> {
        if self.active_host(snap).is_some_and(|h| !h.is_external) {
            vec!["ai.status", "ai.downloads"]
        } else {
            Vec::new()
        }
    }

    fn targeted_polls(&self, snap: &UiSnapshot) -> Vec<(Option<String>, String)> {
        if let Some(host) = self.active_host(snap)
            && host.target_node.is_some()
        {
            vec![
                (host.target_node.clone(), "ai.status".into()),
                (host.target_node, "ai.downloads".into()),
            ]
        } else {
            Vec::new()
        }
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let hosts = ctx.snap.fleet_hosts_for_module("ai", "comfyui");
        if hosts.is_empty() {
            ui.card(|ui| {
                ui.heading("AI Module Disabled");
                ui.secondary(
                    "Enable the 'ai' module locally or bring an AI peer online to manage ComfyUI, local models, and CivitAI.",
                );
                if ui.prominent_button("Enable AI Locally").clicked() {
                    ctx.client.toggle_module("ai", true);
                }
            });
            return;
        }

        let host_target = render_service_host_strip(
            ui,
            "CUI Host",
            &hosts,
            &mut self.selected_host,
        )
        .and_then(|h| h.target_node);

        const SPECS: &[TileSpec] = &[
            TileSpec {
                id: "comfy",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
            TileSpec {
                id: "studio",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
        ];
        render_modular_grid(ui, ctx, "ai", SPECS, |ui, ctx, id| match id {
            "comfy" => self.render_comfy_card(ui, ctx, host_target.as_deref()),
            "studio" => self.render_studio_card(ui, ctx, host_target.as_deref()),
            _ => {}
        });
    }
}
