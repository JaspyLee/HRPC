//! Closed-loop 4-tier (+ 4a/4b) off-grid policy engine with hysteresis, dwell timers,
//! and lightweight TCP `WanHealthMonitor` for the 12V DC Fiber ONT + C4000XG rail.

use crate::types::{EnergySnapshot, EnergyTier, PolicyConfig, WanBackupConfig, WanState};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct PolicyDecision {
    pub tier: EnergyTier,
    pub time_in_tier_secs: u64,
    pub pinned: bool,
    pub pin_remaining_secs: Option<u64>,
    pub recommended_action: &'static str,
}

pub struct PolicyEngine {
    cfg: PolicyConfig,
    wan_min_soc_pct: f32,
    active_tier: EnergyTier,
    entered_at: Instant,
    pinned: Option<(EnergyTier, Option<Instant>)>,
}

impl PolicyEngine {
    pub fn new(cfg: PolicyConfig, wan_min_soc_pct: f32) -> Self {
        Self {
            cfg,
            wan_min_soc_pct,
            active_tier: EnergyTier::Tier1GridSurplus,
            entered_at: Instant::now(),
            pinned: None,
        }
    }

    pub fn active_tier(&self) -> EnergyTier {
        self.active_tier
    }

    pub fn pin(&mut self, tier: EnergyTier, ttl_secs: Option<u64>, now: Instant) {
        let expires = ttl_secs.map(|s| now + Duration::from_secs(s));
        self.pinned = Some((tier, expires));
        if self.active_tier != tier {
            self.active_tier = tier;
            self.entered_at = now;
        }
    }

    pub fn clear_pin(&mut self) {
        self.pinned = None;
    }

    pub fn evaluate(
        &mut self,
        snap: &EnergySnapshot,
        wan_state: WanState,
        now: Instant,
    ) -> PolicyDecision {
        if let Some((pin_tier, exp)) = self.pinned {
            if let Some(deadline) = exp
                && now >= deadline
            {
                self.pinned = None;
            } else {
                let rem = exp.map(|d| d.saturating_duration_since(now).as_secs());
                return PolicyDecision {
                    tier: pin_tier,
                    time_in_tier_secs: now.saturating_duration_since(self.entered_at).as_secs(),
                    pinned: true,
                    pin_remaining_secs: rem,
                    recommended_action: action_for_tier(pin_tier),
                };
            }
        }

        let desired = self.compute_target_tier(snap, wan_state);
        if desired != self.active_tier {
            let is_upgrade = tier_rank(desired) < tier_rank(self.active_tier);
            let elapsed = now.saturating_duration_since(self.entered_at).as_secs();
            // Drop down immediately on worsening power/grid loss; require dwell time to recover upward
            // so passing clouds never thrash desktop PCs or the AC inverter.
            if !is_upgrade || elapsed >= self.cfg.dwell_secs {
                self.active_tier = desired;
                self.entered_at = now;
            }
        }

        PolicyDecision {
            tier: self.active_tier,
            time_in_tier_secs: now.saturating_duration_since(self.entered_at).as_secs(),
            pinned: false,
            pin_remaining_secs: None,
            recommended_action: action_for_tier(self.active_tier),
        }
    }

    fn compute_target_tier(&self, snap: &EnergySnapshot, wan_state: WanState) -> EnergyTier {
        let h = self.cfg.hysteresis_pct;
        let t1 = self.cfg.tier1_min_soc_pct;
        let t2 = self.cfg.tier2_min_soc_pct;
        let t3 = self.cfg.tier3_min_soc_pct;

        // Grid present always restores Tier 1
        if snap.grid_present {
            return EnergyTier::Tier1GridSurplus;
        }

        let soc = snap.soc_pct;
        let upward_from_t2 = soc >= (t1 + h) && snap.net_power_w > 50.0;
        let upward_from_t3 = soc >= (t2 + h);
        let upward_from_t4 = soc >= (t3 + h + 5.0) && snap.pv_input_w > 100.0;

        let stay_t1 = self.active_tier == EnergyTier::Tier1GridSurplus && soc >= (t1 - h);
        if (soc >= t1 && snap.net_power_w > 50.0) || upward_from_t2 || stay_t1 {
            return EnergyTier::Tier1GridSurplus;
        }

        if soc >= t2 && (self.active_tier != EnergyTier::Tier3Essential || upward_from_t3) {
            return if matches!(
                self.active_tier,
                EnergyTier::Tier4aDcWanLora | EnergyTier::Tier4bSurvivalBeacon
            ) && !upward_from_t4
            {
                self.tier4_variant(soc, wan_state)
            } else {
                EnergyTier::Tier2Conserve
            };
        }

        if soc >= t3 {
            if matches!(
                self.active_tier,
                EnergyTier::Tier4aDcWanLora | EnergyTier::Tier4bSurvivalBeacon
            ) && !upward_from_t4
            {
                return self.tier4_variant(soc, wan_state);
            }
            return EnergyTier::Tier3Essential;
        }

        self.tier4_variant(soc, wan_state)
    }

    fn tier4_variant(&self, soc: f32, wan_state: WanState) -> EnergyTier {
        if wan_state == WanState::OutageFiberActive && soc >= self.wan_min_soc_pct {
            EnergyTier::Tier4aDcWanLora
        } else {
            EnergyTier::Tier4bSurvivalBeacon
        }
    }
}

fn tier_rank(t: EnergyTier) -> u8 {
    match t {
        EnergyTier::Tier1GridSurplus => 1,
        EnergyTier::Tier2Conserve => 2,
        EnergyTier::Tier3Essential => 3,
        EnergyTier::Tier4aDcWanLora => 4,
        EnergyTier::Tier4bSurvivalBeacon => 5,
    }
}

fn action_for_tier(t: EnergyTier) -> &'static str {
    match t {
        EnergyTier::Tier1GridSurplus => "Full fleet compute & burst workers permitted",
        EnergyTier::Tier2Conserve => "Pause GPU training; shift desktops to eco; prefer low-watt hub LLM",
        EnergyTier::Tier3Essential => "Suspend heavy desktops; keep hub, 12V fiber WAN & Station G3 live",
        EnergyTier::Tier4aDcWanLora => "Sleep AC hub & shed inverter (if opted in); keep 12V DC ONT/C4000XG + RPi/LoRa live",
        EnergyTier::Tier4bSurvivalBeacon => "Pure survival beacon (<5W DC RPi + Station G3 LoRa); re-probe fiber periodically",
    }
}

#[derive(Debug, Clone)]
pub struct WanProbeReport {
    pub state: WanState,
    pub last_rtt_ms: Option<u64>,
    pub outage_down_secs: u64,
    pub last_target: Option<String>,
}

pub struct WanHealthMonitor {
    cfg: WanBackupConfig,
    state: WanState,
    first_failure_at: Option<Instant>,
    last_rtt_ms: Option<u64>,
    last_target: Option<String>,
}

impl WanHealthMonitor {
    pub fn new(cfg: WanBackupConfig) -> Self {
        Self {
            cfg,
            state: WanState::GridUp,
            first_failure_at: None,
            last_rtt_ms: None,
            last_target: None,
        }
    }

    pub fn report(&self, now: Instant) -> WanProbeReport {
        WanProbeReport {
            state: self.state,
            last_rtt_ms: self.last_rtt_ms,
            outage_down_secs: self
                .first_failure_at
                .map(|t| now.saturating_duration_since(t).as_secs())
                .unwrap_or(0),
            last_target: self.last_target.clone(),
        }
    }

    pub fn update(&mut self, grid_present: bool, run_probe: bool, now: Instant) -> WanProbeReport {
        if grid_present || !self.cfg.enabled {
            self.state = WanState::GridUp;
            self.first_failure_at = None;
            return self.report(now);
        }

        if run_probe {
            match probe_any_target(&self.cfg.probe_targets) {
                Some((target, rtt_ms)) => {
                    self.first_failure_at = None;
                    self.last_target = Some(target);
                    self.last_rtt_ms = Some(rtt_ms);
                    self.state = WanState::OutageFiberActive;
                }
                None => {
                    self.last_rtt_ms = None;
                    let start = *self.first_failure_at.get_or_insert(now);
                    let down = now.saturating_duration_since(start).as_secs();
                    self.state = if down >= self.cfg.fiber_down_grace_secs {
                        WanState::OutageFiberDead
                    } else {
                        WanState::OutageFiberActive
                    };
                }
            }
        } else if self.state == WanState::GridUp {
            self.state = WanState::OutageFiberActive;
        }

        self.report(now)
    }
}

fn probe_any_target(targets: &[String]) -> Option<(String, u64)> {
    let timeout = Duration::from_millis(1200);
    for t in targets {
        let addr_str = if t.contains(':') {
            t.clone()
        } else {
            format!("{t}:53")
        };
        let Ok(mut addrs) = addr_str.to_socket_addrs() else {
            continue;
        };
        let Some(addr) = addrs.next() else {
            continue;
        };
        let start = Instant::now();
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            return Some((t.clone(), start.elapsed().as_millis() as u64));
        }
    }
    None
}
