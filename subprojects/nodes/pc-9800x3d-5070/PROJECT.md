# Sub-Project: `pc-9800x3d-5070` (Primary Workstation & AI Compute Node)

**Desktop flagship node running HRPC on Windows 11 (`x86_64-pc-windows-msvc`). Primary heavy GPU inference, LoRA training & evaluation worker, synced asset vault, and desktop hardware/lighting/AV control center.**

---

## 1. Hardware Profile & Fleet Role

| Attribute | Specification |
| :--- | :--- |
| **CPU / Platform** | AMD Ryzen 7 9800X3D (Zen 5 Granite Ridge) on ASUS ROG STRIX B650E-I GAMING WIFI |
| **GPU** | NVIDIA GeForce RTX 5070 Ti (16 GB VRAM) |
| **Display / Surfaces** | ASUS ROG RYUO III 22×16 Pixel Matrix (`0B05:1A51`, rotated mount), Motherboard Aura RGB (`0B05:19AF`), LG C1 OLED TV |
| **Peripherals** | DualSense / DualSense Edge Bluetooth controllers (with BT Opus mic bridge) |
| **OS & Target** | Windows 11 (`x86_64-pc-windows-msvc`) |
| **Power Supply** | ATX 80+ Gold PSU (optionally fed via surge strip, UPS, or Bluetti Elite 300 AC) |
| **Primary Fleet Roles** | `compute-gpu`, `lora-trainer`, `image-gen`, `vault-primary`, **`library-host` (exclusive)**, `save-authority`, `desktop-surfaces`, `av-host` |

## 2. Prior Work Consolidated Here
- `g-helper-X3D` (AMD SMU/PawnIO/Ryzen Master tuning, B650E-I 8-point fans, NVML, Aura RGB, RYUO III matrix, `gta_hud` UDP bridge, `wall_power`, `ds_bt_mic`, LG C1 WoL/CEC/webOS, ASUS service manager)
- `sm-tray-glass` + `stability_matrix_files` (ComfyUI supervision, 1:1 tombstone-synced outputs & models vaults, CivitAI browser, LLM smart sorter, LoRA dataset receiver & trainer bridge with VRAM pre-emption)

## 3. Enabled HRPC Modules & Cargo Features

| Module | Enabled | Providers / Notes |
| :--- | :---: | :--- |
| `telemetry` | Yes | NVML, AMD SMU/SuperIO, RAM, net I/O |
| `power` | Yes | `atx_80plus_gold` topology + full silicon→VRM→PSU→outlet loss chain |
| `tuning` | Yes | `silent` / `balanced` / `turbo` profiles, AMD SMU/PawnIO CO/PPT, NVML power cap, ASUS WMI 8-pt fan curves |
| `surfaces` | Yes | Aura RGB (`0B05:19AF`), RYUO III 22×16 matrix (angle calibration, edge fade, ambient sync), generic UDP HUD bus |
| `peripherals` | Yes | 8-slot controller/haptics roster + DualSense BT Opus mic → WASAPI bridge |
| `av` | Yes | LG C1 OLED Wake-on-LAN / HDMI-CEC / webOS input switching |
| `workloads` | Yes | ComfyUI / Stability Matrix (detached launch + `/free` VRAM release hook) |
| `assets` | Yes | Primary RW/trash outputs & models vaults, CivitAI registry, mesh-routed LLM smart classifier |
| `library` | **Yes (`host`, EXCLUSIVE)** | **Only machine in the fleet hosting the classified game/folder library** (`library_host = true`), authoritative discrete PC & **per-emulator save profiles** (owner + friends, skipping verified Steam Cloud), **≥ 2 active-peer quorum consensus & New-Game `ProgressGuard`**, corruption guard, per-host graphics config isolation, full tagged overlays (`hd_textures`), `HRPC-Drop v1` invite WebUI + Netplay version-lock card, and sneakernet exporter |
| `jobs` | Yes | LoRA training & eval backend (`sd-scripts`, `musubi-tuner`, `ai-toolkit`) with ComfyUI pre-emption |
| `lora_mesh` | Optional | Can host a USB-attached B&Q Station G3 if needed (normally delegated to `mac-mini-m4` / `hrpc-rpi-os`) |
| `energy` | Subscriber | Consumes Bluetti Elite 300 tier events from the policy coordinator (`mac-mini-m4` / `hrpc-rpi-os`) |
| `ops` | Yes | Windows SCM/Task Scheduler toggle, driver update feeds, save snapshots |
| `hrpc-web` | Yes | Serves fleet Liquid Glass SPA over local listener / Tailscale Serve |

## 4. Dual-Slot Hot-Swap & OS Service Setup
- **Service root**: `hrpc-edge` registered as Windows Task Scheduler `ONLOGON` (for user-session HID/WASAPI/tray access) with optional elevated helper for SMU/PawnIO/WMI/SCM.
- **Standby mode**: `warm` (plenty of RAM headroom; combined `< 35 MB` RSS).
- **Exclusive lease handoff**: Releases RYUO III USB HID, Aura HID, DualSense BT mic WASAPI, and HUD UDP port cleanly during `yield_exclusive()` before the new slot calls `assume_active()`.
- **Detached workloads**: ComfyUI and active LoRA training jobs run detached (`CREATE_BREAKAWAY_FROM_JOB`) and are adopted seamlessly across slot cutovers without aborting renders or epochs.

## 5. Off-Grid Energy Tier Behavior (Bluetti Elite 300)
- **Tier 1 (Grid / Solar Surplus ≥ 80%)**: Full performance — ComfyUI, LoRA training, unrestricted GPU/CPU limits.
- **Tier 2 (Off-Grid Conserve 40–80%)**: Checkpoint & pause training jobs cleanly; apply `silent`/eco CPU & GPU power limits; defer lightweight LLM/classifier calls to `mac-mini-m4`.
- **Tier 3 (Off-Grid Essential 15–40%)**: Gracefully flush vaults and suspend/hibernate via peer RPC.
- **Tier 4 (Survival Beacon < 15%)**: Remains offline/suspended.

## 6. Build & Verification (Windows Runner)
```powershell
cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl `
  --features "telemetry,power,tuning,surfaces,peripherals,av,workloads,assets,jobs,ops,web,mesh_tailscale,mesh_mdns"
hrpcctl deploy --from target\release\hrpcd.exe --sync-both
```
- Validate zero-lock dual-slot cutover while a detached workload runs.
- Verify `hrpcctl call local power.status` and `hrpcctl peers` see Mac, Linux, and RPi nodes.
