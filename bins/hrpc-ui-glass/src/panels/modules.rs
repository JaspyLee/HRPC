use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use crate::config::FormFactor;
use hrpc_proto::{ModuleState, ModuleStatus};
use rust_glass::prelude::*;
use serde_json::Value;

#[derive(Default)]
pub struct ModulesPanel {
    selected_id: Option<String>,
    show_rpc_inspector: bool,
    inspector_method: String,
    inspector_params: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ModuleOverview {
    summary: &'static str,
    lifecycle: &'static str,
    surface_hint: &'static str,
}

fn resolve_selected_module_id(mods: &[ModuleStatus], current: Option<&str>) -> Option<String> {
    if let Some(cur) = current
        && mods.iter().any(|m| m.id == cur)
    {
        return Some(cur.to_string());
    }
    mods.first().map(|m| m.id.clone())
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
        "surfaces" => ModuleOverview {
            summary: "Drives device lighting and visual surfaces—such as pixel matrices, addressable RGB controllers, keyboard backlights, thumbstick rings, and rear chassis zones—including calibrated previews, color balance, and overlay hooks.",
            lifecycle: lifecycle_excl,
            surface_hint: "Exposes the Surfaces tab whenever a compatible lighting or matrix device is present and enabled.",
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
            surface_hint: "Provides the AI tab and deep links into the unified Model Studio web interface.",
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
            summary: "Monitors off-grid power stations (e.g. Bluetti Elite 300 over Modbus TCP/BLE), coordinates fleet power tiers with hysteresis and dwell timers, and tracks backup WAN/fiber rail health.",
            lifecycle: "Defaults to read-only monitoring (`allow_output_switching = false`) with anti-brick interlocks protecting active network and self-powered rails.",
            surface_hint: "Broadcasts fleet energy tiers consumed by heavy GPU, portable, and hub nodes.",
        },
        "lora_mesh" => ModuleOverview {
            summary: "Bridges modular LoRa mesh radios (e.g. B&Q Station G3 via Meshtastic serial/TCP/BLE) for ultra-low-power telemetry beacons, emergency micro-RPCs, and OLED status mirroring.",
            lifecycle: if exclusive_hw { lifecycle_excl } else { lifecycle_std },
            surface_hint: "Keeps transmit gated until antenna confirmation is explicitly set in node configuration.",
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
        m: &ModuleStatus,
        selected: bool,
        row_h: f32,
    ) {
        let row_w = ui.available_width().max(160.0);
        let r = ui.allocate(vec2(row_w, row_h));
        let resp = ui.interact(Id::new(("mod_row", m.id.as_str())), r, Sense::Click);

        let dark = ui.ctx.theme.dark;
        let accent = ui.ctx.theme.accent;
        let (short_lbl, _, dot_col) = state_visuals(m.state);

        let idx_style = TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Medium);
        let name_style = TextStyle::new(ui.ctx.theme.body_size).weight(if selected {
            Weight::Semibold
        } else {
            Weight::Regular
        });
        let status_style = TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold);

        let idx_str = format!("{:02}", idx + 1);
        let idx_layout = ui.layout_text(&idx_str, &idx_style);
        let status_layout = ui.layout_text(short_lbl, &status_style);

        let pad_x = 12.0;
        let dot_sz = 8.0;
        let status_group_w = dot_sz + 6.0 + status_layout.size.x;
        let left_group_w = idx_layout.size.x + 10.0;
        let name_max_w = (r.width() - pad_x * 2.0 - left_group_w - status_group_w - 10.0).max(40.0);
        let approx_char_w = (ui.ctx.theme.body_size * 0.54).max(5.5);
        let max_chars = (name_max_w / approx_char_w).floor() as usize;
        let display_name = truncate_to_width(&m.name, max_chars.max(6));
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

        {
            let mut p = ui.painter();
            if selected {
                p.fill(r, corner, accent.alpha(if dark { 0.20 } else { 0.14 }));
                p.stroke(r, corner, 1.0, accent.alpha(0.55));
                let bar = Rect {
                    min: vec2(r.min.x + 3.0, r.min.y + 8.0),
                    max: vec2(r.min.x + 6.0, r.max.y - 8.0),
                };
                p.fill(bar, Corner::Capsule, accent);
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
            self.selected_id = Some(m.id.clone());
        }
    }

    fn render_list_contents(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        mods: &[ModuleStatus],
        selected_id: Option<&str>,
        list_h: f32,
        scroll_id: &'static str,
    ) {
        let active_count = mods
            .iter()
            .filter(|m| m.state == ModuleState::Active)
            .count();

        ui.horizontal_wrap(|ui| {
            ui.heading("Installed Modules");
            ui.space(6.0);
            badge_pill(
                ui,
                &format!("{active_count}/{} Active", mods.len()),
                if active_count > 0 {
                    Color::hex(0x34D399)
                } else {
                    Color::gray(0.55)
                },
            );
            ui.space(4.0);
            if ui.button("Refresh").clicked() {
                ctx.client.refresh_now();
            }
        });
        ui.separator();

        if mods.is_empty() {
            ui.secondary("No modules reported yet.");
            return;
        }

        let row_h = if ctx.display.is_touch() { 46.0 } else { 38.0 };
        ScrollArea::new()
            .id(scroll_id)
            .height(list_h)
            .fade(8.0, 12.0)
            .show(ui, |ui| {
                for (idx, m) in mods.iter().enumerate() {
                    let is_sel = selected_id == Some(m.id.as_str());
                    self.render_module_row(ui, idx, m, is_sel, row_h);
                }
            });
    }

    fn render_detail_contents(
        &mut self,
        ui: &mut Ui,
        ctx: &mut PanelContext<'_>,
        selected: Option<&ModuleStatus>,
    ) {
        let Some(m) = selected else {
            ui.heading("Module Details");
            ui.secondary("Select an installed module from the list to inspect its status, description, capabilities, and controls.");
            return;
        };

        let (_, badge_lbl, badge_col) = state_visuals(m.state);
        let overview = verbose_module_overview(&m.id, &m.category, m.exclusive_hardware);

        ui.horizontal_wrap(|ui| {
            ui.heading(&m.name);
            ui.space(6.0);
            badge_pill(ui, badge_lbl, badge_col);
            if m.exclusive_hardware {
                ui.space(4.0);
                badge_pill(ui, "EXCL HW", Color::hex(0xFBBF24));
            }
        });
        ui.caption(&format!(
            "ID: {}  •  v{}  •  Category: {}",
            m.id, m.version, m.category
        ));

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
            ctx.client.toggle_module(&m.id, en);
        }
        ui.horizontal_wrap(|ui| {
            if ui.button("Restart Module").clicked() {
                ctx.client.restart_module(&m.id);
            }
            if ui.button("Live Status RPC").clicked() {
                let method = format!("{}.status", m.id);
                self.inspector_method = method.clone();
                self.inspector_params = "{}".to_string();
                self.show_rpc_inspector = true;
                ctx.client
                    .custom_rpc(method, Value::Object(Default::default()));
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
            ui.caption(
                "Invoke any RPC method on the active target (e.g. energy.status, lora_mesh.status, library.status).",
            );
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
                    ctx.client
                        .custom_rpc(self.inspector_method.trim(), parsed);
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

    fn manages_own_scroll(&self) -> bool {
        true
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let mods = ctx.snap.active_modules().to_vec();
        self.selected_id = resolve_selected_module_id(&mods, self.selected_id.as_deref());
        let selected_id = self.selected_id.clone();
        let selected = selected_id
            .as_deref()
            .and_then(|id| mods.iter().find(|m| m.id == id));

        let avail_w = ui.available_width();
        let bottom_inset = if ctx.display.is_touch() { 104.0 } else { 86.0 };

        if avail_w >= 640.0 && ctx.form.kind != FormFactor::Handheld {
            let pane_h = (ui.available_height() - bottom_inset).max(260.0);
            let gap = 12.0;
            let left_w = ((avail_w - gap) * 0.5).floor();
            let right_w = (avail_w - gap - left_w).max(240.0);
            let list_h = (pane_h - 86.0).max(160.0);
            let detail_h = (pane_h - 32.0).max(180.0);

            ui.space(8.0);
            ui.horizontal(|ui| {
                ui.vertical(left_w, |ui| {
                    ui.card(|ui| {
                        self.render_list_contents(
                            ui,
                            ctx,
                            &mods,
                            selected_id.as_deref(),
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
                    ui.card(|ui| {
                        self.render_list_contents(
                            ui,
                            ctx,
                            &mods,
                            selected_id.as_deref(),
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

    #[test]
    fn selection_preserves_valid_id_and_falls_back_to_first() {
        assert_eq!(resolve_selected_module_id(&[], Some("power")), None);

        let mods = vec![mod_item("telemetry"), mod_item("power"), mod_item("ai")];
        assert_eq!(
            resolve_selected_module_id(&mods, None).as_deref(),
            Some("telemetry")
        );
        assert_eq!(
            resolve_selected_module_id(&mods, Some("power")).as_deref(),
            Some("power")
        );
        assert_eq!(
            resolve_selected_module_id(&mods, Some("missing")).as_deref(),
            Some("telemetry")
        );
    }

    #[test]
    fn verbose_overview_covers_core_modules_and_unknown_fallback() {
        for id in [
            "telemetry",
            "tuning",
            "power",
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
