use super::{DesktopLensFrame, PlatformCapabilities};
use crate::config::{FormFactor, OsBackdropMode, WindowBounds};
use rust_glass::winit::window::Window;
use rust_glass::Waker;
use std::sync::Arc;

pub struct PlatformHost;

impl PlatformHost {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    pub fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities {
            supports_os_backdrop: false,
            supports_desktop_lens: false,
            supports_native_file_picker: false,
            supports_native_borderless_fullscreen: false,
            supports_taskbar_hide: false,
            supports_desktop_wallpaper: false,
            uses_left_stoplight_controls: false,
        }
    }

    pub fn attach_window(&self, _window: &Window) {}

    pub fn restore_window_bounds(
        &self,
        _window: &Window,
        saved: Option<WindowBounds>,
        _form: FormFactor,
        _ui_scale: f32,
    ) -> Option<WindowBounds> {
        saved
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
        None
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
    true
}

pub fn pick_image_file() -> Option<String> {
    None
}

pub fn ensure_tray_running() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let tray = dir.join("hrpc-tray");
        if tray.exists() {
            let _ = std::process::Command::new(tray).spawn();
        }
    }
}
