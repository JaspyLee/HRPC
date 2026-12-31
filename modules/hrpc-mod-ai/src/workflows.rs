//! ComfyUI workflow scanner & inspector (read-only zero-copy scan of `user/default/workflows` and `workflows`).

use crate::config::AiConfig;
use crate::models;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowSummary {
    pub rel_path: String,
    pub name: String,
    pub size_bytes: u64,
    pub modified_epoch_s: u64,
    pub node_count: usize,
    pub referenced_models: Vec<String>,
}

fn workflow_roots(cfg: &AiConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let comfy_root = if !cfg.comfy.root_dir.is_empty() {
        Some(PathBuf::from(&cfg.comfy.root_dir))
    } else if !cfg.data_dir.is_empty() {
        Some(Path::new(&cfg.data_dir).join("Packages/ComfyUI"))
    } else {
        None
    };
    if let Some(root) = comfy_root {
        let user_wf = root.join("user").join("default").join("workflows");
        if user_wf.is_dir() {
            roots.push(user_wf);
        }
        let top_wf = root.join("workflows");
        if top_wf.is_dir() {
            roots.push(top_wf);
        }
    }
    roots
}

fn extract_models_from_workflow(val: &Value) -> (usize, Vec<String>) {
    let mut models_found = BTreeSet::new();
    let mut node_count = 0usize;

    let mut scan_str = |s: &str| {
        let low = s.to_ascii_lowercase();
        if low.ends_with(".safetensors")
            || low.ends_with(".ckpt")
            || low.ends_with(".gguf")
            || low.ends_with(".pt")
            || low.ends_with(".pth")
        {
            let clean = s.replace('\\', "/");
            if let Some(base) = clean.rsplit('/').next()
                && !base.is_empty()
            {
                models_found.insert(base.to_string());
            }
        }
    };

    if let Some(nodes) = val.get("nodes").and_then(|v| v.as_array()) {
        node_count = nodes.len();
        for node in nodes {
            if let Some(widgets) = node.get("widgets_values").and_then(|v| v.as_array()) {
                for w in widgets {
                    if let Some(s) = w.as_str() {
                        scan_str(s);
                    } else if let Some(obj) = w.as_object() {
                        for v in obj.values() {
                            if let Some(s) = v.as_str() {
                                scan_str(s);
                            }
                        }
                    }
                }
            }
        }
    } else if let Some(obj) = val.as_object() {
        node_count = obj.len();
        for node in obj.values() {
            if let Some(inputs) = node.get("inputs").and_then(|v| v.as_object()) {
                for v in inputs.values() {
                    if let Some(s) = v.as_str() {
                        scan_str(s);
                    }
                }
            }
        }
    }

    (node_count, models_found.into_iter().collect())
}

pub fn list_workflows(cfg: &AiConfig) -> Vec<WorkflowSummary> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    for root in workflow_roots(cfg) {
        for entry in WalkDir::new(&root)
            .max_depth(4)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !seen.insert(rel_str.clone()) {
                continue;
            }
            let meta = fs::metadata(path).ok();
            let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified_epoch_s = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let (node_count, referenced_models) = fs::read_to_string(path)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .map(|v| extract_models_from_workflow(&v))
                .unwrap_or((0, Vec::new()));
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&rel_str)
                .to_string();
            out.push(WorkflowSummary {
                rel_path: rel_str,
                name,
                size_bytes,
                modified_epoch_s,
                node_count,
                referenced_models,
            });
        }
    }

    out.sort_by(|a, b| b.modified_epoch_s.cmp(&a.modified_epoch_s));
    out
}

pub fn read_workflow_content(cfg: &AiConfig, rel_path: &str) -> Result<Value, String> {
    for root in workflow_roots(cfg) {
        if let Ok(p) = models::resolve_safe_path(&root, rel_path)
            && p.is_file()
        {
            let raw = fs::read_to_string(&p).map_err(|e| format!("read workflow: {e}"))?;
            let parsed: Value =
                serde_json::from_str(&raw).map_err(|e| format!("parse workflow JSON: {e}"))?;
            let (node_count, referenced_models) = extract_models_from_workflow(&parsed);
            return Ok(json!({
                "rel_path": rel_path,
                "node_count": node_count,
                "referenced_models": referenced_models,
                "content": parsed,
            }));
        }
    }
    Err(format!("workflow '{rel_path}' not found"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_and_reads_comfy_workflows() {
        let base = std::env::temp_dir().join(format!("hrpc_wf_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let wf_dir = base.join("user/default/workflows");
        fs::create_dir_all(&wf_dir).unwrap();
        fs::write(
            wf_dir.join("flux_portrait.json"),
            r#"{"nodes":[{"id":1,"widgets_values":["flux1-dev.safetensors"]},{"id":2,"widgets_values":["loras\\hero_v2.safetensors"]}]}"#,
        )
        .unwrap();

        let mut cfg = AiConfig::default();
        cfg.comfy.root_dir = base.to_string_lossy().into_owned();

        let list = list_workflows(&cfg);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].node_count, 2);
        assert!(list[0].referenced_models.contains(&"flux1-dev.safetensors".to_string()));
        assert!(list[0].referenced_models.contains(&"hero_v2.safetensors".to_string()));

        let detail = read_workflow_content(&cfg, "flux_portrait.json").unwrap();
        assert_eq!(detail["node_count"], 2);
        assert!(read_workflow_content(&cfg, "../secret.json").is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
