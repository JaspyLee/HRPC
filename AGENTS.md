# AGENTS.md — Multi-Runner Collaboration Contract for HRPC

This document defines how human developers and AI coding agents ("runners") operating on **Windows**, **Linux**, and **macOS** machines cooperate on the HRPC repository without conflicts or platform regressions.

---

## 1. Golden Rules

1. **Keep `hrpcd` & `hrpc-edge` ultra-lightweight (Dual-Slot Parallel Budget)**:
   - Never add GUI toolkits, heavy runtime dependencies, or unconditional vendor SDKs to `hrpc-core`, `hrpc-proto`, `hrpc-mesh`, `hrpc-edge`, or `hrpcd`.
   - Every module lives in `modules/hrpc-mod-*` behind an opt-in Cargo feature flag and a runtime `enabled` config toggle.
   - `hrpc-edge` must remain minimal and rarely modified (< 5 MB RSS) so it serves as the stable OS service root while `slot-a` and `slot-b` rotate freely beneath it.
   - Every module that touches exclusive OS hardware (USB HID, audio sinks, bound UDP ports) MUST implement cooperative `acquire_exclusive()` / `yield_exclusive()` hooks so two `hrpcd` instances can run in parallel and hand off without collisions.
   - Every module that spawns child processes (`workloads`, `jobs`) MUST launch them detached and support adopting running PIDs across a slot cutover.
2. **Genericize before implementing**:
   - Never hardcode machine names, drive letters (`P:\`, `D:\`), Tailscale tailnet domains, specific CPU/GPU models, or single-vendor app paths into core or module code.
   - Express hardware/software specifics strictly as **configuration values** or **pluggable driver/provider traits**.
3. **Protocol-first changes**:
   - Any change to RPC message shapes, capability names, or `NodeManifest` happens in `crates/hrpc-proto/` first, with backward-compatible `#[serde(default)]` fields and updated golden serialization tests.
   - Do not land breaking wire changes on an OS-specific branch.
4. **No secrets, binaries, or machine-local state in Git**:
   - Never commit `hrpc.toml` (only `hrpc.example.toml`), private keys, Tailscale auth keys, CivitAI API keys, `.exe`/`.dll`/`.dylib`/`.so` binaries, or local datasets/models.

---

## 2. OS Runner Ownership & Boundaries

Each runner contributes natively on its OS while keeping cross-platform builds green:

| Runner OS | Primary Ownership | Verification Responsibility |
| :--- | :--- | :--- |
| **Windows runner** (e.g., Desktop / Laptop) | `crates/hrpc-hal-windows/`, Win32 service/tray, optional Windows drivers (NVML, AMD SMU/PawnIO, ASUS WMI, WASAPI, Win32 HID) | `cargo test --workspace` on `x86_64-pc-windows-msvc`, native Windows hardware/service smoke tests |
| **Linux runner** (e.g., Handheld / Desktop / Server) | `crates/hrpc-hal-linux/`, `systemd` units, `udev` rules, `hwmon`/RAPL/DRM, PipeWire/ALSA, `hidraw` | `cargo test --workspace` on `x86_64-unknown-linux-gnu` (and `aarch64` if applicable), systemd & unprivileged permission tests |
| **Linux ARM64 / RPi runner** (e.g., RPi Zero 2 W / 4 / 5) | `subprojects/hrpc-rpi-os/`, static `musl` packaging, SquashFS/overlayfs A/B rootfs, SPI/I2C/GPIO/BLE `udev` rules, Station G3 drop-in mode | Cross-compile check for `aarch64-unknown-linux-musl`, static link verification, `< 18 MB` idle RSS & cold-boot watchdog tests |
| **macOS runner** (e.g., Apple Silicon Laptop / Mac Mini) | `crates/hrpc-hal-macos/`, `launchd` plists, IOKit/SMC/IOReport, `pmset`, CoreAudio, `IOHIDManager`, menu bar companion | `cargo test --workspace` on `aarch64-apple-darwin`, launchd & TCC permission behavior tests |
| **Any runner** (Portable crates) | `crates/hrpc-proto/`, `crates/hrpc-core/`, `crates/hrpc-mesh/`, `crates/hrpc-hal/`, `crates/hrpc-hal-mock/`, `crates/hrpc-web/`, portable logic in `modules/*` | Must compile & pass `cargo test` using `hrpc-hal-mock` with zero OS-specific `#[cfg]` leakage |

### Compile-Time Portability Rule
- OS-specific code MUST stay inside `crates/hrpc-hal-<os>/` or inside `#[cfg(target_os = "...")]` driver submodules that have clean fallback stubs (`Err(HalError::Unsupported)`) on other targets.
- A change made on Windows MUST NOT break `cargo check --workspace` on Linux or macOS (and vice versa).

---

## 3. Branching & Cross-Runner Handoff Protocol

1. **Branch naming**:
   - Portable / protocol work: `feat/<topic>` or `fix/<topic>`
   - OS-specific HAL/driver work: `feat/win-<topic>`, `feat/linux-<topic>`, `feat/macos-<topic>`
2. **Handoff notes in PRs / commit messages**:
   - State which OS(es) and feature flags were actually compiled and tested (`Tested on: windows-x86_64 (default + power + assets)`).
   - Explicitly flag any untested OS targets (`Needs verification on: linux, macos`) so the corresponding OS runner can pull, verify, and fix native edge cases.
3. **Cross-Peer Live Integration Testing**:
   - Once Phase 1 (`hrpc-mesh`) is active, multi-OS integration verification runs real `hrpcd` instances across Windows, Linux, and macOS over Tailscale or LAN using:
     - `hrpcctl peers` (mutual discovery & manifest exchange)
     - `hrpcctl call <remote-peer> core.ping` (RTT & auth check)
     - `hrpcctl call <remote-peer> telemetry.snapshot` (cross-OS schema conformance)
4. **Zero-Downtime Agent Auto-Deploy**:
   - Any agent session updating a live machine should **never** kill the running `hrpcd` service directly. Instead, build the release binary and run:
     `hrpcctl deploy --from target/release/hrpcd --sync-both`
   - This stages into the inactive slot, runs health/contract probes while the active slot keeps serving workloads, atomically promotes with automatic rollback on failure, and then brings both slots up to the new verified build.
5. **Handoff Ledger (Optional for multi-agent sessions)**:
   - When coordinating multiple AI runners asynchronously on the same milestone, maintain a concise `HANDOFF.md` (or GitHub Issues/PRs) listing: **Active Branch**, **Protocol Version**, **Completed**, **Needs Other OS Runner**, and **Next**.

### Concurrent Multi-Runner Git Sync Protocol
Multiple machines (`pc-9800x3d-5070`, `rog-flow-z13`, `rog-ally-x`, `mac-mini-m4`, `pc-i7-8700-4060`, `hrpc-rpi-os`) share the canonical remote **`https://github.com/JaspyLee/HRPC.git`** on branch **`main`**. Every runner session MUST follow this checklist:

1. **Before starting work**:
   - Confirm `origin` points to `https://github.com/JaspyLee/HRPC.git` (`git remote -v`).
   - Ensure Git identity is configured (`git config --global user.name` and `user.email`).
   - If a previous rebase/cherry-pick was left paused, inspect `git status` and cleanly abort/resolve it before pulling.
   - Sync latest commits safely:
     ```text
     git pull --rebase --autostash origin main
     ```
2. **Keep edits isolated**:
   - Place machine- or OS-specific code in dedicated modules (`modules/hrpc-mod-*`, `platform/<os>.rs`).
   - Keep edits to shared files (`Cargo.toml`, `bins/hrpcd`, `bins/hrpc-ui-glass`) minimal and additive so concurrent sibling runners rebase cleanly.
3. **Pre-commit hygiene**:
   - Inspect `git status -s` and `git diff --cached --stat` before committing.
   - NEVER stage ComfyUI installs, venvs, SD/LLM model weights (`*.safetensors`, `*.ckpt`, `*.gguf`, etc.), sidecars, generated media, calibration photos, runtime configs (`hrpc.toml`, `*_config.json`, `surface_optics.json`), API keys, saves, Git bundles, or compiled binaries.
4. **Before pushing**:
   - Re-sync with any sibling commits that landed while you worked:
     ```text
     git pull --rebase origin main
     ```
   - If upstream commits landed, re-run the relevant tests/build to verify compatibility.
   - Push with `git push origin main` — **NEVER** run `git push --force` on `main`.
   - If rejected as non-fast-forward because another runner just pushed, run `git pull --rebase origin main`, resolve any conflicts cleanly, re-verify tests, and push again.
5. **Self-upgrade after pulling**:
   - If pulled commits change `hrpcd` or active modules, rebuild and hot-swap via `hrpcctl deploy --from <hrpcd> --sync-both` — never kill `hrpc-edge` or `hrpcd` directly.

---

## 4. Hardware Safety Guardrails

Runners working on `hrpc-mod-lora-mesh`, `hrpc-mod-energy`, or `subprojects/hrpc-rpi-os` MUST preserve these hard safety invariants:

1. **RF Transmission Safety (B&Q Station G3 / high-power PA)**:
   - Active TX defaults to gated (`antenna_confirmed = false`). Never transmit without a properly matched external SMA antenna attached — keying the Station G3 35 dBm PA unloaded can permanently damage the RF stage.
   - Surface supply-voltage advisories clearly: DC5521 barrel input is **9V–19V DC** (≥ 25W; **never exceed 19V**), USB-C PD is **15V DC**.
   - Keep `PolicyCommand` LoRa micro-RPC frames strictly authenticated (Ed25519/HMAC) and rate-limited against channel utilization caps.
2. **Power-Station Switching Safety (Bluetti Elite 300 / `hrpc-mod-energy`)**:
   - `allow_output_switching` defaults to **`false`**. Remote AC/DC rail shutoff must be explicitly opted into by the operator.
   - All automated tier transitions MUST enforce **hysteresis** (default `+5% SoC`) and **dwell timers** (default `120 s`) so passing clouds or brief spikes never thrash PCs or inverters.
   - Tier 4 AC shutoff requires prior graceful-suspend confirmation (or explicit timeout override) from dependent desktop peers so vaults and filesystems never experience abrupt power loss.
   - **Anti-brick `self_powered_rail` interlock**: A coordinator node MUST NEVER switch off the DC/AC rail powering itself (enforce `self_powered_rail = true` whenever the host shares a Bluetti 12V DC bus).
   - **12V DC distribution safety**: Any tap off the Bluetti Elite 300 **12V/30A XT90** rail (e.g., to Fiber ONT, C4000XG `12V 4A DC5521`, Station G3, or RPi buck converter) MUST use **per-branch inline fuses** sized to the wire/load and verified barrel polarity (**center-positive** for C4000XG) before energizing.
3. **Invite, Library & Save-Sync Isolation (`hrpc-mod-library`)**:
   - `library_host` defaults to **`false`** (`role = "client"`). Only explicitly designated host nodes (in the reference fleet, **only `pc-9800x3d-5070`**) may expose library catalogs or issue invite links.
   - Invite tokens (`/invite/<token>`) MUST stay strictly sandboxed from private HRPC admin, hardware, energy, mesh RPCs, `owner` saves, and entries not marked `share_policy = "invite_allowed"`. `invite_portal.enabled` defaults to `false`.
   - Enforce canonical path verification and symlink-escape rejection on every catalog, chunk, save, and sneakernet read/write.
   - Always write an atomic pre-swap snapshot to `generations/` and check for concurrent conflicts before switching discrete save profiles.
   - **Save corruption & compatibility guards**: Never overwrite a healthy remote save with a 0-byte/truncated local file (`corruption_guard = true`). Never sync GPU shader caches across dissimilar GPUs/drivers, keep per-host graphics configs isolated, keep emulator save states disabled by default (strictly tagged with `(emulator_id, emulator_version, core_hash)` when enabled), and ensure any `save_relay_spool` node stores encrypted save deltas only (never hosting game libraries).
   - **Quorum & new-game protection invariants**: Automatic save sync MUST require **≥ 2 powered-on, actively syncing HRPC peers** agreeing on causal lineage and newest revision (`min_sync_peers = 2`; never raw wall-clock `mtime` alone). `progress_guard = true` + `first_boot_monitor = true` MUST learn each title's first-boot new-game save signature (`FirstBootBaseline`), refuse to replace any older save with a baseline-matching fresh save **unless the target directory is already empty**, and move flagged regressions to `quarantine/` unless explicitly forced by the user. `first_boot_bkp_archive = true` MUST capture a write-once, `BLAKE3`-verified compressed `.bkp` archive (`baselines/<title_id>.bkp`) of the untouched initial save structure **before** any redirection or sync modifies it, and never overwrite it automatically.
   - **Save redirector safety invariants (`SaveRedirector`)**: Never move or redirect a save directory while the owning game/emulator process is running. Never redirect protected shared parent directories (`%APPDATA%`, `Documents`, `My Games`, `$XDG_DATA_HOME`, `~/Library/Application Support`) — redirect leaf title folders only. Prefer unprivileged NTFS directory junctions on Windows, verify Flatpak/Proton/macOS sandbox visibility before symlinking (falling back to `copy_only` when blocked), and keep every redirect reversible via `redirects.json` / `saves.unredirect`.
   - Never commit game files, savegames, sneakernet payloads, or invite tokens to Git.
