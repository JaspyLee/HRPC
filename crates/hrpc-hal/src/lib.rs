//! Cross-platform OS Hardware Abstraction helpers for Windows, Linux, and macOS.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioDirection {
    Sink,
    Source,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub backend: String,
    pub direction: AudioDirection,
    pub is_default: bool,
}

pub fn os_name() -> &'static str {
    std::env::consts::OS
}

pub fn arch_name() -> &'static str {
    std::env::consts::ARCH
}

pub fn hostname() -> String {
    if let Some(h) = std::env::var_os("COMPUTERNAME").or_else(|| std::env::var_os("HOSTNAME")) {
        let s = h.to_string_lossy().trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    #[cfg(unix)]
    {
        if let Ok(s) = std::fs::read_to_string("/etc/hostname") {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "hrpc-node".to_string()
}

pub fn config_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("HRPC_CONFIG_DIR") {
        return PathBuf::from(custom);
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("HRPC"))
            .unwrap_or_else(|| PathBuf::from(".").join("hrpc-config"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|p| PathBuf::from(p).join("Library/Application Support/HRPC"))
            .unwrap_or_else(|| PathBuf::from(".").join("hrpc-config"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(|p| PathBuf::from(p).join("hrpc"))
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config/hrpc")))
            .unwrap_or_else(|| PathBuf::from("/etc/hrpc"))
    }
}

pub fn data_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("HRPC_DATA_DIR") {
        return PathBuf::from(custom);
    }
    #[cfg(target_os = "windows")]
    {
        config_dir()
    }
    #[cfg(target_os = "macos")]
    {
        config_dir()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(|p| PathBuf::from(p).join("hrpc"))
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share/hrpc")))
            .unwrap_or_else(|| PathBuf::from("/var/lib/hrpc"))
    }
}

pub fn slots_dir() -> PathBuf {
    data_dir().join("slots")
}

pub fn assets_dir() -> PathBuf {
    data_dir().join("assets")
}

pub fn cache_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("HRPC_CACHE_DIR") {
        return PathBuf::from(custom);
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("HRPC").join("cache"))
            .unwrap_or_else(|| data_dir().join("cache"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|p| PathBuf::from(p).join("Library/Caches/hrpc"))
            .unwrap_or_else(|| data_dir().join("cache"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CACHE_HOME")
            .map(|p| PathBuf::from(p).join("hrpc"))
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache/hrpc")))
            .unwrap_or_else(|| PathBuf::from("/var/cache/hrpc"))
    }
}

pub fn runtime_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("HRPC_RUNTIME_DIR") {
        return PathBuf::from(custom);
    }
    #[cfg(target_os = "windows")]
    {
        cache_dir()
    }
    #[cfg(target_os = "macos")]
    {
        cache_dir()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
            let p = PathBuf::from(xdg);
            if !p.as_os_str().is_empty() {
                return p;
            }
        }
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        let euid = unsafe { geteuid() };
        let run_user = PathBuf::from(format!("/run/user/{euid}"));
        if run_user.is_dir() {
            return run_user;
        }
        cache_dir()
    }
}

pub fn ipc_socket_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        PathBuf::from(r"\\.\pipe\hrpc")
    }
    #[cfg(unix)]
    {
        runtime_dir().join("hrpc.sock")
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn percent_encode_trash_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn format_deletion_date(now: std::time::SystemTime) -> String {
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else if ty.is_symlink() {
            let target = std::fs::read_link(entry.path())?;
            std::os::unix::fs::symlink(target, to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// FreeDesktop.org Trash v1.0 deletion helper operating on an explicit trash root.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn trash_delete_in(path: &Path, trash_root: &Path) -> Result<PathBuf, String> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    if !path.exists() && path.symlink_metadata().is_err() {
        return Err(format!("trash source does not exist: {}", path.display()));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("current_dir: {e}"))?
            .join(path)
    };
    let file_name = abs
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("cannot determine filename for {}", abs.display()))?;

    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    for d in [&trash_root.to_path_buf(), &files_dir, &info_dir] {
        std::fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
        let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
    }

    let mut attempt: u32 = 0;
    let (chosen_name, info_path, mut info_file) = loop {
        let candidate = if attempt == 0 {
            file_name.clone()
        } else {
            format!("{file_name}.{attempt}")
        };
        let ip = info_dir.join(format!("{candidate}.trashinfo"));
        let dp = files_dir.join(&candidate);
        if dp.exists() {
            attempt += 1;
            continue;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&ip)
        {
            Ok(f) => break (candidate, ip, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                attempt += 1;
                if attempt > 10_000 {
                    return Err("failed to reserve unique .trashinfo name".into());
                }
            }
            Err(e) => return Err(format!("create trashinfo {}: {e}", ip.display())),
        }
    };

    let info_body = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_trash_path(&abs),
        format_deletion_date(std::time::SystemTime::now()),
    );
    if let Err(e) = info_file.write_all(info_body.as_bytes()) {
        let _ = std::fs::remove_file(&info_path);
        return Err(format!("write trashinfo: {e}"));
    }
    drop(info_file);

    let dest = files_dir.join(&chosen_name);
    let move_res = match std::fs::rename(&abs, &dest) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(18) /* EXDEV */ => {
            let meta = std::fs::symlink_metadata(&abs)
                .map_err(|me| format!("stat {}: {me}", abs.display()))?;
            if meta.is_dir() {
                copy_dir_recursive(&abs, &dest)
                    .and_then(|()| std::fs::remove_dir_all(&abs))
                    .map_err(|ce| format!("cross-device dir move: {ce}"))
            } else if meta.is_symlink() {
                let target = std::fs::read_link(&abs)
                    .map_err(|le| format!("readlink: {le}"))?;
                std::os::unix::fs::symlink(target, &dest)
                    .and_then(|()| std::fs::remove_file(&abs))
                    .map_err(|ce| format!("cross-device symlink move: {ce}"))
            } else {
                std::fs::copy(&abs, &dest)
                    .and_then(|_| std::fs::remove_file(&abs))
                    .map_err(|ce| format!("cross-device file move: {ce}"))
            }
        }
        Err(e) => Err(format!("rename {} -> {}: {e}", abs.display(), dest.display())),
    };

    if let Err(err) = move_res {
        let _ = std::fs::remove_file(&info_path);
        return Err(err);
    }
    Ok(dest)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_trash_root() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(|p| PathBuf::from(p).join("Trash"))
        .or_else(|| {
            std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share/Trash"))
        })
        .unwrap_or_else(|| data_dir().join("Trash"))
}

pub fn trash_delete(path: &Path) -> Result<PathBuf, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        trash_delete_in(path, &default_trash_root())
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let _ = path;
        Err("trash_delete not implemented on this OS".into())
    }
}

/// Parses `wpctl status` output into PipeWire Sink/Source devices.
pub fn parse_wpctl_status(raw: &str) -> Vec<AudioDevice> {
    let mut devices = Vec::new();
    let mut in_audio = false;
    let mut current_dir: Option<AudioDirection> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if !line.starts_with(' ') && !line.starts_with('\t') && !line.starts_with('├') && !line.starts_with('└') && !line.starts_with('│') {
            in_audio = trimmed == "Audio";
            current_dir = None;
            continue;
        }
        if !in_audio {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches(|c: char| matches!(c, '│' | '├' | '└' | '─' | ' '))
            .trim();
        if cleaned == "Sinks:" {
            current_dir = Some(AudioDirection::Sink);
            continue;
        }
        if cleaned == "Sources:" {
            current_dir = Some(AudioDirection::Source);
            continue;
        }
        if cleaned.ends_with(':') {
            current_dir = None;
            continue;
        }
        let Some(direction) = current_dir else {
            continue;
        };
        if cleaned.is_empty() {
            continue;
        }
        let (is_default, rest) = if let Some(r) = cleaned.strip_prefix('*') {
            (true, r.trim())
        } else {
            (false, cleaned)
        };
        let Some((id_raw, name_raw)) = rest.split_once('.') else {
            continue;
        };
        let id = id_raw.trim();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let name = name_raw
            .split('[')
            .next()
            .unwrap_or(name_raw)
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }
        devices.push(AudioDevice {
            id: id.to_string(),
            name,
            backend: "pipewire".to_string(),
            direction,
            is_default,
        });
    }
    devices
}

/// Parses `/proc/asound/pcm` output into ALSA fallback Sink/Source devices.
pub fn parse_alsa_pcm(raw: &str) -> Vec<AudioDevice> {
    let mut devices = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split(':').map(|p| p.trim()).collect();
        if parts.len() < 3 {
            continue;
        }
        let id = parts[0].to_string();
        let name = if !parts[2].is_empty() {
            parts[2].to_string()
        } else {
            parts[1].to_string()
        };
        let tail = parts[3..].join(":");
        if tail.contains("playback") {
            devices.push(AudioDevice {
                id: format!("{id}-out"),
                name: name.clone(),
                backend: "alsa".to_string(),
                direction: AudioDirection::Sink,
                is_default: false,
            });
        }
        if tail.contains("capture") {
            devices.push(AudioDevice {
                id: format!("{id}-in"),
                name,
                backend: "alsa".to_string(),
                direction: AudioDirection::Source,
                is_default: false,
            });
        }
    }
    devices
}

pub fn list_audio_devices() -> Vec<AudioDevice> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(output) = Command::new("wpctl").arg("status").output()
            && output.status.success()
            && let Ok(raw) = String::from_utf8(output.stdout)
        {
            let parsed = parse_wpctl_status(&raw);
            if !parsed.is_empty() {
                return parsed;
            }
        }
        if let Ok(raw) = std::fs::read_to_string("/proc/asound/pcm") {
            return parse_alsa_pcm(&raw);
        }
        Vec::new()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

pub fn hide_console_command(cmd: &mut Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cmd;
    }
}

pub fn open_url_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("rundll32");
        cmd.args(["url.dll,FileProtocolHandler", url]);
        hide_console_command(&mut cmd);
        cmd.spawn().map_err(|e| format!("open browser: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("open browser: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("open browser: {e}"))?;
        Ok(())
    }
}

pub fn is_elevated() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION::default();
            let mut size = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elevation.TokenIsElevated != 0
        }
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        unsafe { geteuid() == 0 }
    }
}

pub fn process_rss_bytes() -> u64 {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let mut counters = PROCESS_MEMORY_COUNTERS::default();
            counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                counters.cb,
            )
            .is_ok()
            {
                counters.WorkingSetSize as u64
            } else {
                0
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:")
                    && let Some(kb_str) = rest.split_whitespace().next()
                    && let Ok(kb) = kb_str.parse::<u64>()
                {
                    return kb.saturating_mul(1024);
                }
            }
        }
        let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
            return 0;
        };
        let pages: u64 = statm
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        pages.saturating_mul(4096)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hal_basic_metadata() {
        assert!(!os_name().is_empty());
        assert!(!arch_name().is_empty());
        assert!(!hostname().is_empty());
        assert!(config_dir().to_string_lossy().len() > 1);
        assert!(cache_dir().to_string_lossy().len() > 1);
        assert!(runtime_dir().to_string_lossy().len() > 1);
        assert!(ipc_socket_path().to_string_lossy().contains("hrpc"));
        assert!(slots_dir().ends_with("slots"));
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[test]
    fn rss_is_nonzero() {
        assert!(process_rss_bytes() > 0);
    }

    #[test]
    fn parses_wpctl_status_output() {
        let sample = r#"PipeWire 'pipewire-0' [1.6.12]
Audio
 ├─ Devices:
 │      45. Ryzen HD Audio Controller [alsa]
 │
 ├─ Sinks:
 │      58. Ryzen HD Audio Controller Analog Stereo [vol: 0.41]
 │  *   80. Logi Z407 Analog Stereo             [vol: 1.00]
 │
 ├─ Sources:
 │  *   59. Ryzen HD Audio Controller Analog Stereo [vol: 1.00]
 │
 ├─ Filters:
Video
 ├─ Sinks:
 │      99. Ignore Video Sink
"#;
        let devs = parse_wpctl_status(sample);
        assert_eq!(devs.len(), 3);
        assert_eq!(devs[0].id, "58");
        assert_eq!(devs[0].direction, AudioDirection::Sink);
        assert!(!devs[0].is_default);
        assert_eq!(devs[1].id, "80");
        assert!(devs[1].is_default);
        assert_eq!(devs[1].name, "Logi Z407 Analog Stereo");
        assert_eq!(devs[2].id, "59");
        assert_eq!(devs[2].direction, AudioDirection::Source);
        assert!(devs[2].is_default);
    }

    #[test]
    fn parses_alsa_pcm_output() {
        let sample = "\
00-00: ALC294 Analog : ALC294 Analog : playback 1 : capture 1
01-03: HDMI 0 : HDMI 0 : playback 1
";
        let devs = parse_alsa_pcm(sample);
        assert_eq!(devs.len(), 3);
        assert_eq!(devs[0].backend, "alsa");
        assert_eq!(devs[0].direction, AudioDirection::Sink);
        assert_eq!(devs[1].direction, AudioDirection::Source);
        assert_eq!(devs[2].name, "HDMI 0");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn trash_delete_follows_freedesktop_spec() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("hrpc_hal_trash_test_{nanos}"));
        let trash_root = base.join("Trash");
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("save file.bin");
        std::fs::write(&file, b"hello").unwrap();

        let moved = trash_delete_in(&file, &trash_root).unwrap();
        assert!(!file.exists());
        assert!(moved.exists());
        let info_path = trash_root.join("info/save file.bin.trashinfo");
        let info = std::fs::read_to_string(&info_path).unwrap();
        assert!(info.starts_with("[Trash Info]\nPath="));
        assert!(info.contains("save%20file.bin"));
        assert!(info.contains("DeletionDate="));

        // Collision creates .1 suffix cleanly.
        std::fs::write(&file, b"second").unwrap();
        let moved2 = trash_delete_in(&file, &trash_root).unwrap();
        assert!(moved2.ends_with("files/save file.bin.1"));
        assert!(trash_root.join("info/save file.bin.1.trashinfo").exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
