# HRPC — Heterogeneous Remote Peer Control

Ultra-lightweight, modular, peer-to-peer Rust background service for **Linux, Windows, and macOS**.

- **Zero-downtime A/B (Blue/Green) parallel daemon slots** behind a minimal immutable edge router (`hrpc-edge`) so one slot serves peers and keeps detached workloads running while the other is updated, verified, promoted, and synced automatically.
- **Hardware- & software-agnostic opt-in modules** covering telemetry, wall power modeling, hardware tuning, RGB/pixel matrix surfaces & generic HUD ingest, HID audio/controller bridges, display/AV control, managed workloads, tombstone-synced asset vaults & smart classification, cross-peer compute/training jobs, and OS ops.
- **Cross-platform peer mesh** with Tailscale-first + mDNS LAN discovery, Ed25519/mTLS/tailnet auth, CBOR/JSON RPC + streaming, and capability negotiation (`NodeManifest`).

## Documentation

- [PROJECT.md](PROJECT.md) — Full architecture specification, module contracts, wire protocol, dual-slot hot-swap lifecycle, and phased roadmap.
- [AGENTS.md](AGENTS.md) — Multi-runner collaboration guide for Windows, Linux, and macOS developers and AI agents.
- [hrpc.example.toml](hrpc.example.toml) — Annotated example node configuration.
