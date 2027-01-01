//! `fleet_doctor` — Self-Healing Watchdog & Drift Guard.
//!
//! Scans the live fleet for drift (duplicate peers, missing HTTPS Serve, version skew,
//! degraded modules, high idle power waste, pending advisors) and executes safe 1-click fixes.

use crate::ctx::{basic_descriptor, epoch_now, EcosystemContext};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorIssue {
    pub id: String,
    pub severity: String, // "info" | "warn" | "error"
    pub category: String,
    pub node: String,
    pub title: String,
    pub detail: String,
    pub fix_action: Option<String>,
    pub fix_params: Value,
    pub auto_safe: bool,
}

pub struct FleetDoctorModule {
    ctx: EcosystemContext,
    running: AtomicBool,
}

impl FleetDoctorModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            running: AtomicBool::new(false),
        })
    }

    pub fn diagnose(&self) -> Value {
        let mut issues = Vec::new();
        let all = self.ctx.all_peers();

        // 1. Detect duplicate case-insensitive peer names (e.g. "Player-2" offline vs "player-2" online).
        let mut by_name: BTreeMap<String, Vec<&hrpc_proto::PeerInfo>> = BTreeMap::new();
        for p in &all {
            by_name.entry(p.name.to_ascii_lowercase()).or_default().push(p);
        }
        for (lower, group) in by_name {
            if group.len() > 1 {
                let has_online = group.iter().any(|p| p.online);
                let offline_names: Vec<String> = group
                    .iter()
                    .filter(|p| !p.online)
                    .map(|p| p.name.clone())
                    .collect();
                if has_online && !offline_names.is_empty() {
                    issues.push(DoctorIssue {
                        id: format!("dup_peer:{lower}"),
                        severity: "warn".into(),
                        category: "duplicate_peer".into(),
                        node: offline_names.join(", "),
                        title: format!("Stale duplicate peer entry for '{lower}'"),
                        detail: format!(
                            "Offline entry ({}) shares a name with an online peer.",
                            offline_names.join(", ")
                        ),
                        fix_action: Some("prune_duplicate_peer".into()),
                        fix_params: json!({ "name": lower }),
                        auto_safe: true,
                    });
                }
            }
        }

        // 2. Consensus SHA across online peers.
        let mut sha_counts: BTreeMap<String, usize> = BTreeMap::new();
        for p in self.ctx.online_peers() {
            if let Some(ref u) = p.update
                && !u.git_sha.is_empty()
            {
                *sha_counts.entry(u.git_sha.clone()).or_insert(0) += 1;
            }
        }
        let majority_sha = sha_counts
            .into_iter()
            .max_by_key(|(_, c)| *c)
            .map(|(s, _)| s);

        for p in self.ctx.online_peers() {
            // Missing Tailscale HTTPS Serve on 7472.
            if !p.serve_routes.contains_key(&7472) {
                issues.push(DoctorIssue {
                    id: format!("no_https:{}", p.name),
                    severity: "info".into(),
                    category: "missing_https_serve".into(),
                    node: p.name.clone(),
                    title: format!("{} is HTTP-only on :7472", p.name),
                    detail: "Run `sudo tailscale serve --bg --https=443 http://127.0.0.1:7472` on this node for trusted HTTPS MagicDNS.".into(),
                    fix_action: None,
                    fix_params: json!({}),
                    auto_safe: false,
                });
            }
            // Version skew.
            if let (Some(maj), Some(upd)) = (&majority_sha, &p.update)
                && !upd.git_sha.is_empty()
                && upd.git_sha != *maj
            {
                issues.push(DoctorIssue {
                    id: format!("skew:{}", p.name),
                    severity: "warn".into(),
                    category: "version_skew".into(),
                    node: p.name.clone(),
                    title: format!("{} is on {} (fleet majority {})", p.name, upd.git_sha, maj),
                    detail: "Trigger a fleet update check/rollout to align versions.".into(),
                    fix_action: Some("check_updates".into()),
                    fix_params: json!({ "target": p.name }),
                    auto_safe: true,
                });
            }
            // Degraded modules.
            for m in &p.modules {
                if m.state == ModuleState::Degraded {
                    issues.push(DoctorIssue {
                        id: format!("deg:{}:{}", p.name, m.id),
                        severity: "error".into(),
                        category: "degraded_module".into(),
                        node: p.name.clone(),
                        title: format!("Module '{}' degraded on {}", m.id, p.name),
                        detail: m.last_error.clone().unwrap_or_else(|| "degraded state".into()),
                        fix_action: Some("restart_module".into()),
                        fix_params: json!({ "target": p.name, "id": m.id }),
                        auto_safe: true,
                    });
                }
            }
        }

        // Local degraded modules.
        for m in self.ctx.modules.list_statuses() {
            if m.state == ModuleState::Degraded {
                issues.push(DoctorIssue {
                    id: format!("deg:local:{}", m.id),
                    severity: "error".into(),
                    category: "degraded_module".into(),
                    node: self.ctx.hostname.clone(),
                    title: format!("Local module '{}' degraded", m.id),
                    detail: m.last_error.clone().unwrap_or_else(|| "degraded state".into()),
                    fix_action: Some("restart_module".into()),
                    fix_params: json!({ "target": "local", "id": m.id }),
                    auto_safe: true,
                });
            }
        }

        // 3. Offline catch-up reminders.
        for p in all.iter().filter(|p| !p.online) {
            issues.push(DoctorIssue {
                id: format!("offline:{}", p.name),
                severity: "info".into(),
                category: "offline_catchup".into(),
                node: p.name.clone(),
                title: format!("{} is offline", p.name),
                detail: "Will self-sync and auto-clean legacy caches upon reconnecting and updating.".into(),
                fix_action: None,
                fix_params: json!({}),
                auto_safe: false,
            });
        }

        let err_count = issues.iter().filter(|i| i.severity == "error").count();
        let warn_count = issues.iter().filter(|i| i.severity == "warn").count();
        let score = (100i32 - (err_count as i32 * 25) - (warn_count as i32 * 10)).clamp(0, 100);

        json!({
            "ok": true,
            "ts_epoch_s": epoch_now(),
            "health_score": score,
            "majority_sha": majority_sha,
            "error_count": err_count,
            "warn_count": warn_count,
            "issue_count": issues.len(),
            "issues": issues,
        })
    }
}

impl HrpcModule for FleetDoctorModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "fleet_doctor",
            "Fleet Doctor",
            "Detects duplicate peers, missing HTTPS Serve, version skew, and degraded modules with safe fixes.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["fleet_doctor".into(), "diagnostics".into(), "self_heal".into()]
    }

    fn state(&self) -> ModuleState {
        if self.running.load(Ordering::Relaxed) {
            ModuleState::Active
        } else {
            ModuleState::Stopped
        }
    }

    fn start(&self, _role: SlotRole) -> Result<(), String> {
        self.running.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn handle_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "fleet_doctor.status" | "fleet_doctor.diagnose" => Ok(self.diagnose()),
            "fleet_doctor.heal" => {
                let action = params
                    .get("action")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'action'")?;
                match action {
                    "prune_duplicate_peer" => {
                        let name = params
                            .get("name")
                            .and_then(|v| v.as_str())
                            .ok_or("missing 'name'")?
                            .to_ascii_lowercase();
                        let mut guard = self.ctx.peers.write();
                        let has_online = guard.iter().any(|p| p.online && p.name.to_ascii_lowercase() == name);
                        let before = guard.len();
                        if has_online {
                            guard.retain(|p| p.online || p.name.to_ascii_lowercase() != name);
                        }
                        let removed = before - guard.len();
                        Ok(json!({ "ok": true, "action": action, "removed": removed }))
                    }
                    "restart_module" => {
                        let target = params.get("target").and_then(|v| v.as_str()).unwrap_or("local");
                        let id = params.get("id").and_then(|v| v.as_str()).ok_or("missing 'id'")?;
                        let r = self.ctx.call_target(
                            target,
                            "modules.toggle",
                            json!({ "id": id, "action": "restart" }),
                            4000,
                        )?;
                        Ok(json!({ "ok": true, "action": action, "result": r }))
                    }
                    "free_idle_vram" => {
                        let target = params.get("target").and_then(|v| v.as_str()).unwrap_or("local");
                        let r = self.ctx.call_target(target, "ai.comfy_free", json!({}), 4000)?;
                        Ok(json!({ "ok": true, "action": action, "result": r }))
                    }
                    "check_updates" => {
                        let target = params.get("target").and_then(|v| v.as_str()).unwrap_or("local");
                        let r = self.ctx.call_target(target, "update.check", json!({}), 6000)?;
                        Ok(json!({ "ok": true, "action": action, "result": r }))
                    }
                    "check_advisors" => {
                        let mut checked = Vec::new();
                        for id in ["asus_updates", "nvidia_updates", "lvfs_updates", "bazzite_updates", "macos_updates"] {
                            if self.ctx.local_has_module(id)
                                && self.ctx.call_local(&format!("{id}.check"), json!({ "force": true })).is_ok()
                            {
                                checked.push(id);
                            }
                        }
                        Ok(json!({ "ok": true, "action": action, "checked": checked }))
                    }
                    _ => Err(format!("unknown heal action '{action}'")),
                }
            }
            "fleet_doctor.configure" => Ok(json!({ "ok": true, "note": "Fleet Doctor uses live fleet signals." })),
            _ => Err(format!("unknown fleet_doctor method: {method}")),
        }
    }
}
