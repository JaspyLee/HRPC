# Sub-Project: `rog-flow-z13` (Portable AI Director & Mobile Workstation)

**Portable hybrid Windows workstation running HRPC on Windows 11 (`x86_64-pc-windows-msvc`). Acts as the mobile AI Director (`LocalAI` / `LM-Runner`), LoRA dataset compiler & remote job dispatcher, and portable command deck.**

---

## 1. Hardware Profile & Fleet Role

| Attribute | Specification |
| :--- | :--- |
| **Platform** | ASUS ROG Flow Z13 (portable hybrid tablet/workstation) |
| **Power** | Barrel / 100W+ USB-C PD adapter + internal battery |
| **OS & Target** | Windows 11 (`x86_64-pc-windows-msvc`) |
| **Primary Fleet Roles** | `portable-workstation`, `ai-director`, `job-dispatcher`, `assets-client` |

## 2. Prior Work Consolidated Here
- `g-helper-FlowZ13` (ASUS WMI profiles, TDP/fan curves, battery charge limit, GPU/display mode helpers)
- `LM-Runner` / `LocalAI` workflow (multimodal prompt/vision director, 1:1 synced outputs/models client, cross-machine LoRA dataset bundle compilation & submission to `pc-9800x3d-5070`)

## 3. Enabled HRPC Modules & Cargo Features

| Module | Enabled | Providers / Notes |
| :--- | :---: | :--- |
| `telemetry` | Yes | CPU/GPU/APU thermals, battery SoC/discharge, fan RPM |
| `power` | Yes | `usb_c_pd` / `barrel` / `battery` power topology + loss-chain model |
| `tuning` | Yes | Flow Z13 ASUS WMI / power profiles / fan curves / battery charge cap |
| `workloads` | Yes | `LM-Runner` / `LocalAI` / `llama-server` (detached, advertises `openai_compat` when active) |
| `assets` | Yes | 1:1 tombstone-synced outputs & models client paired with `pc-9800x3d-5070` |
| `library` | Yes (`client` only) | Pulls selected folders/modpacks via `HRPC-Delta`, syncs discrete PC & **per-emulator save profiles** (with relay-spool fallback when X3D PC sleeps), and isolates portable graphics settings (`library_host = false`) |
| `jobs` | Yes | Dataset bundler & remote dispatcher (submits jobs to any peer advertising `jobs:backend:*`) |
| `av` | Optional | Remote wake/control client for `pc-9800x3d-5070` / living-room LG C1 |
| `lora_mesh` | Optional | USB-C/BLE field pairing with B&Q Station G3 |
| `hrpc-web` | Yes | Local Liquid Glass fleet control view |

## 4. Dual-Slot Hot-Swap & OS Service Setup
- **Service root**: `hrpc-edge` registered via Windows Task Scheduler `ONLOGON`.
- **Standby mode**: `warm` (low idle CPU/RAM on battery; pauses aggressive polling when unplugged).
- **Detached workloads**: `LM-Runner` / `LocalAI` survive daemon slot cutovers cleanly.

## 5. Off-Grid Energy Tier Behavior (Bluetti Elite 300)
- Can operate on internal battery or charge efficiently via **Bluetti Elite 300's 100W / 140W USB-C PD** port (avoiding AC inverter loss).
- **Tier 1 (Grid / Solar Surplus ≥ 80%)**: Dispatches heavy image gen & LoRA jobs to `pc-9800x3d-5070`.
- **Tier 2–3 (Off-Grid < 80%)**: Switches to eco profile; routes lightweight LLM/vision prompts locally or to `mac-mini-m4`.

## 6. Build & Verification (Windows Runner)
```powershell
cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl `
  --features "telemetry,power,tuning,workloads,assets,jobs,av,web,mesh_tailscale,mesh_mdns"
hrpcctl deploy --from target\release\hrpcd.exe --sync-both
```
- Validate remote job dispatch to `pc-9800x3d-5070` and automatic fallback to `mac-mini-m4` for `openai_compat` classification when primary GPU PC is asleep.
