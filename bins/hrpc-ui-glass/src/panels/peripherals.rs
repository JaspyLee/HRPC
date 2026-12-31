use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use crate::layout::{render_modular_grid, TileSpec};
use rust_glass::prelude::*;
use serde_json::json;

#[derive(Default)]
pub struct PeripheralsPanel;

impl PeripheralsPanel {
    fn render_controllers(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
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

        ui.horizontal_wrap(|ui| {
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
    }

    fn render_bt_mic(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let enabled = ctx.snap.module_enabled("ds_bt_mic");
        let mic = ctx.snap.rpc("ds_bt_mic.status");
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
        ui.horizontal_wrap(|ui| {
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
    }

    fn render_av(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let av = ctx.snap.rpc("av.status");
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
            ui.horizontal_wrap(|ui| {
                ui.label("VRR Mode");
                ui.space(8.0);
                let cb_w = ui.available_width().min(160.0).max(110.0);
                if ComboBox::new(&mut vrr_idx, &vrr_modes).width(cb_w).show(ui) {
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
        if let Some(rates) = av
            .and_then(|v| v.pointer("/display/available_hz").and_then(|x| x.as_array()))
            && !rates.is_empty()
        {
            let cur_hz = av
                .and_then(|v| v.pointer("/display/current_hz").and_then(|x| x.as_u64()))
                .unwrap_or(0);
            ui.horizontal_wrap(|ui| {
                ui.caption("Refresh:");
                for r in rates.iter().filter_map(|v| v.as_u64()) {
                    let lbl = format!("{r} Hz");
                    let btn = if r == cur_hz {
                        ui.prominent_button(&lbl)
                    } else {
                        ui.button(&lbl)
                    };
                    if btn.clicked() {
                        ctx.client.call_rpc(
                            "av.set_hz",
                            json!({ "hz": r }),
                            Some(format!("Display -> {r} Hz")),
                            true,
                        );
                    }
                }
            });
        }
        if ctx.snap.has_capability("panel_power_off") {
            let vdd_ready = av
                .and_then(|v| v.pointer("/builtin_display/vdd_ready").and_then(|x| x.as_bool()))
                .unwrap_or(false);
            let vdd_label = av
                .and_then(|v| v.pointer("/builtin_display/vdd_label").and_then(|x| x.as_str()))
                .unwrap_or("Display Power");
            let powered_off = av
                .and_then(|v| v.pointer("/builtin_display/powered_off").and_then(|x| x.as_bool()))
                .unwrap_or(false);
            ui.horizontal_wrap(|ui| {
                badge_pill(
                    ui,
                    vdd_label,
                    if vdd_ready {
                        Color::hex(0x34D399)
                    } else {
                        Color::hex(0xFBBF24)
                    },
                );
                ui.space(6.0);
                let lbl = if powered_off {
                    "Wake Built-In Panel"
                } else {
                    "Turn Off Built-In Panel"
                };
                if ui.button(lbl).clicked() {
                    ctx.client.call_rpc(
                        "av.toggle_panel",
                        json!({}),
                        Some("Toggled built-in panel".into()),
                        true,
                    );
                }
            });
        }
        ui.horizontal_wrap(|ui| {
            if ui.prominent_button("Toggle Min / Max Hz").clicked() {
                ctx.client.call_rpc(
                    "av.toggle_hz",
                    json!({}),
                    Some("Refresh rate toggled".into()),
                    true,
                );
            }
            if ctx.snap.has_capability("display_overdrive") {
                let od = av
                    .and_then(|v| v.get("overdrive").and_then(|x| x.as_bool()))
                    .unwrap_or(false);
                if ui
                    .button(if od { "Overdrive: ON" } else { "Overdrive: OFF" })
                    .clicked()
                {
                    ctx.client.call_rpc(
                        "av.set_overdrive",
                        json!({ "enabled": !od }),
                        Some(format!("Overdrive -> {}", !od)),
                        true,
                    );
                }
                let auto_hz = av
                    .and_then(|v| v.get("auto_refresh_rate").and_then(|x| x.as_bool()))
                    .unwrap_or(false);
                if ui
                    .button(if auto_hz { "Auto Hz: ON" } else { "Auto Hz: OFF" })
                    .clicked()
                {
                    ctx.client.call_rpc(
                        "av.set_auto_hz",
                        json!({ "enabled": !auto_hz }),
                        Some(format!("Auto Hz -> {}", !auto_hz)),
                        true,
                    );
                }
            } else if ctx.snap.has_capability("tv_wake")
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
        let mut specs = Vec::new();
        if ctx.snap.has_module("peripherals") {
            specs.push(TileSpec {
                id: "controllers",
                default_width_frac: 0.5,
                min_width_pt: 300.0,
            });
        }
        if ctx.snap.has_module("ds_bt_mic") {
            specs.push(TileSpec {
                id: "bt_mic",
                default_width_frac: 0.5,
                min_width_pt: 280.0,
            });
        }
        if ctx.snap.has_module("av") {
            specs.push(TileSpec {
                id: "av",
                default_width_frac: 0.5,
                min_width_pt: 280.0,
            });
        }

        render_modular_grid(ui, ctx, "peripherals", &specs, |ui, ctx, id| match id {
            "controllers" => self.render_controllers(ui, ctx),
            "bt_mic" => self.render_bt_mic(ui, ctx),
            "av" => self.render_av(ui, ctx),
            _ => {}
        });
    }
}
