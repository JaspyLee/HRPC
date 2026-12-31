//! Encrypted BLAKE3 save-relay delta spool, non-destructive quarantine, and quorum witness.

use hrpc_hal::ExternalStorageLayout;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SpoolConfig {
    pub root: PathBuf,
    pub max_spool_gb: u64,
    pub min_free_disk_gb: u64,
    pub min_sync_peers: u64,
    pub corruption_guard: bool,
    pub progress_guard: bool,
    pub max_entropy_drop_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpoolRevisionRecord {
    pub revision_seq: u64,
    pub peer_id: String,
    pub content_blake3: String,
    pub parent_revision_hash: Option<String>,
    pub size_bytes: u64,
    pub non_zero_entropy_bytes: Option<u64>,
    pub stored_at_utc: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpoolEntryMeta {
    pub profile_id: String,
    pub game_id: String,
    pub head_revision: u64,
    pub head_blake3: String,
    pub head_size_bytes: u64,
    pub head_entropy_bytes: Option<u64>,
    pub quorum_state: String,
    pub revisions: BTreeMap<u64, SpoolRevisionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveVote {
    pub peer_id: String,
    pub revision_seq: u64,
    pub content_blake3: String,
    pub parent_revision_hash: Option<String>,
    pub non_zero_entropy_bytes: Option<u64>,
    pub occupied_blocks: Option<u64>,
    pub cumulative_playtime_secs: Option<u64>,
    pub voted_at_utc: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PutDeltaRequest {
    pub profile_id: String,
    pub game_id: String,
    pub peer_id: String,
    pub revision_seq: u64,
    #[serde(default)]
    pub parent_revision_hash: Option<String>,
    pub ciphertext_blake3: String,
    #[serde(default)]
    pub non_zero_entropy_bytes: Option<u64>,
    #[serde(default)]
    pub matches_first_boot_baseline: bool,
    #[serde(default)]
    pub payload_b64: Option<String>,
    #[serde(default)]
    pub payload_hex: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GetDeltaRequest {
    pub profile_id: String,
    pub game_id: String,
    #[serde(default)]
    pub revision_seq: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuorumAttestRequest {
    pub profile_id: String,
    pub game_id: String,
    pub peer_id: String,
    pub revision_seq: u64,
    pub content_blake3: String,
    #[serde(default)]
    pub parent_revision_hash: Option<String>,
    #[serde(default)]
    pub non_zero_entropy_bytes: Option<u64>,
    #[serde(default)]
    pub occupied_blocks: Option<u64>,
    #[serde(default)]
    pub cumulative_playtime_secs: Option<u64>,
}

pub fn validate_id<'a>(raw: &'a str, label: &str) -> Result<&'a str, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 96 {
        return Err(format!("invalid {label}: must be 1..=96 characters"));
    }
    if s.contains("..") || s.contains('/') || s.contains('\\') {
        return Err(format!("invalid {label}: path traversal rejected"));
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "invalid {label}: only [A-Za-z0-9._-] characters are allowed"
        ));
    }
    Ok(s)
}

fn encode_b64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_b64(raw: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = raw.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte '{}'", b as char)),
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for quad in clean.chunks_exact(4) {
        let pad = quad.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 {
            return Err("invalid base64 padding".into());
        }
        let a = val(quad[0])?;
        let b = val(quad[1])?;
        let c = if quad[2] == b'=' { 0 } else { val(quad[2])? };
        let d = if quad[3] == b'=' { 0 } else { val(quad[3])? };
        let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | (d as u32);
        out.push((n >> 16) as u8);
        if quad[2] != b'=' {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if quad[3] != b'=' {
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

fn decode_hex(raw: &str) -> Result<Vec<u8>, String> {
    let s = raw.trim();
    if !s.len().is_multiple_of(2) {
        return Err("invalid hex length".into());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().chunks_exact(2) {
        let pair_str = std::str::from_utf8(pair).map_err(|_| "invalid utf8 hex".to_string())?;
        let byte = u8::from_str_radix(pair_str, 16)
            .map_err(|e| format!("invalid hex '{pair_str}': {e}"))?;
        out.push(byte);
    }
    Ok(out)
}

fn decode_payload(payload_b64: Option<&str>, payload_hex: Option<&str>) -> Result<Vec<u8>, String> {
    if let Some(b64) = payload_b64 {
        decode_b64(b64)
    } else if let Some(hex) = payload_hex {
        decode_hex(hex)
    } else {
        Err("provide 'payload_b64' or 'payload_hex'".into())
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f =
            File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
    }
    fs::rename(&tmp, path).map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(dir_size_bytes(&entry.path()));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

pub struct SaveRelaySpool {
    cfg: SpoolConfig,
    lock: Mutex<()>,
}

impl SaveRelaySpool {
    pub fn new(cfg: SpoolConfig) -> Self {
        Self {
            cfg,
            lock: Mutex::new(()),
        }
    }

    pub fn is_available(&self) -> bool {
        ExternalStorageLayout::new(&self.cfg.root, self.cfg.min_free_disk_gb, 0).is_available()
    }

    fn ensure_available(&self) -> Result<(), String> {
        if !self.is_available() {
            return Err(format!(
                "spool storage root '{}' is not mounted or unavailable",
                self.cfg.root.display()
            ));
        }
        Ok(())
    }

    fn deltas_dir(&self) -> PathBuf {
        self.cfg.root.join("deltas")
    }

    fn quarantine_dir(&self) -> PathBuf {
        self.cfg.root.join("quarantine")
    }

    fn votes_dir(&self) -> PathBuf {
        self.cfg.root.join("votes")
    }

    fn entry_dir(&self, profile_id: &str, game_id: &str) -> PathBuf {
        self.deltas_dir().join(profile_id).join(game_id)
    }

    fn votes_path(&self, profile_id: &str, game_id: &str) -> PathBuf {
        self.votes_dir().join(profile_id).join(format!("{game_id}.json"))
    }

    fn read_meta(&self, entry_dir: &Path) -> Option<SpoolEntryMeta> {
        let raw = fs::read_to_string(entry_dir.join("meta.json")).ok()?;
        serde_json::from_str(&raw).ok()
    }

    fn quarantine_blob(
        &self,
        profile_id: &str,
        game_id: &str,
        reason: &str,
        hash: &str,
        bytes: &[u8],
        detail: Value,
    ) -> Result<Value, String> {
        let ts = chrono::Utc::now().timestamp();
        let short_hash: String = hash.chars().take(12).collect();
        let q_dir = self
            .quarantine_dir()
            .join(profile_id)
            .join(game_id)
            .join(format!("{ts}_{short_hash}"));
        atomic_write_bytes(&q_dir.join("blob.bin"), bytes)?;
        let report = json!({
            "reason": reason,
            "profile_id": profile_id,
            "game_id": game_id,
            "ciphertext_blake3": hash,
            "size_bytes": bytes.len(),
            "quarantined_at_utc": chrono::Utc::now().to_rfc3339(),
            "detail": detail,
        });
        atomic_write_bytes(
            &q_dir.join("reason.json"),
            serde_json::to_string_pretty(&report)
                .unwrap_or_default()
                .as_bytes(),
        )?;
        Ok(json!({
            "ok": true,
            "status": "Quarantined",
            "reason": reason,
            "quarantine_path": q_dir,
            "ciphertext_blake3": hash,
            "detail": detail,
        }))
    }

    pub fn put_delta(&self, req: PutDeltaRequest) -> Result<Value, String> {
        let _guard = self.lock.lock();
        self.ensure_available()?;

        let profile_id = validate_id(&req.profile_id, "profile_id")?;
        let game_id = validate_id(&req.game_id, "game_id")?;
        let peer_id = validate_id(&req.peer_id, "peer_id")?;
        let expected_hash = req.ciphertext_blake3.trim().to_ascii_lowercase();
        if expected_hash.len() != 64 || !expected_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid ciphertext_blake3: expected 64-char hex digest".into());
        }

        let bytes = decode_payload(req.payload_b64.as_deref(), req.payload_hex.as_deref())?;
        if self.cfg.corruption_guard && bytes.is_empty() {
            return Err("corruption_guard rejected 0-byte save delta".into());
        }

        let actual_hash = blake3::hash(&bytes).to_hex().to_string();
        if actual_hash != expected_hash {
            return Err(format!(
                "BLAKE3 mismatch: expected {expected_hash}, computed {actual_hash}"
            ));
        }

        hrpc_hal::ensure_min_free_disk(&self.cfg.root, self.cfg.min_free_disk_gb)?;
        let current_bytes = dir_size_bytes(&self.deltas_dir())
            .saturating_add(dir_size_bytes(&self.quarantine_dir()));
        let quota_bytes = self.cfg.max_spool_gb.saturating_mul(1024 * 1024 * 1024);
        if current_bytes.saturating_add(bytes.len() as u64) > quota_bytes {
            return Err(format!(
                "spool quota exceeded: {} + {} > {} bytes",
                current_bytes,
                bytes.len(),
                quota_bytes
            ));
        }

        let entry_dir = self.entry_dir(profile_id, game_id);
        let mut meta = self.read_meta(&entry_dir).unwrap_or_else(|| SpoolEntryMeta {
            profile_id: profile_id.to_string(),
            game_id: game_id.to_string(),
            quorum_state: "DeferredWaitingForQuorum".to_string(),
            ..Default::default()
        });

        if meta.head_revision > 0 {
            if req.matches_first_boot_baseline {
                return self.quarantine_blob(
                    profile_id,
                    game_id,
                    "MatchedFirstBootBaseline",
                    &actual_hash,
                    &bytes,
                    json!({ "head_revision": meta.head_revision, "head_blake3": meta.head_blake3 }),
                );
            }
            if req.parent_revision_hash.as_deref() != Some(meta.head_blake3.as_str()) {
                return self.quarantine_blob(
                    profile_id,
                    game_id,
                    "PotentialNewGameOverwrite",
                    &actual_hash,
                    &bytes,
                    json!({
                        "expected_parent": meta.head_blake3,
                        "provided_parent": req.parent_revision_hash,
                    }),
                );
            }
            if self.cfg.progress_guard
                && let (Some(prev_e), Some(new_e)) =
                    (meta.head_entropy_bytes, req.non_zero_entropy_bytes)
                && prev_e > 0
                && new_e < prev_e
            {
                let drop_pct = ((prev_e - new_e) as f64 / prev_e as f64) * 100.0;
                if drop_pct > self.cfg.max_entropy_drop_pct {
                    return self.quarantine_blob(
                        profile_id,
                        game_id,
                        "EntropyRegression",
                        &actual_hash,
                        &bytes,
                        json!({
                            "prev_entropy_bytes": prev_e,
                            "new_entropy_bytes": new_e,
                            "drop_pct": (drop_pct * 100.0).round() / 100.0,
                            "max_entropy_drop_pct": self.cfg.max_entropy_drop_pct,
                        }),
                    );
                }
            }
        }

        let rev_seq = if req.revision_seq > 0 {
            req.revision_seq
        } else {
            meta.head_revision.saturating_add(1)
        };
        let blob_path = entry_dir.join(format!("rev_{rev_seq}.bin"));
        atomic_write_bytes(&blob_path, &bytes)?;

        meta.head_revision = rev_seq;
        meta.head_blake3 = actual_hash.clone();
        meta.head_size_bytes = bytes.len() as u64;
        meta.head_entropy_bytes = req.non_zero_entropy_bytes;
        meta.revisions.insert(
            rev_seq,
            SpoolRevisionRecord {
                revision_seq: rev_seq,
                peer_id: peer_id.to_string(),
                content_blake3: actual_hash.clone(),
                parent_revision_hash: req.parent_revision_hash,
                size_bytes: bytes.len() as u64,
                non_zero_entropy_bytes: req.non_zero_entropy_bytes,
                stored_at_utc: chrono::Utc::now().to_rfc3339(),
            },
        );
        atomic_write_bytes(
            &entry_dir.join("meta.json"),
            serde_json::to_string_pretty(&meta)
                .unwrap_or_default()
                .as_bytes(),
        )?;

        Ok(json!({
            "ok": true,
            "status": "Spooled",
            "profile_id": profile_id,
            "game_id": game_id,
            "revision_seq": rev_seq,
            "ciphertext_blake3": actual_hash,
            "size_bytes": bytes.len(),
            "quorum_state": meta.quorum_state,
        }))
    }

    pub fn get_delta(&self, req: GetDeltaRequest) -> Result<Value, String> {
        let _guard = self.lock.lock();
        self.ensure_available()?;

        let profile_id = validate_id(&req.profile_id, "profile_id")?;
        let game_id = validate_id(&req.game_id, "game_id")?;
        let entry_dir = self.entry_dir(profile_id, game_id);
        let meta = self
            .read_meta(&entry_dir)
            .ok_or_else(|| format!("no spooled deltas for '{profile_id}/{game_id}'"))?;
        let rev_seq = req.revision_seq.unwrap_or(meta.head_revision);
        let rec = meta
            .revisions
            .get(&rev_seq)
            .ok_or_else(|| format!("revision {rev_seq} not found for '{profile_id}/{game_id}'"))?;
        let bytes = fs::read(entry_dir.join(format!("rev_{rev_seq}.bin")))
            .map_err(|e| format!("read spooled delta: {e}"))?;
        let actual_hash = blake3::hash(&bytes).to_hex().to_string();
        if actual_hash != rec.content_blake3 {
            return Err(format!(
                "stored delta integrity error for '{profile_id}/{game_id}' rev {rev_seq}: expected {}, got {actual_hash}",
                rec.content_blake3
            ));
        }

        Ok(json!({
            "ok": true,
            "profile_id": profile_id,
            "game_id": game_id,
            "revision_seq": rev_seq,
            "ciphertext_blake3": actual_hash,
            "size_bytes": bytes.len(),
            "quorum_state": meta.quorum_state,
            "payload_b64": encode_b64(&bytes),
        }))
    }

    pub fn list_entries(&self) -> Result<Vec<Value>, String> {
        let _guard = self.lock.lock();
        if !self.is_available() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let Ok(profiles) = fs::read_dir(self.deltas_dir()) else {
            return Ok(out);
        };
        for prof in profiles.flatten() {
            if !prof.path().is_dir() {
                continue;
            }
            let Ok(games) = fs::read_dir(prof.path()) else {
                continue;
            };
            for game in games.flatten() {
                if !game.path().is_dir() {
                    continue;
                }
                if let Some(meta) = self.read_meta(&game.path()) {
                    out.push(json!({
                        "profile_id": meta.profile_id,
                        "game_id": meta.game_id,
                        "head_revision": meta.head_revision,
                        "content_blake3": meta.head_blake3,
                        "size_bytes": meta.head_size_bytes,
                        "quorum_state": meta.quorum_state,
                    }));
                }
            }
        }
        Ok(out)
    }

    pub fn quorum_attest(&self, req: QuorumAttestRequest) -> Result<Value, String> {
        let _guard = self.lock.lock();
        self.ensure_available()?;

        let profile_id = validate_id(&req.profile_id, "profile_id")?;
        let game_id = validate_id(&req.game_id, "game_id")?;
        let peer_id = validate_id(&req.peer_id, "peer_id")?;
        let hash = req.content_blake3.trim().to_ascii_lowercase();
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid content_blake3: expected 64-char hex digest".into());
        }

        let v_path = self.votes_path(profile_id, game_id);
        let mut votes: BTreeMap<String, SaveVote> = fs::read_to_string(&v_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        votes.insert(
            peer_id.to_string(),
            SaveVote {
                peer_id: peer_id.to_string(),
                revision_seq: req.revision_seq,
                content_blake3: hash.clone(),
                parent_revision_hash: req.parent_revision_hash,
                non_zero_entropy_bytes: req.non_zero_entropy_bytes,
                occupied_blocks: req.occupied_blocks,
                cumulative_playtime_secs: req.cumulative_playtime_secs,
                voted_at_utc: chrono::Utc::now().to_rfc3339(),
            },
        );
        atomic_write_bytes(
            &v_path,
            serde_json::to_string_pretty(&votes)
                .unwrap_or_default()
                .as_bytes(),
        )?;

        let distinct_hashes: BTreeSet<&str> = votes
            .values()
            .map(|v| v.content_blake3.as_str())
            .collect();
        let agreeing = votes
            .values()
            .filter(|v| v.revision_seq == req.revision_seq && v.content_blake3 == hash)
            .count() as u64;

        let state = if distinct_hashes.len() > 1 {
            "ConflictDivergentBranches"
        } else if agreeing >= self.cfg.min_sync_peers {
            "QuorumReached"
        } else {
            "DeferredWaitingForQuorum"
        };

        let entry_dir = self.entry_dir(profile_id, game_id);
        if let Some(mut meta) = self.read_meta(&entry_dir) {
            meta.quorum_state = state.to_string();
            let _ = atomic_write_bytes(
                &entry_dir.join("meta.json"),
                serde_json::to_string_pretty(&meta)
                    .unwrap_or_default()
                    .as_bytes(),
            );
        }

        Ok(json!({
            "ok": true,
            "profile_id": profile_id,
            "game_id": game_id,
            "state": state,
            "agreeing_peers": agreeing,
            "min_sync_peers": self.cfg.min_sync_peers,
            "distinct_hashes": distinct_hashes.len(),
            "total_votes": votes.len(),
        }))
    }

    pub fn status_json(&self) -> Value {
        let available = self.is_available();
        let used_bytes = if available {
            dir_size_bytes(&self.deltas_dir()).saturating_add(dir_size_bytes(&self.quarantine_dir()))
        } else {
            0
        };
        let entry_count = if available {
            self.list_entries().map(|v| v.len()).unwrap_or(0)
        } else {
            0
        };
        let disk = if available {
            hrpc_hal::disk_space(&self.cfg.root).ok()
        } else {
            None
        };
        json!({
            "available": available,
            "spool_dir": self.cfg.root,
            "used_bytes": used_bytes,
            "max_spool_gb": self.cfg.max_spool_gb,
            "min_free_disk_gb": self.cfg.min_free_disk_gb,
            "entry_count": entry_count,
            "disk_available_gb": disk.map(|d| (d.available_gb() * 100.0).round() / 100.0),
        })
    }
}
