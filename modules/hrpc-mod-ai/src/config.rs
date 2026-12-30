//! Generic configuration for `hrpc-mod-ai` (zero hardcoded personal paths or API keys).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Direct, zero-copy slot configuration for an existing ComfyUI installation
/// (Stability Matrix package, standalone clone, Portable build, or Linux/macOS venv).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComfySlotConfig {
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub python_exe: String,
    #[serde(default)]
    pub launch_args: Vec<String>,
    #[serde(default)]
    pub extra_model_paths: String,
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfig {
    #[serde(default)]
    pub data_dir: String,
    #[serde(default)]
    pub models_dir: String,
    #[serde(default)]
    pub images_dir: String,
    #[serde(default = "default_comfy_url")]
    pub comfy_url: String,
    #[serde(default)]
    pub civitai_api_key: String,
    #[serde(default = "default_true")]
    pub auto_file_downloads: bool,
    #[serde(default)]
    pub comfy: ComfySlotConfig,
}

fn default_comfy_url() -> String {
    "http://127.0.0.1:8188".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for AiConfig {
    fn default() -> Self {
        let env_data = std::env::var("HRPC_AI_DATA_DIR").unwrap_or_default();
        let models_dir = if !env_data.is_empty() {
            PathBuf::from(&env_data)
                .join("Models")
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        };
        let images_dir = if !env_data.is_empty() {
            PathBuf::from(&env_data)
                .join("Images")
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        };
        Self {
            data_dir: env_data,
            models_dir,
            images_dir,
            comfy_url: default_comfy_url(),
            civitai_api_key: String::new(),
            auto_file_downloads: true,
            comfy: ComfySlotConfig::default(),
        }
    }
}

impl AiConfig {
    pub fn path() -> PathBuf {
        hrpc_hal::config_dir().join("ai_config.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(mut cfg) = serde_json::from_str::<AiConfig>(raw.trim_start_matches('\u{FEFF}'))
        {
            if !cfg.data_dir.is_empty() && cfg.models_dir.is_empty() {
                cfg.models_dir = PathBuf::from(&cfg.data_dir)
                    .join("Models")
                    .to_string_lossy()
                    .into_owned();
            }
            if !cfg.data_dir.is_empty() && cfg.images_dir.is_empty() {
                cfg.images_dir = PathBuf::from(&cfg.data_dir)
                    .join("Images")
                    .to_string_lossy()
                    .into_owned();
            }
            return cfg;
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&p, json).map_err(|e| e.to_string())
    }
}
