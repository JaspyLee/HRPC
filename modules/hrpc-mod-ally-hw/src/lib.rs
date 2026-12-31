//! Linux-gated, auto-detected handheld hardware module (e.g. ROG Ally X on Bazzite / SteamOS).
//!
//! Provides read-only `hwmon`/DRM/battery/USB-C PD telemetry feeding `hrpc-mod-power`,
//! cooperative `amd-pstate-epp`/`platform_profile`/PPT/charge-limit tuning (never fighting `hhd`
//! or `powerstation`), read-only controller & PipeWire/ALSA discovery, and save-sync sandbox checks.
//! Zero impact on Windows, macOS, or non-handheld Linux desktops.

#[cfg(target_os = "linux")]
pub mod sysfs;

use hrpc_core::{HrpcConfig, ModuleManager};
use hrpc_mod_power::PowerModule;
use hrpc_proto::HardwareSummary;
use std::sync::Arc;

#[cfg(not(target_os = "linux"))]
pub fn register_linux_handheld_modules(
    _mgr: &ModuleManager,
    _power: Arc<PowerModule>,
    _cfg: &HrpcConfig,
) -> Option<HardwareSummary> {
    None
}

#[cfg(target_os = "linux")]
pub fn register_linux_handheld_modules(
    mgr: &ModuleManager,
    power: Arc<PowerModule>,
    cfg: &HrpcConfig,
) -> Option<HardwareSummary> {
    use hrpc_core::HrpcModule;
    use hrpc_mod_power::engine::{PowerTelemetryInput, SupplyMode};
    use hrpc_mod_power::{PlatformPreset, PowerModuleConfig};
    use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
    use parking_lot::Mutex;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    if !sysfs::detect_handheld_hardware(&cfg.tags) {
        return None;
    }

    let (cpu_name, board_name, bios_version, gpus) = sysfs::detect_hardware_summary();
    let initial_sensors = sysfs::read_sensors();
    let initial_supply_str = if !cfg.power.supply_mode.trim().is_empty() {
        cfg.power.supply_mode.as_str()
    } else if initial_sensors.battery.ac_online || initial_sensors.battery.usb_pd_online {
        "usb_c_pd"
    } else {
        "battery"
    };
    let initial_wall_path = if !cfg.power.wall_path.trim().is_empty() {
        cfg.power.wall_path.as_str()
    } else {
        "direct_outlet"
    };
    let initial_psu_w = if cfg.power.psu_rated_w > 0.0 {
        cfg.power.psu_rated_w
    } else {
        100.0
    };
    power.apply_config(PowerModuleConfig::from_toml_strings(
        PlatformPreset::RogAllyX,
        initial_supply_str,
        initial_wall_path,
        initial_psu_w,
    ));

    let idle_ms = cfg.telemetry.idle_interval_ms.clamp(1000, 60_000);
    let active_ms = cfg.telemetry.active_interval_ms.clamp(500, idle_ms);

    struct HandheldHub {
        cpu_name: String,
        board_name: String,
        bios_version: String,
        gpus: Vec<String>,
        sensors: Mutex<sysfs::HandheldSensorSnapshot>,
        last_demand: Mutex<Instant>,
        idle_ms: u64,
        active_ms: u64,
        active_mode: Mutex<String>,
        power_mod: Arc<PowerModule>,
        cfg_library: hrpc_core::LibraryConfig,
        cfg_ops: hrpc_core::OpsModuleConfig,
    }

    impl HandheldHub {
        fn bump_demand(&self) {
            *self.last_demand.lock() = Instant::now();
        }

        fn current_poll_ms(&self) -> u64 {
            if self.last_demand.lock().elapsed() < Duration::from_secs(15) {
                self.active_ms
            } else {
                self.idle_ms
            }
        }

        fn poll_once(&self) {
            let snap = sysfs::read_sensors();
            let on_external = snap.battery.ac_online || snap.battery.usb_pd_online;
            self.power_mod.set_supply(if on_external {
                SupplyMode::UsbCPd
            } else {
                SupplyMode::Battery
            });
            let charging_w = if snap.battery.status.eq_ignore_ascii_case("Charging") {
                snap.battery.power_w
            } else {
                None
            };
            let tdp_w = sysfs::read_tuning_state().ppt_spl_w.map(|v| v as f32);
            let _ = self.power_mod.ingest(PowerTelemetryInput {
                apu_package_w: snap.apu_ppt_w,
                dgpu_power_w: None,
                configured_tdp_w: tdp_w,
                cpu_temp_c: snap.cpu_temp_c,
                fan_rpms: snap.fan_rpms.clone(),
                builtin_display_on: true,
                display_hz: Some(120),
                battery_charge_w: charging_w,
                ..Default::default()
            });
            *self.sensors.lock() = snap;
        }

        fn snapshot_json(&self) -> Value {
            self.bump_demand();
            let s = self.sensors.lock().clone();
            let active_mode = self.active_mode.lock().clone();
            let gpu_name = self
                .gpus
                .first()
                .cloned()
                .unwrap_or_else(|| "AMD AMDGPU".to_string());
            json!({
                "active_mode": active_mode,
                "cpu": {
                    "temp_c": s.cpu_temp_c,
                    "ppt_w": s.apu_ppt_w,
                    "tdc_a": Value::Null,
                    "edc_a": Value::Null,
                    "clock_mhz": Value::Null,
                    "vcore_v": Value::Null,
                },
                "gpu": {
                    "name": gpu_name,
                    "temp_c": s.gpu_temp_c,
                    "power_w": s.apu_ppt_w,
                    "power_limit_w": sysfs::read_tuning_state().ppt_spl_w,
                    "clock_mhz": s.gpu_clock_mhz,
                    "mem_clock_mhz": Value::Null,
                    "util_pct": s.gpu_util_pct,
                    "vram_used_mb": s.vram_used_mb,
                    "vram_total_mb": s.vram_total_mb,
                    "fan_pct": Value::Null,
                },
                "mobo": {
                    "cpu_fan_rpm": s.cpu_fan_rpm,
                    "chassis_fan_rpm": s.gpu_fan_rpm,
                    "aio_pump_rpm": Value::Null,
                    "vrm_fan_rpm": Value::Null,
                },
                "battery": {
                    "present": s.battery.present,
                    "status": s.battery.status,
                    "capacity_pct": s.battery.capacity_pct,
                    "power_w": s.battery.power_w,
                    "voltage_v": s.battery.voltage_v,
                    "energy_wh": s.battery.energy_wh,
                    "energy_full_wh": s.battery.energy_full_wh,
                    "charge_limit_pct": s.battery.charge_limit_pct,
                    "ac_online": s.battery.ac_online,
                    "usb_pd_online": s.battery.usb_pd_online,
                    "usb_pd_type": s.battery.usb_pd_type,
                },
            })
        }

        fn infer_mode_label(st: &sysfs::TuningStateSnapshot) -> String {
            match st
                .platform_profile
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "quiet" | "low-power" => "silent".into(),
                "performance" => "performance".into(),
                "balanced" => "balanced".into(),
                _ => match st.ppt_spl_w {
                    Some(w) if w <= 13 => "silent".into(),
                    Some(w) if w >= 24 => "performance".into(),
                    _ => "balanced".into(),
                },
            }
        }

        fn apply_mode(&self, mode: &str, force: bool) -> Result<Value, String> {
            let key = mode.trim().to_ascii_lowercase();
            let (profile, epp, spl, sppt, fppt, label) = match key.as_str() {
                "silent" | "eco" | "quiet" => ("quiet", "power", 10u32, 12u32, 15u32, "Silent"),
                "balanced" => (
                    "balanced",
                    "balance_performance",
                    17u32,
                    22u32,
                    25u32,
                    "Balanced",
                ),
                "performance" | "turbo" => ("performance", "performance", 25u32, 30u32, 35u32, "Performance"),
                _ => {
                    return Err(format!(
                        "unknown mode '{mode}' (silent|balanced|performance|turbo)"
                    ));
                }
            };

            let st = sysfs::read_tuning_state();
            let mut notes = Vec::new();
            let mut applied_tdp = false;

            if let Err(e) = sysfs::write_platform_profile(profile) {
                notes.push(format!("platform_profile: {e}"));
            } else {
                notes.push(format!("platform_profile -> {profile}"));
            }
            match sysfs::write_epp(epp) {
                Ok(n) => notes.push(format!("epp -> {epp} ({n} CPUs)")),
                Err(e) => notes.push(format!("epp: {e}")),
            }

            if st.cooperating_mode && !force {
                notes.push(format!(
                    "cooperating with {:?}: skipped direct PPT/TDP override (pass force=true to override)",
                    st.external_owners
                ));
            } else {
                match sysfs::write_tdp(Some(spl), Some(sppt), Some(fppt)) {
                    Ok((a, b, c)) => {
                        applied_tdp = true;
                        notes.push(format!("PPT -> SPL={a:?}W SPPT={b:?}W FPPT={c:?}W"));
                    }
                    Err(e) => notes.push(format!("PPT: {e}")),
                }
            }

            *self.active_mode.lock() = if key == "turbo" {
                "performance".into()
            } else if key == "eco" || key == "quiet" {
                "silent".into()
            } else {
                key.clone()
            };

            Ok(json!({
                "mode": *self.active_mode.lock(),
                "label": label,
                "applied_tdp": applied_tdp,
                "cooperating_mode": st.cooperating_mode,
                "external_owners": st.external_owners,
                "notes": notes,
            }))
        }
    }

    let initial_mode = if !cfg.tuning.default_profile.trim().is_empty() {
        HandheldHub::infer_mode_label(&sysfs::read_tuning_state())
    } else {
        "balanced".into()
    };

    let hub = Arc::new(HandheldHub {
        cpu_name: cpu_name.clone(),
        board_name: board_name.clone(),
        bios_version: bios_version.clone(),
        gpus: gpus.clone(),
        sensors: Mutex::new(initial_sensors),
        last_demand: Mutex::new(Instant::now() - Duration::from_secs(60)),
        idle_ms,
        active_ms,
        active_mode: Mutex::new(initial_mode),
        power_mod: power,
        cfg_library: cfg.library.clone(),
        cfg_ops: cfg.ops.clone(),
    });

    // Seed initial power estimate immediately without altering any hardware setting.
    hub.poll_once();

    // ------------------------------------------------------------------
    // 1. TelemetryModule (adaptive battery-friendly sysfs/hwmon/DRM poller)
    // ------------------------------------------------------------------
    struct AllyTelemetryModule {
        hub: Arc<HandheldHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        stop: Mutex<Option<Arc<AtomicBool>>>,
        worker: Mutex<Option<JoinHandle<()>>>,
    }

    impl AllyTelemetryModule {
        fn stop_worker(&self) {
            if let Some(s) = self.stop.lock().take() {
                s.store(true, Ordering::SeqCst);
            }
            if let Some(h) = self.worker.lock().take() {
                let _ = h.join();
            }
        }
    }

    impl HrpcModule for AllyTelemetryModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "telemetry".into(),
                name: "Handheld Telemetry".into(),
                category: "Hardware / Sensors".into(),
                version: "0.1.0".into(),
                description: "Read-only Linux hwmon, amdgpu DRM, dual fan RPM, battery, and USB-C PD telemetry with adaptive idle polling.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "sensors".into(),
                "cpu_temp".into(),
                "amdgpu_drm".into(),
                "hwmon_fans".into(),
                "battery".into(),
                "usb_c_pd".into(),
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
            self.stop_worker();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            let handle = std::thread::Builder::new()
                .name("hrpc-ally-telemetry".into())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Relaxed) {
                        hub.poll_once();
                        let wait_ms = hub.current_poll_ms();
                        let mut elapsed = 0u64;
                        while elapsed < wait_ms && !stop_bg.load(Ordering::Relaxed) {
                            let step = (wait_ms - elapsed).min(250);
                            std::thread::sleep(Duration::from_millis(step));
                            elapsed += step;
                        }
                    }
                })
                .map_err(|e| format!("spawn ally telemetry: {e}"))?;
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
                    "manufacturer": "ASUSTeK COMPUTER INC.",
                    "model": self.hub.board_name,
                    "bios": self.hub.bios_version,
                    "cpu": self.hub.cpu_name,
                    "gpus": self.hub.gpus,
                    "idle_interval_ms": self.hub.idle_ms,
                    "active_interval_ms": self.hub.active_ms,
                    "is_admin": hrpc_hal::is_elevated(),
                })),
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 2. TuningModule (cooperative with hhd / powerstation / g-helper-allyx)
    // ------------------------------------------------------------------
    struct AllyTuningModule {
        hub: Arc<HandheldHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for AllyTuningModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "tuning".into(),
                name: "Handheld Power & Tuning".into(),
                category: "Hardware / Power".into(),
                version: "0.1.0".into(),
                description: "amd_pstate EPP, platform_profile, asus-armoury PPT/TDP presets, and battery charge ceiling with cooperative hhd/powerstation detection.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "profiles".into(),
                "tdp_ppt".into(),
                "amd_pstate_epp".into(),
                "platform_profile".into(),
                "battery_charge_limit".into(),
                "offgrid_policy".into(),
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
                "tuning.status" => {
                    let st = sysfs::read_tuning_state();
                    let active_mode = HandheldHub::infer_mode_label(&st);
                    let active_label = match active_mode.as_str() {
                        "silent" => "Silent",
                        "performance" => "Performance",
                        _ => "Balanced",
                    };
                    Ok(json!({
                        "active_mode": active_mode,
                        "active_label": active_label,
                        "ryzen_backend": st.backend,
                        "platform_profile": st.platform_profile,
                        "platform_profile_choices": st.platform_profile_choices,
                        "epp": st.epp,
                        "epp_choices": st.epp_choices,
                        "ppt_spl_w": st.ppt_spl_w,
                        "ppt_sppt_w": st.ppt_sppt_w,
                        "ppt_fppt_w": st.ppt_fppt_w,
                        "spl_bounds": st.spl_bounds,
                        "sppt_bounds": st.sppt_bounds,
                        "fppt_bounds": st.fppt_bounds,
                        "charge_limit_pct": st.charge_limit_pct,
                        "external_owners": st.external_owners,
                        "cooperating_mode": st.cooperating_mode,
                        "is_admin": hrpc_hal::is_elevated(),
                    }))
                }
                "tuning.set_mode" => {
                    let mode = params
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("balanced");
                    let force = params
                        .get("force")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    self.hub.apply_mode(mode, force)
                }
                "tuning.set_tdp" => {
                    let spl = params.get("spl_w").and_then(|v| v.as_u64()).map(|v| v as u32);
                    let sppt = params.get("sppt_w").and_then(|v| v.as_u64()).map(|v| v as u32);
                    let fppt = params.get("fppt_w").and_then(|v| v.as_u64()).map(|v| v as u32);
                    let (a, b, c) = sysfs::write_tdp(spl, sppt, fppt)?;
                    Ok(json!({ "ppt_spl_w": a, "ppt_sppt_w": b, "ppt_fppt_w": c }))
                }
                "tuning.set_epp" => {
                    let epp = params
                        .get("epp")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing 'epp'".to_string())?;
                    let updated = sysfs::write_epp(epp)?;
                    Ok(json!({ "epp": epp, "cpus_updated": updated }))
                }
                "tuning.set_charge_limit" => {
                    let pct = params
                        .get("percent")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'percent'".to_string())? as u32;
                    let applied = sysfs::write_charge_limit(pct)?;
                    Ok(json!({ "charge_limit_pct": applied }))
                }
                "tuning.apply_offgrid_tier" => {
                    let tier = params
                        .get("tier")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'tier'".to_string())? as u8;
                    let bat = sysfs::read_battery_snapshot();
                    let on_battery = params
                        .get("on_battery")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(!(bat.ac_online || bat.usb_pd_online));
                    if (2..=4).contains(&tier) && on_battery {
                        let res = self.hub.apply_mode("silent", false)?;
                        Ok(json!({
                            "tier": tier,
                            "on_battery": true,
                            "action": "dropped_to_silent",
                            "result": res,
                        }))
                    } else {
                        Ok(json!({
                            "tier": tier,
                            "on_battery": on_battery,
                            "action": "no_change",
                        }))
                    }
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 3. PeripheralsModule (read-only controllers + PipeWire/ALSA discovery)
    // ------------------------------------------------------------------
    struct AllyPeripheralsModule {
        running: AtomicBool,
        role: Mutex<SlotRole>,
        controllers: Mutex<Vec<sysfs::InputControllerInfo>>,
        audio: Mutex<Vec<hrpc_hal::AudioDevice>>,
    }

    impl AllyPeripheralsModule {
        fn refresh(&self) {
            *self.controllers.lock() = sysfs::list_input_controllers();
            *self.audio.lock() = hrpc_hal::list_audio_devices();
        }

        fn status_json(&self) -> Value {
            let ctrls = self.controllers.lock();
            let devices: Vec<Value> = ctrls
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let tr = match c.bus.as_str() {
                        "0005" => "BT",
                        "0003" => "USB",
                        _ => "HID",
                    };
                    json!({
                        "slot": i + 1,
                        "name": c.name,
                        "kind": "Gamepad",
                        "transport": tr,
                        "vid": c.vendor,
                        "pid": c.product,
                        "handlers": c.handlers,
                    })
                })
                .collect();
            let bt = devices.iter().filter(|d| d["transport"] == "BT").count();
            let usb = devices.iter().filter(|d| d["transport"] == "USB").count();
            let audio_count = self.audio.lock().len();
            json!({
                "total": devices.len(),
                "bt": bt,
                "usb": usb,
                "devices": devices,
                "audio_devices_count": audio_count,
                "read_only": true,
            })
        }

        fn audio_json(&self) -> Value {
            let devs = self.audio.lock();
            let items: Vec<Value> = devs
                .iter()
                .map(|d| {
                    json!({
                        "id": d.id,
                        "name": d.name,
                        "backend": d.backend,
                        "direction": match d.direction {
                            hrpc_hal::AudioDirection::Sink => "sink",
                            hrpc_hal::AudioDirection::Source => "source",
                        },
                        "is_default": d.is_default,
                    })
                })
                .collect();
            json!({ "devices": items })
        }
    }

    impl HrpcModule for AllyPeripheralsModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "peripherals".into(),
                name: "Controllers & Audio Devices".into(),
                category: "Audio / Controller".into(),
                version: "0.1.0".into(),
                description: "Read-only Linux controller roster (/proc/bus/input/devices) and PipeWire/ALSA audio device discovery (safe alongside InputPlumber/hhd).".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec!["audio_devices".into(), "controller_roster".into()]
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
            self.refresh();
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
        fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
            match method {
                "peripherals.status" => Ok(self.status_json()),
                "peripherals.refresh" => {
                    self.refresh();
                    Ok(self.status_json())
                }
                "peripherals.audio_devices" => {
                    self.refresh();
                    Ok(self.audio_json())
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 4. OpsModule (save-sync safety policy & sandbox visibility checks)
    // ------------------------------------------------------------------
    struct AllyOpsModule {
        hub: Arc<HandheldHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl HrpcModule for AllyOpsModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "ops".into(),
                name: "Handheld Ops & Save Safety".into(),
                category: "System / Safety".into(),
                version: "0.1.0".into(),
                description: "Client-only library policy audit, Flatpak/Steam Pressure-Vessel symlink safety checks, and FreeDesktop Trash helper.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "save_sandbox_check".into(),
                "library_policy_audit".into(),
                "trash_delete".into(),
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
                    let home = std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("."));
                    let candidates = [
                        ("steam_compatdata", home.join(".local/share/Steam/steamapps/compatdata")),
                        ("flatpak_apps", home.join(".var/app")),
                        ("lutris", home.join(".local/share/lutris")),
                        ("games", home.join("Games")),
                    ];
                    let detected_paths: Value = candidates
                        .iter()
                        .map(|(k, p)| (k.to_string(), json!({ "path": p.to_string_lossy(), "exists": p.exists() })))
                        .collect::<serde_json::Map<String, Value>>()
                        .into();

                    Ok(json!({
                        "library_role": self.hub.cfg_library.role,
                        "library_host": self.hub.cfg_library.library_host,
                        "host_peer": self.hub.cfg_library.host_peer,
                        "skip_tags": self.hub.cfg_library.overlays.skip_tags,
                        "save_sync": self.hub.cfg_library.save_sync,
                        "allow_service_control": self.hub.cfg_ops.allow_service_control,
                        "snapshot_tool": self.hub.cfg_ops.snapshot_tool,
                        "detected_paths": detected_paths,
                        "steam_compat_mounts_set": std::env::var_os("STEAM_COMPAT_MOUNTS").is_some(),
                    }))
                }
                "ops.check_save_redirect" => {
                    let path = params
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let runtime = params
                        .get("runtime")
                        .and_then(|v| v.as_str())
                        .unwrap_or("native");
                    let app_id = params.get("app_id").and_then(|v| v.as_str());
                    let home = std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("."));
                    let xdg_data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
                    let mounts = std::env::var("STEAM_COMPAT_MOUNTS").ok();
                    let res = sysfs::evaluate_save_redirect(
                        path,
                        runtime,
                        app_id,
                        &home,
                        xdg_data.as_deref(),
                        mounts.as_deref(),
                    );
                    Ok(serde_json::to_value(res).unwrap_or(Value::Null))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    mgr.register(
        Arc::new(AllyTelemetryModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            stop: Mutex::new(None),
            worker: Mutex::new(None),
        }),
        cfg.telemetry.enabled,
    );
    mgr.register(
        Arc::new(AllyTuningModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        cfg.tuning.enabled,
    );
    mgr.register(
        Arc::new(AllyPeripheralsModule {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            controllers: Mutex::new(Vec::new()),
            audio: Mutex::new(Vec::new()),
        }),
        true,
    );
    mgr.register(
        Arc::new(AllyOpsModule {
            hub,
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        cfg.ops.enabled,
    );

    Some(HardwareSummary {
        cpu: cpu_name,
        board: board_name,
        bios: bios_version,
        gpus,
        is_admin: hrpc_hal::is_elevated(),
    })
}
