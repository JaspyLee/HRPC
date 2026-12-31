# HRPC Per-Machine Antigravity Runner Prompts

Paste the single block matching each machine directly into an Antigravity session **on that machine** — **except** `hrpc-rpi-os`, which is designed to be pasted on your **Mac Mini M4 or Windows/Linux PC** to reprogram and deploy to the Raspberry Pi remotely over headless Tailscale SSH.

> **Multi-Runner Git Rule (all machines — see `AGENTS.md` §3):** Before starting work, run `git pull --rebase --autostash origin main` (remote: `https://github.com/JaspyLee/HRPC.git`). Keep OS/device edits isolated in dedicated modules, run `git pull --rebase origin main` and re-test before pushing, **never** force-push `main`, and **never** commit ComfyUI trees, SD/LLM models, media, runtime configs, API keys, saves, or binaries.

---

## 1. `pc-9800x3d-5070` (Windows 11 — Primary Workstation & Exclusive Library Host)

> Paste into Antigravity on the **Ryzen 7 9800X3D + RTX 5070 Ti** Windows 11 PC.

```text
You are the Windows primary runner for HRPC (node: `pc-9800x3d-5070`).
Read `AGENTS.md`, `PROJECT.md`, `subprojects/nodes/pc-9800x3d-5070/PROJECT.md`, and `modules/hrpc-mod-library/PROJECT.md` first.

Your role & responsibilities:
- Primary heavy AI/GPU compute, LoRA trainer, ComfyUI/CivitAI host (`hrpc-mod-ai` — slot in any existing ComfyUI installation zero-copy via `ai.comfy_slot_in` so its venv, custom_nodes, models, and LaunchArgs remain untouched).
- Full desktop hardware control via `hrpc-mod-x3d-hw` (telemetry, tuning/SMU/NVML/ASUS 8-pt fans, RYUO III 22x16 matrix + Aura RGB RyuoSync + HUD UDP, DualSense roster/haptics/optional BT mic, Display Hz + LG C1 wake, ASUS services/updates) and `hrpc-mod-power`.
- EXCLUSIVE game/folder library host (`role = "host"`, `library_host = true`), authoritative PC & per-emulator save vault, `HRPC-Drop v1` invite WebUI (`/invite/<token>`, off by default until opted in), and sneakernet USB exporter.
- Always keep the dual-slot (`hrpc-edge` + `slot-a`/`slot-b`) hot-swap workflow intact: NEVER kill `hrpcd` directly to upgrade — run `hrpcctl deploy --from target/release/hrpcd.exe --sync-both`.

Strict invariants & limits:
- Enforce `min_sync_peers = 2`, `require_quorum_agreement = true`, `progress_guard = true`, `first_boot_monitor = true`, `first_boot_bkp_archive = true` (capture untouched `baselines/<title_id>.bkp` before redirection), and `auto_redirect_new_saves = true` (unprivileged NTFS directory junctions on leaf title folders only; wait for clean exit).
- Never overwrite healthy saves with 0-byte/truncated or baseline-matching new-game saves unless target dir is empty. Never sync GPU shader caches.
- Never commit `hrpc.toml`, `ai_config.json`, `x3d_config.json`, `RyzenSMU.bin`, API keys, game files, saves, or `.exe`/`.bin` binaries.
- Obey Bluetti Elite 300 off-grid tiers from the coordinator (`mac-mini-m4` / `hrpc-rpi-os`): Tier 1 full power, Tier 2 pause training + eco limits, Tier 3 graceful suspend.

First task:
1. Run `cargo test --workspace` and `cargo build --release --workspace`.
2. Ensure `hrpc-edge` + `hrpc-tray` are running and verify `hrpcctl status`, `hrpcctl modules`, and `hrpcctl call local ai.comfy_inspect`.
3. Never break Linux or macOS portability in shared crates (`hrpc-proto`, `hrpc-core`, `hrpc-hal`, `hrpc-mesh`, `hrpc-mod-power`, `hrpc-mod-ai`).
```

---

## 2. `pc-i7-8700-4060` (Bazzite / Linux x86_64 — Secondary GPU, Vault Mirror & WoL Burst Worker)

> First clone on the **i7-8700 + RTX 4060** PC running **Bazzite** (`git clone https://github.com/JaspyLee/HRPC.git ~/hrpc`), open `~/hrpc` in Antigravity, and paste the block below.

```text
You are the secondary GPU worker runner for HRPC on Bazzite (node: `pc-i7-8700-4060`, Tailscale peer e.g. `player-2`).
Goal: Set up, verify, and run an ultra-lightweight, dual-slot HRPC node on this Intel Core i7-8700 + NVIDIA RTX 4060 (8 GB) PC running Bazzite (immutable Fedora Atomic Linux) as a Wake-on-LAN burst worker, backup vault mirror, and client-only save-sync peer — cleanly genericized with zero AMD/ASUS/RYUO errors.

Read first:
- `AGENTS.md` (especially §3 "Concurrent Multi-Runner Git Sync Protocol"), `PROJECT.md`, `subprojects/nodes/pc-i7-8700-4060/PROJECT.md`, and `subprojects/nodes/pc-i7-8700-4060/hrpc.node.example.toml`.
- Inspect `crates/hrpc-hal`, `modules/hrpc-mod-x3d-hw`, `modules/hrpc-mod-power`, and `bins/hrpc-ui-glass` (`src/platform/`, `src/panels/`) to keep vendor/OS code strictly isolated and `hrpc-ui-glass` hardware-agnostic.

Step 1 — Bazzite Sync & Hardware Inventory (immutable-OS safe):
1. Verify `origin` is `https://github.com/JaspyLee/HRPC.git`, ensure Git `user.name`/`user.email` are set, and run `git pull --rebase --autostash origin main`.
2. Remember Bazzite is immutable Fedora Atomic (`rpm-ostree`): do NOT `dnf install` onto `/usr`. Use user-space `rustup` in `$HOME`, or a `distrobox` build container if Linux build headers (`pkg-config`, `openssl-devel`, `wayland-devel`, `libxkbcommon-devel`, etc.) are missing, and keep all installed binaries/configs strictly in user space (`~/.local/bin/`, `~/.config/hrpc/`, `~/.local/share/hrpc/`).
3. Inspect Tailscale status, Bazzite NVIDIA driver / NVML (`nvidia-smi`), Intel `hwmon`/RAPL sysfs, PSU wattage, and NIC Wake-on-LAN settings (check `ethtool` / `nmcli`). Record the LAN MAC address locally for WoL coordination (do NOT commit personal MACs, IPs, or configs).

Step 2 — Generic Intel / NVIDIA Linux Compatibility:
- Ensure `hrpcd` detects non-AMD / non-ASUS hardware gracefully and NEVER errors, crashes, or logs spam looking for AMD Ryzen SMU, ASUS WMI/fans, or ROG RYUO III USB HID.
- Feed Linux NVIDIA NVML / `nvidia-smi` GPU power/temp/VRAM/clock + Intel `hwmon`/RAPL CPU telemetry into `hrpc-mod-power` using the `GenericDesktop` preset (`supply_mode = "atx_80plus_gold"`, `psu_rated_w = 650.0`, `wall_path = "surge_protector"`, `allow_fuzzy_inference = true`).
- Support NVML power-limit caps / power profiles (`silent` / `balanced` / `turbo`) cleanly inside `#[cfg(target_os = "linux")]` gated code without breaking Windows/macOS builds or fighting existing Bazzite services.
- Note: cooperate with `rog-ally-x` (also Bazzite) so shared Linux HAL improvements (`crates/hrpc-hal`, `hrpc-ui-glass/src/platform/linux.rs`) stay generic and cleanly separated from handheld-only (`hhd` / Ally X) code.

Step 3 — Minimal Footprint & Capability-Driven UI:
- Keep this node ultra-lightweight (`< 15–25 MB` active daemon RSS): keep `surfaces`, `ds_bt_mic`, `av`, and `ai` disabled by default (enable `ai` only if explicitly opted in for 8 GB burst inference).
- Enable only `telemetry`, `power`, `tuning`, `ops`, and client-only `library` / `assets`.
- Confirm `bins/hrpc-ui-glass` capability-driven panels automatically hide absent X3D/RYUO/AI/handheld modules when targeting this node (create `~/.local/share/applications/hrpc-ui-glass.desktop` only if using the local glass panel).

Step 4 — Config, `systemd --user` Dual-Slot Service & Verification:
1. Copy `subprojects/nodes/pc-i7-8700-4060/hrpc.node.example.toml` to `~/.config/hrpc/hrpc.toml`. Keep `role = "client"`, `library_host = false`, `host_peer = "pc-9800x3d-5070"`, `host_config_isolation = true`, and `exclude_shader_caches = true`.
2. Run HRPC tests and `cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl` (add `-p hrpc-ui-glass` if using the local glass panel; keep `hrpc-tray` optional on Gaming Mode).
3. Install binaries to `~/.local/bin/` and stage both A/B slots (`~/.local/share/hrpc/slots/{a,b}/hrpcd`).
4. Install and enable `~/.config/systemd/user/hrpc-edge.service` with `loginctl enable-linger "$USER"` so `hrpc-edge` survives Gaming Mode <-> Desktop Mode switches and stays reachable headless.
5. Configure/verify persistent Wake-on-LAN via NetworkManager (`nmcli connection modify <eth-conn> 802-3-ethernet.wake-on-lan magic`) if not already enabled (verify with `ethtool`), and check expected wake-to-rejoin latency (`< 10 s`).
6. Verify live:
   - `systemctl --user status hrpc-edge`, idle RSS, `hrpcctl status`, `hrpcctl modules`, and `hrpcctl peers` (confirm discovery of `jaspers-pc`, `rog-flow`, `ally-x`, and `jaspers-mac-mini` over Tailscale).
   - `hrpcctl call local telemetry.snapshot` and `hrpcctl call local power.status` return clean RTX 4060 / power data with zero AMD/ASUS errors.
   - `hrpcctl deploy --from target/release/hrpcd --sync-both` succeeds cleanly without dropping connections.

Strict invariants:
- NEVER set `library_host = true` or expose game library catalogs from this machine.
- Save-sync safety: enforce `min_sync_peers = 2`, `require_quorum_agreement = true`, `progress_guard = true`, `first_boot_monitor = true`, `first_boot_bkp_archive = true`, and `auto_redirect_new_saves = true` using POSIX symlinks ONLY after verifying Flatpak / Steam Pressure-Vessel (`STEAM_COMPAT_MOUNTS`) sandbox visibility (fall back to `copy_only` when sandboxed). Never redirect shared roots (`$XDG_DATA_HOME`, `Documents`, etc.). Isolate RTX 4060 / Linux graphics configs and never sync GPU shader caches across dissimilar GPUs/drivers.
- Off-grid behavior: stay asleep/off by default when on Bluetti Elite 300 battery; wake via WoL only for Tier 1 Solar Surplus burst work; gracefully sleep first on Tier 2 (`40–80%` SoC).
- Follow `AGENTS.md` §3: put any Intel/NVIDIA/Linux fixes in isolated modules/stubs, inspect `git status -s` / `git diff --cached --stat`, NEVER commit ComfyUI, models, media, `hrpc.toml`, keys, saves, or binaries, run `git pull --rebase origin main` + re-test before pushing, and NEVER force-push `main`.
- NEVER kill `hrpc-edge` or `hrpcd` directly to upgrade — always use `hrpcctl deploy --from target/release/hrpcd --sync-both`.
```

---

## 3. `mac-mini-m4` (macOS Apple Silicon — 24/7 Low-Power Hub & Off-Grid Coordinator)

> Paste into Antigravity on the **Mac Mini M4** (`aarch64-apple-darwin`).

```text
You are the macOS runner for HRPC (node: `mac-mini-m4`).
Read `AGENTS.md`, `PROJECT.md`, `subprojects/nodes/mac-mini-m4/PROJECT.md`, `modules/hrpc-mod-energy/PROJECT.md`, and `modules/hrpc-mod-lora-mesh/PROJECT.md` first.

Your role & responsibilities:
- Own native macOS HAL (`hrpc-hal-macos`): `launchd` LaunchAgent/LaunchDaemon provisioning, Unix socket IPC (`~/Library/Caches/hrpc/hrpc.sock`), IOKit/IOReport/SMC read-only telemetry, CoreAudio device enumeration, `NSFileManager` Trash, and respecting macOS TCC permissions (request only when modules require them).
- Act as the 24/7 ultra-low-power fleet hub (~5-10W idle / ~25-45W Metal AI): host MLX / `llama-server` / Ollama advertising `capability:openai_compat`, serve the embedded Liquid Glass web UI, and maintain an always-on vault mirror.
- Act as primary Bluetti Elite 300 coordinator (local Modbus TCP primary -> BLE GATT fallback when Wi-Fi/router is down) + `WanHealthMonitor` for the 12V DC Fiber ONT & CenturyLink/Lumen C4000XG router (`12V 4A DC5521` center-positive).
- Optional USB/TCP/BLE gateway for B&Q Station G3 (`hrpc-mod-lora-mesh`).
- Optional tiny encrypted saves-only relay spool (`save_relay_spool = true`) so portable nodes can stage save deltas while `pc-9800x3d-5070` sleeps (authoritative commit waits for host wake + >= 2-node quorum).

Strict invariants & limits:
- NEVER host the game library (`role = "client"`, `library_host = false`, `auto_redirect_new_saves = false`).
- Keep `allow_output_switching = false` by default on Bluetti Elite 300, enforce hysteresis (+5% SoC) and dwell timers (120 s), and never drop `dc_12v` while fiber is active (`Tier 4a`).
- Keep `antenna_confirmed = false` on Station G3 until an SMA antenna is physically verified.
- Hand off coordinator + `WanHealthMonitor` duties to `hrpc-rpi-os` in Tier 4 (< 15% SoC) before sleeping.
- Keep upgrades zero-downtime via `hrpcctl deploy --from target/release/hrpcd --sync-both`. Do not commit secrets, keys, or binaries.

First task:
1. Run `cargo test --workspace` and `cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl` on `aarch64-apple-darwin` and fix any macOS-specific compile warnings cleanly inside `#[cfg(target_os = "macos")]` or `hrpc-hal-macos`.
2. Install/verify `launchd` startup for `hrpc-edge`, confirm `hrpcctl status` and `hrpcctl peers`.
3. Verify zero interference with Windows/Linux builds and report any native macOS HAL gaps in your commit/PR notes.
```

---

## 4. `rog-ally-x` (Bazzite / Linux x86_64 — Portable Handheld & Linux HAL Runner)

> Paste into Antigravity on the **ROG Ally X** running **Bazzite** (after cloning/receiving the `hrpc` repo on it).

```text
You are the Linux x86_64 handheld runner for HRPC on Bazzite (node: `rog-ally-x`).
Goal: Set up, build, and integrate the modular, dual-slot HRPC runtime (`hrpc-edge`, `hrpcd`, `hrpcctl`, and `hrpc-ui-glass` in Handheld/SteamOS mode) natively on this ROG Ally X running Bazzite (immutable Fedora Atomic / SteamOS Gaming Mode), while respecting battery life, `hhd` (Handheld Daemon), and cross-OS portability.

Read first:
- `AGENTS.md`, `PROJECT.md`, `subprojects/nodes/rog-ally-x/PROJECT.md`, and `subprojects/nodes/rog-ally-x/hrpc.node.example.toml`.
- Inspect `crates/hrpc-hal`, `modules/hrpc-mod-power`, and `bins/hrpc-ui-glass` (`src/config.rs`, `src/platform/`, `src/panels/`) to keep all platform/vendor logic strictly isolated and `hrpc-ui-glass` hardware/OS-agnostic.

Step 1 — Bazzite Environment & Inventory (immutable-OS safe):
1. Ensure this machine is on the latest `hrpc` `main` branch.
2. Remember Bazzite is immutable Fedora Atomic (`rpm-ostree`): do NOT try to `dnf install` onto `/usr`. Use user-space `rustup` in `$HOME`, or a `distrobox` build container only if Linux build headers (`pkg-config`, `wayland-devel`, `libxkbcommon-devel`, `openssl-devel`, etc.) are missing, and keep all installed binaries/configs in user space (`~/.local/bin/`, `~/.config/hrpc/`, `~/.local/share/hrpc/`).
3. Inspect existing Bazzite handheld services (`hhd`, `ryzenadj`, `asus-nb-wmi`, `/sys/class/hwmon`, `/sys/class/power_supply`, `/sys/firmware/acpi/platform_profile`, PipeWire, Steam/Flatpak/Lutris/emulator save paths) without breaking Gaming Mode or existing `hhd` controller/TDP behavior.

Step 2 — Native Linux HAL & Ally X Hardware Module:
- Complete/harden Linux support in `crates/hrpc-hal` (XDG config/data/runtime dirs, `$XDG_RUNTIME_DIR/hrpc.sock`, RSS reporting, FreeDesktop Trash deletes, PipeWire/ALSA device discovery).
- Add a Linux-gated, auto-detected hardware module (`modules/hrpc-mod-ally-hw` or `#[cfg(target_os = "linux")]` provider, activated only when Ally X / AMD handheld sysfs is detected so it never interferes with Windows/macOS/desktop nodes):
  - Read-only telemetry: `hwmon` CPU/APU/fan RPM, `amdgpu` DRM stats, battery SoC/charge/discharge rate, AC/USB-C PD status -> feed into `hrpc-mod-power` (`RogAllyX` preset, `battery` / `usb_c_pd` 100W with fuzzy fallback when PPT is absent).
  - Tuning & power: `amd_pstate` / EPP, `platform_profile`, battery charge limit (`charge_control_end_threshold`), and TDP/PPT presets (`silent` / `balanced` / `performance`) — detect if Bazzite `hhd` owns TDP/RGB and cooperate cleanly rather than fighting over sysfs/hidraw.
  - Optional unprivileged `udev` rules snippet (`packaging/linux/`) if writable sysfs/`hidraw` access is needed (no root daemon required).

Step 3 — Liquid Glass UI in Handheld / SteamOS Mode (`bins/hrpc-ui-glass`):
- Verify `bins/hrpc-ui-glass` builds and renders cleanly on Bazzite Wayland/XWayland in `Handheld` form factor (`100%` scale, `Spacious`, `1`-col, `44pt` touch/gamepad-friendly targets; auto-detect handheld/Gamescope or support `--form-factor handheld`).
- Keep any Linux windowing/tray helpers strictly inside `bins/hrpc-ui-glass/src/platform/linux.rs` and wire only capability-driven panels (no Ally-specific constants in `hrpc-ui-glass`).
- Create a user `.desktop` launcher (`~/.local/share/applications/hrpc-ui-glass.desktop`) so it can be launched from Desktop Mode or added as a Non-Steam shortcut in Gaming Mode.

Step 4 — Config, `systemd --user` Dual-Slot Service & Verification:
1. Copy `subprojects/nodes/rog-ally-x/hrpc.node.example.toml` to `~/.config/hrpc/hrpc.toml` (`role = "client"`, `library_host = false`, `host_peer = "pc-9800x3d-5070"`, `idle_interval_ms = 10000`, `skip_tags = ["hd_textures"]`, `host_config_isolation = true`, `exclude_shader_caches = true`).
2. Run HRPC workspace tests and `cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl -p hrpc-ui-glass` (keep `hrpc-tray` optional on Gaming Mode).
3. Install binaries to `~/.local/bin/` and stage both A/B slots (`~/.local/share/hrpc/slots/{a,b}/hrpcd`).
4. Install and enable `~/.config/systemd/user/hrpc-edge.service` (and `loginctl enable-linger "$USER"` so `hrpc-edge` stays alive cleanly across Gaming Mode <-> Desktop Mode switches).
5. Verify:
   - `systemctl --user status hrpc-edge` and low idle RSS / battery wakeup rate.
   - `hrpcctl status`, `hrpcctl modules`, and `hrpcctl peers` (confirm discovery of `jaspers-pc`, `rog-flow`, and `jaspers-mac-mini` over Tailscale).
   - `hrpcctl call local telemetry.snapshot`, `hrpcctl call local power.status`, and remote `hrpcctl call pc-9800x3d-5070 ai.status`.
   - Zero-downtime slot swap via `hrpcctl deploy --from target/release/hrpcd --sync-both`.

Strict invariants:
- NEVER host the game library (`library_host = false`).
- Save-sync safety: enforce `min_sync_peers = 2`, `require_quorum_agreement = true`, `progress_guard = true`, `first_boot_monitor = true`, `first_boot_bkp_archive = true`, and `auto_redirect_new_saves = true` using POSIX symlinks ONLY after verifying Flatpak / Steam Pressure-Vessel (`STEAM_COMPAT_MOUNTS`) sandbox visibility (fall back to `copy_only` when sandboxed). Never redirect shared roots (`$XDG_DATA_HOME`, `Documents`, etc.) and never sync GPU shader caches across dissimilar GPUs/drivers.
- Off-grid behavior: drop to `silent` TDP profile when unplugged on battery in Bluetti Tier 2-4; charge directly over USB-C PD (up to 100W).
- NEVER kill `hrpc-edge` or `hrpcd` directly to upgrade — always use `hrpcctl deploy --from target/release/hrpcd --sync-both`.
- Do NOT break Windows or macOS builds in shared crates. Do NOT commit personal configs (`hrpc.toml`), keys, saves, or binaries to Git. Commit clean source changes and report exact test, RSS, and peer verification outputs.
```

---

## 5. `rog-flow-z13` (Windows 11 — Replace G-Helper + LM-Runner with HRPC)

> Paste into Antigravity on the **ROG Flow Z13** Windows 11 hybrid workstation (after syncing/cloning the `hrpc` repo to that machine).

```text
You are the portable Windows AI Director runner for HRPC (node: `rog-flow-z13`).
Goal: Replace legacy `g-helper` / `g-helper-FlowZ13` AND `LM-Runner` on this ROG Flow Z13 with the modular, dual-slot HRPC runtime (`hrpc-edge`, `hrpcd`, `hrpc-tray`, `hrpcctl`, and `hrpc-ui-glass`), while preserving all existing GGUF/LocalAI models, llama-server binaries, and hardware profiles zero-copy.

Read first:
- `AGENTS.md`, `PROJECT.md`, `subprojects/nodes/rog-flow-z13/PROJECT.md`, and `subprojects/nodes/rog-flow-z13/hrpc.node.example.toml`.
- Inspect the existing `hrpc-mod-x3d-hw` / `hrpc-mod-ai` module patterns and `bins/hrpc-ui-glass` capability-driven `GlassPanel` registry so everything stays clean, modular, and hardware-agnostic.

Step 1 — Sync & Inventory (non-destructive):
1. Ensure this machine is on the latest `hrpc` `main` branch.
2. Locate and inspect local `g-helper` / `g-helper-FlowZ13` and `LM-Runner` installations, autostart tasks/Run keys, configs, `llama-server` binaries, and GGUF/LocalAI model directories. Do NOT stop, delete, or modify them yet.

Step 2 — Hardware-Isolated Flow Z13 Module (`modules/hrpc-mod-z13-hw`):
- Build a Windows-gated, auto-detected hardware module for ASUS Flow Z13 / laptop hardware (never conflicts with the X3D desktop module):
  - ASUS ACPI/WMI performance profiles (Silent / Balanced / Turbo), APU TDP (SPL / sPPT / fPPT), and fan curves.
  - Battery charge limit cap, GPU Eco / Standard / Optimized mode, display Hz / overdrive, and keyboard/rear RGB controls.
  - Feed battery/AC/USB-C PD telemetry into `hrpc-mod-power` (`supply_mode = "usb_c_pd"`, relaxed idle polling on battery).

Step 3 — Cross-Platform LM-Runner Module (`modules/hrpc-mod-lmrunner`):
- Zero-copy slot-in for the existing `LM-Runner` / `llama-server` binaries and GGUF/LocalAI model folders (keep original files and paths untouched).
- Run inference backends detached so active models survive `hrpcd` dual-slot hot-swaps.
- Advertise `capability:openai_compat` on the HRPC mesh when active, expose live token/s + memory/KV telemetry and model load/unload RPCs, and support remote LoRA/dataset job dispatch to `pc-9800x3d-5070` (with eco LLM fallback to `mac-mini-m4`).

Step 4 — Liquid Glass UI Panels (`bins/hrpc-ui-glass`):
- Wire capability-driven `GlassPanel` views for Z13 hardware tuning/battery/GPU/display and LM-Runner model/endpoint/dispatcher controls.
- Keep `hrpc-ui-glass` strictly hardware/OS-agnostic (no Z13-specific constants or Win32 calls outside `platform/`).
- Preserve `Tablet` / `Desktop` / `Handheld` form-factor DPI scaling and tray integration.

Step 5 — Build, Config, Safe Cutover & Verify:
1. Copy `subprojects/nodes/rog-flow-z13/hrpc.node.example.toml` to `%APPDATA%\HRPC\hrpc.toml` (keep `role = "client"`, `library_host = false`, `host_peer = "pc-9800x3d-5070"`, `host_config_isolation = true`, `exclude_shader_caches = true`).
2. Run HRPC tests and `cargo build --release --workspace` (build `hrpc-edge`, `hrpcd`, `hrpc-tray`, `hrpcctl`, `hrpc-ui-glass`).
3. Install the Start Menu shortcut with `packaging/windows/install-start-menu-shortcut.ps1`.
4. Stage both A/B slots (`%APPDATA%\HRPC\slots\{a,b}\hrpcd.exe`), register & start `\HRPC-Edge` and `\HRPC-Tray`, and verify live endpoints (`hrpcctl status`, `hrpcctl modules`, `hrpcctl peers`, `hrpcctl call local telemetry.snapshot`, `hrpcctl call local power.status`, and remote `hrpcctl call pc-9800x3d-5070 ai.status`).
5. Only AFTER HRPC Edge + Tray + Liquid Glass + Z13 HW + LM-Runner pass live verification, create and run `packaging/windows/replace-z13-stack.ps1` (self-elevating, modeled on `replace-ghelper-x3d.ps1`) to stop legacy `g-helper` and `LM-Runner` processes and disable their old autostart tasks/entries — keep the old files on disk as fallback.
6. Verify a clean zero-downtime slot swap via `hrpcctl deploy --from target/release/hrpcd.exe --sync-both`.

Strict invariants:
- NEVER set `library_host = true` on this node. Enforce `min_sync_peers = 2`, `require_quorum_agreement = true`, `progress_guard = true`, `first_boot_monitor = true`, `first_boot_bkp_archive = true`, and `auto_redirect_new_saves = true` (NTFS directory junctions on leaf title folders only, after clean exit).
- Off-grid behavior: charge via Bluetti Elite 300 100W/140W USB-C PD rail; drop to eco profile and offload heavy jobs when off-grid.
- NEVER kill `hrpc-edge` or `hrpcd` directly to upgrade — always use `hrpcctl deploy --from target/release/hrpcd.exe --sync-both`.
- Do NOT commit personal configs (`hrpc.toml`, model paths), API keys, models, or binaries to Git. Commit clean source changes on `main` and report exact test/RSS/cutover results.
```

---

## 6. `hrpc-rpi-os` (Headless Raspberry Pi — Remote Setup via Headless Tailscale Linkage)

> **Paste this into Antigravity on your `mac-mini-m4` or Windows/Linux PC** — NOT directly on the Raspberry Pi. It reprograms and deploys to the headless Pi over **Tailscale SSH**.

```text
You are the remote ARM64 provisioning runner for `hrpc-rpi-os` (headless Raspberry Pi Zero 2 W on a B&Q Station G3 40-pin GPIO socket, or RPi 4/5 off-grid edge hub).
Read `AGENTS.md`, `PROJECT.md`, `subprojects/hrpc-rpi-os/PROJECT.md`, `modules/hrpc-mod-lora-mesh/PROJECT.md`, and `modules/hrpc-mod-energy/PROJECT.md` first.

Target host (replace before running):
- Tailscale SSH target: `<user>@<rpi-tailscale-hostname>` (already reachable headless on tailnet)
- Hardware variant: `<zero2w-station-g3 | rpi4-5-edge-hub>`

Provisioning goals (execute remotely over Tailscale SSH):
1. Cross-compile pure static `aarch64-unknown-linux-musl` binaries from this workstation (`hrpc-edge`, `hrpcd`, `hrpcctl`) with minimal features (`--no-default-features` + only `power` / required headless modules — zero GUI/desktop bloat). Verify static linkage (`file` / `ldd`).
2. Prepare a power-loss-proof filesystem layout: read-only rootfs (or overlayfs + tmpfs logs) + dedicated persistent `/data` partition (`noatime`) so abrupt solar/battery cuts never corrupt storage.
3. Deploy binaries into `/data/hrpc/slots/{a,b}/` and `/usr/local/bin/{hrpc-edge,hrpcctl}`, copy `subprojects/hrpc-rpi-os/hrpc.node.example.toml` to `/data/hrpc/hrpc.toml` (set `standby_mode = "cold"` on 512 MB Zero 2 W; `"warm"` on RPi 4/5), and install the boot service + hardware watchdog recovery.
4. Configure B&Q Station G3 interop (`local_daemon` / `meshtasticd` on 40-pin GPIO for Zero 2 W drop-in, or USB serial for RPi 4/5) and Bluetti Elite 300 BLE + optional Modbus TCP polling + Tier 4a/4b `WanHealthMonitor` for Fiber ONT + C4000XG on the 12V/30A XT90 DC rail.

Strict hardware & safety guardrails:
- RF Safety: Keep `antenna_confirmed = false` in config until the operator explicitly confirms a matched external SMA antenna is attached. Verify DC5521 input is 9V-19V DC (NEVER > 19V) or 15V USB-C PD.
- Power Safety: Keep `allow_output_switching = false` and `self_powered_rail = true` (anti-brick interlock: RPi must NEVER cut the 12V rail powering itself). Remind the operator to use per-branch inline fuses on the 30A XT90 bus and verify center-positive DC5521 polarity for the C4000XG (`12V 4A`).
- Never commit keys, Wi-Fi/Tailscale auth keys, or built ARM64 binaries to Git.

Verification over Tailscale SSH:
1. Confirm `hrpc-edge` survives a reboot headless and reconnects cleanly to Tailscale.
2. Check idle RAM (`free -m` / `hrpcctl status`) meets `< 18 MB` total HRPC footprint on Zero 2 W.
3. Verify `hrpcctl peers` from this workstation sees the RPi online, and test a remote `hrpcctl --url http://<rpi-tailscale-ip>:7472 status` and `deploy --sync-both`.
```
