//! Portable laptop/tablet sensors: ASUS ACPI temps/fans + Win32 battery/AC/USB-C PD status.

use crate::acpi::{dev, AsusAcpi, AsusFan};
use crate::config::PowerSource;
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use windows::core::PCWSTR;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Power::{
    CallNtPowerInformation, GetSystemPowerStatus, SystemBatteryState, SYSTEM_BATTERY_STATE,
    SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};
use windows::Win32::System::Threading::GetSystemTimes;

#[derive(Debug, Clone, Default)]
pub struct SensorSnapshot {
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub cpu_util: Option<f32>,
    pub cpu_fan_rpm: Option<u32>,
    pub gpu_fan_rpm: Option<u32>,
    pub battery_percent: Option<u8>,
    pub battery_rate_w: Option<f32>,
    pub charging: bool,
    pub discharging: bool,
    pub power_source: PowerSource,
    pub remaining_wh: Option<f32>,
    pub full_wh: Option<f32>,
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

pub fn read_cpu_utilization() -> Option<f32> {
    static PREV: OnceLock<Mutex<Option<(u64, u64, u64)>>> = OnceLock::new();
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = unsafe {
        GetSystemTimes(
            Some(&mut idle as *mut FILETIME),
            Some(&mut kernel as *mut FILETIME),
            Some(&mut user as *mut FILETIME),
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    let cur = (
        filetime_to_u64(idle),
        filetime_to_u64(kernel),
        filetime_to_u64(user),
    );
    let mut guard = PREV.get_or_init(|| Mutex::new(None)).lock();
    let prev = guard.replace(cur)?;
    let d_idle = cur.0.saturating_sub(prev.0);
    let d_kernel = cur.1.saturating_sub(prev.1);
    let d_user = cur.2.saturating_sub(prev.2);
    let total = d_kernel.saturating_add(d_user);
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(d_idle);
    Some((busy as f32 / total as f32).clamp(0.0, 1.0))
}

#[derive(Debug, Clone)]
pub struct SystemInfo {
    pub manufacturer: String,
    pub model: String,
    pub board: String,
    pub bios_version: String,
    pub cpu_name: String,
}

impl SystemInfo {
    pub fn detect() -> Self {
        let manufacturer = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "SystemManufacturer",
        )
        .unwrap_or_else(|| "ASUS".to_string());
        let model = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "SystemProductName",
        )
        .unwrap_or_else(|| "ASUS Portable Device".to_string());
        let board = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "BaseBoardProduct",
        )
        .unwrap_or_default();
        let bios_version = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "BIOSVersion",
        )
        .unwrap_or_default();
        let cpu_name = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "ProcessorNameString",
        )
        .unwrap_or_else(|| "Unknown CPU".to_string());

        Self {
            manufacturer,
            model,
            board,
            bios_version,
            cpu_name,
        }
    }

    pub fn is_portable_model(&self) -> bool {
        let combined = format!("{} {}", self.model, self.board).to_ascii_uppercase();
        combined.contains("Z13")
            || combined.contains("GZ302")
            || combined.contains("FLOW")
            || combined.contains("ZEPHYRUS")
            || combined.contains("ALLY")
    }
}

pub fn has_system_battery() -> bool {
    let mut sps = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut sps).is_ok() } {
        // 128 = no system battery, 255 = unknown
        sps.BatteryFlag != 128 && sps.BatteryFlag != 255
    } else {
        false
    }
}

pub fn read_power_source(acpi: &AsusAcpi) -> PowerSource {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let online = unsafe { GetSystemPowerStatus(&mut sps).is_ok() } && sps.ACLineStatus == 1;
    if !online {
        return PowerSource::Battery;
    }
    let charger_mode = acpi.device_get(dev::CHARGER_MODE);
    if charger_mode > 0 && (charger_mode & dev::CHARGER_BARREL) == 0 {
        PowerSource::UsbC
    } else {
        PowerSource::Barrel
    }
}

pub fn read_sensors(acpi: &AsusAcpi) -> SensorSnapshot {
    let mut snap = SensorSnapshot::default();

    let cpu_t = acpi.device_get(dev::TEMP_CPU);
    if (1..125).contains(&cpu_t) {
        snap.cpu_temp_c = Some(cpu_t as f32);
    }
    let gpu_t = acpi.device_get(dev::TEMP_GPU);
    if (1..125).contains(&gpu_t) {
        snap.gpu_temp_c = Some(gpu_t as f32);
    }

    snap.cpu_fan_rpm = acpi.get_fan_rpm(AsusFan::Cpu);
    snap.gpu_fan_rpm = acpi.get_fan_rpm(AsusFan::Gpu);

    let mut bs = SYSTEM_BATTERY_STATE::default();
    let status = unsafe {
        CallNtPowerInformation(
            SystemBatteryState,
            None,
            0,
            Some((&mut bs as *mut SYSTEM_BATTERY_STATE).cast()),
            size_of::<SYSTEM_BATTERY_STATE>() as u32,
        )
    };
    if status.0 == 0 && bool::from(bs.BatteryPresent) {
        snap.charging = bs.Charging.into();
        snap.discharging = bs.Discharging.into();
        if bs.MaxCapacity > 0 {
            let pct = ((bs.RemainingCapacity as f64 / bs.MaxCapacity as f64) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8;
            snap.battery_percent = Some(pct);
            snap.remaining_wh = Some(bs.RemainingCapacity as f32 / 1000.0);
            snap.full_wh = Some(bs.MaxCapacity as f32 / 1000.0);
        }
        let rate_mw = bs.Rate as i32;
        if rate_mw != 0 && rate_mw != i32::MIN && rate_mw.abs() < 250_000 {
            snap.battery_rate_w = Some(rate_mw as f32 / 1000.0);
        }
    }

    if snap.battery_percent.is_none() {
        let mut sps = SYSTEM_POWER_STATUS::default();
        if unsafe { GetSystemPowerStatus(&mut sps).is_ok() } && sps.BatteryLifePercent <= 100 {
            snap.battery_percent = Some(sps.BatteryLifePercent);
        }
    }
    if snap.battery_rate_w.is_none() {
        snap.battery_rate_w = acpi.get_battery_discharge_watts();
    }

    snap.power_source = read_power_source(acpi);
    snap.cpu_util = read_cpu_utilization();
    snap
}

fn read_reg_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let sub_w: Vec<u16> = OsStr::new(subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let val_w: Vec<u16> = OsStr::new(value_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey) }.is_err()
    {
        return None;
    }

    let mut reg_type = REG_SZ;
    let mut size = 0u32;
    if unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            None,
            Some(&mut size),
        )
    }
    .is_err()
        || size < 2
    {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    let q2 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if q2.is_err() {
        return None;
    }

    let u16s: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    let s = String::from_utf16_lossy(&u16s).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}
