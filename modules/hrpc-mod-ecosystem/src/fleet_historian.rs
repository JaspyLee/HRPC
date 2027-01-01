//! `fleet_historian` — Fleet Journal, Power Ledger & Daily Digest.
//!
//! Rolls live fleet snapshots into a bounded JSONL journal (using external SSD on macOS
//! when mounted), computes kWh/cost ledgers and thermal drift baselines, and generates
//! crisp Daily Fleet Briefs via the eco LLM tier with deterministic fallback.

use crate::ctx::{
    basic_descriptor, epoch_now, load_json, preferred_spool_dir, save_json, state_dir,
    EcosystemContext,
};
use hrpc_core::HrpcModule;
use hrpc_proto::{ModuleDescriptor, ModuleState, SlotRole};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const DEFAULT_MAX_ENTRIES: usize = 8640; // ~30 days @ 5-min intervals

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeSample {
    pub name: String,
    pub online: bool,
    pub wall_w: f32,
    pub cpu_c: Option<f32>,
    pub gpu_c: Option<f32>,
    pub degraded: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub ts: u64,
    pub total_wall_w: f32,
    pub nodes: Vec<NodeSample>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistorianConfig {
    pub sample_interval_secs: u64,
    pub max_entries: usize,
    pub kwh_rate_usd: f32,
}

impl Default for HistorianConfig {
    fn default() -> Self {
        Self {
            sample_interval_secs: 300,
            max_entries: DEFAULT_MAX_ENTRIES,
            kwh_rate_usd: 0.14,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DigestCache {
    #[serde(default)]
    ts_epoch_s: u64,
    #[serde(default)]
    source: String,
    #[serde(default)]
    brief: String,
}

pub struct FleetHistorianModule {
    ctx: EcosystemContext,
    journal_path: PathBuf,
    config_path: PathBuf,
    digest_path: PathBuf,
    config: Mutex<HistorianConfig>,
    digest: Mutex<DigestCache>,
    running: AtomicBool,
    sampler_started: AtomicBool,
}

impl FleetHistorianModule {
    pub fn new(ctx: EcosystemContext) -> Arc<Self> {
        let jdir = preferred_spool_dir("historian");
        let sdir = state_dir();
        let cfg_p = sdir.join("fleet_historian_config.json");
        let dig_p = sdir.join("fleet_historian_digest.json");
        let cfg: HistorianConfig = load_json(&cfg_p);
        let dig: DigestCache = load_json(&dig_p);
        Arc::new(Self {
            ctx,
            journal_path: jdir.join("fleet_history.jsonl"),
            config_path: cfg_p,
            digest_path: dig_p,
            config: Mutex::new(cfg),
            digest: Mutex::new(dig),
            running: AtomicBool::new(false),
            sampler_started: AtomicBool::new(false),
        })
    }

    fn read_entries(&self, since_epoch_s: u64) -> Vec<HistoryEntry> {
        let Ok(raw) = fs::read_to_string(&self.journal_path) else {
            return Vec::new();
        };
        raw.lines()
            .filter_map(|l| serde_json::from_str::<HistoryEntry>(l).ok())
            .filter(|e| e.ts >= since_epoch_s)
            .collect()
    }

    fn append_entry(&self, entry: &HistoryEntry) -> Result<(), String> {
        if let Some(parent) = self.journal_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create journal dir: {e}"))?;
        }
        let line = serde_json::to_string(entry).map_err(|e| format!("serialize entry: {e}"))?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.journal_path)
            .map_err(|e| format!("open journal: {e}"))?;
        writeln!(f, "{line}").map_err(|e| format!("write journal: {e}"))?;

        let max_e = self.config.lock().max_entries.max(64);
        if let Ok(raw) = fs::read_to_string(&self.journal_path) {
            let lines: Vec<&str> = raw.lines().collect();
            if lines.len() > max_e + 128 {
                let keep = &lines[lines.len() - max_e..];
                let tmp = self.journal_path.with_extension("jsonl.tmp");
                let _ = fs::write(&tmp, keep.join("\n") + "\n");
                let _ = fs::rename(&tmp, &self.journal_path);
            }
        }
        Ok(())
    }

    pub fn record_snapshot(&self) -> Result<HistoryEntry, String> {
        let mut nodes = Vec::new();
        let mut total_w = 0.0f32;

        // Local node
        let local_w = self
            .ctx
            .call_local("power.status", json!({}))
            .ok()
            .and_then(|v| v.pointer("/estimate/wall_w").and_then(|x| x.as_f64()))
            .unwrap_or(0.0) as f32;
        let local_tel = self.ctx.call_local("telemetry.snapshot", json!({})).ok();
        let local_deg = self
            .ctx
            .modules
            .list_statuses()
            .iter()
            .filter(|m| m.state == hrpc_proto::ModuleState::Degraded)
            .count();
        total_w += local_w;
        nodes.push(NodeSample {
            name: self.ctx.hostname.clone(),
            online: true,
            wall_w: (local_w * 10.0).round() / 10.0,
            cpu_c: local_tel
                .as_ref()
                .and_then(|t| t.pointer("/cpu/temp_c").and_then(|x| x.as_f64()))
                .map(|x| x as f32),
            gpu_c: local_tel
                .as_ref()
                .and_then(|t| t.pointer("/gpu/temp_c").and_then(|x| x.as_f64()))
                .map(|x| x as f32),
            degraded: local_deg,
        });

        for p in self.ctx.online_peers() {
            let w = self
                .ctx
                .call_peer(&p.name, "power.status", json!({}), 1800)
                .ok()
                .and_then(|v| v.pointer("/estimate/wall_w").and_then(|x| x.as_f64()))
                .unwrap_or(0.0) as f32;
            let deg = p
                .modules
                .iter()
                .filter(|m| m.state == hrpc_proto::ModuleState::Degraded)
                .count();
            total_w += w;
            nodes.push(NodeSample {
                name: p.name.clone(),
                online: true,
                wall_w: (w * 10.0).round() / 10.0,
                cpu_c: None,
                gpu_c: None,
                degraded: deg,
            });
        }

        let entry = HistoryEntry {
            ts: epoch_now(),
            total_wall_w: (total_w * 10.0).round() / 10.0,
            nodes,
        };
        self.append_entry(&entry)?;
        Ok(entry)
    }

    pub fn start_background_sampler(self: &Arc<Self>) {
        if self.sampler_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::clone(self);
        self.ctx.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            loop {
                if me.running.load(Ordering::Relaxed) && me.ctx.active() {
                    let me2 = Arc::clone(&me);
                    let _ = tokio::task::spawn_blocking(move || me2.record_snapshot()).await;
                }
                let base = me.config.lock().sample_interval_secs.max(60);
                let sleep_s = if me.ctx.busy() { base * 3 } else { base };
                tokio::time::sleep(Duration::from_secs(sleep_s)).await;
            }
        });
    }

    pub fn compute_ledger(&self, hours: u64) -> Value {
        let now = epoch_now();
        let since = now.saturating_sub(hours.max(1) * 3600);
        let entries = self.read_entries(since);
        let rate = self.config.lock().kwh_rate_usd;

        let mut per_node: BTreeMap<String, (f32, f32, usize)> = BTreeMap::new(); // (sum_w, peak_w, n)
        for e in &entries {
            for n in &e.nodes {
                let slot = per_node.entry(n.name.clone()).or_insert((0.0, 0.0, 0));
                slot.0 += n.wall_w;
                slot.1 = slot.1.max(n.wall_w);
                slot.2 += 1;
            }
        }
        let span_hours = hours.max(1) as f32;
        let mut total_kwh = 0.0f32;
        let node_rows: Vec<Value> = per_node
            .into_iter()
            .map(|(name, (sum_w, peak_w, n))| {
                let avg_w = if n > 0 { sum_w / n as f32 } else { 0.0 };
                let kwh = (avg_w / 1000.0) * span_hours;
                total_kwh += kwh;
                json!({
                    "node": name,
                    "samples": n,
                    "avg_wall_w": (avg_w * 10.0).round() / 10.0,
                    "peak_wall_w": (peak_w * 10.0).round() / 10.0,
                    "est_kwh": (kwh * 1000.0).round() / 1000.0,
                    "est_cost_usd": (kwh * rate * 100.0).round() / 100.0,
                })
            })
            .collect();

        json!({
            "ok": true,
            "window_hours": hours,
            "samples": entries.len(),
            "kwh_rate_usd": rate,
            "total_kwh": (total_kwh * 1000.0).round() / 1000.0,
            "total_cost_usd": (total_kwh * rate * 100.0).round() / 100.0,
            "nodes": node_rows,
        })
    }

    pub fn compute_thermal_drift(&self) -> Value {
        let now = epoch_now();
        let all = self.read_entries(now.saturating_sub(7 * 86_400));
        let recent_cut = now.saturating_sub(86_400);
        let mut base: BTreeMap<String, (f32, usize)> = BTreeMap::new();
        let mut rec: BTreeMap<String, (f32, usize)> = BTreeMap::new();
        for e in &all {
            for n in &e.nodes {
                if let Some(t) = n.cpu_c.or(n.gpu_c) {
                    if e.ts >= recent_cut {
                        let s = rec.entry(n.name.clone()).or_insert((0.0, 0));
                        s.0 += t;
                        s.1 += 1;
                    } else {
                        let s = base.entry(n.name.clone()).or_insert((0.0, 0));
                        s.0 += t;
                        s.1 += 1;
                    }
                }
            }
        }
        let mut alerts = Vec::new();
        for (name, (r_sum, r_n)) in rec {
            if let Some((b_sum, b_n)) = base.get(&name)
                && *b_n > 0
                && r_n > 0
            {
                let b_avg = b_sum / *b_n as f32;
                let r_avg = r_sum / r_n as f32;
                let delta = r_avg - b_avg;
                if delta >= 6.0 {
                    alerts.push(json!({
                        "node": name,
                        "baseline_c": (b_avg * 10.0).round() / 10.0,
                        "recent_c": (r_avg * 10.0).round() / 10.0,
                        "delta_c": (delta * 10.0).round() / 10.0,
                    }));
                }
            }
        }
        json!({ "ok": true, "alerts": alerts, "samples_7d": all.len() })
    }
}

impl HrpcModule for FleetHistorianModule {
    fn descriptor(&self) -> ModuleDescriptor {
        basic_descriptor(
            "fleet_historian",
            "Fleet Historian",
            "Rolling power ledger, kWh cost tracker, thermal drift baseline, and daily AI Fleet Briefs.",
        )
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["fleet_historian".into(), "power_ledger".into(), "daily_digest".into()]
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
            "fleet_historian.status" => {
                let count = self.read_entries(0).len();
                let d = self.digest.lock().clone();
                Ok(json!({
                    "ok": true,
                    "journal_path": self.journal_path.display().to_string(),
                    "entries": count,
                    "config": self.config.lock().clone(),
                    "digest": d,
                }))
            }
            "fleet_historian.record_now" => {
                let e = self.record_snapshot()?;
                Ok(json!({ "ok": true, "entry": e }))
            }
            "fleet_historian.ledger" => {
                let hours = params.get("hours").and_then(|v| v.as_u64()).unwrap_or(24);
                Ok(self.compute_ledger(hours))
            }
            "fleet_historian.thermal_drift" => Ok(self.compute_thermal_drift()),
            "fleet_historian.digest" => Ok(json!({ "ok": true, "digest": self.digest.lock().clone() })),
            "fleet_historian.generate_digest" => {
                let ledger = self.compute_ledger(24);
                let drift = self.compute_thermal_drift();
                let prompt = format!(
                    "Summarize this 24h home fleet status in 2-3 concise sentences (highlight power cost, top draw node, and any drift): ledger={ledger}, drift={drift}"
                );
                let (source, brief) = match self
                    .ctx
                    .call_local("ai_router.route_chat", json!({ "tier": "eco", "prompt": prompt, "max_tokens": 180 }))
                {
                    Ok(r) if !r["reply"].as_str().unwrap_or("").trim().is_empty() => (
                        format!("ai_router:{}", r["host_used"].as_str().unwrap_or("eco")),
                        r["reply"].as_str().unwrap_or("").trim().to_string(),
                    ),
                    _ => {
                        let kwh = ledger["total_kwh"].as_f64().unwrap_or(0.0);
                        let cost = ledger["total_cost_usd"].as_f64().unwrap_or(0.0);
                        let n = ledger["nodes"].as_array().map(|a| a.len()).unwrap_or(0);
                        let alerts = drift["alerts"].as_array().map(|a| a.len()).unwrap_or(0);
                        (
                            "deterministic".into(),
                            format!(
                                "Over the last 24h across {n} tracked node(s), estimated consumption is {kwh:.2} kWh (~${cost:.2}). Thermal drift alerts: {alerts}."
                            ),
                        )
                    }
                };
                let d = DigestCache {
                    ts_epoch_s: epoch_now(),
                    source,
                    brief,
                };
                *self.digest.lock() = d.clone();
                let _ = save_json(&self.digest_path, &d);
                Ok(json!({ "ok": true, "digest": d }))
            }
            "fleet_historian.configure" => {
                let mut cfg = self.config.lock();
                if let Some(s) = params.get("sample_interval_secs").and_then(|v| v.as_u64()) {
                    cfg.sample_interval_secs = s.clamp(60, 3600);
                }
                if let Some(m) = params.get("max_entries").and_then(|v| v.as_u64()) {
                    cfg.max_entries = (m as usize).clamp(128, 50_000);
                }
                if let Some(r) = params.get("kwh_rate_usd").and_then(|v| v.as_f64()) {
                    cfg.kwh_rate_usd = (r as f32).clamp(0.01, 2.0);
                }
                let _ = save_json(&self.config_path, &*cfg);
                Ok(json!({ "ok": true, "config": cfg.clone() }))
            }
            _ => Err(format!("unknown fleet_historian method: {method}")),
        }
    }
}
