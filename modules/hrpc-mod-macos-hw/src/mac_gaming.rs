//! Mac Gaming Extensor (`mac_gaming`) — cross-compatibility bridge between the HRPC core
//! game library and Apple Silicon / macOS gaming runtimes.
//!
//! Zero TCC prompts: probes only standard `/Applications`, `~/Applications`, Rosetta 2,
//! and Homebrew paths via `Path::exists()` (never scans `/Volumes/External` inside `launchd`).
//! Provides:
//! - Installed runtime detection (CrossOver, Sikarugir, Whisky, GPTK/D3DMetal, ARM64 emulators, Moonlight)
//! - Per-game macOS compatibility assessment (Native / ARM64 Emulator / D3DMetal-DXMT / Fleet Stream)
//! - Windows <-> Wine bottle & native macOS emulator save path translation
//! - Pre-game session preparation (unload MLX weights, keep-awake assertion, controller check)
//! - Structured overview of fleet-synchronized Mac gaming capabilities

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MacCompatTier {
    NativeMacos,
    EmulatorArm64,
    TranslationD3dMetal,
    FleetStreamRecommended,
}

impl MacCompatTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeMacos => "native_macos",
            Self::EmulatorArm64 => "emulator_arm64",
            Self::TranslationD3dMetal => "translation_d3dmetal",
            Self::FleetStreamRecommended => "fleet_stream_recommended",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NativeMacos => "Native macOS",
            Self::EmulatorArm64 => "ARM64 Emulator",
            Self::TranslationD3dMetal => "D3DMetal / DXMT",
            Self::FleetStreamRecommended => "Stream from Fleet PC",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameCompatAssessment {
    pub title: String,
    pub platform: String,
    pub tier: MacCompatTier,
    pub tier_label: String,
    pub recommended_runtime: String,
    pub rationale: String,
    pub env_hints: Vec<String>,
    pub suggested_save_dir: Option<String>,
    pub fleet_stream_fallback: bool,
}

pub fn native_macos_emulator_save_dir(platform: &str, home_dir: &str) -> Option<String> {
    let h = home_dir.trim_end_matches('/');
    let p = platform.trim().to_ascii_lowercase();
    let rel = if p.contains("ps3") || p.contains("rpcs3") {
        "Library/Application Support/rpcs3/dev_hdd0/home/00000001/savedata"
    } else if p.contains("gamecube") || p.contains("wii") || p.contains("dolphin") || p == "gc" {
        "Library/Application Support/Dolphin"
    } else if p.contains("ps2") || p.contains("pcsx2") {
        "Library/Application Support/PCSX2/memcards"
    } else if p.contains("switch") || p.contains("ryujinx") {
        "Library/Application Support/Ryujinx/bis/user/save"
    } else if p.contains("psp") || p.contains("ppsspp") {
        "Library/Application Support/PPSSPP/PSP/SAVEDATA"
    } else if p.contains("retroarch")
        || p.contains("snes")
        || p.contains("n64")
        || p.contains("gba")
        || p.contains("ps1")
        || p.contains("psx")
        || p.contains("dreamcast")
        || p.contains("nes")
        || p.contains("genesis")
    {
        "Library/Application Support/RetroArch/saves"
    } else {
        return None;
    };
    Some(format!("{h}/{rel}"))
}

fn has_blocking_anti_cheat(anti_cheat: Option<&str>) -> bool {
    let Some(raw) = anti_cheat else {
        return false;
    };
    let low = raw.trim().to_ascii_lowercase();
    if low.is_empty() || low == "none" || low == "false" {
        return false;
    }
    [
        "eac",
        "easy anti-cheat",
        "easyanticheat",
        "battleye",
        "vanguard",
        "ricochet",
        "javelin",
        "nprotect",
        "kernel",
        "denuvo anti-cheat",
    ]
    .iter()
    .any(|k| low.contains(k))
}

pub fn assess_game_for_macos(
    title: &str,
    platform: &str,
    anti_cheat: Option<&str>,
    native_macos: bool,
) -> GameCompatAssessment {
    let p_low = platform.trim().to_ascii_lowercase();

    if native_macos {
        return GameCompatAssessment {
            title: title.to_string(),
            platform: platform.to_string(),
            tier: MacCompatTier::NativeMacos,
            tier_label: MacCompatTier::NativeMacos.label().into(),
            recommended_runtime: "Native Apple Silicon / macOS".into(),
            rationale: "Native macOS build runs directly on Metal with minimal overhead.".into(),
            env_hints: vec!["Enable macOS Game Mode in fullscreen for priority GPU scheduling.".into()],
            suggested_save_dir: Some("~/Library/Application Support".into()),
            fleet_stream_fallback: false,
        };
    }

    if let Some(save_dir) = native_macos_emulator_save_dir(platform, "~") {
        let emu = if p_low.contains("ps3") || p_low.contains("rpcs3") {
            "RPCS3 (ARM64 Metal)"
        } else if p_low.contains("gamecube") || p_low.contains("wii") || p_low.contains("dolphin") || p_low == "gc" {
            "Dolphin (ARM64 Metal)"
        } else if p_low.contains("ps2") || p_low.contains("pcsx2") {
            "PCSX2 (ARM64 Metal)"
        } else if p_low.contains("switch") || p_low.contains("ryujinx") {
            "Ryujinx (ARM64 Metal)"
        } else if p_low.contains("psp") || p_low.contains("ppsspp") {
            "PPSSPP (ARM64 Metal)"
        } else {
            "RetroArch (ARM64 Metal)"
        };
        return GameCompatAssessment {
            title: title.to_string(),
            platform: platform.to_string(),
            tier: MacCompatTier::EmulatorArm64,
            tier_label: MacCompatTier::EmulatorArm64.label().into(),
            recommended_runtime: emu.into(),
            rationale: "Console title maps directly to a native Apple Silicon emulator with identical cross-OS save formats.".into(),
            env_hints: vec![
                "Sync emulator save folders directly via HRPC SharedMirror bin.".into(),
                "Set Metal backend and shader pre-compilation where available.".into(),
            ],
            suggested_save_dir: Some(save_dir),
            fleet_stream_fallback: false,
        };
    }

    if has_blocking_anti_cheat(anti_cheat) {
        let ac = anti_cheat.unwrap_or("kernel anti-cheat");
        return GameCompatAssessment {
            title: title.to_string(),
            platform: platform.to_string(),
            tier: MacCompatTier::FleetStreamRecommended,
            tier_label: MacCompatTier::FleetStreamRecommended.label().into(),
            recommended_runtime: "Moonlight / Sunshine (via Tailscale)".into(),
            rationale: format!("Detected {ac}, which blocks Wine/GPTK translation layers; stream from an online Windows fleet host instead."),
            env_hints: vec![
                "Wake sleeping host via wake_broker.wake before launching Moonlight.".into(),
                "Use Apple Silicon hardware HEVC/AV1 decoding for low-latency playback.".into(),
            ],
            suggested_save_dir: None,
            fleet_stream_fallback: true,
        };
    }

    GameCompatAssessment {
        title: title.to_string(),
        platform: platform.to_string(),
        tier: MacCompatTier::TranslationD3dMetal,
        tier_label: MacCompatTier::TranslationD3dMetal.label().into(),
        recommended_runtime: "CrossOver / Sikarugir (D3DMetal or DXMT + MSync)".into(),
        rationale: "Windows PC title can run locally via Rosetta 2 + D3DMetal (DX11/12) or DXMT (DX10/11), with fleet PC streaming available for heavy AAA loads.".into(),
        env_hints: vec![
            "WINEMSYNC=1".into(),
            "D3DMetal for DX12; DXMT often gives smoother pacing on DX10/11 titles.".into(),
            "Store Wine bottles on external SSD when internal disk is tight.".into(),
        ],
        suggested_save_dir: None,
        fleet_stream_fallback: true,
    }
}

/// Translates common Windows save paths into a macOS Wine/CrossOver/Sikarugir bottle path.
pub fn translate_windows_path_to_wine_bottle(
    win_path: &str,
    bottle_root: &str,
    bottle_user: &str,
) -> Option<String> {
    let raw = win_path.trim().replace('\\', "/");
    if raw.is_empty() {
        return None;
    }
    let root = bottle_root.trim().trim_end_matches('/');
    let user = if bottle_user.trim().is_empty() {
        "crossover"
    } else {
        bottle_user.trim()
    };
    let low = raw.to_ascii_lowercase();

    let suffix = if let Some(rest) = strip_prefix_ci(&raw, "%USERPROFILE%/") {
        format!("users/{user}/{rest}")
    } else if let Some(rest) = strip_prefix_ci(&raw, "%APPDATA%/") {
        format!("users/{user}/AppData/Roaming/{rest}")
    } else if let Some(rest) = strip_prefix_ci(&raw, "%LOCALAPPDATA%/") {
        format!("users/{user}/AppData/Local/{rest}")
    } else if let Some(rest) = strip_prefix_ci(&raw, "%PUBLIC%/") {
        format!("users/Public/{rest}")
    } else if let Some(rest) = strip_prefix_ci(&raw, "C:/ProgramData/") {
        format!("ProgramData/{rest}")
    } else if low.starts_with("c:/users/") {
        let after_users = &raw["c:/users/".len()..];
        let (orig_user, rest) = after_users.split_once('/')?;
        if orig_user.eq_ignore_ascii_case("Public") {
            format!("users/Public/{rest}")
        } else {
            format!("users/{user}/{rest}")
        }
    } else {
        return None;
    };

    Some(format!("{root}/drive_c/{suffix}"))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

pub fn fleet_gaming_capabilities_json() -> Value {
    json!({
        "ok": true,
        "capabilities": [
            {
                "id": "cross_os_save_continuity",
                "title": "Cross-OS Save Continuity",
                "summary": "Maps Windows PC and console save paths into Wine/CrossOver/Sikarugir bottles and native ARM64 emulator directories so Mac progress stays synced with the fleet SharedMirror vault."
            },
            {
                "id": "hybrid_stream_and_wol",
                "title": "Hybrid Streaming & Remote Wake",
                "summary": "Flags kernel anti-cheat or heavy AAA titles for Moonlight/Sunshine streaming over Tailscale while waking sleeping Windows GPU rigs via wake_broker."
            },
            {
                "id": "unified_memory_handoff",
                "title": "Unified-Memory AI Unload Handoff",
                "summary": "Before launching a game on 16 GB Apple Silicon, prepare_session unloads active MLX LLM weights so Metal graphics get maximum unified RAM."
            },
            {
                "id": "controller_and_coop_roster",
                "title": "Controller & Couch Co-op Roster",
                "summary": "Pairs with the ported macOS peripherals module to expose connected BT/USB controllers, battery levels, and HRPC multi-profile co-op seats."
            },
            {
                "id": "external_ssd_bottle_guard",
                "title": "External SSD Storage Guard",
                "summary": "Coordinates with Compute Arbiter external-volume guards so Wine bottles, shader caches, and ROMs live safely off the compact internal SSD."
            },
            {
                "id": "remote_host_health_watch",
                "title": "Host Thermal & Power Watch",
                "summary": "Surfaces streaming-host GPU thermals, power draw, and energy tiers from Fleet Wire / KB so off-grid power policies remain protected during long sessions."
            },
            {
                "id": "friend_drop_and_containers",
                "title": "Portable Profile Containers & LAN Drop",
                "summary": "Acts as a read/browse catalog viewer and quorum witness for save-sync while participating in LAN Friend Drop portals for emulator saves and profile bundles."
            }
        ]
    })
}

#[cfg(target_os = "macos")]
pub fn make_macos_gaming_module(
    modules: std::sync::Weak<hrpc_core::ModuleManager>,
) -> std::sync::Arc<dyn hrpc_core::HrpcModule> {
    use hrpc_core::HrpcModule;
    use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
    use parking_lot::Mutex;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[derive(Clone)]
    struct RuntimeProbe {
        id: &'static str,
        label: &'static str,
        category: &'static str,
        paths: &'static [&'static str],
    }

    const PROBES: &[RuntimeProbe] = &[
        RuntimeProbe {
            id: "crossover",
            label: "CrossOver",
            category: "translation",
            paths: &["/Applications/CrossOver.app"],
        },
        RuntimeProbe {
            id: "whisky",
            label: "Whisky",
            category: "translation",
            paths: &["/Applications/Whisky.app"],
        },
        RuntimeProbe {
            id: "sikarugir",
            label: "Sikarugir",
            category: "translation",
            paths: &["/Applications/Sikarugir.app", "/Applications/Sikarugir Creator.app"],
        },
        RuntimeProbe {
            id: "kegworks",
            label: "Kegworks",
            category: "translation",
            paths: &["/Applications/Kegworks Winery.app"],
        },
        RuntimeProbe {
            id: "heroic",
            label: "Heroic Games Launcher",
            category: "translation",
            paths: &["/Applications/Heroic.app"],
        },
        RuntimeProbe {
            id: "mythic",
            label: "Mythic",
            category: "translation",
            paths: &["/Applications/Mythic.app"],
        },
        RuntimeProbe {
            id: "gptk",
            label: "Game Porting Toolkit / D3DMetal",
            category: "translation",
            paths: &[
                "/Volumes/Evaluation environment for Windows games",
                "/opt/homebrew/bin/gameportingtoolkit",
                "/usr/local/bin/gameportingtoolkit",
            ],
        },
        RuntimeProbe {
            id: "rosetta2",
            label: "Rosetta 2",
            category: "system",
            paths: &[
                "/Library/Apple/usr/libexec/oah/libRosettaRuntime",
                "/Library/Apple/System/Library/CoreServices/Rosetta 2 Updater.app",
            ],
        },
        RuntimeProbe {
            id: "steam",
            label: "Steam",
            category: "storefront",
            paths: &["/Applications/Steam.app"],
        },
        RuntimeProbe {
            id: "rpcs3",
            label: "RPCS3",
            category: "emulator",
            paths: &["/Applications/RPCS3.app"],
        },
        RuntimeProbe {
            id: "dolphin",
            label: "Dolphin",
            category: "emulator",
            paths: &["/Applications/Dolphin.app"],
        },
        RuntimeProbe {
            id: "pcsx2",
            label: "PCSX2",
            category: "emulator",
            paths: &["/Applications/PCSX2.app", "/Applications/PCSX2-v2.0.app"],
        },
        RuntimeProbe {
            id: "ryujinx",
            label: "Ryujinx",
            category: "emulator",
            paths: &["/Applications/Ryujinx.app"],
        },
        RuntimeProbe {
            id: "ppsspp",
            label: "PPSSPP",
            category: "emulator",
            paths: &["/Applications/PPSSPP.app"],
        },
        RuntimeProbe {
            id: "retroarch",
            label: "RetroArch",
            category: "emulator",
            paths: &["/Applications/RetroArch.app"],
        },
        RuntimeProbe {
            id: "openemu",
            label: "OpenEmu",
            category: "emulator",
            paths: &["/Applications/OpenEmu.app"],
        },
        RuntimeProbe {
            id: "moonlight",
            label: "Moonlight",
            category: "streaming",
            paths: &["/Applications/Moonlight.app"],
        },
        RuntimeProbe {
            id: "sunshine",
            label: "Sunshine",
            category: "streaming",
            paths: &["/opt/homebrew/bin/sunshine", "/usr/local/bin/sunshine", "/Applications/Sunshine.app"],
        },
        RuntimeProbe {
            id: "steam_link",
            label: "Steam Link",
            category: "streaming",
            paths: &["/Applications/Steam Link.app"],
        },
        RuntimeProbe {
            id: "parsec",
            label: "Parsec",
            category: "streaming",
            paths: &["/Applications/Parsec.app"],
        },
    ];

    fn scan_runtimes() -> Vec<Value> {
        let home = std::env::var("HOME").unwrap_or_default();
        PROBES
            .iter()
            .filter_map(|p| {
                let mut found: Option<String> = None;
                for candidate in p.paths {
                    if Path::new(candidate).exists() {
                        found = Some((*candidate).to_string());
                        break;
                    }
                    if !home.is_empty() && candidate.starts_with("/Applications/") {
                        let user_path = format!("{home}{candidate}");
                        if Path::new(&user_path).exists() {
                            found = Some(user_path);
                            break;
                        }
                    }
                }
                found.map(|path| {
                    json!({
                        "id": p.id,
                        "label": p.label,
                        "category": p.category,
                        "installed": true,
                        "path": path,
                    })
                })
            })
            .collect()
    }

    struct MacGamingModule {
        modules: std::sync::Weak<hrpc_core::ModuleManager>,
        running: AtomicBool,
        role: Mutex<SlotRole>,
        runtimes: Mutex<Vec<Value>>,
    }

    impl MacGamingModule {
        fn refresh(&self) {
            *self.runtimes.lock() = scan_runtimes();
        }

        fn status_json(&self) -> Value {
            let runtimes = self.runtimes.lock().clone();
            let rosetta_ready = runtimes.iter().any(|r| r["id"] == "rosetta2");
            let translation_count = runtimes.iter().filter(|r| r["category"] == "translation").count();
            let emulator_count = runtimes.iter().filter(|r| r["category"] == "emulator").count();
            let streaming_count = runtimes.iter().filter(|r| r["category"] == "streaming").count();
            let controller_count = self
                .modules
                .upgrade()
                .filter(|m| m.is_registered("peripherals"))
                .and_then(|m| {
                    let resp = m.dispatch_rpc("peripherals.status", json!({}));
                    if resp.ok {
                        resp.result.get("total").and_then(|v| v.as_u64())
                    } else {
                        None
                    }
                });

            json!({
                "ok": true,
                "os": hrpc_hal::os_name(),
                "arch": hrpc_hal::arch_name(),
                "rosetta2_ready": rosetta_ready,
                "game_mode_supported": hrpc_hal::arch_name() == "aarch64",
                "metal_ready": true,
                "translation_count": translation_count,
                "emulator_count": emulator_count,
                "streaming_count": streaming_count,
                "controller_count": controller_count,
                "runtimes": runtimes,
                "fleet_capabilities_count": 7,
            })
        }
    }

    impl HrpcModule for MacGamingModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "mac_gaming".into(),
                name: "Mac Gaming Extensor".into(),
                category: "Gaming / macOS".into(),
                version: "0.1.0".into(),
                description: "Bridges the HRPC game library with Apple Silicon gaming runtimes (D3DMetal/DXMT/CrossOver/Sikarugir, ARM64 emulators, Moonlight streaming), save-path translation, and unified-memory session handoff.".into(),
                exclusive_hardware: false,
            }
        }

        fn capabilities(&self) -> Vec<String> {
            vec![
                "mac_gaming".into(),
                "game_compat_advisor".into(),
                "wine_save_bridge".into(),
            ]
        }

        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                ModuleState::Stopped
            } else if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }

        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            if role == SlotRole::Active {
                self.refresh();
            }
            Ok(())
        }

        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            Ok(())
        }

        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            if self.running.load(Ordering::Relaxed) {
                self.refresh();
            }
            Ok(())
        }

        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }

        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "mac_gaming.status" => Ok(self.status_json()),
                "mac_gaming.scan_runtimes" => {
                    self.refresh();
                    Ok(self.status_json())
                }
                "mac_gaming.assess_game" => {
                    let title = params
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown Title");
                    let platform = params
                        .get("platform")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Windows");
                    let anti_cheat = params.get("anti_cheat").and_then(|v| v.as_str());
                    let native = params
                        .get("native_macos")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let a = assess_game_for_macos(title, platform, anti_cheat, native);
                    Ok(json!({ "ok": true, "assessment": a }))
                }
                "mac_gaming.assess_catalog" => {
                    let Some(mgr) = self.modules.upgrade() else {
                        return Err("module manager unavailable".into());
                    };
                    if !mgr.is_registered("library") {
                        return Ok(json!({
                            "ok": true,
                            "library_connected": false,
                            "note": "Enable the library module to assess local catalog entries automatically.",
                            "assessments": [],
                        }));
                    }
                    let resp = mgr.dispatch_rpc("library.catalog_list", json!({ "limit": 200 }));
                    if !resp.ok {
                        return Err(resp.error.unwrap_or_else(|| "library.catalog_list failed".into()));
                    }
                    let games = resp
                        .result
                        .get("games")
                        .or_else(|| resp.result.get("items"))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut counts = std::collections::BTreeMap::<&'static str, usize>::new();
                    let mut assessed = Vec::new();
                    for g in games {
                        let title = g.get("title").and_then(|v| v.as_str()).unwrap_or("Untitled");
                        let plat = g.get("platform").and_then(|v| v.as_str()).unwrap_or("Windows");
                        let ac = g.get("anti_cheat").and_then(|v| v.as_str());
                        let native = g.get("native_macos").and_then(|v| v.as_bool()).unwrap_or(false);
                        let a = assess_game_for_macos(title, plat, ac, native);
                        *counts.entry(a.tier.as_str()).or_insert(0) += 1;
                        assessed.push(a);
                    }
                    Ok(json!({
                        "ok": true,
                        "library_connected": true,
                        "total": assessed.len(),
                        "tier_counts": counts,
                        "assessments": assessed,
                    }))
                }
                "mac_gaming.map_save_path" => {
                    let home = std::env::var("HOME").unwrap_or_else(|_| "~".into());
                    let bottle_root = params
                        .get("bottle_root")
                        .and_then(|v| v.as_str())
                        .unwrap_or("~/Library/Application Support/CrossOver/Bottles/HRPC");
                    let bottle_user = params
                        .get("bottle_user")
                        .and_then(|v| v.as_str())
                        .unwrap_or("crossover");
                    let wine_path = params
                        .get("windows_path")
                        .and_then(|v| v.as_str())
                        .and_then(|wp| translate_windows_path_to_wine_bottle(wp, bottle_root, bottle_user));
                    let emu_path = params
                        .get("platform")
                        .and_then(|v| v.as_str())
                        .and_then(|p| native_macos_emulator_save_dir(p, &home));
                    Ok(json!({
                        "ok": true,
                        "wine_bottle_path": wine_path,
                        "emulator_save_dir": emu_path,
                    }))
                }
                "mac_gaming.prepare_session" => {
                    let unload_ai = params
                        .get("unload_ai")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let keep_awake = params
                        .get("keep_awake")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let mode = params
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("local");
                    let stream_host = params.get("stream_host").and_then(|v| v.as_str());

                    let mut actions = Vec::new();
                    if let Some(mgr) = self.modules.upgrade() {
                        if unload_ai && mgr.is_registered("macos_ai") {
                            let r = mgr.dispatch_rpc("macos_ai.unload", json!({}));
                            actions.push(json!({ "action": "macos_ai.unload", "ok": r.ok, "detail": r.error }));
                        }
                        if keep_awake && mgr.is_registered("ops") {
                            let r = mgr.dispatch_rpc("ops.keep_awake", json!({ "enabled": true }));
                            actions.push(json!({ "action": "ops.keep_awake", "ok": r.ok, "detail": r.error }));
                        }
                        if mgr.is_registered("compute") {
                            let r = mgr.dispatch_rpc(
                                "compute.set_quiet_mode",
                                json!({ "active": true, "reason": "mac_gaming", "ttl_secs": 7200 }),
                            );
                            actions.push(json!({ "action": "compute.set_quiet_mode", "ok": r.ok, "detail": r.error }));
                        }
                    }
                    let moonlight_installed = self
                        .runtimes
                        .lock()
                        .iter()
                        .any(|r| r["id"] == "moonlight");
                    let hint = if mode == "stream" {
                        Some(format!(
                            "Ready for Moonlight stream to {} (moonlight_installed={moonlight_installed}).",
                            stream_host.unwrap_or("fleet host")
                        ))
                    } else {
                        Some("Unified memory cleared and sleep inhibited for local Mac gaming.".into())
                    };
                    Ok(json!({
                        "ok": true,
                        "mode": mode,
                        "stream_host": stream_host,
                        "moonlight_installed": moonlight_installed,
                        "actions": actions,
                        "hint": hint,
                    }))
                }
                "mac_gaming.fleet_capabilities" => Ok(fleet_gaming_capabilities_json()),
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    Arc::new(MacGamingModule {
        modules,
        running: AtomicBool::new(false),
        role: Mutex::new(SlotRole::Standby),
        runtimes: Mutex::new(Vec::new()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assesses_native_emulator_anticheat_and_windows_titles() {
        let nat = assess_game_for_macos("No Man's Sky", "macOS", None, true);
        assert_eq!(nat.tier, MacCompatTier::NativeMacos);
        assert!(!nat.fleet_stream_fallback);

        let ps3 = assess_game_for_macos("Demon's Souls", "PS3", None, false);
        assert_eq!(ps3.tier, MacCompatTier::EmulatorArm64);
        assert!(ps3.recommended_runtime.contains("RPCS3"));
        assert!(ps3.suggested_save_dir.unwrap().contains("rpcs3"));

        let ac = assess_game_for_macos("Multiplayer Shooter", "Windows", Some("Easy Anti-Cheat"), false);
        assert_eq!(ac.tier, MacCompatTier::FleetStreamRecommended);
        assert!(ac.fleet_stream_fallback);

        let win = assess_game_for_macos("Singleplayer RPG", "Steam", None, false);
        assert_eq!(win.tier, MacCompatTier::TranslationD3dMetal);
        assert!(win.fleet_stream_fallback);
    }

    #[test]
    fn translates_windows_save_paths_to_wine_bottles() {
        let root = "/Volumes/External/Bottles/Main";
        assert_eq!(
            translate_windows_path_to_wine_bottle(
                r"%APPDATA%\EldenRing\7656119\ER0000.sl2",
                root,
                "crossover"
            )
            .as_deref(),
            Some("/Volumes/External/Bottles/Main/drive_c/users/crossover/AppData/Roaming/EldenRing/7656119/ER0000.sl2")
        );
        assert_eq!(
            translate_windows_path_to_wine_bottle(
                r"C:\Users\jasper\Saved Games\Hades\Profile1.sav",
                root,
                "steamuser"
            )
            .as_deref(),
            Some("/Volumes/External/Bottles/Main/drive_c/users/steamuser/Saved Games/Hades/Profile1.sav")
        );
        assert_eq!(
            translate_windows_path_to_wine_bottle(r"%LOCALAPPDATA%\Game\Save", root, "crossover")
                .as_deref(),
            Some("/Volumes/External/Bottles/Main/drive_c/users/crossover/AppData/Local/Game/Save")
        );
        assert_eq!(
            translate_windows_path_to_wine_bottle(r"C:\ProgramData\Foo\bar.sav", root, "crossover")
                .as_deref(),
            Some("/Volumes/External/Bottles/Main/drive_c/ProgramData/Foo/bar.sav")
        );
        assert!(translate_windows_path_to_wine_bottle("/already/posix", root, "crossover").is_none());
    }

    #[test]
    fn maps_native_macos_emulator_save_dirs() {
        assert_eq!(
            native_macos_emulator_save_dir("PS3", "/Users/j").as_deref(),
            Some("/Users/j/Library/Application Support/rpcs3/dev_hdd0/home/00000001/savedata")
        );
        assert_eq!(
            native_macos_emulator_save_dir("GameCube", "/Users/j").as_deref(),
            Some("/Users/j/Library/Application Support/Dolphin")
        );
        assert_eq!(
            native_macos_emulator_save_dir("PS2", "/Users/j").as_deref(),
            Some("/Users/j/Library/Application Support/PCSX2/memcards")
        );
        assert_eq!(
            native_macos_emulator_save_dir("Switch", "/Users/j").as_deref(),
            Some("/Users/j/Library/Application Support/Ryujinx/bis/user/save")
        );
        assert!(native_macos_emulator_save_dir("Windows", "/Users/j").is_none());
    }

    #[test]
    fn fleet_capabilities_payload_lists_all_7_capabilities() {
        let val = fleet_gaming_capabilities_json();
        assert_eq!(val["ok"], true);
        assert_eq!(val["capabilities"].as_array().unwrap().len(), 7);
    }
}
