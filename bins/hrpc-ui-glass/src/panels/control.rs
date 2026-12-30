use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use rust_glass::prelude::*;
use serde_json::json;

const SUPPLY_KEYS: &[&str] = &[
    "AtxPsu80PlusGold",
    "AtxPsu80PlusPlatinum",
    "UsbCPd",
    "BarrelAdapter",
    "Battery",
];
const SUPPLY_LABELS: &[&str] = &[
    "ATX 80+ Gold",
    "ATX 80+ Platinum",
    "USB-C PD",
    "Barrel Adapter",
    "Battery (DC)",
];

const PATH_KEYS: &[&str] = &["DirectOutlet", "SurgeProtector", "LineInteractiveUps"];
const PATH_LABELS: &[&str] = &["Direct Outlet", "Surge Strip", "UPS Backup"];

const PRESET_KEYS: &[&str] = &["Desktop9800x3d", "RogFlowZ13", "RogAllyX", "GenericDesktop"];
const PRESET_LABELS: &[&str] = &[
    "Desktop 9800X3D",
    "ROG Flow Z13",
    "ROG Ally X",
    "Generic Desktop",
];

#[derive(Default)]
pub struct ControlPanel {
    gpu_limit_w: f32,
    co_all: f32,
    synced_limits: bool,
    supply_idx: usize,
    path_idx: usize,
    preset_idx: usize,
    synced_power_cfg: bool,
}

impl GlassPanel for ControlPanel {
    fn id(&self) -> &'static str {
        "control"
    }

    fn title(&self) -> &'static str {
        "Control"
    }

    fn icon(&self) -> Icon {
        Icon::Sliders
    }

    fn is_available(&self, _snap: &UiSnapshot) -> bool {
        true
    }

    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        if !ctx.snap.online {
            ui.card(|ui| {
                ui.heading("Waiting for HRPC Edge");
                ui.secondary(
                    ctx.snap
                        .last_error
                        .as_deref()
                        .unwrap_or("Connecting to local hrpc-edge router..."),
                );
                if ui.prominent_button("Retry Now").clicked() {
                    ctx.client.refresh_now();
                }
            });
            return;
        }

        // Sync initial slider values once from live node state.
        if !self.synced_limits
            && let Some(t) = ctx.snap.rpc("tuning.status")
        {
            self.gpu_limit_w = t
                .pointer("/profile/gpu_power_watts")
                .and_then(|v| v.as_f64())
                .unwrap_or(280.0) as f32;
            self.co_all = t
                .pointer("/profile/co_all_core")
                .and_then(|v| v.as_f64())
                .unwrap_or(-15.0) as f32;
            self.synced_limits = true;
        }

        if !self.synced_power_cfg
            && let Some(p) = ctx.snap.rpc("power.status")
        {
            if let Some(s) = p.pointer("/config/supply").and_then(|v| v.as_str())
                && let Some(idx) = SUPPLY_KEYS.iter().position(|k| *k == s)
            {
                self.supply_idx = idx;
            }
            if let Some(w) = p.pointer("/config/wall_path").and_then(|v| v.as_str())
                && let Some(idx) = PATH_KEYS.iter().position(|k| *k == w)
            {
                self.path_idx = idx;
            }
            if let Some(pr) = p.pointer("/config/preset").and_then(|v| v.as_str())
                && let Some(idx) = PRESET_KEYS.iter().position(|k| *k == pr)
            {
                self.preset_idx = idx;
            }
            self.synced_power_cfg = true;
        }

        // Performance tuning card (only if tuning or profiles capability exists)
        if ctx.snap.has_module("tuning") {
            let tuning = ctx.snap.rpc("tuning.status");
            let active_mode = tuning
                .and_then(|v| v.get("active_mode").and_then(|x| x.as_str()))
                .unwrap_or("—");
            let backend = tuning
                .and_then(|v| v.get("ryzen_backend").and_then(|x| x.as_str()))
                .unwrap_or("OS Power");

            ui.card(|ui| {
                ui.horizontal(|ui| {
                    ui.heading("Performance Profile");
                    ui.space(8.0);
                    badge_pill(ui, &active_mode.to_uppercase(), ui.ctx.theme.accent);
                    ui.space(6.0);
                    ui.caption(backend);
                });

                ui.horizontal(|ui| {
                    for (key, label) in [
                        ("silent", "Silent (Eco)"),
                        ("balanced", "Balanced"),
                        ("turbo", "Turbo"),
                    ] {
                        let is_active = active_mode.eq_ignore_ascii_case(key);
                        let resp = if is_active {
                            ui.prominent_button(label)
                        } else {
                            ui.button(label)
                        };
                        if resp.clicked() {
                            ctx.client.call_rpc(
                                "tuning.set_mode",
                                json!({ "mode": key }),
                                Some(format!("Mode -> {label}")),
                                true,
                            );
                        }
                    }
                    if ctx.snap.has_capability("fan_curves")
                        && ui.button("Restore Fans").clicked()
                    {
                        ctx.client.call_rpc(
                            "tuning.restore_fans",
                            json!({}),
                            Some("Factory fan curves restored".into()),
                            true,
                        );
                    }
                });

                if ctx.snap.has_capability("gpu_power_limit") {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(&format!("GPU Power Limit: {:.0} W", self.gpu_limit_w));
                    });
                    if ui
                        .add(
                            Slider::new(&mut self.gpu_limit_w, 150.0..=340.0)
                                .step(5.0)
                                .width(360.0),
                        )
                        .released
                    {
                        ctx.client.call_rpc(
                            "tuning.set_gpu_limit",
                            json!({ "watts": self.gpu_limit_w.round() as u32 }),
                            Some(format!("GPU Limit -> {:.0}W", self.gpu_limit_w)),
                            true,
                        );
                    }
                }

                if ctx.snap.has_capability("amd_smu") {
                    ui.horizontal(|ui| {
                        ui.label(&format!("All-Core Curve Optimizer: {:.0}", self.co_all));
                    });
                    if ui
                        .add(
                            Slider::new(&mut self.co_all, -50.0..=30.0)
                                .step(1.0)
                                .width(360.0),
                        )
                        .released
                    {
                        ctx.client.call_rpc(
                            "tuning.set_co",
                            json!({ "all_core": self.co_all.round() as i32 }),
                            Some(format!("Curve Optimizer -> {:.0}", self.co_all)),
                            true,
                        );
                    }
                }
            });
        }

        // Telemetry cards (shown generically whenever telemetry.snapshot is available)
        if let Some(tel) = ctx.snap.rpc("telemetry.snapshot") {
            let render_cpu_card = |ui: &mut Ui| {
                ui.card(|ui| {
                    ui.subheading("Processor / APU");
                    let temp = tel
                        .pointer("/cpu/temp_c")
                        .and_then(|v| v.as_f64())
                        .map(|t| format!("{t:.1}°C"))
                        .unwrap_or_else(|| "—".into());
                    ui.heading(&temp);
                    let ppt = tel
                        .pointer("/cpu/ppt_w")
                        .and_then(|v| v.as_f64())
                        .map(|w| format!("{w:.1} W"))
                        .unwrap_or_else(|| "—".into());
                    let clk = tel
                        .pointer("/cpu/clock_mhz")
                        .and_then(|v| v.as_u64())
                        .map(|m| format!("{m} MHz"))
                        .unwrap_or_else(|| "—".into());
                    let vc = tel
                        .pointer("/cpu/vcore_v")
                        .and_then(|v| v.as_f64())
                        .map(|v| format!("{v:.3} V"))
                        .unwrap_or_else(|| "—".into());
                    ui.secondary(&format!("PPT: {ppt}  •  Clock: {clk}  •  Vcore: {vc}"));
                });
            };

            let render_gpu_card = |ui: &mut Ui| {
                ui.card(|ui| {
                    let gname = tel
                        .pointer("/gpu/name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Graphics / Accelerator");
                    ui.subheading(gname);
                    let temp = tel
                        .pointer("/gpu/temp_c")
                        .and_then(|v| v.as_f64())
                        .map(|t| format!("{t:.1}°C"))
                        .unwrap_or_else(|| "—".into());
                    ui.heading(&temp);
                    let pwr = tel
                        .pointer("/gpu/power_w")
                        .and_then(|v| v.as_f64())
                        .map(|w| format!("{w:.1} W"))
                        .unwrap_or_else(|| "—".into());
                    let vram = match (
                        tel.pointer("/gpu/vram_used_mb").and_then(|v| v.as_u64()),
                        tel.pointer("/gpu/vram_total_mb").and_then(|v| v.as_u64()),
                    ) {
                        (Some(u), Some(t)) => format!("{u} / {t} MB"),
                        _ => "—".into(),
                    };
                    let util = tel
                        .pointer("/gpu/util_pct")
                        .and_then(|v| v.as_u64())
                        .map(|u| format!("{u}%"))
                        .unwrap_or_else(|| "—".into());
                    ui.secondary(&format!("Power: {pwr}  •  Util: {util}  •  VRAM: {vram}"));
                });
            };

            if ctx.form.compact_columns {
                render_cpu_card(ui);
                render_gpu_card(ui);
            } else {
                ui.grid(2, 12.0, |ui, col| {
                    if col == 0 {
                        render_cpu_card(ui);
                    } else {
                        render_gpu_card(ui);
                    }
                });
            }

            if let Some(mobo) = tel.get("mobo")
                && !mobo.is_null()
            {
                let cpu_rpm = mobo.get("cpu_fan_rpm").and_then(|v| v.as_u64());
                let cha_rpm = mobo.get("chassis_fan_rpm").and_then(|v| v.as_u64());
                let aio_rpm = mobo.get("aio_pump_rpm").and_then(|v| v.as_u64());
                let vrm_rpm = mobo.get("vrm_fan_rpm").and_then(|v| v.as_u64());
                if cpu_rpm.is_some() || cha_rpm.is_some() || aio_rpm.is_some() || vrm_rpm.is_some() {
                    ui.card(|ui| {
                        ui.subheading("Cooling & Fans");
                        let fmt = |v: Option<u64>| {
                            v.map(|r| format!("{r} RPM"))
                                .unwrap_or_else(|| "—".into())
                        };
                        ui.secondary(&format!(
                            "CPU: {}   •   Chassis: {}   •   Pump: {}   •   VRM: {}",
                            fmt(cpu_rpm),
                            fmt(cha_rpm),
                            fmt(aio_rpm),
                            fmt(vrm_rpm)
                        ));
                    });
                }
            }
        }

        // Wall Power Estimator (generic across all devices)
        if ctx.snap.has_module("power") {
            let pwr = ctx.snap.rpc("power.status");
            let est = pwr.and_then(|v| v.get("estimate"));
            ui.card(|ui| {
                ui.horizontal(|ui| {
                    ui.heading("Wall Power Estimator");
                    ui.space(8.0);
                    let conf = est
                        .and_then(|e| e.get("confidence").and_then(|x| x.as_str()))
                        .unwrap_or("Pending");
                    badge_pill(ui, conf, Color::hex(0x34D399));
                });

                let wall_w = est
                    .and_then(|e| e.get("wall_w").and_then(|x| x.as_f64()))
                    .map(|w| format!("{w:.1} W"))
                    .unwrap_or_else(|| "— W".into());
                ui.heading(&wall_w);

                if let Some(e) = est {
                    let lo = e.get("wall_low_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let hi = e.get("wall_high_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let psu = e
                        .get("psu_efficiency_pct")
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                    let e2e = e
                        .get("end_to_end_efficiency_pct")
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                    let kwh = e.get("daily_kwh").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let usd = e
                        .get("projected_daily_cost_usd")
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                    ui.secondary(&format!(
                        "Band: {lo:.0}..{hi:.0} W  •  PSU: {psu:.1}%  •  E2E: {e2e:.1}%  •  Daily: {kwh:.2} kWh (${usd:.2}/d)"
                    ));

                    if let Some(b) = e.get("breakdown") {
                        let vrm = b.get("vrm_loss_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let psul = b.get("psu_loss_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let outl = b
                            .get("outlet_and_cord_loss_w")
                            .and_then(|x| x.as_f64())
                            .unwrap_or(0.0);
                        ui.caption(&format!(
                            "Losses — VRM: {vrm:.1}W  •  PSU/Adapter: {psul:.1}W  •  Outlet/UPS: {outl:.1}W"
                        ));
                    }
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ComboBox::new(&mut self.preset_idx, PRESET_LABELS)
                        .width(175.0)
                        .show(ui)
                        || ComboBox::new(&mut self.supply_idx, SUPPLY_LABELS)
                            .width(175.0)
                            .show(ui)
                        || ComboBox::new(&mut self.path_idx, PATH_LABELS)
                            .width(160.0)
                            .show(ui)
                    {
                        let preset = PRESET_KEYS.get(self.preset_idx).copied().unwrap_or("GenericDesktop");
                        let supply = SUPPLY_KEYS.get(self.supply_idx).copied().unwrap_or("AtxPsu80PlusGold");
                        let wall_path = PATH_KEYS.get(self.path_idx).copied().unwrap_or("DirectOutlet");
                        ctx.client.call_rpc(
                            "power.configure",
                            json!({
                                "preset": preset,
                                "supply": supply,
                                "wall_path": wall_path,
                            }),
                            Some("Power topology updated".into()),
                            true,
                        );
                    }
                    if ui.button("Reset Session").clicked() {
                        ctx.client.call_rpc(
                            "power.reset_session",
                            json!({}),
                            Some("Power session reset".into()),
                            true,
                        );
                    }
                });
            });
        }
    }
}
