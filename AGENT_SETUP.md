# HRPC AI-Agent Fleet Setup Playbook (`AGENT_SETUP.md`)

Give this file (or its raw URL) to any AI coding agent — Antigravity, Claude Code, Codex, Cursor, or Gemini CLI — and say:
> *"Set up HRPC on this machine by following `AGENT_SETUP.md`."*

## Core Rules (Always Follow)
1. **Never overwrite an existing `hrpc.toml`** without asking or backing it up first.
2. **Keep every module single-purpose and opt-in**: disabled modules consume zero threads/RAM.
3. **Never confuse RF Mesh Radio with AI LoRA Adapters**:
   - `lora_mesh` = **RF Mesh Radio (Meshtastic 915 MHz hardware)** — keep TX strictly disabled (`tx_enabled = false`, `antenna_confirmed = false`) unless a matched external SMA antenna is physically confirmed attached!
   - `ai` / `lmrunner` LoRA = **AI LoRA Model Adapters** inside AI Model Studio (`/models`).
4. **Keep Raspberry Pi nodes ultra-lean**: never build/enable `desktop-hw` or `ecosystem` on SBCs (`--no-default-features --features rpi-minimal`).

## Step 1 — Inspect Platform & Hardware
- **Windows (PowerShell)**: `$PSVersionTable.OS`, `Get-CimInstance Win32_Processor`, `Get-CimInstance Win32_VideoController`, `Get-NetAdapter -Physical`, `tailscale status`
- **macOS**: `uname -m`, `sw_vers`, `sysctl -n hw.memsize`, `networksetup -listallhardwareports`, `pmset -g`, `tailscale status`
- **Linux / RPi**: `uname -a`, `lscpu | head -n 15`, `lspci | grep -iE 'vga|3d|network'`, `tailscale status`

## Step 2 — Install Prebuilt Signed Binaries (No Compiler Needed)
- **Windows (PowerShell)**:
  ```powershell
  irm https://raw.githubusercontent.com/JaspyLee/HRPC/main/scripts/install.ps1 | iex
  ```
- **Linux / macOS / Raspberry Pi**:
  ```sh
  curl -fsSL https://raw.githubusercontent.com/JaspyLee/HRPC/main/scripts/install.sh | sh
  ```
*(If building from source instead: `cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl -p hrpc-tray -p hrpc-ui-glass` — or for RPi: `cargo build --release -p hrpcd --no-default-features --features rpi-minimal`.)*

## Step 3 — Assign Role & Failover Priority (`[web] hub_priority`)
Lower priority number = higher chance of becoming the **Primary Fleet Hub** (served at `/` on every node). When the leader sleeps, the next online node takes over automatically:

| Machine Role | Recommended `hub_priority` | Typical Hardware |
| :--- | :---: | :--- |
| Always-On Hub / Mini PC | `10` | Mac mini M4, low-wattage NUC |
| Always-On Fallback #1 / Edge | `20` | Raspberry Pi (runs `wake_broker` + `net_sentinel`) |
| Portable Laptop / Tablet | `30` | Windows/macOS/Linux laptop or tablet |
| Primary Gaming & AI Desktop | `40` | High-wattage GPU desktop (may sleep when idle!) |
| Gaming Handheld | `60` | Battery-powered handheld (Ally X / Steam Deck / Bazzite) |

Config paths:
- Windows: `%APPDATA%\HRPC\hrpc.toml`
- macOS: `~/Library/Application Support/hrpc/hrpc.toml`
- Linux: `~/.config/hrpc/hrpc.toml`

Ensure `[web] enabled = true` so the node can serve `/`, `/welcome`, `/modules`, and act as a Hub fallback.

## Step 4 — Enable Trusted Tailscale HTTPS MagicDNS
Run on every machine once (gives iPhone/iPad Safari & desktop browsers a valid TLS cert with zero warnings):
```sh
tailscale serve --bg --https=443 http://127.0.0.1:7472
```
- On Linux, if denied: run `sudo tailscale set --operator=$USER` once, then retry without `sudo`.
- If port `:443` already serves another web app (e.g., ComfyUI or LM-Chat), use `:8443` or `:10000`:
  `tailscale serve --bg --https=8443 http://127.0.0.1:7472`

## Step 5 — Wire Optional Gaming, AI & Wake-on-LAN
- **Wake-on-LAN**: On your always-on `wake_broker` node (typically Raspberry Pi), register each **wired Ethernet** desktop's MAC:
  `hrpcctl call --target <broker> wake_broker.register '{"name":"desktop","mac":"AA:BB:CC:DD:EE:FF","broadcast":"192.168.0.255","port":9}'`
  - **Windows S5 WoL**: Disable Fast Startup (`HiberbootEnabled = 0`) and enable BIOS `Power On By PCI-E` + `ErP Ready = Disabled`.
  - **Linux S5 WoL**: Confirm `nmcli` `802-3-ethernet.wake-on-lan = magic` and `sudo ethtool <iface> | grep Wake-on` shows `g`.
  - **macOS (Apple Silicon)**: Hardware supports WoL from **Sleep only** (not cold S5 shutdown); plug wired Ethernet into `en0` for reliable wakes.
  - **Wi-Fi laptops/tablets**: Not S5 WoL targets — let your always-on Hub handle requests when they sleep.
- **Local AI**: Open `/models` (AI Model Studio) to link ComfyUI (`http://127.0.0.1:8188`) and configure CivitAI keys; use `ai_router` for unified OpenAI-compatible routing (`/hrpc/v1/ai/chat/completions`) and sleep-safe render spooling.
- **Game Library & Cross-Device Play**: Open `/games` for save-sync & LAN drop portal; use `play_continuum` in the Fleet Hub **Ecosystem Suite** for client-matched Moonlight streaming handoffs.

## Step 6 — Verify Everything Healthy
1. `curl -s http://127.0.0.1:7472/edge/v1/status` → confirm active slot healthy.
2. `curl -s http://127.0.0.1:7472/hrpc/v1/hub/overview` → confirm all fleet peers online, `0` degraded modules, valid `https://` URLs.
3. Open `http://127.0.0.1:7472/welcome` (or `/`) in a browser and confirm HTTP `200`.
4. Run `hrpcctl oem status` to verify matching split firmware/driver update advisors (`asus_updates`, `nvidia_updates`, `lvfs_updates`, `bazzite_updates`, `macos_updates`).
5. On any `lora_mesh` node, double-check `tx_enabled: false` unless an external antenna is confirmed installed.
