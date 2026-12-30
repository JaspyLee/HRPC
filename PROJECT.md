# HRPC — Heterogeneous Remote Peer Control

**A singular, ultra-lightweight, modular Rust background service (`hrpcd`) that unifies hardware control, telemetry, power estimation, media/model sync, input/audio bridges, and compute orchestration into one cross-platform peer-to-peer daemon for Linux, Windows, and macOS.**

---

## 1. Vision & Design Principles

HRPC consolidates capabilities built across several standalone tools (`g-helper-X3D` / `g-helper-FlowZ13`, `sm-tray-glass`, `stability_matrix_files`, `wall_power`, `ds_bt_mic`, `gta_hud`, cross-machine LoRA training & LLM sorting bridges, and system/save utilities) into **one tiny, zero-bloat Rust service** that speaks natively to other HRPC instances on your network.

### Non-Negotiable Principles
1. **As Lightweight as Possible (Dual-Slot Parallel Budget)**:
   - The core daemon (`hrpcd`) is **headless** and pulls in zero native GUI / GPU rendering dependencies (`wgpu`, `winit`, Electron, .NET, Python).
   - Target idle footprint: **< 3–5 MB RSS** for the tiny stable edge router (`hrpc-edge`), **< 12–20 MB RSS** for the active `hrpcd` slot, and **< 5–10 MB RSS** for a warm standby `hrpcd` slot — **< 35 MB combined peak RSS** even while two full iterations run side-by-side during an upgrade!
   - **Zero-cost modularity**: Every subsystem is gated by both a **compile-time Cargo feature flag** and a **runtime `[modules.<id>] enabled = true|false`** toggle. Disabled modules allocate nothing and spawn zero threads.
2. **Zero-Downtime A/B (Blue/Green) Parallel Hot-Swap & Agent Auto-Deploy**:
   - Two complete daemon slots (`slot-a` and `slot-b`) can run **in parallel** on the same machine behind `hrpc-edge`.
   - While the active slot continues serving peers, web UI, hardware, and running external workloads (ComfyUI, LLMs, trainers, etc.), any agent session can build, stage, launch, and health-verify a new version in the standby slot — with zero Windows `.exe` file-lock collisions and zero interruption to running workloads.
   - Once verified, `hrpcctl deploy --sync-both` atomically promotes the new slot (with cooperative hardware lease handoff, detached workload adoption, and automatic rollback on failure), then automatically updates and launches the second slot to match.
3. **Hardware- & Software-Agnostic First**:
   - Core modules define **generic domain traits** (e.g., `SensorProvider`, `PowerTuner`, `RgbSurface`, `WorkloadDriver`, `AssetStore`, `JobBackend`, `AudioSink`).
   - Specific hardware or apps (AMD Ryzen SMU, ASUS WMI, NVIDIA NVML, RYUO III 22×16 matrix, DualSense HID, LG webOS, ComfyUI, Stability Matrix, CivitAI, Ollama/llama.cpp/MLX) are **pluggable providers** behind those traits — never baked into core logic or protocol schemas.
   - Any node running on any OS/hardware combination automatically probes what providers are available and advertises its exact **Capability Manifest** to peers and clients.
4. **Peer-to-Peer Native**:
   - Every machine runs the same `hrpcd` service. Any node can query, control, stream telemetry from, sync files with, or dispatch workloads to any authorized peer over the same RPC protocol.
   - Works seamlessly across heterogeneous fleets (e.g., Windows desktop GPU workstation, Windows/Linux handhelds, macOS laptops/desktops, Linux home servers, plus browser/mobile web clients).
5. **Crash-Isolated Safety Valve**:
   - Inspired by safe native-hook isolation: each module runs under a supervised task boundary. A panicking or faulting hardware driver marks *only that module* degraded/disabled with diagnostic logs rather than crashing `hrpcd`.
6. **First-Class Linux, Windows, and macOS Operation**:
   - Clean OS Hardware Abstraction Layer (`hrpc-hal`) with dedicated OS crates (`hrpc-hal-linux`, `hrpc-hal-windows`, `hrpc-hal-macos`) plus a platform-neutral `hrpc-hal-mock` so the entire protocol, mesh, and module logic compiles and tests cleanly on every OS.

---

## 2. Source Lineage & Genericization Map

Every prior project is distilled into a reusable, generic HRPC module with pluggable providers:

| Prior Project / Component | Original Scope | Genericized HRPC Module | Generic Abstraction & Pluggable Providers |
| :--- | :--- | :--- | :--- |
| `g-helper-X3D` (`src/wall_power.rs`) & Ally X `WallPowerTracker` | 9800X3D desktop & ROG Ally X wall wattage + PSU/VRM/UPS loss chain + fuzzy inference | `hrpc-mod-power` | `PowerTelemetrySource` + configurable `PowerTopology` (ATX 80+ Bronze/Gold/Plat/Ti, USB-C PD, Barrel, Battery; Direct/Surge/UPS wall path). Auto-selects exact sensors (RAPL, NVML, SMC/IOReport, hwmon, battery discharge) or falls back to fuzzy thermal/load inference. |
| `g-helper-X3D` (`src/hardware/{ryzen,smu,mobo,gpu,power,sensors}.rs`) & `g-helper-FlowZ13` | AMD 9800X3D SMU/PBO/CO, ASUS B650E-I 8-pt fan curves, RTX 5070 Ti NVML, Windows power overlays | `hrpc-mod-telemetry` + `hrpc-mod-tuning` | Capability-advertised `SensorProvider`, `ThermalFanController`, `PowerProfileController`, `CpuTuner`, `GpuTuner`. Pluggable drivers: `amd-smu`, `nvidia-nvml`, `amd-drm`, `linux-hwmon`, `asus-wmi`, `macos-iokit`, `os-power-plan`. Unsupported knobs stay hidden. |
| `g-helper-X3D` (`src/hardware/{aura,matrix}.rs`, `src/gta_hud.rs`) | ASUS Aura `0B05:19AF`, ROG RYUO III 22×16 matrix (rotation, edge fade, effects, screen mirror), GTA VI UDP HUD | `hrpc-mod-surfaces` | `RgbZoneDriver` (USB HID, OpenRGB, Win Dynamic Lighting, Linux sysfs LEDs) + `PixelMatrixDriver` (arbitrary `W×H`, continuous rotation, edge vignette, brightness calibration, procedural shaders, ambient sync) + generic `HudIngest` (UDP/RPC structured state bus for *any* game, system monitor, or remote peer alert). |
| `g-helper-X3D` (`src/modules/ds_bt_mic/`, `controllers.rs`, `haptics.rs`) & `dualsense-ps5-bridge` | DualSense BT Opus mic → Win32 WASAPI with drift resampling; 8-slot controller/haptics roster | `hrpc-mod-peripherals` | Generic `HidAudioBridge` (cross-platform HID input → codec decoder [Opus/PCM] → drift-compensated `AudioSink` [WASAPI / PipeWire / ALSA / CoreAudio]) + `ControllerRoster` + `HapticsDriver` (local or peer-routed). |
| `g-helper-X3D` (`src/hardware/{display,tv_wake,webos}.rs`) | LG C1 OLED WoL, HDMI-CEC, webOS LAN control, Win32 display settings | `hrpc-mod-av` | `DisplayControl` (DDC/CI, refresh, HDR, sleep/wake) + `NetworkAvDevice` (Wake-on-LAN, HDMI-CEC, LG webOS, generic HTTP/MQTT/CEC smart TVs & AVRs). Triggerable on local wake/controller connect or remotely from any HRPC peer. |
| `sm-tray-glass` (`src/{data,server}.rs`) | Stability Matrix & ComfyUI process control, live log SSE, package updates | `hrpc-mod-workloads` | Generic `ManagedWorkload` supervisor for *any* background/on-demand service (ComfyUI, llama.cpp, Ollama, vLLM, MLX server, Docker/Podman, custom scripts) with health checks, log streaming, start/stop/restart, and resource-unload hooks (e.g., `/free` VRAM before another job runs). |
| `sm-tray-glass` (`src/{civitai,sorter}.rs`) & `stability_matrix_files/__init__.py` | 1:1 tombstone-synced `/sm-images` & `/sm-models`, Recycle Bin deletes, CivitAI browser, LLM smart subfolder sorter | `hrpc-mod-assets` | Generic `SyncedVault` (manifest + tombstone 1:1 peer sync, safe trash deletion, configurable RO/RW ACLs, sidecar-aware atomic moves) + pluggable `RemoteRegistry` adapters (CivitAI, HuggingFace, generic HTTP) + `SmartClassifier` (rule/metadata scorer + optional OpenAI-compatible LLM endpoint on *any* peer). |
| `sm-tray-glass` (`src/trainer.rs`) | Cross-machine LoRA dataset bundle receiver, `sd-scripts`/`musubi`/`ai-toolkit` runner, auto-eval & filing | `hrpc-mod-jobs` | Generic peer-to-peer `JobRunner`: accepts signed/archived job bundles from any peer, enforces resource pre-emption (e.g., pausing a workload to free GPU VRAM), streams logs/progress, runs optional evaluation hooks, and publishes output artifacts back to the requesting peer or vault. |
| `g-helper-X3D` (`services.rs`, `updates.rs`) & Ludusavi save-backup workflow | ASUS service/task toggle, BIOS/driver update check, game-save vaulting | `hrpc-mod-ops` | Generic `OsServiceController` (`systemd` / Windows SCM + Task Scheduler / `launchd`), pluggable `UpdateFeed`, and optional `SnapshotSync` (periodic/on-demand save or config snapshots synced across peers). |
| Non-Steam-cloud save vaulting + multiplayer folder sync | Classified game/modpack library, owner/friend saves, internet & USB sneakernet sync | `hrpc-mod-library` | Host-scoped `FolderCatalog` (`library_host = false` by default; **only `pc-9800x3d-5070` hosts**), discrete `owner`/`friend-*`/`coop-*` save profiles (skipping verified Steam Cloud), `HRPC-Delta` fleet transfers, and isolated `HRPC-Drop v1` invite WebUI (Browser File System Access API, streaming `.tar`/`.zip`, sneakernet USB bundle, `MP-XXXX-XXXX` parity hash). |
| B&Q Station G3 (LoRa / Meshtastic / MeshCore) | Off-grid RF mesh base station & 40-pin RPi GPIO modular platform | `hrpc-mod-lora-mesh` | Generic `RadioMeshProvider` (USB Serial, TCP, BLE, local Linux `meshtasticd`/SPI) + first-class `bq_station_g3` provider (RF/SNR/GPS/I2C telemetry, OLED mirror, RF safety interlocks) + compact CBOR micro-RPC bridge (< 200 B). |
| Bluetti Elite 300 + Solar PV | 3 kWh LiFePO4 off-grid power station, 1.2 kW solar & 12V/30A DC rail | `hrpc-mod-energy` | Generic `EnergyStorageProvider` (Modbus TCP primary, BLE GATT off-grid fallback, NUT/EcoFlow/Victron extensible) + `bluetti_elite_300` provider + 4-tier off-grid AI policy + **12V DC WAN/Fiber backup routing** (ONT + C4000XG) with `WanHealthMonitor` liveness probing. |
| `sm-tray-glass` (`web/index.html`) & `g-helper-X3D` (`vendor/rust-glass`) | Tailscale Liquid Glass web UI & native DX12 Liquid Glass UI | `hrpc-web` + optional `hrpc-ui-glass` | Embedded static Liquid Glass web SPA served directly by `hrpcd` (auto-renders cards dynamically from peer `NodeManifest`s — works on desktop, iPad, iPhone). Optional standalone native `rust-glass` desktop client speaks the exact same HRPC API without bloating the daemon. |

---

## 3. Workspace & Crate Architecture

HRPC is a single Rust Cargo workspace with strict dependency direction so the core daemon stays minimal and OS-specific code never leaks into portable crates:

```text
hrpc/
├── Cargo.toml                      # Workspace manifest + shared release profile (opt-level="s", lto=true, strip=true)
├── PROJECT.md                      # This master specification
├── AGENTS.md                       # Multi-runner (Windows/Linux/macOS) collaboration & CI contract
├── hrpc.example.toml               # Annotated example node configuration
├── crates/
│   ├── hrpc-proto/                 # Pure no-IO protocol types: NodeManifest, Capability, RpcFrame, Event, Auth, Schema
│   ├── hrpc-core/                  # Module trait, ModuleRegistry, Supervisor (safety valve), EventBus, Config loader
│   ├── hrpc-mesh/                  # Peer discovery (Tailscale, mDNS, static), TLS/mTLS transport, RPC client/server, streaming
│   ├── hrpc-hal/                   # Portable OS abstraction traits (Service, Paths, Trash, Process, Audio, Hid, Sensors, Power)
│   ├── hrpc-hal-linux/             # Linux impl (systemd, sysfs/hwmon/RAPL/DRM, udev/hidraw, PipeWire/ALSA, XDG)
│   ├── hrpc-hal-windows/           # Windows impl (SCM/TaskSched, WMI/NVML/PawnIO/SMU, Win32 HID, WASAPI, Recycle Bin)
│   ├── hrpc-hal-macos/             # macOS impl (launchd, IOKit/SMC/IOReport/pmset, IOHIDManager, CoreAudio, Trash)
│   ├── hrpc-hal-mock/              # Deterministic in-memory HAL for cross-OS unit/integration tests
│   └── hrpc-web/                   # Optional embedded Liquid Glass SPA + HTTP/SSE/WebSocket gateway (feature-gated)
├── modules/                        # All opt-in via Cargo features AND runtime config
│   ├── hrpc-mod-telemetry/         # Generic sensor polling & time-series ring buffer
│   ├── hrpc-mod-power/             # Wall power loss-chain & fuzzy inference engine
│   ├── hrpc-mod-tuning/            # Profiles, CPU/APU/GPU/fan drivers behind capability flags
│   ├── hrpc-mod-surfaces/          # Generic RGB zones, rotated pixel matrices, generic HUD UDP/RPC ingest
│   ├── hrpc-mod-peripherals/       # Controller roster, haptics, HID-to-OS audio bridge (Opus/PCM)
│   ├── hrpc-mod-av/                # Display control, WoL, HDMI-CEC, smart TV/AVR LAN control
│   ├── hrpc-mod-workloads/         # Managed process/service supervisor (ComfyUI, LLMs, custom runners)
│   ├── hrpc-mod-assets/            # Tombstone-synced vaults, remote registries, smart metadata/LLM classifier
│   ├── hrpc-mod-jobs/              # Cross-peer compute/training/eval job runner
│   ├── hrpc-mod-ops/               # OS service manager, update feeds, snapshot/save sync
│   ├── hrpc-mod-lora-mesh/         # Generic LoRa/sub-GHz mesh & micro-RPC (B&Q Station G3 provider)
│   ├── hrpc-mod-energy/            # Generic battery/solar telemetry & off-grid policy (Bluetti Elite 300 provider)
│   └── hrpc-mod-library/           # Host-scoped folder/game catalog, discrete save profiles, HRPC-Delta & HRPC-Drop v1
├── bins/
│   ├── hrpc-edge/                  # Ultra-tiny (<5 MB) immutable edge proxy, OS service root, & A/B slot supervisor
│   ├── hrpcd/                      # The ultra-light headless background service daemon (runs in slot-a and/or slot-b)
│   ├── hrpcctl/                    # Tiny CLI client (inspect fleet, call RPCs, tail logs, service install, A/B deploy)
│   └── hrpc-tray/                  # Optional lightweight OS tray / macOS menu bar companion (talks to local hrpc-edge)
├── subprojects/
│   ├── hrpc-rpi-os/                # Custom ultralite headless Linux + Rust hybrid OS for RPi (Zero 2 W / 4 / 5)
│   └── nodes/                      # Per-device deployment blueprints & example node configs
│       ├── pc-9800x3d-5070/        # Primary Windows 11 AI/GPU desktop & surfaces node
│       ├── pc-i7-8700-4060/        # Secondary GPU / WoL worker & backup vault mirror
│       ├── mac-mini-m4/            # 24/7 low-power macOS hub, MLX LLM & energy coordinator
│       ├── rog-ally-x/             # Portable Linux handheld & native Linux HAL runner
│       └── rog-flow-z13/           # Portable Windows AI Director & job dispatcher
└── packaging/
    ├── linux/                      # systemd unit templates (user & system), udev rules, .deb/.rpm/Arch specs
    ├── windows/                    # Windows Service / Task Scheduler install scripts, MSI/winget manifest
    └── macos/                      # launchd plist templates (LaunchAgent / LaunchDaemon), Homebrew formula
```

### Dependency Rules
- `hrpc-proto` depends **only** on `serde`, `serde_json` / `ciborium` (CBOR), and minimal std types.
- `modules/*` depend **only** on `hrpc-proto`, `hrpc-core`, and `hrpc-hal` (plus optional vendor crates behind Cargo features like `driver-nvml`, `driver-amd-smu`, `driver-asus-wmi`, `driver-ryuo`, `codec-opus`).
- `hrpcd` compiles cleanly on **Linux, Windows, and macOS** with `--no-default-features` (core mesh + health only, ~3–5 MB binary) or with any combination of module features.

---

## 3.5 Zero-Downtime Dual-Slot (A/B) Parallel Execution & Agent Auto-Update

HRPC is engineered from day one so **two complete daemon iterations (`slot-a` and `slot-b`) can run concurrently** with minimal memory overhead, enabling zero-downtime live upgrades triggered automatically by any AI agent session or CLI command.

### Runtime Topology
```text
                  ┌──────────────────────────────────────────────┐
Peers / Web / CLI │  hrpc-edge (immutable OS service, <5 MB RSS) │
  (:7472 / IPC) ──►  • Owns public TLS port & stable local IPC   │
                  │  • Routes traffic to active slot (A or B)    │
                  │  • Auto-rollback if promoted slot faults     │
                  └──────────────┬───────────────┬───────────────┘
                                 │               │
                 ┌───────────────▼───┐       ┌───▼───────────────┐
                 │  slots/a/hrpcd    │       │  slots/b/hrpcd    │
                 │  [ACTIVE]         │       │  [STANDBY/VERIFY] │
                 │  • Serving RPCs   │       │  • Newly built    │
                 │  • Owns HW leases │       │  • Passing probes │
                 │  • <15-20 MB RSS  │       │  • <5-10 MB RSS   │
                 └─────────┬─────────┘       └───────────────────┘
                           │ (detached process group / PID handoff)
                  ┌────────▼─────────────────────────────────────┐
                  │  Managed Workloads (ComfyUI, LLMs, Trainers) │
                  │  Survive slot cutover with zero restarts!    │
                  └──────────────────────────────────────────────┘
```

### Slot Lifecycle & Cooperative Handoff Protocol
1. **Isolated Slot Directories**:
   - Binaries live in `<data_dir>/slots/a/hrpcd[.exe]` and `<data_dir>/slots/b/hrpcd[.exe]` with an atomic `<data_dir>/slots/state.json` pointer.
   - Because the standby slot is a separate binary path, **Windows never encounters executable file-lock errors** when replacing the standby slot while the active slot is serving.
2. **Standby Mode (`hrpcd --slot b --role standby`)**:
   - Boots the core runtime, validates config and module initialization, binds its private loopback port (`127.0.0.1:7473` for A, `127.0.0.1:7474` for B) and slot IPC socket/pipe, and exposes `core.health` + `core.manifest`.
   - Does **not** grab exclusive hardware handles (USB HID, audio sinks, UDP HUD sockets) or spawn duplicate managed workloads while in `standby`.
3. **Detached Workload Adoption**:
   - External programs supervised by `hrpc-mod-workloads` and `hrpc-mod-jobs` (e.g., ComfyUI, `llama-server`, LoRA trainers) are spawned detached (Unix `setsid` / Windows `CREATE_BREAKAWAY_FROM_JOB` + persisted `state/workloads.json` with PID, start timestamp, and health URL).
   - When the active slot hands off, it does **not** terminate managed workloads; the newly promoted slot reads `state/workloads.json`, verifies live PIDs/health probes, and seamlessly adopts supervision and log tailing.
4. **Atomic Cutover & Exclusive Lease Handoff**:
   - `hrpc-edge` orchestrates a 4-step cutover:
     1. `standby.verify()` — checks protocol compatibility, module health, and optional self-test RPCs.
     2. `active.yield_exclusive()` — flushes pending state and cleanly releases exclusive hardware/UDP leases while continuing to drain in-flight HTTP/blob requests.
     3. `standby.assume_active()` — acquires exclusive hardware leases, adopts running workloads, and confirms readiness; `hrpc-edge` atomically flips the active route to the new slot.
     4. **Rollback Watchdog (default 10 s)**: if the newly promoted slot crashes or fails heartbeat checks during the stabilization window, `hrpc-edge` immediately flips back to the previous slot and restores its leases.
5. **Dual-Slot Convergence (Agent-Driven Auto-Sync)**:
   - Once the promoted slot passes its stabilization window and the old slot drains cleanly, `hrpcctl deploy --sync-both` automatically updates the now-standby slot to the exact same verified binary and launches it in warm `standby` (or parks it in cold `standby` per `slots.standby_mode`), leaving **both slots updated, verified, and ready** for the next iteration.
   - Because `hrpc-edge` itself exposes a signed `edge.deploy` / `edge.promote` / `edge.rollback` control API over local IPC (and optionally authorized peer RPC), **any local or remote agent session** can safely compile, push, verify, promote, and sync both slots across Windows, Linux, and macOS with a single command:
     ```bash
     hrpcctl deploy --from target/release/hrpcd --sync-both
     ```

---

## 4. Peer-to-Peer Mesh & Wire Protocol (`hrpc-proto` + `hrpc-mesh`)

### 4.1 Discovery (Zero-Config Across Your Fleet)
Discovery plugins run in parallel and merge into a single live `PeerTable`:
1. **Tailscale Provider (Primary for multi-network / mobile / WAN)**:
   - Queries local Tailscale daemon (`tailscale status --json` or LocalAPI Unix socket/named pipe) to discover online tailnet peers, their Tailscale IPs, MagicDNS names, OS tags, and node IDs.
   - Probes configured HRPC port (default `7472`) or MagicDNS SRV/HTTPS path; supports `tailscale serve` integration out of the box.
2. **mDNS / DNS-SD Provider (LAN Fallback & Offline Operation)**:
   - Broadcasts and browses `_hrpc._tcp.local.` with TXT records carrying `node_id`, `proto_ver`, and `fingerprint`. Works with zero Tailscale dependency on any local network.
3. **Static Peer List (Explicit / Headless / Routed)**:
   - Configured in `hrpc.toml` (`[[mesh.static_peers]]`) with hostname/IP, port, and pinned public key.

### 4.2 Transport & Security
- **Primary Transport**: HTTP/2 + WebSocket over TLS 1.3 (or optional QUIC transport feature), allowing:
  - Unary request/response RPCs (`POST /hrpc/v1/call`)
  - Multiplexed pub/sub event & log streams (`GET /hrpc/v1/stream` via WebSocket or SSE)
  - Zero-copy chunked binary transfers for asset sync, media previews, and job bundles (`PUT/GET /hrpc/v1/blob/...`)
  - Seamless compatibility with reverse proxies (`tailscale serve`, Caddy, Nginx) and browser/mobile Safari clients.
- **Identity & Auth**:
  - Every node generates a persistent **Ed25519 keypair** (`node_id = blake3(pubkey)`).
  - **Trust modes** (configurable per node):
    - `tailnet`: Trust peers authenticated via Tailscale identity/WhoIs + matching tailnet ACL tag.
    - `paired` (mTLS / Ed25519 challenge-response): Explicit peer pairing via short-lived join token (`hrpcctl pair`) — works on any LAN/WAN without Tailscale.
    - `scoped_tokens`: Per-client capability tokens (e.g., read-only telemetry token for a dashboard, RW sync token for a specific vault).
- **Wire Encoding**:
  - Negotiated via `Content-Type`: **CBOR** (`application/cbor`) for compact binary peer-to-peer traffic, **JSON** (`application/json`) for web UI, CLI, and human debugging — backed by the exact same Rust `serde` structs.

### 4.3 Capability Negotiation (`NodeManifest`)
When two HRPC peers connect (or when `hrpc-web` / `hrpcctl` connects), each node exchanges a compact `NodeManifest`:

```json
{
  "protocol_version": 1,
  "node_id": "hrpc_9f3a...",
  "hostname": "workstation-01",
  "os": "windows",
  "arch": "x86_64",
  "hardware_summary": {
    "cpu": "AMD Ryzen 7 9800X3D",
    "gpus": [{ "name": "RTX 5070 Ti", "vram_mb": 16384 }],
    "ram_mb": 65536
  },
  "modules": [
    {
      "id": "power",
      "version": "0.1.0",
      "status": "active",
      "capabilities": ["wall_estimate", "topology_config", "session_kwh"]
    },
    {
      "id": "jobs",
      "version": "0.1.0",
      "status": "active",
      "capabilities": ["bundle_upload", "gpu_preempt", "backend:sd-scripts", "backend:musubi"]
    }
  ]
}
```

### 4.4 Transparent Cross-Peer Routing
Any HRPC call accepts an optional `target` (`local`, a specific `node_id` / hostname, or a capability selector like `capability:llm_classifier` or `capability:gpu_vram>=16000`):
- **Example 1**: Node A (`assets` smart sorter) needs an LLM classification → asks HRPC mesh for any peer advertising `workload:openai_compat` → routes seamlessly to whichever Mac/Z13/Linux box is currently online and serving an LLM, with no hardcoded URL!
- **Example 2**: Node B (MacBook or Z13) submits a LoRA dataset bundle → HRPC mesh routes it to the peer advertising `jobs:backend:musubi` + highest free VRAM → that peer frees its local ComfyUI workload, runs training, streams live logs back to Node B, runs eval, and syncs resulting weights back to the shared vault.
- **Example 3**: Node C (Linux handheld or iPhone via Liquid Glass web UI) checks fleet wall power, triggers `av.wake_tv` on the living-room Windows PC, or pushes live telemetry/HUD status onto a desktop pixel matrix.

---

## 5. Core Module Contracts (`hrpc-core` & `modules/*`)

Every module implements a single lightweight async trait:

```rust
#[async_trait]
pub trait HrpcModule: Send + Sync {
    fn descriptor(&self) -> ModuleDescriptor;
    fn capabilities(&self) -> Vec<Capability>;
    async fn start(&self, ctx: ModuleContext) -> Result<(), ModuleError>;
    async fn stop(&self) -> Result<(), ModuleError>;
    async fn health(&self) -> ModuleHealth;
    async fn handle_rpc(&self, method: &str, params: Payload) -> Result<Payload, RpcError>;
    fn subscribe(&self, topic: &str) -> Option<EventStream> { None }
}
```

### Genericized Module Specifications

1. **`telemetry` (`hrpc-mod-telemetry`)**:
   - Unified normalized readings (`cpu_temp_c`, `cpu_pkg_w`, `gpu_temp_c`, `gpu_w`, `vram_used_mb`, `ram_used_mb`, `fan_rpm[]`, `battery_pct`, `battery_w`, `net_bps`).
   - Adaptive polling: slows to low-frequency (or pauses high-cost sensors) when no local/remote subscribers are listening, keeping background CPU near zero.
2. **`power` (`hrpc-mod-power`)**:
   - Platform-agnostic Wall Power Estimator & Fuzzy Inference engine (evolved from `wall_power.rs`).
   - Models the complete chain (`silicon -> VRM/aux -> rail/cable -> PSU/PD efficiency curve -> wall cord/surge/UPS loss`) with exact uncertainty bands (`low_w..high_w`), confidence level (`Direct` / `Partial` / `FuzzyInferred`), session Wh, and daily kWh.
   - Fleet aggregation: any HRPC node can sum live wall wattage & daily energy across all connected peers.
3. **`tuning` (`hrpc-mod-tuning`)**:
   - Unified performance profiles (`silent`, `balanced`, `performance`, plus user-defined presets) that fan out to whichever hardware tuners exist on the host:
     - **Windows**: Power plans/overlays, AMD SMU / PawnIO / Ryzen Master SDK (optional driver), NVIDIA NVML power limits, ASUS/generic WMI fan curves.
     - **Linux**: `power-profiles-daemon` / `cpufreq` / `amd_pstate`, `ryzenadj` / `hwmon` PWM fans, `amdgpu` / NVIDIA `nvml` power caps, `asusctl` / `platform_profile`.
     - **macOS**: `pmset` / Low Power Mode / thermal pressure monitoring / SMC fan telemetry (read-only by default, opt-in control where supported).
4. **`surfaces` (`hrpc-mod-surfaces`)**:
   - **RGB Zones**: Normalized HSV/RGB + saturation/brightness pipeline driving USB HID controllers, OpenRGB servers, Windows Dynamic Lighting, or Linux sysfs LEDs. Supports dynamic ambient sync from any matrix or display.
   - **Pixel Matrices**: Arbitrary `W×H` canvas, continuous `0°–359°` rotation mapping, configurable edge vignette fade, brightness curve remapping, built-in procedural effects, GIF/image playback, and optional screen-region capture.
   - **Generic HUD Bus**: Local UDP + HRPC RPC schema (`hud.patch`) so games, mods, or remote peers can push arbitrary meters/icons/alerts to any node's matrix or RGB zones.
5. **`peripherals` (`hrpc-mod-peripherals`)**:
   - Cross-platform HID device watcher & controller roster (battery, connection type, slot assignment, haptics/trigger commands).
   - **HID Audio Bridge**: Generalized from `ds_bt_mic` — reads encoded/PCM microphone frames from USB/BT HID peripherals (e.g., DualSense `0x31`/`0x32` 48 kHz Opus), applies adaptive clock-drift resampling, and renders to any OS virtual/physical audio endpoint (WASAPI on Windows, PipeWire/ALSA on Linux, CoreAudio on macOS).
6. **`av` (`hrpc-mod-av`)**:
   - Display power/input/refresh/HDR helpers + network AV control (Wake-on-LAN magic packets, HDMI-CEC CLI/libcec adapter, LG webOS WebSocket protocol, generic webhook/TCP device templates).
   - Event automation hooks: e.g., "when controller connects on node X, invoke `av.wake` on node Y".
7. **`workloads` (`hrpc-mod-workloads`)**:
   - Generic lifecycle manager for external apps/servers defined declaratively in `hrpc.toml` (command, working dir, env, health probe URL, VRAM/RAM release endpoint, auto-restart policy, log ring buffer).
   - Works identically for ComfyUI, Stability Matrix, `llama-server`, Ollama, `mlx_lm.server`, or any user tool — no hardcoded paths or app assumptions.
8. **`assets` (`hrpc-mod-assets`)**:
   - **Synced Vaults**: Named directory roots with explicit `read_only` / `read_write` / `trash_delete` ACLs, SHA-256 manifests, and bounded tombstone logs (`.hrpc_tombstones.json`) for 1:1 multi-peer sync without accidental resurrection of deleted files.
   - **Sidecar-Aware Organization**: Moves/deletes primary files together with configurable sidecar patterns (`.json`, `.info`, `.preview.*`, `.sha256`).
   - **Smart Classifier**: Rule + metadata + optional OpenAI-compatible LLM classifier (local or peer-routed via `hrpc-mesh`) using user-defined taxonomy schemes in TOML/JSON.
   - **Pluggable Remote Registries**: Optional adapters (CivitAI, HuggingFace, direct URL) with resumable chunked downloads, version/update detection, and one-click upgrade.
9. **`jobs` (`hrpc-mod-jobs`)**:
   - Generic compute/training/evaluation bridge: accepts validated zip/tar bundles (with strict path-traversal & size guards), queues jobs, invokes pre-job resource hooks (e.g., `workloads.free_vram`), runs pluggable backend executors (defined in config/plugins, e.g., `sd-scripts`, `musubi-tuner`, `ai-toolkit`, `ffmpeg`, custom scripts), streams stdout/stderr via SSE/WS, runs optional post-job eval/filing hooks, and exposes artifacts for peer pull.
10. **`ops` (`hrpc-mod-ops`)**:
    - Unified OS service/scheduled-task toggle & inspection (`systemd`, Windows SCM/Task Scheduler, `launchd`).
    - Pluggable software/driver update feed checker.
    - Optional snapshot/save-file sync hook (can wrap tools like `ludusavi` or native incremental file snapshots across HRPC vaults).
11. **`lora_mesh` (`hrpc-mod-lora-mesh`)** — see [modules/hrpc-mod-lora-mesh/PROJECT.md](file:///P:/hrpc/modules/hrpc-mod-lora-mesh/PROJECT.md):
    - Vendor-agnostic `RadioMeshProvider` supporting USB Serial, TCP/Wi-Fi, BLE, and local Linux `meshtasticd`/SPI (`Meshtastic` / `MeshCore`).
    - First-class **B&Q Station G3** provider covering both Attached Mode (ESP32-S3 `BQESP32V1M`) and Embedded Drop-In Mode (RPi Zero 2 W on 40-pin GPIO socket), RF/SNR/GPS/I2C telemetry, OLED mirror, RF safety interlocks, and signed `< 200 B` CBOR micro-RPC bridge for WAN-down operation.
12. **`energy` (`hrpc-mod-energy`)** — see [modules/hrpc-mod-energy/PROJECT.md](file:///P:/hrpc/modules/hrpc-mod-energy/PROJECT.md):
    - Vendor-agnostic `EnergyStorageProvider` with dual zero-cloud local transports (Modbus TCP primary + BLE GATT automatic off-grid fallback).
    - First-class **Bluetti Elite 300** provider (`3,014.4 Wh` LiFePO4, `1,200W` PV, `2,400W` AC, `≤10 ms` UPS, `12V/30A` XT90 DC rail) driving a closed-loop 4-tier off-grid AI & networking policy engine with **12V DC Fiber ONT + C4000XG outage internet backup** (`WanHealthMonitor` + optional per-channel `DcLoadRouter`), hysteresis, and guarded output switching (`allow_output_switching = false` by default).
13. **`library` (`hrpc-mod-library`)** — see [modules/hrpc-mod-library/PROJECT.md](file:///P:/hrpc/modules/hrpc-mod-library/PROJECT.md):
    - Explicitly host-scoped classified folder/game catalog (`role = "client"`, `library_host = false` by default; **hosted exclusively on `pc-9800x3d-5070`**).
    - Discrete multi-user PC & **per-emulator save profiles** (`owner`, `friend-<id>`, `coop-<group>`) with automatic pre-swap snapshot generations, **≥ 2 active-peer quorum consensus (`min_sync_peers = 2`)**, **First-Boot New-Game Signature Learning (`FirstBootBaseline` — empty-target-only rule + immutable compressed `.bkp` fallback archive)** + **4-layer `ProgressGuard`**, **automatic central save redirection (`SaveRedirector` — unprivileged NTFS junctions / POSIX symlinks keeping expected defaults intact)**, **corruption guard** (`saves.audit`), **per-host graphics config isolation**, **async save-only relay spool** for sleeping hosts, cross-OS Windows/Linux-Proton/macOS adapters (native saves default; save states off & version-tagged), optional tagged overlays (`skip_tags`), cross-GPU shader-cache exclusion, `hrpcctl run` auto-sync wrapper, and `skip_verified_steam_cloud = true`.
    - Supports both fleet **`HRPC-Delta`** (4 MiB `BLAKE3` chunks over `hrpc-mesh`) and zero-client **`HRPC-Drop v1`** via a strictly isolated invite-only WebUI (`/invite/<token>`) for **Internet** (File System Access API / streaming `.tar`/`.zip` / scripts) and **Sneakernet** (USB drive export + hybrid internet top-up) with deterministic `MP-XXXX-XXXX` multiplayer parity fingerprints and emulator Netplay version locks.

---

## 6. Cross-Platform OS Provisions (Linux, Windows, macOS)

| Concern | Linux (`hrpc-hal-linux`) | Windows (`hrpc-hal-windows`) | macOS (`hrpc-hal-macos`) |
| :--- | :--- | :--- | :--- |
| **Background Service** | `systemd` user unit (`~/.config/systemd/user/hrpcd.service`) or system unit (`/etc/systemd/system/hrpcd.service`) | Windows Service (SCM) for headless/elevated mode OR Task Scheduler (`ONLOGON`) for user-session HID/tray access | `launchd` `LaunchAgent` (`~/Library/LaunchAgents/dev.hrpc.daemon.plist`) or `LaunchDaemon` (`/Library/LaunchDaemons/...`) |
| **Config / Data / Cache** | XDG (`~/.config/hrpc`, `~/.local/share/hrpc`, `~/.cache/hrpc`) or `/etc/hrpc` | `%APPDATA%\hrpc` / `%ProgramData%\hrpc`, `%LOCALAPPDATA%\hrpc\cache` | `~/Library/Application Support/hrpc`, `~/Library/Caches/hrpc` |
| **Privileged Hardware Access** | Unprivileged by default; optional `udev` rules for HID/USB & `hwmon`/RAPL group permissions (no full root required) | Unprivileged by default; optional split privilege helper or elevated service for SMU/PawnIO/WMI/SCM | Unprivileged by default; respects macOS TCC permissions (Input Monitoring / Local Network / Screen Recording only when those modules are enabled) |
| **Safe Trash Delete** | FreeDesktop Trash spec (`~/.local/share/Trash`) | Win32 `IFileOperation` / `SHFileOperationW` (`FOF_ALLOWUNDO`) | Foundation / `NSFileManager::trashItemAtURL` |
| **Audio Sink (HID Bridge)** | PipeWire / ALSA virtual sink | WASAPI shared/exclusive render endpoint | CoreAudio HAL output / BlackHole / virtual device |
| **Optional Tray / Menu Bar** | StatusNotifierItem (AppIndicator / Ayatana) | Win32 Shell NotifyIcon (`hrpc-tray`) | Cocoa `NSStatusItem` menu bar app (`hrpc-tray`) |
| **Local IPC (CLI/Tray → Daemon)** | Unix domain socket (`$XDG_RUNTIME_DIR/hrpc.sock`) | Windows Named Pipe (`\\.\pipe\hrpc`) or loopback TLS | Unix domain socket (`~/Library/Caches/hrpc/hrpc.sock`) |

### Single-Command Service Provisioning
`hrpcctl service install|uninstall|status|restart` generates and registers the native service manifest for the current OS automatically.

---

## 7. Lightweight UI & Client Model

To keep `hrpcd` ultra-light while preserving the rich visual experience from `g-helper-X3D` and `sm-tray-glass`:
1. **Headless Daemon (`hrpcd`)**: Runs 24/7 with zero GUI dependencies.
2. **Embedded Liquid Glass Web UI (`hrpc-web`, optional Cargo feature)**:
   - Compressed static HTML/CSS/JS embedded at compile time (~150–300 KB gzipped), served over the daemon's HTTPS/Tailscale listener.
   - **Fleet-aware & Capability-driven**: Shows a node switcher for every online HRPC peer and dynamically renders only the tabs/controls advertised in that peer's `NodeManifest` (responsive across desktop, iPad, and mobile Safari).
3. **CLI (`hrpcctl`)**: Instant scriptable control across local and remote nodes (`hrpcctl peers`, `hrpcctl call workstation-01 power.status`, `hrpcctl logs workstation-01 comfyui -f`).
4. **Optional Tray / Menu Bar (`hrpc-tray`)**: Tiny separate binary (~2–4 MB) for quick profile switches, module toggles, and opening the Liquid Glass UI.
5. **Optional Native Desktop GUI (`hrpc-ui-glass`)**: Future standalone `rust-glass` (DX12/Metal/Vulkan `wgpu`) client consuming the exact same HRPC API — zero impact on `hrpcd` memory or compile time.

---

## 8. Multi-Runner Cooperation Model (Windows / Linux / macOS)

HRPC is explicitly structured so multiple runners (human developers or AI agents running on Windows, Linux, and macOS machines) can build, test, and verify OS-native backends in parallel against a single source of truth:

1. **Shared Git Repository as Single Source of Truth**:
   - All OS runners pull/push feature branches (`feat/<os>-<module>`, e.g., `feat/linux-hal-hwmon`, `feat/macos-hal-iokit`, `feat/win-driver-smu`).
   - Protocol changes (`crates/hrpc-proto/`) are always versioned and merged to `main` first so OS runners never drift.
2. **Strict OS Isolation**:
   - Windows runners own `crates/hrpc-hal-windows/` and Windows-only drivers; Linux runners own `crates/hrpc-hal-linux/`; macOS runners own `crates/hrpc-hal-macos/`.
   - Every portable crate and module must compile and pass `cargo test` on **all three OSes** using `hrpc-hal-mock`.
3. **Cross-OS Conformance Suite**:
   - `hrpc-proto` + `hrpc-mesh` include deterministic wire-format golden tests and a loopback multi-node peer test (`two_nodes_discover_negotiate_and_route_rpc`) that runs identically on Windows, Linux, and macOS.
   - Live cross-OS smoke tests run directly over Tailscale between real Windows, Linux, and macOS nodes once Phase 1 (`hrpcd` + `hrpc-mesh`) is online.
4. **See [AGENTS.md](file:///P:/hrpc/AGENTS.md)** for the exact branching, handoff, verification, and runner-cooperation rules.

---

## 8.5 Sub-Projects & Fleet Blueprints

Device-specific and hardware-interop blueprints live outside core crates so every core trait stays generic:

| Sub-Project | Kind | OS / Target | Summary |
| :--- | :--- | :--- | :--- |
| [pc-9800x3d-5070](file:///P:/hrpc/subprojects/nodes/pc-9800x3d-5070/PROJECT.md) | Device node | Windows 11 (`x86_64`) | Primary GPU/AI workstation, LoRA trainer, synced vault, RYUO III/Aura/LG C1/DualSense host |
| [pc-i7-8700-4060](file:///P:/hrpc/subprojects/nodes/pc-i7-8700-4060/PROJECT.md) | Device node | Windows 11 / Linux (`x86_64`) | Secondary GPU worker, WoL burst node, backup vault mirror |
| [mac-mini-m4](file:///P:/hrpc/subprojects/nodes/mac-mini-m4/PROJECT.md) | Device node | macOS (`aarch64`) | 24/7 ultra-efficient hub, MLX LLM/classifier, Bluetti coordinator, Station G3 gateway, web UI host |
| [rog-ally-x](file:///P:/hrpc/subprojects/nodes/rog-ally-x/PROJECT.md) | Device node | Linux (`x86_64`) | Portable handheld, native Linux HAL runner, save-sync peer, field terminal |
| [rog-flow-z13](file:///P:/hrpc/subprojects/nodes/rog-flow-z13/PROJECT.md) | Device node | Windows 11 (`x86_64`) | Portable AI Director (`LocalAI`/`LM-Runner`), LoRA dataset bundler & remote job dispatcher |
| [hrpc-rpi-os](file:///P:/hrpc/subprojects/hrpc-rpi-os/PROJECT.md) | Custom OS | Linux + Rust (`aarch64-musl`) | Ultralite headless read-only OS for RPi Zero 2 W (Station G3 drop-in) & RPi 4/5 edge hub |
| [hrpc-mod-lora-mesh](file:///P:/hrpc/modules/hrpc-mod-lora-mesh/PROJECT.md) | Interop module | Cross-platform | Generic LoRa mesh & `< 200 B` micro-RPC bridge with **B&Q Station G3** provider |
| [hrpc-mod-energy](file:///P:/hrpc/modules/hrpc-mod-energy/PROJECT.md) | Interop module | Cross-platform | Generic battery/solar telemetry & 4-tier off-grid AI policy with **Bluetti Elite 300** provider |
| [hrpc-mod-library](file:///P:/hrpc/modules/hrpc-mod-library/PROJECT.md) | Interop module | Cross-platform | Host-scoped folder/game catalog (X3D PC only), discrete save profiles, `HRPC-Delta` & `HRPC-Drop v1` invite/sneakernet sync |

---

## 9. Phased Roadmap & Acceptance Milestones

### Phase 0 — Workspace Skeleton, Core Contracts & Dual-Slot Runtime
- Initialize Cargo workspace (`hrpc-proto`, `hrpc-core`, `hrpc-mesh`, `hrpc-hal`, `hrpc-hal-{windows,linux,macos,mock}`, `hrpc-edge`, `hrpcd`, `hrpcctl`).
- Define `NodeManifest`, `HrpcModule`, `RpcFrame`, CBOR/JSON framing, Ed25519 node identity, `hrpc.toml` config parser, and `slot-a` / `slot-b` state & lease-handoff contracts.
- **Exit criterion**: `cargo test --workspace` passes on Windows, Linux, and macOS; `hrpc-edge` can launch `slot-a` and `slot-b` side-by-side locally, promote `b`, auto-rollback on simulated fault, and sync both slots via `hrpcctl deploy --sync-both`.

### Phase 1 — Peer Mesh, Discovery & OS Service Provisions
- Implement Tailscale discovery + mDNS LAN discovery + static peer table + TLS/paired auth + unary RPC & WebSocket/SSE streaming.
- Implement `hrpcctl peers`, `hrpcctl ping <peer>`, `hrpcctl call <peer> <module.method>`, and `hrpcctl service install` (registering immutable `hrpc-edge`) for `systemd`, Windows SCM/Task Scheduler, and `launchd`.
- **Exit criterion**: Real Windows, macOS, and Linux nodes discover each other over Tailscale/LAN, exchange `NodeManifest`s, pass cross-peer RPC + streaming smoke tests at < 20 MB RSS active (< 35 MB peak dual-slot), and survive a live `hrpcctl deploy --sync-both` without dropping peer visibility.

### Phase 2 — Portable Telemetry, Wall Power & Embedded Liquid Glass Web UI
- Port & genericize `hrpc-mod-telemetry` and `hrpc-mod-power` (from `wall_power.rs` + OS HAL sensor providers for Win/Linux/macOS).
- Build minimal `hrpc-web` fleet dashboard dynamically rendering nodes, telemetry, wall power, and module status.
- **Exit criterion**: Fleet-wide live telemetry + wall wattage aggregation visible from any browser/iPad/phone over Tailscale.

### Phase 3 — Workloads, Synced Asset Vaults, Library/Save Sync & Cross-Peer Job Bridge
- Port & genericize `hrpc-mod-workloads`, `hrpc-mod-assets` (tombstone 1:1 sync, sidecar moves, generic smart classifier + pluggable registries), `hrpc-mod-library` (host-scoped catalog, discrete non-Steam-cloud save profiles, `HRPC-Delta`, isolated `HRPC-Drop v1` invite WebUI & sneakernet bundles), and `hrpc-mod-jobs` (from `sm-tray-glass` + `stability_matrix_files`).
- **Exit criterion**: Any peer can supervise local workloads, sync media/model vaults 1:1 with safe trash deletes, classify via peer-routed LLM, sync discrete save profiles across Windows/Linux-Proton, share an invited `MP-XXXX-XXXX`-verified folder over Internet or Sneakernet, and dispatch compute/training bundles to a GPU peer.

### Phase 4 — Hardware Tuning, Surfaces, Peripherals & AV Control
- Port & genericize `hrpc-mod-tuning` (profiles/fans/CPU/GPU), `hrpc-mod-surfaces` (RGB + rotated pixel matrices + generic HUD bus), `hrpc-mod-peripherals` (controller roster + cross-platform HID Opus audio bridge), `hrpc-mod-av` (WoL/CEC/webOS/displays), and `hrpc-mod-ops` (OS services/updates/snapshots).
- **Exit criterion**: Feature parity with `g-helper-X3D` / `g-helper-FlowZ13` / Ally X hardware utilities, cleanly separated into opt-in modules & drivers.

### Phase 4.5 — Off-Grid Interop (`lora_mesh`, `energy`) & `hrpc-rpi-os`
- Implement `hrpc-mod-lora-mesh` (with `bq_station_g3` Attached + Embedded Drop-In providers and signed `< 200 B` micro-RPC bridge) and `hrpc-mod-energy` (with `bluetti_elite_300` Modbus TCP → BLE fallback and 4-tier closed-loop policy engine).
- Build reproducible `aarch64-unknown-linux-musl` `hrpc-rpi-os` images for RPi Zero 2 W (Station G3 40-pin socket) and RPi 4/5 edge hub.
- **Exit criterion**: Simulated grid-loss test cleanly steps fleet through Tiers 1 → 4 with hysteresis, hands off coordinator role from `mac-mini-m4` to `hrpc-rpi-os`, and emits verified LoRa `EnergyAlert` beacons.

### Phase 5 — Packaging, Tray Companion & Optional Native UI
- Build `hrpc-tray` (Win32 / macOS menu bar / Linux SNI) and native installers/packages (`systemd`/`.deb`, Windows installer, macOS `.pkg`/Homebrew).
- Optionally connect standalone `rust-glass` desktop frontend (`hrpc-ui-glass`) as a thin client over HRPC.
