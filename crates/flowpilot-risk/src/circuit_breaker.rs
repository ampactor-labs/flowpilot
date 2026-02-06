use std::time::{Duration, Instant};

use rust_decimal::Decimal;
use tracing::warn;

use flowpilot_core::types::{Portfolio, RiskDecision};

/// Circuit breaker: halts all trading when drawdown exceeds a threshold.
/// Includes a cooldown timer before trading can resume.
#[derive(Debug)]
pub struct CircuitBreaker {
    /// Maximum drawdown percentage before the breaker trips.
    max_drawdown_pct: Decimal,
    /// Cooldown duration after the breaker is tripped.
    cooldown: Duration,
    /// When the breaker was tripped (None if not active).
    tripped_at: Option<Instant>,
}

impl CircuitBreaker {
    pub fn new(max_drawdown_pct: Decimal, cooldown_secs: u64) -> Self {
        Self {
            max_drawdown_pct,
            cooldown: Duration::from_secs(cooldown_secs),
            tripped_at: None,
        }
    }

    /// Check portfolio drawdown against the threshold.
    /// If the breaker is currently active and the cooldown has not elapsed, reject.
    /// If the breaker is not active but drawdown exceeds threshold, trip it.
    pub fn check(&mut self, portfolio: &Portfolio) -> RiskDecision {
        // If currently tripped, check if cooldown has elapsed
        if let Some(tripped_at) = self.tripped_at {
            if tripped_at.elapsed() < self.cooldown {
                return RiskDecision::Rejected {
                    reason: "circuit breaker active: cooldown period",
                };
            }
            // Cooldown elapsed - check if drawdown has recovered
            if portfolio.current_drawdown_pct < self.max_drawdown_pct {
                warn!("circuit breaker reset after cooldown");
                self.tripped_at = None;
            } else {
                // Still in drawdown, re-trip
                self.tripped_at = Some(Instant::now());
                return RiskDecision::Rejected {
                    reason: "circuit breaker active: drawdown still exceeds threshold",
                };
            }
        }

        // Check if we should trip
        if portfolio.current_drawdown_pct >= self.max_drawdown_pct {
            warn!(
                drawdown_pct = %portfolio.current_drawdown_pct,
                max_drawdown_pct = %self.max_drawdown_pct,
                "circuit breaker tripped"
            );
            self.tripped_at = Some(Instant::now());
            return RiskDecision::Rejected {
                reason: "circuit breaker tripped: max drawdown exceeded",
            };
        }

        RiskDecision::Approved
    }

    /// Whether the circuit breaker is currently active.
    pub fn is_active(&self) -> bool {
        match self.tripped_at {
            Some(tripped_at) => tripped_at.elapsed() < self.cooldown,
            None => false,
        }
    }

    /// Manually reset the circuit breaker.
    pub fn reset(&mut self) {
        self.tripped_at = None;
    }

    /// Get the max drawdown threshold.
    pub fn max_drawdown_pct(&self) -> Decimal {
        self.max_drawdown_pct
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
    fn test_circuit_breaker_not_tripped() {
        let mut cb = CircuitBreaker::new(dec!(10), 300);
        let portfolio = portfolio_with_drawdown(dec!(5));
        match cb.check(&portfolio) {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
        assert!(!cb.is_active());
    }

    #[test]
    fn test_circuit_breaker_tripped() {
        let mut cb = CircuitBreaker::new(dec!(10), 300);
        let portfolio = portfolio_with_drawdown(dec!(12));
        match cb.check(&portfolio) {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("circuit breaker tripped"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
        assert!(cb.is_active());
    }

    #[test]
    fn test_circuit_breaker_cooldown_active() {
        let mut cb = CircuitBreaker::new(dec!(10), 300);
        let portfolio = portfolio_with_drawdown(dec!(12));
        cb.check(&portfolio);

        // Still in cooldown
        let recovered = portfolio_with_drawdown(dec!(5));
        match cb.check(&recovered) {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("cooldown"));
            }
            other => panic!("expected Rejected during cooldown, got {:?}", other),
        }
    }

    #[test]
    fn test_circuit_breaker_reset() {
        let mut cb = CircuitBreaker::new(dec!(10), 300);
        let portfolio = portfolio_with_drawdown(dec!(12));
        cb.check(&portfolio);
        assert!(cb.is_active());

        cb.reset();
        assert!(!cb.is_active());

        let ok_portfolio = portfolio_with_drawdown(dec!(5));
        match cb.check(&ok_portfolio) {
            RiskDecision::Approved => {}
            other => panic!("expected Approved after reset, got {:?}", other),
        }
    }

    #[test]
    fn test_circuit_breaker_zero_cooldown_resets() {
        let mut cb = CircuitBreaker::new(dec!(10), 0);
        let portfolio = portfolio_with_drawdown(dec!(12));
        cb.check(&portfolio);

        // With zero cooldown, the breaker should reset immediately if drawdown recovers
        let recovered = portfolio_with_drawdown(dec!(5));
        match cb.check(&recovered) {
            RiskDecision::Approved => {}
            other => panic!(
                "expected Approved with zero cooldown + recovery, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_circuit_breaker_exact_threshold() {
        let mut cb = CircuitBreaker::new(dec!(10), 300);
        let portfolio = portfolio_with_drawdown(dec!(10));
        match cb.check(&portfolio) {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("circuit breaker tripped"));
            }
            other => panic!("expected Rejected at exact threshold, got {:?}", other),
        }
    }
}
