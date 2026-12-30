# `hrpc-mod-lora-mesh` — Generic Off-Grid Radio Mesh Module

**An opt-in, vendor-agnostic HRPC module providing LoRa / sub-GHz mesh interoperability, telemetry bridging, and compact HRPC-over-LoRa micro-RPC when WAN/LAN connectivity is unavailable.**

---

## 1. Design Goal & Generic Abstraction

Core HRPC logic and protocol types never depend on a specific radio board or firmware. `hrpc-mod-lora-mesh` defines a transport-agnostic `RadioMeshProvider` trait with pluggable protocol codecs (**Meshtastic Protobuf**, **MeshCore**, and raw transceiver telemetry) and pluggable physical transports (**USB Serial**, **TCP/Wi-Fi**, **BLE GATT**, and **local Linux `meshtasticd`/SPI**).

```rust
#[async_trait]
pub trait RadioMeshProvider: Send + Sync {
    fn provider_id(&self) -> &'static str;
    fn transport_kind(&self) -> MeshTransportKind; // Serial | Tcp | Ble | LocalDaemon | Mock
    async fn connect(&mut self) -> Result<(), MeshError>;
    async fn disconnect(&mut self) -> Result<(), MeshError>;
    async fn status(&self) -> Result<MeshStatus, MeshError>;
    async fn neighbor_nodes(&self) -> Result<Vec<MeshNodeInfo>, MeshError>;
    async fn send_text(&self, target: MeshTarget, channel: u8, text: &str) -> Result<PacketId, MeshError>;
    async fn send_raw(&self, target: MeshTarget, port_num: u16, bytes: &[u8]) -> Result<PacketId, MeshError>;
    fn subscribe_packets(&self) -> EventStream;
    async fn set_display_status(&self, _lines: &[String]) -> Result<(), MeshError> { Ok(()) }
}
```

### Dual-Slot (`hrpc-edge`) Lease Safety
- Physical serial ports, BLE links, and direct SPI/GPIO handles are **exclusive resources**.
- While an `hrpcd` instance runs in `standby` mode, `hrpc-mod-lora-mesh` initializes config validation only and does **not** open serial/BLE/SPI handles.
- On `hrpc-edge` cutover, the active slot flushes pending outbound queues and calls `yield_exclusive()`, then the newly promoted slot executes `acquire_exclusive()` and reconnects without dropping mesh node identity.

---

## 2. First-Class Provider: B&Q Station G3 (`bq_station_g3`)

Hardware reference for the **B&Q Station G3 – Modular Mesh Device** (B&Q Consulting / BQ Voyage):

| Component | Verified Hardware Specification | HRPC Handling |
| :--- | :--- | :--- |
| **Architecture** | Modular 3-board stack (motherboard + swappable MCU daughterboard + swappable RF daughterboard) | Auto-detects active MCU/RF pairing during probe |
| **Default MCU Board** | `BQESP32V1M` — ESP32-S3 (16 MB Flash, 8 MB PSRAM, Wi-Fi, BLE 5.0, 1.3" OLED, USB-C data/flash port) | Supported in **Attached Mode** via USB-C Serial, TCP/Wi-Fi, or BLE |
| **40-Pin GPIO MCU Socket** | Physically compatible with **Raspberry Pi Zero 2 W** | Supported in **Embedded Drop-In Mode** with `hrpc-rpi-os` running Linux-native `meshtasticd` (or future Rust SX1262 driver) |
| **Default RF Board** | `BQ35LORA900V1M` — Semtech SX1262 (US915: 850–930 MHz / EU868 variants) | Regional frequency, channel utilization, airtime, RSSI/SNR & neighbor reporting |
| **Power Amplifier (PA)** | High-output PA up to **35 dBm** across 4 jumper-configured tiers (higher tiers require higher supply voltage) | Surfaces PA tier / supply-voltage headroom warnings in telemetry |
| **RX LNA** | Dynamic Gain Control + dynamic impedance matching, physical bypass jumper | Exposes SNR / noise-floor telemetry for urban co-channel interference tuning |
| **Antenna Port** | External SMA connector | **Safety Rule**: Never transmit without antenna attached; interlock warning before high-power TX |
| **Power Inputs** | USB-C PD (**15V DC**) or DC5521 barrel (**9V–19V DC**, ≥ 25W; **never exceed 19V**) | Supply headroom advisory in `lora_mesh.status` |
| **Expansion I/O** | Grove GPS socket, Grove I2C socket (optional QWIIC / IO extension) | Normalizes GPS fix (lat/lon/alt/sats/HDOP) and attached I2C env sensors (temp/humidity/baro) |

### Two Supported Deployment Modes
1. **Attached Mode** (any Windows, macOS, or Linux HRPC node):
   - Station G3 keeps its stock `BQESP32V1M` (ESP32-S3) MCU daughterboard running Meshtastic or MeshCore firmware.
   - Connects to `mac-mini-m4`, `pc-9800x3d-5070`, `rog-flow-z13`, or `rog-ally-x` over USB-C Serial (preferred), LAN TCP/Wi-Fi, or BLE GATT.
   - Optional 1.3" OLED mirror pushes concise fleet status lines (e.g., active energy tier, Bluetti SoC, solar watts, active AI peer).
2. **Embedded Drop-In Mode** (`subprojects/hrpc-rpi-os` on **Raspberry Pi Zero 2 W**):
   - The ESP32-S3 daughterboard is swapped for an RPi Zero 2 W seated directly in the Station G3 40-pin GPIO socket.
   - Runs `hrpc-rpi-os` + `hrpc-edge` + dual-slot `hrpcd` + `meshtasticd` (or native Rust SX1262 SPI driver) inside ~1.5–3W total envelope.
   - Operates autonomously on Bluetti Elite 300 12V/USB-C PD DC rail even when every desktop PC, Mac, and Wi-Fi router is shut down.

---

## 3. HRPC-over-LoRa Off-Grid Micro-RPC Bridge

When Tailscale/WAN/LAN links are down, `hrpc-mod-lora-mesh` encapsulates tiny **CBOR/Protobuf micro-RPC frames (< 200 bytes)** over an opt-in private encrypted mesh channel:

| Frame Type | ID | Typical Size | Purpose |
| :--- | :---: | :---: | :--- |
| `HealthBeacon` | `0x01` | ~32 B | Compact node ID, uptime, OS/role flags, active energy tier, CPU temp |
| `EnergyAlert` | `0x02` | ~28 B | Bluetti SoC (%), solar PV W, grid-lost/restored flag, net W, est. runtime min |
| `PolicyCommand` | `0x03` | ~24 B | Signed off-grid action trigger (e.g., `shed_tier3`, `wake_hub`, `silence_beacon`) |
| `QueryRequest` | `0x04` | ≤ 160 B | Short off-grid text/LLM prompt routed to an online peer advertising `openai_compat` |
| `QueryReply` | `0x05` | ≤ 180 B | Compact summarized response chunk back to requesting field node |
| `Ack` | `0x06` | ~12 B | Sequence acknowledgment + RX RSSI/SNR |

### Guardrails
- **Duty-cycle & airtime budget**: Configurable max TX rate and beacon interval (e.g., 15 min in Tier 4 Survival Beacon, adaptive backoff on high channel utilization).
- **Authenticated commands**: `PolicyCommand` frames MUST carry a compact Ed25519 signature or HMAC derived from a pre-shared mesh key before any node acts on them.
- **RF Safety Interlock**: High-power TX test helpers require explicit `antenna_confirmed = true` in config and display a reminder that Station G3's 35 dBm PA must **never** be keyed without a properly matched external SMA antenna and compliant supply voltage (≤ 19V DC5521 / 15V USB-C PD).

---

## 4. RPC Surface

| Method | Access | Description |
| :--- | :--- | :--- |
| `lora_mesh.status` | Read | Connection state, provider, radio region, PA tier note, airtime, channel util, GPS fix |
| `lora_mesh.nodes` | Read | Known mesh neighbor table with SNR/RSSI, hops, battery, last-heard timestamp |
| `lora_mesh.send_text` | Write | Send UTF-8 message to broadcast or specific mesh node/channel |
| `lora_mesh.send_micro_rpc` | Write | Transmit a signed compact HRPC micro-RPC frame |
| `lora_mesh.display_push` | Write | Push up to 4 concise status lines to attached OLED (e.g., Station G3 1.3" screen) |
| `lora_mesh.telemetry_stream` | Stream | SSE/WS stream of incoming packets, RF metrics, GPS updates, and I2C sensor readings |

---

## 5. Configuration Schema (`[modules.lora_mesh]`)

```toml
[modules.lora_mesh]
enabled = false
provider = "bq_station_g3"      # "bq_station_g3" | "meshtastic" | "meshcore" | "mock"
protocol = "meshtastic"         # "meshtastic" | "meshcore"
transport = "serial"            # "serial" | "tcp" | "ble" | "local_daemon"
endpoint = ""                   # e.g. "/dev/ttyACM0", "COM4", "192.168.x.x:4403", or BLE addr
micro_rpc_enabled = false
beacon_interval_secs = 900
max_channel_util_pct = 25.0
antenna_confirmed = false       # Must be explicitly set true before enabling active TX
oled_status_mirror = false
```

---

## 6. Testing Strategy (`hrpc-hal-mock`)
- Deterministic loopback mock provider verifies CBOR micro-RPC encoding stays strictly `< 200 bytes`, signature rejection on tampered `PolicyCommand` frames, duty-cycle throttling, and dual-slot `yield_exclusive()` → `acquire_exclusive()` handoff on Windows, Linux, and macOS without radio hardware attached.
