//! Generic Energy Storage & Off-Grid Policy Module (`hrpc-mod-energy`).
//!
//! First-class pure-Rust provider for the **Bluetti Elite 300** (3,014.4 Wh LiFePO4):
//! - Zero C / BlueZ / OpenSSL dependencies for tiny static `aarch64-unknown-linux-musl` RPi builds.
//! - Primary pure-Rust Modbus TCP (V2 sparse home block + V1 legacy) over LAN/Wi-Fi.
//! - Optional external BLE bridge helper (`ble_helper_cmd`) for router-off Tier 4 / Zero 2 W polling.
//! - Closed-loop 4-tier (+ 4a/4b) policy engine with hysteresis, dwell timers, and `WanHealthMonitor`.
//! - Strict safety interlocks: `allow_output_switching = false` and `self_powered_rail = true`.

pub mod modbus;
pub mod policy;
pub mod providers;
pub mod types;

use hrpc_core::{HrpcConfig, HrpcModule};
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use policy::{PolicyDecision, PolicyEngine, WanHealthMonitor, WanProbeReport};
use providers::{BluettiElite300Provider, MockEnergyProvider, MockEnergyState};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use types::{
    ChargeMode, EnergyConfig, EnergySnapshot, EnergyStorageProvider, EnergyTier, OutputRail,
};

struct EnergyRuntime {
    last_snapshot: Option<EnergySnapshot>,
    last_error: Option<String>,
    last_decision: PolicyDecision,
    last_wan: WanProbeReport,
    policy: PolicyEngine,
    wan: WanHealthMonitor,
    polls_ok: u64,
    polls_err: u64,
}

pub struct EnergyModule {
    cfg: EnergyConfig,
    provider: Arc<dyn EnergyStorageProvider>,
    mock_state: Option<Arc<Mutex<MockEnergyState>>>,
    runtime: Arc<Mutex<EnergyRuntime>>,
    running: Arc<AtomicBool>,
    role: Mutex<SlotRole>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl EnergyModule {
    pub fn from_config(hrpc_cfg: &HrpcConfig) -> Arc<Self> {
        let cfg = EnergyConfig::from_hrpc_config(hrpc_cfg);
        let is_mock = cfg.provider.eq_ignore_ascii_case("mock")
            || cfg.transport.eq_ignore_ascii_case("mock");
        let (provider, mock_state): (Arc<dyn EnergyStorageProvider>, Option<Arc<Mutex<MockEnergyState>>>) =
            if is_mock {
                let (p, st) = MockEnergyProvider::shared_default();
                (Arc::new(p), Some(st))
            } else {
                (Arc::new(BluettiElite300Provider::new(cfg.clone())), None)
            };
        Self::with_provider(cfg, provider, mock_state)
    }

    pub fn with_provider(
        cfg: EnergyConfig,
        provider: Arc<dyn EnergyStorageProvider>,
        mock_state: Option<Arc<Mutex<MockEnergyState>>>,
    ) -> Arc<Self> {
        let now = Instant::now();
        let wan = WanHealthMonitor::new(cfg.wan_backup.clone());
        let last_wan = wan.report(now);
        let policy = PolicyEngine::new(cfg.policy.clone(), cfg.wan_backup.wan_min_soc_pct);
        let last_decision = PolicyDecision {
            tier: policy.active_tier(),
            time_in_tier_secs: 0,
            pinned: false,
            pin_remaining_secs: None,
            recommended_action: "Awaiting first telemetry sample",
        };
        Arc::new(Self {
            cfg,
            provider,
            mock_state,
            runtime: Arc::new(Mutex::new(EnergyRuntime {
                last_snapshot: None,
                last_error: None,
                last_decision,
                last_wan,
                policy,
                wan,
                polls_ok: 0,
                polls_err: 0,
            })),
            running: Arc::new(AtomicBool::new(false)),
            role: Mutex::new(SlotRole::Standby),
            worker: Mutex::new(None),
        })
    }

    pub fn is_off_grid_restricted(&self) -> bool {
        self.running.load(Ordering::Relaxed)
            && self.runtime.lock().last_decision.tier != EnergyTier::Tier1GridSurplus
    }

    pub fn poll_once(&self, probe_wan: bool) -> Result<EnergySnapshot, String> {
        let now = Instant::now();
        match self.provider.poll() {
            Ok(snap) => {
                let mut rt = self.runtime.lock();
                let wan = rt.wan.update(snap.grid_present, probe_wan, now);
                let decision = rt.policy.evaluate(&snap, wan.state, now);
                rt.last_snapshot = Some(snap.clone());
                rt.last_error = None;
                rt.last_wan = wan;
                rt.last_decision = decision;
                rt.polls_ok += 1;
                Ok(snap)
            }
            Err(err) => {
                let mut rt = self.runtime.lock();
                rt.last_error = Some(err.clone());
                rt.polls_err += 1;
                Err(err)
            }
        }
    }

    fn status_json(&self) -> Value {
        let rt = self.runtime.lock();
        json!({
            "provider": self.provider.provider_id(),
            "transport_mode": self.cfg.transport,
            "protocol": self.cfg.protocol,
            "host_configured": !self.cfg.host.trim().is_empty(),
            "ble_configured": !self.cfg.ble_address.trim().is_empty() || !self.cfg.ble_helper_cmd.trim().is_empty(),
            "recommended_host": "hrpc-rpi-os",
            "policy_coordinator": self.cfg.policy_coordinator,
            "allow_output_switching": self.cfg.allow_output_switching,
            "poll_interval_secs": self.cfg.poll_interval_secs,
            "polls_ok": rt.polls_ok,
            "polls_err": rt.polls_err,
            "last_error": rt.last_error,
            "snapshot": rt.last_snapshot,
            "tier": rt.last_decision.tier.as_str(),
            "tier_label": rt.last_decision.tier.label(),
            "time_in_tier_secs": rt.last_decision.time_in_tier_secs,
            "pinned": rt.last_decision.pinned,
            "pin_remaining_secs": rt.last_decision.pin_remaining_secs,
            "recommended_action": rt.last_decision.recommended_action,
            "wan_state": rt.last_wan.state.as_str(),
            "wan_label": rt.last_wan.state.label(),
            "wan_backup": {
                "enabled": self.cfg.wan_backup.enabled,
                "rail": self.cfg.wan_backup.rail,
                "channel_id": self.cfg.wan_backup.channel_id,
                "self_powered_rail": self.cfg.wan_backup.self_powered_rail,
                "wan_min_soc_pct": self.cfg.wan_backup.wan_min_soc_pct,
                "allow_auto_power_cycle": self.cfg.wan_backup.allow_auto_power_cycle,
                "allow_auto_shed": self.cfg.wan_backup.allow_auto_shed,
            },
        })
    }

    fn spawn_worker(&self) {
        let mut guard = self.worker.lock();
        if guard.is_some() {
            return;
        }
        let running = Arc::clone(&self.running);
        let provider = Arc::clone(&self.provider);
        let runtime = Arc::clone(&self.runtime);
        let interval = Duration::from_secs(self.cfg.poll_interval_secs.max(2));
        let handle = std::thread::Builder::new()
            .name("hrpc-energy".into())
            .spawn(move || {
                while running.load(Ordering::Relaxed) {
                    let now = Instant::now();
                    match provider.poll() {
                        Ok(snap) => {
                            let mut rt = runtime.lock();
                            let wan = rt.wan.update(snap.grid_present, !snap.grid_present, now);
                            let decision = rt.policy.evaluate(&snap, wan.state, now);
                            rt.last_snapshot = Some(snap);
                            rt.last_error = None;
                            rt.last_wan = wan;
                            rt.last_decision = decision;
                            rt.polls_ok += 1;
                        }
                        Err(err) => {
                            let mut rt = runtime.lock();
                            rt.last_error = Some(err);
                            rt.polls_err += 1;
                        }
                    }
                    // Sleep in short chunks so stop() returns quickly
                    let steps = (interval.as_millis() / 250).max(1) as usize;
                    for _ in 0..steps {
                        if !running.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            })
            .ok();
        *guard = handle;
    }
}

impl HrpcModule for EnergyModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "energy".into(),
            name: "Energy Storage & Off-Grid".into(),
            category: "Energy / Off-Grid".into(),
            version: "0.1.0".into(),
            description: "Pure-Rust Bluetti Elite 300 telemetry reader (Modbus TCP V2/V1 + optional BLE bridge), 4-tier off-grid policy engine, and 12V DC fiber WAN watchdog.".into(),
            exclusive_hardware: !self.cfg.ble_address.trim().is_empty(),
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec![
            "energy_telemetry".into(),
            "bluetti_elite_300".into(),
            "offgrid_policy".into(),
            "wan_health".into(),
        ];
        if self.cfg.policy_coordinator {
            caps.push("energy_coordinator".into());
        }
        caps
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            return ModuleState::Stopped;
        }
        let role = *self.role.lock();
        if role == SlotRole::Standby {
            return ModuleState::Standby;
        }
        let rt = self.runtime.lock();
        if rt.last_error.is_some() && rt.last_snapshot.is_none() {
            ModuleState::Degraded
        } else {
            ModuleState::Active
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::Relaxed);
        if role == SlotRole::Active {
            self.spawn_worker();
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        if self.running.load(Ordering::Relaxed) {
            self.spawn_worker();
        }
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
        self.running.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "energy.status" => Ok(self.status_json()),
            "energy.wan_status" => {
                let rt = self.runtime.lock();
                Ok(json!({
                    "state": rt.last_wan.state.as_str(),
                    "label": rt.last_wan.state.label(),
                    "last_rtt_ms": rt.last_wan.last_rtt_ms,
                    "last_target": rt.last_wan.last_target,
                    "outage_down_secs": rt.last_wan.outage_down_secs,
                    "rail": self.cfg.wan_backup.rail,
                    "channel_id": self.cfg.wan_backup.channel_id,
                    "self_powered_rail": self.cfg.wan_backup.self_powered_rail,
                    "wan_min_soc_pct": self.cfg.wan_backup.wan_min_soc_pct,
                }))
            }
            "energy.policy" => {
                let now = Instant::now();
                if params.get("clear_pin").and_then(|v| v.as_bool()) == Some(true) {
                    let mut rt = self.runtime.lock();
                    rt.policy.clear_pin();
                    if let Some(snap) = rt.last_snapshot.clone() {
                        let w = rt.last_wan.state;
                        rt.last_decision = rt.policy.evaluate(&snap, w, now);
                    }
                    return Ok(self.status_json());
                }
                if let Some(pin_raw) = params.get("pin_tier").and_then(|v| v.as_str()) {
                    let tier = EnergyTier::parse(pin_raw)
                        .ok_or_else(|| format!("unknown energy tier '{pin_raw}'"))?;
                    let ttl = params.get("ttl_secs").and_then(|v| v.as_u64());
                    let mut rt = self.runtime.lock();
                    rt.policy.pin(tier, ttl, now);
                    let snap_opt = rt.last_snapshot.clone();
                    let w = rt.last_wan.state;
                    if let Some(snap) = snap_opt {
                        rt.last_decision = rt.policy.evaluate(&snap, w, now);
                    } else {
                        rt.last_decision = PolicyDecision {
                            tier,
                            time_in_tier_secs: 0,
                            pinned: true,
                            pin_remaining_secs: ttl,
                            recommended_action: "Pinned override active",
                        };
                    }
                }
                let rt = self.runtime.lock();
                Ok(json!({
                    "config": self.cfg.policy,
                    "tier": rt.last_decision.tier.as_str(),
                    "tier_label": rt.last_decision.tier.label(),
                    "pinned": rt.last_decision.pinned,
                    "pin_remaining_secs": rt.last_decision.pin_remaining_secs,
                    "recommended_action": rt.last_decision.recommended_action,
                }))
            }
            "energy.set_output" => {
                let rail_raw = params
                    .get("rail")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'rail' (ac | dc_12v | usb)".to_string())?;
                let rail = OutputRail::parse(rail_raw)
                    .ok_or_else(|| format!("invalid rail '{rail_raw}'"))?;
                let on = params
                    .get("on")
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| "missing boolean 'on'".to_string())?;

                if !self.cfg.allow_output_switching {
                    return Err(
                        "output switching blocked: allow_output_switching is false (read-only safety default)"
                            .into(),
                    );
                }
                if rail == OutputRail::Dc12v && !on && self.cfg.wan_backup.self_powered_rail {
                    return Err(
                        "anti-brick interlock: refusing to cut dc_12v while self_powered_rail is true"
                            .into(),
                    );
                }
                self.provider.set_output_enabled(rail, on)?;
                let _ = self.poll_once(false);
                Ok(json!({ "ok": true, "rail": rail.as_str(), "on": on }))
            }
            "energy.cycle_load" => {
                let channel = params
                    .get("channel_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.cfg.wan_backup.channel_id);
                if !self.cfg.wan_backup.allow_auto_power_cycle {
                    return Err(
                        "load cycle blocked: allow_auto_power_cycle is false".into(),
                    );
                }
                if self.cfg.wan_backup.self_powered_rail
                    && channel.eq_ignore_ascii_case(&self.cfg.wan_backup.channel_id)
                {
                    return Err(
                        "anti-brick interlock: refusing to power-cycle self_powered_rail branch"
                            .into(),
                    );
                }
                Err(format!(
                    "no smart DcLoadRouter relay configured for branch '{channel}'"
                ))
            }
            "energy.set_charge_mode" => {
                if !self.cfg.allow_output_switching {
                    return Err(
                        "charge mode write blocked: allow_output_switching is false".into(),
                    );
                }
                let raw = params
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'mode' (silent | standard | turbo)".to_string())?;
                let mode = ChargeMode::parse(raw)
                    .ok_or_else(|| format!("invalid charge mode '{raw}'"))?;
                self.provider.set_charge_mode(mode)?;
                Ok(json!({ "ok": true, "mode": mode.as_str() }))
            }
            "energy.probe_registers" => {
                let start = params
                    .get("start")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(self.cfg.register_map().block_start as u64) as u16;
                let count = params
                    .get("count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(16)
                    .clamp(1, 64) as u16;
                let regs = self.provider.probe_registers(start, count)?;
                Ok(json!({ "start": start, "count": count, "registers": regs }))
            }
            "energy.inject_mock" => {
                let Some(ref st_arc) = self.mock_state else {
                    return Err("inject_mock is only available when provider/transport = 'mock'".into());
                };
                {
                    let mut st = st_arc.lock();
                    if let Some(v) = params.get("soc_pct").and_then(|x| x.as_f64()) {
                        st.soc_pct = (v as f32).clamp(0.0, 100.0);
                    }
                    if let Some(v) = params.get("ac_input_w").and_then(|x| x.as_f64()) {
                        st.ac_input_w = (v as f32).max(0.0);
                    }
                    if let Some(v) = params.get("pv_input_w").and_then(|x| x.as_f64()) {
                        st.pv_input_w = (v as f32).max(0.0);
                    }
                    if let Some(v) = params.get("ac_output_w").and_then(|x| x.as_f64()) {
                        st.ac_output_w = (v as f32).max(0.0);
                    }
                    if let Some(v) = params.get("dc_output_w").and_then(|x| x.as_f64()) {
                        st.dc_output_w = (v as f32).max(0.0);
                    }
                    if let Some(v) = params.get("grid_present").and_then(|x| x.as_bool()) {
                        st.grid_present = Some(v);
                    }
                    if let Some(v) = params.get("ac_rail_on").and_then(|x| x.as_bool()) {
                        st.ac_rail_on = v;
                    }
                    if let Some(v) = params.get("dc_rail_on").and_then(|x| x.as_bool()) {
                        st.dc_rail_on = v;
                    }
                }
                let snap = self.poll_once(false)?;
                Ok(json!({ "ok": true, "snapshot": snap, "status": self.status_json() }))
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use modbus::{
        build_rtu_read_holding, build_tcp_read_holding, decode_bluetti_registers,
        parse_tcp_read_holding_pdu, verify_rtu_crc,
    };
    use std::collections::BTreeMap;
    use types::{BluettiRegisterMap, WanState, BLUETTI_ELITE_300_CAPACITY_WH};

    #[test]
    fn modbus_rtu_crc_and_tcp_frame_codec() {
        let rtu = build_rtu_read_holding(1, 100, 54);
        assert!(verify_rtu_crc(&rtu));
        let mut bad = rtu;
        bad[4] ^= 0xFF;
        assert!(!verify_rtu_crc(&bad));

        let req = build_tcp_read_holding(7, 1, 100, 4);
        assert_eq!(&req[0..2], &7u16.to_be_bytes());
        assert_eq!(req[6], 1);
        assert_eq!(req[7], 0x03);

        // FC 0x03 response with 4 registers: 0, 0, 84, 0
        let pdu = [0x03, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 84, 0x00, 0x00];
        let regs = parse_tcp_read_holding_pdu(100, &pdu).unwrap();
        assert_eq!(regs.get(&102), Some(&84));

        // Exception PDU
        let exc = parse_tcp_read_holding_pdu(100, &[0x83, 0x02]);
        assert!(exc.unwrap_err().contains("0x02"));
    }

    #[test]
    fn decodes_bluetti_elite_300_v2_home_registers() {
        let mut regs = BTreeMap::new();
        regs.insert(102, 75); // 75% SoC
        regs.insert(140, 22); // 22W DC out (ONT + C4000XG + RPi)
        regs.insert(142, 180); // 180W AC out
        regs.insert(144, 310); // 310W PV solar in
        regs.insert(146, 0); // 0W grid AC in
        regs.insert(1314, 0); // 0.0V AC input (grid absent)
        regs.insert(2011, 1); // AC rail on
        regs.insert(2012, 1); // DC rail on

        let snap = decode_bluetti_registers(
            &regs,
            &BluettiRegisterMap::elite_300_v2(),
            BLUETTI_ELITE_300_CAPACITY_WH,
            "modbus_tcp",
            "v2",
            "Bluetti Elite 300",
        )
        .unwrap();
        assert_eq!(snap.soc_pct, 75.0);
        assert!((snap.remaining_wh - 2260.8).abs() < 0.2);
        assert!(!snap.grid_present);
        assert!(snap.ups_on_battery);
        assert!((snap.net_power_w - 108.0).abs() < 0.1);
        assert!(snap.ac_rail_on && snap.dc_rail_on);
        assert!(snap.eta_minutes.is_some());
    }

    #[test]
    fn decodes_el300_idle_on_grid_and_ignores_150_152_enums() {
        let mut regs = BTreeMap::new();
        regs.insert(102, 68);
        regs.insert(140, 0);
        regs.insert(142, 0);
        regs.insert(144, 0);
        regs.insert(146, 0);
        // Live EL300 reports non-zero state enums on 150/152 even when both rails are off.
        regs.insert(150, 3);
        regs.insert(152, 4);
        regs.insert(1314, 1214); // 121.4 V AC input present at 0 W draw
        regs.insert(2011, 0); // AC rail off
        regs.insert(2012, 0); // DC rail off

        let snap = decode_bluetti_registers(
            &regs,
            &BluettiRegisterMap::elite_300_v2(),
            BLUETTI_ELITE_300_CAPACITY_WH,
            "modbus_tcp",
            "v2",
            "Bluetti Elite 300",
        )
        .unwrap();
        assert!(snap.grid_present);
        assert!(!snap.ups_on_battery);
        assert!(!snap.ac_rail_on);
        assert!(!snap.dc_rail_on);
    }

    #[test]
    fn policy_engine_enforces_hysteresis_dwell_and_tier4_variants() {
        let mut engine = PolicyEngine::new(types::PolicyConfig::default(), 10.0);
        let t0 = Instant::now();
        let make = |soc: f32, grid: bool, pv: f32, net: f32| EnergySnapshot {
            soc_pct: soc,
            capacity_wh: BLUETTI_ELITE_300_CAPACITY_WH,
            remaining_wh: BLUETTI_ELITE_300_CAPACITY_WH * soc / 100.0,
            grid_present: grid,
            ups_on_battery: !grid,
            ac_input_w: if grid { 200.0 } else { 0.0 },
            pv_input_w: pv,
            pv_voltage_v: None,
            pv_current_a: None,
            ac_output_w: 150.0,
            dc_output_w: 20.0,
            net_power_w: net,
            eta_minutes: None,
            ac_rail_on: true,
            dc_rail_on: true,
            device_model: "Bluetti Elite 300".into(),
            source_transport: "mock".into(),
            protocol: "mock".into(),
            sampled_epoch_s: 0,
        };

        // Drop immediately to T2 on grid loss
        let d2 = engine.evaluate(&make(62.0, false, 0.0, -170.0), WanState::OutageFiberActive, t0);
        assert_eq!(d2.tier, EnergyTier::Tier2Conserve);

        // Drop immediately to T3 below 40%
        let d3 = engine.evaluate(&make(35.0, false, 0.0, -170.0), WanState::OutageFiberActive, t0 + Duration::from_secs(10));
        assert_eq!(d3.tier, EnergyTier::Tier3Essential);

        // Recovering above 40% without hysteresis (+5%) stays in T3
        let stay = engine.evaluate(&make(42.0, false, 200.0, 30.0), WanState::OutageFiberActive, t0 + Duration::from_secs(200));
        assert_eq!(stay.tier, EnergyTier::Tier3Essential);

        // Below 15% with active fiber -> T4a DC WAN + LoRa
        let d4a = engine.evaluate(&make(12.0, false, 0.0, -25.0), WanState::OutageFiberActive, t0 + Duration::from_secs(210));
        assert_eq!(d4a.tier, EnergyTier::Tier4aDcWanLora);

        // Fiber dead OR below 10% -> T4b Survival Beacon
        let d4b = engine.evaluate(&make(8.0, false, 0.0, -25.0), WanState::OutageFiberActive, t0 + Duration::from_secs(220));
        assert_eq!(d4b.tier, EnergyTier::Tier4bSurvivalBeacon);

        // Grid restored, waits dwell_secs (120s) before upgrading back to T1
        let dwell_wait = engine.evaluate(&make(50.0, true, 0.0, 150.0), WanState::GridUp, t0 + Duration::from_secs(250));
        assert_eq!(dwell_wait.tier, EnergyTier::Tier4bSurvivalBeacon);
        let recovered = engine.evaluate(&make(50.0, true, 0.0, 150.0), WanState::GridUp, t0 + Duration::from_secs(360));
        assert_eq!(recovered.tier, EnergyTier::Tier1GridSurplus);
    }

    #[test]
    fn energy_module_safety_interlocks_and_mock_rpcs() {
        let raw = r#"
[modules.energy]
enabled = true
provider = "mock"
transport = "mock"
allow_output_switching = false
policy_coordinator = true

[modules.energy.wan_backup]
enabled = true
rail = "dc_12v"
channel_id = "wan_bundle"
self_powered_rail = true
"#;
        let cfg = HrpcConfig::from_toml_str(raw).unwrap();
        let m = EnergyModule::from_config(&cfg);
        let snap = m.poll_once(false).unwrap();
        assert_eq!(snap.capacity_wh, BLUETTI_ELITE_300_CAPACITY_WH);

        // Read-only safety default refuses rail toggle
        let err = m
            .handle_rpc("energy.set_output", json!({ "rail": "ac", "on": false }))
            .unwrap_err();
        assert!(err.contains("allow_output_switching"));

        // Even with allow_output_switching = true, self_powered_rail blocks cutting dc_12v
        let raw_sw = raw.replace("allow_output_switching = false", "allow_output_switching = true");
        let m_sw = EnergyModule::from_config(&HrpcConfig::from_toml_str(&raw_sw).unwrap());
        let err_dc = m_sw
            .handle_rpc("energy.set_output", json!({ "rail": "dc_12v", "on": false }))
            .unwrap_err();
        assert!(err_dc.contains("anti-brick"));

        // AC rail switching is permitted when opted in
        let ac_res = m_sw
            .handle_rpc("energy.set_output", json!({ "rail": "ac", "on": false }))
            .unwrap();
        assert_eq!(ac_res["ok"], true);

        // Mock injection + pin override work cleanly
        let inj = m_sw
            .handle_rpc("energy.inject_mock", json!({ "soc_pct": 12.0, "grid_present": false, "ac_input_w": 0.0 }))
            .unwrap();
        assert_eq!(inj["snapshot"]["soc_pct"], 12.0);
        let pin = m_sw
            .handle_rpc("energy.policy", json!({ "pin_tier": "t4a", "ttl_secs": 300 }))
            .unwrap();
        assert_eq!(pin["tier"], "tier4a_dc_wan_lora");
        assert_eq!(pin["pinned"], true);
    }
}
