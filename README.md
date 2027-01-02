# HRPC — Heterogeneous Remote Peer Control

Turn every computer you own — **Windows, macOS, Linux, gaming handhelds, and Raspberry Pis** — into one calm, private, peer-to-peer home fleet for **unified control, cross-device gaming, local AI, and off-grid resilience**.

- **Tiny & Zero-Downtime**: Dual A/B daemon slots (`hrpcd`) behind an immutable edge router (`hrpc-edge`) with automatic rollback and ~7 MB RSS on Raspberry Pi (`rpi-minimal`).
- **Centralized Fleet Hub (`/`) with Automatic Failover**: Deterministic priority election lets every node serve the same Liquid Glass Fleet Hub dashboard — if your Primary Hub sleeps, your Fallback #1 (Mini PC or Raspberry Pi) takes over seamlessly.
- **39 Modular, Single-Purpose Capabilities**: Hardware sensors, tuning, RGB/pixel matrix surfaces, game controllers, split firmware/OS update advisors (`asus_updates`, `nvidia_updates`, `lvfs_updates`, `bazzite_updates`, `macos_updates`), **AI Model Studio** (`/models`), **Game Library & Save-Sync** (`/games`), **RF Mesh Radio** (`/mesh`), and the **10-module Ecosystem Suite** (`mesh_clipboard`, `fleet_scenes`, `ambient_aura`, `power_orchestrator`, `ai_router`, `play_continuum`, `capture_studio`, `fleet_historian`, `fleet_doctor`, `voice_desk`).
- **Workload-Quiet by Design**: Automatically backs off background polling and lowers daemon priority whenever gaming or GPU AI synthesis is running.
- **Friend-Shareable & Agent-Ready**: One-command cross-OS installers, an interactive 5-step **`/welcome`** setup wizard, and a clean AI-agent runbook ([AGENT_SETUP.md](AGENT_SETUP.md)).

## 1-Command Install

**Windows 10/11 (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/JaspyLee/HRPC/main/scripts/install.ps1 | iex
```

**Linux, Bazzite/SteamOS, Raspberry Pi, or macOS:**
```sh
curl -fsSL https://raw.githubusercontent.com/JaspyLee/HRPC/main/scripts/install.sh | sh
```

Then open **`http://127.0.0.1:7472/welcome`** (opens automatically on Windows) to pick your role, modules, Tailscale HTTPS, and optional Gaming/AI paths.

## Documentation
- [QUICKSTART.md](QUICKSTART.md) — Friendly 5-minute guide for new users & friends (plus terminology glossary: **RF Mesh Radio** vs **AI LoRA Adapters**).
- [AGENT_SETUP.md](AGENT_SETUP.md) — Paste-ready onboarding runbook for any AI agent (Antigravity, Claude Code, Codex, Cursor, Gemini CLI).
- [hrpc.example.toml](hrpc.example.toml) — Annotated example node configuration covering `[web] hub_priority`, split update advisors, and Ecosystem Suite modules.
- [PROJECT.md](PROJECT.md) — Full architecture specification, wire protocol, and dual-slot lifecycle.
- [AGENTS.md](AGENTS.md) — Multi-runner contributor guide.

## Key Web Surfaces (Served by Every Node)
| Path | Surface |
| :--- | :--- |
| `/` (or `/hub`) | **HRPC Fleet Hub** — shared dashboard, failover chain, Ecosystem Suite, machine modals & **+ Add Machine** |
| `/welcome` | **5-Step Guided Setup Wizard** — role picker, module toggles, `hrpc.toml` generator & AI-agent prompt |
| `/modules` | **System Modules** — browse, install, remove & inspect all 39 modules |
| `/models` | **AI Model Studio** — ComfyUI outputs, local models, CivitAI browser & AI LoRA Adapter trainer |
| `/games` | **Game Library** — save-sync, profiles & private LAN Game Drop portal |
| `/mesh` | **RF Mesh Radio** — Meshtastic 915 MHz neighbor radar & pocket messenger (`/m`) |
| `/setup` | **Setup & Auth** — headless SBC provisioning, Wi-Fi, Tailscale & safety interlocks |
| `/node` | **Classic Single-Node View** — direct per-machine control page |

## Build From Source
```sh
cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl -p hrpc-tray -p hrpc-ui-glass
# Lean headless Raspberry Pi build:
cargo build --release -p hrpcd --no-default-features --features rpi-minimal
# Run tests (matching CI):
cargo test --workspace --exclude rust-glass
```

Licensed under **GPL-3.0-or-later**.
