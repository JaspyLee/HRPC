//! Generic Linux desktop hardware modules (`telemetry`, `tuning`, `ops`).
//!
//! Strictly hardware-agnostic and non-intrusive: silently skips NVIDIA NVML when absent
//! and never probes AMD Ryzen SMU, ASUS WMI, ROG RYUO III HID, or handheld daemons (`hhd`).

mod nvml;
mod power_plan;
mod sensors;
mod thermal;

use hrpc_core::{HrpcConfig, HrpcModule, ModuleManager};
use hrpc_mod_power::engine::PowerTelemetryInput;
use hrpc_mod_power::PowerModule;
use hrpc_proto::{HardwareSummary, ModuleDescriptor, ModuleState, SlotRole};
use nvml::{LinuxGpuControl, LinuxGpuTelemetry};
use parking_lot::Mutex;
use sensors::{LinuxCpuSnapshot, LinuxMemSnapshot, LinuxSensorReader, LinuxSystemInfo};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use thermal::{LinuxThermalControl, ThermalControlConfig, ThermalEnvelopePatch};

const MAX_LOG_LINES: usize = 64;

#[derive(Debug, Clone, Default)]
struct LinuxSnapshot {
    cpu: LinuxCpuSnapshot,
    gpu: Option<LinuxGpuTelemetry>,
    mem: LinuxMemSnapshot,
    fan_rpms: Vec<u32>,
}

struct LinuxHub {
    sys_info: LinuxSystemInfo,
    is_admin: bool,
    gpu: Arc<LinuxGpuControl>,
    thermal: Arc<LinuxThermalControl>,
    reader: Mutex<LinuxSensorReader>,
    snapshot: Mutex<LinuxSnapshot>,
    power_mod: Arc<PowerModule>,
    poll_interval_ms: u64,
    configured_tdp_w: f32,
    logs: Mutex<VecDeque<String>>,
}

impl LinuxHub {
    fn log(&self, line: impl Into<String>) {
        let mut q = self.logs.lock();
        if q.len() >= MAX_LOG_LINES {
            q.pop_front();
        }
        q.push_back(format!("[{}] {}", chrono::Utc::now().format("%H:%M:%S"), line.into()));
    }

    fn poll_once(&self) {
        let (cpu, mem, fan_rpms) = {
            let mut r = self.reader.lock();
            (r.read_cpu(), r.read_memory(), r.read_fan_rpms())
        };
        if let Some(warn) = self.thermal.watchdog_check(cpu.temp_c) {
            self.log(warn);
        }
        let gpu = self.gpu.read_telemetry();
        let _ = self.power_mod.ingest(PowerTelemetryInput {
            apu_package_w: cpu.package_w,
            dgpu_power_w: gpu.as_ref().and_then(|g| g.power_w),
            configured_tdp_w: Some(self.configured_tdp_w),
            cpu_temp_c: cpu.temp_c,
            cpu_util_pct: cpu.util_pct,
            fan_rpms: fan_rpms.clone(),
            ..Default::default()
        });
        *self.snapshot.lock() = LinuxSnapshot {
            cpu,
            gpu,
            mem,
            fan_rpms,
        };
    }

    fn snapshot_json(&self) -> Value {
        let s = self.snapshot.lock().clone();
        let (mode_key, _, _) = power_plan::get_active_mode();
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
            "active_mode": mode_key,
            "cpu": {
                "temp_c": s.cpu.temp_c,
                "util_pct": s.cpu.util_pct,
                "ppt_w": s.cpu.package_w,
                "clock_mhz": s.cpu.clock_mhz,
            },
            "gpu": gpu_json,
            "memory": {
                "used_mb": s.mem.used_mb,
                "total_mb": s.mem.total_mb,
            },
            "fans_rpm": s.fan_rpms,
        })
    }
}

struct LinuxTelemetryModule {
    hub: Arc<LinuxHub>,
    running: AtomicBool,
    role: Mutex<SlotRole>,
    stop: Mutex<Option<Arc<AtomicBool>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl LinuxTelemetryModule {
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
        let step_ms = hub.poll_interval_ms.clamp(500, 10_000);
        if let Ok(handle) = std::thread::Builder::new()
            .name("hrpc-linux-tel".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    let slices = (step_ms / 100).max(1);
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

impl HrpcModule for LinuxTelemetryModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "telemetry".into(),
            name: "Hardware Telemetry".into(),
            category: "Hardware / Sensors".into(),
            version: "0.1.0".into(),
            description: "Generic Linux hwmon/procfs CPU telemetry and optional NVIDIA NVML GPU polling (feeds Wall Power Estimator).".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec!["sensors".into(), "cpu_temp".into(), "cpu_util".into()];
        if self.hub.gpu.is_connected() {
            caps.push("gpu_nvml".into());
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
        match method {
            "telemetry.snapshot" => Ok(self.hub.snapshot_json()),
            "telemetry.sys_info" => Ok(json!({
                "manufacturer": self.hub.sys_info.manufacturer,
                "model": self.hub.sys_info.model,
                "bios": self.hub.sys_info.bios_version,
                "cpu": self.hub.sys_info.cpu_name,
                "os": hrpc_hal::os_name(),
                "is_admin": self.hub.is_admin,
            })),
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

struct LinuxTuningModule {
    hub: Arc<LinuxHub>,
    running: AtomicBool,
    role: Mutex<SlotRole>,
}

impl HrpcModule for LinuxTuningModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "tuning".into(),
            name: "Performance & Tuning".into(),
            category: "Hardware / Power".into(),
            version: "0.1.0".into(),
            description: "Generic OS power profiles, indirect CPU thermal envelope (RAPL/TCC/intel_pstate), GPU power limits, and guarded opt-in BIOS/SMM fan controls.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec!["profiles".into()];
        if self.hub.gpu.is_connected() {
            caps.push("gpu_power_limit".into());
        }
        caps.extend(self.hub.thermal.capabilities());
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
        self.hub.thermal.revert_experimental_smm_to_auto();
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        self.hub.thermal.revert_experimental_smm_to_auto();
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "tuning.status" => {
                let (mode_key, mode_label, raw_profile) = power_plan::get_active_mode();
                let backend = power_plan::detect_backend();
                let gpu_info = self.hub.gpu.info_summary();
                let gpu_limit_w = self
                    .hub
                    .snapshot
                    .lock()
                    .gpu
                    .as_ref()
                    .map(|g| g.power_limit_w);
                let (min_w, max_w) = gpu_info
                    .as_ref()
                    .map(|(_, lo, hi)| (Some(*lo), Some(*hi)))
                    .unwrap_or((None, None));
                Ok(json!({
                    "active_mode": mode_key,
                    "active_label": mode_label,
                    "os_profile": raw_profile,
                    "backend": backend,
                    "ryzen_backend": backend,
                    "gpu_connected": gpu_info.is_some(),
                    "gpu_min_power_w": min_w,
                    "gpu_max_power_w": max_w,
                    "profile": {
                        "gpu_power_watts": gpu_limit_w,
                    },
                    "thermal": self.hub.thermal.status_json(),
                    "is_admin": self.hub.is_admin,
                }))
            }
            "tuning.thermal_status" => Ok(self.hub.thermal.status_json()),
            "tuning.set_mode" => {
                let mode = params
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("balanced");
                let (key, label, os_profile) = power_plan::set_mode(mode)?;
                let mut notes = vec![format!("OS power profile -> {os_profile}")];
                let mut thermal_skipped = Vec::new();
                if self.hub.thermal.apply_on_mode_change() {
                    let patch = self.hub.thermal.preset_for_mode(key);
                    let rep = self.hub.thermal.apply_envelope(&patch);
                    notes.extend(rep.applied);
                    thermal_skipped = rep.skipped;
                }
                self.hub.log(format!("power profile -> {key} ({os_profile})"));
                Ok(json!({
                    "mode": key,
                    "label": label,
                    "os_profile": os_profile,
                    "notes": notes,
                    "thermal_skipped": thermal_skipped,
                }))
            }
            "tuning.set_thermal_envelope" => {
                let patch = ThermalEnvelopePatch {
                    pl1_watts: params
                        .get("pl1_watts")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32),
                    pl2_watts: params
                        .get("pl2_watts")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32),
                    tcc_max_temp_c: params
                        .get("tcc_max_temp_c")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32),
                    no_turbo: params.get("no_turbo").and_then(|v| v.as_bool()),
                    max_perf_pct: params
                        .get("max_perf_pct")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32),
                };
                let rep = self.hub.thermal.apply_envelope(&patch);
                for item in &rep.applied {
                    self.hub.log(item.clone());
                }
                Ok(json!({
                    "applied": rep.applied,
                    "skipped": rep.skipped,
                    "thermal": self.hub.thermal.status_json(),
                }))
            }
            "tuning.set_bios_fan_override" => {
                let enabled = params
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| "missing boolean 'enabled'".to_string())?;
                let res = self.hub.thermal.set_bios_fan_override(enabled)?;
                self.hub.log(format!("BIOS FanCtrlOvrd -> {enabled}"));
                Ok(res)
            }
            "tuning.probe_smm_fan" => {
                let cpu_temp_c = self.hub.snapshot.lock().cpu.temp_c;
                let res = self.hub.thermal.probe_smm_fan(cpu_temp_c)?;
                self.hub.log("Completed experimental dell_smm fan probe (reverted to auto)");
                Ok(res)
            }
            "tuning.set_smm_fan" => {
                let mode = params
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("auto");
                let pwm = params
                    .get("pwm")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u8::try_from(n).ok());
                let cpu_temp_c = self.hub.snapshot.lock().cpu.temp_c;
                let res = self.hub.thermal.set_smm_fan(mode, pwm, cpu_temp_c)?;
                self.hub.log(format!("dell_smm fan -> {mode} (pwm={pwm:?})"));
                Ok(res)
            }
            "tuning.set_gpu_limit" => {
                let watts = params
                    .get("watts")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "missing 'watts'".to_string())? as u32;
                let applied = self.hub.gpu.set_power_limit_watts(watts)?;
                self.hub.log(format!("GPU power limit -> {applied}W"));
                Ok(json!({ "gpu_power_watts": applied }))
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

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

struct LinuxOpsModule {
    hub: Arc<LinuxHub>,
    running: AtomicBool,
    role: Mutex<SlotRole>,
}

impl HrpcModule for LinuxOpsModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "ops".into(),
            name: "System Services & WoL".into(),
            category: "OS / Maintenance".into(),
            version: "0.1.0".into(),
            description: "Generic Linux systemd status, Bazzite/SteamOS session awareness, Wake-on-LAN readiness probe, suspend coordination, and lightweight node logs.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "os_services".into(),
            "wol_target".into(),
            "bazzite_system".into(),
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

    fn handle_rpc(&self, method: &str, _params: Value) -> Result<Value, String> {
        match method {
            "ops.status" | "ops.services" => {
                let svc_state = Command::new("systemctl")
                    .args(["--user", "is-active", "hrpc-edge.service"])
                    .output()
                    .ok()
                    .and_then(|o| String::from_utf8(o.stdout).ok())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|| "unknown".into());
                Ok(json!({
                    "services": [
                        {
                            "name": "hrpc-edge.service",
                            "scope": "user",
                            "state": svc_state,
                            "running": svc_state == "active",
                        }
                    ],
                    "wol": probe_wol_status(),
                    "bazzite": bazzite_status_json(),
                }))
            }
            "ops.bazzite_status" => Ok(bazzite_status_json()),
            "ops.prepare_sleep" => {
                self.hub.thermal.revert_experimental_smm_to_auto();
                self.hub
                    .log("PrepareForSleep: reverted experimental SMM fan to BIOS auto (if active)");
                Ok(json!({ "ok": true, "reverted_smm": true }))
            }
            "ops.suspend" => {
                if !hrpc_hal::bazzite::can_suspend() {
                    return Err("system suspend is not supported on this host".into());
                }
                self.hub.thermal.revert_experimental_smm_to_auto();
                self.hub
                    .log("System suspend requested via HRPC (WoL ready)");
                let hub = Arc::clone(&self.hub);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(350));
                    if let Err(e) = hrpc_hal::bazzite::trigger_system_suspend() {
                        hub.log(format!("System suspend failed: {e}"));
                    }
                });
                Ok(json!({ "ok": true, "action": "suspending" }))
            }
            "ops.wol_status" => Ok(probe_wol_status()),
            "ops.updates" => Ok(json!({
                "loading": false,
                "model_short": self.hub.sys_info.model,
                "bios_current": self.hub.sys_info.bios_version,
                "new_count": 0,
                "note": "Vendor BIOS/driver auto-check disabled on generic Linux node",
            })),
            "ops.logs" => Ok(json!({
                "lines": self.hub.logs.lock().iter().cloned().collect::<Vec<_>>(),
            })),
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

fn probe_wol_status() -> Value {
    let mut interfaces = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/net") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !(name.starts_with("en") || name.starts_with("eth")) {
                continue;
            }
            let dir = entry.path();
            let operstate = fs::read_to_string(dir.join("operstate"))
                .ok()
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| "unknown".into());
            let speed_mbps = fs::read_to_string(dir.join("speed"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
            let pci_wakeup = fs::read_to_string(dir.join("device/power/wakeup"))
                .ok()
                .map(|s| s.trim().to_string());
            let wol_mode = resolve_nm_wol_for_iface(&name);

            interfaces.push(json!({
                "interface": name,
                "operstate": operstate,
                "speed_mbps": speed_mbps,
                "pci_wakeup": pci_wakeup,
                "nm_wol": wol_mode,
            }));
        }
    }
    json!({
        "interfaces": interfaces,
        "expected_wake_rejoin_secs": 10,
    })
}

fn resolve_nm_wol_for_iface(iface: &str) -> Option<String> {
    let active = Command::new("nmcli")
        .args(["-t", "-f", "NAME,DEVICE", "connection", "show", "--active"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())?;
    let suffix = format!(":{iface}");
    let conn_name = active
        .lines()
        .find_map(|line| line.strip_suffix(&suffix))
        .filter(|s| !s.is_empty())?;
    let wol_out = Command::new("nmcli")
        .args([
            "-t",
            "-f",
            "802-3-ethernet.wake-on-lan",
            "connection",
            "show",
            conn_name,
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())?;
    let val = wol_out
        .trim()
        .strip_prefix("802-3-ethernet.wake-on-lan:")
        .unwrap_or(wol_out.trim())
        .trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

pub fn register_linux_desktop_modules(
    mgr: &ModuleManager,
    power: Arc<PowerModule>,
    cfg: &HrpcConfig,
) -> HardwareSummary {
    let sys_info = LinuxSystemInfo::detect();
    let gpu = Arc::new(LinuxGpuControl::new());
    let thermal = Arc::new(LinuxThermalControl::detect(
        ThermalControlConfig::from_hrpc_config(cfg),
    ));
    let poll_interval_ms = cfg
        .module_u64("telemetry", "idle_interval_ms")
        .unwrap_or(5000)
        .clamp(1000, 10_000);
    let hub = Arc::new(LinuxHub {
        sys_info,
        is_admin: hrpc_hal::is_elevated(),
        gpu: Arc::clone(&gpu),
        thermal,
        reader: Mutex::new(LinuxSensorReader::new()),
        snapshot: Mutex::new(LinuxSnapshot::default()),
        power_mod: power,
        poll_interval_ms,
        configured_tdp_w: 65.0,
        logs: Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)),
    });

    if let Some((ref name, lo, hi)) = gpu.info_summary() {
        hub.log(format!("NVML connected: {name} ({lo}..={hi}W)"));
    } else {
        hub.log("NVML unavailable; running CPU-only telemetry");
    }

    let summary = HardwareSummary {
        cpu: hub.sys_info.cpu_name.clone(),
        board: format!("{} {}", hub.sys_info.manufacturer, hub.sys_info.model)
            .trim()
            .to_string(),
        bios: hub.sys_info.bios_version.clone(),
        gpus: gpu.info_summary().map(|(n, _, _)| vec![n]).unwrap_or_default(),
        is_admin: hub.is_admin,
    };

    mgr.register(
        Arc::new(LinuxTelemetryModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            stop: Mutex::new(None),
            worker: Mutex::new(None),
        }),
        cfg.default_module_enabled("telemetry", true),
    );
    mgr.register(
        Arc::new(LinuxTuningModule {
            hub: Arc::clone(&hub),
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        cfg.default_module_enabled("tuning", true),
    );
    mgr.register(
        Arc::new(LinuxOpsModule {
            hub,
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
        }),
        cfg.default_module_enabled("ops", true),
    );

    summary
}
