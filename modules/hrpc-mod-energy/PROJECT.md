# `hrpc-mod-energy` — Generic Energy Storage & Off-Grid Policy Module

**An opt-in, vendor-agnostic HRPC module for local (zero-cloud) battery/solar power-station telemetry and closed-loop, fleet-wide off-grid AI & networking power management.**

---

## 1. Design Goal & Generic Abstraction

`hrpc-mod-energy` separates **energy telemetry & policy decisions** from any single battery vendor. Core logic operates on a generic `EnergyStorageProvider` trait extensible to **Bluetti**, **EcoFlow**, **Victron**, **Anker**, or standard **NUT/HID UPS** devices.

```rust
#[async_trait]
pub trait EnergyStorageProvider: Send + Sync {
    fn provider_id(&self) -> &'static str;
    fn transport_kind(&self) -> EnergyTransportKind; // ModbusTcp | BleGatt | Serial | Nut | Mock
    async fn connect(&mut self) -> Result<(), EnergyError>;
    async fn poll(&mut self) -> Result<EnergySnapshot, EnergyError>;
    async fn set_output_enabled(&mut self, rail: OutputRail, on: bool) -> Result<(), EnergyError>;
    async fn set_charge_mode(&mut self, mode: ChargeMode) -> Result<(), EnergyError>;
}
```

### Normalized `EnergySnapshot`
- `soc_pct: f32` (0.0–100.0)
- `capacity_wh: f32`, `remaining_wh: f32`
- `grid_present: bool`, `ups_on_battery: bool`
- `ac_input_w: f32`, `pv_input_w: f32`, `pv_voltage_v: Option<f32>`, `pv_current_a: Option<f32>`
- `ac_output_w: f32`, `dc_output_w: f32`
- `net_power_w: f32` (positive = charging, negative = discharging)
- `eta_minutes: Option<u32>` (time-to-empty or time-to-full)
- `ac_rail_on: bool`, `dc_rail_on: bool`
- `source_transport: String` (`"modbus_tcp"`, `"ble_gatt"`, `"mock"`)

---

## 2. First-Class Provider: Bluetti Elite 300 (`bluetti_elite_300`)

Hardware reference for the **Bluetti Elite 300** portable LiFePO4 power station:

| Specification | Verified Value | HRPC Relevance |
| :--- | :--- | :--- |
| **Battery Chemistry & Capacity** | **3,014.4 Wh** LiFePO4 (6,000+ cycles to 80%) | Accurate Wh-based runtime estimation & low-SoC reserve calculation |
| **AC Inverter Output** | **2,400W** continuous pure sine wave (4,800W surge / Power Lifting) | Headroom tracking before allowing burst GPU/training workloads |
| **AC Charging Input** | **1,800W** max (0–80% ~70–78 min) | Charge-rate scheduling & thermal/noise profile selection |
| **Solar PV Input** | **1,200W** max (**12V–60V**, 22A max) | Surplus solar detection for opportunistic AI/LoRA burst runs |
| **UPS Switchover** | **≤ 10 ms** seamless transfer | Distinguishes `grid_present` vs `ups_on_battery` immediately |
| **AC / RV Outputs** | 4× NEMA 5-20R (120V AC), 1× NEMA TT-30 (30A) | Feeds desktop PCs, Mac Mini M4, network gear |
| **DC / USB Outputs** | 1× 12V/30A XT90, 2× 15W USB-A, 1× 100W USB-C PD, 1× 140W USB-C PD, 1× 12V/120W car socket | Direct high-efficiency DC power for RPi (`hrpc-rpi-os`), Station G3, Flow Z13, Ally X |
| **Local Connectivity** | Wi-Fi (**local web server / Modbus TCP**) + **BLE GATT** | 100% cloud-free polling with automatic LAN → BLE fallback |

### Dual Local Transport Strategy (Zero Cloud Dependency)
1. **Primary — Modbus TCP over LAN/Wi-Fi**:
   - Uses the unit's local network Modbus TCP interface (compatible with community `bluetti_modbus` register maps; enabled on the unit's local web UI).
   - Zero internet required; low latency; ideal when `mac-mini-m4` or `hrpc-rpi-os` (RPi 4/5) is on LAN.
2. **Fallback — BLE GATT**:
   - Automatically engages if Modbus TCP is unreachable (e.g., when the Wi-Fi router is powered off during Tier 4 Survival Beacon or when running standalone on an RPi Zero 2 W inside Station G3).
   - Single active BLE owner lease managed cooperatively by `hrpc-edge` during dual-slot cutovers.

### Output Switching Safety Guardrails
- `allow_output_switching` defaults to **`false`** (read-only telemetry + fleet peer RPC policy).
- Turning off AC/DC rails remotely requires:
  1. Explicit `allow_output_switching = true` in node config.
  2. Confirmation that high-draw peers have already acknowledged shutdown/suspend (or timeout override).
  3. **Hysteresis**: Recovery back to a higher tier requires crossing `threshold + hysteresis_pct` (default **+5% SoC**) and holding for `dwell_secs` (default **120 s**) to prevent inverter/PC thrashing under passing clouds.

---

## 3. Closed-Loop Off-Grid AI & Networking Policy Engine

`hrpc-mod-energy` coordinates across `hrpc-mod-power`, `hrpc-mod-tuning`, `hrpc-mod-workloads`, `hrpc-mod-jobs`, and `hrpc-mod-lora-mesh` using a 4-tier state machine:

| Tier | Entry Condition | Hysteresis Exit | Fleet Action |
| :---: | :--- | :--- | :--- |
| **1 — Grid / Solar Surplus** | `grid_present == true` OR (`soc >= 80%` AND `net_power_w > +50W`) | Grid lost OR `soc < 75%` | Unrestricted AI inference, LoRA training jobs on `pc-9800x3d-5070`, optional WoL burst wake on `pc-i7-8700-4060`. |
| **2 — Off-Grid Conserve** | On battery AND `40% <= soc < 80%` | `soc >= 85%` (to T1) or `soc < 40%` (to T3) | Pause GPU training jobs cleanly, switch desktop GPUs/CPUs to `silent`/eco profile, keep `pc-i7-8700-4060` asleep, prefer `mac-mini-m4` (MLX/`llama.cpp`) for LLM/smart-classifier routing, keep LAN/Tailscale/Station G3 active. |
| **3 — Off-Grid Essential** | On battery AND `15% <= soc < 40%` | `soc >= 45%` (to T2) or `soc < 15%` (to T4a/T4b) | Gracefully suspend/hibernate high-draw desktop PCs via HRPC peer RPC; keep `mac-mini-m4` (or RPi hub) + Fiber ONT/C4000XG (on 12V DC) + Station G3 LoRa mesh running. |
| **4a — Off-Grid DC WAN + LoRa** | On battery AND `soc < 15%` AND `wan_status == OutageFiberActive` AND `soc >= wan_min_soc_pct` | `soc >= 25%` + sustained solar PV > 100W (to T3), OR fiber dead / `soc < wan_min_soc_pct` (to T4b) | Gracefully sleep `mac-mini-m4`; shed Bluetti AC inverter (if `allow_output_switching = true`); keep **12V DC rail ON** feeding Fiber ONT + C4000XG + `hrpc-rpi-os` + Station G3 directly (~18–30W DC total, bypassing AC inverter tare loss!). |
| **4b — Pure Survival Beacon** | On battery AND (`wan_status == OutageFiberDead` OR `soc < wan_min_soc_pct`) | Fiber recovered on re-probe (with `soc >= wan_min_soc_pct + hysteresis`) OR `soc >= 25%` + solar PV > 100W | Shed WAN DC branch if a per-channel relay is installed (never cut a shared `self_powered_rail`); run **only** `hrpc-rpi-os` + Station G3 (< 5W DC, days of runtime), emitting periodic LoRa `EnergyAlert` beacons and re-probing fiber periodically when SoC allows. |

### Coordinator Failover
- Normally coordinated by an always-on low-draw node (`mac-mini-m4`).
- If `mac-mini-m4` enters sleep/offline (Tier 4a/4b or maintenance), `hrpc-rpi-os` (RPi 4/5 or Station G3 RPi Zero 2 W) automatically assumes policy coordination and `WanHealthMonitor` duties over BLE + LoRa.

---

## 3.5 Off-Grid WAN / Fiber Backup & 12V DC Load Routing

Running the fiber modem (ONT) and router directly off the Bluetti Elite 300's regulated **12V / 30A (360W) XT90 DC output** completely bypasses the 120V AC inverter — eliminating ~15–25W of continuous inverter tare loss and extending pure-battery internet backup from hours to **multiple days** (~18–30W total DC draw on 3,014.4 Wh LiFePO4 with zero solar; indefinite with daytime PV).

### Generic Abstractions (`DcLoadRouter` & `WanHealthMonitor`)
```rust
pub enum WanState {
    GridUp,              // Grid present; WAN monitored passively
    OutageFiberActive,   // Local grid down, upstream fiber reachable -> keep 12V WAN branch ON
    OutageFiberDead,     // Local grid down, upstream fiber unreachable after grace + optional cycle
}

#[async_trait]
pub trait DcLoadRouter: Send + Sync {
    async fn read_branch(&self, channel_id: &str) -> Result<DcBranchTelemetry, EnergyError>; // V, A, W, on/off
    async fn set_branch(&self, channel_id: &str, on: bool) -> Result<(), EnergyError>;
    async fn cycle_branch(&self, channel_id: &str, off_ms: u64) -> Result<(), EnergyError>;
}
```
- **Liveness Probing**: During local grid loss, `WanHealthMonitor` probes configured upstream endpoints (gateway / ISP hop / public DNS / Tailscale control or DERP IP) across `fiber_down_grace_secs` (default `180 s`). If unreachable and `allow_auto_power_cycle = true`, it attempts **one** clean DC power cycle of the ONT/router branch before declaring `OutageFiberDead`.
- **Periodic Recovery Re-Probe**: In Tier 4b (when a per-channel relay exists and `soc >= wan_min_soc_pct + hysteresis_pct`), the coordinator briefly powers the WAN branch back on every `reprobe_interval_secs` (default `1800 s`) to detect restored fiber service.

### Reference 12V DC Wiring Profile (Bluetti Elite 300 → Fiber ONT + C4000XG)

| Load | Verified Spec | Typical Draw | Inline Fuse | Connector / Polarity |
| :--- | :--- | :---: | :---: | :--- |
| **CenturyLink / Lumen C4000XG** | **12V DC, 4.0A max (48W rated)** | ~10–18W | **5A** blade | `DC5521` (5.5mm × 2.1mm), **center-positive** |
| **Fiber ONT (modem)** | **12V DC, ~1.5–2.5A** (verify label) | ~5–12W | **3A** blade | Verify barrel size & polarity on unit label |
| **B&Q Station G3** | **9V–19V DC5521** (≥ 25W; **≤ 19V max**) | ~1–4W | **5A** blade | `DC5521`, center-positive (12V direct OK for lower/mid PA tiers) |
| **RPi (`hrpc-rpi-os`)** | 5V regulated via buck converter (from 12V) | ~1.5–5W | **3A** blade | 12V → 5V/3A–5A buck to USB-C / GPIO |

#### Two Supported Physical Topologies
1. **Topology A — Direct Fused 12V Bus (Zero Extra Electronics)**:
   - Bluetti **12V/30A XT90** → **fused 12V distribution block** feeding C4000XG, Fiber ONT, Station G3, and RPi buck converter.
   - Controlled solely at the Bluetti 12V rail level; `self_powered_rail = true` ensures HRPC **never** switches off the 12V rail powering itself, and simply reports `OutageFiberDead` via LoRa/UI if fiber drops.
2. **Topology B — Smart Per-Channel 12V Switching (`hrpc-rpi-os` + GPIO/I2C)**:
   - Adds per-branch MOSFET / latching relay channels (e.g., `wan_ont`, `wan_router`, `lora_pa`) + optional `INA219` / `INA226` I2C voltage/current sensors on the RPi.
   - Lets HRPC measure exact per-device wattage, cleanly power-cycle a hung ONT/C4000XG without touching the RPi or Station G3, and shed the WAN branch independently in Tier 4b.

> **Electrical Safety**: Always install **per-branch inline fuses** rated for each downstream wire/load when tapping a **30A XT90** DC bus. Verify barrel size and **center-positive polarity** with a multimeter before powering the C4000XG (`12V 4A DC5521`) or Fiber ONT. Never enable automated rail switching without setting `self_powered_rail = true` on any rail powering an active coordinator.

---

## 4. RPC Surface

| Method | Access | Description |
| :--- | :--- | :--- |
| `energy.status` | Read | Latest normalized `EnergySnapshot`, active policy tier, time in tier, transport health |
| `energy.wan_status` | Read | Current `WanState` (`GridUp` / `OutageFiberActive` / `OutageFiberDead`), probe RTTs, branch wattage |
| `energy.policy` | Read/Write | Inspect or temporarily override policy thresholds / pin tier (with optional TTL) |
| `energy.set_output` | Write (guarded) | Toggle AC/DC output rail (blocked unless `allow_output_switching = true` and not `self_powered_rail`) |
| `energy.cycle_load` | Write (guarded) | Cleanly power-cycle a named DC load branch (e.g., `wan_ont`, `wan_router`) via `DcLoadRouter` |
| `energy.set_charge_mode` | Write (guarded) | Set charging profile (`silent` / `standard` / `turbo`) |
| `energy.stream` | Stream | Live telemetry & tier-transition event stream for web UI, OLED mirror, and peer subscribers |

---

## 5. Configuration Schema (`[modules.energy]`)

```toml
[modules.energy]
enabled = false
provider = "bluetti_elite_300"  # "bluetti_elite_300" | "modbus_tcp" | "ble" | "nut" | "mock"
transport = "modbus_tcp"        # "modbus_tcp" | "ble" | "auto"
host = "192.168.x.x"            # Local Modbus TCP IP (leave blank for BLE-only)
port = 502
ble_address = ""                # Optional MAC/UUID fallback for off-grid BLE polling
poll_interval_secs = 10
allow_output_switching = false  # Safety default: never cut AC/DC rails unless opted in
policy_coordinator = false

[modules.energy.policy]
tier1_min_soc_pct = 80.0
tier2_min_soc_pct = 40.0
tier3_min_soc_pct = 15.0
hysteresis_pct = 5.0
dwell_secs = 120

[modules.energy.wan_backup]
enabled = true
rail = "dc_12v"                  # Bluetti Elite 300 12V/30A XT90 regulated rail
channel_id = "wan_bundle"        # Optional smart-relay channel (Topology B)
self_powered_rail = true         # Safety interlock: never cut the 12V rail powering this node
probe_targets = ["1.1.1.1", "8.8.8.8"]
fiber_down_grace_secs = 180
reprobe_interval_secs = 1800
wan_min_soc_pct = 10.0
allow_auto_power_cycle = false
allow_auto_shed = false
```

---

## 6. Testing Strategy (`hrpc-hal-mock`)
- Mock provider simulates solar curves, sudden grid loss, inverter load spikes, and Modbus-to-BLE failover to validate hysteresis, anti-thrash dwell timers, output-switching safety refusals, and multi-peer tier broadcasts on Windows, Linux, and macOS.
