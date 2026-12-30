# Sub-Project: `mac-mini-m4` (24/7 Fleet Hub, Low-Power AI & Off-Grid Coordinator)

**Always-on, ultra-efficient Apple Silicon hub running HRPC on macOS (`aarch64-apple-darwin`). Hosts the primary off-grid LLM/classifier endpoint, Bluetti Elite 300 & Station G3 LAN bridge, Liquid Glass web dashboard, and fleet energy policy coordinator.**

---

## 1. Hardware Profile & Fleet Role

| Attribute | Specification |
| :--- | :--- |
| **Platform** | Apple Mac Mini M4 (Apple Silicon unified memory) |
| **Typical Power** | ~5–10W idle / ~25–45W active Metal AI inference |
| **OS & Target** | macOS (`aarch64-apple-darwin`, `launchd` LaunchAgent/LaunchDaemon) |
| **Primary Fleet Roles** | `hub-24x7`, `llm-eco`, `energy-coordinator`, `lora-gateway`, `web-ui`, `vault-mirror` |

## 2. Why This Node Is the Heart of the Fleet
- **Dozens of hours on Bluetti Elite 300**: At ~10–35W draw, the 3,014.4 Wh LiFePO4 battery powers the Mac Mini M4 + networking + Station G3 far longer than any x86 GPU desktop.
- **Native Metal AI Inference**: Hosts MLX / `llama.cpp` / Ollama advertising `capability:openai_compat` so `pc-9800x3d-5070` (`assets` smart classifier) and field nodes always have a fast, low-wattage LLM endpoint without waking a heavy GPU PC.
- **Primary `hrpc-hal-macos` Runner**: Validates `launchd`, IOKit/IOReport/SMC telemetry, CoreAudio, `NSFileManager` Trash, and macOS TCC permission behavior.
- **Off-Grid WAN / Fiber Coordinator (Tiers 1–3)**: Runs `WanHealthMonitor` to verify upstream fiber liveness during local power outages and coordinates **12V DC backup routing** off the Bluetti Elite 300 12V rail to the **Fiber ONT** and **CenturyLink/Lumen C4000XG** router (`12V 4A DC5521` center-positive), handing off cleanly to `hrpc-rpi-os` in Tier 4a/4b.

## 3. Enabled HRPC Modules & Cargo Features

| Module | Enabled | Providers / Notes |
| :--- | :---: | :--- |
| `telemetry` | Yes | IOKit / IOReport / SMC power & thermal telemetry |
| `power` | Yes | Internal high-efficiency AC supply model (grid or Bluetti-fed) |
| `workloads` | Yes | `mlx_lm.server`, `llama-server` (Metal), or Ollama (`capability:openai_compat`) |
| `assets` | Yes | Always-on vault mirror + smart classifier host |
| `library` | Optional (`save_relay_spool` / `client` only) | **Never hosts the game library** (`library_host = false`); can run the tiny encrypted **24/7 save-only relay spool** (`save_relay_spool = true`) enforcing the **≥ 2 active-peer quorum & `ProgressGuard`** when staging deltas while `pc-9800x3d-5070` sleeps (authoritative commit waits for host wake + quorum) |
| `energy` | Yes | **Primary coordinator** — polls Bluetti Elite 300 via Modbus TCP (with BLE GATT fallback) and broadcasts off-grid tiers |
| `lora_mesh` | Yes | Optional USB/TCP/BLE gateway for B&Q Station G3 |
| `ops` | Yes | `launchd` status, update feeds, cross-peer snapshots |
| `hrpc-web` | Yes | Always-on Liquid Glass fleet dashboard for desktop, iPad, and iPhone |

## 4. Dual-Slot Hot-Swap & OS Service Setup
- **Service root**: `hrpc-edge` installed via `launchd` (`LaunchAgent` for user-session TCC/BLE access or `LaunchDaemon` for headless boot).
- **Local IPC**: Unix domain socket at `~/Library/Caches/hrpc/hrpc.sock`.
- **Standby mode**: `warm` (both `slot-a` and `slot-b` stay tiny and ready).
- **macOS TCC notes**: Only request Local Network / Bluetooth permissions when `mdns`, `energy` (BLE), or `lora_mesh` (BLE) are enabled.

## 5. Off-Grid Energy Tier Behavior (Bluetti Elite 300)
- **Tier 1 (Grid / Solar Surplus ≥ 80%)**: Full hub duties, coordinates fleet, handles smart classification & web UI.
- **Tier 2 (Off-Grid Conserve 40–80%)**: Absorbs LLM/classifier traffic while desktop GPUs throttle or pause training.
- **Tier 3 (Off-Grid Essential 15–40%)**: Primary AI & control survivor after desktop PCs suspend.
- **Tier 4 (Survival Beacon < 15%)**: Hands policy coordinator & `WanHealthMonitor` duties off to `hrpc-rpi-os` (BLE + Station G3 LoRa + optional 12V DC load router) and gracefully sleeps while leaving the 12V DC WAN branch live as long as fiber remains active (`Tier 4a`).

## 6. Build & Verification (macOS Runner)
```bash
cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl \
  --features "telemetry,power,workloads,assets,energy,lora_mesh,ops,web,mesh_tailscale,mesh_mdns"
hrpcctl deploy --from target/release/hrpcd --sync-both
```
- Verify `launchctl list | grep hrpc`, Bluetti Modbus TCP → BLE failover, and `hrpcctl call local core.manifest`.
