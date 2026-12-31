use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;
use serde_json::json;

#[derive(Default)]
pub struct PeripheralsPanel;

impl PeripheralsPanel {
    fn render_controllers(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        if !ctx.snap.has_module("peripherals") {
            return;
        }
        ui.card(|ui| {
            let p = ctx.snap.rpc("peripherals.status");
            let total = p.and_then(|v| v.get("total").and_then(|x| x.as_u64())).unwrap_or(0);
            let bt = p.and_then(|v| v.get("bt").and_then(|x| x.as_u64())).unwrap_or(0);
            let usb = p.and_then(|v| v.get("usb").and_then(|x| x.as_u64())).unwrap_or(0);

            ui.horizontal(|ui| {
                ui.heading("Controllers");
                ui.space(8.0);
                badge_pill(
                    ui,
                    &format!("{total}/8 (BT {bt}, USB {usb})"),
                    ui.ctx.theme.accent,
                );
            });

            if let Some(devs) = p.and_then(|v| v.get("devices").and_then(|x| x.as_array())) {
                if devs.is_empty() {
                    ui.secondary("No controllers detected.");
                } else {
                    for d in devs {
                        let slot = d.get("slot").and_then(|x| x.as_u64()).unwrap_or(0);
                        let name = d.get("name").and_then(|x| x.as_str()).unwrap_or("Controller");
                        let kind = d.get("kind").and_then(|x| x.as_str()).unwrap_or("");
                        let tr = d.get("transport").and_then(|x| x.as_str()).unwrap_or("");
                        let vid = d.get("vid").and_then(|x| x.as_str()).unwrap_or("");
                        let pid = d.get("pid").and_then(|x| x.as_str()).unwrap_or("");
                        ui.label(&format!("Slot {slot}: {name} [{kind}] ({tr}) {vid}:{pid}"));
                    }
                }
            }

            ui.horizontal(|ui| {
                if ui.button("Scan").clicked() {
                    ctx.client.call_rpc("peripherals.refresh", json!({}), None, true);
                }
                if ui.prominent_button("Test Haptics").clicked() {
                    ctx.client.call_rpc(
                        "peripherals.test_haptics",
                        json!({ "slot": 1 }),
                        Some("Haptics pulse sent".into()),
                        false,
                    );
                }
                if ui.add(Button::new("Disconnect All").tinted(Color::RED)).clicked() {
                    ctx.client.call_rpc(
                        "peripherals.disconnect_all",
                        json!({}),
                        Some("Disconnected controllers".into()),
                        true,
                    );
                }
            });
        });
    }

    fn render_audio_and_av(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        if ctx.snap.has_module("ds_bt_mic") {
            let enabled = ctx.snap.module_enabled("ds_bt_mic");
            let mic = ctx.snap.rpc("ds_bt_mic.status");
            ui.card(|ui| {
                ui.horizontal(|ui| {
                    ui.heading("Controller BT Audio Bridge");
                    ui.space(8.0);
                    badge_pill(
                        ui,
                        if enabled { "ENABLED" } else { "STOPPED" },
                        if enabled {
                            Color::hex(0x34D399)
                        } else {
                            Color::gray(0.6)
                        },
                    );
                });
                if let Some(m) = mic {
                    let conn = m.get("connected").and_then(|v| v.as_bool()).unwrap_or(false);
                    let opus = m.get("opus_loaded").and_then(|v| v.as_bool()).unwrap_or(false);
                    let pps = m.get("packets_per_sec").and_then(|v| v.as_u64()).unwrap_or(0);
                    let out = m
                        .get("output_device")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Default");
                    ui.secondary(&format!(
                        "Connected: {conn}  •  Opus: {opus}  •  {pps} pkt/s  •  Output: {out}"
                    ));
                }
                ui.horizontal(|ui| {
                    if ui.button(if enabled { "Disable" } else { "Enable" }).clicked() {
                        ctx.client.toggle_module("ds_bt_mic", !enabled);
                    }
                    if ui.button("Probe Mic").clicked() {
                        ctx.client.call_rpc(
                            "ds_bt_mic.probe",
                            json!({}),
                            Some("BT Mic probed".into()),
                            true,
                        );
                    }
                });
            });
        }

        if ctx.snap.has_module("av") {
            let av = ctx.snap.rpc("av.status");
            ui.card(|ui| {
                ui.heading("Display & External AV");
                if let Some(d) = av.and_then(|v| v.get("display"))
                    && !d.is_null()
                {
                    let w = d.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
                    let h = d.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
                    let hz = d.get("current_hz").and_then(|v| v.as_u64()).unwrap_or(0);
                    let max_hz = d.get("max_hz").and_then(|v| v.as_u64()).unwrap_or(0);
                    ui.secondary(&format!("Primary Display: {w}×{h} @ {hz} Hz (Max {max_hz} Hz)"));
                }
                if let Some(tvs) = av.and_then(|v| v.get("tv_status").and_then(|x| x.as_str())) {
                    ui.caption(&format!("TV Status: {tvs}"));
                }
                if let Some(dock) = av.and_then(|v| v.get("dock_desktop"))
                    && !dock.is_null()
                {
                    let conn = dock
                        .get("connected")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let mut en = dock
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    ui.caption(&format!(
                        "External Display: {}",
                        if conn { "Connected (Docked)" } else { "Disconnected" }
                    ));
                    if ctx.snap.has_capability("dock_desktop_watcher")
                        && ui.toggle(&mut en, "Auto-Switch to Desktop on Dock").changed()
                    {
                        ctx.client.call_rpc(
                            "av.set_dock_config",
                            json!({ "enabled": en }),
                            Some(format!("Dock Auto-Desktop -> {}", if en { "On" } else { "Off" })),
                            true,
                        );
                    }
                }
                if ctx.snap.has_capability("display_vrr") {
                    let cur_vrr = av
                        .and_then(|v| v.pointer("/display/vrr_mode").and_then(|x| x.as_str()))
                        .unwrap_or("automatic");
                    let vrr_modes = ["automatic", "always", "never"];
                    let mut vrr_idx = vrr_modes
                        .iter()
                        .position(|m| m.eq_ignore_ascii_case(cur_vrr))
                        .unwrap_or(0);
                    ui.horizontal(|ui| {
                        ui.label("VRR Mode");
                        ui.space(8.0);
                        if ComboBox::new(&mut vrr_idx, &vrr_modes).width(160.0).show(ui) {
                            let mode = vrr_modes[vrr_idx];
                            ctx.client.call_rpc(
                                "av.set_vrr",
                                json!({ "mode": mode }),
                                Some(format!("VRR -> {mode}")),
                                true,
                            );
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if ui.prominent_button("Toggle 60 / Max Hz").clicked() {
                        ctx.client.call_rpc(
                            "av.toggle_hz",
                            json!({}),
                            Some("Refresh rate toggled".into()),
                            true,
                        );
                    }
                    if ctx.snap.has_capability("tv_wake")
                        && ui.button("Wake Display / TV").clicked()
                    {
                        ctx.client.call_rpc(
                            "av.wake_tv",
                            json!({}),
                            Some("Wake signal sent".into()),
                            true,
                        );
                    }
                    if ctx.snap.has_capability("session_switch") {
                        if ui.button("Desktop Mode").clicked() {
                            ctx.client.call_rpc(
                                "av.switch_to_desktop",
                                json!({}),
                                Some("Switching to Desktop Mode…".into()),
                                false,
                            );
                        }
                        if ui.button("Gaming Mode").clicked() {
                            ctx.client.call_rpc(
                                "av.switch_to_gamemode",
                                json!({}),
                                Some("Switching to Gaming Mode…".into()),
                                false,
                            );
                        }
                    }
                });
            });
        }
    }
}

impl GlassPanel for PeripheralsPanel {
    fn id(&self) -> &'static str {
        "peripherals"
    }

    fn title(&self) -> &'static str {
        "Peripherals"
    }

    fn icon(&self) -> Icon {
        Icon::Bluetooth
    }

    fn is_available(&self, snap: &UiSnapshot) -> bool {
        snap.module_enabled("peripherals")
            || snap.module_enabled("ds_bt_mic")
            || snap.module_enabled("av")
    }

    fn poll_methods(&self, snap: &UiSnapshot) -> Vec<&'static str> {
        let mut v = Vec::new();
        if snap.module_enabled("peripherals") {
            v.push("peripherals.status");
        }
        if snap.module_enabled("ds_bt_mic") {
            v.push("ds_bt_mic.status");
        }
        if snap.module_enabled("av") {
            v.push("av.status");
        }
        v
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let has_ctrl = ctx.snap.has_module("peripherals");
        let has_other = ctx.snap.has_module("ds_bt_mic") || ctx.snap.has_module("av");
        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 440.0, 2);

        if has_ctrl && has_other && cols >= 2 {
            ui.grid(2, 10.0, |ui, col| {
                if col == 0 {
                    self.render_controllers(ui, ctx);
                } else {
                    self.render_audio_and_av(ui, ctx);
                }
            });
        } else {
            self.render_controllers(ui, ctx);
            self.render_audio_and_av(ui, ctx);
        }
    }
}
