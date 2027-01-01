//! Self-driven headless usability test suite for `hrpc-ui-glass`.
//!
//! Renders real frames via `rust_glass::headless::Headless` using a live-shaped
//! handheld `UiSnapshot` (matching `rog-ally-x` Bazzite telemetry/capabilities)
//! and asserts layout, backdrop refraction, borderless fullscreen ergonomics,
//! cursor hygiene, touch target sizing, tab navigation, and keyboard shortcuts.
//!
//! Set `HRPC_USABILITY_DUMP_DIR=/path/to/dir` to also write RGBA PNG captures
//! for visual inspection.

use crate::app::HrpcGlassApp;
use crate::client::{ClientHandle, UiAction, UiSnapshot};
use crate::config::{
    resolve_display_metrics, resolve_effective_form_factor, DensityMode, FormFactor,
    FormFactorMode, FullscreenBackdropMode, UiGlassConfig,
};
use crate::platform::PlatformHost;
use hrpc_proto::{
    EdgeStatus, HardwareSummary, ModuleState, ModuleStatus, NodeManifest, PeerInfo, SlotId,
    SlotRole, SlotRuntimeInfo,
};
use rust_glass::context::{Cursor, HostCommand};
use rust_glass::geometry::vec2;
use rust_glass::headless::Headless;
use rust_glass::input::{Event, Key};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;

fn sample_module(id: &str, name: &str, category: &str, caps: &[&str], excl: bool) -> ModuleStatus {
    ModuleStatus {
        id: id.into(),
        name: name.into(),
        category: category.into(),
        version: "0.1.0".into(),
        description: format!("{name} module"),
        enabled: true,
        state: ModuleState::Active,
        exclusive_hardware: excl,
        capabilities: caps.iter().map(|s| (*s).into()).collect(),
        last_error: None,
    }
}

fn mock_ally_x_snapshot() -> UiSnapshot {
    let modules = vec![
        sample_module("ai", "AI / ComfyUI & CivitAI", "ai", &["comfyui"], false),
        sample_module(
            "av",
            "Display, VRR & Dock Watcher",
            "av",
            &[
                "display_hz",
                "display_vrr",
                "dock_desktop_watcher",
                "session_switch",
            ],
            true,
        ),
        sample_module("library", "Save-Sync Client", "library", &["save_sync"], false),
        sample_module(
            "ops",
            "Handheld Ops & Save Safety",
            "ops",
            &[
                "save_sandbox_check",
                "library_policy_audit",
                "trash_delete",
                "decky_bridge",
            ],
            false,
        ),
        sample_module(
            "peripherals",
            "Controllers & Audio Devices",
            "peripherals",
            &["audio_devices", "controller_roster", "bluetooth_control"],
            false,
        ),
        sample_module(
            "power",
            "Wall Power Estimator",
            "power",
            &["wall_power"],
            false,
        ),
        sample_module(
            "surfaces",
            "Thumbstick Aura RGB",
            "surfaces",
            &["aura_rgb"],
            true,
        ),
        sample_module(
            "telemetry",
            "Handheld Telemetry",
            "telemetry",
            &[
                "sensors",
                "cpu_temp",
                "amdgpu_drm",
                "hwmon_fans",
                "battery",
                "usb_c_pd",
            ],
            false,
        ),
        sample_module(
            "tuning",
            "Handheld Power & Tuning",
            "tuning",
            &[
                "profiles",
                "tdp_ppt",
                "smu_unlock",
                "cpu_boost",
                "fan_curves",
                "amd_pstate_epp",
                "platform_profile",
                "battery_charge_limit",
                "gpu_clock_lock",
                "cpu_scheduler",
                "offgrid_policy",
                "auto_power_switch",
            ],
            false,
        ),
    ];

    let manifest = NodeManifest {
        protocol_version: 1,
        node_id: "rog-ally-x".into(),
        hostname: "bazzite".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        slot: SlotId::B,
        role: SlotRole::Active,
        daemon_version: "0.1.0".into(),
        pid: 72220,
        rss_bytes: 8_168_448,
        uptime_secs: 3840,
        tags: vec!["handheld".into(), "ally-x".into(), "bazzite".into()],
        hardware: HardwareSummary {
            cpu: "AMD Ryzen Z1 Extreme".into(),
            board: "RC72LA".into(),
            bios: "RC72LA.311".into(),
            gpus: vec!["AMD Radeon 780M (RDNA 3 APU)".into()],
            is_admin: false,
        },
        modules: modules.clone(),
        update: None,
        fleet_address: None,
        fleet_dns_name: None,
        serve_routes: Default::default(),
        workload_quiesced: false,
        workload_reason: None,
        hub_priority: None,
    };

    let edge = EdgeStatus {
        protocol_version: 1,
        edge_version: "0.1.0".into(),
        edge_pid: 44435,
        edge_rss_bytes: 12_582_912,
        total_rss_bytes: 28_921_856,
        listen_addr: "127.0.0.1:7472".into(),
        active_slot: SlotId::B,
        standby_mode: "warm".into(),
        uptime_secs: 7200,
        slots: vec![
            SlotRuntimeInfo {
                slot: SlotId::A,
                role: SlotRole::Standby,
                port: 7473,
                pid: Some(72270),
                running: true,
                healthy: true,
                rss_bytes: 8_168_448,
                binary_path: "~/.local/share/hrpc/slots/a/hrpcd".into(),
                binary_hash: Some("280b99c1820b".into()),
                version: Some("0.1.0".into()),
            },
            SlotRuntimeInfo {
                slot: SlotId::B,
                role: SlotRole::Active,
                port: 7474,
                pid: Some(72220),
                running: true,
                healthy: true,
                rss_bytes: 8_168_448,
                binary_path: "~/.local/share/hrpc/slots/b/hrpcd".into(),
                binary_hash: Some("280b99c1820b".into()),
                version: Some("0.1.0".into()),
            },
        ],
        last_deploy: Some("280b99c1820b".into()),
    };

    let peers = vec![
        PeerInfo {
            name: "pc-9800x3d-5070".into(),
            address: "100.64.0.10".into(),
            os: "windows".into(),
            online: true,
            source: "tailscale".into(),
            aliases: vec!["jaspers-pc".into()],
            node_id: Some("pc-9800x3d-5070".into()),
            port: 7472,
            rtt_ms: Some(12),
            capabilities: vec!["ai".into(), "library_host".into()],
            modules: Vec::new(),
            update: None,
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: Default::default(),
            tags: vec![],
            hub_priority: None,
        },
        PeerInfo {
            name: "rog-flow".into(),
            address: "100.64.0.11".into(),
            os: "windows".into(),
            online: true,
            source: "tailscale".into(),
            aliases: vec![],
            node_id: Some("rog-flow".into()),
            port: 7472,
            rtt_ms: Some(18),
            capabilities: vec!["lmrunner".into()],
            modules: vec![sample_module(
                "lmrunner",
                "LM-Runner / Local LLM",
                "AI / LLM",
                &["lmrunner", "openai_compat"],
                true,
            )],
            update: None,
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: Default::default(),
            tags: vec![],
            hub_priority: None,
        },
        PeerInfo {
            name: "jaspers-mac-mini".into(),
            address: "100.64.0.12".into(),
            os: "macos".into(),
            online: true,
            source: "tailscale".into(),
            aliases: vec![],
            node_id: Some("jaspers-mac-mini".into()),
            port: 7472,
            rtt_ms: Some(21),
            capabilities: vec!["save_sync".into()],
            modules: Vec::new(),
            update: None,
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: Default::default(),
            tags: vec![],
            hub_priority: None,
        },
    ];

    let mut rpc_cache = HashMap::new();
    // Exact live payload shape from `rog-ally-x` `hrpc-mod-ally-hw`!
    rpc_cache.insert(
        "telemetry.snapshot".into(),
        json!({
            "active_mode": "performance",
            "battery": {
                "ac_online": true,
                "capacity_pct": 99,
                "charge_limit_pct": 80,
                "energy_full_wh": 69.47,
                "energy_wh": 68.77,
                "power_w": 0.0,
                "present": true,
                "status": "Not charging",
                "usb_pd_online": true,
                "usb_pd_type": "C [PD] PD_PPS",
                "voltage_v": 17.21
            },
            "cpu": {
                "temp_c": 62.0,
                "ppt_w": 18.1
            },
            "gpu": {
                "name": "AMD Radeon 780M (RDNA 3 APU)",
                "temp_c": 52.0,
                "power_w": 18.1,
                "power_limit_w": 25,
                "clock_mhz": 800,
                "util_pct": 0,
                "vram_total_mb": 512,
                "vram_used_mb": 497
            },
            "mobo": {
                "chassis_fan_rpm": 3400,
                "cpu_fan_rpm": 3400
            }
        }),
    );
    rpc_cache.insert(
        "power.status".into(),
        json!({
            "config": {
                "preset": "RogAllyX",
                "supply": "UsbCPd",
                "psu_rated_w": 100.0,
                "wall_path": "DirectOutlet",
                "peripherals_w": 8.0,
                "kwh_cost_cents": 14.0,
                "allow_fuzzy_inference": true
            },
            "estimate": {
                "wall_w": 36.2,
                "wall_low_w": 33.4,
                "wall_high_w": 39.0,
                "daily_kwh": 0.87,
                "projected_daily_cost_usd": 0.12,
                "psu_efficiency_pct": 89.0,
                "end_to_end_efficiency_pct": 79.6,
                "session_wh": 18.7,
                "confidence": "Direct Telemetry",
                "breakdown": {
                    "apu_w": 18.1,
                    "dgpu_w": 0.0,
                    "fans_w": 2.4,
                    "board_and_ram_w": 4.5,
                    "peripherals_w": 8.0,
                    "vrm_loss_w": 1.8,
                    "psu_loss_w": 1.1,
                    "cable_and_mobo_loss_w": 0.2,
                    "outlet_and_cord_loss_w": 0.1
                }
            }
        }),
    );
    let mut tuning = json!({
        "active_mode": "performance",
        "active_label": "Performance",
        "ac_mode": "performance",
        "battery_mode": "balanced",
        "auto_switch_power": true,
        "available_schedulers": ["eevdf", "lavd", "bpfland", "rusty", "cake"],
        "cpu_scheduler": "default",
        "cpu_boost": true,
        "epp": "performance",
        "epp_choices": ["default", "performance", "balance_performance", "balance_power", "power"],
        "platform_profile": "custom",
        "platform_profile_choices": ["quiet", "balanced", "performance"],
        "charge_limit_pct": 80,
        "configured_charge_limit_pct": 80,
        "full_charge_once": false,
        "ppt_spl_w": 25,
        "ppt_sppt_w": 26,
        "ppt_fppt_w": 27,
        "spl_bounds": { "min": 7, "max": 30 },
        "sppt_bounds": { "min": 15, "max": 43 },
        "fppt_bounds": { "min": 15, "max": 53 },
        "gpu_clock_manual": false,
        "gpu_clock_mhz": 1800,
        "gpu_clock_range": [800, 2700, 800, 2700]
    });
    if let Some(obj) = tuning.as_object_mut() {
        obj.insert("fan_curves_available".into(), json!(true));
        obj.insert("custom_fans_enabled".into(), json!(false));
        obj.insert("panel_overdrive".into(), json!(false));
        obj.insert("mcu_powersave".into(), json!(true));
        obj.insert("boot_sound".into(), json!(false));
        obj.insert("cooperating_mode".into(), json!(false));
        obj.insert("external_owners".into(), json!([]));
        obj.insert("ryzen_backend".into(), json!("asus-armoury + amd-pstate-epp"));
        obj.insert("smu_unlock_tdp".into(), json!(true));
        obj.insert("turbo_full_constant".into(), json!(true));
        obj.insert(
            "profile".into(),
            json!({
                "spl_w": 25,
                "sppt_w": 26,
                "fppt_w": 27,
                "cpu_boost": true,
                "epp": "performance",
                "custom_fans": false,
                "cpu_fan": { "temps": [30,40,50,58,67,74,82,90], "speeds": [12,31,51,71,93,100,100,100] },
                "gpu_fan": { "temps": [30,41,51,59,66,73,80,90], "speeds": [15,32,49,68,87,99,100,100] }
            }),
        );
    }
    rpc_cache.insert("tuning.status".into(), tuning);
    rpc_cache.insert(
        "surfaces.status".into(),
        json!({
            "aura": {
                "boot_sound": false,
                "brightness_pct": 33,
                "color1": [235, 38, 60],
                "color2": [56, 189, 248],
                "hyper_saturation": false,
                "mcu_powersave": true,
                "mode": "Breathe",
                "saturation_pct": 100,
                "sleep_animation": false,
                "speed": "Slow"
            },
            "aura_detected": true,
            "available_aura_modes": ["Static", "Breathe", "ColorCycle", "Rainbow", "Strobe", "Off"],
            "available_matrix_modes": [],
            "matrix_detected": false
        }),
    );
    rpc_cache.insert(
        "av.status".into(),
        json!({
            "display": {
                "auto_60hz_on_battery": true,
                "available_hz": [60, 120],
                "current_hz": 120,
                "height": 1080,
                "max_hz": 120,
                "output": "eDP-1",
                "panel_overdrive": false,
                "target_hz": 120,
                "vrr_mode": "never",
                "width": 1920
            },
            "dock_desktop": {
                "connected": false,
                "debounce_ms": 1200,
                "desktop_session": "plasma.desktop",
                "enabled": true,
                "in_gamescope": false,
                "outputs": [],
                "return_to_gamemode_on_undock": false,
                "switch_on_cold_boot": true
            }
        }),
    );
    rpc_cache.insert(
        "peripherals.status".into(),
        json!({
            "audio_devices_count": 2,
            "bluetooth_connected": [],
            "bt": 0,
            "devices": [
                {
                    "handlers": "kbd event15 js1",
                    "kind": "Gamepad",
                    "name": "Microsoft X-Box One Elite 2 pad",
                    "pid": "0b00",
                    "slot": 1,
                    "transport": "USB",
                    "vid": "045e"
                },
                {
                    "handlers": "kbd event26 js0",
                    "kind": "Gamepad",
                    "name": "ASUS ROG Ally X Gamepad",
                    "pid": "1b4c",
                    "slot": 2,
                    "transport": "USB",
                    "vid": "0b05"
                }
            ],
            "read_only": true,
            "total": 2,
            "usb": 2
        }),
    );

    UiSnapshot {
        online: true,
        last_error: None,
        edge: Some(edge),
        manifest: Some(manifest),
        modules,
        peers,
        target: "local".into(),
        rpc_cache,
        custom_rpc_result: None,
    }
}

fn maybe_dump_png(name: &str, h: &Headless, w: u32, ht: u32) {
    let Ok(dir) = std::env::var("HRPC_USABILITY_DUMP_DIR") else {
        return;
    };
    if dir.trim().is_empty() {
        return;
    }
    let path = PathBuf::from(dir).join(format!("{name}.png"));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let px = h.pixels();
    let img = image::RgbaImage::from_raw(w, ht, px).expect("rgba buffer size");
    img.save(&path).expect("save usability png");
}

fn luma_stats(px: &[u8], w: u32, ht: u32, y_start: u32, y_end: u32) -> (f64, f64, f64) {
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut alpha_sum = 0.0f64;
    let mut n = 0.0f64;
    for y in (y_start..y_end.min(ht)).step_by(4) {
        for x in (0..w).step_by(4) {
            let idx = ((y * w + x) * 4) as usize;
            let r = px[idx] as f64;
            let g = px[idx + 1] as f64;
            let b = px[idx + 2] as f64;
            let a = px[idx + 3] as f64;
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            sum += luma;
            sum_sq += luma * luma;
            alpha_sum += a;
            n += 1.0;
        }
    }
    let mean = sum / n.max(1.0);
    let var = (sum_sq / n.max(1.0) - mean * mean).max(0.0);
    let mean_alpha = alpha_sum / n.max(1.0);
    (mean, var.sqrt(), mean_alpha)
}

#[test]
fn fullscreen_system_wallpaper_backdrop_is_never_blank() {
    let (w, ht, ppp) = (1920u32, 1080u32, 1.5f32);
    let Ok(mut h) = Headless::new(w, ht, ppp) else {
        return;
    };
    let mut cfg = UiGlassConfig::default();
    cfg.layout_mode = FormFactorMode::Handheld;
    cfg.borderless_fullscreen = true;
    cfg.fullscreen_backdrop = FullscreenBackdropMode::SystemWallpaper;
    cfg.glass_backdrop_opacity = 0.88;
    cfg.glass_shell_opacity = 0.14;

    let snap = mock_ally_x_snapshot();
    let (client, _rx) = ClientHandle::mock(snap);
    let platform = PlatformHost::new();
    let mut app = HrpcGlassApp::new(client, platform, cfg, None);

    h.settle(&mut app, 0.25);
    let px = h.pixels();
    // Sample left margin strip right inside the shell (x in 0..w, y in 0..ht/4) excluding cards.
    let mut edge_sum = 0.0f64;
    let mut edge_sq = 0.0f64;
    let mut edge_a = 0.0f64;
    let mut count = 0.0f64;
    for y in (120..ht.saturating_sub(140)).step_by(4) {
        for x in [4u32, 8, w - 8, w - 4] {
            let idx = ((y * w + x) * 4) as usize;
            let l = 0.2126 * px[idx] as f64
                + 0.7152 * px[idx + 1] as f64
                + 0.0722 * px[idx + 2] as f64;
            edge_sum += l;
            edge_sq += l * l;
            edge_a += px[idx + 3] as f64;
            count += 1.0;
        }
    }
    let mean = edge_sum / count.max(1.0);
    let stddev = (edge_sq / count.max(1.0) - mean * mean).max(0.0).sqrt();
    let mean_alpha = edge_a / count.max(1.0);
    maybe_dump_png("01_fullscreen_system_wallpaper_control", &h, w, ht);

    assert!(
        mean_alpha > 200.0 && stddev > 4.0,
        "Fullscreen SystemWallpaper backdrop rendered blank/flat on Linux (mean_luma={mean:.1}, stddev={stddev:.2}, mean_alpha={mean_alpha:.1})"
    );
}

#[test]
fn fullscreen_live_desktop_falls_back_cleanly_without_lens() {
    let (w, ht, ppp) = (1920u32, 1080u32, 1.5f32);
    let Ok(mut h) = Headless::new(w, ht, ppp) else {
        return;
    };
    let platform = PlatformHost::new();
    if platform.capabilities().supports_desktop_lens {
        return;
    }
    let mut cfg = UiGlassConfig::default();
    cfg.layout_mode = FormFactorMode::Handheld;
    cfg.borderless_fullscreen = true;
    cfg.fullscreen_backdrop = FullscreenBackdropMode::LiveDesktop;
    cfg.glass_backdrop_opacity = 0.88;
    cfg.glass_shell_opacity = 0.14;

    let (client, _rx) = ClientHandle::mock(mock_ally_x_snapshot());
    let mut app = HrpcGlassApp::new(client, platform, cfg, None);
    h.settle(&mut app, 0.25);
    let px = h.pixels();
    let (mean, stddev, mean_alpha) = luma_stats(&px, w, ht, 0, ht);
    assert!(
        mean_alpha > 200.0 && stddev > 6.0,
        "Fullscreen LiveDesktop fallback without desktop lens rendered blank (mean={mean:.1}, stddev={stddev:.2}, alpha={mean_alpha:.1})"
    );
}

#[test]
fn fullscreen_has_no_border_resize_traps_and_f11_toggles() {
    let (w, ht, ppp) = (1920u32, 1080u32, 1.5f32);
    let Ok(mut h) = Headless::new(w, ht, ppp) else {
        return;
    };
    let mut cfg = UiGlassConfig::default();
    cfg.layout_mode = FormFactorMode::Handheld;
    cfg.borderless_fullscreen = true;
    cfg.fullscreen_backdrop = FullscreenBackdropMode::GlassBackdrop;

    let (client, _rx) = ClientHandle::mock(mock_ally_x_snapshot());
    let platform = PlatformHost::new();
    let mut app = HrpcGlassApp::new(client, platform, cfg, None);
    h.settle(&mut app, 0.2);

    // Move pointer into all 4 outer corners/edges in borderless fullscreen.
    let lw = w as f32 / ppp;
    let lh = ht as f32 / ppp;
    for pos in [
        vec2(1.0, 1.0),
        vec2(lw - 1.0, 1.0),
        vec2(1.0, lh - 1.0),
        vec2(lw - 1.0, lh - 1.0),
        vec2(lw * 0.5, 1.0),
        vec2(lw - 1.0, lh * 0.5),
    ] {
        h.step(&mut app, 1.0 / 60.0, &[Event::PointerMoved(pos)]);
        assert_eq!(
            h.ctx.cursor,
            Cursor::Default,
            "Borderless fullscreen hijacked cursor at {pos:?}: got {:?}",
            h.ctx.cursor
        );
    }

    // F11 toggles fullscreen -> windowed -> fullscreen.
    h.step(&mut app, 1.0 / 60.0, &[Event::Key(Key::F11)]);
    assert!(!app.borderless_fullscreen(), "F11 should exit fullscreen");
    let saw_exit_cmd = h
        .ctx
        .host_commands
        .iter()
        .any(|c| matches!(c, HostCommand::SetBorderlessFullscreen(false)));
    let _ = saw_exit_cmd; // host_commands are drained by run_ui in headless; check state directly.
    h.step(&mut app, 1.0 / 60.0, &[Event::Key(Key::F11)]);
    assert!(app.borderless_fullscreen(), "Second F11 should re-enter fullscreen");
}

#[test]
fn handheld_touch_metrics_and_all_tabs_render_across_viewports() {
    let viewports = [
        ("kde_1280x720_logical", 1920u32, 1080u32, 1.5f32, true),
        ("gamescope_1920x1080", 1920u32, 1080u32, 1.0f32, true),
        ("compact_windowed", 1080u32, 720u32, 1.0f32, false),
    ];

    for (label, w, ht, ppp, fullscreen) in viewports {
        let Ok(mut h) = Headless::new(w, ht, ppp) else {
            return;
        };
        let snap = mock_ally_x_snapshot();
        let mut cfg = UiGlassConfig::default();
        cfg.layout_mode = FormFactorMode::Handheld;
        cfg.density_mode = DensityMode::Auto;
        cfg.borderless_fullscreen = fullscreen;
        cfg.fullscreen_backdrop = FullscreenBackdropMode::SystemWallpaper;

        let form = resolve_effective_form_factor(
            cfg.layout_mode,
            snap.node_os(),
            snap.node_tags(),
            w as f32 / ppp,
            false,
        );
        let metrics = resolve_display_metrics(&cfg, form.kind, ppp, (w, ht));
        assert_eq!(form.kind, FormFactor::Handheld);
        assert!(metrics.is_touch(), "{label}: Handheld mode must be touch");
        assert!(
            metrics.control_height >= 44.0,
            "{label}: control_height {} < 44pt",
            metrics.control_height
        );

        let (client, _rx) = ClientHandle::mock(snap.clone());
        let platform = PlatformHost::new();
        let mut app = HrpcGlassApp::new(client, platform, cfg, None);
        let tab_ids = app.visible_tab_ids(&snap);
        assert!(tab_ids.len() >= 5, "{label}: expected >= 5 visible tabs, got {tab_ids:?}");

        for (i, tab_id) in tab_ids.iter().enumerate() {
            assert!(app.set_tab_by_id(tab_id, &snap));
            h.settle(&mut app, 0.25);
            if label == "kde_1280x720_logical" {
                maybe_dump_png(&format!("{label}_{i:02}_{tab_id}"), &h, w, ht);
            }
        }

        // Verify PageDown wraps cleanly back to tab 0.
        h.step(&mut app, 1.0 / 60.0, &[Event::Key(Key::PageDown)]);
        assert_eq!(app.tab_idx(), 0, "{label}: PageDown did not wrap to first tab");
    }
}

#[test]
fn touch_drag_scroll_moves_content_on_handheld_control_tab() {
    let (w, ht, ppp) = (1920u32, 1080u32, 1.5f32);
    let Ok(mut h) = Headless::new(w, ht, ppp) else {
        return;
    };
    let mut cfg = UiGlassConfig::default();
    cfg.layout_mode = FormFactorMode::Handheld;
    cfg.borderless_fullscreen = true;
    cfg.fullscreen_backdrop = FullscreenBackdropMode::GlassBackdrop;

    let snap = mock_ally_x_snapshot();
    let (client, _rx) = ClientHandle::mock(snap.clone());
    let platform = PlatformHost::new();
    let mut app = HrpcGlassApp::new(client, platform, cfg, None);
    assert!(app.set_tab_by_id("control", &snap));
    h.settle(&mut app, 0.25);
    let before = h.pixels();

    // Drag upward from y=500 to y=180 in safe central content area (avoids tab bar).
    h.step(&mut app, 1.0 / 60.0, &[Event::TouchDown(vec2(640.0, 500.0))]);
    for step in 1..=10 {
        let y = 500.0 - step as f32 * 32.0;
        h.step(&mut app, 1.0 / 60.0, &[Event::TouchMove(vec2(640.0, y))]);
    }
    h.step(&mut app, 1.0 / 60.0, &[Event::TouchUp(vec2(640.0, 180.0))]);
    h.settle(&mut app, 0.25);
    let after = h.pixels();
    maybe_dump_png("02_control_after_touch_scroll", &h, w, ht);

    let changed_px = before
        .chunks_exact(4)
        .zip(after.chunks_exact(4))
        .filter(|(a, b)| a[0].abs_diff(b[0]) > 4 || a[1].abs_diff(b[1]) > 4 || a[2].abs_diff(b[2]) > 4)
        .count();
    assert!(
        changed_px > 5_000,
        "Touch drag scroll did not visually scroll content (changed_px={changed_px})"
    );
}

#[test]
fn clicking_control_preset_emits_rpc_action() {
    let (w, ht, ppp) = (1920u32, 1080u32, 1.5f32);
    let Ok(mut h) = Headless::new(w, ht, ppp) else {
        return;
    };
    let mut cfg = UiGlassConfig::default();
    cfg.layout_mode = FormFactorMode::Handheld;
    cfg.borderless_fullscreen = true;
    cfg.fullscreen_backdrop = FullscreenBackdropMode::GlassBackdrop;

    let snap = mock_ally_x_snapshot();
    let (client, rx) = ClientHandle::mock(snap.clone());
    let platform = PlatformHost::new();
    let mut app = HrpcGlassApp::new(client, platform, cfg, None);
    assert!(app.set_tab_by_id("control", &snap));
    h.settle(&mut app, 0.25);

    // Click the first preset button ("Silent (Eco)") in the top-left of the Control card.
    let tap = vec2(92.0, 178.0);
    h.step(&mut app, 1.0 / 60.0, &[Event::PointerMoved(tap)]);
    h.step(&mut app, 1.0 / 60.0, &[Event::PointerDown]);
    h.step(&mut app, 1.0 / 60.0, &[Event::PointerUp]);

    let mut saw_rpc = false;
    while let Ok(act) = rx.try_recv() {
        if let UiAction::CallRpc { method, .. } = act
            && method == "tuning.set_mode"
        {
            saw_rpc = true;
            break;
        }
    }
    assert!(
        saw_rpc,
        "Expected clicking 'Silent (Eco)' preset button to emit UiAction::CallRpc(tuning.set_mode)"
    );
}
