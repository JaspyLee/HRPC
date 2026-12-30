use rust_glass::{Color, Quality};
use serde::{Deserialize, Serialize};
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
            "handheld" | "ally" | "bazzite" => FormFactorMode::Handheld,
            _ => FormFactorMode::Auto,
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
    pub control_height: f32,
    pub spacing: f32,
    pub poll_interval_ms: u64,
    pub low_power_gpu: bool,
    pub compact_columns: bool,
}

impl EffectiveFormFactor {
    pub fn from_kind(kind: FormFactor, screen_w: f32) -> Self {
        match kind {
            FormFactor::Desktop => Self {
                kind,
                control_height: 34.0,
                spacing: 10.0,
                poll_interval_ms: 1500,
                low_power_gpu: false,
                compact_columns: screen_w < 780.0,
            },
            FormFactor::Tablet => Self {
                kind,
                control_height: 40.0,
                spacing: 12.0,
                poll_interval_ms: 2500,
                low_power_gpu: true,
                compact_columns: screen_w < 820.0,
            },
            FormFactor::Handheld => Self {
                kind,
                control_height: 44.0,
                spacing: 12.0,
                poll_interval_ms: 3500,
                low_power_gpu: true,
                compact_columns: screen_w < 900.0,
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
            if has_tag("handheld") || (os.eq_ignore_ascii_case("linux") && (gamescope_env || screen_w <= 960.0)) {
                FormFactor::Handheld
            } else if has_tag("portable-workstation") || has_tag("tablet") || has_tag("hybrid") {
                FormFactor::Tablet
            } else if screen_w <= 860.0 {
                FormFactor::Tablet
            } else {
                FormFactor::Desktop
            }
        }
    };
    EffectiveFormFactor::from_kind(kind, screen_w)
}

pub fn has_handheld_session_env() -> bool {
    std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
        || std::env::var_os("SteamDeck").is_some()
        || std::env::var_os("STEAM_GAMEPADUI").is_some()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiGlassConfig {
    pub dark_theme: bool,
    pub layout_mode: FormFactorMode,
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
    pub reduce_transparency: bool,
    pub reduce_motion: bool,
    pub always_on_top: bool,
}

impl Default for UiGlassConfig {
    fn default() -> Self {
        let is_win = cfg!(target_os = "windows");
        Self {
            dark_theme: true,
            layout_mode: FormFactorMode::Auto,
            accent_preset: AccentPreset::Cyan,
            backdrop_idx: 0,
            custom_backdrop_path: String::new(),
            glass_tint: 0.18,
            glass_liquidity: 0.85,
            glass_liquid_cards: true,
            glass_card_opacity: 0.56,
            glass_backdrop_opacity: if is_win { 0.25 } else { 0.88 },
            glass_shell_opacity: 0.14,
            glass_os_backdrop: OsBackdropMode::Clear,
            glass_desktop_lens: is_win,
            glass_quality: QualityPreset::Auto,
            reduce_transparency: false,
            reduce_motion: false,
            always_on_top: false,
        }
    }
}

impl UiGlassConfig {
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
        assert_eq!(back.accent_preset, cfg.accent_preset);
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
        assert_eq!(handheld.control_height, 44.0);

        let gamescope = resolve_effective_form_factor(
            FormFactorMode::Auto,
            "linux",
            &[],
            1280.0,
            true,
        );
        assert_eq!(gamescope.kind, FormFactor::Handheld);
    }
}
