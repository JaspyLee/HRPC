use super::{DesktopLensFrame, PlatformCapabilities};
use crate::config::{sanitize_window_bounds, OsBackdropMode, WindowBounds};
use parking_lot::Mutex;
use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rust_glass::winit::window::Window;
use rust_glass::Waker;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMNCRP_ENABLED,
    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWCP_ROUND, DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush,
    GetDC, GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, ReleaseDC, SelectObject,
    SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, COLORONCOLOR,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Shell::{ITaskbarList2, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClientRect, GetSystemMetrics, GetWindowRect, IsIconic, SetForegroundWindow,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, SystemParametersInfoW, HWND_NOTOPMOST,
    HWND_TOP, HWND_TOPMOST, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SPI_GETDESKWALLPAPER, SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

pub const WINDOW_TITLE: &str = "HRPC Liquid Glass";

pub struct PlatformHost {
    hwnd: AtomicIsize,
    waker: Mutex<Option<Waker>>,
    lens_frame: Mutex<Option<DesktopLensFrame>>,
    lens_enabled: AtomicBool,
    lens_wake: Arc<(StdMutex<bool>, Condvar)>,
    stop: Arc<AtomicBool>,
    saved_window_rect: Mutex<Option<RECT>>,
    fullscreen_active: AtomicBool,
}

impl PlatformHost {
    pub fn new() -> Arc<Self> {
        let host = Arc::new(Self {
            hwnd: AtomicIsize::new(0),
            waker: Mutex::new(None),
            lens_frame: Mutex::new(None),
            lens_enabled: AtomicBool::new(false),
            lens_wake: Arc::new((StdMutex::new(false), Condvar::new())),
            stop: Arc::new(AtomicBool::new(false)),
            saved_window_rect: Mutex::new(None),
            fullscreen_active: AtomicBool::new(false),
        });
        host.start_lens_thread();
        host
    }

    pub fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities {
            supports_os_backdrop: true,
            supports_desktop_lens: true,
            supports_native_file_picker: true,
            supports_native_borderless_fullscreen: true,
            supports_taskbar_hide: true,
            supports_desktop_wallpaper: true,
            uses_left_stoplight_controls: false,
        }
    }

    fn resolve_hwnd(&self) -> Option<HWND> {
        let raw = self.hwnd.load(Ordering::Relaxed);
        if raw != 0 {
            Some(HWND(raw as *mut c_void))
        } else {
            None
        }
    }

    pub fn attach_window(&self, window: &Window) {
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            self.hwnd.store(win32.hwnd.get(), Ordering::Relaxed);
        }
    }

    pub fn restore_window_bounds(&self, window: &Window, saved: Option<WindowBounds>) {
        let Some(hwnd) = self.resolve_hwnd() else {
            return;
        };
        let scale = window.scale_factor().max(1.0);
        let min_w = (680.0 * scale).round() as u32;
        let min_h = (520.0 * scale).round() as u32;

        unsafe {
            if let Some(b) = saved.filter(|b| b.width >= 320 && b.height >= 240) {
                let target_rc = RECT {
                    left: b.x,
                    top: b.y,
                    right: b.x + b.width as i32,
                    bottom: b.y + b.height as i32,
                };
                let mon = MonitorFromRect(&target_rc, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let work = if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    mi.rcWork
                } else {
                    let mut w = RECT::default();
                    let _ = SystemParametersInfoW(
                        SPI_GETWORKAREA,
                        0,
                        Some((&mut w as *mut RECT).cast()),
                        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                    );
                    w
                };
                let work_w = (work.right - work.left).max(400);
                let work_h = (work.bottom - work.top).max(320);
                let clean = sanitize_window_bounds(
                    b,
                    min_w,
                    min_h,
                    work.left,
                    work.top,
                    work_w,
                    work_h,
                );
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    clean.x,
                    clean.y,
                    clean.width as i32,
                    clean.height as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                *self.saved_window_rect.lock() = Some(RECT {
                    left: clean.x,
                    top: clean.y,
                    right: clean.x + clean.width as i32,
                    bottom: clean.y + clean.height as i32,
                });
                return;
            }

            let mut work = RECT::default();
            let mut win = RECT::default();
            if SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
                && GetWindowRect(hwnd, &mut win).is_ok()
            {
                let work_w = (work.right - work.left).max(400);
                let work_h = (work.bottom - work.top).max(320);
                let max_w = (work_w - 24).max(320);
                let max_h = (work_h - 24).max(240);
                let win_w = (win.right - win.left).clamp((min_w as i32).min(max_w), max_w);
                let win_h = (win.bottom - win.top).clamp((min_h as i32).min(max_h), max_h);
                let margin = 12;
                let x = (work.right - win_w - margin).max(work.left);
                let y = (work.bottom - win_h - margin).max(work.top);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    x,
                    y,
                    win_w,
                    win_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                *self.saved_window_rect.lock() = Some(RECT {
                    left: x,
                    top: y,
                    right: x + win_w,
                    bottom: y + win_h,
                });
            }
        }
    }

    pub fn current_window_bounds(&self) -> Option<WindowBounds> {
        if self.fullscreen_active.load(Ordering::Relaxed) || self.is_window_minimized() {
            return None;
        }
        let hwnd = self.resolve_hwnd()?;
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w >= 320 && h >= 240 {
                return Some(WindowBounds {
                    x: rc.left,
                    y: rc.top,
                    width: w as u32,
                    height: h as u32,
                });
            }
        }
        None
    }

    pub fn attach_waker(&self, waker: Option<Waker>) {
        *self.waker.lock() = waker;
    }

    pub fn apply_os_backdrop(&self, mode: OsBackdropMode, dark: bool) {
        let Some(hwnd) = self.resolve_hwnd() else {
            return;
        };
        unsafe {
            let margins = match mode {
                OsBackdropMode::Clear => MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: 0,
                    cyBottomHeight: 0,
                },
                OsBackdropMode::Acrylic | OsBackdropMode::Mica => MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                },
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            let nc_policy = match mode {
                OsBackdropMode::Clear => DWMNCRP_DISABLED,
                OsBackdropMode::Acrylic | OsBackdropMode::Mica => DWMNCRP_ENABLED,
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY,
                std::ptr::addr_of!(nc_policy).cast(),
                size_of::<u32>() as u32,
            );

            let border_none = DWMWA_COLOR_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                std::ptr::addr_of!(border_none).cast(),
                size_of::<u32>() as u32,
            );

            let dark_val: i32 = if dark { 1 } else { 0 };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                std::ptr::addr_of!(dark_val).cast(),
                size_of::<i32>() as u32,
            );

            let corner = match mode {
                OsBackdropMode::Clear => DWMWCP_DONOTROUND,
                OsBackdropMode::Acrylic | OsBackdropMode::Mica => DWMWCP_ROUND,
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::addr_of!(corner).cast(),
                size_of::<u32>() as u32,
            );

            let sys_backdrop = match mode {
                OsBackdropMode::Clear => DWMSBT_NONE,
                OsBackdropMode::Acrylic => DWMSBT_TRANSIENTWINDOW,
                OsBackdropMode::Mica => DWMSBT_MAINWINDOW,
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                std::ptr::addr_of!(sys_backdrop).cast(),
                size_of::<u32>() as u32,
            );
        }
    }

    pub fn set_always_on_top(&self, topmost: bool) {
        let Some(hwnd) = self.resolve_hwnd() else {
            return;
        };
        unsafe {
            let insert_after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(
                hwnd,
                Some(insert_after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn set_borderless_fullscreen(&self, enabled: bool, topmost: bool) {
        let Some(hwnd) = self.resolve_hwnd() else {
            return;
        };
        unsafe {
            if enabled {
                {
                    let mut saved = self.saved_window_rect.lock();
                    if saved.is_none() {
                        let mut rc = RECT::default();
                        if GetWindowRect(hwnd, &mut rc).is_ok()
                            && rc.right > rc.left
                            && rc.bottom > rc.top
                        {
                            *saved = Some(rc);
                        }
                    }
                }
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let r = mi.rcMonitor;
                    let z = if topmost { HWND_TOPMOST } else { HWND_TOP };
                    let _ = SetWindowPos(
                        hwnd,
                        Some(z),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_FRAMECHANGED | SWP_NOACTIVATE,
                    );
                }
                self.fullscreen_active.store(true, Ordering::Relaxed);
                self.notify_window_moved();
            } else {
                if !self.fullscreen_active.swap(false, Ordering::Relaxed) {
                    return;
                }
                self.set_taskbar_hidden(false);
                let target = self.saved_window_rect.lock().take();
                let (x, y, w, h) = if let Some(rc) = target {
                    (rc.left, rc.top, (rc.right - rc.left).max(400), (rc.bottom - rc.top).max(320))
                } else {
                    let mut work = RECT::default();
                    let _ = SystemParametersInfoW(
                        SPI_GETWORKAREA,
                        0,
                        Some((&mut work as *mut RECT).cast()),
                        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                    );
                    let work_w = (work.right - work.left).max(400);
                    let work_h = (work.bottom - work.top).max(320);
                    let max_w = (work_w - 24).max(320);
                    let max_h = (work_h - 24).max(240);
                    let w = ((work_w as f32 * 0.65).round() as i32).clamp(680.min(max_w), max_w);
                    let h = ((work_h as f32 * 0.72).round() as i32).clamp(520.min(max_h), max_h);
                    let x = (work.right - w - 12).max(work.left);
                    let y = (work.bottom - h - 12).max(work.top);
                    (x, y, w, h)
                };
                let z = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
                let _ = SetWindowPos(
                    hwnd,
                    Some(z),
                    x,
                    y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                self.notify_window_moved();
            }
        }
    }

    pub fn set_taskbar_hidden(&self, hide: bool) {
        let Some(hwnd) = self.resolve_hwnd() else {
            return;
        };
        let effective = hide && !unsafe { IsIconic(hwnd).as_bool() };
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if let Ok(tb) =
                CoCreateInstance::<_, ITaskbarList2>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
            {
                let _ = tb.HrInit();
                let _ = tb.MarkFullscreenWindow(hwnd, effective);
            }
        }
    }

    pub fn is_window_minimized(&self) -> bool {
        self.resolve_hwnd()
            .is_some_and(|h| unsafe { IsIconic(h).as_bool() })
    }

    pub fn desktop_wallpaper_path(&self) -> Option<String> {
        let mut buf = vec![0u16; 512];
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETDESKWALLPAPER,
                buf.len() as u32,
                Some(buf.as_mut_ptr().cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
        };
        if ok {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let path = String::from_utf16_lossy(&buf[..end]).trim().to_string();
            if !path.is_empty() && std::path::Path::new(&path).is_file() {
                return Some(path);
            }
        }
        if let Ok(appdata) = std::env::var("APPDATA") {
            let transcoded = std::path::PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Themes")
                .join("TranscodedWallpaper");
            if transcoded.is_file() {
                return Some(transcoded.to_string_lossy().to_string());
            }
        }
        None
    }

    pub fn sync_desktop_lens(&self, enabled: bool) -> bool {
        let Some(hwnd) = self.resolve_hwnd() else {
            self.lens_enabled.store(false, Ordering::Relaxed);
            return false;
        };
        let affinity = if enabled {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        let ok = unsafe { SetWindowDisplayAffinity(hwnd, affinity) }.is_ok();
        let active = enabled && ok;
        self.lens_enabled.store(active, Ordering::Relaxed);
        if active {
            self.notify_window_moved();
        }
        active
    }

    pub fn take_lens_frame(&self) -> Option<DesktopLensFrame> {
        self.lens_frame.lock().take()
    }

    pub fn client_screen_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let hwnd = self.resolve_hwnd()?;
        let mut rc = RECT::default();
        let mut pt = POINT::default();
        let ok = unsafe {
            GetClientRect(hwnd, &mut rc).is_ok() && ClientToScreen(hwnd, &mut pt).as_bool()
        };
        if !ok {
            return None;
        }
        let cw = rc.right - rc.left;
        let ch = rc.bottom - rc.top;
        if cw <= 0 || ch <= 0 {
            return None;
        }
        Some((pt.x, pt.y, cw, ch))
    }

    pub fn notify_window_moved(&self) {
        let (lock, cv) = &*self.lens_wake;
        if let Ok(mut guard) = lock.lock() {
            *guard = true;
            cv.notify_one();
        }
    }

    pub fn shutdown(&self) {
        self.set_taskbar_hidden(false);
        self.stop.store(true, Ordering::SeqCst);
        self.notify_window_moved();
    }

    fn wake_ui(&self) {
        if let Some(w) = self.waker.lock().as_ref() {
            w.wake();
        }
    }

    fn start_lens_thread(self: &Arc<Self>) {
        let host = Arc::clone(self);
        std::thread::Builder::new()
            .name("hrpc-glass-lens".into())
            .spawn(move || {
                let mut capturer = FastDesktopCapturer::new();
                let mut prev_hash = 0u64;
                let mut prev_rect = (0i32, 0i32, 0i32, 0i32);
                let mut last_move = Instant::now() - Duration::from_secs(10);
                let mut settled_sent = true;

                let wait_or_wake = |dur: Duration| {
                    let (lock, cv) = &*host.lens_wake;
                    if let Ok(mut guard) = lock.lock() {
                        if !*guard {
                            let (g, _) = cv
                                .wait_timeout(guard, dur)
                                .unwrap_or_else(|e| e.into_inner());
                            guard = g;
                        }
                        *guard = false;
                    } else {
                        std::thread::sleep(dur);
                    }
                };

                while !host.stop.load(Ordering::Relaxed) {
                    if !host.lens_enabled.load(Ordering::Relaxed) {
                        wait_or_wake(Duration::from_millis(220));
                        continue;
                    }
                    let Some((cx, cy, cw, ch)) = host.client_screen_rect() else {
                        wait_or_wake(Duration::from_millis(160));
                        continue;
                    };
                    if (cx, cy, cw, ch) != prev_rect {
                        prev_rect = (cx, cy, cw, ch);
                        last_move = Instant::now();
                        settled_sent = false;
                    }

                    let moving = last_move.elapsed() < Duration::from_millis(180);
                    let overscan = 96i32;
                    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
                    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
                    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
                    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);
                    let cap_x = (cx - overscan).max(vx);
                    let cap_y = (cy - overscan).max(vy);
                    let cap_r = (cx + cw + overscan).min(vx + vw);
                    let cap_b = (cy + ch + overscan).min(vy + vh);
                    let cap_w = (cap_r - cap_x).max(1);
                    let cap_h = (cap_b - cap_y).max(1);

                    let fs_active = host.fullscreen_active.load(Ordering::Relaxed);
                    let (max_w, max_h, max_scale) = if moving {
                        (480.0f32, 300.0f32, 0.35f32)
                    } else if fs_active {
                        (960.0f32, 600.0f32, 0.5f32)
                    } else {
                        (640.0f32, 400.0f32, 0.5f32)
                    };
                    let scale = (max_w / cap_w as f32)
                        .min(max_h / cap_h as f32)
                        .min(max_scale);
                    let dw = ((cap_w as f32 * scale).round() as i32).max(32);
                    let dh = ((cap_h as f32 * scale).round() as i32).max(32);

                    if capturer.is_none() {
                        capturer = FastDesktopCapturer::new();
                    }
                    if let Some(cap) = capturer.as_mut()
                        && let Some(bgra) = cap.capture_bgra(cap_x, cap_y, cap_w, cap_h, dw, dh)
                    {
                        let mut hash = 0xcbf29ce484222325u64;
                        for v in [cap_x as u64, cap_y as u64, cap_w as u64, cap_h as u64] {
                            hash ^= v;
                            hash = hash.wrapping_mul(0x100000001b3);
                        }
                        let step = (bgra.len() / 64).max(4);
                        for chunk in bgra.chunks(step) {
                            hash ^= chunk[0] as u64
                                | ((chunk.get(1).copied().unwrap_or(0) as u64) << 8)
                                | ((chunk.get(2).copied().unwrap_or(0) as u64) << 16);
                            hash = hash.wrapping_mul(0x100000001b3);
                        }
                        if hash != prev_hash || (!moving && !settled_sent) {
                            prev_hash = hash;
                            if !moving {
                                settled_sent = true;
                            }
                            *host.lens_frame.lock() = Some(DesktopLensFrame {
                                w: dw as u32,
                                h: dh as u32,
                                cap_x,
                                cap_y,
                                cap_w,
                                cap_h,
                                bgra: bgra.to_vec(),
                            });
                            host.wake_ui();
                        }
                    }

                    wait_or_wake(Duration::from_millis(if moving { 12 } else { 30 }));
                }
            })
            .ok();
    }
}

impl Drop for PlatformHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn single_instance_or_focus() -> bool {
    let name: Vec<u16> = "Local\\HRPC_UI_GLASS_MUTEX\0".encode_utf16().collect();
    unsafe {
        let h = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
        if h.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            let title: Vec<u16> = format!("{WINDOW_TITLE}\0").encode_utf16().collect();
            if let Ok(hwnd) = FindWindowW(None, PCWSTR(title.as_ptr()))
                && !hwnd.0.is_null()
            {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
            return false;
        }
    }
    true
}

pub fn pick_image_file() -> Option<String> {
    let mut file_buf = vec![0u16; 1024];
    let filter: Vec<u16> =
        "Images (*.png;*.jpg;*.jpeg;*.bmp)\0*.png;*.jpg;*.jpeg;*.bmp\0All Files (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let title: Vec<u16> = "Select Liquid Glass Backdrop Image\0"
        .encode_utf16()
        .collect();

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(std::ptr::null_mut::<c_void>()),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }
    let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
    let path = String::from_utf16_lossy(&file_buf[..end]);
    if path.trim().is_empty() {
        None
    } else {
        Some(path)
    }
}

pub fn ensure_tray_running() {
    let name: Vec<u16> = "Local\\HRPC_TRAY_MUTEX\0".encode_utf16().collect();
    let already_running = unsafe {
        OpenMutexW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, PCWSTR(name.as_ptr())).is_ok()
    };
    if already_running {
        return;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let tray = dir.join("hrpc-tray.exe");
        if tray.exists() {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut cmd = std::process::Command::new(tray);
            cmd.creation_flags(CREATE_NO_WINDOW);
            let _ = cmd.spawn();
        }
    }
}

struct FastDesktopCapturer {
    screen_dc: HDC,
    mem_dc: HDC,
    dib: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

unsafe impl Send for FastDesktopCapturer {}

impl FastDesktopCapturer {
    fn new() -> Option<Self> {
        unsafe {
            let screen_dc = GetDC(Some(HWND::default()));
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(Some(HWND::default()), screen_dc);
                return None;
            }
            let _ = SetStretchBltMode(mem_dc, COLORONCOLOR);
            Some(Self {
                screen_dc,
                mem_dc,
                dib: HBITMAP::default(),
                old_obj: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                width: 0,
                height: 0,
            })
        }
    }

    fn ensure_dib(&mut self, w: i32, h: i32) -> bool {
        if self.width == w && self.height == h && !self.dib.is_invalid() && !self.bits.is_null() {
            return true;
        }
        unsafe {
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
                self.dib = HBITMAP::default();
                self.old_obj = HGDIOBJ::default();
                self.bits = std::ptr::null_mut();
                self.width = 0;
                self.height = 0;
            }
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut raw_bits: *mut c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(
                Some(self.screen_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut raw_bits,
                None,
                0,
            ) else {
                return false;
            };
            if dib.is_invalid() || raw_bits.is_null() {
                if !dib.is_invalid() {
                    let _ = DeleteObject(dib.into());
                }
                return false;
            }
            self.old_obj = SelectObject(self.mem_dc, dib.into());
            self.dib = dib;
            self.bits = raw_bits as *mut u8;
            self.width = w;
            self.height = h;
            true
        }
    }

    fn capture_bgra(
        &mut self,
        src_x: i32,
        src_y: i32,
        src_w: i32,
        src_h: i32,
        dst_w: i32,
        dst_h: i32,
    ) -> Option<&[u8]> {
        if dst_w <= 0 || dst_h <= 0 || src_w <= 0 || src_h <= 0 {
            return None;
        }
        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);

        let sx0 = src_x.max(vx);
        let sy0 = src_y.max(vy);
        let sx1 = (src_x + src_w).min(vx + vw);
        let sy1 = (src_y + src_h).min(vy + vh);
        let clip_w = sx1 - sx0;
        let clip_h = sy1 - sy0;
        if clip_w <= 0 || clip_h <= 0 {
            return None;
        }

        let scale_x = dst_w as f32 / src_w as f32;
        let scale_y = dst_h as f32 / src_h as f32;
        let dx = ((sx0 - src_x) as f32 * scale_x).round() as i32;
        let dy = ((sy0 - src_y) as f32 * scale_y).round() as i32;
        let dw = ((clip_w as f32 * scale_x).round() as i32).max(1);
        let dh = ((clip_h as f32 * scale_y).round() as i32).max(1);

        if !self.ensure_dib(dst_w, dst_h) {
            return None;
        }
        unsafe {
            let _ = StretchBlt(
                self.mem_dc,
                dx,
                dy,
                dw,
                dh,
                Some(self.screen_dc),
                sx0,
                sy0,
                clip_w,
                clip_h,
                SRCCOPY,
            );
            let _ = GdiFlush();
            let byte_len = (dst_w as usize) * (dst_h as usize) * 4;
            Some(std::slice::from_raw_parts(self.bits, byte_len))
        }
    }
}

impl Drop for FastDesktopCapturer {
    fn drop(&mut self) {
        unsafe {
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_invalid() {
                let _ = ReleaseDC(Some(HWND::default()), self.screen_dc);
            }
        }
    }
}
