use super::{DesktopLensFrame, PlatformCapabilities};
use crate::config::{
    has_handheld_session_env, resolve_restored_window_bounds, FormFactor, OsBackdropMode,
    WindowBounds,
};
use rust_glass::winit::window::Window;
use rust_glass::Waker;
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

static SINGLE_INSTANCE_LOCK: OnceLock<File> = OnceLock::new();

fn command_exists(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(bin).is_file())
}

fn is_decodable_wallpaper(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "bmp" | "gif"
            )
        })
        .unwrap_or(false)
}

fn normalize_wallpaper_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('\'').trim_matches('"');
    let unprefixed = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let decoded = unprefixed.replace("%20", " ");
    let path = PathBuf::from(&decoded);
    if is_decodable_wallpaper(&path) {
        return Some(decoded);
    }
    if path.is_dir() {
        let images_dir = path.join("contents").join("images");
        if let Ok(entries) = std::fs::read_dir(images_dir) {
            for entry in entries.flatten() {
                let candidate = entry.path();
                if is_decodable_wallpaper(&candidate) {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

fn detect_desktop_wallpaper_path() -> Option<String> {
    // 1. KDE Plasma (Bazzite Deck / Kinoite Desktop Mode)
    let kde_cfg = hrpc_hal::config_dir()
        .parent()
        .map(|p| p.join("plasma-org.kde.plasma.desktop-appletsrc"))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/plasma-org.kde.plasma.desktop-appletsrc")));
    if let Some(cfg_path) = kde_cfg
        && let Ok(text) = std::fs::read_to_string(cfg_path)
    {
        for line in text.lines() {
            if let Some(val) = line.trim().strip_prefix("Image=")
                && let Some(valid) = normalize_wallpaper_uri(val)
            {
                return Some(valid);
            }
        }
    }

    // 2. GNOME / gsettings
    if command_exists("gsettings") {
        for key in ["picture-uri-dark", "picture-uri"] {
            if let Ok(out) = Command::new("gsettings")
                .args(["get", "org.gnome.desktop.background", key])
                .output()
                && out.status.success()
            {
                let s = String::from_utf8_lossy(&out.stdout);
                if let Some(valid) = normalize_wallpaper_uri(&s) {
                    return Some(valid);
                }
            }
        }
    }
    None
}

pub struct PlatformHost {
    has_file_picker: bool,
    wallpaper_path: Option<String>,
}

impl PlatformHost {
    pub fn new() -> Arc<Self> {
        let has_file_picker = command_exists("kdialog") || command_exists("zenity");
        let wallpaper_path = detect_desktop_wallpaper_path();
        Arc::new(Self {
            has_file_picker,
            wallpaper_path,
        })
    }

    pub fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities {
            supports_os_backdrop: false,
            supports_desktop_lens: false,
            supports_native_file_picker: self.has_file_picker,
            supports_native_borderless_fullscreen: false,
            supports_taskbar_hide: false,
            supports_desktop_wallpaper: self.wallpaper_path.is_some(),
            uses_left_stoplight_controls: false,
        }
    }

    pub fn attach_window(&self, _window: &Window) {}

    pub fn restore_window_bounds(
        &self,
        window: &Window,
        saved: Option<WindowBounds>,
        form: FormFactor,
        ui_scale: f32,
    ) -> Option<WindowBounds> {
        let m = window.current_monitor().or_else(|| window.primary_monitor())?;
        let scale = window.scale_factor().max(1.0) as f32;
        let (msz, mpos) = (m.size(), m.position());
        let panel_reserve = (48.0 * scale).round() as i32;
        let work_w = (msz.width as i32).max(400);
        let work_h = (msz.height as i32 - panel_reserve).max(320);
        let clean = resolve_restored_window_bounds(
            saved, form, scale, ui_scale, mpos.x, mpos.y, work_w, work_h,
        );
        let _ = window.request_inner_size(rust_glass::winit::dpi::PhysicalSize::new(
            clean.width,
            clean.height,
        ));
        window.set_outer_position(rust_glass::winit::dpi::PhysicalPosition::new(
            clean.x,
            clean.y,
        ));
        Some(clean)
    }

    pub fn current_window_bounds(&self) -> Option<WindowBounds> {
        None
    }

    pub fn attach_waker(&self, _waker: Option<Waker>) {}

    pub fn apply_os_backdrop(&self, _mode: OsBackdropMode, _dark: bool) {}

    pub fn set_always_on_top(&self, _topmost: bool) {}

    pub fn set_borderless_fullscreen(&self, _enabled: bool, _topmost: bool) {}

    pub fn set_taskbar_hidden(&self, _hide: bool) {}

    pub fn is_window_minimized(&self) -> bool {
        false
    }

    pub fn desktop_wallpaper_path(&self) -> Option<String> {
        self.wallpaper_path.clone()
    }

    pub fn sync_desktop_lens(&self, _enabled: bool) -> bool {
        false
    }

    pub fn take_lens_frame(&self) -> Option<DesktopLensFrame> {
        None
    }

    pub fn client_screen_rect(&self) -> Option<(i32, i32, i32, i32)> {
        None
    }

    pub fn notify_window_moved(&self) {}

    pub fn shutdown(&self) {}
}

pub fn single_instance_or_focus() -> bool {
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;

    let lock_path = hrpc_hal::runtime_dir().join("hrpc-ui-glass.lock");
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(file) = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return true;
    };

    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if rc != 0 {
        return false;
    }
    let _ = SINGLE_INSTANCE_LOCK.set(file);
    true
}

pub fn pick_image_file() -> Option<String> {
    if command_exists("kdialog") {
        let out = Command::new("kdialog")
            .args([
                "--getopenfilename",
                ".",
                "*.png *.jpg *.jpeg *.bmp|Image Files",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
        return None;
    }
    if command_exists("zenity") {
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Select Liquid Glass Backdrop Image",
                "--file-filter=Images | *.png *.jpg *.jpeg *.bmp",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
    }
    None
}

pub fn ensure_tray_running() {
    // Keep SteamOS / Gamescope Gaming Mode clean without spawning a desktop tray icon.
    if has_handheld_session_env() {
        return;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let tray = dir.join("hrpc-tray");
        if tray.exists() {
            let already_running = std::fs::read_dir("/proc")
                .ok()
                .map(|entries| {
                    entries.flatten().any(|e| {
                        std::fs::read_to_string(e.path().join("comm"))
                            .map(|c| c.trim() == "hrpc-tray")
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if !already_running {
                let _ = Command::new(tray).spawn();
            }
        }
    }
}
