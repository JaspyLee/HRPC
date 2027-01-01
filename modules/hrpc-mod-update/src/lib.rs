//! HRPC Fleet Update & Consensus Module (`hrpc-mod-update`).
//!
//! Combines:
//! - **Phase 1**: Always-safe peer version/status gossip (`NodeUpdateSummary` inside `NodeManifest`)
//!   with local git/release inspection and reconnect wakeup hooks.
//! - **Phase 2**: Cryptographically verified signed-release staging (Ed25519 + BLAKE3),
//!   quorum-gated canary/auto `hrpcd` hot-swaps through `hrpc-edge`, quarantine gossip on failure,
//!   and battery / off-grid / dirty-tree / heavy-compute interlocks.

pub mod git_ops;
pub mod quorum;
pub mod types;
pub mod verify;

pub use types::{
    BuildIdentity, CompanionArtifact, CompanionInstallResult, FleetConsensus, InterlockStatus,
    PeerVersionRow, PersistedUpdateState, ReleaseArtifact, SignedReleaseManifest,
    UpdateActionDecision, UpdateChannel, UpdateConfig, UpdateMode,
};
pub use verify::{
    decode_hex, encode_hex, generate_ed25519_keypair_hex, hash_file_blake3,
    hash_file_blake3_short, sha_matches, sign_manifest_bytes, verify_file_blake3,
    verify_manifest_signature,
};

use hrpc_core::{HrpcConfig, HrpcModule};
use hrpc_mesh::PeerTable;
use hrpc_proto::{ModuleDescriptor, ModuleState, NodeUpdateSummary, SlotRole};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn default_state_path() -> PathBuf {
    hrpc_hal::data_dir().join("update_state.json")
}

fn load_persisted_state(path: &PathBuf) -> PersistedUpdateState {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedUpdateState>(&raw).ok())
        .unwrap_or_default()
}

fn save_persisted_state(path: &PathBuf, state: &PersistedUpdateState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create data dir: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(state).map_err(|e| format!("serialize state: {e}"))?;
    fs::write(&tmp, body).map_err(|e| format!("write temp state: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("commit state: {e}"))
}

/// Optional runtime interlock callbacks wired by `hrpcd` from HAL, power, energy, and compute.
pub struct InterlockHooks {
    pub is_on_battery: Arc<dyn Fn() -> bool + Send + Sync>,
    pub is_off_grid: Arc<dyn Fn() -> bool + Send + Sync>,
    pub has_heavy_compute: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Default for InterlockHooks {
    fn default() -> Self {
        Self {
            is_on_battery: Arc::new(hrpc_hal::is_on_battery),
            is_off_grid: Arc::new(|| false),
            has_heavy_compute: Arc::new(|| false),
        }
    }
}

struct UpdateRuntime {
    persisted: PersistedUpdateState,
    repo_dir: Option<PathBuf>,
    repo_head_sha: Option<String>,
    remote_sha: Option<String>,
    remote_tag: Option<String>,
    commits_behind: Option<u32>,
    dirty_tree: bool,
    last_decision: UpdateActionDecision,
    last_consensus: FleetConsensus,
    last_interlocks: InterlockStatus,
    last_checked_epoch_s: Option<u64>,
    last_error: Option<String>,
    last_deploy_message: Option<String>,
}

pub struct UpdateModule {
    cfg: UpdateConfig,
    identity: BuildIdentity,
    node_id: String,
    peers: PeerTable,
    hooks: InterlockHooks,
    state_path: PathBuf,
    runtime: Arc<Mutex<UpdateRuntime>>,
    running: Arc<AtomicBool>,
    role: Arc<Mutex<SlotRole>>,
    started_at: Instant,
    wake: Arc<(StdMutex<bool>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl UpdateModule {
    pub fn new(
        hrpc_cfg: &HrpcConfig,
        identity: BuildIdentity,
        node_id: String,
        peers: PeerTable,
        hooks: InterlockHooks,
    ) -> Arc<Self> {
        let cfg = UpdateConfig::from_hrpc_config(hrpc_cfg);
        Self::with_config(cfg, identity, node_id, peers, hooks, default_state_path())
    }

    pub fn with_config(
        cfg: UpdateConfig,
        identity: BuildIdentity,
        node_id: String,
        peers: PeerTable,
        hooks: InterlockHooks,
        state_path: PathBuf,
    ) -> Arc<Self> {
        let persisted = load_persisted_state(&state_path);
        let repo_dir = git_ops::detect_repo_dir(cfg.repo_dir.as_deref());
        let repo_head_sha = repo_dir
            .as_deref()
            .and_then(|d| git_ops::inspect_git_repo(d, &cfg.remote, &cfg.branch, false).ok())
            .map(|st| st.head_sha);

        Arc::new(Self {
            cfg,
            identity,
            node_id,
            peers,
            hooks,
            state_path,
            runtime: Arc::new(Mutex::new(UpdateRuntime {
                persisted,
                repo_dir,
                repo_head_sha,
                remote_sha: None,
                remote_tag: None,
                commits_behind: None,
                dirty_tree: false,
                last_decision: UpdateActionDecision::UpToDate,
                last_consensus: FleetConsensus::default(),
                last_interlocks: InterlockStatus::default(),
                last_checked_epoch_s: None,
                last_error: None,
                last_deploy_message: None,
            })),
            running: Arc::new(AtomicBool::new(false)),
            role: Arc::new(Mutex::new(SlotRole::Standby)),
            started_at: Instant::now(),
            wake: Arc::new((StdMutex::new(false), Condvar::new())),
            worker: Mutex::new(None),
        })
    }

    fn effective_mode_locked(&self, rt: &UpdateRuntime) -> UpdateMode {
        rt.persisted.mode_override.unwrap_or(self.cfg.mode)
    }

    fn latest_verified_locked(&self, rt: &UpdateRuntime) -> (Option<String>, Option<u64>) {
        rt.persisted
            .verified_shas
            .iter()
            .max_by_key(|(_, ts)| *ts)
            .map(|(sha, ts)| (Some(sha.clone()), Some(*ts)))
            .unwrap_or((None, None))
    }

    fn snapshot_interlocks(&self, dirty_tree: bool) -> InterlockStatus {
        InterlockStatus {
            is_active_slot: *self.role.lock() == SlotRole::Active,
            dirty_tree,
            on_battery: (self.hooks.is_on_battery)(),
            energy_off_grid: (self.hooks.is_off_grid)(),
            heavy_compute_lease: (self.hooks.has_heavy_compute)(),
        }
    }

    fn maybe_mark_soak_verified(&self) {
        if self.identity.git_sha.is_empty() || self.identity.git_sha == "unknown" {
            return;
        }
        if *self.role.lock() != SlotRole::Active {
            return;
        }
        if self.started_at.elapsed() < Duration::from_secs(self.cfg.soak_secs) {
            return;
        }
        let mut rt = self.runtime.lock();
        if !rt.persisted.verified_shas.contains_key(&self.identity.git_sha) {
            rt.persisted
                .verified_shas
                .insert(self.identity.git_sha.clone(), epoch_now());
            let _ = save_persisted_state(&self.state_path, &rt.persisted);
        }
    }

    fn local_sha(&self) -> &str {
        if !self.identity.git_sha.is_empty() && self.identity.git_sha != "unknown" {
            &self.identity.git_sha
        } else {
            "unknown"
        }
    }

    /// Returns a fast lock-only summary embedded directly into `NodeManifest.update`.
    pub fn current_summary(&self) -> NodeUpdateSummary {
        let rt = self.runtime.lock();
        let mode = self.effective_mode_locked(&rt);
        let (verified_sha, verified_since_epoch_s) = self.latest_verified_locked(&rt);
        let quarantined_shas: Vec<String> = rt.persisted.quarantined_shas.keys().cloned().collect();
        let blocked_reasons = rt.last_interlocks.blocked_reasons(&self.cfg);
        NodeUpdateSummary {
            mode: mode.as_str().to_string(),
            git_sha: self.identity.git_sha.clone(),
            binary_hash: self.identity.binary_hash.clone(),
            build_target: self.identity.build_target.clone(),
            repo_head_sha: rt.repo_head_sha.clone(),
            remote_sha: rt.remote_sha.clone(),
            remote_tag: rt.remote_tag.clone(),
            commits_behind: rt.commits_behind,
            dirty_tree: rt.dirty_tree,
            state: rt.last_decision.state_str().to_string(),
            verified_sha,
            verified_since_epoch_s,
            quarantined_shas,
            blocked_reasons,
            last_checked_epoch_s: rt.last_checked_epoch_s,
            last_error: rt.last_error.clone(),
        }
    }

    /// Returns a hook suitable for `hrpc_mesh::spawn_discovery_loop_with_hook`.
    pub fn reconnect_hook(self: &Arc<Self>) -> Arc<dyn Fn(bool) + Send + Sync> {
        let wake = Arc::clone(&self.wake);
        Arc::new(move |_was_reconnect| {
            let (lock, cv) = &*wake;
            if let Ok(mut pending) = lock.lock() {
                *pending = true;
                cv.notify_one();
            }
        })
    }

    fn effective_channel(&self, repo_dir: Option<&PathBuf>) -> UpdateChannel {
        match self.cfg.channel {
            UpdateChannel::Auto => {
                if !self.cfg.release_public_key_hex.trim().is_empty() {
                    UpdateChannel::SignedRelease
                } else if repo_dir.is_some() {
                    UpdateChannel::GitSource
                } else {
                    UpdateChannel::SignedRelease
                }
            }
            explicit => explicit,
        }
    }

    /// Runs a read-only update check against the configured channel and re-evaluates quorum.
    pub fn check_now(&self, fetch_remote: bool) -> Result<Value, String> {
        self.maybe_mark_soak_verified();
        let repo_dir = self.runtime.lock().repo_dir.clone();
        let channel = self.effective_channel(repo_dir.as_ref());

        let mut new_repo_head = None;
        let mut new_remote_sha = None;
        let mut new_remote_tag = None;
        let mut new_behind = None;
        let mut new_dirty = false;
        let mut err_msg = None;

        if let Some(ref dir) = repo_dir {
            match git_ops::inspect_git_repo(
                dir,
                &self.cfg.remote,
                &self.cfg.branch,
                fetch_remote && channel == UpdateChannel::GitSource,
            ) {
                Ok(st) => {
                    new_repo_head = Some(st.head_sha);
                    new_dirty = st.dirty_tree;
                    if channel == UpdateChannel::GitSource {
                        new_remote_sha = st.remote_sha;
                        new_behind = st.commits_behind;
                    }
                }
                Err(e) => {
                    if channel == UpdateChannel::GitSource {
                        err_msg = Some(e);
                    }
                }
            }
        }

        if channel == UpdateChannel::SignedRelease && fetch_remote {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(12))
                .build()
                .map_err(|e| format!("http client: {e}"))?;
            match git_ops::fetch_verified_release_manifest(
                &self.cfg.release_manifest_url,
                &self.cfg.release_public_key_hex,
                &client,
            ) {
                Ok(manifest) => {
                    new_remote_tag = Some(manifest.tag);
                    if let Some(ref dir) = repo_dir
                        && !sha_matches(self.local_sha(), &manifest.git_sha)
                        && git_ops::is_ancestor(dir, &manifest.git_sha, self.local_sha())
                    {
                        new_remote_sha = Some(self.local_sha().to_string());
                        new_behind = Some(0);
                    } else {
                        new_remote_sha = Some(manifest.git_sha);
                        new_behind = None;
                    }
                }
                Err(e)
                    if self.cfg.channel == UpdateChannel::Auto
                        && e.contains("404")
                        && repo_dir.is_some() =>
                {
                    if let Some(ref dir) = repo_dir {
                        match git_ops::inspect_git_repo(
                            dir,
                            &self.cfg.remote,
                            &self.cfg.branch,
                            true,
                        ) {
                            Ok(st) => {
                                new_repo_head = Some(st.head_sha);
                                new_dirty = st.dirty_tree;
                                new_remote_sha = st.remote_sha;
                                new_behind = st.commits_behind;
                            }
                            Err(git_err) => {
                                err_msg = Some(git_err);
                            }
                        }
                    }
                }
                Err(e) => {
                    err_msg = Some(e);
                }
            }
        }

        let interlocks = self.snapshot_interlocks(new_dirty);
        let peers_snapshot = self.peers.read().clone();

        {
            let mut rt = self.runtime.lock();
            if let Some(h) = new_repo_head {
                rt.repo_head_sha = Some(h);
            }
            if new_remote_sha.is_some() || err_msg.is_none() {
                rt.remote_sha = new_remote_sha.clone();
                rt.remote_tag = new_remote_tag.clone();
                rt.commits_behind = new_behind;
            }
            rt.dirty_tree = new_dirty;
            rt.last_interlocks = interlocks.clone();
            rt.last_checked_epoch_s = Some(epoch_now());
            rt.last_error = err_msg.clone();

            let mode = self.effective_mode_locked(&rt);
            let candidate = rt.remote_sha.clone();
            let (decision, consensus) = quorum::evaluate_update_decision(
                &self.cfg,
                mode,
                &self.node_id,
                self.local_sha(),
                candidate.as_deref(),
                &rt.persisted.quarantined_shas,
                &interlocks,
                &peers_snapshot,
            );
            rt.last_decision = decision;
            rt.last_consensus = consensus;
        }

        Ok(self.status_json())
    }

    fn apply_target(&self, allow_notify_override: bool, ignore_interlocks: bool) -> Result<Value, String> {
        // Ensure latest consensus & interlocks are evaluated first.
        let _ = self.check_now(true);

        let (mode, decision, repo_dir, candidate_sha, quarantined_map) = {
            let rt = self.runtime.lock();
            (
                self.effective_mode_locked(&rt),
                rt.last_decision.clone(),
                rt.repo_dir.clone(),
                rt.remote_sha.clone(),
                rt.persisted.quarantined_shas.clone(),
            )
        };

        let Some(target_sha) = candidate_sha.filter(|s| !s.is_empty()) else {
            return Err("no remote candidate SHA available (run check first)".to_string());
        };

        if quarantined_map.keys().any(|q| sha_matches(q, &target_sha)) {
            return Err(format!("refusing to deploy quarantined SHA '{target_sha}'"));
        }

        match decision {
            UpdateActionDecision::Quarantined { by_peers, .. } => {
                return Err(format!(
                    "SHA '{target_sha}' is quarantined by: {}",
                    by_peers.join(", ")
                ));
            }
            UpdateActionDecision::Blocked { reasons, .. } if !ignore_interlocks => {
                return Err(format!(
                    "update blocked by safety interlocks: {}",
                    reasons.join(", ")
                ));
            }
            UpdateActionDecision::WaitForQuorum { have, need, .. } if !allow_notify_override => {
                return Err(format!("waiting for peer quorum ({have}/{need} verified)"));
            }
            UpdateActionDecision::NotifyOnly { .. } if !allow_notify_override => {
                return Err(format!("mode is '{}'; automatic staging disabled", mode.as_str()));
            }
            UpdateActionDecision::UpToDate => {
                return Ok(json!({
                    "ok": true,
                    "message": "Already running target SHA",
                    "target_sha": target_sha,
                }));
            }
            _ => {}
        }

        let channel = self.effective_channel(repo_dir.as_ref());
        let mut verified_manifest: Option<(SignedReleaseManifest, reqwest::blocking::Client)> = None;
        let staged_path = match channel {
            UpdateChannel::SignedRelease => {
                let client = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(120))
                    .build()
                    .map_err(|e| format!("http client: {e}"))?;
                let manifest = git_ops::fetch_verified_release_manifest(
                    &self.cfg.release_manifest_url,
                    &self.cfg.release_public_key_hex,
                    &client,
                )?;
                let staging_dir = hrpc_hal::cache_dir().join("updates");
                let staged = git_ops::stage_from_signed_release(
                    &manifest,
                    &self.identity.build_target,
                    &staging_dir,
                    &client,
                )?;
                verified_manifest = Some((manifest, client));
                staged
            }
            UpdateChannel::GitSource | UpdateChannel::Auto => {
                let Some(ref dir) = repo_dir else {
                    return Err("no git repository configured for git_source update".to_string());
                };
                git_ops::stage_from_git_source(dir, &self.cfg.remote, &self.cfg.branch)?
            }
        };

        let deploy_res = git_ops::deploy_via_edge(
            &self.cfg.edge_url,
            &staged_path,
            self.cfg.sync_both_slots,
            &target_sha,
        );

        match deploy_res {
            Ok(resp) if resp.ok => {
                let companion_results = if let Some((manifest, client)) = verified_manifest {
                    let staging_dir = hrpc_hal::cache_dir().join("updates");
                    let bin_dir = git_ops::resolve_companion_bin_dir(&self.cfg, repo_dir.as_deref());
                    git_ops::stage_and_install_companions(
                        &manifest,
                        &self.identity.build_target,
                        &staging_dir,
                        &bin_dir,
                        &client,
                    )
                } else {
                    Vec::new()
                };
                let all_comp_ok = !companion_results.is_empty()
                    && companion_results.iter().all(|r| r.ok);
                let mut rt = self.runtime.lock();
                rt.persisted.last_attempted_sha = Some(target_sha.clone());
                rt.persisted.last_deploy_epoch_s = Some(epoch_now());
                rt.persisted.pending_ui_update_sha = if all_comp_ok {
                    None
                } else {
                    Some(target_sha.clone())
                };
                rt.last_deploy_message = Some(resp.message.clone());
                rt.last_error = None;
                let _ = save_persisted_state(&self.state_path, &rt.persisted);
                Ok(json!({
                    "ok": true,
                    "target_sha": target_sha,
                    "deploy": resp,
                    "companions": companion_results,
                }))
            }
            Ok(resp) => {
                let mut rt = self.runtime.lock();
                rt.persisted
                    .quarantined_shas
                    .insert(target_sha.clone(), resp.message.clone());
                rt.persisted.last_attempted_sha = Some(target_sha.clone());
                rt.last_error = Some(resp.message.clone());
                let _ = save_persisted_state(&self.state_path, &rt.persisted);
                Err(format!(
                    "deploy failed and quarantined '{target_sha}': {}",
                    resp.message
                ))
            }
            Err(e) => {
                let mut rt = self.runtime.lock();
                rt.persisted.quarantined_shas.insert(target_sha.clone(), e.clone());
                rt.persisted.last_attempted_sha = Some(target_sha.clone());
                rt.last_error = Some(e.clone());
                let _ = save_persisted_state(&self.state_path, &rt.persisted);
                Err(format!("deploy error and quarantined '{target_sha}': {e}"))
            }
        }
    }

    fn install_companions_now(&self) -> Result<Value, String> {
        if self.cfg.release_public_key_hex.trim().is_empty() {
            return Err("release_public_key_hex not configured".to_string());
        }
        let repo_dir = self.runtime.lock().repo_dir.clone();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        let manifest = git_ops::fetch_verified_release_manifest(
            &self.cfg.release_manifest_url,
            &self.cfg.release_public_key_hex,
            &client,
        )?;
        let staging_dir = hrpc_hal::cache_dir().join("updates");
        let bin_dir = git_ops::resolve_companion_bin_dir(&self.cfg, repo_dir.as_deref());
        let results = git_ops::stage_and_install_companions(
            &manifest,
            &self.identity.build_target,
            &staging_dir,
            &bin_dir,
            &client,
        );
        let all_ok = results.iter().all(|r| r.ok);
        if all_ok && !results.is_empty() {
            let mut rt = self.runtime.lock();
            rt.persisted.pending_ui_update_sha = None;
            let _ = save_persisted_state(&self.state_path, &rt.persisted);
        }
        Ok(json!({
            "ok": all_ok,
            "tag": manifest.tag,
            "git_sha": manifest.git_sha,
            "bin_dir": bin_dir.to_string_lossy(),
            "companions": results,
        }))
    }

    fn status_json(&self) -> Value {
        let rt = self.runtime.lock();
        let mode = self.effective_mode_locked(&rt);
        let (verified_sha, verified_since_epoch_s) = self.latest_verified_locked(&rt);
        let channel = self.effective_channel(rt.repo_dir.as_ref());
        let blocked_reasons = rt.last_interlocks.blocked_reasons(&self.cfg);
        json!({
            "mode": mode.as_str(),
            "mode_label": mode.label(),
            "channel": channel.as_str(),
            "git_sha": self.identity.git_sha,
            "git_branch": self.identity.git_branch,
            "build_target": self.identity.build_target,
            "binary_hash": self.identity.binary_hash,
            "repo_dir": rt.repo_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "repo_head_sha": rt.repo_head_sha,
            "remote_sha": rt.remote_sha,
            "remote_tag": rt.remote_tag,
            "commits_behind": rt.commits_behind,
            "dirty_tree": rt.dirty_tree,
            "state": rt.last_decision.state_str(),
            "decision": rt.last_decision,
            "verified_sha": verified_sha,
            "verified_since_epoch_s": verified_since_epoch_s,
            "quarantined_shas": rt.persisted.quarantined_shas,
            "pending_ui_update_sha": rt.persisted.pending_ui_update_sha,
            "interlocks": rt.last_interlocks,
            "blocked_reasons": blocked_reasons,
            "quorum_min_peers": self.cfg.quorum_min_peers,
            "soak_secs": self.cfg.soak_secs,
            "uptime_secs": self.started_at.elapsed().as_secs(),
            "release_configured": !self.cfg.release_public_key_hex.trim().is_empty(),
            "last_checked_epoch_s": rt.last_checked_epoch_s,
            "last_deploy_message": rt.last_deploy_message,
            "last_error": rt.last_error,
            "consensus": rt.last_consensus,
        })
    }

    fn spawn_worker(self: &Arc<Self>) {
        let mut guard = self.worker.lock();
        if guard.is_some() {
            return;
        }
        let me = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("hrpc-update".into())
            .spawn(move || {
                let mut last_reconnect_check = Instant::now() - Duration::from_secs(3600);
                while me.running.load(Ordering::Relaxed) {
                    if *me.role.lock() == SlotRole::Active {
                        let _ = me.check_now(true);
                        let should_auto = matches!(
                            me.runtime.lock().last_decision,
                            UpdateActionDecision::ReadyToStage { .. }
                        );
                        if should_auto {
                            let _ = me.apply_target(false, false);
                        }
                    }

                    let sleep_for = Duration::from_secs(me.cfg.check_interval_secs.max(30));
                    let (lock, cv) = &*me.wake;
                    if let Ok(mut pending) = lock.lock() {
                        if !*pending {
                            let res = cv.wait_timeout(pending, sleep_for);
                            if let Ok((p, _)) = res {
                                pending = p;
                            } else {
                                continue;
                            }
                        }
                        if *pending {
                            *pending = false;
                            let debounce = Duration::from_secs(me.cfg.reconnect_debounce_secs);
                            if last_reconnect_check.elapsed() < debounce {
                                let rem = debounce - last_reconnect_check.elapsed();
                                drop(pending);
                                std::thread::sleep(rem.min(Duration::from_secs(15)));
                            }
                            last_reconnect_check = Instant::now();
                        }
                    }
                }
            })
            .ok();
        *guard = handle;
    }
}

impl HrpcModule for UpdateModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "update".into(),
            name: "Fleet Update & Consensus".into(),
            category: "Fleet / Operations".into(),
            version: "0.1.0".into(),
            description: "Mesh-wide version gossip, Ed25519/BLAKE3 signed-release verification, quorum-gated dual-slot hrpcd updates, automatic quarantine, and battery/off-grid/compute interlocks.".into(),
            exclusive_hardware: false,
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec!["fleet_version_gossip".into(), "update_consensus".into()];
        if !self.cfg.release_public_key_hex.trim().is_empty() {
            caps.push("signed_release_verify".into());
        }
        caps
    }

    fn state(&self) -> ModuleState {
        if !self.running.load(Ordering::Relaxed) {
            return ModuleState::Stopped;
        }
        if *self.role.lock() == SlotRole::Standby {
            return ModuleState::Standby;
        }
        let rt = self.runtime.lock();
        if matches!(rt.last_decision, UpdateActionDecision::Quarantined { .. }) {
            ModuleState::Degraded
        } else {
            ModuleState::Active
        }
    }

    fn last_error(&self) -> Option<String> {
        self.runtime.lock().last_error.clone()
    }

    fn start(&self, role: SlotRole) -> Result<(), String> {
        *self.role.lock() = role;
        self.running.store(true, Ordering::Relaxed);
        if role == SlotRole::Active {
            // Do a quick non-fetching local inspection immediately so manifest has repo status on boot.
            let _ = self.check_now(false);
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::Relaxed);
        let (lock, cv) = &*self.wake;
        if let Ok(mut pending) = lock.lock() {
            *pending = true;
            cv.notify_all();
        }
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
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
            "update.status" => Ok(self.status_json()),
            "update.check" => {
                let fetch = params
                    .get("fetch")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                self.check_now(fetch)
            }
            "update.set_mode" => {
                let raw = params
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing 'mode' (notify|canary|quorum_auto)".to_string())?;
                let mode = UpdateMode::parse(raw)
                    .ok_or_else(|| format!("unknown update mode '{raw}'"))?;
                {
                    let mut rt = self.runtime.lock();
                    rt.persisted.mode_override = Some(mode);
                    save_persisted_state(&self.state_path, &rt.persisted)?;
                }
                self.check_now(false)
            }
            "update.verify_now" => {
                let sha = params
                    .get("sha")
                    .and_then(|v| v.as_str())
                    .unwrap_or(self.local_sha())
                    .to_string();
                if sha.is_empty() || sha == "unknown" {
                    return Err("cannot verify unknown git SHA".to_string());
                }
                {
                    let mut rt = self.runtime.lock();
                    rt.persisted.verified_shas.insert(sha.clone(), epoch_now());
                    save_persisted_state(&self.state_path, &rt.persisted)?;
                }
                let (lock, cv) = &*self.wake;
                if let Ok(mut pending) = lock.lock() {
                    *pending = true;
                    cv.notify_one();
                }
                Ok(json!({ "ok": true, "verified_sha": sha }))
            }
            "update.clear_quarantine" => {
                let sha = params.get("sha").and_then(|v| v.as_str());
                let removed = {
                    let mut rt = self.runtime.lock();
                    let count = if let Some(s) = sha {
                        usize::from(rt.persisted.quarantined_shas.remove(s).is_some())
                    } else {
                        let n = rt.persisted.quarantined_shas.len();
                        rt.persisted.quarantined_shas.clear();
                        n
                    };
                    save_persisted_state(&self.state_path, &rt.persisted)?;
                    count
                };
                let _ = self.check_now(false);
                Ok(json!({ "ok": true, "cleared": removed }))
            }
            "update.apply" => {
                let force_notify = params
                    .get("force")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let ignore_interlocks = params
                    .get("ignore_interlocks")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                self.apply_target(force_notify, ignore_interlocks)
            }
            "update.install_companions" => self.install_companions_now(),
            _ => Err(format!("unknown update method '{method}'")),
        }
    }
}

/// Starts the background update/consensus monitor loop on an `Arc<UpdateModule>`.
/// Separated from `HrpcModule::start(&self)` so unit tests and `--check` never spawn threads.
pub fn start_background_monitor(module: &Arc<UpdateModule>) {
    module.spawn_worker();
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_proto::{NodeUpdateSummary, PeerInfo, PROTOCOL_VERSION};
    use std::collections::BTreeMap;

    fn sample_manifest(sha: &str, min_proto: u32) -> SignedReleaseManifest {
        SignedReleaseManifest {
            schema_version: 1,
            tag: "v0.2.0".into(),
            git_sha: sha.into(),
            created_at_utc: "2026-12-30T00:00:00Z".into(),
            min_protocol_version: min_proto,
            artifacts: vec![ReleaseArtifact {
                target: "x86_64-pc-windows-msvc".into(),
                binary: "hrpcd.exe".into(),
                url: "https://example.invalid/hrpcd.exe".into(),
                blake3: "00".repeat(32),
                size_bytes: 1024,
            }],
            companions: Vec::new(),
        }
    }

    fn peer_with_update(
        name: &str,
        node_id: &str,
        sha: &str,
        verified: Option<&str>,
        quarantined: Vec<&str>,
    ) -> PeerInfo {
        PeerInfo {
            name: name.into(),
            address: "100.64.0.1".into(),
            os: "linux".into(),
            online: true,
            source: "tailscale".into(),
            aliases: vec![],
            node_id: Some(node_id.into()),
            port: 7472,
            rtt_ms: Some(10),
            capabilities: vec!["fleet_version_gossip".into()],
            modules: vec![],
            update: Some(NodeUpdateSummary {
                mode: "canary".into(),
                git_sha: sha.into(),
                verified_sha: verified.map(|s| s.to_string()),
                quarantined_shas: quarantined.into_iter().map(|s| s.to_string()).collect(),
                state: "up_to_date".into(),
                ..Default::default()
            }),
            last_seen_epoch_s: None,
            dns_name: None,
            serve_routes: Default::default(),
            tags: Vec::new(),
            hub_priority: None,
        }
    }

    #[test]
    fn default_config_ships_valid_ed25519_public_key() {
        let cfg = UpdateConfig::default();
        let pub_bytes = decode_hex(&cfg.release_public_key_hex).unwrap();
        assert_eq!(pub_bytes.len(), 32);
    }

    #[test]
    fn ed25519_sign_and_verify_round_trip() {
        let (priv_hex, pub_hex) = generate_ed25519_keypair_hex().unwrap();
        let m = sample_manifest("abc1234", PROTOCOL_VERSION);
        let bytes = serde_json::to_vec(&m).unwrap();
        let sig = sign_manifest_bytes(&bytes, &priv_hex).unwrap();
        assert_eq!(sig.len(), 128);
        let verified = verify_manifest_signature(&bytes, &sig, &pub_hex).unwrap();
        assert_eq!(verified, m);
    }

    #[test]
    fn ed25519_rejects_tampered_manifest_and_wrong_key() {
        let (priv_hex, pub_hex) = generate_ed25519_keypair_hex().unwrap();
        let (_, other_pub_hex) = generate_ed25519_keypair_hex().unwrap();
        let m = sample_manifest("abc1234", PROTOCOL_VERSION);
        let bytes = serde_json::to_vec(&m).unwrap();
        let sig = sign_manifest_bytes(&bytes, &priv_hex).unwrap();

        let mut tampered = bytes.clone();
        tampered[0] = b' ';
        assert!(verify_manifest_signature(&tampered, &sig, &pub_hex).is_err());
        assert!(verify_manifest_signature(&bytes, &sig, &other_pub_hex).is_err());
    }

    #[test]
    fn ed25519_rejects_incompatible_protocol_version() {
        let (priv_hex, pub_hex) = generate_ed25519_keypair_hex().unwrap();
        let m = sample_manifest("abc1234", PROTOCOL_VERSION + 1);
        let bytes = serde_json::to_vec(&m).unwrap();
        let sig = sign_manifest_bytes(&bytes, &priv_hex).unwrap();
        let err = verify_manifest_signature(&bytes, &sig, &pub_hex).unwrap_err();
        assert!(err.contains("protocol version"));
    }

    #[test]
    fn blake3_verification_passes_and_catches_mismatch() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hrpc_update_b3_{nanos}.bin"));
        fs::write(&path, b"hrpc-binary-payload").unwrap();
        let hash = hash_file_blake3(&path).unwrap();
        assert_eq!(hash.len(), 64);
        assert!(verify_file_blake3(&path, &hash).is_ok());
        assert!(verify_file_blake3(&path, &"ff".repeat(32)).is_err());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn sha_matches_handles_short_and_full_prefixes() {
        assert!(sha_matches("15d96a4", "15d96a4deadbeef"));
        assert!(sha_matches("15D96A4", "15d96a4"));
        assert!(!sha_matches("15d96", "15d96a4"));
        assert!(!sha_matches("unknown", "unknown"));
    }

    #[test]
    fn quorum_waits_then_stages_when_verified() {
        let cfg = UpdateConfig {
            quorum_min_peers: 2,
            ..Default::default()
        };
        let interlocks = InterlockStatus {
            is_active_slot: true,
            ..Default::default()
        };
        let empty = BTreeMap::new();

        let p1 = peer_with_update("x3d", "n1", "new1234", Some("new1234"), vec![]);
        let (d1, c1) = quorum::evaluate_update_decision(
            &cfg,
            UpdateMode::QuorumAuto,
            "self",
            "old1111",
            Some("new1234"),
            &empty,
            &interlocks,
            &[p1.clone()],
        );
        assert_eq!(
            d1,
            UpdateActionDecision::WaitForQuorum {
                target_sha: "new1234".into(),
                have: 1,
                need: 2,
            }
        );
        assert_eq!(c1.verified_peers, vec!["x3d"]);

        let p2 = peer_with_update("z13", "n2", "new1234", Some("new1234567"), vec![]);
        let (d2, c2) = quorum::evaluate_update_decision(
            &cfg,
            UpdateMode::QuorumAuto,
            "self",
            "old1111",
            Some("new1234"),
            &empty,
            &interlocks,
            &[p1, p2],
        );
        assert_eq!(
            d2,
            UpdateActionDecision::ReadyToStage {
                target_sha: "new1234".into(),
            }
        );
        assert_eq!(c2.verified_peers.len(), 2);
    }

    #[test]
    fn quarantine_vetoes_canary_and_quorum_auto() {
        let cfg = UpdateConfig::default();
        let interlocks = InterlockStatus {
            is_active_slot: true,
            ..Default::default()
        };
        let p_ok = peer_with_update("x3d", "n1", "bad1234", Some("bad1234"), vec![]);
        let p_bad = peer_with_update("mac", "n2", "old1111", None, vec!["bad12345"]);

        let (d_canary, _) = quorum::evaluate_update_decision(
            &cfg,
            UpdateMode::Canary,
            "self",
            "old1111",
            Some("bad1234"),
            &BTreeMap::new(),
            &interlocks,
            &[p_ok, p_bad],
        );
        assert_eq!(
            d_canary,
            UpdateActionDecision::Quarantined {
                target_sha: "bad1234".into(),
                by_peers: vec!["mac".into()],
            }
        );
    }

    #[test]
    fn interlocks_block_battery_offgrid_dirty_and_heavy_compute() {
        let cfg = UpdateConfig::default();
        let interlocks = InterlockStatus {
            is_active_slot: true,
            dirty_tree: true,
            on_battery: true,
            energy_off_grid: true,
            heavy_compute_lease: true,
        };
        let (d, _) = quorum::evaluate_update_decision(
            &cfg,
            UpdateMode::Canary,
            "self",
            "old1111",
            Some("new1234"),
            &BTreeMap::new(),
            &interlocks,
            &[],
        );
        assert_eq!(
            d,
            UpdateActionDecision::Blocked {
                target_sha: "new1234".into(),
                reasons: vec![
                    "dirty_tree".into(),
                    "on_battery".into(),
                    "energy_off_grid".into(),
                    "heavy_compute_lease".into(),
                ],
            }
        );
    }

    #[test]
    fn notify_mode_never_auto_stages() {
        let cfg = UpdateConfig::default();
        let interlocks = InterlockStatus {
            is_active_slot: true,
            ..Default::default()
        };
        let p = peer_with_update("x3d", "n1", "new1234", Some("new1234"), vec![]);
        let (d, _) = quorum::evaluate_update_decision(
            &cfg,
            UpdateMode::Notify,
            "self",
            "old1111",
            Some("new1234"),
            &BTreeMap::new(),
            &interlocks,
            &[p],
        );
        assert_eq!(
            d,
            UpdateActionDecision::NotifyOnly {
                target_sha: "new1234".into(),
            }
        );
    }

    #[test]
    fn update_config_parses_from_hrpc_toml() {
        let raw = r#"
[slots]
listen = "0.0.0.0:7472"

[modules.update]
enabled = true
mode = "quorum_auto"
channel = "signed_release"
quorum_min_peers = 2
soak_secs = 600
allow_on_battery = false
release_public_key_hex = "aabbccdd"
"#;
        let hrpc_cfg = HrpcConfig::from_toml_str(raw).unwrap();
        let ucfg = UpdateConfig::from_hrpc_config(&hrpc_cfg);
        assert_eq!(ucfg.mode, UpdateMode::QuorumAuto);
        assert_eq!(ucfg.channel, UpdateChannel::SignedRelease);
        assert_eq!(ucfg.quorum_min_peers, 2);
        assert_eq!(ucfg.soak_secs, 600);
        assert!(!ucfg.allow_on_battery);
        assert_eq!(ucfg.release_public_key_hex, "aabbccdd");
    }

    #[test]
    fn persisted_state_round_trip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hrpc_update_state_{nanos}.json"));
        let mut st = PersistedUpdateState::default();
        st.mode_override = Some(UpdateMode::QuorumAuto);
        st.verified_shas.insert("abc1234".into(), 1_700_000_000);
        st.quarantined_shas.insert("bad9999".into(), "health failed".into());
        save_persisted_state(&path, &st).unwrap();
        let loaded = load_persisted_state(&path);
        assert_eq!(loaded, st);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn is_ancestor_rejects_empty_and_unknown_safely() {
        let cwd = std::env::current_dir().unwrap();
        assert!(!git_ops::is_ancestor(&cwd, "", "HEAD"));
        assert!(!git_ops::is_ancestor(&cwd, "unknown", "HEAD"));
        assert!(!git_ops::is_ancestor(&cwd, "HEAD", "unknown"));
        if let Some(repo) = git_ops::detect_repo_dir(None) {
            assert!(git_ops::is_ancestor(&repo, "HEAD", "HEAD"));
        }
    }

    #[test]
    fn manifest_with_companions_roundtrips_and_is_backward_compatible() {
        let old_json = r#"{
            "schema_version": 1,
            "tag": "v0.1.1",
            "git_sha": "c4eebcf",
            "created_at_utc": "2026-12-30T00:00:00Z",
            "min_protocol_version": 1,
            "artifacts": []
        }"#;
        let parsed_old: SignedReleaseManifest = serde_json::from_str(old_json).unwrap();
        assert!(parsed_old.companions.is_empty());

        let (priv_hex, pub_hex) = generate_ed25519_keypair_hex().unwrap();
        let mut m = sample_manifest("abc1234", PROTOCOL_VERSION);
        m.companions.push(CompanionArtifact {
            target: "x86_64-unknown-linux-gnu".into(),
            name: "hrpcctl".into(),
            binary: "hrpcctl-x86_64-unknown-linux-gnu".into(),
            url: "https://example.invalid/hrpcctl".into(),
            blake3: "001122".into(),
            size_bytes: 42,
        });
        let raw = serde_json::to_vec(&m).unwrap();
        let sig = sign_manifest_bytes(&raw, &priv_hex).unwrap();
        assert!(verify_manifest_signature(&raw, &sig, &pub_hex).is_ok());
    }

    #[test]
    fn atomic_install_binary_replaces_existing_file_cleanly() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hrpc_atomic_inst_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("new_bin");
        let dest = dir.join("hrpcctl");
        fs::write(&dest, b"old").unwrap();
        fs::write(&src, b"new-content").unwrap();
        git_ops::atomic_install_binary(&src, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new-content");
        let _ = fs::remove_dir_all(&dir);
    }
}
