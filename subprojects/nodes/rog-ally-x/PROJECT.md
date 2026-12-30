# Sub-Project: `rog-ally-x` (Portable Linux Handheld & Linux HAL Validation Node)

**Portable handheld node running HRPC on Linux (`x86_64-unknown-linux-gnu`). Serves as the native Linux HAL runner (`hwmon`, RAPL, `amd_pstate`, `asus-nb-wmi`, PipeWire), cross-device game-save sync peer, and mobile off-grid field terminal.**

---

## 1. Hardware Profile & Fleet Role

| Attribute | Specification |
| :--- | :--- |
| **APU / RAM** | AMD Ryzen Z1 Extreme, 24 GB LPDDR5X |
| **Battery / Charge** | 80 Wh internal battery, USB-C PD (up to 100W) |
| **OS & Target** | Linux (`x86_64-unknown-linux-gnu`, `systemd` user service + optional `udev` rules) |
| **Primary Fleet Roles** | `handheld`, `linux-runner`, `save-sync`, `field-terminal` |

## 2. Enabled HRPC Modules & Cargo Features

| Module | Enabled | Providers / Notes |
| :--- | :---: | :--- |
| `telemetry` | Yes | Linux `hwmon`, RAPL/battery discharge, `amdgpu` DRM, fan RPM |
| `power` | Yes | `WallPowerTracker` (`battery` / `usb_c_pd` profiles, fuzzy thermal/fan inference when PPT absent) |
| `tuning` | Yes | `amd_pstate`/EPP, TDP/PPT presets (`silent` / `balanced` / `performance`), `asus-nb-wmi` / `platform_profile` |
| `peripherals` | Yes | Gamepad/DualSense roster + PipeWire/ALSA HID audio bridge (when enabled) |
| `library` | Yes (`client` only) | Pulls selected games/modpacks via `HRPC-Delta` (skipping `hd_textures` overlay to save SSD space), syncs non-Steam-cloud PC & **per-emulator saves** across Windows ↔ Linux/SteamOS with relay-spool fallback when X3D PC sleeps, and isolates handheld graphics settings (`library_host = false`) |
| `lora_mesh` | Optional | Portable field terminal for B&Q Station G3 via USB-C or BLE |
| `ops` | Yes | Ludusavi/snapshot save sync across PC/handheld vaults, `systemd` control |
| `hrpc-web` | Optional | Local control view (typically connects to `mac-mini-m4` dashboard) |

## 3. Dual-Slot Hot-Swap & OS Service Setup
- **Service root**: `hrpc-edge` as `systemd --user` unit (`~/.config/systemd/user/hrpc-edge.service`).
- **Permissions**: Unprivileged by default; optional `udev` rules grant group access to `hidraw` and writable `hwmon`/TDP sysfs nodes (no root daemon required).
- **Local IPC**: Unix domain socket at `$XDG_RUNTIME_DIR/hrpc.sock`.
- **Standby mode**: `warm` (low battery impact; telemetry backs off automatically to low frequency when idle).

## 4. Off-Grid Energy Tier Behavior
- Self-powered via 80 Wh battery or trickle-charged from **Bluetti Elite 300's 100W / 140W USB-C PD** port.
- Automatically drops to `silent` TDP profile when disconnected from AC/PD power in Tier 2–4; unaffected by AC inverter shutdown.

## 5. Build & Verification (Linux Runner)
```bash
cargo build --release -p hrpc-edge -p hrpcd -p hrpcctl \
  --features "telemetry,power,tuning,peripherals,ops,mesh_tailscale,mesh_mdns"
hrpcctl deploy --from target/release/hrpcd --sync-both
```
- Validate FreeDesktop Trash delete, PipeWire device listing, and idle RSS / battery wakeups (`powertop` / `systemctl --user status hrpc-edge`).
