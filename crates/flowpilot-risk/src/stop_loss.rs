use std::sync::atomic::{AtomicBool, Ordering};

use rust_decimal::Decimal;

use flowpilot_core::types::{Portfolio, RiskDecision};

/// Per-strategy stop-loss evaluation.
///
/// Uses `AtomicBool` for `triggered` so that `evaluate` can be called from
/// `&self` contexts (e.g., `RiskGate::check_order`) while remaining `Sync`.
#[derive(Debug)]
pub struct StopLoss {
    /// Stop-loss threshold as a percentage of entry value.
    threshold_pct: Decimal,
    /// Whether this stop-loss has been triggered.
    triggered: AtomicBool,
}

impl Clone for StopLoss {
    fn clone(&self) -> Self {
        Self {
            threshold_pct: self.threshold_pct,
            triggered: AtomicBool::new(self.triggered.load(Ordering::Relaxed)),
        }
    }
}

impl StopLoss {
    /// Create a new stop-loss with the given percentage threshold.
    /// E.g., `threshold_pct = 5` means trigger when loss exceeds 5%.
    pub fn new(threshold_pct: Decimal) -> Self {
        Self {
            threshold_pct,
            triggered: AtomicBool::new(false),
        }
    }

    /// Evaluate whether the stop-loss should be triggered based on portfolio drawdown.
    /// Uses `AtomicBool` interior mutability so this works from `&self`.
    pub fn evaluate(&self, portfolio: &Portfolio) -> RiskDecision {
        if self.triggered.load(Ordering::Relaxed) {
            return RiskDecision::Rejected {
                reason: "stop-loss already triggered",
            };
        }

        if portfolio.current_drawdown_pct >= self.threshold_pct {
            self.triggered.store(true, Ordering::Relaxed);
            return RiskDecision::Rejected {
                reason: "stop-loss triggered: drawdown exceeds threshold",
            };
        }

        RiskDecision::Approved
    }

    /// Check if stop-loss has been triggered.
    pub fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::Relaxed)
    }

    /// Reset the stop-loss (e.g., after manual review).
    pub fn reset(&mut self) {
        self.triggered.store(false, Ordering::Relaxed);
    }

    /// Get the threshold percentage.
    pub fn threshold_pct(&self) -> Decimal {
        self.threshold_pct
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn portfolio_with_drawdown(drawdown_pct: Decimal) -> Portfolio {
        let mut p = Portfolio::new();
        p.current_drawdown_pct = drawdown_pct;
        p
    }

    #[test]
    fn test_stop_loss_not_triggered() {
        let sl = StopLoss::new(dec!(5));
        let portfolio = portfolio_with_drawdown(dec!(3));
        match sl.evaluate(&portfolio) {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
        assert!(!sl.is_triggered());
    }

    #[test]
    fn test_stop_loss_triggered() {
        let sl = StopLoss::new(dec!(5));
        let portfolio = portfolio_with_drawdown(dec!(6));
        match sl.evaluate(&portfolio) {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("stop-loss triggered"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
        assert!(sl.is_triggered());
    }

    #[test]
    fn test_stop_loss_stays_triggered() {
        let sl = StopLoss::new(dec!(5));
        let portfolio = portfolio_with_drawdown(dec!(6));
        sl.evaluate(&portfolio);
        // Even if drawdown recovers, still triggered
        let recovered = portfolio_with_drawdown(dec!(2));
        match sl.evaluate(&recovered) {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("already triggered"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
    }

    #[test]
    fn test_stop_loss_reset() {
        let mut sl = StopLoss::new(dec!(5));
        let portfolio = portfolio_with_drawdown(dec!(6));
        sl.evaluate(&portfolio);
        assert!(sl.is_triggered());
        sl.reset();
        assert!(!sl.is_triggered());

        let recovered = portfolio_with_drawdown(dec!(2));
        match sl.evaluate(&recovered) {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
    }

    #[test]
    fn test_stop_loss_exact_threshold() {
        let sl = StopLoss::new(dec!(5));
        let portfolio = portfolio_with_drawdown(dec!(5));
        match sl.evaluate(&portfolio) {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("stop-loss triggered"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
    }
}
