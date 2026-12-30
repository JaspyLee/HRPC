# `hrpc-rpi-os` — Ultralite Headless Linux + Rust Hybrid OS for Raspberry Pi

**A purpose-built, power-loss-proof, ultra-lightweight headless Linux + Rust OS image where `hrpc-edge` + dual-slot `hrpcd` IS the foundational system control plane.**

---

## 1. Vision & Design Targets

Instead of layering Python, Docker, cloud-init, and heavy desktop packages onto a generic Raspberry Pi OS image, `hrpc-rpi-os` strips the userland down to the bare minimum required for reliable off-grid networking, hardware buses, and static `musl` Rust binaries:

- **Total Daemon Budget**:
  - `hrpc-edge` (immutable supervisor + router): **< 3–4 MB RSS**
  - Active `hrpcd` (`slot-a` or `slot-b`): **< 8–12 MB RSS**
  - Warm standby `hrpcd` (optional on RPi 4/5; cold-standby default on 512 MB Zero 2 W): **< 5 MB RSS**
- **Boot Time**: Target **< 6–10 seconds** from power apply to live HRPC peer + LoRa mesh beacon.
- **Idle Power**: **~1.5–3W** (RPi Zero 2 W) / **~3–7W** (RPi 4/5) — ideal for direct 12V/USB-C PD feed from **Bluetti Elite 300**.

---

## 2. Supported Hardware Targets

| Target | Board / Arch | RAM / Power | Primary Role |
| :--- | :--- | :--- | :--- |
| **Target A — Embedded LoRa Node** | **Raspberry Pi Zero 2 W** (`aarch64`) | 512 MB / ~1.5–3W | Mounts **directly onto the B&Q Station G3 40-pin GPIO MCU socket**, replacing the ESP32-S3 board to run native Linux `meshtasticd` (or future Rust SX1262 SPI driver), Grove GPS/I2C, BLE polling of Bluetti Elite 300, and Tier 4 Survival Beacon duties. |
| **Target B — Off-Grid Edge Hub** | **RPi 4 / RPi 5 / CM4 / CM5** (`aarch64`) | 2–8 GB / ~3–7W | Always-on off-grid networking hub: Tailscale subnet router, fallback local Wi-Fi AP + WireGuard, local DNS, Bluetti Modbus TCP + BLE poller, Station G3 USB/GPIO gateway, lightweight vault mirror, **12V DC Load Router & Fiber/WAN Watchdog** (for ONT + C4000XG), and Tier 4a/4b policy coordinator failover. |

### Optional 12V DC Load Router & Fiber/WAN Watchdog
When paired with a **Bluetti Elite 300 12V/30A XT90** fused distribution block (see [hrpc-mod-energy](file:///P:/hrpc/modules/hrpc-mod-energy/PROJECT.md)), `hrpc-rpi-os` can optionally drive GPIO/I2C MOSFET or latching relay channels plus `INA219`/`INA226` current/voltage sensors to:
- Monitor live 12V wattage for the **Fiber ONT (modem)** and **CenturyLink/Lumen C4000XG router** (`12V 4A DC5521`, center-positive).
- Take over `WanHealthMonitor` fiber liveness probing in **Tier 4a** when `mac-mini-m4` sleeps, keeping internet + Tailscale alive on pure DC (bypassing AC inverter tare loss).
- Independently power-cycle a stalled ONT/router or shed the WAN branch in **Tier 4b** when fiber is confirmed down or SoC drops below `wan_min_soc_pct`, while keeping `hrpc-rpi-os` + Station G3 online for days.

---

## 3. Hybrid Linux + Rust Architecture

```text
┌──────────────────────────────────────────────────────────┐
│  Static Rust Control Plane (aarch64-unknown-linux-musl)  │
│  • hrpc-edge  (PID-supervised service root, < 4 MB)      │
│  • slots/a/hrpcd  &  slots/b/hrpcd (A/B hot-swap)        │
│  • hrpcctl (local/remote deploy, diagnostics, pairing)   │
├──────────────────────────────────────────────────────────┤
│  Minimal Userland (Buildroot OR Alpine Linux arm64)      │
│  • busybox/init (or minimal s6/systemd-light)            │
│  • wpa_supplicant / hostapd / nftables / bluez (opt-in)  │
│  • tailscaled (optional package)                         │
│  • meshtasticd (optional, for Station G3 SX1262 SPI)     │
├──────────────────────────────────────────────────────────┤
│  Minimal 64-bit Linux Kernel (aarch64)                   │
│  • Enabled: SPI, I2C, UART, GPIO, USB-CDC, Wi-Fi, BLE,   │
│    WireGuard/TUN, SquashFS, OverlayFS, Watchdog          │
│  • Stripped: HDMI/DRM desktop stacks, ALSA/sound bloat,  │
│    unused filesystem & enterprise drivers                │
└──────────────────────────────────────────────────────────┘
```

### Power-Loss-Proof Storage Layout (SD / eMMC Safe)
Off-grid solar/battery deployments experience abrupt power cuts. The image uses a 4-partition layout:
1. `p1` (`/boot`, FAT32, read-only): Kernel, DTBs, `config.txt`, `tryboot` bootloader flags.
2. `p2` (`rootfs_a`, SquashFS read-only): Base Linux OS slot A.
3. `p3` (`rootfs_b`, SquashFS read-only): Base Linux OS slot B (for atomic OS/kernel updates).
4. `p4` (`/data`, ext4 `noatime`, journaled + minimal writeback): Persistent `hrpc.toml`, Ed25519 keys, `slots/a` & `slots/b` Rust binaries, small tombstone/state logs, Wi-Fi credentials.

Volatile runtime dirs (`/var/log`, `/run`, `/tmp`) live on bounded **`tmpfs`** in RAM so SD card wear stays near zero.

### Dual-Layer A/B Updates
1. **Fast Layer (Seconds, Zero Reboot)**: `hrpc-edge` updates `hrpcd` via `slots/a` ↔ `slots/b` hot-swap (`hrpcctl deploy --from hrpcd-aarch64-musl --sync-both`).
2. **Base OS Layer (Atomic Reboot)**: Writes a new verified SquashFS image to the inactive `rootfs_a`/`rootfs_b` partition, invokes Raspberry Pi `tryboot` (or RAUC) with hardware watchdog auto-rollback if `hrpc-edge` fails to report healthy within 60 seconds.

---

## 4. Off-Grid Networking Modes

1. **WAN Online**: Connects to Tailscale tailnet (`tailscaled` + MagicDNS); advertises local capabilities (`lora_mesh`, `energy`, `relay`).
2. **LAN Only (WAN Down)**: Automatic mDNS (`_hrpc._tcp.local.`) discovery + local WireGuard/static peer routing.
3. **Isolated Field Mode (Router Off)**: Optional `hostapd` emergency Wi-Fi AP (enabled on button/policy/Tier 4) for phone/laptop setup + **Station G3 LoRa micro-RPC** bridge as last-resort link.

---

## 5. Cross-Compilation & Build Pipeline (Runnable from Any Runner)

```bash
# Static aarch64 musl binaries (buildable from Linux, macOS, or Windows CI/cross)
cargo zigbuild --release --target aarch64-unknown-linux-musl \
  -p hrpc-edge -p hrpcd -p hrpcctl \
  --no-default-features \
  --features "telemetry,power,lora_mesh,energy,mesh_tailscale,mesh_mdns"

# Planned image builder outputs (Buildroot external tree):
#   dist/hrpc-rpi-os-zero2w-aarch64.img.xz
#   dist/hrpc-rpi-os-rpi4-5-aarch64.img.xz
```

### Verification Checklist
- Confirm `ldd` reports `not a dynamic executable` (pure static `musl`).
- Verify `free -m` idle RSS meets `< 18 MB` total HRPC footprint on Zero 2 W.
- Verify hardware watchdog recovers cleanly from a simulated kernel/daemon fault.
- Verify Station G3 SPI/GPIO probe + Bluetti Elite 300 BLE read on cold boot with Ethernet/Wi-Fi disconnected.

---

## 6. Planned Layout
```text
subprojects/hrpc-rpi-os/
├── PROJECT.md
├── hrpc.node.example.toml
├── buildroot-external/     # (Planned) defconfigs for zero2w & rpi4/5, kernel fragments, overlay
├── overlay/                # (Planned) init scripts, udev rules for SPI/I2C/GPIO/USB, tmpfs fstab
└── scripts/                # (Planned) image build, flash, and SHA-256 verification scripts
```
