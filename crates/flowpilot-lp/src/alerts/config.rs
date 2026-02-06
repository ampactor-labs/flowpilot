//! Configuration types for the IL Alert System.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Configuration for IL alert thresholds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ILAlertConfig {
    /// IL ratio threshold for warning alerts (e.g., -0.05 = 5% IL).
    pub il_warning_threshold: Decimal,
    /// IL ratio threshold for critical alerts (e.g., -0.10 = 10% IL).
    pub il_critical_threshold: Decimal,
    /// Net P&L threshold for critical alerts (e.g., -0.15 = 15% loss).
    pub net_loss_critical_threshold: Decimal,
    /// Enable alerts when position goes out of range.
    pub alert_on_out_of_range: bool,
    /// Minimum time between alerts for the same position (seconds).
    pub alert_cooldown_secs: u64,
    /// Enable daily IL summary reports.
    pub daily_summary_enabled: bool,
}

impl Default for ILAlertConfig {
    fn default() -> Self {
        Self {
            il_warning_threshold: Decimal::new(-5, 2),         // -5% IL
            il_critical_threshold: Decimal::new(-10, 2),       // -10% IL
            net_loss_critical_threshold: Decimal::new(-15, 2), // -15% net loss
            alert_on_out_of_range: true,
            alert_cooldown_secs: 3600, // 1 hour between alerts per position
            daily_summary_enabled: true,
        }
    }
}

// =============================================================================
// Auto-Exit Configuration (DANGEROUS FEATURE)
// =============================================================================

/// Configuration for automatic position exit on IL threshold breach.
///
/// # WARNING: DANGEROUS FEATURE
///
/// Auto-exit will automatically close positions and withdraw liquidity when
/// IL exceeds the configured threshold. This is a destructive operation that:
///
/// - Realizes impermanent loss permanently
/// - Incurs transaction fees
/// - May execute at unfavorable prices during high volatility
/// - Cannot be undone
///
/// Use with extreme caution. Consider:
/// - Setting `require_confirmation: true` to get alerts before execution
/// - Using conservative thresholds (e.g., -20% or worse)
/// - Testing in paper mode first
/// - Only enabling for positions you're willing to close automatically
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoExitConfig {
    /// Master enable switch. Must be explicitly set to `true`.
    /// Default is `false` for safety.
    pub enabled: bool,

    /// IL ratio threshold that triggers auto-exit (e.g., -0.15 = 15% IL).
    /// Must be more negative than the critical alert threshold.
    /// Default is -0.20 (20% IL).
    pub il_exit_threshold: Decimal,

    /// Net loss threshold that triggers auto-exit (e.g., -0.25 = 25% loss).
    /// This considers IL minus fees earned.
    /// Default is -0.25 (25% net loss).
    pub net_loss_exit_threshold: Decimal,

    /// If true, send an alert and wait for user confirmation before exiting.
    /// If false, exit immediately when threshold is breached.
    /// Default is `true` for safety.
    pub require_confirmation: bool,

    /// Timeout in seconds to wait for confirmation before canceling the exit.
    /// Only used when `require_confirmation` is true.
    /// Default is 300 seconds (5 minutes).
    pub confirmation_timeout_secs: u64,

    /// Minimum time between auto-exit attempts for the same position (seconds).
    /// Prevents rapid repeated attempts during volatile conditions.
    /// Default is 600 seconds (10 minutes).
    pub cooldown_secs: u64,

    /// Optional list of position IDs that are excluded from auto-exit.
    /// Use this to protect specific positions.
    #[serde(default)]
    pub excluded_positions: Vec<String>,

    /// Maximum number of auto-exits per day across all positions.
    /// Set to 0 for unlimited. Default is 3.
    pub daily_exit_limit: u32,
}

impl Default for AutoExitConfig {
    fn default() -> Self {
        Self {
            enabled: false,                                // DISABLED BY DEFAULT FOR SAFETY
            il_exit_threshold: Decimal::new(-20, 2),       // -20% IL
            net_loss_exit_threshold: Decimal::new(-25, 2), // -25% net loss
            require_confirmation: true,                    // REQUIRE CONFIRMATION BY DEFAULT
            confirmation_timeout_secs: 300,                // 5 minutes
            cooldown_secs: 600,                            // 10 minutes
            excluded_positions: Vec::new(),
            daily_exit_limit: 3,
        }
    }
}

impl AutoExitConfig {
    /// Create a config with auto-exit disabled (safe default).
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Create a config with conservative settings and confirmation required.
    ///
    /// - IL threshold: -25%
    /// - Net loss threshold: -30%
    /// - Confirmation required: yes
    pub fn conservative() -> Self {
        Self {
            enabled: true,
            il_exit_threshold: Decimal::new(-25, 2),
            net_loss_exit_threshold: Decimal::new(-30, 2),
            require_confirmation: true,
            confirmation_timeout_secs: 600, // 10 minutes
            cooldown_secs: 900,             // 15 minutes
            excluded_positions: Vec::new(),
            daily_exit_limit: 2,
        }
    }

    /// Validate that the configuration is sane.
    pub fn validate(&self) -> Result<(), AutoExitError> {
        // IL threshold must be negative
        if self.il_exit_threshold >= Decimal::ZERO {
            return Err(AutoExitError::InvalidConfig(
                "il_exit_threshold must be negative".into(),
            ));
        }

        // Net loss threshold must be negative
        if self.net_loss_exit_threshold >= Decimal::ZERO {
            return Err(AutoExitError::InvalidConfig(
                "net_loss_exit_threshold must be negative".into(),
            ));
        }

        // Exit threshold should be more severe than alert threshold
        // (This is a warning, not an error, but we enforce it)
        if self.il_exit_threshold > Decimal::new(-15, 2) {
            return Err(AutoExitError::InvalidConfig(
                "il_exit_threshold should be -15% or worse for safety".into(),
            ));
        }

        Ok(())
    }

    /// Check if a position is excluded from auto-exit.
    pub fn is_excluded(&self, position_id: &str) -> bool {
        self.excluded_positions.iter().any(|id| id == position_id)
    }
}

/// Errors that can occur during auto-exit operations.
#[derive(Error, Debug)]
pub enum AutoExitError {
    #[error("auto-exit is disabled")]
    Disabled,

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("position is excluded from auto-exit: {0}")]
    PositionExcluded(String),

    #[error("auto-exit on cooldown for position {position_id}, {remaining_secs}s remaining")]
    OnCooldown {
        position_id: String,
        remaining_secs: u64,
    },

    #[error("daily exit limit reached ({limit} exits)")]
    DailyLimitReached { limit: u32 },

    #[error("confirmation required but not received within timeout")]
    ConfirmationTimeout,

    #[error("confirmation rejected by user")]
    ConfirmationRejected,

    #[error("position not found: {0}")]
    PositionNotFound(String),

    #[error("threshold not breached (IL: {il_ratio}, threshold: {threshold})")]
    ThresholdNotBreached {
        il_ratio: Decimal,
        threshold: Decimal,
    },

    #[error("protocol error: {0}")]
    ProtocolError(#[from] flowpilot_core::error::FlowpilotError),

    #[error("transaction failed: {0}")]
    TransactionFailed(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_default_config() {
        let config = ILAlertConfig::default();
        assert_eq!(config.il_warning_threshold, dec!(-0.05));
        assert_eq!(config.il_critical_threshold, dec!(-0.10));
        assert!(config.alert_on_out_of_range);
    }

    #[test]
    fn test_auto_exit_config_default_disabled() {
        let config = AutoExitConfig::default();
        assert!(!config.enabled);
        assert!(config.require_confirmation);
        assert_eq!(config.il_exit_threshold, dec!(-0.20));
        assert_eq!(config.net_loss_exit_threshold, dec!(-0.25));
        assert_eq!(config.daily_exit_limit, 3);
    }

    #[test]
    fn test_auto_exit_config_conservative() {
        let config = AutoExitConfig::conservative();
        assert!(config.enabled);
        assert!(config.require_confirmation);
        assert_eq!(config.il_exit_threshold, dec!(-0.25));
        assert_eq!(config.net_loss_exit_threshold, dec!(-0.30));
        assert_eq!(config.daily_exit_limit, 2);
    }

    #[test]
    fn test_auto_exit_config_validate_success() {
        let config = AutoExitConfig::conservative();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_auto_exit_config_validate_positive_il_threshold() {
        let config = AutoExitConfig {
            il_exit_threshold: dec!(0.10), // Invalid: positive
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_auto_exit_config_validate_positive_net_loss_threshold() {
        let config = AutoExitConfig {
            net_loss_exit_threshold: dec!(0.05), // Invalid: positive
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_auto_exit_config_validate_threshold_too_lenient() {
        let config = AutoExitConfig {
            il_exit_threshold: dec!(-0.05), // Invalid: too lenient (> -15%)
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_auto_exit_config_excluded_positions() {
        let config = AutoExitConfig {
            excluded_positions: vec!["pos1".into(), "pos2".into()],
            ..Default::default()
        };
        assert!(config.is_excluded("pos1"));
        assert!(config.is_excluded("pos2"));
        assert!(!config.is_excluded("pos3"));
    }
}
