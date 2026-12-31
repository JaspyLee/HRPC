//! Cross-platform configuration types for `hrpc-mod-lmrunner`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RunnerManifest {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: String,
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub health_path: String,
    pub api_prefix: String,
    pub secondary_port: Option<u16>,
    pub capabilities: Vec<String>,
    pub models_dir: String,
    pub start_script: String,
}

impl Default for RunnerManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            kind: "openai".to_string(),
            enabled: true,
            host: "127.0.0.1".to_string(),
            port: 8080,
            health_path: "/health".to_string(),
            api_prefix: "/v1".to_string(),
            secondary_port: None,
            capabilities: Vec::new(),
            models_dir: String::new(),
            start_script: String::new(),
        }
    }
}

impl RunnerManifest {
    pub fn is_openai_compat(&self) -> bool {
        if self.kind.eq_ignore_ascii_case("comfyui") {
            return false;
        }
        self.capabilities
            .iter()
            .any(|c| c.eq_ignore_ascii_case("openai") || c.eq_ignore_ascii_case("openai_compat"))
            || self.api_prefix.contains("v1")
    }

    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    pub fn openai_base_url(&self) -> String {
        let prefix = self.api_prefix.trim();
        if prefix.is_empty() {
            self.base_url()
        } else {
            format!("{}/{}", self.base_url(), prefix.trim_start_matches('/'))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LmRunnerConfig {
    pub root_dir: String,
    pub model_dirs: Vec<String>,
    pub llama_server_bin: String,
    pub sidecar_dirs: Vec<String>,
    pub datasets_dir: String,
    pub preferred_trainer_peer: String,
    pub eco_fallback_peer: String,
    pub off_grid_offload: bool,
    pub runners: Vec<RunnerManifest>,
}

impl Default for LmRunnerConfig {
    fn default() -> Self {
        Self {
            root_dir: String::new(),
            model_dirs: Vec::new(),
            llama_server_bin: String::new(),
            sidecar_dirs: Vec::new(),
            datasets_dir: String::new(),
            preferred_trainer_peer: "pc-9800x3d-5070".to_string(),
            eco_fallback_peer: "mac-mini-m4".to_string(),
            off_grid_offload: true,
            runners: Vec::new(),
        }
    }
}

impl LmRunnerConfig {
    pub fn path() -> PathBuf {
        hrpc_hal::config_dir().join("lmrunner.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(cfg) = serde_json::from_str::<Self>(&raw)
        {
            return cfg;
        }
        Self::default()
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| format!("json: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &body).map_err(|e| format!("write tmp: {e}"))?;
        fs::rename(&tmp, path)
            .or_else(|_| fs::write(path, &body))
            .map_err(|e| format!("save: {e}"))
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }
}
