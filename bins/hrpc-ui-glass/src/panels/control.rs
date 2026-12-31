use super::{badge_pill, GlassPanel, PanelContext};
use crate::client::UiSnapshot;
use crate::layout::{render_modular_grid, TileSpec};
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
    gpu_min_w: f32,
    gpu_max_w: f32,
    co_all: f32,
    pl1_w: f32,
    pl1_max_w: f32,
    tcc_temp_c: f32,
    tcc_min_c: f32,
    tcc_max_c: f32,
    max_perf_pct: f32,
    max_perf_min: f32,
    no_turbo: bool,
    tdp_spl_w: f32,
    gpu_clock_mhz: f32,
    gpu_clock_manual: bool,
    cpu_boost: bool,
    custom_fans: bool,
    auto_power_switch: bool,
    sched_idx: usize,
    charge_limit_pct: f32,
    synced_limits: bool,
    synced_thermal: bool,
    supply_idx: usize,
    path_idx: usize,
    preset_idx: usize,
    synced_power_cfg: bool,
}

impl ControlPanel {
    fn render_tuning_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let tuning = ctx.snap.rpc("tuning.status");
        let active_mode = tuning
            .and_then(|v| v.get("active_mode").and_then(|x| x.as_str()))
            .unwrap_or("—");
        let backend = tuning
            .and_then(|v| {
                v.get("backend")
                    .or_else(|| v.get("ryzen_backend"))
                    .and_then(|x| x.as_str())
            })
            .unwrap_or("OS Power");

        {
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
                if ctx.snap.has_capability("fan_curves") && ui.button("Restore Fans").clicked() {
                    ctx.client.call_rpc(
                        "tuning.restore_fans",
                        json!({}),
                        Some("Factory fan curves restored".into()),
                        true,
                    );
                }
            });

            let slider_w = ctx.display.slider_width(ui.available_width());
            if ctx.snap.has_capability("gpu_power_limit") {
                let lo = if self.gpu_min_w > 0.0 { self.gpu_min_w } else { 150.0 };
                let hi = if self.gpu_max_w > lo { self.gpu_max_w } else { 340.0 };
                self.gpu_limit_w = self.gpu_limit_w.clamp(lo, hi);
                ui.label(&format!("GPU Power Limit: {:.0} W", self.gpu_limit_w));
                if ui
                    .add(
                        Slider::new(&mut self.gpu_limit_w, lo..=hi)
                            .step(5.0)
                            .width(slider_w),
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
                ui.label(&format!("All-Core Curve Optimizer: {:.0}", self.co_all));
                if ui
                    .add(
                        Slider::new(&mut self.co_all, -50.0..=30.0)
                            .step(1.0)
                            .width(slider_w),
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

            if ctx.snap.has_capability("rapl_power_cap") {
                let max_pl1 = if self.pl1_max_w >= 15.0 { self.pl1_max_w } else { 65.0 };
                let cur_pl1 = self.pl1_w.clamp(15.0, max_pl1);
                self.pl1_w = cur_pl1;
                let writable = tuning
                    .and_then(|v| v.pointer("/thermal/rapl/writable").and_then(|x| x.as_bool()))
                    .unwrap_or(false);
                ui.label(&format!("CPU PL1 Power Cap: {:.0} W", self.pl1_w));
                if writable {
                    if ui
                        .add(
                            Slider::new(&mut self.pl1_w, 15.0..=max_pl1)
                                .step(5.0)
                                .width(slider_w),
                        )
                        .released
                    {
                        ctx.client.call_rpc(
                            "tuning.set_thermal_envelope",
                            json!({ "pl1_watts": self.pl1_w.round() as u32 }),
                            Some(format!("CPU PL1 -> {:.0}W", self.pl1_w)),
                            true,
                        );
                    }
                } else {
                    ui.caption("Read-only (install packaging/linux thermal ACLs or tuned profiles)");
                }
            }

            if ctx.snap.has_capability("tcc_temp_cap") {
                let min_c = if self.tcc_min_c > 0.0 { self.tcc_min_c } else { 55.0 };
                let max_c = if self.tcc_max_c > min_c { self.tcc_max_c } else { 100.0 };
                self.tcc_temp_c = self.tcc_temp_c.clamp(min_c, max_c);
                let writable = tuning
                    .and_then(|v| v.pointer("/thermal/tcc/writable").and_then(|x| x.as_bool()))
                    .unwrap_or(false);
                ui.label(&format!("CPU Temp Ceiling (TCC): {:.0} °C", self.tcc_temp_c));
                if writable
                    && ui
                        .add(
                            Slider::new(&mut self.tcc_temp_c, min_c..=max_c)
                                .step(1.0)
                                .width(slider_w),
                        )
                        .released
                {
                    ctx.client.call_rpc(
                        "tuning.set_thermal_envelope",
                        json!({ "tcc_max_temp_c": self.tcc_temp_c.round() as u32 }),
                        Some(format!("TCC ceiling -> {:.0}°C", self.tcc_temp_c)),
                        true,
                    );
                }
            }

            if ctx.snap.has_capability("pstate_cap") {
                let min_p = if self.max_perf_min > 0.0 { self.max_perf_min } else { 30.0 };
                self.max_perf_pct = self.max_perf_pct.clamp(min_p, 100.0);
                let writable = tuning
                    .and_then(|v| v.pointer("/thermal/intel_pstate/writable").and_then(|x| x.as_bool()))
                    .unwrap_or(false);
                ui.horizontal(|ui| {
                    ui.label(&format!("CPU Max Perf: {:.0}%", self.max_perf_pct));
                    let turbo_lbl = if self.no_turbo { "Turbo: OFF" } else { "Turbo: ON" };
                    if writable && ui.button(turbo_lbl).clicked() {
                        self.no_turbo = !self.no_turbo;
                        ctx.client.call_rpc(
                            "tuning.set_thermal_envelope",
                            json!({ "no_turbo": self.no_turbo }),
                            Some(format!(
                                "CPU Turbo -> {}",
                                if self.no_turbo { "OFF" } else { "ON" }
                            )),
                            true,
                        );
                    }
                });
                if writable
                    && ui
                        .add(
                            Slider::new(&mut self.max_perf_pct, min_p..=100.0)
                                .step(5.0)
                                .width(slider_w),
                        )
                        .released
                {
                    ctx.client.call_rpc(
                        "tuning.set_thermal_envelope",
                        json!({ "max_perf_pct": self.max_perf_pct.round() as u32 }),
                        Some(format!("CPU Max Perf -> {:.0}%", self.max_perf_pct)),
                        true,
                    );
                }
            }

            if ctx.snap.has_capability("fan_override_max") {
                let cur = tuning
                    .and_then(|v| {
                        v.pointer("/thermal/bios_fan_override/current_value")
                            .and_then(|x| x.as_str())
                    })
                    .unwrap_or("Disabled");
                let is_on = cur.eq_ignore_ascii_case("Enabled");
                if ui
                    .button(if is_on {
                        "BIOS Max Fan (100%): ON"
                    } else {
                        "BIOS Max Fan (100%): OFF"
                    })
                    .clicked()
                {
                    ctx.client.call_rpc(
                        "tuning.set_bios_fan_override",
                        json!({ "enabled": !is_on }),
                        Some("BIOS fan override toggled (may require reboot)".into()),
                        true,
                    );
                }
            }

            if ctx.snap.has_capability("tdp_ppt") {
                let lo = tuning
                    .and_then(|t| t.pointer("/spl_bounds/min").and_then(|v| v.as_f64()))
                    .unwrap_or(7.0) as f32;
                let hi = tuning
                    .and_then(|t| t.pointer("/spl_bounds/max").and_then(|v| v.as_f64()))
                    .unwrap_or(30.0) as f32;
                let clamped = self.tdp_spl_w.clamp(lo, hi);
                self.tdp_spl_w = clamped;
                ui.label(&format!("Sustained TDP (SPL): {:.0} W", self.tdp_spl_w));
                if ui
                    .add(
                        Slider::new(&mut self.tdp_spl_w, lo..=hi)
                            .step(1.0)
                            .width(slider_w),
                    )
                    .released
                {
                    let w = self.tdp_spl_w.round() as u32;
                    ctx.client.call_rpc(
                        "tuning.set_tdp",
                        json!({ "spl_w": w, "sppt_w": w.saturating_add(5), "fppt_w": w.saturating_add(10) }),
                        Some(format!("TDP SPL -> {w}W")),
                        true,
                    );
                }
            }

            if ctx.snap.has_capability("cpu_boost")
                && ui.toggle(&mut self.cpu_boost, "CPU Boost").changed()
            {
                ctx.client.call_rpc(
                    "tuning.set_cpu_boost",
                    json!({ "enabled": self.cpu_boost }),
                    Some(format!("CPU Boost -> {}", if self.cpu_boost { "On" } else { "Off" })),
                    true,
                );
            }

            if ctx.snap.has_capability("auto_power_switch")
                && ui
                    .toggle(&mut self.auto_power_switch, "Auto AC / Battery Profile")
                    .changed()
            {
                ctx.client.call_rpc(
                    "tuning.set_auto_power_switch",
                    json!({ "enabled": self.auto_power_switch }),
                    Some(format!(
                        "Auto Power Switch -> {}",
                        if self.auto_power_switch { "On" } else { "Off" }
                    )),
                    true,
                );
            }

            if ctx.snap.has_capability("fan_curves")
                && ctx.snap.has_capability("tdp_ppt")
                && ui
                    .toggle(&mut self.custom_fans, "Custom Fan Curves")
                    .changed()
            {
                ctx.client.call_rpc(
                    "tuning.set_custom_fans",
                    json!({ "enabled": self.custom_fans }),
                    Some(format!(
                        "Custom Fans -> {}",
                        if self.custom_fans { "Enabled" } else { "Auto" }
                    )),
                    true,
                );
            }

            if ctx.snap.has_capability("gpu_clock_lock") {
                let mut clock_changed = false;
                clock_changed |= ui
                    .toggle(&mut self.gpu_clock_manual, "Lock GPU Clock")
                    .changed();
                if self.gpu_clock_manual {
                    let rmin = tuning
                        .and_then(|t| t.pointer("/gpu_clock_range/2").and_then(|v| v.as_f64()))
                        .unwrap_or(800.0) as f32;
                    let rmax = tuning
                        .and_then(|t| t.pointer("/gpu_clock_range/3").and_then(|v| v.as_f64()))
                        .unwrap_or(2700.0) as f32;
                    self.gpu_clock_mhz = self.gpu_clock_mhz.clamp(rmin, rmax);
                    ui.label(&format!("GPU Clock: {:.0} MHz", self.gpu_clock_mhz));
                    clock_changed |= ui
                        .add(
                            Slider::new(&mut self.gpu_clock_mhz, rmin..=rmax)
                                .step(50.0)
                                .width(slider_w),
                        )
                        .released;
                }
                if clock_changed {
                    ctx.client.call_rpc(
                        "tuning.set_gpu_clock",
                        json!({ "manual": self.gpu_clock_manual, "mhz": self.gpu_clock_mhz.round() as u32 }),
                        Some(if self.gpu_clock_manual {
                            format!("GPU Clock locked @ {:.0} MHz", self.gpu_clock_mhz)
                        } else {
                            "GPU Clock -> Auto".into()
                        }),
                        true,
                    );
                }
            }

            if ctx.snap.has_capability("cpu_scheduler") {
                let mut options = vec!["default".to_string()];
                if let Some(arr) = tuning
                    .and_then(|t| t.get("available_schedulers").and_then(|v| v.as_array()))
                {
                    for s in arr.iter().filter_map(|x| x.as_str()) {
                        if !options.iter().any(|o| o == s) {
                            options.push(s.to_string());
                        }
                    }
                }
                if options.len() > 1 {
                    let refs: Vec<&str> = options.iter().map(|s| s.as_str()).collect();
                    if self.sched_idx >= refs.len() {
                        self.sched_idx = 0;
                    }
                    ui.horizontal(|ui| {
                        ui.label("CPU Scheduler");
                        ui.space(8.0);
                        if ComboBox::new(&mut self.sched_idx, &refs).width(180.0).show(ui) {
                            let chosen = refs[self.sched_idx];
                            ctx.client.call_rpc(
                                "tuning.set_cpu_scheduler",
                                json!({ "scheduler": chosen }),
                                Some(format!("Scheduler -> {chosen}")),
                                true,
                            );
                        }
                    });
                }
            }

            if ctx.snap.has_capability("battery_charge_limit") {
                let lim_label = if self.charge_limit_pct <= 1.0 {
                    "Battery Charge Ceiling: 100% (Unlimited)".to_string()
                } else {
                    format!("Battery Charge Ceiling: {:.0}%", self.charge_limit_pct)
                };
                ui.label(&lim_label);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            Slider::new(&mut self.charge_limit_pct, 40.0..=100.0)
                                .step(5.0)
                                .width((slider_w - 110.0).max(120.0)),
                        )
                        .released
                    {
                        ctx.client.call_rpc(
                            "tuning.set_charge_limit",
                            json!({ "percent": self.charge_limit_pct.round() as u32, "full_once": false }),
                            Some(format!("Charge ceiling -> {:.0}%", self.charge_limit_pct)),
                            true,
                        );
                    }
                    if ui.button("Full Once").clicked() {
                        ctx.client.call_rpc(
                            "tuning.set_charge_limit",
                            json!({ "percent": self.charge_limit_pct.round() as u32, "full_once": true }),
                            Some("One-time 100% charge enabled".into()),
                            true,
                        );
                    }
                });
            }

            if ctx.snap.has_capability("fan_pwm_experimental") {
                ui.horizontal(|ui| {
                    if ui.button("Probe SMM Fan").clicked() {
                        ctx.client.call_rpc(
                            "tuning.probe_smm_fan",
                            json!({}),
                            Some("Experimental SMM fan probe complete".into()),
                            true,
                        );
                    }
                    if ui.button("Restore Auto Fan").clicked() {
                        ctx.client.call_rpc(
                            "tuning.set_smm_fan",
                            json!({ "mode": "auto" }),
                            Some("Fan returned to BIOS auto".into()),
                            true,
                        );
                    }
                });
            }
        }
    }

    fn render_power_card(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let pwr = ctx.snap.rpc("power.status");
        let est = pwr.and_then(|v| v.get("estimate"));
        {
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
                    "Band: {lo:.0}..{hi:.0} W  •  PSU: {psu:.1}%  •  E2E: {e2e:.1}%  •  {kwh:.2} kWh (${usd:.2}/d)"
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
                    .width(155.0)
                    .show(ui)
                    || ComboBox::new(&mut self.supply_idx, SUPPLY_LABELS)
                        .width(155.0)
                        .show(ui)
                    || ComboBox::new(&mut self.path_idx, PATH_LABELS)
                        .width(140.0)
                        .show(ui)
                {
                    let preset = PRESET_KEYS
                        .get(self.preset_idx)
                        .copied()
                        .unwrap_or("GenericDesktop");
                    let supply = SUPPLY_KEYS
                        .get(self.supply_idx)
                        .copied()
                        .unwrap_or("AtxPsu80PlusGold");
                    let wall_path = PATH_KEYS
                        .get(self.path_idx)
                        .copied()
                        .unwrap_or("DirectOutlet");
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
                if ui.button("Reset").clicked() {
                    ctx.client.call_rpc(
                        "power.reset_session",
                        json!({}),
                        Some("Power session reset".into()),
                        true,
                    );
                }
            });
        }
    }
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

        if !self.synced_limits
            && let Some(t) = ctx.snap.rpc("tuning.status")
        {
            let tel = ctx.snap.rpc("telemetry.snapshot");
            self.gpu_min_w = t
                .get("gpu_min_power_w")
                .and_then(|v| v.as_f64())
                .or_else(|| tel.and_then(|x| x.pointer("/gpu/min_power_w").and_then(|v| v.as_f64())))
                .unwrap_or(150.0) as f32;
            self.gpu_max_w = t
                .get("gpu_max_power_w")
                .and_then(|v| v.as_f64())
                .or_else(|| tel.and_then(|x| x.pointer("/gpu/max_power_w").and_then(|v| v.as_f64())))
                .unwrap_or(340.0) as f32;
            self.gpu_limit_w = t
                .pointer("/profile/gpu_power_watts")
                .and_then(|v| v.as_f64())
                .or_else(|| tel.and_then(|x| x.pointer("/gpu/power_limit_w").and_then(|v| v.as_f64())))
                .unwrap_or(self.gpu_max_w as f64) as f32;
            self.co_all = t
                .pointer("/profile/co_all_core")
                .and_then(|v| v.as_f64())
                .unwrap_or(-15.0) as f32;
            let raw_lim = t
                .get("configured_charge_limit_pct")
                .or_else(|| t.get("charge_limit_pct"))
                .and_then(|v| v.as_f64())
                .unwrap_or(100.0) as f32;
            self.charge_limit_pct = if raw_lim <= 0.0 { 100.0 } else { raw_lim.clamp(40.0, 100.0) };
            self.tdp_spl_w = t
                .get("ppt_spl_w")
                .or_else(|| t.pointer("/profile/spl_w"))
                .and_then(|v| v.as_f64())
                .unwrap_or(17.0) as f32;
            self.cpu_boost = t
                .get("cpu_boost")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            self.custom_fans = t
                .get("custom_fans_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.auto_power_switch = t
                .get("auto_switch_power")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            self.gpu_clock_manual = t
                .get("gpu_clock_manual")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.gpu_clock_mhz = t
                .get("gpu_clock_mhz")
                .and_then(|v| v.as_f64())
                .unwrap_or(1800.0) as f32;
            self.synced_limits = true;
        }

        if !self.synced_thermal
            && let Some(th) = ctx.snap.rpc("tuning.status").and_then(|v| v.get("thermal"))
        {
            self.pl1_max_w = th
                .pointer("/rapl/pl1_max_watts")
                .and_then(|v| v.as_f64())
                .unwrap_or(65.0) as f32;
            self.pl1_w = th
                .pointer("/rapl/pl1_watts")
                .and_then(|v| v.as_f64())
                .unwrap_or(self.pl1_max_w as f64) as f32;
            self.tcc_min_c = th
                .pointer("/tcc/min_temp_c")
                .and_then(|v| v.as_f64())
                .unwrap_or(55.0) as f32;
            self.tcc_max_c = th
                .pointer("/tcc/tjmax_c")
                .and_then(|v| v.as_f64())
                .unwrap_or(100.0) as f32;
            self.tcc_temp_c = th
                .pointer("/tcc/target_temp_c")
                .and_then(|v| v.as_f64())
                .unwrap_or(self.tcc_max_c as f64) as f32;
            self.max_perf_min = th
                .pointer("/intel_pstate/min_perf_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(30.0) as f32;
            self.max_perf_pct = th
                .pointer("/intel_pstate/max_perf_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(100.0) as f32;
            self.no_turbo = th
                .pointer("/intel_pstate/no_turbo")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.synced_thermal = true;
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

        let mut specs = Vec::new();
        if ctx.snap.has_module("tuning") {
            specs.push(TileSpec {
                id: "tuning",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            });
        }
        if ctx.snap.has_module("power") {
            specs.push(TileSpec {
                id: "power",
                default_width_frac: 0.5,
                min_width_pt: 320.0,
            });
        }

        let tel_opt = ctx.snap.rpc("telemetry.snapshot").cloned();
        let has_fans = tel_opt.as_ref().is_some_and(|tel| {
            tel.get("mobo").filter(|m| !m.is_null()).is_some_and(|m| {
                m.get("cpu_fan_rpm").and_then(|v| v.as_u64()).is_some()
                    || m.get("chassis_fan_rpm").and_then(|v| v.as_u64()).is_some()
                    || m.get("aio_pump_rpm").and_then(|v| v.as_u64()).is_some()
                    || m.get("vrm_fan_rpm").and_then(|v| v.as_u64()).is_some()
            })
        });
        let has_battery = tel_opt.as_ref().is_some_and(|tel| {
            tel.get("battery")
                .is_some_and(|b| b.get("present").and_then(|v| v.as_bool()).unwrap_or(false))
        });

        if tel_opt.is_some() {
            specs.push(TileSpec {
                id: "cpu",
                default_width_frac: if has_fans { 1.0 / 3.0 } else { 0.5 },
                min_width_pt: 240.0,
            });
            specs.push(TileSpec {
                id: "gpu",
                default_width_frac: if has_fans { 1.0 / 3.0 } else { 0.5 },
                min_width_pt: 240.0,
            });
            if has_fans {
                specs.push(TileSpec {
                    id: "fans",
                    default_width_frac: 1.0 / 3.0,
                    min_width_pt: 240.0,
                });
            }
            if has_battery {
                specs.push(TileSpec {
                    id: "battery",
                    default_width_frac: 0.5,
                    min_width_pt: 260.0,
                });
            }
        }

        render_modular_grid(ui, ctx, "control", &specs, |ui, ctx, tile_id| match tile_id {
            "tuning" => self.render_tuning_card(ui, ctx),
            "power" => self.render_power_card(ui, ctx),
            "cpu" => {
                if let Some(ref tel) = tel_opt {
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
                    let util = tel.pointer("/cpu/util_pct").and_then(|v| v.as_f64());
                    let vc = tel.pointer("/cpu/vcore_v").and_then(|v| v.as_f64());
                    ui.secondary(&format!("PPT: {ppt}  •  {clk}"));
                    if let Some(u) = util {
                        if let Some(v) = vc {
                            ui.caption(&format!("Util: {u:.0}%  •  Core Voltage: {v:.3} V"));
                        } else {
                            ui.caption(&format!("Utilization: {u:.0}%"));
                        }
                    } else if let Some(v) = vc {
                        ui.caption(&format!("Core Voltage: {v:.3} V"));
                    } else {
                        ui.caption("Core Voltage: —");
                    }
                }
            }
            "gpu" => {
                if let Some(ref tel) = tel_opt {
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
                    let util = tel
                        .pointer("/gpu/util_pct")
                        .and_then(|v| v.as_u64())
                        .map(|u| format!("{u}%"))
                        .unwrap_or_else(|| "—".into());
                    let used = tel.pointer("/gpu/vram_used_mb").and_then(|v| v.as_u64());
                    let total = tel.pointer("/gpu/vram_total_mb").and_then(|v| v.as_u64());
                    ui.secondary(&format!("Power: {pwr}  •  Util: {util}"));
                    if let (Some(u), Some(t)) = (used, total) {
                        ui.caption(&format!("VRAM: {u} / {t} MB"));
                        ui.progress((u as f32 / t.max(1) as f32).clamp(0.0, 1.0));
                    }
                }
            }
            "fans" => {
                if let Some(m) = tel_opt
                    .as_ref()
                    .and_then(|t| t.get("mobo"))
                    .filter(|m| !m.is_null())
                {
                    ui.subheading("Cooling & Fans");
                    let fmt = |k: &str| {
                        m.get(k)
                            .and_then(|v| v.as_u64())
                            .map(|r| format!("{r} RPM"))
                            .unwrap_or_else(|| "—".into())
                    };
                    ui.secondary(&format!(
                        "CPU: {}  •  Chassis: {}",
                        fmt("cpu_fan_rpm"),
                        fmt("chassis_fan_rpm")
                    ));
                    ui.caption(&format!(
                        "AIO Pump: {}  •  VRM: {}",
                        fmt("aio_pump_rpm"),
                        fmt("vrm_fan_rpm")
                    ));
                }
            }
            "battery" => {
                if let Some(bat) = tel_opt.as_ref().and_then(|t| t.get("battery")).filter(|b| {
                    b.get("present").and_then(|v| v.as_bool()).unwrap_or(false)
                }) {
                    let soc = bat
                        .get("capacity_pct")
                        .and_then(|v| v.as_u64())
                        .map(|c| format!("{c}%"))
                        .unwrap_or_else(|| "—".into());
                    let status = bat
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown");
                    let power_w = bat
                        .get("power_w")
                        .and_then(|v| v.as_f64())
                        .map(|w| format!("{w:.1} W"))
                        .unwrap_or_else(|| "—".into());
                    let ac_on = bat
                        .get("ac_online")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let pd_on = bat
                        .get("usb_pd_online")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let src_label = if pd_on {
                        "USB-C PD"
                    } else if ac_on {
                        "AC Power"
                    } else {
                        "Battery"
                    };
                    ui.horizontal(|ui| {
                        ui.subheading("Battery & Supply");
                        ui.space(8.0);
                        badge_pill(
                            ui,
                            src_label,
                            if ac_on || pd_on {
                                Color::hex(0x34D399)
                            } else {
                                Color::hex(0xFBBF24)
                            },
                        );
                    });
                    ui.heading(&soc);
                    ui.secondary(&format!("{status}  •  {power_w}"));
                    if let (Some(e), Some(ef)) = (
                        bat.get("energy_wh").and_then(|v| v.as_f64()),
                        bat.get("energy_full_wh").and_then(|v| v.as_f64()),
                    ) {
                        ui.caption(&format!("Energy: {e:.1} / {ef:.1} Wh"));
                        ui.progress((e / ef.max(1.0)).clamp(0.0, 1.0) as f32);
                    }
                }
            }
            _ => {}
        });
    }
}
