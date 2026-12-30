# Sub-Project: `pc-i7-8700-4060` (Secondary GPU & On-Demand Worker Node)

**Secondary desktop node running HRPC on Windows 11 (or dual-OS Linux `x86_64`). Provides burst GPU inference, game/aux hosting, backup vault mirroring, and Wake-on-LAN on-demand capacity.**

---

## 1. Hardware Profile & Fleet Role

| Attribute | Specification |
| :--- | :--- |
| **CPU** | Intel Core i7-8700 (6C / 12T) |
| **GPU** | NVIDIA GeForce RTX 4060 (8 GB VRAM, high efficiency Ada Lovelace) |
| **OS & Target** | Windows 11 (`x86_64-pc-windows-msvc`) — config stays clean for Linux (`x86_64-unknown-linux-gnu`) if ever dual-booted |
| **Power Supply** | ATX 80+ Gold PSU |
| **Primary Fleet Roles** | `compute-gpu-secondary`, `vault-mirror`, `wol-target`, `aux-host` |

## 2. Enabled HRPC Modules & Cargo Features

| Module | Enabled | Providers / Notes |
| :--- | :---: | :--- |
| `telemetry` | Yes | NVML, CPU temp/load, RAM, net I/O |
| `power` | Yes | `atx_80plus_gold` topology + loss-chain estimation |
| `tuning` | Yes | NVML power cap + OS power plans (`silent` / `balanced` / `turbo`) |
| `workloads` | Optional | Lightweight secondary inference (`llama-server`, ComfyUI 8 GB), game server, or helper worker |
| `assets` | Yes | Secondary backup mirror for selected vaults (read-mostly or sync target) |
| `library` | Yes (`client` only) | Pulls classified folders/modpacks via `HRPC-Delta`, switches isolated owner/friend PC & **per-emulator save profiles** from `pc-9800x3d-5070`, isolates RTX 4060 graphics configs, and supports `hrpcctl run` auto-sync (`library_host = false`) |
| `ops` | Yes | Save snapshot sync (`ludusavi` / native), Wake-on-LAN wake/sleep target |
| `surfaces` / `peripherals` / `av` / `lora_mesh` / `energy` | No | Keep daemon ultra-minimal (`< 15 MB` active RSS) |

## 3. Dual-Slot Hot-Swap & OS Service Setup
- **Windows**: `hrpc-edge` via Task Scheduler `ONLOGON` or Windows Service (headless worker mode).
- **Linux (if used)**: `systemd` user/system unit.
- **Standby mode**: `warm` (low RSS, instant agent-driven updates via `hrpcctl deploy --sync-both`).

## 4. Off-Grid Energy Tier Behavior (Bluetti Elite 300)
- **Tier 1 (Grid / Solar Surplus ≥ 80%)**: Sleeps by default off-grid; wakes via Wake-on-LAN on demand if burst compute/game hosting is requested.
- **Tier 2 (Off-Grid Conserve 40–80%)**: First desktop node to gracefully sleep to preserve battery for `pc-9800x3d-5070` / `mac-mini-m4`.
- **Tier 3–4 (< 40%)**: Remains offline.

## 5. Build & Verification
```powershell
cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl `
  --features "telemetry,power,tuning,workloads,assets,ops,mesh_tailscale,mesh_mdns"
hrpcctl deploy --from target\release\hrpcd.exe --sync-both
```
- Verify Wake-on-LAN from `mac-mini-m4` / `pc-9800x3d-5070` and automatic peer re-join within 10 seconds of wake.
