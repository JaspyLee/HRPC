# HRPC — Heterogeneous Remote Peer Control

Ultra-lightweight, modular, peer-to-peer Rust background service for **Linux, Windows, and macOS**.

- **Zero-downtime A/B (Blue/Green) parallel daemon slots** behind a minimal immutable edge router (`hrpc-edge`) so one slot serves peers and keeps detached workloads running while the other is updated, verified, promoted, and synced automatically.
- **Hardware- & software-agnostic opt-in modules** covering telemetry, wall power modeling, hardware tuning, RGB/pixel matrix surfaces & generic HUD ingest, HID audio/controller bridges, display/AV control, managed workloads, tombstone-synced asset vaults & smart classification, cross-peer compute/training jobs, and OS ops.
- **Cross-platform peer mesh** with Tailscale-first + mDNS LAN discovery, Ed25519/mTLS/tailnet auth, CBOR/JSON RPC + streaming, and capability negotiation (`NodeManifest`).
- **On-demand native GPU Liquid Glass UI (`hrpc-ui-glass`)**: `0 MB` idle RAM when closed, cross-platform (`wgpu` DX12 / Vulkan / Metal), capability-driven pluggable panels (`GlassPanel` + generic RPC inspector for future modules), remote peer targeting, and adaptive `Desktop` / `Tablet` (Flow Z13) / `Handheld` (Ally X Bazzite / Gamescope) layouts with OS-specific DWM/lens features cleanly isolated.

## Documentation

- [PROJECT.md](PROJECT.md) — Full architecture specification, module contracts, wire protocol, dual-slot hot-swap lifecycle, and phased roadmap.
- [AGENTS.md](AGENTS.md) — Multi-runner collaboration guide for Windows, Linux, ARM64/RPi, and macOS developers and AI agents.
- [RUNNER_PROMPTS.md](RUNNER_PROMPTS.md) — Singular, paste-ready Antigravity onboarding prompts for each machine (+ headless Tailscale provisioning prompt for `hrpc-rpi-os`).
- [hrpc.example.toml](hrpc.example.toml) — Annotated example node configuration.

## Device Sub-Projects

| Node | OS / Target | Primary Role |
| :--- | :--- | :--- |
| [pc-9800x3d-5070](subprojects/nodes/pc-9800x3d-5070/PROJECT.md) | Windows 11 (`x86_64`) | Primary GPU compute, LoRA trainer, synced vault, **exclusive game library host**, desktop surfaces & AV host |
| [pc-i7-8700-4060](subprojects/nodes/pc-i7-8700-4060/PROJECT.md) | Windows 11 / Linux (`x86_64`) | Secondary GPU / WoL burst worker & backup vault mirror |
| [mac-mini-m4](subprojects/nodes/mac-mini-m4/PROJECT.md) | macOS (`aarch64`) | 24/7 low-power hub, MLX LLM/classifier, Bluetti coordinator, Station G3 gateway & web UI |
| [rog-ally-x](subprojects/nodes/rog-ally-x/PROJECT.md) | Linux (`x86_64`) | Portable handheld, native Linux HAL runner, save sync & field terminal |
| [rog-flow-z13](subprojects/nodes/rog-flow-z13/PROJECT.md) | Windows 11 (`x86_64`) | Portable AI Director (`LocalAI`/`LM-Runner`) & remote job dispatcher |

## Embedded OS

| Sub-Project | Target | Purpose |
| :--- | :--- | :--- |
| [hrpc-rpi-os](subprojects/hrpc-rpi-os/PROJECT.md) | RPi Zero 2 W / 4 / 5 (`aarch64-musl`) | Ultralite headless read-only Linux + Rust hybrid OS (mounts directly on Station G3 40-pin socket or runs as edge hub) |

## Hardware Interop Modules

| Module | Provider | Purpose |
| :--- | :--- | :--- |
| [hrpc-mod-lora-mesh](modules/hrpc-mod-lora-mesh/PROJECT.md) | **B&Q Station G3** (Meshtastic / MeshCore) | Generic LoRa mesh interop, RF/GPS/I2C telemetry & signed `< 200 B` off-grid micro-RPC bridge |
| [hrpc-mod-energy](modules/hrpc-mod-energy/PROJECT.md) | **Bluetti Elite 300** (Modbus TCP / BLE) | Generic battery/solar telemetry & closed-loop 4-tier off-grid AI & networking policy engine |
| [hrpc-mod-library](modules/hrpc-mod-library/PROJECT.md) | Host-scoped `FolderCatalog` / `HRPC-Drop v1` | Classified game/folder library (X3D PC host only), discrete save profiles (owner + friends), `HRPC-Delta` & invite/sneakernet multiplayer sync |
