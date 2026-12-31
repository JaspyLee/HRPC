//! Unprivileged Apple Silicon & macOS sensor readers (`sysctl`, Mach, `IOKit`, `IOReport`).
//!
//! Never calls `sudo` or `powermetrics`, never triggers TCC prompts, and releases every
//! CoreFoundation reference returned by `Copy*`/`Create*` APIs so 24/7 RSS stays flat.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalSensorKind {
    CpuDie,
    GpuDie,
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct MacSystemInfo {
    pub manufacturer: String,
    pub model: String,
    pub os_version: String,
    pub build_version: String,
    pub cpu_name: String,
    pub total_cores: u32,
    pub p_cores: u32,
    pub e_cores: u32,
    pub total_ram_mb: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MacCpuSnapshot {
    pub temp_c: Option<f32>,
    pub util_pct: Option<f32>,
    pub package_w: Option<f32>,
    pub load_1m: Option<f64>,
    pub load_5m: Option<f64>,
    pub load_15m: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct MacGpuSnapshot {
    pub name: String,
    pub core_count: Option<u32>,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
    pub util_pct: Option<u32>,
    pub renderer_util_pct: Option<u32>,
    pub tiler_util_pct: Option<u32>,
    pub mem_used_mb: Option<u64>,
    pub mem_alloc_mb: Option<u64>,
    pub mem_total_mb: Option<u64>,
    pub unified_memory: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MacMemorySnapshot {
    pub total_mb: u64,
    pub used_mb: u64,
    pub active_mb: u64,
    pub wired_mb: u64,
    pub compressed_mb: u64,
    pub free_mb: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MacThermalSnapshot {
    pub pressure_level: Option<u64>,
    pub pressure_label: String,
    pub sensor_count: usize,
    pub ane_power_w: Option<f32>,
    pub dram_power_w: Option<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct MacTelemetrySnapshot {
    pub cpu: MacCpuSnapshot,
    pub gpu: Option<MacGpuSnapshot>,
    pub memory: MacMemorySnapshot,
    pub thermal: MacThermalSnapshot,
}

pub fn compute_cpu_util_pct(prev: [u32; 4], cur: [u32; 4]) -> Option<f32> {
    let user = cur[0].wrapping_sub(prev[0]) as u64;
    let sys = cur[1].wrapping_sub(prev[1]) as u64;
    let idle = cur[2].wrapping_sub(prev[2]) as u64;
    let nice = cur[3].wrapping_sub(prev[3]) as u64;
    let total = user + sys + idle + nice;
    if total == 0 {
        return None;
    }
    let busy = user + sys + nice;
    Some(((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

pub fn thermal_pressure_label(level: u64) -> &'static str {
    match level {
        0 => "Nominal",
        1 => "Moderate",
        2 => "Heavy",
        3 => "Critical",
        _ => "Unknown",
    }
}

pub fn classify_thermal_sensor(name: &str) -> ThermalSensorKind {
    let low = name.trim().to_ascii_lowercase();
    if low.is_empty() {
        return ThermalSensorKind::Other;
    }
    if low.starts_with("pmu2 tdie") || low.starts_with("tg") || low.contains("gpu") {
        ThermalSensorKind::GpuDie
    } else if low.starts_with("pmu tdie")
        || low.starts_with("eacc")
        || low.starts_with("pacc")
        || low.starts_with("soc mtr")
        || low.contains("cpu")
    {
        ThermalSensorKind::CpuDie
    } else {
        ThermalSensorKind::Other
    }
}

pub fn energy_delta_to_watts(delta: i64, unit_label: &str, dt_secs: f64) -> Option<f32> {
    if delta <= 0 || !dt_secs.is_finite() || dt_secs < 0.05 {
        return None;
    }
    let joules = match unit_label.trim() {
        "nJ" => delta as f64 * 1e-9,
        "uJ" => delta as f64 * 1e-6,
        "mJ" => delta as f64 * 1e-3,
        "J" => delta as f64,
        _ => return None,
    };
    let watts = joules / dt_secs;
    if watts.is_finite() && (0.0..=500.0).contains(&watts) {
        Some(watts as f32)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
mod darwin {
    use super::*;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::time::Instant;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    const K_CF_NUMBER_FLOAT64_TYPE: isize = 13;
    const HOST_CPU_LOAD_INFO: u32 = 3;
    const HOST_VM_INFO64: u32 = 4;
    const HOST_VM_INFO64_REV1_COUNT: u32 = 38;
    const RTLD_LAZY: i32 = 0x1;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct HostCpuLoadInfo {
        cpu_ticks: [u32; 4],
    }

    // Matches the first 152 bytes (38 natural_t words, rev1) of Darwin `struct vm_statistics64`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct VmStatistics64Rev1 {
        free_count: u32,
        active_count: u32,
        inactive_count: u32,
        wire_count: u32,
        zero_fill_count: u64,
        reactivations: u64,
        pageins: u64,
        pageouts: u64,
        faults: u64,
        cow_faults: u64,
        lookups: u64,
        hits: u64,
        purges: u64,
        purgeable_count: u32,
        speculative_count: u32,
        decompressions: u64,
        compressions: u64,
        swapins: u64,
        swapouts: u64,
        compressor_page_count: u32,
        throttled_count: u32,
        external_page_count: u32,
        internal_page_count: u32,
        total_uncompressed_pages_in_compressor: u64,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFNumberCreate(
            alloc: *const c_void,
            the_type: isize,
            value_ptr: *const c_void,
        ) -> *const c_void;
        fn CFNumberGetValue(
            number: *const c_void,
            the_type: isize,
            value_ptr: *mut c_void,
        ) -> u8;
        fn CFDictionaryCreate(
            alloc: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFDictionaryGetValue(the_dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFArrayGetCount(the_array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(the_array: *const c_void, idx: isize) -> *const c_void;
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(
            main_port: u32,
            matching: *mut c_void,
            existing: *mut u32,
        ) -> i32;
        fn IOIteratorNext(iterator: u32) -> u32;
        fn IOObjectRelease(object: u32) -> i32;
        fn IORegistryEntryCreateCFProperties(
            entry: u32,
            properties: *mut *mut c_void,
            allocator: *const c_void,
            options: u32,
        ) -> i32;
    }

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *const c_void,
            newlen: usize,
        ) -> i32;
        fn mach_host_self() -> u32;
        fn host_statistics(
            host_priv: u32,
            flavor: u32,
            host_info_out: *mut c_void,
            host_info_out_cnt: *mut u32,
        ) -> i32;
        fn host_statistics64(
            host_priv: u32,
            flavor: u32,
            host_info_out: *mut c_void,
            host_info_out_cnt: *mut u32,
        ) -> i32;
        fn getloadavg(loadavg: *mut f64, nelem: i32) -> i32;
        fn notify_register_check(name: *const c_char, out_token: *mut i32) -> u32;
        fn notify_get_state(token: i32, state64: *mut u64) -> u32;
        fn notify_cancel(token: i32) -> u32;
        fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    fn sysctl_string(name: &str) -> Option<String> {
        let cname = CString::new(name).ok()?;
        let mut len = 0usize;
        if unsafe { sysctlbyname(cname.as_ptr(), std::ptr::null_mut(), &mut len, std::ptr::null(), 0) } != 0
            || len == 0
            || len > 4096
        {
            return None;
        }
        let mut buf = vec![0u8; len];
        if unsafe { sysctlbyname(cname.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null(), 0) } != 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let s = std::str::from_utf8(&buf[..end]).ok()?.trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    fn sysctl_u64(name: &str) -> Option<u64> {
        let cname = CString::new(name).ok()?;
        let mut val = 0u64;
        let mut len = std::mem::size_of::<u64>();
        let rc = unsafe {
            sysctlbyname(
                cname.as_ptr(),
                (&mut val as *mut u64).cast(),
                &mut len,
                std::ptr::null(),
                0,
            )
        };
        if rc == 0 && len == 8 {
            return Some(val);
        }
        let mut val32 = 0u32;
        let mut len32 = std::mem::size_of::<u32>();
        let rc32 = unsafe {
            sysctlbyname(
                cname.as_ptr(),
                (&mut val32 as *mut u32).cast(),
                &mut len32,
                std::ptr::null(),
                0,
            )
        };
        if rc32 == 0 && len32 == 4 {
            Some(val32 as u64)
        } else {
            None
        }
    }

    fn cf_str(s: &CStr) -> *const c_void {
        unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), K_CF_STRING_ENCODING_UTF8) }
    }

    fn cf_to_string(cf: *const c_void) -> Option<String> {
        if cf.is_null() || unsafe { CFGetTypeID(cf) != CFStringGetTypeID() } {
            return None;
        }
        let mut buf = [0u8; 256];
        let ok = unsafe {
            CFStringGetCString(
                cf,
                buf.as_mut_ptr().cast(),
                buf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        if ok == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        std::str::from_utf8(&buf[..end]).ok().map(|s| s.trim().to_string())
    }

    fn cf_to_i64(cf: *const c_void) -> Option<i64> {
        if cf.is_null() || unsafe { CFGetTypeID(cf) != CFNumberGetTypeID() } {
            return None;
        }
        let mut v = 0i64;
        if unsafe { CFNumberGetValue(cf, K_CF_NUMBER_SINT64_TYPE, (&mut v as *mut i64).cast()) } != 0 {
            Some(v)
        } else {
            None
        }
    }

    fn cf_to_f64(cf: *const c_void) -> Option<f64> {
        if cf.is_null() || unsafe { CFGetTypeID(cf) != CFNumberGetTypeID() } {
            return None;
        }
        let mut v = 0f64;
        if unsafe { CFNumberGetValue(cf, K_CF_NUMBER_FLOAT64_TYPE, (&mut v as *mut f64).cast()) } != 0
            && v.is_finite()
        {
            Some(v)
        } else {
            None
        }
    }

    fn dict_get_str(dict: *const c_void, key: &CStr) -> Option<String> {
        let k = cf_str(key);
        if k.is_null() {
            return None;
        }
        let v = unsafe { CFDictionaryGetValue(dict, k) };
        let res = cf_to_string(v);
        unsafe { CFRelease(k) };
        res
    }

    fn dict_get_i64(dict: *const c_void, key: &CStr) -> Option<i64> {
        let k = cf_str(key);
        if k.is_null() {
            return None;
        }
        let v = unsafe { CFDictionaryGetValue(dict, k) };
        let res = cf_to_i64(v);
        unsafe { CFRelease(k) };
        res
    }

    pub fn detect_system_info() -> MacSystemInfo {
        let cpu_name = sysctl_string("machdep.cpu.brand_string")
            .unwrap_or_else(|| hrpc_hal::arch_name().to_string());
        let model = sysctl_string("hw.model").unwrap_or_else(|| "Mac".to_string());
        let os_version = sysctl_string("kern.osproductversion").unwrap_or_default();
        let build_version = sysctl_string("kern.osversion").unwrap_or_default();
        let total_cores = sysctl_u64("hw.ncpu").unwrap_or(0) as u32;
        let p_cores = sysctl_u64("hw.perflevel0.physicalcpu").unwrap_or(0) as u32;
        let e_cores = sysctl_u64("hw.perflevel1.physicalcpu").unwrap_or(0) as u32;
        let total_ram_mb = sysctl_u64("hw.memsize").unwrap_or(0) / (1024 * 1024);
        MacSystemInfo {
            manufacturer: "Apple".to_string(),
            model,
            os_version,
            build_version,
            cpu_name,
            total_cores,
            p_cores,
            e_cores,
            total_ram_mb,
        }
    }

    pub fn read_memory(total_ram_bytes: u64, page_size: u64) -> MacMemorySnapshot {
        let mut vm = VmStatistics64Rev1::default();
        let mut count = HOST_VM_INFO64_REV1_COUNT;
        let rc = unsafe {
            host_statistics64(
                mach_host_self(),
                HOST_VM_INFO64,
                (&mut vm as *mut VmStatistics64Rev1).cast(),
                &mut count,
            )
        };
        if rc != 0 {
            return MacMemorySnapshot {
                total_mb: total_ram_bytes / (1024 * 1024),
                ..Default::default()
            };
        }
        let ps = page_size.max(4096);
        let app_pages = vm.internal_page_count.saturating_sub(vm.purgeable_count) as u64;
        let wired_pages = vm.wire_count as u64;
        let comp_pages = vm.compressor_page_count as u64;
        let used_bytes = (app_pages + wired_pages + comp_pages).saturating_mul(ps);
        let mib = 1024 * 1024;
        MacMemorySnapshot {
            total_mb: total_ram_bytes / mib,
            used_mb: (used_bytes / mib).min(total_ram_bytes / mib),
            active_mb: (vm.active_count as u64).saturating_mul(ps) / mib,
            wired_mb: wired_pages.saturating_mul(ps) / mib,
            compressed_mb: comp_pages.saturating_mul(ps) / mib,
            free_mb: (vm.free_count as u64).saturating_mul(ps) / mib,
        }
    }

    pub fn read_cpu_ticks() -> Option<[u32; 4]> {
        let mut info = HostCpuLoadInfo::default();
        let mut count = (std::mem::size_of::<HostCpuLoadInfo>() / std::mem::size_of::<u32>()) as u32;
        let rc = unsafe {
            host_statistics(
                mach_host_self(),
                HOST_CPU_LOAD_INFO,
                (&mut info as *mut HostCpuLoadInfo).cast(),
                &mut count,
            )
        };
        if rc == 0 { Some(info.cpu_ticks) } else { None }
    }

    pub fn read_loadavg() -> (Option<f64>, Option<f64>, Option<f64>) {
        let mut avg = [0f64; 3];
        let n = unsafe { getloadavg(avg.as_mut_ptr(), 3) };
        if n >= 3 {
            (
                Some((avg[0] * 100.0).round() / 100.0),
                Some((avg[1] * 100.0).round() / 100.0),
                Some((avg[2] * 100.0).round() / 100.0),
            )
        } else {
            (None, None, None)
        }
    }

    pub fn read_agx_gpu(total_ram_mb: u64) -> Option<MacGpuSnapshot> {
        let matching = unsafe { IOServiceMatching(c"IOAccelerator".as_ptr()) };
        if matching.is_null() {
            return None;
        }
        let mut iter = 0u32;
        if unsafe { IOServiceGetMatchingServices(0, matching, &mut iter) } != 0 || iter == 0 {
            return None;
        }

        let mut out: Option<MacGpuSnapshot> = None;
        loop {
            let service = unsafe { IOIteratorNext(iter) };
            if service == 0 {
                break;
            }
            let mut props: *mut c_void = std::ptr::null_mut();
            if unsafe { IORegistryEntryCreateCFProperties(service, &mut props, std::ptr::null(), 0) } == 0
                && !props.is_null()
            {
                let model = dict_get_str(props, c"model");
                let core_count = dict_get_i64(props, c"gpu-core-count")
                    .and_then(|c| u32::try_from(c).ok());
                let k_perf = cf_str(c"PerformanceStatistics");
                let perf = if !k_perf.is_null() {
                    let p = unsafe { CFDictionaryGetValue(props, k_perf) };
                    unsafe { CFRelease(k_perf) };
                    p
                } else {
                    std::ptr::null()
                };

                let mut snap = MacGpuSnapshot {
                    name: model.unwrap_or_else(|| "Apple GPU".to_string()),
                    core_count,
                    mem_total_mb: Some(total_ram_mb),
                    unified_memory: true,
                    ..Default::default()
                };
                if !perf.is_null() && unsafe { CFGetTypeID(perf) == CFDictionaryGetTypeID() } {
                    snap.util_pct = dict_get_i64(perf, c"Device Utilization %")
                        .and_then(|v| u32::try_from(v.clamp(0, 100)).ok());
                    snap.renderer_util_pct = dict_get_i64(perf, c"Renderer Utilization %")
                        .and_then(|v| u32::try_from(v.clamp(0, 100)).ok());
                    snap.tiler_util_pct = dict_get_i64(perf, c"Tiler Utilization %")
                        .and_then(|v| u32::try_from(v.clamp(0, 100)).ok());
                    snap.mem_used_mb = dict_get_i64(perf, c"In use system memory")
                        .filter(|&v| v >= 0)
                        .map(|v| (v as u64) / (1024 * 1024));
                    snap.mem_alloc_mb = dict_get_i64(perf, c"Alloc system memory")
                        .filter(|&v| v >= 0)
                        .map(|v| (v as u64) / (1024 * 1024));
                }
                unsafe { CFRelease(props) };
                out = Some(snap);
                unsafe { IOObjectRelease(service) };
                break;
            }
            unsafe { IOObjectRelease(service) };
        }
        unsafe { IOObjectRelease(iter) };
        out
    }

    struct ThermalHidApi {
        client: *mut c_void,
        copy_services: unsafe extern "C" fn(*mut c_void) -> *const c_void,
        copy_property: unsafe extern "C" fn(*const c_void, *const c_void) -> *const c_void,
        copy_event: unsafe extern "C" fn(*const c_void, i64, i32, i64) -> *const c_void,
        get_float: unsafe extern "C" fn(*const c_void, u32) -> f64,
    }

    unsafe impl Send for ThermalHidApi {}

    impl ThermalHidApi {
        fn init() -> Option<Self> {
            let lib = unsafe {
                dlopen(
                    c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(),
                    RTLD_LAZY,
                )
            };
            if lib.is_null() {
                return None;
            }
            let sym_create = unsafe { dlsym(lib, c"IOHIDEventSystemClientCreate".as_ptr()) };
            let sym_match = unsafe { dlsym(lib, c"IOHIDEventSystemClientSetMatching".as_ptr()) };
            let sym_srvs = unsafe { dlsym(lib, c"IOHIDEventSystemClientCopyServices".as_ptr()) };
            let sym_prop = unsafe { dlsym(lib, c"IOHIDServiceClientCopyProperty".as_ptr()) };
            let sym_evt = unsafe { dlsym(lib, c"IOHIDServiceClientCopyEvent".as_ptr()) };
            let sym_flt = unsafe { dlsym(lib, c"IOHIDEventGetFloatValue".as_ptr()) };
            if [sym_create, sym_match, sym_srvs, sym_prop, sym_evt, sym_flt]
                .iter()
                .any(|p| p.is_null())
            {
                return None;
            }

            let create: unsafe extern "C" fn(*const c_void) -> *mut c_void =
                unsafe { std::mem::transmute(sym_create) };
            let set_matching: unsafe extern "C" fn(*mut c_void, *const c_void) =
                unsafe { std::mem::transmute(sym_match) };
            let client = unsafe { create(std::ptr::null()) };
            if client.is_null() {
                return None;
            }

            let k1 = cf_str(c"PrimaryUsagePage");
            let k2 = cf_str(c"PrimaryUsage");
            let v1_raw: i32 = 0xFF00;
            let v2_raw: i32 = 5;
            let v1 = unsafe {
                CFNumberCreate(std::ptr::null(), K_CF_NUMBER_SINT32_TYPE, (&v1_raw as *const i32).cast())
            };
            let v2 = unsafe {
                CFNumberCreate(std::ptr::null(), K_CF_NUMBER_SINT32_TYPE, (&v2_raw as *const i32).cast())
            };
            let keys = [k1, k2];
            let vals = [v1, v2];
            let matching = unsafe {
                CFDictionaryCreate(
                    std::ptr::null(),
                    keys.as_ptr(),
                    vals.as_ptr(),
                    2,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                )
            };
            if !matching.is_null() {
                unsafe {
                    set_matching(client, matching);
                    CFRelease(matching);
                }
            }
            unsafe {
                if !k1.is_null() { CFRelease(k1); }
                if !k2.is_null() { CFRelease(k2); }
                if !v1.is_null() { CFRelease(v1); }
                if !v2.is_null() { CFRelease(v2); }
            }

            Some(Self {
                client,
                copy_services: unsafe { std::mem::transmute(sym_srvs) },
                copy_property: unsafe { std::mem::transmute(sym_prop) },
                copy_event: unsafe { std::mem::transmute(sym_evt) },
                get_float: unsafe { std::mem::transmute(sym_flt) },
            })
        }

        fn read_temps(&self) -> (Option<f32>, Option<f32>, usize) {
            let srvs = unsafe { (self.copy_services)(self.client) };
            if srvs.is_null() {
                return (None, None, 0);
            }
            let k_prod = cf_str(c"Product");
            let count = unsafe { CFArrayGetCount(srvs) };
            let mut cpu_sum = 0.0f64;
            let mut cpu_cnt = 0usize;
            let mut gpu_sum = 0.0f64;
            let mut gpu_cnt = 0usize;
            let mut total_valid = 0usize;

            for i in 0..count {
                let s = unsafe { CFArrayGetValueAtIndex(srvs, i) };
                if s.is_null() {
                    continue;
                }
                let ev = unsafe { (self.copy_event)(s, 15, 0, 0) };
                if ev.is_null() {
                    continue;
                }
                let temp = unsafe { (self.get_float)(ev, 15 << 16) };
                unsafe { CFRelease(ev) };
                if !temp.is_finite() || !(5.0..=125.0).contains(&temp) {
                    continue;
                }
                total_valid += 1;

                let name = if !k_prod.is_null() {
                    let prop = unsafe { (self.copy_property)(s, k_prod) };
                    let parsed = cf_to_string(prop);
                    if !prop.is_null() {
                        unsafe { CFRelease(prop) };
                    }
                    parsed.unwrap_or_default()
                } else {
                    String::new()
                };

                match classify_thermal_sensor(&name) {
                    ThermalSensorKind::CpuDie => {
                        cpu_sum += temp;
                        cpu_cnt += 1;
                    }
                    ThermalSensorKind::GpuDie => {
                        gpu_sum += temp;
                        gpu_cnt += 1;
                    }
                    ThermalSensorKind::Other => {}
                }
            }

            if !k_prod.is_null() {
                unsafe { CFRelease(k_prod) };
            }
            unsafe { CFRelease(srvs) };

            let cpu_t = if cpu_cnt > 0 {
                Some(((cpu_sum / cpu_cnt as f64) * 10.0).round() as f32 / 10.0)
            } else {
                None
            };
            let gpu_t = if gpu_cnt > 0 {
                Some(((gpu_sum / gpu_cnt as f64) * 10.0).round() as f32 / 10.0)
            } else {
                None
            };
            (cpu_t, gpu_t, total_valid)
        }
    }

    impl Drop for ThermalHidApi {
        fn drop(&mut self) {
            if !self.client.is_null() {
                unsafe { CFRelease(self.client) };
                self.client = std::ptr::null_mut();
            }
        }
    }

    struct EnergyReportApi {
        sub: *const c_void,
        subbed_channels: *const c_void,
        create_samples:
            unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> *const c_void,
        create_delta:
            unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> *const c_void,
        channel_name: unsafe extern "C" fn(*const c_void) -> *const c_void,
        unit_label: unsafe extern "C" fn(*const c_void) -> *const c_void,
        simple_int: unsafe extern "C" fn(*const c_void, i32) -> i64,
        prev_sample: Option<(*const c_void, Instant)>,
    }

    unsafe impl Send for EnergyReportApi {}

    impl EnergyReportApi {
        fn init() -> Option<Self> {
            let lib = unsafe { dlopen(c"/usr/lib/libIOReport.dylib".as_ptr(), RTLD_LAZY) };
            if lib.is_null() {
                return None;
            }
            let sym_copy_grp = unsafe { dlsym(lib, c"IOReportCopyChannelsInGroup".as_ptr()) };
            let sym_sub = unsafe { dlsym(lib, c"IOReportCreateSubscription".as_ptr()) };
            let sym_samples = unsafe { dlsym(lib, c"IOReportCreateSamples".as_ptr()) };
            let sym_delta = unsafe { dlsym(lib, c"IOReportCreateSamplesDelta".as_ptr()) };
            let sym_name = unsafe { dlsym(lib, c"IOReportChannelGetChannelName".as_ptr()) };
            let sym_unit = unsafe { dlsym(lib, c"IOReportChannelGetUnitLabel".as_ptr()) };
            let sym_int = unsafe { dlsym(lib, c"IOReportSimpleGetIntegerValue".as_ptr()) };
            if [
                sym_copy_grp,
                sym_sub,
                sym_samples,
                sym_delta,
                sym_name,
                sym_unit,
                sym_int,
            ]
            .iter()
            .any(|p| p.is_null())
            {
                return None;
            }

            let copy_grp: unsafe extern "C" fn(
                *const c_void,
                *const c_void,
                u64,
                u64,
                u64,
            ) -> *const c_void = unsafe { std::mem::transmute(sym_copy_grp) };
            let create_sub: unsafe extern "C" fn(
                *const c_void,
                *const c_void,
                *mut *const c_void,
                u64,
                *const c_void,
            ) -> *const c_void = unsafe { std::mem::transmute(sym_sub) };

            let grp = cf_str(c"Energy Model");
            if grp.is_null() {
                return None;
            }
            let chans = unsafe { copy_grp(grp, std::ptr::null(), 0, 0, 0) };
            unsafe { CFRelease(grp) };
            if chans.is_null() {
                return None;
            }
            let mut subbed: *const c_void = std::ptr::null();
            let sub = unsafe { create_sub(std::ptr::null(), chans, &mut subbed, 0, std::ptr::null()) };
            unsafe { CFRelease(chans) };
            if sub.is_null() || subbed.is_null() {
                if !sub.is_null() {
                    unsafe { CFRelease(sub) };
                }
                if !subbed.is_null() {
                    unsafe { CFRelease(subbed) };
                }
                return None;
            }

            Some(Self {
                sub,
                subbed_channels: subbed,
                create_samples: unsafe { std::mem::transmute(sym_samples) },
                create_delta: unsafe { std::mem::transmute(sym_delta) },
                channel_name: unsafe { std::mem::transmute(sym_name) },
                unit_label: unsafe { std::mem::transmute(sym_unit) },
                simple_int: unsafe { std::mem::transmute(sym_int) },
                prev_sample: None,
            })
        }

        /// Returns `(cpu_w, gpu_w, ane_w, dram_w)`. Zeroed channels are returned as `None`.
        fn sample_watts(&mut self) -> (Option<f32>, Option<f32>, Option<f32>, Option<f32>) {
            let cur = unsafe { (self.create_samples)(self.sub, self.subbed_channels, std::ptr::null()) };
            if cur.is_null() {
                return (None, None, None, None);
            }
            let now = Instant::now();
            let Some((prev, prev_t)) = self.prev_sample.replace((cur, now)) else {
                return (None, None, None, None);
            };
            let dt = now.saturating_duration_since(prev_t).as_secs_f64();
            let delta = unsafe { (self.create_delta)(prev, cur, std::ptr::null()) };
            unsafe { CFRelease(prev) };
            if delta.is_null() {
                return (None, None, None, None);
            }

            let mut cpu_w = None;
            let mut gpu_w = None;
            let mut ane_w = None;
            let mut dram_w = None;
            let k_ch = cf_str(c"IOReportChannels");
            let arr = if !k_ch.is_null() {
                let a = unsafe { CFDictionaryGetValue(delta, k_ch) };
                unsafe { CFRelease(k_ch) };
                a
            } else {
                std::ptr::null()
            };

            if !arr.is_null() {
                let n = unsafe { CFArrayGetCount(arr) };
                for i in 0..n {
                    let item = unsafe { CFArrayGetValueAtIndex(arr, i) };
                    if item.is_null() {
                        continue;
                    }
                    let cname = cf_to_string(unsafe { (self.channel_name)(item) }).unwrap_or_default();
                    let uname = cf_to_string(unsafe { (self.unit_label)(item) }).unwrap_or_default();
                    let val = unsafe { (self.simple_int)(item, 0) };
                    if let Some(w) = energy_delta_to_watts(val, &uname, dt)
                        && w > 0.01
                    {
                        match cname.as_str() {
                            "CPU Energy" => cpu_w = Some(w),
                            "GPU Energy" => gpu_w = Some(w),
                            "ANE" => ane_w = Some(w),
                            "DRAM" => dram_w = Some(w),
                            _ => {}
                        }
                    }
                }
            }
            unsafe { CFRelease(delta) };
            (cpu_w, gpu_w, ane_w, dram_w)
        }
    }

    impl Drop for EnergyReportApi {
        fn drop(&mut self) {
            if let Some((prev, _)) = self.prev_sample.take() {
                unsafe { CFRelease(prev) };
            }
            if !self.subbed_channels.is_null() {
                unsafe { CFRelease(self.subbed_channels) };
                self.subbed_channels = std::ptr::null();
            }
            if !self.sub.is_null() {
                unsafe { CFRelease(self.sub) };
                self.sub = std::ptr::null();
            }
        }
    }

    pub struct MacSensorReader {
        total_ram_bytes: u64,
        total_ram_mb: u64,
        page_size: u64,
        prev_cpu_ticks: Option<[u32; 4]>,
        thermal_token: Option<i32>,
        hid: Option<ThermalHidApi>,
        energy: Option<EnergyReportApi>,
    }

    impl MacSensorReader {
        pub fn new(sys: &MacSystemInfo) -> Self {
            let total_ram_bytes = sysctl_u64("hw.memsize").unwrap_or(sys.total_ram_mb * 1024 * 1024);
            let page_size = sysctl_u64("hw.pagesize").unwrap_or(16384);
            let mut token = 0i32;
            let thermal_token = if unsafe {
                notify_register_check(c"com.apple.system.thermalpressurelevel".as_ptr(), &mut token)
            } == 0
            {
                Some(token)
            } else {
                None
            };
            Self {
                total_ram_bytes,
                total_ram_mb: total_ram_bytes / (1024 * 1024),
                page_size,
                prev_cpu_ticks: read_cpu_ticks(),
                thermal_token,
                hid: ThermalHidApi::init(),
                energy: EnergyReportApi::init(),
            }
        }

        pub fn read(&mut self) -> MacTelemetrySnapshot {
            let util_pct = read_cpu_ticks().and_then(|cur| {
                let prev = self.prev_cpu_ticks.replace(cur)?;
                compute_cpu_util_pct(prev, cur)
            });
            let (load_1m, load_5m, load_15m) = read_loadavg();
            let memory = read_memory(self.total_ram_bytes, self.page_size);
            let pressure_level = self.thermal_token.and_then(|tok| {
                let mut state = 0u64;
                if unsafe { notify_get_state(tok, &mut state) } == 0 {
                    Some(state)
                } else {
                    None
                }
            });
            let (cpu_temp, gpu_temp, sensor_count) = self
                .hid
                .as_ref()
                .map(|h| h.read_temps())
                .unwrap_or((None, None, 0));
            let (cpu_w, gpu_w, ane_w, dram_w) = self
                .energy
                .as_mut()
                .map(|e| e.sample_watts())
                .unwrap_or((None, None, None, None));

            let gpu = read_agx_gpu(self.total_ram_mb).map(|mut g| {
                g.temp_c = gpu_temp;
                g.power_w = gpu_w;
                g
            });

            MacTelemetrySnapshot {
                cpu: MacCpuSnapshot {
                    temp_c: cpu_temp,
                    util_pct,
                    package_w: cpu_w,
                    load_1m,
                    load_5m,
                    load_15m,
                },
                gpu,
                memory,
                thermal: MacThermalSnapshot {
                    pressure_level,
                    pressure_label: pressure_level
                        .map(thermal_pressure_label)
                        .unwrap_or("Unknown")
                        .to_string(),
                    sensor_count,
                    ane_power_w: ane_w,
                    dram_power_w: dram_w,
                },
            }
        }
    }

    impl Drop for MacSensorReader {
        fn drop(&mut self) {
            if let Some(tok) = self.thermal_token.take() {
                unsafe {
                    let _ = notify_cancel(tok);
                }
            }
        }
    }

    /// RAII guard holding an unprivileged `IOPMAssertion` to prevent idle system sleep.
    pub struct KeepAwakeAssertion(u32);

    impl KeepAwakeAssertion {
        pub fn acquire() -> Result<Self, String> {
            #[link(name = "IOKit", kind = "framework")]
            unsafe extern "C" {
                fn IOPMAssertionCreateWithName(
                    assertion_type: *const c_void,
                    assertion_level: u32,
                    assertion_name: *const c_void,
                    assertion_id: *mut u32,
                ) -> i32;
            }
            const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
            let ty = cf_str(c"PreventUserIdleSystemSleep");
            let name = cf_str(c"HRPC keep-awake request");
            let mut id = 0u32;
            let rc = unsafe { IOPMAssertionCreateWithName(ty, K_IOPM_ASSERTION_LEVEL_ON, name, &mut id) };
            unsafe {
                if !ty.is_null() { CFRelease(ty); }
                if !name.is_null() { CFRelease(name); }
            }
            if rc == 0 {
                Ok(Self(id))
            } else {
                Err(format!("IOPMAssertionCreateWithName failed: {rc}"))
            }
        }
    }

    impl Drop for KeepAwakeAssertion {
        fn drop(&mut self) {
            #[link(name = "IOKit", kind = "framework")]
            unsafe extern "C" {
                fn IOPMAssertionRelease(assertion_id: u32) -> i32;
            }
            unsafe {
                let _ = IOPMAssertionRelease(self.0);
            }
        }
    }

    // `std::mem::transmute` check: `cf_to_f64` may be useful for future sensors.
    #[allow(dead_code)]
    fn _keep_cf_to_f64() -> fn(*const c_void) -> Option<f64> {
        cf_to_f64
    }
}

#[cfg(target_os = "macos")]
pub use darwin::{detect_system_info, read_agx_gpu, KeepAwakeAssertion, MacSensorReader};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_util_delta_works_and_handles_wrap() {
        assert!((compute_cpu_util_pct([100, 50, 850, 0], [150, 100, 950, 0]).unwrap() - 50.0).abs() < 0.01);
        assert!(compute_cpu_util_pct([10, 10, 10, 0], [10, 10, 10, 0]).is_none());
    }

    #[test]
    fn thermal_classification_and_pressure_labels() {
        assert_eq!(thermal_pressure_label(0), "Nominal");
        assert_eq!(thermal_pressure_label(2), "Heavy");
        assert_eq!(thermal_pressure_label(9), "Unknown");
        assert_eq!(classify_thermal_sensor("PMU tdie5"), ThermalSensorKind::CpuDie);
        assert_eq!(classify_thermal_sensor("PMU2 tdie8"), ThermalSensorKind::GpuDie);
        assert_eq!(classify_thermal_sensor("Tg0a"), ThermalSensorKind::GpuDie);
        assert_eq!(classify_thermal_sensor("NAND CH0 temp"), ThermalSensorKind::Other);
    }

    #[test]
    fn energy_delta_unit_conversion() {
        let gpu_w = energy_delta_to_watts(150_000_000, "nJ", 0.25).unwrap();
        assert!((gpu_w - 0.6).abs() < 0.001);
        let cpu_w = energy_delta_to_watts(5_000, "mJ", 1.0).unwrap();
        assert!((cpu_w - 5.0).abs() < 0.001);
        assert!(energy_delta_to_watts(0, "nJ", 1.0).is_none());
        assert!(energy_delta_to_watts(100, "kWh", 1.0).is_none());
    }
}
