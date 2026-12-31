//! Detached inference process lifecycle, slot-swap adoption, and live llama.cpp telemetry.

use crate::config::RunnerManifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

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

pub fn state_file_path() -> PathBuf {
    hrpc_hal::data_dir().join("state").join("lmrunner_workloads.json")
}

pub fn log_file_path(runner_id: &str) -> PathBuf {
    let safe: String = runner_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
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
        Path::new(&format!("/proc/{pid}")).exists()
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

/// Spawns an inference server detached so it survives `hrpcd` dual-slot A/B hot-swaps.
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
    let log_path = log_file_path(runner_id);
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir logs: {e}"))?;
    }
    let out_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("open log: {e}"))?;
    let err_file = out_file.try_clone().map_err(|e| format!("clone log: {e}"))?;

    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));
    if let Some(dir) = cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                unsafe extern "C" {
                    fn setsid() -> i32;
                }
                let _ = setsid();
                Ok(())
            });
        }
    }

    let child = cmd.spawn().map_err(|e| format!("spawn detached backend: {e}"))?;
    let wl = ActiveWorkload {
        runner_id: runner_id.to_string(),
        pid: child.id(),
        port,
        model: model.to_string(),
        endpoint_url: format!("http://127.0.0.1:{port}/v1"),
        backend_bin: bin.to_string_lossy().to_string(),
        log_path: log_path.to_string_lossy().to_string(),
        started_at: chrono::Utc::now().to_rfc3339(),
    };
    // Drop `Child` without killing so the detached backend survives daemon cutovers.
    drop(child);
    Ok(wl)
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

pub fn probe_runner(
    client: &reqwest::blocking::Client,
    runner: &RunnerManifest,
    managed: Option<&ActiveWorkload>,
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
