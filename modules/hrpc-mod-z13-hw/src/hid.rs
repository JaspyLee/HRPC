//! ASUS Vendor HID lighting control (portable wire packet builder + Win32 I/O).

use crate::config::{AuraMode, AuraSpeed};

pub const AURA_REPORT_ID: u8 = 0x5D;
pub const INPUT_REPORT_ID: u8 = 0x5A;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidEvent {
    Z13SideButton,     // EventID 95
    CyclePerformance,  // EventID 174 / 153 / 93 (Fn+F5)
    CycleBacklight,    // EventID 199 (Z13 Fn+F11)
    BacklightDown,     // EventID 197 (Fn+F2)
    BacklightUp,       // EventID 196 (Fn+F3)
    CycleAuraMode,     // EventID 179 / 178 (Fn+F4)
    ToggleFnLock,      // EventID 158 (Fn+C)
    TabletModeChanged, // EventID 189
    RawKey(u8),
}

/// Pure decoder for ASUS `0x5A` vendor HID hotkey reports (unit-testable on all OSes).
pub fn decode_asus_hotkey(report: &[u8]) -> Option<HidEvent> {
    if report.len() < 2 || report[0] != INPUT_REPORT_ID {
        return None;
    }
    let code = report[1];
    if code == 0 || code == 236 {
        return None;
    }
    let ev = match code {
        95 => HidEvent::Z13SideButton,
        174 | 153 | 93 => HidEvent::CyclePerformance,
        199 => HidEvent::CycleBacklight,
        197 => HidEvent::BacklightDown,
        196 => HidEvent::BacklightUp,
        179 | 178 => HidEvent::CycleAuraMode,
        158 => HidEvent::ToggleFnLock,
        189 => HidEvent::TabletModeChanged,
        other => HidEvent::RawKey(other),
    };
    Some(ev)
}

/// Pure 17-byte ASUS Aura HID packet builder (unit-testable on all OSes).
pub fn build_aura_message(
    mode: AuraMode,
    color1: [u8; 3],
    color2: [u8; 3],
    speed: AuraSpeed,
) -> Vec<u8> {
    let mut msg = vec![0u8; 17];
    msg[0] = AURA_REPORT_ID;
    msg[1] = 0xB3;
    msg[2] = 0x00;
    let wire_mode = match mode {
        AuraMode::SurfaceSync => AuraMode::Static as u8,
        other => other as u8,
    };
    msg[3] = wire_mode;
    msg[4] = color1[0];
    msg[5] = color1[1];
    msg[6] = color1[2];
    msg[7] = speed.wire_byte();
    msg[8] = 0x00;
    msg[9] = if color1 == [0, 0, 0] {
        0xFF
    } else if mode == AuraMode::Breathe {
        0x01
    } else {
        0x00
    };
    msg[10] = color2[0];
    msg[11] = color2[1];
    msg[12] = color2[2];
    msg
}

#[cfg(target_os = "windows")]
mod win {
    use super::{build_aura_message, decode_asus_hotkey, HidEvent, AURA_REPORT_ID, INPUT_REPORT_ID};
    use crate::config::{AuraMode, AuraPowerConfig, AuraSpeed};
    use crossbeam_channel::Sender;
    use parking_lot::Mutex;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Duration;
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_SetFeature, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, PHIDP_PREPARSED_DATA,
    };
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    pub const ASUS_VID: u16 = 0x0B05;
    pub const Z13_KEYBOARD_PID: u16 = 0x1A30;
    pub const Z13_REAR_LIGHT_PID: u16 = 0x18C6;
    pub const MAIN_AURA_PIDS: &[u16] = &[
        0x1A30, 0x1854, 0x1869, 0x1866, 0x19B6, 0x1822, 0x1837, 0x184A, 0x183D, 0x8502, 0x1807,
        0x17E0, 0x1ABE, 0x1B4C, 0x1B6E, 0x1B2C, 0x8854, 0x1CE7, 0x1CE6, 0x1BF2, 0x1BF3, 0x1CD7,
        0x1CD8, 0x4B42,
    ];
    const MESSAGE_APPLY: &[u8] = &[AURA_REPORT_ID, 0xB4];
    const MESSAGE_SET: &[u8] = &[AURA_REPORT_ID, 0xB5, 0x00, 0x00, 0x00];

    static HID_LOCK: Mutex<()> = Mutex::new(());

    #[derive(Debug, Clone)]
    #[allow(dead_code)]
    pub struct HidEndpoint {
        pub path: Vec<u16>,
        pub pid: u16,
        pub feature_len: usize,
        pub output_len: usize,
        pub input_len: usize,
    }

    pub fn enumerate_asus_hid(pids: Option<&[u16]>) -> Vec<HidEndpoint> {
        let mut found = Vec::new();
        let hid_guid: GUID = unsafe { HidD_GetHidGuid() };
        let Ok(dev_info) = (unsafe {
            SetupDiGetClassDevsW(
                Some(&hid_guid),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        }) else {
            return found;
        };

        let mut idx = 0u32;
        loop {
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if unsafe {
                SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut iface_data)
            }
            .is_err()
            {
                break;
            }
            idx += 1;

            let mut req_size = 0u32;
            let _ = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    None,
                    0,
                    Some(&mut req_size),
                    None,
                )
            };
            if req_size < 8 {
                continue;
            }

            let mut detail_buf = vec![0u8; req_size as usize];
            let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            unsafe {
                (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            }
            if unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    Some(detail_ptr),
                    req_size,
                    None,
                    None,
                )
            }
            .is_err()
            {
                continue;
            }

            let path_bytes = &detail_buf[4..];
            let mut path_w: Vec<u16> = path_bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&w| w != 0)
                .collect();
            path_w.push(0);

            let Ok(h) = (unsafe {
                CreateFileW(
                    PCWSTR(path_w.as_ptr()),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            }) else {
                continue;
            };
            if h == INVALID_HANDLE_VALUE || h.is_invalid() {
                continue;
            }

            let mut attrs = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            let mut endpoint = None;
            if unsafe { HidD_GetAttributes(h, &mut attrs) } && attrs.VendorID == ASUS_VID {
                let pid_matches = match pids {
                    Some(filter) => filter.contains(&attrs.ProductID),
                    None => {
                        MAIN_AURA_PIDS.contains(&attrs.ProductID)
                            || attrs.ProductID == Z13_REAR_LIGHT_PID
                    }
                };
                if pid_matches {
                    let mut preparsed = PHIDP_PREPARSED_DATA::default();
                    if unsafe { HidD_GetPreparsedData(h, &mut preparsed) } {
                        let mut caps = HIDP_CAPS::default();
                        let caps_ok = unsafe { HidP_GetCaps(preparsed, &mut caps) };
                        unsafe {
                            let _ = HidD_FreePreparsedData(preparsed);
                        }
                        if caps_ok.is_ok()
                            && caps.UsagePage >= 0xFF00
                            && caps.FeatureReportByteLength > 0
                        {
                            endpoint = Some(HidEndpoint {
                                path: path_w,
                                pid: attrs.ProductID,
                                feature_len: caps.FeatureReportByteLength as usize,
                                output_len: caps.OutputReportByteLength as usize,
                                input_len: caps.InputReportByteLength as usize,
                            });
                        }
                    }
                }
            }
            unsafe {
                let _ = CloseHandle(h);
            }
            if let Some(ep) = endpoint {
                found.push(ep);
            }
        }

        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
        }
        found
    }

    fn open_rw(path: &[u16]) -> Option<HANDLE> {
        let h = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match h {
            Ok(h) if h != INVALID_HANDLE_VALUE && !h.is_invalid() => Some(h),
            _ => None,
        }
    }

    fn set_feature_on(ep: &HidEndpoint, data: &[u8]) -> bool {
        let Some(h) = open_rw(&ep.path) else {
            return false;
        };
        let len = ep.feature_len.max(data.len());
        let mut buf = vec![0u8; len];
        let copy_n = data.len().min(len);
        buf[..copy_n].copy_from_slice(&data[..copy_n]);
        let ok = unsafe { HidD_SetFeature(h, buf.as_ptr().cast(), buf.len() as u32) };
        unsafe {
            let _ = CloseHandle(h);
        }
        ok
    }

    fn write_reports_on(ep: &HidEndpoint, packets: &[Vec<u8>]) -> bool {
        let Some(h) = open_rw(&ep.path) else {
            return false;
        };
        let mut any_ok = false;
        for pkt in packets {
            let ok = if ep.output_len > 0 {
                let len = ep.output_len.max(pkt.len());
                let mut buf = vec![0u8; len];
                let n = pkt.len().min(len);
                buf[..n].copy_from_slice(&pkt[..n]);
                let mut written = 0u32;
                unsafe { WriteFile(h, Some(&buf), Some(&mut written), None).is_ok() }
            } else {
                let len = ep.feature_len.max(pkt.len());
                let mut buf = vec![0u8; len];
                let n = pkt.len().min(len);
                buf[..n].copy_from_slice(&pkt[..n]);
                unsafe { HidD_SetFeature(h, buf.as_ptr().cast(), buf.len() as u32) }
            };
            if !ok && ep.feature_len > 0 {
                let len = ep.feature_len.max(pkt.len());
                let mut buf = vec![0u8; len];
                let n = pkt.len().min(len);
                buf[..n].copy_from_slice(&pkt[..n]);
                any_ok |= unsafe { HidD_SetFeature(h, buf.as_ptr().cast(), buf.len() as u32) };
            } else {
                any_ok |= ok;
            }
        }
        unsafe {
            let _ = CloseHandle(h);
        }
        any_ok
    }

    pub fn detect_counts() -> (usize, usize) {
        let _g = HID_LOCK.lock();
        let kb = enumerate_asus_hid(Some(MAIN_AURA_PIDS)).len();
        let rear = enumerate_asus_hid(Some(&[Z13_REAR_LIGHT_PID])).len();
        (kb, rear)
    }

    pub fn init_hid() -> usize {
        let _g = HID_LOCK.lock();
        let endpoints = enumerate_asus_hid(None);
        let mut input_init = vec![INPUT_REPORT_ID];
        input_init.extend_from_slice(b"ASUS Tech.Inc.");
        let mut aura_init = vec![AURA_REPORT_ID];
        aura_init.extend_from_slice(b"ASUS Tech.Inc.");
        let dyn_light_init = vec![AURA_REPORT_ID, 0xC0, 0x03, 0x01];
        for ep in &endpoints {
            let _ = set_feature_on(ep, &input_init);
            let _ = write_reports_on(ep, &[aura_init.clone(), dyn_light_init.clone()]);
        }
        endpoints.len()
    }

    pub fn set_keyboard_brightness(level: u8) -> usize {
        let _g = HID_LOCK.lock();
        let clamped = level.min(3);
        let pkt = [INPUT_REPORT_ID, 0xBA, 0xC5, 0xC4, clamped];
        let mut sent = 0usize;
        for ep in &enumerate_asus_hid(None) {
            if set_feature_on(ep, &pkt) {
                sent += 1;
            }
        }
        sent
    }

    pub fn apply_keyboard_aura(
        mode: AuraMode,
        speed: AuraSpeed,
        color1: [u8; 3],
        color2: [u8; 3],
    ) -> usize {
        let _g = HID_LOCK.lock();
        let packets = vec![
            build_aura_message(mode, color1, color2, speed),
            MESSAGE_SET.to_vec(),
            MESSAGE_APPLY.to_vec(),
        ];
        let mut ok = 0usize;
        for ep in &enumerate_asus_hid(Some(MAIN_AURA_PIDS)) {
            if write_reports_on(ep, &packets) {
                ok += 1;
            }
        }
        ok
    }

    pub fn apply_rear_window_aura(mode: AuraMode, speed: AuraSpeed, color: [u8; 3]) -> usize {
        let _g = HID_LOCK.lock();
        let packets = vec![
            build_aura_message(mode, color, color, speed),
            MESSAGE_SET.to_vec(),
            MESSAGE_APPLY.to_vec(),
        ];
        let mut ok = 0usize;
        for ep in &enumerate_asus_hid(Some(&[Z13_REAR_LIGHT_PID])) {
            if write_reports_on(ep, &packets) {
                ok += 1;
            }
        }
        ok
    }

    pub fn apply_aura_power(cfg: &AuraPowerConfig) -> usize {
        let _g = HID_LOCK.lock();
        let mut keyb = 0u8;
        if cfg.rear_boot { keyb |= 1 << 0; }
        if cfg.keyboard_boot { keyb |= 1 << 1; }
        if cfg.rear_awake { keyb |= 1 << 2; }
        if cfg.keyboard_awake { keyb |= 1 << 3; }
        if cfg.rear_sleep { keyb |= 1 << 4; }
        if cfg.keyboard_sleep { keyb |= 1 << 5; }
        if cfg.rear_shutdown { keyb |= 1 << 6; }
        if cfg.keyboard_shutdown { keyb |= 1 << 7; }

        let mut bar = 0u8;
        if cfg.rear_awake { bar |= (1 << 0) | (1 << 2); }
        if cfg.rear_boot { bar |= 1 << 1; }
        if cfg.rear_sleep { bar |= 1 << 3; }
        if cfg.rear_shutdown { bar |= 1 << 4; }

        let mut lid = 0u8;
        if cfg.rear_boot { lid |= (1 << 0) | (1 << 4); }
        if cfg.rear_awake { lid |= (1 << 1) | (1 << 5); }
        if cfg.rear_sleep { lid |= (1 << 2) | (1 << 6); }
        if cfg.rear_shutdown { lid |= (1 << 3) | (1 << 7); }

        let pkt = vec![AURA_REPORT_ID, 0xBD, 0x01, keyb, bar, lid, lid, 0xFF];
        let mut ok = 0usize;
        for ep in &enumerate_asus_hid(None) {
            if write_reports_on(ep, &[pkt.clone()]) {
                ok += 1;
            }
        }
        ok
    }

    fn open_rw_overlapped(path: &[u16]) -> Option<HANDLE> {
        let h = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        match h {
            Ok(h) if h != INVALID_HANDLE_VALUE && !h.is_invalid() => Some(h),
            _ => None,
        }
    }

    /// Spawns an overlapped vendor HID input listener that exits cleanly within <=250 ms
    /// when `stop` is raised during dual-slot `yield_exclusive()` / `stop()`.
    pub fn spawn_input_listener(
        tx: Sender<HidEvent>,
        stop: Arc<AtomicBool>,
    ) -> Option<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("hrpc-z13-hid-listener".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let endpoints = {
                        let _g = HID_LOCK.lock();
                        enumerate_asus_hid(None)
                    };
                    let target = endpoints
                        .iter()
                        .find(|ep| ep.pid == Z13_KEYBOARD_PID && ep.input_len > 1)
                        .or_else(|| endpoints.iter().find(|ep| ep.input_len > 1))
                        .cloned();

                    let Some(ep) = target else {
                        for _ in 0..12 {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                        continue;
                    };

                    let Some(h) = open_rw_overlapped(&ep.path) else {
                        for _ in 0..8 {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                        continue;
                    };

                    let Ok(ev) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
                        unsafe {
                            let _ = CloseHandle(h);
                        }
                        return;
                    };

                    let mut buf = vec![0u8; ep.input_len.max(16)];
                    while !stop.load(Ordering::Relaxed) {
                        unsafe {
                            let _ = ResetEvent(ev);
                        }
                        let mut ov = OVERLAPPED {
                            hEvent: ev,
                            ..Default::default()
                        };
                        let mut read = 0u32;
                        let res = unsafe { ReadFile(h, Some(&mut buf), Some(&mut read), Some(&mut ov)) };
                        let ready = if res.is_ok() {
                            true
                        } else if unsafe { GetLastError() } == ERROR_IO_PENDING {
                            let mut got = false;
                            loop {
                                if stop.load(Ordering::Relaxed) {
                                    unsafe {
                                        let _ = CancelIoEx(h, Some(&ov));
                                    }
                                    break;
                                }
                                let wait = unsafe { WaitForSingleObject(ev, 200) };
                                if wait == WAIT_OBJECT_0 {
                                    got = unsafe { GetOverlappedResult(h, &ov, &mut read, false).is_ok() };
                                    break;
                                } else if wait != WAIT_TIMEOUT {
                                    break;
                                }
                            }
                            got
                        } else {
                            break;
                        };

                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if !ready || read < 2 {
                            break;
                        }
                        if let Some(hid_ev) = decode_asus_hotkey(&buf[..read as usize]) {
                            let _ = tx.send(hid_ev);
                        }
                    }

                    unsafe {
                        let _ = CancelIoEx(h, None);
                        let _ = CloseHandle(ev);
                        let _ = CloseHandle(h);
                    }
                    if !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            })
            .ok()
    }
    /// Persistent volatile HID session for streaming Surface Sync frames without
    /// MCU EEPROM/flash writes (`MESSAGE_SET 0xB5` is intentionally omitted).
    pub struct LiveAuraSession {
        kb_handles: Vec<(HANDLE, usize, usize)>,
        rear_handles: Vec<(HANDLE, usize, usize)>,
    }

    unsafe impl Send for LiveAuraSession {}

    impl LiveAuraSession {
        pub fn open() -> Self {
            let _g = HID_LOCK.lock();
            let mut kb_handles = Vec::new();
            for ep in enumerate_asus_hid(Some(MAIN_AURA_PIDS)) {
                if let Some(h) = open_rw(&ep.path) {
                    kb_handles.push((h, ep.output_len, ep.feature_len));
                }
            }
            let mut rear_handles = Vec::new();
            for ep in enumerate_asus_hid(Some(&[Z13_REAR_LIGHT_PID])) {
                if let Some(h) = open_rw(&ep.path) {
                    rear_handles.push((h, ep.output_len, ep.feature_len));
                }
            }
            Self {
                kb_handles,
                rear_handles,
            }
        }

        fn write_volatile(handles: &[(HANDLE, usize, usize)], rgb: [u8; 3]) {
            if handles.is_empty() {
                return;
            }
            let msg = build_aura_message(AuraMode::Static, rgb, rgb, AuraSpeed::Normal);
            for &(h, out_len, feat_len) in handles {
                for pkt in [&msg[..], MESSAGE_APPLY] {
                    let ok = if out_len > 0 {
                        let len = out_len.max(pkt.len());
                        let mut buf = vec![0u8; len];
                        let n = pkt.len().min(len);
                        buf[..n].copy_from_slice(&pkt[..n]);
                        let mut written = 0u32;
                        unsafe { WriteFile(h, Some(&buf), Some(&mut written), None).is_ok() }
                    } else {
                        false
                    };
                    if !ok && feat_len > 0 {
                        let len = feat_len.max(pkt.len());
                        let mut buf = vec![0u8; len];
                        let n = pkt.len().min(len);
                        buf[..n].copy_from_slice(&pkt[..n]);
                        unsafe {
                            let _ = HidD_SetFeature(h, buf.as_ptr().cast(), buf.len() as u32);
                        }
                    }
                }
            }
        }

        pub fn set_live_colors(&mut self, kb: Option<[u8; 3]>, rear: Option<[u8; 3]>) {
            let _g = HID_LOCK.lock();
            if let Some(rgb) = kb {
                Self::write_volatile(&self.kb_handles, rgb);
            }
            if let Some(rgb) = rear {
                Self::write_volatile(&self.rear_handles, rgb);
            }
        }
    }

    impl Drop for LiveAuraSession {
        fn drop(&mut self) {
            for (h, _, _) in self.kb_handles.drain(..).chain(self.rear_handles.drain(..)) {
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use win::{
    apply_aura_power, apply_keyboard_aura, apply_rear_window_aura, detect_counts, init_hid,
    set_keyboard_brightness, spawn_input_listener, LiveAuraSession,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aura_message_wire_format() {
        let msg = build_aura_message(
            AuraMode::Static,
            [0xFF, 0x20, 0x10],
            [0x00, 0x80, 0xFF],
            AuraSpeed::Normal,
        );
        assert_eq!(msg.len(), 17);
        assert_eq!(msg[0], 0x5D);
        assert_eq!(msg[1], 0xB3);
        assert_eq!(msg[3], 0x00);
        assert_eq!(&msg[4..7], &[0xFF, 0x20, 0x10]);
        assert_eq!(msg[7], 0xEB);
    }

    #[test]
    fn aura_breathe_and_off_flags() {
        let breathe = build_aura_message(
            AuraMode::Breathe,
            [0x10, 0x20, 0x30],
            [0x40, 0x50, 0x60],
            AuraSpeed::Slow,
        );
        assert_eq!(breathe[7], 0xE1);
        assert_eq!(breathe[9], 0x01);

        let off = build_aura_message(AuraMode::Static, [0, 0, 0], [0, 0, 0], AuraSpeed::Fast);
        assert_eq!(off[7], 0xF5);
        assert_eq!(off[9], 0xFF);
    }

    #[test]
    fn hotkey_report_decoder() {
        assert_eq!(decode_asus_hotkey(&[0x5A, 95]), Some(HidEvent::Z13SideButton));
        assert_eq!(decode_asus_hotkey(&[0x5A, 174]), Some(HidEvent::CyclePerformance));
        assert_eq!(decode_asus_hotkey(&[0x5A, 153]), Some(HidEvent::CyclePerformance));
        assert_eq!(decode_asus_hotkey(&[0x5A, 93]), Some(HidEvent::CyclePerformance));
        assert_eq!(decode_asus_hotkey(&[0x5A, 199]), Some(HidEvent::CycleBacklight));
        assert_eq!(decode_asus_hotkey(&[0x5A, 197]), Some(HidEvent::BacklightDown));
        assert_eq!(decode_asus_hotkey(&[0x5A, 196]), Some(HidEvent::BacklightUp));
        assert_eq!(decode_asus_hotkey(&[0x5A, 179]), Some(HidEvent::CycleAuraMode));
        assert_eq!(decode_asus_hotkey(&[0x5A, 178]), Some(HidEvent::CycleAuraMode));
        assert_eq!(decode_asus_hotkey(&[0x5A, 158]), Some(HidEvent::ToggleFnLock));
        assert_eq!(decode_asus_hotkey(&[0x5A, 189]), Some(HidEvent::TabletModeChanged));
        assert_eq!(decode_asus_hotkey(&[0x5A, 236]), None);
        assert_eq!(decode_asus_hotkey(&[0x5A, 0]), None);
        assert_eq!(decode_asus_hotkey(&[0x5D, 95]), None);
        assert_eq!(decode_asus_hotkey(&[0x5A]), None);
    }
}
