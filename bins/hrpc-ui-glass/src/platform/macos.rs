use super::{DesktopLensFrame, PlatformCapabilities};
use crate::config::{resolve_restored_window_bounds, FormFactor, OsBackdropMode, WindowBounds};
use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rust_glass::winit::window::Window;
use rust_glass::Waker;
use std::ffi::{c_char, c_void};
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

static SINGLE_INSTANCE_LOCK: OnceLock<File> = OnceLock::new();

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}
#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

pub struct PlatformHost {
    ns_window: AtomicUsize,
}

impl PlatformHost {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            ns_window: AtomicUsize::new(0),
        })
    }

    pub fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities {
            supports_os_backdrop: false,
            supports_desktop_lens: false,
            supports_native_file_picker: true,
            supports_native_borderless_fullscreen: false,
            supports_taskbar_hide: false,
            supports_desktop_wallpaper: false,
            uses_left_stoplight_controls: true,
        }
    }

    pub fn attach_window(&self, window: &Window) {
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::AppKit(appkit) = handle.as_raw()
        {
            let ns_view = appkit.ns_view.as_ptr();
            if !ns_view.is_null() {
                unsafe {
                    let msg_ptr0: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                        std::mem::transmute(objc_msgSend as *const ());
                    let ns_win = msg_ptr0(ns_view, sel_registerName(c"window".as_ptr()));
                    if !ns_win.is_null() {
                        self.ns_window.store(ns_win as usize, Ordering::Relaxed);
                    }
                }
            }
        }
    }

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
        let menu_reserve = (28.0 * scale).round() as i32;
        let dock_reserve = (72.0 * scale).round() as i32;
        let work_y = mpos.y + menu_reserve;
        let work_w = (msz.width as i32).max(400);
        let work_h = (msz.height as i32 - menu_reserve - dock_reserve).max(320);
        let clean = resolve_restored_window_bounds(
            saved, form, scale, ui_scale, mpos.x, work_y, work_w, work_h,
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

    pub fn set_always_on_top(&self, topmost: bool) {
        let ptr = self.ns_window.load(Ordering::Relaxed) as *mut c_void;
        if ptr.is_null() {
            return;
        }
        // NSFloatingWindowLevel = 3, NSNormalWindowLevel = 0.
        let level: isize = if topmost { 3 } else { 0 };
        unsafe {
            let msg_set_level: extern "C" fn(*mut c_void, *mut c_void, isize) =
                std::mem::transmute(objc_msgSend as *const ());
            msg_set_level(ptr, sel_registerName(c"setLevel:".as_ptr()), level);
        }
    }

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

    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return false;
    }
    let _ = SINGLE_INSTANCE_LOCK.set(file);
    true
}

pub fn pick_image_file() -> Option<String> {
    let out = Command::new("osascript")
        .args([
            "-e",
            "POSIX path of (choose file with prompt \"Select Liquid Glass Backdrop Image\" of type {\"public.image\"})",
        ])
        .output()
        .ok()?;
    if out.status.success() {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !p.is_empty() {
            return Some(p);
        }
    }
    None
}

pub fn ensure_tray_running() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let tray = dir.join("hrpc-tray");
        if tray.exists() {
            let _ = Command::new(tray).spawn();
        }
    }
}
