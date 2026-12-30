use super::{GlassPanel, PanelContext};
use crate::backdrop::BACKDROPS;
use crate::client::UiSnapshot;
use crate::config::{AccentPreset, FormFactorMode, OsBackdropMode, QualityPreset};
use crate::platform;
use rust_glass::prelude::*;

pub struct GlassSettingsPanel;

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
        let mut changed = false;

        ui.card(|ui| {
            ui.heading("Theme & Form Factor");
            changed |= ui.toggle(&mut ctx.cfg.dark_theme, "Dark Mode").changed();

            let ff_labels: Vec<&str> = FormFactorMode::ALL.iter().map(|m| m.label()).collect();
            let mut ff_idx = FormFactorMode::ALL
                .iter()
                .position(|m| *m == ctx.cfg.layout_mode)
                .unwrap_or(0);
            ui.horizontal(|ui| {
                ui.label("Form Factor");
                ui.space(8.0);
                if ComboBox::new(&mut ff_idx, &ff_labels).width(220.0).show(ui) {
                    ctx.cfg.layout_mode = FormFactorMode::ALL[ff_idx];
                    changed = true;
                }
            });
            ui.caption(&format!(
                "Active layout: {} (control {}px, poll {}ms, low-power GPU: {})",
                ctx.form.badge(),
                ctx.form.control_height,
                ctx.form.poll_interval_ms,
                ctx.form.low_power_gpu
            ));

            let acc_labels: Vec<&str> = AccentPreset::ALL.iter().map(|a| a.label()).collect();
            let mut acc_idx = AccentPreset::ALL
                .iter()
                .position(|a| *a == ctx.cfg.accent_preset)
                .unwrap_or(0);
            ui.horizontal(|ui| {
                ui.label("Accent Color");
                ui.space(8.0);
                if ComboBox::new(&mut acc_idx, &acc_labels).width(220.0).show(ui) {
                    ctx.cfg.accent_preset = AccentPreset::ALL[acc_idx];
                    changed = true;
                }
            });
        });

        ui.card(|ui| {
            ui.heading("Liquid Glass Material");
            ui.label(&format!("Glass Tint: {:.0}%", ctx.cfg.glass_tint * 100.0));
            changed |= ui
                .add(Slider::new(&mut ctx.cfg.glass_tint, 0.0..=1.0).step(0.02).width(360.0))
                .changed();

            ui.label(&format!("Liquidity: {:.0}%", ctx.cfg.glass_liquidity * 100.0));
            changed |= ui
                .add(Slider::new(&mut ctx.cfg.glass_liquidity, 0.0..=1.0).step(0.02).width(360.0))
                .changed();

            ui.label(&format!("Card Opacity: {:.0}%", ctx.cfg.glass_card_opacity * 100.0));
            changed |= ui
                .add(Slider::new(&mut ctx.cfg.glass_card_opacity, 0.15..=1.0).step(0.02).width(360.0))
                .changed();

            ui.label(&format!("Backdrop Opacity: {:.0}%", ctx.cfg.glass_backdrop_opacity * 100.0));
            changed |= ui
                .add(Slider::new(&mut ctx.cfg.glass_backdrop_opacity, 0.0..=1.0).step(0.02).width(360.0))
                .changed();

            ui.label(&format!("Shell Veil Opacity: {:.0}%", ctx.cfg.glass_shell_opacity * 100.0));
            changed |= ui
                .add(Slider::new(&mut ctx.cfg.glass_shell_opacity, 0.0..=0.85).step(0.02).width(360.0))
                .changed();

            changed |= ui.toggle(&mut ctx.cfg.glass_liquid_cards, "Refractive Liquid Cards").changed();
            changed |= ui.toggle(&mut ctx.cfg.reduce_transparency, "Reduce Transparency").changed();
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
                if ComboBox::new(&mut q_idx, &q_labels).width(220.0).show(ui) {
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
                    .width(220.0)
                    .show(ui)
                {
                    ctx.cfg.custom_backdrop_path.clear();
                    changed = true;
                }
            });

            ui.horizontal(|ui| {
                let before = ctx.cfg.custom_backdrop_path.clone();
                ui.add(
                    TextEdit::new(&mut ctx.cfg.custom_backdrop_path)
                        .hint("Optional custom image path…")
                        .width(300.0),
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
                    if ComboBox::new(&mut os_idx, &os_labels).width(220.0).show(ui) {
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

        if changed {
            *ctx.config_dirty = true;
        }
    }
}
