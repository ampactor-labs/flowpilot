//! IL Alert Monitors - evaluate positions and generate alerts.

use chrono::Utc;
use rust_decimal::Decimal;
use tracing::{debug, error, info, warn};

use flowpilot_core::types::Alert;

use crate::types::{ILMetrics, LPPosition, PoolInfo};

use super::config::{AutoExitConfig, AutoExitError, ILAlertConfig};
use super::format::truncate_id;
use super::state::AutoExitState;
use super::types::{
    AlertState, AutoExitDecision, AutoExitReason, ILAlert, ILAlertType, PendingAutoExit,
};

/// IL Alert Monitor - evaluates positions and generates alerts.
pub struct ILAlertMonitor {
    config: ILAlertConfig,
    state: AlertState,
}

impl ILAlertMonitor {
    /// Create a new monitor with the given configuration.
    pub fn new(config: ILAlertConfig) -> Self {
        Self {
            config,
            state: AlertState::new(),
        }
    }

    /// Create a monitor with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(ILAlertConfig::default())
    }

    /// Get the current configuration.
    pub fn config(&self) -> &ILAlertConfig {
        &self.config
    }

    /// Evaluate a position and generate any necessary alerts.
    ///
    /// Returns a list of alerts that should be sent.
    pub fn evaluate_position(
        &mut self,
        position: &LPPosition,
        pool: &PoolInfo,
        metrics: &ILMetrics,
    ) -> Vec<ILAlert> {
        let mut alerts = Vec::new();
        let position_id = &position.id;

        // Check range status change
        if self.config.alert_on_out_of_range
            && let Some(now_in_range) = self
                .state
                .range_status_changed(position_id, metrics.in_range)
        {
            let alert_type = if now_in_range {
                ILAlertType::BackInRange
            } else {
                ILAlertType::OutOfRange
            };

            alerts.push(ILAlert {
                alert_type,
                position_id: position_id.clone(),
                pool_name: pool.pair_name(),
                protocol: pool.protocol.to_string(),
                metrics: metrics.clone(),
                timestamp: Utc::now(),
            });

            info!(
                position_id = %position_id,
                in_range = now_in_range,
                "position range status changed"
            );
        }

        // Check if cooldown allows alerts
        if !self
            .state
            .can_alert(position_id, self.config.alert_cooldown_secs)
        {
            debug!(
                position_id = %position_id,
                "skipping IL check due to cooldown"
            );
            return alerts;
        }

        // Check IL thresholds (IL ratio is negative for losses)
        if metrics.il_ratio <= self.config.il_critical_threshold {
            alerts.push(ILAlert {
                alert_type: ILAlertType::ILCritical,
                position_id: position_id.clone(),
                pool_name: pool.pair_name(),
                protocol: pool.protocol.to_string(),
                metrics: metrics.clone(),
                timestamp: Utc::now(),
            });

            warn!(
                position_id = %position_id,
                il_ratio = %metrics.il_ratio,
                threshold = %self.config.il_critical_threshold,
                "IL critical threshold breached"
            );

            self.state.record_alert(position_id);
        } else if metrics.il_ratio <= self.config.il_warning_threshold {
            alerts.push(ILAlert {
                alert_type: ILAlertType::ILWarning,
                position_id: position_id.clone(),
                pool_name: pool.pair_name(),
                protocol: pool.protocol.to_string(),
                metrics: metrics.clone(),
                timestamp: Utc::now(),
            });

            warn!(
                position_id = %position_id,
                il_ratio = %metrics.il_ratio,
                threshold = %self.config.il_warning_threshold,
                "IL warning threshold breached"
            );

            self.state.record_alert(position_id);
        }

        // Check net loss threshold (net_pnl_pct is already a percentage)
        let net_loss_ratio = metrics.net_pnl_pct / Decimal::ONE_HUNDRED;
        if net_loss_ratio <= self.config.net_loss_critical_threshold {
            // Avoid duplicate alert if IL critical was already triggered
            if !alerts
                .iter()
                .any(|a| a.alert_type == ILAlertType::ILCritical)
            {
                alerts.push(ILAlert {
                    alert_type: ILAlertType::NetLossCritical,
                    position_id: position_id.clone(),
                    pool_name: pool.pair_name(),
                    protocol: pool.protocol.to_string(),
                    metrics: metrics.clone(),
                    timestamp: Utc::now(),
                });

                warn!(
                    position_id = %position_id,
                    net_pnl_pct = %metrics.net_pnl_pct,
                    threshold = %self.config.net_loss_critical_threshold,
                    "net loss critical threshold breached"
                );

                self.state.record_alert(position_id);
            }
        }

        alerts
    }

    /// Generate a daily summary alert for a position.
    pub fn generate_daily_summary(
        &self,
        position: &LPPosition,
        pool: &PoolInfo,
        metrics: &ILMetrics,
    ) -> Option<ILAlert> {
        if !self.config.daily_summary_enabled {
            return None;
        }

        Some(ILAlert {
            alert_type: ILAlertType::DailySummary,
            position_id: position.id.clone(),
            pool_name: pool.pair_name(),
            protocol: pool.protocol.to_string(),
            metrics: metrics.clone(),
            timestamp: Utc::now(),
        })
    }

    /// Clear tracking state for a closed position.
    pub fn position_closed(&mut self, position_id: &str) {
        self.state.clear_position(position_id);
        debug!(position_id = %position_id, "cleared alert state for closed position");
    }
}

// =============================================================================
// ILAlertMonitor with Auto-Exit Capability
// =============================================================================

/// IL Alert Monitor with auto-exit functionality.
///
/// This extends the basic ILAlertMonitor with the ability to automatically
/// exit positions when IL thresholds are breached. Use with extreme caution.
pub struct ILAutoExitMonitor {
    /// Inner alert monitor for standard alerts.
    inner: ILAlertMonitor,
    /// Auto-exit configuration.
    auto_exit_config: AutoExitConfig,
    /// Auto-exit state tracking.
    auto_exit_state: AutoExitState,
}

impl ILAutoExitMonitor {
    /// Create a new auto-exit monitor.
    ///
    /// # Arguments
    /// * `alert_config` - Configuration for IL alerts
    /// * `auto_exit_config` - Configuration for auto-exit (disabled by default)
    ///
    /// # Safety
    /// The auto-exit configuration is validated on creation. Invalid configurations
    /// will cause this function to return an error.
    pub fn new(
        alert_config: ILAlertConfig,
        auto_exit_config: AutoExitConfig,
    ) -> Result<Self, AutoExitError> {
        // Validate config if auto-exit is enabled
        if auto_exit_config.enabled {
            auto_exit_config.validate()?;
            warn!(
                "AUTO-EXIT ENABLED with IL threshold: {}%, net loss threshold: {}%",
                auto_exit_config.il_exit_threshold * Decimal::ONE_HUNDRED,
                auto_exit_config.net_loss_exit_threshold * Decimal::ONE_HUNDRED
            );
        }

        Ok(Self {
            inner: ILAlertMonitor::new(alert_config),
            auto_exit_config,
            auto_exit_state: AutoExitState::new(),
        })
    }

    /// Create a monitor with auto-exit disabled (safe default).
    pub fn with_auto_exit_disabled(alert_config: ILAlertConfig) -> Self {
        Self {
            inner: ILAlertMonitor::new(alert_config),
            auto_exit_config: AutoExitConfig::disabled(),
            auto_exit_state: AutoExitState::new(),
        }
    }

    /// Get the alert configuration.
    pub fn alert_config(&self) -> &ILAlertConfig {
        self.inner.config()
    }

    /// Get the auto-exit configuration.
    pub fn auto_exit_config(&self) -> &AutoExitConfig {
        &self.auto_exit_config
    }

    /// Check if auto-exit is enabled.
    pub fn is_auto_exit_enabled(&self) -> bool {
        self.auto_exit_config.enabled
    }

    /// Evaluate a position for alerts (delegates to inner monitor).
    pub fn evaluate_position(
        &mut self,
        position: &LPPosition,
        pool: &PoolInfo,
        metrics: &ILMetrics,
    ) -> Vec<ILAlert> {
        self.inner.evaluate_position(position, pool, metrics)
    }

    /// Generate a daily summary (delegates to inner monitor).
    pub fn generate_daily_summary(
        &self,
        position: &LPPosition,
        pool: &PoolInfo,
        metrics: &ILMetrics,
    ) -> Option<ILAlert> {
        self.inner.generate_daily_summary(position, pool, metrics)
    }

    /// Clear state for a closed position.
    pub fn position_closed(&mut self, position_id: &str) {
        self.inner.position_closed(position_id);
        self.auto_exit_state.clear_position(position_id);
    }

    /// Evaluate whether auto-exit should be triggered for a position.
    ///
    /// This method checks all safeguards and returns an `AutoExitDecision`
    /// indicating whether and how to proceed with an auto-exit.
    ///
    /// # Returns
    /// - `NoAction` if thresholds are not breached
    /// - `PendingConfirmation` if confirmation is required
    /// - `ExecuteExit` if exit should proceed immediately
    /// - `Blocked` if a safeguard prevents the exit
    pub fn evaluate_auto_exit(
        &mut self,
        position: &LPPosition,
        pool: &PoolInfo,
        metrics: &ILMetrics,
    ) -> AutoExitDecision {
        let position_id = &position.id;

        // Check master enable switch
        if !self.auto_exit_config.enabled {
            debug!(position_id = %position_id, "auto-exit disabled globally");
            return AutoExitDecision::NoAction;
        }

        // Check if position is excluded
        if self.auto_exit_config.is_excluded(position_id) {
            debug!(position_id = %position_id, "position excluded from auto-exit");
            return AutoExitDecision::Blocked {
                position_id: position_id.clone(),
                reason: "Position is excluded from auto-exit".into(),
            };
        }

        // Reset daily counter if needed
        self.auto_exit_state.maybe_reset_daily();

        // Check daily limit
        let daily_limit = self.auto_exit_config.daily_exit_limit;
        if daily_limit > 0 && self.auto_exit_state.daily_exit_count() >= daily_limit {
            warn!(
                position_id = %position_id,
                daily_count = self.auto_exit_state.daily_exit_count(),
                daily_limit = daily_limit,
                "daily auto-exit limit reached"
            );
            return AutoExitDecision::Blocked {
                position_id: position_id.clone(),
                reason: format!("Daily exit limit reached ({} exits)", daily_limit),
            };
        }

        // Check cooldown
        if let Some(remaining) = self
            .auto_exit_state
            .is_on_cooldown(position_id, self.auto_exit_config.cooldown_secs)
        {
            debug!(
                position_id = %position_id,
                remaining_secs = remaining,
                "auto-exit on cooldown"
            );
            return AutoExitDecision::Blocked {
                position_id: position_id.clone(),
                reason: format!("Auto-exit on cooldown ({} seconds remaining)", remaining),
            };
        }

        // Check thresholds
        let il_breached = metrics.il_ratio <= self.auto_exit_config.il_exit_threshold;
        let net_loss_ratio = metrics.net_pnl_pct / Decimal::ONE_HUNDRED;
        let net_loss_breached = net_loss_ratio <= self.auto_exit_config.net_loss_exit_threshold;

        let reason = match (il_breached, net_loss_breached) {
            (true, true) => AutoExitReason::BothThresholdsBreached,
            (true, false) => AutoExitReason::ILThresholdBreached,
            (false, true) => AutoExitReason::NetLossThresholdBreached,
            (false, false) => {
                debug!(
                    position_id = %position_id,
                    il_ratio = %metrics.il_ratio,
                    il_threshold = %self.auto_exit_config.il_exit_threshold,
                    net_loss_ratio = %net_loss_ratio,
                    net_loss_threshold = %self.auto_exit_config.net_loss_exit_threshold,
                    "thresholds not breached, no auto-exit"
                );
                return AutoExitDecision::NoAction;
            }
        };

        // Threshold breached - log warning
        warn!(
            position_id = %position_id,
            pool = %pool.pair_name(),
            il_ratio = %metrics.il_ratio,
            net_pnl_pct = %metrics.net_pnl_pct,
            reason = ?reason,
            "AUTO-EXIT THRESHOLD BREACHED"
        );

        // Check if confirmation is required
        if self.auto_exit_config.require_confirmation {
            // Create pending confirmation
            let pending = PendingAutoExit {
                position_id: position_id.clone(),
                pool_name: pool.pair_name(),
                protocol: pool.protocol,
                il_ratio: metrics.il_ratio,
                net_pnl_pct: metrics.net_pnl_pct,
                reason,
                requested_at: Utc::now(),
                expires_at: Utc::now()
                    + chrono::Duration::seconds(
                        self.auto_exit_config.confirmation_timeout_secs as i64,
                    ),
            };

            info!(
                position_id = %position_id,
                expires_at = %pending.expires_at,
                "auto-exit pending confirmation"
            );

            self.auto_exit_state.add_pending(pending);

            AutoExitDecision::PendingConfirmation {
                position_id: position_id.clone(),
                pool_name: pool.pair_name(),
                il_ratio: metrics.il_ratio,
                net_pnl_pct: metrics.net_pnl_pct,
                reason,
            }
        } else {
            // No confirmation required - execute immediately
            error!(
                position_id = %position_id,
                pool = %pool.pair_name(),
                "AUTO-EXIT WILL EXECUTE WITHOUT CONFIRMATION"
            );

            AutoExitDecision::ExecuteExit {
                position_id: position_id.clone(),
                pool_name: pool.pair_name(),
                il_ratio: metrics.il_ratio,
                net_pnl_pct: metrics.net_pnl_pct,
                reason,
            }
        }
    }

    /// Get a pending auto-exit confirmation for a position.
    pub fn get_pending_confirmation(&self, position_id: &str) -> Option<&PendingAutoExit> {
        self.auto_exit_state.get_pending(position_id)
    }

    /// Confirm a pending auto-exit.
    ///
    /// Returns the pending exit info if confirmation was valid, or an error if:
    /// - No pending confirmation exists
    /// - The confirmation has expired
    pub fn confirm_auto_exit(
        &mut self,
        position_id: &str,
    ) -> Result<PendingAutoExit, AutoExitError> {
        // Check if there's a pending confirmation
        let pending = self
            .auto_exit_state
            .get_pending(position_id)
            .ok_or_else(|| AutoExitError::PositionNotFound(position_id.to_string()))?;

        // Check if it's expired
        if Utc::now() > pending.expires_at {
            self.auto_exit_state.remove_pending(position_id);
            return Err(AutoExitError::ConfirmationTimeout);
        }

        // Remove and return the pending confirmation
        let pending = self
            .auto_exit_state
            .remove_pending(position_id)
            .expect("pending should exist");

        info!(
            position_id = %position_id,
            "auto-exit CONFIRMED by user"
        );

        Ok(pending)
    }

    /// Reject a pending auto-exit.
    ///
    /// This cancels the pending exit and records the rejection.
    pub fn reject_auto_exit(&mut self, position_id: &str) -> Result<(), AutoExitError> {
        // Check if there's a pending confirmation
        if self.auto_exit_state.get_pending(position_id).is_none() {
            return Err(AutoExitError::PositionNotFound(position_id.to_string()));
        }

        // Remove the pending confirmation
        self.auto_exit_state.remove_pending(position_id);

        info!(
            position_id = %position_id,
            "auto-exit REJECTED by user"
        );

        Ok(())
    }

    /// Record that an auto-exit was executed.
    ///
    /// This updates cooldown timers and daily counters.
    pub fn record_exit_executed(&mut self, position_id: &str) {
        self.auto_exit_state.record_exit(position_id);

        warn!(
            position_id = %position_id,
            daily_count = self.auto_exit_state.daily_exit_count(),
            "auto-exit execution recorded"
        );
    }

    /// Clean up expired pending confirmations.
    pub fn cleanup_expired_confirmations(&mut self) {
        self.auto_exit_state.cleanup_expired();
    }

    /// Get all pending confirmations.
    pub fn get_all_pending_confirmations(&self) -> Vec<&PendingAutoExit> {
        self.auto_exit_state
            .pending_confirmations
            .values()
            .collect()
    }

    /// Create an alert for a pending auto-exit confirmation.
    pub fn create_confirmation_alert(&self, pending: &PendingAutoExit) -> Alert {
        let il_pct = pending.il_ratio * Decimal::ONE_HUNDRED;

        Alert {
            severity: flowpilot_core::types::AlertSeverity::Critical,
            title: format!("AUTO-EXIT CONFIRMATION NEEDED: {}", pending.pool_name),
            message: format!(
                "Position has breached auto-exit thresholds.\n\
                 \n\
                 Position: {pos_id}\n\
                 Protocol: {protocol}\n\
                 Reason: {reason}\n\
                 \n\
                 Current IL: {il_pct:.2}%\n\
                 Current Net P&L: {net_pnl:.2}%\n\
                 \n\
                 Confirmation expires: {expires}\n\
                 \n\
                 Reply /lp exit confirm {short_id} to execute.\n\
                 Reply /lp exit reject {short_id} to cancel.\n\
                 \n\
                 WARNING: Confirming will permanently close this position.",
                pos_id = truncate_id(&pending.position_id),
                protocol = pending.protocol,
                reason = pending.reason.description(),
                il_pct = il_pct,
                net_pnl = pending.net_pnl_pct,
                expires = pending.expires_at.format("%H:%M:%S UTC"),
                short_id = &pending.position_id[..8.min(pending.position_id.len())],
            ),
            strategy: Some(format!("LP-{}-AutoExit", pending.protocol)),
            timestamp: pending.requested_at,
        }
    }

    /// Create an alert for an expired auto-exit confirmation.
    pub fn create_expiry_alert(&self, pending: &PendingAutoExit) -> Alert {
        let il_pct = pending.il_ratio * Decimal::ONE_HUNDRED;

        Alert {
            severity: flowpilot_core::types::AlertSeverity::Warning,
            title: format!("Auto-Exit Confirmation Expired: {}", pending.pool_name),
            message: format!(
                "The auto-exit confirmation for position {pos_id} has expired.\n\
                 \n\
                 IL at request: {il_pct:.2}%\n\
                 Net P&L at request: {net_pnl:.2}%\n\
                 \n\
                 The position was NOT closed. If thresholds are still breached,\n\
                 a new confirmation request may be generated.",
                pos_id = truncate_id(&pending.position_id),
                il_pct = il_pct,
                net_pnl = pending.net_pnl_pct,
            ),
            strategy: Some(format!("LP-{}-AutoExit", pending.protocol)),
            timestamp: Utc::now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PositionStatus, Protocol};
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

    fn make_metrics(il_ratio: Decimal, in_range: bool) -> ILMetrics {
        ILMetrics {
            position_id: "pos123456789abcdef".into(),
            current_price: dec!(150),
            il_ratio,
            il_absolute: il_ratio * dec!(3000),
            lp_value: dec!(3000) + il_ratio * dec!(3000),
            hodl_value: dec!(3000),
            fees_earned: dec!(225),
            net_pnl: il_ratio * dec!(3000) + dec!(225),
            net_pnl_pct: (il_ratio + dec!(0.075)) * dec!(100),
            in_range,
            calculated_at: Utc::now(),
        }
    }

    #[test]
    fn test_monitor_no_alerts_healthy_position() {
        let mut monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.02), true); // Only 2% IL, in range

        let alerts = monitor.evaluate_position(&position, &pool, &metrics);
        assert!(alerts.is_empty());
    }

    #[test]
    fn test_monitor_il_warning_alert() {
        let mut monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.06), true); // 6% IL > 5% warning

        let alerts = monitor.evaluate_position(&position, &pool, &metrics);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].alert_type, ILAlertType::ILWarning);
    }

    #[test]
    fn test_monitor_il_critical_alert() {
        let mut monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.12), true); // 12% IL > 10% critical

        let alerts = monitor.evaluate_position(&position, &pool, &metrics);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].alert_type, ILAlertType::ILCritical);
    }

    #[test]
    fn test_monitor_out_of_range_alert() {
        let mut monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();

        // First call - establish baseline
        let metrics1 = make_metrics(dec!(-0.02), true);
        let _ = monitor.evaluate_position(&position, &pool, &metrics1);

        // Second call - position goes out of range
        let metrics2 = make_metrics(dec!(-0.02), false);
        let alerts = monitor.evaluate_position(&position, &pool, &metrics2);

        assert!(
            alerts
                .iter()
                .any(|a| a.alert_type == ILAlertType::OutOfRange)
        );
    }

    #[test]
    fn test_monitor_back_in_range_alert() {
        let mut monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();

        // Establish out-of-range state
        let metrics1 = make_metrics(dec!(-0.02), true);
        let _ = monitor.evaluate_position(&position, &pool, &metrics1);
        let metrics2 = make_metrics(dec!(-0.02), false);
        let _ = monitor.evaluate_position(&position, &pool, &metrics2);

        // Now back in range
        let metrics3 = make_metrics(dec!(-0.02), true);
        let alerts = monitor.evaluate_position(&position, &pool, &metrics3);

        assert!(
            alerts
                .iter()
                .any(|a| a.alert_type == ILAlertType::BackInRange)
        );
    }

    #[test]
    fn test_monitor_cooldown_prevents_duplicate_alerts() {
        let mut monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.12), true); // Critical IL

        // First evaluation - should alert
        let alerts1 = monitor.evaluate_position(&position, &pool, &metrics);
        assert_eq!(alerts1.len(), 1);

        // Second evaluation - should be blocked by cooldown
        let alerts2 = monitor.evaluate_position(&position, &pool, &metrics);
        assert!(alerts2.is_empty());
    }

    #[test]
    fn test_daily_summary_generation() {
        let monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.03), true);

        let summary = monitor.generate_daily_summary(&position, &pool, &metrics);
        assert!(summary.is_some());
        assert_eq!(summary.unwrap().alert_type, ILAlertType::DailySummary);
    }

    #[test]
    fn test_daily_summary_disabled() {
        let config = ILAlertConfig {
            daily_summary_enabled: false,
            ..Default::default()
        };
        let monitor = ILAlertMonitor::new(config);
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.03), true);

        let summary = monitor.generate_daily_summary(&position, &pool, &metrics);
        assert!(summary.is_none());
    }

    #[test]
    fn test_il_alert_to_core_alert() {
        let metrics = make_metrics(dec!(-0.08), true);
        let alert = ILAlert {
            alert_type: ILAlertType::ILWarning,
            position_id: "pos123".into(),
            pool_name: "SOL/USDC".into(),
            protocol: "Orca".into(),
            metrics,
            timestamp: Utc::now(),
        };

        let core_alert = alert.to_core_alert();
        assert!(core_alert.title.contains("IL Warning"));
        assert!(core_alert.title.contains("SOL/USDC"));
        assert!(matches!(
            core_alert.severity,
            flowpilot_core::types::AlertSeverity::Warning
        ));
        assert!(core_alert.strategy.is_some());
    }

    #[test]
    fn test_position_closed_clears_state() {
        let mut monitor = ILAlertMonitor::with_defaults();
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.12), true);

        // Trigger an alert to populate state
        let _ = monitor.evaluate_position(&position, &pool, &metrics);

        // Close position
        monitor.position_closed(&position.id);

        // Should be able to alert again immediately (state cleared)
        let alerts = monitor.evaluate_position(&position, &pool, &metrics);
        assert!(!alerts.is_empty());
    }

    #[test]
    fn test_format_il_alert_message() {
        use super::super::format::format_il_alert_message;

        let metrics = make_metrics(dec!(-0.05), true);
        let alert = ILAlert {
            alert_type: ILAlertType::ILWarning,
            position_id: "pos123456789abcdef".into(),
            pool_name: "SOL/USDC".into(),
            protocol: "Orca".into(),
            metrics,
            timestamp: Utc::now(),
        };

        let msg = format_il_alert_message(&alert);
        assert!(msg.contains("SOL/USDC"));
        assert!(msg.contains("Orca"));
        assert!(msg.contains("IL:"));
        assert!(msg.contains("Net P&L:"));
        assert!(msg.contains("In Range"));
    }

    // =============================================================================
    // ILAutoExitMonitor Tests
    // =============================================================================

    #[test]
    fn test_auto_exit_monitor_creation_disabled() {
        let monitor = ILAutoExitMonitor::with_auto_exit_disabled(ILAlertConfig::default());
        assert!(!monitor.is_auto_exit_enabled());
    }

    #[test]
    fn test_auto_exit_monitor_creation_enabled() {
        let config = AutoExitConfig::conservative();
        let monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();
        assert!(monitor.is_auto_exit_enabled());
    }

    #[test]
    fn test_auto_exit_monitor_creation_invalid_config() {
        let config = AutoExitConfig {
            enabled: true,
            il_exit_threshold: dec!(0.10), // Invalid
            ..Default::default()
        };
        let result = ILAutoExitMonitor::new(ILAlertConfig::default(), config);
        assert!(result.is_err());
    }

    #[test]
    fn test_auto_exit_disabled_returns_no_action() {
        let mut monitor = ILAutoExitMonitor::with_auto_exit_disabled(ILAlertConfig::default());
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.30), true); // Severe IL

        let decision = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        assert!(matches!(decision, AutoExitDecision::NoAction));
    }

    #[test]
    fn test_auto_exit_excluded_position() {
        let config = AutoExitConfig {
            enabled: true,
            excluded_positions: vec!["pos123456789abcdef".into()],
            ..AutoExitConfig::conservative()
        };
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.30), true);

        let decision = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        assert!(matches!(decision, AutoExitDecision::Blocked { .. }));
    }

    #[test]
    fn test_auto_exit_no_threshold_breach() {
        let config = AutoExitConfig::conservative();
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.05), true); // Only 5% IL, below threshold

        let decision = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        assert!(matches!(decision, AutoExitDecision::NoAction));
    }

    #[test]
    fn test_auto_exit_il_threshold_breach_pending_confirmation() {
        let config = AutoExitConfig::conservative(); // require_confirmation = true
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        // Create metrics with IL breaching -25% threshold
        let metrics = ILMetrics {
            position_id: position.id.clone(),
            current_price: dec!(150),
            il_ratio: dec!(-0.30), // 30% IL > 25% threshold
            il_absolute: dec!(-900),
            lp_value: dec!(2100),
            hodl_value: dec!(3000),
            fees_earned: dec!(100),
            net_pnl_pct: dec!(-27), // Net loss but not breaching -30% threshold
            net_pnl: dec!(-800),
            in_range: true,
            calculated_at: Utc::now(),
        };

        let decision = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        assert!(matches!(
            decision,
            AutoExitDecision::PendingConfirmation {
                reason: AutoExitReason::ILThresholdBreached,
                ..
            }
        ));
    }

    #[test]
    fn test_auto_exit_immediate_execution() {
        let config = AutoExitConfig {
            enabled: true,
            require_confirmation: false, // No confirmation required
            il_exit_threshold: dec!(-0.20),
            net_loss_exit_threshold: dec!(-0.25),
            ..Default::default()
        };
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        let metrics = ILMetrics {
            position_id: position.id.clone(),
            current_price: dec!(150),
            il_ratio: dec!(-0.25),
            il_absolute: dec!(-750),
            lp_value: dec!(2250),
            hodl_value: dec!(3000),
            fees_earned: dec!(100),
            net_pnl_pct: dec!(-22),
            net_pnl: dec!(-650),
            in_range: true,
            calculated_at: Utc::now(),
        };

        let decision = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        assert!(matches!(
            decision,
            AutoExitDecision::ExecuteExit {
                reason: AutoExitReason::ILThresholdBreached,
                ..
            }
        ));
    }

    #[test]
    fn test_auto_exit_both_thresholds_breached() {
        let config = AutoExitConfig::conservative();
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        let metrics = ILMetrics {
            position_id: position.id.clone(),
            current_price: dec!(150),
            il_ratio: dec!(-0.30), // Breaches -25%
            il_absolute: dec!(-900),
            lp_value: dec!(2100),
            hodl_value: dec!(3000),
            fees_earned: dec!(50),
            net_pnl_pct: dec!(-32), // Breaches -30%
            net_pnl: dec!(-850),
            in_range: true,
            calculated_at: Utc::now(),
        };

        let decision = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        match decision {
            AutoExitDecision::PendingConfirmation { reason, .. } => {
                assert_eq!(reason, AutoExitReason::BothThresholdsBreached);
            }
            _ => panic!("Expected PendingConfirmation"),
        }
    }

    #[test]
    fn test_auto_exit_daily_limit() {
        let config = AutoExitConfig {
            enabled: true,
            daily_exit_limit: 2,
            cooldown_secs: 0, // Disable cooldown for this test
            ..AutoExitConfig::conservative()
        };
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        // Record 2 exits (reaching limit) for different positions
        monitor.record_exit_executed("other_pos_1");
        monitor.record_exit_executed("other_pos_2");

        let position = make_position();
        let pool = make_pool();
        let metrics = ILMetrics {
            position_id: position.id.clone(),
            current_price: dec!(150),
            il_ratio: dec!(-0.30),
            il_absolute: dec!(-900),
            lp_value: dec!(2100),
            hodl_value: dec!(3000),
            fees_earned: dec!(100),
            net_pnl_pct: dec!(-27),
            net_pnl: dec!(-800),
            in_range: true,
            calculated_at: Utc::now(),
        };

        let decision = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        match decision {
            AutoExitDecision::Blocked { reason, .. } => {
                assert!(reason.contains("Daily exit limit"));
            }
            other => panic!("Expected Blocked due to daily limit, got {:?}", other),
        }
    }

    #[test]
    fn test_auto_exit_confirm_success() {
        let config = AutoExitConfig::conservative();
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        let metrics = ILMetrics {
            position_id: position.id.clone(),
            current_price: dec!(150),
            il_ratio: dec!(-0.30),
            il_absolute: dec!(-900),
            lp_value: dec!(2100),
            hodl_value: dec!(3000),
            fees_earned: dec!(100),
            net_pnl_pct: dec!(-27),
            net_pnl: dec!(-800),
            in_range: true,
            calculated_at: Utc::now(),
        };

        // Trigger pending confirmation
        let _ = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        assert!(monitor.get_pending_confirmation(&position.id).is_some());

        // Confirm the exit
        let result = monitor.confirm_auto_exit(&position.id);
        assert!(result.is_ok());
        let pending = result.unwrap();
        assert_eq!(pending.position_id, position.id);

        // Should be removed from pending
        assert!(monitor.get_pending_confirmation(&position.id).is_none());
    }

    #[test]
    fn test_auto_exit_reject_success() {
        let config = AutoExitConfig::conservative();
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        let metrics = ILMetrics {
            position_id: position.id.clone(),
            current_price: dec!(150),
            il_ratio: dec!(-0.30),
            il_absolute: dec!(-900),
            lp_value: dec!(2100),
            hodl_value: dec!(3000),
            fees_earned: dec!(100),
            net_pnl_pct: dec!(-27),
            net_pnl: dec!(-800),
            in_range: true,
            calculated_at: Utc::now(),
        };

        // Trigger pending confirmation
        let _ = monitor.evaluate_auto_exit(&position, &pool, &metrics);

        // Reject the exit
        let result = monitor.reject_auto_exit(&position.id);
        assert!(result.is_ok());

        // Should be removed from pending
        assert!(monitor.get_pending_confirmation(&position.id).is_none());
    }

    #[test]
    fn test_auto_exit_confirm_not_found() {
        let config = AutoExitConfig::conservative();
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let result = monitor.confirm_auto_exit("nonexistent");
        assert!(matches!(result, Err(AutoExitError::PositionNotFound(_))));
    }

    #[test]
    fn test_auto_exit_reject_not_found() {
        let config = AutoExitConfig::conservative();
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let result = monitor.reject_auto_exit("nonexistent");
        assert!(matches!(result, Err(AutoExitError::PositionNotFound(_))));
    }

    #[test]
    fn test_create_confirmation_alert() {
        let config = AutoExitConfig::conservative();
        let monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let pending = PendingAutoExit {
            position_id: "pos123456789abcdef".into(),
            pool_name: "SOL/USDC".into(),
            protocol: Protocol::Orca,
            il_ratio: dec!(-0.28),
            net_pnl_pct: dec!(-25),
            reason: AutoExitReason::ILThresholdBreached,
            requested_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::seconds(300),
        };

        let alert = monitor.create_confirmation_alert(&pending);
        assert!(alert.title.contains("AUTO-EXIT CONFIRMATION NEEDED"));
        assert!(alert.message.contains("WARNING"));
        assert!(alert.message.contains("/lp exit confirm"));
        assert!(alert.message.contains("/lp exit reject"));
    }

    #[test]
    fn test_create_expiry_alert() {
        let config = AutoExitConfig::conservative();
        let monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let pending = PendingAutoExit {
            position_id: "pos123456789abcdef".into(),
            pool_name: "SOL/USDC".into(),
            protocol: Protocol::Orca,
            il_ratio: dec!(-0.28),
            net_pnl_pct: dec!(-25),
            reason: AutoExitReason::ILThresholdBreached,
            requested_at: Utc::now() - chrono::Duration::seconds(600),
            expires_at: Utc::now() - chrono::Duration::seconds(300),
        };

        let alert = monitor.create_expiry_alert(&pending);
        assert!(alert.title.contains("Expired"));
        assert!(alert.message.contains("NOT closed"));
    }

    #[test]
    fn test_auto_exit_monitor_position_closed() {
        let config = AutoExitConfig::conservative();
        let mut monitor = ILAutoExitMonitor::new(ILAlertConfig::default(), config).unwrap();

        let position = make_position();
        let pool = make_pool();
        let metrics = ILMetrics {
            position_id: position.id.clone(),
            current_price: dec!(150),
            il_ratio: dec!(-0.30),
            il_absolute: dec!(-900),
            lp_value: dec!(2100),
            hodl_value: dec!(3000),
            fees_earned: dec!(100),
            net_pnl_pct: dec!(-27),
            net_pnl: dec!(-800),
            in_range: true,
            calculated_at: Utc::now(),
        };

        // Trigger pending confirmation
        let _ = monitor.evaluate_auto_exit(&position, &pool, &metrics);
        assert!(monitor.get_pending_confirmation(&position.id).is_some());

        // Close position - should clear all state
        monitor.position_closed(&position.id);

        // Pending should be gone
        assert!(monitor.get_pending_confirmation(&position.id).is_none());
    }
}
