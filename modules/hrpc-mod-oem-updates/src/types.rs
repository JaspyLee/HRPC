//! Core data types, platform detection, advisor kinds, configuration, and persisted cache for
//! the cross-OS HRPC single-purpose firmware, driver & OS update advisor modules.

use hrpc_proto::HardwareSummary;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_POLL_INTERVAL_HOURS: u64 = 24;
pub const MIN_POLL_INTERVAL_HOURS: u64 = 1;
pub const MAX_POLL_INTERVAL_HOURS: u64 = 168;
pub const DEFAULT_STARTUP_DELAY_SECS: u64 = 900;

/// Module IDs of the five single-purpose update advisor modules.
pub const UPDATE_ADVISOR_IDS: &[&str] = &[
    "asus_updates",
    "nvidia_updates",
    "lvfs_updates",
    "bazzite_updates",
    "macos_updates",
];

/// Distinct single-purpose firmware, driver, and OS update advisor kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdvisorKind {
    Asus,
    Nvidia,
    Lvfs,
    Bazzite,
    Macos,
}

impl AdvisorKind {
    pub fn all() -> &'static [AdvisorKind] {
        &[
            Self::Asus,
            Self::Nvidia,
            Self::Lvfs,
            Self::Bazzite,
            Self::Macos,
        ]
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim() {
            "asus_updates" => Some(Self::Asus),
            "nvidia_updates" => Some(Self::Nvidia),
            "lvfs_updates" => Some(Self::Lvfs),
            "bazzite_updates" => Some(Self::Bazzite),
            "macos_updates" => Some(Self::Macos),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Asus => "asus_updates",
            Self::Nvidia => "nvidia_updates",
            Self::Lvfs => "lvfs_updates",
            Self::Bazzite => "bazzite_updates",
            Self::Macos => "macos_updates",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Asus => "ASUS Firmware & Driver Advisor",
            Self::Nvidia => "NVIDIA GPU Driver Advisor",
            Self::Lvfs => "LVFS Firmware Advisor",
            Self::Bazzite => "Bazzite & Handheld OS Advisor",
            Self::Macos => "macOS & Homebrew Advisor",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            Self::Asus | Self::Nvidia => "Hardware / Updates",
            Self::Lvfs | Self::Bazzite | Self::Macos => "OS / Updates",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Asus => "Lightweight read-only advisor polling official ASUS BIOS and component driver endpoints for ASUS motherboards, laptops, and handhelds.",
            Self::Nvidia => "Lightweight read-only advisor comparing the installed NVIDIA GPU driver against official WHQL or Linux releases.",
            Self::Lvfs => "Lightweight read-only Linux Vendor Firmware Service advisor querying fwupdmgr for pending UEFI/BIOS, storage, and dock firmware.",
            Self::Bazzite => "Lightweight read-only advisor checking rpm-ostree immutable OS images and Linux handheld/vendor frameworks (hhd, asusctl, supergfxctl).",
            Self::Macos => "Zero-network macOS Software Update plist monitor with optional active scan and read-only Homebrew outdated index check.",
        }
    }

    pub fn capabilities(self) -> Vec<String> {
        let extra = match self {
            Self::Asus => "bios_advisor",
            Self::Nvidia => "driver_advisor",
            Self::Lvfs => "firmware_advisory",
            Self::Bazzite => "framework_advisor",
            Self::Macos => "os_advisor",
        };
        vec![
            self.id().to_string(),
            "update_advisor".to_string(),
            extra.to_string(),
        ]
    }

    pub fn is_os_compatible(self, os: &str) -> bool {
        match self {
            Self::Asus | Self::Nvidia => os.eq_ignore_ascii_case("windows") || os.eq_ignore_ascii_case("linux"),
            Self::Lvfs | Self::Bazzite => os.eq_ignore_ascii_case("linux"),
            Self::Macos => os.eq_ignore_ascii_case("macos"),
        }
    }

    pub fn is_applicable(self, platform: &OemPlatformInfo) -> bool {
        match self {
            Self::Asus => platform.is_asus(),
            Self::Nvidia => self.is_os_compatible(&platform.os) && platform.has_nvidia_gpu(),
            Self::Lvfs => platform.os.eq_ignore_ascii_case("linux") && has_binary("fwupdmgr"),
            Self::Bazzite => {
                platform.os.eq_ignore_ascii_case("linux")
                    && (platform.is_immutable_linux
                        || has_binary("hhd")
                        || has_binary("asusctl")
                        || has_binary("supergfxctl"))
            }
            Self::Macos => platform.os.eq_ignore_ascii_case("macos"),
        }
    }
}

fn has_binary(bin: &str) -> bool {
    if ["/usr/bin", "/bin", "/usr/local/bin", "/usr/sbin", "/sbin"]
        .iter()
        .any(|dir| std::path::Path::new(dir).join(bin).exists())
    {
        return true;
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if dir.join(bin).exists() {
                return true;
            }
        }
    }
    false
}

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
            || (self.os.eq_ignore_ascii_case("linux")
                && std::path::Path::new("/proc/driver/nvidia/version").exists())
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
    pub skip_when_busy: bool,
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
            skip_when_busy: true,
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

/// Optional runtime interlock callbacks wired by `hrpcd` from HAL, power, energy, and compute modules.
pub struct OemInterlockHooks {
    pub is_on_battery: Arc<dyn Fn() -> bool + Send + Sync>,
    pub is_off_grid: Arc<dyn Fn() -> bool + Send + Sync>,
    pub is_busy: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl OemInterlockHooks {
    pub fn clone_hooks(&self) -> Self {
        Self {
            is_on_battery: Arc::clone(&self.is_on_battery),
            is_off_grid: Arc::clone(&self.is_off_grid),
            is_busy: Arc::clone(&self.is_busy),
        }
    }
}

impl Clone for OemInterlockHooks {
    fn clone(&self) -> Self {
        self.clone_hooks()
    }
}

impl Default for OemInterlockHooks {
    fn default() -> Self {
        Self {
            is_on_battery: Arc::new(hrpc_hal::is_on_battery),
            is_off_grid: Arc::new(|| false),
            is_busy: Arc::new(|| false),
        }
    }
}
