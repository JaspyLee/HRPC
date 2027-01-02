//! Windows power overlay & CPU boost helpers (Windows only).

use crate::config::PerformanceMode;
use std::sync::OnceLock;
use windows::core::{s, w, GUID};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
    PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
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
const GUID_SUB_VIDEO: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
const GUID_VIDEO_IDLE: GUID = GUID::from_u128(0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e);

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

/// Reads Windows' configured "Turn off display after" (`VIDEOIDLE`) timeout in seconds.
/// Returns `Some(0)` when set to "Never".
pub fn read_windows_display_timeout_secs(on_ac: bool) -> Option<u32> {
    let scheme = get_active_scheme()?;
    let mut val = 0u32;
    let code: u32 = unsafe {
        if on_ac {
            PowerReadACValueIndex(
                None,
                Some(&scheme),
                Some(&GUID_SUB_VIDEO),
                Some(&GUID_VIDEO_IDLE),
                &mut val,
            )
            .0
        } else {
            PowerReadDCValueIndex(
                None,
                Some(&scheme),
                Some(&GUID_SUB_VIDEO),
                Some(&GUID_VIDEO_IDLE),
                &mut val,
            )
        }
    };
    if code == 0 {
        Some(val)
    } else {
        None
    }
}

/// Returns seconds elapsed since the last keyboard/mouse/touch input event.
pub fn user_idle_secs() -> Option<u64> {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { GetLastInputInfo(&mut lii) };
    if !ok.as_bool() {
        return None;
    }
    let now_ticks = unsafe { GetTickCount() };
    let elapsed_ms = now_ticks.wrapping_sub(lii.dwTime);
    Some((elapsed_ms / 1000) as u64)
}

/// Returns `true` when Windows reports a fullscreen D3D app, presentation, or busy state.
pub fn is_fullscreen_or_presentation_active() -> bool {
    let Ok(state) = (unsafe { SHQueryUserNotificationState() }) else {
        return false;
    };
    state == QUNS_BUSY || state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE
}

/// Computes the effective idle threshold (seconds) before pre-emptive Parsec VDD panel-off.
/// When `override_secs == 0`, leads Windows' `VIDEOIDLE` by 15s so S0ix never engages first.
pub fn compute_effective_idle_trigger_secs(
    override_secs: u32,
    windows_videoidle_secs: Option<u32>,
) -> Option<u64> {
    if override_secs > 0 {
        return Some((override_secs as u64).max(30));
    }
    match windows_videoidle_secs {
        Some(w) if w > 45 => Some((w - 15) as u64),
        Some(w) if w > 0 => Some((w as u64).saturating_sub(5).max(20)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_idle_trigger_leads_windows_videoidle() {
        assert_eq!(compute_effective_idle_trigger_secs(0, Some(300)), Some(285));
        assert_eq!(compute_effective_idle_trigger_secs(0, Some(60)), Some(45));
        assert_eq!(compute_effective_idle_trigger_secs(0, Some(30)), Some(25));
        assert_eq!(compute_effective_idle_trigger_secs(0, Some(15)), Some(20));
        assert_eq!(compute_effective_idle_trigger_secs(0, Some(0)), None);
        assert_eq!(compute_effective_idle_trigger_secs(0, None), None);
        assert_eq!(compute_effective_idle_trigger_secs(120, Some(300)), Some(120));
        assert_eq!(compute_effective_idle_trigger_secs(10, Some(300)), Some(30));
    }

    #[test]
    fn windows_display_timeout_and_idle_probes_run() {
        let _ = read_windows_display_timeout_secs(true);
        assert!(user_idle_secs().is_some());
    }
}
