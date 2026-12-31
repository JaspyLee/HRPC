use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

const AURA_STYLES: &[(&str, &str)] = &[
    ("Harmony", "Match + Complement"),
    ("SpatialRing", "Spatial Match"),
    ("Complementary", "Complementary"),
];

const CALIBRATION_BUTTONS: &[(&str, &str)] = &[
    ("Orientation", "Align ↑"),
    ("Geometry", "Geometry"),
    ("GammaRamp", "Gamma"),
    ("SparkTest", "Sparks"),
    ("ColorBars", "Color Bars"),
];

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct OpticsParams {
    pub profile_name: String,
    pub dot_diameter_norm: f32,
    pub diffuser_radius_norm: f32,
    pub halo_radius_norm: f32,
    pub core_boost: f32,
    pub diffuser_strength: f32,
    pub halo_strength: f32,
    pub bezel_vignette_start: f32,
    pub bezel_vignette_strength: f32,
    pub gamma: f32,
    pub low_cutoff: f32,
    pub color_gain: [f32; 3],
    pub unlit_cavity_rgb: [u8; 3],
    pub glass_reflection: f32,
}

impl Default for OpticsParams {
    fn default() -> Self {
        Self {
            profile_name: "default_diffuser".into(),
            dot_diameter_norm: 0.056,
            diffuser_radius_norm: 0.105,
            halo_radius_norm: 0.185,
            core_boost: 1.25,
            diffuser_strength: 0.42,
            halo_strength: 0.16,
            bezel_vignette_start: 0.82,
            bezel_vignette_strength: 0.32,
            gamma: 2.15,
            low_cutoff: 0.03,
            color_gain: [1.0, 0.97, 1.04],
            unlit_cavity_rgb: [22, 26, 34],
            glass_reflection: 0.12,
        }
    }
}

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
    real_pixel_mode: bool,
    preview_img: Option<ImageId>,
    last_preview_hash: u64,
    prev_non_cal_mode: Option<String>,
}

impl Default for SurfacesPanel {
    fn default() -> Self {
        Self {
            synced: false,
            mat_enabled: false,
            mat_edge_fade: true,
            mat_mode_idx: 0,
            mat_bright: 80.0,
            mat_speed: 50.0,
            mat_rot: 0.0,
            mat_text: String::new(),
            aura_mode_idx: 0,
            aura_style_idx: 0,
            aura_bright: 100.0,
            aura_sat: 80.0,
            aura_hyper: false,
            aura_wdl: false,
            real_pixel_mode: true,
            preview_img: None,
            last_preview_hash: 0,
            prev_non_cal_mode: None,
        }
    }
}

fn srgb_to_linear(v: f32) -> f32 {
    v.clamp(0.0, 1.0).powf(2.2)
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let tone = v / (1.0 + 0.35 * v);
    let srgb = tone.clamp(0.0, 1.0).powf(1.0 / 2.2);
    (srgb * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Fast, bounded circular real-pixel optical simulator (`240x240` RGBA8).
pub fn render_real_pixel_frame(
    size: u32,
    leds: &[[f32; 5]],
    optics: &OpticsParams,
    real_pixel: bool,
) -> Vec<u8> {
    let n = size.max(64) as usize;
    let half = n as f32 * 0.5;
    let face_r = half * 0.91;
    let led_scale = face_r * 0.86;

    // Linear RGB accumulation buffer inside the circular face
    let mut lin = vec![0.0f32; n * n * 3];

    // Base dark smoked-acrylic substrate
    let sub = [0.008f32, 0.010, 0.014];
    for y in 0..n {
        let dy = (y as f32 + 0.5 - half) / half;
        for x in 0..n {
            let dx = (x as f32 + 0.5 - half) / half;
            let r = (dx * dx + dy * dy).sqrt();
            if r <= 0.93 {
                let idx = (y * n + x) * 3;
                lin[idx] = sub[0];
                lin[idx + 1] = sub[1];
                lin[idx + 2] = sub[2];
            }
        }
    }

    let core_r = (optics.dot_diameter_norm * 0.5 * face_r).max(1.8);
    let diff_r = (optics.diffuser_radius_norm * face_r).max(core_r + 1.5);
    let halo_r = if real_pixel {
        (optics.halo_radius_norm * face_r).max(diff_r + 2.0)
    } else {
        core_r * 1.8
    };

    let unlit_lin = [
        srgb_to_linear(optics.unlit_cavity_rgb[0] as f32 / 255.0),
        srgb_to_linear(optics.unlit_cavity_rgb[1] as f32 / 255.0),
        srgb_to_linear(optics.unlit_cavity_rgb[2] as f32 / 255.0),
    ];

    for led in leds {
        let ux = led[0];
        let uy = led[1];
        let cx = half + ux * led_scale;
        let cy = half + uy * led_scale;

        // Subtle unlit LED cavity dot on substrate
        let cav_bound = (core_r + 1.0).ceil() as i32;
        let x0 = ((cx.floor() as i32) - cav_bound).max(0) as usize;
        let x1 = ((cx.ceil() as i32) + cav_bound).min(n as i32 - 1) as usize;
        let y0 = ((cy.floor() as i32) - cav_bound).max(0) as usize;
        let y1 = ((cy.ceil() as i32) + cav_bound).min(n as i32 - 1) as usize;
        for py in y0..=y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..=x1 {
                let dx = px as f32 + 0.5 - cx;
                let d = (dx * dx + dy * dy).sqrt();
                if d < core_r {
                    let w = ((core_r - d) / 1.2).clamp(0.0, 1.0);
                    let idx = (py * n + px) * 3;
                    lin[idx] = lin[idx].max(unlit_lin[0] * w);
                    lin[idx + 1] = lin[idx + 1].max(unlit_lin[1] * w);
                    lin[idx + 2] = lin[idx + 2].max(unlit_lin[2] * w);
                }
            }
        }

        // Optical emission splat
        let raw = [led[2], led[3], led[4]];
        let peak = raw[0].max(raw[1]).max(raw[2]);
        if peak <= optics.low_cutoff {
            continue;
        }

        let rad_norm = (ux * ux + uy * uy).sqrt();
        let vig = if real_pixel && rad_norm > optics.bezel_vignette_start {
            let t = ((rad_norm - optics.bezel_vignette_start)
                / (1.0 - optics.bezel_vignette_start).max(0.05))
            .clamp(0.0, 1.0);
            1.0 - optics.bezel_vignette_strength * t * t
        } else {
            1.0
        };

        let gamma = if real_pixel { optics.gamma.max(0.8) } else { 1.4 };
        let emit = [
            raw[0].clamp(0.0, 1.0).powf(gamma) * optics.color_gain[0] * vig,
            raw[1].clamp(0.0, 1.0).powf(gamma) * optics.color_gain[1] * vig,
            raw[2].clamp(0.0, 1.0).powf(gamma) * optics.color_gain[2] * vig,
        ];

        let max_r = halo_r.ceil() as i32;
        let sx0 = ((cx.floor() as i32) - max_r).max(0) as usize;
        let sx1 = ((cx.ceil() as i32) + max_r).min(n as i32 - 1) as usize;
        let sy0 = ((cy.floor() as i32) - max_r).max(0) as usize;
        let sy1 = ((cy.ceil() as i32) + max_r).min(n as i32 - 1) as usize;

        let inv_diff_sig2 = 1.0 / (2.0 * (diff_r * 0.45).powi(2)).max(0.1);
        let inv_halo_sig2 = 1.0 / (2.0 * (halo_r * 0.48).powi(2)).max(0.1);

        for py in sy0..=sy1 {
            let dy = py as f32 + 0.5 - cy;
            for px in sx0..=sx1 {
                let dx = px as f32 + 0.5 - cx;
                let d2 = dx * dx + dy * dy;
                if d2 > halo_r * halo_r {
                    continue;
                }
                let d = d2.sqrt();
                let core_w = if d <= core_r {
                    let t = (d / core_r).clamp(0.0, 1.0);
                    (1.0 - t * t * 0.45) * if real_pixel { optics.core_boost } else { 1.0 }
                } else {
                    0.0
                };
                let w = if real_pixel {
                    let diff_w = (-d2 * inv_diff_sig2).exp() * optics.diffuser_strength;
                    let halo_w = (-d2 * inv_halo_sig2).exp() * optics.halo_strength;
                    core_w + diff_w + halo_w
                } else {
                    let soft = ((core_r * 1.4 - d) / (core_r * 0.5)).clamp(0.0, 1.0) * 0.22;
                    core_w + soft
                };
                if w > 0.0005 {
                    let idx = (py * n + px) * 3;
                    lin[idx] += emit[0] * w;
                    lin[idx + 1] += emit[1] * w;
                    lin[idx + 2] += emit[2] * w;
                }
            }
        }
    }

    // Encode circular bezel + glass reflection + linear-to-sRGB
    let mut out = vec![0u8; n * n * 4];
    for y in 0..n {
        let dy = (y as f32 + 0.5 - half) / half;
        for x in 0..n {
            let dx = (x as f32 + 0.5 - half) / half;
            let r = (dx * dx + dy * dy).sqrt();
            let oidx = (y * n + x) * 4;
            if r > 0.99 {
                continue;
            }
            if r > 0.91 {
                // Brushed anodized aluminum circular bezel
                let edge_aa = ((0.99 - r) / 0.015).clamp(0.0, 1.0);
                let rim_pos = ((r - 0.91) / 0.08).clamp(0.0, 1.0);
                let spec = ((-dx * 0.7 - dy * 0.7 + 0.4).clamp(0.0, 1.0)).powf(2.0) * 0.22;
                let shade = 0.16 + 0.12 * (1.0 - (rim_pos - 0.5).abs() * 2.0) + spec;
                out[oidx] = (shade * 235.0) as u8;
                out[oidx + 1] = (shade * 242.0) as u8;
                out[oidx + 2] = (shade * 255.0) as u8;
                out[oidx + 3] = (edge_aa * 255.0) as u8;
                continue;
            }

            let lidx = (y * n + x) * 3;
            let mut cr = lin[lidx];
            let mut cg = lin[lidx + 1];
            let mut cb = lin[lidx + 2];

            // Gentle core desaturation at high intensity + cover-glass specular band
            let lum = cr * 0.2126 + cg * 0.7152 + cb * 0.0722;
            if real_pixel && lum > 0.95 {
                let desat = ((lum - 0.95) * 0.22).clamp(0.0, 0.45);
                cr = cr + (lum - cr) * desat;
                cg = cg + (lum - cg) * desat;
                cb = cb + (lum - cb) * desat;
            }
            if real_pixel && optics.glass_reflection > 0.005 {
                let diag = dx * 0.75 + dy * 0.66;
                let sheen = (-(diag + 0.28).powi(2) * 14.0).exp() * optics.glass_reflection * 0.35;
                cr += sheen;
                cg += sheen * 1.03;
                cb += sheen * 1.08;
            }

            out[oidx] = linear_to_srgb_u8(cr);
            out[oidx + 1] = linear_to_srgb_u8(cg);
            out[oidx + 2] = linear_to_srgb_u8(cb);
            out[oidx + 3] = 255;
        }
    }
    out
}

fn hash_preview_payload(leds: &[[f32; 5]], optics: &OpticsParams, real_pixel: bool) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    h ^= real_pixel as u64;
    h = h.wrapping_mul(0x100000001b3);
    for v in [
        optics.dot_diameter_norm,
        optics.diffuser_radius_norm,
        optics.halo_radius_norm,
        optics.core_boost,
        optics.diffuser_strength,
        optics.halo_strength,
        optics.gamma,
        optics.glass_reflection,
    ] {
        h ^= v.to_bits() as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    for led in leds {
        for &f in led {
            h ^= (f * 255.0).round() as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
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

        let preview = ctx.snap.rpc("surfaces.preview").cloned();
        let optics: OpticsParams = preview
            .as_ref()
            .and_then(|p| p.get("optics"))
            .and_then(|o| serde_json::from_value(o.clone()).ok())
            .unwrap_or_default();
        let leds: Vec<[f32; 5]> = preview
            .as_ref()
            .and_then(|p| p.get("leds"))
            .and_then(|l| serde_json::from_value(l.clone()).ok())
            .unwrap_or_default();

        if !leds.is_empty() {
            let h = hash_preview_payload(&leds, &optics, self.real_pixel_mode);
            if self.preview_img.is_none() || self.last_preview_hash != h {
                let rgba = render_real_pixel_frame(240, &leds, &optics, self.real_pixel_mode);
                if let Some(id) = self.preview_img {
                    ui.ctx.update_image(id, 240, 240, rgba);
                } else {
                    self.preview_img = Some(ui.ctx.add_image(240, 240, rgba));
                }
                self.last_preview_hash = h;
            }
        }

        let current_mode_str = mat_modes
            .get(self.mat_mode_idx)
            .cloned()
            .unwrap_or_else(|| "Off".into());
        if !current_mode_str.eq_ignore_ascii_case("AlignCalibration")
            && !current_mode_str.eq_ignore_ascii_case("Off")
        {
            self.prev_non_cal_mode = Some(current_mode_str.clone());
        }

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

            // Circular Live Preview + Calibration Photo Deck
            ui.horizontal(|ui| {
                ui.vertical(232.0, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.styled_text(
                            "TOP ↑",
                            TextStyle::new(11.0).weight(Weight::Semibold),
                            Color::hex(0x38BDF8),
                        );
                    });
                    if let Some(img_id) = self.preview_img {
                        ui.image(img_id, vec2(220.0, 220.0), 110.0);
                    } else {
                        ui.secondary("Waiting for preview frame…");
                    }
                    ui.horizontal_centered(|ui| {
                        ui.caption(&format!(
                            "{} • {:.0}° • {:.0}%",
                            current_mode_str, self.mat_rot, self.mat_bright
                        ));
                    });
                    ui.toggle(&mut self.real_pixel_mode, "Real-Pixel Optics");
                });

                ui.space(10.0);

                ui.vertical(ui.available_width().max(180.0), |ui| {
                    ui.subheading("Calibration Photo Deck");
                    ui.caption("Project a known pattern for optical measurement:");
                    let active_cal = preview
                        .as_ref()
                        .and_then(|p| p.get("calibration_pattern").and_then(|x| x.as_str()))
                        .unwrap_or("");
                    for &(pat_key, label) in CALIBRATION_BUTTONS {
                        let is_cur = current_mode_str.eq_ignore_ascii_case("AlignCalibration")
                            && active_cal.eq_ignore_ascii_case(pat_key);
                        let resp = if is_cur {
                            ui.prominent_button(label)
                        } else {
                            ui.button(label)
                        };
                        if resp.clicked() {
                            self.mat_enabled = true;
                            if let Some(idx) = mat_modes
                                .iter()
                                .position(|m| m.eq_ignore_ascii_case("AlignCalibration"))
                            {
                                self.mat_mode_idx = idx;
                            }
                            ctx.client.call_rpc(
                                "surfaces.set_matrix",
                                json!({
                                    "enabled": true,
                                    "mode": "AlignCalibration",
                                    "calibration_pattern": pat_key,
                                }),
                                Some(format!("Calibration: {label}")),
                                true,
                            );
                        }
                    }
                    if current_mode_str.eq_ignore_ascii_case("AlignCalibration")
                        && let Some(ref restore) = self.prev_non_cal_mode
                        && ui.button(&format!("Restore {restore}")).clicked()
                    {
                        if let Some(idx) =
                            mat_modes.iter().position(|m| m.eq_ignore_ascii_case(restore))
                        {
                            self.mat_mode_idx = idx;
                        }
                        ctx.client.call_rpc(
                            "surfaces.set_matrix",
                            json!({ "mode": restore }),
                            Some(format!("Restored {restore}")),
                            true,
                        );
                    }
                });
            });

            ui.separator();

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

    fn fast_poll_method(&self, snap: &UiSnapshot) -> Option<&'static str> {
        if snap.module_enabled("surfaces") {
            Some("surfaces.preview")
        } else {
            None
        }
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

        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 460.0, 2);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_pixel_preview_renders_circular_bezel_and_bloom() {
        let optics = OpticsParams::default();
        let leds = vec![[0.0, 0.0, 0.0, 0.85, 1.0]];
        let real = render_real_pixel_frame(120, &leds, &optics, true);
        let raw = render_real_pixel_frame(120, &leds, &optics, false);
        assert_eq!(real.len(), 120 * 120 * 4);
        // Outside circle stays transparent
        assert_eq!(real[3], 0);
        // Center pixel is brightly lit
        let center_idx = (60 * 120 + 60) * 4;
        assert!(real[center_idx + 2] > 180);
        // Real-pixel diffuser spreads more blue light to a neighbor 10px away than raw mode
        let neigh_idx = (60 * 120 + 70) * 4;
        assert!(real[neigh_idx + 2] > raw[neigh_idx + 2]);
    }
}
