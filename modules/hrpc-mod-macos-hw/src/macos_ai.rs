//! Lightweight macOS MLX + Apple Foundation Models bridge (`macos_ai`).
//!
//! Zero extra Cargo dependencies: communicates with `hrpc_mlx_server.py` (`127.0.0.1:18080`)
//! and the native Swift CLI `hrpc-apple-fm` via `/usr/bin/curl` and stdin/stdout JSON.
//! Dynamically advertises `"openai_compat"` capability ONLY when `:18080/health` responds.

use serde_json::{Value, json};

pub const DEFAULT_MLX_PORT: u16 = 18080;
pub const DEFAULT_MLX_ALIAS: &str = "qwen4b";
pub const DEFAULT_BASE_DIR: &str = "/Volumes/External/hrpc";

pub fn resolve_mlx_model_alias(name: Option<&str>) -> String {
    let raw = name.unwrap_or(DEFAULT_MLX_ALIAS).trim();
    match raw.to_ascii_lowercase().as_str() {
        "" | "qwen4b" | "default" => {
            "CrabMeatPot/Huihui-Qwen3.5-4B-abliterated-4bit-mlx".to_string()
        }
        "gemma4" | "gemma" => "McG-221/gemma-4-E4B-it-heretic-mlx-4Bit".to_string(),
        "qwen9b" => "mlx-community/Qwen3.5-9B-MLX-4bit".to_string(),
        other => other.to_string(),
    }
}

pub fn build_apple_fm_payload(
    mode: &str,
    prompt: &str,
    target_lang: Option<&str>,
    max_chars: Option<usize>,
) -> Value {
    let mut obj = json!({
        "mode": mode,
        "prompt": prompt,
        "max_chars": max_chars.unwrap_or(195),
    });
    if let Some(lang) = target_lang.map(str::trim).filter(|s| !s.is_empty()) {
        obj["target_lang"] = json!(lang);
    }
    obj
}

#[cfg(target_os = "macos")]
pub fn make_macos_ai_module() -> std::sync::Arc<dyn hrpc_core::HrpcModule> {
    use hrpc_core::HrpcModule;
    use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
    use parking_lot::Mutex;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MacAiModule {
        running: AtomicBool,
        role: Mutex<SlotRole>,
        child: Mutex<Option<Child>>,
        last_error: Mutex<Option<String>>,
    }

    impl MacAiModule {
        fn base_dir() -> PathBuf {
            PathBuf::from(DEFAULT_BASE_DIR)
        }
        fn venv_python() -> PathBuf {
            Self::base_dir().join("mlx-venv/bin/python3")
        }
        fn server_script() -> PathBuf {
            Self::base_dir().join("bin/hrpc_mlx_server.py")
        }
        fn apple_fm_bin() -> PathBuf {
            Self::base_dir().join("bin/hrpc-apple-fm")
        }
        fn hf_cache_dir() -> PathBuf {
            Self::base_dir().join("hf_cache")
        }

        fn cached_models() -> Vec<String> {
            let hub = Self::hf_cache_dir().join("hub");
            let mut out = Vec::new();
            if let Ok(entries) = fs::read_dir(hub) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if let Some(rest) = name.strip_prefix("models--") {
                        out.push(rest.replace("--", "/"));
                    }
                }
            }
            out.sort();
            out
        }

        fn curl_get(url: &str, timeout_secs: u64) -> Result<String, String> {
            let out = Command::new("/usr/bin/curl")
                .args(["-fsS", "--max-time", &timeout_secs.to_string(), url])
                .output()
                .map_err(|e| format!("curl exec: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "curl failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        }

        fn curl_post_json(url: &str, payload: &Value, timeout_secs: u64) -> Result<Value, String> {
            let mut child = Command::new("/usr/bin/curl")
                .args([
                    "-fsS",
                    "--max-time",
                    &timeout_secs.to_string(),
                    "-H",
                    "Content-Type: application/json",
                    "-X",
                    "POST",
                    "--data-binary",
                    "@-",
                    url,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("curl spawn: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                let raw = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
                let _ = stdin.write_all(&raw);
            }
            let out = child
                .wait_with_output()
                .map_err(|e| format!("curl wait: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "curl POST failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            serde_json::from_slice(&out.stdout).map_err(|e| format!("parse JSON: {e}"))
        }

        fn health_json() -> Option<Value> {
            let url = format!("http://127.0.0.1:{DEFAULT_MLX_PORT}/health");
            let raw = Self::curl_get(&url, 1).ok()?;
            serde_json::from_str(&raw).ok()
        }

        fn run_apple_fm(payload: &Value) -> Result<Value, String> {
            let bin = Self::apple_fm_bin();
            if !bin.is_file() {
                return Err(format!(
                    "Apple FM helper not installed at {}",
                    bin.display()
                ));
            }
            let mut child = Command::new(&bin)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("spawn hrpc-apple-fm: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                let raw = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
                let _ = stdin.write_all(&raw);
            }
            let out = child
                .wait_with_output()
                .map_err(|e| format!("wait hrpc-apple-fm: {e}"))?;
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            serde_json::from_str(&stdout).map_err(|_| {
                format!(
                    "hrpc-apple-fm failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )
            })
        }

        fn status_json(&self) -> Value {
            let health = Self::health_json();
            let server_running = health
                .as_ref()
                .and_then(|v| v.get("ok").and_then(|b| b.as_bool()))
                .unwrap_or(false);
            let active_model = health
                .as_ref()
                .and_then(|v| v.get("active_model").and_then(|s| s.as_str()))
                .map(str::to_string);
            let loaded = health
                .as_ref()
                .and_then(|v| v.get("loaded").and_then(|b| b.as_bool()))
                .unwrap_or(false);
            json!({
                "ok": true,
                "base_dir": DEFAULT_BASE_DIR,
                "venv_installed": Self::venv_python().is_file(),
                "mlx_server_script": Self::server_script().is_file(),
                "apple_fm_installed": Self::apple_fm_bin().is_file(),
                "mlx_port": DEFAULT_MLX_PORT,
                "server_running": server_running,
                "model_loaded": loaded,
                "active_model": active_model,
                "cached_models": Self::cached_models(),
                "aliases": {
                    "qwen4b": resolve_mlx_model_alias(Some("qwen4b")),
                    "gemma4": resolve_mlx_model_alias(Some("gemma4")),
                    "qwen9b": resolve_mlx_model_alias(Some("qwen9b")),
                },
                "last_error": self.last_error.lock().clone(),
            })
        }
    }

    impl HrpcModule for MacAiModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: "macos_ai".into(),
                name: "macOS MLX & Apple FM".into(),
                category: "AI / Models".into(),
                version: "0.1.0".into(),
                description: "On-demand Apple Silicon MLX server (budget-forced KV-cache thinking + idle unload) and zero-RAM Apple Foundation Models CLI.".into(),
                exclusive_hardware: false,
            }
        }

        fn capabilities(&self) -> Vec<String> {
            let mut caps = vec!["macos_ai".into(), "mlx_runner".into(), "apple_fm".into()];
            if Self::health_json().is_some() {
                caps.push("openai_compat".into());
            }
            caps
        }

        fn state(&self) -> ModuleState {
            if !self.running.load(Ordering::Relaxed) {
                return ModuleState::Stopped;
            }
            if *self.role.lock() == SlotRole::Active {
                ModuleState::Active
            } else {
                ModuleState::Standby
            }
        }

        fn start(&self, role: SlotRole) -> Result<(), String> {
            *self.role.lock() = role;
            self.running.store(true, Ordering::Relaxed);
            Ok(())
        }

        fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::Relaxed);
            if let Some(mut ch) = self.child.lock().take() {
                let _ = ch.kill();
            }
            Ok(())
        }

        fn acquire_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Active;
            Ok(())
        }

        fn yield_exclusive(&self) -> Result<(), String> {
            *self.role.lock() = SlotRole::Standby;
            Ok(())
        }

        fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "macos_ai.status" => Ok(self.status_json()),
                "macos_ai.start" => {
                    if Self::health_json().is_some() {
                        return Ok(self.status_json());
                    }
                    let py = Self::venv_python();
                    let script = Self::server_script();
                    if !py.is_file() || !script.is_file() {
                        return Err(format!(
                            "missing MLX runtime ({} / {})",
                            py.display(),
                            script.display()
                        ));
                    }
                    let model = resolve_mlx_model_alias(
                        params.get("model").and_then(|v| v.as_str()),
                    );
                    let child = Command::new(&py)
                        .arg(&script)
                        .env("HF_HOME", Self::hf_cache_dir())
                        .env("HRPC_MLX_MODEL", model)
                        .env("HRPC_MLX_PORT", DEFAULT_MLX_PORT.to_string())
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(|e| format!("spawn hrpc_mlx_server.py: {e}"))?;
                    let pid = child.id();
                    *self.child.lock() = Some(child);
                    *self.last_error.lock() = None;
                    Ok(json!({ "ok": true, "started_pid": pid, "port": DEFAULT_MLX_PORT }))
                }
                "macos_ai.stop" => {
                    let _ = Self::curl_post_json(
                        &format!("http://127.0.0.1:{DEFAULT_MLX_PORT}/unload"),
                        &json!({}),
                        3,
                    );
                    let killed = if let Some(mut ch) = self.child.lock().take() {
                        let _ = ch.kill();
                        true
                    } else {
                        false
                    };
                    Ok(json!({ "ok": true, "stopped": killed }))
                }
                "macos_ai.apple_fm" => {
                    let mode = params
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("ask");
                    let prompt = params
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing prompt".to_string())?;
                    let target_lang = params.get("target_lang").and_then(|v| v.as_str());
                    let max_chars = params
                        .get("max_chars")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize);
                    let req = build_apple_fm_payload(mode, prompt, target_lang, max_chars);
                    Self::run_apple_fm(&req)
                }
                "macos_ai.summarize_kb" => {
                    let tier = params
                        .get("tier")
                        .and_then(|v| v.as_str())
                        .unwrap_or("standard");
                    let topics = params
                        .get("topics")
                        .and_then(|v| v.as_str())
                        .unwrap_or("all");
                    let engine = params
                        .get("engine")
                        .and_then(|v| v.as_str())
                        .unwrap_or("mlx");
                    let kb_url = format!(
                        "http://127.0.0.1:7472/hrpc/v1/kb.txt?tier={tier}&topics={topics}"
                    );
                    let kb_txt = Self::curl_get(&kb_url, 4)?;
                    if engine.eq_ignore_ascii_case("apple_fm") {
                        let req = build_apple_fm_payload(
                            "brief",
                            &kb_txt,
                            None,
                            params
                                .get("max_chars")
                                .and_then(|v| v.as_u64())
                                .map(|n| n as usize),
                        );
                        return Self::run_apple_fm(&req);
                    }
                    let model = resolve_mlx_model_alias(
                        params.get("model").and_then(|v| v.as_str()),
                    );
                    let prompt = params
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Give a crisp 4-bullet cross-fleet health summary and flag any anomalies or pending updates.");
                    let payload = json!({
                        "model": model,
                        "max_tokens": params.get("max_tokens").and_then(|v| v.as_u64()).unwrap_or(256),
                        "messages": [
                            { "role": "system", "content": "You summarize HRPC live fleet telemetry. Preserve exact key=value numbers and units." },
                            { "role": "user", "content": format!("{kb_txt}\n\nTask: {prompt}") }
                        ]
                    });
                    Self::curl_post_json(
                        &format!("http://127.0.0.1:{DEFAULT_MLX_PORT}/v1/chat/completions"),
                        &payload,
                        90,
                    )
                }
                _ => Err(format!("unknown method '{method}'")),
            }
        }
    }

    std::sync::Arc::new(MacAiModule {
        running: AtomicBool::new(false),
        role: Mutex::new(SlotRole::Standby),
        child: Mutex::new(None),
        last_error: Mutex::new(None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_mlx_aliases_and_apple_fm_payload() {
        assert_eq!(
            resolve_mlx_model_alias(Some("qwen4b")),
            "CrabMeatPot/Huihui-Qwen3.5-4B-abliterated-4bit-mlx"
        );
        assert_eq!(
            resolve_mlx_model_alias(Some("gemma4")),
            "McG-221/gemma-4-E4B-it-heretic-mlx-4Bit"
        );
        assert_eq!(
            resolve_mlx_model_alias(Some("qwen9b")),
            "mlx-community/Qwen3.5-9B-MLX-4bit"
        );
        assert_eq!(
            resolve_mlx_model_alias(Some("custom/repo")),
            "custom/repo"
        );
        let p = build_apple_fm_payload("translate", "hello", Some("English"), Some(240));
        assert_eq!(p["mode"], "translate");
        assert_eq!(p["target_lang"], "English");
        assert_eq!(p["max_chars"], 240);
    }
}
