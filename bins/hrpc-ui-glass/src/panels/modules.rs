use super::{badge_pill, GlassPanel, PanelContext, PanelScope};
use crate::client::UiSnapshot;
use crate::config::FormFactor;
use hrpc_proto::{ModuleState, ModuleStatus, PeerInfo};
use rust_glass::prelude::*;
use serde_json::Value;

const EXT_COLOR: Color = Color::hex(0xA78BFA);

#[derive(Default)]
pub struct ModulesPanel {
    selected_key: Option<String>,
    show_rpc_inspector: bool,
    inspector_method: String,
    inspector_params: String,
}

#[derive(Debug, Clone)]
struct ModuleListEntry {
    key: String,
    external_host: Option<String>,
    external_os: Option<String>,
    status: ModuleStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ModuleOverview {
    summary: &'static str,
    lifecycle: &'static str,
    surface_hint: &'static str,
}

fn peer_matches_target(peer: &PeerInfo, target: &str) -> bool {
    let t = target.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("local") {
        return false;
    }
    peer.name.eq_ignore_ascii_case(t)
        || peer.address == t
        || peer.aliases.iter().any(|a| a.eq_ignore_ascii_case(t))
}

fn collect_module_entries(snap: &UiSnapshot) -> Vec<ModuleListEntry> {
    let mut entries = Vec::new();
    for m in snap.active_modules() {
        entries.push(ModuleListEntry {
            key: format!("local::{}", m.id),
            external_host: None,
            external_os: None,
            status: m.clone(),
        });
    }

    let current_node_id = snap.manifest.as_ref().map(|m| m.node_id.as_str());
    let mut peers: Vec<&PeerInfo> = snap
        .peers
        .iter()
        .filter(|p| {
            if !p.online || p.modules.is_empty() {
                return false;
            }
            if let (Some(pid), Some(cur)) = (p.node_id.as_deref(), current_node_id)
                && pid == cur
            {
                return false;
            }
            if !snap.is_local() && peer_matches_target(p, &snap.target) {
                return false;
            }
            true
        })
        .collect();
    peers.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

    for p in peers {
        for m in &p.modules {
            entries.push(ModuleListEntry {
                key: format!("ext::{}::{}", p.name, m.id),
                external_host: Some(p.name.clone()),
                external_os: Some(p.os.clone()),
                status: m.clone(),
            });
        }
    }

    entries
}

fn resolve_selected_key(entries: &[ModuleListEntry], current: Option<&str>) -> Option<String> {
    if let Some(cur) = current
        && entries.iter().any(|e| e.key == cur)
    {
        return Some(cur.to_string());
    }
    entries.first().map(|e| e.key.clone())
}

fn verbose_module_overview(id: &str, category: &str, exclusive_hw: bool) -> ModuleOverview {
    let lifecycle_excl = "Exclusive hardware module: acquires a single-owner lease between A/B daemon slots during hot-swaps so two slots never contend over the same USB HID, LED, or AV device.";
    let lifecycle_std = "Hot-pluggable module: can be enabled, disabled, or restarted live without dropping peer connections or interrupting detached background workloads.";

    match id {
        "telemetry" => ModuleOverview {
            summary: "Continuously samples CPU/APU temperatures, utilization, clocks, memory, fan RPMs, GPU sensors, and battery/AC readings using native platform backends with adaptive idle polling.",
            lifecycle: "Read-only sensor loop that backs off automatically on idle or battery power. Safe to restart anytime; other panes refresh as soon as the next poll sample arrives.",
            surface_hint: "Feeds Control gauges, top-bar battery/power pills, and wall power estimation across Windows, Linux, and macOS nodes.",
        },
        "tuning" => ModuleOverview {
            summary: "Manages performance profiles, power limits (PPT/TDP/RAPL/PL1), thermal caps (TCC/SMU), CPU boost/EPP/scheduler settings, GPU clock/power locks, charge limits, and custom fan curves exposed by this node's hardware backend.",
            lifecycle: "Applies changes immediately and falls back safely when optional vendor controls are unavailable or locked by OS firmware. Restarting reloads current hardware state cleanly.",
            surface_hint: "Controls appear automatically inside the Control tab based on the node's advertised tuning capabilities.",
        },
        "power" => ModuleOverview {
            summary: "Cross-platform wall power estimator that translates live component draw, PSU/adapter efficiency curves, supply mode (AC, USB-C PD, or battery), and outlet path losses into real-time watts and session kWh totals.",
            lifecycle: "Lightweight math engine with zero exclusive device locks. Preserves session energy counters across preset changes and slot swaps.",
            surface_hint: "Configured and visualized in the Control tab's Power card and shared with energy-policy peers.",
        },
        "compute" => ModuleOverview {
            summary: "Coordinates system/unified RAM budgets across AlwaysOnTiny and ExclusiveHeavy detached workers, enforces external storage mount & minimum free-disk guards, and reaps idle leases.",
            lifecycle: "Persists active worker PID leases across A/B daemon hot-swaps and automatically prunes dead processes without interrupting running workloads.",
            surface_hint: "Query `compute.status` or release heavy leases via `compute.release` in the Advanced RPC Inspector.",
        },
        "surfaces" => ModuleOverview {
            summary: "Unified ASUS lighting protocol controller for USB HID pixel matrices, Aura Sync RGB zones, detachable keyboard backlights, rear chassis lighting, and thumbstick RGB rings.",
            lifecycle: lifecycle_excl,
            surface_hint: "Exposes the ASUS Surfaces tab whenever compatible ASUS lighting hardware is present and enabled.",
        },
        "peripherals" => ModuleOverview {
            summary: "Maintains the live controller roster across Bluetooth and USB transports with battery/status reporting, haptics testing, and disconnect actions.",
            lifecycle: lifecycle_std,
            surface_hint: "Populates the Controllers tile inside the Peripherals tab for mouse, touch, and handheld navigation.",
        },
        "ds_bt_mic" => ModuleOverview {
            summary: "Optional wireless audio bridge that captures Bluetooth controller microphone streams, decodes them (e.g. Opus), and routes them to a configured system audio output device.",
            lifecycle: "Can be left stopped when not needed to keep idle CPU and wakeups near zero. Toggling off cleanly releases the audio endpoint.",
            surface_hint: "Managed from the Controller BT Audio Bridge tile in the Peripherals tab.",
        },
        "av" => ModuleOverview {
            summary: "Handles display refresh-rate presets, VRR mode, overdrive, built-in panel power toggling, dock-to-desktop switching, Gaming/Desktop session handoff, and optional external TV wake actions.",
            lifecycle: if exclusive_hw { lifecycle_excl } else { lifecycle_std },
            surface_hint: "Populates the Display & External AV tile inside the Peripherals tab using only the capabilities this host supports.",
        },
        "ai" => ModuleOverview {
            summary: "Generic ComfyUI lifecycle supervisor, local model catalog, deterministic Smart Sorter, PNG metadata Outputs Gallery, CivitAI browser/update tracker, and whole/component updater supporting zero-copy slot-in directories.",
            lifecycle: "Supervises ComfyUI and downloads independently so active model files, venvs, and custom nodes remain untouched on disk during HRPC upgrades.",
            surface_hint: "Provides the CUI tab and deep links into the unified Model Studio web interface.",
        },
        "lmrunner" => ModuleOverview {
            summary: "Cross-platform zero-copy local LLM runner wrapping existing GGUF/llama-server backends with live token/s and KV telemetry, VRAM fit gating, dynamic openai_compat mesh advertisement, and eco fallback routing to peer nodes.",
            lifecycle: "Launches inference servers detached so loaded models survive dual-slot A/B daemon hot-swaps without unloading VRAM.",
            surface_hint: "Provides the LM-Runner tab with endpoints, dispatcher, presets, and model catalog tiles.",
        },
        "ops" => ModuleOverview {
            summary: "Provides OS maintenance utilities such as background vendor service/task toggles, BIOS and driver update inspection, Wake-on-LAN readiness, log snapshots, and system keep-awake control.",
            lifecycle: "Read-safe by default; privileged actions are explicitly gated per node configuration and never required for core daemon operation.",
            surface_hint: "Surfaces keep-awake and maintenance controls inside the Control tab's System Ops tile.",
        },
        "assets" => ModuleOverview {
            summary: "Manages synced asset vaults and backup mirrors across fleet peers with configurable access modes, safe trash deletion, and tombstone retention.",
            lifecycle: "Runs with minimal idle overhead and preserves existing vault directories untouched when toggled or upgraded.",
            surface_hint: "Status and vault metadata can be inspected live via the RPC inspector or Fleet views.",
        },
        "library" => ModuleOverview {
            summary: "Coordinates game/folder library access (host role on primary desktop only) or client-only save-game synchronization enforcing multi-peer quorum, progress guards, first-boot backups, sandbox checks, and config isolation.",
            lifecycle: "Safety-first state machine: refuses destructive overwrites on baseline/new-game saves and stages transfers safely across peers.",
            surface_hint: "Role-gated per node config (`host` vs `client`); inspect live sync state via `library.status`.",
        },
        "energy" => ModuleOverview {
            summary: "Monitors portable LiFePO4 power stations (Modbus TCP / BLE), coordinates fleet power tiers with hysteresis and dwell timers, and tracks backup WAN rail health.",
            lifecycle: "Defaults to read-only monitoring (`allow_output_switching = false`) with anti-brick interlocks protecting active network and self-powered rails.",
            surface_hint: "Broadcasts fleet energy tiers consumed by heavy GPU, portable, and hub nodes.",
        },
        "update" => ModuleOverview {
            summary: "Gossips running git SHA, binary hash, verified/quarantined SHAs, and interlock status across all HRPC peers, and optionally performs Ed25519/BLAKE3 signed-release or quorum-gated dual-slot `hrpcd` updates.",
            lifecycle: "Defaults to safe `notify` mode. In `canary` or `quorum_auto` mode, only hot-swaps `hrpcd` after clean-tree, AC-power, grid, and compute-lease interlocks pass, and automatically quarantines any SHA that fails health stabilization.",
            surface_hint: "View alignment, switch mode, or trigger checks/updates inside the Fleet tab's Version & Update Consensus card.",
        },
        "asus_updates" => ModuleOverview {
            summary: "Lightweight read-only advisor polling official ASUS BIOS and component driver endpoints for ASUS motherboards, laptops, and handhelds.",
            lifecycle: "Persists results and HTTP ETag cache to disk with zero idle HTTP memory, skips background polls on battery or off-grid power, and never flashes BIOS or installs drivers automatically.",
            surface_hint: "View advisories in Control -> Firmware & Driver Advisors or across peers in Fleet.",
        },
        "nvidia_updates" => ModuleOverview {
            summary: "Lightweight read-only advisor comparing the installed NVIDIA GPU driver version against official WHQL (Windows) or Linux releases.",
            lifecycle: "Uses conditional HTTP headers with disk caching, skips background polls on battery or off-grid power, and never installs drivers automatically.",
            surface_hint: "View advisories in Control -> Firmware & Driver Advisors or across peers in Fleet.",
        },
        "lvfs_updates" => ModuleOverview {
            summary: "Lightweight read-only Linux Vendor Firmware Service advisor querying `fwupdmgr` for pending UEFI/BIOS, storage, and dock firmware.",
            lifecycle: "Refreshes LVFS metadata at most once per 24 hours with a 12-hour to 7-day check cadence and never applies firmware automatically.",
            surface_hint: "View advisories in Control -> Firmware & Driver Advisors or across peers in Fleet.",
        },
        "bazzite_updates" => ModuleOverview {
            summary: "Lightweight read-only advisor checking `rpm-ostree` immutable Linux OS images and handheld/vendor frameworks (`hhd`, `asusctl`, `supergfxctl`).",
            lifecycle: "Caches GitHub/GitLab ETags on disk with zero idle HTTP client memory and skips background checks while on battery or off-grid power.",
            surface_hint: "View advisories in Control -> Firmware & Driver Advisors or across peers in Fleet.",
        },
        "macos_updates" => ModuleOverview {
            summary: "Zero-network macOS `SoftwareUpdate.plist` monitor with optional active scan and read-only Homebrew outdated index check.",
            lifecycle: "Reads cached system update state in milliseconds without invoking background network scans unless explicitly triggered or opted in.",
            surface_hint: "View advisories in Control -> Firmware & Driver Advisors or across peers in Fleet.",
        },
        "lora_mesh" => ModuleOverview {
            summary: "Bridges Meshtastic-compatible RF mesh radios over USB serial, TCP, or BLE for low-power telemetry beacons, emergency relays, and micro-RPCs (unrelated to AI LoRA model adapters).",
            lifecycle: if exclusive_hw { lifecycle_excl } else { lifecycle_std },
            surface_hint: "Keeps RF transmit gated until antenna confirmation is explicitly set in node configuration.",
        },
        "mesh_clipboard" => ModuleOverview {
            summary: "Cross-OS clipboard ring buffer and intent drop shared across fleet devices with automatic secret filtering.",
            lifecycle: lifecycle_std,
            surface_hint: "Open Fleet Hub -> Ecosystem Suite -> Clipboard to push snippets or trigger smart intent chips.",
        },
        "fleet_scenes" => ModuleOverview {
            summary: "One-tap multi-node rituals (Couch Co-Op, AI Forge, Eco Night, Off-Grid Survival) resolved dynamically by module capability.",
            lifecycle: lifecycle_std,
            surface_hint: "Open Fleet Hub -> Ecosystem Suite -> Scenes & Voice (supports dry-run previews).",
        },
        "ambient_aura" => ModuleOverview {
            summary: "Quiet-hours-aware ambient room lighting and peripheral status feedback bridged across connected devices.",
            lifecycle: lifecycle_std,
            surface_hint: "Broadcast calm color presets from Fleet Hub -> Ecosystem Suite -> Scenes & Voice.",
        },
        "power_orchestrator" => ModuleOverview {
            summary: "Wake-on-Intent brokering, idle-waste detection, and 15A circuit / backup battery governance.",
            lifecycle: lifecycle_std,
            surface_hint: "Inspect live wattage headroom and wake sleeping peers in Fleet Hub -> Ecosystem Suite -> Power & Wake.",
        },
        "ai_router" => ModuleOverview {
            summary: "Unified OpenAI-compatible router across eco and heavy LLM tiers plus durable ComfyUI render spooling.",
            lifecycle: lifecycle_std,
            surface_hint: "Exposes /hrpc/v1/ai/models and /hrpc/v1/ai/chat/completions; manage queued prompts in Fleet Hub.",
        },
        "play_continuum" => ModuleOverview {
            summary: "One-tap cross-device game handoff, save checkpointing, and display-matched Moonlight stream brokering.",
            lifecycle: lifecycle_std,
            surface_hint: "Resolve local vs streamed launch plans in Fleet Hub -> Ecosystem Suite -> Play & Captures.",
        },
        "capture_studio" => ModuleOverview {
            summary: "Bounded screenshot, clip, and creative vault with starring, tagging, safe ID streaming, and ComfyUI remix handoff.",
            lifecycle: lifecycle_std,
            surface_hint: "Browse indexed captures and trigger remixes in Fleet Hub -> Ecosystem Suite -> Play & Captures.",
        },
        "fleet_historian" => ModuleOverview {
            summary: "Rolling JSONL power ledger, kWh cost tracker, thermal drift baseline, and daily AI Fleet Briefs.",
            lifecycle: lifecycle_std,
            surface_hint: "View 24h/7d energy cost and generate briefs in Fleet Hub -> Ecosystem Suite -> Historian & Doctor.",
        },
        "fleet_doctor" => ModuleOverview {
            summary: "Self-healing drift detector for duplicate peers, missing HTTPS Serve, version skew, and degraded modules.",
            lifecycle: lifecycle_std,
            surface_hint: "Run diagnostics and 1-click safe fixes in Fleet Hub -> Ecosystem Suite -> Historian & Doctor.",
        },
        "voice_desk" => ModuleOverview {
            summary: "100% local push-to-talk intent router translating natural commands into fleet scenes, power checks, wakes, and renders.",
            lifecycle: lifecycle_std,
            surface_hint: "Run text or browser mic commands in Fleet Hub -> Ecosystem Suite -> Scenes & Voice.",
        },
        "wire" => ModuleOverview {
            summary: "Meshtastic-inspired <=195B binary packet event bus spanning every HRPC node with hop-limit flooding, deduplication, autonomous thermal/power/update/peer watchdog alerts, and opt-in RF-interlocked emergency phone relay.",
            lifecycle: lifecycle_std,
            surface_hint: "Drives the live Home pane ticker, operator broadcast composer, and Fleet Wire card on the web dashboard.",
        },
        "wake_broker" => ModuleOverview {
            summary: "Always-on Layer-2 Wake-on-LAN broker and LAN ARP scanner hosted on the low-power Raspberry Pi so sleeping desktops can be woken remotely over Tailscale or Wi-Fi.",
            lifecycle: lifecycle_std,
            surface_hint: "Invoke `wake_broker.wake`, `wake_broker.register`, or `wake_broker.scan_arp` from any peer.",
        },
        "net_sentinel" => ModuleOverview {
            summary: "24/7 WAN liveness watchdog tracking upstream TCP reachability, rolling RTT latency history, outage transitions, and active Wi-Fi/LAN uplink route metric.",
            lifecycle: lifecycle_std,
            surface_hint: "Query `net_sentinel.status`, `net_sentinel.probe`, or `net_sentinel.history` remotely.",
        },
        "ble_beacon" => ModuleOverview {
            summary: "Bluetooth LE radar and presence watchlist scanning nearby power stations, LoRa radios, and field beacons without keeping desktop radios awake.",
            lifecycle: lifecycle_excl,
            surface_hint: "Invoke `ble_beacon.scan` or `ble_beacon.presence` from any fleet peer.",
        },
        "gpio_bridge" => ModuleOverview {
            summary: "Linux SBC hardware bus bridge providing I2C/SPI/GPIO inventory, I2C address scanning, onboard LED signaling, and undervoltage diagnostics.",
            lifecycle: lifecycle_excl,
            surface_hint: "Query `gpio_bridge.status`, `gpio_bridge.i2c_scan`, or `gpio_bridge.led_signal`.",
        },
        "fleet_beacon" => ModuleOverview {
            summary: "Persistent 24/7 mesh dead-drop hosting a universal fleet clipboard (64 KB), bounded alert feed, and save-sync quorum witness ledger for sleeping PCs.",
            lifecycle: lifecycle_std,
            surface_hint: "Call `fleet_beacon.clipboard_set/get`, `fleet_beacon.notify`, or `fleet_beacon.quorum_heartbeat`.",
        },
        "macos_ai" => ModuleOverview {
            summary: "Native Apple Silicon inference bridge coordinating local MLX 4-bit LLMs (with KV-cache budget-forced thinking) and built-in Apple Foundation Models for zero-RAM micro-tasks.",
            lifecycle: "Reads cached model inventories from the loopback MLX server `/health` endpoint instead of scanning external volumes inside headless launchd, dynamically advertising `openai_compat` when healthy.",
            surface_hint: "Provides compact Fleet Knowledge Base briefs (`macos_ai.summarize_kb`) and eco fallback LLM routing to peers across the tailnet.",
        },
        "mac_gaming" => ModuleOverview {
            summary: "Bridges the HRPC game library with Apple Silicon gaming runtimes (CrossOver, Sikarugir, D3DMetal/DXMT, ARM64 emulators, Moonlight streaming), save-path translation, and unified-memory session handoff.",
            lifecycle: "Probes installed runtimes via unprivileged path checks only—zero TCC prompts or external-volume scans inside headless launchd.",
            surface_hint: "Invoke `mac_gaming.status`, `mac_gaming.assess_catalog`, `mac_gaming.map_save_path`, or `mac_gaming.prepare_session` from any peer.",
        },
        "workloads" => ModuleOverview {
            summary: "Supervises arbitrary local background services with health URL checks and dynamic capability advertisement (such as MLX, Ollama, or custom APIs) across the HRPC mesh.",
            lifecycle: "Detached process supervision keeps long-running services alive across HRPC slot updates and restarts.",
            surface_hint: "Advertised capabilities automatically appear in Fleet peer routing and the RPC inspector.",
        },
        _ => ModuleOverview {
            summary: match category {
                "" => "Registered HRPC plugin module exposing dynamic RPC methods and capabilities to this node and authorized mesh peers.",
                _ => "Registered HRPC plugin module exposing category-specific RPC methods and capabilities to this node and authorized mesh peers.",
            },
            lifecycle: if exclusive_hw { lifecycle_excl } else { lifecycle_std },
            surface_hint: "Use the Advanced RPC Inspector below to query `<module>.status` or invoke custom methods on this module.",
        },
    }
}

fn state_visuals(state: ModuleState) -> (&'static str, &'static str, Color) {
    match state {
        ModuleState::Active => ("Active", "ACTIVE", Color::hex(0x34D399)),
        ModuleState::Standby => ("Standby", "STANDBY", Color::hex(0x38BDF8)),
        ModuleState::Stopped => ("Off", "STOPPED", Color::gray(0.55)),
        ModuleState::Degraded => ("Error", "DEGRADED", Color::hex(0xFB7185)),
    }
}

fn truncate_to_width(text: &str, max_chars: usize) -> String {
    if max_chars <= 1 {
        return "…".to_string();
    }
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max_chars - 1).collect();
        s.push('…');
        s
    }
}

impl ModulesPanel {
    fn render_module_row(
        &mut self,
        ui: &mut Ui,
        idx: usize,
        entry: &ModuleListEntry,
        selected: bool,
        row_h: f32,
    ) {
        let m = &entry.status;
        let row_w = ui.available_width().max(160.0);
        let r = ui.allocate(vec2(row_w, row_h));
        let resp = ui.interact(Id::new(("mod_row", entry.key.as_str())), r, Sense::Click);

        let dark = ui.ctx.theme.dark;
        let accent = ui.ctx.theme.accent;
        let (short_lbl, _, dot_col) = state_visuals(m.state);

        let idx_style = TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Medium);
        let ext_style = TextStyle::new((ui.ctx.theme.caption_size - 0.5).max(9.5)).weight(Weight::Semibold);
        let name_style = TextStyle::new(ui.ctx.theme.body_size).weight(if selected {
            Weight::Semibold
        } else {
            Weight::Regular
        });
        let status_style = TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold);

        let idx_str = format!("{:02}", idx + 1);
        let idx_layout = ui.layout_text(&idx_str, &idx_style);
        let status_layout = ui.layout_text(short_lbl, &status_style);
        let ext_layout = entry
            .external_host
            .as_ref()
            .map(|_| ui.layout_text("Ext.", &ext_style));

        let pad_x = 12.0;
        let dot_sz = 8.0;
        let status_group_w = dot_sz + 6.0 + status_layout.size.x;
        let ext_pill_pad_x = 5.0;
        let ext_group_w = ext_layout
            .as_ref()
            .map(|l| l.size.x + ext_pill_pad_x * 2.0 + 7.0)
            .unwrap_or(0.0);
        let left_group_w = idx_layout.size.x + 10.0 + ext_group_w;
        let name_max_w = (r.width() - pad_x * 2.0 - left_group_w - status_group_w - 10.0).max(40.0);
        let approx_char_w = (ui.ctx.theme.body_size * 0.54).max(5.5);
        let max_chars = (name_max_w / approx_char_w).floor() as usize;
        let raw_name = match entry.external_host {
            Some(ref host) => format!("{} · {host}", m.name),
            None => m.name.clone(),
        };
        let display_name = truncate_to_width(&raw_name, max_chars.max(6));
        let name_layout = ui.layout_text(&display_name, &name_style);

        let text_primary = if dark {
            Color::WHITE.alpha(if m.enabled || selected { 0.94 } else { 0.62 })
        } else {
            Color::gray(0.10).alpha(if m.enabled || selected { 0.96 } else { 0.62 })
        };
        let text_muted = if dark {
            Color::WHITE.alpha(0.48)
        } else {
            Color::gray(0.35).alpha(0.75)
        };
        let corner = Corner::Radius(10.0);
        let hl_color = if entry.external_host.is_some() {
            EXT_COLOR
        } else {
            accent
        };

        {
            let mut p = ui.painter();
            if selected {
                p.fill(r, corner, hl_color.alpha(if dark { 0.20 } else { 0.14 }));
                p.stroke(r, corner, 1.0, hl_color.alpha(0.55));
                let bar = Rect {
                    min: vec2(r.min.x + 3.0, r.min.y + 8.0),
                    max: vec2(r.min.x + 6.0, r.max.y - 8.0),
                };
                p.fill(bar, Corner::Capsule, hl_color);
            } else if resp.hovered {
                p.fill(
                    r,
                    corner,
                    if dark {
                        Color::WHITE.alpha(0.08)
                    } else {
                        Color::gray(0.2).alpha(0.07)
                    },
                );
            } else {
                p.fill(
                    r,
                    corner,
                    if dark {
                        Color::WHITE.alpha(0.025)
                    } else {
                        Color::gray(0.2).alpha(0.03)
                    },
                );
            }

            let cy = r.center().y;
            let idx_pos = vec2(r.min.x + pad_x, cy - idx_layout.size.y * 0.5);
            p.text(idx_pos, &idx_layout, text_muted);

            if let Some(ref ext_l) = ext_layout {
                let pill_w = ext_l.size.x + ext_pill_pad_x * 2.0;
                let pill_h = ext_l.size.y + 4.0;
                let pill_x = r.min.x + pad_x + idx_layout.size.x + 10.0;
                let pill_rect = Rect {
                    min: vec2(pill_x, cy - pill_h * 0.5),
                    max: vec2(pill_x + pill_w, cy + pill_h * 0.5),
                };
                p.fill(pill_rect, Corner::Capsule, EXT_COLOR.alpha(0.20));
                p.stroke(pill_rect, Corner::Capsule, 1.0, EXT_COLOR.alpha(0.60));
                p.text(
                    vec2(pill_x + ext_pill_pad_x, cy - ext_l.size.y * 0.5),
                    ext_l,
                    EXT_COLOR,
                );
            }

            let name_pos = vec2(r.min.x + pad_x + left_group_w, cy - name_layout.size.y * 0.5);
            p.text(name_pos, &name_layout, text_primary);

            let status_x = r.max.x - pad_x - status_layout.size.x;
            let dot_rect = Rect {
                min: vec2(status_x - 6.0 - dot_sz, cy - dot_sz * 0.5),
                max: vec2(status_x - 6.0, cy + dot_sz * 0.5),
            };
            p.fill(dot_rect, Corner::Capsule, dot_col);
            p.text(
                vec2(status_x, cy - status_layout.size.y * 0.5),
                &status_layout,
                dot_col.alpha(if m.state == ModuleState::Stopped { 0.80 } else { 0.96 }),
            );
        }

        if resp.clicked() {
            self.selected_key = Some(entry.key.clone());
        }
    }

    fn render_list_contents(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        entries: &[ModuleListEntry],
        selected_key: Option<&str>,
        list_h: f32,
        scroll_id: &'static str,
    ) {
        let local_total = entries
            .iter()
            .filter(|e| e.external_host.is_none())
            .count();
        let local_active = entries
            .iter()
            .filter(|e| e.external_host.is_none() && e.status.state == ModuleState::Active)
            .count();
        let ext_total = entries.len().saturating_sub(local_total);

        ui.horizontal_wrap(|ui| {
            ui.heading("Installed Modules");
            ui.space(6.0);
            badge_pill(
                ui,
                &format!("{local_active}/{local_total} Active"),
                if local_active > 0 {
                    Color::hex(0x34D399)
                } else {
                    Color::gray(0.55)
                },
            );
            if ext_total > 0 {
                ui.space(4.0);
                badge_pill(ui, &format!("{ext_total} Ext."), EXT_COLOR);
            }
            ui.space(4.0);
            if ui.button("Refresh").clicked() {
                ctx.client.refresh_now();
            }
        });
        ui.separator();

        if entries.is_empty() {
            ui.secondary("No modules reported yet.");
            return;
        }

        let row_h = if ctx.display.is_touch() { 46.0 } else { 38.0 };
        let mut saw_ext_divider = false;
        ScrollArea::new()
            .id(scroll_id)
            .height(list_h)
            .fade(8.0, 12.0)
            .show(ui, |ui| {
                for (idx, entry) in entries.iter().enumerate() {
                    if !saw_ext_divider && entry.external_host.is_some() && local_total > 0 {
                        saw_ext_divider = true;
                        ui.space(4.0);
                        ui.separator();
                        ui.caption("Network Peers (Ext.)");
                    }
                    let is_sel = selected_key == Some(entry.key.as_str());
                    self.render_module_row(ui, idx, entry, is_sel, row_h);
                }
            });
    }

    fn render_detail_contents(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        selected: Option<&ModuleListEntry>,
    ) {
        let Some(entry) = selected else {
            ui.heading("Module Details");
            ui.secondary("Select an installed module from the list to inspect its status, description, capabilities, and controls.");
            return;
        };

        let m = &entry.status;
        let (_, badge_lbl, badge_col) = state_visuals(m.state);
        let overview = verbose_module_overview(&m.id, &m.category, m.exclusive_hardware);

        ui.horizontal_wrap(|ui| {
            ui.heading(&m.name);
            if let Some(ref host) = entry.external_host {
                ui.space(6.0);
                badge_pill(ui, &format!("Ext. · {host}"), EXT_COLOR);
            }
            ui.space(6.0);
            badge_pill(ui, badge_lbl, badge_col);
            if m.exclusive_hardware {
                ui.space(4.0);
                badge_pill(ui, "EXCL HW", Color::hex(0xFBBF24));
            }
        });
        if let Some(ref host) = entry.external_host {
            let os = entry.external_os.as_deref().unwrap_or("unknown");
            ui.caption(&format!(
                "Host: {host} ({os})  •  ID: {}  •  v{}  •  Category: {}",
                m.id, m.version, m.category
            ));
        } else {
            ui.caption(&format!(
                "ID: {}  •  v{}  •  Category: {}",
                m.id, m.version, m.category
            ));
        }

        if let Some(ref err) = m.last_error {
            ui.space(4.0);
            ui.styled_text(
                &format!("Last Error: {err}"),
                TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold),
                Color::hex(0xFB7185),
            );
        }

        ui.separator();

        // Module toggle & lifecycle actions
        let mut en = m.enabled;
        let toggle_lbl = if m.enabled {
            "Module Enabled (Active)"
        } else {
            "Module Disabled"
        };
        if ui.toggle(&mut en, toggle_lbl).changed() {
            ctx.client
                .toggle_module_on(entry.external_host.clone(), &m.id, en);
        }
        ui.horizontal_wrap(|ui| {
            if ui.button("Restart Module").clicked() {
                ctx.client
                    .restart_module_on(entry.external_host.clone(), &m.id);
            }
            if ui.button("Live Status RPC").clicked() {
                let method = format!("{}.status", m.id);
                self.inspector_method = method.clone();
                self.inspector_params = "{}".to_string();
                self.show_rpc_inspector = true;
                ctx.client.custom_rpc_on(
                    entry.external_host.clone(),
                    method,
                    Value::Object(Default::default()),
                );
            }
            if let Some(ref host) = entry.external_host
                && ui.button(&format!("Switch Target to {host}")).clicked()
            {
                ctx.client.set_target(host.clone());
            }
        });

        ui.separator();

        // Verbose description & operational context
        ui.subheading("Overview");
        if !m.description.is_empty() {
            ui.label(&m.description);
        }
        ui.secondary(overview.summary);

        ui.space(4.0);
        ui.subheading("Lifecycle & Hot-Swap Behavior");
        ui.secondary(overview.lifecycle);

        ui.space(4.0);
        ui.caption(overview.surface_hint);

        ui.separator();

        // Advertised capabilities
        ui.subheading("Capabilities");
        if m.capabilities.is_empty() {
            ui.caption("No dynamic capabilities advertised.");
        } else {
            ui.horizontal_wrap(|ui| {
                for cap in &m.capabilities {
                    badge_pill(ui, cap, ui.ctx.theme.accent);
                }
            });
        }

        ui.separator();

        // Collapsible advanced RPC inspector
        let insp_lbl = if self.show_rpc_inspector {
            "Hide RPC Inspector ▾"
        } else {
            "Advanced RPC Inspector ▸"
        };
        if ui.button(insp_lbl).clicked() {
            if self.inspector_method.trim().is_empty() {
                self.inspector_method = format!("{}.status", m.id);
            }
            if self.inspector_params.is_empty() {
                self.inspector_params = "{}".to_string();
            }
            self.show_rpc_inspector = !self.show_rpc_inspector;
        }

        if self.show_rpc_inspector {
            if self.inspector_params.is_empty() {
                self.inspector_params = "{}".to_string();
            }
            let target_lbl = entry
                .external_host
                .as_deref()
                .unwrap_or("the active target");
            ui.caption(&format!(
                "Invoke any RPC method on {target_lbl} (e.g. energy.status, lora_mesh.status, library.status)."
            ));
            let field_w = ctx.display.input_width(ui.available_width(), 0.42).max(120.0);
            ui.horizontal_wrap(|ui| {
                ui.add(
                    TextEdit::new(&mut self.inspector_method)
                        .hint("module.method")
                        .width(field_w),
                );
                ui.add(
                    TextEdit::new(&mut self.inspector_params)
                        .hint("{}")
                        .width(field_w),
                );
                if ui.prominent_button("Invoke").clicked()
                    && !self.inspector_method.trim().is_empty()
                {
                    let parsed = serde_json::from_str::<Value>(self.inspector_params.trim())
                        .unwrap_or_else(|_| Value::Object(Default::default()));
                    ctx.client.custom_rpc_on(
                        entry.external_host.clone(),
                        self.inspector_method.trim(),
                        parsed,
                    );
                }
            });
            if let Some((ref method, ref output)) = ctx.snap.custom_rpc_result {
                ui.caption(&format!("Response for {method}:"));
                ui.label(output);
            }
        }
    }
}

impl GlassPanel for ModulesPanel {
    fn id(&self) -> &'static str {
        "modules"
    }

    fn title(&self) -> &'static str {
        "Modules"
    }

    fn icon(&self) -> Icon {
        Icon::Layers
    }

    fn is_available(&self, _snap: &UiSnapshot) -> bool {
        true
    }

    fn scope(&self) -> PanelScope {
        PanelScope::FleetOverview
    }

    fn manages_own_scroll(&self) -> bool {
        true
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let entries = collect_module_entries(ctx.snap);
        self.selected_key = resolve_selected_key(&entries, self.selected_key.as_deref());
        let selected_key = self.selected_key.clone();
        let selected = selected_key
            .as_deref()
            .and_then(|k| entries.iter().find(|e| e.key == k));

        let avail_w = ui.available_width();
        let bottom_inset = if ctx.display.is_touch() { 104.0 } else { 86.0 };

        let open_modules_url = if let Some(serve_base) = ctx
            .snap
            .resolve_serve_url(None, hrpc_proto::DEFAULT_EDGE_PORT)
        {
            format!("{}/modules", serve_base.trim_end_matches('/'))
        } else {
            ctx.snap
                .resolve_fleet_host(None)
                .map(|(h, port)| format!("http://{h}:{port}/modules"))
                .unwrap_or_else(|| {
                    format!("http://127.0.0.1:{}/modules", hrpc_proto::DEFAULT_EDGE_PORT)
                })
        };

        if avail_w >= 640.0 && ctx.form.kind != FormFactor::Handheld {
            let pane_h = (ui.available_height() - bottom_inset - 40.0).max(260.0);
            let gap = 12.0;
            let left_w = ((avail_w - gap) * 0.5).floor();
            let right_w = (avail_w - gap - left_w).max(240.0);
            let list_h = (pane_h - 86.0).max(160.0);
            let detail_h = (pane_h - 32.0).max(180.0);

            ui.horizontal(|ui| {
                if ui.button("Open Module Store (/modules) ↗").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(&open_modules_url);
                }
                ui.space(8.0);
                ui.caption("Install, remove, or browse the GitHub catalog with hero art & deep-dive docs.");
            });
            ui.space(8.0);
            ui.horizontal(|ui| {
                ui.vertical(left_w, |ui| {
                    ui.card(|ui| {
                        self.render_list_contents(
                            ui,
                            ctx,
                            &entries,
                            selected_key.as_deref(),
                            list_h,
                            "modules_list",
                        );
                    });
                });
                ui.space(gap);
                ui.vertical(right_w, |ui| {
                    ui.card(|ui| {
                        ScrollArea::new()
                            .id("modules_detail")
                            .height(detail_h)
                            .fade(8.0, 12.0)
                            .show(ui, |ui| {
                                self.render_detail_contents(ui, ctx, selected);
                            });
                    });
                });
            });
        } else {
            ScrollArea::new()
                .id("modules_handheld")
                .insets(12.0, bottom_inset)
                .fade(12.0, 20.0)
                .show(ui, |ui| {
                    if ui.button("Open Module Store (/modules) ↗").clicked() {
                        let _ = hrpc_hal::open_url_in_browser(&open_modules_url);
                    }
                    ui.space(8.0);
                    ui.card(|ui| {
                        self.render_list_contents(
                            ui,
                            ctx,
                            &entries,
                            selected_key.as_deref(),
                            220.0,
                            "modules_list_compact",
                        );
                    });
                    ui.space(10.0);
                    ui.card(|ui| {
                        self.render_detail_contents(ui, ctx, selected);
                    });
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_proto::{NodeManifest, SlotId, SlotRole};

    fn mod_item(id: &str) -> ModuleStatus {
        ModuleStatus {
            id: id.into(),
            name: id.into(),
            category: "Test".into(),
            version: "0.1.0".into(),
            description: String::new(),
            enabled: true,
            state: ModuleState::Active,
            exclusive_hardware: false,
            capabilities: Vec::new(),
            last_error: None,
        }
    }

    fn entry_item(key: &str, id: &str, host: Option<&str>) -> ModuleListEntry {
        ModuleListEntry {
            key: key.into(),
            external_host: host.map(|s| s.into()),
            external_os: host.map(|_| "linux".into()),
            status: mod_item(id),
        }
    }

    fn fake_peer(name: &str, node_id: &str, online: bool, mods: Vec<ModuleStatus>) -> PeerInfo {
        PeerInfo {
            name: name.into(),
            address: "100.64.0.99".into(),
            os: "linux".into(),
            online,
            source: "tailscale".into(),
            aliases: Vec::new(),
            node_id: Some(node_id.into()),
            port: 7472,
            rtt_ms: Some(4),
            capabilities: Vec::new(),
            modules: mods,
            update: None,
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: Default::default(),
            tags: Vec::new(),
            hub_priority: None,
        }
    }

    #[test]
    fn selection_preserves_valid_key_and_falls_back_to_first() {
        assert_eq!(resolve_selected_key(&[], Some("local::power")), None);

        let entries = vec![
            entry_item("local::telemetry", "telemetry", None),
            entry_item("local::power", "power", None),
            entry_item("ext::rog-flow::lmrunner", "lmrunner", Some("rog-flow")),
        ];
        assert_eq!(
            resolve_selected_key(&entries, None).as_deref(),
            Some("local::telemetry")
        );
        assert_eq!(
            resolve_selected_key(&entries, Some("ext::rog-flow::lmrunner")).as_deref(),
            Some("ext::rog-flow::lmrunner")
        );
        assert_eq!(
            resolve_selected_key(&entries, Some("missing")).as_deref(),
            Some("local::telemetry")
        );
    }

    #[test]
    fn collect_entries_enumerates_local_then_external_peers_without_self_duplicate() {
        let snap = UiSnapshot {
            online: true,
            target: "local".into(),
            manifest: Some(NodeManifest {
                protocol_version: 1,
                node_id: "self-id".into(),
                hostname: "self-host".into(),
                os: "windows".into(),
                arch: "x86_64".into(),
                slot: SlotId::A,
                role: SlotRole::Active,
                daemon_version: "0.1.0".into(),
                pid: 1,
                rss_bytes: 1024,
                uptime_secs: 1,
                tags: Vec::new(),
                hardware: Default::default(),
                modules: Vec::new(),
                update: None,
                fleet_address: None,
                fleet_dns_name: None,
                serve_routes: Default::default(),
                workload_quiesced: false,
                workload_reason: None,
                hub_priority: None,
            }),
            modules: vec![mod_item("telemetry"), mod_item("power")],
            peers: vec![
                fake_peer("self-echo", "self-id", true, vec![mod_item("telemetry")]),
                fake_peer("zeta-peer", "zeta-id", true, vec![mod_item("lmrunner")]),
                fake_peer("offline-peer", "off-id", false, vec![mod_item("ai")]),
                fake_peer("alpha-peer", "alpha-id", true, vec![mod_item("energy")]),
            ],
            ..Default::default()
        };

        let entries = collect_module_entries(&snap);
        let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "local::telemetry",
                "local::power",
                "ext::alpha-peer::energy",
                "ext::zeta-peer::lmrunner",
            ]
        );
        assert!(entries[0].external_host.is_none());
        assert_eq!(entries[2].external_host.as_deref(), Some("alpha-peer"));
        assert_eq!(entries[3].external_host.as_deref(), Some("zeta-peer"));
    }

    #[test]
    fn verbose_overview_covers_core_modules_and_unknown_fallback() {
        for id in [
            "telemetry",
            "tuning",
            "power",
            "compute",
            "surfaces",
            "peripherals",
            "ds_bt_mic",
            "av",
            "ai",
            "lmrunner",
            "ops",
            "assets",
            "library",
            "energy",
            "lora_mesh",
            "workloads",
        ] {
            let ov = verbose_module_overview(id, "Category", false);
            assert!(!ov.summary.is_empty(), "empty summary for {id}");
            assert!(!ov.lifecycle.is_empty(), "empty lifecycle for {id}");
            assert!(!ov.surface_hint.is_empty(), "empty hint for {id}");
        }

        let excl = verbose_module_overview("custom_hw", "Hardware", true);
        assert!(excl.lifecycle.contains("Exclusive hardware"));
        let generic = verbose_module_overview("custom_mod", "Custom", false);
        assert!(generic.lifecycle.contains("Hot-pluggable"));
    }
}
