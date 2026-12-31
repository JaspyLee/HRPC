//! Cross-OS OEM Firmware, Component Driver & Framework Update Advisor (`hrpc-mod-oem-updates`).
//!
//! - Ultra-lightweight: defaults to a 24-hour poll cadence with a 15-minute startup delay,
//!   conditional HTTP (`If-None-Match` / `If-Modified-Since`), lazy per-check HTTP client,
//!   and persisted JSON cache so daemon restarts and A/B hot-swaps never re-hammer servers.
//! - Strictly read-only advisory: never flashes BIOS or installs drivers automatically.
//! - Emits concise deduped `BIOS_UPD` / `OEM_UPD` notices to Fleet Wire (`hrpc-mod-wire`).

pub mod http;
pub mod providers;
pub mod types;
pub mod version;

pub use types::{
    detect_platform_info, OemInterlockHooks, OemItemStatus, OemPlatformInfo, OemUpdateCategory,
    OemUpdateItem, OemUpdatesCache, OemUpdatesConfig, ProviderRunSummary, SupportLink,
};

use hrpc_core::{HrpcConfig, HrpcModule, ModuleManager};
use hrpc_proto::{HardwareSummary, ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use providers::{run_all_providers, ProviderContext};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;
use types::epoch_now;

const SCHEDULER_TICK_SECS: u64 = 30;

fn default_cache_path() -> PathBuf {
    hrpc_hal::data_dir().join("state").join("oem_updates_cache.json")
}

fn load_cache(path: &Path) -> OemUpdatesCache {
    let mut cache: OemUpdatesCache = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    cache.config.clamp();
    cache
}

fn save_cache(path: &Path, cache: &OemUpdatesCache) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create state dir: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(cache).map_err(|e| format!("serialize cache: {e}"))?;
    fs::write(&tmp, body).map_err(|e| format!("write temp cache: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("commit cache: {e}"))
}

fn apply_config_overrides(cfg: &mut OemUpdatesConfig, hrpc_cfg: &HrpcConfig) {
    if let Some(h) = hrpc_cfg.module_u64("oem_updates", "poll_interval_hours") {
        cfg.poll_interval_hours = h;
    }
    if let Some(d) = hrpc_cfg.module_u64("oem_updates", "startup_delay_secs") {
        cfg.startup_delay_secs = d;
    }
    if let Some(b) = hrpc_cfg.module_bool("oem_updates", "skip_on_battery") {
        cfg.skip_on_battery = b;
    }
    if let Some(b) = hrpc_cfg.module_bool("oem_updates", "skip_off_grid") {
        cfg.skip_off_grid = b;
    }
    if let Some(b) = hrpc_cfg.module_bool("oem_updates", "emit_wire_notices") {
        cfg.emit_wire_notices = b;
    }
    if let Some(b) = hrpc_cfg.module_bool("oem_updates", "check_homebrew") {
        cfg.check_homebrew = b;
    }
    if let Some(b) = hrpc_cfg.module_bool("oem_updates", "allow_macos_network_scan") {
        cfg.allow_macos_network_scan = b;
    }
    cfg.clamp();
}

/// Builds a concise single-packet Fleet Wire digest for newly discovered updates.
pub fn build_wire_digest(
    platform: &OemPlatformInfo,
    new_items: &[&OemUpdateItem],
) -> Option<(&'static str, String)> {
    if new_items.is_empty() {
        return None;
    }
    let has_bios = new_items.iter().any(|i| i.category == OemUpdateCategory::Bios);
    let code = if has_bios { "BIOS_UPD" } else { "OEM_UPD" };
    let first = new_items[0];
    let ver_part = first
        .available_version
        .as_deref()
        .map(|v| format!(" {v}"))
        .unwrap_or_default();
    let mut body = if new_items.len() == 1 {
        format!("{} {}: {}{}", platform.vendor, first.category.label(), first.title, ver_part)
    } else {
        format!(
            "{} {} updates avail (e.g. {}{})",
            new_items.len(),
            platform.vendor,
            first.title,
            ver_part
        )
    };
    if body.len() > 140 {
        body.truncate(137);
        body.push_str("...");
    }
    Some((code, body))
}

pub struct OemUpdatesModule {
    platform: OemPlatformInfo,
    modules: Arc<ModuleManager>,
    hooks: OemInterlockHooks,
    cache_path: Option<PathBuf>,
    cache: Mutex<OemUpdatesCache>,
    running: AtomicBool,
    loading: AtomicBool,
    role: Mutex<SlotRole>,
    stop_flag: Arc<(StdMutex<bool>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
    self_weak: Mutex<Weak<OemUpdatesModule>>,
}

impl OemUpdatesModule {
    pub fn new(
        hrpc_cfg: &HrpcConfig,
        hw: &HardwareSummary,
        modules: Arc<ModuleManager>,
        hooks: OemInterlockHooks,
    ) -> Arc<Self> {
        Self::new_with_cache_path(hrpc_cfg, hw, modules, hooks, Some(default_cache_path()))
    }

    pub fn new_with_cache_path(
        hrpc_cfg: &HrpcConfig,
        hw: &HardwareSummary,
        modules: Arc<ModuleManager>,
        hooks: OemInterlockHooks,
        cache_path: Option<PathBuf>,
    ) -> Arc<Self> {
        let platform = detect_platform_info(hw);
        let mut cache = cache_path
            .as_deref()
            .map(load_cache)
            .unwrap_or_default();
        apply_config_overrides(&mut cache.config, hrpc_cfg);

        let arc = Arc::new(Self {
            platform,
            modules,
            hooks,
            cache_path,
            cache: Mutex::new(cache),
            running: AtomicBool::new(false),
            loading: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            stop_flag: Arc::new((StdMutex::new(false), Condvar::new())),
            worker: Mutex::new(None),
            self_weak: Mutex::new(Weak::new()),
        });
        *arc.self_weak.lock() = Arc::downgrade(&arc);
        arc
    }

    pub fn start_scheduler(self: &Arc<Self>) {
        if *self.role.lock() == SlotRole::Active && self.running.load(Ordering::Relaxed) {
            self.spawn_worker();
        }
    }

    fn persist_locked(&self, cache: &OemUpdatesCache) {
        if let Some(ref p) = self.cache_path {
            let _ = save_cache(p, cache);
        }
    }

    fn spawn_worker(self: &Arc<Self>) {
        let mut slot = self.worker.lock();
        if slot.is_some() {
            return;
        }
        {
            let mut stopped = self.stop_flag.0.lock().unwrap();
            *stopped = false;
        }
        let me = Arc::clone(self);
        let stop = Arc::clone(&self.stop_flag);
        let handle = std::thread::Builder::new()
            .name("hrpc-oem-sched".into())
            .spawn(move || {
                let startup_delay = Duration::from_secs(me.cache.lock().config.startup_delay_secs);
                if wait_interruptible(&stop, startup_delay) {
                    return;
                }
                loop {
                    me.maybe_run_scheduled_check();
                    if wait_interruptible(&stop, Duration::from_secs(SCHEDULER_TICK_SECS)) {
                        break;
                    }
                }
            })
            .ok();
        *slot = handle;
    }

    fn stop_worker(&self) {
        self.running.store(false, Ordering::Relaxed);
        {
            let mut stopped = self.stop_flag.0.lock().unwrap();
            *stopped = true;
            self.stop_flag.1.notify_all();
        }
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
    }

    fn background_skip_reason(&self, cfg: &OemUpdatesConfig) -> Option<&'static str> {
        if cfg.skip_on_battery && (self.hooks.is_on_battery)() {
            return Some("skipped_on_battery");
        }
        if cfg.skip_off_grid && (self.hooks.is_off_grid)() {
            return Some("skipped_off_grid");
        }
        None
    }

    fn maybe_run_scheduled_check(self: &Arc<Self>) {
        if !self.running.load(Ordering::Relaxed) || *self.role.lock() != SlotRole::Active {
            return;
        }
        let (due, skip_reason) = {
            let c = self.cache.lock();
            let interval_s = c.config.poll_interval_hours.saturating_mul(3600);
            let now = epoch_now();
            let is_due = c.last_checked_epoch_s == 0
                || now.saturating_sub(c.last_checked_epoch_s) >= interval_s;
            let skip = self.background_skip_reason(&c.config);
            (is_due, skip)
        };
        if !due {
            return;
        }
        if let Some(reason) = skip_reason {
            let mut c = self.cache.lock();
            c.skipped_reason = Some(reason.to_string());
            return;
        }
        let _ = self.run_check_sync(false);
    }

    pub fn spawn_async_check(self: &Arc<Self>, force: bool) -> bool {
        if self.loading.swap(true, Ordering::SeqCst) {
            return false;
        }
        let me = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("hrpc-oem-check".into())
            .spawn(move || {
                me.run_check_inner(force);
                me.loading.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.loading.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    pub fn run_check_sync(&self, force: bool) -> bool {
        if self.loading.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.run_check_inner(force);
        self.loading.store(false, Ordering::SeqCst);
        true
    }

    fn run_check_inner(&self, force: bool) {
        let (cfg, prev_items, mut http_cache, mut last_lvfs) = {
            let c = self.cache.lock();
            (
                c.config.clone(),
                c.items.clone(),
                c.http_cache.clone(),
                c.last_lvfs_refresh_epoch_s,
            )
        };

        let mut pctx = ProviderContext {
            platform: &self.platform,
            config: &cfg,
            modules: &self.modules,
            http_cache: &mut http_cache,
            prev_items: &prev_items,
            last_lvfs_refresh_epoch_s: &mut last_lvfs,
            force,
        };
        let (items, providers, support_links) = run_all_providers(&mut pctx);

        let now = epoch_now();
        let digest = {
            let mut c = self.cache.lock();
            c.items = items;
            c.providers = providers;
            c.support_links = support_links;
            c.http_cache = http_cache;
            c.last_lvfs_refresh_epoch_s = last_lvfs;
            c.last_checked_epoch_s = now;
            c.skipped_reason = None;
            c.last_error = c
                .providers
                .iter()
                .filter(|p| p.status == "error")
                .filter_map(|p| p.note.as_deref().map(|n| format!("{}: {n}", p.label)))
                .reduce(|a, b| format!("{a} | {b}"));

            let digest = if c.config.emit_wire_notices {
                let mut newly_seen = Vec::new();
                for item in &c.items {
                    if item.status == OemItemStatus::UpdateAvailable
                        && !c.dismissed_ids.contains(&item.id)
                    {
                        let key = format!(
                            "{}|{}",
                            item.id,
                            item.available_version.as_deref().unwrap_or("")
                        );
                        if !c.announced_keys.contains(&key) {
                            newly_seen.push(item);
                        }
                    }
                }
                let built = build_wire_digest(&self.platform, &newly_seen);
                let keys_to_add: Vec<String> = if built.is_some() {
                    newly_seen
                        .iter()
                        .map(|item| {
                            format!(
                                "{}|{}",
                                item.id,
                                item.available_version.as_deref().unwrap_or("")
                            )
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                for key in keys_to_add {
                    c.announced_keys.insert(key);
                }
                built
            } else {
                None
            };

            self.persist_locked(&c);
            digest
        };

        if let Some((code, body)) = digest {
            let _ = self.modules.dispatch_rpc(
                "wire.emit",
                json!({
                    "channel": "update",
                    "priority": "notice",
                    "code": code,
                    "body": body,
                }),
            );
        }
    }

    pub fn status_json(&self) -> Value {
        let c = self.cache.lock();
        let active_items: Vec<&OemUpdateItem> = c
            .items
            .iter()
            .filter(|i| !c.dismissed_ids.contains(&i.id))
            .collect();
        let pending_count = active_items
            .iter()
            .filter(|i| i.status == OemItemStatus::UpdateAvailable)
            .count();
        let bios_pending = active_items
            .iter()
            .any(|i| {
                i.status == OemItemStatus::UpdateAvailable && i.category == OemUpdateCategory::Bios
            });
        let up_to_date_count = active_items
            .iter()
            .filter(|i| i.status == OemItemStatus::UpToDate)
            .count();
        let top_pending = active_items
            .iter()
            .find(|i| i.status == OemItemStatus::UpdateAvailable)
            .map(|i| {
                let v = i.available_version.as_deref().unwrap_or("");
                if v.is_empty() {
                    i.title.clone()
                } else {
                    format!("{} {}", i.title, v)
                }
            });

        json!({
            "ok": true,
            "loading": self.loading.load(Ordering::Relaxed),
            "platform": self.platform,
            "pending_count": pending_count,
            "bios_pending": bios_pending,
            "up_to_date_count": up_to_date_count,
            "dismissed_count": c.dismissed_ids.len(),
            "top_pending": top_pending,
            "last_checked_epoch_s": c.last_checked_epoch_s,
            "skipped_reason": c.skipped_reason,
            "last_error": c.last_error,
            "config": c.config,
            "providers": c.providers,
            "support_links": c.support_links,
            "items": active_items,
        })
    }
}

fn wait_interruptible(flag: &(StdMutex<bool>, Condvar), dur: Duration) -> bool {
    let guard = flag.0.lock().unwrap();
    if *guard {
        return true;
    }
    let (guard, _) = flag.1.wait_timeout_while(guard, dur, |stopped| !*stopped).unwrap();
    *guard
}

impl HrpcModule for OemUpdatesModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "oem_updates".into(),
            name: "OEM & Driver Advisor".into(),
            category: "Operations".into(),
            version: "0.1.0".into(),
            description: "Ultra-lightweight read-only advisor for ASUS ROG BIOS/drivers, Dell Precision LVFS firmware, NVIDIA GPU drivers, Linux OEM frameworks, and macOS updates.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "oem_updates".into(),
            "driver_updates".into(),
            "firmware_advisory".into(),
        ]
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Standby {
            ModuleState::Standby
        } else {
            ModuleState::Active
        }
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::Relaxed);
        if role == SlotRole::Active
            && let Some(me) = self.self_weak.lock().upgrade()
        {
            me.spawn_worker();
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.stop_worker();
        Ok(())
    }

    fn acquire_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Active;
        self.running.store(true, Ordering::Relaxed);
        if let Some(me) = self.self_weak.lock().upgrade() {
            me.spawn_worker();
        }
        Ok(())
    }

    fn yield_exclusive(&self) -> Result<(), String> {
        *self.role.lock() = SlotRole::Standby;
        {
            let mut stopped = self.stop_flag.0.lock().unwrap();
            *stopped = true;
            self.stop_flag.1.notify_all();
        }
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "oem_updates.status" => Ok(self.status_json()),
            "oem_updates.check" => {
                let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(true);
                let started = if let Some(me) = self.self_weak.lock().upgrade() {
                    me.spawn_async_check(force)
                } else {
                    false
                };
                Ok(json!({
                    "ok": true,
                    "started": started,
                    "loading": self.loading.load(Ordering::Relaxed),
                }))
            }
            "oem_updates.configure" => {
                let mut c = self.cache.lock();
                if let Some(h) = params.get("poll_interval_hours").and_then(|v| v.as_u64()) {
                    c.config.poll_interval_hours = h;
                }
                if let Some(b) = params.get("skip_on_battery").and_then(|v| v.as_bool()) {
                    c.config.skip_on_battery = b;
                }
                if let Some(b) = params.get("skip_off_grid").and_then(|v| v.as_bool()) {
                    c.config.skip_off_grid = b;
                }
                if let Some(b) = params.get("emit_wire_notices").and_then(|v| v.as_bool()) {
                    c.config.emit_wire_notices = b;
                }
                if let Some(b) = params.get("check_homebrew").and_then(|v| v.as_bool()) {
                    c.config.check_homebrew = b;
                }
                if let Some(b) = params.get("allow_macos_network_scan").and_then(|v| v.as_bool()) {
                    c.config.allow_macos_network_scan = b;
                }
                c.config.clamp();
                self.persist_locked(&c);
                Ok(json!({ "ok": true, "config": c.config }))
            }
            "oem_updates.dismiss" => {
                let mut c = self.cache.lock();
                if params.get("clear").and_then(|v| v.as_bool()).unwrap_or(false) {
                    c.dismissed_ids.clear();
                } else if let Some(id) = params.get("id").and_then(|v| v.as_str()).map(str::trim)
                    && !id.is_empty()
                {
                    c.dismissed_ids.insert(id.to_string());
                } else {
                    return Err("provide 'id' string or 'clear': true".into());
                }
                self.persist_locked(&c);
                Ok(json!({ "ok": true, "dismissed_count": c.dismissed_ids.len() }))
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::*;
    use crate::types::classify_vendor;
    use crate::version::*;
    use std::cmp::Ordering;

    #[test]
    fn asus_endpoints_and_bios_parser_cover_ally_z13_and_b650ei() {
        let (m, b) = parse_asus_bios_and_model("RC72LA.313", "ROG Ally X RC72LA");
        assert_eq!((m.as_str(), b.as_str()), ("RC72LA", "313"));
        let (url, _) = asus_bios_endpoint(&m, "ROG Ally X RC72LA").unwrap();
        assert!(url.contains("rog.asus.com/support/webapi/product/GetPDBIOS"));
        assert!(url.contains("model=RC72LA"));
        assert!(url.contains("systemCode=rog"));

        let (m2, b2) = parse_asus_bios_and_model("GZ302EA.314", "ROG Flow Z13 GZ302EA_GZ302EA");
        assert_eq!((m2.as_str(), b2.as_str()), ("GZ302EA", "314"));

        let (m3, b3) = parse_asus_bios_and_model("3854", "ROG STRIX B650E-I GAMING WIFI");
        assert_eq!((m3.as_str(), b3.as_str()), ("ROG STRIX B650E-I GAMING WIFI", "3854"));
        let (url3, _) = asus_bios_endpoint(&m3, &m3).unwrap();
        assert!(url3.contains("www.asus.com/support/api/product.asmx/GetPDBIOS"));
        assert!(url3.contains("ROG%20STRIX%20B650E-I%20GAMING%20WIFI"));

        let sample = r#"{
            "Result": {
                "Obj": [{
                    "Name": "BIOS",
                    "Files": [
                        { "Title": "Armoury Crate", "Version": "9999", "ReleaseDate": "2026/12/15" },
                        { "Title": "", "Version": "4017", "ReleaseDate": "2026/12/10", "DownloadUrl": { "Global": "https://dl.asus.com/4017.zip" } },
                        { "Title": "", "Version": "4005", "ReleaseDate": "2026/10/27", "DownloadUrl": { "Global": "https://dl.asus.com/4005.zip" } }
                    ]
                }]
            }
        }"#;
        let items = parse_asus_bios_json(sample, "3854", &m3, "https://rog.asus.com").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].available_version.as_deref(), Some("4017"));
        assert_eq!(items[0].status, OemItemStatus::UpdateAvailable);
        assert!(items[0].critical);
        assert_eq!(items[0].download_url.as_deref(), Some("https://dl.asus.com/4017.zip"));
    }

    #[test]
    fn dell_precision_classification_support_url_and_lvfs_parser() {
        assert_eq!(
            classify_vendor("Dell Inc.", "Precision Tower 3430", "1.40.1", "linux"),
            "Dell"
        );
        assert_eq!(
            dell_support_url("Dell Inc. Precision Tower 3430").as_deref(),
            Some("https://www.dell.com/support/home/en-us/product-support/product/precision-3430-workstation/drivers")
        );
        let lvfs_json = r#"{
            "Devices": [{
                "Name": "Precision Tower 3430 System Firmware",
                "Version": "1.40.1",
                "Releases": [{
                    "Version": "1.42.0",
                    "Urgency": "high",
                    "Homepage": "https://fwupd.org/lvfs/devices/com.dell.uefid5e264f9.firmware"
                }]
            }]
        }"#;
        let items = parse_fwupdmgr_updates_json(lvfs_json).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].category, OemUpdateCategory::Bios);
        assert_eq!(items[0].installed_version.as_deref(), Some("1.40.1"));
        assert_eq!(items[0].available_version.as_deref(), Some("1.42.0"));
        assert!(items[0].critical);
    }

    #[test]
    fn nvidia_linux_windows_parsers_and_version_comparisons() {
        assert_eq!(compare_versions("625.10", "621.47"), Ordering::Greater);
        assert_eq!(compare_versions("1.40.1", "1.42.0"), Ordering::Less);
        assert_eq!(compare_versions("v4.1.12", "4.1.12.0"), Ordering::Equal);
        assert_eq!(compare_versions("4017", "3854"), Ordering::Greater);

        let proc_raw = "NVRM version: NVIDIA UNIX x86_64 Kernel Module  615.42.01  Thu Nov  5 10:00:00 UTC 2026\n";
        assert_eq!(parse_nvidia_linux_proc_version(proc_raw).as_deref(), Some("615.42.01"));

        let latest = "620.85.02 620.85.02/NVIDIA-Linux-x86_64-620.85.02.run\n";
        let (v, url) = parse_nvidia_linux_latest_txt(latest).unwrap();
        assert_eq!(v, "620.85.02");
        assert_eq!(url, "https://download.nvidia.com/XFree86/Linux-x86_64/620.85.02/NVIDIA-Linux-x86_64-620.85.02.run");

        let win_json = r#"{
            "IDS": [{
                "downloadInfo": {
                    "Version": "621.47",
                    "ReleaseDateTime": "Tue Dec 01, 2026",
                    "DownloadURL": "https://us.download.nvidia.com/Windows/621.47/driver.exe"
                }
            }]
        }"#;
        let (wv, wd, wu) = parse_nvidia_windows_json(win_json).unwrap();
        assert_eq!(wv, "621.47");
        assert_eq!(wd.as_deref(), Some("Tue Dec 01, 2026"));
        assert!(wu.contains("621.47"));
    }

    #[test]
    fn linux_frameworks_rpm_ostree_and_release_parsers() {
        let status_json = r#"{
            "deployments": [
                { "booted": true, "version": "45.20261220.0", "container-image-reference": "ostree-image-signed:docker://ghcr.io/ublue-os/bazzite-deck:stable" }
            ]
        }"#;
        let (bv, img) = parse_rpm_ostree_status_json(status_json).unwrap();
        assert_eq!(bv, "45.20261220.0");
        assert!(img.unwrap().contains("bazzite-deck:stable"));

        let check_out = "State: idle\nAvailableUpdate:\n  Version: 45.20261230.0 (2026-12-30)\n";
        assert_eq!(parse_rpm_ostree_check_output(check_out).as_deref(), Some("45.20261230.0"));

        let gh = r#"{ "tag_name": "v4.1.12", "html_url": "https://github.com/hhd-dev/hhd/releases/tag/v4.1.12", "published_at": "2026-07-10T13:12:12Z" }"#;
        let (gt, _, gd) = parse_github_latest_release(gh).unwrap();
        assert_eq!(gt, "v4.1.12");
        assert_eq!(gd.as_deref(), Some("2026-07-10"));

        let gl = r#"[{ "tag_name": "6.3.8", "released_at": "2026-06-02T12:47:03Z", "_links": { "self": "https://gitlab.com/asus-linux/asusctl/-/releases/6.3.8" } }]"#;
        let (lt, lu, ld) = parse_gitlab_latest_release(gl).unwrap();
        assert_eq!(lt, "6.3.8");
        assert!(lu.contains("asusctl"));
        assert_eq!(ld.as_deref(), Some("2026-06-02"));
    }

    #[test]
    fn macos_plist_softwareupdate_and_brew_parsers() {
        let plist_json = r#"{
            "LastSuccessfulDate": "2026-12-30T10:00:00Z",
            "RecommendedUpdates": [
                { "Display Name": "macOS Security Update 27.3.2", "Display Version": "27.3.2", "Product Key": "MSU_UPDATE_26C99" }
            ]
        }"#;
        let (items, date) = parse_macos_swupdate_plist_json(plist_json);
        assert_eq!(items.len(), 1);
        assert!(items[0].critical);
        assert_eq!(items[0].available_version.as_deref(), Some("27.3.2"));
        assert!(date.is_some());

        let su_out = "Software Update Tool\n* Label: macOS 27.4-26D10\n\tTitle: macOS 27.4, Version: 27.4, Size: 2100000K, Recommended: YES,\n";
        let su_items = parse_macos_swupdate_list_output(su_out);
        assert_eq!(su_items.len(), 1);
        assert_eq!(su_items[0].title, "macOS 27.4");

        let brew_json = r#"{ "formulae": [{ "name": "ripgrep" }], "casks": [{ "name": "iterm2" }] }"#;
        let (fc, cc, names) = parse_brew_outdated_json(brew_json).unwrap();
        assert_eq!((fc, cc), (1, 1));
        assert_eq!(names, vec!["ripgrep", "iterm2"]);
    }

    #[test]
    fn cache_dismiss_interlocks_and_wire_digest() {
        let tmp_dir = std::env::temp_dir().join(format!("hrpc_oem_test_{}", std::process::id()));
        let cache_file = tmp_dir.join("oem_updates_cache.json");
        let _ = fs::remove_dir_all(&tmp_dir);

        let mgr = Arc::new(ModuleManager::with_state_path(SlotRole::Active, None));
        let hw = HardwareSummary {
            cpu: "AMD Ryzen 7 9800X3D".into(),
            board: "ROG STRIX B650E-I GAMING WIFI".into(),
            bios: "3854".into(),
            gpus: vec!["NVIDIA GeForce RTX 5070 Ti".into()],
            is_admin: false,
        };
        let hooks = OemInterlockHooks {
            is_on_battery: Arc::new(|| true),
            is_off_grid: Arc::new(|| false),
        };
        let m = OemUpdatesModule::new_with_cache_path(
            &HrpcConfig::default(),
            &hw,
            mgr,
            hooks,
            Some(cache_file.clone()),
        );
        assert_eq!(m.background_skip_reason(&m.cache.lock().config), Some("skipped_on_battery"));

        let item = OemUpdateItem {
            id: "asus_bios:b650ei-bios".into(),
            provider: "asus_bios".into(),
            category: OemUpdateCategory::Bios,
            title: "BIOS 4017".into(),
            installed_version: Some("3854".into()),
            available_version: Some("4017".into()),
            release_date: Some("2026/12/10".into()),
            download_url: Some("https://dl.asus.com/4017.zip".into()),
            action_hint: None,
            status: OemItemStatus::UpdateAvailable,
            critical: true,
        };
        m.cache.lock().items.push(item.clone());
        let (code, body) = build_wire_digest(&m.platform, &[&item]).unwrap();
        assert_eq!(code, "BIOS_UPD");
        assert!(body.contains("4017"));

        let _ = m.handle_rpc("oem_updates.configure", json!({ "poll_interval_hours": 12 })).unwrap();
        let _ = m.handle_rpc("oem_updates.dismiss", json!({ "id": "asus_bios:b650ei-bios" })).unwrap();
        let st = m.handle_rpc("oem_updates.status", json!({})).unwrap();
        assert_eq!(st["pending_count"], 0);
        assert_eq!(st["dismissed_count"], 1);
        assert_eq!(st["config"]["poll_interval_hours"], 12);
        assert!(cache_file.exists());

        let _ = m.handle_rpc("oem_updates.dismiss", json!({ "clear": true })).unwrap();
        let st2 = m.handle_rpc("oem_updates.status", json!({})).unwrap();
        assert_eq!(st2["pending_count"], 1);
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
