use super::{badge_pill, GlassPanel, PanelContext};
use crate::backdrop::BACKDROPS;
use crate::client::UiSnapshot;
use crate::config::{
    AccentPreset, DensityMode, DisplayOverride, FormFactorMode, OsBackdropMode, QualityPreset,
};
use crate::platform;
use rust_glass::prelude::*;

pub struct GlassSettingsPanel;

impl GlassSettingsPanel {
    fn render_display_and_theme(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) -> bool {
        let mut changed = false;

        ui.card(|ui| {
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

            let mut scale_val = if ctx.cfg.ui_scale <= 0.01 {
                ctx.display.ui_scale
            } else {
                ctx.cfg.ui_scale
            };
            let sw = ctx.display.slider_width(ui.available_width());
            ui.label(&format!(
                "UI Scale: {:.0}%{}",
                scale_val * 100.0,
                if ctx.cfg.ui_scale <= 0.01 { " (Auto)" } else { "" }
            ));
            if ui
                .add(Slider::new(&mut scale_val, 0.75..=1.60).step(0.05).width(sw))
                .changed()
            {
                ctx.cfg.ui_scale = scale_val;
                changed = true;
            }

            let den_labels: Vec<&str> = DensityMode::ALL.iter().map(|d| d.label()).collect();
            let mut den_idx = DensityMode::ALL
                .iter()
                .position(|d| *d == ctx.cfg.density_mode)
                .unwrap_or(0);
            ui.horizontal(|ui| {
                ui.label("Pane Density");
                ui.space(6.0);
                if ComboBox::new(&mut den_idx, &den_labels).width(220.0).show(ui) {
                    ctx.cfg.density_mode = DensityMode::ALL[den_idx];
                    changed = true;
                }
            });

            let has_override = ctx.cfg.display_overrides.contains_key(&ctx.display.display_key);
            ui.horizontal(|ui| {
                if ui.button("Auto Scale").clicked() {
                    ctx.cfg.ui_scale = 0.0;
                    changed = true;
                }
                if ui.prominent_button("Save for This Display").clicked() {
                    ctx.cfg.display_overrides.insert(
                        ctx.display.display_key.clone(),
                        DisplayOverride {
                            ui_scale: ctx.display.ui_scale,
                            density: ctx.cfg.density_mode,
                        },
                    );
                    changed = true;
                }
                if has_override && ui.button("Clear Override").clicked() {
                    ctx.cfg.display_overrides.remove(&ctx.display.display_key);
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
            ui.horizontal(|ui| {
                ui.label("Form Factor");
                ui.space(8.0);
                if ComboBox::new(&mut ff_idx, &ff_labels).width(210.0).show(ui) {
                    ctx.cfg.layout_mode = FormFactorMode::ALL[ff_idx];
                    changed = true;
                }
            });

            let acc_labels: Vec<&str> = AccentPreset::ALL.iter().map(|a| a.label()).collect();
            let mut acc_idx = AccentPreset::ALL
                .iter()
                .position(|a| *a == ctx.cfg.accent_preset)
                .unwrap_or(0);
            ui.horizontal(|ui| {
                ui.label("Accent Color");
                ui.space(8.0);
                if ComboBox::new(&mut acc_idx, &acc_labels).width(210.0).show(ui) {
                    ctx.cfg.accent_preset = AccentPreset::ALL[acc_idx];
                    changed = true;
                }
            });
        });

        changed
    }

    fn render_material_and_backdrop(&self, ui: &mut Ui, ctx: &mut PanelContext<'_>) -> bool {
        let mut changed = false;

        ui.card(|ui| {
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
            ui.horizontal(|ui| {
                ui.label("GPU Quality");
                ui.space(8.0);
                if ComboBox::new(&mut q_idx, &q_labels).width(210.0).show(ui) {
                    ctx.cfg.glass_quality = QualityPreset::ALL[q_idx];
                    changed = true;
                }
            });
        });

        ui.card(|ui| {
            ui.heading("Backdrop & Compositor");
            let bg_names: Vec<&str> = BACKDROPS.iter().map(|b| b.name).collect();
            ui.horizontal(|ui| {
                ui.label("Procedural Wallpaper");
                ui.space(8.0);
                if ComboBox::new(&mut ctx.cfg.backdrop_idx, &bg_names)
                    .width(210.0)
                    .show(ui)
                {
                    ctx.cfg.custom_backdrop_path.clear();
                    changed = true;
                }
            });

            let tw = ctx.display.input_width(ui.available_width(), 0.55);
            ui.horizontal(|ui| {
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
                ui.horizontal(|ui| {
                    ui.label("OS Compositor");
                    ui.space(8.0);
                    if ComboBox::new(&mut os_idx, &os_labels).width(210.0).show(ui) {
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
        });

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
        let cols = ctx.display.columns(ctx.form.kind, ui.available_width(), 440.0, 2);
        let mut changed = false;
        if cols >= 2 {
            ui.grid(2, 10.0, |ui, col| {
                if col == 0 {
                    changed |= self.render_display_and_theme(ui, ctx);
                } else {
                    changed |= self.render_material_and_backdrop(ui, ctx);
                }
            });
        } else {
            changed |= self.render_display_and_theme(ui, ctx);
            changed |= self.render_material_and_backdrop(ui, ctx);
        }

        if changed {
            *ctx.config_dirty = true;
        }
    }
}
