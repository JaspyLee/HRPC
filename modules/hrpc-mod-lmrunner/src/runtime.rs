//! Detached inference process lifecycle, `Local\GufoTrayIcon` control mutex,
//! `gufo-control.txt` command parser, slot-swap adoption, and live llama.cpp telemetry.

use crate::config::{fits_vram_mode, LmRunnerConfig, RunnerManifest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveWorkload {
    pub runner_id: String,
    pub pid: u32,
    pub port: u16,
    pub model: String,
    pub endpoint_url: String,
    pub backend_bin: String,
    pub log_path: String,
    pub started_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlamaMetrics {
    pub predicted_tok_per_sec: Option<f64>,
    pub prompt_tok_per_sec: Option<f64>,
    pub slot_tok_per_sec: Option<f64>,
    pub busy_slots: Option<u64>,
    pub total_slots: Option<u64>,
    pub kv_cache_usage_ratio: Option<f64>,
    pub kv_cache_tokens: Option<u64>,
    pub requests_processing: Option<u64>,
    pub requests_deferred: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunnerTelemetry {
    pub id: String,
    pub name: String,
    pub port: u16,
    pub endpoint_url: String,
    pub openai_compat: bool,
    pub online: bool,
    pub managed_pid: Option<u32>,
    pub loaded_models: Vec<String>,
    pub metrics: LlamaMetrics,
}

#[derive(Debug, Clone, Serialize)]
pub struct LemonadeModelInfo {
    pub id: String,
    pub size_gb: f64,
    pub est_gb: f64,
    pub fits_vram: bool,
    pub loaded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCommand {
    StartGufo(Option<String>),
    StopForLemonade,
    StartHalobox { file: String, mode: Option<String> },
    StartPair,
    RestartBridge,
}

/// Parses a single line from `<root>/gufo-control.txt` (shared with `gufo-search-bridge.py` / `lm-chat.html`).
pub fn parse_control_command(raw: &str) -> Option<ControlCommand> {
    let line = raw.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        return None;
    }
    if line == "stop" {
        return Some(ControlCommand::StopForLemonade);
    }
    if line == "pair" {
        return Some(ControlCommand::StartPair);
    }
    if line == "restart-bridge" {
        return Some(ControlCommand::RestartBridge);
    }
    if line == "restart-tray" || line == "restart-tray-only" {
        return None;
    }
    if line == "start" {
        return Some(ControlCommand::StartGufo(None));
    }
    if let Some(rest) = line.strip_prefix("start|") {
        let m = rest.trim();
        return Some(ControlCommand::StartGufo(if m.is_empty() {
            None
        } else {
            Some(m.to_string())
        }));
    }
    if let Some(rest) = line.strip_prefix("halobox|") {
        let mut parts = rest.split('|');
        let file = parts.next().unwrap_or("").trim();
        if file.is_empty() {
            return None;
        }
        let mode = parts
            .next()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        return Some(ControlCommand::StartHalobox {
            file: file.to_string(),
            mode,
        });
    }
    None
}

/// Holds the named Windows mutex `Local\GufoTrayIcon` while the Active slot runs so
/// `gufo-search-bridge.py` does NOT respawn legacy `qwen-tray.ps1`.
#[cfg(target_os = "windows")]
pub struct ControlMutexGuard(windows::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
unsafe impl Send for ControlMutexGuard {}
#[cfg(target_os = "windows")]
unsafe impl Sync for ControlMutexGuard {}

#[cfg(target_os = "windows")]
impl Drop for ControlMutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub struct ControlMutexGuard;

/// Acquires `Local\GufoTrayIcon` without thread ownership (`bInitialOwner = false`)
/// so dropping the guard from any thread cleanly releases the kernel object on slot handoff.
pub fn acquire_gufo_tray_mutex() -> Option<ControlMutexGuard> {
    #[cfg(target_os = "windows")]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = "Local\\GufoTrayIcon\0".encode_utf16().collect();
        unsafe {
            let h = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
            if h.is_invalid() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                return None;
            }
            Some(ControlMutexGuard(h))
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        Some(ControlMutexGuard)
    }
}

/// Requests or releases Windows keep-awake state to prevent Modern Standby GPU throttling.
pub fn set_keep_awake(on: bool) {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        };
        let flags = if on {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        unsafe {
            SetThreadExecutionState(flags);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = on;
    }
}

pub fn state_file_path() -> PathBuf {
    hrpc_hal::data_dir()
        .join("state")
        .join("lmrunner_workloads.json")
}

pub fn log_file_path(runner_id: &str) -> PathBuf {
    let safe: String = runner_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    hrpc_hal::data_dir()
        .join("logs")
        .join(format!("lmrunner-{safe}.log"))
}

pub fn load_workloads() -> Vec<ActiveWorkload> {
    let p = state_file_path();
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<ActiveWorkload>>(&s).ok())
        .unwrap_or_default()
}

pub fn save_workloads(list: &[ActiveWorkload]) -> Result<(), String> {
    let p = state_file_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir state: {e}"))?;
    }
    let body = serde_json::to_string_pretty(list).map_err(|e| format!("json: {e}"))?;
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, &body).map_err(|e| format!("write tmp: {e}"))?;
    fs::rename(&tmp, &p)
        .or_else(|_| fs::write(&p, &body))
        .map_err(|e| format!("save workloads: {e}"))
}

pub fn write_shared_state_files(cfg: &LmRunnerConfig) {
    if cfg.root_dir.trim().is_empty() {
        return;
    }
    let root = Path::new(&cfg.root_dir);
    if !root.is_dir() {
        return;
    }
    let runner_line = format!(
        "{}|{}|{}|{}|{}",
        cfg.active_runner,
        cfg.lemonade_model,
        cfg.lemonade_backend,
        cfg.halobox_model,
        cfg.halobox_mode
    );
    let _ = fs::write(root.join("runner.txt"), format!("{runner_line}\n"));
    let _ = fs::write(root.join("model.txt"), format!("{}\n", cfg.gufo_model));
    let _ = fs::write(root.join("vram-mode.txt"), format!("{}\n", cfg.vram_mode_gb));
    let _ = fs::write(
        root.join("context-mode.txt"),
        if cfg.large_context {
            "large\n"
        } else {
            "normal\n"
        },
    );
}

pub fn is_port_open(host: &str, port: u16) -> bool {
    let ip = host.parse().unwrap_or([127, 0, 0, 1].into());
    let addr = SocketAddr::new(ip, port);
    TcpStream::connect_timeout(&addr, Duration::from_millis(160)).is_ok()
}

pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code).is_ok();
            let _ = CloseHandle(h);
            ok && code == STILL_ACTIVE.0 as u32
        }
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let rc = unsafe { kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(1)
    }
}

pub fn stop_pid(pid: u32) -> Result<(), String> {
    if pid == 0 {
        return Err("invalid pid 0".into());
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
        hrpc_hal::hide_console_command(&mut cmd);
        let status = cmd.status().map_err(|e| format!("taskkill: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("taskkill exited with {status}"))
        }
    }
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .map_err(|e| format!("kill: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("kill exited with {status}"))
        }
    }
}

/// Spawns any command detached so it survives `hrpcd` dual-slot A/B hot-swaps.
pub fn spawn_detached_cmd(
    runner_id: &str,
    program: &Path,
    args: &[String],
    cwd: Option<&Path>,
    port: u16,
    model: &str,
) -> Result<ActiveWorkload, String> {
    let log_path = log_file_path(runner_id);
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir logs: {e}"))?;
    }

    let make_cmd = |log_path: &Path| -> Result<Command, String> {
        let out_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .map_err(|e| format!("open log: {e}"))?;
        let err_file = out_file.try_clone().map_err(|e| format!("clone log: {e}"))?;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::from(err_file));
        if let Some(dir) = cwd
            && dir.is_dir()
        {
            cmd.current_dir(dir);
        }
        Ok(cmd)
    };

    #[cfg(target_os = "windows")]
    let child = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

        let mut cmd = make_cmd(&log_path)?;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(ch) => ch,
            // Task Scheduler Job Objects commonly disallow breakaway (os error 5 / ERROR_ACCESS_DENIED).
            Err(_) => {
                let mut retry = make_cmd(&log_path)?;
                retry.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
                retry
                    .spawn()
                    .map_err(|e| format!("spawn detached {runner_id}: {e}"))?
            }
        }
    };

    #[cfg(unix)]
    let child = {
        use std::os::unix::process::CommandExt;
        let mut cmd = make_cmd(&log_path)?;
        unsafe {
            cmd.pre_exec(|| {
                unsafe extern "C" {
                    fn setsid() -> i32;
                }
                let _ = setsid();
                Ok(())
            });
        }
        cmd.spawn()
            .map_err(|e| format!("spawn detached {runner_id}: {e}"))?
    };

    let wl = ActiveWorkload {
        runner_id: runner_id.to_string(),
        pid: child.id(),
        port,
        model: model.to_string(),
        endpoint_url: format!("http://127.0.0.1:{port}/v1"),
        backend_bin: program.to_string_lossy().to_string(),
        log_path: log_path.to_string_lossy().to_string(),
        started_at: chrono::Utc::now().to_rfc3339(),
    };
    drop(child);
    Ok(wl)
}

/// Spawns an inference server binary detached so it survives `hrpcd` dual-slot A/B hot-swaps.
pub fn spawn_detached(
    runner_id: &str,
    bin: &Path,
    args: &[String],
    cwd: Option<&Path>,
    port: u16,
    model: &str,
) -> Result<ActiveWorkload, String> {
    if !bin.is_file() {
        return Err(format!("backend binary not found: {}", bin.display()));
    }
    spawn_detached_cmd(runner_id, bin, args, cwd, port, model)
}

pub fn ensure_bridge(cfg: &LmRunnerConfig) -> Result<bool, String> {
    if is_port_open("127.0.0.1", cfg.bridge_port) {
        return Ok(false);
    }
    if cfg.bridge_script.trim().is_empty() {
        return Err("bridge_script not configured".into());
    }
    let script = Path::new(&cfg.bridge_script);
    if !script.is_file() {
        return Err(format!("bridge script not found: {}", script.display()));
    }
    let py = if cfg.bridge_python.trim().is_empty() {
        if cfg!(target_os = "windows") {
            "python.exe"
        } else {
            "python3"
        }
    } else {
        cfg.bridge_python.as_str()
    };
    let args = vec!["-I".into(), script.to_string_lossy().to_string()];
    let _ = spawn_detached_cmd(
        "search-bridge",
        Path::new(py),
        &args,
        script.parent(),
        cfg.bridge_port,
        "gufo-search-bridge",
    )?;
    Ok(true)
}

pub fn stop_bridge(cfg: &LmRunnerConfig) {
    #[cfg(target_os = "windows")]
    {
        let script = format!(
            "Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object {{ $_.CommandLine -match 'gufo-search-bridge\\.py' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}; \
             Get-NetTCPConnection -LocalPort {} -State Listen -ErrorAction SilentlyContinue | ForEach-Object {{ Stop-Process -Id $_.OwningProcess -Force -ErrorAction SilentlyContinue }}",
            cfg.bridge_port
        );
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script]);
        hrpc_hal::hide_console_command(&mut cmd);
        let _ = cmd.status();
    }
    #[cfg(unix)]
    {
        let _ = cfg;
        let _ = Command::new("pkill")
            .args(["-f", "gufo-search-bridge.py"])
            .status();
    }
}

pub fn ensure_lemond(cfg: &LmRunnerConfig) -> Result<bool, String> {
    if is_port_open("127.0.0.1", 13305) {
        return Ok(false);
    }
    if cfg.lemond_bin.trim().is_empty() {
        return Ok(false);
    }
    let bin = Path::new(&cfg.lemond_bin);
    if !bin.is_file() {
        return Ok(false);
    }
    let root = Path::new(&cfg.root_dir);
    let cache_dir = root.join("lemonade-data").join("cache");
    let config_dir = root.join("lemonade-data").join("config");
    let _ = fs::create_dir_all(&cache_dir);
    let _ = fs::create_dir_all(&config_dir);
    let args = vec![
        cache_dir.to_string_lossy().to_string(),
        config_dir.to_string_lossy().to_string(),
        "--no-broadcast".into(),
    ];
    let _ = spawn_detached_cmd("lemond", bin, &args, bin.parent(), 13305, "lemond")?;
    Ok(true)
}

pub fn stop_gufo(root_dir: &str, fallback_model: &str) {
    #[cfg(target_os = "windows")]
    {
        let script = "Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object { $_.Name -eq 'gufo.exe' -or ($_.Name -match 'powershell' -and $_.CommandLine -match 'start-qwen\\.ps1') } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }";
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script]);
        hrpc_hal::hide_console_command(&mut cmd);
        let _ = cmd.status();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("pkill").args(["-f", "gufo"]).status();
    }
    if !root_dir.trim().is_empty() {
        let root = Path::new(root_dir);
        let was = fs::read_to_string(root.join("running-model.txt"))
            .ok()
            .map(|s| s.lines().next().unwrap_or("").trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_model.to_string());
        let line = format!("{}|{was}\n", chrono::Utc::now().to_rfc3339());
        let _ = fs::write(root.join("last-stop.txt"), line);
    }
}

pub fn stop_halobox(root_dir: &str) {
    #[cfg(target_os = "windows")]
    {
        let root_esc = root_dir.replace('\'', "''");
        let script = format!(
            "Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object {{ ($_.Name -eq 'llama-server.exe' -and $_.ExecutablePath -like '{root_esc}\\halobox\\*') -or ($_.Name -match 'powershell' -and $_.CommandLine -match 'start-halobox\\.ps1') }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}"
        );
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script]);
        hrpc_hal::hide_console_command(&mut cmd);
        let _ = cmd.status();
    }
    #[cfg(unix)]
    {
        let _ = root_dir;
        let _ = Command::new("pkill").args(["-f", "llama-server"]).status();
    }
}

pub fn unload_lemonade(client: &reqwest::blocking::Client) {
    if is_port_open("127.0.0.1", 13305) {
        let _ = client.post("http://127.0.0.1:13305/api/v1/unload").send();
    }
}

pub fn start_gufo(
    root_dir: &str,
    model: &str,
    port: u16,
    large_context: bool,
) -> Result<ActiveWorkload, String> {
    let root = Path::new(root_dir);
    let script = root.join("start-qwen.ps1");
    if !script.is_file() {
        return Err(format!("start-qwen.ps1 not found at {}", script.display()));
    }
    let ps = if cfg!(target_os = "windows") {
        PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
    } else {
        PathBuf::from("pwsh")
    };
    let mut args = vec![
        "-NoProfile".into(),
        "-ExecutionPolicy".into(),
        "Bypass".into(),
        "-File".into(),
        script.to_string_lossy().to_string(),
        "-Port".into(),
        port.to_string(),
        "-Model".into(),
        model.to_string(),
    ];
    if large_context {
        args.push("-Large".into());
    }
    spawn_detached_cmd("gufo", &ps, &args, Some(root), port, model)
}

pub fn start_halobox_script(
    root_dir: &str,
    runner_id: &str,
    file: &str,
    mode: &str,
    port: u16,
) -> Result<ActiveWorkload, String> {
    let root = Path::new(root_dir);
    let script = root.join("start-halobox.ps1");
    if !script.is_file() {
        return Err(format!("start-halobox.ps1 not found at {}", script.display()));
    }
    let ps = if cfg!(target_os = "windows") {
        PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
    } else {
        PathBuf::from("pwsh")
    };
    let args = vec![
        "-NoProfile".into(),
        "-ExecutionPolicy".into(),
        "Bypass".into(),
        "-File".into(),
        script.to_string_lossy().to_string(),
        "-Model".into(),
        file.to_string(),
        "-Mode".into(),
        mode.to_string(),
        "-Port".into(),
        port.to_string(),
    ];
    spawn_detached_cmd(runner_id, &ps, &args, Some(root), port, file)
}

pub fn lemonade_list_models(
    client: &reqwest::blocking::Client,
    vram_mode_gb: u32,
) -> Result<Vec<LemonadeModelInfo>, String> {
    if !is_port_open("127.0.0.1", 13305) {
        return Ok(Vec::new());
    }
    let loaded = client
        .get("http://127.0.0.1:13305/api/v1/health")
        .send()
        .ok()
        .and_then(|r| r.json::<Value>().ok())
        .and_then(|v| v.get("model_loaded").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .map(|s| {
            s.strip_prefix("user.")
                .or_else(|| s.strip_prefix("extra."))
                .or_else(|| s.strip_prefix("builtin."))
                .unwrap_or(&s)
                .to_string()
        })
        .unwrap_or_default();

    let resp = client
        .get("http://127.0.0.1:13305/api/v1/models")
        .send()
        .map_err(|e| format!("lemonade models: {e}"))?;
    let body: Value = resp.json().map_err(|e| format!("lemonade json: {e}"))?;
    let mut out = Vec::new();
    if let Some(arr) = body.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            if item.get("downloaded").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            if let Some(recipe) = item.get("recipe").and_then(|v| v.as_str())
                && !recipe.is_empty()
                && !recipe.eq_ignore_ascii_case("llamacpp")
            {
                continue;
            }
            let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let mut sz = item.get("size").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if sz > 1_000_000.0 {
                sz /= 1_073_741_824.0;
            }
            let low = id.to_ascii_lowercase();
            let est = if sz > 0.0 {
                sz + (sz * 0.25).clamp(2.0, 12.0)
            } else if low.contains("flash-next") {
                92.0
            } else if low.contains("120b") || low.contains("123b") || low.contains("235b") {
                72.0
            } else {
                0.0
            };
            out.push(LemonadeModelInfo {
                id: id.to_string(),
                size_gb: (sz * 10.0).round() / 10.0,
                est_gb: (est * 10.0).round() / 10.0,
                fits_vram: fits_vram_mode(est, vram_mode_gb),
                loaded: !loaded.is_empty() && id.eq_ignore_ascii_case(&loaded),
            });
        }
    }
    Ok(out)
}

pub fn lemonade_load_model_async(model_name: String, backend: String, vram_mode_gb: u32) {
    std::thread::Builder::new()
        .name("hrpc-lemonade-load".into())
        .spawn(move || {
            let Ok(client) = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(900))
                .build()
            else {
                return;
            };
            let mut ctx = 32_768u64;
            if let Ok(resp) = client
                .get("http://127.0.0.1:13305/api/v1/models")
                .send()
                && let Ok(val) = resp.json::<Value>()
                && let Some(arr) = val.get("data").and_then(|v| v.as_array())
                && let Some(mi) = arr
                    .iter()
                    .find(|x| x.get("id").and_then(|s| s.as_str()) == Some(model_name.as_str()))
                && let Some(max_c) = mi.get("max_context_window").and_then(|v| v.as_u64())
            {
                ctx = max_c;
            }
            let low = model_name.to_ascii_lowercase();
            if low.contains("lfm2") {
                ctx = ctx.min(65_536);
            }
            let cap = if vram_mode_gb <= 64 { 131_072 } else { 262_144 };
            ctx = ctx.min(cap);
            if low.contains("inkling") && ctx < 65_536 {
                ctx = 131_072;
            }
            let _ = client.post("http://127.0.0.1:13305/api/v1/unload").send();
            let _ = client
                .post("http://127.0.0.1:13305/api/v1/load")
                .json(&json!({
                    "model_name": model_name,
                    "llamacpp_backend": backend,
                    "ctx_size": ctx,
                }))
                .send();
        })
        .ok();
}

/// Adopts live detached workloads persisted across an A/B slot swap.
pub fn adopt_live_workloads() -> Vec<ActiveWorkload> {
    let mut alive = Vec::new();
    for wl in load_workloads() {
        if is_pid_alive(wl.pid) || is_port_open("127.0.0.1", wl.port) {
            alive.push(wl);
        }
    }
    let _ = save_workloads(&alive);
    alive
}

/// Parses llama.cpp Prometheus `/metrics` output into structured throughput & KV metrics.
pub fn parse_llama_metrics(raw: &str) -> LlamaMetrics {
    let mut out = LlamaMetrics::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(metric) = parts.next() else {
            continue;
        };
        let Some(val_s) = parts.next() else {
            continue;
        };
        let Ok(val) = val_s.parse::<f64>() else {
            continue;
        };
        let name = metric.split('{').next().unwrap_or(metric);
        match name {
            "llamacpp:predicted_tokens_seconds" => out.predicted_tok_per_sec = Some(val),
            "llamacpp:prompt_tokens_seconds" => out.prompt_tok_per_sec = Some(val),
            "llamacpp:kv_cache_usage_ratio" => out.kv_cache_usage_ratio = Some(val),
            "llamacpp:kv_cache_tokens" => out.kv_cache_tokens = Some(val.max(0.0) as u64),
            "llamacpp:requests_processing" => out.requests_processing = Some(val.max(0.0) as u64),
            "llamacpp:requests_deferred" => out.requests_deferred = Some(val.max(0.0) as u64),
            _ => {}
        }
    }
    out
}

/// Parses llama.cpp / Gufo `/slots` JSON array into `(busy_slots, total_slots, samples)`.
/// Each sample is `(slot_id, id_task, n_decoded, is_processing)`.
pub fn parse_slots_json(raw: &str) -> Option<(u64, u64, Vec<(i64, i64, u64, bool)>)> {
    let arr: Vec<Value> = serde_json::from_str(raw).ok()?;
    let total = arr.len() as u64;
    let mut busy = 0u64;
    let mut samples = Vec::with_capacity(arr.len());
    for s in &arr {
        let id = s.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let task = s.get("id_task").and_then(|v| v.as_i64()).unwrap_or(-1);
        let is_proc = s
            .get("is_processing")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if is_proc {
            busy += 1;
        }
        let decoded = match s.get("next_token") {
            Some(Value::Array(items)) => items
                .first()
                .and_then(|o| o.get("n_decoded"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            Some(Value::Object(obj)) => obj
                .get("n_decoded")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            _ => 0,
        };
        samples.push((id, task, decoded, is_proc));
    }
    Some((busy, total, samples))
}

pub fn probe_runner(
    client: &reqwest::blocking::Client,
    runner: &RunnerManifest,
    managed: Option<&ActiveWorkload>,
    slot_tracker: &mut HashMap<(u16, i64), (i64, u64, Instant)>,
) -> RunnerTelemetry {
    let base = runner.base_url();
    let openai_compat = runner.is_openai_compat();
    let managed_pid = managed.filter(|w| is_pid_alive(w.pid)).map(|w| w.pid);

    if !is_port_open(&runner.host, runner.port) {
        return RunnerTelemetry {
            id: runner.id.clone(),
            name: runner.name.clone(),
            port: runner.port,
            endpoint_url: if openai_compat {
                runner.openai_base_url()
            } else {
                base
            },
            openai_compat,
            online: false,
            managed_pid,
            loaded_models: Vec::new(),
            metrics: LlamaMetrics::default(),
        };
    }

    let health_url = format!("{base}{}", runner.health_path);
    let online = client
        .get(&health_url)
        .send()
        .map(|r| r.status().is_success())
        .unwrap_or(false);

    let mut loaded_models = Vec::new();
    let mut metrics = LlamaMetrics::default();

    if online && openai_compat {
        let models_url = format!("{}/models", runner.openai_base_url());
        if let Ok(resp) = client.get(&models_url).send()
            && resp.status().is_success()
            && let Ok(val) = resp.json::<Value>()
            && let Some(data) = val.get("data").and_then(|v| v.as_array())
        {
            for m in data {
                if let Some(id) = m.get("id").and_then(|v| v.as_str()) {
                    loaded_models.push(id.to_string());
                }
            }
        }
        let metrics_url = format!("{base}/metrics");
        if let Ok(resp) = client.get(&metrics_url).send()
            && resp.status().is_success()
            && let Ok(txt) = resp.text()
        {
            metrics = parse_llama_metrics(&txt);
        }

        let slots_url = format!("{base}/slots");
        if let Ok(resp) = client.get(&slots_url).send()
            && resp.status().is_success()
            && let Ok(txt) = resp.text()
            && let Some((busy, total, samples)) = parse_slots_json(&txt)
        {
            metrics.busy_slots = Some(busy);
            metrics.total_slots = Some(total);
            let now = Instant::now();
            let mut rate = 0.0f64;
            for (slot_id, task_id, decoded, is_proc) in samples {
                let key = (runner.port, slot_id);
                if is_proc {
                    if let Some(&(prev_task, prev_dec, prev_t)) = slot_tracker.get(&key) {
                        let secs = now.duration_since(prev_t).as_secs_f64();
                        if prev_task == task_id && decoded >= prev_dec && secs > 0.2 {
                            rate += (decoded - prev_dec) as f64 / secs;
                        }
                    }
                    slot_tracker.insert(key, (task_id, decoded, now));
                } else {
                    slot_tracker.remove(&key);
                }
            }
            if busy > 0 {
                metrics.slot_tok_per_sec = Some((rate * 10.0).round() / 10.0);
            }
        }
    }

    RunnerTelemetry {
        id: runner.id.clone(),
        name: runner.name.clone(),
        port: runner.port,
        endpoint_url: if openai_compat {
            runner.openai_base_url()
        } else {
            base
        },
        openai_compat,
        online,
        managed_pid,
        loaded_models,
        metrics,
    }
}

pub fn tail_log(path: &str, max_lines: usize) -> Vec<String> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(64 * 1024);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = String::new();
    if f.read_to_string(&mut buf).is_err() {
        return Vec::new();
    }
    let lines: Vec<String> = buf.lines().map(|l| l.to_string()).collect();
    if lines.len() <= max_lines {
        lines
    } else {
        lines[lines.len() - max_lines..].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_llama_prometheus_metrics() {
        let sample = r#"
# HELP llamacpp:predicted_tokens_seconds Average token generation speed
llamacpp:predicted_tokens_seconds 68.42
llamacpp:prompt_tokens_seconds 1014.5
llamacpp:kv_cache_usage_ratio 0.125
llamacpp:kv_cache_tokens 16384
llamacpp:requests_processing 1
llamacpp:requests_deferred 0
"#;
        let m = parse_llama_metrics(sample);
        assert_eq!(m.predicted_tok_per_sec, Some(68.42));
        assert_eq!(m.prompt_tok_per_sec, Some(1014.5));
        assert_eq!(m.kv_cache_usage_ratio, Some(0.125));
        assert_eq!(m.kv_cache_tokens, Some(16384));
        assert_eq!(m.requests_processing, Some(1));
        assert_eq!(m.requests_deferred, Some(0));
    }

    #[test]
    fn current_pid_is_alive() {
        assert!(is_pid_alive(std::process::id()));
        assert!(!is_pid_alive(0));
    }

    #[test]
    fn parses_gufo_control_commands() {
        assert_eq!(
            parse_control_command("start"),
            Some(ControlCommand::StartGufo(None))
        );
        assert_eq!(
            parse_control_command("start|qwen4\n"),
            Some(ControlCommand::StartGufo(Some("qwen4".into())))
        );
        assert_eq!(
            parse_control_command("stop"),
            Some(ControlCommand::StopForLemonade)
        );
        assert_eq!(
            parse_control_command("halobox|model.gguf|mtp"),
            Some(ControlCommand::StartHalobox {
                file: "model.gguf".into(),
                mode: Some("mtp".into()),
            })
        );
        assert_eq!(
            parse_control_command("halobox|model.gguf"),
            Some(ControlCommand::StartHalobox {
                file: "model.gguf".into(),
                mode: None,
            })
        );
        assert_eq!(
            parse_control_command("pair"),
            Some(ControlCommand::StartPair)
        );
        assert_eq!(
            parse_control_command("restart-bridge"),
            Some(ControlCommand::RestartBridge)
        );
        assert_eq!(parse_control_command("restart-tray"), None);
        assert_eq!(parse_control_command(""), None);
    }

    #[test]
    fn parses_slots_json_array_and_object() {
        let raw = r#"[
            {"id":0,"id_task":7,"is_processing":true,"next_token":[{"n_decoded":42}]},
            {"id":1,"id_task":8,"is_processing":false,"next_token":{"n_decoded":0}}
        ]"#;
        let (busy, total, samples) = parse_slots_json(raw).unwrap();
        assert_eq!(busy, 1);
        assert_eq!(total, 2);
        assert_eq!(samples[0], (0, 7, 42, true));
        assert_eq!(samples[1], (1, 8, 0, false));
    }

    #[test]
    fn active_workload_json_round_trip() {
        let wl = ActiveWorkload {
            runner_id: "halobox".into(),
            pid: 4242,
            port: 8083,
            model: "Demo.gguf".into(),
            endpoint_url: "http://127.0.0.1:8083/v1".into(),
            backend_bin: "llama-server.exe".into(),
            log_path: "lmrunner-halobox.log".into(),
            started_at: "2026-12-30T00:00:00Z".into(),
        };
        let raw = serde_json::to_string(&wl).unwrap();
        let back: ActiveWorkload = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.pid, 4242);
        assert_eq!(back.port, 8083);
    }
}
