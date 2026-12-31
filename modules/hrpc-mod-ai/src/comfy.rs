//! Generic ComfyUI & Stability Matrix package lifecycle supervisor + zero-copy slot-in.

use crate::config::AiConfig;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
pub struct PackageInfo {
    pub id: String,
    pub display_name: String,
    pub package_name: String,
    pub version: String,
    pub library_path: String,
    pub launch_command: String,
    pub running: bool,
    pub web_url: Option<String>,
    pub system_stats: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CustomNodeInfo {
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelSubdirInfo {
    pub name: String,
    pub is_link: bool,
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComfyInspection {
    pub configured: bool,
    pub root_dir: String,
    pub python_exe: String,
    pub python_exists: bool,
    pub launch_args: Vec<String>,
    pub extra_model_paths: String,
    pub models_dir: String,
    pub images_dir: String,
    pub custom_nodes: Vec<CustomNodeInfo>,
    pub model_subdirs: Vec<ModelSubdirInfo>,
    pub workflows_count: usize,
}

fn read_settings(data_dir: &str) -> Value {
    if data_dir.is_empty() {
        return Value::Null;
    }
    let path = Path::new(data_dir).join("settings.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

pub fn port_from_url(url: &str, default_port: u16) -> u16 {
    url.trim_end_matches('/')
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(default_port)
}

pub fn is_port_open(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&addr, Duration::from_millis(180)).is_ok()
}

pub fn comfy_system_stats(comfy_url: &str) -> Option<Value> {
    let url = format!("{}/system_stats", comfy_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(900))
        .build()
        .ok()?;
    client.get(url).send().ok()?.json().ok()
}

fn detect_python_exe(comfy_root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![
        comfy_root.join("venv").join("Scripts").join("python.exe"),
        comfy_root.join(".venv").join("Scripts").join("python.exe"),
        comfy_root.join("python_embeded").join("python.exe"),
    ];
    if let Some(parent) = comfy_root.parent() {
        candidates.push(parent.join("python_embeded").join("python.exe"));
    }
    candidates.push(comfy_root.join("venv").join("bin").join("python"));
    candidates.push(comfy_root.join(".venv").join("bin").join("python"));
    candidates.into_iter().find(|p| p.exists())
}

fn extract_launch_args_from_settings(settings: &Value) -> Vec<String> {
    let Some(pkg) = settings
        .get("InstalledPackages")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter().find(|p| {
                p.get("PackageName")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_ascii_lowercase().contains("comfy"))
                    .unwrap_or(false)
            })
        })
    else {
        return Vec::new();
    };

    let mut args = Vec::new();
    if let Some(arr) = pkg.get("LaunchArgs").and_then(|v| v.as_array()) {
        for a in arr {
            let name = a.get("Name").and_then(|v| v.as_str()).unwrap_or("").trim();
            let ty = a.get("Type").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            if ty.eq_ignore_ascii_case("Bool") {
                if a.get("OptionValue").and_then(|v| v.as_bool()).unwrap_or(false) {
                    for part in name.split_whitespace() {
                        args.push(part.to_string());
                    }
                }
            } else if let Some(val) = a.get("OptionValue").and_then(|v| v.as_str())
                && !val.trim().is_empty()
            {
                args.push(name.to_string());
                args.push(val.to_string());
            }
        }
    }
    args
}

/// Slots an existing ComfyUI installation directly into HRPC without copying or re-downloading.
/// Accepts a direct ComfyUI directory (`main.py`), a Windows Portable root (`ComfyUI/main.py`),
/// OR a parent/Stability Matrix data dir (`Packages/ComfyUI/main.py`).
pub fn slot_in_comfy(
    cfg: &mut AiConfig,
    input_path: &str,
    import_launch_args: bool,
) -> Result<ComfyInspection, String> {
    let raw = Path::new(input_path.trim());
    if !raw.exists() {
        return Err(format!("path does not exist: {}", raw.display()));
    }

    let (comfy_root, parent_data_dir) = if raw.join("main.py").exists() {
        let maybe_parent = raw
            .parent()
            .and_then(|p| p.parent())
            .filter(|d| d.join("settings.json").exists() || d.join("Models").exists())
            .map(|p| p.to_path_buf());
        (raw.to_path_buf(), maybe_parent)
    } else if raw.join("Packages").join("ComfyUI").join("main.py").exists() {
        (raw.join("Packages").join("ComfyUI"), Some(raw.to_path_buf()))
    } else if raw.join("ComfyUI").join("main.py").exists() {
        (raw.join("ComfyUI"), None)
    } else {
        return Err(format!(
            "could not locate main.py in '{}', '{}/ComfyUI', or '{}/Packages/ComfyUI'",
            raw.display(),
            raw.display(),
            raw.display()
        ));
    };

    cfg.comfy.root_dir = comfy_root.to_string_lossy().into_owned();
    if let Some(py) = detect_python_exe(&comfy_root) {
        cfg.comfy.python_exe = py.to_string_lossy().into_owned();
    } else if cfg.comfy.python_exe.is_empty() {
        cfg.comfy.python_exe = if cfg!(target_os = "windows") {
            "python.exe".into()
        } else {
            "python3".into()
        };
    }

    let extra_yaml = comfy_root.join("extra_model_paths.yaml");
    if extra_yaml.exists() {
        cfg.comfy.extra_model_paths = extra_yaml.to_string_lossy().into_owned();
    } else {
        cfg.comfy.extra_model_paths.clear();
    }

    if let Some(data_dir) = parent_data_dir {
        cfg.data_dir = data_dir.to_string_lossy().into_owned();
        if data_dir.join("Models").exists() {
            cfg.models_dir = data_dir.join("Models").to_string_lossy().into_owned();
        }
        if data_dir.join("Images").exists() {
            cfg.images_dir = data_dir.join("Images").to_string_lossy().into_owned();
        }
        if import_launch_args {
            let settings = read_settings(&cfg.data_dir);
            let imported = extract_launch_args_from_settings(&settings);
            if !imported.is_empty() {
                cfg.comfy.launch_args = imported;
            }
        }
    } else {
        cfg.data_dir.clear();
        if comfy_root.join("models").exists() {
            cfg.models_dir = comfy_root.join("models").to_string_lossy().into_owned();
        }
        if comfy_root.join("output").exists() {
            cfg.images_dir = comfy_root.join("output").to_string_lossy().into_owned();
        }
        if import_launch_args {
            if cfg
                .comfy
                .python_exe
                .to_ascii_lowercase()
                .contains("python_embeded")
            {
                let mut args = vec!["--windows-standalone-build".to_string()];
                if comfy_root
                    .parent()
                    .is_some_and(|p| p.join("run_amd_gpu_enable_dynamic_vram.bat").exists())
                {
                    args.push("--enable-dynamic-vram".to_string());
                }
                cfg.comfy.launch_args = args;
            } else {
                cfg.comfy.launch_args.clear();
            }
        }
    }

    cfg.save()?;
    Ok(inspect_comfy(cfg))
}

pub fn inspect_comfy(cfg: &AiConfig) -> ComfyInspection {
    let root_str = if !cfg.comfy.root_dir.is_empty() {
        cfg.comfy.root_dir.clone()
    } else if !cfg.data_dir.is_empty() {
        let p = Path::new(&cfg.data_dir).join("Packages").join("ComfyUI");
        if p.exists() {
            p.to_string_lossy().into_owned()
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    if root_str.is_empty() {
        return ComfyInspection {
            configured: false,
            root_dir: String::new(),
            python_exe: cfg.comfy.python_exe.clone(),
            python_exists: false,
            launch_args: cfg.comfy.launch_args.clone(),
            extra_model_paths: cfg.comfy.extra_model_paths.clone(),
            models_dir: cfg.models_dir.clone(),
            images_dir: cfg.images_dir.clone(),
            custom_nodes: Vec::new(),
            model_subdirs: Vec::new(),
            workflows_count: 0,
        };
    }

    let root = Path::new(&root_str);
    let python_exe = if !cfg.comfy.python_exe.is_empty() {
        cfg.comfy.python_exe.clone()
    } else {
        detect_python_exe(root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let python_exists = !python_exe.is_empty() && Path::new(&python_exe).exists();

    let mut custom_nodes = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("custom_nodes")) {
        for e in entries.filter_map(|x| x.ok()) {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "__pycache__" || name.starts_with('.') {
                continue;
            }
            custom_nodes.push(CustomNodeInfo {
                enabled: !name.ends_with(".disabled"),
                name,
            });
        }
        custom_nodes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    }

    let mut model_subdirs = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("models")) {
        for e in entries.filter_map(|x| x.ok()) {
            let p = e.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            let is_link = meta.file_type().is_symlink() || is_reparse_point(&meta);
            let target = if is_link {
                fs::read_link(&p).ok().map(|t| t.to_string_lossy().into_owned())
            } else {
                None
            };
            if meta.file_type().is_dir() || is_link {
                model_subdirs.push(ModelSubdirInfo {
                    name: e.file_name().to_string_lossy().into_owned(),
                    is_link,
                    target,
                });
            }
        }
        model_subdirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    }

    let workflows_dir = root.join("user/default/workflows");
    let workflows_count = fs::read_dir(workflows_dir)
        .ok()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| {
                    e.path()
                        .extension()
                        .and_then(|x| x.to_str())
                        .map(|s| s.eq_ignore_ascii_case("json"))
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0);

    ComfyInspection {
        configured: root.join("main.py").exists(),
        root_dir: root_str,
        python_exe,
        python_exists,
        launch_args: cfg.comfy.launch_args.clone(),
        extra_model_paths: cfg.comfy.extra_model_paths.clone(),
        models_dir: cfg.models_dir.clone(),
        images_dir: cfg.images_dir.clone(),
        custom_nodes,
        model_subdirs,
        workflows_count,
    }
}

fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = meta;
        false
    }
}

pub fn list_packages(cfg: &AiConfig) -> Vec<PackageInfo> {
    let settings = read_settings(&cfg.data_dir);
    let comfy_port = port_from_url(&cfg.comfy_url, 8188);
    let comfy_up = is_port_open(comfy_port);
    let comfy_stats = if comfy_up {
        comfy_system_stats(&cfg.comfy_url)
    } else {
        None
    };

    let mut out = Vec::new();
    if let Some(arr) = settings.get("InstalledPackages").and_then(|v| v.as_array()) {
        for pkg in arr {
            let id = pkg.get("Id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let display_name = pkg
                .get("DisplayName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let package_name = pkg
                .get("PackageName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let library_path = pkg
                .get("LibraryPath")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let launch_command = pkg
                .get("LaunchCommand")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let version = pkg
                .pointer("/Version/InstalledReleaseVersion")
                .or_else(|| pkg.pointer("/Version/Tag"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let is_comfy = package_name.to_ascii_lowercase().contains("comfy");
            let running = if is_comfy { comfy_up } else { false };
            out.push(PackageInfo {
                id,
                display_name,
                package_name,
                version,
                library_path,
                launch_command,
                running,
                web_url: if is_comfy {
                    Some(cfg.comfy_url.clone())
                } else {
                    None
                },
                system_stats: if is_comfy { comfy_stats.clone() } else { None },
            });
        }
    }
    out
}

pub(crate) fn build_comfy_launch_args(cfg: &AiConfig, python: &Path, port: u16) -> Vec<String> {
    let mut args = Vec::new();
    if python
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("python_embeded")
    {
        args.push("-s".to_string());
    }
    args.push("-u".to_string());
    args.push("main.py".to_string());
    if !cfg.comfy.launch_args.is_empty() {
        args.extend(cfg.comfy.launch_args.iter().cloned());
    } else if !cfg.data_dir.is_empty() {
        args.extend(extract_launch_args_from_settings(&read_settings(&cfg.data_dir)));
    }
    if port != 8188 && !args.iter().any(|a| a == "--port") {
        args.push("--port".into());
        args.push(port.to_string());
    }
    if !cfg.comfy.extra_model_paths.is_empty()
        && Path::new(&cfg.comfy.extra_model_paths).exists()
        && !args.iter().any(|a| a == "--extra-model-paths-config")
    {
        args.push("--extra-model-paths-config".into());
        args.push(cfg.comfy.extra_model_paths.clone());
    }
    args
}

pub fn launch_comfy(cfg: &AiConfig) -> Result<String, String> {
    let port = port_from_url(&cfg.comfy_url, 8188);
    if is_port_open(port) {
        return Ok(format!("ComfyUI already running on port {port}"));
    }

    let insp = inspect_comfy(cfg);
    if !insp.configured {
        return Err("ComfyUI is not slotted in yet (use ai.comfy_slot_in)".into());
    }
    let pkg_dir = PathBuf::from(&insp.root_dir);
    let python = if !insp.python_exe.is_empty() {
        PathBuf::from(&insp.python_exe)
    } else {
        detect_python_exe(&pkg_dir).unwrap_or_else(|| PathBuf::from("python"))
    };

    let args = build_comfy_launch_args(cfg, &python, port);

    let log_path = hrpc_hal::data_dir().join("comfyui_runner.log");
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut hdr) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
    {
        let _ = writeln!(
            hdr,
            "[HRPC] Launching ComfyUI: {} {}",
            python.display(),
            args.join(" ")
        );
    }

    let make_cmd = || -> Result<Command, String> {
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| format!("open log: {e}"))?;
        let log_err = log_file.try_clone().map_err(|e| format!("clone log: {e}"))?;
        let mut cmd = Command::new(&python);
        cmd.args(&args)
            .current_dir(&pkg_dir)
            .envs(&cfg.comfy.extra_env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));
        hrpc_hal::hide_console_command(&mut cmd);
        Ok(cmd)
    };

    #[cfg(target_os = "windows")]
    let child = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

        let mut cmd = make_cmd()?;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(ch) => ch,
            // Task Scheduler Job Objects commonly disallow breakaway (os error 5 / ERROR_ACCESS_DENIED).
            Err(_) => {
                let mut retry = make_cmd()?;
                retry.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
                retry
                    .spawn()
                    .map_err(|e| format!("spawn ComfyUI: {e}"))?
            }
        }
    };

    #[cfg(unix)]
    let child = {
        use std::os::unix::process::CommandExt;
        let mut cmd = make_cmd()?;
        unsafe {
            cmd.pre_exec(|| {
                unsafe extern "C" {
                    fn setsid() -> i32;
                }
                let _ = setsid();
                Ok(())
            });
        }
        cmd.spawn().map_err(|e| format!("spawn ComfyUI: {e}"))?
    };

    Ok(format!("Launched ComfyUI detached (PID {})", child.id()))
}

pub fn stop_comfy(cfg: &AiConfig) -> Result<String, String> {
    let port = port_from_url(&cfg.comfy_url, 8188);
    if !is_port_open(port) {
        return Ok("ComfyUI is not running".into());
    }
    #[cfg(target_os = "windows")]
    {
        let script = format!(
            "$c = Get-NetTCPConnection -LocalPort {port} -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1; if ($c) {{ Stop-Process -Id $c.OwningProcess -Force; Write-Output \"Stopped PID $($c.OwningProcess)\" }} else {{ Write-Output 'Not listening' }}"
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-Command", &script]);
        hrpc_hal::hide_console_command(&mut cmd);
        let out = cmd.output().map_err(|e| format!("stop comfy: {e}"))?;
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    #[cfg(unix)]
    {
        let _ = Command::new("pkill").args(["-f", "main.py"]).status();
        Ok("Sent stop signal to ComfyUI".into())
    }
}

pub fn interrupt_comfy(cfg: &AiConfig) -> Result<String, String> {
    let url = format!("{}/interrupt", cfg.comfy_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.post(url).send().map_err(|e| e.to_string())?;
    Ok(format!("Interrupt HTTP {}", resp.status().as_u16()))
}

pub fn free_comfy_vram(cfg: &AiConfig) -> Result<String, String> {
    let url = format!("{}/free", cfg.comfy_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(url)
        .json(&json!({ "unload_models": true, "free_memory": true }))
        .send()
        .map_err(|e| e.to_string())?;
    Ok(format!("Free VRAM HTTP {}", resp.status().as_u16()))
}

fn collect_comfy_log_paths(cfg: &AiConfig) -> Vec<PathBuf> {
    let mut candidates = vec![hrpc_hal::data_dir().join("comfyui_runner.log")];
    let root = if !cfg.comfy.root_dir.is_empty() {
        Some(PathBuf::from(&cfg.comfy.root_dir))
    } else if !cfg.data_dir.is_empty() {
        Some(Path::new(&cfg.data_dir).join("Packages").join("ComfyUI"))
    } else {
        None
    };
    if let Some(r) = root {
        let user_dir = r.join("user");
        if let Ok(entries) = fs::read_dir(&user_dir) {
            let mut logs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with("comfyui") && n.ends_with(".log"))
                        .unwrap_or(false)
                })
                .collect();
            logs.sort_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok());
            logs.reverse();
            candidates.extend(logs);
        }
    }
    candidates.into_iter().filter(|p| p.exists()).collect()
}

pub fn list_comfy_log_files(cfg: &AiConfig) -> Vec<Value> {
    collect_comfy_log_paths(cfg)
        .into_iter()
        .map(|p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("comfyui.log")
                .to_string();
            let meta = fs::metadata(&p).ok();
            let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified_epoch_s = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            json!({
                "name": name,
                "size_bytes": size_bytes,
                "modified_epoch_s": modified_epoch_s,
            })
        })
        .collect()
}

pub fn tail_comfy_logs(cfg: &AiConfig, max_lines: usize, file_name: Option<&str>) -> Value {
    let candidates = collect_comfy_log_paths(cfg);
    let path = if let Some(req_name) = file_name.map(str::trim).filter(|s| !s.is_empty()) {
        if req_name.contains('/') || req_name.contains('\\') || req_name.contains("..") {
            return json!({ "path": null, "lines": [], "error": "invalid log filename" });
        }
        candidates
            .into_iter()
            .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(req_name))
    } else {
        candidates.into_iter().next()
    };

    let Some(path) = path else {
        return json!({ "path": null, "lines": [] });
    };

    let mut lines = Vec::new();
    if let Ok(mut f) = File::open(&path) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let start = len.saturating_sub(64 * 1024);
        let _ = f.seek(SeekFrom::Start(start));
        let mut buf = String::new();
        let _ = f.read_to_string(&mut buf);
        let all: Vec<&str> = buf.lines().collect();
        let skip = all.len().saturating_sub(max_lines);
        lines = all[skip..].iter().map(|s| s.to_string()).collect();
    }

    json!({
        "path": path.to_string_lossy(),
        "lines": lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_in_standalone_and_sm_layouts() {
        let base = std::env::temp_dir().join(format!("hrpc_comfy_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let pkg = base.join("Packages/ComfyUI");
        fs::create_dir_all(pkg.join("custom_nodes/SamplePack")).unwrap();
        fs::create_dir_all(pkg.join("custom_nodes/__pycache__")).unwrap();
        fs::create_dir_all(pkg.join("models/loras")).unwrap();
        fs::create_dir_all(base.join("Models")).unwrap();
        fs::create_dir_all(base.join("Images")).unwrap();
        fs::write(pkg.join("main.py"), "# mock").unwrap();
        fs::write(
            base.join("settings.json"),
            r#"{
                "InstalledPackages": [{
                    "PackageName": "ComfyUI",
                    "LaunchArgs": [
                        { "Name": "--reserve-vram", "Type": "String", "OptionValue": "0.9" },
                        { "Name": "--enable-manager", "Type": "Bool", "OptionValue": true },
                        { "Name": "--cpu", "Type": "Bool", "OptionValue": false }
                    ]
                }]
            }"#,
        )
        .unwrap();

        let mut cfg = AiConfig::default();
        let insp = inspect_with_temp(&mut cfg, &base);
        assert!(insp.configured);
        assert_eq!(insp.custom_nodes.len(), 1);
        assert_eq!(insp.custom_nodes[0].name, "SamplePack");
        assert!(insp.launch_args.contains(&"--reserve-vram".to_string()));
        assert!(insp.launch_args.contains(&"--enable-manager".to_string()));
        assert!(!insp.launch_args.contains(&"--cpu".to_string()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn slots_in_windows_portable_and_clears_stale_fields() {
        let base =
            std::env::temp_dir().join(format!("hrpc_comfy_portable_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let comfy_dir = base.join("ComfyUI");
        let py_dir = base.join("python_embeded");
        fs::create_dir_all(comfy_dir.join("models/checkpoints")).unwrap();
        fs::create_dir_all(comfy_dir.join("output")).unwrap();
        fs::create_dir_all(&py_dir).unwrap();
        fs::write(comfy_dir.join("main.py"), "# mock portable").unwrap();
        fs::write(py_dir.join("python.exe"), b"").unwrap();
        fs::write(base.join("run_amd_gpu_enable_dynamic_vram.bat"), "").unwrap();

        let mut cfg = AiConfig::default();
        cfg.data_dir = "C:\\stale\\StabilityMatrix".into();
        cfg.comfy.extra_model_paths = "C:\\stale\\extra_model_paths.yaml".into();
        cfg.comfy.launch_args = vec!["--reserve-vram".into(), "0.9".into()];

        let insp = inspect_with_temp(&mut cfg, &base);
        assert!(insp.configured);
        assert!(insp.python_exists);
        assert!(!insp.python_exe.contains(".."));
        assert!(cfg.data_dir.is_empty());
        assert!(insp.extra_model_paths.is_empty());
        assert!(Path::new(&insp.models_dir).ends_with("models"));
        assert!(Path::new(&insp.images_dir).ends_with("output"));
        assert!(insp
            .launch_args
            .contains(&"--windows-standalone-build".to_string()));
        assert!(insp
            .launch_args
            .contains(&"--enable-dynamic-vram".to_string()));
        assert!(!insp.launch_args.contains(&"--reserve-vram".to_string()));
        let _ = fs::remove_dir_all(&base);
    }

    fn inspect_with_temp(cfg: &mut AiConfig, path: &Path) -> ComfyInspection {
        let tmp_cfg = path.join("cfg");
        let _guard = crate::test_env::ConfigDirGuard::new(&tmp_cfg);
        slot_in_comfy(cfg, &path.to_string_lossy(), true).unwrap()
    }

    #[test]
    fn build_comfy_launch_args_includes_unbuffered_and_custom_port() {
        let mut cfg = AiConfig::default();
        cfg.comfy.launch_args = vec!["--reserve-vram".into(), "0.9".into()];

        let default_port = build_comfy_launch_args(&cfg, Path::new("venv/Scripts/python.exe"), 8188);
        assert_eq!(default_port, vec!["-u", "main.py", "--reserve-vram", "0.9"]);

        let custom_port = build_comfy_launch_args(&cfg, Path::new("python_embeded/python.exe"), 8199);
        assert_eq!(
            custom_port,
            vec!["-s", "-u", "main.py", "--reserve-vram", "0.9", "--port", "8199"]
        );
    }
}
