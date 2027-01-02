use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use crate::layout::{render_modular_grid, TileSpec};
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
    pub cell_shape_roundness: f32,
    pub cell_angle_offset_deg: f32,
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
    pub subpixel_spread_norm: f32,
    pub mesh_enabled: bool,
    pub mesh_pitch_px: f32,
    pub mesh_angle_deg: f32,
    pub mesh_contrast: f32,
}

impl Default for OpticsParams {
    fn default() -> Self {
        Self {
            profile_name: "ryuo_iii_calibrated".into(),
            dot_diameter_norm: 0.082,
            cell_shape_roundness: 0.32,
            cell_angle_offset_deg: 0.0,
            diffuser_radius_norm: 0.088,
            halo_radius_norm: 0.145,
            core_boost: 1.45,
            diffuser_strength: 0.20,
            halo_strength: 0.06,
            bezel_vignette_start: 0.86,
            bezel_vignette_strength: 0.22,
            gamma: 2.35,
            low_cutoff: 0.045,
            color_gain: [0.93, 0.99, 1.12],
            unlit_cavity_rgb: [15, 17, 22],
            glass_reflection: 0.08,
            subpixel_spread_norm: 0.011,
            mesh_enabled: true,
            mesh_pitch_px: 3.4,
            mesh_angle_deg: 45.0,
            mesh_contrast: 0.36,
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
    mat_color_calib: bool,
    mat_calib_g: f32,
    mat_calib_b: f32,
    mat_calib_gamma: f32,
    aura_mode_idx: usize,
    aura_style_idx: usize,
    aura_bright: f32,
    aura_sat: f32,
    aura_hyper: bool,
    aura_wdl: bool,
    real_pixel_mode: bool,
    mesh_overlay: bool,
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
            mat_color_calib: true,
            mat_calib_g: 62.0,
            mat_calib_b: 74.0,
            mat_calib_gamma: 1.55,
            aura_mode_idx: 0,
            aura_style_idx: 0,
            aura_bright: 100.0,
            aura_sat: 80.0,
            aura_hyper: false,
            aura_wdl: false,
            real_pixel_mode: true,
            mesh_overlay: true,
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

#[inline]
fn sd_rounded_box(lx: f32, ly: f32, half_extent: f32, corner_r: f32) -> f32 {
    let r = corner_r.clamp(0.0, half_extent);
    let qx = lx.abs() - (half_extent - r);
    let qy = ly.abs() - (half_extent - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn cell_core_weight(sd: f32, core_r: f32, boost: f32) -> f32 {
    if sd <= 0.6 {
        let edge_aa = ((0.6 - sd) / 1.2).clamp(0.0, 1.0);
        let depth = ((-sd).max(0.0) / core_r.max(1.0)).clamp(0.0, 1.0);
        (0.72 + 0.28 * depth) * edge_aa * boost
    } else {
        0.0
    }
}

/// Fast, bounded circular real-pixel optical simulator (`240x240` RGBA8) with
/// dynamic pixel-angle rotation, RGB sub-die offset sparkle, and woven case mesh.
pub fn render_real_pixel_frame(
    size: u32,
    leds: &[[f32; 5]],
    pixel_angle_deg: f32,
    optics: &OpticsParams,
    real_pixel: bool,
    mesh_overlay: bool,
) -> Vec<u8> {
    let n = size.max(64) as usize;
    let half = n as f32 * 0.5;
    let face_r = half * 0.91;
    let led_scale = face_r * 0.86;
    let (sin_a, cos_a) = pixel_angle_deg.to_radians().sin_cos();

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
    let corner_r = core_r * optics.cell_shape_roundness.clamp(0.05, 1.0);
    let spread_px = if real_pixel {
        optics.subpixel_spread_norm.max(0.0) * face_r
    } else {
        0.0
    };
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

        // Subtle unlit rotated rounded-square LED cavity on substrate
        let cav_bound = (core_r * 1.45 + 1.5).ceil() as i32;
        let x0 = ((cx.floor() as i32) - cav_bound).max(0) as usize;
        let x1 = ((cx.ceil() as i32) + cav_bound).min(n as i32 - 1) as usize;
        let y0 = ((cy.floor() as i32) - cav_bound).max(0) as usize;
        let y1 = ((cy.ceil() as i32) + cav_bound).min(n as i32 - 1) as usize;
        for py in y0..=y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..=x1 {
                let dx = px as f32 + 0.5 - cx;
                let lx = dx * cos_a + dy * sin_a;
                let ly = -dx * sin_a + dy * cos_a;
                let sd = sd_rounded_box(lx, ly, core_r, corner_r);
                if sd < 0.8 {
                    let w = ((0.8 - sd) / 1.2).clamp(0.0, 1.0);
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

        let max_r = (halo_r + spread_px).ceil() as i32;
        let sx0 = ((cx.floor() as i32) - max_r).max(0) as usize;
        let sx1 = ((cx.ceil() as i32) + max_r).min(n as i32 - 1) as usize;
        let sy0 = ((cy.floor() as i32) - max_r).max(0) as usize;
        let sy1 = ((cy.ceil() as i32) + max_r).min(n as i32 - 1) as usize;

        let inv_diff_sig2 = 1.0 / (2.0 * (diff_r * 0.45).powi(2)).max(0.1);
        let inv_halo_sig2 = 1.0 / (2.0 * (halo_r * 0.48).powi(2)).max(0.1);
        let boost = if real_pixel { optics.core_boost } else { 1.0 };

        for py in sy0..=sy1 {
            let dy = py as f32 + 0.5 - cy;
            for px in sx0..=sx1 {
                let dx = px as f32 + 0.5 - cx;
                let d2 = dx * dx + dy * dy;
                let max_d = halo_r + spread_px;
                if d2 > max_d * max_d {
                    continue;
                }
                let lx = dx * cos_a + dy * sin_a;
                let ly = -dx * sin_a + dy * cos_a;

                let (wr, wg, wb) = if real_pixel {
                    let diff_w = (-d2 * inv_diff_sig2).exp() * optics.diffuser_strength;
                    let halo_w = (-d2 * inv_halo_sig2).exp() * optics.halo_strength;
                    let common = diff_w + halo_w;
                    if spread_px > 0.01 {
                        let sub_r = core_r * 0.94;
                        let sub_cr = corner_r * 0.94;
                        let cr_w = cell_core_weight(
                            sd_rounded_box(lx + spread_px, ly, sub_r, sub_cr),
                            sub_r,
                            boost,
                        );
                        let cg_w = cell_core_weight(
                            sd_rounded_box(lx, ly - spread_px * 0.25, sub_r, sub_cr),
                            sub_r,
                            boost,
                        );
                        let cb_w = cell_core_weight(
                            sd_rounded_box(lx - spread_px, ly, sub_r, sub_cr),
                            sub_r,
                            boost,
                        );
                        (cr_w + common, cg_w + common, cb_w + common)
                    } else {
                        let sd = sd_rounded_box(lx, ly, core_r, corner_r);
                        let c_w = cell_core_weight(sd, core_r, boost) + common;
                        (c_w, c_w, c_w)
                    }
                } else {
                    let sd = sd_rounded_box(lx, ly, core_r, corner_r);
                    let core_w = cell_core_weight(sd, core_r, 1.0);
                    let soft = ((core_r * 0.4 - sd) / (core_r * 0.5)).clamp(0.0, 1.0) * 0.22;
                    let c_w = core_w + soft;
                    (c_w, c_w, c_w)
                };

                if wr > 0.0005 || wg > 0.0005 || wb > 0.0005 {
                    let idx = (py * n + px) * 3;
                    lin[idx] += emit[0] * wr;
                    lin[idx + 1] += emit[1] * wg;
                    lin[idx + 2] += emit[2] * wb;
                }
            }
        }
    }

    let apply_mesh = real_pixel && mesh_overlay && optics.mesh_enabled && optics.mesh_contrast > 0.001;
    let mesh_pitch = optics.mesh_pitch_px.max(2.0);
    let (mesh_s, mesh_c) = optics.mesh_angle_deg.to_radians().sin_cos();

    // Encode circular bezel + woven micro-mesh + glass reflection + linear-to-sRGB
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

            // Angled woven case micro-mesh perforation screen
            if apply_mesh {
                let mu = (x as f32 * mesh_c + y as f32 * mesh_s) / mesh_pitch;
                let mv = (-(x as f32) * mesh_s + y as f32 * mesh_c) / mesh_pitch;
                let pu = (mu * std::f32::consts::TAU).cos();
                let pv = (mv * std::f32::consts::TAU).cos();
                let weave = (0.5 + 0.25 * (pu + pv) + 0.14 * (pu * pv)).clamp(0.0, 1.0);
                let gain = 1.0 - optics.mesh_contrast * (1.0 - weave);
                // Slight micro-pinpoint sparkle at mesh openings on lit cells
                let sparkle = if weave > 0.78 { 1.0 + (weave - 0.78) * 0.85 } else { 1.0 };
                let factor = gain * sparkle;
                cr *= factor;
                cg *= factor;
                cb *= factor;
            }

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

fn hash_preview_payload(
    leds: &[[f32; 5]],
    pixel_angle_deg: f32,
    optics: &OpticsParams,
    real_pixel: bool,
    mesh_overlay: bool,
) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    h ^= (real_pixel as u64) | ((mesh_overlay as u64) << 1) | ((optics.mesh_enabled as u64) << 2);
    h = h.wrapping_mul(0x100000001b3);
    for v in [
        pixel_angle_deg,
        optics.dot_diameter_norm,
        optics.cell_shape_roundness,
        optics.diffuser_radius_norm,
        optics.halo_radius_norm,
        optics.core_boost,
        optics.diffuser_strength,
        optics.halo_strength,
        optics.gamma,
        optics.glass_reflection,
        optics.subpixel_spread_norm,
        optics.mesh_pitch_px,
        optics.mesh_angle_deg,
        optics.mesh_contrast,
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

        let pixel_angle_deg = preview
            .as_ref()
            .and_then(|p| p.get("pixel_angle_deg"))
            .and_then(|v| v.as_f64())
            .map(|v| v as f32)
            .unwrap_or(self.mat_rot + optics.cell_angle_offset_deg);
        let active_hooks: Vec<Value> = preview
            .as_ref()
            .and_then(|p| p.get("active_hooks"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        if !leds.is_empty() {
            let h = hash_preview_payload(
                &leds,
                pixel_angle_deg,
                &optics,
                self.real_pixel_mode,
                self.mesh_overlay,
            );
            if self.preview_img.is_none() || self.last_preview_hash != h {
                let rgba = render_real_pixel_frame(
                    240,
                    &leds,
                    pixel_angle_deg,
                    &optics,
                    self.real_pixel_mode,
                    self.mesh_overlay,
                );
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

        {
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

            // Circular Live Preview + Calibration Photo Deck (side-by-side when wide, stacked when narrow)
            let avail_w = ui.available_width();
            let side_by_side = avail_w >= 430.0;
            let preview_sz = if side_by_side {
                220.0
            } else {
                (avail_w - 12.0).clamp(140.0, 220.0)
            };

            let active_cal = preview
                .as_ref()
                .and_then(|p| p.get("calibration_pattern").and_then(|x| x.as_str()))
                .unwrap_or("");

            let render_preview = |ui: &mut Ui, panel: &mut SurfacesPanel| {
                ui.horizontal_centered(|ui| {
                    ui.styled_text(
                        "TOP ↑",
                        TextStyle::new(11.0).weight(Weight::Semibold),
                        Color::hex(0x38BDF8),
                    );
                });
                if let Some(img_id) = panel.preview_img {
                    ui.image(img_id, vec2(preview_sz, preview_sz), preview_sz * 0.5);
                } else {
                    ui.secondary("Waiting for preview frame…");
                }
                ui.horizontal_centered(|ui| {
                    ui.caption(&format!(
                        "{} • {:.0}° • {:.0}%",
                        current_mode_str, panel.mat_rot, panel.mat_bright
                    ));
                });
                ui.toggle(&mut panel.real_pixel_mode, "Real-Pixel Optics");
                ui.toggle(&mut panel.mesh_overlay, "Case Mesh Texture");
            };

            let render_cal_deck = |ui: &mut Ui, panel: &mut SurfacesPanel, ctx: &mut PanelContext<'_>| {
                ui.subheading("Calibration Photo Deck");
                ui.caption("Project a known pattern for optical measurement:");
                ui.horizontal_wrap(|ui| {
                    for &(pat_key, label) in CALIBRATION_BUTTONS {
                        let is_cur = current_mode_str.eq_ignore_ascii_case("AlignCalibration")
                            && active_cal.eq_ignore_ascii_case(pat_key);
                        let resp = if is_cur {
                            ui.prominent_button(label)
                        } else {
                            ui.button(label)
                        };
                        if resp.clicked() {
                            panel.mat_enabled = true;
                            if let Some(idx) = mat_modes
                                .iter()
                                .position(|m| m.eq_ignore_ascii_case("AlignCalibration"))
                            {
                                panel.mat_mode_idx = idx;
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
                        && let Some(ref restore) = panel.prev_non_cal_mode
                        && ui.button(&format!("Restore {restore}")).clicked()
                    {
                        if let Some(idx) =
                            mat_modes.iter().position(|m| m.eq_ignore_ascii_case(restore))
                        {
                            panel.mat_mode_idx = idx;
                        }
                        ctx.client.call_rpc(
                            "surfaces.set_matrix",
                            json!({ "mode": restore }),
                            Some(format!("Restored {restore}")),
                            true,
                        );
                    }
                });
                if !active_hooks.is_empty() {
                    ui.separator();
                    ui.subheading(&format!("Active Module Hooks ({})", active_hooks.len()));
                    for hk in active_hooks.iter().take(4) {
                        let id = hk.get("id").and_then(|v| v.as_str()).unwrap_or("hook");
                        let blend = hk.get("blend").and_then(|v| v.as_str()).unwrap_or("alpha");
                        let frames = hk.get("frames").and_then(|v| v.as_u64()).unwrap_or(1);
                        let ttl = hk
                            .get("remaining_ms")
                            .and_then(|v| v.as_u64())
                            .map(|ms| format!(" • {:.1}s", ms as f32 / 1000.0))
                            .unwrap_or_default();
                        ui.caption(&format!("{id} ({blend}, {frames}f{ttl})"));
                    }
                    if ui.button("Clear Overlays").clicked() {
                        ctx.client.call_rpc(
                            "surfaces.clear_hook",
                            json!({}),
                            Some("Cleared surface overlays".into()),
                            true,
                        );
                    }
                }
            };

            if side_by_side {
                ui.horizontal(|ui| {
                    ui.vertical(232.0, |ui| {
                        render_preview(ui, self);
                    });
                    ui.space(10.0);
                    ui.vertical(ui.available_width().max(180.0), |ui| {
                        render_cal_deck(ui, self, ctx);
                    });
                });
            } else {
                render_preview(ui, self);
                ui.space(8.0);
                render_cal_deck(ui, self, ctx);
            }

            ui.separator();

            let mut changed = ui.toggle(&mut self.mat_enabled, "Matrix Enabled").changed();
            changed |= ui.toggle(&mut self.mat_edge_fade, "Edge Fade Vignette").changed();

            let mat_refs: Vec<&str> = mat_modes.iter().map(|s| s.as_str()).collect();
            if !mat_refs.is_empty() {
                ui.horizontal_wrap(|ui| {
                    ui.label("Effect Mode");
                    ui.space(8.0);
                    let cb_w = ui.available_width().min(200.0).max(120.0);
                    if ComboBox::new(&mut self.mat_mode_idx, &mat_refs)
                        .width(cb_w)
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

            changed |= ui
                .toggle(&mut self.mat_color_calib, "LED Color Calibration (De-Green)")
                .changed();
            if self.mat_color_calib {
                ui.label(&format!("Green Balance: {:.0}%", self.mat_calib_g));
                changed |= ui
                    .add(Slider::new(&mut self.mat_calib_g, 20.0..=100.0).step(1.0).width(sw))
                    .released;
                ui.label(&format!("Blue Balance: {:.0}%", self.mat_calib_b));
                changed |= ui
                    .add(Slider::new(&mut self.mat_calib_b, 20.0..=100.0).step(1.0).width(sw))
                    .released;
                ui.label(&format!("G/B Curve: {:.2}", self.mat_calib_gamma));
                changed |= ui
                    .add(
                        Slider::new(&mut self.mat_calib_gamma, 1.0..=2.2)
                            .step(0.05)
                            .width(sw),
                    )
                    .released;
                if ui.button("Reset Warm Balance").clicked() {
                    self.mat_calib_g = 62.0;
                    self.mat_calib_b = 74.0;
                    self.mat_calib_gamma = 1.55;
                    changed = true;
                }
            }

            let tw = ctx.display.input_width(ui.available_width(), 0.55);
            ui.horizontal_wrap(|ui| {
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
                        "color_calib_enabled": self.mat_color_calib,
                        "calib_green_gain": self.mat_calib_g / 100.0,
                        "calib_blue_gain": self.mat_calib_b / 100.0,
                        "calib_gb_gamma": self.mat_calib_gamma,
                    }),
                    Some("Matrix updated".into()),
                    true,
                );
            }
        }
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

        {
            let sync_role = st.pointer("/surface_sync/role").and_then(|v| v.as_str());
            let sync_bcast = st
                .pointer("/surface_sync/broadcast_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let sync_active = st
                .pointer("/surface_sync/active")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let sync_rx = st
                .pointer("/surface_sync/receiving")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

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
                if sync_role == Some("broadcaster") && sync_bcast {
                    ui.space(6.0);
                    badge_pill(ui, "SYNC TX", Color::hex(0x38BDF8));
                } else if sync_role == Some("subscriber") && sync_active {
                    ui.space(6.0);
                    badge_pill(
                        ui,
                        if sync_rx { "SYNCED" } else { "LISTENING" },
                        if sync_rx {
                            Color::hex(0x34D399)
                        } else {
                            Color::hex(0x38BDF8)
                        },
                    );
                }
            });

            let mut changed = false;
            let aura_refs: Vec<&str> = aura_modes.iter().map(|s| s.as_str()).collect();
            if !aura_refs.is_empty() {
                ui.horizontal_wrap(|ui| {
                    ui.label("RGB Mode");
                    ui.space(8.0);
                    let cb_w = ui.available_width().min(200.0).max(120.0);
                    if ComboBox::new(&mut self.aura_mode_idx, &aura_refs)
                        .width(cb_w)
                        .show(ui)
                    {
                        changed = true;
                    }
                });
            }

            let has_matrix = ctx.snap.has_capability("pixel_matrix");
            if has_matrix {
                let style_labels: Vec<&str> = AURA_STYLES.iter().map(|(_, l)| *l).collect();
                ui.horizontal_wrap(|ui| {
                    ui.label("Sync Style");
                    ui.space(8.0);
                    let cb_w = ui.available_width().min(200.0).max(120.0);
                    if ComboBox::new(&mut self.aura_style_idx, &style_labels)
                        .width(cb_w)
                        .show(ui)
                    {
                        changed = true;
                    }
                });
            }

            let sw = ctx.display.slider_width(ui.available_width());
            ui.label(&format!("Brightness: {:.0}%", self.aura_bright));
            changed |= ui
                .add(Slider::new(&mut self.aura_bright, 0.0..=100.0).step(1.0).width(sw))
                .released;
            if has_matrix {
                ui.label(&format!("Saturation: {:.0}%", self.aura_sat));
                changed |= ui
                    .add(Slider::new(&mut self.aura_sat, 0.0..=100.0).step(1.0).width(sw))
                    .released;
                changed |= ui
                    .toggle(&mut self.aura_hyper, "Hyper Saturation")
                    .changed();
            }
            if st.pointer("/aura/windows_dynamic_lighting").is_some() {
                changed |= ui
                    .toggle(&mut self.aura_wdl, "OS Dynamic Lighting")
                    .changed();
            }

            if st.pointer("/aura/sleep_animation").is_some() {
                let mut sleep_anim = st
                    .pointer("/aura/sleep_animation")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if ui.toggle(&mut sleep_anim, "Sleep Animation").changed() {
                    ctx.client.call_rpc(
                        "surfaces.set_aura",
                        json!({ "sleep_animation": sleep_anim }),
                        Some(format!("Sleep Animation -> {sleep_anim}")),
                        true,
                    );
                }
                ui.horizontal_wrap(|ui| {
                    ui.caption("Speed:");
                    for (spd, lbl) in [(0u8, "Low"), (1, "Med"), (2, "High")] {
                        if ui.button(lbl).clicked() {
                            ctx.client.call_rpc(
                                "surfaces.set_aura",
                                json!({ "speed": spd }),
                                Some(format!("Aura speed -> {lbl}")),
                                true,
                            );
                        }
                    }
                });
                ui.horizontal_wrap(|ui| {
                    ui.caption("Color:");
                    for (name, hex) in [
                        ("Cyan", "#38BDF8"),
                        ("Violet", "#A78BFA"),
                        ("Emerald", "#34D399"),
                        ("Crimson", "#FB7185"),
                        ("White", "#FFFFFF"),
                    ] {
                        if ui.button(name).clicked() {
                            ctx.client.call_rpc(
                                "surfaces.set_aura",
                                json!({ "color1": hex }),
                                Some(format!("Joystick color -> {name}")),
                                true,
                            );
                        }
                    }
                });
            }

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
        }
    }
    fn render_portable_lighting(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>, st: &Value) {
        let kb_bright = st
            .get("keyboard_brightness")
            .and_then(|v| v.as_u64())
            .unwrap_or(2) as u8;
        let aura_mode = st
            .get("aura_mode")
            .and_then(|v| v.as_str())
            .unwrap_or("Static");
        let rear_mode = st
            .get("rear_mode")
            .and_then(|v| v.as_str())
            .unwrap_or("Static");
        let fn_lock = st.get("fn_lock").and_then(|v| v.as_bool()).unwrap_or(false);
        let status_led = st.get("status_led").and_then(|v| v.as_bool()).unwrap_or(true);
        let boot_sound = st.get("boot_sound").and_then(|v| v.as_bool()).unwrap_or(false);
        let kb_det = st
            .get("keyboard_detected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let rear_det = st
            .get("rear_detected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let sync_rx = st
            .pointer("/surface_sync/receiving")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let z13_modes: &[(&str, &str)] = &[
            ("Static", "Static"),
            ("Breathe", "Breathe"),
            ("ColorCycle", "Color Cycle"),
            ("Rainbow", "Rainbow"),
            ("Strobe", "Strobe"),
            ("SurfaceSync", "Surface Sync"),
        ];

        let presets: &[(&str, [u8; 3])] = &[
            ("Crimson", [255, 32, 32]),
            ("Cyan", [56, 189, 248]),
            ("Violet", [139, 92, 246]),
            ("Emerald", [52, 211, 153]),
            ("White", [255, 255, 255]),
        ];

        let render_kb = |ui: &mut Ui, ctx: &mut PanelContext<'_>| {
            ui.horizontal(|ui| {
                ui.heading("Keyboard Lighting");
                ui.space(8.0);
                badge_pill(
                    ui,
                    if kb_det { "CONNECTED" } else { "NOT DETECTED" },
                    if kb_det {
                        Color::hex(0x34D399)
                    } else {
                        Color::gray(0.6)
                    },
                );
                if aura_mode.eq_ignore_ascii_case("SurfaceSync") {
                    ui.space(6.0);
                    badge_pill(
                        ui,
                        if sync_rx { "SYNCED" } else { "LISTENING" },
                        if sync_rx {
                            Color::hex(0x34D399)
                        } else {
                            Color::hex(0x38BDF8)
                        },
                    );
                }
            });
            ui.horizontal_wrap(|ui| {
                ui.caption("Backlight Level:");
                for lvl in 0..=3u8 {
                    let lbl = format!("{lvl}");
                    let btn = if kb_bright == lvl {
                        ui.prominent_button(&lbl)
                    } else {
                        ui.button(&lbl)
                    };
                    if btn.clicked() {
                        ctx.client.call_rpc(
                            "surfaces.set_keyboard_brightness",
                            json!({ "level": lvl }),
                            Some(format!("Keyboard backlight -> {lvl}")),
                            true,
                        );
                    }
                }
            });
            ui.horizontal_wrap(|ui| {
                ui.caption("Effect:");
                for &(m, label) in z13_modes {
                    let btn = if aura_mode.eq_ignore_ascii_case(m) {
                        ui.prominent_button(label)
                    } else {
                        ui.button(label)
                    };
                    if btn.clicked() {
                        ctx.client.call_rpc(
                            "surfaces.set_keyboard_rgb",
                            json!({ "mode": m }),
                            Some(format!("Keyboard mode -> {label}")),
                            true,
                        );
                    }
                }
            });
            ui.horizontal_wrap(|ui| {
                ui.caption("Color 1:");
                for (name, rgb) in presets {
                    if ui.button(*name).clicked() {
                        ctx.client.call_rpc(
                            "surfaces.set_keyboard_rgb",
                            json!({ "color1": rgb }),
                            Some(format!("Keyboard color 1 -> {name}")),
                            true,
                        );
                    }
                }
            });
            ui.horizontal_wrap(|ui| {
                ui.caption("Color 2 & Speed:");
                for (name, rgb) in presets {
                    if ui.button(*name).clicked() {
                        ctx.client.call_rpc(
                            "surfaces.set_keyboard_rgb",
                            json!({ "color2": rgb }),
                            Some(format!("Keyboard color 2 -> {name}")),
                            true,
                        );
                    }
                }
                for spd in ["Slow", "Medium", "Fast"] {
                    if ui.button(spd).clicked() {
                        ctx.client.call_rpc(
                            "surfaces.set_keyboard_rgb",
                            json!({ "speed": spd }),
                            Some(format!("RGB speed -> {spd}")),
                            true,
                        );
                    }
                }
            });
        };

        let render_rear = |ui: &mut Ui, ctx: &mut PanelContext<'_>| {
            ui.horizontal(|ui| {
                ui.heading("Rear Zone & Device Toggles");
                ui.space(8.0);
                badge_pill(
                    ui,
                    if rear_det { "CONNECTED" } else { "NOT DETECTED" },
                    if rear_det {
                        Color::hex(0x34D399)
                    } else {
                        Color::gray(0.6)
                    },
                );
                if rear_mode.eq_ignore_ascii_case("SurfaceSync") {
                    ui.space(6.0);
                    badge_pill(
                        ui,
                        if sync_rx { "SYNCED" } else { "LISTENING" },
                        if sync_rx {
                            Color::hex(0x34D399)
                        } else {
                            Color::hex(0x38BDF8)
                        },
                    );
                }
            });
            ui.horizontal_wrap(|ui| {
                ui.caption("Effect:");
                for &(m, label) in z13_modes {
                    let btn = if rear_mode.eq_ignore_ascii_case(m) {
                        ui.prominent_button(label)
                    } else {
                        ui.button(label)
                    };
                    if btn.clicked() {
                        ctx.client.call_rpc(
                            "surfaces.set_rear_rgb",
                            json!({ "mode": m }),
                            Some(format!("Rear lighting -> {label}")),
                            true,
                        );
                    }
                }
            });
            ui.horizontal_wrap(|ui| {
                ui.caption("Color:");
                for (name, rgb) in presets {
                    if ui.button(*name).clicked() {
                        ctx.client.call_rpc(
                            "surfaces.set_rear_rgb",
                            json!({ "color": rgb }),
                            Some(format!("Rear color -> {name}")),
                            true,
                        );
                    }
                }
            });
            ui.separator();
            ui.horizontal_wrap(|ui| {
                if ui
                    .button(if fn_lock { "Fn-Lock: ON" } else { "Fn-Lock: OFF" })
                    .clicked()
                {
                    ctx.client.call_rpc(
                        "surfaces.set_device_toggles",
                        json!({ "fn_lock": !fn_lock }),
                        Some(format!("Fn-Lock -> {}", !fn_lock)),
                        true,
                    );
                }
                if ui
                    .button(if status_led {
                        "Status LED: ON"
                    } else {
                        "Status LED: OFF"
                    })
                    .clicked()
                {
                    ctx.client.call_rpc(
                        "surfaces.set_device_toggles",
                        json!({ "status_led": !status_led }),
                        Some(format!("Status LED -> {}", !status_led)),
                        true,
                    );
                }
                if ui
                    .button(if boot_sound {
                        "Boot Sound: ON"
                    } else {
                        "Boot Sound: OFF"
                    })
                    .clicked()
                {
                    ctx.client.call_rpc(
                        "surfaces.set_device_toggles",
                        json!({ "boot_sound": !boot_sound }),
                        Some(format!("Boot Sound -> {}", !boot_sound)),
                        true,
                    );
                }
            });
            if let Some(ap) = st.get("aura_power") {
                let mut kb_awake = ap.get("keyboard_awake").and_then(|v| v.as_bool()).unwrap_or(true);
                let mut kb_sleep = ap.get("keyboard_sleep").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut rear_awake = ap.get("rear_awake").and_then(|v| v.as_bool()).unwrap_or(true);
                let mut rear_sleep = ap.get("rear_sleep").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut changed_ap = false;
                ui.horizontal_wrap(|ui| {
                    ui.caption("Aura Power:");
                    changed_ap |= ui.toggle(&mut kb_awake, "KB Awake").changed();
                    changed_ap |= ui.toggle(&mut kb_sleep, "KB Sleep").changed();
                    changed_ap |= ui.toggle(&mut rear_awake, "Rear Awake").changed();
                    changed_ap |= ui.toggle(&mut rear_sleep, "Rear Sleep").changed();
                });
                if changed_ap {
                    let mut next = ap.clone();
                    if let Some(obj) = next.as_object_mut() {
                        obj.insert("keyboard_awake".into(), json!(kb_awake));
                        obj.insert("keyboard_sleep".into(), json!(kb_sleep));
                        obj.insert("rear_awake".into(), json!(rear_awake));
                        obj.insert("rear_sleep".into(), json!(rear_sleep));
                    }
                    ctx.client.call_rpc(
                        "surfaces.set_aura_power",
                        next,
                        Some("Aura power zones updated".into()),
                        true,
                    );
                }
            }
            if ctx.snap.has_capability("side_button") || st.get("side_button_action").is_some() {
                let cur_act = st
                    .get("side_button_action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("toggle_window");
                ui.separator();
                ui.caption("Hardware Action Button:");
                ui.horizontal_wrap(|ui| {
                    for (key, lbl) in [
                        ("toggle_window", "Toggle UI"),
                        ("cycle_performance", "Cycle Mode"),
                        ("toggle_refresh_rate", "Toggle Hz"),
                        ("toggle_builtin_display", "Toggle Panel"),
                        ("toggle_backlight", "Backlight"),
                        ("none", "Off"),
                    ] {
                        let btn = if cur_act.eq_ignore_ascii_case(key) {
                            ui.prominent_button(lbl)
                        } else {
                            ui.button(lbl)
                        };
                        if btn.clicked() {
                            ctx.client.call_rpc(
                                "surfaces.set_side_button",
                                json!({ "action": key }),
                                Some(format!("Action button -> {lbl}")),
                                true,
                            );
                        }
                    }
                });
            }
        };

        const PORTABLE_SPECS: &[TileSpec] = &[
            TileSpec {
                id: "keyboard_rgb",
                default_width_frac: 0.5,
                min_width_pt: 300.0,
            },
            TileSpec {
                id: "rear_rgb",
                default_width_frac: 0.5,
                min_width_pt: 300.0,
            },
        ];
        render_modular_grid(ui, ctx, "surfaces", PORTABLE_SPECS, |ui, ctx, id| match id {
            "keyboard_rgb" => render_kb(ui, ctx),
            "rear_rgb" => render_rear(ui, ctx),
            _ => {}
        });
    }
}

impl GlassPanel for SurfacesPanel {
    fn id(&self) -> &'static str {
        "surfaces"
    }

    fn title(&self) -> &'static str {
        "ASUS Surfaces"
    }

    fn icon(&self) -> Icon {
        Icon::Drop
    }

    fn is_available(&self, snap: &UiSnapshot) -> bool {
        snap.module_enabled("surfaces")
            || snap.has_capability("pixel_matrix")
            || snap.has_capability("aura_rgb")
            || snap.has_capability("keyboard_rgb")
            || snap.has_capability("rear_rgb")
    }

    fn poll_methods(&self, _snap: &UiSnapshot) -> Vec<&'static str> {
        vec!["surfaces.status"]
    }

    fn fast_poll_method(&self, snap: &UiSnapshot) -> Option<&'static str> {
        if snap.module_enabled("surfaces") && snap.has_capability("pixel_matrix") {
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

        if !ctx.snap.has_capability("pixel_matrix")
            && (ctx.snap.has_capability("keyboard_rgb") || ctx.snap.has_capability("rear_rgb"))
        {
            self.render_portable_lighting(ui, ctx, &st);
            return;
        }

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
            self.mat_color_calib = st
                .pointer("/matrix/color_calib_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            self.mat_calib_g = st
                .pointer("/matrix/calib_green_gain")
                .and_then(|v| v.as_f64())
                .map(|v| (v * 100.0) as f32)
                .unwrap_or(62.0)
                .clamp(20.0, 100.0);
            self.mat_calib_b = st
                .pointer("/matrix/calib_blue_gain")
                .and_then(|v| v.as_f64())
                .map(|v| (v * 100.0) as f32)
                .unwrap_or(74.0)
                .clamp(20.0, 100.0);
            self.mat_calib_gamma = st
                .pointer("/matrix/calib_gb_gamma")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(1.55)
                .clamp(1.0, 2.2);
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

        let has_matrix = ctx.snap.has_capability("pixel_matrix");
        let has_aura = ctx.snap.has_capability("aura_rgb");
        let mut specs = Vec::new();
        if has_matrix {
            specs.push(TileSpec {
                id: "matrix",
                default_width_frac: if has_aura { 0.55 } else { 1.0 },
                min_width_pt: 380.0,
            });
        }
        if has_aura {
            specs.push(TileSpec {
                id: "aura",
                default_width_frac: if has_matrix { 0.45 } else { 1.0 },
                min_width_pt: 290.0,
            });
        }
        render_modular_grid(ui, ctx, "surfaces", &specs, |ui, ctx, id| match id {
            "matrix" => self.render_matrix_card(ui, ctx, &st, &mat_modes),
            "aura" => self.render_aura_card(ui, ctx, &st, &aura_modes),
            _ => {}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_pixel_preview_renders_circular_bezel_and_bloom() {
        let optics = OpticsParams::default();
        let leds = vec![[0.0, 0.0, 0.0, 0.85, 1.0]];
        let real = render_real_pixel_frame(120, &leds, 0.0, &optics, true, false);
        let raw = render_real_pixel_frame(120, &leds, 0.0, &optics, false, false);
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

    #[test]
    fn pixel_angle_rotates_cell_geometry() {
        let mut optics = OpticsParams::default();
        optics.dot_diameter_norm = 0.28;
        optics.cell_shape_roundness = 0.12;
        optics.subpixel_spread_norm = 0.0;
        optics.diffuser_strength = 0.0;
        optics.halo_strength = 0.0;
        let leds = vec![[0.0, 0.0, 1.0, 1.0, 1.0]];
        let f0 = render_real_pixel_frame(120, &leds, 0.0, &optics, true, false);
        let f45 = render_real_pixel_frame(120, &leds, 45.0, &optics, true, false);
        // A square rotated 45 deg extends farther along +X axis than axis-aligned 0 deg
        let diff_bytes: usize = f0.iter().zip(f45.iter()).filter(|(a, b)| a != b).count();
        assert!(diff_bytes > 200, "expected clear rotation delta, got {diff_bytes}");
    }

    #[test]
    fn case_mesh_overlay_modulates_output() {
        let optics = OpticsParams::default();
        let leds = vec![[0.0, 0.0, 0.9, 0.95, 1.0]];
        let with_mesh = render_real_pixel_frame(160, &leds, 0.0, &optics, true, true);
        let no_mesh = render_real_pixel_frame(160, &leds, 0.0, &optics, true, false);
        let diff_bytes: usize = with_mesh
            .iter()
            .zip(no_mesh.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(diff_bytes > 400, "expected mesh modulation delta, got {diff_bytes}");
    }

    #[test]
    fn rgb_subpixel_spread_separates_channels() {
        let mut optics = OpticsParams::default();
        optics.dot_diameter_norm = 0.16;
        optics.subpixel_spread_norm = 0.04;
        optics.diffuser_strength = 0.0;
        optics.halo_strength = 0.0;
        optics.color_gain = [1.0, 1.0, 1.0];
        optics.glass_reflection = 0.0;
        let leds = vec![[0.0, 0.0, 1.0, 1.0, 1.0]];
        let frame = render_real_pixel_frame(160, &leds, 0.0, &optics, true, false);
        let mut saw_chroma_split = false;
        for px in frame.chunks_exact(4) {
            if px[3] == 255 && (px[0] as i32 - px[2] as i32).abs() > 40 {
                saw_chroma_split = true;
                break;
            }
        }
        assert!(saw_chroma_split, "expected RGB sub-die chromatic separation on white cell");
    }
}
