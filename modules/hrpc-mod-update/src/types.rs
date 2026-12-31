//! Types and configuration for `hrpc-mod-update`.

use hrpc_core::HrpcConfig;
use hrpc_proto::DEFAULT_EDGE_PORT;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const DEFAULT_RELEASE_MANIFEST_URL: &str =
    "https://github.com/JaspyLee/HRPC/releases/latest/download/hrpc-release-manifest.json";

/// Official Ed25519 public key (32 bytes hex) used to verify HRPC GitHub Release manifests.
pub const DEFAULT_RELEASE_PUBLIC_KEY_HEX: &str =
    "a8e3c151288905babad5002eb5a561e45f92b5a6f0f201642d6e14603e1d03b6";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// Gossip versions and show update availability without staging or swapping.
    #[default]
    Notify,
    /// Stage & hot-swap `hrpcd` automatically without waiting for peer quorum.
    Canary,
    /// Stage & hot-swap `hrpcd` only after `quorum_min_peers` healthy peers verify the target SHA.
    QuorumAuto,
}

impl UpdateMode {
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateMode::Notify => "notify",
            UpdateMode::Canary => "canary",
            UpdateMode::QuorumAuto => "quorum_auto",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            UpdateMode::Notify => "Notify",
            UpdateMode::Canary => "Canary",
            UpdateMode::QuorumAuto => "Quorum Auto",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "notify" | "manual" | "off" => Some(UpdateMode::Notify),
            "canary" => Some(UpdateMode::Canary),
            "quorum_auto" | "quorum" | "auto" => Some(UpdateMode::QuorumAuto),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Auto,
    SignedRelease,
    GitSource,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateChannel::Auto => "auto",
            UpdateChannel::SignedRelease => "signed_release",
            UpdateChannel::GitSource => "git_source",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "auto" => Some(UpdateChannel::Auto),
            "signed_release" | "release" | "signed" => Some(UpdateChannel::SignedRelease),
            "git_source" | "git" | "source" => Some(UpdateChannel::GitSource),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    pub mode: UpdateMode,
    pub channel: UpdateChannel,
    pub repo_dir: Option<PathBuf>,
    pub remote: String,
    pub branch: String,
    pub release_manifest_url: String,
    pub release_public_key_hex: String,
    pub check_interval_secs: u64,
    pub reconnect_debounce_secs: u64,
    pub quorum_min_peers: usize,
    pub soak_secs: u64,
    pub allow_on_battery: bool,
    pub allow_during_off_grid: bool,
    pub allow_during_heavy_compute: bool,
    pub allow_dirty_tree: bool,
    pub sync_both_slots: bool,
    pub edge_url: String,
    #[serde(default)]
    pub bin_dir: Option<PathBuf>,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            mode: UpdateMode::Notify,
            channel: UpdateChannel::Auto,
            repo_dir: None,
            remote: "origin".to_string(),
            branch: "main".to_string(),
            release_manifest_url: DEFAULT_RELEASE_MANIFEST_URL.to_string(),
            release_public_key_hex: DEFAULT_RELEASE_PUBLIC_KEY_HEX.to_string(),
            check_interval_secs: 300,
            reconnect_debounce_secs: 30,
            quorum_min_peers: 1,
            soak_secs: 300,
            allow_on_battery: false,
            allow_during_off_grid: false,
            allow_during_heavy_compute: false,
            allow_dirty_tree: false,
            sync_both_slots: true,
            edge_url: format!("http://127.0.0.1:{DEFAULT_EDGE_PORT}"),
            bin_dir: None,
        }
    }
}

fn edge_url_from_listen(listen: &str) -> String {
    let port = listen
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(DEFAULT_EDGE_PORT);
    format!("http://127.0.0.1:{port}")
}

impl UpdateConfig {
    pub fn from_hrpc_config(cfg: &HrpcConfig) -> Self {
        let mut out = Self {
            edge_url: edge_url_from_listen(&cfg.listen),
            ..Self::default()
        };
        if let Some(m) = cfg.module_str("update", "mode").and_then(UpdateMode::parse) {
            out.mode = m;
        }
        if let Some(c) = cfg
            .module_str("update", "channel")
            .and_then(UpdateChannel::parse)
        {
            out.channel = c;
        }
        if let Some(dir) = cfg.module_str("update", "repo_dir") {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                out.repo_dir = Some(PathBuf::from(trimmed));
            }
        }
        if let Some(r) = cfg.module_str("update", "remote") {
            let trimmed = r.trim();
            if !trimmed.is_empty() {
                out.remote = trimmed.to_string();
            }
        }
        if let Some(b) = cfg.module_str("update", "branch") {
            let trimmed = b.trim();
            if !trimmed.is_empty() {
                out.branch = trimmed.to_string();
            }
        }
        if let Some(u) = cfg.module_str("update", "release_manifest_url") {
            let trimmed = u.trim();
            if !trimmed.is_empty() {
                out.release_manifest_url = trimmed.to_string();
            }
        }
        if let Some(pk) = cfg.module_str("update", "release_public_key_hex") {
            out.release_public_key_hex = pk.trim().to_string();
        }
        if let Some(v) = cfg.module_u64("update", "check_interval_secs") {
            out.check_interval_secs = v.max(30);
        }
        if let Some(v) = cfg.module_u64("update", "reconnect_debounce_secs") {
            out.reconnect_debounce_secs = v.max(5);
        }
        if let Some(v) = cfg.module_u64("update", "quorum_min_peers") {
            out.quorum_min_peers = (v as usize).max(1);
        }
        if let Some(v) = cfg.module_u64("update", "soak_secs") {
            out.soak_secs = v;
        }
        if let Some(v) = cfg.module_bool("update", "allow_on_battery") {
            out.allow_on_battery = v;
        }
        if let Some(v) = cfg.module_bool("update", "allow_during_off_grid") {
            out.allow_during_off_grid = v;
        }
        if let Some(v) = cfg.module_bool("update", "allow_during_heavy_compute") {
            out.allow_during_heavy_compute = v;
        }
        if let Some(v) = cfg.module_bool("update", "allow_dirty_tree") {
            out.allow_dirty_tree = v;
        }
        if let Some(v) = cfg.module_bool("update", "sync_both_slots") {
            out.sync_both_slots = v;
        }
        if let Some(dir) = cfg.module_str("update", "bin_dir") {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                out.bin_dir = Some(PathBuf::from(trimmed));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildIdentity {
    pub git_sha: String,
    pub git_branch: String,
    pub build_target: String,
    pub binary_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseArtifact {
    pub target: String,
    pub binary: String,
    pub url: String,
    pub blake3: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionArtifact {
    pub target: String,
    pub name: String,
    pub binary: String,
    pub url: String,
    pub blake3: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionInstallResult {
    pub name: String,
    pub path: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedReleaseManifest {
    pub schema_version: u32,
    pub tag: String,
    pub git_sha: String,
    pub created_at_utc: String,
    pub min_protocol_version: u32,
    pub artifacts: Vec<ReleaseArtifact>,
    #[serde(default)]
    pub companions: Vec<CompanionArtifact>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedUpdateState {
    pub mode_override: Option<UpdateMode>,
    pub verified_shas: BTreeMap<String, u64>,
    pub quarantined_shas: BTreeMap<String, String>,
    pub last_attempted_sha: Option<String>,
    pub last_deploy_epoch_s: Option<u64>,
    pub pending_ui_update_sha: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterlockStatus {
    pub is_active_slot: bool,
    pub dirty_tree: bool,
    pub on_battery: bool,
    pub energy_off_grid: bool,
    pub heavy_compute_lease: bool,
}

impl InterlockStatus {
    pub fn blocked_reasons(&self, cfg: &UpdateConfig) -> Vec<String> {
        let mut reasons = Vec::new();
        if !self.is_active_slot {
            reasons.push("standby_slot".to_string());
        }
        if self.dirty_tree && !cfg.allow_dirty_tree {
            reasons.push("dirty_tree".to_string());
        }
        if self.on_battery && !cfg.allow_on_battery {
            reasons.push("on_battery".to_string());
        }
        if self.energy_off_grid && !cfg.allow_during_off_grid {
            reasons.push("energy_off_grid".to_string());
        }
        if self.heavy_compute_lease && !cfg.allow_during_heavy_compute {
            reasons.push("heavy_compute_lease".to_string());
        }
        reasons
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerVersionRow {
    pub name: String,
    pub os: String,
    pub online: bool,
    pub git_sha: Option<String>,
    pub mode: Option<String>,
    pub state: Option<String>,
    pub verified_sha: Option<String>,
    pub quarantined_shas: Vec<String>,
    pub commits_behind: Option<u32>,
    pub dirty_tree: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FleetConsensus {
    pub candidate_sha: Option<String>,
    pub verified_peers: Vec<String>,
    pub quarantined_by: Vec<String>,
    pub required_quorum: usize,
    pub online_hrpc_peers: usize,
    pub peers: Vec<PeerVersionRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum UpdateActionDecision {
    UpToDate,
    NotifyOnly { target_sha: String },
    WaitForQuorum { target_sha: String, have: usize, need: usize },
    Blocked { target_sha: String, reasons: Vec<String> },
    Quarantined { target_sha: String, by_peers: Vec<String> },
    ReadyToStage { target_sha: String },
}

impl UpdateActionDecision {
    pub fn state_str(&self) -> &'static str {
        match self {
            UpdateActionDecision::UpToDate => "up_to_date",
            UpdateActionDecision::NotifyOnly { .. } => "update_available",
            UpdateActionDecision::WaitForQuorum { .. } => "waiting_quorum",
            UpdateActionDecision::Blocked { .. } => "blocked",
            UpdateActionDecision::Quarantined { .. } => "quarantined",
            UpdateActionDecision::ReadyToStage { .. } => "ready_to_stage",
        }
    }
}
