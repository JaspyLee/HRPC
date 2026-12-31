use crate::backdrop::{
    cover_uv, load_custom_backdrop_image, load_desktop_wallpaper_image, BACKDROPS,
};
use crate::client::{ClientHandle, UiSnapshot};
use crate::config::{
    has_handheld_session_env, resolve_display_metrics, resolve_effective_form_factor,
    resolve_wallpaper_motion, DensityMode, DisplayMetrics, EffectiveFormFactor, FormFactor,
    FullscreenBackdropMode, OsBackdropMode, UiGlassConfig, WallpaperMotionState, WindowBounds,
};
use crate::panels::{badge_pill, PanelContext, PanelRegistry};
use crate::platform::PlatformHost;
use rust_glass::context::{Cursor, HostCommand};
use rust_glass::input::Key;
use rust_glass::prelude::*;
use rust_glass::winit::window::{ResizeDirection, Window};
use std::sync::Arc;
use std::time::Instant;

pub struct HrpcGlassApp {
    client: ClientHandle,
    platform: Arc<PlatformHost>,
    cfg: UiGlassConfig,
    registry: PanelRegistry,
    tab_idx: usize,
    initial_tab: Option<String>,
    backdrop_img: Option<ImageId>,
    backdrop_idx: usize,
    custom_backdrop_img: Option<ImageId>,
    custom_backdrop_path: String,
    custom_backdrop_err: String,
    desktop_lens_img: Option<ImageId>,
    desktop_lens_cap_rect: Option<(i32, i32, i32, i32)>,
    desktop_wallpaper_img: Option<(ImageId, u32, u32)>,
    desktop_wallpaper_path: String,
    last_client_rect: Option<(i32, i32, i32, i32)>,
    last_capture_excluded: Option<bool>,
    last_os_backdrop: Option<(OsBackdropMode, bool)>,
    last_topmost: Option<bool>,
    last_borderless_fullscreen: Option<bool>,
    last_taskbar_hidden: Option<bool>,
    initial_applied_bounds: Option<WindowBounds>,
    last_window_bounds: Option<WindowBounds>,
    last_display_key: Option<String>,
    config_dirty_since: Option<Instant>,
    gamescope_env: bool,
    wallpaper_phase: f64,
    last_wave_step_at: Option<Instant>,
    last_battery_check: Option<Instant>,
    cached_on_battery: bool,
    slow_gpu_streak: u8,
    gpu_throttled: bool,
}

impl HrpcGlassApp {
    pub fn new(
        client: ClientHandle,
        platform: Arc<PlatformHost>,
        cfg: UiGlassConfig,
        initial_tab: Option<String>,
    ) -> Self {
        let initial_bounds = cfg.window_bounds;
        Self {
            client,
            platform,
            cfg,
            registry: PanelRegistry::default_panels(),
            tab_idx: 0,
            initial_tab,
            backdrop_img: None,
            backdrop_idx: usize::MAX,
            custom_backdrop_img: None,
            custom_backdrop_path: String::new(),
            custom_backdrop_err: String::new(),
            desktop_lens_img: None,
            desktop_lens_cap_rect: None,
            desktop_wallpaper_img: None,
            desktop_wallpaper_path: String::new(),
            last_client_rect: None,
            last_capture_excluded: None,
            last_os_backdrop: None,
            last_topmost: None,
            last_borderless_fullscreen: Some(false),
            last_taskbar_hidden: None,
            initial_applied_bounds: None,
            last_window_bounds: initial_bounds,
            last_display_key: None,
            config_dirty_since: None,
            gamescope_env: has_handheld_session_env(),
            wallpaper_phase: 0.0,
            last_wave_step_at: None,
            last_battery_check: None,
            cached_on_battery: false,
            slow_gpu_streak: 0,
            gpu_throttled: false,
        }
    }

    fn capture_window_bounds(&self, ctx: &Context) -> Option<WindowBounds> {
        if self.cfg.borderless_fullscreen
            || self.platform.is_window_minimized()
            || ctx.window_minimized
        {
            return None;
        }
        if let Some(b) = self.platform.current_window_bounds() {
            return Some(b);
        }
        let (w, h) = ctx.window_inner_size;
        if w >= 320 && h >= 240 {
            if let Some((x, y)) = ctx.window_outer_position {
                return Some(WindowBounds::new(x, y, w, h));
            }
            return Some(WindowBounds::size_only(w, h));
        }
        None
    }

    fn sync_backdrop(&mut self, ctx: &mut Context) {
        let idx = self
            .cfg
            .backdrop_idx
            .min(BACKDROPS.len().saturating_sub(1));
        if self.backdrop_idx != idx || self.backdrop_img.is_none() {
            if let Some(old) = self.backdrop_img.take() {
                ctx.remove_image(old);
            }
            let rgba = BACKDROPS[idx].render(720, 480);
            self.backdrop_img = Some(ctx.add_image(720, 480, rgba));
            self.backdrop_idx = idx;
        }

        if self.custom_backdrop_path != self.cfg.custom_backdrop_path {
            self.custom_backdrop_path = self.cfg.custom_backdrop_path.clone();
            if let Some(old) = self.custom_backdrop_img.take() {
                ctx.remove_image(old);
            }
            self.custom_backdrop_err.clear();
            if !self.custom_backdrop_path.trim().is_empty() {
                match load_custom_backdrop_image(&self.custom_backdrop_path) {
                    Ok((w, h, rgba)) => {
                        self.custom_backdrop_img = Some(ctx.add_image(w, h, rgba));
                    }
                    Err(e) => {
                        self.custom_backdrop_err = e;
                    }
                }
            }
        }

        if self.cfg.borderless_fullscreen
            && self.cfg.fullscreen_backdrop == FullscreenBackdropMode::SystemWallpaper
            && self.platform.capabilities().supports_desktop_wallpaper
        {
            let next_path = self.platform.desktop_wallpaper_path().unwrap_or_default();
            if self.desktop_wallpaper_img.is_none() || self.desktop_wallpaper_path != next_path {
                if let Some((old, _, _)) = self.desktop_wallpaper_img.take() {
                    ctx.remove_image(old);
                }
                self.desktop_wallpaper_path = next_path.clone();
                if !next_path.is_empty()
                    && let Ok((w, h, rgba)) = load_desktop_wallpaper_image(&next_path)
                {
                    self.desktop_wallpaper_img = Some((ctx.add_image(w, h, rgba), w, h));
                }
            }
        }
    }

    fn sync_theme(&mut self, ctx: &mut Context, display: &DisplayMetrics) {
        ctx.ui_scale = display.ui_scale;
        ctx.theme.dark = self.cfg.dark_theme;
        ctx.theme.accent = self.cfg.accent_preset.color();
        ctx.theme.glass_tint = self.cfg.glass_tint;
        ctx.theme.liquid_cards = self.cfg.glass_liquid_cards;
        ctx.theme.apply_liquidity(self.cfg.glass_liquidity);
        ctx.theme.reduce_transparency = self.cfg.reduce_transparency;
        ctx.theme.reduce_motion = self.cfg.reduce_motion;
        ctx.theme.increase_contrast = self.cfg.increase_contrast;
        ctx.theme.control_height = display.control_height;
        ctx.theme.touch_target = display.touch_target;
        ctx.theme.spacing = display.spacing;
        ctx.theme.body_size = display.body_size;
        ctx.theme.caption_size = display.caption_size;
        ctx.theme.title_size = display.title_size;
        ctx.theme.card_opacity = self.cfg.glass_card_opacity;
        ctx.quality = self.cfg.glass_quality.to_glass();
        ctx.clear_color = Color::TRANSPARENT;

        self.sync_backdrop(ctx);

        let caps = self.platform.capabilities();
        if self.last_borderless_fullscreen != Some(self.cfg.borderless_fullscreen) {
            self.last_borderless_fullscreen = Some(self.cfg.borderless_fullscreen);
            if caps.supports_native_borderless_fullscreen {
                self.platform
                    .set_borderless_fullscreen(self.cfg.borderless_fullscreen, self.cfg.always_on_top);
            } else {
                ctx.set_borderless_fullscreen(self.cfg.borderless_fullscreen);
            }
        }

        let want_hide_taskbar = caps.supports_taskbar_hide
            && self.cfg.borderless_fullscreen
            && self.cfg.fullscreen_hide_taskbar
            && !self.platform.is_window_minimized();
        if self.last_taskbar_hidden != Some(want_hide_taskbar) {
            self.last_taskbar_hidden = Some(want_hide_taskbar);
            self.platform.set_taskbar_hidden(want_hide_taskbar);
        }

        let fs_live = self.cfg.borderless_fullscreen
            && self.cfg.fullscreen_backdrop == FullscreenBackdropMode::LiveDesktop;
        let fs_wallpaper = self.cfg.borderless_fullscreen
            && self.cfg.fullscreen_backdrop == FullscreenBackdropMode::SystemWallpaper
            && self.desktop_wallpaper_img.is_some();
        let want_lens = caps.supports_desktop_lens
            && self.cfg.glass_desktop_lens
            && self.cfg.glass_os_backdrop == OsBackdropMode::Clear
            && !fs_wallpaper
            && (fs_live || self.cfg.glass_backdrop_opacity < 0.98);

        if self.last_capture_excluded != Some(want_lens) {
            let ok = self.platform.sync_desktop_lens(want_lens);
            self.last_capture_excluded = Some(want_lens && ok);
        }

        if want_lens {
            if let Some(frame) = self.platform.take_lens_frame() {
                self.desktop_lens_cap_rect =
                    Some((frame.cap_x, frame.cap_y, frame.cap_w, frame.cap_h));
                if let Some(id) = self.desktop_lens_img {
                    ctx.update_image_bgra(id, frame.w, frame.h, frame.bgra);
                } else {
                    self.desktop_lens_img =
                        Some(ctx.add_image_bgra(frame.w, frame.h, frame.bgra));
                }
            }
            if let Some((cur_x, cur_y, cur_w, cur_h)) = self.platform.client_screen_rect() {
                if self.last_client_rect != Some((cur_x, cur_y, cur_w, cur_h)) {
                    self.last_client_rect = Some((cur_x, cur_y, cur_w, cur_h));
                    self.platform.notify_window_moved();
                }
                if let Some((cap_x, cap_y, cap_w, cap_h)) = self.desktop_lens_cap_rect {
                    let u0 = ((cur_x - cap_x) as f32 / cap_w.max(1) as f32).clamp(0.0, 1.0);
                    let v0 = ((cur_y - cap_y) as f32 / cap_h.max(1) as f32).clamp(0.0, 1.0);
                    let du = (cur_w as f32 / cap_w.max(1) as f32).clamp(0.01, 1.0 - u0);
                    let dv = (cur_h as f32 / cap_h.max(1) as f32).clamp(0.01, 1.0 - v0);
                    ctx.set_refraction_uv([u0, v0, du, dv]);
                } else {
                    ctx.set_refraction_uv([0.0, 0.0, 1.0, 1.0]);
                }
            }
            ctx.set_refraction_backdrop(self.desktop_lens_img);
        } else {
            ctx.set_refraction_backdrop(None);
            ctx.set_refraction_uv([0.0, 0.0, 1.0, 1.0]);
        }

        if caps.supports_os_backdrop
            && self.last_os_backdrop != Some((self.cfg.glass_os_backdrop, self.cfg.dark_theme))
        {
            self.last_os_backdrop = Some((self.cfg.glass_os_backdrop, self.cfg.dark_theme));
            self.platform
                .apply_os_backdrop(self.cfg.glass_os_backdrop, self.cfg.dark_theme);
        }

        if self.last_topmost != Some(self.cfg.always_on_top) {
            self.last_topmost = Some(self.cfg.always_on_top);
            self.platform.set_always_on_top(self.cfg.always_on_top);
        }
    }

    fn is_procedural_visible(&self) -> bool {
        if !self.custom_backdrop_path.trim().is_empty() {
            return false;
        }
        let bg_op = self.cfg.glass_backdrop_opacity;
        if self.cfg.borderless_fullscreen {
            match self.cfg.fullscreen_backdrop {
                FullscreenBackdropMode::LiveDesktop => {
                    !self.platform.capabilities().supports_desktop_lens
                        && self.desktop_lens_img.is_none()
                }
                FullscreenBackdropMode::SystemWallpaper => self.desktop_wallpaper_img.is_none(),
                FullscreenBackdropMode::GlassBackdrop => bg_op > 0.005,
            }
        } else {
            bg_op > 0.005
        }
    }

    fn draw_background(
        &self,
        ctx: &mut Context,
        shell: Rect,
        shell_corner: f32,
        motion: &WallpaperMotionState,
    ) {
        let dark = ctx.theme.dark;
        let bg_op = self.cfg.glass_backdrop_opacity;
        let shell_op = self.cfg.glass_shell_opacity;
        let use_custom = !self.custom_backdrop_path.trim().is_empty();
        let active_img = if use_custom {
            self.custom_backdrop_img.or(self.backdrop_img)
        } else {
            self.backdrop_img
        };
        let use_wave = !use_custom && motion.enabled;
        let preset_id = self
            .backdrop_idx
            .min(BACKDROPS.len().saturating_sub(1)) as u32;
        let phase = self.wallpaper_phase as f32;
        let intensity = self.cfg.wallpaper_intensity;
        let detail = motion.detail_level;

        let paint_procedural_or_img = |p: &mut rust_glass::paint::Painter, op: f32| {
            if use_wave {
                p.procedural_wave_bg(shell, preset_id, phase, op, intensity, detail);
            } else if let Some(id) = active_img {
                p.image(shell, 0.0, id, rect(0.0, 0.0, 1.0, 1.0), Color::white(op));
            }
        };

        let fallback_op = bg_op.max(0.88);
        let mut p = ctx.background();
        let mask = p.add_mask(shell, shell_corner, false, Default::default());
        p.with_mask(mask, |p| {
            if self.cfg.borderless_fullscreen {
                match self.cfg.fullscreen_backdrop {
                    FullscreenBackdropMode::LiveDesktop => {
                        if !self.platform.capabilities().supports_desktop_lens
                            && self.desktop_lens_img.is_none()
                        {
                            paint_procedural_or_img(p, fallback_op);
                        }
                    }
                    FullscreenBackdropMode::SystemWallpaper => {
                        if let Some((id, iw, ih)) = self.desktop_wallpaper_img {
                            let uv = cover_uv(iw, ih, shell.width(), shell.height());
                            p.image(shell, 0.0, id, uv, Color::WHITE);
                        } else {
                            paint_procedural_or_img(p, fallback_op);
                        }
                    }
                    FullscreenBackdropMode::GlassBackdrop => {
                        if bg_op > 0.005 {
                            paint_procedural_or_img(p, bg_op);
                        }
                    }
                }
            } else if bg_op > 0.005 {
                paint_procedural_or_img(p, bg_op);
            }
            if shell_op > 0.005 {
                let veil = if dark {
                    Color::rgba(0.05, 0.07, 0.11, shell_op)
                } else {
                    Color::rgba(0.96, 0.98, 1.0, shell_op)
                };
                p.fill(shell, 0.0, veil);
            }
        });
        if !self.cfg.borderless_fullscreen && (shell_op > 0.01 || bg_op > 0.01) {
            let rim_col = if dark {
                Color::white(0.18)
            } else {
                Color::white(0.55)
            };
            p.stroke(shell, shell_corner, 1.0, rim_col);
        }
    }

    fn draw_unified_top_bar(
        &mut self,
        ctx: &mut Context,
        bar_rect: Rect,
        snap: &UiSnapshot,
        display: &DisplayMetrics,
    ) {
        let accent = ctx.theme.accent;
        let mut dark = self.cfg.dark_theme;
        let mut close_now = false;

        let touch = display.is_touch();
        let left_stoplights = self.platform.capabilities().uses_left_stoplight_controls;
        let (stoplight_group, stoplight_orbs) = stoplight_button_rects(bar_rect, touch);
        let left_inset = if left_stoplights {
            stoplight_group.max.x - bar_rect.min.x + 8.0
        } else {
            8.0
        };
        let ctrl_h = if touch { display.control_height.max(40.0) } else { 32.0 };
        let controls_w = if left_stoplights {
            if touch { ctrl_h + 6.0 } else { 38.0 }
        } else if touch {
            (ctrl_h + 6.0) * 4.0 + 2.0
        } else {
            148.0
        };
        Panel::new("unified_top_bar", bar_rect)
            .corner(Corner::Capsule)
            .padding(if touch { 6.0 } else { 8.0 })
            .adaptive()
            .show(ctx, |ui| {
                if !self.cfg.borderless_fullscreen {
                    let drag_rect = rect(
                        bar_rect.min.x + left_inset,
                        bar_rect.min.y,
                        (bar_rect.width() - left_inset - controls_w - 12.0).max(80.0),
                        bar_rect.height(),
                    );
                    let drag_resp = ui.interact(ui.make_id("window_drag"), drag_rect, Sense::Press);
                    if drag_resp.double_clicked {
                        ui.ctx.toggle_maximize();
                    } else if drag_resp.pressed {
                        ui.ctx.drag_window();
                    }
                }

                let old_clip = ui.clip;
                ui.clip = ui.clip.intersect(rect(
                    bar_rect.min.x + left_inset,
                    bar_rect.min.y,
                    (bar_rect.width() - left_inset - controls_w - 14.0).max(80.0),
                    bar_rect.height(),
                ));
                ui.horizontal(|ui| {
                    if left_stoplights {
                        ui.space((left_inset - 8.0).max(0.0));
                    }
                    ui.space(6.0);
                    ui.styled_text(
                        "HRPC",
                        TextStyle::new(15.0).weight(Weight::Bold),
                        accent,
                    );
                    let node_badge = format!("{} • {}", snap.node_display_name(), snap.node_os());
                    badge_pill(
                        ui,
                        &node_badge,
                        if snap.online {
                            accent
                        } else {
                            Color::hex(0xFB7185)
                        },
                    );

                    if let Some(tel) = snap.rpc("telemetry.snapshot") {
                        ui.separator();
                        let cpu_t = tel
                            .pointer("/cpu/temp_c")
                            .and_then(|v| v.as_f64())
                            .map(|t| format!("{t:.0}°C"))
                            .unwrap_or_else(|| "—".into());
                        ui.caption(&format!("CPU {cpu_t}"));
                        if let Some(gt) = tel.pointer("/gpu/temp_c").and_then(|v| v.as_f64()) {
                            ui.caption(&format!("• GPU {gt:.0}°C"));
                        }
                        if let Some(bp) = tel
                            .pointer("/battery/percent")
                            .or_else(|| tel.pointer("/battery/capacity_pct"))
                            .and_then(|v| v.as_u64())
                        {
                            let src = tel
                                .get("power_source_label")
                                .and_then(|v| v.as_str())
                                .unwrap_or_else(|| {
                                    if tel
                                        .pointer("/battery/usb_pd_online")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false)
                                    {
                                        "PD"
                                    } else if tel
                                        .pointer("/battery/ac_online")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false)
                                    {
                                        "AC"
                                    } else {
                                        "BAT"
                                    }
                                });
                            ui.separator();
                            ui.styled_text(
                                &format!("Bat {bp}% • {src}"),
                                TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold),
                                Color::hex(0x38BDF8),
                            );
                        }
                    }

                    if let Some(w) = snap
                        .rpc("power.status")
                        .and_then(|p| p.pointer("/estimate/wall_w").and_then(|v| v.as_f64()))
                    {
                        ui.separator();
                        ui.styled_text(
                            &format!("{w:.0}W"),
                            TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold),
                            Color::hex(0x34D399),
                        );
                    }

                    if let Some(ref e) = snap.edge {
                        ui.separator();
                        let rss_mb = e.total_rss_bytes as f64 / 1_048_576.0;
                        ui.caption(&format!(
                            "Slot {} • {rss_mb:.1} MB",
                            e.active_slot.as_str().to_uppercase()
                        ));
                    }

                    if bar_rect.width() >= 960.0 {
                        ui.separator();
                        let scale_lbl = format!(
                            "{:.0}% • {}",
                            display.ui_scale * 100.0,
                            display.density.label()
                        );
                        if ui.add(Button::new(&scale_lbl).plain()).clicked() {
                            self.cfg.density_mode = match display.density {
                                crate::config::EffectiveDensity::Compact => DensityMode::Balanced,
                                crate::config::EffectiveDensity::Balanced => DensityMode::Spacious,
                                crate::config::EffectiveDensity::Spacious => DensityMode::Compact,
                            };
                            self.config_dirty_since = Some(Instant::now());
                        }
                    }
                });
                ui.clip = old_clip;

                let right_rect = rect(
                    bar_rect.max.x - controls_w - 8.0,
                    bar_rect.min.y + (bar_rect.height() - ctrl_h) * 0.5,
                    controls_w,
                    ctrl_h,
                );
                let theme_icon = if dark { Icon::Moon } else { Icon::Sun };
                if left_stoplights {
                    let r_close =
                        ui.interact(ui.make_id("stoplight_close"), stoplight_orbs[0].expand(3.0), Sense::Click);
                    let r_min =
                        ui.interact(ui.make_id("stoplight_min"), stoplight_orbs[1].expand(3.0), Sense::Click);
                    let r_full =
                        ui.interact(ui.make_id("stoplight_full"), stoplight_orbs[2].expand(3.0), Sense::Click);
                    let group_hovered = r_close.hovered || r_min.hovered || r_full.hovered;

                    let specs = [
                        (
                            stoplight_orbs[0],
                            r_close.held,
                            Color::hex(0xFF6961),
                            Color::hex(0xFF5F57),
                            Color::hex(0xD9453E),
                            Color::hex(0xE0443E),
                            Color::hex(0x4D0000).alpha(0.85),
                        ),
                        (
                            stoplight_orbs[1],
                            r_min.held,
                            Color::hex(0xFFD04E),
                            Color::hex(0xFEBC2E),
                            Color::hex(0xD69A1F),
                            Color::hex(0xD89E24),
                            Color::hex(0x7A4400).alpha(0.85),
                        ),
                        (
                            stoplight_orbs[2],
                            r_full.held,
                            Color::hex(0x38DC52),
                            Color::hex(0x28C840),
                            Color::hex(0x1EA633),
                            Color::hex(0x1AAB29),
                            Color::hex(0x004D00).alpha(0.85),
                        ),
                    ];
                    let mut p = ui.painter();
                    for (idx, (orb, held, c_top, c_bot, c_held, c_stroke, c_glyph)) in
                        specs.into_iter().enumerate()
                    {
                        let top = if held { c_held } else { c_top };
                        let bot = if held { c_held } else { c_bot };
                        p.gradient(orb, Corner::Capsule, top, bot, vec2(0.0, 1.0));
                        p.stroke(orb, Corner::Capsule, 0.75, c_stroke);
                        let gleam = rect(
                            orb.min.x + orb.width() * 0.22,
                            orb.min.y + orb.height() * 0.14,
                            orb.width() * 0.56,
                            orb.height() * 0.26,
                        );
                        p.fill(gleam, Corner::Capsule, Color::WHITE.alpha(0.32));

                        if group_hovered {
                            let c = orb.center();
                            let d = orb.width() * 0.22;
                            match idx {
                                0 => {
                                    p.line(vec2(c.x - d, c.y - d), vec2(c.x + d, c.y + d), 1.3, c_glyph);
                                    p.line(vec2(c.x - d, c.y + d), vec2(c.x + d, c.y - d), 1.3, c_glyph);
                                }
                                1 => {
                                    p.line(vec2(c.x - d - 0.5, c.y), vec2(c.x + d + 0.5, c.y), 1.35, c_glyph);
                                }
                                2 => {
                                    if self.cfg.borderless_fullscreen {
                                        p.line(vec2(c.x - d, c.y), vec2(c.x, c.y - d), 1.2, c_glyph);
                                        p.line(vec2(c.x, c.y + d), vec2(c.x + d, c.y), 1.2, c_glyph);
                                    } else {
                                        p.line(vec2(c.x - d, c.y - d), vec2(c.x + d, c.y + d), 1.25, c_glyph);
                                        p.line(vec2(c.x - d, c.y - d), vec2(c.x - d + d * 0.85, c.y - d), 1.2, c_glyph);
                                        p.line(vec2(c.x - d, c.y - d), vec2(c.x - d, c.y - d + d * 0.85), 1.2, c_glyph);
                                        p.line(vec2(c.x + d, c.y + d), vec2(c.x + d - d * 0.85, c.y + d), 1.2, c_glyph);
                                        p.line(vec2(c.x + d, c.y + d), vec2(c.x + d, c.y + d - d * 0.85), 1.2, c_glyph);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }

                    if r_close.clicked {
                        close_now = true;
                    }
                    if r_min.clicked {
                        self.platform.set_taskbar_hidden(false);
                        self.last_taskbar_hidden = Some(false);
                        ui.ctx.minimize_window();
                    }
                    if r_full.clicked {
                        self.cfg.borderless_fullscreen = !self.cfg.borderless_fullscreen;
                        self.config_dirty_since = Some(Instant::now());
                        ui.ctx.toast(
                            Some(if self.cfg.borderless_fullscreen {
                                Icon::Expand
                            } else {
                                Icon::Shrink
                            }),
                            if self.cfg.borderless_fullscreen {
                                "Borderless Fullscreen"
                            } else {
                                "Windowed Mode"
                            },
                        );
                    }

                    ui.row_in_rect("window_controls_theme", right_rect, |ui| {
                        let items = [(theme_icon, "Toggle Dark / Light")];
                        if ButtonGroup::new(&items).compact().show(ui) == Some(0) {
                            dark = !dark;
                            self.cfg.dark_theme = dark;
                            self.config_dirty_since = Some(Instant::now());
                        }
                    });
                } else {
                    ui.row_in_rect("window_controls", right_rect, |ui| {
                        let (fs_icon, fs_tip) = if self.cfg.borderless_fullscreen {
                            (Icon::Shrink, "Exit Borderless Fullscreen (F11)")
                        } else {
                            (Icon::Expand, "Borderless Fullscreen (F11)")
                        };
                        let items = [
                            (theme_icon, "Toggle Dark / Light"),
                            (fs_icon, fs_tip),
                            (Icon::Minus, "Minimize"),
                            (Icon::Close, "Close UI (0 MB Idle)"),
                        ];
                        let grp = ButtonGroup::new(&items).compact().accent_last(Color::hex(0xEB263C));
                        if let Some(idx) = grp.show(ui) {
                            match idx {
                                0 => {
                                    dark = !dark;
                                    self.cfg.dark_theme = dark;
                                    self.config_dirty_since = Some(Instant::now());
                                }
                                1 => {
                                    self.cfg.borderless_fullscreen = !self.cfg.borderless_fullscreen;
                                    self.config_dirty_since = Some(Instant::now());
                                    ui.ctx.toast(
                                        Some(if self.cfg.borderless_fullscreen {
                                            Icon::Expand
                                        } else {
                                            Icon::Shrink
                                        }),
                                        if self.cfg.borderless_fullscreen {
                                            "Borderless Fullscreen"
                                        } else {
                                            "Windowed Mode"
                                        },
                                    );
                                }
                                2 => {
                                    self.platform.set_taskbar_hidden(false);
                                    self.last_taskbar_hidden = Some(false);
                                    ui.ctx.minimize_window();
                                }
                                3 => close_now = true,
                                _ => {}
                            }
                        }
                    });
                }
            });

        if close_now {
            ctx.host_commands.push(HostCommand::Close);
        }
    }

    fn draw_resize_handles(&self, ctx: &mut Context) {
        if self.cfg.borderless_fullscreen || ctx.input.is_touch {
            return;
        }
        let s = ctx.screen;
        let e = 5.0;
        let c = 8.0;
        let layer = ctx.layer(Id::new("resize_handles"), Order::Tooltip);

        let zones = [
            (
                "nw",
                rect(s.min.x, s.min.y, c, c),
                ResizeDirection::NorthWest,
                Cursor::ResizeNwSe,
            ),
            (
                "ne",
                rect(s.max.x - c, s.min.y, c, c),
                ResizeDirection::NorthEast,
                Cursor::ResizeNeSw,
            ),
            (
                "sw",
                rect(s.min.x, s.max.y - c, c, c),
                ResizeDirection::SouthWest,
                Cursor::ResizeNeSw,
            ),
            (
                "se",
                rect(s.max.x - c, s.max.y - c, c, c),
                ResizeDirection::SouthEast,
                Cursor::ResizeNwSe,
            ),
            (
                "n",
                rect(s.min.x + c, s.min.y, (s.width() - c * 2.0).max(0.0), e),
                ResizeDirection::North,
                Cursor::ResizeVertical,
            ),
            (
                "s",
                rect(
                    s.min.x + c,
                    s.max.y - e,
                    (s.width() - c * 2.0).max(0.0),
                    e,
                ),
                ResizeDirection::South,
                Cursor::ResizeVertical,
            ),
            (
                "w",
                rect(s.min.x, s.min.y + c, e, (s.height() - c * 2.0).max(0.0)),
                ResizeDirection::West,
                Cursor::ResizeHorizontal,
            ),
            (
                "e",
                rect(
                    s.max.x - e,
                    s.min.y + c,
                    e,
                    (s.height() - c * 2.0).max(0.0),
                ),
                ResizeDirection::East,
                Cursor::ResizeHorizontal,
            ),
        ];

        for (tag, zr, dir, cur) in zones {
            let r = ctx.interact(Id::new(("resize", tag)), zr, Rect::EVERYTHING, layer, Sense::Press);
            if r.hovered {
                ctx.cursor = cur;
            }
            if r.pressed {
                ctx.host_commands.push(HostCommand::DragResize(dir));
            }
        }
    }

    fn handle_shortcuts(
        &mut self,
        ctx: &mut Context,
        tab_count: usize,
        form: EffectiveFormFactor,
        display: &DisplayMetrics,
    ) {
        if tab_count == 0 {
            return;
        }
        if ctx.input.modifiers.command {
            for (idx, digit) in ['1', '2', '3', '4', '5', '6', '7', '8', '9']
                .into_iter()
                .enumerate()
            {
                if idx < tab_count && ctx.input.take_key(Key::Char(digit)) {
                    self.tab_idx = idx;
                    ctx.request_relayout();
                }
            }
            if ctx.input.take_key(Key::Char('r')) {
                self.client.refresh_now();
            }
            if ctx.input.take_key(Key::Char('=')) || ctx.input.take_key(Key::Char('+')) {
                let next = (display.ui_scale + 0.05).clamp(0.75, 1.60);
                self.cfg.set_user_ui_scale(&display.display_key, next);
                self.config_dirty_since = Some(Instant::now());
                ctx.toast(Some(Icon::Info), format!("Display Scale: {:.0}%", next * 100.0));
            }
            if ctx.input.take_key(Key::Char('-')) {
                let next = (display.ui_scale - 0.05).clamp(0.75, 1.60);
                self.cfg.set_user_ui_scale(&display.display_key, next);
                self.config_dirty_since = Some(Instant::now());
                ctx.toast(Some(Icon::Info), format!("Display Scale: {:.0}%", next * 100.0));
            }
            if ctx.input.take_key(Key::Char('0')) {
                self.cfg.set_user_ui_scale(&display.display_key, 0.0);
                self.config_dirty_since = Some(Instant::now());
                ctx.toast(Some(Icon::Info), "Display Scale: Auto");
            }
        }
        if ctx.input.take_key(Key::PageDown) {
            self.tab_idx = (self.tab_idx + 1) % tab_count;
            ctx.request_relayout();
        }
        if ctx.input.take_key(Key::PageUp) {
            self.tab_idx = if self.tab_idx == 0 {
                tab_count - 1
            } else {
                self.tab_idx - 1
            };
            ctx.request_relayout();
        }
        if ctx.input.take_key(Key::F11)
            || (ctx.input.modifiers.alt && ctx.input.take_key(Key::Enter))
        {
            self.cfg.borderless_fullscreen = !self.cfg.borderless_fullscreen;
            self.config_dirty_since = Some(Instant::now());
            ctx.toast(
                Some(if self.cfg.borderless_fullscreen {
                    Icon::Expand
                } else {
                    Icon::Shrink
                }),
                if self.cfg.borderless_fullscreen {
                    "Borderless Fullscreen"
                } else {
                    "Windowed Mode"
                },
            );
        }
        if form.kind == FormFactor::Handheld && ctx.input.take_key(Key::Escape) {
            ctx.host_commands.push(HostCommand::Close);
        }
    }
}

impl App for HrpcGlassApp {
    fn setup(&mut self, ctx: &mut Context) {
        let waker = ctx.waker();
        self.client.attach_waker(waker.clone());
        self.platform.attach_waker(waker);
    }

    fn window_created(&mut self, window: &Window) {
        self.platform.attach_window(window);
        let mon = window.current_monitor().or_else(|| window.primary_monitor());
        let (monitor_phys_size, os_scale) = mon
            .as_ref()
            .map(|m| ((m.size().width, m.size().height), m.scale_factor().max(0.1) as f32))
            .unwrap_or(((0, 0), window.scale_factor().max(0.1) as f32));
        let display_key = if monitor_phys_size.0 > 0 && monitor_phys_size.1 > 0 {
            Some(format!(
                "{}x{}@{}%",
                monitor_phys_size.0,
                monitor_phys_size.1,
                (os_scale * 100.0).round() as u32
            ))
        } else {
            None
        };
        let initial_form = resolve_effective_form_factor(
            self.cfg.layout_mode,
            hrpc_hal::os_name(),
            &[],
            1280.0,
            self.gamescope_env,
        );
        let display = resolve_display_metrics(
            &self.cfg,
            initial_form.kind,
            os_scale,
            monitor_phys_size,
        );
        let saved = self.cfg.preferred_window_bounds(display_key.as_deref());
        let applied = self.platform.restore_window_bounds(
            window,
            saved,
            initial_form.kind,
            display.ui_scale,
        );
        self.initial_applied_bounds = applied.or_else(|| self.platform.current_window_bounds());
        self.last_window_bounds = self.initial_applied_bounds;
        self.last_display_key = display_key;
        if self.cfg.borderless_fullscreen {
            if self.platform.capabilities().supports_native_borderless_fullscreen {
                self.platform
                    .set_borderless_fullscreen(true, self.cfg.always_on_top);
            } else {
                window.set_fullscreen(Some(rust_glass::winit::window::Fullscreen::Borderless(
                    None,
                )));
            }
            self.last_borderless_fullscreen = Some(true);
        }
    }

    fn close_requested(&mut self, ctx: &mut Context) -> bool {
        if let Some(bounds) = self.capture_window_bounds(ctx)
            && (self.initial_applied_bounds != Some(bounds) || self.cfg.window_bounds.is_some())
        {
            self.cfg
                .record_window_bounds(self.last_display_key.as_deref(), bounds);
        }
        let _ = self.cfg.save();
        self.config_dirty_since = None;
        self.client.shutdown();
        self.platform.shutdown();
        true
    }

    fn update(&mut self, ctx: &mut Context, info: &FrameInfo) {
        while let Ok(msg) = self.client.toasts.try_recv() {
            ctx.toast(Some(Icon::Info), msg);
        }

        let now = Instant::now();
        if self
            .last_battery_check
            .is_none_or(|t| now.duration_since(t).as_secs() >= 5)
        {
            self.cached_on_battery = hrpc_hal::is_on_battery();
            self.last_battery_check = Some(now);
        }

        if let Some(gpu_ms) = info.gpu.gpu_ms_last {
            if gpu_ms > 18.0 {
                self.slow_gpu_streak = self.slow_gpu_streak.saturating_add(1);
                if self.slow_gpu_streak >= 10 {
                    self.gpu_throttled = true;
                }
            } else if gpu_ms < 10.0 {
                self.slow_gpu_streak = 0;
                self.gpu_throttled = false;
            }
        }

        let snap = self.client.snapshot.lock().clone();
        let form = resolve_effective_form_factor(
            self.cfg.layout_mode,
            snap.node_os(),
            snap.node_tags(),
            ctx.screen.width(),
            self.gamescope_env,
        );
        let display = resolve_display_metrics(
            &self.cfg,
            form.kind,
            ctx.os_scale_factor,
            ctx.monitor_physical_size,
        );
        self.last_display_key = Some(display.display_key.clone());
        self.client.set_poll_interval_ms(form.poll_interval_ms);
        self.sync_theme(ctx, &display);

        if let Some(bounds) = self.capture_window_bounds(ctx) {
            let min_phys_w = (680.0 * display.os_scale).round() as u32;
            let min_phys_h = (520.0 * display.os_scale).round() as u32;
            if bounds.width >= min_phys_w.min(680)
                && bounds.height >= min_phys_h.min(520)
                && self.last_window_bounds != Some(bounds)
            {
                self.last_window_bounds = Some(bounds);
                if self.initial_applied_bounds != Some(bounds) || self.cfg.window_bounds.is_some() {
                    self.cfg
                        .record_window_bounds(Some(&display.display_key), bounds);
                    self.config_dirty_since = Some(Instant::now());
                }
            }
        }

        let visible = self.registry.visible_indices(&snap);
        if let Some(tab_id) = self.initial_tab.take()
            && let Some(pos) = self.registry.index_by_id(&visible, &tab_id)
        {
            self.tab_idx = pos;
        }
        if self.tab_idx >= visible.len() {
            self.tab_idx = 0;
        }

        self.handle_shortcuts(ctx, visible.len(), form, &display);

        let shell = if self.cfg.borderless_fullscreen {
            ctx.screen
        } else {
            ctx.screen.shrink(6.0)
        };
        let shell_corner = if self.cfg.borderless_fullscreen {
            0.0
        } else {
            20.0
        };
        let motion = resolve_wallpaper_motion(
            &self.cfg,
            form.kind,
            &ctx.gpu_name,
            ctx.gpu_is_discrete,
            ctx.gpu_is_software,
            ctx.window_focused,
            self.platform.is_window_minimized() || ctx.window_minimized,
            self.cached_on_battery,
            self.gpu_throttled,
        );
        if motion.animate_now && self.is_procedural_visible() {
            let period = std::time::Duration::from_secs_f64(1.0 / motion.target_fps.max(1.0) as f64);
            let elapsed = self
                .last_wave_step_at
                .map(|t| now.duration_since(t))
                .unwrap_or(period);
            if elapsed >= period.mul_f32(0.85) {
                let dt_s = elapsed.as_secs_f64().clamp(0.0, 0.25);
                self.wallpaper_phase =
                    (self.wallpaper_phase + dt_s * self.cfg.wallpaper_speed.clamp(0.25, 2.0) as f64)
                        % 10_000.0;
                self.last_wave_step_at = Some(now);
            }
            ctx.request_repaint_after(period);
        } else {
            self.last_wave_step_at = None;
        }
        self.draw_background(ctx, shell, shell_corner, &motion);

        let touch = display.is_touch();
        let top_bar_h = if touch { 58.0 } else { 46.0 };
        let top_bar = rect(shell.min.x + 12.0, shell.min.y + 10.0, shell.width() - 24.0, top_bar_h);
        self.draw_unified_top_bar(ctx, top_bar, &snap, &display);

        let page_rect = Rect {
            min: vec2(shell.min.x + 16.0, top_bar.max.y + 6.0),
            max: vec2(shell.max.x - 16.0, shell.max.y - 10.0),
        };

        let active_panel_idx = visible.get(self.tab_idx).copied().unwrap_or(0);
        if let Some(panel) = self.registry.get_mut(active_panel_idx) {
            let mut polls: Vec<(Option<String>, String)> = panel
                .poll_methods(&snap)
                .into_iter()
                .map(|s| (None, s.to_string()))
                .collect();
            polls.extend(panel.targeted_polls(&snap));
            self.client.set_active_polls(polls);
            self.client
                .set_fast_poll(panel.fast_poll_method(&snap).map(|s| s.to_string()));

            let mut dirty = false;
            let platform_caps = self.platform.capabilities();
            let mut pctx = PanelContext {
                snap: &snap,
                cfg: &mut self.cfg,
                client: &self.client,
                form,
                display,
                platform_caps,
                gpu_name: ctx.gpu_name.clone(),
                wallpaper_motion_state: motion,
                config_dirty: &mut dirty,
            };
            region(ctx, ("page", panel.id()), page_rect, |ui| {
                if panel.manages_own_scroll() {
                    panel.render(ui, &mut pctx);
                } else {
                    ScrollArea::new()
                        .id(panel.id())
                        .insets(12.0, if touch { 112.0 } else { 92.0 })
                        .fade(16.0, 24.0)
                        .show(ui, |ui| {
                            panel.render(ui, &mut pctx);
                        });
                }
            });
            if dirty {
                self.config_dirty_since = Some(Instant::now());
            }
        }

        let tab_items = self.registry.tab_items(&visible);
        let tab_center = vec2(shell.center().x, shell.max.y - if touch { 48.0 } else { 44.0 });
        if TabBar::new(&mut self.tab_idx, &tab_items).show_at(ctx, Id::new("hrpc_tabs"), tab_center)
        {
            ctx.request_relayout();
        }

        if !self.cfg.borderless_fullscreen {
            self.draw_resize_handles(ctx);
        }

        if let Some(since) = self.config_dirty_since
            && since.elapsed().as_millis() >= 350
        {
            let _ = self.cfg.save();
            self.config_dirty_since = None;
        }
    }
}

pub fn stoplight_button_rects(bar_rect: Rect, touch: bool) -> (Rect, [Rect; 3]) {
    let dia = if touch { 16.0 } else { 13.0 };
    let gap = 8.0;
    let x0 = bar_rect.min.x + 14.0;
    let y0 = bar_rect.min.y + (bar_rect.height() - dia) * 0.5;
    let orbs = [
        rect(x0, y0, dia, dia),
        rect(x0 + dia + gap, y0, dia, dia),
        rect(x0 + (dia + gap) * 2.0, y0, dia, dia),
    ];
    let group_rect = rect(x0, y0, dia * 3.0 + gap * 2.0, dia);
    (group_rect, orbs)
}

#[cfg(test)]
impl HrpcGlassApp {
    pub fn borderless_fullscreen(&self) -> bool {
        self.cfg.borderless_fullscreen
    }

    pub fn tab_idx(&self) -> usize {
        self.tab_idx
    }

    pub fn visible_tab_ids(&self, snap: &UiSnapshot) -> Vec<&'static str> {
        self.registry
            .visible_indices(snap)
            .into_iter()
            .filter_map(|i| self.registry.get(i).map(|p| p.id()))
            .collect()
    }

    pub fn set_tab_by_id(&mut self, id: &str, snap: &UiSnapshot) -> bool {
        let visible = self.registry.visible_indices(snap);
        if let Some(pos) = self.registry.index_by_id(&visible, id) {
            self.tab_idx = pos;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stoplight_rects_are_left_justified_non_overlapping_and_ordered() {
        let bar = rect(12.0, 10.0, 960.0, 48.0);
        let (group, orbs) = stoplight_button_rects(bar, false);
        assert!(group.min.x > bar.min.x && group.min.x < bar.min.x + 24.0);
        assert!(group.max.x < bar.min.x + 90.0);
        assert!(orbs[0].min.x < orbs[1].min.x && orbs[1].min.x < orbs[2].min.x);
        assert!(orbs[0].max.x < orbs[1].min.x);
        assert!(orbs[1].max.x < orbs[2].min.x);
        for orb in orbs {
            assert!(orb.min.y >= bar.min.y && orb.max.y <= bar.max.y);
            assert!(orb.min.x >= bar.min.x && orb.max.x <= bar.max.x);
        }
    }

    #[test]
    fn macos_enables_left_stoplight_controls_capability() {
        let caps = PlatformHost::new().capabilities();
        assert_eq!(caps.uses_left_stoplight_controls, cfg!(target_os = "macos"));
    }
}
