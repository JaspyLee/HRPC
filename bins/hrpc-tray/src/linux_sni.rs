//! Native zero-GTK Linux system tray (`org.kde.StatusNotifierItem` + `com.canonical.dbusmenu`)
//! and Bazzite / KDE Plasma 6 / SteamOS core system synthesizer powered by pure-Rust `zbus`.
//!
//! Designed for both:
//! - Desktop Bazzite / KDE Plasma 6 (`pc-i7-8700-4060`): live thermal/NVML/power telemetry,
//!   PowerDevil/`tuned-ppd` sync, `systemd-logind` sleep/wake SMM fan safety hook, WoL suspend.
//! - Handheld Bazzite / SteamOS (`rog-ally-x`): seamless Desktop Mode <-> Gamescope Gaming Mode
//!   session switching, automatic `StatusNotifierWatcher` re-registration on Plasma return,
//!   Battery Care charge limits, and Dock Auto-Desktop toggle.

use crate::{
    call_rpc, fetch_snapshot, icon, spawn_action, spawn_edge_post, spawn_toggle_module,
    toggle_native_glass_ui, TraySnapshot, BASE_URL, MODULE_ITEMS,
};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use zbus::message::Type as MessageType;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str, Value};
use zbus::{interface, Connection, MatchRule};

const SNI_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const SNW_BUS: &str = "org.kde.StatusNotifierWatcher";
const SNW_PATH: &str = "/StatusNotifierWatcher";
const SNW_IFACE: &str = "org.kde.StatusNotifierWatcher";
const PPD_BUS: &str = "org.freedesktop.UPower.PowerProfiles";
const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
const LOGIN1_BUS: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_IFACE: &str = "org.freedesktop.login1.Manager";
const NOTIFY_BUS: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

type MenuNodeTuple = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// Converts RGBA byte order (`[R, G, B, A]`) into network/big-endian ARGB32 (`[A, R, G, B]`)
/// required by `org.kde.StatusNotifierItem.IconPixmap`.
pub fn rgba_to_sni_argb32(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        out.push(px[3]);
        out.push(px[0]);
        out.push(px[1]);
        out.push(px[2]);
    }
    out
}

/// Maps `org.freedesktop.UPower.PowerProfiles` (`power-saver` / `balanced` / `performance`)
/// to HRPC `tuning.set_mode` keys.
pub fn power_profile_to_hrpc_mode(profile: &str) -> Option<&'static str> {
    match profile.trim().to_ascii_lowercase().as_str() {
        "power-saver" | "quiet" | "low-power" | "silent" => Some("silent"),
        "balanced" | "balanced-performance" => Some("balanced"),
        "performance" | "turbo" => Some("turbo"),
        _ => None,
    }
}

pub fn next_power_mode(current: &str) -> &'static str {
    match current.trim().to_ascii_lowercase().as_str() {
        "silent" => "balanced",
        "balanced" => "turbo",
        _ => "silent",
    }
}

fn escape_dbusmenu_label(label: &str) -> String {
    label.replace('_', "__")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    None,
    OpenGlass(Option<&'static str>),
    OpenWeb,
    SetMode(&'static str),
    SetChargeLimit(u64, bool),
    SwitchToGameMode,
    SwitchToDesktop,
    ToggleHz,
    ToggleDockAutoDesktop(bool),
    Suspend,
    ToggleNotifications,
    ToggleModule { id: String, enabled: bool },
    ComfyLaunch,
    ComfyStop,
    ComfyFree,
    OpenUrl(&'static str),
    OpenBridgeUrl,
    OpenModelsUrl,
    LmSwitch(&'static str),
    LmStop,
    LmBridgeRestart,
    LmToggleVram,
    DisconnectAllControllers,
    WakeTv,
    TogglePanel,
    HotSwapSlot,
    QuitTray,
    StopAll,
}

#[derive(Debug, Clone)]
pub struct MenuEntry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub is_separator: bool,
    pub toggle_type: Option<&'static str>, // "checkmark" or "radio"
    pub toggle_state: Option<i32>,         // 1 = checked, 0 = unchecked
    pub action: MenuAction,
    pub children: Vec<i32>,
}

#[derive(Debug, Clone)]
pub struct MenuTree {
    pub entries: HashMap<i32, MenuEntry>,
    pub root_children: Vec<i32>,
}

struct TreeBuilder {
    next_id: i32,
    entries: HashMap<i32, MenuEntry>,
}

impl TreeBuilder {
    fn new() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
        }
    }

    fn alloc(&mut self, entry: MenuEntry) -> i32 {
        let id = entry.id;
        self.entries.insert(id, entry);
        id
    }

    fn item(&mut self, label: impl Into<String>, enabled: bool, action: MenuAction) -> i32 {
        let id = self.next_id;
        self.next_id += 1;
        self.alloc(MenuEntry {
            id,
            label: label.into(),
            enabled,
            is_separator: false,
            toggle_type: None,
            toggle_state: None,
            action,
            children: Vec::new(),
        })
    }

    fn check_item(
        &mut self,
        label: impl Into<String>,
        enabled: bool,
        checked: bool,
        radio: bool,
        action: MenuAction,
    ) -> i32 {
        let id = self.next_id;
        self.next_id += 1;
        self.alloc(MenuEntry {
            id,
            label: label.into(),
            enabled,
            is_separator: false,
            toggle_type: Some(if radio { "radio" } else { "checkmark" }),
            toggle_state: Some(if checked { 1 } else { 0 }),
            action,
            children: Vec::new(),
        })
    }

    fn separator(&mut self) -> i32 {
        let id = self.next_id;
        self.next_id += 1;
        self.alloc(MenuEntry {
            id,
            label: String::new(),
            enabled: true,
            is_separator: true,
            toggle_type: None,
            toggle_state: None,
            action: MenuAction::None,
            children: Vec::new(),
        })
    }

    fn submenu(&mut self, label: impl Into<String>, children: Vec<i32>) -> i32 {
        let id = self.next_id;
        self.next_id += 1;
        self.alloc(MenuEntry {
            id,
            label: label.into(),
            enabled: !children.is_empty(),
            is_separator: false,
            toggle_type: None,
            toggle_state: None,
            action: MenuAction::None,
            children,
        })
    }
}

pub fn build_menu_tree(snap: &TraySnapshot, notifications_enabled: bool) -> MenuTree {
    let mut b = TreeBuilder::new();
    let mut root = Vec::new();

    root.push(b.item(
        "Open HRPC Liquid Glass UI",
        true,
        MenuAction::OpenGlass(None),
    ));
    root.push(b.item("Open Web Dashboard (Browser)", true, MenuAction::OpenWeb));
    root.push(b.item(&snap.status_line, false, MenuAction::None));
    if snap.online_peer_names.is_empty() {
        root.push(b.item(&snap.peers_line, false, MenuAction::None));
    } else {
        let mut peer_kids = Vec::new();
        for name in &snap.online_peer_names {
            peer_kids.push(b.item(format!("● {name}"), false, MenuAction::None));
        }
        peer_kids.push(b.separator());
        peer_kids.push(b.item("Open Fleet Tab", true, MenuAction::OpenGlass(Some("fleet"))));
        root.push(b.submenu(&snap.peers_line, peer_kids));
    }

    let has_tuning = snap.module_enabled.get("tuning").copied().unwrap_or(false);
    if has_tuning {
        root.push(b.separator());
        let mode = snap.active_mode.as_str();
        root.push(b.check_item(
            "Mode: Silent (Eco)",
            true,
            mode == "silent",
            true,
            MenuAction::SetMode("silent"),
        ));
        root.push(b.check_item(
            "Mode: Balanced",
            true,
            mode == "balanced",
            true,
            MenuAction::SetMode("balanced"),
        ));
        root.push(b.check_item(
            "Mode: Turbo",
            true,
            mode == "turbo",
            true,
            MenuAction::SetMode("turbo"),
        ));
        if let Some(ref th) = snap.thermal_summary {
            root.push(b.item(format!("Thermal: {th}"), false, MenuAction::None));
        }
        if let Some(tdp) = snap.tdp_w {
            root.push(b.item(format!("APU TDP: {tdp} W"), false, MenuAction::None));
        }
        if let Some(limit) = snap.charge_limit_pct {
            let mut bat_kids = Vec::new();
            if let Some(pct) = snap.battery_pct {
                bat_kids.push(b.item(format!("Battery: {pct}%"), false, MenuAction::None));
                bat_kids.push(b.separator());
            }
            bat_kids.push(b.check_item(
                "Charge Limit: 80% (Care)",
                true,
                limit == 80 && !snap.full_charge_once,
                true,
                MenuAction::SetChargeLimit(80, false),
            ));
            bat_kids.push(b.check_item(
                "Charge Limit: 100% (Full)",
                true,
                limit >= 100 && !snap.full_charge_once,
                true,
                MenuAction::SetChargeLimit(100, false),
            ));
            bat_kids.push(b.check_item(
                "Full Charge Once (100%)",
                true,
                snap.full_charge_once,
                false,
                MenuAction::SetChargeLimit(limit, true),
            ));
            root.push(b.submenu(format!("Battery Care ({limit}%)"), bat_kids));
        }
    }

    root.push(b.separator());

    // Bazzite / SteamOS / KDE System Synthesis submenu
    let mut sys_kids = Vec::new();
    if let Some(ref label) = snap.bazzite_label {
        sys_kids.push(b.item(label.clone(), false, MenuAction::None));
    } else if !snap.session_kind.is_empty() {
        sys_kids.push(b.item(format!("Session: {}", snap.session_kind), false, MenuAction::None));
    }
    if let Some(ref upd) = snap.pending_update {
        sys_kids.push(b.item(
            format!("Update Staged: {upd} (reboot to apply)"),
            false,
            MenuAction::None,
        ));
    }
    if !sys_kids.is_empty() {
        sys_kids.push(b.separator());
    }
    if snap.can_switch_to_gamemode {
        sys_kids.push(b.item(
            "Switch to Gaming Mode (SteamOS)",
            true,
            MenuAction::SwitchToGameMode,
        ));
    }
    if snap.can_switch_to_desktop {
        sys_kids.push(b.item(
            "Switch to Desktop Mode (Plasma)",
            true,
            MenuAction::SwitchToDesktop,
        ));
    }
    if snap.has_av_hz {
        sys_kids.push(b.item(
            "Toggle Refresh Rate (60 / Max Hz)",
            true,
            MenuAction::ToggleHz,
        ));
    }
    if snap.has_dock_watcher
        && let Some(auto_desk) = snap.dock_auto_desktop
    {
        let dock_tag = if snap.dock_connected { "Docked" } else { "Undocked" };
        sys_kids.push(b.check_item(
            format!("Dock Auto-Desktop ({dock_tag})"),
            true,
            auto_desk,
            false,
            MenuAction::ToggleDockAutoDesktop(!auto_desk),
        ));
    }
    if snap.has_tv_wake {
        sys_kids.push(b.item("Wake LG C1 TV", true, MenuAction::WakeTv));
    } else if snap.has_panel_power_off {
        sys_kids.push(b.item("Toggle Built-In Panel", true, MenuAction::TogglePanel));
    }
    if snap.can_suspend {
        let label = if snap.wol_ready {
            "Suspend (WoL Ready)"
        } else {
            "Suspend System"
        };
        sys_kids.push(b.item(label, true, MenuAction::Suspend));
    }
    sys_kids.push(b.check_item(
        "Desktop Notifications",
        true,
        notifications_enabled,
        false,
        MenuAction::ToggleNotifications,
    ));
    root.push(b.submenu("Bazzite & System", sys_kids));

    // Hot-plug modules submenu: capability-driven, showing ONLY modules registered on this host.
    let mut mod_kids = Vec::new();
    for &(id, label) in MODULE_ITEMS {
        if let Some(&enabled) = snap.module_enabled.get(id) {
            mod_kids.push(b.check_item(
                label,
                true,
                enabled,
                false,
                MenuAction::ToggleModule {
                    id: id.to_string(),
                    enabled: !enabled,
                },
            ));
        }
    }
    if !mod_kids.is_empty() {
        root.push(b.submenu("Modules (Hot-Plug)", mod_kids));
    }

    // Optional feature submenus shown only when registered and enabled on this node.
    if snap.module_enabled.get("ai").copied().unwrap_or(false) {
        let ai_kids = vec![
            b.item(&snap.comfy_line, false, MenuAction::None),
            b.separator(),
            b.item("Launch ComfyUI", true, MenuAction::ComfyLaunch),
            b.item("Stop ComfyUI", true, MenuAction::ComfyStop),
            b.item("Free ComfyUI VRAM", true, MenuAction::ComfyFree),
            b.separator(),
            b.item(
                "Open ComfyUI Web UI",
                true,
                MenuAction::OpenUrl("http://127.0.0.1:8188"),
            ),
            b.item("Open Model Studio", true, MenuAction::OpenModelsUrl),
            b.item("Open AI & CivitAI Tab", true, MenuAction::OpenGlass(Some("ai"))),
        ];
        root.push(b.submenu("AI / ComfyUI & CivitAI", ai_kids));
    }

    if snap.module_enabled.get("lmrunner").copied().unwrap_or(false) {
        let lm_kids = vec![
            b.item(&snap.lm_line, false, MenuAction::None),
            b.separator(),
            b.item("Open LM Chat (Web)", true, MenuAction::OpenBridgeUrl),
            b.item(
                "Open LLM Tab (Glass UI)",
                true,
                MenuAction::OpenGlass(Some("lmrunner")),
            ),
            b.separator(),
            b.item("Switch Runner: Gufo", true, MenuAction::LmSwitch("gufo")),
            b.item(
                "Switch Runner: halo-box",
                true,
                MenuAction::LmSwitch("halobox"),
            ),
            b.item(
                "Switch Runner: Lemonade",
                true,
                MenuAction::LmSwitch("lemonade"),
            ),
            b.item(
                "Switch Runner: Coding Pair",
                true,
                MenuAction::LmSwitch("pair"),
            ),
            b.item("Stop Active LLM", true, MenuAction::LmStop),
            b.separator(),
            b.item(
                "Restart Search Bridge (:8089)",
                true,
                MenuAction::LmBridgeRestart,
            ),
            b.item("Toggle VRAM Mode (64 / 96 GB)", true, MenuAction::LmToggleVram),
        ];
        root.push(b.submenu("LM-Runner / Local LLM", lm_kids));
    }

    if snap.module_enabled.get("peripherals").copied().unwrap_or(false) {
        let ctrl_kids = vec![
            b.item(&snap.controllers_line, false, MenuAction::None),
            b.separator(),
            b.item(
                "Disconnect All Controllers",
                true,
                MenuAction::DisconnectAllControllers,
            ),
        ];
        root.push(b.submenu("Controllers", ctrl_kids));
    }

    root.push(b.separator());
    root.push(b.item("Hot-Swap Daemon Slot (A ↔ B)", true, MenuAction::HotSwapSlot));
    root.push(b.item("Quit HRPC Tray", true, MenuAction::QuitTray));
    root.push(b.item("Stop HRPC Service & Tray", true, MenuAction::StopAll));

    MenuTree {
        entries: b.entries,
        root_children: root,
    }
}

fn build_props(entry: &MenuEntry, filter: &[String]) -> HashMap<String, OwnedValue> {
    let want = |k: &str| filter.is_empty() || filter.iter().any(|f| f == k);
    let mut props: HashMap<String, OwnedValue> = HashMap::new();
    if entry.is_separator {
        if want("type") {
            let _ = props.insert("type".into(), OwnedValue::from(Str::from("separator")));
        }
        return props;
    }
    if want("label") {
        let _ = props.insert(
            "label".into(),
            OwnedValue::from(Str::from(escape_dbusmenu_label(&entry.label))),
        );
    }
    if want("enabled") {
        let _ = props.insert("enabled".into(), OwnedValue::from(entry.enabled));
    }
    if want("visible") {
        let _ = props.insert("visible".into(), OwnedValue::from(true));
    }
    if !entry.children.is_empty() && want("children-display") {
        let _ = props.insert(
            "children-display".into(),
            OwnedValue::from(Str::from("submenu")),
        );
    }
    if let Some(tt) = entry.toggle_type
        && want("toggle-type")
    {
        let _ = props.insert("toggle-type".into(), OwnedValue::from(Str::from(tt)));
    }
    if let Some(ts) = entry.toggle_state
        && want("toggle-state")
    {
        let _ = props.insert("toggle-state".into(), OwnedValue::from(ts));
    }
    props
}

fn encode_node(
    tree: &MenuTree,
    id: i32,
    depth: i32,
    filter: &[String],
) -> MenuNodeTuple {
    if id == 0 {
        let mut root_props = HashMap::new();
        let _ = root_props.insert(
            "children-display".into(),
            OwnedValue::from(Str::from("submenu")),
        );
        let children = if depth == 0 {
            Vec::new()
        } else {
            let next_depth = if depth < 0 { -1 } else { depth - 1 };
            tree.root_children
                .iter()
                .filter_map(|&cid| {
                    let child = encode_node(tree, cid, next_depth, filter);
                    OwnedValue::try_from(Value::from(child)).ok()
                })
                .collect()
        };
        return (0, root_props, children);
    }
    let Some(entry) = tree.entries.get(&id) else {
        return (id, HashMap::new(), Vec::new());
    };
    let props = build_props(entry, filter);
    let children = if depth == 0 || entry.children.is_empty() {
        Vec::new()
    } else {
        let next_depth = if depth < 0 { -1 } else { depth - 1 };
        entry
            .children
            .iter()
            .filter_map(|&cid| {
                let child = encode_node(tree, cid, next_depth, filter);
                OwnedValue::try_from(Value::from(child)).ok()
            })
            .collect()
    };
    (id, props, children)
}

struct SharedState {
    snap: Mutex<TraySnapshot>,
    tree: Mutex<MenuTree>,
    menu_rev: AtomicU32,
    icon_argb: Vec<u8>,
    icon_w: i32,
    icon_h: i32,
    notifications_enabled: AtomicBool,
    last_notify_id: Arc<AtomicU32>,
    last_hrpc_mode_write: Mutex<Option<Instant>>,
    stop: Arc<AtomicBool>,
    quit_notify: Arc<Notify>,
    refresh_notify: Arc<Notify>,
    session_conn: Connection,
}

impl SharedState {
    fn tooltip_strings(&self) -> (String, String) {
        let snap = self.snap.lock();
        if !snap.online {
            return ("HRPC".into(), "HRPC Edge: Offline".into());
        }
        let title = if let Some(ref bz) = snap.bazzite_label {
            format!("HRPC • {bz}")
        } else {
            "HRPC".into()
        };
        let mut sub = snap.status_line.clone();
        if !snap.active_mode.is_empty() {
            sub.push_str(&format!("\nMode: {}", snap.active_mode.to_ascii_uppercase()));
        }
        if let Some(ref th) = snap.thermal_summary {
            sub.push_str(&format!(" • {th}"));
        }
        sub.push_str(&format!("\n{}", snap.peers_line));
        (title, sub)
    }

    fn record_mode_write(&self) {
        *self.last_hrpc_mode_write.lock() = Some(Instant::now());
    }

    fn within_mode_debounce(&self) -> bool {
        self.last_hrpc_mode_write
            .lock()
            .map(|t| t.elapsed() < Duration::from_secs(3))
            .unwrap_or(false)
    }

    fn send_notification(&self, summary: &str, body: &str) {
        if !self.notifications_enabled.load(Ordering::Relaxed) {
            return;
        }
        if self.snap.lock().in_gamescope {
            return;
        }
        let conn = self.session_conn.clone();
        let replaces_id = self.last_notify_id.load(Ordering::Relaxed);
        let summary_s = summary.to_string();
        let body_s = body.to_string();
        let last_id_ref = Arc::clone(&self.last_notify_id);
        tokio::spawn(async move {
            let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
            let _ = hints.insert("transient", Value::Bool(true));
            if let Ok(reply) = conn
                .call_method(
                    Some(NOTIFY_BUS),
                    NOTIFY_PATH,
                    Some(NOTIFY_IFACE),
                    "Notify",
                    &(
                        "HRPC",
                        replaces_id,
                        "hrpc-ui-glass",
                        summary_s.as_str(),
                        body_s.as_str(),
                        Vec::<&str>::new(),
                        hints,
                        3500i32,
                    ),
                )
                .await
                && let Ok(nid) = reply.body().deserialize::<u32>()
            {
                last_id_ref.store(nid, Ordering::Relaxed);
            }
        });
    }

    fn execute_action(self: &Arc<Self>, action: MenuAction) {
        match action {
            MenuAction::None => {}
            MenuAction::OpenGlass(tab) => toggle_native_glass_ui(tab),
            MenuAction::OpenWeb => {
                let _ = hrpc_hal::open_url_in_browser(BASE_URL);
            }
            MenuAction::SetMode(mode) => {
                self.record_mode_write();
                spawn_action("tuning.set_mode", json!({ "mode": mode }));
                self.send_notification("HRPC Power Profile", &format!("Switched to {mode}"));
                self.refresh_notify.notify_one();
            }
            MenuAction::SetChargeLimit(pct, full_once) => {
                spawn_action(
                    "tuning.set_charge_limit",
                    json!({ "percent": pct, "full_once": full_once }),
                );
                self.send_notification(
                    "HRPC Battery Care",
                    if full_once {
                        "Full charge once enabled (100%)"
                    } else {
                        "Charge limit updated"
                    },
                );
                self.refresh_notify.notify_one();
            }
            MenuAction::SwitchToGameMode => {
                self.send_notification("HRPC Session", "Switching to Gaming Mode…");
                spawn_action("av.switch_to_gamemode", json!({}));
            }
            MenuAction::SwitchToDesktop => {
                spawn_action("av.switch_to_desktop", json!({}));
            }
            MenuAction::ToggleHz => {
                spawn_action("av.toggle_hz", json!({}));
                self.refresh_notify.notify_one();
            }
            MenuAction::ToggleDockAutoDesktop(enabled) => {
                spawn_action("av.set_dock_config", json!({ "enabled": enabled }));
                self.refresh_notify.notify_one();
            }
            MenuAction::Suspend => {
                self.send_notification("HRPC Power", "Suspending system (WoL ready)…");
                spawn_action("ops.suspend", json!({}));
            }
            MenuAction::ToggleNotifications => {
                let prev = self.notifications_enabled.load(Ordering::Relaxed);
                self.notifications_enabled.store(!prev, Ordering::Relaxed);
                self.rebuild_tree_and_bump();
            }
            MenuAction::ToggleModule { id, enabled } => {
                spawn_toggle_module(id, enabled);
                self.refresh_notify.notify_one();
            }
            MenuAction::ComfyLaunch => spawn_action("ai.comfy_launch", json!({})),
            MenuAction::ComfyStop => spawn_action("ai.comfy_stop", json!({})),
            MenuAction::ComfyFree => spawn_action("ai.comfy_free", json!({})),
            MenuAction::OpenUrl(url) => {
                let _ = hrpc_hal::open_url_in_browser(url);
            }
            MenuAction::OpenBridgeUrl => {
                let url = self.snap.lock().bridge_url.clone();
                let target = if url.is_empty() {
                    "http://127.0.0.1:8089/"
                } else {
                    &url
                };
                let _ = hrpc_hal::open_url_in_browser(target);
            }
            MenuAction::OpenModelsUrl => {
                let _ = hrpc_hal::open_url_in_browser(&format!("{BASE_URL}/models"));
            }
            MenuAction::LmSwitch(runner) => {
                spawn_action("lmrunner.switch_runner", json!({ "runner": runner }));
            }
            MenuAction::LmStop => spawn_action("lmrunner.stop_all_llm", json!({})),
            MenuAction::LmBridgeRestart => {
                spawn_action("lmrunner.bridge_start", json!({ "restart": true }));
            }
            MenuAction::LmToggleVram => {
                let next_gb = if self.snap.lock().vram_gb <= 64 { 96 } else { 64 };
                spawn_action("lmrunner.set_vram_mode", json!({ "gb": next_gb }));
            }
            MenuAction::DisconnectAllControllers => {
                spawn_action("peripherals.disconnect_all", json!({}));
            }
            MenuAction::WakeTv => spawn_action("av.wake_tv", json!({})),
            MenuAction::TogglePanel => spawn_action("av.toggle_panel", json!({})),
            MenuAction::HotSwapSlot => {
                self.send_notification("HRPC Daemon", "Swapping active slot (A ↔ B)…");
                spawn_edge_post("/edge/v1/swap");
                self.refresh_notify.notify_one();
            }
            MenuAction::QuitTray => {
                self.stop.store(true, Ordering::SeqCst);
                self.quit_notify.notify_one();
            }
            MenuAction::StopAll => {
                self.stop.store(true, Ordering::SeqCst);
                spawn_edge_post("/edge/v1/shutdown");
                self.quit_notify.notify_one();
            }
        }
    }

    fn rebuild_tree_and_bump(&self) -> u32 {
        let snap = self.snap.lock().clone();
        let notif = self.notifications_enabled.load(Ordering::Relaxed);
        *self.tree.lock() = build_menu_tree(&snap, notif);
        self.menu_rev.fetch_add(1, Ordering::Relaxed) + 1
    }
}

struct HrpcSni {
    shared: Arc<SharedState>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl HrpcSni {
    #[zbus(property)]
    fn category(&self) -> &'static str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &'static str {
        "hrpc-tray"
    }

    #[zbus(property)]
    fn title(&self) -> &'static str {
        "HRPC"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        vec![(
            self.shared.icon_w,
            self.shared.icon_h,
            self.shared.icon_argb.clone(),
        )]
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).expect("valid menu object path")
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        let (title, sub) = self.shared.tooltip_strings();
        (String::new(), Vec::new(), title, sub)
    }

    fn activate(&self, _x: i32, _y: i32) {
        toggle_native_glass_ui(None);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        let cur = self.shared.snap.lock().active_mode.clone();
        let next = next_power_mode(&cur);
        self.shared.execute_action(MenuAction::SetMode(next));
    }

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_title(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_status(emitter: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

struct HrpcDbusMenu {
    shared: Arc<SharedState>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl HrpcDbusMenu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &'static str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> (u32, MenuNodeTuple) {
        let rev = self.shared.menu_rev.load(Ordering::Relaxed);
        let tree = self.shared.tree.lock();
        let node = encode_node(&tree, parent_id, recursion_depth, &property_names);
        (rev, node)
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let tree = self.shared.tree.lock();
        ids.into_iter()
            .filter_map(|id| {
                let entry = tree.entries.get(&id)?;
                Some((id, build_props(entry, &property_names)))
            })
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> OwnedValue {
        let tree = self.shared.tree.lock();
        if let Some(entry) = tree.entries.get(&id) {
            let props = build_props(entry, &[name.to_string()]);
            if let Some(val) = props.get(name) {
                return val.try_clone().unwrap_or_else(|_| OwnedValue::from(Str::from("")));
            }
        }
        OwnedValue::from(Str::from(""))
    }

    fn about_to_show(&self, _id: i32) -> bool {
        self.shared.refresh_notify.notify_one();
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        self.shared.refresh_notify.notify_one();
        (Vec::new(), Vec::new())
    }

    fn event(&self, id: i32, event_id: &str, _data: OwnedValue, _timestamp: u32) {
        if event_id != "clicked" {
            return;
        }
        let action = self
            .shared
            .tree
            .lock()
            .entries
            .get(&id)
            .map(|e| e.action.clone())
            .unwrap_or(MenuAction::None);
        if !matches!(action, MenuAction::None) {
            self.shared.execute_action(action);
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        let mut errors = Vec::new();
        for (id, ev, data, ts) in events {
            if !self.shared.tree.lock().entries.contains_key(&id) && id != 0 {
                errors.push(id);
                continue;
            }
            self.event(id, &ev, data, ts);
        }
        errors
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

async fn register_with_snw(conn: &Connection, service_name: &str) {
    let _ = conn
        .call_method(
            Some(SNW_BUS),
            SNW_PATH,
            Some(SNW_IFACE),
            "RegisterStatusNotifierItem",
            &(service_name,),
        )
        .await;
}

async fn emit_ui_updates(conn: &Connection, rev: u32) {
    if let Ok(emitter) = SignalEmitter::new(conn, MENU_PATH) {
        let _ = HrpcDbusMenu::layout_updated(&emitter, rev, 0).await;
    }
    if let Ok(emitter) = SignalEmitter::new(conn, SNI_PATH) {
        let _ = HrpcSni::new_tool_tip(&emitter).await;
    }
}

async fn run_async() -> Result<(), Box<dyn std::error::Error>> {
    let (rgba, w, h) = icon::tray_icon_rgba();
    let icon_argb = rgba_to_sni_argb32(&rgba);

    let session_conn = Connection::session().await?;
    let service_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    session_conn.request_name(service_name.as_str()).await?;

    let initial_snap = tokio::task::spawn_blocking(|| {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(1200))
            .build()
            .map(|c| fetch_snapshot(&c))
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();

    let initial_tree = build_menu_tree(&initial_snap, true);
    let stop = Arc::new(AtomicBool::new(false));
    let quit_notify = Arc::new(Notify::new());
    let refresh_notify = Arc::new(Notify::new());

    let shared = Arc::new(SharedState {
        snap: Mutex::new(initial_snap),
        tree: Mutex::new(initial_tree),
        menu_rev: AtomicU32::new(1),
        icon_argb,
        icon_w: w as i32,
        icon_h: h as i32,
        notifications_enabled: AtomicBool::new(true),
        last_notify_id: Arc::new(AtomicU32::new(0)),
        last_hrpc_mode_write: Mutex::new(None),
        stop: Arc::clone(&stop),
        quit_notify: Arc::clone(&quit_notify),
        refresh_notify: Arc::clone(&refresh_notify),
        session_conn: session_conn.clone(),
    });

    session_conn
        .object_server()
        .at(SNI_PATH, HrpcSni { shared: Arc::clone(&shared) })
        .await?;
    session_conn
        .object_server()
        .at(MENU_PATH, HrpcDbusMenu { shared: Arc::clone(&shared) })
        .await?;

    // Register now if Plasma's StatusNotifierWatcher is already running.
    // Otherwise stay quietly alive (e.g., Ally X in Gamescope Gaming Mode) and auto-register on return.
    register_with_snw(&session_conn, &service_name).await;

    // 1. Watch StatusNotifierWatcher restarts / Plasma startup (Desktop <-> Gaming Mode transitions).
    {
        let conn_watch = session_conn.clone();
        let svc_name = service_name.clone();
        let stop_watch = Arc::clone(&stop);
        tokio::spawn(async move {
            let Ok(rule) = MatchRule::builder()
                .msg_type(MessageType::Signal)
                .sender("org.freedesktop.DBus")
                .and_then(|b| b.interface("org.freedesktop.DBus"))
                .and_then(|b| b.member("NameOwnerChanged"))
                .and_then(|b| b.arg(0, SNW_BUS))
                .map(|b| b.build())
            else {
                return;
            };
            let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &conn_watch, None).await
            else {
                return;
            };
            while !stop_watch.load(Ordering::Relaxed) {
                match stream.next().await {
                    Some(Ok(msg)) => {
                        if let Ok((_name, _old_owner, new_owner)) =
                            msg.body().deserialize::<(String, String, String)>()
                            && !new_owner.is_empty()
                        {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            register_with_snw(&conn_watch, &svc_name).await;
                        }
                    }
                    Some(Err(_)) => continue,
                    None => break,
                }
            }
        });
    }

    // 2. System D-Bus synthesis: PowerDevil/tuned-ppd sync & systemd-logind PrepareForSleep.
    if let Ok(sys_conn) = Connection::system().await {
        // 2a. KDE PowerDevil / tuned-ppd external profile changes -> HRPC tuning.set_mode
        {
            let sys_ppd = sys_conn.clone();
            let shared_ppd = Arc::clone(&shared);
            let stop_ppd = Arc::clone(&stop);
            tokio::spawn(async move {
                let Ok(rule) = MatchRule::builder()
                    .msg_type(MessageType::Signal)
                    .interface("org.freedesktop.DBus.Properties")
                    .and_then(|b| b.member("PropertiesChanged"))
                    .and_then(|b| b.path(PPD_PATH))
                    .map(|b| b.build())
                else {
                    return;
                };
                let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &sys_ppd, None).await
                else {
                    return;
                };
                while !stop_ppd.load(Ordering::Relaxed) {
                    match stream.next().await {
                        Some(Ok(msg)) => {
                            let Ok((iface, changed, _inv)) = msg
                                .body()
                                .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                            else {
                                continue;
                            };
                            if iface != PPD_BUS {
                                continue;
                            }
                            let Some(val) = changed.get("ActiveProfile") else {
                                continue;
                            };
                            let Ok(prof) = String::try_from(val.try_clone().unwrap_or_else(|_| OwnedValue::from(Str::from("")))) else {
                                continue;
                            };
                            if shared_ppd.within_mode_debounce() {
                                continue;
                            }
                            if let Some(target_mode) = power_profile_to_hrpc_mode(&prof) {
                                let cur = shared_ppd.snap.lock().active_mode.clone();
                                if cur != target_mode {
                                    shared_ppd.record_mode_write();
                                    spawn_action(
                                        "tuning.set_mode",
                                        json!({ "mode": target_mode }),
                                    );
                                    shared_ppd.send_notification(
                                        "HRPC Synced with KDE Power",
                                        &format!("Profile → {target_mode} ({prof})"),
                                    );
                                    shared_ppd.refresh_notify.notify_one();
                                }
                            }
                        }
                        Some(Err(_)) => continue,
                        None => break,
                    }
                }
            });
        }

        // 2b. systemd-logind PrepareForSleep(bool): SMM fan safety revert on sleep + fast wake refresh
        {
            let sys_log = sys_conn.clone();
            let sess_log = session_conn.clone();
            let svc_name = service_name.clone();
            let shared_log = Arc::clone(&shared);
            let stop_log = Arc::clone(&stop);
            tokio::spawn(async move {
                let Ok(rule) = MatchRule::builder()
                    .msg_type(MessageType::Signal)
                    .sender(LOGIN1_BUS)
                    .and_then(|b| b.interface(LOGIN1_IFACE))
                    .and_then(|b| b.member("PrepareForSleep"))
                    .and_then(|b| b.path(LOGIN1_PATH))
                    .map(|b| b.build())
                else {
                    return;
                };
                let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &sys_log, None).await
                else {
                    return;
                };
                while !stop_log.load(Ordering::Relaxed) {
                    match stream.next().await {
                        Some(Ok(msg)) => {
                            let Ok(going_to_sleep) = msg.body().deserialize::<bool>() else {
                                continue;
                            };
                            if going_to_sleep {
                                let _ = tokio::task::spawn_blocking(|| {
                                    if let Ok(c) = reqwest::blocking::Client::builder()
                                        .timeout(Duration::from_millis(800))
                                        .build()
                                    {
                                        let _ = call_rpc(&c, "ops.prepare_sleep", json!({}));
                                    }
                                })
                                .await;
                            } else {
                                tokio::time::sleep(Duration::from_millis(400)).await;
                                register_with_snw(&sess_log, &svc_name).await;
                                shared_log.refresh_notify.notify_one();
                            }
                        }
                        Some(Err(_)) => continue,
                        None => break,
                    }
                }
            });
        }
    }

    // 3. Lightweight background poller (2.5 s cadence + on-demand wakeup)
    {
        let shared_poll = Arc::clone(&shared);
        let conn_poll = session_conn.clone();
        let stop_poll = Arc::clone(&stop);
        tokio::spawn(async move {
            let mut was_online = shared_poll.snap.lock().online;
            let mut prev_slot = shared_poll.snap.lock().active_slot.clone();
            while !stop_poll.load(Ordering::Relaxed) {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(2500)) => {}
                    _ = shared_poll.refresh_notify.notified() => {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
                if stop_poll.load(Ordering::Relaxed) {
                    break;
                }
                let next_snap = tokio::task::spawn_blocking(|| {
                    reqwest::blocking::Client::builder()
                        .timeout(Duration::from_millis(1600))
                        .build()
                        .map(|c| fetch_snapshot(&c))
                        .unwrap_or_default()
                })
                .await
                .unwrap_or_default();

                if !was_online && next_snap.online {
                    shared_poll.send_notification(
                        "HRPC Edge Online",
                        &format!("Connected to Slot {}", next_snap.active_slot),
                    );
                } else if was_online
                    && next_snap.online
                    && !prev_slot.is_empty()
                    && !next_snap.active_slot.is_empty()
                    && prev_slot != next_snap.active_slot
                {
                    shared_poll.send_notification(
                        "HRPC Slot Swap Complete",
                        &format!("Active daemon: Slot {prev_slot} → Slot {}", next_snap.active_slot),
                    );
                }
                was_online = next_snap.online;
                prev_slot = next_snap.active_slot.clone();

                *shared_poll.snap.lock() = next_snap;
                let rev = shared_poll.rebuild_tree_and_bump();
                emit_ui_updates(&conn_poll, rev).await;
            }
        });
    }

    quit_notify.notified().await;
    // Give any final shutdown POST a brief window to flush.
    tokio::time::sleep(Duration::from_millis(200)).await;
    Ok(())
}

pub fn run_linux_tray() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(rt) = rt else {
        return;
    };
    if let Err(err) = rt.block_on(run_async()) {
        eprintln!("hrpc-tray: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_label<'a>(tree: &'a MenuTree, needle: &str) -> Option<&'a MenuEntry> {
        tree.entries.values().find(|e| e.label.contains(needle))
    }

    #[test]
    fn rgba_to_argb32_swaps_alpha_first() {
        let rgba = [0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x00];
        assert_eq!(
            rgba_to_sni_argb32(&rgba),
            vec![0xFF, 0x11, 0x22, 0x33, 0x00, 0xAA, 0xBB, 0xCC]
        );
    }

    #[test]
    fn power_profile_mapping_roundtrips() {
        assert_eq!(power_profile_to_hrpc_mode("power-saver"), Some("silent"));
        assert_eq!(power_profile_to_hrpc_mode("balanced"), Some("balanced"));
        assert_eq!(power_profile_to_hrpc_mode("performance"), Some("turbo"));
        assert_eq!(power_profile_to_hrpc_mode("unknown-xyz"), None);
        assert_eq!(next_power_mode("silent"), "balanced");
        assert_eq!(next_power_mode("balanced"), "turbo");
        assert_eq!(next_power_mode("turbo"), "silent");
    }

    #[test]
    fn desktop_bazzite_menu_hides_handheld_and_disabled_submenus() {
        let mut mods = HashMap::new();
        for k in ["telemetry", "power", "tuning", "ops", "compute", "library", "assets"] {
            mods.insert(k.to_string(), true);
        }
        let snap = TraySnapshot {
            online: true,
            active_slot: "B".into(),
            status_line: "CPU 42°C • GPU 39°C • Wall 55W • Slot B (22.0 MB)".into(),
            active_mode: "balanced".into(),
            thermal_summary: Some("PL1 65W • TCC 85°C".into()),
            bazzite_label: Some("Bazzite 45 • KDE Plasma".into()),
            session_kind: "desktop_plasma".into(),
            can_suspend: true,
            wol_ready: true,
            module_enabled: mods,
            peers_line: "Fleet Peers: 4/4 online".into(),
            online_peer_names: vec!["Jaspers_PC".into(), "ROG_Flow".into()],
            ..Default::default()
        };
        let tree = build_menu_tree(&snap, true);
        assert!(find_label(&tree, "Bazzite 45 • KDE Plasma").is_some());
        assert!(find_label(&tree, "Suspend (WoL Ready)").is_some());
        assert!(find_label(&tree, "Thermal: PL1 65W • TCC 85°C").is_some());
        assert!(find_label(&tree, "Switch to Gaming Mode").is_none());
        assert!(find_label(&tree, "Battery Care").is_none());
        assert!(find_label(&tree, "AI / ComfyUI").is_none());
        assert!(find_label(&tree, "Controllers").is_none());

        let bal = find_label(&tree, "Mode: Balanced").unwrap();
        assert_eq!(bal.toggle_type, Some("radio"));
        assert_eq!(bal.toggle_state, Some(1));
    }

    #[test]
    fn ally_x_desktop_menu_includes_gamemode_battery_and_dock() {
        let mut mods = HashMap::new();
        for k in ["telemetry", "power", "tuning", "ops", "av", "peripherals", "surfaces"] {
            mods.insert(k.to_string(), true);
        }
        let snap = TraySnapshot {
            online: true,
            active_slot: "A".into(),
            status_line: "CPU 55°C • Bat 78% • Wall 20W • Slot A (18.0 MB)".into(),
            active_mode: "turbo".into(),
            battery_pct: Some(78),
            charge_limit_pct: Some(80),
            tdp_w: Some(25),
            has_av_hz: true,
            has_dock_watcher: true,
            dock_auto_desktop: Some(true),
            dock_connected: true,
            bazzite_label: Some("Bazzite Deck • KDE Plasma".into()),
            session_kind: "desktop_plasma".into(),
            can_switch_to_gamemode: true,
            can_suspend: true,
            module_enabled: mods,
            ..Default::default()
        };
        let tree = build_menu_tree(&snap, true);
        assert!(find_label(&tree, "Switch to Gaming Mode (SteamOS)").is_some());
        assert!(find_label(&tree, "Battery Care (80%)").is_some());
        assert!(find_label(&tree, "Dock Auto-Desktop (Docked)").is_some());
        assert!(find_label(&tree, "Toggle Refresh Rate").is_some());
        assert!(find_label(&tree, "Controllers").is_some());
        assert!(find_label(&tree, "APU TDP: 25 W").is_some());
    }
}
