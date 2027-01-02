//! Cross-platform OS Hardware Abstraction helpers for Windows, Linux, and macOS.

#[cfg(target_os = "linux")]
pub mod bazzite;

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
        unsafe extern "C" {
            fn gethostname(name: *mut std::ffi::c_char, len: usize) -> i32;
        }
        let mut buf = [0u8; 256];
        if unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(s) = std::str::from_utf8(&buf[..end]) {
                let clean = s.trim().strip_suffix(".local").unwrap_or(s.trim());
                if !clean.is_empty() {
                    return clean.to_string();
                }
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
            .map(|p| PathBuf::from(p).join("Library/Application Support/hrpc"))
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

#[cfg(all(unix, not(target_os = "macos")))]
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

#[cfg(all(unix, not(target_os = "macos")))]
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

#[cfg(unix)]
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

/// Non-destructive Trash move helper operating on an explicit trash directory (macOS).
#[cfg(target_os = "macos")]
pub fn trash_delete_in(path: &Path, trash_root: &Path) -> Result<PathBuf, String> {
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
    let stem = abs
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.clone());
    let ext = abs
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    std::fs::create_dir_all(trash_root)
        .map_err(|e| format!("mkdir {}: {e}", trash_root.display()))?;

    let mut attempt: u32 = 0;
    let dest = loop {
        let candidate = if attempt == 0 {
            file_name.clone()
        } else {
            format!("{stem} {attempt}{ext}")
        };
        let dp = trash_root.join(&candidate);
        if !dp.exists() && dp.symlink_metadata().is_err() {
            break dp;
        }
        attempt += 1;
        if attempt > 10_000 {
            return Err("failed to reserve unique trash destination name".into());
        }
    };

    match std::fs::rename(&abs, &dest) {
        Ok(()) => Ok(dest),
        Err(e) if e.raw_os_error() == Some(18) /* EXDEV */ => {
            let meta = std::fs::symlink_metadata(&abs)
                .map_err(|me| format!("stat {}: {me}", abs.display()))?;
            if meta.is_dir() {
                copy_dir_recursive(&abs, &dest)
                    .and_then(|()| std::fs::remove_dir_all(&abs))
                    .map_err(|ce| format!("cross-device dir move: {ce}"))?;
            } else if meta.is_symlink() {
                let target = std::fs::read_link(&abs)
                    .map_err(|le| format!("readlink: {le}"))?;
                std::os::unix::fs::symlink(target, &dest)
                    .and_then(|()| std::fs::remove_file(&abs))
                    .map_err(|ce| format!("cross-device symlink move: {ce}"))?;
            } else {
                std::fs::copy(&abs, &dest)
                    .and_then(|_| std::fs::remove_file(&abs))
                    .map_err(|ce| format!("cross-device file move: {ce}"))?;
            }
            Ok(dest)
        }
        Err(e) => Err(format!("rename {} -> {}: {e}", abs.display(), dest.display())),
    }
}

/// Calls Foundation `[[NSFileManager defaultManager] trashItemAtURL:resultingItemURL:error:]`
/// so Finder "Put Back" metadata is preserved with zero Finder Automation TCC prompts.
#[cfg(target_os = "macos")]
fn macos_nsfilemanager_trash(path: &Path) -> Result<PathBuf, String> {
    use std::ffi::{c_char, c_void, CStr, CString};

    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("current_dir: {e}"))?
            .join(path)
    };
    let c_path = CString::new(abs.to_string_lossy().as_bytes())
        .map_err(|_| "path contains interior NUL byte".to_string())?;

    unsafe {
        let pool = objc_autoreleasePoolPush();
        let res = (|| -> Result<PathBuf, String> {
            let msg_ptr_cstr: extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_ptr_ptr: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_ptr0: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_cstr0: extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_trash: extern "C" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut *mut c_void,
                *mut *mut c_void,
            ) -> i8 = std::mem::transmute(objc_msgSend as *const ());

            let ns_string_cls = objc_getClass(c"NSString".as_ptr());
            let ns_url_cls = objc_getClass(c"NSURL".as_ptr());
            let ns_fm_cls = objc_getClass(c"NSFileManager".as_ptr());
            if ns_string_cls.is_null() || ns_url_cls.is_null() || ns_fm_cls.is_null() {
                return Err("Foundation Objective-C classes unavailable".into());
            }

            let ns_str = msg_ptr_cstr(
                ns_string_cls,
                sel_registerName(c"stringWithUTF8String:".as_ptr()),
                c_path.as_ptr(),
            );
            if ns_str.is_null() {
                return Err("failed to create NSString for path".into());
            }
            let url = msg_ptr_ptr(
                ns_url_cls,
                sel_registerName(c"fileURLWithPath:".as_ptr()),
                ns_str,
            );
            if url.is_null() {
                return Err("failed to create NSURL for path".into());
            }
            let fm = msg_ptr0(ns_fm_cls, sel_registerName(c"defaultManager".as_ptr()));
            if fm.is_null() {
                return Err("failed to acquire NSFileManager".into());
            }

            let mut resulting_url: *mut c_void = std::ptr::null_mut();
            let mut err_obj: *mut c_void = std::ptr::null_mut();
            let ok = msg_trash(
                fm,
                sel_registerName(c"trashItemAtURL:resultingItemURL:error:".as_ptr()),
                url,
                &mut resulting_url,
                &mut err_obj,
            );
            if ok == 0 {
                let err_msg = if !err_obj.is_null() {
                    let desc =
                        msg_ptr0(err_obj, sel_registerName(c"localizedDescription".as_ptr()));
                    if !desc.is_null() {
                        let utf8 = msg_cstr0(desc, sel_registerName(c"UTF8String".as_ptr()));
                        if !utf8.is_null() {
                            CStr::from_ptr(utf8).to_string_lossy().into_owned()
                        } else {
                            "trashItemAtURL failed".into()
                        }
                    } else {
                        "trashItemAtURL failed".into()
                    }
                } else {
                    "trashItemAtURL failed".into()
                };
                return Err(err_msg);
            }

            if !resulting_url.is_null() {
                let path_obj = msg_ptr0(resulting_url, sel_registerName(c"path".as_ptr()));
                if !path_obj.is_null() {
                    let utf8 = msg_cstr0(path_obj, sel_registerName(c"UTF8String".as_ptr()));
                    if !utf8.is_null() {
                        return Ok(PathBuf::from(CStr::from_ptr(utf8).to_string_lossy().into_owned()));
                    }
                }
            }
            Ok(std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".Trash"))
                .unwrap_or_else(|| PathBuf::from(".Trash")))
        })();
        objc_autoreleasePoolPop(pool);
        res
    }
}

#[cfg(windows)]
fn windows_recycle_bin(path: &Path) -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FO_DELETE, SHFILEOPSTRUCTW,
    };

    if !path.exists() && path.symlink_metadata().is_err() {
        return Err(format!("trash source does not exist: {}", path.display()));
    }
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut wide: Vec<u16> = std::ffi::OsStr::new(stripped).encode_wide().collect();
    wide.push(0);
    wide.push(0);

    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc == 0 && !op.fAnyOperationsAborted.as_bool() {
        Ok(path.to_path_buf())
    } else {
        Err(format!("SHFileOperationW failed (code {rc})"))
    }
}

pub fn trash_delete(path: &Path) -> Result<PathBuf, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        trash_delete_in(path, &default_trash_root())
    }
    #[cfg(target_os = "macos")]
    {
        if !path.exists() && path.symlink_metadata().is_err() {
            return Err(format!("trash source does not exist: {}", path.display()));
        }
        match macos_nsfilemanager_trash(path) {
            Ok(dest) => Ok(dest),
            Err(_) => {
                let trash_root = std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join(".Trash"))
                    .unwrap_or_else(|| data_dir().join("Trash"));
                trash_delete_in(path, &trash_root)
            }
        }
    }
    #[cfg(windows)]
    {
        windows_recycle_bin(path)
    }
    #[cfg(all(not(unix), not(windows)))]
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

#[cfg(target_os = "macos")]
fn list_coreaudio_devices() -> Vec<AudioDevice> {
    use std::ffi::{c_char, c_void};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioObjectPropertyAddress {
        selector: u32,
        scope: u32,
        element: u32,
    }

    const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
    const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    let sel_devices = u32::from_be_bytes(*b"dev#");
    let sel_def_out = u32::from_be_bytes(*b"dOut");
    let sel_def_in = u32::from_be_bytes(*b"dIn ");
    let sel_name = u32::from_be_bytes(*b"lnam");
    let sel_uid = u32::from_be_bytes(*b"uid ");
    let sel_streams = u32::from_be_bytes(*b"stm#");
    let scope_global = u32::from_be_bytes(*b"glob");
    let scope_output = u32::from_be_bytes(*b"outp");
    let scope_input = u32::from_be_bytes(*b"inpt");

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyDataSize(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            out_data_size: *mut u32,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    let get_default_id = |selector: u32| -> u32 {
        let addr = AudioObjectPropertyAddress {
            selector,
            scope: scope_global,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut dev_id = 0u32;
        let mut sz = std::mem::size_of::<u32>() as u32;
        let rc = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                std::ptr::null(),
                &mut sz,
                (&mut dev_id as *mut u32).cast(),
            )
        };
        if rc == 0 { dev_id } else { 0 }
    };

    let get_cf_string = |dev_id: u32, selector: u32| -> Option<String> {
        let addr = AudioObjectPropertyAddress {
            selector,
            scope: scope_global,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut cf_ref: *const c_void = std::ptr::null();
        let mut sz = std::mem::size_of::<*const c_void>() as u32;
        let rc = unsafe {
            AudioObjectGetPropertyData(
                dev_id,
                &addr,
                0,
                std::ptr::null(),
                &mut sz,
                (&mut cf_ref as *mut *const c_void).cast(),
            )
        };
        if rc != 0 || cf_ref.is_null() {
            return None;
        }
        let mut buf = [0u8; 512];
        let ok = unsafe {
            CFStringGetCString(
                cf_ref,
                buf.as_mut_ptr().cast(),
                buf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        unsafe { CFRelease(cf_ref) };
        if ok == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let s = std::str::from_utf8(&buf[..end]).ok()?.trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    };

    let has_streams = |dev_id: u32, scope: u32| -> bool {
        let addr = AudioObjectPropertyAddress {
            selector: sel_streams,
            scope,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut sz = 0u32;
        let rc = unsafe {
            AudioObjectGetPropertyDataSize(dev_id, &addr, 0, std::ptr::null(), &mut sz)
        };
        rc == 0 && sz > 0
    };

    let devs_addr = AudioObjectPropertyAddress {
        selector: sel_devices,
        scope: scope_global,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut size = 0u32;
    let rc = unsafe {
        AudioObjectGetPropertyDataSize(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &devs_addr,
            0,
            std::ptr::null(),
            &mut size,
        )
    };
    if rc != 0 || size == 0 {
        return Vec::new();
    }
    let count = size as usize / std::mem::size_of::<u32>();
    let mut ids = vec![0u32; count];
    let rc = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &devs_addr,
            0,
            std::ptr::null(),
            &mut size,
            ids.as_mut_ptr().cast(),
        )
    };
    if rc != 0 {
        return Vec::new();
    }

    let def_out = get_default_id(sel_def_out);
    let def_in = get_default_id(sel_def_in);
    let mut devices = Vec::new();

    for dev_id in ids {
        if dev_id == 0 {
            continue;
        }
        let name = get_cf_string(dev_id, sel_name).unwrap_or_else(|| format!("Device {dev_id}"));
        let uid = get_cf_string(dev_id, sel_uid).unwrap_or_else(|| dev_id.to_string());
        if has_streams(dev_id, scope_output) {
            devices.push(AudioDevice {
                id: format!("{uid}:out"),
                name: name.clone(),
                backend: "coreaudio".to_string(),
                direction: AudioDirection::Sink,
                is_default: dev_id == def_out,
            });
        }
        if has_streams(dev_id, scope_input) {
            devices.push(AudioDevice {
                id: format!("{uid}:in"),
                name,
                backend: "coreaudio".to_string(),
                direction: AudioDirection::Source,
                is_default: dev_id == def_in,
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
    #[cfg(target_os = "macos")]
    {
        list_coreaudio_devices()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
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
    #[cfg(target_os = "macos")]
    {
        #[repr(C)]
        #[derive(Default)]
        struct TimeValue {
            seconds: i32,
            microseconds: i32,
        }

        #[repr(C)]
        #[derive(Default)]
        struct MachTaskBasicInfo {
            virtual_size: u64,
            resident_size: u64,
            resident_size_max: u64,
            user_time: TimeValue,
            system_time: TimeValue,
            policy: i32,
            suspend_count: i32,
        }

        const MACH_TASK_BASIC_INFO: u32 = 20;
        unsafe extern "C" {
            fn mach_task_self() -> u32;
            fn task_info(
                target_task: u32,
                flavor: u32,
                task_info_out: *mut MachTaskBasicInfo,
                task_info_out_cnt: *mut u32,
            ) -> i32;
        }

        let mut info = MachTaskBasicInfo::default();
        let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<u32>()) as u32;
        let rc = unsafe { task_info(mach_task_self(), MACH_TASK_BASIC_INFO, &mut info, &mut count) };
        if rc == 0 {
            info.resident_size
        } else {
            0
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpaceInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

impl DiskSpaceInfo {
    pub fn available_gb(&self) -> f64 {
        self.available_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }
}

/// Parses POSIX `df -kP` output by locating the `<n>%` capacity column and reading
/// `1024-blocks` (`total`) and `Available` relative to it.
pub fn parse_df_kp_output(raw: &str) -> Result<DiskSpaceInfo, String> {
    let line = raw
        .lines()
        .skip(1)
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| "df output missing data row".to_string())?;
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let pct_idx = tokens
        .iter()
        .position(|t| t.ends_with('%') && t.len() >= 2 && t[..t.len() - 1].chars().all(|c| c.is_ascii_digit()))
        .ok_or_else(|| format!("df output missing capacity percentage column: {line}"))?;
    if pct_idx < 3 {
        return Err(format!("unexpected df column layout: {line}"));
    }
    let total_1k = tokens[pct_idx - 3]
        .parse::<u64>()
        .map_err(|e| format!("invalid df total blocks '{}': {e}", tokens[pct_idx - 3]))?;
    let avail_1k = tokens[pct_idx - 1]
        .parse::<u64>()
        .map_err(|e| format!("invalid df available blocks '{}': {e}", tokens[pct_idx - 1]))?;
    Ok(DiskSpaceInfo {
        total_bytes: total_1k.saturating_mul(1024),
        available_bytes: avail_1k.saturating_mul(1024),
    })
}

fn nearest_existing_ancestor(path: &Path) -> PathBuf {
    let mut cur = path;
    while !cur.exists() {
        match cur.parent() {
            Some(p) if !p.as_os_str().is_empty() => cur = p,
            _ => break,
        }
    }
    if cur.exists() {
        cur.to_path_buf()
    } else {
        PathBuf::from(".")
    }
}

pub fn disk_space(path: &Path) -> Result<DiskSpaceInfo, String> {
    let probe = nearest_existing_ancestor(path);
    #[cfg(unix)]
    {
        let out = Command::new("df")
            .arg("-kP")
            .arg(&probe)
            .output()
            .map_err(|e| format!("df -kP {}: {e}", probe.display()))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("df -kP {} failed: {}", probe.display(), err.trim()));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_df_kp_output(&stdout)
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_avail = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(wide.as_ptr()),
                Some(&mut free_avail),
                Some(&mut total),
                Some(&mut total_free),
            )
            .map_err(|e| format!("GetDiskFreeSpaceExW {}: {e}", probe.display()))?;
        }
        Ok(DiskSpaceInfo {
            total_bytes: total,
            available_bytes: free_avail,
        })
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = probe;
        Err("disk_space not implemented on this OS".into())
    }
}

pub fn ensure_min_free_disk(path: &Path, min_free_gb: u64) -> Result<DiskSpaceInfo, String> {
    let info = disk_space(path)?;
    let required = min_free_gb.saturating_mul(1024 * 1024 * 1024);
    if info.available_bytes < required {
        return Err(format!(
            "insufficient free disk space at {} ({:.2} GiB available < {} GiB required)",
            path.display(),
            info.available_gb(),
            min_free_gb
        ));
    }
    Ok(info)
}

#[derive(Debug, Clone)]
pub struct ExternalStorageLayout {
    pub root: PathBuf,
    pub min_free_disk_gb: u64,
    pub scratch_ttl_secs: u64,
}

impl ExternalStorageLayout {
    pub fn new(root: impl Into<PathBuf>, min_free_disk_gb: u64, scratch_ttl_secs: u64) -> Self {
        Self {
            root: root.into(),
            min_free_disk_gb,
            scratch_ttl_secs,
        }
    }

    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    pub fn scratch_dir(&self) -> PathBuf {
        self.root.join("scratch")
    }

    pub fn vaults_dir(&self) -> PathBuf {
        self.root.join("vaults")
    }

    pub fn spool_dir(&self) -> PathBuf {
        self.root.join("spool")
    }

    pub fn is_available(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            let mut comps = self.root.components();
            if comps.next() == Some(std::path::Component::RootDir)
                && comps.next() == Some(std::path::Component::Normal("Volumes".as_ref()))
                && let Some(std::path::Component::Normal(vol_name)) = comps.next()
            {
                let vol_mount = Path::new("/Volumes").join(vol_name);
                let Ok(volumes_meta) = std::fs::metadata("/Volumes") else {
                    return false;
                };
                let Ok(mount_meta) = std::fs::metadata(&vol_mount) else {
                    return false;
                };
                // On macOS, a real mounted external volume has a different device ID than /Volumes.
                return mount_meta.dev() != volumes_meta.dev();
            }
        }
        self.root.exists() || nearest_existing_ancestor(&self.root).exists()
    }

    pub fn ensure_dirs(&self) -> Result<(), String> {
        if !self.is_available() {
            return Err(format!(
                "storage root '{}' is not mounted or unavailable",
                self.root.display()
            ));
        }
        ensure_min_free_disk(&self.root, self.min_free_disk_gb)?;
        for dir in [
            self.root.clone(),
            self.models_dir(),
            self.scratch_dir(),
            self.vaults_dir(),
            self.spool_dir(),
        ] {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("create storage dir {}: {e}", dir.display()))?;
        }
        Ok(())
    }

    pub fn reap_scratch_ttl(&self, now: std::time::SystemTime) -> Result<u64, String> {
        let scratch = self.scratch_dir();
        if !scratch.is_dir() {
            return Ok(0);
        }
        let ttl = std::time::Duration::from_secs(self.scratch_ttl_secs);
        let mut removed = 0u64;
        let entries = std::fs::read_dir(&scratch)
            .map_err(|e| format!("read scratch dir {}: {e}", scratch.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(age) = now.duration_since(modified) else {
                continue;
            };
            if age > ttl {
                let res = if meta.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                if res.is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let Ok(pid_i32) = i32::try_from(pid) else {
            return false;
        };
        let rc = unsafe { kill(pid_i32, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1)
    }
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        const STILL_ACTIVE: u32 = 259;
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut exit_code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut exit_code).is_ok();
            let _ = CloseHandle(handle);
            ok && exit_code == STILL_ACTIVE
        }
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = pid;
        false
    }
}

/// Returns true when the host is currently running on battery power (discharging).
/// Desktop systems without a battery return `false`.
pub fn is_on_battery() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        let mut sps = SYSTEM_POWER_STATUS::default();
        if unsafe { GetSystemPowerStatus(&mut sps) }.is_ok() {
            // ACLineStatus == 0 (offline), BatteryFlag & 128 == 0 (battery present).
            return sps.ACLineStatus == 0 && (sps.BatteryFlag & 128) == 0;
        }
        false
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
            return false;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let kind = std::fs::read_to_string(dir.join("type")).unwrap_or_default();
            if kind.trim().eq_ignore_ascii_case("Battery") {
                let status = std::fs::read_to_string(dir.join("status")).unwrap_or_default();
                if status.trim().eq_ignore_ascii_case("Discharging") {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("pmset");
        cmd.args(["-g", "batt"]);
        hide_console_command(&mut cmd);
        let Ok(out) = cmd.output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        String::from_utf8_lossy(&out.stdout).contains("Battery Power")
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// Lowers the calling background daemon/tray process priority so foreground games and
/// AI renders never compete with HRPC housekeeping for CPU scheduling slices.
pub fn lower_background_priority() {
    #[cfg(target_os = "windows")]
    {
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn SetPriorityClass(h_process: *mut core::ffi::c_void, dw_priority_class: u32) -> i32;
        }
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        }
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn nice(inc: std::ffi::c_int) -> std::ffi::c_int;
        }
        unsafe {
            let _ = nice(8);
        }
    }
}

/// Lightweight, non-blocking check for active fullscreen games or Gamescope sessions.
/// Never scans full process tables on Windows (uses a single `SHQueryUserNotificationState` syscall).
pub fn detect_fullscreen_game() -> Option<&'static str> {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn SHQueryUserNotificationState(pquns: *mut i32) -> i32;
        }
        let mut state: i32 = 0;
        // S_OK == 0; QUNS_BUSY == 2, QUNS_RUNNING_D3D_FULL_SCREEN == 3.
        if unsafe { SHQueryUserNotificationState(&mut state) } == 0
            && matches!(state, 2 | 3)
        {
            return Some("fullscreen_game");
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        if bazzite::detect_env().in_gamescope {
            return Some("gamescope_session");
        }
        None
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

/// Returns true when running on a Windows Modern Standby (S0ix / AoAc) system without S3.
pub fn is_windows_modern_standby() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES};
        let mut caps = SYSTEM_POWER_CAPABILITIES::default();
        if unsafe { GetPwrCapabilities(&mut caps) } {
            return caps.AoAc && !caps.SystemS3;
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Requests OS sleep/suspend while preserving wake events (e.g., Wake-on-LAN).
pub fn trigger_system_suspend() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Power::{
            SetSuspendState, SetThreadExecutionState, ES_CONTINUOUS,
        };
        if is_windows_modern_standby() {
            // Clear execution-state assertions and power off the display to enter S0 Modern
            // Standby instead of SetSuspendState(false) which falls back to S4 Hibernate on AoAc.
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS);
            }
            const HWND_BROADCAST: isize = 0xFFFF;
            const WM_SYSCOMMAND: u32 = 0x0112;
            const SC_MONITORPOWER: usize = 0xF170;
            const SMTO_ABORTIFHUNG: u32 = 0x0002;
            #[link(name = "user32")]
            unsafe extern "system" {
                fn SendMessageTimeoutW(
                    hwnd: isize,
                    msg: u32,
                    wparam: usize,
                    lparam: isize,
                    fu_flags: u32,
                    u_timeout: u32,
                    lpdw_result: *mut usize,
                ) -> isize;
                fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
            }
            let mut result = 0usize;
            let sent = unsafe {
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SYSCOMMAND,
                    SC_MONITORPOWER,
                    2,
                    SMTO_ABORTIFHUNG,
                    1500,
                    &mut result,
                )
            };
            if sent != 0 {
                return Ok(());
            }
            let posted = unsafe { PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER, 2) };
            if posted != 0 {
                return Ok(());
            }
            return Err(format!(
                "Modern Standby monitor-off failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        // Traditional S3 systems: bhibernate=false (sleep), bforce=false, bwakeupeventsdisabled=false.
        let ok = unsafe { SetSuspendState(false, false, false) };
        if ok {
            Ok(())
        } else {
            Err(format!(
                "SetSuspendState failed: {}",
                std::io::Error::last_os_error()
            ))
        }
    }
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("pmset")
            .arg("sleepnow")
            .status()
            .map_err(|e| format!("failed to run pmset sleepnow: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("pmset sleepnow exited with status {status}"))
        }
    }
    #[cfg(target_os = "linux")]
    {
        bazzite::trigger_system_suspend().map(|_| ())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Err("system suspend not supported on this OS".into())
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

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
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

    #[cfg(target_os = "macos")]
    #[test]
    fn trash_delete_moves_file_safely_on_macos() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("hrpc_hal_mac_trash_test_{nanos}"));
        let trash_root = base.join("Trash");
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("sample.txt");
        std::fs::write(&file, b"hello mac").unwrap();

        let moved = trash_delete_in(&file, &trash_root).unwrap();
        assert!(!file.exists());
        assert!(moved.exists());
        assert_eq!(std::fs::read(&moved).unwrap(), b"hello mac");

        std::fs::write(&file, b"second").unwrap();
        let moved2 = trash_delete_in(&file, &trash_root).unwrap();
        assert!(moved2.ends_with("sample 1.txt"));
        assert!(moved2.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_df_kp_output_handles_spaces() {
        let sample = "\
Filesystem                          1024-blocks      Used Available Capacity  Mounted on
My External Drive                    976556032 632000000 344000000    65%    /Volumes/My Drive
";
        let info = parse_df_kp_output(sample).unwrap();
        assert_eq!(info.total_bytes, 976_556_032 * 1024);
        assert_eq!(info.available_bytes, 344_000_000 * 1024);
    }

    #[test]
    fn disk_space_and_min_free_guard_work() {
        let tmp = std::env::temp_dir();
        let info = disk_space(&tmp).unwrap();
        assert!(info.total_bytes > 0);
        assert!(info.available_bytes > 0);
        let ok = ensure_min_free_disk(&tmp, 0);
        assert!(ok.is_ok());
        let too_high = ensure_min_free_disk(&tmp, 1_000_000_000);
        assert!(too_high.is_err());
    }

    #[test]
    fn external_storage_layout_creates_dirs_and_reaps_expired_scratch() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hrpc_hal_ext_test_{nanos}"));
        let layout = ExternalStorageLayout::new(&root, 0, 1);
        assert!(layout.is_available());
        layout.ensure_dirs().unwrap();
        assert!(layout.models_dir().is_dir());
        assert!(layout.scratch_dir().is_dir());
        assert!(layout.vaults_dir().is_dir());
        assert!(layout.spool_dir().is_dir());

        let stale = layout.scratch_dir().join("old.tmp");
        std::fs::write(&stale, b"stale").unwrap();
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
        let removed = layout.reap_scratch_ttl(future).unwrap();
        assert_eq!(removed, 1);
        assert!(!stale.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn is_pid_alive_detects_current_process_and_rejects_zero() {
        assert!(!is_pid_alive(0));
        assert!(is_pid_alive(std::process::id()));
    }

    #[test]
    fn modern_standby_probe_runs_cleanly() {
        let _ = is_windows_modern_standby();
    }
}
