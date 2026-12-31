//! Pluggable UI panel registry driven dynamically by node modules & capabilities.

pub mod ai;
pub mod control;
pub mod fleet;
pub mod glass;
pub mod lmrunner;
pub mod modules;
pub mod peripherals;
pub mod surfaces;

use crate::client::{ClientHandle, UiSnapshot};
use crate::config::{DisplayMetrics, EffectiveFormFactor, UiGlassConfig};
use crate::platform::PlatformCapabilities;
use rust_glass::prelude::*;

pub struct PanelContext<'a> {
    pub snap: &'a UiSnapshot,
    pub cfg: &'a mut UiGlassConfig,
    pub client: &'a ClientHandle,
    pub form: EffectiveFormFactor,
    pub display: DisplayMetrics,
    pub platform_caps: PlatformCapabilities,
    pub config_dirty: &'a mut bool,
}

pub trait GlassPanel {
    fn id(&self) -> &'static str;
    fn title(&self) -> &'static str;
    fn icon(&self) -> Icon;
    fn is_available(&self, snap: &UiSnapshot) -> bool;
    fn poll_methods(&self, _snap: &UiSnapshot) -> Vec<&'static str> {
        Vec::new()
    }
    fn fast_poll_method(&self, _snap: &UiSnapshot) -> Option<&'static str> {
        None
    }
    fn manages_own_scroll(&self) -> bool {
        false
    }
    fn render(&mut self, ui: &mut Ui, ctx: &mut PanelContext<'_>);
}

pub struct PanelRegistry {
    panels: Vec<Box<dyn GlassPanel>>,
}

impl PanelRegistry {
    pub fn default_panels() -> Self {
        Self {
            panels: vec![
                Box::new(control::ControlPanel::default()),
                Box::new(modules::ModulesPanel::default()),
                Box::new(surfaces::SurfacesPanel::default()),
                Box::new(peripherals::PeripheralsPanel::default()),
                Box::new(ai::AiPanel::default()),
                Box::new(lmrunner::LmRunnerPanel::default()),
                Box::new(fleet::FleetPanel),
                Box::new(glass::GlassSettingsPanel),
            ],
        }
    }

    pub fn visible_indices(&self, snap: &UiSnapshot) -> Vec<usize> {
        self.panels
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_available(snap))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn tab_items(&self, visible: &[usize]) -> Vec<(Icon, &'static str)> {
        visible
            .iter()
            .map(|&i| (self.panels[i].icon(), self.panels[i].title()))
            .collect()
    }

    #[cfg(test)]
    pub fn get(&self, idx: usize) -> Option<&dyn GlassPanel> {
        self.panels.get(idx).map(|b| &**b)
    }

    pub fn get_mut(&mut self, idx: usize) -> Option<&mut dyn GlassPanel> {
        match self.panels.get_mut(idx) {
            Some(b) => Some(&mut **b),
            None => None,
        }
    }

    pub fn index_by_id(&self, visible: &[usize], id: &str) -> Option<usize> {
        visible
            .iter()
            .position(|&panel_idx| self.panels[panel_idx].id().eq_ignore_ascii_case(id))
    }
}

pub fn badge_pill(ui: &mut Ui, label: &str, color: Color) {
    let st = TextStyle::new(11.0).weight(Weight::Semibold);
    let layout = ui.layout_text(label, &st);
    let r = ui.allocate(layout.size + vec2(16.0, 6.0));
    let mut p = ui.painter();
    p.fill(r, Corner::Capsule, color.alpha(0.18));
    p.stroke(r, Corner::Capsule, 1.0, color.alpha(0.55));
    p.text_centered(r, &layout, color, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_proto::{ModuleState, ModuleStatus};

    fn fake_module(id: &str, caps: &[&str]) -> ModuleStatus {
        ModuleStatus {
            id: id.into(),
            name: id.into(),
            category: "Test".into(),
            version: "0.1.0".into(),
            description: String::new(),
            enabled: true,
            state: ModuleState::Active,
            exclusive_hardware: false,
            capabilities: caps.iter().map(|s| s.to_string()).collect(),
            last_error: None,
        }
    }

    #[test]
    fn minimal_node_hides_absent_capability_panels() {
        let reg = PanelRegistry::default_panels();
        let snap = UiSnapshot {
            online: true,
            modules: vec![fake_module("power", &["wall_estimate"])],
            ..Default::default()
        };
        let vis = reg.visible_indices(&snap);
        let ids: Vec<_> = vis.iter().map(|&i| reg.panels[i].id()).collect();
        assert_eq!(ids, vec!["control", "modules", "fleet", "glass"]);
    }

    #[test]
    fn full_node_exposes_all_matching_capability_panels() {
        let reg = PanelRegistry::default_panels();
        let snap = UiSnapshot {
            online: true,
            modules: vec![
                fake_module("power", &["wall_estimate"]),
                fake_module("surfaces", &["pixel_matrix", "aura_rgb"]),
                fake_module("peripherals", &["controller_roster"]),
                fake_module("ai", &["comfyui"]),
            ],
            ..Default::default()
        };
        let vis = reg.visible_indices(&snap);
        let ids: Vec<_> = vis.iter().map(|&i| reg.panels[i].id()).collect();
        assert_eq!(
            ids,
            vec![
                "control",
                "modules",
                "surfaces",
                "peripherals",
                "ai",
                "fleet",
                "glass"
            ]
        );
    }

    #[test]
    fn secondary_intel_nvidia_node_hides_x3d_ryuo_and_disabled_ai() {
        let reg = PanelRegistry::default_panels();
        let mut disabled_ai = fake_module("ai", &["comfyui"]);
        disabled_ai.enabled = false;
        disabled_ai.state = ModuleState::Stopped;

        let snap = UiSnapshot {
            online: true,
            modules: vec![
                fake_module("telemetry", &["sensors", "cpu_temp", "cpu_util", "gpu_nvml"]),
                fake_module("power", &["wall_estimate", "topology_config", "session_kwh"]),
                fake_module(
                    "tuning",
                    &[
                        "profiles",
                        "gpu_power_limit",
                        "thermal_envelope",
                        "rapl_power_cap",
                        "tcc_temp_cap",
                        "pstate_cap",
                    ],
                ),
                fake_module("ops", &["os_services", "wol_target", "logs"]),
                fake_module("assets", &["vault_mirror", "synced_vaults"]),
                fake_module("library", &["library_client", "save_sync_client"]),
                disabled_ai,
            ],
            ..Default::default()
        };
        let vis = reg.visible_indices(&snap);
        let ids: Vec<_> = vis.iter().map(|&i| reg.panels[i].id()).collect();
        assert_eq!(ids, vec!["control", "modules", "fleet", "glass"]);
        assert!(snap.has_capability("thermal_envelope"));
        assert!(snap.has_capability("rapl_power_cap"));
        assert!(snap.has_capability("tcc_temp_cap"));
        assert!(snap.has_capability("pstate_cap"));
        assert!(!snap.has_capability("amd_smu"));
        assert!(!snap.has_capability("fan_curves"));
        assert!(!snap.has_capability("fan_override_max"));
        assert!(!snap.has_capability("fan_pwm_experimental"));
    }

    #[test]
    fn portable_ai_director_node_exposes_expected_panels() {
        let reg = PanelRegistry::default_panels();
        let snap = UiSnapshot {
            online: true,
            modules: vec![
                fake_module("power", &["wall_estimate"]),
                fake_module("tuning", &["apu_tdp", "battery_limit", "gpu_mode"]),
                fake_module("surfaces", &["keyboard_rgb", "rear_rgb"]),
                fake_module("av", &["display_hz", "display_overdrive"]),
                fake_module("ai", &["comfyui"]),
                fake_module("lmrunner", &["lmrunner", "openai_compat"]),
            ],
            ..Default::default()
        };
        let vis = reg.visible_indices(&snap);
        let ids: Vec<_> = vis.iter().map(|&i| reg.panels[i].id()).collect();
        assert_eq!(
            ids,
            vec![
                "control",
                "modules",
                "surfaces",
                "peripherals",
                "ai",
                "lmrunner",
                "fleet",
                "glass"
            ]
        );
    }

    #[test]
    fn apple_silicon_macos_node_hides_windows_handheld_and_ryuo_panels() {
        let reg = PanelRegistry::default_panels();
        let mut disabled_ai = fake_module("ai", &["comfyui"]);
        disabled_ai.enabled = false;
        disabled_ai.state = ModuleState::Stopped;
        let mut disabled_lm = fake_module("lmrunner", &["lmrunner"]);
        disabled_lm.enabled = false;
        disabled_lm.state = ModuleState::Stopped;

        let snap = UiSnapshot {
            online: true,
            modules: vec![
                fake_module(
                    "telemetry",
                    &[
                        "sensors",
                        "cpu_temp",
                        "cpu_util",
                        "memory",
                        "thermal_pressure",
                        "gpu_metal",
                        "apple_silicon",
                    ],
                ),
                fake_module("power", &["wall_estimate", "topology_config", "session_kwh"]),
                fake_module("assets", &["vault_mirror", "synced_vaults"]),
                fake_module("ops", &["launchd", "keep_awake", "audio_devices", "logs"]),
                disabled_ai,
                disabled_lm,
            ],
            ..Default::default()
        };
        let vis = reg.visible_indices(&snap);
        let ids: Vec<_> = vis.iter().map(|&i| reg.panels[i].id()).collect();
        assert_eq!(ids, vec!["control", "modules", "lmrunner", "fleet", "glass"]);
        assert!(snap.has_capability("gpu_metal"));
        assert!(snap.has_capability("apple_silicon"));
        assert!(!snap.has_capability("amd_smu"));
        assert!(!snap.has_capability("pixel_matrix"));
        assert!(!snap.has_capability("aura_rgb"));
        assert!(!snap.has_capability("os_services"));
    }
}
