//! Rebalance notification types and formatting.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use flowpilot_core::types::Alert;

use crate::rebalance::RebalanceAction;
use crate::types::{LPPosition, PoolInfo, Protocol};

use super::format::format_rebalance_notification;

/// Reason why a rebalance is being recommended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebalanceReason {
    /// Position is out of range (not earning fees).
    OutOfRange,
    /// Position is close to boundary (preemptive rebalance).
    NearBoundary,
    /// Manual rebalance requested by user.
    ManualRequest,
    /// Scheduled/periodic rebalance.
    Scheduled,
    /// Strategy-driven rebalance (e.g., volatility-based).
    StrategyDriven,
}

impl RebalanceReason {
    /// Returns a human-readable description of the rebalance reason.
    pub fn description(&self) -> &'static str {
        match self {
            RebalanceReason::OutOfRange => "Position is out of range and not earning fees",
            RebalanceReason::NearBoundary => "Price is approaching range boundary",
            RebalanceReason::ManualRequest => "Manual rebalance requested",
            RebalanceReason::Scheduled => "Scheduled rebalance",
            RebalanceReason::StrategyDriven => "Strategy-driven rebalance",
        }
    }
}

/// Status of a rebalance operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebalanceStatus {
    /// Rebalance is pending approval.
    PendingApproval,
    /// Rebalance was approved and is executing.
    Approved,
    /// Rebalance was rejected by user.
    Rejected,
    /// Rebalance completed successfully.
    Completed,
    /// Rebalance failed with error.
    Failed,
    /// Rebalance was auto-executed (no approval required).
    AutoExecuted,
}

/// A rebalance notification with full context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebalanceNotification {
    /// Unique ID for this rebalance request (for approval tracking).
    pub id: String,
    /// Position ID this rebalance is for.
    pub position_id: String,
    /// Pool name (e.g., "SOL/USDC").
    pub pool_name: String,
    /// Protocol name.
    pub protocol: Protocol,
    /// Reason for the rebalance.
    pub reason: RebalanceReason,
    /// Current status of the rebalance.
    pub status: RebalanceStatus,
    /// Current position's lower price bound.
    pub current_lower_price: Decimal,
    /// Current position's upper price bound.
    pub current_upper_price: Decimal,
    /// Proposed new lower price bound.
    pub new_lower_price: Decimal,
    /// Proposed new upper price bound.
    pub new_upper_price: Decimal,
    /// Current market price.
    pub current_price: Decimal,
    /// Estimated gas cost in SOL.
    pub estimated_gas_sol: Decimal,
    /// Whether manual approval is required.
    pub requires_approval: bool,
    /// Timestamp when notification was created.
    pub created_at: DateTime<Utc>,
    /// Optional message (e.g., rejection reason or error).
    pub message: Option<String>,
}

impl RebalanceNotification {
    /// Create a new rebalance notification from position and action.
    pub fn new(
        position: &LPPosition,
        pool: &PoolInfo,
        action: &RebalanceAction,
        reason: RebalanceReason,
        requires_approval: bool,
    ) -> Option<Self> {
        let (new_lower_tick, new_upper_tick) = match action {
            RebalanceAction::Rebalance {
                new_lower_tick,
                new_upper_tick,
            } => (*new_lower_tick, *new_upper_tick),
            RebalanceAction::Hold | RebalanceAction::Close => return None,
        };

        // Convert ticks to prices using tick_to_price
        let new_lower_price = crate::rebalance::tick_to_price(new_lower_tick);
        let new_upper_price = crate::rebalance::tick_to_price(new_upper_tick);

        Some(Self {
            id: uuid::Uuid::new_v4().to_string(),
            position_id: position.id.clone(),
            pool_name: pool.pair_name(),
            protocol: pool.protocol,
            reason,
            status: if requires_approval {
                RebalanceStatus::PendingApproval
            } else {
                RebalanceStatus::AutoExecuted
            },
            current_lower_price: position.price_lower,
            current_upper_price: position.price_upper,
            new_lower_price,
            new_upper_price,
            current_price: pool.current_price,
            estimated_gas_sol: Decimal::new(5, 3), // ~0.005 SOL default estimate
            requires_approval,
            created_at: Utc::now(),
            message: None,
        })
    }

    /// Mark the rebalance as approved.
    pub fn approve(&mut self) {
        self.status = RebalanceStatus::Approved;
    }

    /// Mark the rebalance as rejected with an optional reason.
    pub fn reject(&mut self, reason: Option<String>) {
        self.status = RebalanceStatus::Rejected;
        self.message = reason;
    }

    /// Mark the rebalance as completed.
    pub fn complete(&mut self) {
        self.status = RebalanceStatus::Completed;
    }

    /// Mark the rebalance as failed with an error message.
    pub fn fail(&mut self, error: String) {
        self.status = RebalanceStatus::Failed;
        self.message = Some(error);
    }

    /// Convert to a core Alert type for sending via the Notifier trait.
    pub fn to_core_alert(&self) -> Alert {
        let (title, severity) = match self.status {
            RebalanceStatus::PendingApproval => (
                format!("Rebalance Approval Needed: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Warning,
            ),
            RebalanceStatus::Approved => (
                format!("Rebalance Approved: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Info,
            ),
            RebalanceStatus::Rejected => (
                format!("Rebalance Rejected: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Info,
            ),
            RebalanceStatus::Completed => (
                format!("Rebalance Complete: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Info,
            ),
            RebalanceStatus::Failed => (
                format!("Rebalance FAILED: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Critical,
            ),
            RebalanceStatus::AutoExecuted => (
                format!("Auto-Rebalance: {}", self.pool_name),
                flowpilot_core::types::AlertSeverity::Info,
            ),
        };

        Alert {
            severity,
            title,
            message: format_rebalance_notification(self),
            strategy: Some(format!("LP-{}", self.protocol)),
            timestamp: self.created_at,
        }
    }

    /// Calculate the range width change percentage.
    pub fn range_width_change_pct(&self) -> Decimal {
        let current_width = self.current_upper_price - self.current_lower_price;
        let new_width = self.new_upper_price - self.new_lower_price;

        if current_width.is_zero() {
            return Decimal::ZERO;
        }

        (new_width - current_width) / current_width * Decimal::ONE_HUNDRED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PositionStatus;
    use rust_decimal_macros::dec;

    fn make_pool() -> PoolInfo {
        PoolInfo {
            address: "pool123".into(),
            protocol: Protocol::Orca,
            token_a_mint: "So111".into(),
            token_b_mint: "EPjF".into(),
            token_a_symbol: "SOL".into(),
            token_b_symbol: "USDC".into(),
            token_a_decimals: 9,
            token_b_decimals: 6,
            current_price: dec!(150),
            current_tick: 0,
            tick_spacing: 64,
            fee_rate_bps: 30,
            tvl_usd: None,
            volume_24h_usd: None,
            fetched_at: Utc::now(),
        }
    }

    fn make_position() -> LPPosition {
        LPPosition {
            id: "pos123456789abcdef".into(),
            protocol: Protocol::Orca,
            pool_address: "pool123".into(),
            owner: "owner123".into(),
            status: PositionStatus::Active,
            tick_lower: -1000,
            tick_upper: 1000,
            price_lower: dec!(100),
            price_upper: dec!(200),
            liquidity: dec!(1000),
            token_a_amount: dec!(10),
            token_b_amount: dec!(1500),
            fees_a_unclaimed: dec!(0.5),
            fees_b_unclaimed: dec!(75),
            fees_a_total: dec!(1),
            fees_b_total: dec!(150),
            token_a_deposited: dec!(10),
            token_b_deposited: dec!(1500),
            entry_price: dec!(150),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn test_rebalance_reason_descriptions() {
        assert!(
            RebalanceReason::OutOfRange
                .description()
                .contains("out of range")
        );
        assert!(
            RebalanceReason::NearBoundary
                .description()
                .contains("boundary")
        );
        assert!(
            RebalanceReason::ManualRequest
                .description()
                .contains("Manual")
        );
        assert!(
            RebalanceReason::Scheduled
                .description()
                .contains("Scheduled")
        );
        assert!(
            RebalanceReason::StrategyDriven
                .description()
                .contains("Strategy")
        );
    }

    #[test]
    fn test_rebalance_notification_new_from_rebalance_action() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        );

        assert!(notif.is_some());
        let notif = notif.unwrap();

        assert_eq!(notif.position_id, position.id);
        assert_eq!(notif.pool_name, "SOL/USDC");
        assert_eq!(notif.protocol, Protocol::Orca);
        assert_eq!(notif.reason, RebalanceReason::OutOfRange);
        assert_eq!(notif.status, RebalanceStatus::PendingApproval);
        assert!(notif.requires_approval);
        assert!(notif.message.is_none());
    }

    #[test]
    fn test_rebalance_notification_new_returns_none_for_hold() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Hold;

        let notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::ManualRequest,
            false,
        );

        assert!(notif.is_none());
    }

    #[test]
    fn test_rebalance_notification_new_returns_none_for_close() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Close;

        let notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::ManualRequest,
            false,
        );

        assert!(notif.is_none());
    }

    #[test]
    fn test_rebalance_notification_auto_execute_status() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        // requires_approval = false should set AutoExecuted status
        let notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            false,
        );

        assert!(notif.is_some());
        let notif = notif.unwrap();
        assert_eq!(notif.status, RebalanceStatus::AutoExecuted);
        assert!(!notif.requires_approval);
    }

    #[test]
    fn test_rebalance_notification_approve() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        assert_eq!(notif.status, RebalanceStatus::PendingApproval);
        notif.approve();
        assert_eq!(notif.status, RebalanceStatus::Approved);
    }

    #[test]
    fn test_rebalance_notification_reject() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        notif.reject(Some("Price too volatile".to_string()));
        assert_eq!(notif.status, RebalanceStatus::Rejected);
        assert_eq!(notif.message, Some("Price too volatile".to_string()));
    }

    #[test]
    fn test_rebalance_notification_complete() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        notif.approve();
        notif.complete();
        assert_eq!(notif.status, RebalanceStatus::Completed);
    }

    #[test]
    fn test_rebalance_notification_fail() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        notif.fail("Transaction timeout".to_string());
        assert_eq!(notif.status, RebalanceStatus::Failed);
        assert_eq!(notif.message, Some("Transaction timeout".to_string()));
    }

    #[test]
    fn test_rebalance_notification_to_core_alert() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        let core_alert = notif.to_core_alert();
        assert!(core_alert.title.contains("Rebalance Approval Needed"));
        assert!(core_alert.title.contains("SOL/USDC"));
        assert!(matches!(
            core_alert.severity,
            flowpilot_core::types::AlertSeverity::Warning
        ));
    }

    #[test]
    fn test_rebalance_notification_to_core_alert_failed() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        notif.fail("Network error".to_string());

        let core_alert = notif.to_core_alert();
        assert!(core_alert.title.contains("FAILED"));
        assert!(matches!(
            core_alert.severity,
            flowpilot_core::types::AlertSeverity::Critical
        ));
    }

    #[test]
    fn test_format_rebalance_notification_pending() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        let msg = format_rebalance_notification(&notif);
        assert!(msg.contains("PENDING APPROVAL"));
        assert!(msg.contains("SOL/USDC"));
        assert!(msg.contains("Orca"));
        assert!(msg.contains("out of range"));
        assert!(msg.contains("Current Range:"));
        assert!(msg.contains("Proposed Range:"));
        assert!(msg.contains("/lp approve"));
        assert!(msg.contains("/lp reject"));
    }

    #[test]
    fn test_format_rebalance_notification_completed() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        notif.complete();

        let msg = format_rebalance_notification(&notif);
        assert!(msg.contains("COMPLETED"));
        // Should not show approval prompts for completed
        assert!(!msg.contains("/lp approve"));
    }

    #[test]
    fn test_format_rebalance_notification_with_message() {
        let position = make_position();
        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        notif.reject(Some("Too risky right now".to_string()));

        let msg = format_rebalance_notification(&notif);
        assert!(msg.contains("REJECTED"));
        assert!(msg.contains("Message: Too risky right now"));
    }

    #[test]
    fn test_rebalance_notification_range_width_change() {
        let mut position = make_position();
        position.price_lower = dec!(100);
        position.price_upper = dec!(200); // Width = 100

        let pool = make_pool();
        let action = RebalanceAction::Rebalance {
            new_lower_tick: -500,
            new_upper_tick: 500,
        };

        let mut notif = RebalanceNotification::new(
            &position,
            &pool,
            &action,
            RebalanceReason::OutOfRange,
            true,
        )
        .unwrap();

        // Override prices for testing
        notif.new_lower_price = dec!(90);
        notif.new_upper_price = dec!(210); // Width = 120, 20% wider

        let change = notif.range_width_change_pct();
        assert!(change > dec!(19) && change < dec!(21)); // ~20%
    }
}
