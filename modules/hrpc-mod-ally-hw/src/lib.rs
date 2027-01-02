//! Linux-gated, auto-detected handheld hardware module (e.g. ROG Ally X on Bazzite / SteamOS).
//!
//! Full parity with `g-helper-allyx` in 6 independently hot-pluggable, dual-slot-safe modules:
//! 1. `telemetry`  — adaptive hwmon/DRM/fan/battery/USB-C PD polling + auto AC/battery switch + full-charge-once reset
//! 2. `tuning`     — persistent profiles, PPT/TDP + optional SMU unlock, CPU boost, dual 8-pt fan curves, EPP, charge limit, GPU clock lock, `scxctl` scheduler, off-grid Tier 2–4 policy
//! 3. `surfaces`   — exclusive thumbstick Aura RGB (`ally:rgb:joystick_rings`) with Static/Breathe/ColorCycle/Rainbow/Strobe/Off + sleep animation
//! 4. `av`         — exclusive HDMI/Dock Auto-Desktop watcher + `kscreen-doctor` Hz/VRR + `steamosctl` session switching
//! 5. `peripherals`— read-only controller roster, PipeWire/ALSA device discovery, and Bluetooth disconnect
//! 6. `ops`        — library/save-sync policy audit, Flatpak/Pressure-Vessel redirect safety checks, and aggregated Decky QAM state
//!
//! Zero impact on Windows, macOS, or non-handheld Linux desktops.

#[cfg(target_os = "linux")]
pub mod config;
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
    use config::{mode_label, normalize_mode_key, AllyHwConfig, FanCurve8};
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

    let ally_cfg = AllyHwConfig::load();
    let (cpu_name, board_name, bios_version, gpus) = sysfs::detect_hardware_summary();
    let initial_sensors = sysfs::read_sensors();
    let mut pcfg = PowerModuleConfig::from_hrpc_config(cfg, PlatformPreset::RogAllyX);
    if cfg.module_str("power", "supply_mode").is_none()
        && cfg.module_str("power", "supply").is_none()
    {
        pcfg.supply = if initial_sensors.battery.ac_online || initial_sensors.battery.usb_pd_online
        {
            SupplyMode::UsbCPd
        } else {
            SupplyMode::Battery
        };
    }
    if cfg.module_str("power", "wall_path").is_none() {
        pcfg.wall_path = hrpc_mod_power::engine::WallPathMode::DirectOutlet;
    }
    if cfg.module_f64("power", "psu_rated_w").is_none() {
        pcfg.psu_rated_w = 100.0;
    }
    power.apply_config(pcfg);

    let idle_ms = cfg
        .module_u64("telemetry", "idle_interval_ms")
        .unwrap_or(10_000)
        .clamp(1000, 60_000);
    let active_ms = cfg
        .module_u64("telemetry", "active_interval_ms")
        .unwrap_or(1500)
        .clamp(500, idle_ms);

    let lib_role = cfg
        .module_str("library", "role")
        .unwrap_or("client")
        .to_string();
    let lib_host = cfg.module_bool("library", "library_host").unwrap_or(false);
    let lib_host_peer = cfg
        .module_str("library", "host_peer")
        .unwrap_or("")
        .to_string();
    let lib_skip_tags: Vec<String> = cfg
        .module_table("library")
        .and_then(|t| t.get("overlays"))
        .and_then(|v| v.get("skip_tags"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let lib_save_sync: Value = cfg
        .module_table("library")
        .and_then(|t| t.get("save_sync"))
        .and_then(|v| serde_json::to_value(v).ok())
        .unwrap_or_else(|| {
            json!({
                "corruption_guard": true,
                "min_sync_peers": 2,
                "require_quorum_agreement": true,
                "progress_guard": true,
                "first_boot_monitor": true,
                "first_boot_bkp_archive": true,
                "quarantine_on_regression": true,
                "auto_redirect_new_saves": true,
                "redirect_mode": "auto",
                "relay_spool_peer": "auto",
                "host_config_isolation": true,
                "exclude_shader_caches": true,
            })
        });
    let ops_allow_svc = cfg
        .module_bool("ops", "allow_service_control")
        .unwrap_or(false);
    let ops_snapshot_tool = cfg
        .module_str("ops", "snapshot_tool")
        .unwrap_or("")
        .to_string();

    struct HandheldHub {
        cpu_name: String,
        board_name: String,
        bios_version: String,
        gpus: Vec<String>,
        sensors: Mutex<sysfs::HandheldSensorSnapshot>,
        ally_cfg: Mutex<AllyHwConfig>,
        last_demand: Mutex<Instant>,
        last_external_power: Mutex<Option<bool>>,
        idle_ms: u64,
        active_ms: u64,
        power_mod: Arc<PowerModule>,
        lib_role: String,
        lib_host: bool,
        lib_host_peer: String,
        lib_skip_tags: Vec<String>,
        lib_save_sync: Value,
        ops_allow_svc: bool,
        ops_snapshot_tool: String,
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

        fn save_cfg(&self) {
            let snapshot = self.ally_cfg.lock().clone();
            let _ = snapshot.save();
        }

        fn apply_persisted_hardware_defaults(&self) {
            if !sysfs::detect_external_owners().is_empty() {
                return;
            }
            let c = self.ally_cfg.lock().clone();
            let lim = if c.battery.full_charge_once {
                100
            } else {
                c.battery.charge_limit_pct
            };
            let _ = sysfs::write_charge_limit(lim);
            let _ = sysfs::write_asus_bool("mcu_powersave", c.aura.mcu_powersave);
            let _ = sysfs::write_asus_bool("boot_sound", c.aura.boot_sound);
            let _ = sysfs::write_asus_bool("panel_od", c.display.panel_overdrive);
            if c.gpu_clock.manual {
                let _ = sysfs::write_gpu_clock(true, c.gpu_clock.mhz);
            }
            if !c.cpu_scheduler.is_empty() && c.cpu_scheduler != "default" {
                let _ = sysfs::set_cpu_scheduler(&c.cpu_scheduler);
            }
            let _ = self.apply_mode(&c.active_mode, false);
        }

        fn poll_once(&self, is_active_slot: bool) {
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
                display_hz: Some(self.ally_cfg.lock().display.target_hz),
                battery_charge_w: charging_w,
                ..Default::default()
            });

            if is_active_slot {
                let mut prev = self.last_external_power.lock();
                let transitioned = prev.is_some_and(|p| p != on_external);
                *prev = Some(on_external);
                drop(prev);

                let (auto_switch, ac_mode, bat_mode, auto_60hz, target_hz, full_once, saved_lim) = {
                    let c = self.ally_cfg.lock();
                    (
                        c.auto_switch_power,
                        c.ac_mode.clone(),
                        c.battery_mode.clone(),
                        c.display.auto_60hz_on_battery,
                        c.display.target_hz,
                        c.battery.full_charge_once,
                        c.battery.charge_limit_pct,
                    )
                };

                if full_once
                    && (snap.battery.capacity_pct.unwrap_or(0) >= 99
                        || snap.battery.status.eq_ignore_ascii_case("Full"))
                {
                    if sysfs::detect_external_owners().is_empty() {
                        let _ = sysfs::write_charge_limit(saved_lim);
                    }
                    self.ally_cfg.lock().battery.full_charge_once = false;
                    self.save_cfg();
                }

                if transitioned && sysfs::detect_external_owners().is_empty() {
                    if auto_switch {
                        let next_mode = if on_external { ac_mode } else { bat_mode };
                        let _ = self.apply_mode(&next_mode, false);
                    }
                    if auto_60hz
                        && let Some(disp) = sysfs::read_primary_display()
                    {
                        let want_hz = if on_external { target_hz } else { 60 };
                        if want_hz > 0 && disp.current_hz != want_hz {
                            let _ = sysfs::set_display_hz(
                                &disp.output,
                                disp.width,
                                disp.height,
                                want_hz,
                            );
                        }
                    }
                }
            }

            *self.sensors.lock() = snap;
        }

        fn snapshot_json(&self) -> Value {
            self.bump_demand();
            let s = self.sensors.lock().clone();
            let active_mode = self.ally_cfg.lock().active_mode.clone();
            let gpu_name = self
                .gpus
                .first()
                .cloned()
                .unwrap_or_else(|| "AMD AMDGPU".to_string());
            let power_source_label = if s.battery.usb_pd_online {
                "PD"
            } else if s.battery.ac_online {
                "AC"
            } else {
                "BAT"
            };
            json!({
                "active_mode": active_mode,
                "power_source_label": power_source_label,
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
                    "percent": s.battery.capacity_pct,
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

        fn apply_mode(&self, mode: &str, force: bool) -> Result<Value, String> {
            let norm = normalize_mode_key(mode);
            let (prof, turbo_const, smu_unlock) = {
                let mut c = self.ally_cfg.lock();
                c.active_mode = norm.clone();
                (c.profile(&norm), c.turbo_full_constant, c.smu_unlock_tdp)
            };
            self.save_cfg();

            let (plat_profile, spl, sppt, fppt) = match norm.as_str() {
                "silent" => ("quiet", prof.spl_w, prof.sppt_w, prof.fppt_w),
                "performance" => {
                    if turbo_const {
                        let w = prof.fppt_w.max(prof.spl_w).max(30);
                        ("performance", w, w, w)
                    } else {
                        ("performance", prof.spl_w, prof.sppt_w, prof.fppt_w)
                    }
                }
                _ => ("balanced", prof.spl_w, prof.sppt_w, prof.fppt_w),
            };

            let st = sysfs::read_tuning_state();
            let mut notes = Vec::new();
            let mut applied_tdp = false;

            if let Err(e) = sysfs::write_platform_profile(plat_profile) {
                notes.push(format!("platform_profile: {e}"));
            } else {
                notes.push(format!("platform_profile -> {plat_profile}"));
            }
            match sysfs::write_epp(&prof.epp) {
                Ok(n) => notes.push(format!("epp -> {} ({n} CPUs)", prof.epp)),
                Err(e) => notes.push(format!("epp: {e}")),
            }

            if st.cooperating_mode && !force {
                notes.push(format!(
                    "cooperating with {:?}: skipped direct PPT/boost/fan override (pass force=true to override)",
                    st.external_owners
                ));
            } else {
                match sysfs::write_tdp_with_smu(Some(spl), Some(sppt), Some(fppt), smu_unlock) {
                    Ok((a, b, c, smu_note)) => {
                        applied_tdp = true;
                        notes.push(format!("PPT -> SPL={a:?}W SPPT={b:?}W FPPT={c:?}W"));
                        if let Some(sn) = smu_note {
                            notes.push(sn);
                        }
                    }
                    Err(e) => notes.push(format!("PPT: {e}")),
                }
                match sysfs::write_cpu_boost(prof.cpu_boost) {
                    Ok(()) => notes.push(format!("cpu_boost -> {}", prof.cpu_boost)),
                    Err(e) => notes.push(format!("cpu_boost: {e}")),
                }
                if prof.custom_fans {
                    let r1 = sysfs::write_fan_curve(1, &prof.cpu_fan, true);
                    let r2 = sysfs::write_fan_curve(2, &prof.gpu_fan, true);
                    if r1.is_ok() && r2.is_ok() {
                        notes.push("custom_fans -> enabled".into());
                    } else {
                        notes.push(format!("custom_fans: {:?} {:?}", r1.err(), r2.err()));
                    }
                } else if st.fan_curves_available {
                    let _ = sysfs::restore_factory_fans();
                }
            }

            Ok(json!({
                "mode": norm,
                "label": mode_label(&norm),
                "applied_tdp": applied_tdp,
                "cooperating_mode": st.cooperating_mode,
                "external_owners": st.external_owners,
                "notes": notes,
            }))
        }

        fn tuning_status_json(&self) -> Value {
            let st = sysfs::read_tuning_state();
            let c = self.ally_cfg.lock().clone();
            let active_mode = normalize_mode_key(&c.active_mode);
            let prof = c.profile(&active_mode);
            json!({
                "active_mode": active_mode,
                "active_label": mode_label(&active_mode),
                "profile": prof,
                "auto_switch_power": c.auto_switch_power,
                "ac_mode": c.ac_mode,
                "battery_mode": c.battery_mode,
                "turbo_full_constant": c.turbo_full_constant,
                "smu_unlock_tdp": c.smu_unlock_tdp,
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
                "cpu_boost": st.cpu_boost.unwrap_or(prof.cpu_boost),
                "custom_fans_enabled": st.custom_fans_enabled.unwrap_or(prof.custom_fans),
                "fan_curves_available": st.fan_curves_available,
                "charge_limit_pct": st.charge_limit_pct.unwrap_or(c.battery.charge_limit_pct),
                "configured_charge_limit_pct": c.battery.charge_limit_pct,
                "full_charge_once": c.battery.full_charge_once,
                "mcu_powersave": st.mcu_powersave.unwrap_or(c.aura.mcu_powersave),
                "boot_sound": st.boot_sound.unwrap_or(c.aura.boot_sound),
                "panel_overdrive": st.panel_overdrive.unwrap_or(c.display.panel_overdrive),
                "gpu_clock_manual": c.gpu_clock.manual,
                "gpu_clock_mhz": c.gpu_clock.mhz,
                "gpu_clock_range": st.gpu_clock_range,
                "cpu_scheduler": st.cpu_scheduler,
                "available_schedulers": st.available_schedulers,
                "external_owners": st.external_owners,
                "system_handheld_services": st.system_handheld_services,
                "cooperating_mode": st.cooperating_mode,
                "is_admin": hrpc_hal::is_elevated(),
            })
        }

        fn surfaces_status_json(&self) -> Value {
            let aura = self.ally_cfg.lock().aura.clone();
            let det = sysfs::has_joystick_rgb();
            let is_sync = matches!(
                aura.mode.trim().to_ascii_lowercase().as_str(),
                "surfacesync" | "surface_sync" | "ryuosync" | "ryuo_sync" | "sync"
            );
            json!({
                "matrix_detected": false,
                "aura_detected": det,
                "available_matrix_modes": [],
                "available_aura_modes": ["Static", "Breathe", "ColorCycle", "Rainbow", "Strobe", "SurfaceSync", "Off"],
                "surface_sync": {
                    "role": "subscriber",
                    "active": is_sync,
                    "port": hrpc_proto::SURFACE_SYNC_PORT,
                    "multicast": format!("239.255.74.72:{}", hrpc_proto::SURFACE_SYNC_PORT),
                },
                "aura": {
                    "mode": aura.mode,
                    "speed": aura.speed,
                    "color1": aura.color1,
                    "color2": aura.color2,
                    "brightness_pct": aura.brightness_pct,
                    "saturation_pct": 100,
                    "hyper_saturation": false,
                    "sleep_animation": aura.sleep_animation,
                    "mcu_powersave": aura.mcu_powersave,
                    "boot_sound": aura.boot_sound,
                }
            })
        }

        fn av_status_json(&self, dock_connected: bool, dock_outputs: &[String]) -> Value {
            let d = sysfs::read_primary_display();
            let disp_cfg = self.ally_cfg.lock().display.clone();
            let dock_cfg = self.ally_cfg.lock().dock_desktop.clone();
            json!({
                "display": d.map(|info| json!({
                    "output": info.output,
                    "width": info.width,
                    "height": info.height,
                    "current_hz": info.current_hz,
                    "max_hz": info.max_hz,
                    "vrr_mode": info.vrr_mode,
                    "available_hz": info.available_hz,
                    "target_hz": disp_cfg.target_hz,
                    "auto_60hz_on_battery": disp_cfg.auto_60hz_on_battery,
                    "panel_overdrive": disp_cfg.panel_overdrive,
                })),
                "dock_desktop": {
                    "enabled": dock_cfg.enabled,
                    "switch_on_cold_boot": dock_cfg.switch_on_cold_boot,
                    "return_to_gamemode_on_undock": dock_cfg.return_to_gamemode_on_undock,
                    "debounce_ms": dock_cfg.debounce_ms,
                    "desktop_session": dock_cfg.desktop_session,
                    "connected": dock_connected,
                    "outputs": dock_outputs,
                    "in_gamescope": sysfs::is_gamescope_session(),
                }
            })
        }
    }

    let hub = Arc::new(HandheldHub {
        cpu_name: cpu_name.clone(),
        board_name: board_name.clone(),
        bios_version: bios_version.clone(),
        gpus: gpus.clone(),
        sensors: Mutex::new(initial_sensors),
        ally_cfg: Mutex::new(ally_cfg),
        last_demand: Mutex::new(Instant::now() - Duration::from_secs(60)),
        last_external_power: Mutex::new(None),
        idle_ms,
        active_ms,
        power_mod: power,
        lib_role,
        lib_host,
        lib_host_peer,
        lib_skip_tags,
        lib_save_sync,
        ops_allow_svc,
        ops_snapshot_tool,
    });

    hub.poll_once(false);

    // ------------------------------------------------------------------
    // 1. TelemetryModule (adaptive battery-friendly poller + auto AC/battery)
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
                version: "0.2.0".into(),
                description: "Read-only Linux hwmon, amdgpu DRM, dual fan RPM, battery, and USB-C PD telemetry with adaptive idle polling and AC/battery watcher.".into(),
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
            let active_flag = Arc::new(AtomicBool::new(role == SlotRole::Active));
            // Use role mutex inside loop indirectly via hub check? Keep simple: store role inside loop.
            let _ = active_flag;
            let handle = std::thread::Builder::new()
                .name("hrpc-ally-telemetry".into())
                .spawn(move || {
                    let is_active = role == SlotRole::Active;
                    while !stop_bg.load(Ordering::Relaxed) {
                        hub.poll_once(is_active);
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
            if self.running.load(Ordering::Relaxed) {
                let _ = self.start(SlotRole::Active);
            }
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            if self.running.load(Ordering::Relaxed) {
                let _ = self.start(SlotRole::Standby);
            }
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
    // 2. TuningModule (full parity with g-helper-allyx profiles/SMU/fans/GPU/scx)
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
                version: "0.2.0".into(),
                description: "Profiles, PPT/TDP + optional SMU unlock, CPU boost, dual 8-pt fan curves, EPP, charge limit, GPU clock lock, scxctl scheduler, and auto AC/battery switch.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "profiles".into(),
                "tdp_ppt".into(),
                "smu_unlock".into(),
                "cpu_boost".into(),
                "fan_curves".into(),
                "amd_pstate_epp".into(),
                "platform_profile".into(),
                "battery_charge_limit".into(),
                "gpu_clock_lock".into(),
                "cpu_scheduler".into(),
                "offgrid_policy".into(),
                "auto_power_switch".into(),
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
                self.hub.apply_persisted_hardware_defaults();
            }
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            if self.running.load(Ordering::Relaxed) {
                self.hub.apply_persisted_hardware_defaults();
            }
            Ok(())
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "tuning.status" => Ok(self.hub.tuning_status_json()),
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
                    let smu = {
                        let mut c = self.hub.ally_cfg.lock();
                        let mode = c.active_mode.clone();
                        let p = c.profile_mut(&mode);
                        if let Some(w) = spl {
                            p.spl_w = w;
                        }
                        if let Some(w) = sppt {
                            p.sppt_w = w;
                        }
                        if let Some(w) = fppt {
                            p.fppt_w = w;
                        }
                        c.smu_unlock_tdp
                    };
                    self.hub.save_cfg();
                    let (a, b, c_w, note) = sysfs::write_tdp_with_smu(spl, sppt, fppt, smu)?;
                    Ok(json!({
                        "ppt_spl_w": a,
                        "ppt_sppt_w": b,
                        "ppt_fppt_w": c_w,
                        "note": note,
                    }))
                }
                "tuning.set_turbo_options" => {
                    let (tfc, smu) = {
                        let mut c = self.hub.ally_cfg.lock();
                        if let Some(v) = params.get("turbo_full_constant").and_then(|x| x.as_bool()) {
                            c.turbo_full_constant = v;
                        }
                        if let Some(v) = params.get("smu_unlock_tdp").and_then(|x| x.as_bool()) {
                            c.smu_unlock_tdp = v;
                        }
                        (c.turbo_full_constant, c.smu_unlock_tdp)
                    };
                    self.hub.save_cfg();
                    Ok(json!({ "turbo_full_constant": tfc, "smu_unlock_tdp": smu }))
                }
                "tuning.set_cpu_boost" => {
                    let enabled = params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .ok_or_else(|| "missing 'enabled'".to_string())?;
                    {
                        let mut c = self.hub.ally_cfg.lock();
                        let mode = c.active_mode.clone();
                        c.profile_mut(&mode).cpu_boost = enabled;
                    }
                    self.hub.save_cfg();
                    sysfs::write_cpu_boost(enabled)?;
                    Ok(json!({ "cpu_boost": enabled }))
                }
                "tuning.set_custom_fans" => {
                    let enabled = params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .ok_or_else(|| "missing 'enabled'".to_string())?;
                    let prof = {
                        let mut c = self.hub.ally_cfg.lock();
                        let mode = c.active_mode.clone();
                        c.profile_mut(&mode).custom_fans = enabled;
                        c.profile(&mode)
                    };
                    self.hub.save_cfg();
                    if enabled {
                        sysfs::write_fan_curve(1, &prof.cpu_fan, true)?;
                        sysfs::write_fan_curve(2, &prof.gpu_fan, true)?;
                    } else {
                        sysfs::restore_factory_fans()?;
                    }
                    Ok(json!({ "custom_fans_enabled": enabled }))
                }
                "tuning.get_fan_curves" => {
                    let c = self.hub.ally_cfg.lock();
                    let p = c.profile(&c.active_mode);
                    Ok(json!({
                        "cpu": p.cpu_fan,
                        "gpu": p.gpu_fan,
                        "custom_fans": p.custom_fans,
                    }))
                }
                "tuning.set_fan_curve" => {
                    let fan_idx = params
                        .get("fan")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'fan' (1 or 2)".to_string())? as u8;
                    let curve: FanCurve8 = serde_json::from_value(
                        params
                            .get("curve")
                            .cloned()
                            .ok_or_else(|| "missing 'curve'".to_string())?,
                    )
                    .map_err(|e| format!("invalid fan curve: {e}"))?;
                    let enable = params
                        .get("enable")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    {
                        let mut c = self.hub.ally_cfg.lock();
                        let mode = c.active_mode.clone();
                        let p = c.profile_mut(&mode);
                        if fan_idx == 1 {
                            p.cpu_fan = curve.clone();
                        } else {
                            p.gpu_fan = curve.clone();
                        }
                        p.custom_fans = enable;
                    }
                    self.hub.save_cfg();
                    sysfs::write_fan_curve(fan_idx, &curve, enable)?;
                    Ok(json!({ "fan": fan_idx, "enabled": enable }))
                }
                "tuning.restore_fans" => {
                    {
                        let mut c = self.hub.ally_cfg.lock();
                        let mode = c.active_mode.clone();
                        c.profile_mut(&mode).custom_fans = false;
                    }
                    self.hub.save_cfg();
                    sysfs::restore_factory_fans()?;
                    Ok(json!({ "restored": true }))
                }
                "tuning.set_epp" => {
                    let epp = params
                        .get("epp")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing 'epp'".to_string())?;
                    {
                        let mut c = self.hub.ally_cfg.lock();
                        let mode = c.active_mode.clone();
                        c.profile_mut(&mode).epp = epp.to_string();
                    }
                    self.hub.save_cfg();
                    let updated = sysfs::write_epp(epp)?;
                    Ok(json!({ "epp": epp, "cpus_updated": updated }))
                }
                "tuning.set_charge_limit" => {
                    let pct = params
                        .get("percent")
                        .or_else(|| params.get("pct"))
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'percent'".to_string())? as u32;
                    let full_once = params.get("full_once").and_then(|v| v.as_bool());
                    let eff_lim = {
                        let mut c = self.hub.ally_cfg.lock();
                        c.battery.charge_limit_pct = if pct == 0 { 0 } else { pct.clamp(40, 100) };
                        if let Some(fo) = full_once {
                            c.battery.full_charge_once = fo;
                        }
                        if c.battery.full_charge_once {
                            100
                        } else {
                            c.battery.charge_limit_pct
                        }
                    };
                    self.hub.save_cfg();
                    let applied = sysfs::write_charge_limit(eff_lim)?;
                    let fo = self.hub.ally_cfg.lock().battery.full_charge_once;
                    Ok(json!({ "charge_limit_pct": applied, "full_charge_once": fo }))
                }
                "tuning.set_gpu_clock" => {
                    let manual = params
                        .get("manual")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let mhz = params
                        .get("mhz")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1800) as u32;
                    let res = sysfs::write_gpu_clock(manual, mhz)?;
                    {
                        let mut c = self.hub.ally_cfg.lock();
                        c.gpu_clock.manual = manual;
                        c.gpu_clock.mhz = mhz.clamp(800, 2700);
                    }
                    self.hub.save_cfg();
                    Ok(json!({ "manual": manual, "mhz": mhz, "applied": res }))
                }
                "tuning.set_cpu_scheduler" => {
                    let sched = params
                        .get("scheduler")
                        .and_then(|v| v.as_str())
                        .unwrap_or("default");
                    let applied = sysfs::set_cpu_scheduler(sched)?;
                    self.hub.ally_cfg.lock().cpu_scheduler = applied.clone();
                    self.hub.save_cfg();
                    Ok(json!({ "cpu_scheduler": applied }))
                }
                "tuning.set_firmware_options" => {
                    let mut notes = Vec::new();
                    if let Some(v) = params.get("mcu_powersave").and_then(|x| x.as_bool()) {
                        self.hub.ally_cfg.lock().aura.mcu_powersave = v;
                        if let Err(e) = sysfs::write_asus_bool("mcu_powersave", v) {
                            notes.push(e);
                        }
                    }
                    if let Some(v) = params.get("boot_sound").and_then(|x| x.as_bool()) {
                        self.hub.ally_cfg.lock().aura.boot_sound = v;
                        if let Err(e) = sysfs::write_asus_bool("boot_sound", v) {
                            notes.push(e);
                        }
                    }
                    if let Some(v) = params.get("panel_overdrive").and_then(|x| x.as_bool()) {
                        self.hub.ally_cfg.lock().display.panel_overdrive = v;
                        if let Err(e) = sysfs::write_asus_bool("panel_od", v) {
                            notes.push(e);
                        }
                    }
                    self.hub.save_cfg();
                    let c = self.hub.ally_cfg.lock().clone();
                    Ok(json!({
                        "mcu_powersave": c.aura.mcu_powersave,
                        "boot_sound": c.aura.boot_sound,
                        "panel_overdrive": c.display.panel_overdrive,
                        "notes": notes,
                    }))
                }
                "tuning.set_auto_power_switch" => {
                    let (auto_sw, ac_m, bat_m) = {
                        let mut c = self.hub.ally_cfg.lock();
                        if let Some(v) = params.get("enabled").and_then(|x| x.as_bool()) {
                            c.auto_switch_power = v;
                        }
                        if let Some(s) = params.get("ac_mode").and_then(|x| x.as_str()) {
                            c.ac_mode = normalize_mode_key(s);
                        }
                        if let Some(s) = params.get("battery_mode").and_then(|x| x.as_str()) {
                            c.battery_mode = normalize_mode_key(s);
                        }
                        (c.auto_switch_power, c.ac_mode.clone(), c.battery_mode.clone())
                    };
                    self.hub.save_cfg();
                    Ok(json!({
                        "auto_switch_power": auto_sw,
                        "ac_mode": ac_m,
                        "battery_mode": bat_m,
                    }))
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
    // 3. SurfacesModule (exclusive thumbstick Aura RGB on joystick_rings)
    // ------------------------------------------------------------------
    fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> [u8; 3] {
        let h = h_deg.rem_euclid(360.0) / 60.0;
        let c = v * s;
        let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
        let m = v - c;
        let (r1, g1, b1) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        [
            ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    }

    fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
        let k = t.clamp(0.0, 1.0);
        [
            (a[0] as f32 + (b[0] as f32 - a[0] as f32) * k).round() as u8,
            (a[1] as f32 + (b[1] as f32 - a[1] as f32) * k).round() as u8,
            (a[2] as f32 + (b[2] as f32 - a[2] as f32) * k).round() as u8,
        ]
    }

    struct SurfacesLease {
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    struct AllySurfacesModule {
        hub: Arc<HandheldHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        lease: Mutex<Option<SurfacesLease>>,
    }

    impl AllySurfacesModule {
        fn release_lease(&self) {
            if let Some(mut l) = self.lease.lock().take() {
                l.stop.store(true, Ordering::SeqCst);
                if let Some(h) = l.worker.take() {
                    let _ = h.join();
                }
            }
        }

        fn apply_aura_now(&self) -> Result<(), String> {
            self.release_lease();
            if *self.role.lock() != SlotRole::Active || !self.running.load(Ordering::Relaxed) {
                return Ok(());
            }
            if !sysfs::detect_external_owners().is_empty() || !sysfs::has_joystick_rgb() {
                return Ok(());
            }
            let aura = self.hub.ally_cfg.lock().aura.clone();
            let mode_l = aura.mode.to_ascii_lowercase();
            match mode_l.as_str() {
                "off" => {
                    let _ = sysfs::write_joystick_rgb(0, [[0, 0, 0]; 4], Some(aura.sleep_animation));
                    return Ok(());
                }
                "static" => {
                    let _ = sysfs::write_joystick_rgb(
                        aura.brightness_pct,
                        [aura.color1; 4],
                        Some(aura.sleep_animation),
                    );
                    return Ok(());
                }
                _ => {}
            }

            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            let worker = std::thread::Builder::new()
                .name("hrpc-ally-rgb".into())
                .spawn(move || {
                    if matches!(
                        mode_l.as_str(),
                        "surfacesync" | "surface_sync" | "ryuosync" | "ryuo_sync" | "sync"
                    ) {
                        let rx = match hrpc_core::surface_sync::SurfaceSyncReceiver::bind(
                            hrpc_proto::SURFACE_SYNC_PORT,
                        ) {
                            Ok(r) => r,
                            Err(_) => return,
                        };
                        let mut last_zones: Option<[[u8; 3]; 4]> = None;
                        let mut last_rx = Instant::now();
                        let mut fell_back = false;
                        while !stop_bg.load(Ordering::Relaxed) {
                            let a = hub.ally_cfg.lock().aura.clone();
                            if let Some(frame) = rx.recv_latest() {
                                last_rx = Instant::now();
                                fell_back = false;
                                if !frame.is_active() {
                                    let blk = [[0u8; 3]; 4];
                                    if last_zones != Some(blk) {
                                        let _ = sysfs::write_joystick_rgb(
                                            0,
                                            blk,
                                            Some(a.sleep_animation),
                                        );
                                        last_zones = Some(blk);
                                    }
                                } else {
                                    let zones = frame.sample_quad_zones();
                                    let changed = last_zones.is_none_or(|prev| {
                                        prev.iter().zip(zones.iter()).any(|(p, n)| {
                                            p[0].abs_diff(n[0]) >= 3
                                                || p[1].abs_diff(n[1]) >= 3
                                                || p[2].abs_diff(n[2]) >= 3
                                        })
                                    });
                                    if changed {
                                        let _ = sysfs::write_joystick_rgb(
                                            a.brightness_pct,
                                            zones,
                                            Some(a.sleep_animation),
                                        );
                                        last_zones = Some(zones);
                                    }
                                }
                            } else if !fell_back && last_rx.elapsed() > Duration::from_millis(3500) {
                                let fallback = [a.color1; 4];
                                let _ = sysfs::write_joystick_rgb(
                                    a.brightness_pct,
                                    fallback,
                                    Some(a.sleep_animation),
                                );
                                last_zones = Some(fallback);
                                fell_back = true;
                            }
                        }
                        return;
                    }

                    let t0 = Instant::now();
                    while !stop_bg.load(Ordering::Relaxed) {
                        let a = hub.ally_cfg.lock().aura.clone();
                        let speed_mult = match a.speed.to_ascii_lowercase().as_str() {
                            "fast" => 2.2f32,
                            "medium" => 1.35,
                            _ => 0.75,
                        };
                        let t = t0.elapsed().as_secs_f32() * speed_mult;
                        let (eff_bright, zones) = match a.mode.to_ascii_lowercase().as_str() {
                            "breathe" => {
                                let wave = 0.5 + 0.5 * (t * 1.4).sin();
                                let col = lerp_rgb(a.color1, a.color2, wave);
                                let br = ((a.brightness_pct as f32) * (0.28 + 0.72 * wave)).round() as u8;
                                (br, [col; 4])
                            }
                            "colorcycle" => {
                                let c = hsv_to_rgb(t * 48.0, 1.0, 1.0);
                                (a.brightness_pct, [c; 4])
                            }
                            "rainbow" => {
                                let base = t * 55.0;
                                (
                                    a.brightness_pct,
                                    [
                                        hsv_to_rgb(base, 1.0, 1.0),
                                        hsv_to_rgb(base + 90.0, 1.0, 1.0),
                                        hsv_to_rgb(base + 180.0, 1.0, 1.0),
                                        hsv_to_rgb(base + 270.0, 1.0, 1.0),
                                    ],
                                )
                            }
                            "strobe" => {
                                let on = (t * 4.0).fract() < 0.22;
                                (if on { a.brightness_pct } else { 0 }, [a.color1; 4])
                            }
                            _ => (a.brightness_pct, [a.color1; 4]),
                        };
                        let _ = sysfs::write_joystick_rgb(eff_bright, zones, Some(a.sleep_animation));
                        std::thread::sleep(Duration::from_millis(66));
                    }
                })
                .map_err(|e| format!("spawn ally rgb: {e}"))?;

            *self.lease.lock() = Some(SurfacesLease {
                stop,
                worker: Some(worker),
            });
            Ok(())
        }
    }

    impl HrpcModule for AllySurfacesModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "surfaces".into(),
                name: "ASUS Surfaces".into(),
                category: "Lighting / Displays".into(),
                version: "0.2.0".into(),
                description: "ASUS Aura lighting protocol controller for handheld thumbstick RGB rings (Static, Breathe, ColorCycle, Rainbow, Strobe, Off) with exclusive slot lease handoff.".into(),
                exclusive_hardware: true,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            if sysfs::has_joystick_rgb() {
                vec!["aura_rgb".into(), "surface_sync_rx".into()]
            } else {
                Vec::new()
            }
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
                self.apply_aura_now()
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
            self.apply_aura_now()
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.release_lease();
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "surfaces.status" => Ok(self.hub.surfaces_status_json()),
                "surfaces.set_aura" | "surfaces.set_rgb" => {
                    {
                        let mut c = self.hub.ally_cfg.lock();
                        if let Some(m) = params.get("mode").and_then(|v| v.as_str()) {
                            let norm = m.trim().to_ascii_lowercase().replace(['_', '-', ' '], "");
                            c.aura.mode = if matches!(norm.as_str(), "surfacesync" | "ryuosync" | "sync") {
                                "SurfaceSync".to_string()
                            } else {
                                m.trim().to_string()
                            };
                        }
                        if let Some(s) = params.get("speed").and_then(|v| v.as_str()) {
                            c.aura.speed = s.trim().to_string();
                        }
                        if let Some(br) = params
                            .get("brightness_pct")
                            .and_then(|v| v.as_u64())
                        {
                            c.aura.brightness_pct = br.min(100) as u8;
                        } else if let Some(lv) = params.get("brightness").and_then(|v| v.as_u64()) {
                            c.aura.brightness_pct = if lv <= 3 {
                                match lv {
                                    0 => 0,
                                    1 => 33,
                                    2 => 67,
                                    _ => 100,
                                }
                            } else {
                                lv.min(100) as u8
                            };
                        }
                        let col_val = params.get("color1").or_else(|| params.get("color"));
                        if let Some(arr) = col_val.and_then(|v| v.as_array())
                            && arr.len() >= 3
                        {
                            c.aura.color1 = [
                                arr[0].as_u64().unwrap_or(56).min(255) as u8,
                                arr[1].as_u64().unwrap_or(189).min(255) as u8,
                                arr[2].as_u64().unwrap_or(248).min(255) as u8,
                            ];
                        }
                        if let Some(arr) = params.get("color2").and_then(|v| v.as_array())
                            && arr.len() >= 3
                        {
                            c.aura.color2 = [
                                arr[0].as_u64().unwrap_or(139).min(255) as u8,
                                arr[1].as_u64().unwrap_or(92).min(255) as u8,
                                arr[2].as_u64().unwrap_or(246).min(255) as u8,
                            ];
                        }
                        if let Some(sa) = params.get("sleep_animation").and_then(|v| v.as_bool()) {
                            c.aura.sleep_animation = sa;
                        }
                    }
                    self.hub.save_cfg();
                    self.apply_aura_now()?;
                    Ok(self.hub.surfaces_status_json())
                }
                "surfaces.aura_test" => {
                    self.apply_aura_now()?;
                    Ok(json!({ "ok": true, "aura_detected": sysfs::has_joystick_rgb() }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 4. AvModule (exclusive HDMI/Dock Auto-Desktop watcher + Hz/VRR/session)
    // ------------------------------------------------------------------
    struct AvLease {
        stop: Arc<AtomicBool>,
        watcher: Option<JoinHandle<()>>,
    }

    struct AllyAvModule {
        hub: Arc<HandheldHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        lease: Mutex<Option<AvLease>>,
        dock_connected: Arc<AtomicBool>,
        dock_outputs: Arc<Mutex<Vec<String>>>,
    }

    impl AllyAvModule {
        fn release_lease(&self) {
            if let Some(mut l) = self.lease.lock().take() {
                l.stop.store(true, Ordering::SeqCst);
                if let Some(h) = l.watcher.take() {
                    let _ = h.join();
                }
            }
        }

        fn start_dock_watcher(&self) -> Result<(), String> {
            self.release_lease();
            let (init_conn, init_outs) = sysfs::is_external_display_connected();
            self.dock_connected.store(init_conn, Ordering::Relaxed);
            *self.dock_outputs.lock() = init_outs;

            if *self.role.lock() != SlotRole::Active || !self.running.load(Ordering::Relaxed) {
                return Ok(());
            }

            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            let dock_conn_ref = Arc::clone(&self.dock_connected);
            let dock_outs_ref = Arc::clone(&self.dock_outputs);
            let state_file = hrpc_hal::runtime_dir().join("hrpc-dock-state");

            let watcher = std::thread::Builder::new()
                .name("hrpc-ally-dock".into())
                .spawn(move || {
                    let mut prev_state = std::fs::read_to_string(&state_file)
                        .ok()
                        .map(|s| s.trim() == "docked");
                    let mut first_tick = true;

                    while !stop_bg.load(Ordering::Relaxed) {
                        let (conn, outs) = sysfs::is_external_display_connected();
                        dock_conn_ref.store(conn, Ordering::Relaxed);
                        *dock_outs_ref.lock() = outs;

                        let dock_cfg = hub.ally_cfg.lock().dock_desktop.clone();
                        if dock_cfg.enabled && sysfs::detect_external_owners().is_empty() {
                            let changed = prev_state != Some(conn);
                            if (first_tick && conn && dock_cfg.switch_on_cold_boot) || (!first_tick && changed) {
                                // Debounce before acting on hotplug.
                                std::thread::sleep(Duration::from_millis(dock_cfg.debounce_ms.clamp(200, 10_000)));
                                let (conn2, _) = sysfs::is_external_display_connected();
                                if conn2 == conn {
                                    let _ = std::fs::write(&state_file, if conn2 { "docked\n" } else { "undocked\n" });
                                    prev_state = Some(conn2);
                                    if conn2 && sysfs::is_gamescope_session() {
                                        let _ = sysfs::switch_session_to_desktop(&dock_cfg.desktop_session);
                                    } else if !conn2
                                        && dock_cfg.return_to_gamemode_on_undock
                                        && !sysfs::is_gamescope_session()
                                    {
                                        let _ = sysfs::switch_session_to_gamemode();
                                    }
                                }
                            } else if prev_state.is_none() {
                                let _ = std::fs::write(&state_file, if conn { "docked\n" } else { "undocked\n" });
                                prev_state = Some(conn);
                            }
                        }
                        first_tick = false;
                        for _ in 0..8 {
                            if stop_bg.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(250));
                        }
                    }
                })
                .map_err(|e| format!("spawn ally dock watcher: {e}"))?;

            *self.lease.lock() = Some(AvLease {
                stop,
                watcher: Some(watcher),
            });
            Ok(())
        }
    }

    impl HrpcModule for AllyAvModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "av".into(),
                name: "Display, VRR & Dock Watcher".into(),
                category: "AV / Display".into(),
                version: "0.2.0".into(),
                description: "kscreen-doctor refresh/VRR controls, HDMI/USB-C dock auto-desktop watcher, and SteamOS session switching.".into(),
                exclusive_hardware: true,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "display_hz".into(),
                "display_vrr".into(),
                "dock_desktop_watcher".into(),
                "session_switch".into(),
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
            self.start_dock_watcher()
        }
        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            self.release_lease();
            Ok(())
        }
        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            self.start_dock_watcher()
        }
        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.release_lease();
            Ok(())
        }
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "av.status" | "av.dock_status" => {
                    let conn = self.dock_connected.load(Ordering::Relaxed);
                    let outs = self.dock_outputs.lock().clone();
                    Ok(self.hub.av_status_json(conn, &outs))
                }
                "av.toggle_hz" => {
                    let disp = sysfs::read_primary_display()
                        .ok_or_else(|| "no display detected via kscreen-doctor".to_string())?;
                    let target_hz = if disp.current_hz >= disp.max_hz.max(90) {
                        60
                    } else {
                        disp.max_hz.max(120)
                    };
                    let applied = sysfs::set_display_hz(&disp.output, disp.width, disp.height, target_hz)?;
                    self.hub.ally_cfg.lock().display.target_hz = target_hz;
                    self.hub.save_cfg();
                    Ok(json!({ "applied": applied, "target_hz": target_hz }))
                }
                "av.set_hz" => {
                    let hz = params
                        .get("hz")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing 'hz'".to_string())? as u32;
                    let disp = sysfs::read_primary_display()
                        .ok_or_else(|| "no display detected via kscreen-doctor".to_string())?;
                    let applied = sysfs::set_display_hz(&disp.output, disp.width, disp.height, hz)?;
                    self.hub.ally_cfg.lock().display.target_hz = hz;
                    self.hub.save_cfg();
                    Ok(json!({ "applied": applied, "target_hz": hz }))
                }
                "av.set_auto_hz" => {
                    let enabled = params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .ok_or_else(|| "missing 'enabled'".to_string())?;
                    self.hub.ally_cfg.lock().display.auto_60hz_on_battery = enabled;
                    self.hub.save_cfg();
                    Ok(json!({ "ok": true, "auto_60hz_on_battery": enabled }))
                }
                "av.set_vrr" => {
                    let mode = params
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("automatic");
                    let disp = sysfs::read_primary_display()
                        .ok_or_else(|| "no display detected via kscreen-doctor".to_string())?;
                    let applied = sysfs::set_display_vrr(&disp.output, mode)?;
                    self.hub.ally_cfg.lock().display.vrr_mode = applied.clone();
                    self.hub.save_cfg();
                    Ok(json!({ "vrr_mode": applied }))
                }
                "av.set_dock_config" => {
                    {
                        let mut c = self.hub.ally_cfg.lock();
                        if let Some(v) = params.get("enabled").and_then(|x| x.as_bool()) {
                            c.dock_desktop.enabled = v;
                        }
                        if let Some(v) = params.get("switch_on_cold_boot").and_then(|x| x.as_bool()) {
                            c.dock_desktop.switch_on_cold_boot = v;
                        }
                        if let Some(v) = params.get("return_to_gamemode_on_undock").and_then(|x| x.as_bool()) {
                            c.dock_desktop.return_to_gamemode_on_undock = v;
                        }
                        if let Some(v) = params.get("desktop_session").and_then(|x| x.as_str()) {
                            c.dock_desktop.desktop_session = v.trim().to_string();
                        }
                    }
                    self.hub.save_cfg();
                    let conn = self.dock_connected.load(Ordering::Relaxed);
                    let outs = self.dock_outputs.lock().clone();
                    Ok(self.hub.av_status_json(conn, &outs))
                }
                "av.switch_to_desktop" => {
                    let sess = self.hub.ally_cfg.lock().dock_desktop.desktop_session.clone();
                    let msg = sysfs::switch_session_to_desktop(&sess)?;
                    Ok(json!({ "ok": true, "message": msg }))
                }
                "av.switch_to_gamemode" => {
                    let msg = sysfs::switch_session_to_gamemode()?;
                    Ok(json!({ "ok": true, "message": msg }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 5. PeripheralsModule (controllers + PipeWire/ALSA + Bluetooth disconnect)
    // ------------------------------------------------------------------
    struct AllyPeripheralsModule {
        running: AtomicBool,
        role: Mutex<SlotRole>,
        controllers: Mutex<Vec<sysfs::InputControllerInfo>>,
        audio: Mutex<Vec<hrpc_hal::AudioDevice>>,
        bt_devices: Mutex<Vec<(String, String)>>,
    }

    impl AllyPeripheralsModule {
        fn refresh(&self) {
            *self.controllers.lock() = sysfs::list_input_controllers();
            *self.audio.lock() = hrpc_hal::list_audio_devices();
            *self.bt_devices.lock() = sysfs::list_bluetooth_connected();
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
            let bt_list: Vec<Value> = self
                .bt_devices
                .lock()
                .iter()
                .map(|(mac, name)| json!({ "mac": mac, "name": name }))
                .collect();
            let audio_count = self.audio.lock().len();
            json!({
                "total": devices.len(),
                "bt": bt,
                "usb": usb,
                "devices": devices,
                "bluetooth_connected": bt_list,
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
                version: "0.2.0".into(),
                description: "Read-only Linux controller roster, PipeWire/ALSA audio device discovery, and Bluetooth disconnect control.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "audio_devices".into(),
                "controller_roster".into(),
                "bluetooth_control".into(),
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
        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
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
                "peripherals.disconnect_bt" => {
                    let mac = params
                        .get("mac")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing 'mac'".to_string())?;
                    let msg = sysfs::disconnect_bluetooth(mac)?;
                    self.refresh();
                    Ok(json!({ "ok": true, "message": msg }))
                }
                "peripherals.disconnect_all" => {
                    let list = sysfs::list_bluetooth_connected();
                    let mut notes = Vec::new();
                    for (mac, name) in list {
                        match sysfs::disconnect_bluetooth(&mac) {
                            Ok(_) => notes.push(format!("disconnected {name} ({mac})")),
                            Err(e) => notes.push(format!("{name}: {e}")),
                        }
                    }
                    self.refresh();
                    Ok(json!({ "ok": true, "notes": notes }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    // ------------------------------------------------------------------
    // 6. OpsModule (save-sync safety policy, sandbox checks & Decky snapshot)
    // ------------------------------------------------------------------
    fn bazzite_status_json() -> Value {
        let info = hrpc_hal::bazzite::detect_env();
        json!({
            "os_id": info.os_id,
            "pretty_name": info.pretty_name,
            "variant_id": info.variant_id,
            "image_id": info.image_id,
            "ostree_version": info.ostree_version,
            "is_bazzite": info.is_bazzite,
            "is_steamos": info.is_steamos,
            "is_immutable": info.is_immutable,
            "session_kind": info.session_kind.as_str(),
            "session_label": info.session_kind.display_label(),
            "in_gamescope": info.in_gamescope,
            "has_session_switch": info.has_session_switch,
            "can_switch_to_gamemode": info.can_switch_to_gamemode,
            "can_switch_to_desktop": info.can_switch_to_desktop,
            "has_ujust": info.has_ujust,
            "has_rpm_ostree": info.has_rpm_ostree,
            "has_bootc": info.has_bootc,
            "can_suspend": info.can_suspend,
            "pending_update": info.pending_update,
        })
    }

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
                version: "0.2.0".into(),
                description: "Client-only library policy audit, Bazzite/SteamOS session & suspend coordination, Flatpak/Steam Pressure-Vessel symlink safety checks, FreeDesktop Trash helper, and Decky QAM state.".into(),
                exclusive_hardware: false,
            }
        }
        fn capabilities(&self) -> Vec<String> {
            vec![
                "save_sandbox_check".into(),
                "library_policy_audit".into(),
                "trash_delete".into(),
                "decky_bridge".into(),
                "bazzite_system".into(),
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
                        "library_role": self.hub.lib_role,
                        "library_host": self.hub.lib_host,
                        "host_peer": self.hub.lib_host_peer,
                        "skip_tags": self.hub.lib_skip_tags,
                        "save_sync": self.hub.lib_save_sync,
                        "allow_service_control": self.hub.ops_allow_svc,
                        "snapshot_tool": self.hub.ops_snapshot_tool,
                        "detected_paths": detected_paths,
                        "steam_compat_mounts_set": std::env::var_os("STEAM_COMPAT_MOUNTS").is_some(),
                        "bazzite": bazzite_status_json(),
                    }))
                }
                "ops.bazzite_status" => Ok(bazzite_status_json()),
                "ops.prepare_sleep" => Ok(json!({ "ok": true, "reverted_smm": false })),
                "ops.suspend" => {
                    if !hrpc_hal::bazzite::can_suspend() {
                        return Err("system suspend is not supported on this host".into());
                    }
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_millis(350));
                        let _ = hrpc_hal::bazzite::trigger_system_suspend();
                    });
                    Ok(json!({ "ok": true, "action": "suspending" }))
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
                "ops.decky_state" => {
                    let (conn, outs) = sysfs::is_external_display_connected();
                    Ok(json!({
                        "ok": true,
                        "telemetry": self.hub.snapshot_json(),
                        "tuning": self.hub.tuning_status_json(),
                        "surfaces": self.hub.surfaces_status_json(),
                        "av": self.hub.av_status_json(conn, &outs),
                        "bazzite": bazzite_status_json(),
                        "bt_devices": sysfs::list_bluetooth_connected()
                            .into_iter()
                            .map(|(mac, name)| json!({ "mac": mac, "name": name }))
                            .collect::<Vec<_>>(),
                    }))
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
        cfg.module_enabled("telemetry").unwrap_or(true),
    );
    mgr.register(
        Arc::new(AllyTuningModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        cfg.module_enabled("tuning").unwrap_or(true),
    );
    mgr.register(
        Arc::new(AllySurfacesModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            lease: Mutex::new(None),
        }),
        cfg.module_enabled("surfaces").unwrap_or(true),
    );
    mgr.register(
        Arc::new(AllyAvModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            lease: Mutex::new(None),
            dock_connected: Arc::new(AtomicBool::new(false)),
            dock_outputs: Arc::new(Mutex::new(Vec::new())),
        }),
        cfg.module_enabled("av").unwrap_or(true),
    );
    mgr.register(
        Arc::new(AllyPeripheralsModule {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            controllers: Mutex::new(Vec::new()),
            audio: Mutex::new(Vec::new()),
            bt_devices: Mutex::new(Vec::new()),
        }),
        cfg.module_enabled("peripherals").unwrap_or(true),
    );
    mgr.register(
        Arc::new(AllyOpsModule {
            hub,
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        cfg.module_enabled("ops").unwrap_or(true),
    );

    Some(HardwareSummary {
        cpu: cpu_name,
        board: board_name,
        bios: bios_version,
        gpus,
        is_admin: hrpc_hal::is_elevated(),
    })
}
