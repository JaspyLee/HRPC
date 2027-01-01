//! Generic compute resource arbiter (`ComputeArbiter`) and storage guard module.
//! Coordinates unified/system RAM reservations across detached AI/media workers
//! (`AlwaysOnTiny` vs `ExclusiveHeavy`) and survives `hrpcd` A/B slot hot-swaps via
//! atomic lease persistence + OS PID adoption.

use crate::{HrpcConfig, HrpcModule};
use hrpc_hal::ExternalStorageLayout;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeTier {
    AlwaysOnTiny,
    ExclusiveHeavy,
}

impl ComputeTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysOnTiny => "always_on_tiny",
            Self::ExclusiveHeavy => "exclusive_heavy",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always_on_tiny" | "tiny" => Some(Self::AlwaysOnTiny),
            "exclusive_heavy" | "heavy" | "exclusive" => Some(Self::ExclusiveHeavy),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeConfig {
    pub max_compute_ram_mb: u64,
    pub tiny_pool_mb: u64,
    pub default_idle_unload_secs: u64,
    pub storage_root: Option<PathBuf>,
    pub min_free_disk_gb: u64,
    pub scratch_ttl_secs: u64,
    pub leases_path: Option<PathBuf>,
}

impl Default for ComputeConfig {
    fn default() -> Self {
        let max_compute_ram_mb = if cfg!(target_os = "macos") {
            9216
        } else {
            8192
        };
        Self {
            max_compute_ram_mb,
            tiny_pool_mb: 1536,
            default_idle_unload_secs: 600,
            storage_root: None,
            min_free_disk_gb: 15,
            scratch_ttl_secs: 259_200,
            leases_path: Some(hrpc_hal::data_dir().join("compute_leases.json")),
        }
    }
}

impl ComputeConfig {
    pub fn from_hrpc_config(cfg: &HrpcConfig) -> Self {
        let mut out = Self::default();
        if let Some(v) = cfg.module_u64("compute", "max_compute_ram_mb") {
            out.max_compute_ram_mb = v.max(512);
        }
        if let Some(v) = cfg.module_u64("compute", "tiny_pool_mb") {
            out.tiny_pool_mb = v.min(out.max_compute_ram_mb);
        }
        if let Some(v) = cfg.module_u64("compute", "default_idle_unload_secs") {
            out.default_idle_unload_secs = v;
        }
        if let Some(s) = cfg.module_str("compute", "storage_root") {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.storage_root = Some(PathBuf::from(trimmed));
            }
        }
        if let Some(v) = cfg.module_u64("compute", "min_free_disk_gb") {
            out.min_free_disk_gb = v;
        }
        if let Some(v) = cfg.module_u64("compute", "scratch_ttl_secs") {
            out.scratch_ttl_secs = v;
        }
        out
    }

    pub fn storage_layout(&self) -> Option<ExternalStorageLayout> {
        self.storage_root.as_ref().map(|root| {
            ExternalStorageLayout::new(root, self.min_free_disk_gb, self.scratch_ttl_secs)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComputeLease {
    pub id: String,
    pub owner_module: String,
    pub tier: ComputeTier,
    pub reserved_mb: u64,
    pub pid: Option<u32>,
    pub binary_hash: Option<String>,
    pub idle_unload_secs: u64,
    pub acquired_at_epoch_s: i64,
    pub last_request_at_epoch_s: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeLeaseRequest {
    pub id: String,
    pub owner_module: String,
    pub tier: ComputeTier,
    pub reserved_mb: u64,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub binary_hash: Option<String>,
    #[serde(default)]
    pub idle_unload_secs: Option<u64>,
}

fn now_epoch_s() -> i64 {
    chrono::Utc::now().timestamp()
}

pub struct ComputeArbiter {
    cfg: ComputeConfig,
    leases: Mutex<BTreeMap<String, ComputeLease>>,
    quiet_until: Mutex<Option<(i64, String)>>,
}

impl ComputeArbiter {
    pub fn new(cfg: ComputeConfig) -> Self {
        let mut loaded: BTreeMap<String, ComputeLease> = cfg
            .leases_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, ComputeLease>>(&raw).ok())
            .unwrap_or_default();

        // Adopt only leases whose detached PID is still alive (or PID-less internal leases).
        loaded.retain(|_, lease| match lease.pid {
            Some(pid) => hrpc_hal::is_pid_alive(pid),
            None => true,
        });

        let arbiter = Self {
            cfg,
            leases: Mutex::new(loaded),
            quiet_until: Mutex::new(None),
        };
        arbiter.persist_locked(&arbiter.leases.lock());
        arbiter
    }

    pub fn config(&self) -> &ComputeConfig {
        &self.cfg
    }

    fn persist_locked(&self, map: &BTreeMap<String, ComputeLease>) {
        let Some(ref path) = self.cfg.leases_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Ok(json) = serde_json::to_string_pretty(map) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    fn reap_stale_locked(&self, map: &mut BTreeMap<String, ComputeLease>, now: i64) -> Vec<String> {
        let mut removed = Vec::new();
        map.retain(|id, lease| {
            let pid_dead = lease.pid.is_some_and(|p| !hrpc_hal::is_pid_alive(p));
            let ttl_expired = lease.idle_unload_secs > 0
                && now.saturating_sub(lease.last_request_at_epoch_s)
                    >= lease.idle_unload_secs as i64;
            if pid_dead || ttl_expired {
                removed.push(id.clone());
                false
            } else {
                true
            }
        });
        removed
    }

    pub fn acquire(&self, req: ComputeLeaseRequest) -> Result<ComputeLease, String> {
        let id = req.id.trim();
        if id.is_empty() {
            return Err("lease id must not be empty".into());
        }
        let now = now_epoch_s();
        let mut map = self.leases.lock();
        let _ = self.reap_stale_locked(&mut map, now);

        if let Some(pid) = req.pid
            && !hrpc_hal::is_pid_alive(pid)
        {
            return Err(format!("cannot acquire compute lease '{id}': pid {pid} is not alive"));
        }

        // Idempotent refresh if same lease id is already held.
        if let Some(existing) = map.get(id).cloned() {
            let other_total: u64 = map
                .iter()
                .filter(|(k, _)| k.as_str() != id)
                .map(|(_, l)| l.reserved_mb)
                .sum();
            let other_tiny: u64 = map
                .iter()
                .filter(|(k, l)| k.as_str() != id && l.tier == ComputeTier::AlwaysOnTiny)
                .map(|(_, l)| l.reserved_mb)
                .sum();
            if req.tier == ComputeTier::AlwaysOnTiny
                && other_tiny.saturating_add(req.reserved_mb) > self.cfg.tiny_pool_mb
            {
                return Err(format!(
                    "tiny pool limit exceeded: {} + {} > {} MB",
                    other_tiny, req.reserved_mb, self.cfg.tiny_pool_mb
                ));
            }
            if other_total.saturating_add(req.reserved_mb) > self.cfg.max_compute_ram_mb {
                return Err(format!(
                    "compute RAM ceiling exceeded: {} + {} > {} MB",
                    other_total, req.reserved_mb, self.cfg.max_compute_ram_mb
                ));
            }
            let updated = ComputeLease {
                id: id.to_string(),
                owner_module: req.owner_module,
                tier: req.tier,
                reserved_mb: req.reserved_mb,
                pid: req.pid,
                binary_hash: req.binary_hash,
                idle_unload_secs: req
                    .idle_unload_secs
                    .unwrap_or(self.cfg.default_idle_unload_secs),
                acquired_at_epoch_s: existing.acquired_at_epoch_s,
                last_request_at_epoch_s: now,
            };
            map.insert(id.to_string(), updated.clone());
            self.persist_locked(&map);
            return Ok(updated);
        }

        if req.tier == ComputeTier::ExclusiveHeavy
            && let Some(holder) = map.values().find(|l| l.tier == ComputeTier::ExclusiveHeavy)
        {
            return Err(format!(
                "exclusive_heavy tier is already held by '{}' ({}, {} MB)",
                holder.id, holder.owner_module, holder.reserved_mb
            ));
        }

        let used_tiny: u64 = map
            .values()
            .filter(|l| l.tier == ComputeTier::AlwaysOnTiny)
            .map(|l| l.reserved_mb)
            .sum();
        if req.tier == ComputeTier::AlwaysOnTiny
            && used_tiny.saturating_add(req.reserved_mb) > self.cfg.tiny_pool_mb
        {
            return Err(format!(
                "always_on_tiny pool limit exceeded: {} + {} > {} MB",
                used_tiny, req.reserved_mb, self.cfg.tiny_pool_mb
            ));
        }

        let used_total: u64 = map.values().map(|l| l.reserved_mb).sum();
        if used_total.saturating_add(req.reserved_mb) > self.cfg.max_compute_ram_mb {
            return Err(format!(
                "compute RAM ceiling exceeded: {} + {} > {} MB",
                used_total, req.reserved_mb, self.cfg.max_compute_ram_mb
            ));
        }

        let lease = ComputeLease {
            id: id.to_string(),
            owner_module: req.owner_module,
            tier: req.tier,
            reserved_mb: req.reserved_mb,
            pid: req.pid,
            binary_hash: req.binary_hash,
            idle_unload_secs: req
                .idle_unload_secs
                .unwrap_or(self.cfg.default_idle_unload_secs),
            acquired_at_epoch_s: now,
            last_request_at_epoch_s: now,
        };
        map.insert(id.to_string(), lease.clone());
        self.persist_locked(&map);
        Ok(lease)
    }

    pub fn touch(&self, lease_id: &str) -> Result<ComputeLease, String> {
        let mut map = self.leases.lock();
        let lease = map
            .get_mut(lease_id)
            .ok_or_else(|| format!("unknown compute lease '{lease_id}'"))?;
        lease.last_request_at_epoch_s = now_epoch_s();
        let out = lease.clone();
        self.persist_locked(&map);
        Ok(out)
    }

    pub fn release(&self, lease_id: &str) -> Option<ComputeLease> {
        let mut map = self.leases.lock();
        let removed = map.remove(lease_id);
        if removed.is_some() {
            self.persist_locked(&map);
        }
        removed
    }

    pub fn release_tier(&self, tier: ComputeTier) -> Vec<ComputeLease> {
        let mut map = self.leases.lock();
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, l)| l.tier == tier)
            .map(|(k, _)| k.clone())
            .collect();
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(l) = map.remove(&id) {
                removed.push(l);
            }
        }
        if !removed.is_empty() {
            self.persist_locked(&map);
        }
        removed
    }

    pub fn release_all(&self) -> Vec<ComputeLease> {
        let mut map = self.leases.lock();
        let removed: Vec<ComputeLease> = map.values().cloned().collect();
        if !removed.is_empty() {
            map.clear();
            self.persist_locked(&map);
        }
        removed
    }

    pub fn reap_expired_at(&self, now: i64) -> Vec<String> {
        let mut map = self.leases.lock();
        let removed = self.reap_stale_locked(&mut map, now);
        if !removed.is_empty() {
            self.persist_locked(&map);
        }
        removed
    }

    pub fn reap_expired(&self) -> Vec<String> {
        self.reap_expired_at(now_epoch_s())
    }

    pub fn has_heavy_lease(&self) -> bool {
        let now = now_epoch_s();
        let mut map = self.leases.lock();
        let reaped = self.reap_stale_locked(&mut map, now);
        if !reaped.is_empty() {
            self.persist_locked(&map);
        }
        map.values().any(|l| l.tier == ComputeTier::ExclusiveHeavy)
    }

    pub fn storage_status_json(&self) -> Value {
        let Some(layout) = self.cfg.storage_layout() else {
            return json!({
                "configured": false,
                "available": false,
                "min_free_disk_gb": self.cfg.min_free_disk_gb,
            });
        };
        let available = layout.is_available();
        if !available {
            return json!({
                "configured": true,
                "root": layout.root,
                "available": false,
                "meets_min_free": false,
                "min_free_disk_gb": layout.min_free_disk_gb,
                "reason": "storage volume not mounted",
            });
        }
        match hrpc_hal::disk_space(&layout.root) {
            Ok(info) => {
                let required = layout.min_free_disk_gb.saturating_mul(1024 * 1024 * 1024);
                let meets_min = info.available_bytes >= required;
                json!({
                    "configured": true,
                    "root": layout.root,
                    "available": true,
                    "meets_min_free": meets_min,
                    "min_free_disk_gb": layout.min_free_disk_gb,
                    "available_gb": (info.available_gb() * 100.0).round() / 100.0,
                    "total_gb": ((info.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) * 100.0).round() / 100.0,
                })
            }
            Err(err) => json!({
                "configured": true,
                "root": layout.root,
                "available": false,
                "meets_min_free": false,
                "min_free_disk_gb": layout.min_free_disk_gb,
                "error": err,
            }),
        }
    }

    pub fn set_quiet_mode(&self, active: bool, reason: &str, ttl_secs: u64) {
        let mut guard = self.quiet_until.lock();
        if !active {
            *guard = None;
            return;
        }
        let clamped_ttl = ttl_secs.clamp(60, 14_400) as i64;
        let clean = if reason.trim().is_empty() {
            "manual".to_string()
        } else {
            reason.trim().to_string()
        };
        *guard = Some((now_epoch_s().saturating_add(clamped_ttl), clean));
    }

    pub fn explicit_quiet_reason(&self) -> Option<String> {
        let now = now_epoch_s();
        let mut guard = self.quiet_until.lock();
        if let Some((until, ref reason)) = *guard {
            if now < until {
                return Some(reason.clone());
            }
            *guard = None;
        }
        None
    }

    pub fn is_workload_busy(&self) -> Option<String> {
        if let Some(r) = self.explicit_quiet_reason() {
            return Some(r);
        }
        if self.has_heavy_lease() {
            return Some("heavy_compute".to_string());
        }
        hrpc_hal::detect_fullscreen_game().map(|s| s.to_string())
    }

    pub fn status_json(&self) -> Value {
        let now = now_epoch_s();
        let mut map = self.leases.lock();
        let reaped = self.reap_stale_locked(&mut map, now);
        if !reaped.is_empty() {
            self.persist_locked(&map);
        }
        let leases: Vec<ComputeLease> = map.values().cloned().collect();
        let reserved_mb: u64 = leases.iter().map(|l| l.reserved_mb).sum();
        let tiny_reserved_mb: u64 = leases
            .iter()
            .filter(|l| l.tier == ComputeTier::AlwaysOnTiny)
            .map(|l| l.reserved_mb)
            .sum();
        let heavy_holder = leases
            .iter()
            .find(|l| l.tier == ComputeTier::ExclusiveHeavy)
            .map(|l| l.id.clone());
        drop(map);
        let busy_reason = self.is_workload_busy();
        json!({
            "max_compute_ram_mb": self.cfg.max_compute_ram_mb,
            "tiny_pool_mb": self.cfg.tiny_pool_mb,
            "default_idle_unload_secs": self.cfg.default_idle_unload_secs,
            "reserved_mb": reserved_mb,
            "tiny_reserved_mb": tiny_reserved_mb,
            "headroom_mb": self.cfg.max_compute_ram_mb.saturating_sub(reserved_mb),
            "heavy_holder": heavy_holder,
            "workload_quiesced": busy_reason.is_some(),
            "workload_reason": busy_reason,
            "leases": leases,
            "storage": self.storage_status_json(),
        })
    }
}

pub struct ComputeModule {
    running: AtomicBool,
    role: Mutex<SlotRole>,
    arbiter: Arc<ComputeArbiter>,
}

impl ComputeModule {
    pub fn new(cfg: ComputeConfig) -> Arc<Self> {
        Arc::new(Self {
            running: AtomicBool::new(false),
            role: Mutex::new(SlotRole::Standby),
            arbiter: Arc::new(ComputeArbiter::new(cfg)),
        })
    }

    pub fn arbiter(&self) -> &Arc<ComputeArbiter> {
        &self.arbiter
    }
}

impl HrpcModule for ComputeModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "compute".into(),
            name: "Compute Arbiter".into(),
            category: "Compute / Scheduling".into(),
            version: "0.1.0".into(),
            description: "RAM budget arbiter (AlwaysOnTiny vs ExclusiveHeavy) and external storage guard.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec!["compute_arbiter".into(), "storage_guard".into()];
        let st = self.arbiter.storage_status_json();
        if st.get("available").and_then(|v| v.as_bool()) == Some(true)
            && st.get("meets_min_free").and_then(|v| v.as_bool()) == Some(true)
        {
            caps.push("external_storage_ready".into());
        }
        caps
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            ModuleState::Stopped
        } else if *self.role.lock() == SlotRole::Active {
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
            "compute.status" => Ok(self.arbiter.status_json()),
            "compute.quiesce_status" => {
                let reason = self.arbiter.is_workload_busy();
                Ok(json!({
                    "ok": true,
                    "quiesced": reason.is_some(),
                    "reason": reason,
                    "has_heavy_lease": self.arbiter.has_heavy_lease(),
                }))
            }
            "compute.set_quiet_mode" => {
                let active = params
                    .get("active")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let reason = params
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("manual");
                let ttl_secs = params
                    .get("ttl_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(3600);
                self.arbiter.set_quiet_mode(active, reason, ttl_secs);
                let cur = self.arbiter.is_workload_busy();
                Ok(json!({
                    "ok": true,
                    "quiesced": cur.is_some(),
                    "reason": cur,
                }))
            }
            "compute.acquire" => {
                let req: ComputeLeaseRequest = serde_json::from_value(params)
                    .map_err(|e| format!("invalid compute.acquire params: {e}"))?;
                let lease = self.arbiter.acquire(req)?;
                Ok(json!({ "ok": true, "lease": lease }))
            }
            "compute.touch" => {
                let id = params
                    .get("lease_id")
                    .or_else(|| params.get("id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'lease_id'".to_string())?;
                let lease = self.arbiter.touch(id)?;
                Ok(json!({ "ok": true, "lease": lease }))
            }
            "compute.release" => {
                if let Some(tier_raw) = params.get("tier").and_then(|v| v.as_str()) {
                    if tier_raw.eq_ignore_ascii_case("all") {
                        let removed = self.arbiter.release_all();
                        return Ok(json!({ "ok": true, "released_count": removed.len(), "released": removed }));
                    }
                    let tier = ComputeTier::parse(tier_raw)
                        .ok_or_else(|| format!("unknown compute tier '{tier_raw}'"))?;
                    let removed = self.arbiter.release_tier(tier);
                    return Ok(json!({ "ok": true, "released_count": removed.len(), "released": removed }));
                }
                let id = params
                    .get("lease_id")
                    .or_else(|| params.get("id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "provide 'lease_id' or 'tier'".to_string())?;
                let removed = self.arbiter.release(id);
                Ok(json!({
                    "ok": true,
                    "released_count": usize::from(removed.is_some()),
                    "released": removed,
                }))
            }
            "compute.reap_idle" => {
                let reaped_leases = self.arbiter.reap_expired();
                let reap_scratch = params
                    .get("reap_scratch")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let scratch_removed = if reap_scratch {
                    if let Some(layout) = self.arbiter.config().storage_layout()
                        && layout.is_available()
                    {
                        layout.reap_scratch_ttl(std::time::SystemTime::now())?
                    } else {
                        0
                    }
                } else {
                    0
                };
                Ok(json!({
                    "ok": true,
                    "reaped_leases": reaped_leases,
                    "scratch_removed": scratch_removed,
                }))
            }
            _ => Err(format!("unknown method '{method}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg(leases_path: Option<PathBuf>) -> ComputeConfig {
        ComputeConfig {
            max_compute_ram_mb: 9216,
            tiny_pool_mb: 1536,
            default_idle_unload_secs: 600,
            storage_root: None,
            min_free_disk_gb: 15,
            scratch_ttl_secs: 259_200,
            leases_path,
        }
    }

    #[test]
    fn always_on_tiny_coexists_within_pool_and_blocks_overflow() {
        let arbiter = ComputeArbiter::new(test_cfg(None));
        arbiter
            .acquire(ComputeLeaseRequest {
                id: "search-embed".into(),
                owner_module: "search".into(),
                tier: ComputeTier::AlwaysOnTiny,
                reserved_mb: 512,
                pid: None,
                binary_hash: None,
                idle_unload_secs: None,
            })
            .unwrap();
        arbiter
            .acquire(ComputeLeaseRequest {
                id: "media-transcode".into(),
                owner_module: "media".into(),
                tier: ComputeTier::AlwaysOnTiny,
                reserved_mb: 400,
                pid: None,
                binary_hash: None,
                idle_unload_secs: None,
            })
            .unwrap();
        let err = arbiter.acquire(ComputeLeaseRequest {
            id: "voice-large".into(),
            owner_module: "voice".into(),
            tier: ComputeTier::AlwaysOnTiny,
            reserved_mb: 800,
            pid: None,
            binary_hash: None,
            idle_unload_secs: None,
        });
        assert!(err.is_err());
    }

    #[test]
    fn exclusive_heavy_enforces_mutual_exclusion_and_ram_ceiling() {
        let arbiter = ComputeArbiter::new(test_cfg(None));
        arbiter
            .acquire(ComputeLeaseRequest {
                id: "search-embed".into(),
                owner_module: "search".into(),
                tier: ComputeTier::AlwaysOnTiny,
                reserved_mb: 1024,
                pid: None,
                binary_hash: None,
                idle_unload_secs: None,
            })
            .unwrap();

        // Exceeds 9216 - 1024 = 8192 MB headroom.
        assert!(arbiter
            .acquire(ComputeLeaseRequest {
                id: "llm-14b".into(),
                owner_module: "lmrunner".into(),
                tier: ComputeTier::ExclusiveHeavy,
                reserved_mb: 8500,
                pid: None,
                binary_hash: None,
                idle_unload_secs: None,
            })
            .is_err());

        arbiter
            .acquire(ComputeLeaseRequest {
                id: "llm-7b".into(),
                owner_module: "lmrunner".into(),
                tier: ComputeTier::ExclusiveHeavy,
                reserved_mb: 5500,
                pid: None,
                binary_hash: None,
                idle_unload_secs: None,
            })
            .unwrap();

        // Second ExclusiveHeavy blocked while llm-7b holds the tier.
        assert!(arbiter
            .acquire(ComputeLeaseRequest {
                id: "vlm-7b".into(),
                owner_module: "vision".into(),
                tier: ComputeTier::ExclusiveHeavy,
                reserved_mb: 2000,
                pid: None,
                binary_hash: None,
                idle_unload_secs: None,
            })
            .is_err());
    }

    #[test]
    fn idle_ttl_eviction_and_release_preemption() {
        let arbiter = ComputeArbiter::new(test_cfg(None));
        let lease = arbiter
            .acquire(ComputeLeaseRequest {
                id: "llm-idle".into(),
                owner_module: "lmrunner".into(),
                tier: ComputeTier::ExclusiveHeavy,
                reserved_mb: 4096,
                pid: None,
                binary_hash: None,
                idle_unload_secs: Some(30),
            })
            .unwrap();

        let reaped = arbiter.reap_expired_at(lease.last_request_at_epoch_s + 35);
        assert_eq!(reaped, vec!["llm-idle"]);

        arbiter
            .acquire(ComputeLeaseRequest {
                id: "llm-2".into(),
                owner_module: "lmrunner".into(),
                tier: ComputeTier::ExclusiveHeavy,
                reserved_mb: 4096,
                pid: None,
                binary_hash: None,
                idle_unload_secs: Some(300),
            })
            .unwrap();
        let released = arbiter.release_tier(ComputeTier::ExclusiveHeavy);
        assert_eq!(released.len(), 1);
        assert_eq!(arbiter.status_json()["reserved_mb"], 0);
    }

    #[test]
    fn lease_persistence_adopts_live_pid_and_prunes_dead_pid() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hrpc_compute_leases_{nanos}.json"));

        let arbiter = ComputeArbiter::new(test_cfg(Some(path.clone())));
        arbiter
            .acquire(ComputeLeaseRequest {
                id: "live-worker".into(),
                owner_module: "lmrunner".into(),
                tier: ComputeTier::ExclusiveHeavy,
                reserved_mb: 2048,
                pid: Some(std::process::id()),
                binary_hash: Some("abc123".into()),
                idle_unload_secs: Some(600),
            })
            .unwrap();

        // Inject a dead PID into the persisted JSON file to verify pruning on restart.
        let mut map: BTreeMap<String, ComputeLease> =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        map.insert(
            "dead-worker".into(),
            ComputeLease {
                id: "dead-worker".into(),
                owner_module: "voice".into(),
                tier: ComputeTier::AlwaysOnTiny,
                reserved_mb: 512,
                pid: Some(u32::MAX - 10),
                binary_hash: None,
                idle_unload_secs: 600,
                acquired_at_epoch_s: now_epoch_s(),
                last_request_at_epoch_s: now_epoch_s(),
            },
        );
        fs::write(&path, serde_json::to_string_pretty(&map).unwrap()).unwrap();

        let reloaded = ComputeArbiter::new(test_cfg(Some(path.clone())));
        let status = reloaded.status_json();
        assert_eq!(status["reserved_mb"], 2048);
        assert_eq!(status["heavy_holder"], "live-worker");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn compute_module_rpcs_work_end_to_end() {
        let m = ComputeModule::new(test_cfg(None));
        m.start(SlotRole::Active).unwrap();

        let acq = m
            .handle_rpc(
                "compute.acquire",
                json!({
                    "id": "embed",
                    "owner_module": "search",
                    "tier": "always_on_tiny",
                    "reserved_mb": 512
                }),
            )
            .unwrap();
        assert_eq!(acq["ok"], true);
        assert_eq!(m.handle_rpc("compute.status", json!({})).unwrap()["reserved_mb"], 512);

        m.handle_rpc("compute.touch", json!({ "lease_id": "embed" }))
            .unwrap();
        let rel = m
            .handle_rpc("compute.release", json!({ "lease_id": "embed" }))
            .unwrap();
        assert_eq!(rel["released_count"], 1);
        assert_eq!(m.handle_rpc("compute.status", json!({})).unwrap()["reserved_mb"], 0);
    }

    #[test]
    fn quiet_mode_sets_clears_and_reports_quiesce_status() {
        let m = ComputeModule::new(test_cfg(None));
        m.start(SlotRole::Active).unwrap();

        let on = m
            .handle_rpc(
                "compute.set_quiet_mode",
                json!({ "active": true, "reason": "gaming", "ttl_secs": 300 }),
            )
            .unwrap();
        assert_eq!(on["quiesced"], true);
        assert_eq!(on["reason"], "gaming");
        assert_eq!(m.arbiter().explicit_quiet_reason().as_deref(), Some("gaming"));

        let st = m.handle_rpc("compute.quiesce_status", json!({})).unwrap();
        assert_eq!(st["quiesced"], true);
        assert_eq!(st["reason"], "gaming");

        let off = m
            .handle_rpc("compute.set_quiet_mode", json!({ "active": false }))
            .unwrap();
        assert!(m.arbiter().explicit_quiet_reason().is_none());
        assert_eq!(off["ok"], true);
    }
}
