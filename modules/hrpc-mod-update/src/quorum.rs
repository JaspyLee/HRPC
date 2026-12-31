//! Fleet consensus, quorum evaluation, and quarantine veto logic.

use crate::types::{
    FleetConsensus, InterlockStatus, PeerVersionRow, UpdateActionDecision, UpdateConfig, UpdateMode,
};
use crate::verify::sha_matches;
use hrpc_proto::PeerInfo;
use std::collections::BTreeMap;

pub fn evaluate_update_decision(
    cfg: &UpdateConfig,
    effective_mode: UpdateMode,
    local_node_id: &str,
    local_sha: &str,
    candidate_sha: Option<&str>,
    local_quarantined: &BTreeMap<String, String>,
    interlocks: &InterlockStatus,
    peers: &[PeerInfo],
) -> (UpdateActionDecision, FleetConsensus) {
    let mut rows = Vec::new();
    let mut verified_peers = Vec::new();
    let mut quarantined_by = Vec::new();
    let mut online_hrpc_peers = 0usize;

    if let Some(target) = candidate_sha
        && local_quarantined
            .keys()
            .any(|q| sha_matches(q, target))
    {
        quarantined_by.push("local".to_string());
    }

    for p in peers {
        if !p.online {
            continue;
        }
        if p.node_id.as_deref() == Some(local_node_id) {
            continue;
        }
        if p.update.is_none() && p.modules.is_empty() && p.capabilities.is_empty() {
            continue;
        }
        online_hrpc_peers += 1;

        let upd = p.update.as_ref();
        let row = PeerVersionRow {
            name: p.name.clone(),
            os: p.os.clone(),
            online: true,
            git_sha: upd.map(|u| u.git_sha.clone()),
            mode: upd.map(|u| u.mode.clone()),
            state: upd.map(|u| u.state.clone()),
            verified_sha: upd.and_then(|u| u.verified_sha.clone()),
            quarantined_shas: upd
                .map(|u| u.quarantined_shas.clone())
                .unwrap_or_default(),
            commits_behind: upd.and_then(|u| u.commits_behind),
            dirty_tree: upd.map(|u| u.dirty_tree).unwrap_or(false),
        };

        if let Some(target) = candidate_sha {
            if row
                .quarantined_shas
                .iter()
                .any(|q| sha_matches(q, target))
            {
                quarantined_by.push(p.name.clone());
            }
            if row
                .verified_sha
                .as_deref()
                .is_some_and(|v| sha_matches(v, target))
            {
                verified_peers.push(p.name.clone());
            }
        }
        rows.push(row);
    }

    rows.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    verified_peers.sort();
    quarantined_by.sort();

    let consensus = FleetConsensus {
        candidate_sha: candidate_sha.map(|s| s.to_string()),
        verified_peers: verified_peers.clone(),
        quarantined_by: quarantined_by.clone(),
        required_quorum: cfg.quorum_min_peers,
        online_hrpc_peers,
        peers: rows,
    };

    let Some(target) = candidate_sha.filter(|s| !s.trim().is_empty() && *s != "unknown") else {
        return (UpdateActionDecision::UpToDate, consensus);
    };

    // Quarantine veto always takes precedence over mode, quorum, or local state.
    if !quarantined_by.is_empty() {
        return (
            UpdateActionDecision::Quarantined {
                target_sha: target.to_string(),
                by_peers: quarantined_by,
            },
            consensus,
        );
    }

    if sha_matches(local_sha, target) {
        return (UpdateActionDecision::UpToDate, consensus);
    }

    let blocked = interlocks.blocked_reasons(cfg);
    let decision = match effective_mode {
        UpdateMode::Notify => UpdateActionDecision::NotifyOnly {
            target_sha: target.to_string(),
        },
        UpdateMode::Canary => {
            if !blocked.is_empty() {
                UpdateActionDecision::Blocked {
                    target_sha: target.to_string(),
                    reasons: blocked,
                }
            } else {
                UpdateActionDecision::ReadyToStage {
                    target_sha: target.to_string(),
                }
            }
        }
        UpdateMode::QuorumAuto => {
            if verified_peers.len() < cfg.quorum_min_peers {
                UpdateActionDecision::WaitForQuorum {
                    target_sha: target.to_string(),
                    have: verified_peers.len(),
                    need: cfg.quorum_min_peers,
                }
            } else if !blocked.is_empty() {
                UpdateActionDecision::Blocked {
                    target_sha: target.to_string(),
                    reasons: blocked,
                }
            } else {
                UpdateActionDecision::ReadyToStage {
                    target_sha: target.to_string(),
                }
            }
        }
    };

    (decision, consensus)
}
