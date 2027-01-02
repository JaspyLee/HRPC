# HRPC 5-Minute Quickstart (For Friends & New Fleets)

Welcome to **HRPC** — a tiny, private, peer-to-peer system that turns all of your computers (Windows PCs, Macs, Linux rigs, handhelds, Raspberry Pis, plus your iPhone/iPad browser) into **one calm, coordinated home fleet**.

## 1. Install on Your First Machine (1 Command)

- **Windows 10/11** *(open PowerShell)*:
  ```powershell
  irm https://raw.githubusercontent.com/JaspyLee/HRPC/main/scripts/install.ps1 | iex
  ```
- **Linux, Bazzite/SteamOS, Raspberry Pi, or macOS** *(open Terminal)*:
  ```sh
  curl -fsSL https://raw.githubusercontent.com/JaspyLee/HRPC/main/scripts/install.sh | sh
  ```

Your browser opens the **5-Step Guided Setup Wizard** at `http://127.0.0.1:7472/welcome` automatically.

## 2. Prefer Letting an AI Helper Set It Up?
Paste this to Antigravity, Claude Code, Codex, Cursor, or Gemini CLI:
> *Set up HRPC on this computer using `https://raw.githubusercontent.com/JaspyLee/HRPC/main/AGENT_SETUP.md`.*

## 3. Connect Your Second Machine (And Phone / iPad)
1. Install [Tailscale](https://tailscale.com) (free personal plan) on each device and sign into your private tailnet.
2. On each PC/Mac/Pi running HRPC, enable trusted HTTPS once:
   ```sh
   tailscale serve --bg --https=443 http://127.0.0.1:7472
   ```
3. Open your **Fleet Hub** (`https://<your-primary-machine>.<tailnet>.ts.net/`) from any laptop, iPhone, or iPad — hit **Add to Home Screen** to use it like a native app!

## 4. What You Get Immediately (No Extra Apps Needed)
- **One Fleet Hub (`/`)**: Live temperatures, wattage, health, update advisors, and deterministic failover (if your main PC sleeps, your Mini PC or Raspberry Pi seamlessly takes over).
- **Ecosystem Suite (6 tabs inside Fleet Hub)**:
  - **Scenes & Voice**: One-tap *Couch Co-Op*, *AI Forge*, *Eco Night*, *Off-Grid Survival*, Ambient lighting, and local voice/text commands.
  - **Clipboard**: Share links, images, and prompts across PC/Mac/iPad with secret filtering.
  - **Power & Wake**: Live circuit watts, idle-waste detection, and 1-tap Wake-on-LAN.
  - **AI Router & Spool**: Unified chat across low-power and heavy local LLMs + queue ComfyUI renders even while your GPU rig is asleep.
  - **Play & Captures**: Cross-device game handoff (display-matched Moonlight streaming) + screenshot vault with 1-tap ComfyUI remixing.
  - **Historian & Doctor**: Rolling kWh/cost ledger, thermal drift alerts, daily summaries, and 1-click drift fixes.
- **AI Model Studio (`/models`)**, **Game Library (`/games`)**, **System Modules (`/modules`)**, and **Guided Setup (`/welcome`)**.

## Quick Terminology Glossary (Zero Confusion)
- **RF Mesh Radio (`lora_mesh`)**: Optional Meshtastic 915 MHz **radio hardware** for off-grid messaging (keeps TX locked off until an antenna is attached).
- **AI LoRA Adapters (`/models`)**: Small style/character weight files for **AI image generation** in ComfyUI — completely unrelated to RF radio!
- **AI Model Studio (`/models`)**: Manage local AI models, outputs, CivitAI downloads, and AI adapter training.
- **System Modules (`/modules`)**: Add, remove, and inspect the 39 HRPC background modules per machine.
