//! Xbox-Style Player Seats (`P1`–`P4`) & LAN System Link Lobby state.

use crate::profiles;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerSeat {
    pub seat: u8, // 1..=4
    pub profile_id: String,
    pub display_name: String,
    #[serde(default)]
    pub avatar_color: String,
    #[serde(default)]
    pub avatar_badge: String,
    #[serde(default)]
    pub kind: String,
    pub signed_in_at_utc: String,
    #[serde(default)]
    pub active_game_id: Option<String>,
    #[serde(default)]
    pub ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SeatState {
    pub seats: BTreeMap<u8, PlayerSeat>,
}

impl SeatState {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize active_seats: {e}"))?;
        fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("commit {}: {e}", path.display()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sign_in(
        &mut self,
        seat: u8,
        profile_id: &str,
        display_name: &str,
        avatar_color: &str,
        avatar_badge: &str,
        kind: &str,
        active_game_id: Option<String>,
    ) -> Result<PlayerSeat, String> {
        if !(1..=4).contains(&seat) {
            return Err("seat must be between 1 and 4 (P1..P4)".into());
        }
        let pid = profile_id.trim();
        if pid.is_empty() {
            return Err("profile_id cannot be empty".into());
        }
        // Moving a signed-in profile to a new seat clears its previous seat (Xbox-style single active seat per host).
        self.seats.retain(|&s, p| s == seat || p.profile_id != pid);

        let disp = if display_name.trim().is_empty() {
            pid.to_string()
        } else {
            display_name.trim().to_string()
        };
        let color = if avatar_color.trim().is_empty() {
            profiles::default_avatar_color(pid)
        } else {
            avatar_color.trim().to_string()
        };
        let badge = if avatar_badge.trim().is_empty() {
            profiles::default_avatar_badge(&disp)
        } else {
            avatar_badge
                .trim()
                .chars()
                .take(2)
                .collect::<String>()
                .to_ascii_uppercase()
        };
        let entry = PlayerSeat {
            seat,
            profile_id: pid.to_string(),
            display_name: disp,
            avatar_color: color,
            avatar_badge: badge,
            kind: if kind.trim().is_empty() {
                "friend".into()
            } else {
                kind.trim().to_string()
            },
            signed_in_at_utc: chrono::Utc::now().to_rfc3339(),
            active_game_id,
            ready: false,
        };
        self.seats.insert(seat, entry.clone());
        Ok(entry)
    }

    pub fn sign_out(&mut self, seat: Option<u8>, profile_id: Option<&str>) -> usize {
        let before = self.seats.len();
        if let Some(s) = seat {
            self.seats.remove(&s);
        } else if let Some(pid) = profile_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.seats.retain(|_, p| p.profile_id != pid);
        } else {
            self.seats.clear();
        }
        before.saturating_sub(self.seats.len())
    }

    pub fn to_json(&self, hostname: &str) -> Value {
        let list: Vec<&PlayerSeat> = self.seats.values().collect();
        json!({
            "ok": true,
            "hostname": hostname,
            "count": list.len(),
            "seats": list,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LobbyParticipant {
    pub key: String,
    pub display_name: String,
    pub profile_id: String,
    #[serde(default)]
    pub avatar_color: String,
    pub machine: String,
    #[serde(default)]
    pub seat: Option<u8>,
    #[serde(default)]
    pub parity_code: Option<String>,
    #[serde(default)]
    pub parity_match: bool,
    #[serde(default)]
    pub ready: bool,
    pub updated_at_utc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LanLobbySession {
    pub active: bool,
    pub session_id: String,
    pub mode: String, // "lan_link" | "couch_coop"
    pub game_id: String,
    pub game_title: String,
    pub host_node: String,
    pub host_lan_ip: String,
    pub join_address: String,
    pub target_parity_code: Option<String>,
    pub notes: String,
    pub started_at_utc: String,
    pub participants: BTreeMap<String, LobbyParticipant>,
}

impl LanLobbySession {
    pub fn load(vault: &Path) -> Self {
        let path = vault.join("lan_lobby.json");
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, vault: &Path) -> Result<(), String> {
        fs::create_dir_all(vault).map_err(|e| format!("mkdir {}: {e}", vault.display()))?;
        let path = vault.join("lan_lobby.json");
        let tmp = path.with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize lan_lobby.json: {e}"))?;
        fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        mode: &str,
        game_id: &str,
        game_title: &str,
        host_node: &str,
        host_lan_ip: &str,
        join_address: &str,
        target_parity_code: Option<String>,
        notes: &str,
    ) {
        let mode_norm = match mode.trim().to_ascii_lowercase().as_str() {
            "couch_coop" | "coop" | "local" => "couch_coop",
            _ => "lan_link",
        }
        .to_string();
        let ts = chrono::Utc::now().timestamp();
        self.active = true;
        self.session_id = format!("lan-{ts}");
        self.mode = mode_norm;
        self.game_id = game_id.to_string();
        self.game_title = game_title.to_string();
        self.host_node = host_node.to_string();
        self.host_lan_ip = host_lan_ip.to_string();
        self.join_address = join_address.trim().to_string();
        self.target_parity_code = target_parity_code.filter(|s| !s.trim().is_empty());
        self.notes = notes.trim().to_string();
        self.started_at_utc = chrono::Utc::now().to_rfc3339();
        self.participants.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_participant(
        &mut self,
        key: &str,
        display_name: &str,
        profile_id: &str,
        avatar_color: &str,
        machine: &str,
        seat: Option<u8>,
        parity_code: Option<&str>,
        ready: bool,
    ) -> LobbyParticipant {
        let cleaned_parity = parity_code
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());
        let parity_match = match (&self.target_parity_code, &cleaned_parity) {
            (Some(want), Some(got)) => want.eq_ignore_ascii_case(got),
            (None, Some(_)) => true,
            _ => false,
        };
        let color = if avatar_color.trim().is_empty() {
            profiles::default_avatar_color(profile_id)
        } else {
            avatar_color.trim().to_string()
        };
        let p = LobbyParticipant {
            key: key.to_string(),
            display_name: display_name.to_string(),
            profile_id: profile_id.to_string(),
            avatar_color: color,
            machine: if machine.trim().is_empty() {
                "LAN Device".into()
            } else {
                machine.trim().to_string()
            },
            seat,
            parity_code: cleaned_parity,
            parity_match,
            ready,
            updated_at_utc: chrono::Utc::now().to_rfc3339(),
        };
        self.participants.insert(key.to_string(), p.clone());
        p
    }

    pub fn stop(&mut self) {
        self.active = false;
        self.participants.clear();
    }

    pub fn to_json(&self) -> Value {
        let list: Vec<&LobbyParticipant> = self.participants.values().collect();
        let ready_count = list.iter().filter(|p| p.ready).count();
        json!({
            "active": self.active,
            "session_id": self.session_id,
            "mode": self.mode,
            "game_id": self.game_id,
            "game_title": self.game_title,
            "host_node": self.host_node,
            "host_lan_ip": self.host_lan_ip,
            "join_address": self.join_address,
            "target_parity_code": self.target_parity_code,
            "notes": self.notes,
            "started_at_utc": self.started_at_utc,
            "participant_count": list.len(),
            "ready_count": ready_count,
            "participants": list,
        })
    }
}
