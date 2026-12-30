//! Strict OS-specific window/compositor/lens isolation boundary.
//!
//! Core UI logic reads `PlatformCapabilities` and calls `PlatformHost` methods
//! without any OS-specific conditionals or Win32/Wayland/Metal types.

#[cfg(not(target_os = "windows"))]
mod generic;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(not(target_os = "windows"))]
use generic as imp;
#[cfg(target_os = "windows")]
use windows as imp;

pub use imp::{ensure_tray_running, pick_image_file, single_instance_or_focus, PlatformHost};

#[derive(Debug, Clone, Copy, Default)]
pub struct PlatformCapabilities {
    pub supports_os_backdrop: bool,
    pub supports_desktop_lens: bool,
    pub supports_native_file_picker: bool,
}

#[derive(Debug, Clone)]
pub struct DesktopLensFrame {
    pub w: u32,
    pub h: u32,
    pub cap_x: i32,
    pub cap_y: i32,
    pub cap_w: i32,
    pub cap_h: i32,
    pub bgra: Vec<u8>,
}
