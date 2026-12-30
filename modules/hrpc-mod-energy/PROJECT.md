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
| **3 — Off-Grid Essential** | On battery AND `15% <= soc < 40%` | `soc >= 45%` (to T2) or `soc < 15%` (to T4) | Gracefully suspend/hibernate high-draw desktop PCs via HRPC peer RPC; keep `mac-mini-m4` (or RPi hub) + local networking + Station G3 LoRa mesh running (~10–35W draw, dozens of hours remaining). |
| **4 — Survival Beacon** | On battery AND `soc < 15%` | `soc >= 25%` + sustained solar PV > 100W | Gracefully sleep `mac-mini-m4`; optionally shed Bluetti AC inverter (if `allow_output_switching = true`); run **only** `hrpc-rpi-os` + `Station G3` directly from Bluetti's regulated 12V/USB-C PD DC rail (< 5W total, days of runtime), emitting periodic LoRa `EnergyAlert` beacons until solar recovery. |

### Coordinator Failover
- Normally coordinated by an always-on low-draw node (`mac-mini-m4`).
- If `mac-mini-m4` enters sleep/offline (Tier 4 or maintenance), `hrpc-rpi-os` (RPi 4/5 or Station G3 RPi Zero 2 W) automatically assumes policy coordination over BLE + LoRa.

---

## 4. RPC Surface

| Method | Access | Description |
| :--- | :--- | :--- |
| `energy.status` | Read | Latest normalized `EnergySnapshot`, active policy tier, time in tier, transport health |
| `energy.policy` | Read/Write | Inspect or temporarily override policy thresholds / pin tier (with optional TTL) |
| `energy.set_output` | Write (guarded) | Toggle AC/DC output rail (blocked unless `allow_output_switching = true`) |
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
```

---

## 6. Testing Strategy (`hrpc-hal-mock`)
- Mock provider simulates solar curves, sudden grid loss, inverter load spikes, and Modbus-to-BLE failover to validate hysteresis, anti-thrash dwell timers, output-switching safety refusals, and multi-peer tier broadcasts on Windows, Linux, and macOS.
