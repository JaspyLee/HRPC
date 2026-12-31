use super::{badge_pill, GlassPanel, PanelContext};
use crate::backdrop::BACKDROPS;
use crate::client::UiSnapshot;
use crate::config::{
    AccentPreset, DensityMode, DisplayOverride, FormFactorMode, FullscreenBackdropMode,
    OsBackdropMode, QualityPreset, WallpaperDetailPreset, WallpaperFpsPreset, WallpaperMotionMode,
};
use crate::layout::{render_modular_grid, TileSpec};
use crate::platform;
use rust_glass::prelude::*;

pub struct GlassSettingsPanel;

impl GlassSettingsPanel {
    fn render_display_and_theme(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) -> bool {
        let mut changed = false;

        ui.horizontal(|ui| {
            ui.heading("Display Scale & Density");
            ui.space(8.0);
            badge_pill(
                ui,
                &format!(
                    "{:.0}% • {}",
                    ctx.display.ui_scale * 100.0,
                    ctx.display.density.label()
                ),
                ui.ctx.theme.accent,
            );
        });
        ui.caption(&format!(
            "Display: {}  •  OS DPI: {:.0}%  •  Effective: {:.0}%  •  Body {:.1}pt  •  Layout: {}",
            ctx.display.display_key,
            ctx.display.os_scale * 100.0,
            ctx.display.effective_ppp * 100.0,
            ctx.display.body_size,
            ctx.form.badge(),
        ));

        let req_scale = ctx
            .cfg
            .display_overrides
            .get(&ctx.display.display_key)
            .map(|o| o.ui_scale)
            .unwrap_or(ctx.cfg.ui_scale);
        let mut scale_val = ctx.display.ui_scale;
        let sw = ctx.display.slider_width(ui.available_width());
        ui.label(&format!(
            "UI Scale: {:.0}%{}",
            scale_val * 100.0,
            if req_scale <= 0.01 { " (Auto)" } else { "" }
        ));
        if ui
            .add(Slider::new(&mut scale_val, 0.75..=1.60).step(0.05).width(sw))
            .changed()
        {
            ctx.cfg.set_user_ui_scale(&ctx.display.display_key, scale_val);
            changed = true;
        }

        let den_labels: Vec<&str> = DensityMode::ALL.iter().map(|d| d.label()).collect();
        let req_density = ctx
            .cfg
            .display_overrides
            .get(&ctx.display.display_key)
            .map(|o| o.density)
            .unwrap_or(ctx.cfg.density_mode);
        let mut den_idx = DensityMode::ALL
            .iter()
            .position(|d| *d == req_density)
            .unwrap_or(0);
        ui.horizontal_wrap(|ui| {
            ui.label("Pane Density");
            ui.space(6.0);
            let cb_w = ui.available_width().min(220.0).max(120.0);
            if ComboBox::new(&mut den_idx, &den_labels).width(cb_w).show(ui) {
                ctx.cfg
                    .set_user_density_mode(&ctx.display.display_key, DensityMode::ALL[den_idx]);
                changed = true;
            }
        });

        let has_override = ctx.cfg.display_overrides.contains_key(&ctx.display.display_key);
        let has_saved_bounds =
            ctx.cfg.window_bounds.is_some() || !ctx.cfg.window_bounds_by_display.is_empty();
        ui.horizontal_wrap(|ui| {
            if ui.button("Auto Scale").clicked() {
                ctx.cfg.set_user_ui_scale(&ctx.display.display_key, 0.0);
                changed = true;
            }
            if ui.prominent_button("Save for This Display").clicked() {
                ctx.cfg.display_overrides.insert(
                    ctx.display.display_key.clone(),
                    DisplayOverride {
                        ui_scale: ctx.display.ui_scale,
                        density: req_density,
                    },
                );
                changed = true;
            }
            if has_override && ui.button("Clear Override").clicked() {
                ctx.cfg.display_overrides.remove(&ctx.display.display_key);
                changed = true;
            }
            if !ctx.cfg.panel_layouts.is_empty() && ui.button("Reset Pane Layouts").clicked() {
                ctx.cfg.panel_layouts.clear();
                changed = true;
            }
            if has_saved_bounds && ui.button("Reset Window Position").clicked() {
                ctx.cfg.window_bounds = None;
                ctx.cfg.window_bounds_by_display.clear();
                changed = true;
            }
        });

        ui.separator();
        changed |= ui.toggle(&mut ctx.cfg.dark_theme, "Dark Mode").changed();
        changed |= ui
            .toggle(&mut ctx.cfg.increase_contrast, "High Contrast Edges")
            .changed();

        let ff_labels: Vec<&str> = FormFactorMode::ALL.iter().map(|m| m.label()).collect();
        let mut ff_idx = FormFactorMode::ALL
            .iter()
            .position(|m| *m == ctx.cfg.layout_mode)
            .unwrap_or(0);
        ui.horizontal_wrap(|ui| {
            ui.label("Form Factor");
            ui.space(8.0);
            let cb_w = ui.available_width().min(210.0).max(120.0);
            if ComboBox::new(&mut ff_idx, &ff_labels).width(cb_w).show(ui) {
                ctx.cfg.layout_mode = FormFactorMode::ALL[ff_idx];
                changed = true;
            }
        });

        let acc_labels: Vec<&str> = AccentPreset::ALL.iter().map(|a| a.label()).collect();
        let mut acc_idx = AccentPreset::ALL
            .iter()
            .position(|a| *a == ctx.cfg.accent_preset)
            .unwrap_or(0);
        ui.horizontal_wrap(|ui| {
            ui.label("Accent Color");
            ui.space(8.0);
            let cb_w = ui.available_width().min(210.0).max(120.0);
            if ComboBox::new(&mut acc_idx, &acc_labels).width(cb_w).show(ui) {
                ctx.cfg.accent_preset = AccentPreset::ALL[acc_idx];
                changed = true;
            }
        });

        changed
    }

    fn render_material(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) -> bool {
        let mut changed = false;

        ui.heading("Liquid Glass Material");
        let sw = ctx.display.slider_width(ui.available_width());
        ui.label(&format!("Glass Tint: {:.0}%", ctx.cfg.glass_tint * 100.0));
        changed |= ui
            .add(Slider::new(&mut ctx.cfg.glass_tint, 0.0..=1.0).step(0.02).width(sw))
            .changed();

        ui.label(&format!("Liquidity: {:.0}%", ctx.cfg.glass_liquidity * 100.0));
        changed |= ui
            .add(Slider::new(&mut ctx.cfg.glass_liquidity, 0.0..=1.0).step(0.02).width(sw))
            .changed();

        ui.label(&format!("Card Opacity: {:.0}%", ctx.cfg.glass_card_opacity * 100.0));
        changed |= ui
            .add(Slider::new(&mut ctx.cfg.glass_card_opacity, 0.15..=1.0).step(0.02).width(sw))
            .changed();

        ui.label(&format!("Backdrop Opacity: {:.0}%", ctx.cfg.glass_backdrop_opacity * 100.0));
        changed |= ui
            .add(Slider::new(&mut ctx.cfg.glass_backdrop_opacity, 0.0..=1.0).step(0.02).width(sw))
            .changed();

        ui.label(&format!("Shell Veil Opacity: {:.0}%", ctx.cfg.glass_shell_opacity * 100.0));
        changed |= ui
            .add(Slider::new(&mut ctx.cfg.glass_shell_opacity, 0.0..=0.85).step(0.02).width(sw))
            .changed();

        changed |= ui
            .toggle(&mut ctx.cfg.glass_liquid_cards, "Refractive Liquid Cards")
            .changed();
        changed |= ui
            .toggle(&mut ctx.cfg.reduce_transparency, "Reduce Transparency")
            .changed();
        changed |= ui.toggle(&mut ctx.cfg.reduce_motion, "Reduce Motion").changed();
        changed |= ui.toggle(&mut ctx.cfg.always_on_top, "Always on Top").changed();

        let q_labels: Vec<&str> = QualityPreset::ALL.iter().map(|q| q.label()).collect();
        let mut q_idx = QualityPreset::ALL
            .iter()
            .position(|q| *q == ctx.cfg.glass_quality)
            .unwrap_or(0);
        ui.horizontal_wrap(|ui| {
            ui.label("GPU Quality");
            ui.space(8.0);
            let cb_w = ui.available_width().min(210.0).max(120.0);
            if ComboBox::new(&mut q_idx, &q_labels).width(cb_w).show(ui) {
                ctx.cfg.glass_quality = QualityPreset::ALL[q_idx];
                changed = true;
            }
        });

        changed
    }

    fn render_backdrop(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) -> bool {
        let mut changed = false;

        ui.heading("Backdrop & Compositor");
        changed |= ui
            .toggle(&mut ctx.cfg.borderless_fullscreen, "Borderless Fullscreen (F11)")
            .changed();
        if ctx.platform_caps.supports_taskbar_hide {
            changed |= ui
                .toggle(&mut ctx.cfg.fullscreen_hide_taskbar, "Hide Taskbar in Fullscreen")
                .changed();
        }
        let fs_bg_labels: Vec<&str> = FullscreenBackdropMode::ALL
            .iter()
            .map(|m| m.label())
            .collect();
        let mut fs_bg_idx = FullscreenBackdropMode::ALL
            .iter()
            .position(|m| *m == ctx.cfg.fullscreen_backdrop)
            .unwrap_or(0);
        ui.horizontal_wrap(|ui| {
            ui.label("Fullscreen Background");
            ui.space(8.0);
            let cb_w = ui.available_width().min(240.0).max(120.0);
            if ComboBox::new(&mut fs_bg_idx, &fs_bg_labels)
                .width(cb_w)
                .show(ui)
            {
                ctx.cfg.fullscreen_backdrop = FullscreenBackdropMode::ALL[fs_bg_idx];
                changed = true;
            }
        });
        match ctx.cfg.fullscreen_backdrop {
            FullscreenBackdropMode::SystemWallpaper
                if !ctx.platform_caps.supports_desktop_wallpaper =>
            {
                ui.caption("No compatible OS wallpaper detected; using Liquid Glass backdrop.");
            }
            FullscreenBackdropMode::LiveDesktop if !ctx.platform_caps.supports_desktop_lens => {
                ui.caption("Live desktop capture unavailable on this compositor; using Liquid Glass backdrop.");
            }
            _ => {}
        }
        if ctx.cfg.borderless_fullscreen && ctx.cfg.reduce_transparency {
            ui.caption("Tip: Turn off Reduce Transparency for clear glass refraction over the desktop.");
        }
        ui.separator();

        let bg_names: Vec<&str> = BACKDROPS.iter().map(|b| b.name).collect();
        ui.horizontal_wrap(|ui| {
            ui.label("Procedural Wallpaper");
            ui.space(8.0);
            let cb_w = ui.available_width().min(210.0).max(120.0);
            if ComboBox::new(&mut ctx.cfg.backdrop_idx, &bg_names)
                .width(cb_w)
                .show(ui)
            {
                ctx.cfg.custom_backdrop_path.clear();
                changed = true;
            }
        });

        let active_preset = &BACKDROPS[ctx.cfg.backdrop_idx.min(BACKDROPS.len().saturating_sub(1))];
        let motion_col = if ctx.wallpaper_motion_state.animate_now {
            Color::hex(0x34D399)
        } else if ctx.wallpaper_motion_state.enabled {
            Color::hex(0xFBBF24)
        } else {
            Color::gray(0.6)
        };
        let motion_badge = if ctx.wallpaper_motion_state.animate_now {
            format!(
                "{} @ {:.0} FPS",
                ctx.wallpaper_motion_state.status_label, ctx.wallpaper_motion_state.target_fps
            )
        } else {
            ctx.wallpaper_motion_state.status_label.to_string()
        };
        ui.horizontal_wrap(|ui| {
            badge_pill(ui, active_preset.motion_name, ui.ctx.theme.accent);
            ui.space(6.0);
            badge_pill(ui, &motion_badge, motion_col);
        });
        let gpu_label = if ctx.gpu_name.trim().is_empty() {
            "Unknown GPU"
        } else {
            ctx.gpu_name.as_str()
        };
        ui.caption(&format!(
            "{}  •  GPU: {gpu_label}",
            active_preset.motion_desc
        ));

        let m_labels: Vec<&str> = WallpaperMotionMode::ALL.iter().map(|m| m.label()).collect();
        let mut m_idx = WallpaperMotionMode::ALL
            .iter()
            .position(|m| *m == ctx.cfg.wallpaper_motion)
            .unwrap_or(0);
        ui.horizontal_wrap(|ui| {
            ui.label("Wallpaper Motion");
            ui.space(8.0);
            let cb_w = ui.available_width().min(210.0).max(120.0);
            if ComboBox::new(&mut m_idx, &m_labels).width(cb_w).show(ui) {
                ctx.cfg.wallpaper_motion = WallpaperMotionMode::ALL[m_idx];
                changed = true;
            }
        });

        let fps_labels: Vec<&str> = WallpaperFpsPreset::ALL.iter().map(|f| f.label()).collect();
        let mut fps_idx = WallpaperFpsPreset::ALL
            .iter()
            .position(|f| *f == ctx.cfg.wallpaper_fps)
            .unwrap_or(1);
        ui.horizontal_wrap(|ui| {
            ui.label("Motion Frame Rate");
            ui.space(8.0);
            let cb_w = ui.available_width().min(210.0).max(120.0);
            if ComboBox::new(&mut fps_idx, &fps_labels).width(cb_w).show(ui) {
                ctx.cfg.wallpaper_fps = WallpaperFpsPreset::ALL[fps_idx];
                changed = true;
            }
        });

        let det_labels: Vec<&str> = WallpaperDetailPreset::ALL.iter().map(|d| d.label()).collect();
        let mut det_idx = WallpaperDetailPreset::ALL
            .iter()
            .position(|d| *d == ctx.cfg.wallpaper_detail)
            .unwrap_or(0);
        ui.horizontal_wrap(|ui| {
            ui.label("Motion Detail");
            ui.space(8.0);
            let cb_w = ui.available_width().min(210.0).max(120.0);
            if ComboBox::new(&mut det_idx, &det_labels).width(cb_w).show(ui) {
                ctx.cfg.wallpaper_detail = WallpaperDetailPreset::ALL[det_idx];
                changed = true;
            }
        });

        let sw = ctx.display.slider_width(ui.available_width());
        ui.label(&format!("Wave Speed: {:.2}×", ctx.cfg.wallpaper_speed));
        changed |= ui
            .add(
                Slider::new(&mut ctx.cfg.wallpaper_speed, 0.25..=2.0)
                    .step(0.05)
                    .width(sw),
            )
            .changed();
        ui.label(&format!(
            "Wave Intensity: {:.0}%",
            ctx.cfg.wallpaper_intensity * 100.0
        ));
        changed |= ui
            .add(
                Slider::new(&mut ctx.cfg.wallpaper_intensity, 0.30..=1.50)
                    .step(0.05)
                    .width(sw),
            )
            .changed();
        changed |= ui
            .toggle(
                &mut ctx.cfg.wallpaper_pause_unfocused,
                "Pause Motion When Unfocused",
            )
            .changed();
        changed |= ui
            .toggle(
                &mut ctx.cfg.wallpaper_pause_on_battery,
                "Pause Motion on Battery",
            )
            .changed();

        let tw = ctx.display.input_width(ui.available_width(), 0.55);
        ui.horizontal_wrap(|ui| {
            let before = ctx.cfg.custom_backdrop_path.clone();
            ui.add(
                TextEdit::new(&mut ctx.cfg.custom_backdrop_path)
                    .hint("Optional custom image path…")
                    .width(tw),
            );
            if before != ctx.cfg.custom_backdrop_path {
                changed = true;
            }
            if ctx.platform_caps.supports_native_file_picker
                && ui.button("Browse…").clicked()
                && let Some(path) = platform::pick_image_file()
            {
                ctx.cfg.custom_backdrop_path = path;
                changed = true;
            }
            if !ctx.cfg.custom_backdrop_path.is_empty() && ui.button("Clear").clicked() {
                ctx.cfg.custom_backdrop_path.clear();
                changed = true;
            }
        });

        if ctx.platform_caps.supports_os_backdrop {
            let os_labels: Vec<&str> = OsBackdropMode::ALL.iter().map(|m| m.label()).collect();
            let mut os_idx = OsBackdropMode::ALL
                .iter()
                .position(|m| *m == ctx.cfg.glass_os_backdrop)
                .unwrap_or(0);
            ui.horizontal_wrap(|ui| {
                ui.label("OS Compositor");
                ui.space(8.0);
                let cb_w = ui.available_width().min(210.0).max(120.0);
                if ComboBox::new(&mut os_idx, &os_labels).width(cb_w).show(ui) {
                    ctx.cfg.glass_os_backdrop = OsBackdropMode::ALL[os_idx];
                    changed = true;
                }
            });
        }

        if ctx.platform_caps.supports_desktop_lens {
            changed |= ui
                .toggle(&mut ctx.cfg.glass_desktop_lens, "Live Desktop Refraction Lens")
                .changed();
        }

        changed
    }
}

impl GlassPanel for GlassSettingsPanel {
    fn id(&self) -> &'static str {
        "glass"
    }

    fn title(&self) -> &'static str {
        "Glass"
    }

    fn icon(&self) -> Icon {
        Icon::Palette
    }

    fn is_available(&self, _snap: &UiSnapshot) -> bool {
        true
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        const SPECS: &[TileSpec] = &[
            TileSpec {
                id: "display_theme",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
            TileSpec {
                id: "material",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
            TileSpec {
                id: "backdrop",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            },
        ];
        let mut changed = false;
        render_modular_grid(ui, ctx, "glass", SPECS, |ui, ctx, id| match id {
            "display_theme" => changed |= self.render_display_and_theme(ui, ctx),
            "material" => changed |= self.render_material(ui, ctx),
            "backdrop" => changed |= self.render_backdrop(ui, ctx),
            _ => {}
        });

        if changed {
            *ctx.config_dirty = true;
        }
    }
}
