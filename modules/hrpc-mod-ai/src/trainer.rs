//! Cross-platform zero-copy LoRA trainer supervisor (`sd-scripts`, `musubi`, `ai-toolkit`).

use crate::config::AiConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TrainerConfig {
    pub sd_scripts_dir: String,
    pub musubi_dir: String,
    pub ai_toolkit_dir: String,
    pub datasets_dir: String,
    pub output_dir: String,
    pub python_path: String,
    pub default_backend: String,
}

impl Default for TrainerConfig {
    fn default() -> Self {
        Self {
            sd_scripts_dir: String::new(),
            musubi_dir: String::new(),
            ai_toolkit_dir: String::new(),
            datasets_dir: String::new(),
            output_dir: String::new(),
            python_path: if cfg!(windows) {
                "python".into()
            } else {
                "python3".into()
            },
            default_backend: "sd-scripts".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainerJob {
    pub id: String,
    pub name: String,
    pub backend: String,
    pub base_model: String,
    pub dataset_dir: String,
    pub output_name: String,
    pub epochs: u32,
    pub lr: String,
    pub network_dim: u32,
    pub status: String,
    pub pid: Option<u32>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub log_file: Option<String>,
    pub output_file: Option<String>,
    pub error: Option<String>,
}

fn epoch_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cfg_path() -> PathBuf {
    hrpc_hal::config_dir().join("trainer_config.json")
}

fn jobs_path() -> PathBuf {
    hrpc_hal::config_dir().join("trainer_jobs.json")
}

pub fn load_trainer_config() -> TrainerConfig {
    fs::read_to_string(cfg_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_trainer_config(cfg: &TrainerConfig) -> Result<(), String> {
    let p = cfg_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(p, body).map_err(|e| e.to_string())
}

pub fn load_trainer_jobs() -> Vec<TrainerJob> {
    fs::read_to_string(jobs_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_trainer_jobs(jobs: &[TrainerJob]) -> Result<(), String> {
    let p = jobs_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(jobs).map_err(|e| e.to_string())?;
    fs::write(p, body).map_err(|e| e.to_string())
}

pub fn trainer_status(ai_cfg: &AiConfig) -> Value {
    let cfg = load_trainer_config();
    let jobs = load_trainer_jobs();
    let running = jobs.iter().filter(|j| j.status == "running").count();
    let detected = json!({
        "sd_scripts": !cfg.sd_scripts_dir.is_empty() && Path::new(&cfg.sd_scripts_dir).exists(),
        "musubi": !cfg.musubi_dir.is_empty() && Path::new(&cfg.musubi_dir).exists(),
        "ai_toolkit": !cfg.ai_toolkit_dir.is_empty() && Path::new(&cfg.ai_toolkit_dir).exists(),
    });
    json!({
        "config": cfg,
        "detected": detected,
        "jobs_count": jobs.len(),
        "running_count": running,
        "models_dir": ai_cfg.models_dir,
    })
}

pub fn start_trainer_job(params: &Value) -> Result<TrainerJob, String> {
    let cfg = load_trainer_config();
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("lora-job")
        .trim()
        .to_string();
    let backend = params
        .get("backend")
        .and_then(|v| v.as_str())
        .unwrap_or(&cfg.default_backend)
        .trim()
        .to_string();
    let base_model = params
        .get("base_model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let dataset_dir = params
        .get("dataset_dir")
        .and_then(|v| v.as_str())
        .unwrap_or(&cfg.datasets_dir)
        .trim()
        .to_string();
    let output_name = params
        .get("output_name")
        .and_then(|v| v.as_str())
        .unwrap_or(&name)
        .trim()
        .to_string();
    let epochs = params.get("epochs").and_then(|v| v.as_u64()).unwrap_or(10) as u32;
    let lr = params
        .get("lr")
        .and_then(|v| v.as_str())
        .unwrap_or("1e-4")
        .to_string();
    let network_dim = params
        .get("network_dim")
        .and_then(|v| v.as_u64())
        .unwrap_or(16) as u32;

    if base_model.is_empty() || dataset_dir.is_empty() {
        return Err("provide 'base_model' and 'dataset_dir'".into());
    }

    let (work_dir, script_rel) = match backend.as_str() {
        "musubi" => (cfg.musubi_dir.clone(), "hv_train_network.py"),
        "ai-toolkit" => (cfg.ai_toolkit_dir.clone(), "run.py"),
        _ => (cfg.sd_scripts_dir.clone(), "sdxl_train_network.py"),
    };
    if work_dir.is_empty() || !Path::new(&work_dir).exists() {
        return Err(format!(
            "trainer backend '{backend}' directory is not configured or missing"
        ));
    }
    let script_path = Path::new(&work_dir).join(script_rel);
    if !script_path.exists() {
        return Err(format!("trainer script not found: {}", script_path.display()));
    }

    let out_dir = if !cfg.output_dir.is_empty() {
        PathBuf::from(&cfg.output_dir)
    } else {
        hrpc_hal::data_dir().join("trainer_outputs")
    };
    let _ = fs::create_dir_all(&out_dir);

    let id = format!("trn_{}", epoch_s());
    let log_path = hrpc_hal::data_dir().join(format!("{id}.log"));
    let log_file = fs::File::create(&log_path).map_err(|e| format!("create log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| format!("clone log: {e}"))?;

    let mut cmd = Command::new(if cfg.python_path.is_empty() {
        "python"
    } else {
        &cfg.python_path
    });
    cmd.arg(&script_path)
        .arg("--pretrained_model_name_or_path")
        .arg(&base_model)
        .arg("--train_data_dir")
        .arg(&dataset_dir)
        .arg("--output_dir")
        .arg(&out_dir)
        .arg("--output_name")
        .arg(&output_name)
        .arg("--max_train_epochs")
        .arg(epochs.to_string())
        .arg("--learning_rate")
        .arg(&lr)
        .arg("--network_dim")
        .arg(network_dim.to_string())
        .current_dir(&work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    hrpc_hal::hide_console_command(&mut cmd);

    let child = cmd.spawn().map_err(|e| format!("spawn trainer: {e}"))?;
    let out_file = out_dir
        .join(format!("{output_name}.safetensors"))
        .to_string_lossy()
        .into_owned();

    let job = TrainerJob {
        id,
        name,
        backend,
        base_model,
        dataset_dir,
        output_name,
        epochs,
        lr,
        network_dim,
        status: "running".into(),
        pid: Some(child.id()),
        started_at: epoch_s(),
        finished_at: None,
        log_file: Some(log_path.to_string_lossy().into_owned()),
        output_file: Some(out_file),
        error: None,
    };

    let mut jobs = load_trainer_jobs();
    jobs.insert(0, job.clone());
    jobs.truncate(40);
    save_trainer_jobs(&jobs)?;
    Ok(job)
}

pub fn cancel_trainer_job(id: &str) -> Result<TrainerJob, String> {
    let mut jobs = load_trainer_jobs();
    let job = jobs
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("trainer job '{id}' not found"))?;
    if let Some(pid) = job.pid {
        #[cfg(windows)]
        {
            let mut cmd = Command::new("taskkill");
            cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
            hrpc_hal::hide_console_command(&mut cmd);
            let _ = cmd.output();
        }
        #[cfg(unix)]
        {
            let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).output();
        }
    }
    job.status = "cancelled".into();
    job.finished_at = Some(epoch_s());
    let cloned = job.clone();
    save_trainer_jobs(&jobs)?;
    Ok(cloned)
}

pub fn delete_trainer_job(id: &str) -> Result<bool, String> {
    let mut jobs = load_trainer_jobs();
    let before = jobs.len();
    jobs.retain(|j| j.id != id);
    if jobs.len() == before {
        return Ok(false);
    }
    save_trainer_jobs(&jobs)?;
    Ok(true)
}

pub fn promote_trainer_output(ai_cfg: &AiConfig, id: &str) -> Result<String, String> {
    if ai_cfg.models_dir.is_empty() {
        return Err("models_dir is not configured".into());
    }
    let jobs = load_trainer_jobs();
    let job = jobs
        .iter()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("trainer job '{id}' not found"))?;
    let src = job
        .output_file
        .as_deref()
        .map(Path::new)
        .filter(|p| p.exists())
        .ok_or_else(|| "trained .safetensors output file does not exist yet".to_string())?;
    let lora_dir = Path::new(&ai_cfg.models_dir).join("Lora");
    fs::create_dir_all(&lora_dir).map_err(|e| e.to_string())?;
    let fname = src
        .file_name()
        .ok_or_else(|| "invalid output filename".to_string())?;
    let dest = lora_dir.join(fname);
    fs::copy(src, &dest).map_err(|e| format!("copy trained LoRA: {e}"))?;
    Ok(dest.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trainer_config_and_jobs_roundtrip() {
        let base = std::env::temp_dir().join(format!("hrpc_trn_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let _guard = crate::test_env::ConfigDirGuard::new(&base);

        let cfg = TrainerConfig {
            sd_scripts_dir: "/tmp/sd-scripts".into(),
            default_backend: "sd-scripts".into(),
            ..Default::default()
        };
        save_trainer_config(&cfg).unwrap();
        let loaded = load_trainer_config();
        assert_eq!(loaded.sd_scripts_dir, "/tmp/sd-scripts");

        let job = TrainerJob {
            id: "trn_1".into(),
            name: "test".into(),
            backend: "sd-scripts".into(),
            base_model: "base.safetensors".into(),
            dataset_dir: "/tmp/ds".into(),
            output_name: "test_lora".into(),
            epochs: 5,
            lr: "1e-4".into(),
            network_dim: 16,
            status: "completed".into(),
            pid: None,
            started_at: 100,
            finished_at: Some(200),
            log_file: None,
            output_file: None,
            error: None,
        };
        save_trainer_jobs(&[job]).unwrap();
        assert_eq!(load_trainer_jobs().len(), 1);
        assert!(delete_trainer_job("trn_1").unwrap());
        assert_eq!(load_trainer_jobs().len(), 0);
        drop(_guard);
        let _ = fs::remove_dir_all(&base);
    }
}
