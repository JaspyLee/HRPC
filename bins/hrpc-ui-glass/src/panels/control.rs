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

const PRESET_KEYS: &[&str] = &[
    "Desktop9800x3d",
    "RogFlowZ13",
    "RogAllyX",
    "GenericDesktop",
    "AppleSiliconDesktop",
];
const PRESET_LABELS: &[&str] = &[
    "Desktop 9800X3D",
    "ROG Flow Z13",
    "ROG Ally X",
    "Generic Desktop",
    "Apple Silicon Desktop",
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
    spl_w: f32,
    sppt_w: f32,
    fppt_w: f32,
    apu_co_cpu: f32,
    apu_co_igpu: f32,
    apu_temp_limit: f32,
    apu_smu_apply: bool,
    charge_limit_pct: f32,
    vram_idx: usize,
    synced_limits: bool,
    synced_thermal: bool,
    supply_idx: usize,
    path_idx: usize,
    preset_idx: usize,
    synced_power_cfg: bool,
    show_oem_uptodate: bool,
    show_pbo_custom: bool,
    pbo_ppt_w: f32,
    pbo_tdc_a: f32,
    pbo_edc_a: f32,
    pbo_boost_mhz: f32,
    pbo_temp_c: f32,
    show_fan_editor: bool,
    fan_curve_idx: usize,
    fan_temps: [u8; 8],
    fan_duties: [u8; 8],
    fan_synced_key: String,
    show_ops_logs: bool,
    turbo_full_const: bool,
    smu_unlock_tdp: bool,
    epp_idx: usize,
    ac_mode_idx: usize,
    bat_mode_idx: usize,
    mcu_powersave: bool,
    boot_sound_tog: bool,
    panel_od_tog: bool,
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

            ui.horizontal_wrap(|ui| {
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

            if ctx.snap.has_capability("amd_smu") || ctx.snap.has_capability("pbo_limits") {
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

                ui.horizontal_wrap(|ui| {
                    ui.caption("PBO Eco:");
                    for (ppt, tdc, edc, lbl) in [
                        (65u32, 60u32, 90u32, "65W Eco"),
                        (88, 75, 110, "88W"),
                        (120, 95, 140, "120W"),
                        (162, 120, 180, "162W Stock"),
                    ] {
                        if ui.button(lbl).clicked() {
                            self.pbo_ppt_w = ppt as f32;
                            self.pbo_tdc_a = tdc as f32;
                            self.pbo_edc_a = edc as f32;
                            ctx.client.call_rpc(
                                "tuning.set_pbo",
                                json!({ "ppt_w": ppt, "tdc_a": tdc, "edc_a": edc }),
                                Some(format!("PBO -> {lbl}")),
                                true,
                            );
                        }
                    }
                    if ui.button("Custom PBO").clicked() {
                        self.show_pbo_custom = !self.show_pbo_custom;
                    }
                    if ui.button("Reset OC").clicked() {
                        ctx.client.call_rpc(
                            "tuning.reset_oc",
                            json!({}),
                            Some("Reset OC requested".into()),
                            true,
                        );
                    }
                    if ui.button("Re-probe SMU").clicked() {
                        ctx.client.call_rpc(
                            "tuning.retry_backends",
                            json!({}),
                            Some("Re-probed SMU & WMI".into()),
                            true,
                        );
                    }
                });

                if self.show_pbo_custom {
                    if self.pbo_ppt_w < 30.0 {
                        self.pbo_ppt_w = 120.0;
                    }
                    if self.pbo_tdc_a < 20.0 {
                        self.pbo_tdc_a = 95.0;
                    }
                    if self.pbo_edc_a < 30.0 {
                        self.pbo_edc_a = 140.0;
                    }
                    if self.pbo_temp_c < 65.0 {
                        self.pbo_temp_c = 89.0;
                    }
                    ui.caption(&format!(
                        "PPT {:.0}W  •  TDC {:.0}A  •  EDC {:.0}A  •  Boost +{:.0}MHz  •  TjMax {:.0}°C",
                        self.pbo_ppt_w, self.pbo_tdc_a, self.pbo_edc_a, self.pbo_boost_mhz, self.pbo_temp_c
                    ));
                    ui.add(Slider::new(&mut self.pbo_ppt_w, 30.0..=250.0).step(5.0).width(slider_w));
                    ui.add(Slider::new(&mut self.pbo_tdc_a, 20.0..=200.0).step(5.0).width(slider_w));
                    ui.add(Slider::new(&mut self.pbo_edc_a, 30.0..=250.0).step(5.0).width(slider_w));
                    ui.add(Slider::new(&mut self.pbo_boost_mhz, 0.0..=200.0).step(25.0).width(slider_w));
                    ui.add(Slider::new(&mut self.pbo_temp_c, 65.0..=95.0).step(1.0).width(slider_w));
                    if ui.prominent_button("Apply Custom PBO").clicked() {
                        ctx.client.call_rpc(
                            "tuning.set_pbo",
                            json!({
                                "ppt_w": self.pbo_ppt_w.round() as u32,
                                "tdc_a": self.pbo_tdc_a.round() as u32,
                                "edc_a": self.pbo_edc_a.round() as u32,
                                "boost_mhz": self.pbo_boost_mhz.round() as u32,
                                "temp_limit_c": self.pbo_temp_c.round() as u32,
                            }),
                            Some("Custom PBO applied".into()),
                            true,
                        );
                    }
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

                // Ally X full SPL/sPPT/fPPT + Turbo/SMU + EPP + Firmware toggles
                let sppt_w = tuning.and_then(|t| t.get("ppt_sppt_w").and_then(|v| v.as_f64())).unwrap_or(self.tdp_spl_w as f64 + 5.0);
                let fppt_w = tuning.and_then(|t| t.get("ppt_fppt_w").and_then(|v| v.as_f64())).unwrap_or(self.tdp_spl_w as f64 + 10.0);
                ui.caption(&format!("sPPT: {sppt_w:.0}W  •  fPPT: {fppt_w:.0}W"));
                ui.horizontal_wrap(|ui| {
                    if ui
                        .toggle(&mut self.turbo_full_const, "Turbo Full TDP")
                        .changed()
                        || ui
                            .toggle(&mut self.smu_unlock_tdp, "SMU TDP Unlock")
                            .changed()
                    {
                        ctx.client.call_rpc(
                            "tuning.set_turbo_options",
                            json!({
                                "turbo_full_constant": self.turbo_full_const,
                                "smu_unlock_tdp": self.smu_unlock_tdp,
                            }),
                            Some("Turbo/SMU options updated".into()),
                            true,
                        );
                    }
                });
                if let Some(epp_arr) = tuning
                    .and_then(|t| t.get("epp_choices").and_then(|v| v.as_array()))
                    && !epp_arr.is_empty()
                {
                    let epps: Vec<&str> = epp_arr.iter().filter_map(|x| x.as_str()).collect();
                    let cur_epp = tuning.and_then(|t| t.get("epp").and_then(|v| v.as_str())).unwrap_or("");
                    if let Some(pos) = epps.iter().position(|e| *e == cur_epp) {
                        self.epp_idx = pos;
                    }
                    if self.epp_idx >= epps.len() {
                        self.epp_idx = 0;
                    }
                    ui.horizontal_wrap(|ui| {
                        ui.caption("EPP:");
                        if ComboBox::new(&mut self.epp_idx, &epps).width(170.0).show(ui) {
                            let chosen = epps[self.epp_idx];
                            ctx.client.call_rpc(
                                "tuning.set_epp",
                                json!({ "epp": chosen }),
                                Some(format!("EPP -> {chosen}")),
                                true,
                            );
                        }
                    });
                }
                if tuning.and_then(|t| t.get("mcu_powersave")).is_some() {
                    let mut fw_changed = false;
                    ui.horizontal_wrap(|ui| {
                        fw_changed |= ui.toggle(&mut self.mcu_powersave, "MCU Powersave").changed();
                        fw_changed |= ui.toggle(&mut self.boot_sound_tog, "Boot Sound").changed();
                        fw_changed |= ui.toggle(&mut self.panel_od_tog, "Panel OD").changed();
                    });
                    if fw_changed {
                        ctx.client.call_rpc(
                            "tuning.set_firmware_options",
                            json!({
                                "mcu_powersave": self.mcu_powersave,
                                "boot_sound": self.boot_sound_tog,
                                "panel_overdrive": self.panel_od_tog,
                            }),
                            Some("Firmware toggles updated".into()),
                            true,
                        );
                    }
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

            if ctx.snap.has_capability("auto_power_switch") {
                if ui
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
                if self.auto_power_switch {
                    let modes = ["silent", "balanced", "performance"];
                    let mode_lbls = ["Silent", "Balanced", "Turbo"];
                    ui.horizontal_wrap(|ui| {
                        ui.caption("AC:");
                        if ComboBox::new(&mut self.ac_mode_idx, &mode_lbls).width(105.0).show(ui) {
                            ctx.client.call_rpc(
                                "tuning.set_auto_power_switch",
                                json!({ "ac_mode": modes[self.ac_mode_idx] }),
                                Some(format!("AC profile -> {}", mode_lbls[self.ac_mode_idx])),
                                true,
                            );
                        }
                        ui.caption("Bat:");
                        if ComboBox::new(&mut self.bat_mode_idx, &mode_lbls).width(105.0).show(ui) {
                            ctx.client.call_rpc(
                                "tuning.set_auto_power_switch",
                                json!({ "battery_mode": modes[self.bat_mode_idx] }),
                                Some(format!("Battery profile -> {}", mode_lbls[self.bat_mode_idx])),
                                true,
                            );
                        }
                    });
                }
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
                    ui.horizontal_wrap(|ui| {
                        ui.label("CPU Scheduler");
                        ui.space(8.0);
                        let cb_w = ui.available_width().min(180.0).max(120.0);
                        if ComboBox::new(&mut self.sched_idx, &refs).width(cb_w).show(ui) {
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
                ui.horizontal_wrap(|ui| {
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

            if ctx.snap.has_capability("apu_tdp") {
                let min_w = tuning
                    .and_then(|v| v.get("min_watts").and_then(|x| x.as_f64()))
                    .unwrap_or(5.0) as f32;
                let max_w = tuning
                    .and_then(|v| v.get("max_watts").and_then(|x| x.as_f64()))
                    .unwrap_or(93.0) as f32;
                ui.separator();
                ui.label("APU Power Limits");
                ui.caption(&format!("SPL (Sustained): {:.0}W", self.spl_w));
                ui.add(Slider::new(&mut self.spl_w, min_w..=max_w).step(1.0).width(slider_w));
                ui.caption(&format!("sPPT (Slow Boost): {:.0}W", self.sppt_w));
                ui.add(Slider::new(&mut self.sppt_w, min_w..=max_w).step(1.0).width(slider_w));
                ui.caption(&format!("fPPT (Fast Boost): {:.0}W", self.fppt_w));
                ui.add(Slider::new(&mut self.fppt_w, min_w..=max_w).step(1.0).width(slider_w));
                if ui.prominent_button("Apply TDP Limits").clicked() {
                    ctx.client.call_rpc(
                        "tuning.set_tdp",
                        json!({
                            "spl_watts": self.spl_w.round() as u32,
                            "sppt_watts": self.sppt_w.round() as u32,
                            "fppt_watts": self.fppt_w.round() as u32,
                        }),
                        Some(format!(
                            "TDP -> {:.0}/{:.0}/{:.0}W",
                            self.spl_w, self.sppt_w, self.fppt_w
                        )),
                        true,
                    );
                }
            }

            if ctx.snap.has_capability("apu_smu") {
                let smu_ok = tuning
                    .and_then(|v| v.get("smu_connected").and_then(|x| x.as_bool()))
                    .unwrap_or(false);
                let smu_label = tuning
                    .and_then(|v| v.get("smu_status").and_then(|x| x.as_str()))
                    .unwrap_or("Unavailable");
                let smu_info = tuning
                    .and_then(|v| v.get("smu_info").and_then(|x| x.as_str()))
                    .unwrap_or("");
                ui.separator();
                ui.horizontal(|ui| {
                    ui.subheading("APU Curve Optimizer & Thermal Cap");
                    ui.space(6.0);
                    badge_pill(
                        ui,
                        smu_label,
                        if smu_ok {
                            Color::hex(0x34D399)
                        } else {
                            Color::hex(0xFBBF24)
                        },
                    );
                });
                if !smu_info.is_empty() {
                    ui.caption(smu_info);
                }
                if let Some(pm) = tuning.and_then(|v| v.get("pm_table")).filter(|v| !v.is_null()) {
                    let stapm = pm.get("stapm_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let fast = pm.get("fast_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let slow = pm.get("slow_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let sock = pm.get("socket_power_w").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let tctl = pm.get("tctl_temp_c").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    ui.caption(&format!(
                        "PM Table: Socket {sock:.1}W  •  STAPM {stapm:.0}W / Slow {slow:.0}W / Fast {fast:.0}W  •  Tctl {tctl:.1}°C"
                    ));
                }
                ui.toggle(&mut self.apu_smu_apply, "Apply SMU tuning with profile");
                ui.label(&format!("CPU Undervolt: {:.0}", self.apu_co_cpu));
                ui.add(
                    Slider::new(&mut self.apu_co_cpu, -40.0..=0.0)
                        .step(1.0)
                        .width(slider_w),
                );
                ui.label(&format!("iGPU Undervolt: {:.0}", self.apu_co_igpu));
                ui.add(
                    Slider::new(&mut self.apu_co_igpu, -30.0..=0.0)
                        .step(1.0)
                        .width(slider_w),
                );
                ui.label(&format!("Temp Limit: {:.0}°C", self.apu_temp_limit));
                ui.add(
                    Slider::new(&mut self.apu_temp_limit, 60.0..=95.0)
                        .step(1.0)
                        .width(slider_w),
                );
                ui.horizontal_wrap(|ui| {
                    if ui.prominent_button("Apply SMU Tuning").clicked() {
                        ctx.client.call_rpc(
                            "tuning.set_smu",
                            json!({
                                "apply_smu": self.apu_smu_apply,
                                "cpu_undervolt": self.apu_co_cpu.round() as i32,
                                "igpu_undervolt": self.apu_co_igpu.round() as i32,
                                "cpu_temp_limit": self.apu_temp_limit.round() as u32,
                            }),
                            Some("SMU tuning applied".into()),
                            true,
                        );
                    }
                    if !smu_ok && ui.button("Reconnect SMU").clicked() {
                        ctx.client.call_rpc(
                            "tuning.smu_reconnect",
                            json!({}),
                            Some("SMU reconnect attempted".into()),
                            true,
                        );
                    }
                });
            }

            if ctx.snap.has_capability("fan_curves") {
                ui.separator();
                ui.horizontal_wrap(|ui| {
                    if ui
                        .button(if self.show_fan_editor {
                            "Hide 8-Pt Fan Curve"
                        } else {
                            "8-Pt Fan Curve Editor"
                        })
                        .clicked()
                    {
                        self.show_fan_editor = !self.show_fan_editor;
                    }
                });
                if self.show_fan_editor {
                    let is_ally = ctx.snap.has_capability("tdp_ppt");
                    let is_z13 = ctx.snap.has_capability("apu_tdp");
                    let fan_opts: &[(&str, &str)] = if is_ally || is_z13 {
                        &[("cpu", "CPU Fan"), ("gpu", "GPU Fan")]
                    } else {
                        &[("cpu", "CPU Fan"), ("chassis", "Chassis Fan"), ("aio", "AIO Pump")]
                    };
                    if self.fan_curve_idx >= fan_opts.len() {
                        self.fan_curve_idx = 0;
                    }
                    let (fan_key, _) = fan_opts[self.fan_curve_idx];
                    if self.fan_synced_key != fan_key {
                        if let Some(cv) = tuning
                            .and_then(|t| t.pointer(&format!("/fan_curves/{fan_key}")))
                            .or_else(|| tuning.and_then(|t| t.pointer(&format!("/profile/{fan_key}_fan"))))
                            && let (Some(ts), Some(ds)) = (
                                cv.get("temps").and_then(|v| v.as_array()),
                                cv.get("speeds").or_else(|| cv.get("duties")).and_then(|v| v.as_array()),
                            )
                        {
                            for i in 0..8 {
                                self.fan_temps[i] = ts.get(i).and_then(|x| x.as_u64()).unwrap_or(30 + i as u64 * 7) as u8;
                                self.fan_duties[i] = ds.get(i).and_then(|x| x.as_u64()).unwrap_or(20 + i as u64 * 10) as u8;
                            }
                        } else {
                            self.fan_temps = [30, 40, 50, 60, 68, 75, 82, 90];
                            self.fan_duties = [20, 28, 38, 50, 65, 80, 92, 100];
                        }
                        self.fan_synced_key = fan_key.to_string();
                    }
                    ui.horizontal_wrap(|ui| {
                        for (idx, (_, lbl)) in fan_opts.iter().enumerate() {
                            let btn = if self.fan_curve_idx == idx {
                                ui.prominent_button(lbl)
                            } else {
                                ui.button(lbl)
                            };
                            if btn.clicked() {
                                self.fan_curve_idx = idx;
                                self.fan_synced_key.clear();
                            }
                        }
                    });
                    ui.horizontal_wrap(|ui| {
                        for (lbl, duties) in [
                            ("Quiet", [15u8, 20, 28, 36, 48, 62, 78, 95]),
                            ("Balanced", [20u8, 28, 38, 50, 64, 78, 90, 100]),
                            ("Aggressive", [30u8, 40, 52, 66, 78, 88, 96, 100]),
                        ] {
                            if ui.button(lbl).clicked() {
                                self.fan_duties = duties;
                            }
                        }
                        if ui.button("-5%").clicked() {
                            for d in &mut self.fan_duties {
                                *d = d.saturating_sub(5);
                            }
                        }
                        if ui.button("+5%").clicked() {
                            for d in &mut self.fan_duties {
                                *d = (*d + 5).min(100);
                            }
                        }
                    });
                    let pts: String = (0..8)
                        .map(|i| format!("{}°:{}%", self.fan_temps[i], self.fan_duties[i]))
                        .collect::<Vec<_>>()
                        .join("  ");
                    ui.caption(&pts);
                    ui.horizontal_wrap(|ui| {
                        if ui.prominent_button("Apply Fan Curve").clicked() {
                            let payload = if is_ally {
                                json!({
                                    "fan": if fan_key == "gpu" { 2 } else { 1 },
                                    "curve": { "temps": self.fan_temps, "duties": self.fan_duties },
                                    "enable": true,
                                })
                            } else {
                                json!({
                                    "fan": fan_key,
                                    "curve": { "temps": self.fan_temps, "speeds": self.fan_duties },
                                    "apply": true,
                                })
                            };
                            ctx.client.call_rpc(
                                "tuning.set_fan_curve",
                                payload,
                                Some(format!("Applied {fan_key} 8-pt fan curve")),
                                true,
                            );
                        }
                        if ui.button("Restore Factory").clicked() {
                            ctx.client.call_rpc(
                                "tuning.restore_fans",
                                json!({}),
                                Some("Factory fan curves restored".into()),
                                true,
                            );
                        }
                    });
                }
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
            ui.horizontal_wrap(|ui| {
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

    fn render_portable_tile(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let tuning = ctx.snap.rpc("tuning.status");
        let tel = ctx.snap.rpc("telemetry.snapshot");
        let has_bat = ctx.snap.has_capability("battery_limit");
        let has_gpu_mode = ctx.snap.has_capability("gpu_mode");
        let has_vram = ctx.snap.has_capability("vram_alloc");
        let slider_w = ctx.display.slider_width(ui.available_width());

        ui.heading("Portable Power & GPU");
        if has_bat {
            let bat_pct = tel
                .and_then(|t| {
                    t.pointer("/battery/percent")
                        .or_else(|| t.pointer("/battery/capacity_pct"))
                        .and_then(|v| v.as_u64())
                })
                .unwrap_or(0);
            let full_once = tuning
                .and_then(|t| t.get("charge_full_once").and_then(|v| v.as_bool()))
                .unwrap_or(false);
            let src = tel
                .and_then(|t| t.get("power_source_label").and_then(|v| v.as_str()))
                .unwrap_or("DC");
            ui.horizontal_wrap(|ui| {
                ui.secondary(&format!("Battery: {bat_pct}%"));
                ui.space(6.0);
                badge_pill(ui, src, ui.ctx.theme.accent);
            });
            ui.label(&format!("Charge Limit Cap: {:.0}%", self.charge_limit_pct));
            ui.add(
                Slider::new(&mut self.charge_limit_pct, 40.0..=100.0)
                    .step(5.0)
                    .width(slider_w),
            );
            ui.horizontal_wrap(|ui| {
                if ui.prominent_button("Apply Charge Cap").clicked() {
                    ctx.client.call_rpc(
                        "tuning.set_battery_limit",
                        json!({ "limit": self.charge_limit_pct.round() as u8, "charge_full_once": false }),
                        Some(format!("Charge cap -> {:.0}%", self.charge_limit_pct)),
                        true,
                    );
                }
                if ui
                    .button(if full_once {
                        "Cancel 100% Once"
                    } else {
                        "Charge 100% Once"
                    })
                    .clicked()
                {
                    ctx.client.call_rpc(
                        "tuning.set_battery_limit",
                        json!({ "charge_full_once": !full_once }),
                        Some(if full_once {
                            "Charge cap restored".into()
                        } else {
                            "Charging to 100% once".into()
                        }),
                        true,
                    );
                }
            });
        }

        if has_gpu_mode {
            let cur_gpu = tuning
                .and_then(|t| t.get("gpu_mode").and_then(|v| v.as_str()))
                .unwrap_or("standard");
            let eco_supported = tuning
                .and_then(|t| t.get("gpu_eco_supported").and_then(|v| v.as_bool()))
                .unwrap_or(false);
            ui.separator();
            ui.horizontal_wrap(|ui| {
                ui.caption(if eco_supported {
                    "GPU Mode:"
                } else {
                    "GPU Mode (Unified APU):"
                });
                for (key, lbl) in [
                    ("eco", "Eco"),
                    ("standard", "Standard"),
                    ("optimized", "Optimized"),
                ] {
                    let btn = if cur_gpu.eq_ignore_ascii_case(key) {
                        ui.prominent_button(lbl)
                    } else {
                        ui.button(lbl)
                    };
                    if btn.clicked() {
                        ctx.client.call_rpc(
                            "tuning.set_gpu_mode",
                            json!({ "mode": key }),
                            Some(format!("GPU mode -> {lbl}")),
                            true,
                        );
                    }
                }
            });
        }

        if has_vram
            && let Some(opts) = tuning
                .and_then(|t| t.pointer("/vram_config/options").and_then(|v| v.as_array()))
            && !opts.is_empty()
        {
            let labels: Vec<String> = opts
                .iter()
                .filter_map(|o| o.get(1).and_then(|s| s.as_str()).map(|s| s.to_string()))
                .collect();
            let label_refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
            if self.vram_idx >= label_refs.len() {
                self.vram_idx = 0;
            }
            ui.separator();
                ui.horizontal_wrap(|ui| {
                    ui.caption("Unified VRAM:");
                    ComboBox::new(&mut self.vram_idx, &label_refs)
                        .width(120.0)
                        .show(ui);
                    if ui.button("Apply (Reboot)").clicked()
                        && let Some(raw_val) = opts
                            .get(self.vram_idx)
                            .and_then(|o| o.get(0).and_then(|v| v.as_u64()))
                    {
                        ctx.client.call_rpc(
                            "tuning.set_vram",
                            json!({ "raw_value": raw_val }),
                            Some("VRAM allocation queued (reboot required)".into()),
                            true,
                        );
                    }
                });
            }

        if let Some(m_bat) = tuning.and_then(|t| t.get("mode_on_battery").and_then(|v| v.as_str())) {
            let modes = ["silent", "balanced", "turbo"];
            let lbls = ["Silent", "Balanced", "Turbo"];
            let mut sep_usbc = tuning
                .and_then(|t| t.get("separate_usbc_profile").and_then(|v| v.as_bool()))
                .unwrap_or(false);
            let m_usbc = tuning.and_then(|t| t.get("mode_on_usbc").and_then(|v| v.as_str())).unwrap_or("balanced");
            let m_bar = tuning.and_then(|t| t.get("mode_on_barrel").and_then(|v| v.as_str())).unwrap_or("turbo");
            let mut i_bat = modes.iter().position(|m| m.eq_ignore_ascii_case(m_bat)).unwrap_or(0);
            let mut i_usbc = modes.iter().position(|m| m.eq_ignore_ascii_case(m_usbc)).unwrap_or(1);
            let mut i_bar = modes.iter().position(|m| m.eq_ignore_ascii_case(m_bar)).unwrap_or(2);
            ui.separator();
            ui.caption("Auto Power-Source Profiles:");
            ui.horizontal_wrap(|ui| {
                ui.caption("Bat:");
                if ComboBox::new(&mut i_bat, &lbls).width(95.0).show(ui) {
                    ctx.client.call_rpc("tuning.set_power_auto_profiles", json!({ "mode_on_battery": modes[i_bat] }), Some("Battery auto profile saved".into()), true);
                }
                ui.caption("Barrel:");
                if ComboBox::new(&mut i_bar, &lbls).width(95.0).show(ui) {
                    ctx.client.call_rpc("tuning.set_power_auto_profiles", json!({ "mode_on_barrel": modes[i_bar] }), Some("Barrel auto profile saved".into()), true);
                }
                if ui.toggle(&mut sep_usbc, "Separate USB-C").changed() {
                    ctx.client.call_rpc("tuning.set_power_auto_profiles", json!({ "separate_usbc_profile": sep_usbc }), Some("USB-C auto profile toggled".into()), true);
                }
                if sep_usbc {
                    ui.caption("USB-C:");
                    if ComboBox::new(&mut i_usbc, &lbls).width(95.0).show(ui) {
                        ctx.client.call_rpc("tuning.set_power_auto_profiles", json!({ "mode_on_usbc": modes[i_usbc] }), Some("USB-C auto profile saved".into()), true);
                    }
                }
            });
        }
    }

    fn render_ops_tile(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        let ops = ctx.snap.rpc("ops.status");
        let svcs = ctx.snap.rpc("ops.services");
        let upd = ctx.snap.rpc("ops.updates");
        let keep_awake = ops
            .and_then(|v| v.get("keep_awake").and_then(|x| x.as_bool()))
            .unwrap_or(false);
        let running_svcs = svcs
            .and_then(|v| v.get("running_count").and_then(|x| x.as_u64()))
            .or_else(|| ops.and_then(|v| v.get("services_running").and_then(|x| x.as_u64())))
            .unwrap_or(0);
        let new_upd = upd
            .and_then(|v| v.get("new_count").and_then(|x| x.as_u64()))
            .unwrap_or(0);
        let upd_loading = upd
            .and_then(|v| v.get("loading").and_then(|x| x.as_bool()))
            .unwrap_or(false);

        ui.horizontal_wrap(|ui| {
            ui.heading("System Ops & Keep-Awake");
            ui.space(8.0);
            if ctx.snap.has_capability("keep_awake") {
                badge_pill(
                    ui,
                    if keep_awake { "AWAKE" } else { "NORMAL SLEEP" },
                    if keep_awake {
                        Color::hex(0x38BDF8)
                    } else {
                        Color::gray(0.6)
                    },
                );
            }
        });
        ui.horizontal_wrap(|ui| {
            if ctx.snap.has_capability("keep_awake") {
                let lbl = if keep_awake {
                    "Disable Keep-Awake"
                } else {
                    "Enable Keep-Awake"
                };
                if ui.button(lbl).clicked() {
                    ctx.client.call_rpc(
                        "ops.keep_awake",
                        json!({ "enabled": !keep_awake }),
                        Some(format!("Keep-Awake -> {}", !keep_awake)),
                        true,
                    );
                }
            }
            if ctx.snap.has_capability("os_services") {
                let next_act = if running_svcs > 0 { "stop" } else { "start" };
                let lbl = if running_svcs > 0 {
                    format!("Stop Vendor Services ({running_svcs})")
                } else {
                    "Start Vendor Services".into()
                };
                if ui.button(&lbl).clicked() {
                    ctx.client.call_rpc(
                        "ops.toggle_asus_services",
                        json!({ "action": next_act }),
                        Some(format!("Vendor services -> {next_act}")),
                        true,
                    );
                }
            }
            if ctx.snap.has_capability("driver_updates") {
                let lbl = if upd_loading {
                    "Checking Updates…".into()
                } else if new_upd > 0 {
                    format!("Updates ({new_upd} new)")
                } else {
                    "Check Updates".into()
                };
                if ui.button(&lbl).clicked() {
                    ctx.client.call_rpc(
                        "ops.check_updates",
                        json!({}),
                        Some("Update check started".into()),
                        true,
                    );
                }
            }
            if ctx.snap.has_capability("power_suspend") && ui.button("Suspend System").clicked() {
                ctx.client.call_rpc(
                    "ops.suspend",
                    json!({}),
                    Some("Suspending system…".into()),
                    false,
                );
            }
            if ctx.snap.has_capability("logs")
                && ui
                    .button(if self.show_ops_logs {
                        "Hide Logs"
                    } else {
                        "Live Logs"
                    })
                    .clicked()
            {
                self.show_ops_logs = !self.show_ops_logs;
                if self.show_ops_logs {
                    ctx.client.call_rpc("ops.logs", json!({}), None, false);
                }
            }
        });
        if let Some(baz) = ops.and_then(|v| v.get("bazzite")).filter(|v| !v.is_null()) {
            let sess = baz.get("session_label").and_then(|x| x.as_str()).unwrap_or("Linux");
            let ver = baz.get("ostree_version").and_then(|x| x.as_str()).unwrap_or("—");
            ui.caption(&format!("Session: {sess}  •  Image: {ver}"));
        }
        if self.show_ops_logs
            && let Some(lines) = ctx
                .snap
                .rpc("ops.logs")
                .and_then(|v| v.get("lines").and_then(|x| x.as_array()))
        {
            ui.separator();
            for line in lines.iter().rev().take(12).rev() {
                if let Some(s) = line.as_str() {
                    ui.caption(s);
                }
            }
        }
    }

    fn render_oem_updates_tile(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>) {
        const ADVISOR_IDS: &[&str] = &[
            "asus_updates",
            "nvidia_updates",
            "lvfs_updates",
            "bazzite_updates",
            "macos_updates",
            "oem_updates",
        ];
        let active_ids: Vec<&'static str> = ADVISOR_IDS
            .iter()
            .copied()
            .filter(|id| ctx.snap.module_enabled(id))
            .collect();
        let mut loading = false;
        let mut pending = 0u64;
        let mut bios_pending = false;
        let mut up_to_date_cnt = 0u64;
        let mut dismissed_cnt = 0u64;
        let mut poll_h = 24u64;
        let mut last_ts = 0u64;
        let mut plat_vendor = "—".to_string();
        let mut plat_model = "—".to_string();
        let mut plat_bios = "—".to_string();
        let mut last_err: Option<String> = None;
        let mut combined_provs: Vec<(String, String)> = Vec::new();
        let mut combined_items: Vec<(&'static str, serde_json::Value)> = Vec::new();

        for aid in &active_ids {
            let method = format!("{aid}.status");
            let Some(data) = ctx.snap.rpc(&method) else {
                continue;
            };
            loading |= data.get("loading").and_then(|x| x.as_bool()).unwrap_or(false);
            pending += data.get("pending_count").and_then(|x| x.as_u64()).unwrap_or(0);
            bios_pending |= data
                .get("bios_pending")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            up_to_date_cnt += data
                .get("up_to_date_count")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            dismissed_cnt += data
                .get("dismissed_count")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            if let Some(h) = data
                .pointer("/config/poll_interval_hours")
                .and_then(|x| x.as_u64())
            {
                poll_h = h;
            }
            let ts = data
                .get("last_checked_epoch_s")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            if ts > last_ts {
                last_ts = ts;
            }
            if plat_vendor == "—"
                && let Some(v) = data.pointer("/platform/vendor").and_then(|x| x.as_str())
            {
                plat_vendor = v.to_string();
            }
            if plat_model == "—"
                && let Some(v) = data.pointer("/platform/model").and_then(|x| x.as_str())
            {
                plat_model = v.to_string();
            }
            if plat_bios == "—"
                && let Some(v) = data.pointer("/platform/bios_version").and_then(|x| x.as_str())
            {
                plat_bios = v.to_string();
            }
            if last_err.is_none()
                && let Some(e) = data.get("last_error").and_then(|x| x.as_str())
            {
                last_err = Some(e.to_string());
            }
            if let Some(provs) = data.get("providers").and_then(|x| x.as_array()) {
                for p in provs {
                    let lbl = p.get("label").and_then(|x| x.as_str()).unwrap_or(aid);
                    let st = p.get("status").and_then(|x| x.as_str()).unwrap_or("ok");
                    combined_provs.push((lbl.to_string(), st.to_string()));
                }
            }
            if let Some(items) = data.get("items").and_then(|x| x.as_array()) {
                for item in items {
                    combined_items.push((*aid, item.clone()));
                }
            }
        }

        let checked_age = if last_ts == 0 {
            "not checked yet".to_string()
        } else {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let delta = now.saturating_sub(last_ts);
            if delta < 60 {
                format!("checked {delta}s ago")
            } else if delta < 3600 {
                format!("checked {}m ago", delta / 60)
            } else {
                format!("checked {}h ago", delta / 3600)
            }
        };

        ui.horizontal_wrap(|ui| {
            ui.heading("Firmware & Driver Advisors");
            ui.space(8.0);
            if loading {
                badge_pill(ui, "Checking…", Color::hex(0x38BDF8));
            } else if pending > 0 {
                let col = if bios_pending {
                    Color::hex(0xFB7185)
                } else {
                    Color::hex(0xFBBF24)
                };
                badge_pill(ui, &format!("{pending} Update(s)"), col);
            } else if last_ts > 0 {
                badge_pill(ui, "Up to Date", Color::hex(0x34D399));
            } else {
                badge_pill(ui, "Standby", Color::gray(0.6));
            }
        });
        ui.caption(&format!(
            "{plat_vendor} {plat_model}  •  BIOS {plat_bios}  •  {checked_age}  •  every {poll_h}h"
        ));

        if !combined_provs.is_empty() {
            ui.horizontal_wrap(|ui| {
                for (lbl, st) in &combined_provs {
                    let col = match st.as_str() {
                        "ok" => Color::hex(0x34D399),
                        "error" => Color::hex(0xFB7185),
                        _ => Color::gray(0.6),
                    };
                    badge_pill(ui, lbl, col);
                    ui.space(4.0);
                }
            });
        } else if !active_ids.is_empty() {
            ui.horizontal_wrap(|ui| {
                for aid in &active_ids {
                    badge_pill(ui, aid, Color::gray(0.6));
                    ui.space(4.0);
                }
            });
        }

        for (owner_id, item) in &combined_items {
            let st = item.get("status").and_then(|x| x.as_str()).unwrap_or("");
            if st == "up_to_date" && !self.show_oem_uptodate {
                continue;
            }
            let id = item.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let cat = item
                .get("category")
                .and_then(|x| x.as_str())
                .unwrap_or("driver")
                .to_ascii_uppercase();
            let title = item.get("title").and_then(|x| x.as_str()).unwrap_or("Item");
            let inst = item
                .get("installed_version")
                .and_then(|x| x.as_str())
                .unwrap_or("—");
            let avail = item
                .get("available_version")
                .and_then(|x| x.as_str())
                .unwrap_or("—");
            let date = item.get("release_date").and_then(|x| x.as_str()).unwrap_or("");
            let dl = item
                .get("download_url")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let hint = item.get("action_hint").and_then(|x| x.as_str()).unwrap_or("");
            let cat_col = match cat.as_str() {
                "BIOS" => Color::hex(0xFB7185),
                "FIRMWARE" => Color::hex(0xFBBF24),
                "FRAMEWORK" => Color::hex(0xA78BFA),
                "OS" => Color::hex(0x38BDF8),
                _ => Color::hex(0x34D399),
            };
            ui.horizontal_wrap(|ui| {
                badge_pill(ui, &cat, cat_col);
                ui.space(4.0);
                ui.strong(title);
                ui.space(6.0);
                ui.caption(&format!("{inst} -> {avail}"));
                if !date.is_empty() {
                    ui.space(4.0);
                    ui.caption(date);
                }
                if !dl.is_empty() && ui.button("Download").clicked() {
                    let _ = hrpc_hal::open_url_in_browser(dl);
                }
                if st == "update_available" && !id.is_empty() && ui.button("Dismiss").clicked() {
                    ctx.client.call_rpc(
                        &format!("{owner_id}.dismiss"),
                        json!({ "id": id }),
                        Some("Dismissed advisory".into()),
                        true,
                    );
                }
            });
            if !hint.is_empty() && st == "update_available" {
                ui.caption(&format!("  {hint}"));
            }
        }

        if let Some(ref err) = last_err {
            ui.caption(&format!("Last error: {err}"));
        }

        ui.separator();
        ui.horizontal_wrap(|ui| {
            let chk_lbl = if loading { "Checking…" } else { "Check Now" };
            if ui.prominent_button(chk_lbl).clicked() && !loading {
                for aid in &active_ids {
                    ctx.client.call_rpc(
                        &format!("{aid}.check"),
                        json!({ "force": true }),
                        Some(format!("Update check ({aid}) started")),
                        true,
                    );
                }
            }
            if up_to_date_cnt > 0 {
                let lbl = if self.show_oem_uptodate {
                    format!("Hide Up-to-Date ({up_to_date_cnt})")
                } else {
                    format!("Show Up-to-Date ({up_to_date_cnt})")
                };
                if ui.button(&lbl).clicked() {
                    self.show_oem_uptodate = !self.show_oem_uptodate;
                }
            }
            if dismissed_cnt > 0 && ui.button(&format!("Restore Dismissed ({dismissed_cnt})")).clicked() {
                for aid in &active_ids {
                    ctx.client.call_rpc(
                        &format!("{aid}.dismiss"),
                        json!({ "clear": true }),
                        Some("Restored dismissed advisories".into()),
                        true,
                    );
                }
            }
            ui.space(6.0);
            ui.caption("Cadence:");
            for hrs in [12u64, 24, 48, 168] {
                let lbl = if hrs == 168 { "7d".into() } else { format!("{hrs}h") };
                let active = poll_h == hrs;
                let btn = if active {
                    ui.prominent_button(&lbl)
                } else {
                    ui.button(&lbl)
                };
                if btn.clicked() && !active {
                    for aid in &active_ids {
                        ctx.client.call_rpc(
                            &format!("{aid}.configure"),
                            json!({ "poll_interval_hours": hrs }),
                            Some(format!("{aid} poll cadence -> {lbl}")),
                            true,
                        );
                    }
                }
            }
        });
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

    fn poll_methods(&self, snap: &UiSnapshot) -> Vec<&'static str> {
        let mut v = Vec::new();
        if snap.module_enabled("ops") {
            v.push("ops.status");
            v.push("ops.services");
            v.push("ops.updates");
        }
        for (id, method) in [
            ("asus_updates", "asus_updates.status"),
            ("nvidia_updates", "nvidia_updates.status"),
            ("lvfs_updates", "lvfs_updates.status"),
            ("bazzite_updates", "bazzite_updates.status"),
            ("macos_updates", "macos_updates.status"),
            ("oem_updates", "oem_updates.status"),
        ] {
            if snap.module_enabled(id) {
                v.push(method);
            }
        }
        v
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
                .or_else(|| t.get("charge_limit"))
                .and_then(|v| v.as_f64())
                .unwrap_or(100.0) as f32;
            self.charge_limit_pct = if raw_lim <= 0.0 { 100.0 } else { raw_lim.clamp(40.0, 100.0) };
            self.spl_w = t
                .pointer("/profile/spl_watts")
                .or_else(|| t.pointer("/profile/spl_w"))
                .and_then(|v| v.as_f64())
                .unwrap_or(50.0) as f32;
            self.sppt_w = t
                .pointer("/profile/sppt_watts")
                .or_else(|| t.pointer("/profile/sppt_w"))
                .and_then(|v| v.as_f64())
                .unwrap_or(62.0) as f32;
            self.fppt_w = t
                .pointer("/profile/fppt_watts")
                .or_else(|| t.pointer("/profile/fppt_w"))
                .and_then(|v| v.as_f64())
                .unwrap_or(84.0) as f32;
            self.apu_smu_apply = t
                .pointer("/profile/apply_smu")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.apu_co_cpu = t
                .pointer("/profile/cpu_undervolt")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            self.apu_co_igpu = t
                .pointer("/profile/igpu_undervolt")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            self.apu_temp_limit = t
                .pointer("/profile/cpu_temp_limit")
                .and_then(|v| v.as_f64())
                .unwrap_or(95.0) as f32;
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
            self.turbo_full_const = t
                .get("turbo_full_constant")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.smu_unlock_tdp = t
                .get("smu_unlock_tdp")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.mcu_powersave = t
                .get("mcu_powersave")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.boot_sound_tog = t
                .get("boot_sound")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            self.panel_od_tog = t
                .get("panel_overdrive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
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
        if ctx.snap.has_capability("battery_limit")
            || ctx.snap.has_capability("gpu_mode")
            || ctx.snap.has_capability("vram_alloc")
        {
            specs.push(TileSpec {
                id: "portable",
                default_width_frac: 0.5,
                min_width_pt: 300.0,
            });
        }
        if ctx.snap.has_module("ops")
            && ctx.snap.module_enabled("ops")
            && (ctx.snap.has_capability("keep_awake")
                || ctx.snap.has_capability("os_services")
                || ctx.snap.has_capability("driver_updates")
                || ctx.snap.has_capability("power_suspend")
                || ctx.snap.has_capability("bazzite_system"))
        {
            specs.push(TileSpec {
                id: "ops",
                default_width_frac: 0.5,
                min_width_pt: 280.0,
            });
        }
        if ["asus_updates", "nvidia_updates", "lvfs_updates", "bazzite_updates", "macos_updates", "oem_updates"]
            .iter()
            .any(|id| ctx.snap.module_enabled(id))
        {
            specs.push(TileSpec {
                id: "oem_updates",
                default_width_frac: 1.0,
                min_width_pt: 340.0,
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
            "portable" => self.render_portable_tile(ui, ctx),
            "ops" => self.render_ops_tile(ui, ctx),
            "oem_updates" => self.render_oem_updates_tile(ui, ctx),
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
                    } else if let Some(pressure) = tel
                        .pointer("/thermal/pressure_label")
                        .and_then(|v| v.as_str())
                    {
                        ui.caption(&format!("Thermal Pressure: {pressure}"));
                    } else {
                        ui.caption("Core Voltage: —");
                    }
                    if let (Some(used), Some(total)) = (
                        tel.pointer("/memory/used_mb").and_then(|v| v.as_u64()),
                        tel.pointer("/memory/total_mb").and_then(|v| v.as_u64()),
                    ) && total > 0
                    {
                        ui.caption(&format!(
                            "RAM: {:.1} / {:.1} GB",
                            used as f64 / 1024.0,
                            total as f64 / 1024.0
                        ));
                        ui.progress((used as f32 / total as f32).clamp(0.0, 1.0));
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
                        .or_else(|| bat.get("percent"))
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
