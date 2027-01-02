//! Hardware-isolated ASUS ROG Flow Z13 / portable laptop HRPC modules.
//!
//! Auto-detects ASUS portable hardware via `\\.\ATKACPI` + SMBIOS/battery presence so it
//! never conflicts with the desktop `hrpc-mod-x3d-hw` module.
//!
//! Registers 6 hot-pluggable, dual-slot-safe `HrpcModule` implementations:
//! `telemetry`, `tuning`, `av` (NO TV wake), `surfaces` (`exclusive_hardware: true`, HID hotkeys),
//! `peripherals`, and `ops` (`keep_awake`, services, updates).

pub mod config;
pub mod hid;

#[cfg(target_os = "windows")]
pub mod acpi;
#[cfg(target_os = "windows")]
pub mod display;
#[cfg(target_os = "windows")]
pub mod power;
#[cfg(target_os = "windows")]
pub mod sensors;

use hrpc_core::{HrpcConfig, ModuleManager};
use hrpc_mod_power::PowerModule;
use hrpc_proto::HardwareSummary;
use std::sync::Arc;

/// Returns `true` only on Windows systems exposing ASUS `ATKACPI` AND identified as a
/// portable ASUS device (Flow Z13 / Zephyrus / Ally / battery-backed laptop).
pub fn is_asus_portable_hardware() -> bool {
    #[cfg(target_os = "windows")]
    {
        if !acpi::can_open_atkacpi() {
            return false;
        }
        let info = sensors::SystemInfo::detect();
        info.is_portable_model() || sensors::has_system_battery()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

#[cfg(target_os = "windows")]
mod keep_awake {
    use std::sync::mpsc;
    use windows::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        EXECUTION_STATE,
    };

    pub(crate) fn compute_execution_state_flags(
        keep_awake: bool,
        display_required: bool,
    ) -> EXECUTION_STATE {
        match (keep_awake, display_required) {
            (true, true) => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
            (true, false) => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
            (false, _) => ES_CONTINUOUS,
        }
    }

    pub(crate) struct KeepAwakeController {
        tx: crossbeam_channel::Sender<(bool, bool, Option<mpsc::SyncSender<()>>)>,
    }

    impl KeepAwakeController {
        pub(crate) fn new() -> Self {
            let (tx, rx) =
                crossbeam_channel::unbounded::<(bool, bool, Option<mpsc::SyncSender<()>>)>();
            let _ = std::thread::Builder::new()
                .name("hrpc-z13-keep-awake".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    while let Ok((keep_awake, display_required, ack)) = rx.recv() {
                        let flags = compute_execution_state_flags(keep_awake, display_required);
                        unsafe {
                            let _ = SetThreadExecutionState(flags);
                        }
                        if let Some(done) = ack {
                            let _ = done.send(());
                        }
                    }
                    unsafe {
                        let _ = SetThreadExecutionState(ES_CONTINUOUS);
                    }
                });
            Self { tx }
        }

        pub(crate) fn set(&self, keep_awake: bool, display_required: bool, sync: bool) {
            if sync {
                let (ack_tx, ack_rx) = mpsc::sync_channel(1);
                if self
                    .tx
                    .send((keep_awake, display_required, Some(ack_tx)))
                    .is_ok()
                {
                    let _ = ack_rx.recv_timeout(std::time::Duration::from_millis(500));
                }
            } else {
                let _ = self.tx.send((keep_awake, display_required, None));
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn register_z13_modules(
    _mgr: &ModuleManager,
    _power: Arc<PowerModule>,
    _hrpc_cfg: &HrpcConfig,
) -> HardwareSummary {
    HardwareSummary {
        cpu: hrpc_hal::arch_name().to_string(),
        board: format!("{} host", hrpc_hal::os_name()),
        bios: String::new(),
        gpus: Vec::new(),
        is_admin: hrpc_hal::is_elevated(),
    }
}

#[cfg(target_os = "windows")]
pub fn register_z13_modules(
    mgr: &ModuleManager,
    power: Arc<PowerModule>,
    hrpc_cfg: &HrpcConfig,
) -> HardwareSummary {
    use acpi::{AsusAcpi, AsusFan};
    use config::{
        clamp_battery_limit, clamp_cpu_undervolt, clamp_igpu_undervolt, clamp_tdp_triplet,
        clamp_temp_limit, AuraMode, AuraPowerConfig, AuraSpeed, FanCurve, GpuMode, PerformanceMode,
        PowerSource, SideButtonAction, Z13Config, MAX_WATTS, MIN_WATTS,
    };
    use display::DisplayInfo;
    use hid::HidEvent;
    use hrpc_core::HrpcModule;
    use hrpc_mod_power::engine::{PowerTelemetryInput, SupplyMode, WallPathMode};
    use hrpc_mod_power::{PlatformPreset, PowerModuleConfig};
    use hrpc_mod_x3d_hw::hardware::{controllers, haptics, services, smu, updates};
    use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
    use parking_lot::Mutex;
    use sensors::{SensorSnapshot, SystemInfo};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    #[derive(Debug, Clone)]
    struct HeadlessSavedState {
        prev_kb_brightness: u8,
        prev_rear_mode: AuraMode,
        prev_rear_color: [u8; 3],
        prev_aura_speed: AuraSpeed,
        prev_keep_awake: bool,
    }

    struct Z13Hub {
        sys_info: SystemInfo,
        is_admin: bool,
        cfg: Arc<Mutex<Z13Config>>,
        acpi: Arc<AsusAcpi>,
        smu: std::sync::OnceLock<smu::RyzenSmu>,
        pm_table: Arc<Mutex<Option<smu::PowerLimitsReading>>>,
        sensors: Arc<Mutex<SensorSnapshot>>,
        display: Arc<Mutex<Option<DisplayInfo>>>,
        roster: Arc<Mutex<controllers::ControllerRoster>>,
        services_cache: Arc<Mutex<Vec<services::ServiceInfo>>>,
        updates_cache: Arc<Mutex<updates::UpdatesSnapshot>>,
        updates_loading: Arc<AtomicBool>,
        keep_awake: AtomicBool,
        keep_awake_display: AtomicBool,
        keep_awake_ctrl: keep_awake::KeepAwakeController,
        ai_headless: AtomicBool,
        auto_idle_panel_off: AtomicBool,
        headless_rgb_dimmed: AtomicBool,
        headless_saved: Mutex<Option<HeadlessSavedState>>,
        last_panel_off_exit: Mutex<Option<Instant>>,
        power_mod: Arc<PowerModule>,
        active_interval_ms: u64,
        idle_interval_ms: u64,
        telemetry_active: AtomicBool,
        gpu_eco_supported: bool,
        gpu_mux_supported: bool,
        overdrive_supported: bool,
    }

    impl Z13Hub {
        fn new(power_mod: Arc<PowerModule>, hrpc_cfg: &HrpcConfig) -> Arc<Self> {
            let sys_info = SystemInfo::detect();
            let is_admin = hrpc_hal::is_elevated();
            let had_saved = Z13Config::path().exists();
            let mut cfg = Z13Config::load();
            if !had_saved
                && let Some(def) = hrpc_cfg.module_str("tuning", "default_profile")
                && let Some(mode) = PerformanceMode::parse(def)
            {
                cfg.active_mode = mode;
            }

            // Initialize PowerModule with portable Flow Z13 USB-C PD defaults, then overlay hrpc.toml.
            let mut pcfg = PowerModuleConfig::from_hrpc_config(hrpc_cfg, PlatformPreset::RogFlowZ13);
            if hrpc_cfg.module_str("power", "supply_mode").is_none() {
                pcfg.supply = SupplyMode::UsbCPd;
            }
            if hrpc_cfg.module_str("power", "wall_path").is_none() {
                pcfg.wall_path = WallPathMode::DirectOutlet;
            }
            if hrpc_cfg.module_f64("power", "psu_rated_w").is_none() {
                pcfg.psu_rated_w = 130.0;
            }
            power_mod.apply_config(pcfg);

            // Connect ATKACPI directly (fast CreateFileW); leave SMU, sensors & services lazy so Standby stays minimal.
            let acpi = Arc::new(AsusAcpi::connect());
            let gpu_eco_supported = acpi.is_gpu_eco_supported();
            let gpu_mux_supported = acpi.is_gpu_mux_supported();
            let overdrive_supported = acpi.is_overdrive_supported();

            let disp = display::find_internal_display();
            if let Some(ref d) = disp {
                cfg.min_refresh_rate = d.min_hz();
                cfg.max_refresh_rate = d.max_hz();
            }

            let active_interval_ms = hrpc_cfg
                .module_u64("telemetry", "active_interval_ms")
                .unwrap_or(1500)
                .clamp(500, 10_000);
            let idle_interval_ms = hrpc_cfg
                .module_u64("telemetry", "idle_interval_ms")
                .unwrap_or(1500)
                .clamp(1000, 30_000);
            let init_keep_awake = cfg.keep_awake;

            Arc::new(Self {
                sys_info,
                is_admin,
                cfg: Arc::new(Mutex::new(cfg)),
                acpi,
                smu: std::sync::OnceLock::new(),
                pm_table: Arc::new(Mutex::new(None)),
                sensors: Arc::new(Mutex::new(SensorSnapshot::default())),
                display: Arc::new(Mutex::new(disp)),
                roster: Arc::new(Mutex::new(controllers::ControllerRoster::default())),
                services_cache: Arc::new(Mutex::new(Vec::new())),
                updates_cache: Arc::new(Mutex::new(updates::UpdatesSnapshot::default())),
                updates_loading: Arc::new(AtomicBool::new(false)),
                keep_awake: AtomicBool::new(init_keep_awake),
                keep_awake_display: AtomicBool::new(false),
                keep_awake_ctrl: keep_awake::KeepAwakeController::new(),
                ai_headless: AtomicBool::new(false),
                auto_idle_panel_off: AtomicBool::new(false),
                headless_rgb_dimmed: AtomicBool::new(false),
                headless_saved: Mutex::new(None),
                last_panel_off_exit: Mutex::new(None),
                power_mod,
                active_interval_ms,
                idle_interval_ms,
                telemetry_active: AtomicBool::new(false),
                gpu_eco_supported,
                gpu_mux_supported,
                overdrive_supported,
            })
        }

        fn smu(&self) -> &smu::RyzenSmu {
            self.smu.get_or_init(smu::RyzenSmu::new)
        }

        fn apply_keep_awake(&self, on: bool) {
            self.apply_keep_awake_mode(on, false, false);
        }

        fn apply_keep_awake_mode(&self, on: bool, display_required: bool, sync: bool) {
            let disp = on && display_required;
            self.keep_awake.store(on, Ordering::SeqCst);
            self.keep_awake_display.store(disp, Ordering::SeqCst);
            self.keep_awake_ctrl.set(on, disp, sync);
        }

        fn restore_headless_overlays(&self) -> bool {
            self.headless_rgb_dimmed.store(false, Ordering::SeqCst);
            let was_manual = self.ai_headless.swap(false, Ordering::SeqCst);
            let was_auto = self.auto_idle_panel_off.swap(false, Ordering::SeqCst);
            if !was_manual && !was_auto {
                return false;
            }
            *self.last_panel_off_exit.lock() = Some(Instant::now());
            if let Some(saved) = self.headless_saved.lock().take() {
                let _ = hid::set_keyboard_brightness(saved.prev_kb_brightness);
                if saved.prev_rear_mode != AuraMode::SurfaceSync {
                    let _ = hid::apply_rear_window_aura(
                        saved.prev_rear_mode,
                        saved.prev_aura_speed,
                        saved.prev_rear_color,
                    );
                }
                self.apply_keep_awake_mode(saved.prev_keep_awake, false, false);
            } else {
                let want = self.cfg.lock().keep_awake;
                self.apply_keep_awake_mode(want, false, false);
            }
            true
        }

        fn enter_panel_off_session(&self, manual_headless: bool, dim_rgb: bool) -> Result<Value, String> {
            let vdd_ready = display::query_builtin_display_state().vdd_backend.is_available();
            if self.ai_headless.load(Ordering::SeqCst) {
                return Ok(json!({
                    "ok": true,
                    "ai_headless": true,
                    "auto_idle_panel_off": false,
                    "rgb_dimmed": dim_rgb,
                    "keep_awake_display_required": self.keep_awake_display.load(Ordering::Relaxed),
                    "vdd_ready": vdd_ready,
                    "message": "AI Headless mode already active",
                }));
            }
            if self.auto_idle_panel_off.load(Ordering::SeqCst) {
                if manual_headless {
                    self.auto_idle_panel_off.store(false, Ordering::SeqCst);
                    self.ai_headless.store(true, Ordering::SeqCst);
                    return Ok(json!({
                        "ok": true,
                        "ai_headless": true,
                        "auto_idle_panel_off": false,
                        "rgb_dimmed": self.headless_rgb_dimmed.load(Ordering::Relaxed),
                        "keep_awake_display_required": self.keep_awake_display.load(Ordering::Relaxed),
                        "vdd_ready": vdd_ready,
                        "message": "Promoted auto-idle panel-off to AI Headless mode",
                    }));
                }
                return Ok(json!({
                    "ok": true,
                    "ai_headless": false,
                    "auto_idle_panel_off": true,
                    "rgb_dimmed": dim_rgb,
                    "keep_awake_display_required": self.keep_awake_display.load(Ordering::Relaxed),
                    "vdd_ready": vdd_ready,
                    "message": "Auto-idle panel-off already active",
                }));
            }

            let saved = {
                let c = self.cfg.lock();
                HeadlessSavedState {
                    prev_kb_brightness: c.keyboard_brightness,
                    prev_rear_mode: c.rear_mode,
                    prev_rear_color: c.rear_color,
                    prev_aura_speed: c.aura_speed,
                    prev_keep_awake: self.keep_awake.load(Ordering::SeqCst),
                }
            };
            *self.headless_saved.lock() = Some(saved);
            self.ai_headless.store(manual_headless, Ordering::SeqCst);
            self.auto_idle_panel_off.store(!manual_headless, Ordering::SeqCst);
            self.headless_rgb_dimmed.store(dim_rgb, Ordering::SeqCst);
            self.apply_keep_awake_mode(true, true, true);

            if dim_rgb {
                let _ = hid::set_keyboard_brightness(0);
                let _ = hid::apply_rear_window_aura(AuraMode::Static, AuraSpeed::Normal, [0, 0, 0]);
            }

            match display::set_internal_display_enabled(false) {
                Ok(msg) => Ok(json!({
                    "ok": true,
                    "ai_headless": manual_headless,
                    "auto_idle_panel_off": !manual_headless,
                    "rgb_dimmed": dim_rgb,
                    "keep_awake_display_required": true,
                    "vdd_ready": vdd_ready,
                    "message": msg,
                })),
                Err(e) => {
                    self.restore_headless_overlays();
                    Err(e)
                }
            }
        }

        fn enter_ai_headless(&self, dim_rgb: bool) -> Result<Value, String> {
            self.enter_panel_off_session(true, dim_rgb)
        }

        fn exit_ai_headless(&self) -> Result<Value, String> {
            self.restore_headless_overlays();
            let msg = display::set_internal_display_enabled(true)?;
            let _ = display::cancel_display_off_guard_sync(Duration::from_millis(1500));
            Ok(json!({
                "ok": true,
                "ai_headless": false,
                "message": msg,
            }))
        }

        fn apply_mode(&self, mode: PerformanceMode) -> Value {
            let profile = {
                let mut c = self.cfg.lock();
                c.active_mode = mode;
                let _ = c.save();
                c.profile(mode).clone()
            };

            let acpi_res = self.acpi.set_performance_mode(mode);
            power::set_windows_power_mode(mode);
            power::set_cpu_boost(profile.cpu_boost);

            let mut notes = vec![format!("ACPI mode={} (res={acpi_res})", mode.key())];
            if profile.apply_power {
                let ok = self.acpi.set_ppt_limits(
                    profile.spl_watts,
                    profile.sppt_watts,
                    profile.fppt_watts,
                );
                notes.push(format!(
                    "TDP SPL={}W sPPT={}W fPPT={}W (ok={ok})",
                    profile.spl_watts, profile.sppt_watts, profile.fppt_watts
                ));
            }
            if profile.apply_smu && self.smu().status() == smu::PawnStatus::Connected {
                if profile.apply_power {
                    let (st, f, sl) = self.smu().set_all_limits(
                        profile.spl_watts,
                        profile.fppt_watts,
                        profile.sppt_watts,
                    );
                    notes.push(format!("SMU limits ({st:?}/{sl:?}/{f:?})"));
                }
                let t = self.smu().set_temp_limit(profile.cpu_temp_limit);
                let co = self.smu().set_co_all(profile.cpu_undervolt);
                let gx = self.smu().set_co_gfx(profile.igpu_undervolt);
                notes.push(format!(
                    "SMU temp={}°C({t:?}) CO_CPU={}({co:?}) CO_iGPU={}({gx:?})",
                    profile.cpu_temp_limit, profile.cpu_undervolt, profile.igpu_undervolt
                ));
            }
            if profile.apply_fans {
                let r_cpu = self.acpi.set_fan_curve(AsusFan::Cpu, &profile.cpu_fan);
                let r_gpu = self.acpi.set_fan_curve(AsusFan::Gpu, &profile.gpu_fan);
                let _ = self
                    .acpi
                    .set_fan_hysteresis(profile.hysteresis_up, profile.hysteresis_down);
                notes.push(format!("Fans applied (cpu={r_cpu}, gpu={r_gpu})"));
            }

            json!({
                "mode": mode.key(),
                "label": mode.label(),
                "notes": notes,
            })
        }

        fn cycle_mode(&self) {
            let next = match self.cfg.lock().active_mode {
                PerformanceMode::Silent => PerformanceMode::Balanced,
                PerformanceMode::Balanced => PerformanceMode::Turbo,
                PerformanceMode::Turbo => PerformanceMode::Silent,
            };
            let _ = self.apply_mode(next);
        }

        fn toggle_refresh_rate(&self) {
            if let Some(info) = display::find_internal_display() {
                let target = if info.current_hz <= 65 && info.max_hz() > 65 {
                    info.max_hz()
                } else {
                    info.min_hz()
                };
                let _ = display::set_refresh_rate(&info.gdi_name, target);
                *self.display.lock() = display::find_internal_display();
            }
        }

        fn toggle_glass_ui(&self) {
            use windows::core::PCWSTR;
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{
                FindWindowW, GetForegroundWindow, IsIconic, IsWindowVisible, PostMessageW,
                SetForegroundWindow, ShowWindow, SW_RESTORE, WM_CLOSE,
            };
            let title: Vec<u16> = "HRPC Liquid Glass\0".encode_utf16().collect();
            unsafe {
                if let Ok(hwnd) = FindWindowW(None, PCWSTR(title.as_ptr()))
                    && !hwnd.0.is_null()
                {
                    let visible = IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool();
                    let foreground = GetForegroundWindow() == hwnd;
                    if visible && foreground {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    } else {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    }
                    return;
                }
            }
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                let ui_bin = dir.join("hrpc-ui-glass.exe");
                if ui_bin.exists() {
                    let mut cmd = std::process::Command::new(&ui_bin);
                    hrpc_hal::hide_console_command(&mut cmd);
                    if cmd.spawn().is_ok() {
                        return;
                    }
                }
            }
            let _ = hrpc_hal::open_url_in_browser("http://127.0.0.1:7472");
        }

        fn apply_auto_profile_for_source(&self, source: PowerSource) {
            let (target_mode, auto_hz, min_hz, max_hz) = {
                let c = self.cfg.lock();
                let mode = match source {
                    PowerSource::Battery => c.mode_on_battery,
                    PowerSource::UsbC if c.separate_usbc_profile => c.mode_on_usbc,
                    PowerSource::UsbC | PowerSource::Barrel => c.mode_on_barrel,
                };
                (
                    mode,
                    c.auto_refresh_rate,
                    c.min_refresh_rate,
                    c.max_refresh_rate,
                )
            };
            let _ = self.apply_mode(target_mode);
            if auto_hz && let Some(disp) = display::find_internal_display() {
                let target_hz = if source == PowerSource::Battery {
                    min_hz
                } else {
                    max_hz
                };
                let _ = display::set_refresh_rate(&disp.gdi_name, target_hz);
                *self.display.lock() = display::find_internal_display();
            }
        }

        fn map_supply_mode(src: PowerSource) -> SupplyMode {
            match src {
                PowerSource::Battery => SupplyMode::Battery,
                PowerSource::UsbC => SupplyMode::UsbCPd,
                PowerSource::Barrel => SupplyMode::BarrelAdapter,
            }
        }

        fn pm_table_json(pm: &Option<smu::PowerLimitsReading>) -> Value {
            match pm {
                Some(r) => json!({
                    "stapm_w": r.stapm_w,
                    "fast_w": r.fast_w,
                    "slow_w": r.slow_w,
                    "apu_slow_w": r.apu_slow_w,
                    "socket_power_w": r.socket_power_w,
                    "tctl_temp_c": r.tctl_temp_c,
                    "table_version": format!("0x{:06X}", r.table_version),
                }),
                None => Value::Null,
            }
        }

        fn snapshot_json(&self) -> Value {
            let s = self.sensors.lock().clone();
            let pm = self.pm_table.lock().clone();
            let active_mode = self.cfg.lock().active_mode;
            let poll_ms = if s.power_source == PowerSource::Battery {
                self.idle_interval_ms
            } else {
                self.active_interval_ms
            };
            json!({
                "active_mode": active_mode.key(),
                "power_source": s.power_source.key(),
                "power_source_label": s.power_source.label(),
                "polling_interval_ms": poll_ms,
                "display_powered_off": display::is_display_powered_off(),
                "apu_package_w": pm.as_ref().and_then(|r| r.socket_power_w),
                "cpu": {
                    "temp_c": s.cpu_temp_c,
                    "util_pct": s.cpu_util.map(|u| (u * 100.0).round()),
                    "ppt_w": pm.as_ref().and_then(|r| r.socket_power_w),
                },
                "gpu": {
                    "temp_c": s.gpu_temp_c,
                },
                "mobo": {
                    "cpu_fan_rpm": s.cpu_fan_rpm,
                    "gpu_fan_rpm": s.gpu_fan_rpm,
                },
                "battery": {
                    "percent": s.battery_percent,
                    "rate_w": s.battery_rate_w,
                    "charging": s.charging,
                    "discharging": s.discharging,
                    "remaining_wh": s.remaining_wh,
                    "full_wh": s.full_wh,
                },
            })
        }
    }

    // ------------------------------------------------------------------
    // 1. TelemetryModule (relaxed polling on battery, feeds hrpc-mod-power + SMU)
    // ------------------------------------------------------------------
    struct TelemetryModule {
        hub: Arc<Z13Hub>,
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

        fn start_worker(&self) -> Result<(), String> {
            self.stop_worker();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            let handle = std::thread::Builder::new()
                .name("hrpc-z13-telemetry".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    let mut last_source: Option<PowerSource> = None;
                    let mut tick = 0u64;
                    while !stop_bg.load(Ordering::Relaxed) {
                        let snap = sensors::read_sensors(&hub.acpi);

                        // Refresh PawnIO SMU PM table every 2nd tick (or on first read) when connected.
                        if hub.smu().status() == smu::PawnStatus::Connected
                            && (tick % 2 == 0 || hub.pm_table.lock().is_none())
                            && let Some(reading) = hub.smu().read_power_limits()
                        {
                            *hub.pm_table.lock() = Some(reading);
                        }
                        tick = tick.wrapping_add(1);

                        // Restore charge limit automatically after a one-time 100% top-off.
                        if snap.battery_percent.unwrap_or(0) >= 99 {
                            let restore_to = {
                                let mut c = hub.cfg.lock();
                                if c.charge_full_once {
                                    c.charge_full_once = false;
                                    let _ = c.save();
                                    Some(c.charge_limit)
                                } else {
                                    None
                                }
                            };
                            if let Some(lim) = restore_to {
                                let _ = hub.acpi.set_battery_limit(lim);
                            }
                        }

                        // Feed live power source & telemetry into hrpc-mod-power without resetting session Wh.
                        let supply = Z13Hub::map_supply_mode(snap.power_source);
                        hub.power_mod.set_supply(supply);
                        let fan_rpms: Vec<u32> = [snap.cpu_fan_rpm, snap.gpu_fan_rpm]
                            .into_iter()
                            .flatten()
                            .collect();
                        let configured_tdp_w = {
                            let c = hub.cfg.lock();
                            c.profile(c.active_mode).spl_watts as f32
                        };
                        let apu_package_w =
                            hub.pm_table.lock().as_ref().and_then(|r| r.socket_power_w);
                        let display_hz = hub.display.lock().as_ref().map(|d| d.current_hz);
                        let battery_charge_w = if snap.charging {
                            snap.battery_rate_w.filter(|&w| w > 0.0)
                        } else {
                            None
                        };
                        let _ = hub.power_mod.ingest(PowerTelemetryInput {
                            apu_package_w,
                            dgpu_power_w: None,
                            configured_tdp_w: Some(configured_tdp_w),
                            cpu_temp_c: snap.cpu_temp_c,
                            fan_rpms,
                            builtin_display_on: !display::is_display_powered_off(),
                            display_hz,
                            battery_charge_w,
                            ..Default::default()
                        });

                        // Auto-exit AI Headless on low battery (<= 20%), or auto-idle panel-off immediately on battery.
                        if (hub.ai_headless.load(Ordering::Relaxed)
                            && snap.power_source == PowerSource::Battery
                            && snap.battery_percent.is_some_and(|p| p <= 20))
                            || (hub.auto_idle_panel_off.load(Ordering::Relaxed)
                                && snap.power_source == PowerSource::Battery)
                        {
                            let _ = hub.exit_ai_headless();
                        } else if snap.power_source != PowerSource::Battery
                            && hub.telemetry_active.load(Ordering::Relaxed)
                            && !hub.ai_headless.load(Ordering::Relaxed)
                            && !hub.auto_idle_panel_off.load(Ordering::Relaxed)
                            && !display::is_display_powered_off()
                        {
                            let cooled_down = hub
                                .last_panel_off_exit
                                .lock()
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
                            if cooled_down {
                                let (enabled, override_secs, dim_rgb) = {
                                    let c = hub.cfg.lock();
                                    (
                                        c.auto_panel_off_on_ac_idle,
                                        c.auto_panel_off_timeout_secs,
                                        c.auto_panel_off_dim_rgb,
                                    )
                                };
                                if enabled {
                                    let win_ac = power::read_windows_display_timeout_secs(true);
                                    if let Some(trigger_secs) =
                                        power::compute_effective_idle_trigger_secs(
                                            override_secs,
                                            win_ac,
                                        )
                                        && let Some(idle_secs) = power::user_idle_secs()
                                        && idle_secs >= trigger_secs
                                        && !power::is_fullscreen_or_presentation_active()
                                    {
                                        let st = display::query_builtin_display_state();
                                        if st.has_internal
                                            && st.internal_active
                                            && !st.external_connected
                                            && st.vdd_backend.is_available()
                                        {
                                            let _ = hub.enter_panel_off_session(false, dim_rgb);
                                        }
                                    }
                                }
                            }
                        }

                        // Auto-switch performance/refresh profile on AC / USB-C PD / Battery transitions (Active slot only).
                        if hub.telemetry_active.load(Ordering::Relaxed)
                            && let Some(prev) = last_source
                            && prev != snap.power_source
                        {
                            hub.apply_auto_profile_for_source(snap.power_source);
                        }
                        last_source = Some(snap.power_source);

                        let interval_ms = if snap.power_source == PowerSource::Battery {
                            hub.idle_interval_ms
                        } else {
                            hub.active_interval_ms
                        };
                        *hub.sensors.lock() = snap;

                        let slices = (interval_ms / 100).max(1);
                        for _ in 0..slices {
                            if stop_bg.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                })
                .map_err(|e| format!("spawn z13 telemetry: {e}"))?;
            *self.stop.lock() = Some(stop);
            *self.worker.lock() = Some(handle);
            Ok(())
        }
    }

    impl HrpcModule for TelemetryModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "telemetry".into(),
                name: "Portable Hardware Telemetry".into(),
                category: "Hardware / Sensors".into(),
                version: "0.2.0".into(),
                description: "Adaptive ASUS ACPI thermals, PawnIO SMU PM table power telemetry, dual fan RPM, and battery/AC/USB-C PD telemetry feeding Wall Power Estimator (relaxes polling on battery).".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "sensors".into(),
                "cpu_temp".into(),
                "apu_fans".into(),
                "battery_telemetry".into(),
                "power_source".into(),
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
            self.hub
                .telemetry_active
                .store(role == SlotRole::Active, Ordering::SeqCst);
            self.running.store(true, Ordering::Relaxed);
            if role == SlotRole::Active {
                self.start_worker()?;
            } else {
                self.stop_worker();
            }
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            self.hub.telemetry_active.store(false, Ordering::SeqCst);
            self.stop_worker();
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            self.hub.telemetry_active.store(true, Ordering::SeqCst);
            if self.running.load(Ordering::Relaxed) {
                self.start_worker()?;
            }
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.hub.telemetry_active.store(false, Ordering::SeqCst);
            self.stop_worker();
            Ok(())
        }
        fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
            match method {
                "telemetry.snapshot" => {
                    if self.hub.sensors.lock().cpu_temp_c.is_none() {
                        *self.hub.sensors.lock() = sensors::read_sensors(&self.hub.acpi);
                    }
                    Ok(self.hub.snapshot_json())
                }
                "telemetry.sys_info" => Ok(json!({
                    "manufacturer": self.hub.sys_info.manufacturer,
                    "model": self.hub.sys_info.model,
                    "board": self.hub.sys_info.board,
                    "bios": self.hub.sys_info.bios_version,
                    "cpu": self.hub.sys_info.cpu_name,
                    "acpi_connected": self.hub.acpi.is_connected(),
                    "smu_status": self.hub.smu().status().label(),
                    "smu_info": self.hub.smu().info_summary(),
                    "is_admin": self.hub.is_admin,
                })),
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 2. TuningModule (profiles, APU TDP, PawnIO SMU CO/Temp, fan curves, battery limit, GPU/VRAM)
    // ------------------------------------------------------------------
    struct TuningModule {
        hub: Arc<Z13Hub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for TuningModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "tuning".into(),
                name: "Portable Power & Thermal Tuning".into(),
                category: "Hardware / Power".into(),
                version: "0.2.0".into(),
                description: "ASUS ATKACPI Silent/Balanced/Turbo profiles, APU SPL/sPPT/fPPT TDP, PawnIO Strix Halo SMU Curve Optimizer & thermal cap, 8-pt fan curves, battery charge cap, GPU mode, and unified VRAM allocation.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "profiles".into(),
                "apu_tdp".into(),
                "apu_smu".into(),
                "fan_curves".into(),
                "battery_limit".into(),
                "gpu_mode".into(),
                "vram_alloc".into(),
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
            if role == SlotRole::Active && self.hub.acpi.is_connected() {
                let lim = {
                    let c = self.hub.cfg.lock();
                    if c.charge_full_once { 100 } else { c.charge_limit }
                };
                let _ = self.hub.acpi.set_battery_limit(lim);
            }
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
                    let vram = self.hub.acpi.get_vram_config();
                    let gpu_eco_state = if self.hub.gpu_eco_supported {
                        self.hub.acpi.get_gpu_eco()
                    } else {
                        None
                    };
                    let snap = self.hub.sensors.lock();
                    let pm = self.hub.pm_table.lock();
                    let smu_st = self.hub.smu().status();
                    Ok(json!({
                        "active_mode": c.active_mode.key(),
                        "active_label": c.active_mode.label(),
                        "profile": p,
                        "min_watts": MIN_WATTS,
                        "max_watts": MAX_WATTS,
                        "ryzen_backend": smu_st.label(),
                        "smu_status": smu_st.label(),
                        "smu_connected": smu_st == smu::PawnStatus::Connected,
                        "smu_info": self.hub.smu().info_summary(),
                        "pm_table": Z13Hub::pm_table_json(&pm),
                        "charge_limit": c.charge_limit,
                        "charge_full_once": c.charge_full_once,
                        "mode_on_battery": c.mode_on_battery.key(),
                        "mode_on_usbc": c.mode_on_usbc.key(),
                        "mode_on_barrel": c.mode_on_barrel.key(),
                        "separate_usbc_profile": c.separate_usbc_profile,
                        "gpu_mode": c.gpu_mode.key(),
                        "gpu_eco_supported": self.hub.gpu_eco_supported,
                        "gpu_eco_active": gpu_eco_state,
                        "gpu_mux_supported": self.hub.gpu_mux_supported,
                        "vram_config": vram,
                        "power_source": snap.power_source.key(),
                        "battery_percent": snap.battery_percent,
                        "battery_rate_w": snap.battery_rate_w,
                        "charging": snap.charging,
                        "acpi_connected": self.hub.acpi.is_connected(),
                        "is_admin": self.hub.is_admin,
                    }))
                }
                "tuning.set_mode" => {
                    let m = params
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("balanced");
                    let mode = PerformanceMode::parse(m)
                        .ok_or_else(|| format!("unknown mode '{m}' (silent|balanced|turbo)"))?;
                    Ok(self.hub.apply_mode(mode))
                }
                "tuning.set_tdp" => {
                    let (cur_spl, cur_sppt, cur_fppt, mode) = {
                        let c = self.hub.cfg.lock();
                        let p = c.profile(c.active_mode);
                        (p.spl_watts, p.sppt_watts, p.fppt_watts, c.active_mode)
                    };
                    let raw_spl = params
                        .get("spl_watts")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(cur_spl as u64) as u32;
                    let raw_sppt = params
                        .get("sppt_watts")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(cur_sppt as u64) as u32;
                    let raw_fppt = params
                        .get("fppt_watts")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(cur_fppt as u64) as u32;
                    let (spl, sppt, fppt) = clamp_tdp_triplet(raw_spl, raw_sppt, raw_fppt);
                    let ok = self.hub.acpi.set_ppt_limits(spl, sppt, fppt);
                    {
                        let mut c = self.hub.cfg.lock();
                        let p = c.profile_mut(mode);
                        p.apply_power = true;
                        p.spl_watts = spl;
                        p.sppt_watts = sppt;
                        p.fppt_watts = fppt;
                        let _ = c.save();
                    }
                    Ok(json!({
                        "ok": ok,
                        "mode": mode.key(),
                        "spl_watts": spl,
                        "sppt_watts": sppt,
                        "fppt_watts": fppt,
                    }))
                }
                "tuning.set_smu" => {
                    let (mode, apply_smu, cpu_uv, igpu_uv, temp_lim) = {
                        let mut c = self.hub.cfg.lock();
                        let m = c.active_mode;
                        let p = c.profile_mut(m);
                        if let Some(a) = params.get("apply_smu").and_then(|v| v.as_bool()) {
                            p.apply_smu = a;
                        } else {
                            p.apply_smu = true;
                        }
                        if let Some(v) = params.get("cpu_undervolt").and_then(|v| v.as_i64()) {
                            p.cpu_undervolt = clamp_cpu_undervolt(v as i32);
                        }
                        if let Some(v) = params.get("igpu_undervolt").and_then(|v| v.as_i64()) {
                            p.igpu_undervolt = clamp_igpu_undervolt(v as i32);
                        }
                        if let Some(v) = params.get("cpu_temp_limit").and_then(|v| v.as_u64()) {
                            p.cpu_temp_limit = clamp_temp_limit(v as u32);
                        }
                        let snap = (
                            m,
                            p.apply_smu,
                            p.cpu_undervolt,
                            p.igpu_undervolt,
                            p.cpu_temp_limit,
                        );
                        let _ = c.save();
                        snap
                    };
                    let connected = self.hub.smu().status() == smu::PawnStatus::Connected;
                    let mut applied = Vec::new();
                    if connected && apply_smu {
                        let co_res = self.hub.smu().set_co_all(cpu_uv);
                        let gx_res = self.hub.smu().set_co_gfx(igpu_uv);
                        let tm_res = self.hub.smu().set_temp_limit(temp_lim);
                        applied.push(format!("CO_CPU={cpu_uv}({co_res:?})"));
                        applied.push(format!("CO_iGPU={igpu_uv}({gx_res:?})"));
                        applied.push(format!("Temp={temp_lim}°C({tm_res:?})"));
                    }
                    Ok(json!({
                        "ok": connected,
                        "mode": mode.key(),
                        "apply_smu": apply_smu,
                        "cpu_undervolt": cpu_uv,
                        "igpu_undervolt": igpu_uv,
                        "cpu_temp_limit": temp_lim,
                        "smu_status": self.hub.smu().status().label(),
                        "smu_connected": connected,
                        "applied": applied,
                    }))
                }
                "tuning.smu_reconnect" => {
                    let st = self.hub.smu().try_connect();
                    Ok(json!({
                        "connected": st == smu::PawnStatus::Connected,
                        "smu_status": st.label(),
                        "smu_info": self.hub.smu().info_summary(),
                    }))
                }
                "tuning.get_fan_curves" => {
                    let c = self.hub.cfg.lock();
                    let p = c.profile(c.active_mode);
                    Ok(json!({
                        "cpu": p.cpu_fan,
                        "gpu": p.gpu_fan,
                        "apply_fans": p.apply_fans,
                    }))
                }
                "tuning.set_fan_curve" => {
                    let fan_key = params.get("fan").and_then(|v| v.as_str()).unwrap_or("cpu");
                    let fan = match fan_key.to_ascii_lowercase().as_str() {
                        "gpu" => AsusFan::Gpu,
                        "mid" => AsusFan::Mid,
                        _ => AsusFan::Cpu,
                    };
                    let mut curve: FanCurve = serde_json::from_value(
                        params
                            .get("curve")
                            .cloned()
                            .ok_or_else(|| "missing 'curve'".to_string())?,
                    )
                    .map_err(|e| format!("invalid fan curve: {e}"))?;
                    curve.normalize(false);
                    let res = self.hub.acpi.set_fan_curve(fan, &curve);
                    {
                        let mut c = self.hub.cfg.lock();
                        let mode = c.active_mode;
                        let p = c.profile_mut(mode);
                        p.apply_fans = true;
                        match fan {
                            AsusFan::Gpu => p.gpu_fan = curve.clone(),
                            _ => p.cpu_fan = curve.clone(),
                        }
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": res == 1, "acpi_result": res, "fan": fan_key, "curve": curve }))
                }
                "tuning.restore_fans" => {
                    let mode = {
                        let mut c = self.hub.cfg.lock();
                        let m = c.active_mode;
                        let p = c.profile_mut(m);
                        p.apply_fans = false;
                        p.cpu_fan = FanCurve::default_cpu(m);
                        p.gpu_fan = FanCurve::default_gpu(m);
                        let _ = c.save();
                        m
                    };
                    let r_mode = self.hub.acpi.set_performance_mode(mode);
                    Ok(json!({ "ok": r_mode == 1, "mode": mode.key() }))
                }
                "tuning.set_battery_limit" => {
                    let full_once = params.get("charge_full_once").and_then(|v| v.as_bool());
                    let limit_opt = params.get("limit").and_then(|v| v.as_u64());
                    let (eff_limit, saved_limit, saved_once) = {
                        let mut c = self.hub.cfg.lock();
                        if let Some(l) = limit_opt {
                            c.charge_limit = clamp_battery_limit(l as u8);
                        }
                        if let Some(fo) = full_once {
                            c.charge_full_once = fo;
                        }
                        let _ = c.save();
                        let eff = if c.charge_full_once { 100 } else { c.charge_limit };
                        (eff, c.charge_limit, c.charge_full_once)
                    };
                    let res = self.hub.acpi.set_battery_limit(eff_limit);
                    Ok(json!({
                        "ok": res == 1,
                        "applied_limit": eff_limit,
                        "charge_limit": saved_limit,
                        "charge_full_once": saved_once,
                    }))
                }
                "tuning.set_gpu_mode" => {
                    let raw = params
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing 'mode' (eco|standard|optimized)".to_string())?;
                    let mode = GpuMode::parse(raw)
                        .ok_or_else(|| format!("unknown gpu mode '{raw}' (eco|standard|optimized)"))?;
                    let mut acpi_res: Option<i32> = None;
                    if self.hub.gpu_eco_supported {
                        let want_eco = match mode {
                            GpuMode::Eco => true,
                            GpuMode::Standard => false,
                            GpuMode::Optimized => {
                                self.hub.sensors.lock().power_source == PowerSource::Battery
                            }
                        };
                        acpi_res = Some(self.hub.acpi.set_gpu_eco(want_eco));
                    }
                    {
                        let mut c = self.hub.cfg.lock();
                        c.gpu_mode = mode;
                        let _ = c.save();
                    }
                    Ok(json!({
                        "ok": true,
                        "gpu_mode": mode.key(),
                        "gpu_eco_supported": self.hub.gpu_eco_supported,
                        "acpi_result": acpi_res,
                        "note": if self.hub.gpu_eco_supported {
                            "Applied via ASUS ACPI GPU Eco toggle"
                        } else {
                            "Unified APU platform — preference saved (no discrete dGPU Eco MUX)"
                        },
                    }))
                }
                "tuning.set_vram" => {
                    let raw_val = params
                        .get("raw_value")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'raw_value'".to_string())? as u32;
                    let vcfg = self
                        .hub
                        .acpi
                        .get_vram_config()
                        .ok_or_else(|| "VRAM allocation not supported by BIOS".to_string())?;
                    let res = self.hub.acpi.set_vram_mem(raw_val, vcfg.uses_dynamic_vram_mem);
                    Ok(json!({
                        "ok": res == 1,
                        "raw_value": raw_val,
                        "dynamic": vcfg.uses_dynamic_vram_mem,
                        "reboot_required": true,
                    }))
                }
                "tuning.set_power_auto_profiles" => {
                    let mut c = self.hub.cfg.lock();
                    if let Some(m) = params
                        .get("mode_on_battery")
                        .and_then(|v| v.as_str())
                        .and_then(PerformanceMode::parse)
                    {
                        c.mode_on_battery = m;
                    }
                    if let Some(m) = params
                        .get("mode_on_usbc")
                        .and_then(|v| v.as_str())
                        .and_then(PerformanceMode::parse)
                    {
                        c.mode_on_usbc = m;
                    }
                    if let Some(m) = params
                        .get("mode_on_barrel")
                        .and_then(|v| v.as_str())
                        .and_then(PerformanceMode::parse)
                    {
                        c.mode_on_barrel = m;
                    }
                    if let Some(s) = params
                        .get("separate_usbc_profile")
                        .and_then(|v| v.as_bool())
                    {
                        c.separate_usbc_profile = s;
                    }
                    let _ = c.save();
                    Ok(json!({
                        "mode_on_battery": c.mode_on_battery.key(),
                        "mode_on_usbc": c.mode_on_usbc.key(),
                        "mode_on_barrel": c.mode_on_barrel.key(),
                        "separate_usbc_profile": c.separate_usbc_profile,
                    }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 3. AvModule (display Hz + overdrive + Solo Panel Power-Off — NO TV wake!)
    // ------------------------------------------------------------------
    struct AvModule {
        hub: Arc<Z13Hub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl AvModule {
        fn auto_panel_off_json(&self) -> Value {
            let c = self.hub.cfg.lock();
            let win_ac = power::read_windows_display_timeout_secs(true);
            let effective = power::compute_effective_idle_trigger_secs(
                c.auto_panel_off_timeout_secs,
                win_ac,
            );
            let idle = power::user_idle_secs();
            json!({
                "enabled": c.auto_panel_off_on_ac_idle,
                "active": self.hub.auto_idle_panel_off.load(Ordering::Relaxed),
                "timeout_secs": c.auto_panel_off_timeout_secs,
                "dim_rgb": c.auto_panel_off_dim_rgb,
                "windows_ac_timeout_secs": win_ac,
                "effective_trigger_secs": effective,
                "idle_secs": idle,
            })
        }
    }

    impl HrpcModule for AvModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "av".into(),
                name: "Display Refresh, Overdrive & Panel Power".into(),
                category: "AV / Display".into(),
                version: "0.2.0".into(),
                description: "Built-in panel refresh rate presets, auto-Hz on battery, ASUS panel overdrive, and zero-suspend Solo Panel Power-Off via Virtual Display Driver.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "display_hz".into(),
                "display_overdrive".into(),
                "panel_power_off".into(),
                "ai_headless".into(),
                "auto_panel_off".into(),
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
            let _ = self.hub.exit_ai_headless();
            let _ = display::cancel_display_off_guard_sync(Duration::from_millis(1500));
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            let _ = self.hub.exit_ai_headless();
            let _ = display::cancel_display_off_guard_sync(Duration::from_millis(1500));
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "av.status" => {
                    let info = display::find_internal_display();
                    *self.hub.display.lock() = info.clone();
                    let b = display::query_builtin_display_state();
                    let (auto_refresh_rate, od_state) = {
                        let c = self.hub.cfg.lock();
                        let od = if self.hub.overdrive_supported {
                            self.hub.acpi.get_overdrive()
                        } else {
                            c.overdrive
                        };
                        (c.auto_refresh_rate, od)
                    };
                    Ok(json!({
                        "display": info.map(|d| json!({
                            "gdi_name": d.gdi_name,
                            "friendly_name": d.friendly_name,
                            "current_hz": d.current_hz,
                            "min_hz": d.min_hz(),
                            "max_hz": d.max_hz(),
                            "available_hz": d.available_hz,
                            "width": d.width,
                            "height": d.height,
                        })),
                        "builtin_display": {
                            "has_internal": b.has_internal,
                            "internal_active": b.internal_active,
                            "external_connected": b.external_connected,
                            "external_active": b.external_active,
                            "external_count": b.external_count,
                            "internal_name": b.internal_name,
                            "vdd_backend": b.vdd_backend.key(),
                            "vdd_label": b.vdd_backend.label(),
                            "vdd_ready": b.vdd_backend.is_available(),
                            "powered_off": display::is_display_powered_off(),
                        },
                        "auto_refresh_rate": auto_refresh_rate,
                        "overdrive_supported": self.hub.overdrive_supported,
                        "overdrive": od_state,
                        "ai_headless": self.hub.ai_headless.load(Ordering::Relaxed),
                        "auto_panel_off": self.auto_panel_off_json(),
                    }))
                }
                "av.toggle_hz" => {
                    let info = display::find_internal_display()
                        .ok_or_else(|| "no internal display found".to_string())?;
                    let target = if info.current_hz <= 65 && info.max_hz() > 65 {
                        info.max_hz()
                    } else {
                        info.min_hz()
                    };
                    let ok = display::set_refresh_rate(&info.gdi_name, target);
                    *self.hub.display.lock() = display::find_internal_display();
                    Ok(json!({ "ok": ok, "target_hz": target }))
                }
                "av.set_hz" => {
                    let hz = params
                        .get("hz")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'hz'".to_string())? as u32;
                    let info = display::find_internal_display()
                        .ok_or_else(|| "no internal display found".to_string())?;
                    let ok = display::set_refresh_rate(&info.gdi_name, hz);
                    *self.hub.display.lock() = display::find_internal_display();
                    Ok(json!({ "ok": ok, "target_hz": hz }))
                }
                "av.panel_off" => {
                    let msg = display::set_internal_display_enabled(false)?;
                    Ok(json!({ "ok": true, "enabled": false, "message": msg }))
                }
                "av.panel_on" => {
                    let msg = display::set_internal_display_enabled(true)?;
                    Ok(json!({ "ok": true, "enabled": true, "message": msg }))
                }
                "av.toggle_panel" => {
                    let st = display::query_builtin_display_state();
                    let want_on = display::is_display_powered_off() || !st.internal_active;
                    let msg = display::set_internal_display_enabled(want_on)?;
                    Ok(json!({ "ok": true, "enabled": want_on, "message": msg }))
                }
                "av.ai_headless_enter" => {
                    let dim_rgb = params
                        .get("dim_rgb")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    self.hub.enter_ai_headless(dim_rgb)
                }
                "av.ai_headless_exit" => self.hub.exit_ai_headless(),
                "av.ai_headless_status" => {
                    let b = display::query_builtin_display_state();
                    Ok(json!({
                        "ok": true,
                        "ai_headless": self.hub.ai_headless.load(Ordering::Relaxed),
                        "powered_off": display::is_display_powered_off(),
                        "internal_active": b.internal_active,
                        "vdd_ready": b.vdd_backend.is_available(),
                        "vdd_label": b.vdd_backend.label(),
                        "keep_awake": self.hub.keep_awake.load(Ordering::Relaxed),
                        "keep_awake_display_required": self.hub.keep_awake_display.load(Ordering::Relaxed),
                        "auto_panel_off": self.auto_panel_off_json(),
                    }))
                }
                "av.set_auto_panel_off" => {
                    {
                        let mut c = self.hub.cfg.lock();
                        if let Some(en) = params.get("enabled").and_then(|v| v.as_bool()) {
                            c.auto_panel_off_on_ac_idle = en;
                        }
                        if let Some(secs) = params.get("timeout_secs").and_then(|v| v.as_u64()) {
                            c.auto_panel_off_timeout_secs = if secs == 0 {
                                0
                            } else {
                                (secs as u32).clamp(30, 7200)
                            };
                        }
                        if let Some(dim) = params.get("dim_rgb").and_then(|v| v.as_bool()) {
                            c.auto_panel_off_dim_rgb = dim;
                        }
                        let _ = c.save();
                    }
                    Ok(json!({
                        "ok": true,
                        "auto_panel_off": self.auto_panel_off_json(),
                    }))
                }
                "av.set_overdrive" => {
                    let enabled = params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .ok_or_else(|| "missing 'enabled'".to_string())?;
                    let res = self.hub.acpi.set_overdrive(enabled);
                    {
                        let mut c = self.hub.cfg.lock();
                        c.overdrive = enabled;
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": res == 1, "overdrive": enabled }))
                }
                "av.set_auto_hz" => {
                    let enabled = params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .ok_or_else(|| "missing 'enabled'".to_string())?;
                    {
                        let mut c = self.hub.cfg.lock();
                        c.auto_refresh_rate = enabled;
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": true, "auto_refresh_rate": enabled }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 4. SurfacesModule (Keyboard & Rear RGB + Overlapped HID Hotkeys — exclusive_hardware: true)
    // ------------------------------------------------------------------
    struct SurfacesModule {
        hub: Arc<Z13Hub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        lease_held: AtomicBool,
        hotkey_stop: Mutex<Option<Arc<AtomicBool>>>,
        hotkey_threads: Mutex<Vec<JoinHandle<()>>>,
        sync_stop: Mutex<Option<Arc<AtomicBool>>>,
        sync_thread: Mutex<Option<JoinHandle<()>>>,
        sync_receiving: Arc<AtomicBool>,
    }

    impl SurfacesModule {
        fn stop_surface_sync(&self) {
            if let Some(s) = self.sync_stop.lock().take() {
                s.store(true, Ordering::SeqCst);
            }
            if let Some(h) = self.sync_thread.lock().take() {
                let _ = h.join();
            }
            self.sync_receiving.store(false, Ordering::Relaxed);
        }

        fn refresh_surface_sync(&self) {
            self.stop_surface_sync();
            if *self.role.lock() != SlotRole::Active || !self.running.load(Ordering::Relaxed) {
                return;
            }
            let (want_kb, want_rear) = {
                let c = self.hub.cfg.lock();
                (
                    c.aura_mode == AuraMode::SurfaceSync,
                    c.rear_mode == AuraMode::SurfaceSync,
                )
            };
            if !want_kb && !want_rear {
                return;
            }

            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            let receiving = Arc::clone(&self.sync_receiving);
            if let Ok(h) = std::thread::Builder::new()
                .name("hrpc-z13-sync".into())
                .spawn(move || {
                    let rx = match hrpc_core::surface_sync::SurfaceSyncReceiver::bind(
                        hrpc_proto::SURFACE_SYNC_PORT,
                    ) {
                        Ok(r) => r,
                        Err(_) => return,
                    };
                    let mut session = hid::LiveAuraSession::open();
                    let mut last_kb: Option<[u8; 3]> = None;
                    let mut last_rear: Option<[u8; 3]> = None;
                    let mut last_write = Instant::now() - Duration::from_secs(1);
                    let mut last_rx = Instant::now();
                    let mut fell_back = false;

                    while !stop_bg.load(Ordering::Relaxed) {
                        let (kb_on, rear_on, fb_kb, fb_rear) = {
                            let c = hub.cfg.lock();
                            (
                                c.aura_mode == AuraMode::SurfaceSync,
                                c.rear_mode == AuraMode::SurfaceSync,
                                c.aura_color1,
                                c.rear_color,
                            )
                        };
                        if !kb_on && !rear_on {
                            break;
                        }
                        if hub.headless_rgb_dimmed.load(Ordering::Relaxed) {
                            let _ = rx.recv_latest();
                            last_kb = None;
                            last_rear = None;
                            std::thread::sleep(Duration::from_millis(120));
                            continue;
                        }
                        if let Some(frame) = rx.recv_latest() {
                            last_rx = Instant::now();
                            fell_back = false;
                            receiving.store(frame.is_active(), Ordering::Relaxed);
                            if last_write.elapsed() < Duration::from_millis(100) {
                                continue;
                            }
                            let (kb_rgb, rear_rgb) = frame.sample_dual_zones();
                            let send_kb = if kb_on
                                && last_kb.is_none_or(|p| {
                                    p[0].abs_diff(kb_rgb[0]) >= 4
                                        || p[1].abs_diff(kb_rgb[1]) >= 4
                                        || p[2].abs_diff(kb_rgb[2]) >= 4
                                }) {
                                Some(kb_rgb)
                            } else {
                                None
                            };
                            let send_rear = if rear_on
                                && last_rear.is_none_or(|p| {
                                    p[0].abs_diff(rear_rgb[0]) >= 4
                                        || p[1].abs_diff(rear_rgb[1]) >= 4
                                        || p[2].abs_diff(rear_rgb[2]) >= 4
                                }) {
                                Some(rear_rgb)
                            } else {
                                None
                            };
                            if send_kb.is_some() || send_rear.is_some() {
                                session.set_live_colors(send_kb, send_rear);
                                if let Some(k) = send_kb {
                                    last_kb = Some(k);
                                }
                                if let Some(r) = send_rear {
                                    last_rear = Some(r);
                                }
                                last_write = Instant::now();
                            }
                        } else if !fell_back && last_rx.elapsed() > Duration::from_millis(3500) {
                            receiving.store(false, Ordering::Relaxed);
                            session.set_live_colors(
                                kb_on.then_some(fb_kb),
                                rear_on.then_some(fb_rear),
                            );
                            if kb_on {
                                last_kb = Some(fb_kb);
                            }
                            if rear_on {
                                last_rear = Some(fb_rear);
                            }
                            fell_back = true;
                        }
                    }
                    receiving.store(false, Ordering::Relaxed);
                })
            {
                *self.sync_stop.lock() = Some(stop);
                *self.sync_thread.lock() = Some(h);
            }
        }

        fn acquire_hid(&self) {
            if self.lease_held.swap(true, Ordering::SeqCst) {
                return;
            }
            let _ = hid::init_hid();
            let c = self.hub.cfg.lock().clone();
            let _ = hid::set_keyboard_brightness(c.keyboard_brightness);
            let _ = hid::apply_keyboard_aura(c.aura_mode, c.aura_speed, c.aura_color1, c.aura_color2);
            let _ = hid::apply_rear_window_aura(c.rear_mode, c.aura_speed, c.rear_color);
            let _ = hid::apply_aura_power(&c.aura_power);

            let stop = Arc::new(AtomicBool::new(false));
            let (tx, rx) = crossbeam_channel::unbounded::<HidEvent>();
            let mut threads = Vec::new();
            if let Some(lh) = hid::spawn_input_listener(tx, Arc::clone(&stop)) {
                threads.push(lh);
            }
            let stop_disp = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            if let Ok(dh) = std::thread::Builder::new()
                .name("hrpc-z13-hotkeys".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    while !stop_disp.load(Ordering::Relaxed) {
                        let Ok(ev) = rx.recv_timeout(Duration::from_millis(250)) else {
                            continue;
                        };
                        match ev {
                            HidEvent::Z13SideButton => {
                                let act = hub.cfg.lock().side_button_action;
                                match act {
                                    SideButtonAction::ToggleWindow => hub.toggle_glass_ui(),
                                    SideButtonAction::CyclePerformance => hub.cycle_mode(),
                                    SideButtonAction::ToggleRefreshRate => hub.toggle_refresh_rate(),
                                    SideButtonAction::ToggleBuiltInDisplay => {
                                        let st = display::query_builtin_display_state();
                                        let want_on =
                                            display::is_display_powered_off() || !st.internal_active;
                                        let _ = display::set_internal_display_enabled(want_on);
                                    }
                                    SideButtonAction::ToggleBacklight => {
                                        let next = {
                                            let mut c = hub.cfg.lock();
                                            c.keyboard_brightness = (c.keyboard_brightness + 1) % 4;
                                            let _ = c.save();
                                            c.keyboard_brightness
                                        };
                                        let _ = hid::set_keyboard_brightness(next);
                                    }
                                    SideButtonAction::None => {}
                                }
                            }
                            HidEvent::CyclePerformance => hub.cycle_mode(),
                            HidEvent::CycleBacklight => {
                                let next = {
                                    let mut c = hub.cfg.lock();
                                    c.keyboard_brightness = (c.keyboard_brightness + 1) % 4;
                                    let _ = c.save();
                                    c.keyboard_brightness
                                };
                                let _ = hid::set_keyboard_brightness(next);
                            }
                            HidEvent::BacklightUp => {
                                let next = {
                                    let mut c = hub.cfg.lock();
                                    c.keyboard_brightness = c.keyboard_brightness.saturating_add(1).min(3);
                                    let _ = c.save();
                                    c.keyboard_brightness
                                };
                                let _ = hid::set_keyboard_brightness(next);
                            }
                            HidEvent::BacklightDown => {
                                let next = {
                                    let mut c = hub.cfg.lock();
                                    c.keyboard_brightness = c.keyboard_brightness.saturating_sub(1);
                                    let _ = c.save();
                                    c.keyboard_brightness
                                };
                                let _ = hid::set_keyboard_brightness(next);
                            }
                            HidEvent::CycleAuraMode => {
                                let (mode, speed, c1, c2) = {
                                    let mut c = hub.cfg.lock();
                                    let idx = AuraMode::ALL
                                        .iter()
                                        .position(|&m| m == c.aura_mode)
                                        .unwrap_or(0);
                                    c.aura_mode = AuraMode::ALL[(idx + 1) % AuraMode::ALL.len()];
                                    let _ = c.save();
                                    (c.aura_mode, c.aura_speed, c.aura_color1, c.aura_color2)
                                };
                                let _ = hid::apply_keyboard_aura(mode, speed, c1, c2);
                            }
                            HidEvent::ToggleFnLock => {
                                let next = {
                                    let mut c = hub.cfg.lock();
                                    c.fn_lock = !c.fn_lock;
                                    let _ = c.save();
                                    c.fn_lock
                                };
                                let _ = hub.acpi.set_fn_lock(next);
                            }
                            HidEvent::TabletModeChanged | HidEvent::RawKey(_) => {}
                        }
                    }
                })
            {
                threads.push(dh);
            }
            *self.hotkey_stop.lock() = Some(stop);
            *self.hotkey_threads.lock() = threads;
            self.refresh_surface_sync();
        }

        fn release_hid(&self) {
            self.stop_surface_sync();
            if let Some(s) = self.hotkey_stop.lock().take() {
                s.store(true, Ordering::SeqCst);
            }
            let threads: Vec<JoinHandle<()>> = self.hotkey_threads.lock().drain(..).collect();
            for h in threads {
                let _ = h.join();
            }
            self.lease_held.store(false, Ordering::SeqCst);
        }
    }

    impl HrpcModule for SurfacesModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "surfaces".into(),
                name: "ASUS Surfaces".into(),
                category: "Lighting / Displays".into(),
                version: "0.2.0".into(),
                description: "ASUS lighting protocol controller for detachable keyboard RGB, rear chassis illumination, hardware Fn/side hotkeys, and status LED.".into(),
                exclusive_hardware: true,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "keyboard_rgb".into(),
                "rear_rgb".into(),
                "side_button".into(),
                "surface_sync_rx".into(),
            ]
        }
        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Standby {
                ModuleState::Standby
            } else if self.lease_held.load(Ordering::Relaxed) {
                ModuleState::Active
            } else {
                ModuleState::Degraded
            }
        }
        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            if role == SlotRole::Active {
                self.acquire_hid();
            } else {
                self.release_hid();
            }
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            self.release_hid();
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            if self.running.load(Ordering::Relaxed) {
                self.acquire_hid();
            }
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.release_hid();
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "surfaces.status" => {
                    let (kb_eps, rear_eps) = hid::detect_counts();
                    let c = self.hub.cfg.lock();
                    let sync_active =
                        c.aura_mode == AuraMode::SurfaceSync || c.rear_mode == AuraMode::SurfaceSync;
                    Ok(json!({
                        "keyboard_detected": kb_eps > 0,
                        "rear_detected": rear_eps > 0,
                        "hotkeys_active": self.lease_held.load(Ordering::Relaxed),
                        "side_button_action": c.side_button_action.key(),
                        "side_button_label": c.side_button_action.label(),
                        "keyboard_brightness": c.keyboard_brightness,
                        "aura_mode": c.aura_mode.key(),
                        "aura_speed": c.aura_speed.label(),
                        "aura_color1": c.aura_color1,
                        "aura_color2": c.aura_color2,
                        "rear_mode": c.rear_mode.key(),
                        "rear_color": c.rear_color,
                        "aura": {
                            "mode": c.aura_mode.key(),
                            "speed": c.aura_speed.label(),
                            "color1": c.aura_color1,
                            "color2": c.aura_color2,
                        },
                        "available_aura_modes": AuraMode::ALL.iter().map(|m| m.key()).collect::<Vec<_>>(),
                        "surface_sync": {
                            "role": "subscriber",
                            "active": sync_active,
                            "receiving": self.sync_receiving.load(Ordering::Relaxed),
                            "port": hrpc_proto::SURFACE_SYNC_PORT,
                            "multicast": format!("239.255.74.72:{}", hrpc_proto::SURFACE_SYNC_PORT),
                        },
                        "aura_power": c.aura_power,
                        "fn_lock": c.fn_lock,
                        "boot_sound": c.boot_sound,
                        "status_led": c.status_led,
                    }))
                }
                "surfaces.set_side_button" => {
                    let raw = params
                        .get("action")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing 'action'".to_string())?;
                    let action = SideButtonAction::parse(raw)
                        .ok_or_else(|| format!("unknown side button action '{raw}'"))?;
                    {
                        let mut c = self.hub.cfg.lock();
                        c.side_button_action = action;
                        let _ = c.save();
                    }
                    Ok(json!({
                        "ok": true,
                        "side_button_action": action.key(),
                        "side_button_label": action.label(),
                    }))
                }
                "surfaces.set_keyboard_brightness" => {
                    let level = params
                        .get("level")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'level' (0..=3)".to_string())?
                        .min(3) as u8;
                    let eps = hid::set_keyboard_brightness(level);
                    {
                        let mut c = self.hub.cfg.lock();
                        c.keyboard_brightness = level;
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": true, "level": level, "endpoints": eps }))
                }
                "surfaces.set_keyboard_rgb" => {
                    let (mode, speed, color1, color2) = {
                        let mut c = self.hub.cfg.lock();
                        if let Some(m) = params
                            .get("mode")
                            .and_then(|v| v.as_str())
                            .and_then(AuraMode::parse)
                        {
                            c.aura_mode = m;
                        }
                        if let Some(s) = params
                            .get("speed")
                            .and_then(|v| v.as_str())
                            .and_then(AuraSpeed::parse)
                        {
                            c.aura_speed = s;
                        }
                        if let Some(arr) = params.get("color1").and_then(|v| v.as_array())
                            && arr.len() == 3
                        {
                            c.aura_color1 = [
                                arr[0].as_u64().unwrap_or(0).min(255) as u8,
                                arr[1].as_u64().unwrap_or(0).min(255) as u8,
                                arr[2].as_u64().unwrap_or(0).min(255) as u8,
                            ];
                        }
                        if let Some(arr) = params.get("color2").and_then(|v| v.as_array())
                            && arr.len() == 3
                        {
                            c.aura_color2 = [
                                arr[0].as_u64().unwrap_or(0).min(255) as u8,
                                arr[1].as_u64().unwrap_or(0).min(255) as u8,
                                arr[2].as_u64().unwrap_or(0).min(255) as u8,
                            ];
                        }
                        let _ = c.save();
                        (c.aura_mode, c.aura_speed, c.aura_color1, c.aura_color2)
                    };
                    let eps = if mode == AuraMode::SurfaceSync {
                        0
                    } else {
                        hid::apply_keyboard_aura(mode, speed, color1, color2)
                    };
                    self.refresh_surface_sync();
                    Ok(json!({
                        "ok": true,
                        "mode": mode.key(),
                        "speed": speed.label(),
                        "color1": color1,
                        "color2": color2,
                        "endpoints": eps,
                    }))
                }
                "surfaces.set_aura" => {
                    let (mode, speed, color1, color2, rear_color) = {
                        let mut c = self.hub.cfg.lock();
                        if let Some(m) = params
                            .get("mode")
                            .and_then(|v| v.as_str())
                            .and_then(AuraMode::parse)
                        {
                            c.aura_mode = m;
                            c.rear_mode = m;
                        }
                        if let Some(s) = params
                            .get("speed")
                            .and_then(|v| v.as_str())
                            .and_then(AuraSpeed::parse)
                        {
                            c.aura_speed = s;
                        }
                        let col_val = params.get("color1").or_else(|| params.get("color"));
                        if let Some(arr) = col_val.and_then(|v| v.as_array())
                            && arr.len() >= 3
                        {
                            let rgb = [
                                arr[0].as_u64().unwrap_or(0).min(255) as u8,
                                arr[1].as_u64().unwrap_or(0).min(255) as u8,
                                arr[2].as_u64().unwrap_or(0).min(255) as u8,
                            ];
                            c.aura_color1 = rgb;
                            c.rear_color = rgb;
                        }
                        if let Some(arr) = params.get("color2").and_then(|v| v.as_array())
                            && arr.len() >= 3
                        {
                            c.aura_color2 = [
                                arr[0].as_u64().unwrap_or(0).min(255) as u8,
                                arr[1].as_u64().unwrap_or(0).min(255) as u8,
                                arr[2].as_u64().unwrap_or(0).min(255) as u8,
                            ];
                        }
                        let _ = c.save();
                        (c.aura_mode, c.aura_speed, c.aura_color1, c.aura_color2, c.rear_color)
                    };
                    let mut eps = 0usize;
                    if mode != AuraMode::SurfaceSync {
                        eps += hid::apply_keyboard_aura(mode, speed, color1, color2);
                        eps += hid::apply_rear_window_aura(mode, speed, rear_color);
                    }
                    self.refresh_surface_sync();
                    Ok(json!({
                        "ok": true,
                        "mode": mode.key(),
                        "speed": speed.label(),
                        "endpoints": eps,
                    }))
                }
                "surfaces.set_rear_rgb" => {
                    let (mode, speed, color) = {
                        let mut c = self.hub.cfg.lock();
                        if let Some(m) = params
                            .get("mode")
                            .and_then(|v| v.as_str())
                            .and_then(AuraMode::parse)
                        {
                            c.rear_mode = m;
                        }
                        if let Some(s) = params
                            .get("speed")
                            .and_then(|v| v.as_str())
                            .and_then(AuraSpeed::parse)
                        {
                            c.aura_speed = s;
                        }
                        if let Some(arr) = params.get("color").and_then(|v| v.as_array())
                            && arr.len() == 3
                        {
                            c.rear_color = [
                                arr[0].as_u64().unwrap_or(0).min(255) as u8,
                                arr[1].as_u64().unwrap_or(0).min(255) as u8,
                                arr[2].as_u64().unwrap_or(0).min(255) as u8,
                            ];
                        }
                        let _ = c.save();
                        (c.rear_mode, c.aura_speed, c.rear_color)
                    };
                    let eps = if mode == AuraMode::SurfaceSync {
                        0
                    } else {
                        hid::apply_rear_window_aura(mode, speed, color)
                    };
                    self.refresh_surface_sync();
                    Ok(json!({
                        "ok": true,
                        "mode": mode.key(),
                        "color": color,
                        "endpoints": eps,
                    }))
                }
                "surfaces.set_aura_power" => {
                    let next: AuraPowerConfig = serde_json::from_value(params)
                        .map_err(|e| format!("invalid aura_power: {e}"))?;
                    let eps = hid::apply_aura_power(&next);
                    {
                        let mut c = self.hub.cfg.lock();
                        c.aura_power = next.clone();
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": true, "endpoints": eps, "aura_power": next }))
                }
                "surfaces.set_device_toggles" => {
                    let mut c = self.hub.cfg.lock();
                    if let Some(v) = params.get("fn_lock").and_then(|x| x.as_bool()) {
                        let _ = self.hub.acpi.set_fn_lock(v);
                        c.fn_lock = v;
                    }
                    if let Some(v) = params.get("boot_sound").and_then(|x| x.as_bool()) {
                        let _ = self.hub.acpi.set_boot_sound(v);
                        c.boot_sound = v;
                    }
                    if let Some(v) = params.get("status_led").and_then(|x| x.as_bool()) {
                        let _ = self.hub.acpi.set_status_led(v);
                        c.status_led = v;
                    }
                    let _ = c.save();
                    Ok(json!({
                        "ok": true,
                        "fn_lock": c.fn_lock,
                        "boot_sound": c.boot_sound,
                        "status_led": c.status_led,
                    }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 5. PeripheralsModule (reuses hrpc-mod-x3d-hw controllers & haptics)
    // ------------------------------------------------------------------
    struct PeripheralsModule {
        hub: Arc<Z13Hub>,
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
    // 6. OpsModule (reuses hrpc-mod-x3d-hw services/updates + keep_awake)
    // ------------------------------------------------------------------
    struct OpsModule {
        hub: Arc<Z13Hub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for OpsModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "ops".into(),
                name: "System Services, Updates & Keep-Awake".into(),
                category: "OS / Maintenance".into(),
                version: "0.1.0".into(),
                description: "Background vendor services & scheduled task toggle, BIOS/driver update checker, and system keep-awake control.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "os_services".into(),
                "driver_updates".into(),
                "keep_awake".into(),
                "power_suspend".into(),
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
            if role == SlotRole::Active {
                let want = self.hub.cfg.lock().keep_awake;
                self.hub.apply_keep_awake(want);
            }
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            self.hub.apply_keep_awake(false);
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            let want = self.hub.cfg.lock().keep_awake;
            self.hub.apply_keep_awake(want);
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.hub.apply_keep_awake(false);
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "ops.status" => {
                    let list = self.hub.services_cache.lock();
                    let running_cnt = list.iter().filter(|s| s.running).count();
                    let snap = self.hub.updates_cache.lock();
                    Ok(json!({
                        "keep_awake": self.hub.keep_awake.load(Ordering::Relaxed),
                        "keep_awake_display_required": self.hub.keep_awake_display.load(Ordering::Relaxed),
                        "ai_headless": self.hub.ai_headless.load(Ordering::Relaxed),
                        "auto_idle_panel_off": self.hub.auto_idle_panel_off.load(Ordering::Relaxed),
                        "services_running": running_cnt,
                        "services_total": list.len(),
                        "updates_loading": self.hub.updates_loading.load(Ordering::Relaxed),
                        "updates_new_count": snap.new_updates_count(),
                    }))
                }
                "ops.keep_awake" => {
                    let enabled = params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or_else(|| !self.hub.keep_awake.load(Ordering::Relaxed));
                    self.hub.apply_keep_awake(enabled);
                    {
                        let mut c = self.hub.cfg.lock();
                        c.keep_awake = enabled;
                        let _ = c.save();
                    }
                    Ok(json!({ "ok": true, "keep_awake": enabled }))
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
                            .name("hrpc-z13-updates".into())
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
                "ops.suspend" => {
                    let _ = self.hub.exit_ai_headless();
                    let _ = display::cancel_display_off_guard_sync(Duration::from_millis(1500));
                    self.hub.apply_keep_awake_mode(false, false, true);
                    std::thread::Builder::new()
                        .name("hrpc-suspend".into())
                        .spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(350));
                            let _ = hrpc_hal::trigger_system_suspend();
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

    let hub = Z13Hub::new(power, hrpc_cfg);
    let hub_weak = Arc::downgrade(&hub);
    display::set_display_off_exit_callback(Arc::new(move || {
        if let Some(h) = hub_weak.upgrade() {
            h.restore_headless_overlays();
        }
    }));
    let summary = HardwareSummary {
        cpu: hub.sys_info.cpu_name.clone(),
        board: hub.sys_info.model.clone(),
        bios: hub.sys_info.bios_version.clone(),
        gpus: Vec::new(),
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
        true,
    );
    mgr.register(
        Arc::new(TuningModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        true,
    );
    mgr.register(
        Arc::new(AvModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        true,
    );
    mgr.register(
        Arc::new(SurfacesModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            lease_held: AtomicBool::new(false),
            hotkey_stop: Mutex::new(None),
            hotkey_threads: Mutex::new(Vec::new()),
            sync_stop: Mutex::new(None),
            sync_thread: Mutex::new(None),
            sync_receiving: Arc::new(AtomicBool::new(false)),
        }),
        true,
    );
    mgr.register(
        Arc::new(PeripheralsModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        true,
    );
    mgr.register(
        Arc::new(OpsModule {
            hub,
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        true,
    );

    summary
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::keep_awake::{compute_execution_state_flags, KeepAwakeController};
    use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};

    #[test]
    fn execution_state_flags_match_keep_awake_and_display_modes() {
        assert_eq!(compute_execution_state_flags(false, false), ES_CONTINUOUS);
        assert_eq!(compute_execution_state_flags(false, true), ES_CONTINUOUS);
        assert_eq!(
            compute_execution_state_flags(true, false),
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        );
        assert_eq!(
            compute_execution_state_flags(true, true),
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        );
    }

    #[test]
    fn keep_awake_controller_handles_sync_toggle_and_clear() {
        let ctrl = KeepAwakeController::new();
        ctrl.set(true, true, true);
        ctrl.set(true, false, true);
        ctrl.set(false, false, true);
    }
}
