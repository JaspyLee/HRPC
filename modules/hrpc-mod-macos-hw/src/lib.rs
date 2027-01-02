//! Native macOS / Apple Silicon hardware telemetry & operations modules (`telemetry`, `ops`).
//!
//! Zero x86/AMD/ASUS/NVIDIA probes, zero `sudo`/`powermetrics`, and zero TCC prompts.
//! Automatically registers on macOS and returns `None` on all other operating systems.

pub mod mac_gaming;
pub mod macos_ai;
pub mod peripherals;
pub mod sensors;

use hrpc_core::{HrpcConfig, ModuleManager};
use hrpc_mod_power::PowerModule;
use hrpc_proto::HardwareSummary;
use std::sync::Arc;

#[cfg(not(target_os = "macos"))]
pub fn register_macos_modules(
    _mgr: &Arc<ModuleManager>,
    _power: Arc<PowerModule>,
    _cfg: &HrpcConfig,
) -> Option<HardwareSummary> {
    None
}

#[cfg(target_os = "macos")]
pub fn register_macos_modules(
    mgr: &Arc<ModuleManager>,
    power: Arc<PowerModule>,
    cfg: &HrpcConfig,
) -> Option<HardwareSummary> {
    use hrpc_core::HrpcModule;
    use hrpc_hal::AudioDirection;
    use hrpc_mod_power::engine::{PowerTelemetryInput, SupplyMode, WallPathMode};
    use hrpc_mod_power::{PlatformPreset, PowerModuleConfig};
    use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
    use parking_lot::Mutex;
    use sensors::{KeepAwakeAssertion, MacSensorReader, MacSystemInfo, MacTelemetrySnapshot};
    use serde_json::{json, Value};
    use std::collections::VecDeque;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    const MAX_LOG_LINES: usize = 64;

    let sys_info = sensors::detect_system_info();
    let mut pcfg = PowerModuleConfig::from_hrpc_config(cfg, PlatformPreset::AppleSiliconDesktop);
    if cfg.module_str("power", "supply_mode").is_none()
        && cfg.module_str("power", "supply").is_none()
    {
        pcfg.supply = SupplyMode::BarrelAdapter;
    }
    if cfg.module_str("power", "wall_path").is_none() {
        pcfg.wall_path = WallPathMode::DirectOutlet;
    }
    if cfg.module_f64("power", "psu_rated_w").is_none() {
        pcfg.psu_rated_w = 155.0;
    }
    let configured_tdp_w = (pcfg.psu_rated_w * 0.28).clamp(20.0, 80.0);
    power.apply_config(pcfg);

    let idle_ms = cfg
        .module_u64("telemetry", "idle_interval_ms")
        .unwrap_or(5000)
        .clamp(1000, 60_000);
    let active_ms = cfg
        .module_u64("telemetry", "active_interval_ms")
        .unwrap_or(1000)
        .clamp(500, idle_ms);

    let initial_gpu = sensors::read_agx_gpu(sys_info.total_ram_mb);
    let has_gpu = initial_gpu.is_some();
    let gpu_name = initial_gpu.as_ref().map(|g| g.name.clone());
    let gpu_cores = initial_gpu.as_ref().and_then(|g| g.core_count);

    struct MacHub {
        sys_info: MacSystemInfo,
        is_admin: bool,
        has_gpu: bool,
        gpu_cores: Option<u32>,
        reader: Mutex<MacSensorReader>,
        snapshot: Mutex<MacTelemetrySnapshot>,
        power_mod: Arc<PowerModule>,
        idle_ms: u64,
        active_ms: u64,
        last_demand: Mutex<Instant>,
        configured_tdp_w: f32,
        keep_awake: Mutex<Option<KeepAwakeAssertion>>,
        logs: Mutex<VecDeque<String>>,
    }

    impl MacHub {
        fn log(&self, line: impl Into<String>) {
            let mut q = self.logs.lock();
            if q.len() >= MAX_LOG_LINES {
                q.pop_front();
            }
            q.push_back(format!(
                "[{}] {}",
                chrono::Utc::now().format("%H:%M:%S"),
                line.into()
            ));
        }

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
            let snap = {
                let mut r = self.reader.lock();
                r.read()
            };
            let _ = self.power_mod.ingest(PowerTelemetryInput {
                apu_package_w: snap.cpu.package_w,
                dgpu_power_w: snap.gpu.as_ref().and_then(|g| g.power_w),
                configured_tdp_w: Some(self.configured_tdp_w),
                cpu_temp_c: snap.cpu.temp_c,
                cpu_util_pct: snap.cpu.util_pct,
                ..Default::default()
            });
            *self.snapshot.lock() = snap;
        }

        fn snapshot_json(&self) -> Value {
            let s = self.snapshot.lock().clone();
            let gpu_json = s.gpu.as_ref().map(|g| {
                json!({
                    "name": g.name,
                    "core_count": g.core_count,
                    "temp_c": g.temp_c,
                    "power_w": g.power_w,
                    "util_pct": g.util_pct,
                    "renderer_util_pct": g.renderer_util_pct,
                    "tiler_util_pct": g.tiler_util_pct,
                    "vram_used_mb": g.mem_used_mb,
                    "vram_alloc_mb": g.mem_alloc_mb,
                    "vram_total_mb": g.mem_total_mb,
                    "unified_memory": g.unified_memory,
                })
            });
            json!({
                "active_mode": "balanced",
                "cpu": {
                    "name": self.sys_info.cpu_name,
                    "temp_c": s.cpu.temp_c,
                    "util_pct": s.cpu.util_pct,
                    "ppt_w": s.cpu.package_w,
                    "load_1m": s.cpu.load_1m,
                    "load_5m": s.cpu.load_5m,
                    "load_15m": s.cpu.load_15m,
                },
                "gpu": gpu_json,
                "memory": {
                    "used_mb": s.memory.used_mb,
                    "total_mb": s.memory.total_mb,
                    "active_mb": s.memory.active_mb,
                    "wired_mb": s.memory.wired_mb,
                    "compressed_mb": s.memory.compressed_mb,
                    "free_mb": s.memory.free_mb,
                },
                "thermal": {
                    "pressure_level": s.thermal.pressure_level,
                    "pressure_label": s.thermal.pressure_label,
                    "sensor_count": s.thermal.sensor_count,
                    "ane_power_w": s.thermal.ane_power_w,
                    "dram_power_w": s.thermal.dram_power_w,
                },
                "mobo": {
                    "cpu_fan_rpm": Value::Null,
                    "chassis_fan_rpm": Value::Null,
                    "aio_pump_rpm": Value::Null,
                    "vrm_fan_rpm": Value::Null,
                },
                "fans_rpm": [],
            })
        }
    }

    struct MacTelemetryModule {
        hub: Arc<MacHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        stop: Mutex<Option<Arc<AtomicBool>>>,
        worker: Mutex<Option<JoinHandle<()>>>,
    }

    impl MacTelemetryModule {
        fn stop_worker(&self) {
            if let Some(s) = self.stop.lock().take() {
                s.store(true, Ordering::SeqCst);
            }
            if let Some(h) = self.worker.lock().take() {
                let _ = h.join();
            }
        }

        fn start_worker(&self) {
            self.stop_worker();
            self.hub.poll_once();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let hub = Arc::clone(&self.hub);
            if let Ok(handle) = std::thread::Builder::new()
                .name("hrpc-macos-tel".into())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Relaxed) {
                        let slices = (hub.current_poll_ms() / 100).max(1);
                        for _ in 0..slices {
                            if stop_bg.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        hub.poll_once();
                    }
                })
            {
                *self.stop.lock() = Some(stop);
                *self.worker.lock() = Some(handle);
            }
        }
    }

    impl HrpcModule for MacTelemetryModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "telemetry".into(),
                name: "Apple Silicon Telemetry".into(),
                category: "Hardware / Sensors".into(),
                version: "0.1.0".into(),
                description: "Unprivileged macOS sysctl, Mach, IOKit, and IOReport CPU/GPU/memory/thermal polling (no sudo powermetrics).".into(),
                exclusive_hardware: false,
            }
        }

        fn capabilities(&self) -> Vec<String> {
            let mut caps = vec![
                "sensors".into(),
                "cpu_temp".into(),
                "cpu_util".into(),
                "memory".into(),
                "thermal_pressure".into(),
            ];
            if self.hub.has_gpu {
                caps.push("gpu_metal".into());
            }
            if hrpc_hal::arch_name() == "aarch64" {
                caps.push("apple_silicon".into());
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
            if role == SlotRole::Active {
                self.start_worker();
            } else {
                self.stop_worker();
            }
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
                self.start_worker();
            }
            Ok(())
        }

        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            self.stop_worker();
            Ok(())
        }

        fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
            self.hub.bump_demand();
            match method {
                "telemetry.snapshot" => Ok(self.hub.snapshot_json()),
                "telemetry.sys_info" => Ok(json!({
                    "manufacturer": self.hub.sys_info.manufacturer,
                    "model": self.hub.sys_info.model,
                    "bios": format!("{} ({})", self.hub.sys_info.os_version, self.hub.sys_info.build_version),
                    "cpu": self.hub.sys_info.cpu_name,
                    "os": hrpc_hal::os_name(),
                    "arch": hrpc_hal::arch_name(),
                    "total_cores": self.hub.sys_info.total_cores,
                    "p_cores": self.hub.sys_info.p_cores,
                    "e_cores": self.hub.sys_info.e_cores,
                    "gpu_cores": self.hub.gpu_cores,
                    "total_ram_mb": self.hub.sys_info.total_ram_mb,
                    "is_admin": self.hub.is_admin,
                })),
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    struct MacOpsModule {
        hub: Arc<MacHub>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
    }

    impl MacOpsModule {
        fn launchd_status() -> Value {
            let output = Command::new("launchctl")
                .args(["list", "com.hrpc.edge"])
                .output()
                .ok();
            let running = output.as_ref().is_some_and(|o| o.status.success());
            let pid = output.and_then(|o| {
                if !o.status.success() {
                    return None;
                }
                String::from_utf8(o.stdout).ok().and_then(|s| {
                    s.lines().find_map(|line| {
                        let t = line.trim();
                        if t.starts_with("\"PID\"") {
                            t.split('=').nth(1)?.trim().trim_end_matches(';').parse::<u32>().ok()
                        } else {
                            None
                        }
                    })
                })
            });
            json!({
                "name": "com.hrpc.edge",
                "scope": "LaunchAgent",
                "running": running,
                "state": if running { "active" } else { "inactive" },
                "pid": pid,
            })
        }

        fn audio_devices_json() -> Value {
            let list: Vec<Value> = hrpc_hal::list_audio_devices()
                .into_iter()
                .map(|d| {
                    json!({
                        "id": d.id,
                        "name": d.name,
                        "backend": d.backend,
                        "direction": match d.direction {
                            AudioDirection::Sink => "output",
                            AudioDirection::Source => "input",
                        },
                        "is_default": d.is_default,
                    })
                })
                .collect();
            json!({ "count": list.len(), "devices": list })
        }
    }

    impl HrpcModule for MacOpsModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "ops".into(),
                name: "macOS Launchd & Ops".into(),
                category: "OS / Maintenance".into(),
                version: "0.1.0".into(),
                description: "Read-only launchd status, native IOPM keep-awake assertion, CoreAudio device list, and node logs.".into(),
                exclusive_hardware: false,
            }
        }

        fn capabilities(&self) -> Vec<String> {
            vec![
                "launchd".into(),
                "keep_awake".into(),
                "audio_devices".into(),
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
            *self.hub.keep_awake.lock() = None;
            Ok(())
        }

        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }

        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            *self.hub.keep_awake.lock() = None;
            Ok(())
        }

        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "ops.status" | "ops.services" => {
                    let svc = Self::launchd_status();
                    let audio_cnt = hrpc_hal::list_audio_devices().len();
                    let keep_awake = self.hub.keep_awake.lock().is_some();
                    Ok(json!({
                        "services": [svc],
                        "running_count": 1,
                        "keep_awake": keep_awake,
                        "audio_devices_count": audio_cnt,
                    }))
                }
                "ops.keep_awake" => {
                    let enabled = params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .ok_or_else(|| "missing boolean 'enabled'".to_string())?;
                    let mut guard = self.hub.keep_awake.lock();
                    if enabled {
                        if guard.is_none() {
                            *guard = Some(KeepAwakeAssertion::acquire()?);
                            self.hub.log("IOPM keep-awake assertion acquired");
                        }
                    } else if guard.take().is_some() {
                        self.hub.log("IOPM keep-awake assertion released");
                    }
                    Ok(json!({ "keep_awake": guard.is_some() }))
                }
                "ops.audio_devices" => Ok(Self::audio_devices_json()),
                "ops.updates" => Ok(json!({
                    "loading": false,
                    "model_short": self.hub.sys_info.model,
                    "bios_current": format!("{} ({})", self.hub.sys_info.os_version, self.hub.sys_info.build_version),
                    "new_count": 0,
                    "note": "Vendor BIOS/driver auto-check disabled on macOS node",
                })),
                "ops.logs" => Ok(json!({
                    "lines": self.hub.logs.lock().iter().cloned().collect::<Vec<_>>(),
                })),
                "ops.suspend" => {
                    let _ = self.hub.keep_awake.lock().take();
                    self.hub
                        .log("System suspend requested via HRPC (pmset sleepnow)");
                    let hub = Arc::clone(&self.hub);
                    std::thread::Builder::new()
                        .name("hrpc-suspend".into())
                        .spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(350));
                            if let Err(e) = hrpc_hal::trigger_system_suspend() {
                                hub.log(format!("System suspend failed: {e}"));
                            }
                        })
                        .map_err(|e| format!("spawn suspend thread: {e}"))?;
                    Ok(json!({
                        "ok": true,
                        "suspending": true,
                        "method": "macos_pmset_sleepnow",
                    }))
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    let reader = MacSensorReader::new(&sys_info);
    let hub = Arc::new(MacHub {
        sys_info,
        is_admin: hrpc_hal::is_elevated(),
        has_gpu,
        gpu_cores,
        reader: Mutex::new(reader),
        snapshot: Mutex::new(MacTelemetrySnapshot::default()),
        power_mod: power,
        idle_ms,
        active_ms,
        last_demand: Mutex::new(Instant::now() - Duration::from_secs(60)),
        configured_tdp_w,
        keep_awake: Mutex::new(None),
        logs: Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)),
    });
    hub.log(format!(
        "Initialized Apple Silicon telemetry: {} ({} cores, {} MB unified RAM)",
        hub.sys_info.cpu_name, hub.sys_info.total_cores, hub.sys_info.total_ram_mb
    ));

    let summary = HardwareSummary {
        cpu: hub.sys_info.cpu_name.clone(),
        board: format!("Apple {}", hub.sys_info.model),
        bios: format!("macOS {} ({})", hub.sys_info.os_version, hub.sys_info.build_version),
        gpus: gpu_name.into_iter().collect(),
        is_admin: hub.is_admin,
    };

    mgr.register(
        Arc::new(MacTelemetryModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            stop: Mutex::new(None),
            worker: Mutex::new(None),
        }),
        cfg.default_module_enabled("telemetry", true),
    );
    mgr.register(
        Arc::new(MacOpsModule {
            hub,
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        cfg.default_module_enabled("ops", true),
    );
    mgr.register(
        crate::macos_ai::make_macos_ai_module(),
        cfg.default_module_enabled("macos_ai", true),
    );
    mgr.register(
        crate::peripherals::make_macos_peripherals_module(),
        cfg.default_module_enabled("peripherals", true),
    );
    mgr.register(
        crate::mac_gaming::make_macos_gaming_module(Arc::downgrade(mgr)),
        cfg.default_module_enabled("mac_gaming", true),
    );

    Some(summary)
}
