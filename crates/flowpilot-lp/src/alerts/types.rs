//! Alert types and data structures for the IL Alert System.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use flowpilot_core::types::Alert;

use crate::types::{ILMetrics, Protocol};

use super::format::truncate_id;

/// Type of IL alert triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ILAlertType {
    /// IL exceeded warning threshold.
    ILWarning,
    /// IL exceeded critical threshold.
    ILCritical,
    /// Net loss exceeded critical threshold.
    NetLossCritical,
    /// Position went out of range.
    OutOfRange,
    /// Position came back into range.
    BackInRange,
    /// Daily summary report.
    DailySummary,
}

impl ILAlertType {
    /// Returns a human-readable string representation of the alert type.
    pub fn as_str(&self) -> &'static str {
        match self {
            ILAlertType::ILWarning => "IL Warning",
            ILAlertType::ILCritical => "IL Critical",
            ILAlertType::NetLossCritical => "Net Loss Critical",
            ILAlertType::OutOfRange => "Out of Range",
            ILAlertType::BackInRange => "Back in Range",
            ILAlertType::DailySummary => "Daily Summary",
        }
    }
}

/// An IL-specific alert with full context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ILAlert {
    /// Type of alert.
    pub alert_type: ILAlertType,
    /// Position ID this alert is for.
    pub position_id: String,
    /// Pool name (e.g., "SOL/USDC").
    pub pool_name: String,
    /// Protocol name (e.g., "Orca").
    pub protocol: String,
    /// IL metrics at time of alert.
    pub metrics: ILMetrics,
    /// Timestamp when alert was generated.
    pub timestamp: DateTime<Utc>,
}

impl ILAlert {
    /// Convert to a core Alert type for sending via the Notifier trait.
    pub fn to_core_alert(&self) -> Alert {
        let (title, severity) = match self.alert_type {
            ILAlertType::ILWarning => (
                format!("IL Warning: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Warning,
            ),
            ILAlertType::ILCritical => (
                format!("IL CRITICAL: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Critical,
            ),
            ILAlertType::NetLossCritical => (
                format!("Net Loss CRITICAL: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Critical,
            ),
            ILAlertType::OutOfRange => (
                format!("Position Out of Range: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Warning,
            ),
            ILAlertType::BackInRange => (
                format!("Position Back in Range: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Info,
            ),
            ILAlertType::DailySummary => (
                format!("LP Daily Summary: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Info,
            ),
        };

        let message = super::format::format_il_alert_message(self);

        Alert {
            severity,
            title,
            message,
            strategy: Some(format!("LP-{}", self.protocol)),
            timestamp: self.timestamp,
        }
    }
}

/// State tracking for alert cooldowns.
#[derive(Debug, Clone, Default)]
pub struct AlertState {
    /// Last alert time per position ID.
    last_alert_times: std::collections::HashMap<String, DateTime<Utc>>,
    /// Last known in-range status per position ID.
    last_in_range: std::collections::HashMap<String, bool>,
}

impl AlertState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check if an alert can be sent (respects cooldown).
    pub fn can_alert(&self, position_id: &str, cooldown_secs: u64) -> bool {
        match self.last_alert_times.get(position_id) {
            Some(last_time) => {
                let elapsed = Utc::now().signed_duration_since(*last_time);
                elapsed.num_seconds() >= cooldown_secs as i64
            }
            None => true,
        }
    }

    /// Record that an alert was sent.
    pub fn record_alert(&mut self, position_id: &str) {
        self.last_alert_times
            .insert(position_id.to_string(), Utc::now());
    }

    /// Check if position range status changed.
    pub fn range_status_changed(&mut self, position_id: &str, in_range: bool) -> Option<bool> {
        let last = self.last_in_range.get(position_id).copied();
        self.last_in_range.insert(position_id.to_string(), in_range);

        match last {
            Some(was_in_range) if was_in_range != in_range => Some(in_range),
            None => None, // First time seeing this position
            _ => None,    // No change
        }
    }

    /// Clear state for a position (e.g., when closed).
    pub fn clear_position(&mut self, position_id: &str) {
        self.last_alert_times.remove(position_id);
        self.last_in_range.remove(position_id);
    }
}

/// Reason why auto-exit was triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoExitReason {
    /// IL exceeded threshold.
    ILThresholdBreached,
    /// Net loss exceeded threshold.
    NetLossThresholdBreached,
    /// Both thresholds breached.
    BothThresholdsBreached,
}

impl AutoExitReason {
    pub fn description(&self) -> &'static str {
        match self {
            AutoExitReason::ILThresholdBreached => "Impermanent loss exceeded threshold",
            AutoExitReason::NetLossThresholdBreached => "Net loss exceeded threshold",
            AutoExitReason::BothThresholdsBreached => "Both IL and net loss exceeded thresholds",
        }
    }
}

/// Result of an auto-exit check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AutoExitDecision {
    /// No action needed - thresholds not breached.
    NoAction,

    /// Exit recommended but confirmation required.
    PendingConfirmation {
        position_id: String,
        pool_name: String,
        il_ratio: Decimal,
        net_pnl_pct: Decimal,
        reason: AutoExitReason,
    },

    /// Exit should be executed immediately.
    ExecuteExit {
        position_id: String,
        pool_name: String,
        il_ratio: Decimal,
        net_pnl_pct: Decimal,
        reason: AutoExitReason,
    },

    /// Exit was blocked by a safeguard.
    Blocked { position_id: String, reason: String },
}

/// Result of an executed auto-exit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoExitResult {
    /// Position ID that was exited.
    pub position_id: String,
    /// Pool name.
    pub pool_name: String,
    /// Protocol.
    pub protocol: Protocol,
    /// IL at time of exit.
    pub final_il_ratio: Decimal,
    /// Net P&L at time of exit.
    pub final_net_pnl_pct: Decimal,
    /// Token A amount withdrawn.
    pub token_a_withdrawn: Decimal,
    /// Token B amount withdrawn.
    pub token_b_withdrawn: Decimal,
    /// Fees collected on exit (token A).
    pub fees_a_collected: Decimal,
    /// Fees collected on exit (token B).
    pub fees_b_collected: Decimal,
    /// Transaction signature.
    pub transaction_signature: Option<String>,
    /// Timestamp of exit.
    pub exited_at: DateTime<Utc>,
    /// Reason for exit.
    pub reason: AutoExitReason,
}

impl AutoExitResult {
    /// Convert to a core Alert for notification.
    pub fn to_alert(&self) -> Alert {
        let il_pct = self.final_il_ratio * Decimal::ONE_HUNDRED;

        Alert {
            severity: flowpilot_core::types::AlertSeverity::Critical,
            title: format!("AUTO-EXIT EXECUTED: {}", self.pool_name),
            message: format!(
                "Position automatically closed due to {reason}.\n\
                 \n\
                 Position: {pos_id}\n\
                 Protocol: {protocol}\n\
                 Final IL: {il_pct:.2}%\n\
                 Final Net P&L: {net_pnl:.2}%\n\
                 \n\
                 Withdrawn:\n\
                   Token A: {token_a:.6}\n\
                   Token B: {token_b:.6}\n\
                 \n\
                 Fees Collected:\n\
                   Token A: {fees_a:.6}\n\
                   Token B: {fees_b:.6}\n\
                 \n\
                 Tx: {tx}",
                reason = self.reason.description(),
                pos_id = truncate_id(&self.position_id),
                protocol = self.protocol,
                il_pct = il_pct,
                net_pnl = self.final_net_pnl_pct,
                token_a = self.token_a_withdrawn,
                token_b = self.token_b_withdrawn,
                fees_a = self.fees_a_collected,
                fees_b = self.fees_b_collected,
                tx = self.transaction_signature.as_deref().unwrap_or("pending"),
            ),
            strategy: Some(format!("LP-{}-AutoExit", self.protocol)),
            timestamp: self.exited_at,
        }
    }
}

/// A pending auto-exit awaiting confirmation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingAutoExit {
    pub position_id: String,
    pub pool_name: String,
    pub protocol: Protocol,
    pub il_ratio: Decimal,
    pub net_pnl_pct: Decimal,
    pub reason: AutoExitReason,
    pub requested_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_alert_state_cooldown() {
        let mut state = AlertState::new();
        let pos_id = "pos1";

        // First alert should be allowed
        assert!(state.can_alert(pos_id, 3600));

        // Record alert
        state.record_alert(pos_id);

        // Immediately after, should not be allowed (within cooldown)
        assert!(!state.can_alert(pos_id, 3600));

        // With 0 cooldown, should be allowed
        assert!(state.can_alert(pos_id, 0));
    }

    #[test]
    fn test_alert_state_range_change() {
        let mut state = AlertState::new();
        let pos_id = "pos1";

        // First time - no previous state
        assert!(state.range_status_changed(pos_id, true).is_none());

        // Same status - no change
        assert!(state.range_status_changed(pos_id, true).is_none());

        // Status changed - went out of range
        assert_eq!(state.range_status_changed(pos_id, false), Some(false));

        // Status changed - back in range
        assert_eq!(state.range_status_changed(pos_id, true), Some(true));
    }

    #[test]
    fn test_truncate_id() {
        assert_eq!(truncate_id("short"), "short");
        assert_eq!(truncate_id("abcdefghijklmnopqrstuvwxyz"), "abcdefgh...wxyz");
    }

    #[test]
    fn test_auto_exit_reason_description() {
        assert!(
            AutoExitReason::ILThresholdBreached
                .description()
                .contains("Impermanent loss")
        );
        assert!(
            AutoExitReason::NetLossThresholdBreached
                .description()
                .contains("Net loss")
        );
        assert!(
            AutoExitReason::BothThresholdsBreached
                .description()
                .contains("Both")
        );
    }

    #[test]
    fn test_auto_exit_result_to_alert() {
        let result = AutoExitResult {
            position_id: "pos123456789abcdef".into(),
            pool_name: "SOL/USDC".into(),
            protocol: Protocol::Orca,
            final_il_ratio: dec!(-0.25),
            final_net_pnl_pct: dec!(-22),
            token_a_withdrawn: dec!(8.5),
            token_b_withdrawn: dec!(1200),
            fees_a_collected: dec!(0.3),
            fees_b_collected: dec!(50),
            transaction_signature: Some("sig123".into()),
            exited_at: Utc::now(),
            reason: AutoExitReason::ILThresholdBreached,
        };

        let alert = result.to_alert();
        assert!(alert.title.contains("AUTO-EXIT EXECUTED"));
        assert!(alert.title.contains("SOL/USDC"));
        assert!(
            alert
                .message
                .contains("Impermanent loss exceeded threshold")
        );
        assert!(alert.message.contains("sig123"));
        assert!(matches!(
            alert.severity,
            flowpilot_core::types::AlertSeverity::Critical
        ));
    }
}
