use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;
use serde_json::{json, Value};

const AURA_STYLES: &[(&str, &str)] = &[
    ("Harmony", "Match + Complement"),
    ("SpatialRing", "Spatial Match"),
    ("Complementary", "Complementary"),
];

#[derive(Default)]
pub struct SurfacesPanel {
    synced: bool,
    mat_enabled: bool,
    mat_edge_fade: bool,
    mat_mode_idx: usize,
    mat_bright: f32,
    mat_speed: f32,
    mat_rot: f32,
    mat_text: String,
    aura_mode_idx: usize,
    aura_style_idx: usize,
    aura_bright: f32,
    aura_sat: f32,
    aura_hyper: bool,
    aura_wdl: bool,
}

impl SurfacesPanel {
    fn render_matrix_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        st: &Value,
        mat_modes: &[String],
    ) {
        let mat_det = st
            .get("matrix_detected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("Pixel Matrix Surface");
                ui.space(8.0);
                badge_pill(
                    ui,
                    if mat_det { "DETECTED" } else { "OFFLINE" },
                    if mat_det {
                        Color::hex(0x34D399)
                    } else {
                        Color::gray(0.6)
                    },
                );
            });

            let mut changed = ui.toggle(&mut self.mat_enabled, "Matrix Enabled").changed();
            changed |= ui.toggle(&mut self.mat_edge_fade, "Edge Fade Vignette").changed();

            let mat_refs: Vec<&str> = mat_modes.iter().map(|s| s.as_str()).collect();
            if !mat_refs.is_empty() {
                ui.horizontal(|ui| {
                    ui.label("Effect Mode");
                    ui.space(8.0);
                    if ComboBox::new(&mut self.mat_mode_idx, &mat_refs)
                        .width(200.0)
                        .show(ui)
                    {
                        changed = true;
                    }
                });
            }

            let sw = ctx.display.slider_width(ui.available_width());
            ui.label(&format!("Brightness: {:.0}%", self.mat_bright));
            changed |= ui
                .add(Slider::new(&mut self.mat_bright, 0.0..=100.0).step(1.0).width(sw))
                .released;
            ui.label(&format!("Speed: {:.0}%", self.mat_speed));
            changed |= ui
                .add(Slider::new(&mut self.mat_speed, 0.0..=100.0).step(1.0).width(sw))
                .released;
            ui.label(&format!("Rotation: {:.0}°", self.mat_rot));
            changed |= ui
                .add(Slider::new(&mut self.mat_rot, 0.0..=359.0).step(1.0).width(sw))
                .released;

            let tw = ctx.display.input_width(ui.available_width(), 0.55);
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::new(&mut self.mat_text)
                        .hint("Custom scrolling text")
                        .width(tw),
                );
                if ui.button("Apply").clicked() {
                    changed = true;
                }
                if ui.prominent_button("Test").clicked() {
                    ctx.client.call_rpc(
                        "surfaces.matrix_test",
                        json!({}),
                        Some("Matrix test frame sent".into()),
                        false,
                    );
                }
            });

            if changed {
                let mode = mat_modes
                    .get(self.mat_mode_idx)
                    .cloned()
                    .unwrap_or_else(|| "Off".into());
                ctx.client.call_rpc(
                    "surfaces.set_matrix",
                    json!({
                        "enabled": self.mat_enabled,
                        "edge_fade": self.mat_edge_fade,
                        "mode": mode,
                        "brightness_pct": self.mat_bright.round() as u8,
                        "speed_pct": self.mat_speed.round() as u8,
                        "rotation_deg": self.mat_rot.round() as i32,
                        "custom_text": self.mat_text,
                    }),
                    Some("Matrix updated".into()),
                    true,
                );
            }
        });
    }

    fn render_aura_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        st: &Value,
        aura_modes: &[String],
    ) {
        let aura_det = st
            .get("aura_detected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.heading("Addressable RGB Controller");
                ui.space(8.0);
                badge_pill(
                    ui,
                    if aura_det { "DETECTED" } else { "OFFLINE" },
                    if aura_det {
                        Color::hex(0x34D399)
                    } else {
                        Color::gray(0.6)
                    },
                );
            });

            let mut changed = false;
            let aura_refs: Vec<&str> = aura_modes.iter().map(|s| s.as_str()).collect();
            if !aura_refs.is_empty() {
                ui.horizontal(|ui| {
                    ui.label("RGB Mode");
                    ui.space(8.0);
                    if ComboBox::new(&mut self.aura_mode_idx, &aura_refs)
                        .width(200.0)
                        .show(ui)
                    {
                        changed = true;
                    }
                });
            }

            let style_labels: Vec<&str> = AURA_STYLES.iter().map(|(_, l)| *l).collect();
            ui.horizontal(|ui| {
                ui.label("Sync Style");
                ui.space(8.0);
                if ComboBox::new(&mut self.aura_style_idx, &style_labels)
                    .width(200.0)
                    .show(ui)
                {
                    changed = true;
                }
            });

            let sw = ctx.display.slider_width(ui.available_width());
            ui.label(&format!("Brightness: {:.0}%", self.aura_bright));
            changed |= ui
                .add(Slider::new(&mut self.aura_bright, 0.0..=100.0).step(1.0).width(sw))
                .released;
            ui.label(&format!("Saturation: {:.0}%", self.aura_sat));
            changed |= ui
                .add(Slider::new(&mut self.aura_sat, 0.0..=100.0).step(1.0).width(sw))
                .released;
            changed |= ui
                .toggle(&mut self.aura_hyper, "Hyper Saturation")
                .changed();
            changed |= ui
                .toggle(&mut self.aura_wdl, "OS Dynamic Lighting")
                .changed();

            if ui.prominent_button("Test RGB Apply").clicked() {
                ctx.client.call_rpc(
                    "surfaces.aura_test",
                    json!({}),
                    Some("RGB applied".into()),
                    false,
                );
            }

            if changed {
                let mode = aura_modes
                    .get(self.aura_mode_idx)
                    .cloned()
                    .unwrap_or_else(|| "Static".into());
                let style = AURA_STYLES
                    .get(self.aura_style_idx)
                    .map(|(k, _)| *k)
                    .unwrap_or("Harmony");
                ctx.client.call_rpc(
                    "surfaces.set_aura",
                    json!({
                        "mode": mode,
                        "ryuo_style": style,
                        "brightness_pct": self.aura_bright.round() as u8,
                        "saturation_pct": self.aura_sat.round() as u8,
                        "hyper_saturation": self.aura_hyper,
                        "windows_dynamic_lighting": self.aura_wdl,
                    }),
                    Some("RGB settings updated".into()),
                    true,
                );
            }
        });
    }
}

impl GlassPanel for SurfacesPanel {
    fn id(&self) -> &'static str {
        "surfaces"
    }

    fn title(&self) -> &'static str {
        "Surfaces"
    }

    fn icon(&self) -> Icon {
        Icon::Drop
    }

    fn is_available(&self, snap: &UiSnapshot) -> bool {
        snap.has_module("surfaces")
            || snap.has_capability("pixel_matrix")
            || snap.has_capability("aura_rgb")
    }

    fn poll_methods(&self, _snap: &UiSnapshot) -> Vec<&'static str> {
        vec!["surfaces.status"]
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        if !ctx.snap.module_enabled("surfaces") {
            ui.card(|ui| {
                ui.heading("Surfaces Module Disabled");
                ui.secondary("Enable the 'surfaces' module to control lighting & pixel matrices.");
                if ui.prominent_button("Enable Surfaces").clicked() {
                    ctx.client.toggle_module("surfaces", true);
                }
            });
            return;
        }

        let Some(st) = ctx.snap.rpc("surfaces.status").cloned() else {
            ui.card(|ui| {
                ui.secondary("Loading surface hardware state...");
            });
            return;
        };

        let mat_modes: Vec<String> = st
            .get("available_matrix_modes")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let aura_modes: Vec<String> = st
            .get("available_aura_modes")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        if !self.synced {
            self.mat_enabled = st
                .pointer("/matrix/enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.mat_edge_fade = st
                .pointer("/matrix/edge_fade")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            self.mat_bright = st
                .pointer("/matrix/brightness_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(80.0) as f32;
            self.mat_speed = st
                .pointer("/matrix/speed_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(50.0) as f32;
            self.mat_rot = st
                .pointer("/matrix/rotation_deg")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            self.mat_text = st
                .pointer("/matrix/custom_text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(m) = st.pointer("/matrix/mode").and_then(|v| v.as_str())
                && let Some(idx) = mat_modes.iter().position(|x| x.eq_ignore_ascii_case(m))
            {
                self.mat_mode_idx = idx;
            }
            if let Some(m) = st.pointer("/aura/mode").and_then(|v| v.as_str())
                && let Some(idx) = aura_modes.iter().position(|x| x.eq_ignore_ascii_case(m))
            {
                self.aura_mode_idx = idx;
            }
            if let Some(s) = st.pointer("/aura/ryuo_style").and_then(|v| v.as_str())
                && let Some(idx) = AURA_STYLES.iter().position(|(k, _)| k.eq_ignore_ascii_case(s))
            {
                self.aura_style_idx = idx;
            }
            self.aura_bright = st
                .pointer("/aura/brightness_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(100.0) as f32;
            self.aura_sat = st
                .pointer("/aura/saturation_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(80.0) as f32;
            self.aura_hyper = st
                .pointer("/aura/hyper_saturation")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.aura_wdl = st
                .pointer("/aura/windows_dynamic_lighting")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.synced = true;
        }

        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 440.0, 2);
        if cols >= 2 {
            ui.grid(2, 10.0, |ui, col| {
                if col == 0 {
                    self.render_matrix_card(ui, ctx, &st, &mat_modes);
                } else {
                    self.render_aura_card(ui, ctx, &st, &aura_modes);
                }
            });
        } else {
            self.render_matrix_card(ui, ctx, &st, &mat_modes);
            self.render_aura_card(ui, ctx, &st, &aura_modes);
        }
    }
}
