//! Shared Linux / Bazzite / SteamOS / KDE Plasma environment detection and system helpers.
//!
//! Pure-Rust with zero extra crate dependencies so both Desktop (`pc-i7-8700-4060`)
//! and Handheld (`rog-ally-x`, Desktop Mode + SteamOS/Gamescope Gaming Mode) nodes
//! share consistent session detection, session switching, immutable update checks,
//! and suspend coordination.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const OSTREE_CACHE_TTL: Duration = Duration::from_secs(300);

static OSTREE_UPDATE_CACHE: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxSessionKind {
    DesktopPlasma,
    DesktopGnome,
    DesktopOther,
    SteamOsGamescope,
    Headless,
}

impl LinuxSessionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DesktopPlasma => "desktop_plasma",
            Self::DesktopGnome => "desktop_gnome",
            Self::DesktopOther => "desktop_other",
            Self::SteamOsGamescope => "steamos_gamescope",
            Self::Headless => "headless",
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::DesktopPlasma => "KDE Plasma",
            Self::DesktopGnome => "GNOME",
            Self::DesktopOther => "Desktop",
            Self::SteamOsGamescope => "Gaming Mode (Gamescope)",
            Self::Headless => "Headless",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsReleaseFields {
    pub id: String,
    pub name: String,
    pub pretty_name: String,
    pub version: String,
    pub variant: String,
    pub variant_id: String,
    pub image_id: String,
    pub ostree_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BazziteEnvInfo {
    pub os_id: String,
    pub pretty_name: String,
    pub variant_id: String,
    pub image_id: String,
    pub ostree_version: String,
    pub is_bazzite: bool,
    pub is_steamos: bool,
    pub is_immutable: bool,
    pub session_kind: LinuxSessionKind,
    pub in_gamescope: bool,
    pub has_session_switch: bool,
    pub can_switch_to_gamemode: bool,
    pub can_switch_to_desktop: bool,
    pub has_ujust: bool,
    pub has_rpm_ostree: bool,
    pub has_bootc: bool,
    pub can_suspend: bool,
    pub pending_update: Option<String>,
}

fn unquote_os_release(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

pub fn parse_os_release(raw: &str) -> OsReleaseFields {
    let mut fields = OsReleaseFields::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let val = unquote_os_release(v);
        match k.trim() {
            "ID" => fields.id = val,
            "NAME" => fields.name = val,
            "PRETTY_NAME" => fields.pretty_name = val,
            "VERSION" => fields.version = val,
            "VARIANT" => fields.variant = val,
            "VARIANT_ID" => fields.variant_id = val,
            "IMAGE_ID" => fields.image_id = val,
            "OSTREE_VERSION" => fields.ostree_version = val,
            _ => {}
        }
    }
    fields
}

pub fn read_os_release() -> OsReleaseFields {
    let raw = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    parse_os_release(&raw)
}

pub fn detect_session_from(
    env_gamescope: bool,
    env_gamepadui: bool,
    env_steamdeck: bool,
    xdg_desktop: Option<&str>,
    has_display: bool,
    gamescope_proc: bool,
    plasma_proc: bool,
) -> LinuxSessionKind {
    if env_gamescope || env_gamepadui || (gamescope_proc && !plasma_proc) {
        return LinuxSessionKind::SteamOsGamescope;
    }
    if let Some(d) = xdg_desktop {
        let lower = d.to_ascii_lowercase();
        if lower.contains("kde") || lower.contains("plasma") {
            return LinuxSessionKind::DesktopPlasma;
        }
        if lower.contains("gnome") {
            return LinuxSessionKind::DesktopGnome;
        }
    }
    if plasma_proc {
        return LinuxSessionKind::DesktopPlasma;
    }
    if has_display {
        return LinuxSessionKind::DesktopOther;
    }
    if env_steamdeck && !plasma_proc {
        return LinuxSessionKind::SteamOsGamescope;
    }
    LinuxSessionKind::Headless
}

fn scan_session_procs() -> (bool, bool) {
    let mut gamescope = false;
    let mut plasma = false;
    let Ok(entries) = fs::read_dir("/proc") else {
        return (false, false);
    };
    for entry in entries.flatten() {
        let Ok(comm) = fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        let lower = comm.trim().to_ascii_lowercase();
        if lower == "gamescope-session"
            || lower == "gamescope-wl"
            || lower == "gamescope-session-plus"
        {
            gamescope = true;
        } else if lower == "plasmashell" {
            plasma = true;
        }
        if gamescope && plasma {
            break;
        }
    }
    (gamescope, plasma)
}

pub fn detect_session_kind() -> LinuxSessionKind {
    let env_gamescope = std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some();
    let env_gamepadui = std::env::var_os("STEAM_GAMEPADUI").is_some();
    let env_steamdeck = std::env::var_os("SteamDeck").is_some()
        || std::env::var_os("STEAM_DECK").is_some();
    let xdg_desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let has_display = std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some();
    let (gamescope_proc, plasma_proc) = scan_session_procs();
    detect_session_from(
        env_gamescope,
        env_gamepadui,
        env_steamdeck,
        xdg_desktop.as_deref(),
        has_display,
        gamescope_proc,
        plasma_proc,
    )
}

pub fn is_gamescope_session() -> bool {
    detect_session_kind() == LinuxSessionKind::SteamOsGamescope
}

fn command_exists(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(bin).is_file())
}

pub fn has_session_switch_tool() -> bool {
    command_exists("steamosctl")
        || command_exists("steamos-session-select")
        || command_exists("bazzite-session-select")
}

pub fn switch_session_to_desktop(session: &str) -> Result<String, String> {
    let sess = if session.trim().is_empty() {
        "plasma.desktop"
    } else {
        session.trim()
    };
    if command_exists("steamosctl")
        && let Ok(out) = Command::new("steamosctl")
            .args(["switch-to-desktop-mode", sess])
            .output()
        && out.status.success()
    {
        return Ok(format!("switched to {sess} via steamosctl"));
    }
    if command_exists("steamos-session-select") {
        let out = Command::new("steamos-session-select")
            .arg("plasma")
            .output()
            .map_err(|e| format!("steamos-session-select: {e}"))?;
        if out.status.success() {
            return Ok("switched to plasma via steamos-session-select".into());
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if command_exists("bazzite-session-select") {
        let out = Command::new("bazzite-session-select")
            .arg("plasma")
            .output()
            .map_err(|e| format!("bazzite-session-select: {e}"))?;
        if out.status.success() {
            return Ok("switched to plasma via bazzite-session-select".into());
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Err("no session switcher found (steamosctl / steamos-session-select / bazzite-session-select)".into())
}

pub fn switch_session_to_gamemode() -> Result<String, String> {
    if command_exists("steamosctl")
        && let Ok(out) = Command::new("steamosctl")
            .arg("switch-to-game-mode")
            .output()
        && out.status.success()
    {
        return Ok("switched to gamescope via steamosctl".into());
    }
    if command_exists("steamos-session-select") {
        let out = Command::new("steamos-session-select")
            .arg("gamescope")
            .output()
            .map_err(|e| format!("steamos-session-select: {e}"))?;
        if out.status.success() {
            return Ok("switched to gamescope via steamos-session-select".into());
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if command_exists("bazzite-session-select") {
        let out = Command::new("bazzite-session-select")
            .arg("steam")
            .output()
            .map_err(|e| format!("bazzite-session-select: {e}"))?;
        if out.status.success() {
            return Ok("switched to steam/gamescope via bazzite-session-select".into());
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Err("no session switcher found (steamosctl / steamos-session-select / bazzite-session-select)".into())
}

fn extract_json_string_field(obj: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = obj.find(&needle)?;
    let rest = obj[idx + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn json_bool_field(obj: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let idx = obj.find(&needle)?;
    let rest = obj[idx + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// Scans `rpm-ostree status --json` output without pulling in `serde_json`.
/// Returns the version (or container ref) of the first `"staged": true` deployment, if any.
pub fn parse_rpm_ostree_staged(raw_json: &str) -> Option<String> {
    let arr_key = raw_json.find("\"deployments\"")?;
    let arr_start = raw_json[arr_key..].find('[')? + arr_key + 1;
    let slice = &raw_json[arr_start..];

    let mut depth = 0usize;
    let mut obj_start: Option<usize> = None;
    let mut in_str = false;
    let mut escaped = false;

    for (i, ch) in slice.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => {
                if depth == 0 {
                    obj_start = Some(i);
                }
                depth += 1;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(start) = obj_start.take()
                {
                    let obj = &slice[start..=i];
                    if json_bool_field(obj, "staged") == Some(true) {
                        let version = extract_json_string_field(obj, "version")
                            .or_else(|| extract_json_string_field(obj, "base-version"))
                            .or_else(|| extract_json_string_field(obj, "container-image-reference"))
                            .filter(|s| !s.trim().is_empty());
                        return version.or_else(|| Some("staged update ready".into()));
                    }
                }
            }
            ']' if depth == 0 => break,
            _ => {}
        }
    }
    None
}

pub fn query_pending_ostree_update() -> Option<String> {
    if let Ok(guard) = OSTREE_UPDATE_CACHE.lock()
        && let Some((ts, ref cached)) = *guard
        && ts.elapsed() < OSTREE_CACHE_TTL
    {
        return cached.clone();
    }

    let result = if command_exists("rpm-ostree") && Path::new("/run/ostree-booted").exists() {
        Command::new("rpm-ostree")
            .args(["status", "--json"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_rpm_ostree_staged(&String::from_utf8_lossy(&o.stdout)))
    } else {
        None
    };

    if let Ok(mut guard) = OSTREE_UPDATE_CACHE.lock() {
        *guard = Some((Instant::now(), result.clone()));
    }
    result
}

pub fn can_suspend() -> bool {
    fs::read_to_string("/sys/power/state")
        .ok()
        .map(|s| s.split_whitespace().any(|tok| tok == "mem" || tok == "freeze"))
        .unwrap_or(false)
}

pub fn trigger_system_suspend() -> Result<String, String> {
    if command_exists("busctl") {
        let out = Command::new("busctl")
            .args([
                "call",
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
                "Suspend",
                "b",
                "false",
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            return Ok("suspend initiated via logind".into());
        }
    }
    let out = Command::new("systemctl")
        .arg("suspend")
        .output()
        .map_err(|e| format!("systemctl suspend: {e}"))?;
    if out.status.success() {
        Ok("suspend initiated via systemctl".into())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn detect_env() -> BazziteEnvInfo {
    let osr = read_os_release();
    let id_l = osr.id.to_ascii_lowercase();
    let is_bazzite = id_l == "bazzite";
    let is_steamos = id_l == "steamos";
    let is_immutable = Path::new("/run/ostree-booted").exists() || is_bazzite || is_steamos;
    let session_kind = detect_session_kind();
    let in_gamescope = session_kind == LinuxSessionKind::SteamOsGamescope;
    let has_session_switch = has_session_switch_tool();
    let pretty_name = if !osr.pretty_name.is_empty() {
        osr.pretty_name
    } else if !osr.name.is_empty() {
        osr.name
    } else {
        "Linux".into()
    };

    BazziteEnvInfo {
        os_id: osr.id,
        pretty_name,
        variant_id: osr.variant_id,
        image_id: osr.image_id,
        ostree_version: osr.ostree_version,
        is_bazzite,
        is_steamos,
        is_immutable,
        session_kind,
        in_gamescope,
        has_session_switch,
        can_switch_to_gamemode: !in_gamescope && has_session_switch,
        can_switch_to_desktop: in_gamescope && has_session_switch,
        has_ujust: command_exists("ujust"),
        has_rpm_ostree: command_exists("rpm-ostree"),
        has_bootc: command_exists("bootc"),
        can_suspend: can_suspend(),
        pending_update: query_pending_ostree_update(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_os_release_bazzite_desktop_and_deck() {
        let desktop = r#"
NAME="Bazzite"
ID=bazzite
PRETTY_NAME="Bazzite"
VARIANT="KDE"
VARIANT_ID=bazzite-nvidia-open
OSTREE_VERSION='45.20261228'
IMAGE_ID="bazzite-nvidia-open-45.20261228"
"#;
        let f = parse_os_release(desktop);
        assert_eq!(f.id, "bazzite");
        assert_eq!(f.variant_id, "bazzite-nvidia-open");
        assert_eq!(f.ostree_version, "45.20261228");
        assert_eq!(f.image_id, "bazzite-nvidia-open-45.20261228");

        let deck = "ID=bazzite\nVARIANT_ID=bazzite-deck-gnome\nPRETTY_NAME=\"Bazzite Deck\"\n";
        let fd = parse_os_release(deck);
        assert_eq!(fd.id, "bazzite");
        assert_eq!(fd.variant_id, "bazzite-deck-gnome");

        let steamos = "ID=steamos\nNAME=\"SteamOS\"\nVERSION=\"3.6\"\n";
        let fs = parse_os_release(steamos);
        assert_eq!(fs.id, "steamos");
        assert_eq!(fs.version, "3.6");
    }

    #[test]
    fn detect_session_covers_desktop_ally_gamescope_and_headless() {
        assert_eq!(
            detect_session_from(false, false, false, Some("KDE"), true, false, true),
            LinuxSessionKind::DesktopPlasma
        );
        // Ally X inside hrpc-edge.service (no GUI env vars, gamescope running, no plasma)
        assert_eq!(
            detect_session_from(false, false, false, None, false, true, false),
            LinuxSessionKind::SteamOsGamescope
        );
        // Ally X in Desktop Mode (SteamDeck env set, plasmashell running)
        assert_eq!(
            detect_session_from(false, false, true, Some("KDE"), true, false, true),
            LinuxSessionKind::DesktopPlasma
        );
        assert_eq!(
            detect_session_from(true, false, true, None, true, true, false),
            LinuxSessionKind::SteamOsGamescope
        );
        assert_eq!(
            detect_session_from(false, false, false, Some("GNOME"), true, false, false),
            LinuxSessionKind::DesktopGnome
        );
        assert_eq!(
            detect_session_from(false, false, false, Some("sway"), true, false, false),
            LinuxSessionKind::DesktopOther
        );
        assert_eq!(
            detect_session_from(false, false, false, None, false, false, false),
            LinuxSessionKind::Headless
        );
    }

    #[test]
    fn parse_rpm_ostree_staged_detects_staged_only() {
        let none_staged = r#"{
            "deployments": [
                { "booted": true, "staged": false, "version": "45.20261228" },
                { "booted": false, "staged": false, "version": "45.20261220" }
            ]
        }"#;
        assert_eq!(parse_rpm_ostree_staged(none_staged), None);

        let with_staged = r#"{
            "deployments": [
                { "staged": true, "booted": false, "version": "45.20261230" },
                { "booted": true, "staged": false, "version": "45.20261228" }
            ]
        }"#;
        assert_eq!(
            parse_rpm_ostree_staged(with_staged).as_deref(),
            Some("45.20261230")
        );
    }
}
