//! Core data types, platform detection, configuration, and persisted cache for
//! the cross-OS HRPC OEM Firmware, Driver & Framework Update Advisor.

use hrpc_proto::HardwareSummary;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_POLL_INTERVAL_HOURS: u64 = 24;
pub const MIN_POLL_INTERVAL_HOURS: u64 = 1;
pub const MAX_POLL_INTERVAL_HOURS: u64 = 168;
pub const DEFAULT_STARTUP_DELAY_SECS: u64 = 900;

pub fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OemUpdateCategory {
    Bios,
    Firmware,
    Driver,
    Framework,
    Os,
}

impl OemUpdateCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bios => "bios",
            Self::Firmware => "firmware",
            Self::Driver => "driver",
            Self::Framework => "framework",
            Self::Os => "os",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bios => "BIOS",
            Self::Firmware => "Firmware",
            Self::Driver => "Driver",
            Self::Framework => "Framework",
            Self::Os => "OS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OemItemStatus {
    UpdateAvailable,
    UpToDate,
    Advisory,
}

impl OemItemStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UpdateAvailable => "update_available",
            Self::UpToDate => "up_to_date",
            Self::Advisory => "advisory",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OemUpdateItem {
    pub id: String,
    pub provider: String,
    pub category: OemUpdateCategory,
    pub title: String,
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
    pub release_date: Option<String>,
    pub download_url: Option<String>,
    pub action_hint: Option<String>,
    pub status: OemItemStatus,
    pub critical: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRunSummary {
    pub id: String,
    pub label: String,
    pub status: String,
    pub update_count: usize,
    pub checked_count: usize,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupportLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpCacheMeta {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OemPlatformInfo {
    pub vendor: String,
    pub model: String,
    pub bios_version: String,
    pub bios_date: Option<String>,
    pub os: String,
    pub arch: String,
    pub gpus: Vec<String>,
    pub distro: Option<String>,
    pub is_immutable_linux: bool,
}

impl OemPlatformInfo {
    pub fn is_asus(&self) -> bool {
        self.vendor.eq_ignore_ascii_case("ASUS")
    }

    pub fn is_dell(&self) -> bool {
        self.vendor.eq_ignore_ascii_case("Dell")
    }

    pub fn has_nvidia_gpu(&self) -> bool {
        self.gpus
            .iter()
            .any(|g| g.to_ascii_uppercase().contains("NVIDIA"))
            || std::path::Path::new("/proc/driver/nvidia/version").exists()
    }
}

pub fn classify_vendor(raw_vendor: &str, model: &str, bios: &str, os: &str) -> String {
    if os.eq_ignore_ascii_case("macos") {
        return "Apple".into();
    }
    let combo = format!("{raw_vendor} {model} {bios}").to_ascii_uppercase();
    if combo.contains("ASUS")
        || combo.contains("ROG")
        || combo.contains("STRIX")
        || combo.contains("TUF")
        || combo.contains("RC72")
        || combo.contains("RC71")
        || combo.contains("GZ302")
        || combo.contains("GZ301")
    {
        return "ASUS".into();
    }
    if combo.contains("DELL")
        || combo.contains("PRECISION")
        || combo.contains("LATITUDE")
        || combo.contains("OPTIPLEX")
        || combo.contains("XPS")
    {
        return "Dell".into();
    }
    if !raw_vendor.trim().is_empty() {
        return raw_vendor.trim().to_string();
    }
    "Generic".into()
}

#[cfg(target_os = "linux")]
fn read_sysfs_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
}

#[cfg(target_os = "linux")]
fn read_linux_distro() -> Option<String> {
    let raw = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.trim().strip_prefix("PRETTY_NAME=") {
            let val = rest.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

pub fn detect_platform_info(hw: &HardwareSummary) -> OemPlatformInfo {
    let os = hrpc_hal::os_name().to_string();
    let arch = hrpc_hal::arch_name().to_string();

    #[cfg(target_os = "linux")]
    let (raw_vendor, model, bios_version, bios_date, distro, is_immutable_linux) = {
        let dmi_vendor = read_sysfs_trimmed("/sys/class/dmi/id/sys_vendor")
            .or_else(|| read_sysfs_trimmed("/sys/class/dmi/id/board_vendor"))
            .unwrap_or_default();
        let dmi_product = read_sysfs_trimmed("/sys/class/dmi/id/product_name");
        let dmi_board = read_sysfs_trimmed("/sys/class/dmi/id/board_name");
        let model = if !hw.board.trim().is_empty() {
            hw.board.trim().to_string()
        } else {
            dmi_product
                .or(dmi_board)
                .unwrap_or_else(|| "Linux Host".into())
        };
        let bios_version = if !hw.bios.trim().is_empty() {
            hw.bios.trim().to_string()
        } else {
            read_sysfs_trimmed("/sys/class/dmi/id/bios_version").unwrap_or_default()
        };
        let bios_date = read_sysfs_trimmed("/sys/class/dmi/id/bios_date");
        let distro = read_linux_distro();
        let is_immutable_linux = std::path::Path::new("/run/ostree-booted").exists();
        (
            dmi_vendor,
            model,
            bios_version,
            bios_date,
            distro,
            is_immutable_linux,
        )
    };

    #[cfg(not(target_os = "linux"))]
    let (raw_vendor, model, bios_version, bios_date, distro, is_immutable_linux) = {
        (
            String::new(),
            hw.board.trim().to_string(),
            hw.bios.trim().to_string(),
            None,
            None,
            false,
        )
    };

    let vendor = classify_vendor(&raw_vendor, &model, &bios_version, &os);
    OemPlatformInfo {
        vendor,
        model,
        bios_version,
        bios_date,
        os,
        arch,
        gpus: hw.gpus.clone(),
        distro,
        is_immutable_linux,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OemUpdatesConfig {
    pub poll_interval_hours: u64,
    pub startup_delay_secs: u64,
    pub skip_on_battery: bool,
    pub skip_off_grid: bool,
    pub emit_wire_notices: bool,
    pub check_homebrew: bool,
    pub allow_macos_network_scan: bool,
}

impl Default for OemUpdatesConfig {
    fn default() -> Self {
        Self {
            poll_interval_hours: DEFAULT_POLL_INTERVAL_HOURS,
            startup_delay_secs: DEFAULT_STARTUP_DELAY_SECS,
            skip_on_battery: true,
            skip_off_grid: true,
            emit_wire_notices: true,
            check_homebrew: true,
            allow_macos_network_scan: false,
        }
    }
}

impl OemUpdatesConfig {
    pub fn clamp(&mut self) {
        self.poll_interval_hours = self
            .poll_interval_hours
            .clamp(MIN_POLL_INTERVAL_HOURS, MAX_POLL_INTERVAL_HOURS);
        self.startup_delay_secs = self.startup_delay_secs.min(86_400);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OemUpdatesCache {
    pub items: Vec<OemUpdateItem>,
    pub providers: Vec<ProviderRunSummary>,
    pub support_links: Vec<SupportLink>,
    pub last_checked_epoch_s: u64,
    pub last_lvfs_refresh_epoch_s: u64,
    pub skipped_reason: Option<String>,
    pub last_error: Option<String>,
    pub http_cache: HashMap<String, HttpCacheMeta>,
    pub dismissed_ids: HashSet<String>,
    pub announced_keys: HashSet<String>,
    pub config: OemUpdatesConfig,
}

/// Optional runtime interlock callbacks wired by `hrpcd` from HAL, power, and energy modules.
pub struct OemInterlockHooks {
    pub is_on_battery: Arc<dyn Fn() -> bool + Send + Sync>,
    pub is_off_grid: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Default for OemInterlockHooks {
    fn default() -> Self {
        Self {
            is_on_battery: Arc::new(hrpc_hal::is_on_battery),
            is_off_grid: Arc::new(|| false),
        }
    }
}
