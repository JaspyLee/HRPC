#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! On-demand GPU Liquid Glass UI for HRPC (`0 MB` idle RAM when closed).
//! Talks exclusively to `hrpc-edge` (`127.0.0.1:7472` by default) and adapts
//! dynamically to Desktop, Tablet/Hybrid (Flow Z13), and Handheld (Ally X Bazzite).

mod app;
mod backdrop;
mod client;
mod config;
mod icon;
mod layout;
mod panels;
mod platform;
#[cfg(test)]
mod usability_tests;

use app::HrpcGlassApp;
use clap::Parser;
use client::ClientHandle;
use config::{
    has_handheld_session_env, resolve_effective_form_factor, DensityMode, FormFactorMode,
    UiGlassConfig,
};
use hrpc_proto::DEFAULT_EDGE_PORT;
use platform::PlatformHost;

#[derive(Parser, Debug)]
#[command(name = "hrpc-ui-glass", about = "HRPC On-Demand Liquid Glass UI")]
struct Args {
    #[arg(long, default_value_t = format!("http://127.0.0.1:{DEFAULT_EDGE_PORT}"))]
    url: String,
    #[arg(long, default_value = "local")]
    target: String,
    #[arg(long, alias = "form-factor", default_value = "auto")]
    profile: String,
    #[arg(long)]
    scale: Option<f32>,
    #[arg(long)]
    density: Option<String>,
    #[arg(long)]
    no_tray: bool,
    #[arg(long)]
    tab: Option<String>,
    #[arg(long)]
    fullscreen: bool,
    #[arg(long)]
    windowed: bool,
}

fn main() {
    if !platform::single_instance_or_focus() {
        return;
    }

    let args = Args::parse();
    if !args.no_tray {
        platform::ensure_tray_running();
    }

    let mut cfg = UiGlassConfig::load();
    if !args.profile.eq_ignore_ascii_case("auto") {
        cfg.layout_mode = FormFactorMode::parse(&args.profile);
    }
    if let Some(s) = args.scale {
        cfg.ui_scale = s.clamp(0.75, 1.60);
    }
    if let Some(ref d) = args.density {
        cfg.density_mode = DensityMode::parse(d);
    }
    if args.fullscreen {
        cfg.borderless_fullscreen = true;
    } else if args.windowed {
        cfg.borderless_fullscreen = false;
    }

    let initial_form = resolve_effective_form_factor(
        cfg.layout_mode,
        hrpc_hal::os_name(),
        &[],
        1280.0,
        has_handheld_session_env(),
    );

    let platform = PlatformHost::new();
    let client = ClientHandle::spawn(args.url, args.target, initial_form.poll_interval_ms);

    let (rgba, w, h) = icon::window_icon_rgba();
    let options = rust_glass::Options {
        title: "HRPC Liquid Glass".to_string(),
        size: initial_form.default_window_size,
        min_size: (680.0, 520.0),
        vsync: true,
        low_power: initial_form.low_power_gpu,
        visible: true,
        decorations: false,
        transparent: true,
        icon: Some(rust_glass::WindowIcon {
            width: w,
            height: h,
            rgba,
        }),
        title_bar_follows_theme: false,
        ..Default::default()
    };

    let app = HrpcGlassApp::new(client.clone(), platform.clone(), cfg, args.tab);
    let _ = rust_glass::run(options, app);
    client.shutdown();
    platform.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::headless::Headless;

    #[test]
    fn headless_render_smoke_test() {
        let Ok(mut h) = Headless::new(840, 580, 1.0) else {
            // Gracefully skip if no GPU adapter is present on a headless runner.
            return;
        };
        let cfg = UiGlassConfig::default();
        let platform = PlatformHost::new();
        let client = ClientHandle::spawn("http://127.0.0.1:0".into(), "local".into(), 5000);
        let mut app = HrpcGlassApp::new(client.clone(), platform.clone(), cfg, None);
        h.step(&mut app, 1.0 / 60.0, &[]);
        h.step(&mut app, 1.0 / 60.0, &[]);
        let px = h.pixels();
        assert_eq!(px.len(), 840 * 580 * 4);
        client.shutdown();
        platform.shutdown();
    }

    #[test]
    fn icon_atlas_clean_after_scale_change() {
        use rust_glass::prelude::*;
        struct IconTestApp;
        impl App for IconTestApp {
            fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
                ctx.clear_color = Color::TRANSPARENT;
                region(ctx, "icons", ctx.screen, |ui| {
                    let mut p = ui.painter();
                    p.icon(vec2(60.0, 60.0), 24.0, Icon::Sliders, Color::WHITE);
                    p.icon(vec2(120.0, 60.0), 24.0, Icon::Palette, Color::WHITE);
                });
            }
        }
        let Ok(mut h) = Headless::new(200, 120, 2.0) else {
            return;
        };
        let mut app = IconTestApp;
        h.step(&mut app, 1.0 / 60.0, &[]);
        h.ctx.pixels_per_point = 2.24;
        h.step(&mut app, 1.0 / 60.0, &[]);
        let px = h.pixels();
        assert_eq!(px.len(), 200 * 120 * 4);
        // Margin pixel outside any icon must remain completely transparent (zero atlas bleed).
        let corner_alpha = px[(2 * 200 + 2) * 4 + 3];
        assert_eq!(corner_alpha, 0);
    }

    #[test]
    fn procedural_wave_wallpapers_compile_and_animate_all_presets() {
        use rust_glass::prelude::*;
        struct WaveTestApp {
            preset: u32,
            phase: f32,
        }
        impl App for WaveTestApp {
            fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
                ctx.clear_color = Color::TRANSPARENT;
                let screen = ctx.screen;
                let mut p = ctx.background();
                p.procedural_wave_bg(screen, self.preset, self.phase, 1.0, 1.0, 1.0);
            }
        }
        let Ok(mut h) = Headless::new(256, 160, 1.0) else {
            return;
        };
        for preset in 0..(backdrop::BACKDROPS.len() as u32) {
            let mut app0 = WaveTestApp { preset, phase: 0.0 };
            h.step(&mut app0, 1.0 / 60.0, &[]);
            let px0 = h.pixels().to_vec();
            assert_eq!(px0.len(), 256 * 160 * 4);
            assert!(
                px0.iter().any(|&b| b > 0),
                "preset {preset} rendered blank at phase 0.0"
            );

            let mut app1 = WaveTestApp { preset, phase: 3.0 };
            h.step(&mut app1, 1.0 / 60.0, &[]);
            let px1 = h.pixels().to_vec();
            assert_ne!(
                px0, px1,
                "preset {preset} produced identical pixels at phase 0.0 and 3.0"
            );
        }
    }
}
