//! Jito bundle simulation for arbitrage backtesting.
//!
//! Simulates the probability of Jito bundle inclusion based on tip amount,
//! network congestion, and competition for block space.

use rand::Rng;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Configuration for Jito bundle simulation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JitoSimConfig {
    /// Base inclusion probability at minimum tip (0.0 to 1.0).
    pub base_inclusion_rate: f64,
    /// Tip amount (in lamports) that achieves 99% inclusion.
    pub high_confidence_tip_lamports: u64,
    /// Simulated network congestion factor (0.0 = low, 1.0 = high).
    pub congestion_factor: f64,
    /// Enable deterministic mode for reproducible backtests.
    pub deterministic: bool,
    /// Seed for deterministic RNG.
    pub seed: u64,
}

impl Default for JitoSimConfig {
    fn default() -> Self {
        Self {
            base_inclusion_rate: 0.5,
            high_confidence_tip_lamports: 100_000, // 0.0001 SOL
            congestion_factor: 0.3,
            deterministic: true,
            seed: 42,
        }
    }
}

/// Result of a simulated bundle submission.
#[derive(Debug, Clone)]
pub struct BundleSimResult {
    /// Whether the bundle was included.
    pub included: bool,
    /// Simulated slot number.
    pub slot: u64,
    /// Actual tip paid (in lamports).
    pub tip_paid: u64,
    /// Computed inclusion probability.
    pub inclusion_probability: f64,
}

/// Simulates Jito bundle behavior for backtesting.
pub struct JitoBundleSimulator {
    config: JitoSimConfig,
    rng: rand::rngs::StdRng,
    current_slot: u64,
}

impl JitoBundleSimulator {
    /// Create a new simulator with the given configuration.
    pub fn new(config: JitoSimConfig) -> Self {
        use rand::SeedableRng;

        let rng = if config.deterministic {
            rand::rngs::StdRng::seed_from_u64(config.seed)
        } else {
            rand::rngs::StdRng::from_entropy()
        };

        Self {
            config,
            rng,
            current_slot: 0,
        }
    }

    /// Create a simulator with default configuration.
    pub fn default_sim() -> Self {
        Self::new(JitoSimConfig::default())
    }

    /// Simulate a bundle submission.
    ///
    /// Returns whether the bundle was included based on tip amount and network conditions.
    pub fn simulate_bundle(&mut self, tip_lamports: u64) -> BundleSimResult {
        let probability = self.calculate_inclusion_probability(tip_lamports);

        let included = self.rng.r#gen::<f64>() < probability;

        if included {
            self.current_slot += 1;
        }

        BundleSimResult {
            included,
            slot: self.current_slot,
            tip_paid: tip_lamports,
            inclusion_probability: probability,
        }
    }

    /// Simulate a bundle with expected profit consideration.
    ///
    /// Models competitive dynamics where higher-profit opportunities
    /// face more competition and may need higher tips.
    pub fn simulate_with_profit(
        &mut self,
        tip_lamports: u64,
        expected_profit_lamports: u64,
    ) -> BundleSimResult {
        // Higher profit opportunities attract more competition
        let competition_factor = if expected_profit_lamports > 1_000_000 {
            // > 0.001 SOL profit attracts competition
            0.8 + (expected_profit_lamports as f64 / 10_000_000.0).min(0.15)
        } else {
            1.0
        };

        let base_probability = self.calculate_inclusion_probability(tip_lamports);
        let adjusted_probability = base_probability * competition_factor;

        let included = self.rng.r#gen::<f64>() < adjusted_probability;

        if included {
            self.current_slot += 1;
        }

        BundleSimResult {
            included,
            slot: self.current_slot,
            tip_paid: tip_lamports,
            inclusion_probability: adjusted_probability,
        }
    }

    /// Calculate inclusion probability based on tip and network conditions.
    fn calculate_inclusion_probability(&self, tip_lamports: u64) -> f64 {
        // Model: probability increases logarithmically with tip
        // P(include) = base_rate + (1 - base_rate) * (1 - e^(-tip/scale))

        let tip_f = tip_lamports as f64;
        let scale = self.config.high_confidence_tip_lamports as f64 / 4.6; // ln(100) ~ 4.6

        let tip_factor = 1.0 - (-tip_f / scale).exp();
        let base_probability =
            self.config.base_inclusion_rate + (1.0 - self.config.base_inclusion_rate) * tip_factor;

        // Apply congestion penalty
        let congestion_penalty = self.config.congestion_factor * 0.3;
        (base_probability - congestion_penalty).clamp(0.0, 1.0)
    }

    /// Get the current simulated slot.
    pub fn current_slot(&self) -> u64 {
        self.current_slot
    }

    /// Set the current slot (for synchronizing with backtest time).
    pub fn set_slot(&mut self, slot: u64) {
        self.current_slot = slot;
    }

    /// Reset the simulator state.
    pub fn reset(&mut self) {
        use rand::SeedableRng;

        self.current_slot = 0;
        if self.config.deterministic {
            self.rng = rand::rngs::StdRng::seed_from_u64(self.config.seed);
        }
    }

    /// Calculate the minimum tip needed for a target inclusion probability.
    pub fn min_tip_for_probability(&self, target_probability: f64) -> u64 {
        if target_probability <= self.config.base_inclusion_rate {
            return 0;
        }

        // Inverse of the probability function
        let adjusted_target = target_probability + self.config.congestion_factor * 0.3;
        let adjusted_target = adjusted_target.min(0.99);

        let scale = self.config.high_confidence_tip_lamports as f64 / 4.6;
        let tip_factor = (adjusted_target - self.config.base_inclusion_rate)
            / (1.0 - self.config.base_inclusion_rate);

        if tip_factor >= 1.0 {
            return self.config.high_confidence_tip_lamports * 2;
        }

        let tip = -scale * (1.0 - tip_factor).ln();
        tip.ceil() as u64
    }

    /// Estimate optimal tip for a given profit opportunity.
    ///
    /// Returns the tip that maximizes expected value: E[profit - tip | included].
    pub fn optimal_tip(&self, expected_profit_lamports: u64) -> u64 {
        // Simple heuristic: tip 5-15% of expected profit, bounded by min/max
        let min_tip = 5_000u64; // 0.000005 SOL
        let max_tip = self.config.high_confidence_tip_lamports;

        let pct_tip = (expected_profit_lamports as f64 * 0.10) as u64;
        pct_tip.max(min_tip).min(max_tip)
    }
}

/// Convert lamports to SOL as Decimal.
pub fn lamports_to_sol(lamports: u64) -> Decimal {
    Decimal::from(lamports) / dec!(1_000_000_000)
}

/// Convert SOL to lamports.
pub fn sol_to_lamports(sol: Decimal) -> u64 {
    let lamports = sol * dec!(1_000_000_000);
    lamports.try_into().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = JitoSimConfig::default();
        assert_eq!(config.base_inclusion_rate, 0.5);
        assert!(config.deterministic);
    }

    #[test]
    fn test_deterministic_simulation() {
        let config = JitoSimConfig {
            deterministic: true,
            seed: 12345,
            ..Default::default()
        };

        let mut sim1 = JitoBundleSimulator::new(config.clone());
        let mut sim2 = JitoBundleSimulator::new(config);

        // Same seed should produce same results
        let results1: Vec<_> = (0..10)
            .map(|_| sim1.simulate_bundle(10_000).included)
            .collect();
        let results2: Vec<_> = (0..10)
            .map(|_| sim2.simulate_bundle(10_000).included)
            .collect();

        assert_eq!(results1, results2);
    }

    #[test]
    fn test_higher_tip_higher_inclusion() {
        let sim = JitoBundleSimulator::default_sim();

        let low_tip_prob = sim.calculate_inclusion_probability(1_000);
        let high_tip_prob = sim.calculate_inclusion_probability(100_000);

        assert!(
            high_tip_prob > low_tip_prob,
            "higher tip should have higher inclusion probability"
        );
    }

    #[test]
    fn test_inclusion_probability_bounds() {
        let sim = JitoBundleSimulator::default_sim();

        let prob_zero = sim.calculate_inclusion_probability(0);
        let prob_high = sim.calculate_inclusion_probability(1_000_000);

        assert!(prob_zero >= 0.0 && prob_zero <= 1.0);
        assert!(prob_high >= 0.0 && prob_high <= 1.0);
    }

    #[test]
    fn test_min_tip_for_probability() {
        let sim = JitoBundleSimulator::default_sim();

        let tip_90 = sim.min_tip_for_probability(0.90);
        let tip_50 = sim.min_tip_for_probability(0.50);

        assert!(tip_90 > tip_50, "90% probability should need higher tip");
    }

    #[test]
    fn test_optimal_tip() {
        let sim = JitoBundleSimulator::default_sim();

        let tip_small = sim.optimal_tip(10_000);
        let tip_large = sim.optimal_tip(1_000_000);

        // Tip should scale with profit
        assert!(tip_large > tip_small);

        // But be bounded
        assert!(tip_large <= sim.config.high_confidence_tip_lamports);
    }

    #[test]
    fn test_lamports_conversion() {
        assert_eq!(lamports_to_sol(1_000_000_000), dec!(1));
        assert_eq!(lamports_to_sol(500_000_000), dec!(0.5));

        assert_eq!(sol_to_lamports(dec!(1)), 1_000_000_000);
        assert_eq!(sol_to_lamports(dec!(0.001)), 1_000_000);
    }

    #[test]
    fn test_reset() {
        let config = JitoSimConfig {
            deterministic: true,
            seed: 42,
            ..Default::default()
        };

        let mut sim = JitoBundleSimulator::new(config);

        let first_result = sim.simulate_bundle(10_000).included;
        sim.simulate_bundle(10_000);
        sim.simulate_bundle(10_000);

        sim.reset();

        let after_reset = sim.simulate_bundle(10_000).included;
        assert_eq!(first_result, after_reset);
    }

    #[test]
    fn test_simulate_with_profit_competition() {
        let mut sim = JitoBundleSimulator::default_sim();

        // High profit opportunity should have lower inclusion rate due to competition
        // (other searchers targeting the same opportunity)
        let low_profit_result = sim.simulate_with_profit(50_000, 100_000);
        sim.reset();
        let high_profit_result = sim.simulate_with_profit(50_000, 10_000_000);

        // With same tip, high profit should have lower or equal probability
        assert!(
            high_profit_result.inclusion_probability <= low_profit_result.inclusion_probability
        );
    }

    #[test]
    fn test_slot_progression() {
        let config = JitoSimConfig {
            base_inclusion_rate: 1.0, // Always include
            congestion_factor: 0.0,
            deterministic: true,
            seed: 42,
            high_confidence_tip_lamports: 100_000,
        };

        let mut sim = JitoBundleSimulator::new(config);

        assert_eq!(sim.current_slot(), 0);

        sim.simulate_bundle(100_000);
        assert_eq!(sim.current_slot(), 1);

        sim.simulate_bundle(100_000);
        assert_eq!(sim.current_slot(), 2);
    }
}
