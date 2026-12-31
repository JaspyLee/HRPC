//! ASUS ATKACPI driver interface for portable Flow Z13 / laptop hardware (Windows only).

use crate::config::{clamp_battery_limit, clamp_tdp_triplet, FanCurve, PerformanceMode};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

const ATKACPI_PATH: &str = r"\\.\ATKACPI";
const IOCTL_ATKACPI: u32 = 0x0022_240C;

const METHOD_DSTS: u32 = 0x5354_5344; // "DSTS"
const METHOD_DEVS: u32 = 0x5356_4544; // "DEVS"

pub mod dev {
    pub const CHARGER_MODE: u32 = 0x0012_006C;
    pub const CHARGER_BARREL: i32 = 1;

    pub const CPU_FAN: u32 = 0x0011_0013;
    pub const GPU_FAN: u32 = 0x0011_0014;
    pub const MID_FAN: u32 = 0x0011_0031;

    pub const DEVS_CPU_FAN: u32 = 0x0011_0022;
    pub const DEVS_GPU_FAN: u32 = 0x0011_0023;
    pub const DEVS_CPU_FAN_CURVE: u32 = 0x0011_0024;
    pub const DEVS_GPU_FAN_CURVE: u32 = 0x0011_0025;
    pub const DEVS_MID_FAN_CURVE: u32 = 0x0011_0032;
    pub const FAN_HYSTERESIS: u32 = 0x0011_0034;

    pub const BATTERY_DISCHARGE: u32 = 0x0012_005A;
    pub const BATTERY_LIMIT: u32 = 0x0012_0057;

    pub const PERFORMANCE_MODE: u32 = 0x0012_0075;

    pub const GPU_ECO: u32 = 0x0009_0020;
    pub const GPU_MUX: u32 = 0x0009_0016;

    pub const TEMP_CPU: u32 = 0x0012_0094;
    pub const TEMP_GPU: u32 = 0x0012_0097;

    pub const PPT_APU_A0: u32 = 0x0012_00A0; // sPPT
    pub const PPT_APU_A3: u32 = 0x0012_00A3; // SPL
    pub const PPT_APU_C1: u32 = 0x0012_00C1; // fPPT

    pub const SCREEN_OVERDRIVE: u32 = 0x0005_0019;
    pub const SCREEN_OVERDRIVE_SUPPORT: u32 = 0x0005_0020;

    pub const APU_MEM: u32 = 0x0006_00C1;
    pub const VRAM_MEM: u32 = 0x0006_00C4;

    pub const FN_LOCK: u32 = 0x0010_0023;
    pub const STATUS_LED: u32 = 0x0006_00C2;
    pub const BOOT_SOUND: u32 = 0x0013_0022;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsusFan {
    Cpu,
    Gpu,
    Mid,
}

#[derive(Debug, Clone, Serialize)]
pub struct VramConfig {
    pub options: Vec<(u32, String)>,
    pub current_raw: u32,
    pub uses_dynamic_vram_mem: bool,
}

pub fn can_open_atkacpi() -> bool {
    let wide: Vec<u16> = OsStr::new(ATKACPI_PATH)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let res = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    if let Ok(h) = res
        && h != INVALID_HANDLE_VALUE
        && !h.is_invalid()
    {
        unsafe {
            let _ = CloseHandle(h);
        }
        true
    } else {
        false
    }
}

pub struct AsusAcpi {
    handle: Mutex<Option<HANDLE>>,
    support_cache: Mutex<HashMap<u32, bool>>,
}

// SAFETY: Access to the Win32 HANDLE is synchronized by `Mutex`.
unsafe impl Send for AsusAcpi {}
unsafe impl Sync for AsusAcpi {}

impl Drop for AsusAcpi {
    fn drop(&mut self) {
        if let Some(h) = self.handle.lock().take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

impl AsusAcpi {
    pub fn connect() -> Self {
        let wide: Vec<u16> = OsStr::new(ATKACPI_PATH)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        let opt = match handle {
            Ok(h) if h != INVALID_HANDLE_VALUE && !h.is_invalid() => Some(h),
            _ => None,
        };
        Self {
            handle: Mutex::new(opt),
            support_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.handle.lock().is_some()
    }

    fn call_method(&self, method_id: u32, args: &[u8], out_len: usize) -> Option<Vec<u8>> {
        let guard = self.handle.lock();
        let h = (*guard)?;
        let mut in_buf = vec![0u8; 8 + args.len()];
        in_buf[0..4].copy_from_slice(&method_id.to_le_bytes());
        in_buf[4..8].copy_from_slice(&(args.len() as u32).to_le_bytes());
        in_buf[8..].copy_from_slice(args);

        let mut out_buf = vec![0u8; out_len];
        let mut bytes_returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                IOCTL_ATKACPI,
                Some(in_buf.as_ptr().cast()),
                in_buf.len() as u32,
                Some(out_buf.as_mut_ptr().cast()),
                out_buf.len() as u32,
                Some(&mut bytes_returned),
                None,
            )
        };
        if ok.is_ok() { Some(out_buf) } else { None }
    }

    pub fn device_get(&self, device_id: u32) -> i32 {
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&device_id.to_le_bytes());
        match self.call_method(METHOD_DSTS, &args, 16) {
            Some(out) if out.len() >= 4 => {
                i32::from_le_bytes([out[0], out[1], out[2], out[3]]).wrapping_sub(65536)
            }
            _ => -1,
        }
    }

    pub fn device_get_buffer(&self, device_id: u32, status: u32) -> Option<[u8; 16]> {
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&device_id.to_le_bytes());
        args[4..8].copy_from_slice(&status.to_le_bytes());
        let out = self.call_method(METHOD_DSTS, &args, 16)?;
        let mut arr = [0u8; 16];
        arr.copy_from_slice(&out[0..16]);
        Some(arr)
    }

    pub fn device_get_large(&self, device_id: u32) -> Option<[u8; 64]> {
        let mut args = [0u8; 12];
        args[0..4].copy_from_slice(&device_id.to_le_bytes());
        let out = self.call_method(METHOD_DSTS, &args, 64)?;
        let mut arr = [0u8; 64];
        arr.copy_from_slice(&out[0..64]);
        Some(arr)
    }

    pub fn device_set(&self, device_id: u32, status: i32) -> i32 {
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&device_id.to_le_bytes());
        args[4..8].copy_from_slice(&(status as u32).to_le_bytes());
        match self.call_method(METHOD_DEVS, &args, 16) {
            Some(out) if out.len() >= 4 => i32::from_le_bytes([out[0], out[1], out[2], out[3]]),
            _ => -1,
        }
    }

    pub fn device_set_bytes(&self, device_id: u32, params: &[u8]) -> i32 {
        let mut args = vec![0u8; 4 + params.len()];
        args[0..4].copy_from_slice(&device_id.to_le_bytes());
        args[4..].copy_from_slice(params);
        match self.call_method(METHOD_DEVS, &args, 16) {
            Some(out) if out.len() >= 4 => i32::from_le_bytes([out[0], out[1], out[2], out[3]]),
            _ => -1,
        }
    }

    pub fn is_supported(&self, device_id: u32) -> bool {
        if let Some(&v) = self.support_cache.lock().get(&device_id) {
            return v;
        }
        let supported = self.device_get(device_id) >= 0;
        self.support_cache.lock().insert(device_id, supported);
        supported
    }

    pub fn set_performance_mode(&self, mode: PerformanceMode) -> i32 {
        self.device_set(dev::PERFORMANCE_MODE, mode.acpi_id())
    }

    pub fn set_ppt_limits(&self, spl: u32, sppt: u32, fppt: u32) -> bool {
        let (spl, sppt, fppt) = clamp_tdp_triplet(spl, sppt, fppt);
        if !self.is_supported(dev::PPT_APU_A0) {
            return false;
        }
        let r1 = self.device_set(dev::PPT_APU_A3, spl as i32);
        let r2 = self.device_set(dev::PPT_APU_A0, sppt as i32);
        if self.is_supported(dev::PPT_APU_C1) {
            let _ = self.device_set(dev::PPT_APU_C1, fppt as i32);
        }
        r1 == 1 || r2 == 1
    }

    pub fn get_fan_rpm(&self, fan: AsusFan) -> Option<u32> {
        let id = match fan {
            AsusFan::Cpu => dev::CPU_FAN,
            AsusFan::Gpu => dev::GPU_FAN,
            AsusFan::Mid => dev::MID_FAN,
        };
        let raw = self.device_get(id);
        let units = raw & 0xFFFF;
        if units > 120 || (units == 0 && raw < 0) {
            None
        } else {
            Some((units as u32) * 100)
        }
    }

    pub fn get_fan_curve(&self, fan: AsusFan, mode: PerformanceMode) -> Option<FanCurve> {
        let fan_mode = match mode {
            PerformanceMode::Turbo => 2,
            PerformanceMode::Silent => 1,
            PerformanceMode::Balanced => 0,
        };
        let id = match fan {
            AsusFan::Cpu => dev::DEVS_CPU_FAN_CURVE,
            AsusFan::Gpu => dev::DEVS_GPU_FAN_CURVE,
            AsusFan::Mid => dev::DEVS_MID_FAN_CURVE,
        };
        let buf = self.device_get_buffer(id, fan_mode)?;
        FanCurve::from_acpi_bytes(&buf)
    }

    pub fn set_fan_curve(&self, fan: AsusFan, curve: &FanCurve) -> i32 {
        let bytes = curve.to_acpi_bytes();
        let id = match fan {
            AsusFan::Cpu => dev::DEVS_CPU_FAN_CURVE,
            AsusFan::Gpu => dev::DEVS_GPU_FAN_CURVE,
            AsusFan::Mid => dev::DEVS_MID_FAN_CURVE,
        };
        let res = self.device_set_bytes(id, &bytes);
        if res != 1 {
            let min = ((bytes[8] as u16) * 255 / 100) as u8;
            let max = ((bytes[15] as u16) * 255 / 100) as u8;
            let range_id = match fan {
                AsusFan::Gpu => dev::DEVS_GPU_FAN,
                _ => dev::DEVS_CPU_FAN,
            };
            return self.device_set_bytes(range_id, &[min, max]);
        }
        res
    }

    pub fn set_fan_hysteresis(&self, up: u8, down: u8) -> i32 {
        if !self.is_supported(dev::FAN_HYSTERESIS) {
            return -1;
        }
        let mut payload = [0u8; 16];
        for slot in 0..2 {
            payload[slot * 4] = up;
            payload[slot * 4 + 1] = down;
        }
        self.device_set_bytes(dev::FAN_HYSTERESIS, &payload)
    }

    pub fn set_battery_limit(&self, limit: u8) -> i32 {
        self.device_set(dev::BATTERY_LIMIT, clamp_battery_limit(limit) as i32)
    }

    pub fn get_battery_discharge_watts(&self) -> Option<f32> {
        let mut buf = self.device_get_buffer(dev::BATTERY_DISCHARGE, 0)?;
        if buf[2] > 0 {
            buf[2] = 0;
            let raw = i16::from_le_bytes([buf[0], buf[1]]);
            Some(raw as f32 / 100.0)
        } else {
            None
        }
    }

    pub fn is_gpu_eco_supported(&self) -> bool {
        self.is_supported(dev::GPU_ECO)
    }

    pub fn get_gpu_eco(&self) -> Option<bool> {
        let v = self.device_get(dev::GPU_ECO);
        if v < 0 { None } else { Some(v == 1) }
    }

    pub fn set_gpu_eco(&self, eco: bool) -> i32 {
        if !self.is_gpu_eco_supported() {
            return -1;
        }
        self.device_set(dev::GPU_ECO, if eco { 1 } else { 0 })
    }

    pub fn is_gpu_mux_supported(&self) -> bool {
        self.is_supported(dev::GPU_MUX)
    }

    pub fn is_overdrive_supported(&self) -> bool {
        self.device_get(dev::SCREEN_OVERDRIVE_SUPPORT) == 1
    }

    pub fn get_overdrive(&self) -> bool {
        self.device_get(dev::SCREEN_OVERDRIVE) == 1
    }

    pub fn set_overdrive(&self, enabled: bool) -> i32 {
        self.device_set(dev::SCREEN_OVERDRIVE, if enabled { 1 } else { 0 })
    }

    pub fn set_fn_lock(&self, locked: bool) -> i32 {
        self.device_set(dev::FN_LOCK, if locked { 1 } else { 0 })
    }

    pub fn set_boot_sound(&self, enabled: bool) -> i32 {
        self.device_set(dev::BOOT_SOUND, if enabled { 1 } else { 0 })
    }

    pub fn set_status_led(&self, enabled: bool) -> i32 {
        self.device_set(dev::STATUS_LED, if enabled { 1 } else { 0 })
    }

    pub fn get_vram_config(&self) -> Option<VramConfig> {
        if let Some(buf) = self.device_get_large(dev::VRAM_MEM) {
            let status = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            if (status & 0x10000) != 0 && (status & 0x80000) == 0 {
                let count = ((status & 0xFFFF) as usize).min((buf.len() - 6) / 2);
                if count >= 2 {
                    let unit_mb: u32 = if (status & 0x20000) != 0 { 512 } else { 1 };
                    let current_raw = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
                    let mut options = Vec::with_capacity(count);
                    options.push((0, "Auto".to_string()));
                    for i in 1..count {
                        let raw_val = u16::from_le_bytes([buf[6 + i * 2], buf[7 + i * 2]]) as u32;
                        let mb = raw_val * unit_mb;
                        let label = if mb >= 1024 && mb % 1024 == 0 {
                            format!("{} GB", mb / 1024)
                        } else if mb >= 1024 {
                            format!("{:.1} GB", mb as f32 / 1024.0)
                        } else {
                            format!("{mb} MB")
                        };
                        options.push((raw_val, label));
                    }
                    return Some(VramConfig {
                        options,
                        current_raw,
                        uses_dynamic_vram_mem: true,
                    });
                }
            }
        }

        const APU_ENUM: [i32; 9] = [0, 2, 3, 4, 5, 7, 8, 9, 6];
        const APU_LABELS: [&str; 9] = [
            "Auto", "1 GB", "2 GB", "3 GB", "4 GB", "5 GB", "6 GB", "7 GB", "8 GB",
        ];
        let mem = self.device_get(dev::APU_MEM);
        if mem >= 0 {
            let idx = APU_ENUM
                .iter()
                .position(|&x| x == mem - 0x100)
                .unwrap_or(0) as u32;
            let options = APU_LABELS
                .iter()
                .enumerate()
                .map(|(i, s)| (i as u32, (*s).to_string()))
                .collect();
            return Some(VramConfig {
                options,
                current_raw: idx,
                uses_dynamic_vram_mem: false,
            });
        }
        None
    }

    pub fn set_vram_mem(&self, raw_value: u32, dynamic: bool) -> i32 {
        if dynamic {
            self.device_set(dev::VRAM_MEM, raw_value as i32)
        } else {
            const APU_ENUM: [i32; 9] = [0, 2, 3, 4, 5, 7, 8, 9, 6];
            let idx = (raw_value as usize).min(APU_ENUM.len() - 1);
            let encoded = if idx == 0 { 0 } else { 0x100 | APU_ENUM[idx] };
            self.device_set(dev::APU_MEM, encoded)
        }
    }
}
