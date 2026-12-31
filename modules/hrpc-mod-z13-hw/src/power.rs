//! Windows power overlay & CPU boost helpers (Windows only).

use crate::config::PerformanceMode;
use std::sync::OnceLock;
use windows::core::{s, w, GUID};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerSetActiveScheme, PowerWriteACValueIndex,
    PowerWriteDCValueIndex, SYSTEM_POWER_STATUS,
};

type FnGetOverlay = unsafe extern "system" fn(*mut GUID) -> u32;
type FnSetOverlay = unsafe extern "system" fn(GUID) -> u32;

struct OverlayFns {
    get: Option<FnGetOverlay>,
    set: Option<FnSetOverlay>,
}

static OVERLAY_FNS: OnceLock<OverlayFns> = OnceLock::new();

fn overlay_fns() -> &'static OverlayFns {
    OVERLAY_FNS.get_or_init(|| unsafe {
        let Ok(hmod) = LoadLibraryW(w!("powrprof.dll")) else {
            return OverlayFns { get: None, set: None };
        };
        let get = GetProcAddress(hmod, s!("PowerGetEffectiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, FnGetOverlay>(p));
        let set = GetProcAddress(hmod, s!("PowerSetActiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, FnSetOverlay>(p));
        OverlayFns { get, set }
    })
}

const GUID_CPU: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const GUID_BOOST: GUID = GUID::from_u128(0xbe337238_0d82_4146_a960_4f3749d470c7);

const OVERLAY_SILENT: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const OVERLAY_BALANCED: GUID = GUID::from_u128(0x00000000_0000_0000_0000_000000000000);
const OVERLAY_TURBO: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);
const PLAN_BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);

fn get_active_scheme() -> Option<GUID> {
    let mut ptr: *mut GUID = std::ptr::null_mut();
    let err = unsafe { PowerGetActiveScheme(None, &mut ptr) };
    if err.0 != 0 || ptr.is_null() {
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(ptr.cast())));
    }
    Some(guid)
}

fn is_battery_saver_active() -> bool {
    let mut sps = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut sps).is_ok() && sps.SystemStatusFlag == 1 }
}

pub fn set_windows_power_mode(mode: PerformanceMode) {
    if let Some(active) = get_active_scheme()
        && active != PLAN_BALANCED
    {
        unsafe {
            let _ = PowerSetActiveScheme(None, Some(&PLAN_BALANCED));
        }
    }
    if is_battery_saver_active() {
        return;
    }
    let target = match mode {
        PerformanceMode::Silent => OVERLAY_SILENT,
        PerformanceMode::Balanced => OVERLAY_BALANCED,
        PerformanceMode::Turbo => OVERLAY_TURBO,
    };
    let fns = overlay_fns();
    let Some(set_fn) = fns.set else {
        return;
    };
    let mut current = GUID::zeroed();
    let get_status = match fns.get {
        Some(get_fn) => unsafe { get_fn(&mut current) },
        None => 1,
    };
    if get_status != 0 || current != target {
        unsafe {
            let _ = set_fn(target);
        }
    }
}

pub fn set_cpu_boost(boost: i32) {
    if !(0..=6).contains(&boost) {
        return;
    }
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    unsafe {
        let _ = PowerWriteACValueIndex(
            None,
            &scheme,
            Some(&GUID_CPU),
            Some(&GUID_BOOST),
            boost as u32,
        );
        let _ = PowerWriteDCValueIndex(
            None,
            &scheme,
            Some(&GUID_CPU),
            Some(&GUID_BOOST),
            boost as u32,
        );
        let _ = PowerSetActiveScheme(None, Some(&scheme));
    }
}
