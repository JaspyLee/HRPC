//! Embedded ultra-light Liquid Glass Web UI for HRPC (zero external CDN dependencies).

pub const HUB_HTML: &str = include_str!("../web/hub.html");
pub const WELCOME_HTML: &str = include_str!("../web/welcome.html");
pub const INDEX_HTML: &str = include_str!("../web/index.html");
pub const MODELS_STUDIO_HTML: &str = include_str!("../web/models_studio.html");
pub const MODULES_STUDIO_HTML: &str = include_str!("../web/modules_studio.html");
pub const SETUP_HTML: &str = include_str!("../web/setup.html");
pub const MESH_HTML: &str = include_str!("../web/mesh.html");
pub const GAMES_LIBRARY_HTML: &str = include_str!("../web/games_library.html");
pub const DROP_PORTAL_HTML: &str = include_str!("../web/drop_portal.html");

pub fn module_hero_webp(id: &str) -> Option<&'static [u8]> {
    let clean = id.trim().trim_end_matches(".webp");
    match clean {
        "telemetry" => Some(include_bytes!("../web/module_heroes/telemetry.webp")),
        "tuning" => Some(include_bytes!("../web/module_heroes/tuning.webp")),
        "surfaces" => Some(include_bytes!("../web/module_heroes/surfaces.webp")),
        "peripherals" => Some(include_bytes!("../web/module_heroes/peripherals.webp")),
        "av" => Some(include_bytes!("../web/module_heroes/av.webp")),
        "asus_updates" => Some(include_bytes!("../web/module_heroes/asus_updates.webp")),
        "nvidia_updates" => Some(include_bytes!("../web/module_heroes/nvidia_updates.webp")),
        "energy" => Some(include_bytes!("../web/module_heroes/energy.webp")),
        "lora_mesh" => Some(include_bytes!("../web/module_heroes/lora_mesh.webp")),
        "gpio_bridge" => Some(include_bytes!("../web/module_heroes/gpio_bridge.webp")),
        "ble_beacon" => Some(include_bytes!("../web/module_heroes/ble_beacon.webp")),
        "ops" => Some(include_bytes!("../web/module_heroes/ops.webp")),
        "lvfs_updates" => Some(include_bytes!("../web/module_heroes/lvfs_updates.webp")),
        "bazzite_updates" => Some(include_bytes!("../web/module_heroes/bazzite_updates.webp")),
        "macos_updates" => Some(include_bytes!("../web/module_heroes/macos_updates.webp")),
        "ds_bt_mic" => Some(include_bytes!("../web/module_heroes/ds_bt_mic.webp")),
        "macos_ai" => Some(include_bytes!("../web/module_heroes/macos_ai.webp")),
        "mac_gaming" => Some(include_bytes!("../web/module_heroes/mac_gaming.webp")),
        "wake_broker" => Some(include_bytes!("../web/module_heroes/wake_broker.webp")),
        "net_sentinel" => Some(include_bytes!("../web/module_heroes/net_sentinel.webp")),
        "power" => Some(include_bytes!("../web/module_heroes/power.webp")),
        "compute" => Some(include_bytes!("../web/module_heroes/compute.webp")),
        "wire" => Some(include_bytes!("../web/module_heroes/wire.webp")),
        "update" => Some(include_bytes!("../web/module_heroes/update.webp")),
        "ai" => Some(include_bytes!("../web/module_heroes/ai.webp")),
        "lmrunner" => Some(include_bytes!("../web/module_heroes/lmrunner.webp")),
        "library" => Some(include_bytes!("../web/module_heroes/library.webp")),
        "assets" => Some(include_bytes!("../web/module_heroes/assets.webp")),
        "fleet_beacon" => Some(include_bytes!("../web/module_heroes/fleet_beacon.webp")),
        "mesh_clipboard" => Some(include_bytes!("../web/module_heroes/mesh_clipboard.webp")),
        "fleet_scenes" => Some(include_bytes!("../web/module_heroes/fleet_scenes.webp")),
        "ambient_aura" => Some(include_bytes!("../web/module_heroes/ambient_aura.webp")),
        "power_orchestrator" => Some(include_bytes!("../web/module_heroes/power_orchestrator.webp")),
        "ai_router" => Some(include_bytes!("../web/module_heroes/ai_router.webp")),
        "play_continuum" => Some(include_bytes!("../web/module_heroes/play_continuum.webp")),
        "capture_studio" => Some(include_bytes!("../web/module_heroes/capture_studio.webp")),
        "fleet_historian" => Some(include_bytes!("../web/module_heroes/fleet_historian.webp")),
        "fleet_doctor" => Some(include_bytes!("../web/module_heroes/fleet_doctor.webp")),
        "voice_desk" => Some(include_bytes!("../web/module_heroes/voice_desk.webp")),
        _ => None,
    }
}
