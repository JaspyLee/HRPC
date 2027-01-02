//! Win32 internal display refresh-rate control and Solo Panel Power-Off via Virtual Display Driver.

use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Disable_DevNode, CM_Enable_DevNode, CM_Locate_DevNodeW, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceInterfaceDetailW, SetupDiGetDeviceRegistryPropertyW,
    CM_LOCATE_DEVNODE_PHANTOM, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SETUP_DI_GET_CLASS_DEVS_FLAGS, SETUP_DI_REGISTRY_PROPERTY, SPDRP_DEVICEDESC,
    SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, HDEVINFO,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ALL_PATHS,
    QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE,
    SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_EXTERNAL, SDC_TOPOLOGY_INTERNAL,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsExW, GetStockObject, BLACK_BRUSH,
    CDS_UPDATEREGISTRY, DEVMODEW, DISP_CHANGE_SUCCESSFUL, EDS_RAWMODE, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_MODE, HBRUSH,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, POWERBROADCAST_SETTING,
};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEHID, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowCursor, ShowWindow, TranslateMessage,
    DEVICE_NOTIFY_WINDOW_HANDLE, HWND_TOPMOST, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    PBT_POWERSETTINGCHANGE, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_DOWN,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_SHOWWINDOW,
    SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_INPUT, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_POINTERDOWN, WM_POWERBROADCAST, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_TIMER, WM_TOUCH,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

const DISPLAYCONFIG_PATH_ACTIVE: u32 = 0x0000_0001;
const WM_DISMISS_SOLO_OFF: u32 = WM_APP + 42;
const VDD_HEARTBEAT_TIMER_ID: usize = 1;

const GUID_CONSOLE_DISPLAY_STATE: GUID =
    GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

// Windows Display Adapters Setup Class GUID: {4d36e968-e325-11ce-bfc1-08002be10318}
const GUID_DEVCLASS_DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);

// Parsec Virtual Display Driver (`Root\Parsec\VDA`) device interface GUID & IOCTLs
const PARSEC_VDD_INTERFACE_GUID: GUID = GUID::from_u128(0x00b41627_04c4_429e_a26e_0265cf50c8fa);
const PARSEC_VDD_IOCTL_ADD: u32 = 0x0022_E004;
const PARSEC_VDD_IOCTL_REMOVE: u32 = 0x0022_A008;
const PARSEC_VDD_IOCTL_UPDATE: u32 = 0x0022_A00C;

// Windows `ntddvdeo.h` LCD backlight IOCTLs (`\\.\LCD`)
const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct DisplayBrightness {
    display_policy: u8,
    ac_brightness: u8,
    dc_brightness: u8,
}

/// Detected Virtual Display Driver available for true physical eDP panel power-off in solo mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VirtualDisplayBackend {
    ParsecVdd,
    PnpVirtualAdapter { instance_id: String, name: String },
    None,
}

impl VirtualDisplayBackend {
    pub fn is_available(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn key(&self) -> &'static str {
        match self {
            Self::ParsecVdd => "parsec_vdd",
            Self::PnpVirtualAdapter { .. } => "pnp_vdd",
            Self::None => "none",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::ParsecVdd => "Parsec VDD Ready",
            Self::PnpVirtualAdapter { .. } => "Virtual Display Ready",
            Self::None => "No Virtual Display Driver",
        }
    }
}

static SOLO_OFF_ACTIVE: AtomicBool = AtomicBool::new(false);
static SOLO_OFF_HWND: AtomicIsize = AtomicIsize::new(0);
static SOLO_OFF_START_MS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_PARSEC_HANDLE: AtomicIsize = AtomicIsize::new(0);
static SOLO_OFF_EXIT_CALLBACK: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

pub fn set_display_off_exit_callback(cb: Arc<dyn Fn() + Send + Sync>) {
    *SOLO_OFF_EXIT_CALLBACK.lock() = Some(cb);
}

fn notify_display_off_exited() {
    let cb = SOLO_OFF_EXIT_CALLBACK.lock().clone();
    if let Some(f) = cb {
        f();
    }
}

pub fn cancel_display_off_guard_sync(timeout: Duration) -> bool {
    cancel_display_off_guard();
    let deadline = Instant::now() + timeout;
    while SOLO_OFF_ACTIVE.load(Ordering::SeqCst) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct DisplayInfo {
    pub gdi_name: String,
    pub friendly_name: String,
    pub current_hz: u32,
    pub available_hz: Vec<u32>,
    pub width: u32,
    pub height: u32,
}

impl DisplayInfo {
    pub fn min_hz(&self) -> u32 {
        self.available_hz.first().copied().unwrap_or(60)
    }

    pub fn max_hz(&self) -> u32 {
        self.available_hz.last().copied().unwrap_or(180)
    }
}

/// Snapshot of built-in panel & external monitor topology queried via Windows CCD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuiltInDisplayState {
    pub has_internal: bool,
    pub internal_active: bool,
    pub external_connected: bool,
    pub external_active: bool,
    pub external_count: usize,
    pub internal_name: String,
    pub vdd_backend: VirtualDisplayBackend,
}

impl Default for BuiltInDisplayState {
    fn default() -> Self {
        Self {
            has_internal: true,
            internal_active: true,
            external_connected: false,
            external_active: false,
            external_count: 0,
            internal_name: "Internal Panel".to_string(),
            vdd_backend: VirtualDisplayBackend::None,
        }
    }
}

impl BuiltInDisplayState {
    pub fn can_turn_off_internal(&self) -> bool {
        self.has_internal && self.internal_active
    }

    pub fn can_turn_on_internal(&self) -> bool {
        self.has_internal && !self.internal_active
    }
}

pub fn is_display_powered_off() -> bool {
    SOLO_OFF_ACTIVE.load(Ordering::Relaxed)
}

pub fn is_keyboard_wake_message(msg: u32, vk: u32) -> bool {
    (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && vk != 0
}

pub fn is_touch_or_click_wake_message(msg: u32) -> bool {
    msg == WM_POINTERDOWN || msg == WM_TOUCH || msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN
}

pub fn is_consumer_hid_press(report: &[u8]) -> bool {
    match report.len() {
        0 => false,
        1 => report[0] != 0,
        _ => report[1..].iter().any(|&b| b != 0),
    }
}

/// Encodes the 32-byte payload for `PARSEC_VDD_IOCTL_REMOVE` (display index BE `u16` at `[0..2]`).
pub fn encode_parsec_remove_payload(index: u16) -> [u8; 32] {
    let mut buf = [0u8; 32];
    let be = index.to_be_bytes();
    buf[0] = be[0];
    buf[1] = be[1];
    buf
}

pub fn detect_virtual_display_backend() -> VirtualDisplayBackend {
    if find_parsec_vdd_device_path().is_some() {
        return VirtualDisplayBackend::ParsecVdd;
    }
    if let Some((instance_id, name)) = find_pnp_virtual_display_adapter() {
        return VirtualDisplayBackend::PnpVirtualAdapter { instance_id, name };
    }
    VirtualDisplayBackend::None
}

fn find_parsec_vdd_device_path() -> Option<String> {
    unsafe {
        let dev_info = SetupDiGetClassDevsW(
            Some(&PARSEC_VDD_INTERFACE_GUID),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .ok()?;

        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };

        let found = SetupDiEnumDeviceInterfaces(
            dev_info,
            None,
            &PARSEC_VDD_INTERFACE_GUID,
            0,
            &mut iface,
        )
        .is_ok();

        let mut result = None;
        if found {
            let mut req_size = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface,
                None,
                0,
                Some(&mut req_size),
                None,
            );
            if req_size as usize >= size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
                let mut buf = vec![0u8; req_size as usize];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface,
                    Some(detail),
                    req_size,
                    None,
                    None,
                )
                .is_ok()
                {
                    let base = detail as usize;
                    let path_ptr = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                    let offset = path_ptr as usize - base;
                    let max_u16 = (req_size as usize - offset) / 2;
                    let slice = std::slice::from_raw_parts(path_ptr, max_u16);
                    let path = utf16_to_string(slice);
                    if !path.is_empty() {
                        result = Some(path);
                    }
                }
            }
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        result
    }
}

fn find_pnp_virtual_display_adapter() -> Option<(String, String)> {
    unsafe {
        let dev_info = SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY),
            PCWSTR::null(),
            None,
            SETUP_DI_GET_CLASS_DEVS_FLAGS(0),
        )
        .ok()?;

        let mut result = None;
        let mut idx = 0u32;
        loop {
            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(dev_info, idx, &mut dev_data).is_err() {
                break;
            }
            idx += 1;

            let mut id_buf = [0u16; 256];
            let mut req = 0u32;
            if SetupDiGetDeviceInstanceIdW(
                dev_info,
                &dev_data,
                Some(&mut id_buf),
                Some(&mut req),
            )
            .is_err()
            {
                continue;
            }
            let inst_id = utf16_to_string(&id_buf);
            let upper_id = inst_id.to_ascii_uppercase();
            if upper_id.starts_with("PCI\\") {
                continue;
            }

            let desc = read_dev_prop_string(dev_info, &dev_data, SPDRP_FRIENDLYNAME)
                .or_else(|| read_dev_prop_string(dev_info, &dev_data, SPDRP_DEVICEDESC))
                .unwrap_or_default();
            let hwid = read_dev_prop_string(dev_info, &dev_data, SPDRP_HARDWAREID)
                .unwrap_or_default();
            let combined = format!(
                "{upper_id} {} {}",
                desc.to_ascii_uppercase(),
                hwid.to_ascii_uppercase()
            );

            let is_known_vdd = combined.contains("VIRTUAL DISPLAY")
                || combined.contains("MTTVDD")
                || combined.contains("SUDOMAKER")
                || combined.contains("SUDOVDA")
                || combined.contains("IDDSAMPLE")
                || combined.contains("PARSEC");

            if is_known_vdd {
                result = Some((
                    inst_id,
                    if desc.is_empty() {
                        "Virtual Display".to_string()
                    } else {
                        desc
                    },
                ));
                break;
            }
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        result
    }
}

unsafe fn read_dev_prop_string(
    dev_info: HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
    prop: SETUP_DI_REGISTRY_PROPERTY,
) -> Option<String> {
    let mut buf = vec![0u8; 512];
    let mut req = 0u32;
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            dev_data,
            prop,
            None,
            Some(&mut buf),
            Some(&mut req),
        )
        .is_ok()
    };
    if !ok || req < 2 {
        return None;
    }
    let words = (req as usize / 2).min(buf.len() / 2);
    let mut u16s = Vec::with_capacity(words);
    for chunk in buf[..words * 2].chunks_exact(2) {
        u16s.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    let s = utf16_to_string(&u16s);
    if s.is_empty() { None } else { Some(s) }
}

fn open_parsec_vdd_handle() -> Option<HANDLE> {
    let path = find_parsec_vdd_device_path()?;
    let wpath = to_wide(&path);
    let h = unsafe {
        CreateFileW(
            PCWSTR(wpath.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .ok()?;
    if h.is_invalid() { None } else { Some(h) }
}

fn parsec_vdd_ioctl(h: HANDLE, code: u32, inbuf: &[u8; 32], out_val: Option<&mut u32>) -> bool {
    unsafe {
        let Ok(ev) = CreateEventW(None, true, false, PCWSTR::null()) else {
            return false;
        };
        let mut ov = OVERLAPPED {
            hEvent: ev,
            ..Default::default()
        };
        let mut out_dummy = 0u32;
        let (out_ptr, out_len) = match out_val {
            Some(v) => ((v as *mut u32).cast(), size_of::<u32>() as u32),
            None => ((&mut out_dummy as *mut u32).cast(), size_of::<u32>() as u32),
        };
        let mut transferred = 0u32;
        let res = DeviceIoControl(
            h,
            code,
            Some(inbuf.as_ptr().cast()),
            inbuf.len() as u32,
            Some(out_ptr),
            out_len,
            Some(&mut transferred),
            Some(&mut ov),
        );
        let ok = if res.is_ok() {
            true
        } else if GetLastError() == ERROR_IO_PENDING {
            GetOverlappedResult(h, &ov, &mut transferred, true).is_ok()
        } else {
            false
        };
        let _ = CloseHandle(ev);
        ok
    }
}

fn parsec_vdd_add_display(h: HANDLE) -> Option<u16> {
    let inbuf = [0u8; 32];
    let mut index = 0u32;
    if parsec_vdd_ioctl(h, PARSEC_VDD_IOCTL_ADD, &inbuf, Some(&mut index)) {
        Some((index & 0xFFFF) as u16)
    } else {
        None
    }
}

fn parsec_vdd_update(h: HANDLE) -> bool {
    let inbuf = [0u8; 32];
    parsec_vdd_ioctl(h, PARSEC_VDD_IOCTL_UPDATE, &inbuf, None)
}

fn parsec_vdd_remove_display(h: HANDLE, index: u16) -> bool {
    let inbuf = encode_parsec_remove_payload(index);
    parsec_vdd_ioctl(h, PARSEC_VDD_IOCTL_REMOVE, &inbuf, None)
}

fn set_pnp_devnode_enabled(instance_id: &str, enable: bool) -> bool {
    let mut id_w = to_wide(instance_id);
    let mut dev_inst = 0u32;
    let loc = unsafe {
        CM_Locate_DevNodeW(
            &mut dev_inst,
            PCWSTR(id_w.as_mut_ptr()),
            CM_LOCATE_DEVNODE_PHANTOM,
        )
    };
    if loc != CR_SUCCESS {
        return false;
    }
    unsafe {
        if enable {
            CM_Enable_DevNode(dev_inst, 0) == CR_SUCCESS
        } else {
            CM_Disable_DevNode(dev_inst, 0) == CR_SUCCESS
        }
    }
}

fn open_lcd_device() -> Option<HANDLE> {
    let path = to_wide(r"\\.\LCD");
    let h = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    if h.is_invalid() { None } else { Some(h) }
}

fn query_lcd_brightness() -> Option<DisplayBrightness> {
    let h = open_lcd_device()?;
    let mut b = DisplayBrightness::default();
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            0,
            Some((&mut b as *mut DisplayBrightness).cast()),
            size_of::<DisplayBrightness>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(h);
    }
    if ok { Some(b) } else { None }
}

fn set_lcd_brightness(b: DisplayBrightness) -> bool {
    let Some(h) = open_lcd_device() else {
        return false;
    };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
            Some((&b as *const DisplayBrightness).cast()),
            size_of::<DisplayBrightness>() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(h);
    }
    ok
}

fn is_internal_target(target: &DISPLAYCONFIG_TARGET_DEVICE_NAME) -> bool {
    target.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
        || target.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
}

fn query_target_info(path: &DISPLAYCONFIG_PATH_INFO) -> Option<DISPLAYCONFIG_TARGET_DEVICE_NAME> {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    target.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    target.header.adapterId = path.targetInfo.adapterId;
    target.header.id = path.targetInfo.id;
    if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } == 0 {
        Some(target)
    } else {
        None
    }
}

pub fn query_builtin_display_state() -> BuiltInDisplayState {
    let vdd_backend = detect_virtual_display_backend();

    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let err =
        unsafe { GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut path_count, &mut mode_count) };
    if err.0 != 0 || path_count == 0 {
        return BuiltInDisplayState {
            vdd_backend,
            ..Default::default()
        };
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ALL_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err.0 != 0 {
        return BuiltInDisplayState {
            vdd_backend,
            ..Default::default()
        };
    }

    let mut targets: HashMap<(i32, u32, u32), (bool, bool, bool, String)> = HashMap::new();

    for path in &paths[..path_count as usize] {
        let key = (
            path.targetInfo.adapterId.HighPart,
            path.targetInfo.adapterId.LowPart,
            path.targetInfo.id,
        );
        let active = (path.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0;
        let available = path.targetInfo.targetAvailable.as_bool() || active;

        if let Some(entry) = targets.get_mut(&key) {
            entry.1 |= available;
            entry.2 |= active;
            continue;
        }

        if let Some(target) = query_target_info(path) {
            let internal = is_internal_target(&target);
            let name = utf16_to_string(&target.monitorFriendlyDeviceName);
            targets.insert(key, (internal, available, active, name));
        }
    }

    let mut state = BuiltInDisplayState {
        has_internal: false,
        internal_active: false,
        external_connected: false,
        external_active: false,
        external_count: 0,
        internal_name: "Internal Panel".to_string(),
        vdd_backend,
    };

    for (internal, available, active, name) in targets.into_values() {
        if !available {
            continue;
        }
        if internal {
            state.has_internal = true;
            state.internal_active |= active;
            if !name.is_empty() {
                state.internal_name = name;
            }
        } else {
            state.external_connected = true;
            state.external_active |= active;
            state.external_count += 1;
        }
    }

    state
}

pub fn cancel_display_off_guard() {
    let raw = SOLO_OFF_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut core::ffi::c_void)),
                WM_DISMISS_SOLO_OFF,
                WPARAM(0),
                LPARAM(0),
            );
        }
    } else {
        SOLO_OFF_ACTIVE.store(false, Ordering::SeqCst);
    }
}

fn monotonic_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn check_raw_input_for_wake(lparam: LPARAM) -> Option<&'static str> {
    let hraw = HRAWINPUT(lparam.0 as *mut core::ffi::c_void);
    let mut size = 0u32;
    let hdr_size = size_of::<RAWINPUTHEADER>() as u32;
    if unsafe { GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_size) } != 0 || size == 0 {
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    let read = unsafe {
        GetRawInputData(
            hraw,
            RID_INPUT,
            Some(buf.as_mut_ptr().cast()),
            &mut size,
            hdr_size,
        )
    };
    if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
        return None;
    }

    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        let kb = unsafe { raw.data.keyboard };
        if is_keyboard_wake_message(kb.Message, kb.VKey as u32) {
            return Some("keyboard / Volume key");
        }
    } else if raw.header.dwType == RIM_TYPEMOUSE.0 {
        let flags = unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags } as u32;
        if (flags & (RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_RIGHT_BUTTON_DOWN)) != 0 {
            return Some("mouse click");
        }
    } else if raw.header.dwType == RIM_TYPEHID.0 {
        let hid = unsafe { &raw.data.hid };
        let byte_size = hid.dwSizeHid as usize;
        let count = hid.dwCount as usize;
        let data_offset = size_of::<RAWINPUTHEADER>() + size_of::<u32>() * 2;
        if byte_size > 0 && count > 0 && data_offset + byte_size <= buf.len() {
            let report = &buf[data_offset..data_offset + byte_size];
            if is_consumer_hid_press(report) {
                return Some("touch / hardware Volume rocker");
            }
        }
    }

    None
}

unsafe extern "system" fn solo_off_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DISMISS_SOLO_OFF => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        WM_TIMER => {
            if wparam.0 == VDD_HEARTBEAT_TIMER_ID {
                let raw_h = ACTIVE_PARSEC_HANDLE.load(Ordering::Relaxed);
                if raw_h != 0 {
                    let _ = parsec_vdd_update(HANDLE(raw_h as *mut core::ffi::c_void));
                }
            }
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let elapsed = monotonic_ms().saturating_sub(SOLO_OFF_START_MS.load(Ordering::Relaxed));
            if elapsed >= 450 && is_keyboard_wake_message(msg, wparam.0 as u32) {
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
        }
        m if is_touch_or_click_wake_message(m) => {
            let elapsed = monotonic_ms().saturating_sub(SOLO_OFF_START_MS.load(Ordering::Relaxed));
            if elapsed >= 450 {
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
        }
        WM_INPUT => {
            let elapsed = monotonic_ms().saturating_sub(SOLO_OFF_START_MS.load(Ordering::Relaxed));
            if elapsed >= 450 && check_raw_input_for_wake(lparam).is_some() {
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
        }
        WM_POWERBROADCAST => {
            let ev = wparam.0 as u32;
            if ev == PBT_APMRESUMEAUTOMATIC || ev == PBT_APMRESUMESUSPEND {
                unsafe { PostQuitMessage(0) };
            } else if ev == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                let pbs = unsafe { &*(lparam.0 as *const POWERBROADCAST_SETTING) };
                if pbs.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && pbs.DataLength >= 4 {
                    let state = unsafe { (pbs.Data.as_ptr() as *const u32).read_unaligned() };
                    let elapsed =
                        monotonic_ms().saturating_sub(SOLO_OFF_START_MS.load(Ordering::Relaxed));
                    if state == 1 && elapsed > 1200 {
                        unsafe { PostQuitMessage(0) };
                    }
                }
            }
            return LRESULT(1);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn register_wake_raw_input(hwnd: HWND) -> bool {
    let rids = [
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x0C,
            usUsage: 0x01,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x0D,
            usUsage: 0x04,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
    ];
    unsafe { RegisterRawInputDevices(&rids, size_of::<RAWINPUTDEVICE>() as u32).is_ok() }
}

unsafe fn unregister_wake_raw_input() {
    let remove = [
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x0C,
            usUsage: 0x01,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x0D,
            usUsage: 0x04,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
    ];
    unsafe {
        let _ = RegisterRawInputDevices(&remove, size_of::<RAWINPUTDEVICE>() as u32);
    }
}

fn start_solo_vdd_panel_off(backend: VirtualDisplayBackend) {
    if SOLO_OFF_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }

    std::thread::Builder::new()
        .name("hrpc-z13-vdd-panel-off".into())
        .spawn(move || {
            let ok = run_solo_vdd_panel_off(&backend);
            if !ok {
                run_solo_display_blackout();
            }
            SOLO_OFF_ACTIVE.store(false, Ordering::SeqCst);
            notify_display_off_exited();
        })
        .ok();
}

fn wait_for_external_display(parsec_handle: Option<HANDLE>, timeout: Duration) -> (bool, bool) {
    let start = Instant::now();
    let mut ever_connected = false;
    while start.elapsed() < timeout {
        if let Some(h) = parsec_handle {
            let _ = parsec_vdd_update(h);
        }
        let st = query_builtin_display_state();
        if st.external_active {
            return (true, true);
        }
        if st.external_connected {
            ever_connected = true;
            if start.elapsed() >= Duration::from_millis(700) {
                return (true, false);
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    (ever_connected, false)
}

fn run_solo_vdd_panel_off(backend: &VirtualDisplayBackend) -> bool {
    std::thread::sleep(Duration::from_millis(180));

    let mut parsec_session: Option<(HANDLE, u16)> = None;
    let mut pnp_instance: Option<String> = None;

    match backend {
        VirtualDisplayBackend::ParsecVdd => {
            let Some(h) = open_parsec_vdd_handle() else {
                return false;
            };
            let Some(idx) = parsec_vdd_add_display(h) else {
                unsafe {
                    let _ = CloseHandle(h);
                }
                return false;
            };
            let _ = parsec_vdd_update(h);
            parsec_session = Some((h, idx));
            ACTIVE_PARSEC_HANDLE.store(h.0 as isize, Ordering::SeqCst);
        }
        VirtualDisplayBackend::PnpVirtualAdapter { instance_id, .. } => {
            if !set_pnp_devnode_enabled(instance_id, true) {
                return false;
            }
            pnp_instance = Some(instance_id.clone());
        }
        VirtualDisplayBackend::None => return false,
    }

    let (ext_connected, ext_active) =
        wait_for_external_display(parsec_session.map(|(h, _)| h), Duration::from_millis(2500));
    if !ext_connected {
        cleanup_vdd_session(parsec_session, pnp_instance.as_deref());
        return false;
    }

    let mut switched = ext_active && disable_internal_from_active_paths(false);
    if !switched {
        let ccd_res = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTERNAL | SDC_APPLY) };
        if ccd_res == 0 {
            switched = true;
        } else {
            switched = activate_external_only_from_all_paths();
        }
    }
    if !switched {
        cleanup_vdd_session(parsec_session, pnp_instance.as_deref());
        return false;
    }

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = to_wide("HrpcZ13VddWakeWatcher");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(solo_off_wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        if let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            SOLO_OFF_START_MS.store(monotonic_ms(), Ordering::Relaxed);
            SOLO_OFF_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

            let pwr_notify = RegisterPowerSettingNotification(
                HANDLE(hwnd.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .ok();
            let rid_ok = register_wake_raw_input(hwnd);
            if parsec_session.is_some() {
                let _ = SetTimer(Some(hwnd), VDD_HEARTBEAT_TIMER_ID, 150, None);
            }

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }

            SOLO_OFF_HWND.store(0, Ordering::Relaxed);
            if parsec_session.is_some() {
                let _ = KillTimer(Some(hwnd), VDD_HEARTBEAT_TIMER_ID);
            }
            if rid_ok {
                unregister_wake_raw_input();
            }
            if let Some(n) = pwr_notify {
                let _ = UnregisterPowerSettingNotification(n);
            }
            let _ = DestroyWindow(hwnd);
        }
    }

    let _ = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_INTERNAL | SDC_APPLY) };
    cleanup_vdd_session(parsec_session, pnp_instance.as_deref());
    true
}

fn cleanup_vdd_session(parsec_session: Option<(HANDLE, u16)>, pnp_instance: Option<&str>) {
    ACTIVE_PARSEC_HANDLE.store(0, Ordering::SeqCst);
    if let Some((h, idx)) = parsec_session {
        let _ = parsec_vdd_remove_display(h, idx);
        unsafe {
            let _ = CloseHandle(h);
        }
    }
    if let Some(inst) = pnp_instance {
        let _ = set_pnp_devnode_enabled(inst, false);
    }
}

fn start_solo_display_blackout() {
    if SOLO_OFF_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }

    std::thread::Builder::new()
        .name("hrpc-z13-display-blackout".into())
        .spawn(|| {
            run_solo_display_blackout();
            SOLO_OFF_ACTIVE.store(false, Ordering::SeqCst);
            notify_display_off_exited();
        })
        .ok();
}

fn run_solo_display_blackout() {
    std::thread::sleep(Duration::from_millis(180));

    let saved_brightness =
        query_lcd_brightness().filter(|b| b.ac_brightness > 0 || b.dc_brightness > 0);
    if let Some(prev) = saved_brightness {
        let dimmed = DisplayBrightness {
            display_policy: if prev.display_policy == 0 {
                3
            } else {
                prev.display_policy
            },
            ac_brightness: 0,
            dc_brightness: 0,
        };
        let _ = set_lcd_brightness(dimmed);
    }

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = to_wide("HrpcZ13BlackoutOverlay");
        let black_brush = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(solo_off_wndproc),
            hInstance: hinst.into(),
            hbrBackground: black_brush,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            if let Some(prev) = saved_brightness {
                let _ = set_lcd_brightness(prev);
            }
            return;
        };

        SOLO_OFF_START_MS.store(monotonic_ms(), Ordering::Relaxed);
        SOLO_OFF_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), vx, vy, vw, vh, SWP_SHOWWINDOW);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        ShowCursor(false);

        let pwr_notify = RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
        .ok();
        let rid_ok = register_wake_raw_input(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }

        SOLO_OFF_HWND.store(0, Ordering::Relaxed);
        ShowCursor(true);
        if rid_ok {
            unregister_wake_raw_input();
        }
        if let Some(n) = pwr_notify {
            let _ = UnregisterPowerSettingNotification(n);
        }
        let _ = DestroyWindow(hwnd);
    }

    if let Some(prev) = saved_brightness {
        let _ = set_lcd_brightness(prev);
    }
}

pub fn set_internal_display_enabled(enable: bool) -> Result<String, String> {
    if enable && SOLO_OFF_ACTIVE.load(Ordering::Relaxed) {
        cancel_display_off_guard();
        return Ok("Built-in display turned ON".to_string());
    }

    let state = query_builtin_display_state();

    if !state.has_internal {
        if !enable {
            start_solo_display_blackout();
            return Ok("Screen off — touch, press any key, Volume, or Power to wake".to_string());
        }
        cancel_display_off_guard();
        return Ok("Display on".to_string());
    }

    if enable {
        if state.internal_active {
            cancel_display_off_guard();
            return Ok("Built-in display is on".to_string());
        }
        let flags = if state.external_connected {
            SDC_TOPOLOGY_EXTEND | SDC_APPLY
        } else {
            SDC_TOPOLOGY_INTERNAL | SDC_APPLY
        };
        let res = unsafe { SetDisplayConfig(None, None, flags) };
        if res == 0 {
            return Ok("Built-in display turned ON".to_string());
        }
        let fb = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_INTERNAL | SDC_APPLY) };
        if fb == 0 {
            return Ok("Built-in display turned ON".to_string());
        }
        return Err(format!(
            "Failed to turn on built-in display (Win32 error {res})"
        ));
    }

    if !state.internal_active {
        return Ok("Built-in display is already off".to_string());
    }

    if !state.external_connected {
        if state.vdd_backend.is_available() {
            start_solo_vdd_panel_off(state.vdd_backend);
            return Ok(
                "Panel powering OFF via Virtual Display — touch, press any key, Volume, or Power to wake"
                    .to_string(),
            );
        }
        start_solo_display_blackout();
        return Ok(
            "Screen dimmed to 0% (install Parsec VDD for true panel power-off) — touch or press any key to wake"
                .to_string(),
        );
    }

    if state.external_active && disable_internal_from_active_paths(true) {
        return Ok("Built-in display turned OFF".to_string());
    }

    let res = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTERNAL | SDC_APPLY) };
    if res == 0 {
        return Ok("Built-in display turned OFF".to_string());
    }

    Err(format!(
        "Failed to turn off built-in display (Win32 error {res})"
    ))
}

fn disable_internal_from_active_paths(save_to_database: bool) -> bool {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if err.0 != 0 || path_count == 0 {
        return false;
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err.0 != 0 {
        return false;
    }

    let external_paths: Vec<DISPLAYCONFIG_PATH_INFO> = paths[..path_count as usize]
        .iter()
        .copied()
        .filter(|path| {
            query_target_info(path)
                .map(|t| !is_internal_target(&t))
                .unwrap_or(true)
        })
        .collect();

    if external_paths.is_empty() || external_paths.len() == path_count as usize {
        return false;
    }

    let mut flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    if save_to_database {
        flags |= SDC_SAVE_TO_DATABASE;
    }
    let res = unsafe {
        SetDisplayConfig(
            Some(&external_paths),
            Some(&modes[..mode_count as usize]),
            flags,
        )
    };
    res == 0
}

fn activate_external_only_from_all_paths() -> bool {
    const MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let err =
        unsafe { GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut path_count, &mut mode_count) };
    if err.0 != 0 || path_count == 0 {
        return false;
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ALL_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err.0 != 0 {
        return false;
    }

    let mut chosen: Option<DISPLAYCONFIG_PATH_INFO> = None;
    for path in &paths[..path_count as usize] {
        let available = path.targetInfo.targetAvailable.as_bool()
            || (path.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0;
        if !available {
            continue;
        }
        let is_ext = query_target_info(path)
            .map(|t| !is_internal_target(&t))
            .unwrap_or(false);
        if is_ext {
            let mut p = *path;
            p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
            p.sourceInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
            p.targetInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
            chosen = Some(p);
            break;
        }
    }

    let Some(ext_path) = chosen else {
        return false;
    };

    let res = unsafe {
        SetDisplayConfig(
            Some(&[ext_path]),
            None,
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    res == 0
}

pub fn find_internal_display() -> Option<DisplayInfo> {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if err.0 != 0 || path_count == 0 {
        return query_display_modes(r"\\.\DISPLAY1", "Primary Display".to_string());
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err.0 != 0 {
        return query_display_modes(r"\\.\DISPLAY1", "Primary Display".to_string());
    }

    for path in &paths[..path_count as usize] {
        let Some(target) = query_target_info(path) else {
            continue;
        };
        if !is_internal_target(&target) {
            continue;
        }

        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source.header.adapterId = path.sourceInfo.adapterId;
        source.header.id = path.sourceInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
            continue;
        }

        let gdi_name = utf16_to_string(&source.viewGdiDeviceName);
        let friendly_name = utf16_to_string(&target.monitorFriendlyDeviceName);
        if let Some(info) = query_display_modes(&gdi_name, friendly_name) {
            return Some(info);
        }
    }

    let state = query_builtin_display_state();
    if state.has_internal && !state.internal_active {
        return None;
    }

    query_display_modes(r"\\.\DISPLAY1", "Primary Display".to_string())
}

fn query_display_modes(gdi_name: &str, friendly_name: String) -> Option<DisplayInfo> {
    let wname = to_wide(gdi_name);
    let mut current = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wname.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut current,
            EDS_RAWMODE,
        )
    };
    if !ok.as_bool() {
        return None;
    }

    let cur_w = current.dmPelsWidth;
    let cur_h = current.dmPelsHeight;
    let cur_hz = current.dmDisplayFrequency;
    let mut rates = BTreeSet::new();
    if cur_hz > 0 {
        rates.insert(cur_hz);
    }

    let mut idx = 0u32;
    loop {
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR(wname.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(idx),
                &mut dm,
                EDS_RAWMODE,
            )
        };
        if !ok.as_bool() {
            break;
        }
        if dm.dmPelsWidth == cur_w && dm.dmPelsHeight == cur_h && dm.dmDisplayFrequency >= 40 {
            rates.insert(dm.dmDisplayFrequency);
        }
        idx += 1;
    }

    Some(DisplayInfo {
        gdi_name: gdi_name.to_string(),
        friendly_name: if friendly_name.is_empty() {
            "Internal Panel".to_string()
        } else {
            friendly_name
        },
        current_hz: cur_hz,
        available_hz: rates.into_iter().collect(),
        width: cur_w,
        height: cur_h,
    })
}

pub fn set_refresh_rate(gdi_name: &str, target_hz: u32) -> bool {
    let wname = to_wide(gdi_name);
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wname.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut dm,
            EDS_RAWMODE,
        )
    };
    if !ok.as_bool() {
        return false;
    }
    if dm.dmDisplayFrequency == target_hz {
        return true;
    }
    dm.dmDisplayFrequency = target_hz;
    let res = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(wname.as_ptr()),
            Some(&dm),
            None,
            CDS_UPDATEREGISTRY,
            None,
        )
    };
    res == DISP_CHANGE_SUCCESSFUL
}

fn utf16_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsec_remove_payload_encodes_big_endian_index() {
        let p = encode_parsec_remove_payload(0x0102);
        assert_eq!(p[0], 0x01);
        assert_eq!(p[1], 0x02);
        assert!(p[2..].iter().all(|&b| b == 0));
    }

    #[test]
    fn wake_message_classifiers() {
        assert!(is_keyboard_wake_message(WM_KEYDOWN, 0x1B));
        assert!(is_keyboard_wake_message(WM_SYSKEYDOWN, 0x41));
        assert!(!is_keyboard_wake_message(WM_KEYDOWN, 0));
        assert!(!is_keyboard_wake_message(WM_LBUTTONDOWN, 0x1B));

        assert!(is_touch_or_click_wake_message(WM_POINTERDOWN));
        assert!(is_touch_or_click_wake_message(WM_TOUCH));
        assert!(is_touch_or_click_wake_message(WM_LBUTTONDOWN));
        assert!(is_touch_or_click_wake_message(WM_RBUTTONDOWN));
        assert!(!is_touch_or_click_wake_message(WM_KEYDOWN));

        assert!(!is_consumer_hid_press(&[]));
        assert!(!is_consumer_hid_press(&[0]));
        assert!(is_consumer_hid_press(&[1]));
        assert!(!is_consumer_hid_press(&[0x01, 0x00, 0x00]));
        assert!(is_consumer_hid_press(&[0x01, 0x00, 0xE9]));
    }

    #[test]
    fn builtin_display_state_transitions() {
        let mut st = BuiltInDisplayState::default();
        assert!(st.can_turn_off_internal());
        assert!(!st.can_turn_on_internal());
        st.internal_active = false;
        assert!(!st.can_turn_off_internal());
        assert!(st.can_turn_on_internal());
        assert!(!st.vdd_backend.is_available());
        st.vdd_backend = VirtualDisplayBackend::ParsecVdd;
        assert!(st.vdd_backend.is_available());
        assert_eq!(st.vdd_backend.key(), "parsec_vdd");
    }
}
