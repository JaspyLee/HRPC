//! Hot-pluggable X3D desktop hardware modules for HRPC.
//!
//! Wraps the proven zero-GUI Win32/WMI/NVML/SMU/HID/WinUSB/WASAPI drivers from `g-helper-X3D`
//! into 7 independently hot-pluggable, dual-slot-safe `HrpcModule` implementations:
//! `telemetry`, `tuning`, `surfaces`, `peripherals`, `ds_bt_mic`, `av`, and `ops`.

pub use hrpc_mod_power::engine as wall_power;

use hrpc_core::{HrpcConfig, ModuleManager};
use hrpc_mod_power::PowerModule;
use hrpc_proto::HardwareSummary;
use std::sync::Arc;

#[cfg(target_os = "linux")]
pub mod linux_desktop;
#[cfg(target_os = "windows")]
pub mod config;
#[cfg(target_os = "windows")]
pub mod ds_bt_mic;
#[cfg(target_os = "windows")]
pub mod gta_hud;
#[cfg(target_os = "windows")]
pub mod hardware;
#[cfg(target_os = "windows")]
pub mod logger;
#[cfg(target_os = "windows")]
pub mod surface_hooks;

#[cfg(target_os = "linux")]
pub fn register_platform_modules(
    mgr: &ModuleManager,
    power: Arc<PowerModule>,
    cfg: &HrpcConfig,
) -> HardwareSummary {
    linux_desktop::register_linux_desktop_modules(mgr, power, cfg)
}

#[cfg(all(not(target_os = "windows"), not(target_os = "linux")))]
pub fn register_platform_modules(
    _mgr: &ModuleManager,
    _power: Arc<PowerModule>,
    _cfg: &HrpcConfig,
) -> HardwareSummary {
    HardwareSummary {
        cpu: hrpc_hal::arch_name().to_string(),
        board: format!("{} host", hrpc_hal::os_name()),
        bios: String::new(),
        gpus: Vec::new(),
        is_admin: hrpc_hal::is_elevated(),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn register_x3d_modules(mgr: &ModuleManager, power: Arc<PowerModule>) -> HardwareSummary {
    register_platform_modules(mgr, power, &HrpcConfig::default())
}

#[cfg(target_os = "windows")]
pub fn register_x3d_modules(mgr: &ModuleManager, power: Arc<PowerModule>) -> HardwareSummary {
    register_platform_modules(mgr, power, &HrpcConfig::default())
}

#[cfg(target_os = "windows")]
pub fn register_platform_modules(
    mgr: &ModuleManager,
    power: Arc<PowerModule>,
    hrpc_cfg: &HrpcConfig,
) -> HardwareSummary {
    use config::{AppConfig, AuraMode, CalibrationPattern, MatrixMode, PerformanceMode};
    use ds_bt_mic::DsBtMicManager;
    use hardware::aura::{AuraControl, RyuoAuraSyncState, AURA_DIRECT_LEDS_PER_CH};
    use hardware::controllers::{self, ControllerRoster};
    use hardware::display::{self, DisplayInfo};
    use hardware::gpu::GpuControl;
    use hardware::haptics;
    use hardware::matrix::{
        apply_hardware_color_calib, grid_to_leds, physical_led_norm, rotate_to_upright,
        MatrixControl, MatrixRenderer, LED_MAP, MATRIX_COLS, MATRIX_ROWS,
    };
    use hardware::mobo::{MoboControl, MoboFan};
    use hardware::power as os_power;
    use hardware::ryzen::RyzenControl;
    use hardware::sensors::{self, SensorSnapshot, SystemInfo};
    use hardware::services::{self, ServiceInfo};
    use hardware::tv_wake::TvWakeTrigger;
    use hardware::updates::{self, UpdatesSnapshot};
    use surface_hooks::{
        decode_base64, HookBlend, SurfaceAnimationOverlay, SurfaceHookRegistry, SurfaceRasterFrame,
    };
    use hrpc_core::surface_sync::SurfaceSyncBroadcaster;
    use hrpc_core::HrpcModule;
    use hrpc_mod_power::PowerModuleConfig;
    use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole, SURFACE_SYNC_PORT};
    use parking_lot::Mutex;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    struct X3dHub {
        sys_info: SystemInfo,
        is_admin: bool,
        cfg: Arc<Mutex<AppConfig>>,
        ryzen: Arc<RyzenControl>,
        mobo: Arc<MoboControl>,
        gpu: Arc<GpuControl>,
        sensors: Arc<Mutex<SensorSnapshot>>,
        display: Arc<Mutex<Option<DisplayInfo>>>,
        roster: Arc<Mutex<ControllerRoster>>,
        services_cache: Arc<Mutex<Vec<ServiceInfo>>>,
        updates_cache: Arc<Mutex<UpdatesSnapshot>>,
        updates_loading: Arc<AtomicBool>,
        tv_status: Arc<Mutex<String>>,
        power_mod: Arc<PowerModule>,
    }

    impl X3dHub {
        fn new(power_mod: Arc<PowerModule>, hrpc_cfg: &HrpcConfig) -> Arc<Self> {
            let sys_info = SystemInfo::detect();
            let is_admin = services::is_elevated();
            let cfg = AppConfig::load();

            // Sync PowerModule config from migrated X3D config only when hrpc.toml doesn't specify [modules.power].
            if hrpc_cfg.module_table("power").is_none() {
                let mapped_preset = match cfg.wall_power.preset {
                    config::WallPowerPreset::Desktop9800x3d => {
                        if sys_info.is_amd_cpu && sys_info.is_asus_board {
                            hrpc_mod_power::PlatformPreset::Desktop9800x3d
                        } else {
                            hrpc_mod_power::PlatformPreset::GenericDesktop
                        }
                    }
                    config::WallPowerPreset::RogAllyX => hrpc_mod_power::PlatformPreset::RogAllyX,
                    config::WallPowerPreset::RogFlowZ13 => hrpc_mod_power::PlatformPreset::RogFlowZ13,
                    config::WallPowerPreset::GenericDesktop => hrpc_mod_power::PlatformPreset::GenericDesktop,
                };
                power_mod.apply_config(PowerModuleConfig {
                    preset: mapped_preset,
                    supply: cfg.wall_power.supply,
                    wall_path: cfg.wall_power.wall_path,
                    psu_rated_w: cfg.wall_power.psu_rated_w as f32,
                    peripherals_w: cfg.wall_power.peripherals_w as f32,
                    kwh_cost_cents: cfg.wall_power.kwh_cost_cents as f32,
                    allow_fuzzy_inference: true,
                });
            }

            let is_amd = sys_info.is_amd_cpu;
            let is_asus = sys_info.is_asus_board;
            // Initialize Platform.dll & COM/WMI off the main thread so COM MTA stays isolated.
            let (ryzen, mobo, gpu, snap) = std::thread::Builder::new()
                .name("hrpc-x3d-hw-init".into())
                .spawn(move || {
                    let ryzen = if is_amd {
                        Arc::new(RyzenControl::new())
                    } else {
                        Arc::new(RyzenControl::disabled_non_amd())
                    };
                    let mobo = if is_asus {
                        Arc::new(MoboControl::new())
                    } else {
                        Arc::new(MoboControl::disabled_non_asus())
                    };
                    let gpu = Arc::new(GpuControl::new());
                    let snap = sensors::read_sensors(&ryzen, &mobo, &gpu);
                    (ryzen, mobo, gpu, snap)
                })
                .expect("spawn hrpc-x3d-hw-init")
                .join()
                .expect("hrpc-x3d-hw-init panicked");

            let display = display::find_primary_display();
            let services_cache = if sys_info.is_asus_board {
                services::query_asus_services(true)
            } else {
                Vec::new()
            };

            Arc::new(Self {
                sys_info,
                is_admin,
                cfg: Arc::new(Mutex::new(cfg)),
                ryzen,
                mobo,
                gpu,
                sensors: Arc::new(Mutex::new(snap)),
                display: Arc::new(Mutex::new(display)),
                roster: Arc::new(Mutex::new(ControllerRoster::default())),
                services_cache: Arc::new(Mutex::new(services_cache)),
                updates_cache: Arc::new(Mutex::new(UpdatesSnapshot::default())),
                updates_loading: Arc::new(AtomicBool::new(false)),
                tv_status: Arc::new(Mutex::new("Idle".into())),
                power_mod,
            })
        }

        fn apply_mode(&self, mode: PerformanceMode) -> Value {
            let profile = {
                let mut c = self.cfg.lock();
                c.active_mode = mode;
                let _ = c.save();
                c.profile(mode).clone()
            };
            os_power::set_windows_power_mode(mode);
            os_power::set_cpu_boost(profile.cpu_boost);

            let mut notes = Vec::new();
            if profile.apply_power && self.sys_info.is_amd_cpu {
                notes.push(self.ryzen.set_pbo_limits(
                    profile.ppt_watts,
                    profile.tdc_amps,
                    profile.edc_amps,
                ));
                notes.push(
                    self.ryzen
                        .set_pbo_boost_and_scalar(profile.pbo_boost_mhz as u16, profile.pbo_scalar as u32),
                );
                notes.push(self.ryzen.set_temp_limit(profile.tjmax_c));
            }
            if profile.apply_co && self.sys_info.is_amd_cpu {
                if profile.co_per_core_enabled {
                    for (i, &val) in profile.co_per_core.iter().enumerate() {
                        notes.push(self.ryzen.set_co_per_core(i as u8, val));
                    }
                } else {
                    notes.push(self.ryzen.set_co_all(profile.co_all_core));
                }
            }
            if profile.apply_gpu && self.gpu.is_connected() {
                match self.gpu.set_power_limit_watts(profile.gpu_power_watts) {
                    Ok(w) => notes.push(format!("GPU power limit -> {w}W")),
                    Err(e) => notes.push(format!("GPU limit: {e}")),
                }
            }
            if profile.apply_fans && self.sys_info.is_asus_board && self.mobo.is_connected() {
                for (fan, curve) in [
                    (MoboFan::CpuFan, &profile.cpu_fan),
                    (MoboFan::ChassisFan, &profile.chassis_fan),
                    (MoboFan::AioPump, &profile.aio_pump),
                ] {
                    if let Err(e) = self.mobo.set_fan_curve(fan, curve) {
                        notes.push(format!("{} fan: {e}", fan.label()));
                    }
                }
            }

            json!({
                "mode": mode.key(),
                "label": mode.label(),
                "notes": notes,
            })
        }

        fn snapshot_json(&self) -> Value {
            let s = self.sensors.lock().clone();
            let active_mode = self.cfg.lock().active_mode;
            let gpu_json = s.gpu.as_ref().map(|g| {
                json!({
                    "name": g.name,
                    "temp_c": g.temp_c,
                    "power_w": g.power_w,
                    "power_limit_w": g.power_limit_w,
                    "min_power_w": g.min_power_w,
                    "max_power_w": g.max_power_w,
                    "clock_mhz": g.core_clock_mhz,
                    "mem_clock_mhz": g.mem_clock_mhz,
                    "util_pct": g.utilization_pct,
                    "vram_used_mb": g.vram_used_mb,
                    "vram_total_mb": g.vram_total_mb,
                    "fan_pct": g.fan_percent,
                })
            });
            json!({
                "active_mode": active_mode.key(),
                "cpu": {
                    "temp_c": s.cpu.temp_c,
                    "ppt_w": s.cpu.ppt_w,
                    "tdc_a": s.cpu.tdc_a,
                    "edc_a": s.cpu.edc_a,
                    "clock_mhz": s.cpu.fmax_mhz,
                    "vcore_v": s.cpu.vcore_v,
                },
                "gpu": gpu_json,
                "mobo": {
                    "cpu_fan_rpm": s.mobo.cpu_fan_rpm,
                    "chassis_fan_rpm": s.mobo.chassis_fan_rpm,
                    "aio_pump_rpm": s.mobo.aio_pump_rpm,
                    "vrm_fan_rpm": s.mobo.vrm_fan_rpm,
                },
            })
        }
    }

    // ------------------------------------------------------------------
    // 1. TelemetryModule
    // ------------------------------------------------------------------
    struct TelemetryModule {
        hub: Arc<X3dHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        stop: Mutex<Option<Arc<AtomicBool>>>,
        worker: Mutex<Option<JoinHandle<()>>>,
    }

    impl TelemetryModule {
        fn stop_worker(&self) {
            if let Some(s) = self.stop.lock().take() {
                s.store(true, Ordering::SeqCst);
            }
            if let Some(h) = self.worker.lock().take() {
                let _ = h.join();
            }
        }
    }

    impl HrpcModule for TelemetryModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "telemetry".into(),
                name: "Hardware Telemetry".into(),
                category: "Hardware / Sensors".into(),
                version: "0.1.0".into(),
                description: "Adaptive sensor polling for AMD Ryzen, NVIDIA NVML, and ASUS SuperIO fans (feeds Wall Power Estimator).".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            let mut caps = vec!["sensors".into(), "cpu_temp".into()];
            if self.hub.gpu.is_connected() {
                caps.push("gpu_nvml".into());
            }
            if self.hub.mobo.is_connected() {
                caps.push("mobo_fans".into());
            }
            caps
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            self.stop_worker();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            let handle = std::thread::Builder::new()
                .name("hrpc-telemetry".into())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Relaxed) {
                        let snap = sensors::read_sensors(&hub.ryzen, &hub.mobo, &hub.gpu);
                        let fan_rpms: Vec<u32> = [
                            snap.mobo.cpu_fan_rpm,
                            snap.mobo.chassis_fan_rpm,
                            snap.mobo.aio_pump_rpm,
                            snap.mobo.vrm_fan_rpm,
                        ]
                        .into_iter()
                        .flatten()
                        .collect();
                        let configured_tdp_w = {
                            let c = hub.cfg.lock();
                            c.profile(c.active_mode).ppt_watts as f32
                        };
                        let _ = hub.power_mod.ingest(wall_power::PowerTelemetryInput {
                            apu_package_w: snap.cpu.ppt_w,
                            dgpu_power_w: snap.gpu.as_ref().and_then(|g| g.power_w),
                            configured_tdp_w: Some(configured_tdp_w),
                            cpu_temp_c: snap.cpu.temp_c,
                            fan_rpms,
                            ..Default::default()
                        });
                        *hub.sensors.lock() = snap;
                        for _ in 0..15 {
                            if stop_bg.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                })
                .map_err(|e| format!("spawn telemetry: {e}"))?;
            *self.stop.lock() = Some(stop);
            *self.worker.lock() = Some(handle);
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            self.stop_worker();
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }
        fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
            match method {
                "telemetry.snapshot" => Ok(self.hub.snapshot_json()),
                "telemetry.sys_info" => Ok(json!({
                    "manufacturer": self.hub.sys_info.manufacturer,
                    "model": self.hub.sys_info.model,
                    "bios": self.hub.sys_info.bios_version,
                    "cpu": self.hub.sys_info.cpu_name,
                    "is_admin": self.hub.is_admin,
                })),
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 2. TuningModule
    // ------------------------------------------------------------------
    struct TuningModule {
        hub: Arc<X3dHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for TuningModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "tuning".into(),
                name: "Performance & Tuning".into(),
                category: "Hardware / Power".into(),
                version: "0.1.0".into(),
                description: "Silent / Balanced / Turbo profiles, AMD Ryzen SMU/PBO/CO, NVIDIA NVML power limits, and ASUS 8-pt fan curves.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            let mut caps = vec!["profiles".into()];
            if self.hub.sys_info.is_amd_cpu && self.hub.ryzen.backend_status().is_ready() {
                caps.push("amd_smu".into());
                caps.push("pbo_limits".into());
            }
            if self.hub.gpu.is_connected() {
                caps.push("gpu_power_limit".into());
            }
            if self.hub.mobo.is_connected() {
                caps.push("fan_curves".into());
            }
            caps
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "tuning.status" => {
                    let c = self.hub.cfg.lock();
                    let p = c.profile(c.active_mode);
                    let bs = if self.hub.sys_info.is_amd_cpu {
                        self.hub.ryzen.backend_status().label()
                    } else {
                        "Windows Power Overlay"
                    };
                    let (gpu_min, gpu_max) = self
                        .hub
                        .gpu
                        .info_summary()
                        .map(|(_, lo, hi)| (Some(lo), Some(hi)))
                        .unwrap_or((None, None));
                    Ok(json!({
                        "active_mode": c.active_mode.key(),
                        "active_label": c.active_mode.label(),
                        "profile": p,
                        "fan_curves": {
                            "cpu": p.cpu_fan,
                            "chassis": p.chassis_fan,
                            "aio": p.aio_pump,
                        },
                        "pbo_eco_presets": [65, 88, 120, 162],
                        "backend": bs,
                        "ryzen_backend": bs,
                        "mobo_wmi_connected": self.hub.mobo.is_connected(),
                        "gpu_connected": self.hub.gpu.is_connected(),
                        "gpu_min_power_w": gpu_min,
                        "gpu_max_power_w": gpu_max,
                        "is_admin": self.hub.is_admin,
                    }))
                }
                "tuning.set_mode" => {
                    let m = params
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("balanced");
                    let mode = match m.to_ascii_lowercase().as_str() {
                        "silent" => PerformanceMode::Silent,
                        "turbo" => PerformanceMode::Turbo,
                        "balanced" => PerformanceMode::Balanced,
                        _ => return Err(format!("unknown mode '{m}' (silent|balanced|turbo)")),
                    };
                    Ok(self.hub.apply_mode(mode))
                }
                "tuning.set_gpu_limit" => {
                    let watts = params
                        .get("watts")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'watts'".to_string())?
                        as u32;
                    let applied = self.hub.gpu.set_power_limit_watts(watts)?;
                    {
                        let mut c = self.hub.cfg.lock();
                        let mode = c.active_mode;
                        c.profile_mut(mode).gpu_power_watts = applied;
                        let _ = c.save();
                    }
                    Ok(json!({ "gpu_power_watts": applied }))
                }
                "tuning.set_co" => {
                    let steps = params
                        .get("all_core")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| "missing 'all_core'".to_string())?
                        .clamp(-50, 30) as i32;
                    let msg = self.hub.ryzen.set_co_all(steps);
                    {
                        let mut c = self.hub.cfg.lock();
                        let mode = c.active_mode;
                        c.profile_mut(mode).co_all_core = steps;
                        let _ = c.save();
                    }
                    Ok(json!({ "co_all_core": steps, "message": msg }))
                }
                "tuning.set_co_per_core" => {
                    let core = params
                        .get("core")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'core'".to_string())?
                        .min(15) as u8;
                    let steps = params
                        .get("steps")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| "missing 'steps'".to_string())?
                        .clamp(-50, 30) as i32;
                    let msg = self.hub.ryzen.set_co_per_core(core, steps);
                    {
                        let mut c = self.hub.cfg.lock();
                        let mode = c.active_mode;
                        let p = c.profile_mut(mode);
                        if (core as usize) < p.co_per_core.len() {
                            p.co_per_core[core as usize] = steps;
                        }
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": true, "core": core, "steps": steps, "message": msg }))
                }
                "tuning.set_pbo" => {
                    let (mut ppt, mut tdc, mut edc, mut boost, mut scalar, mut temp) = {
                        let c = self.hub.cfg.lock();
                        let p = c.profile(c.active_mode);
                        (p.ppt_watts, p.tdc_amps, p.edc_amps, p.pbo_boost_mhz, p.pbo_scalar as u32, p.tjmax_c)
                    };
                    if let Some(v) = params.get("ppt_w").and_then(|x| x.as_u64()) {
                        ppt = (v as u32).clamp(30, 250);
                    }
                    if let Some(v) = params.get("tdc_a").and_then(|x| x.as_u64()) {
                        tdc = (v as u32).clamp(20, 200);
                    }
                    if let Some(v) = params.get("edc_a").and_then(|x| x.as_u64()) {
                        edc = (v as u32).clamp(30, 250);
                    }
                    if let Some(v) = params.get("boost_mhz").and_then(|x| x.as_u64()) {
                        boost = (v as u16).min(200);
                    }
                    if let Some(v) = params.get("scalar").and_then(|x| x.as_u64()) {
                        scalar = (v as u32).clamp(1, 10);
                    }
                    if let Some(v) = params.get("temp_limit_c").and_then(|x| x.as_u64()) {
                        temp = (v as u32).clamp(65, 95);
                    }
                    let msg_lim = self.hub.ryzen.set_pbo_limits(ppt, tdc, edc);
                    let msg_bs = self.hub.ryzen.set_pbo_boost_and_scalar(boost, scalar);
                    let msg_tmp = self.hub.ryzen.set_temp_limit(temp);
                    {
                        let mut c = self.hub.cfg.lock();
                        let mode = c.active_mode;
                        let p = c.profile_mut(mode);
                        p.ppt_watts = ppt;
                        p.tdc_amps = tdc;
                        p.edc_amps = edc;
                        p.pbo_boost_mhz = boost;
                        p.pbo_scalar = scalar as u8;
                        p.tjmax_c = temp;
                        let _ = c.save();
                    }
                    Ok(json!({
                        "ok": true,
                        "ppt_w": ppt,
                        "tdc_a": tdc,
                        "edc_a": edc,
                        "boost_mhz": boost,
                        "scalar": scalar,
                        "temp_limit_c": temp,
                        "messages": [msg_lim, msg_bs, msg_tmp],
                    }))
                }
                "tuning.reset_oc" => Ok(json!({ "ok": true, "message": self.hub.ryzen.reset_oc() })),
                "tuning.retry_backends" => {
                    self.hub.ryzen.retry_backends();
                    let mobo = self.hub.mobo.probe();
                    Ok(json!({
                        "ok": true,
                        "ryzen_backend": self.hub.ryzen.backend_status().label(),
                        "mobo_status": mobo.label(),
                    }))
                }
                "tuning.get_fan_curves" => {
                    let c = self.hub.cfg.lock();
                    let p = c.profile(c.active_mode);
                    let wmi_cpu = self.hub.mobo.get_fan_curve(MoboFan::CpuFan);
                    let wmi_cha = self.hub.mobo.get_fan_curve(MoboFan::ChassisFan);
                    let wmi_aio = self.hub.mobo.get_fan_curve(MoboFan::AioPump);
                    Ok(json!({
                        "cpu": wmi_cpu.unwrap_or_else(|| p.cpu_fan.clone()),
                        "chassis": wmi_cha.unwrap_or_else(|| p.chassis_fan.clone()),
                        "aio": wmi_aio.unwrap_or_else(|| p.aio_pump.clone()),
                    }))
                }
                "tuning.set_fan_curve" => {
                    let fan_key = params.get("fan").and_then(|v| v.as_str()).unwrap_or("cpu");
                    let fan = match fan_key.to_ascii_lowercase().as_str() {
                        "chassis" => MoboFan::ChassisFan,
                        "aio" => MoboFan::AioPump,
                        _ => MoboFan::CpuFan,
                    };
                    let mut curve: config::FanCurve = if let Some(cv) = params.get("curve") {
                        serde_json::from_value(cv.clone()).map_err(|e| format!("bad curve: {e}"))?
                    } else {
                        let temps_v = params
                            .get("temps")
                            .and_then(|v| v.as_array())
                            .ok_or_else(|| "missing 'curve' or 'temps'".to_string())?;
                        let speeds_v = params
                            .get("speeds")
                            .and_then(|v| v.as_array())
                            .ok_or_else(|| "missing 'speeds'".to_string())?;
                        let mut temps = [30u8; 8];
                        let mut speeds = [40u8; 8];
                        for i in 0..8 {
                            if let Some(t) = temps_v.get(i).and_then(|x| x.as_u64()) {
                                temps[i] = t.min(100) as u8;
                            }
                            if let Some(s) = speeds_v.get(i).and_then(|x| x.as_u64()) {
                                speeds[i] = s.min(100) as u8;
                            }
                        }
                        config::FanCurve { temps, speeds }
                    };
                    curve.normalize(false);
                    let apply = params.get("apply").and_then(|v| v.as_bool()).unwrap_or(true);
                    if apply {
                        self.hub.mobo.set_fan_curve(fan, &curve)?;
                    }
                    {
                        let mut c = self.hub.cfg.lock();
                        let mode = c.active_mode;
                        let p = c.profile_mut(mode);
                        match fan {
                            MoboFan::CpuFan => p.cpu_fan = curve.clone(),
                            MoboFan::ChassisFan => p.chassis_fan = curve.clone(),
                            MoboFan::AioPump => p.aio_pump = curve.clone(),
                        }
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": true, "fan": fan_key, "curve": curve }))
                }
                "tuning.restore_fans" => {
                    let mode = self.hub.cfg.lock().active_mode;
                    let mut notes = Vec::new();
                    for fan in [MoboFan::CpuFan, MoboFan::ChassisFan, MoboFan::AioPump] {
                        match self.hub.mobo.restore_factory_fan(fan, mode) {
                            Ok(()) => notes.push(format!("{}: restored", fan.label())),
                            Err(e) => notes.push(format!("{}: {e}", fan.label())),
                        }
                    }
                    Ok(json!({ "notes": notes }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 3. SurfacesModule (Exclusive USB HID + UDP :27645 lease)
    // ------------------------------------------------------------------
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    #[serde(default)]
    struct SurfaceOpticsProfile {
        profile_name: String,
        dot_diameter_norm: f32,
        cell_shape_roundness: f32,
        cell_angle_offset_deg: f32,
        diffuser_radius_norm: f32,
        halo_radius_norm: f32,
        core_boost: f32,
        diffuser_strength: f32,
        halo_strength: f32,
        bezel_vignette_start: f32,
        bezel_vignette_strength: f32,
        gamma: f32,
        low_cutoff: f32,
        color_gain: [f32; 3],
        unlit_cavity_rgb: [u8; 3],
        glass_reflection: f32,
        subpixel_spread_norm: f32,
        mesh_enabled: bool,
        mesh_pitch_px: f32,
        mesh_angle_deg: f32,
        mesh_contrast: f32,
        lens_aspect: f32,
        lens_corner: f32,
    }

    impl Default for SurfaceOpticsProfile {
        fn default() -> Self {
            Self {
                profile_name: "ryuo_iii_calibrated".into(),
                dot_diameter_norm: 0.082,
                cell_shape_roundness: 0.32,
                cell_angle_offset_deg: 0.0,
                diffuser_radius_norm: 0.088,
                halo_radius_norm: 0.145,
                core_boost: 1.45,
                diffuser_strength: 0.20,
                halo_strength: 0.06,
                bezel_vignette_start: 0.86,
                bezel_vignette_strength: 0.22,
                gamma: 2.35,
                low_cutoff: 0.045,
                color_gain: [0.93, 0.99, 1.12],
                unlit_cavity_rgb: [15, 17, 22],
                glass_reflection: 0.08,
                subpixel_spread_norm: 0.011,
                mesh_enabled: true,
                mesh_pitch_px: 3.4,
                mesh_angle_deg: 45.0,
                mesh_contrast: 0.36,
                lens_aspect: 1.0,
                lens_corner: 1.0,
            }
        }
    }

    impl SurfaceOpticsProfile {
        fn path() -> std::path::PathBuf {
            hrpc_hal::config_dir().join("surface_optics.json")
        }
        fn load() -> Self {
            if let Ok(raw) = std::fs::read_to_string(Self::path())
                && let Ok(p) = serde_json::from_str::<Self>(&raw)
            {
                return p;
            }
            Self::default()
        }
        fn save(&self) -> Result<(), String> {
            let p = Self::path();
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
            }
            let body = serde_json::to_string_pretty(self).map_err(|e| format!("json: {e}"))?;
            std::fs::write(&p, body).map_err(|e| format!("write: {e}"))
        }
    }

    struct SurfacesLease {
        stop: Arc<AtomicBool>,
        anim_thread: Option<JoinHandle<()>>,
        udp_thread: Option<JoinHandle<()>>,
        matrix_detected: bool,
        aura_detected: bool,
        udp_port: Option<u16>,
    }

    struct SurfacesModule {
        hub: Arc<X3dHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        lease: Mutex<Option<SurfacesLease>>,
        last_err: Mutex<Option<String>>,
        preview_grid: Arc<Mutex<[[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS]>>,
        optics: Arc<Mutex<SurfaceOpticsProfile>>,
        hooks: Arc<SurfaceHookRegistry>,
        sync_packets_sent: Arc<AtomicU64>,
    }

    impl SurfacesModule {
        fn release_lease(&self) {
            if let Some(mut l) = self.lease.lock().take() {
                l.stop.store(true, Ordering::SeqCst);
                if let Some(h) = l.anim_thread.take() {
                    let _ = h.join();
                }
                if let Some(h) = l.udp_thread.take() {
                    let _ = h.join();
                }
            }
        }

        fn acquire_lease_inner(&self) -> Result<(), String> {
            self.release_lease();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_anim = Arc::clone(&stop);
            let stop_udp = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);

            let matrix_ctrl = MatrixControl::detect();
            let aura_ctrl = AuraControl::detect();
            let matrix_detected = matrix_ctrl.is_detected();
            let aura_detected = aura_ctrl.is_connected();

            let hud_port = hub.cfg.lock().matrix.gta_hud_port;
            let (udp_port, udp_thread) = match gta_hud::spawn_udp_listener(hud_port, stop_udp) {
                Some((p, h)) => (Some(p), Some(h)),
                None => {
                    if hud_port > 0 {
                        *self.last_err.lock() = Some(format!(
                            "UDP HUD port {hud_port} busy (likely legacy G-Helper X3D still running)"
                        ));
                    }
                    (None, None)
                }
            };

            let anim_thread = std::thread::Builder::new()
                .name("hrpc-surfaces".into())
                .spawn({
                    let preview_grid = Arc::clone(&self.preview_grid);
                    let hooks = Arc::clone(&self.hooks);
                    let sync_packets_sent = Arc::clone(&self.sync_packets_sent);
                    move || {
                    let mut renderer = MatrixRenderer::new();
                    let mut ryuo_sync = RyuoAuraSyncState::new();
                    let mut broadcaster = SurfaceSyncBroadcaster::new(SURFACE_SYNC_PORT).ok();
                    let mut sync_seq: u32 = 0;
                    let mut last_sync_targets: Option<Vec<String>> = None;
                    let start = Instant::now();
                    let mut last_aura_sig: Option<(AuraMode, u8, u8, bool, [u8; 3])> = None;
                    let mut last_matrix_was_on = false;

                    while !stop_anim.load(Ordering::Relaxed) {
                        let (
                            m_cfg,
                            a_mode,
                            a_speed,
                            a_color,
                            a_bright,
                            a_sat,
                            a_hyper,
                            a_style,
                            sync_bcast,
                            sync_targets,
                        ) = {
                            let c = hub.cfg.lock();
                            (
                                c.matrix.clone(),
                                c.aura_mode,
                                c.aura_speed,
                                c.aura_color,
                                c.aura_brightness_pct,
                                c.aura_saturation_pct,
                                c.aura_hyper_saturation,
                                c.aura_ryuo_style,
                                c.surface_sync_broadcast,
                                c.surface_sync_targets.clone(),
                            )
                        };
                        let snap = hub.sensors.lock().clone();
                        let t_secs = start.elapsed().as_secs_f32();
                        let matrix_active = m_cfg.enabled && m_cfg.mode != MatrixMode::Off;
                        let mut grid = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];

                        let local_ryuo = aura_ctrl.is_connected() && a_mode == AuraMode::RyuoSync;
                        let need_bcast = sync_bcast
                            && (matrix_active
                                || broadcaster.as_ref().is_some_and(|b| b.packets_sent() > 0));

                        if matrix_active || local_ryuo || need_bcast {
                            grid = renderer.render_grid(&m_cfg, &snap);
                        }
                        let has_overlay = hooks.composite_into_grid(
                            &mut grid,
                            m_cfg.rotation_deg,
                            m_cfg.flip_h,
                            t_secs,
                        );
                        let effective_active = matrix_active || has_overlay;
                        *preview_grid.lock() = grid;

                        if matrix_ctrl.is_ready() {
                            if effective_active {
                                let mut leds = grid_to_leds(&grid);
                                apply_hardware_color_calib(&mut leds, &m_cfg);
                                let _ = matrix_ctrl.send_frame(&leds);
                                last_matrix_was_on = true;
                            } else if last_matrix_was_on {
                                matrix_ctrl.send_blackout();
                                last_matrix_was_on = false;
                            }
                        }

                        let need_sync_analysis = local_ryuo
                            || (sync_bcast
                                && (effective_active
                                    || broadcaster.as_ref().is_some_and(|b| b.packets_sent() > 0)));
                        if need_sync_analysis {
                            let led_count = if local_ryuo { AURA_DIRECT_LEDS_PER_CH } else { 0 };
                            let leds = ryuo_sync.render_frame(
                                &grid,
                                m_cfg.rotation_deg,
                                m_cfg.flip_h,
                                effective_active,
                                m_cfg.mode,
                                a_style,
                                a_speed,
                                a_bright,
                                a_sat,
                                a_hyper,
                                t_secs,
                                led_count,
                            );
                            if local_ryuo {
                                let _ = aura_ctrl.send_direct_frame(&leds);
                                last_aura_sig = None;
                            }
                            if sync_bcast && let Some(ref mut b) = broadcaster {
                                if last_sync_targets.as_ref() != Some(&sync_targets) {
                                    b.set_extra_targets(&sync_targets, SURFACE_SYNC_PORT);
                                    last_sync_targets = Some(sync_targets);
                                }
                                let frame = ryuo_sync.snapshot_sync_frame(
                                    sync_seq,
                                    effective_active,
                                    m_cfg.mode,
                                    a_style,
                                    a_bright.max(m_cfg.brightness_pct),
                                    a_sat,
                                    a_hyper,
                                );
                                if b.publish(frame) {
                                    sync_seq = sync_seq.wrapping_add(1);
                                    sync_packets_sent.store(b.packets_sent(), Ordering::Relaxed);
                                }
                            }
                        }

                        if aura_ctrl.is_connected() && a_mode != AuraMode::RyuoSync {
                            let sig = (a_mode, a_bright, a_sat, a_hyper, a_color);
                            if last_aura_sig != Some(sig) {
                                let _ = aura_ctrl.apply(
                                    a_mode,
                                    a_speed,
                                    a_color,
                                    a_bright,
                                    a_sat,
                                    a_hyper,
                                );
                                last_aura_sig = Some(sig);
                            }
                        }

                        let fps = m_cfg.fps.clamp(5, 30) as u64;
                        let frame_ms = (1000 / fps).max(33);
                        std::thread::sleep(Duration::from_millis(frame_ms));
                    }

                    matrix_ctrl.close_session();
                    aura_ctrl.close_session();
                }})
                .map_err(|e| format!("spawn surfaces: {e}"))?;

            *self.lease.lock() = Some(SurfacesLease {
                stop,
                anim_thread: Some(anim_thread),
                udp_thread,
                matrix_detected,
                aura_detected,
                udp_port,
            });
            Ok(())
        }
    }

    impl HrpcModule for SurfacesModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "surfaces".into(),
                name: "ASUS Surfaces".into(),
                category: "Lighting / Displays".into(),
                version: "0.2.0".into(),
                description: "ASUS lighting protocol controller for USB HID pixel matrices, Aura Sync RGB zones, and generic HUD UDP bridge.".into(),
                exclusive_hardware: true,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "pixel_matrix".into(),
                "aura_rgb".into(),
                "hud_udp".into(),
                "surface_hooks".into(),
                "surface_sync_tx".into(),
            ]
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Standby {
                ModuleState::Standby
            } else if self.lease.lock().is_some() {
                ModuleState::Active
            } else {
                ModuleState::Degraded
            }
        }
        fn last_error(&self) -> Option<String> {
            self.last_err.lock().clone()
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            *self.last_err.lock() = None;
            if role == SlotRole::Active {
                self.acquire_lease_inner()
            } else {
                self.release_lease();
                Ok(())
            }
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            self.release_lease();
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            if self.running.load(Ordering::Relaxed) {
                self.acquire_lease_inner()
            } else {
                Ok(())
            }
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.release_lease();
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "surfaces.status" => {
                    let c = self.hub.cfg.lock();
                    let (matrix_det, aura_det, udp_port) = match self.lease.lock().as_ref() {
                        Some(l) => (l.matrix_detected, l.aura_detected, l.udp_port),
                        None => (false, false, None),
                    };
                    Ok(json!({
                        "matrix_detected": matrix_det,
                        "aura_detected": aura_det,
                        "udp_port": udp_port,
                        "matrix": {
                            "enabled": c.matrix.enabled,
                            "mode": format!("{:?}", c.matrix.mode),
                            "rotation_deg": c.matrix.rotation_deg,
                            "flip_h": c.matrix.flip_h,
                            "edge_fade": c.matrix.edge_fade,
                            "brightness_pct": c.matrix.brightness_pct,
                            "speed_pct": c.matrix.speed_pct,
                            "fps": c.matrix.fps,
                            "custom_text": c.matrix.custom_text,
                            "color_calib_enabled": c.matrix.color_calib_enabled,
                            "calib_red_gain": c.matrix.calib_red_gain,
                            "calib_green_gain": c.matrix.calib_green_gain,
                            "calib_blue_gain": c.matrix.calib_blue_gain,
                            "calib_gb_gamma": c.matrix.calib_gb_gamma,
                        },
                        "aura": {
                            "mode": format!("{:?}", c.aura_mode),
                            "speed": format!("{:?}", c.aura_speed),
                            "ryuo_style": format!("{:?}", c.aura_ryuo_style),
                            "brightness_pct": c.aura_brightness_pct,
                            "saturation_pct": c.aura_saturation_pct,
                            "hyper_saturation": c.aura_hyper_saturation,
                            "color": c.aura_color,
                            "windows_dynamic_lighting": c.windows_dynamic_lighting,
                        },
                        "available_matrix_modes": MatrixMode::ALL.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>(),
                        "available_aura_modes": AuraMode::ALL.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>(),
                        "surface_sync": {
                            "role": "broadcaster",
                            "broadcast_enabled": c.surface_sync_broadcast,
                            "multicast": format!("239.255.74.72:{SURFACE_SYNC_PORT}"),
                            "extra_targets": c.surface_sync_targets,
                            "packets_sent": self.sync_packets_sent.load(Ordering::Relaxed),
                            "active": c.matrix.enabled && c.matrix.mode != MatrixMode::Off,
                        },
                    }))
                }
                "surfaces.preview" => {
                    let c = self.hub.cfg.lock().clone();
                    let grid = *self.preview_grid.lock();
                    let optics = self.optics.lock().clone();
                    let mut leds = Vec::with_capacity(255);
                    for r in 0..MATRIX_ROWS {
                        for col in 0..MATRIX_COLS {
                            if LED_MAP[r][col] == 0 {
                                continue;
                            }
                            let (nx, ny) = physical_led_norm(col, r);
                            let (ux, uy) =
                                rotate_to_upright(nx, ny, c.matrix.rotation_deg, c.matrix.flip_h);
                            let rgb = grid[r][col];
                            leds.push([
                                ux,
                                uy,
                                rgb[0] as f32 / 255.0,
                                rgb[1] as f32 / 255.0,
                                rgb[2] as f32 / 255.0,
                            ]);
                        }
                    }
                    let pixel_angle_deg =
                        c.matrix.rotation_deg as f32 + optics.cell_angle_offset_deg;
                    let active_hooks = self.hooks.list_active();
                    Ok(json!({
                        "shape": "circle",
                        "enabled": c.matrix.enabled,
                        "mode": format!("{:?}", c.matrix.mode),
                        "rotation_deg": c.matrix.rotation_deg,
                        "pixel_angle_deg": pixel_angle_deg,
                        "flip_h": c.matrix.flip_h,
                        "brightness_pct": c.matrix.brightness_pct,
                        "fps": c.matrix.fps,
                        "calibration_pattern": format!("{:?}", c.matrix.calibration_pattern),
                        "available_calibration_patterns": CalibrationPattern::ALL.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>(),
                        "optics": optics,
                        "active_hooks": active_hooks,
                        "leds": leds,
                    }))
                }
                "surfaces.push_frame" => {
                    let source_id = params
                        .get("source_id")
                        .or_else(|| params.get("id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("rpc_overlay")
                        .to_string();
                    let priority = params.get("priority").and_then(|v| v.as_i64()).unwrap_or(50) as i32;
                    let blend: HookBlend = params
                        .get("blend")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or(HookBlend::Alpha);
                    let respect_angle = params
                        .get("respect_angle")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let ttl_ms = params.get("ttl_ms").and_then(|v| v.as_u64());

                    let frame = if let Some(b64) = params
                        .get("image_base64")
                        .or_else(|| params.get("data_base64"))
                        .and_then(|v| v.as_str())
                    {
                        let bytes = decode_base64(b64)?;
                        SurfaceRasterFrame::from_encoded_bytes(&bytes)?
                    } else if let Some(arr) = params.get("rgba").and_then(|v| v.as_array()) {
                        let w = params
                            .get("width")
                            .and_then(|v| v.as_u64())
                            .ok_or_else(|| "missing 'width' for rgba frame".to_string())?
                            as u32;
                        let h = params
                            .get("height")
                            .and_then(|v| v.as_u64())
                            .ok_or_else(|| "missing 'height' for rgba frame".to_string())?
                            as u32;
                        let mut bytes = Vec::with_capacity(arr.len());
                        for val in arr {
                            let n = val
                                .as_u64()
                                .ok_or_else(|| "rgba array must contain integers 0..=255".to_string())?;
                            bytes.push(n.min(255) as u8);
                        }
                        SurfaceRasterFrame::from_rgba(w, h, bytes)?
                    } else {
                        return Err("provide 'image_base64' or ('rgba', 'width', 'height')".into());
                    };

                    let (w, h) = (frame.width, frame.height);
                    self.hooks.push_overlay(SurfaceAnimationOverlay::single_frame(
                        source_id.clone(),
                        frame,
                        priority,
                        blend,
                        respect_angle,
                        ttl_ms,
                    ));
                    Ok(json!({
                        "ok": true,
                        "id": source_id,
                        "width": w,
                        "height": h,
                        "active_hooks": self.hooks.list_active(),
                    }))
                }
                "surfaces.push_animation" => {
                    let source_id = params
                        .get("source_id")
                        .or_else(|| params.get("id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("rpc_anim")
                        .to_string();
                    let b64 = params
                        .get("data_base64")
                        .or_else(|| params.get("image_base64"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing 'data_base64'".to_string())?;
                    let default_delay_ms = params
                        .get("default_delay_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(80) as u32;
                    let priority = params.get("priority").and_then(|v| v.as_i64()).unwrap_or(50) as i32;
                    let blend: HookBlend = params
                        .get("blend")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or(HookBlend::Alpha);
                    let respect_angle = params
                        .get("respect_angle")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let ttl_ms = params.get("ttl_ms").and_then(|v| v.as_u64());
                    let loop_count = params
                        .get("loop_count")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32);

                    let bytes = decode_base64(b64)?;
                    let ov = SurfaceAnimationOverlay::from_encoded_animation(
                        source_id.clone(),
                        &bytes,
                        default_delay_ms,
                        priority,
                        blend,
                        respect_angle,
                        ttl_ms,
                        loop_count,
                    )?;
                    let frame_count = ov.frames.len();
                    self.hooks.push_overlay(ov);
                    Ok(json!({
                        "ok": true,
                        "id": source_id,
                        "frames": frame_count,
                        "active_hooks": self.hooks.list_active(),
                    }))
                }
                "surfaces.clear_hook" => {
                    let target = params
                        .get("id")
                        .or_else(|| params.get("source_id"))
                        .and_then(|v| v.as_str());
                    let removed = self.hooks.clear_overlay(target);
                    Ok(json!({
                        "ok": true,
                        "removed": removed,
                        "active_hooks": self.hooks.list_active(),
                    }))
                }
                "surfaces.hooks" => Ok(json!({
                    "ok": true,
                    "hooks": self.hooks.list_active(),
                })),
                "surfaces.set_optics" => {
                    let mut o = self.optics.lock();
                    if let Ok(next) = serde_json::from_value::<SurfaceOpticsProfile>(params) {
                        *o = next;
                        let _ = o.save();
                    }
                    Ok(json!({ "ok": true, "optics": o.clone() }))
                }
                "surfaces.set_matrix" => {
                    let mut c = self.hub.cfg.lock();
                    if let Some(v) = params.get("enabled").and_then(|x| x.as_bool()) {
                        c.matrix.enabled = v;
                    }
                    if let Some(ms) = params.get("mode").and_then(|x| x.as_str()) {
                        if let Some(m) = MatrixMode::ALL
                            .iter()
                            .copied()
                            .find(|m| format!("{m:?}").eq_ignore_ascii_case(ms))
                        {
                            c.matrix.mode = m;
                        }
                    }
                    if let Some(ps) = params.get("calibration_pattern").and_then(|x| x.as_str()) {
                        if let Some(p) = CalibrationPattern::ALL
                            .iter()
                            .copied()
                            .find(|p| format!("{p:?}").eq_ignore_ascii_case(ps))
                        {
                            c.matrix.calibration_pattern = p;
                        }
                    }
                    if let Some(v) = params.get("rotation_deg").and_then(|x| x.as_i64()) {
                        c.matrix.rotation_deg = v.rem_euclid(360) as i32;
                    }
                    if let Some(v) = params.get("flip_h").and_then(|x| x.as_bool()) {
                        c.matrix.flip_h = v;
                    }
                    if let Some(v) = params.get("edge_fade").and_then(|x| x.as_bool()) {
                        c.matrix.edge_fade = v;
                    }
                    if let Some(v) = params.get("brightness_pct").and_then(|x| x.as_u64()) {
                        c.matrix.brightness_pct = v.min(100) as u8;
                    }
                    if let Some(v) = params.get("speed_pct").and_then(|x| x.as_u64()) {
                        c.matrix.speed_pct = v.min(100) as u8;
                    }
                    if let Some(v) = params.get("custom_text").and_then(|x| x.as_str()) {
                        c.matrix.custom_text = v.to_string();
                    }
                    if let Some(v) = params.get("color_calib_enabled").and_then(|x| x.as_bool()) {
                        c.matrix.color_calib_enabled = v;
                    }
                    if let Some(v) = params.get("calib_red_gain").and_then(|x| x.as_f64()) {
                        c.matrix.calib_red_gain = (v as f32).clamp(0.20, 1.0);
                    }
                    if let Some(v) = params.get("calib_green_gain").and_then(|x| x.as_f64()) {
                        c.matrix.calib_green_gain = (v as f32).clamp(0.20, 1.0);
                    }
                    if let Some(v) = params.get("calib_blue_gain").and_then(|x| x.as_f64()) {
                        c.matrix.calib_blue_gain = (v as f32).clamp(0.20, 1.0);
                    }
                    if let Some(v) = params.get("calib_gb_gamma").and_then(|x| x.as_f64()) {
                        c.matrix.calib_gb_gamma = (v as f32).clamp(1.0, 2.4);
                    }
                    let _ = c.save();
                    Ok(json!({ "ok": true }))
                }
                "surfaces.set_aura" => {
                    let mut c = self.hub.cfg.lock();
                    if let Some(ms) = params.get("mode").and_then(|x| x.as_str()) {
                        let norm = ms.trim().to_ascii_lowercase().replace(['_', '-', ' '], "");
                        if matches!(norm.as_str(), "surfacesync" | "ryuosync" | "sync") {
                            c.aura_mode = AuraMode::RyuoSync;
                        } else if let Some(m) = AuraMode::ALL
                            .iter()
                            .copied()
                            .find(|m| format!("{m:?}").eq_ignore_ascii_case(ms))
                        {
                            c.aura_mode = m;
                        }
                    }
                    if let Some(b) = params.get("surface_sync_broadcast").and_then(|x| x.as_bool()) {
                        c.surface_sync_broadcast = b;
                    }
                    if let Some(arr) = params.get("surface_sync_targets").and_then(|x| x.as_array()) {
                        c.surface_sync_targets = arr
                            .iter()
                            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    if let Some(ss) = params.get("ryuo_style").and_then(|x| x.as_str()) {
                        if let Some(s) = config::AuraRyuoStyle::ALL
                            .iter()
                            .copied()
                            .find(|s| format!("{s:?}").eq_ignore_ascii_case(ss))
                        {
                            c.aura_ryuo_style = s;
                        }
                    }
                    if let Some(v) = params.get("brightness_pct").and_then(|x| x.as_u64()) {
                        c.aura_brightness_pct = v.min(100) as u8;
                    }
                    if let Some(v) = params.get("saturation_pct").and_then(|x| x.as_u64()) {
                        c.aura_saturation_pct = v.min(100) as u8;
                    }
                    if let Some(v) = params.get("hyper_saturation").and_then(|x| x.as_bool()) {
                        c.aura_hyper_saturation = v;
                    }
                    if let Some(v) = params.get("windows_dynamic_lighting").and_then(|x| x.as_bool()) {
                        c.windows_dynamic_lighting = v;
                        let _ = self.hub.mobo.set_windows_dynamic_lighting(v);
                    }
                    let _ = c.save();
                    Ok(json!({ "ok": true }))
                }
                "surfaces.hud_patch" => {
                    let patch: gta_hud::GtaHudPatch =
                        serde_json::from_value(params).map_err(|e| format!("bad patch: {e}"))?;
                    gta_hud::apply_patch(patch);
                    Ok(json!({ "ok": true }))
                }
                "surfaces.matrix_test" => {
                    let ctrl = MatrixControl::detect();
                    if !ctrl.is_ready() {
                        return Err("RYUO III matrix not ready or held by another process".into());
                    }
                    let mut grid = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
                    for r in 0..MATRIX_ROWS {
                        for c in 0..MATRIX_COLS {
                            grid[r][c] = if r < 2 { [255, 40, 40] } else { [40, 180, 255] };
                        }
                    }
                    let mut leds = grid_to_leds(&grid);
                    let m_cfg = self.hub.cfg.lock().matrix.clone();
                    apply_hardware_color_calib(&mut leds, &m_cfg);
                    ctrl.send_frame(&leds)?;
                    Ok(json!({ "ok": true }))
                }
                "surfaces.aura_test" => {
                    let ctrl = AuraControl::detect();
                    let c = self.hub.cfg.lock();
                    ctrl.apply(
                        c.aura_mode,
                        c.aura_speed,
                        c.aura_color,
                        c.aura_brightness_pct,
                        c.aura_saturation_pct,
                        c.aura_hyper_saturation,
                    )?;
                    Ok(json!({ "ok": true }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 4. PeripheralsModule
    // ------------------------------------------------------------------
    struct PeripheralsModule {
        hub: Arc<X3dHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for PeripheralsModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "peripherals".into(),
                name: "Controllers & Haptics".into(),
                category: "Input / Peripherals".into(),
                version: "0.1.0".into(),
                description: "8-slot Bluetooth/USB controller roster, battery status, haptics test, and disconnect actions.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec!["controller_roster".into(), "haptics".into()]
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "peripherals.status" | "peripherals.refresh" => {
                    let roster = controllers::scan_controllers();
                    let devices: Vec<Value> = roster
                        .devices
                        .iter()
                        .map(|d| {
                            json!({
                                "slot": d.slot_index,
                                "name": d.name,
                                "kind": format!("{:?}", d.kind),
                                "transport": format!("{:?}", d.transport),
                                "vid": format!("{:04X}", d.vid),
                                "pid": format!("{:04X}", d.pid),
                            })
                        })
                        .collect();
                    let out = json!({
                        "total": roster.total_count(),
                        "bt": roster.bt_count(),
                        "usb": roster.usb_count(),
                        "devices": devices,
                    });
                    *self.hub.roster.lock() = roster;
                    Ok(out)
                }
                "peripherals.disconnect_all" => {
                    let roster = self.hub.roster.lock().clone();
                    let mut results = Vec::new();
                    for d in &roster.devices {
                        let r = controllers::disconnect_device(&d.device_path, d.kind, &d.name);
                        results.push(format!("{}: {:?}", d.name, r));
                    }
                    Ok(json!({ "results": results }))
                }
                "peripherals.disconnect_slot" => {
                    let slot = params
                        .get("slot")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'slot'".to_string())? as usize;
                    let roster = controllers::scan_controllers();
                    let dev = roster
                        .devices
                        .iter()
                        .find(|d| d.slot_index == slot)
                        .ok_or_else(|| format!("slot {slot} not found"))?;
                    let res = controllers::disconnect_device(&dev.device_path, dev.kind, &dev.name);
                    Ok(json!({ "ok": res.is_ok(), "device": dev.name, "result": format!("{res:?}") }))
                }
                "peripherals.test_haptics" => {
                    let slot = params.get("slot").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    let roster = controllers::scan_controllers();
                    let dev = roster
                        .devices
                        .iter()
                        .find(|d| d.slot_index == slot)
                        .or_else(|| roster.devices.first())
                        .ok_or_else(|| "no controller connected".to_string())?;
                    haptics::test_controller_haptics(dev, None)?;
                    Ok(json!({ "ok": true, "device": dev.name }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 5. DsBtMicModule (Exclusive HID + WASAPI lease)
    // ------------------------------------------------------------------
    struct DsBtMicModule {
        hub: Arc<X3dHub>,
        mgr: Arc<DsBtMicManager>,
        enabled: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for DsBtMicModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "ds_bt_mic".into(),
                name: "DualSense BT Mic Bridge".into(),
                category: "Audio / Controller".into(),
                version: "0.1.0".into(),
                description: "Streams 48 kHz Opus microphone audio from a Bluetooth DualSense controller to a WASAPI audio render endpoint.".into(),
                exclusive_hardware: true,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec!["hid_audio_bridge".into(), "opus_mic".into()]
        }
        fn state(&self) -> ModuleState {
            if !self.enabled.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Standby {
                ModuleState::Standby
            } else {
                ModuleState::Active
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.enabled.store(true, Ordering::Relaxed);
            if role == SlotRole::Active {
                self.mgr.start();
            }
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.enabled.store(false, Ordering::Relaxed);
            self.mgr.stop();
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            if self.enabled.load(Ordering::Relaxed) {
                self.mgr.start();
            }
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.mgr.stop();
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "ds_bt_mic.status" => {
                    let s = self.mgr.status();
                    Ok(json!({
                        "running": s.running,
                        "connected": s.connected,
                        "device_name": s.device_name,
                        "mic_muted": s.mic_muted,
                        "opus_loaded": s.opus_loaded,
                        "opus_path": s.opus_path,
                        "output_device": s.output_device,
                        "packets_per_sec": s.packets_per_sec,
                        "plc_frames": s.plc_frames,
                        "ring_ms": s.ring_ms,
                        "resample_ratio": s.resample_ratio,
                        "rms_level": s.rms_level,
                        "last_error": s.last_error,
                    }))
                }
                "ds_bt_mic.devices" => {
                    let devs: Vec<Value> = self
                        .mgr
                        .refresh_devices()
                        .into_iter()
                        .map(|d| json!({ "id": d.id, "name": d.name, "is_virtual_cable": d.is_virtual_cable }))
                        .collect();
                    Ok(json!({ "devices": devs }))
                }
                "ds_bt_mic.configure" => {
                    let mut cfg = self.hub.cfg.lock().ds_bt_mic.clone();
                    if let Some(id) = params.get("output_device_id").and_then(|v| v.as_str()) {
                        cfg.output_device_id = id.to_string();
                    }
                    if let Some(vol) = params.get("mic_volume_pct").and_then(|v| v.as_u64()) {
                        cfg.mic_volume_pct = vol.min(100) as u8;
                    }
                    if let Some(en) = params.get("enabled").and_then(|v| v.as_bool()) {
                        cfg.enabled = en;
                    }
                    {
                        let mut app = self.hub.cfg.lock();
                        app.ds_bt_mic = cfg.clone();
                        let _ = app.save();
                    }
                    self.mgr.update_config(cfg);
                    Ok(json!({ "ok": true }))
                }
                "ds_bt_mic.probe" => {
                    let cfg = self.hub.cfg.lock().ds_bt_mic.clone();
                    Ok(json!({ "report": ds_bt_mic::probe_bt_mic(&cfg) }))
                }
                "ds_bt_mic.register_hidhide" => {
                    Ok(json!({ "message": self.mgr.register_hidhide()? }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 6. AvModule
    // ------------------------------------------------------------------
    struct AvModule {
        hub: Arc<X3dHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for AvModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "av".into(),
                name: "Display & TV Control".into(),
                category: "AV / Display".into(),
                version: "0.1.0".into(),
                description: "Display refresh rate toggling (60 / Max Hz) and LG C1 OLED Wake (WoL, HDMI-CEC, webOS).".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec!["display_hz".into(), "tv_wake".into()]
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "av.status" => {
                    let info = display::find_primary_display();
                    *self.hub.display.lock() = info.clone();
                    let tv_status = self.hub.tv_status.lock().clone();
                    let tv_cfg = self.hub.cfg.lock().tv_wake.clone();
                    Ok(json!({
                        "display": info.map(|d| json!({
                            "gdi_name": d.gdi_name,
                            "current_hz": d.current_hz,
                            "max_hz": d.max_hz(),
                            "width": d.width,
                            "height": d.height,
                        })),
                        "tv_wake_enabled": tv_cfg.enabled,
                        "tv_status": tv_status,
                        "tv_wake": {
                            "enabled": tv_cfg.enabled,
                            "tv_ip": tv_cfg.tv_ip,
                            "tv_mac": tv_cfg.mac_address,
                            "hdmi_port": tv_cfg.cec_hdmi_port,
                            "method": format!("{:?}", tv_cfg.method),
                            "paired": !tv_cfg.webos_client_key.trim().is_empty(),
                            "wake_on_screen_wake": tv_cfg.wake_on_screen_wake,
                            "wake_on_dualsense": tv_cfg.wake_on_dualsense,
                            "quiet_hours_enabled": tv_cfg.quiet_hours_enabled,
                            "quiet_start_hour": tv_cfg.quiet_start_hour,
                            "quiet_end_hour": tv_cfg.quiet_end_hour,
                            "quiet_allow_dualsense": tv_cfg.quiet_allow_dualsense,
                        },
                    }))
                }
                "av.set_tv_config" => {
                    let mut c = self.hub.cfg.lock();
                    if let Some(v) = params.get("enabled").and_then(|x| x.as_bool()) {
                        c.tv_wake.enabled = v;
                    }
                    if let Some(v) = params.get("tv_ip").and_then(|x| x.as_str()) {
                        c.tv_wake.tv_ip = v.trim().to_string();
                    }
                    if let Some(v) = params.get("tv_mac").and_then(|x| x.as_str()) {
                        c.tv_wake.mac_address = v.trim().to_string();
                    }
                    if let Some(v) = params.get("hdmi_port").and_then(|x| x.as_u64()) {
                        c.tv_wake.cec_hdmi_port = (v as u8).clamp(1, 4);
                    }
                    if let Some(v) = params.get("wake_on_screen_wake").and_then(|x| x.as_bool()) {
                        c.tv_wake.wake_on_screen_wake = v;
                    }
                    if let Some(v) = params.get("wake_on_dualsense").and_then(|x| x.as_bool()) {
                        c.tv_wake.wake_on_dualsense = v;
                    }
                    if let Some(v) = params.get("quiet_hours_enabled").and_then(|x| x.as_bool()) {
                        c.tv_wake.quiet_hours_enabled = v;
                    }
                    if let Some(v) = params.get("quiet_allow_dualsense").and_then(|x| x.as_bool()) {
                        c.tv_wake.quiet_allow_dualsense = v;
                    }
                    let _ = c.save();
                    Ok(json!({ "ok": true }))
                }
                "av.pair_tv" => {
                    let ip = params
                        .get("tv_ip")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| self.hub.cfg.lock().tv_wake.tv_ip.clone());
                    if ip.is_empty() {
                        return Err("set tv_ip first".into());
                    }
                    let key = hardware::webos::pair_tv(&ip)?;
                    {
                        let mut c = self.hub.cfg.lock();
                        c.tv_wake.tv_ip = ip;
                        c.tv_wake.webos_client_key = key;
                        let _ = c.save();
                    }
                    *self.hub.tv_status.lock() = "Paired with LG webOS".into();
                    Ok(json!({ "ok": true, "paired": true }))
                }
                "av.switch_hdmi" => {
                    let port = params
                        .get("port")
                        .and_then(|v| v.as_u64())
                        .map(|p| (p as u8).clamp(1, 4))
                        .unwrap_or_else(|| self.hub.cfg.lock().tv_wake.cec_hdmi_port);
                    let cfg = self.hub.cfg.lock().tv_wake.clone();
                    let msg = hardware::webos::switch_to_hdmi(
                        &cfg.tv_ip,
                        &cfg.webos_client_key,
                        port,
                        false,
                    )?;
                    *self.hub.tv_status.lock() = msg.clone();
                    Ok(json!({ "ok": true, "message": msg }))
                }
                "av.toggle_hz" => {
                    let info = display::find_primary_display()
                        .ok_or_else(|| "no primary display found".to_string())?;
                    let target = if info.current_hz <= 65 && info.max_hz() > 65 {
                        info.max_hz()
                    } else {
                        60
                    };
                    let ok = display::set_refresh_rate(&info.gdi_name, target);
                    Ok(json!({ "ok": ok, "target_hz": target }))
                }
                "av.wake_tv" => {
                    let cfg = self.hub.cfg.lock().tv_wake.clone();
                    let res = hardware::tv_wake::execute_tv_wake(&cfg, TvWakeTrigger::Manual);
                    match res {
                        Ok(msg) => {
                            *self.hub.tv_status.lock() = msg.clone();
                            Ok(json!({ "ok": true, "message": msg }))
                        }
                        Err(e) => {
                            *self.hub.tv_status.lock() = e.clone();
                            Err(e)
                        }
                    }
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 7. OpsModule
    // ------------------------------------------------------------------
    struct OpsModule {
        hub: Arc<X3dHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for OpsModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "ops".into(),
                name: "System Services & Updates".into(),
                category: "OS / Maintenance".into(),
                version: "0.1.0".into(),
                description: "ASUS background services & scheduled task toggle, BIOS/driver update checker, and live logs.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "os_services".into(),
                "driver_updates".into(),
                "power_suspend".into(),
                "logs".into(),
            ]
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "ops.status" => {
                    let list = services::query_asus_services(true);
                    let running_cnt = list.iter().filter(|s| s.running).count();
                    Ok(json!({
                        "services_running": running_cnt,
                        "is_admin": self.hub.is_admin,
                        "log_count": logger::recent_lines().len(),
                    }))
                }
                "ops.services" => {
                    let list = services::query_asus_services(true);
                    let running_cnt = list.iter().filter(|s| s.running).count();
                    let json_list: Vec<Value> = list
                        .iter()
                        .map(|s| json!({ "name": s.name, "installed": s.installed, "running": s.running }))
                        .collect();
                    *self.hub.services_cache.lock() = list;
                    Ok(json!({ "running_count": running_cnt, "services": json_list }))
                }
                "ops.toggle_asus_services" => {
                    let action = params
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("stop");
                    let count = if action.eq_ignore_ascii_case("start") {
                        services::start_all_asus_services(true)?
                    } else {
                        services::stop_all_asus_services(true)?
                    };
                    Ok(json!({ "action": action, "affected": count }))
                }
                "ops.updates" => {
                    let snap = self.hub.updates_cache.lock().clone();
                    let loading = self.hub.updates_loading.load(Ordering::Relaxed);
                    Ok(snap.to_rpc_json(loading))
                }
                "ops.check_updates" => {
                    if !self.hub.updates_loading.swap(true, Ordering::SeqCst) {
                        let hub = Arc::clone(&self.hub);
                        std::thread::Builder::new()
                            .name("hrpc-updates".into())
                            .spawn(move || {
                                let snap = updates::check_all_updates(
                                    &hub.sys_info.bios_version,
                                    &hub.sys_info.model,
                                );
                                *hub.updates_cache.lock() = snap;
                                hub.updates_loading.store(false, Ordering::SeqCst);
                            })
                            .ok();
                    }
                    Ok(json!({ "started": true }))
                }
                "ops.logs" => Ok(json!({ "lines": logger::recent_lines() })),
                "ops.suspend" => {
                    logger::log_line("System suspend requested via HRPC (WoL ready)");
                    std::thread::Builder::new()
                        .name("hrpc-suspend".into())
                        .spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(350));
                            if let Err(e) = hrpc_hal::trigger_system_suspend() {
                                logger::log_line(format!("System suspend failed: {e}"));
                            }
                        })
                        .map_err(|e| format!("spawn suspend thread: {e}"))?;
                    let method = if hrpc_hal::is_windows_modern_standby() {
                        "win32_modern_standby_monitor_off"
                    } else {
                        "win32_set_suspend_state"
                    };
                    Ok(json!({
                        "ok": true,
                        "suspending": true,
                        "method": method,
                    }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    let hub = X3dHub::new(power, hrpc_cfg);
    let is_x3d_like = hub.sys_info.is_amd_cpu && hub.sys_info.is_asus_board;
    let ds_mgr = Arc::new(DsBtMicManager::new(hub.cfg.lock().ds_bt_mic.clone()));

    let summary = HardwareSummary {
        cpu: hub.sys_info.cpu_name.clone(),
        board: hub.sys_info.model.clone(),
        bios: hub.sys_info.bios_version.clone(),
        gpus: hub
            .gpu
            .info_summary()
            .map(|(n, _, _)| vec![n])
            .unwrap_or_default(),
        is_admin: hub.is_admin,
    };

    mgr.register(
        Arc::new(TelemetryModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            stop: Mutex::new(None),
            worker: Mutex::new(None),
        }),
        hrpc_cfg.default_module_enabled("telemetry", true),
    );
    mgr.register(
        Arc::new(TuningModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        hrpc_cfg.default_module_enabled("tuning", true),
    );
    if is_x3d_like || hrpc_cfg.module_enabled("surfaces") == Some(true) {
        mgr.register(
            Arc::new(SurfacesModule {
                hub: Arc::clone(&hub),
                running: AtomicBool::new(false),
                role: Mutex::new(SlotRole::Standby),
                lease: Mutex::new(None),
                last_err: Mutex::new(None),
                preview_grid: Arc::new(Mutex::new([[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS])),
                optics: Arc::new(Mutex::new(SurfaceOpticsProfile::load())),
                hooks: Arc::new(SurfaceHookRegistry::new()),
                sync_packets_sent: Arc::new(AtomicU64::new(0)),
            }),
            hrpc_cfg.default_module_enabled("surfaces", is_x3d_like),
        );
    }
    if is_x3d_like || hrpc_cfg.module_enabled("peripherals") == Some(true) {
        mgr.register(
            Arc::new(PeripheralsModule {
                hub: Arc::clone(&hub),
                running: AtomicBool::new(false),
                role: Mutex::new(SlotRole::Standby),
            }),
            hrpc_cfg.default_module_enabled("peripherals", is_x3d_like),
        );
    }
    if is_x3d_like || hrpc_cfg.module_enabled("ds_bt_mic") == Some(true) {
        mgr.register(
            Arc::new(DsBtMicModule {
                hub: Arc::clone(&hub),
                mgr: ds_mgr,
                enabled: AtomicBool::new(false),
                role: Mutex::new(SlotRole::Standby),
            }),
            hrpc_cfg.default_module_enabled("ds_bt_mic", hub.cfg.lock().ds_bt_mic.enabled),
        );
    }
    if is_x3d_like || hrpc_cfg.module_enabled("av") == Some(true) {
        mgr.register(
            Arc::new(AvModule {
                hub: Arc::clone(&hub),
                running: AtomicBool::new(false),
                role: Mutex::new(SlotRole::Standby),
            }),
            hrpc_cfg.default_module_enabled("av", is_x3d_like),
        );
    }
    mgr.register(
        Arc::new(OpsModule {
            hub,
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        hrpc_cfg.default_module_enabled("ops", true),
    );

    summary
}
