//! HRPC Ecosystem Suite (`hrpc-mod-ecosystem`).
//!
//! Ten independent, generically named, single-purpose cooperative fleet modules:
//! - `mesh_clipboard`     — Universal Fleet Clipboard & Intent Drop
//! - `fleet_scenes`       — Choreographed Fleet Scenes & One-Tap Rituals
//! - `ambient_aura`       — Ambient Room Presence & Peripheral Feedback
//! - `power_orchestrator` — Wake-on-Intent, Auto-Sleep & Circuit Governor
//! - `ai_router`          — Unified Tiered AI Router & Async Render Spool
//! - `play_continuum`     — One-Tap Game Handoff & Auto-Stream Broker
//! - `capture_studio`     — Fleet Screenshot, Clip & Creative Vault
//! - `fleet_historian`    — Fleet Journal, Power Ledger & Daily Digest
//! - `fleet_doctor`       — Self-Healing Watchdog & Drift Guard
//! - `voice_desk`         — Local Push-to-Talk Voice Companion

pub mod ai_router;
pub mod ambient_aura;
pub mod capture_studio;
pub mod ctx;
pub mod fleet_doctor;
pub mod fleet_historian;
pub mod fleet_scenes;
pub mod mesh_clipboard;
pub mod play_continuum;
pub mod power_orchestrator;
pub mod voice_desk;

pub use ai_router::AiRouterModule;
pub use ambient_aura::AmbientAuraModule;
pub use capture_studio::CaptureStudioModule;
pub use ctx::EcosystemContext;
pub use fleet_doctor::FleetDoctorModule;
pub use fleet_historian::FleetHistorianModule;
pub use fleet_scenes::FleetScenesModule;
pub use mesh_clipboard::MeshClipboardModule;
pub use play_continuum::PlayContinuumModule;
pub use power_orchestrator::PowerOrchestratorModule;
pub use voice_desk::VoiceDeskModule;

use hrpc_core::{HrpcConfig, ModuleManager};
use std::sync::Arc;

pub const ECOSYSTEM_MODULE_IDS: &[&str] = &[
    "mesh_clipboard",
    "fleet_scenes",
    "ambient_aura",
    "power_orchestrator",
    "ai_router",
    "play_continuum",
    "capture_studio",
    "fleet_historian",
    "fleet_doctor",
    "voice_desk",
];

#[derive(Clone)]
pub struct EcosystemHandles {
    pub mesh_clipboard: Arc<MeshClipboardModule>,
    pub fleet_scenes: Arc<FleetScenesModule>,
    pub ambient_aura: Arc<AmbientAuraModule>,
    pub power_orchestrator: Arc<PowerOrchestratorModule>,
    pub ai_router: Arc<AiRouterModule>,
    pub play_continuum: Arc<PlayContinuumModule>,
    pub capture_studio: Arc<CaptureStudioModule>,
    pub fleet_historian: Arc<FleetHistorianModule>,
    pub fleet_doctor: Arc<FleetDoctorModule>,
    pub voice_desk: Arc<VoiceDeskModule>,
}

/// Registers all 10 ecosystem modules unless individually disabled in `hrpc.toml`.
pub fn register_ecosystem_modules(
    cfg: &HrpcConfig,
    ctx: EcosystemContext,
    modules: &Arc<ModuleManager>,
) -> EcosystemHandles {
    let en = |id: &str| cfg.module_enabled(id).unwrap_or(true);
    let handles = EcosystemHandles {
        mesh_clipboard: MeshClipboardModule::new(ctx.clone()),
        fleet_scenes: FleetScenesModule::new(ctx.clone()),
        ambient_aura: AmbientAuraModule::new(ctx.clone()),
        power_orchestrator: PowerOrchestratorModule::new(ctx.clone()),
        ai_router: AiRouterModule::new(ctx.clone()),
        play_continuum: PlayContinuumModule::new(ctx.clone()),
        capture_studio: CaptureStudioModule::new(ctx.clone()),
        fleet_historian: FleetHistorianModule::new(ctx.clone()),
        fleet_doctor: FleetDoctorModule::new(ctx.clone()),
        voice_desk: VoiceDeskModule::new(ctx),
    };
    modules.register(handles.mesh_clipboard.clone(), en("mesh_clipboard"));
    modules.register(handles.fleet_scenes.clone(), en("fleet_scenes"));
    modules.register(handles.ambient_aura.clone(), en("ambient_aura"));
    modules.register(handles.power_orchestrator.clone(), en("power_orchestrator"));
    modules.register(handles.ai_router.clone(), en("ai_router"));
    modules.register(handles.play_continuum.clone(), en("play_continuum"));
    modules.register(handles.capture_studio.clone(), en("capture_studio"));
    modules.register(handles.fleet_historian.clone(), en("fleet_historian"));
    modules.register(handles.fleet_doctor.clone(), en("fleet_doctor"));
    modules.register(handles.voice_desk.clone(), en("voice_desk"));
    handles
}

pub fn start_ecosystem_background_tasks(handles: &EcosystemHandles) {
    handles.fleet_historian.start_background_sampler();
}
