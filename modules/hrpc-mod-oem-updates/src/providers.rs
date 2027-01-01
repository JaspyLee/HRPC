//! Pluggable, lightweight, read-only OEM firmware, driver & framework update providers.
//!
//! Each provider only runs when its matching vendor/OS/hardware is present on the local host:
//! - `asus_windows`: Reuses existing `ops.updates`/`ops.check_updates` PnP + ASUS API engine.
//! - `asus_bios`: Cross-platform ASUS ROG / motherboard BIOS check (`GetPDBIOS` JSON).
//! - `lvfs_fwupd`: Linux LVFS firmware check via `fwupdmgr` (Dell Precision, ROG Ally X, NVMe).
//! - `nvidia_driver`: NVIDIA Linux `latest.txt` / Windows `AjaxDriverService` WHQL lookup.
//! - `linux_oem_frameworks`: Bazzite `rpm-ostree --check` + `hhd`, `asusctl`, `supergfxctl`.
//! - `macos_updates`: Local `SoftwareUpdate.plist` (<5ms, zero-network) + optional `softwareupdate` & `brew`.

use crate::http::{build_http_client, fetch_text_cached, FetchOutcome};
use crate::types::{
    epoch_now, AdvisorKind, HttpCacheMeta, OemItemStatus, OemPlatformInfo, OemUpdateCategory,
    OemUpdateItem, OemUpdatesConfig, ProviderRunSummary, SupportLink,
};
use crate::version::{
    asus_bios_endpoint, compare_versions, dell_support_url, is_bloatware_title, make_item_id,
    nvidia_windows_ids, parse_asus_bios_and_model,
};
use hrpc_core::ModuleManager;
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LVFS_REFRESH_INTERVAL_SECS: u64 = 86_400;

pub struct ProviderContext<'a> {
    pub platform: &'a OemPlatformInfo,
    pub config: &'a OemUpdatesConfig,
    pub modules: &'a Arc<ModuleManager>,
    pub http_cache: &'a mut HashMap<String, HttpCacheMeta>,
    pub prev_items: &'a [OemUpdateItem],
    pub last_lvfs_refresh_epoch_s: &'a mut u64,
    pub force: bool,
}

fn prev_items_for(prev: &[OemUpdateItem], provider: &str) -> Vec<OemUpdateItem> {
    prev.iter()
        .filter(|i| i.provider == provider)
        .cloned()
        .collect()
}

fn count_updates(items: &[OemUpdateItem]) -> usize {
    items
        .iter()
        .filter(|i| i.status == OemItemStatus::UpdateAvailable)
        .count()
}

#[derive(Debug)]
struct CmdResult {
    status_code: Option<i32>,
    stdout: String,
    stderr: String,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
fn run_cmd_timeout(program: &str, args: &[&str], timeout: Duration) -> Option<CmdResult> {
    run_cmd_timeout_env(program, args, &[], timeout)
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
fn run_cmd_timeout_env(
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
) -> Option<CmdResult> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();

    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = out_pipe {
            let _ = p.take(512 * 1024).read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = err_pipe {
            let _ = p.take(128 * 1024).read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => break None,
        }
    };

    // Check timeout/status before joining reader threads so orphaned grandchildren
    // holding stdout/stderr pipes open cannot stall the worker indefinitely.
    let status = status?;
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Some(CmdResult {
        status_code: status.code(),
        stdout,
        stderr,
    })
}

fn ensure_client<'a>(slot: &'a mut Option<Client>) -> Result<&'a Client, String> {
    if slot.is_none() {
        *slot = Some(build_http_client()?);
    }
    Ok(slot.as_ref().unwrap())
}

// ============================================================================
// Pure Parsers (public for unit testing)
// ============================================================================

/// Parses ASUS `GetPDBIOS` JSON payload and picks the newest BIOS entry vs `current_bios`.
pub fn parse_asus_bios_json(
    raw: &str,
    current_bios: &str,
    model_short: &str,
    support_url: &str,
) -> Result<Vec<OemUpdateItem>, String> {
    let val: Value = serde_json::from_str(raw).map_err(|e| format!("asus JSON parse: {e}"))?;
    let objs = val
        .pointer("/Result/Obj")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "asus JSON missing Result.Obj".to_string())?;

    let mut best: Option<(String, Option<String>, Option<String>, String)> = None;
    for obj in objs {
        let Some(files) = obj.get("Files").and_then(|v| v.as_array()) else {
            continue;
        };
        for f in files {
            let title = f.get("Title").and_then(|v| v.as_str()).unwrap_or("").trim();
            if is_bloatware_title(title) {
                continue;
            }
            let version = f
                .get("Version")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .trim_start_matches(['v', 'V'])
                .to_string();
            if version.is_empty() {
                continue;
            }
            // Skip beta/non-numeric-leading entries only if they have no numeric part
            if !version.chars().any(|c| c.is_ascii_digit()) {
                continue;
            }
            let date = f
                .get("ReleaseDate")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let dl_url = f
                .pointer("/DownloadUrl/Global")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let display_title = if title.is_empty() {
                format!("{model_short} BIOS {version}")
            } else if title.to_ascii_lowercase().contains("bios") {
                format!("{title} ({version})")
            } else {
                format!("{title} {version}")
            };

            let replace = match best {
                None => true,
                Some((ref bv, _, _, _)) => compare_versions(&version, bv) == Ordering::Greater,
            };
            if replace {
                best = Some((version, date, dl_url, display_title));
            }
        }
    }

    let Some((latest_ver, date, dl_url, title)) = best else {
        return Ok(Vec::new());
    };

    let installed = if current_bios.trim().is_empty() {
        None
    } else {
        Some(current_bios.trim().to_string())
    };
    let status = match installed.as_deref() {
        Some(cur) if compare_versions(&latest_ver, cur) == Ordering::Greater => {
            OemItemStatus::UpdateAvailable
        }
        Some(_) => OemItemStatus::UpToDate,
        None => OemItemStatus::Advisory,
    };

    Ok(vec![OemUpdateItem {
        id: make_item_id("asus_bios", &format!("{model_short}-bios")),
        provider: "asus_bios".into(),
        category: OemUpdateCategory::Bios,
        title,
        installed_version: installed,
        available_version: Some(latest_ver),
        release_date: date,
        download_url: dl_url.or_else(|| Some(support_url.to_string())),
        action_hint: Some("Download BIOS from ASUS Support and flash via EZ Flash / UEFI.".into()),
        status,
        critical: status == OemItemStatus::UpdateAvailable,
    }])
}

/// Converts the enriched Windows `ops.updates` RPC JSON payload into normalized `OemUpdateItem`s.
pub fn parse_asus_windows_ops_updates(val: &Value, support_url: &str) -> Vec<OemUpdateItem> {
    let mut out = Vec::new();
    let convert_slice = |key: &str, cat: OemUpdateCategory, out: &mut Vec<OemUpdateItem>| {
        let Some(arr) = val.get(key).and_then(|v| v.as_array()) else {
            return;
        };
        for item in arr {
            let status_raw = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let status = match status_raw {
                "update_available" => OemItemStatus::UpdateAvailable,
                "up_to_date" => OemItemStatus::UpToDate,
                _ => continue,
            };
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if title.is_empty() || is_bloatware_title(title) {
                continue;
            }
            let avail = item
                .get("version")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let inst = item
                .get("installed_version")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let date = item
                .get("date")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let dl_url = item
                .get("download_url")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| Some(support_url.to_string()));
            let item_cat = item
                .get("category")
                .and_then(|v| v.as_str())
                .map(|c| {
                    if c.eq_ignore_ascii_case("bios") {
                        OemUpdateCategory::Bios
                    } else if c.to_ascii_lowercase().contains("firmware") {
                        OemUpdateCategory::Firmware
                    } else {
                        cat
                    }
                })
                .unwrap_or(cat);

            out.push(OemUpdateItem {
                id: make_item_id("asus_windows", title),
                provider: "asus_windows".into(),
                category: item_cat,
                title: title.to_string(),
                installed_version: inst,
                available_version: avail,
                release_date: date,
                download_url: dl_url,
                action_hint: Some(if item_cat == OemUpdateCategory::Bios {
                    "Download from ASUS and apply in UEFI EZ Flash.".into()
                } else {
                    "Download official driver package from ASUS.".into()
                }),
                status,
                critical: item_cat == OemUpdateCategory::Bios
                    && status == OemItemStatus::UpdateAvailable,
            });
        }
    };

    convert_slice("bios_items", OemUpdateCategory::Bios, &mut out);
    convert_slice("driver_items", OemUpdateCategory::Driver, &mut out);
    out
}

/// Parses `fwupdmgr get-updates --json` stdout into normalized LVFS firmware items.
pub fn parse_fwupdmgr_updates_json(raw: &str) -> Result<Vec<OemUpdateItem>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|e| format!("fwupdmgr JSON: {e}"))?;
    let mut out = Vec::new();
    let Some(devices) = val.get("Devices").and_then(|v| v.as_array()) else {
        return Ok(out);
    };
    for dev in devices {
        let name = dev
            .get("Name")
            .and_then(|v| v.as_str())
            .unwrap_or("System Firmware")
            .trim();
        let inst_ver = dev
            .get("Version")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(rel) = dev
            .get("Releases")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        else {
            continue;
        };
        let avail_ver = rel
            .get("Version")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let urgency = rel
            .get("Urgency")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let critical = urgency == "critical" || urgency == "high";
        let dl_url = rel
            .get("Homepage")
            .or_else(|| rel.get("Uri"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let release_date = rel
            .get("Created")
            .and_then(|v| v.as_u64())
            .map(|ts| format!("epoch:{ts}"));
        let category = if name.to_ascii_lowercase().contains("system")
            || name.to_ascii_lowercase().contains("bios")
            || name.to_ascii_lowercase().contains("uefi")
        {
            OemUpdateCategory::Bios
        } else {
            OemUpdateCategory::Firmware
        };

        out.push(OemUpdateItem {
            id: make_item_id("lvfs_fwupd", name),
            provider: "lvfs_fwupd".into(),
            category,
            title: format!("{name} (LVFS)"),
            installed_version: inst_ver,
            available_version: avail_ver,
            release_date,
            download_url: dl_url,
            action_hint: Some("Run: fwupdmgr update (reboot may be required)".into()),
            status: OemItemStatus::UpdateAvailable,
            critical,
        });
    }
    Ok(out)
}

/// Parses installed NVIDIA Linux driver version from `/proc/driver/nvidia/version`.
pub fn parse_nvidia_linux_proc_version(raw: &str) -> Option<String> {
    for line in raw.lines() {
        if line.contains("Kernel Module") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if let Some(pos) = parts.iter().position(|p| *p == "Module")
                && let Some(ver) = parts.get(pos + 1)
                && ver.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                return Some((*ver).to_string());
            }
        }
    }
    None
}

/// Parses `https://download.nvidia.com/XFree86/Linux-x86_64/latest.txt`.
/// Example: `"620.85.02 620.85.02/NVIDIA-Linux-x86_64-620.85.02.run"`
pub fn parse_nvidia_linux_latest_txt(raw: &str) -> Option<(String, String)> {
    let line = raw.lines().find(|l| !l.trim().is_empty())?;
    let mut parts = line.split_whitespace();
    let ver = parts.next()?.trim();
    if !ver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let rel_path = parts
        .next()
        .unwrap_or(&format!("{ver}/NVIDIA-Linux-x86_64-{ver}.run"))
        .trim()
        .to_string();
    let url = format!("https://download.nvidia.com/XFree86/Linux-x86_64/{rel_path}");
    Some((ver.to_string(), url))
}

/// Parses NVIDIA Windows `AjaxDriverService.php` JSON response.
/// Returns `(version, release_date, download_url)`.
pub fn parse_nvidia_windows_json(raw: &str) -> Result<(String, Option<String>, String), String> {
    let val: Value = serde_json::from_str(raw).map_err(|e| format!("nvidia JSON: {e}"))?;
    let info = val
        .pointer("/IDS/0/downloadInfo")
        .ok_or_else(|| "nvidia JSON missing IDS[0].downloadInfo".to_string())?;
    let ver = info
        .get("Version")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "nvidia JSON missing Version".to_string())?;
    let date = info
        .get("ReleaseDateTime")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let url = info
        .get("DownloadURL")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://www.nvidia.com/en-us/drivers/".into());
    Ok((ver, date, url))
}

/// Parses `rpm-ostree status --json` -> `(booted_version, optional_image_ref)`.
pub fn parse_rpm_ostree_status_json(raw: &str) -> Option<(String, Option<String>)> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let deps = val.get("deployments")?.as_array()?;
    let booted = deps
        .iter()
        .find(|d| d.get("booted").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| deps.first())?;
    let ver = booted
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let img_ref = booted
        .get("container-image-reference")
        .or_else(|| booted.get("origin"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some((ver, img_ref))
}

/// Parses `rpm-ostree upgrade --check` stdout and returns available version if an update exists.
pub fn parse_rpm_ostree_check_output(stdout: &str) -> Option<String> {
    let mut in_available = false;
    for line in stdout.lines() {
        let t = line.trim();
        if t.starts_with("AvailableUpdate:") {
            in_available = true;
            continue;
        }
        if in_available && let Some(rest) = t.strip_prefix("Version:") {
            let v = rest.split_whitespace().next().unwrap_or("").trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Parses GitHub `/releases/latest` JSON -> `(tag, html_url, published_at)`.
pub fn parse_github_latest_release(raw: &str) -> Option<(String, String, Option<String>)> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let tag = val
        .get("tag_name")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    if tag.is_empty() {
        return None;
    }
    let url = val
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let date = val
        .get("published_at")
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(10).collect());
    Some((tag, url, date))
}

/// Parses GitLab `/releases?per_page=1` JSON array -> `(tag, web_url, released_at)`.
pub fn parse_gitlab_latest_release(raw: &str) -> Option<(String, String, Option<String>)> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let rel = val.as_array()?.first()?;
    let tag = rel
        .get("tag_name")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    if tag.is_empty() {
        return None;
    }
    let url = rel
        .pointer("/_links/self")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let date = rel
        .get("released_at")
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(10).collect());
    Some((tag, url, date))
}

/// Parses `/Library/Preferences/com.apple.SoftwareUpdate.plist` converted via `plutil -convert json -o -`.
pub fn parse_macos_swupdate_plist_json(raw: &str) -> (Vec<OemUpdateItem>, Option<String>) {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (Vec::new(), None);
    };
    let last_date = val
        .get("LastSuccessfulDate")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut items = Vec::new();
    if let Some(arr) = val.get("RecommendedUpdates").and_then(|v| v.as_array()) {
        for entry in arr {
            let name = entry
                .get("Display Name")
                .and_then(|v| v.as_str())
                .unwrap_or("macOS Update")
                .trim();
            let ver = entry
                .get("Display Version")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let key = entry
                .get("Product Key")
                .and_then(|v| v.as_str())
                .unwrap_or(name);
            items.push(OemUpdateItem {
                id: make_item_id("macos_updates", key),
                provider: "macos_updates".into(),
                category: OemUpdateCategory::Os,
                title: name.to_string(),
                installed_version: None,
                available_version: ver,
                release_date: None,
                download_url: None,
                action_hint: Some("System Settings -> Software Update (or: softwareupdate -i -a)".into()),
                status: OemItemStatus::UpdateAvailable,
                critical: name.to_ascii_lowercase().contains("security"),
            });
        }
    }
    (items, last_date)
}

/// Parses `softwareupdate --list` stdout into OS update items.
pub fn parse_macos_swupdate_list_output(stdout: &str) -> Vec<OemUpdateItem> {
    let mut items = Vec::new();
    let mut pending_label: Option<String> = None;
    for line in stdout.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("* Label:") {
            pending_label = Some(rest.trim().to_string());
            continue;
        }
        if t.starts_with("Title:") {
            let mut title = String::new();
            let mut version = None;
            for part in t.split(',') {
                let p = part.trim();
                if let Some(v) = p.strip_prefix("Title:") {
                    title = v.trim().to_string();
                } else if let Some(v) = p.strip_prefix("Version:") {
                    let s = v.trim();
                    if !s.is_empty() {
                        version = Some(s.to_string());
                    }
                }
            }
            if !title.is_empty() {
                let key = pending_label.take().unwrap_or_else(|| title.clone());
                items.push(OemUpdateItem {
                    id: make_item_id("macos_updates", &key),
                    provider: "macos_updates".into(),
                    category: OemUpdateCategory::Os,
                    title: title.clone(),
                    installed_version: None,
                    available_version: version,
                    release_date: None,
                    download_url: None,
                    action_hint: Some(
                        "System Settings -> Software Update (or: softwareupdate -i -a)".into(),
                    ),
                    status: OemItemStatus::UpdateAvailable,
                    critical: title.to_ascii_lowercase().contains("security"),
                });
            }
        }
    }
    items
}

/// Parses `brew outdated --json=v2` -> `(formula_count, cask_count, sample_names)`.
pub fn parse_brew_outdated_json(raw: &str) -> Option<(usize, usize, Vec<String>)> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let formulae = val
        .get("formulae")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let casks = val
        .get("casks")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let mut names = Vec::new();
    for entry in formulae.iter().chain(casks.iter()).take(5) {
        if let Some(n) = entry.get("name").and_then(|v| v.as_str()) {
            names.push(n.to_string());
        }
    }
    Some((formulae.len(), casks.len(), names))
}

fn first_version_token(raw: &str) -> Option<String> {
    for tok in raw.split_whitespace() {
        let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.');
        if clean.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Some(clean.to_string());
        }
    }
    None
}

// ============================================================================
// Live Provider Execution
// ============================================================================

fn run_asus_windows(ctx: &ProviderContext<'_>, support_url: &str) -> Option<(Vec<OemUpdateItem>, ProviderRunSummary)> {
    if !ctx.platform.os.eq_ignore_ascii_case("windows") || !ctx.platform.is_asus() {
        return None;
    }
    // Check if local ops module advertises driver_updates
    let has_cap = ctx
        .modules
        .list_statuses()
        .iter()
        .any(|m| m.id == "ops" && m.enabled && m.capabilities.iter().any(|c| c == "driver_updates"));
    if !has_cap {
        return None;
    }

    let trigger = ctx.modules.dispatch_rpc("ops.check_updates", json!({}));
    if !trigger.ok {
        return Some((
            Vec::new(),
            ProviderRunSummary {
                id: "asus_windows".into(),
                label: "ASUS Support (PnP)".into(),
                status: "error".into(),
                update_count: 0,
                checked_count: 0,
                note: trigger.error,
            },
        ));
    }

    let deadline = Instant::now() + Duration::from_secs(25);
    let mut final_val = None;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let resp = ctx.modules.dispatch_rpc("ops.updates", json!({}));
        if resp.ok {
            let val = resp.result;
            let loading = val.get("loading").and_then(|v| v.as_bool()).unwrap_or(false);
            let loaded = val.get("loaded").and_then(|v| v.as_bool()).unwrap_or(false);
            if !loading && (loaded || Instant::now() >= deadline) {
                final_val = Some(val);
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }

    let Some(val) = final_val else {
        return Some((
            prev_items_for(ctx.prev_items, "asus_windows"),
            ProviderRunSummary {
                id: "asus_windows".into(),
                label: "ASUS Support (PnP)".into(),
                status: "error".into(),
                update_count: 0,
                checked_count: 0,
                note: Some("Timed out waiting for ops.updates".into()),
            },
        ));
    };

    let items = parse_asus_windows_ops_updates(&val, support_url);
    let upd_cnt = count_updates(&items);
    let err = val
        .get("last_error")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Some((
        items.clone(),
        ProviderRunSummary {
            id: "asus_windows".into(),
            label: "ASUS Support (PnP)".into(),
            status: if err.is_some() && items.is_empty() {
                "error".into()
            } else {
                "ok".into()
            },
            update_count: upd_cnt,
            checked_count: items.len(),
            note: err,
        },
    ))
}

fn run_asus_bios(
    ctx: &mut ProviderContext<'_>,
    client_slot: &mut Option<Client>,
) -> Option<(Vec<OemUpdateItem>, ProviderRunSummary, Option<SupportLink>)> {
    if !ctx.platform.is_asus() {
        return None;
    }
    let (model_short, bios_num) =
        parse_asus_bios_and_model(&ctx.platform.bios_version, &ctx.platform.model);
    let (api_url, support_url) = asus_bios_endpoint(&model_short, &ctx.platform.model)?;
    let link = Some(SupportLink {
        label: format!("ASUS {model_short} BIOS"),
        url: support_url.clone(),
    });

    // If Windows PnP ASUS provider already handles this host, we only return the support link.
    if ctx.platform.os.eq_ignore_ascii_case("windows") {
        let has_win_ops = ctx
            .modules
            .list_statuses()
            .iter()
            .any(|m| m.id == "ops" && m.enabled && m.capabilities.iter().any(|c| c == "driver_updates"));
        if has_win_ops {
            return Some((
                Vec::new(),
                ProviderRunSummary {
                    id: "asus_bios".into(),
                    label: "ASUS BIOS".into(),
                    status: "skipped".into(),
                    update_count: 0,
                    checked_count: 0,
                    note: Some("Covered by asus_windows".into()),
                },
                link,
            ));
        }
    }

    let prev_meta = ctx.http_cache.get(&api_url).cloned();
    let client = match ensure_client(client_slot) {
        Ok(c) => c,
        Err(e) => {
            return Some((
                prev_items_for(ctx.prev_items, "asus_bios"),
                ProviderRunSummary {
                    id: "asus_bios".into(),
                    label: "ASUS BIOS".into(),
                    status: "error".into(),
                    update_count: 0,
                    checked_count: 0,
                    note: Some(e),
                },
                link,
            ));
        }
    };

    match fetch_text_cached(client, &api_url, prev_meta.as_ref()) {
        Ok(FetchOutcome::NotModified) => {
            let items = prev_items_for(ctx.prev_items, "asus_bios");
            let upd = count_updates(&items);
            let cnt = items.len();
            Some((
                items,
                ProviderRunSummary {
                    id: "asus_bios".into(),
                    label: "ASUS BIOS".into(),
                    status: "ok".into(),
                    update_count: upd,
                    checked_count: cnt,
                    note: Some("304 unchanged".into()),
                },
                link,
            ))
        }
        Ok(FetchOutcome::Body(body, meta)) => {
            ctx.http_cache.insert(api_url, meta);
            match parse_asus_bios_json(&body, &bios_num, &model_short, &support_url) {
                Ok(items) => {
                    let upd = count_updates(&items);
                    let cnt = items.len();
                    Some((
                        items,
                        ProviderRunSummary {
                            id: "asus_bios".into(),
                            label: "ASUS BIOS".into(),
                            status: "ok".into(),
                            update_count: upd,
                            checked_count: cnt,
                            note: None,
                        },
                        link,
                    ))
                }
                Err(e) => Some((
                    prev_items_for(ctx.prev_items, "asus_bios"),
                    ProviderRunSummary {
                        id: "asus_bios".into(),
                        label: "ASUS BIOS".into(),
                        status: "error".into(),
                        update_count: 0,
                        checked_count: 0,
                        note: Some(e),
                    },
                    link,
                )),
            }
        }
        Err(e) => Some((
            prev_items_for(ctx.prev_items, "asus_bios"),
            ProviderRunSummary {
                id: "asus_bios".into(),
                label: "ASUS BIOS".into(),
                status: "error".into(),
                update_count: 0,
                checked_count: 0,
                note: Some(e),
            },
            link,
        )),
    }
}

fn run_lvfs_fwupd(ctx: &mut ProviderContext<'_>) -> Option<(Vec<OemUpdateItem>, ProviderRunSummary)> {
    if !ctx.platform.os.eq_ignore_ascii_case("linux") {
        return None;
    }
    // Check if fwupdmgr exists
    let ver_check = run_cmd_timeout("fwupdmgr", &["--version"], Duration::from_secs(4))?;
    if ver_check.status_code != Some(0) {
        return None;
    }

    let now = epoch_now();
    let should_refresh = ctx.force || now.saturating_sub(*ctx.last_lvfs_refresh_epoch_s) >= LVFS_REFRESH_INTERVAL_SECS;
    let mut refresh_note = None;
    if should_refresh {
        if let Some(r) = run_cmd_timeout("fwupdmgr", &["refresh"], Duration::from_secs(15)) {
            if r.status_code == Some(0) || r.status_code == Some(2) {
                *ctx.last_lvfs_refresh_epoch_s = now;
            } else {
                refresh_note = Some("cached LVFS metadata".into());
            }
        }
    }

    let mut out = run_cmd_timeout(
        "fwupdmgr",
        &["get-updates", "--json", "--no-authenticate"],
        Duration::from_secs(12),
    );
    // Retry without --no-authenticate on older fwupd builds that reject the flag.
    if let Some(ref res) = out
        && res.status_code != Some(0)
        && res.status_code != Some(2)
        && res.stderr.contains("no-authenticate")
    {
        out = run_cmd_timeout("fwupdmgr", &["get-updates", "--json"], Duration::from_secs(12));
    }

    let Some(res) = out else {
        return Some((
            prev_items_for(ctx.prev_items, "lvfs_fwupd"),
            ProviderRunSummary {
                id: "lvfs_fwupd".into(),
                label: "LVFS / fwupd".into(),
                status: "error".into(),
                update_count: 0,
                checked_count: 0,
                note: Some("fwupdmgr timed out".into()),
            },
        ));
    };

    // Exit code 2 explicitly means "no updates available" in fwupdmgr.
    if res.status_code == Some(2) {
        let mut items = Vec::new();
        if !ctx.platform.bios_version.trim().is_empty() {
            items.push(OemUpdateItem {
                id: make_item_id("lvfs_fwupd", "system-bios"),
                provider: "lvfs_fwupd".into(),
                category: OemUpdateCategory::Bios,
                title: format!("{} System BIOS (LVFS)", ctx.platform.model),
                installed_version: Some(ctx.platform.bios_version.clone()),
                available_version: Some(ctx.platform.bios_version.clone()),
                release_date: ctx.platform.bios_date.clone(),
                download_url: dell_support_url(&ctx.platform.model),
                action_hint: None,
                status: OemItemStatus::UpToDate,
                critical: false,
            });
        }
        return Some((
            items,
            ProviderRunSummary {
                id: "lvfs_fwupd".into(),
                label: "LVFS / fwupd".into(),
                status: "ok".into(),
                update_count: 0,
                checked_count: 1,
                note: refresh_note.or_else(|| Some("No LVFS updates pending".into())),
            },
        ));
    }

    if res.status_code != Some(0) {
        return Some((
            prev_items_for(ctx.prev_items, "lvfs_fwupd"),
            ProviderRunSummary {
                id: "lvfs_fwupd".into(),
                label: "LVFS / fwupd".into(),
                status: "error".into(),
                update_count: 0,
                checked_count: 0,
                note: Some(res.stderr.lines().next().unwrap_or("fwupdmgr failed").trim().to_string()),
            },
        ));
    }

    match parse_fwupdmgr_updates_json(&res.stdout) {
        Ok(items) => {
            let upd = count_updates(&items);
            let cnt = items.len();
            Some((
                items,
                ProviderRunSummary {
                    id: "lvfs_fwupd".into(),
                    label: "LVFS / fwupd".into(),
                    status: "ok".into(),
                    update_count: upd,
                    checked_count: cnt,
                    note: refresh_note,
                },
            ))
        }
        Err(e) => Some((
            prev_items_for(ctx.prev_items, "lvfs_fwupd"),
            ProviderRunSummary {
                id: "lvfs_fwupd".into(),
                label: "LVFS / fwupd".into(),
                status: "error".into(),
                update_count: 0,
                checked_count: 0,
                note: Some(e),
            },
        )),
    }
}

fn read_local_nvidia_version(os: &str) -> Option<String> {
    if os.eq_ignore_ascii_case("linux")
        && let Ok(raw) = std::fs::read_to_string("/proc/driver/nvidia/version")
        && let Some(ver) = parse_nvidia_linux_proc_version(&raw)
    {
        return Some(ver);
    }
    let out = run_cmd_timeout(
        "nvidia-smi",
        &["--query-gpu=driver_version", "--format=csv,noheader"],
        Duration::from_secs(5),
    )?;
    if out.status_code != Some(0) {
        return None;
    }
    out.stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|s| s.to_string())
}

fn run_nvidia_driver(
    ctx: &mut ProviderContext<'_>,
    client_slot: &mut Option<Client>,
) -> Option<(Vec<OemUpdateItem>, ProviderRunSummary)> {
    if !ctx.platform.has_nvidia_gpu() {
        return None;
    }
    let installed = read_local_nvidia_version(&ctx.platform.os);
    let gpu_name = ctx
        .platform
        .gpus
        .iter()
        .find(|g| g.to_ascii_uppercase().contains("NVIDIA"))
        .cloned()
        .unwrap_or_else(|| "NVIDIA GPU".into());

    let client = match ensure_client(client_slot) {
        Ok(c) => c,
        Err(e) => {
            return Some((
                prev_items_for(ctx.prev_items, "nvidia_driver"),
                ProviderRunSummary {
                    id: "nvidia_driver".into(),
                    label: "NVIDIA Driver".into(),
                    status: "error".into(),
                    update_count: 0,
                    checked_count: 0,
                    note: Some(e),
                },
            ));
        }
    };

    if ctx.platform.os.eq_ignore_ascii_case("linux") {
        let url = "https://download.nvidia.com/XFree86/Linux-x86_64/latest.txt";
        let prev_meta = ctx.http_cache.get(url).cloned();
        let (latest_ver, dl_url) = match fetch_text_cached(client, url, prev_meta.as_ref()) {
            Ok(FetchOutcome::NotModified) => {
                let items = prev_items_for(ctx.prev_items, "nvidia_driver");
                let upd = count_updates(&items);
                let cnt = items.len();
                return Some((
                    items,
                    ProviderRunSummary {
                        id: "nvidia_driver".into(),
                        label: "NVIDIA Driver".into(),
                        status: "ok".into(),
                        update_count: upd,
                        checked_count: cnt,
                        note: Some("304 unchanged".into()),
                    },
                ));
            }
            Ok(FetchOutcome::Body(body, meta)) => {
                ctx.http_cache.insert(url.to_string(), meta);
                match parse_nvidia_linux_latest_txt(&body) {
                    Some(pair) => pair,
                    None => {
                        return Some((
                            prev_items_for(ctx.prev_items, "nvidia_driver"),
                            ProviderRunSummary {
                                id: "nvidia_driver".into(),
                                label: "NVIDIA Driver".into(),
                                status: "error".into(),
                                update_count: 0,
                                checked_count: 0,
                                note: Some("Could not parse latest.txt".into()),
                            },
                        ));
                    }
                }
            }
            Err(e) => {
                return Some((
                    prev_items_for(ctx.prev_items, "nvidia_driver"),
                    ProviderRunSummary {
                        id: "nvidia_driver".into(),
                        label: "NVIDIA Driver".into(),
                        status: "error".into(),
                        update_count: 0,
                        checked_count: 0,
                        note: Some(e),
                    },
                ));
            }
        };

        let status = match installed.as_deref() {
            Some(cur) if compare_versions(&latest_ver, cur) == Ordering::Greater => {
                OemItemStatus::UpdateAvailable
            }
            Some(_) => OemItemStatus::UpToDate,
            None => OemItemStatus::Advisory,
        };
        let hint = if ctx.platform.is_immutable_linux {
            "Bundled in Bazzite image — run: ujust update / rpm-ostree upgrade".into()
        } else {
            "Check distro NVIDIA package before running .run installer.".into()
        };
        let item = OemUpdateItem {
            id: make_item_id("nvidia_driver", "linux-driver"),
            provider: "nvidia_driver".into(),
            category: OemUpdateCategory::Driver,
            title: format!("{gpu_name} Driver"),
            installed_version: installed,
            available_version: Some(latest_ver),
            release_date: None,
            download_url: Some(dl_url),
            action_hint: Some(hint),
            status,
            critical: false,
        };
        let upd = usize::from(status == OemItemStatus::UpdateAvailable);
        return Some((
            vec![item],
            ProviderRunSummary {
                id: "nvidia_driver".into(),
                label: "NVIDIA Driver".into(),
                status: "ok".into(),
                update_count: upd,
                checked_count: 1,
                note: None,
            },
        ));
    }

    if ctx.platform.os.eq_ignore_ascii_case("windows") {
        let (psid, pfid) = nvidia_windows_ids(&gpu_name);
        let url = format!(
            "https://gfwsl.geforce.com/services_toolkit/services/com/nvidia/services/AjaxDriverService.php?func=DriverManualLookup&psid={psid}&pfid={pfid}&osID=57&languageCode=1033&isWHQL=1&dch=1&sort1=0&numberOfResults=1"
        );
        let prev_meta = ctx.http_cache.get(&url).cloned();
        let (latest_ver, rel_date, dl_url) = match fetch_text_cached(client, &url, prev_meta.as_ref()) {
            Ok(FetchOutcome::NotModified) => {
                let items = prev_items_for(ctx.prev_items, "nvidia_driver");
                let upd = count_updates(&items);
                let cnt = items.len();
                return Some((
                    items,
                    ProviderRunSummary {
                        id: "nvidia_driver".into(),
                        label: "NVIDIA Driver".into(),
                        status: "ok".into(),
                        update_count: upd,
                        checked_count: cnt,
                        note: Some("304 unchanged".into()),
                    },
                ));
            }
            Ok(FetchOutcome::Body(body, meta)) => {
                ctx.http_cache.insert(url, meta);
                match parse_nvidia_windows_json(&body) {
                    Ok(t) => t,
                    Err(e) => {
                        return Some((
                            prev_items_for(ctx.prev_items, "nvidia_driver"),
                            ProviderRunSummary {
                                id: "nvidia_driver".into(),
                                label: "NVIDIA Driver".into(),
                                status: "error".into(),
                                update_count: 0,
                                checked_count: 0,
                                note: Some(e),
                            },
                        ));
                    }
                }
            }
            Err(e) => {
                return Some((
                    prev_items_for(ctx.prev_items, "nvidia_driver"),
                    ProviderRunSummary {
                        id: "nvidia_driver".into(),
                        label: "NVIDIA Driver".into(),
                        status: "error".into(),
                        update_count: 0,
                        checked_count: 0,
                        note: Some(e),
                    },
                ));
            }
        };

        let status = match installed.as_deref() {
            Some(cur) if compare_versions(&latest_ver, cur) == Ordering::Greater => {
                OemItemStatus::UpdateAvailable
            }
            Some(_) => OemItemStatus::UpToDate,
            None => OemItemStatus::Advisory,
        };
        let item = OemUpdateItem {
            id: make_item_id("nvidia_driver", "windows-driver"),
            provider: "nvidia_driver".into(),
            category: OemUpdateCategory::Driver,
            title: format!("{gpu_name} WHQL Driver"),
            installed_version: installed,
            available_version: Some(latest_ver),
            release_date: rel_date,
            download_url: Some(dl_url),
            action_hint: Some("Download official WHQL DCH driver package.".into()),
            status,
            critical: false,
        };
        let upd = usize::from(status == OemItemStatus::UpdateAvailable);
        return Some((
            vec![item],
            ProviderRunSummary {
                id: "nvidia_driver".into(),
                label: "NVIDIA Driver".into(),
                status: "ok".into(),
                update_count: upd,
                checked_count: 1,
                note: None,
            },
        ));
    }

    None
}

fn run_linux_oem_frameworks(
    ctx: &mut ProviderContext<'_>,
    client_slot: &mut Option<Client>,
) -> Option<(Vec<OemUpdateItem>, ProviderRunSummary)> {
    if !ctx.platform.os.eq_ignore_ascii_case("linux") {
        return None;
    }
    let mut items = Vec::new();
    let mut checked = 0usize;
    let mut notes = Vec::new();

    // 1. Bazzite / rpm-ostree immutable OS image check
    if let Some(status_out) = run_cmd_timeout("rpm-ostree", &["status", "--json"], Duration::from_secs(6))
        && status_out.status_code == Some(0)
        && let Some((booted_ver, img_ref)) = parse_rpm_ostree_status_json(&status_out.stdout)
    {
        checked += 1;
        let avail_ver = run_cmd_timeout("rpm-ostree", &["upgrade", "--check"], Duration::from_secs(20))
            .filter(|r| r.status_code == Some(0) || r.status_code == Some(77))
            .and_then(|r| parse_rpm_ostree_check_output(&r.stdout));
        let label = img_ref
            .as_deref()
            .and_then(|r| r.rsplit('/').next())
            .unwrap_or("rpm-ostree OS");
        let status = match avail_ver.as_deref() {
            Some(av) if av != booted_ver => OemItemStatus::UpdateAvailable,
            _ => OemItemStatus::UpToDate,
        };
        items.push(OemUpdateItem {
            id: make_item_id("linux_oem", "rpm-ostree-image"),
            provider: "linux_oem".into(),
            category: OemUpdateCategory::Os,
            title: format!("OS Image ({label})"),
            installed_version: Some(booted_ver.clone()),
            available_version: avail_ver.or(Some(booted_ver)),
            release_date: None,
            download_url: None,
            action_hint: Some("Run: ujust update (or rpm-ostree upgrade)".into()),
            status,
            critical: false,
        });
    }

    // 2. Installed OEM Linux frameworks (hhd, asusctl, supergfxctl)
    let checks: &[(&str, &str, &str, bool)] = &[
        (
            "hhd",
            "Handheld Daemon (hhd)",
            "https://api.github.com/repos/hhd-dev/hhd/releases/latest",
            true,
        ),
        (
            "asusctl",
            "asusctl",
            "https://gitlab.com/api/v4/projects/asus-linux%2Fasusctl/releases?per_page=1",
            false,
        ),
        (
            "supergfxctl",
            "supergfxctl",
            "https://gitlab.com/api/v4/projects/asus-linux%2Fsupergfxctl/releases?per_page=1",
            false,
        ),
    ];

    for (bin, label, url, is_github) in checks {
        let Some(ver_out) = run_cmd_timeout(bin, &["--version"], Duration::from_secs(4)) else {
            continue;
        };
        let combined = format!("{}\n{}", ver_out.stdout, ver_out.stderr);
        let Some(inst) = first_version_token(&combined) else {
            continue;
        };
        checked += 1;

        let client = match ensure_client(client_slot) {
            Ok(c) => c,
            Err(e) => {
                notes.push(format!("{bin}: {e}"));
                continue;
            }
        };
        let prev_meta = ctx.http_cache.get(*url).cloned();
        let release = match fetch_text_cached(client, url, prev_meta.as_ref()) {
            Ok(FetchOutcome::NotModified) => {
                let item_id = make_item_id("linux_oem", bin);
                if let Some(prev) = ctx.prev_items.iter().find(|i| i.id == item_id) {
                    items.push(prev.clone());
                }
                continue;
            }
            Ok(FetchOutcome::Body(body, meta)) => {
                ctx.http_cache.insert((*url).to_string(), meta);
                if *is_github {
                    parse_github_latest_release(&body)
                } else {
                    parse_gitlab_latest_release(&body)
                }
            }
            Err(e) => {
                notes.push(format!("{bin}: {e}"));
                continue;
            }
        };

        if let Some((tag, html_url, date)) = release {
            let clean_tag = tag.trim_start_matches(['v', 'V']).to_string();
            let status = if compare_versions(&clean_tag, &inst) == Ordering::Greater {
                OemItemStatus::UpdateAvailable
            } else {
                OemItemStatus::UpToDate
            };
            let hint = if ctx.platform.is_immutable_linux {
                "Managed by Bazzite image — run: ujust update".into()
            } else {
                format!("Update {bin} via distro package manager.")
            };
            items.push(OemUpdateItem {
                id: make_item_id("linux_oem", bin),
                provider: "linux_oem".into(),
                category: OemUpdateCategory::Framework,
                title: (*label).to_string(),
                installed_version: Some(inst),
                available_version: Some(clean_tag),
                release_date: date,
                download_url: if html_url.is_empty() {
                    None
                } else {
                    Some(html_url)
                },
                action_hint: Some(hint),
                status,
                critical: false,
            });
        }
    }

    if checked == 0 && items.is_empty() && notes.is_empty() {
        return None;
    }

    let upd = count_updates(&items);
    Some((
        items,
        ProviderRunSummary {
            id: "linux_oem".into(),
            label: "Linux OEM Frameworks".into(),
            status: "ok".into(),
            update_count: upd,
            checked_count: checked,
            note: if notes.is_empty() {
                None
            } else {
                Some(notes.join(" | "))
            },
        },
    ))
}

fn run_macos_updates(ctx: &ProviderContext<'_>) -> Option<(Vec<OemUpdateItem>, ProviderRunSummary)> {
    if !ctx.platform.os.eq_ignore_ascii_case("macos") {
        return None;
    }

    let mut items = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut notes = Vec::new();

    // 1. Ultra-light zero-network read of macOS SoftwareUpdate.plist
    if let Some(pl) = run_cmd_timeout(
        "plutil",
        &[
            "-convert",
            "json",
            "-o",
            "-",
            "/Library/Preferences/com.apple.SoftwareUpdate.plist",
        ],
        Duration::from_secs(4),
    ) && pl.status_code == Some(0)
    {
        let (plist_items, last_date) = parse_macos_swupdate_plist_json(&pl.stdout);
        for it in plist_items {
            if seen_ids.insert(it.id.clone()) {
                items.push(it);
            }
        }
        if let Some(d) = last_date {
            notes.push(format!("Apple cache: {d}"));
        }
    }

    // 2. Optional active softwareupdate --list on explicit manual check or opt-in
    if (ctx.force || ctx.config.allow_macos_network_scan)
        && let Some(su) = run_cmd_timeout("softwareupdate", &["--list"], Duration::from_secs(30))
        && su.status_code == Some(0)
    {
        for it in parse_macos_swupdate_list_output(&su.stdout) {
            if seen_ids.insert(it.id.clone()) {
                items.push(it);
            }
        }
    }

    // Record macOS itself as UpToDate if no OS updates were found
    if items.is_empty() {
        items.push(OemUpdateItem {
            id: make_item_id("macos_updates", "macos-os"),
            provider: "macos_updates".into(),
            category: OemUpdateCategory::Os,
            title: "macOS System Software".into(),
            installed_version: Some(ctx.platform.bios_version.clone()),
            available_version: Some(ctx.platform.bios_version.clone()),
            release_date: None,
            download_url: None,
            action_hint: Some("System Settings -> Software Update".into()),
            status: OemItemStatus::UpToDate,
            critical: false,
        });
    }

    // 3. Optional read-only Homebrew outdated index check (never runs `brew update`)
    if ctx.config.check_homebrew {
        let brew_bin = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew", "brew"]
            .into_iter()
            .find(|p| *p == "brew" || std::path::Path::new(p).exists());
        if let Some(bin) = brew_bin
            && let Some(br) = run_cmd_timeout_env(
                bin,
                &["outdated", "--json=v2"],
                &[
                    ("HOMEBREW_NO_AUTO_UPDATE", "1"),
                    ("HOMEBREW_NO_ENV_HINTS", "1"),
                ],
                Duration::from_secs(12),
            )
            && br.status_code == Some(0)
            && let Some((fc, cc, samples)) = parse_brew_outdated_json(&br.stdout)
        {
            let total = fc + cc;
            let status = if total > 0 {
                OemItemStatus::UpdateAvailable
            } else {
                OemItemStatus::UpToDate
            };
            let title = if total > 0 {
                let sample_txt = if samples.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", samples.join(", "))
                };
                format!("Homebrew Packages: {total} outdated{sample_txt}")
            } else {
                "Homebrew Packages".into()
            };
            items.push(OemUpdateItem {
                id: make_item_id("macos_updates", "homebrew"),
                provider: "macos_updates".into(),
                category: OemUpdateCategory::Framework,
                title,
                installed_version: Some(format!("{fc} formulae, {cc} casks")),
                available_version: if total > 0 {
                    Some(format!("{total} updates"))
                } else {
                    Some("up to date".into())
                },
                release_date: None,
                download_url: None,
                action_hint: Some("Run: brew upgrade".into()),
                status,
                critical: false,
            });
        }
    }

    let upd = count_updates(&items);
    let cnt = items.len();
    Some((
        items,
        ProviderRunSummary {
            id: "macos_updates".into(),
            label: "macOS & Homebrew".into(),
            status: "ok".into(),
            update_count: upd,
            checked_count: cnt,
            note: if notes.is_empty() {
                None
            } else {
                Some(notes.join(" | "))
            },
        },
    ))
}

fn sort_items(items: &mut [OemUpdateItem]) {
    items.sort_by(|a, b| {
        let sr = |s: OemItemStatus| match s {
            OemItemStatus::UpdateAvailable => 0u8,
            OemItemStatus::Advisory => 1u8,
            OemItemStatus::UpToDate => 2u8,
        };
        sr(a.status)
            .cmp(&sr(b.status))
            .then_with(|| b.critical.cmp(&a.critical))
            .then_with(|| a.category.label().cmp(b.category.label()))
            .then_with(|| a.title.cmp(&b.title))
    });
}

/// Runs only the provider(s) belonging to a single `AdvisorKind` and drops the HTTP client
/// immediately upon return.
pub fn run_provider_for_kind(
    kind: AdvisorKind,
    ctx: &mut ProviderContext<'_>,
) -> (Vec<OemUpdateItem>, Vec<ProviderRunSummary>, Vec<SupportLink>) {
    let mut all_items = Vec::new();
    let mut summaries = Vec::new();
    let mut links = Vec::new();
    let mut client_slot: Option<Client> = None;

    match kind {
        AdvisorKind::Asus => {
            let asus_support = if ctx.platform.is_asus() {
                let (ms, _) = parse_asus_bios_and_model(&ctx.platform.bios_version, &ctx.platform.model);
                asus_bios_endpoint(&ms, &ctx.platform.model)
                    .map(|(_, s)| s)
                    .unwrap_or_else(|| "https://rog.asus.com/support/".into())
            } else {
                "https://rog.asus.com/support/".into()
            };

            if let Some((items, sum)) = run_asus_windows(ctx, &asus_support) {
                all_items.extend(items);
                summaries.push(sum);
            }
            if let Some((items, sum, link)) = run_asus_bios(ctx, &mut client_slot) {
                all_items.extend(items);
                summaries.push(sum);
                if let Some(l) = link {
                    links.push(l);
                }
            }
        }
        AdvisorKind::Nvidia => {
            if ctx.platform.has_nvidia_gpu() {
                links.push(SupportLink {
                    label: "NVIDIA Drivers".into(),
                    url: "https://www.nvidia.com/en-us/drivers/".into(),
                });
            }
            if let Some((items, sum)) = run_nvidia_driver(ctx, &mut client_slot) {
                all_items.extend(items);
                summaries.push(sum);
            }
        }
        AdvisorKind::Lvfs => {
            if let Some(dell_url) = dell_support_url(&ctx.platform.model) {
                links.push(SupportLink {
                    label: format!("Dell Support ({})", ctx.platform.model),
                    url: dell_url,
                });
            }
            if let Some((items, sum)) = run_lvfs_fwupd(ctx) {
                all_items.extend(items);
                summaries.push(sum);
            }
        }
        AdvisorKind::Bazzite => {
            if let Some((items, sum)) = run_linux_oem_frameworks(ctx, &mut client_slot) {
                all_items.extend(items);
                summaries.push(sum);
            }
        }
        AdvisorKind::Macos => {
            if let Some((items, sum)) = run_macos_updates(ctx) {
                all_items.extend(items);
                summaries.push(sum);
            }
        }
    }

    sort_items(&mut all_items);
    (all_items, summaries, links)
}

/// Runs all matching OEM/driver/framework providers for the local host and drops the HTTP client
/// immediately upon return.
pub fn run_all_providers(
    ctx: &mut ProviderContext<'_>,
) -> (Vec<OemUpdateItem>, Vec<ProviderRunSummary>, Vec<SupportLink>) {
    let mut all_items = Vec::new();
    let mut summaries = Vec::new();
    let mut links = Vec::new();
    for kind in AdvisorKind::all() {
        let (items, sums, lks) = run_provider_for_kind(*kind, ctx);
        all_items.extend(items);
        summaries.extend(sums);
        links.extend(lks);
    }
    sort_items(&mut all_items);
    (all_items, summaries, links)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn run_cmd_timeout_env_passes_env_vars() {
        let res = run_cmd_timeout_env(
            "sh",
            &["-c", "printf %s \"$HRPC_TEST_ENV\""],
            &[("HRPC_TEST_ENV", "no_auto_update")],
            Duration::from_secs(5),
        )
        .expect("sh command should succeed");
        assert_eq!(res.status_code, Some(0));
        assert_eq!(res.stdout, "no_auto_update");
    }
}
