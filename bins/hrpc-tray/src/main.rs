#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ultra-light hot-pluggable HRPC management tray talking exclusively to `hrpc-edge` (`127.0.0.1:7472`).
//! Survives live Slot A <-> Slot B daemon upgrades without closing or dropping responsiveness.

mod icon;
#[cfg(target_os = "linux")]
mod linux_sni;

use hrpc_proto::{EdgeStatus, ModuleStatus, PeerInfo};
#[cfg(not(target_os = "linux"))]
use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
#[cfg(not(target_os = "linux"))]
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
#[cfg(not(target_os = "linux"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "linux"))]
use std::sync::Arc;
use std::time::Duration;
#[cfg(not(target_os = "linux"))]
use std::time::Instant;
#[cfg(not(target_os = "linux"))]
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

const BASE_URL: &str = "http://127.0.0.1:7472";
const MODULE_ITEMS: &[(&str, &str)] = &[
    ("power", "Wall Power Estimator"),
    ("telemetry", "Hardware Telemetry"),
    ("compute", "Compute Arbiter"),
    ("tuning", "Performance & Tuning"),
    ("surfaces", "ASUS Surfaces"),
    ("peripherals", "Controllers & Haptics"),
    ("ds_bt_mic", "DualSense BT Mic Bridge"),
    ("av", "Display & AV"),
    ("ops", "Services, Updates & Logs"),
    ("assets", "Backup Vault Mirror"),
    ("library", "Save-Sync & Relay Spool"),
    ("ai", "AI / ComfyUI & CivitAI"),
    ("lmrunner", "LM-Runner / Local LLM"),
];

#[derive(Default, Clone)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct TraySnapshot {
    pub(crate) online: bool,
    pub(crate) active_slot: String,
    pub(crate) status_line: String,
    pub(crate) active_mode: String,
    pub(crate) thermal_summary: Option<String>,
    pub(crate) battery_pct: Option<u64>,
    pub(crate) charge_limit_pct: Option<u64>,
    pub(crate) full_charge_once: bool,
    pub(crate) tdp_w: Option<u64>,
    pub(crate) comfy_line: String,
    pub(crate) lm_line: String,
    pub(crate) bridge_url: String,
    pub(crate) vram_gb: u64,
    pub(crate) controllers_line: String,
    pub(crate) peers_line: String,
    pub(crate) online_peer_names: Vec<String>,
    pub(crate) has_tv_wake: bool,
    pub(crate) has_panel_power_off: bool,
    pub(crate) has_av_hz: bool,
    pub(crate) has_dock_watcher: bool,
    pub(crate) dock_auto_desktop: Option<bool>,
    pub(crate) dock_connected: bool,
    pub(crate) bazzite_label: Option<String>,
    pub(crate) session_kind: String,
    pub(crate) in_gamescope: bool,
    pub(crate) can_switch_to_gamemode: bool,
    pub(crate) can_switch_to_desktop: bool,
    pub(crate) can_suspend: bool,
    pub(crate) pending_update: Option<String>,
    pub(crate) wol_ready: bool,
    pub(crate) workload_quiesced: bool,
    pub(crate) module_enabled: HashMap<String, bool>,
}

pub(crate) fn call_rpc(
    client: &reqwest::blocking::Client,
    method: &str,
    params: Value,
) -> Option<Value> {
    let url = format!("{BASE_URL}/hrpc/v1/call");
    let resp = client
        .post(url)
        .json(&json!({ "target": "local", "method": method, "params": params }))
        .send()
        .ok()?;
    let body: Value = resp.json().ok()?;
    if body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        body.get("result").cloned()
    } else {
        None
    }
}

pub(crate) fn fetch_snapshot(client: &reqwest::blocking::Client) -> TraySnapshot {
    let edge = client
        .get(format!("{BASE_URL}/edge/v1/status"))
        .send()
        .ok()
        .and_then(|r| r.json::<EdgeStatus>().ok());
    let Some(edge) = edge else {
        return TraySnapshot {
            online: false,
            active_slot: String::new(),
            status_line: "HRPC Edge: Offline".into(),
            active_mode: String::new(),
            thermal_summary: None,
            battery_pct: None,
            charge_limit_pct: None,
            full_charge_once: false,
            tdp_w: None,
            comfy_line: "ComfyUI: —".into(),
            lm_line: "LM-Runner: —".into(),
            bridge_url: "http://127.0.0.1:8089/".into(),
            vram_gb: 96,
            controllers_line: "Controllers: —".into(),
            peers_line: "Fleet Peers: —".into(),
            online_peer_names: Vec::new(),
            has_tv_wake: false,
            has_panel_power_off: false,
            has_av_hz: false,
            has_dock_watcher: false,
            dock_auto_desktop: None,
            dock_connected: false,
            bazzite_label: None,
            session_kind: String::new(),
            in_gamescope: false,
            can_switch_to_gamemode: false,
            can_switch_to_desktop: false,
            can_suspend: false,
            pending_update: None,
            wol_ready: false,
            workload_quiesced: false,
            module_enabled: HashMap::new(),
        };
    };

    let workload_quiesced = client
        .get(format!("{BASE_URL}/hrpc/v1/manifest"))
        .send()
        .ok()
        .and_then(|r| r.json::<hrpc_proto::NodeManifest>().ok())
        .map(|m| m.workload_quiesced)
        .unwrap_or(false);

    let active_slot = edge.active_slot.as_str().to_uppercase();
    let rss_mb = edge.total_rss_bytes as f64 / 1_048_576.0;
    let mut cpu_s = "—".to_string();
    let mut gpu_s = "—".to_string();
    let mut wall_s = "—".to_string();
    let mut bat_s = String::new();
    let mut battery_pct = None;

    if let Some(t) = call_rpc(client, "telemetry.snapshot", json!({})) {
        if let Some(ct) = t.pointer("/cpu/temp_c").and_then(|v| v.as_f64()) {
            cpu_s = format!("{ct:.0}°C");
        }
        if let Some(gt) = t.pointer("/gpu/temp_c").and_then(|v| v.as_f64()) {
            gpu_s = format!("{gt:.0}°C");
        }
        if let Some(pct) = t.pointer("/battery/percent").and_then(|v| v.as_u64()) {
            battery_pct = Some(pct);
            bat_s = format!(" • Bat {pct}%");
        }
    }
    if let Some(p) = call_rpc(client, "power.status", json!({}))
        && let Some(w) = p.pointer("/estimate/wall_w").and_then(|v| v.as_f64())
    {
        wall_s = format!("{w:.0}W");
    }

    let modules: Vec<ModuleStatus> = client
        .get(format!("{BASE_URL}/hrpc/v1/modules"))
        .send()
        .ok()
        .and_then(|r| r.json().ok())
        .unwrap_or_default();
    let has_tv_wake = modules
        .iter()
        .any(|m| m.enabled && m.capabilities.iter().any(|c| c == "tv_wake"));
    let has_panel_power_off = modules
        .iter()
        .any(|m| m.enabled && m.capabilities.iter().any(|c| c == "panel_power_off"));
    let has_av_hz = modules
        .iter()
        .any(|m| m.enabled && m.capabilities.iter().any(|c| c == "display_hz"));
    let has_dock_watcher = modules
        .iter()
        .any(|m| m.enabled && m.capabilities.iter().any(|c| c == "dock_desktop_watcher"));
    let tuning_enabled = modules.iter().any(|m| m.id == "tuning" && m.enabled);
    let av_enabled = modules.iter().any(|m| m.id == "av" && m.enabled);
    let ops_enabled = modules.iter().any(|m| m.id == "ops" && m.enabled);
    let ai_enabled = modules.iter().any(|m| m.id == "ai" && m.enabled);
    let lm_enabled = modules.iter().any(|m| m.id == "lmrunner" && m.enabled);
    let periph_enabled = modules.iter().any(|m| m.id == "peripherals" && m.enabled);
    let module_enabled: HashMap<String, bool> =
        modules.into_iter().map(|m| (m.id, m.enabled)).collect();

    let mut active_mode = String::new();
    let mut thermal_summary = None;
    let mut charge_limit_pct = None;
    let mut full_charge_once = false;
    let mut tdp_w = None;
    if tuning_enabled && let Some(tu) = call_rpc(client, "tuning.status", json!({})) {
        active_mode = tu
            .get("active_mode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        charge_limit_pct = tu.get("charge_limit_pct").and_then(|v| v.as_u64());
        full_charge_once = tu
            .get("full_charge_once")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        tdp_w = tu
            .pointer("/profile/spl_w")
            .and_then(|v| v.as_u64())
            .or_else(|| tu.pointer("/tdp/spl_w").and_then(|v| v.as_u64()));
        if let Some(th) = tu.get("thermal") {
            let mut parts = Vec::new();
            if let Some(pl1) = th.pointer("/rapl/pl1_w").and_then(|v| v.as_f64()) {
                parts.push(format!("PL1 {pl1:.0}W"));
            }
            if let Some(tcc) = th.pointer("/tcc/max_temp_c").and_then(|v| v.as_u64()) {
                parts.push(format!("TCC {tcc}°C"));
            }
            if !parts.is_empty() {
                thermal_summary = Some(parts.join(" • "));
            }
        }
    }

    let mut dock_auto_desktop = None;
    let mut dock_connected = false;
    if av_enabled && let Some(av) = call_rpc(client, "av.status", json!({})) {
        dock_auto_desktop = av
            .pointer("/dock_desktop/enabled")
            .and_then(|v| v.as_bool());
        dock_connected = av
            .get("dock_connected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    }

    let mut bazzite_label = None;
    let mut session_kind = String::new();
    let mut in_gamescope = false;
    let mut can_switch_to_gamemode = false;
    let mut can_switch_to_desktop = false;
    let mut can_suspend = false;
    let mut pending_update = None;
    let mut wol_ready = false;
    if ops_enabled && let Some(op) = call_rpc(client, "ops.status", json!({})) {
        if let Some(ifaces) = op.pointer("/wol/interfaces").and_then(|v| v.as_array()) {
            wol_ready = ifaces.iter().any(|iface| {
                iface
                    .get("nm_wol")
                    .and_then(|v| v.as_str())
                    .map(|m| m.contains("magic"))
                    .unwrap_or(false)
            });
        }
        if let Some(bz) = op.get("bazzite") {
            let pretty = bz
                .get("pretty_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Linux");
            let ostree = bz
                .get("ostree_version")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let s_label = bz
                .get("session_label")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let os_part = if !ostree.is_empty() {
                let short = ostree.split('.').next().unwrap_or(ostree);
                format!("{pretty} {short}")
            } else {
                pretty.to_string()
            };
            bazzite_label = Some(if s_label.is_empty() {
                os_part
            } else {
                format!("{os_part} • {s_label}")
            });
            session_kind = bz
                .get("session_kind")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            in_gamescope = bz
                .get("in_gamescope")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            can_switch_to_gamemode = bz
                .get("can_switch_to_gamemode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            can_switch_to_desktop = bz
                .get("can_switch_to_desktop")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            can_suspend = bz
                .get("can_suspend")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            pending_update = bz
                .get("pending_update")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
    }

    let (lm_line, bridge_url, vram_gb) = if lm_enabled {
        match call_rpc(client, "lmrunner.status", json!({})) {
            Some(lm) => {
                let runner = lm
                    .get("active_runner")
                    .and_then(|v| v.as_str())
                    .unwrap_or("idle");
                let br_up = lm
                    .get("bridge_online")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let br_url = lm
                    .get("bridge_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("http://127.0.0.1:8089/")
                    .to_string();
                let vgb = lm
                    .get("vram_mode_gb")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(96);
                (
                    format!(
                        "LM-Runner: {runner} • Bridge {} • {vgb} GB",
                        if br_up { "UP" } else { "OFF" }
                    ),
                    br_url,
                    vgb,
                )
            }
            None => (
                "LM-Runner: Unavailable".into(),
                "http://127.0.0.1:8089/".into(),
                96,
            ),
        }
    } else {
        (
            "LM-Runner: Module Off".into(),
            "http://127.0.0.1:8089/".into(),
            96,
        )
    };

    let comfy_line = if ai_enabled {
        match call_rpc(client, "ai.status", json!({})) {
            Some(a) => {
                let up = a
                    .get("comfy_running")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let n = a
                    .pointer("/comfy_slot/custom_nodes_count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                if up {
                    format!("ComfyUI: Online ({n} custom nodes)")
                } else {
                    format!("ComfyUI: Stopped ({n} custom nodes)")
                }
            }
            None => "ComfyUI: Unavailable".into(),
        }
    } else {
        "ComfyUI: Module Off".into()
    };

    let controllers_line = if periph_enabled {
        match call_rpc(client, "peripherals.status", json!({})) {
            Some(c) => {
                let total = c.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                let bt = c.get("bt").and_then(|v| v.as_u64()).unwrap_or(0);
                let usb = c.get("usb").and_then(|v| v.as_u64()).unwrap_or(0);
                format!("Connected: {total}/8 (BT {bt}, USB {usb})")
            }
            None => "Controllers: Unavailable".into(),
        }
    } else {
        "Controllers: Module Off".into()
    };

    let peers: Vec<PeerInfo> = client
        .get(format!("{BASE_URL}/hrpc/v1/peers"))
        .send()
        .ok()
        .and_then(|r| r.json().ok())
        .unwrap_or_default();
    let online_peer_names: Vec<String> = peers
        .iter()
        .filter(|p| p.online)
        .map(|p| p.name.clone())
        .collect();
    let peers_line = format!("Fleet Peers: {}/{} online", online_peer_names.len(), peers.len());

    TraySnapshot {
        online: true,
        status_line: format!(
            "CPU {cpu_s} • GPU {gpu_s}{bat_s} • Wall {wall_s} • Slot {active_slot} ({rss_mb:.1} MB)"
        ),
        active_slot,
        active_mode,
        thermal_summary,
        battery_pct,
        charge_limit_pct,
        full_charge_once,
        tdp_w,
        comfy_line,
        lm_line,
        bridge_url,
        vram_gb,
        controllers_line,
        peers_line,
        online_peer_names,
        has_tv_wake,
        has_panel_power_off,
        has_av_hz,
        has_dock_watcher,
        dock_auto_desktop,
        dock_connected,
        bazzite_label,
        session_kind,
        in_gamescope,
        can_switch_to_gamemode,
        can_switch_to_desktop,
        can_suspend,
        pending_update,
        wol_ready,
        workload_quiesced,
        module_enabled,
    }
}

#[cfg(target_os = "windows")]
fn acquire_single_instance() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\HRPC_TRAY_MUTEX\0".encode_utf16().collect();
    unsafe {
        let h = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
        if h.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn acquire_single_instance() -> bool {
    use std::fs::{File, OpenOptions};
    use std::os::unix::io::AsRawFd;
    use std::sync::OnceLock;

    static TRAY_LOCK: OnceLock<File> = OnceLock::new();
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;

    let lock_path = hrpc_hal::runtime_dir().join("hrpc-tray.lock");
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(file) = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return true;
    };
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return false;
    }
    let _ = TRAY_LOCK.set(file);
    true
}

#[cfg(target_os = "macos")]
mod macos_app {
    use std::ffi::{c_char, c_void};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {
        static NSDefaultRunLoopMode: *mut c_void;
    }
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    pub fn init() -> *mut c_void {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let msg_ptr0: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_set_policy: extern "C" fn(*mut c_void, *mut c_void, isize) -> i8 =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_void0: extern "C" fn(*mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());

            let cls = objc_getClass(c"NSApplication".as_ptr());
            let app = msg_ptr0(cls, sel_registerName(c"sharedApplication".as_ptr()));
            if !app.is_null() {
                // NSApplicationActivationPolicyAccessory = 1 (menu bar icon only, no Dock icon).
                let _ = msg_set_policy(
                    app,
                    sel_registerName(c"setActivationPolicy:".as_ptr()),
                    1,
                );
                msg_void0(app, sel_registerName(c"finishLaunching".as_ptr()));
            }
            objc_autoreleasePoolPop(pool);
            app
        }
    }

    pub fn pump_events(app: *mut c_void, wait_secs: f64) {
        if app.is_null() {
            std::thread::sleep(std::time::Duration::from_secs_f64(wait_secs.max(0.005)));
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let msg_date_now: extern "C" fn(*mut c_void, *mut c_void, f64) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_ptr0: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_next_event: extern "C" fn(
                *mut c_void,
                *mut c_void,
                usize,
                *mut c_void,
                *mut c_void,
                i8,
            ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
            let msg_send_event: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_void0: extern "C" fn(*mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());

            let ns_date_cls = objc_getClass(c"NSDate".as_ptr());
            let sel_next = sel_registerName(
                c"nextEventMatchingMask:untilDate:inMode:dequeue:".as_ptr(),
            );
            let sel_send = sel_registerName(c"sendEvent:".as_ptr());
            let mode = NSDefaultRunLoopMode;

            let until = msg_date_now(
                ns_date_cls,
                sel_registerName(c"dateWithTimeIntervalSinceNow:".as_ptr()),
                wait_secs,
            );
            let mut ev = msg_next_event(app, sel_next, usize::MAX, until, mode, 1);
            let distant_past = msg_ptr0(ns_date_cls, sel_registerName(c"distantPast".as_ptr()));
            while !ev.is_null() {
                msg_send_event(app, sel_send, ev);
                ev = msg_next_event(app, sel_next, usize::MAX, distant_past, mode, 1);
            }
            msg_void0(app, sel_registerName(c"updateWindows".as_ptr()));
            objc_autoreleasePoolPop(pool);
        }
    }
}

pub(crate) fn spawn_action(method: &'static str, params: Value) {
    std::thread::spawn(move || {
        if let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(12))
            .build()
        {
            let _ = call_rpc(&client, method, params);
        }
    });
}

pub(crate) fn spawn_edge_post(path: &'static str) {
    std::thread::spawn(move || {
        if let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(25))
            .build()
        {
            let _ = client.post(format!("{BASE_URL}{path}")).json(&json!({})).send();
        }
    });
}

pub(crate) fn spawn_toggle_module(id: String, enabled: bool) {
    std::thread::spawn(move || {
        if let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
        {
            let _ = client
                .post(format!("{BASE_URL}/hrpc/v1/modules/{id}/toggle"))
                .json(&json!({ "enabled": enabled }))
                .send();
        }
    });
}

pub(crate) fn toggle_native_glass_ui(tab: Option<&str>) {
    #[cfg(target_os = "windows")]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetForegroundWindow, IsIconic, IsWindowVisible, PostMessageW,
            SetForegroundWindow, ShowWindow, SW_RESTORE, WM_CLOSE,
        };
        let title: Vec<u16> = "HRPC Liquid Glass\0".encode_utf16().collect();
        unsafe {
            if let Ok(hwnd) = FindWindowW(None, PCWSTR(title.as_ptr()))
                && !hwnd.0.is_null()
            {
                let visible = IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool();
                let foreground = GetForegroundWindow() == hwnd;
                if tab.is_none() && visible && foreground {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                } else {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(hwnd);
                }
                return;
            }
        }
    }

    let bin_name = if cfg!(target_os = "windows") {
        "hrpc-ui-glass.exe"
    } else {
        "hrpc-ui-glass"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let ui_bin = dir.join(bin_name);
        if ui_bin.exists() {
            let mut cmd = std::process::Command::new(&ui_bin);
            if let Some(t) = tab {
                cmd.args(["--tab", t]);
            }
            hrpc_hal::hide_console_command(&mut cmd);
            if cmd.spawn().is_ok() {
                return;
            }
        }
    }
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME") {
        let fallback = std::path::PathBuf::from(home).join(".local/bin").join(bin_name);
        if fallback.exists() {
            let mut cmd = std::process::Command::new(&fallback);
            if let Some(t) = tab {
                cmd.args(["--tab", t]);
            }
            if cmd.spawn().is_ok() {
                return;
            }
        }
    }
    let url = match tab {
        Some(t) => format!("{BASE_URL}/#{t}"),
        None => BASE_URL.to_string(),
    };
    let _ = hrpc_hal::open_url_in_browser(&url);
}

fn main() {
    if !acquire_single_instance() {
        return;
    }
    hrpc_hal::lower_background_priority();

    #[cfg(target_os = "linux")]
    {
        linux_sni::run_linux_tray();
    }
    #[cfg(not(target_os = "linux"))]
    {
        run_desktop_muda_tray();
    }
}

#[cfg(not(target_os = "linux"))]
fn run_desktop_muda_tray() {

    #[cfg(target_os = "macos")]
    let ns_app = macos_app::init();

    let (rgba, w, h) = icon::tray_icon_rgba();
    let Ok(tray_icon_img) = Icon::from_rgba(rgba, w, h) else {
        return;
    };

    let menu = Menu::new();
    let item_open = MenuItem::new("Open / Toggle HRPC Liquid Glass UI", true, None);
    let item_open_web = MenuItem::new("Open Web Dashboard (Browser)", true, None);
    let item_status = MenuItem::new("HRPC Edge: Connecting…", false, None);
    let item_peers = MenuItem::new("Fleet Peers: —", false, None);

    let item_silent = MenuItem::new("Mode: Silent (Eco)", true, None);
    let item_balanced = MenuItem::new("Mode: Balanced", true, None);
    let item_turbo = MenuItem::new("Mode: Turbo", true, None);

    let sub_modules = Submenu::new("Modules (Hot-Plug)", true);
    let mut mod_checks: Vec<(String, CheckMenuItem)> = Vec::new();
    for &(id, label) in MODULE_ITEMS {
        let chk = CheckMenuItem::new(label, true, id != "ds_bt_mic", None);
        let _ = sub_modules.append(&chk);
        mod_checks.push((id.to_string(), chk));
    }

    let sub_ai = Submenu::new("AI / ComfyUI & CivitAI", true);
    let item_comfy_status = MenuItem::new("ComfyUI: —", false, None);
    let item_comfy_launch = MenuItem::new("Launch ComfyUI", true, None);
    let item_comfy_stop = MenuItem::new("Stop ComfyUI", true, None);
    let item_comfy_free = MenuItem::new("Free ComfyUI VRAM", true, None);
    let item_comfy_open = MenuItem::new("Open ComfyUI Web UI", true, None);
    let item_models_studio = MenuItem::new("Open Model Studio (Local / Sorter / CivitAI)", true, None);
    let item_ai_tab = MenuItem::new("Open AI & CivitAI Tab", true, None);
    let _ = sub_ai.append_items(&[
        &item_comfy_status,
        &PredefinedMenuItem::separator(),
        &item_comfy_launch,
        &item_comfy_stop,
        &item_comfy_free,
        &PredefinedMenuItem::separator(),
        &item_comfy_open,
        &item_models_studio,
        &item_ai_tab,
    ]);

    let sub_lm = Submenu::new("LM-Runner / Local LLM", true);
    let item_lm_status = MenuItem::new("LM-Runner: —", false, None);
    let item_lm_chat = MenuItem::new("Open LM Chat (Web)", true, None);
    let item_lm_gufo = MenuItem::new("Switch Runner: Gufo", true, None);
    let item_lm_hb = MenuItem::new("Switch Runner: halo-box", true, None);
    let item_lm_lem = MenuItem::new("Switch Runner: Lemonade", true, None);
    let item_lm_pair = MenuItem::new("Switch Runner: Coding Pair", true, None);
    let item_lm_stop = MenuItem::new("Stop Active LLM", true, None);
    let item_lm_bridge = MenuItem::new("Restart Search Bridge (:8089)", true, None);
    let item_lm_vram = MenuItem::new("Toggle VRAM Mode (64 / 96 GB)", true, None);
    let item_lm_tab = MenuItem::new("Open LLM Tab (Glass UI)", true, None);
    let _ = sub_lm.append_items(&[
        &item_lm_status,
        &PredefinedMenuItem::separator(),
        &item_lm_chat,
        &item_lm_tab,
        &PredefinedMenuItem::separator(),
        &item_lm_gufo,
        &item_lm_hb,
        &item_lm_lem,
        &item_lm_pair,
        &item_lm_stop,
        &PredefinedMenuItem::separator(),
        &item_lm_bridge,
        &item_lm_vram,
    ]);

    let sub_ctrl = Submenu::new("Controllers", true);
    let item_ctrl_status = MenuItem::new("Connected: —", false, None);
    let item_ctrl_disconnect = MenuItem::new("Disconnect All Controllers", true, None);
    let _ = sub_ctrl.append_items(&[
        &item_ctrl_status,
        &PredefinedMenuItem::separator(),
        &item_ctrl_disconnect,
    ]);

    let item_hz = MenuItem::new("Toggle Refresh Rate (60 / Max Hz)", true, None);
    let item_av_extra = MenuItem::new("External AV: Detecting…", false, None);
    let item_swap = MenuItem::new("Hot-Swap Daemon Slot (A ↔ B)", true, None);
    let item_quit_tray = MenuItem::new("Quit HRPC Tray", true, None);
    let item_stop_all = MenuItem::new("Stop HRPC Service & Tray", true, None);

    let _ = menu.append_items(&[
        &item_open,
        &item_open_web,
        &item_status,
        &item_peers,
        &PredefinedMenuItem::separator(),
        &item_silent,
        &item_balanced,
        &item_turbo,
        &PredefinedMenuItem::separator(),
        &sub_modules,
        &sub_ai,
        &sub_lm,
        &sub_ctrl,
        &PredefinedMenuItem::separator(),
        &item_hz,
        &item_av_extra,
        &item_swap,
        &PredefinedMenuItem::separator(),
        &item_quit_tray,
        &item_stop_all,
    ]);

    let Ok(tray) = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(cfg!(target_os = "macos"))
        .with_tooltip("HRPC Management Tray")
        .with_icon(tray_icon_img)
        .build()
    else {
        return;
    };

    let shared = Arc::new(Mutex::new(TraySnapshot::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let shared_bg = Arc::clone(&shared);
    let stop_bg = Arc::clone(&stop);

    std::thread::Builder::new()
        .name("hrpc-tray-poll".into())
        .spawn(move || {
            let Ok(client) = reqwest::blocking::Client::builder()
                .timeout(Duration::from_millis(1800))
                .build()
            else {
                return;
            };
            while !stop_bg.load(Ordering::Relaxed) {
                let snap = fetch_snapshot(&client);
                let slices = if snap.workload_quiesced { 150 } else { 25 };
                *shared_bg.lock() = snap;
                for _ in 0..slices {
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .ok();

    let id_open = item_open.id().clone();
    let id_open_web = item_open_web.id().clone();
    let id_silent = item_silent.id().clone();
    let id_balanced = item_balanced.id().clone();
    let id_turbo = item_turbo.id().clone();
    let id_comfy_launch = item_comfy_launch.id().clone();
    let id_comfy_stop = item_comfy_stop.id().clone();
    let id_comfy_free = item_comfy_free.id().clone();
    let id_comfy_open = item_comfy_open.id().clone();
    let id_models_studio = item_models_studio.id().clone();
    let id_ai_tab = item_ai_tab.id().clone();
    let id_lm_chat = item_lm_chat.id().clone();
    let id_lm_gufo = item_lm_gufo.id().clone();
    let id_lm_hb = item_lm_hb.id().clone();
    let id_lm_lem = item_lm_lem.id().clone();
    let id_lm_pair = item_lm_pair.id().clone();
    let id_lm_stop = item_lm_stop.id().clone();
    let id_lm_bridge = item_lm_bridge.id().clone();
    let id_lm_vram = item_lm_vram.id().clone();
    let id_lm_tab = item_lm_tab.id().clone();
    let id_ctrl_disconnect = item_ctrl_disconnect.id().clone();
    let id_hz = item_hz.id().clone();
    let id_av_extra = item_av_extra.id().clone();
    let id_swap = item_swap.id().clone();
    let id_quit_tray = item_quit_tray.id().clone();
    let id_stop_all = item_stop_all.id().clone();
    let mod_ids: Vec<(muda::MenuId, String, CheckMenuItem)> = mod_checks
        .into_iter()
        .map(|(k, chk)| (chk.id().clone(), k, chk))
        .collect();

    let menu_rx = MenuEvent::receiver();
    let tray_rx = TrayIconEvent::receiver();
    let mut tick = 0u32;
    let mut last_tray_toggle = Instant::now() - Duration::from_secs(2);

    loop {
        #[cfg(target_os = "windows")]
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
            };
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }

        while let Ok(ev) = tray_rx.try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
                && last_tray_toggle.elapsed() > Duration::from_millis(260)
            {
                last_tray_toggle = Instant::now();
                toggle_native_glass_ui(None);
            }
        }

        while let Ok(ev) = menu_rx.try_recv() {
            if ev.id == id_open {
                toggle_native_glass_ui(None);
            } else if ev.id == id_open_web {
                let _ = hrpc_hal::open_url_in_browser(BASE_URL);
            } else if ev.id == id_silent {
                spawn_action("tuning.set_mode", json!({ "mode": "silent" }));
            } else if ev.id == id_balanced {
                spawn_action("tuning.set_mode", json!({ "mode": "balanced" }));
            } else if ev.id == id_turbo {
                spawn_action("tuning.set_mode", json!({ "mode": "turbo" }));
            } else if ev.id == id_comfy_launch {
                spawn_action("ai.comfy_launch", json!({}));
            } else if ev.id == id_comfy_stop {
                spawn_action("ai.comfy_stop", json!({}));
            } else if ev.id == id_comfy_free {
                spawn_action("ai.comfy_free", json!({}));
            } else if ev.id == id_comfy_open {
                let _ = hrpc_hal::open_url_in_browser("http://127.0.0.1:8188");
            } else if ev.id == id_models_studio {
                let _ = hrpc_hal::open_url_in_browser(&format!("{BASE_URL}/models"));
            } else if ev.id == id_ai_tab {
                toggle_native_glass_ui(Some("ai"));
            } else if ev.id == id_lm_chat {
                let url = shared.lock().bridge_url.clone();
                let _ = hrpc_hal::open_url_in_browser(if url.is_empty() {
                    "http://127.0.0.1:8089/"
                } else {
                    &url
                });
            } else if ev.id == id_lm_tab {
                toggle_native_glass_ui(Some("lmrunner"));
            } else if ev.id == id_lm_gufo {
                spawn_action("lmrunner.switch_runner", json!({ "runner": "gufo" }));
            } else if ev.id == id_lm_hb {
                spawn_action("lmrunner.switch_runner", json!({ "runner": "halobox" }));
            } else if ev.id == id_lm_lem {
                spawn_action("lmrunner.switch_runner", json!({ "runner": "lemonade" }));
            } else if ev.id == id_lm_pair {
                spawn_action("lmrunner.switch_runner", json!({ "runner": "pair" }));
            } else if ev.id == id_lm_stop {
                spawn_action("lmrunner.stop_all_llm", json!({}));
            } else if ev.id == id_lm_bridge {
                spawn_action("lmrunner.bridge_start", json!({ "restart": true }));
            } else if ev.id == id_lm_vram {
                let next_gb = if shared.lock().vram_gb <= 64 { 96 } else { 64 };
                spawn_action("lmrunner.set_vram_mode", json!({ "gb": next_gb }));
            } else if ev.id == id_ctrl_disconnect {
                spawn_action("peripherals.disconnect_all", json!({}));
            } else if ev.id == id_hz {
                spawn_action("av.toggle_hz", json!({}));
            } else if ev.id == id_av_extra {
                let snap = shared.lock().clone();
                if snap.has_tv_wake {
                    spawn_action("av.wake_tv", json!({}));
                } else if snap.has_panel_power_off {
                    spawn_action("av.toggle_panel", json!({}));
                }
            } else if ev.id == id_swap {
                spawn_edge_post("/edge/v1/swap");
            } else if ev.id == id_quit_tray {
                stop.store(true, Ordering::SeqCst);
                drop(tray);
                return;
            } else if ev.id == id_stop_all {
                stop.store(true, Ordering::SeqCst);
                spawn_edge_post("/edge/v1/shutdown");
                std::thread::sleep(Duration::from_millis(250));
                drop(tray);
                return;
            } else if let Some((_, mod_key, chk)) = mod_ids.iter().find(|(mid, _, _)| *mid == ev.id)
            {
                let next_enabled = chk.is_checked();
                spawn_toggle_module(mod_key.clone(), next_enabled);
            }
        }

        tick = tick.wrapping_add(1);
        if tick % 20 == 0 {
            let snap = shared.lock().clone();
            item_status.set_text(&snap.status_line);
            item_peers.set_text(&snap.peers_line);
            item_comfy_status.set_text(&snap.comfy_line);
            item_lm_status.set_text(&snap.lm_line);
            item_ctrl_status.set_text(&snap.controllers_line);
            if snap.has_tv_wake {
                item_av_extra.set_text("Wake LG C1 TV");
                item_av_extra.set_enabled(true);
            } else if snap.has_panel_power_off {
                item_av_extra.set_text("Toggle Built-In Panel");
                item_av_extra.set_enabled(true);
            } else {
                item_av_extra.set_text("External AV: N/A");
                item_av_extra.set_enabled(false);
            }
            let has_tuning = snap.module_enabled.contains_key("tuning");
            item_silent.set_enabled(has_tuning);
            item_balanced.set_enabled(has_tuning);
            item_turbo.set_enabled(has_tuning);
            item_hz.set_enabled(snap.module_enabled.contains_key("av"));
            for (_, mod_key, chk) in &mod_ids {
                if let Some(&en) = snap.module_enabled.get(mod_key) {
                    chk.set_enabled(true);
                    chk.set_checked(en);
                } else {
                    chk.set_checked(false);
                    chk.set_enabled(false);
                }
            }
            let tip = if snap.online {
                format!("HRPC • {}", snap.status_line)
            } else {
                "HRPC (Edge Offline)".to_string()
            };
            let _ = tray.set_tooltip(Some(tip));
        }

        #[cfg(target_os = "macos")]
        macos_app::pump_events(ns_app, 0.03);
        #[cfg(not(target_os = "macos"))]
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn module_items_contain_core_ids_without_duplicates() {
        let mut seen = HashSet::new();
        for &(id, label) in MODULE_ITEMS {
            assert!(!label.is_empty(), "empty label for {id}");
            assert!(seen.insert(id), "duplicate module id '{id}'");
        }
        for required in ["compute", "assets", "library", "telemetry", "power"] {
            assert!(seen.contains(required), "missing required module '{required}'");
        }
    }
}
