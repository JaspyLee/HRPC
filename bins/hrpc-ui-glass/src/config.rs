use rust_glass::{Color, Quality};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FormFactorMode {
    #[default]
    Auto,
    Desktop,
    Tablet,
    Handheld,
}

impl FormFactorMode {
    pub const ALL: [FormFactorMode; 4] = [
        FormFactorMode::Auto,
        FormFactorMode::Desktop,
        FormFactorMode::Tablet,
        FormFactorMode::Handheld,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FormFactorMode::Auto => "Auto (Node / Screen)",
            FormFactorMode::Desktop => "Desktop",
            FormFactorMode::Tablet => "Tablet / Hybrid",
            FormFactorMode::Handheld => "Handheld / Gamepad",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "desktop" => FormFactorMode::Desktop,
            "tablet" | "z13" => FormFactorMode::Tablet,
            "handheld" | "ally" | "bazzite" | "steamos" => FormFactorMode::Handheld,
            _ => FormFactorMode::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DensityMode {
    #[default]
    Auto,
    Compact,
    Balanced,
    Spacious,
}

impl DensityMode {
    pub const ALL: [DensityMode; 4] = [
        DensityMode::Auto,
        DensityMode::Compact,
        DensityMode::Balanced,
        DensityMode::Spacious,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DensityMode::Auto => "Auto (By Form Factor)",
            DensityMode::Compact => "Compact (Feature-Dense)",
            DensityMode::Balanced => "Balanced",
            DensityMode::Spacious => "Spacious (Touch / Handheld)",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" | "dense" => DensityMode::Compact,
            "balanced" => DensityMode::Balanced,
            "spacious" | "touch" | "handheld" => DensityMode::Spacious,
            _ => DensityMode::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveDensity {
    Compact,
    Balanced,
    Spacious,
}

impl EffectiveDensity {
    pub fn label(self) -> &'static str {
        match self {
            EffectiveDensity::Compact => "Compact",
            EffectiveDensity::Balanced => "Balanced",
            EffectiveDensity::Spacious => "Spacious",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DisplayOverride {
    pub ui_scale: f32,
    pub density: DensityMode,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DisplayMetrics {
    pub display_key: String,
    pub os_scale: f32,
    pub ui_scale: f32,
    pub effective_ppp: f32,
    pub density: EffectiveDensity,
    pub body_size: f32,
    pub caption_size: f32,
    pub title_size: f32,
    pub control_height: f32,
    pub touch_target: f32,
    pub spacing: f32,
}

impl DisplayMetrics {
    #[allow(dead_code)]
    pub fn is_dense(&self) -> bool {
        self.density == EffectiveDensity::Compact
    }

    pub fn is_touch(&self) -> bool {
        self.touch_target >= 44.0
    }

    #[cfg(test)]
    pub fn columns(&self, form: FormFactor, avail_w: f32, min_col_w: f32, max_cols: usize) -> usize {
        if form == FormFactor::Handheld || self.density == EffectiveDensity::Spacious {
            return 1;
        }
        let mult = match self.density {
            EffectiveDensity::Compact => 0.88,
            EffectiveDensity::Balanced => 1.0,
            EffectiveDensity::Spacious => 1.25,
        };
        let eff_min = (min_col_w * mult).max(200.0);
        ((avail_w / eff_min).floor() as usize).clamp(1, max_cols.max(1))
    }

    pub fn slider_width(&self, avail_w: f32) -> f32 {
        (avail_w - 8.0).clamp(160.0, 480.0)
    }

    pub fn input_width(&self, avail_w: f32, frac: f32) -> f32 {
        (avail_w * frac).clamp(140.0, 360.0)
    }

    #[allow(dead_code)]
    pub fn list_limit(&self, dense: usize, balanced: usize, spacious: usize) -> usize {
        match self.density {
            EffectiveDensity::Compact => dense,
            EffectiveDensity::Balanced => balanced,
            EffectiveDensity::Spacious => spacious,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AccentPreset {
    #[default]
    Cyan,
    Violet,
    Crimson,
    Emerald,
    Amber,
}

impl AccentPreset {
    pub const ALL: [AccentPreset; 5] = [
        AccentPreset::Cyan,
        AccentPreset::Violet,
        AccentPreset::Crimson,
        AccentPreset::Emerald,
        AccentPreset::Amber,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AccentPreset::Cyan => "HRPC Cyan",
            AccentPreset::Violet => "Glass Violet",
            AccentPreset::Crimson => "Crimson",
            AccentPreset::Emerald => "Emerald",
            AccentPreset::Amber => "Solar Amber",
        }
    }

    pub fn color(self) -> Color {
        match self {
            AccentPreset::Cyan => Color::hex(0x38BDF8),
            AccentPreset::Violet => Color::hex(0x8B5CF6),
            AccentPreset::Crimson => Color::hex(0xEB263C),
            AccentPreset::Emerald => Color::hex(0x34D399),
            AccentPreset::Amber => Color::hex(0xFBBF24),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OsBackdropMode {
    #[default]
    Clear,
    Acrylic,
    Mica,
}

impl OsBackdropMode {
    pub const ALL: [OsBackdropMode; 3] = [
        OsBackdropMode::Clear,
        OsBackdropMode::Acrylic,
        OsBackdropMode::Mica,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OsBackdropMode::Clear => "Clear (Live Lens)",
            OsBackdropMode::Acrylic => "Acrylic",
            OsBackdropMode::Mica => "Mica",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FullscreenBackdropMode {
    LiveDesktop,
    #[default]
    SystemWallpaper,
    GlassBackdrop,
}

impl FullscreenBackdropMode {
    pub const ALL: [FullscreenBackdropMode; 3] = [
        FullscreenBackdropMode::LiveDesktop,
        FullscreenBackdropMode::SystemWallpaper,
        FullscreenBackdropMode::GlassBackdrop,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FullscreenBackdropMode::LiveDesktop => "Live Desktop (See-Through)",
            FullscreenBackdropMode::SystemWallpaper => "Desktop Wallpaper (Clean Shell)",
            FullscreenBackdropMode::GlassBackdrop => "Configured Glass Backdrop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WallpaperMotionMode {
    #[default]
    Auto,
    On,
    Off,
}

impl WallpaperMotionMode {
    pub const ALL: [WallpaperMotionMode; 3] = [
        WallpaperMotionMode::Auto,
        WallpaperMotionMode::On,
        WallpaperMotionMode::Off,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WallpaperMotionMode::Auto => "Auto (Capable GPU)",
            WallpaperMotionMode::On => "Always On",
            WallpaperMotionMode::Off => "Off (Static)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WallpaperFpsPreset {
    Fps60,
    #[default]
    Fps30,
    Fps15,
    Fps8,
}

impl WallpaperFpsPreset {
    pub const ALL: [WallpaperFpsPreset; 4] = [
        WallpaperFpsPreset::Fps60,
        WallpaperFpsPreset::Fps30,
        WallpaperFpsPreset::Fps15,
        WallpaperFpsPreset::Fps8,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WallpaperFpsPreset::Fps60 => "60 FPS (Silky)",
            WallpaperFpsPreset::Fps30 => "30 FPS (Balanced)",
            WallpaperFpsPreset::Fps15 => "15 FPS (Power Saver)",
            WallpaperFpsPreset::Fps8 => "8 FPS (Ultra Low)",
        }
    }

    pub fn fps(self) -> f32 {
        match self {
            WallpaperFpsPreset::Fps60 => 60.0,
            WallpaperFpsPreset::Fps30 => 30.0,
            WallpaperFpsPreset::Fps15 => 15.0,
            WallpaperFpsPreset::Fps8 => 8.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WallpaperDetailPreset {
    #[default]
    Auto,
    Full,
    Balanced,
    Lite,
}

impl WallpaperDetailPreset {
    pub const ALL: [WallpaperDetailPreset; 4] = [
        WallpaperDetailPreset::Auto,
        WallpaperDetailPreset::Full,
        WallpaperDetailPreset::Balanced,
        WallpaperDetailPreset::Lite,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WallpaperDetailPreset::Auto => "Auto (By GPU)",
            WallpaperDetailPreset::Full => "Full (All Layers)",
            WallpaperDetailPreset::Balanced => "Balanced",
            WallpaperDetailPreset::Lite => "Lite (Fastest)",
        }
    }

    pub fn detail_level(self, is_discrete: bool) -> f32 {
        match self {
            WallpaperDetailPreset::Auto => {
                if is_discrete {
                    1.0
                } else {
                    0.55
                }
            }
            WallpaperDetailPreset::Full => 1.0,
            WallpaperDetailPreset::Balanced => 0.55,
            WallpaperDetailPreset::Lite => 0.25,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WallpaperMotionState {
    pub capable_gpu: bool,
    pub enabled: bool,
    pub animate_now: bool,
    pub target_fps: f32,
    pub detail_level: f32,
    pub status_label: &'static str,
}

impl Default for WallpaperMotionState {
    fn default() -> Self {
        Self {
            capable_gpu: false,
            enabled: false,
            animate_now: false,
            target_fps: 30.0,
            detail_level: 0.55,
            status_label: "Static (Off)",
        }
    }
}

pub fn is_capable_gpu(
    gpu_name: &str,
    is_discrete: bool,
    is_software: bool,
    form: FormFactor,
) -> bool {
    if is_software {
        return false;
    }
    let name = gpu_name.to_ascii_lowercase();
    for sw in [
        "microsoft basic",
        "llvmpipe",
        "swiftshader",
        "lavapipe",
        "warp",
    ] {
        if name.contains(sw) {
            return false;
        }
    }
    if form == FormFactor::Handheld {
        return false;
    }
    if is_discrete {
        return true;
    }
    for strong in [
        "apple m",
        "radeon 8060s",
        "radeon 8050s",
        "radeon 890m",
        "radeon 880m",
        "radeon 780m",
        "arc graphics",
        "intel(r) arc",
    ] {
        if name.contains(strong) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_wallpaper_motion(
    cfg: &UiGlassConfig,
    form: FormFactor,
    gpu_name: &str,
    is_discrete: bool,
    is_software: bool,
    focused: bool,
    minimized: bool,
    on_battery: bool,
    gpu_throttled: bool,
) -> WallpaperMotionState {
    let capable_gpu = is_capable_gpu(gpu_name, is_discrete, is_software, form);
    let mut detail_level = cfg.wallpaper_detail.detail_level(is_discrete);
    let mut target_fps = cfg.wallpaper_fps.fps();

    if cfg.wallpaper_motion == WallpaperMotionMode::Off {
        return WallpaperMotionState {
            capable_gpu,
            enabled: false,
            animate_now: false,
            target_fps,
            detail_level,
            status_label: "Static (Off)",
        };
    }

    if cfg.glass_quality == QualityPreset::Low {
        return WallpaperMotionState {
            capable_gpu,
            enabled: false,
            animate_now: false,
            target_fps,
            detail_level,
            status_label: "Static (Low Quality)",
        };
    }

    if cfg.wallpaper_motion == WallpaperMotionMode::Auto && !capable_gpu {
        return WallpaperMotionState {
            capable_gpu,
            enabled: false,
            animate_now: false,
            target_fps,
            detail_level,
            status_label: "Static (Auto · Low-Power GPU)",
        };
    }

    if cfg.reduce_motion {
        return WallpaperMotionState {
            capable_gpu,
            enabled: true,
            animate_now: false,
            target_fps,
            detail_level,
            status_label: "Paused (Reduce Motion)",
        };
    }

    if minimized {
        return WallpaperMotionState {
            capable_gpu,
            enabled: true,
            animate_now: false,
            target_fps,
            detail_level,
            status_label: "Paused (Minimized)",
        };
    }

    if cfg.wallpaper_pause_unfocused && !focused {
        return WallpaperMotionState {
            capable_gpu,
            enabled: true,
            animate_now: false,
            target_fps,
            detail_level,
            status_label: "Paused (Unfocused)",
        };
    }

    if cfg.wallpaper_pause_on_battery && on_battery {
        return WallpaperMotionState {
            capable_gpu,
            enabled: true,
            animate_now: false,
            target_fps,
            detail_level,
            status_label: "Paused (Battery)",
        };
    }

    let status_label = if gpu_throttled && cfg.wallpaper_detail == WallpaperDetailPreset::Auto {
        detail_level = detail_level.min(0.55);
        target_fps = target_fps.min(15.0);
        "Throttled (Eco)"
    } else if cfg.glass_quality == QualityPreset::Reduced {
        detail_level = detail_level.min(0.55);
        target_fps = target_fps.min(24.0);
        "Active (Reduced)"
    } else {
        "Active"
    };

    WallpaperMotionState {
        capable_gpu,
        enabled: true,
        animate_now: true,
        target_fps,
        detail_level,
        status_label,
    }
}

fn default_wallpaper_speed() -> f32 {
    1.0
}

fn default_wallpaper_intensity() -> f32 {
    1.0
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QualityPreset {
    #[default]
    Auto,
    Full,
    Reduced,
    Low,
}

impl QualityPreset {
    pub const ALL: [QualityPreset; 4] = [
        QualityPreset::Auto,
        QualityPreset::Full,
        QualityPreset::Reduced,
        QualityPreset::Low,
    ];

    pub fn label(self) -> &'static str {
        match self {
            QualityPreset::Auto => "Auto (Adaptive)",
            QualityPreset::Full => "Full Quality",
            QualityPreset::Reduced => "Reduced (Battery)",
            QualityPreset::Low => "Low (Max FPS)",
        }
    }

    pub fn to_glass(self) -> Quality {
        match self {
            QualityPreset::Auto => Quality::Auto,
            QualityPreset::Full => Quality::Full,
            QualityPreset::Reduced => Quality::Reduced,
            QualityPreset::Low => Quality::Low,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormFactor {
    Desktop,
    Tablet,
    Handheld,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectiveFormFactor {
    pub kind: FormFactor,
    pub poll_interval_ms: u64,
    pub low_power_gpu: bool,
    pub default_window_size: (f32, f32),
}

impl EffectiveFormFactor {
    pub fn from_kind(kind: FormFactor) -> Self {
        match kind {
            FormFactor::Desktop => Self {
                kind,
                poll_interval_ms: 1500,
                low_power_gpu: false,
                default_window_size: (1340.0, 840.0),
            },
            FormFactor::Tablet => Self {
                kind,
                poll_interval_ms: 2500,
                low_power_gpu: true,
                default_window_size: (1100.0, 740.0),
            },
            FormFactor::Handheld => Self {
                kind,
                poll_interval_ms: 3500,
                low_power_gpu: true,
                default_window_size: (1040.0, 720.0),
            },
        }
    }

    pub fn badge(self) -> &'static str {
        match self.kind {
            FormFactor::Desktop => "Desktop",
            FormFactor::Tablet => "Tablet",
            FormFactor::Handheld => "Handheld",
        }
    }
}

pub fn resolve_effective_form_factor(
    mode: FormFactorMode,
    os: &str,
    tags: &[String],
    screen_w: f32,
    gamescope_env: bool,
) -> EffectiveFormFactor {
    let kind = match mode {
        FormFactorMode::Desktop => FormFactor::Desktop,
        FormFactorMode::Tablet => FormFactor::Tablet,
        FormFactorMode::Handheld => FormFactor::Handheld,
        FormFactorMode::Auto => {
            let has_tag = |needle: &str| tags.iter().any(|t| t.eq_ignore_ascii_case(needle));
            if has_tag("handheld")
                || (os.eq_ignore_ascii_case("linux") && (gamescope_env || screen_w <= 960.0))
            {
                FormFactor::Handheld
            } else if has_tag("portable-workstation")
                || has_tag("portable")
                || has_tag("tablet")
                || has_tag("hybrid")
            {
                FormFactor::Tablet
            } else if screen_w <= 860.0 {
                FormFactor::Tablet
            } else {
                FormFactor::Desktop
            }
        }
    };
    EffectiveFormFactor::from_kind(kind)
}

pub fn resolve_display_metrics(
    cfg: &UiGlassConfig,
    form: FormFactor,
    os_scale: f32,
    monitor_phys_size: (u32, u32),
) -> DisplayMetrics {
    let os_s = if os_scale > 0.1 { os_scale } else { 1.0 };
    let display_key = if monitor_phys_size.0 > 0 && monitor_phys_size.1 > 0 {
        format!(
            "{}x{}@{}%",
            monitor_phys_size.0,
            monitor_phys_size.1,
            (os_s * 100.0).round() as u32
        )
    } else {
        "default".to_string()
    };

    let ov = cfg.display_overrides.get(&display_key);
    let req_density = ov.map(|o| o.density).unwrap_or(cfg.density_mode);
    let req_scale = ov.map(|o| o.ui_scale).unwrap_or(cfg.ui_scale);

    let density = match req_density {
        DensityMode::Compact => EffectiveDensity::Compact,
        DensityMode::Balanced => EffectiveDensity::Balanced,
        DensityMode::Spacious => EffectiveDensity::Spacious,
        DensityMode::Auto => match form {
            FormFactor::Desktop => EffectiveDensity::Compact,
            FormFactor::Tablet => EffectiveDensity::Balanced,
            FormFactor::Handheld => EffectiveDensity::Spacious,
        },
    };

    let auto_scale = match form {
        FormFactor::Desktop if os_s >= 1.75 => 1.12,
        _ => 1.0,
    };
    let ui_scale = if req_scale <= 0.01 {
        auto_scale
    } else {
        req_scale.clamp(0.75, 1.60)
    };

    let (body_size, caption_size, title_size, control_height, spacing, touch_target) = match density
    {
        EffectiveDensity::Compact => (15.5, 13.5, 20.0, 32.0, 8.0, 36.0),
        EffectiveDensity::Balanced => (15.5, 13.5, 22.0, 44.0, 11.0, 46.0),
        EffectiveDensity::Spacious => (16.0, 14.0, 24.0, 48.0, 13.0, 50.0),
    };

    DisplayMetrics {
        display_key,
        os_scale: os_s,
        ui_scale,
        effective_ppp: os_s * ui_scale,
        density,
        body_size,
        caption_size,
        title_size,
        control_height,
        touch_target,
        spacing,
    }
}

pub fn has_handheld_session_env() -> bool {
    std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
        || std::env::var_os("SteamDeck").is_some()
        || std::env::var_os("STEAM_DECK").is_some()
        || std::env::var_os("STEAM_GAMEPADUI").is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CardTileLayout {
    pub width_frac: f32,
    pub min_height: f32,
}

impl Default for CardTileLayout {
    fn default() -> Self {
        Self {
            width_frac: 0.5,
            min_height: 0.0,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_true")]
    pub has_position: bool,
}

impl WindowBounds {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            has_position: true,
        }
    }

    pub fn size_only(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
            has_position: false,
        }
    }
}

pub fn sanitize_window_bounds(
    bounds: WindowBounds,
    min_w: u32,
    min_h: u32,
    work_x: i32,
    work_y: i32,
    work_w: i32,
    work_h: i32,
) -> WindowBounds {
    let max_w = work_w.max(320) as u32;
    let max_h = work_h.max(240) as u32;
    let width = bounds.width.clamp(min_w.min(max_w), max_w);
    let height = bounds.height.clamp(min_h.min(max_h), max_h);
    let max_x = work_x + (work_w - width as i32).max(0);
    let max_y = work_y + (work_h - height as i32).max(0);
    WindowBounds {
        x: bounds.x.clamp(work_x, max_x),
        y: bounds.y.clamp(work_y, max_y),
        width,
        height,
        has_position: bounds.has_position,
    }
}

pub fn default_window_bounds_for_work_area(
    form: FormFactor,
    os_scale: f32,
    ui_scale: f32,
    work_x: i32,
    work_y: i32,
    work_w: i32,
    work_h: i32,
) -> WindowBounds {
    let os_s = if os_scale > 0.1 { os_scale } else { 1.0 };
    let ui_s = if ui_scale > 0.1 {
        ui_scale.clamp(0.75, 1.60)
    } else {
        1.0
    };
    let eff_ppp = (os_s * ui_s).clamp(0.75, 4.0);
    let margin = (12.0 * os_s).round() as i32;
    let avail_w = (work_w - margin * 2).max(320) as u32;
    let avail_h = (work_h - margin * 2).max(240) as u32;
    let cap_w = ((avail_w as f32 * 0.88).round() as u32).max(320).min(avail_w);
    let cap_h = ((avail_h as f32 * 0.88).round() as u32).max(240).min(avail_h);
    let min_w = ((680.0 * os_s).round() as u32).min(avail_w);
    let min_h = ((520.0 * os_s).round() as u32).min(avail_h);
    let (base_w, base_h) = EffectiveFormFactor::from_kind(form).default_window_size;
    let width = ((base_w * eff_ppp).round() as u32)
        .clamp(min_w.min(cap_w), cap_w.max(min_w))
        .min(avail_w);
    let height = ((base_h * eff_ppp).round() as u32)
        .clamp(min_h.min(cap_h), cap_h.max(min_h))
        .min(avail_h);
    let x = (work_x + work_w - width as i32 - margin).max(work_x);
    let y = (work_y + work_h - height as i32 - margin).max(work_y);
    WindowBounds::new(x, y, width, height)
}

pub fn resolve_restored_window_bounds(
    saved: Option<WindowBounds>,
    form: FormFactor,
    os_scale: f32,
    ui_scale: f32,
    work_x: i32,
    work_y: i32,
    work_w: i32,
    work_h: i32,
) -> WindowBounds {
    let os_s = if os_scale > 0.1 { os_scale } else { 1.0 };
    if let Some(b) = saved.filter(|b| b.width >= 320 && b.height >= 240) {
        let min_w = (680.0 * os_s).round() as u32;
        let min_h = (520.0 * os_s).round() as u32;
        if b.has_position {
            return sanitize_window_bounds(b, min_w, min_h, work_x, work_y, work_w, work_h);
        }
        let clamped = sanitize_window_bounds(b, min_w, min_h, work_x, work_y, work_w, work_h);
        let margin = (12.0 * os_s).round() as i32;
        let x = (work_x + work_w - clamped.width as i32 - margin).max(work_x);
        let y = (work_y + work_h - clamped.height as i32 - margin).max(work_y);
        return WindowBounds {
            x,
            y,
            width: clamped.width,
            height: clamped.height,
            has_position: false,
        };
    }
    default_window_bounds_for_work_area(form, os_s, ui_scale, work_x, work_y, work_w, work_h)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelGridLayout {
    pub order: Vec<String>,
    pub tiles: HashMap<String, CardTileLayout>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiGlassConfig {
    pub dark_theme: bool,
    pub layout_mode: FormFactorMode,
    pub density_mode: DensityMode,
    pub ui_scale: f32,
    pub increase_contrast: bool,
    pub display_overrides: HashMap<String, DisplayOverride>,
    pub panel_layouts: HashMap<String, PanelGridLayout>,
    pub accent_preset: AccentPreset,
    pub backdrop_idx: usize,
    pub custom_backdrop_path: String,
    pub glass_tint: f32,
    pub glass_liquidity: f32,
    pub glass_liquid_cards: bool,
    pub glass_card_opacity: f32,
    pub glass_backdrop_opacity: f32,
    pub glass_shell_opacity: f32,
    pub glass_os_backdrop: OsBackdropMode,
    pub glass_desktop_lens: bool,
    pub glass_quality: QualityPreset,
    #[serde(default)]
    pub wallpaper_motion: WallpaperMotionMode,
    #[serde(default)]
    pub wallpaper_fps: WallpaperFpsPreset,
    #[serde(default)]
    pub wallpaper_detail: WallpaperDetailPreset,
    #[serde(default = "default_wallpaper_speed")]
    pub wallpaper_speed: f32,
    #[serde(default = "default_wallpaper_intensity")]
    pub wallpaper_intensity: f32,
    #[serde(default = "default_true_bool")]
    pub wallpaper_pause_unfocused: bool,
    #[serde(default = "default_true_bool")]
    pub wallpaper_pause_on_battery: bool,
    pub reduce_transparency: bool,
    pub reduce_motion: bool,
    pub always_on_top: bool,
    pub borderless_fullscreen: bool,
    pub fullscreen_hide_taskbar: bool,
    pub fullscreen_backdrop: FullscreenBackdropMode,
    pub window_bounds: Option<WindowBounds>,
    pub window_bounds_by_display: HashMap<String, WindowBounds>,
}

impl Default for UiGlassConfig {
    fn default() -> Self {
        let is_win = cfg!(target_os = "windows");
        Self {
            dark_theme: true,
            layout_mode: FormFactorMode::Auto,
            density_mode: DensityMode::Auto,
            ui_scale: 0.0,
            increase_contrast: false,
            display_overrides: HashMap::new(),
            panel_layouts: HashMap::new(),
            accent_preset: AccentPreset::Cyan,
            backdrop_idx: 0,
            custom_backdrop_path: String::new(),
            glass_tint: 0.18,
            glass_liquidity: 0.85,
            glass_liquid_cards: true,
            glass_card_opacity: 0.68,
            glass_backdrop_opacity: if is_win { 0.25 } else { 0.88 },
            glass_shell_opacity: 0.14,
            glass_os_backdrop: OsBackdropMode::Clear,
            glass_desktop_lens: is_win,
            glass_quality: QualityPreset::Auto,
            wallpaper_motion: WallpaperMotionMode::Auto,
            wallpaper_fps: WallpaperFpsPreset::Fps30,
            wallpaper_detail: WallpaperDetailPreset::Auto,
            wallpaper_speed: 1.0,
            wallpaper_intensity: 1.0,
            wallpaper_pause_unfocused: true,
            wallpaper_pause_on_battery: true,
            reduce_transparency: false,
            reduce_motion: false,
            always_on_top: false,
            borderless_fullscreen: false,
            fullscreen_hide_taskbar: true,
            fullscreen_backdrop: FullscreenBackdropMode::SystemWallpaper,
            window_bounds: None,
            window_bounds_by_display: HashMap::new(),
        }
    }
}

impl UiGlassConfig {
    pub fn preferred_window_bounds(&self, display_key: Option<&str>) -> Option<WindowBounds> {
        if let Some(key) = display_key
            && let Some(bounds) = self.window_bounds_by_display.get(key)
        {
            return Some(*bounds);
        }
        self.window_bounds
    }

    pub fn set_user_ui_scale(&mut self, display_key: &str, ui_scale: f32) {
        let normalized = if ui_scale <= 0.01 {
            0.0
        } else {
            ui_scale.clamp(0.75, 1.60)
        };
        self.ui_scale = normalized;
        if !display_key.is_empty() && display_key != "default" {
            let density = self
                .display_overrides
                .get(display_key)
                .map(|o| o.density)
                .unwrap_or(self.density_mode);
            self.display_overrides.insert(
                display_key.to_string(),
                DisplayOverride {
                    ui_scale: normalized,
                    density,
                },
            );
        }
    }

    pub fn set_user_density_mode(&mut self, display_key: &str, density: DensityMode) {
        self.density_mode = density;
        if !display_key.is_empty() && display_key != "default" {
            let ui_scale = self
                .display_overrides
                .get(display_key)
                .map(|o| o.ui_scale)
                .unwrap_or(self.ui_scale);
            self.display_overrides.insert(
                display_key.to_string(),
                DisplayOverride { ui_scale, density },
            );
        }
    }

    pub fn record_window_bounds(&mut self, display_key: Option<&str>, bounds: WindowBounds) {
        self.window_bounds = Some(bounds);
        if let Some(key) = display_key
            && !key.is_empty()
            && key != "default"
        {
            self.window_bounds_by_display
                .insert(key.to_string(), bounds);
        }
    }

    pub fn path() -> PathBuf {
        hrpc_hal::config_dir().join("ui_glass_config.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(cfg) = serde_json::from_str::<Self>(&raw)
        {
            return cfg;
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| format!("serialize config: {e}"))?;
        fs::write(&p, body).map_err(|e| format!("write config: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip() {
        let cfg = UiGlassConfig::default();
        let raw = serde_json::to_string(&cfg).unwrap();
        let back: UiGlassConfig = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.dark_theme, cfg.dark_theme);
        assert_eq!(back.layout_mode, cfg.layout_mode);
        assert_eq!(back.density_mode, cfg.density_mode);
        assert_eq!(back.accent_preset, cfg.accent_preset);
        assert_eq!(back.borderless_fullscreen, cfg.borderless_fullscreen);
        assert_eq!(back.fullscreen_hide_taskbar, cfg.fullscreen_hide_taskbar);
        assert_eq!(back.fullscreen_backdrop, cfg.fullscreen_backdrop);
    }

    #[test]
    fn form_factor_auto_resolves_across_devices() {
        let desk = resolve_effective_form_factor(
            FormFactorMode::Auto,
            "windows",
            &["desktop".into()],
            1100.0,
            false,
        );
        assert_eq!(desk.kind, FormFactor::Desktop);
        assert!(!desk.low_power_gpu);

        let tablet = resolve_effective_form_factor(
            FormFactorMode::Auto,
            "windows",
            &["portable-workstation".into(), "ai-director".into()],
            1100.0,
            false,
        );
        assert_eq!(tablet.kind, FormFactor::Tablet);
        assert!(tablet.low_power_gpu);

        let handheld = resolve_effective_form_factor(
            FormFactorMode::Auto,
            "linux",
            &["handheld".into(), "field-terminal".into()],
            1040.0,
            false,
        );
        assert_eq!(handheld.kind, FormFactor::Handheld);

        let gamescope = resolve_effective_form_factor(
            FormFactorMode::Auto,
            "linux",
            &[],
            1280.0,
            true,
        );
        assert_eq!(gamescope.kind, FormFactor::Handheld);
    }

    #[test]
    fn display_metrics_scales_4k_desktop_and_preserves_handheld() {
        let mut cfg = UiGlassConfig::default();
        let m4k = resolve_display_metrics(&cfg, FormFactor::Desktop, 2.0, (3840, 2160));
        assert_eq!(m4k.display_key, "3840x2160@200%");
        assert!((m4k.ui_scale - 1.12).abs() < 0.001);
        assert_eq!(m4k.density, EffectiveDensity::Compact);
        assert_eq!(m4k.body_size, 15.5);
        assert_eq!(m4k.columns(FormFactor::Desktop, 1200.0, 330.0, 3), 3);

        // Per-display override takes precedence
        cfg.display_overrides.insert(
            "3840x2160@200%".into(),
            DisplayOverride {
                ui_scale: 1.25,
                density: DensityMode::Balanced,
            },
        );
        let ov = resolve_display_metrics(&cfg, FormFactor::Desktop, 2.0, (3840, 2160));
        assert!((ov.ui_scale - 1.25).abs() < 0.001);
        assert_eq!(ov.density, EffectiveDensity::Balanced);
        assert_eq!(ov.control_height, 44.0);
        assert!(ov.is_touch());

        // Handheld / SteamOS remains spacious & 1-column with 48pt touch controls
        let hh = resolve_display_metrics(&UiGlassConfig::default(), FormFactor::Handheld, 1.0, (1920, 1080));
        assert_eq!(hh.density, EffectiveDensity::Spacious);
        assert!((hh.ui_scale - 1.0).abs() < 0.001);
        assert_eq!(hh.body_size, 16.0);
        assert_eq!(hh.control_height, 48.0);
        assert_eq!(hh.touch_target, 50.0);
        assert!(hh.is_touch());
        assert_eq!(hh.columns(FormFactor::Handheld, 1200.0, 330.0, 3), 1);
    }

    #[test]
    fn window_bounds_round_trip_and_sanitize() {
        let mut cfg = UiGlassConfig::default();
        let b = WindowBounds::new(120, 80, 1920, 1200);
        cfg.window_bounds = Some(b);
        cfg.window_bounds_by_display.insert("3840x2160@200%".into(), b);
        let raw = serde_json::to_string(&cfg).unwrap();
        let back: UiGlassConfig = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.preferred_window_bounds(Some("3840x2160@200%")), Some(b));
        assert_eq!(back.preferred_window_bounds(Some("other")), Some(b));

        // Legacy JSON without has_position defaults to true.
        let legacy_json = r#"{"x":10,"y":20,"width":1000,"height":700}"#;
        let legacy: WindowBounds = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy.has_position);

        // Tiny window gets clamped up to minimum; off-screen coordinates get pulled inside work area
        let tiny_offscreen = WindowBounds::new(5000, -200, 240, 180);
        let clean = sanitize_window_bounds(tiny_offscreen, 1360, 1040, 0, 0, 3840, 2100);
        assert_eq!(clean.width, 1360);
        assert_eq!(clean.height, 1040);
        assert_eq!(clean.x, 3840 - 1360);
        assert_eq!(clean.y, 0);
        assert!(clean.has_position);

        // Multi-monitor negative/secondary coordinates stay intact when inside work area
        let sec = WindowBounds::new(-1600, 100, 1400, 900);
        let clean_sec = sanitize_window_bounds(sec, 680, 520, -1920, 0, 1920, 1040);
        assert_eq!(clean_sec, sec);
    }

    #[test]
    fn default_window_bounds_scales_for_dpi_and_places_lower_right() {
        // 4K @ 200% with desktop auto scale 1.12 -> anchored lower-right with 24px margin
        let b4k = default_window_bounds_for_work_area(
            FormFactor::Desktop,
            2.0,
            1.12,
            0,
            0,
            3840,
            2100,
        );
        assert!(b4k.has_position);
        assert_eq!(b4k.x + b4k.width as i32, 3840 - 24);
        assert_eq!(b4k.y + b4k.height as i32, 2100 - 24);
        assert!(b4k.width >= 1360 && b4k.width <= 3840 - 48);
        assert!(b4k.height >= 1040 && b4k.height <= 2100 - 48);

        // 1080p @ 100% -> anchored lower-right with 12px margin
        let b1080 = default_window_bounds_for_work_area(
            FormFactor::Desktop,
            1.0,
            1.0,
            0,
            0,
            1920,
            1040,
        );
        assert_eq!(b1080.x + b1080.width as i32, 1920 - 12);
        assert_eq!(b1080.y + b1080.height as i32, 1040 - 12);
        assert_eq!(b1080.width, 1340);
        assert_eq!(b1080.height, 840);

        // 1440p @ 125% -> scales up cleanly and stays inside work area
        let b1440 = default_window_bounds_for_work_area(
            FormFactor::Desktop,
            1.25,
            1.0,
            0,
            0,
            2560,
            1392,
        );
        assert_eq!(b1440.x + b1440.width as i32, 2560 - 15);
        assert_eq!(b1440.y + b1440.height as i32, 1392 - 15);
        assert!(b1440.width > b1080.width);
        assert!(b1440.height > b1080.height);

        // Tablet @ 150%
        let btab = default_window_bounds_for_work_area(
            FormFactor::Tablet,
            1.5,
            1.0,
            0,
            0,
            2560,
            1540,
        );
        assert_eq!(btab.x + btab.width as i32, 2560 - 18);
        assert_eq!(btab.y + btab.height as i32, 1540 - 18);

        // Small 720p @ 100% stays clamped inside work area
        let b720 = default_window_bounds_for_work_area(
            FormFactor::Desktop,
            1.0,
            1.0,
            0,
            0,
            1280,
            680,
        );
        assert!(b720.x >= 0 && b720.y >= 0);
        assert!(b720.x + b720.width as i32 <= 1280);
        assert!(b720.y + b720.height as i32 <= 680);

        // Negative multi-monitor coordinates
        let bneg = default_window_bounds_for_work_area(
            FormFactor::Desktop,
            1.0,
            1.0,
            -1920,
            0,
            1920,
            1040,
        );
        assert_eq!(bneg.x + bneg.width as i32, -12);
        assert_eq!(bneg.y + bneg.height as i32, 1040 - 12);
    }

    #[test]
    fn resolve_restored_window_bounds_handles_saved_and_size_only() {
        let exact = WindowBounds::new(100, 120, 1500, 900);
        let r_exact = resolve_restored_window_bounds(
            Some(exact),
            FormFactor::Desktop,
            1.0,
            1.0,
            0,
            0,
            1920,
            1040,
        );
        assert_eq!(r_exact, exact);

        let wayland_size = WindowBounds::size_only(1200, 760);
        let r_wl = resolve_restored_window_bounds(
            Some(wayland_size),
            FormFactor::Desktop,
            1.0,
            1.0,
            0,
            0,
            1920,
            1040,
        );
        assert!(!r_wl.has_position);
        assert_eq!(r_wl.width, 1200);
        assert_eq!(r_wl.height, 760);
        assert_eq!(r_wl.x + r_wl.width as i32, 1920 - 12);
        assert_eq!(r_wl.y + r_wl.height as i32, 1040 - 12);

        let r_none = resolve_restored_window_bounds(
            None,
            FormFactor::Desktop,
            1.0,
            1.0,
            0,
            0,
            1920,
            1040,
        );
        assert!(r_none.has_position);
        assert_eq!(r_none.x + r_none.width as i32, 1920 - 12);
        assert_eq!(r_none.y + r_none.height as i32, 1040 - 12);
    }

    #[test]
    fn user_scale_and_density_updates_override_stale_display_override() {
        let mut cfg = UiGlassConfig::default();
        let key = "3840x2160@200%";
        cfg.display_overrides.insert(
            key.into(),
            DisplayOverride {
                ui_scale: 1.40,
                density: DensityMode::Spacious,
            },
        );

        // Changing scale must update stale override while preserving density.
        cfg.set_user_ui_scale(key, 0.95);
        let m1 = resolve_display_metrics(&cfg, FormFactor::Desktop, 2.0, (3840, 2160));
        assert!((m1.ui_scale - 0.95).abs() < 0.001);
        assert_eq!(m1.density, EffectiveDensity::Spacious);

        // Changing density must update stale override while preserving scale.
        cfg.set_user_density_mode(key, DensityMode::Compact);
        let m2 = resolve_display_metrics(&cfg, FormFactor::Desktop, 2.0, (3840, 2160));
        assert!((m2.ui_scale - 0.95).abs() < 0.001);
        assert_eq!(m2.density, EffectiveDensity::Compact);

        // Resetting to Auto (0.0) updates override so auto scale takes effect again.
        cfg.set_user_ui_scale(key, 0.0);
        let m3 = resolve_display_metrics(&cfg, FormFactor::Desktop, 2.0, (3840, 2160));
        assert!((m3.ui_scale - 1.12).abs() < 0.001);

        // Round-trip via JSON preserves user choices.
        let raw = serde_json::to_string(&cfg).unwrap();
        let back: UiGlassConfig = serde_json::from_str(&raw).unwrap();
        let m4 = resolve_display_metrics(&back, FormFactor::Desktop, 2.0, (3840, 2160));
        assert!((m4.ui_scale - 1.12).abs() < 0.001);
        assert_eq!(m4.density, EffectiveDensity::Compact);
    }

    #[test]
    fn capable_gpu_detection_gates_discrete_unified_handheld_and_software() {
        assert!(is_capable_gpu("NVIDIA GeForce RTX 5070 Ti", true, false, FormFactor::Desktop));
        assert!(is_capable_gpu("Apple M4", false, false, FormFactor::Desktop));
        assert!(is_capable_gpu("AMD Radeon 8060S Graphics", false, false, FormFactor::Tablet));
        assert!(is_capable_gpu("AMD Radeon 780M", false, false, FormFactor::Desktop));
        assert!(!is_capable_gpu("AMD Radeon 780M", false, false, FormFactor::Handheld));
        assert!(!is_capable_gpu("Microsoft Basic Render Driver", false, false, FormFactor::Desktop));
        assert!(!is_capable_gpu("llvmpipe (LLVM 18)", false, true, FormFactor::Desktop));
        assert!(!is_capable_gpu("Intel UHD Graphics 630", false, false, FormFactor::Desktop));
    }

    #[test]
    fn wallpaper_motion_respects_auto_battery_focus_reduce_motion_and_overrides() {
        let mut cfg = UiGlassConfig::default();

        // Discrete desktop defaults to active
        let rtx = resolve_wallpaper_motion(
            &cfg, FormFactor::Desktop, "RTX 5070 Ti", true, false, true, false, false, false,
        );
        assert!(rtx.enabled && rtx.animate_now && rtx.capable_gpu);
        assert_eq!(rtx.status_label, "Active");
        assert!((rtx.detail_level - 1.0).abs() < 0.01);

        // Handheld in Auto defaults to static off
        let hh = resolve_wallpaper_motion(
            &cfg, FormFactor::Handheld, "AMD Radeon 780M", false, false, true, false, false, false,
        );
        assert!(!hh.enabled && !hh.animate_now);
        assert_eq!(hh.status_label, "Static (Auto · Low-Power GPU)");

        // Explicit On overrides capable-GPU gate
        cfg.wallpaper_motion = WallpaperMotionMode::On;
        let hh_on = resolve_wallpaper_motion(
            &cfg, FormFactor::Handheld, "AMD Radeon 780M", false, false, true, false, false, false,
        );
        assert!(hh_on.enabled && hh_on.animate_now);

        // Unfocused, battery, and reduce motion pause cleanly
        let unfocus = resolve_wallpaper_motion(
            &cfg, FormFactor::Desktop, "RTX 5070 Ti", true, false, false, false, false, false,
        );
        assert!(unfocus.enabled && !unfocus.animate_now);
        assert_eq!(unfocus.status_label, "Paused (Unfocused)");

        let bat = resolve_wallpaper_motion(
            &cfg, FormFactor::Desktop, "RTX 5070 Ti", true, false, true, false, true, false,
        );
        assert!(bat.enabled && !bat.animate_now);
        assert_eq!(bat.status_label, "Paused (Battery)");

        cfg.reduce_motion = true;
        let rm = resolve_wallpaper_motion(
            &cfg, FormFactor::Desktop, "RTX 5070 Ti", true, false, true, false, false, false,
        );
        assert!(rm.enabled && !rm.animate_now);
        assert_eq!(rm.status_label, "Paused (Reduce Motion)");
        cfg.reduce_motion = false;

        // Low quality disables motion shader
        cfg.glass_quality = QualityPreset::Low;
        let low = resolve_wallpaper_motion(
            &cfg, FormFactor::Desktop, "RTX 5070 Ti", true, false, true, false, false, false,
        );
        assert!(!low.enabled && !low.animate_now);
        assert_eq!(low.status_label, "Static (Low Quality)");
        cfg.glass_quality = QualityPreset::Auto;

        // GPU throttling steps down Auto detail & FPS
        let thr = resolve_wallpaper_motion(
            &cfg, FormFactor::Desktop, "RTX 5070 Ti", true, false, true, false, false, true,
        );
        assert!(thr.enabled && thr.animate_now);
        assert_eq!(thr.status_label, "Throttled (Eco)");
        assert!(thr.target_fps <= 15.0 && thr.detail_level <= 0.56);
    }
}
