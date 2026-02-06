//! State tracking for auto-exit cooldowns and daily limits.

use chrono::{DateTime, Utc};
use tracing::debug;

use super::types::PendingAutoExit;

/// State tracking for auto-exit cooldowns and daily limits.
#[derive(Debug, Clone, Default)]
pub struct AutoExitState {
    /// Last auto-exit attempt time per position.
    last_exit_times: std::collections::HashMap<String, DateTime<Utc>>,
    /// Number of auto-exits today.
    daily_exit_count: u32,
    /// Date of last exit count reset.
    last_reset_date: Option<chrono::NaiveDate>,
    /// Positions pending confirmation.
    pub(crate) pending_confirmations: std::collections::HashMap<String, PendingAutoExit>,
}

impl AutoExitState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset daily counter if it's a new day.
    pub fn maybe_reset_daily(&mut self) {
        let today = Utc::now().date_naive();
        if self.last_reset_date != Some(today) {
            self.daily_exit_count = 0;
            self.last_reset_date = Some(today);
            debug!("auto-exit daily counter reset");
        }
    }

    /// Check if position is on cooldown.
    pub fn is_on_cooldown(&self, position_id: &str, cooldown_secs: u64) -> Option<u64> {
        self.last_exit_times.get(position_id).and_then(|last_time| {
            let elapsed = Utc::now().signed_duration_since(*last_time);
            let elapsed_secs = elapsed.num_seconds() as u64;
            if elapsed_secs < cooldown_secs {
                Some(cooldown_secs - elapsed_secs)
            } else {
                None
            }
        })
    }

    /// Record an exit attempt.
    pub fn record_exit(&mut self, position_id: &str) {
        let now = Utc::now();
        self.last_exit_times
            .insert(position_id.to_string(), now);

        // Ensure we're tracking the current day
        let today = now.date_naive();
        if self.last_reset_date != Some(today) {
            // New day - reset counter before incrementing
            self.daily_exit_count = 0;
            self.last_reset_date = Some(today);
        }

        self.daily_exit_count += 1;
    }

    /// Get current daily exit count.
    pub fn daily_exit_count(&self) -> u32 {
        self.daily_exit_count
    }

    /// Add a pending confirmation.
    pub fn add_pending(&mut self, pending: PendingAutoExit) {
        self.pending_confirmations
            .insert(pending.position_id.clone(), pending);
    }

    /// Get a pending confirmation.
    pub fn get_pending(&self, position_id: &str) -> Option<&PendingAutoExit> {
        self.pending_confirmations.get(position_id)
    }

    /// Remove and return a pending confirmation.
    pub fn remove_pending(&mut self, position_id: &str) -> Option<PendingAutoExit> {
        self.pending_confirmations.remove(position_id)
    }

    /// Remove expired pending confirmations.
    pub fn cleanup_expired(&mut self) {
        let now = Utc::now();
        self.pending_confirmations
            .retain(|_, pending| pending.expires_at > now);
    }

    /// Clear state for a position.
    pub fn clear_position(&mut self, position_id: &str) {
        self.last_exit_times.remove(position_id);
        self.pending_confirmations.remove(position_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Protocol;
    use rust_decimal_macros::dec;
    use super::super::types::AutoExitReason;

    #[test]
    fn test_auto_exit_state_cooldown() {
        let mut state = AutoExitState::new();
        let pos_id = "pos1";

        // No cooldown initially
        assert!(state.is_on_cooldown(pos_id, 600).is_none());

        // Record exit
        state.record_exit(pos_id);

        // Should be on cooldown
        let remaining = state.is_on_cooldown(pos_id, 600);
        assert!(remaining.is_some());
        assert!(remaining.unwrap() <= 600);
    }

    #[test]
    fn test_auto_exit_state_daily_count() {
        let mut state = AutoExitState::new();

        assert_eq!(state.daily_exit_count(), 0);

        state.record_exit("pos1");
        assert_eq!(state.daily_exit_count(), 1);

        state.record_exit("pos2");
        assert_eq!(state.daily_exit_count(), 2);
    }

    #[test]
    fn test_auto_exit_state_pending_confirmations() {
        let mut state = AutoExitState::new();

        let pending = PendingAutoExit {
            position_id: "pos1".into(),
            pool_name: "SOL/USDC".into(),
            protocol: Protocol::Orca,
            il_ratio: dec!(-0.25),
            net_pnl_pct: dec!(-20),
            reason: AutoExitReason::ILThresholdBreached,
            requested_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::seconds(300),
        };

        state.add_pending(pending.clone());

        assert!(state.get_pending("pos1").is_some());
        assert!(state.get_pending("pos2").is_none());

        let removed = state.remove_pending("pos1");
        assert!(removed.is_some());
        assert!(state.get_pending("pos1").is_none());
    }

    #[test]
    fn test_auto_exit_state_cleanup_expired() {
        let mut state = AutoExitState::new();

        // Add an expired pending
        let expired = PendingAutoExit {
            position_id: "expired".into(),
            pool_name: "SOL/USDC".into(),
            protocol: Protocol::Orca,
            il_ratio: dec!(-0.25),
            net_pnl_pct: dec!(-20),
            reason: AutoExitReason::ILThresholdBreached,
            requested_at: Utc::now() - chrono::Duration::seconds(600),
            expires_at: Utc::now() - chrono::Duration::seconds(300), // Already expired
        };

        // Add a valid pending
        let valid = PendingAutoExit {
            position_id: "valid".into(),
            pool_name: "SOL/USDC".into(),
            protocol: Protocol::Orca,
            il_ratio: dec!(-0.25),
            net_pnl_pct: dec!(-20),
            reason: AutoExitReason::ILThresholdBreached,
            requested_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::seconds(300), // Still valid
        };

        state.add_pending(expired);
        state.add_pending(valid);

        assert!(state.get_pending("expired").is_some());
        assert!(state.get_pending("valid").is_some());

        state.cleanup_expired();

        assert!(state.get_pending("expired").is_none());
        assert!(state.get_pending("valid").is_some());
    }
}
