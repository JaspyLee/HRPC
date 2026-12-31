#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ultra-light hot-pluggable HRPC management tray talking exclusively to `hrpc-edge` (`127.0.0.1:7472`).
//! Survives live Slot A <-> Slot B daemon upgrades without closing or dropping responsiveness.

mod icon;

use hrpc_proto::{EdgeStatus, ModuleStatus, PeerInfo};
use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

const BASE_URL: &str = "http://127.0.0.1:7472";
const MODULE_ITEMS: &[(&str, &str)] = &[
    ("power", "Wall Power Estimator"),
    ("telemetry", "Hardware Telemetry"),
    ("tuning", "Performance & Tuning"),
    ("surfaces", "RYUO III & Aura RGB"),
    ("peripherals", "Controllers & Haptics"),
    ("ds_bt_mic", "DualSense BT Mic Bridge"),
    ("av", "Display & LG C1 AV"),
    ("ops", "Services, Updates & Logs"),
    ("ai", "AI / ComfyUI & CivitAI"),
    ("lmrunner", "LM-Runner / Local LLM"),
];

#[derive(Default, Clone)]
struct TraySnapshot {
    online: bool,
    status_line: String,
    comfy_line: String,
    controllers_line: String,
    peers_line: String,
    module_enabled: HashMap<String, bool>,
}

fn call_rpc(client: &reqwest::blocking::Client, method: &str, params: Value) -> Option<Value> {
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

fn fetch_snapshot(client: &reqwest::blocking::Client) -> TraySnapshot {
    let edge = client
        .get(format!("{BASE_URL}/edge/v1/status"))
        .send()
        .ok()
        .and_then(|r| r.json::<EdgeStatus>().ok());
    let Some(edge) = edge else {
        return TraySnapshot {
            online: false,
            status_line: "HRPC Edge: Offline".into(),
            comfy_line: "ComfyUI: —".into(),
            controllers_line: "Controllers: —".into(),
            peers_line: "Fleet Peers: —".into(),
            module_enabled: HashMap::new(),
        };
    };

    let rss_mb = edge.total_rss_bytes as f64 / 1_048_576.0;
    let mut cpu_s = "—".to_string();
    let mut gpu_s = "—".to_string();
    let mut wall_s = "—".to_string();
    let mut bat_s = String::new();

    if let Some(t) = call_rpc(client, "telemetry.snapshot", json!({})) {
        if let Some(ct) = t.pointer("/cpu/temp_c").and_then(|v| v.as_f64()) {
            cpu_s = format!("{ct:.0}°C");
        }
        if let Some(gt) = t.pointer("/gpu/temp_c").and_then(|v| v.as_f64()) {
            gpu_s = format!("{gt:.0}°C");
        }
        if let Some(pct) = t.pointer("/battery/percent").and_then(|v| v.as_u64()) {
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
    let module_enabled: HashMap<String, bool> =
        modules.into_iter().map(|m| (m.id, m.enabled)).collect();

    let comfy_line = match call_rpc(client, "ai.status", json!({})) {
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
        None => "ComfyUI: Module Off".into(),
    };

    let controllers_line = match call_rpc(client, "peripherals.status", json!({})) {
        Some(c) => {
            let total = c.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
            let bt = c.get("bt").and_then(|v| v.as_u64()).unwrap_or(0);
            let usb = c.get("usb").and_then(|v| v.as_u64()).unwrap_or(0);
            format!("Connected: {total}/8 (BT {bt}, USB {usb})")
        }
        None => "Controllers: Module Off".into(),
    };

    let peers: Vec<PeerInfo> = client
        .get(format!("{BASE_URL}/hrpc/v1/peers"))
        .send()
        .ok()
        .and_then(|r| r.json().ok())
        .unwrap_or_default();
    let online_peers = peers.iter().filter(|p| p.online).count();
    let peers_line = format!("Fleet Peers: {online_peers}/{} online", peers.len());

    TraySnapshot {
        online: true,
        status_line: format!(
            "CPU {cpu_s} • GPU {gpu_s}{bat_s} • Wall {wall_s} • Slot {} ({rss_mb:.1} MB)",
            edge.active_slot.as_str().to_uppercase()
        ),
        comfy_line,
        controllers_line,
        peers_line,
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

fn spawn_action(method: &'static str, params: Value) {
    std::thread::spawn(move || {
        if let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(12))
            .build()
        {
            let _ = call_rpc(&client, method, params);
        }
    });
}

fn spawn_edge_post(path: &'static str) {
    std::thread::spawn(move || {
        if let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(25))
            .build()
        {
            let _ = client.post(format!("{BASE_URL}{path}")).json(&json!({})).send();
        }
    });
}

fn spawn_toggle_module(id: String, enabled: bool) {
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

fn toggle_native_glass_ui(tab: Option<&str>) {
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
    let url = match tab {
        Some(t) => format!("{BASE_URL}/#{t}"),
        None => BASE_URL.to_string(),
    };
    let _ = hrpc_hal::open_url_in_browser(&url);
}

fn main() {
    #[cfg(target_os = "windows")]
    if !acquire_single_instance() {
        return;
    }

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
    let item_smart_sorter = MenuItem::new("Open Model Studio (Local / Sorter / CivitAI)", true, None);
    let item_ai_tab = MenuItem::new("Open AI & CivitAI Tab", true, None);
    let _ = sub_ai.append_items(&[
        &item_comfy_status,
        &PredefinedMenuItem::separator(),
        &item_comfy_launch,
        &item_comfy_stop,
        &item_comfy_free,
        &PredefinedMenuItem::separator(),
        &item_comfy_open,
        &item_smart_sorter,
        &item_ai_tab,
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
    let item_wake_tv = MenuItem::new("Wake LG C1 TV", true, None);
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
        &sub_ctrl,
        &PredefinedMenuItem::separator(),
        &item_hz,
        &item_wake_tv,
        &item_swap,
        &PredefinedMenuItem::separator(),
        &item_quit_tray,
        &item_stop_all,
    ]);

    let Ok(tray) = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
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
                *shared_bg.lock() = snap;
                for _ in 0..25 {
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
    let id_smart_sorter = item_smart_sorter.id().clone();
    let id_ai_tab = item_ai_tab.id().clone();
    let id_ctrl_disconnect = item_ctrl_disconnect.id().clone();
    let id_hz = item_hz.id().clone();
    let id_wake_tv = item_wake_tv.id().clone();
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
            } else if ev.id == id_smart_sorter {
                let _ = hrpc_hal::open_url_in_browser(&format!("{BASE_URL}/models"));
            } else if ev.id == id_ai_tab {
                toggle_native_glass_ui(Some("ai"));
            } else if ev.id == id_ctrl_disconnect {
                spawn_action("peripherals.disconnect_all", json!({}));
            } else if ev.id == id_hz {
                spawn_action("av.toggle_hz", json!({}));
            } else if ev.id == id_wake_tv {
                spawn_action("av.wake_tv", json!({}));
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
            item_ctrl_status.set_text(&snap.controllers_line);
            for (_, mod_key, chk) in &mod_ids {
                if let Some(&en) = snap.module_enabled.get(mod_key) {
                    chk.set_checked(en);
                }
            }
            let tip = if snap.online {
                format!("HRPC • {}", snap.status_line)
            } else {
                "HRPC (Edge Offline)".to_string()
            };
            let _ = tray.set_tooltip(Some(tip));
        }

        std::thread::sleep(Duration::from_millis(30));
    }
}
