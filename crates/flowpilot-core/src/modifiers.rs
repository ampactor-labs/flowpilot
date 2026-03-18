//! Strategy modifiers and composition framework.
//!
//! This module provides a way to wrap strategies with cross-cutting concerns
//! like trailing stops, time-based pauses, and automatic rebalancing.
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_core::modifiers::{ComposedStrategy, TrailingStopModifier, TimePauseModifier};
//! use rust_decimal_macros::dec;
//!
//! let strategy = MyStrategy::new();
//! let composed = ComposedStrategy::new(strategy)
//!     .with_modifier(TrailingStopModifier::new(dec!(5.0)))
//!     .with_modifier(TimePauseModifier::new(vec![0, 1, 2, 3]));
//! ```

use async_trait::async_trait;
use rust_decimal::Decimal;
use std::collections::HashSet;

use crate::error::FlowpilotError;
use crate::traits::{ModifierAction, ModifierState, Strategy, StrategyModifier};
use crate::types::{RiskProfile, StrategyState};

/// A strategy wrapper that applies modifiers before and after each tick.
///
/// `ComposedStrategy` wraps an inner strategy and a list of modifiers.
/// Before each tick, all modifiers' `before_tick` methods are called.
/// If any modifier returns `Pause` or `Stop`, the strategy tick is skipped.
/// After each tick, all modifiers' `after_tick` methods are called.
pub struct ComposedStrategy<S: Strategy> {
    /// The inner strategy being wrapped.
    inner: S,
    /// List of modifiers to apply.
    modifiers: Vec<Box<dyn StrategyModifier>>,
    /// Current modifier state.
    state: ModifierState,
    /// Whether the strategy is currently paused by a modifier.
    paused_by_modifier: bool,
}

impl<S: Strategy> ComposedStrategy<S> {
    /// Create a new composed strategy wrapping the given inner strategy.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            modifiers: Vec::new(),
            state: ModifierState::new(),
            paused_by_modifier: false,
        }
    }

    /// Add a modifier to this composed strategy.
    pub fn with_modifier(mut self, modifier: impl StrategyModifier + 'static) -> Self {
        self.modifiers.push(Box::new(modifier));
        self
    }

    /// Add a modifier to this composed strategy (takes a boxed modifier).
    pub fn with_boxed_modifier(mut self, modifier: Box<dyn StrategyModifier>) -> Self {
        self.modifiers.push(modifier);
        self
    }

    /// Get the names of all attached modifiers.
    pub fn modifier_names(&self) -> Vec<&str> {
        self.modifiers.iter().map(|m| m.name()).collect()
    }

    /// Check if the strategy is currently paused by a modifier.
    pub fn is_paused_by_modifier(&self) -> bool {
        self.paused_by_modifier
    }

    /// Get a reference to the inner strategy.
    pub fn inner(&self) -> &S {
        &self.inner
    }

    /// Get a mutable reference to the inner strategy.
    pub fn inner_mut(&mut self) -> &mut S {
        &mut self.inner
    }

    /// Run all before_tick modifiers and return the combined action.
    fn run_before_tick(&mut self) -> ModifierAction {
        let mut result = ModifierAction::Continue;
        for modifier in &mut self.modifiers {
            let action = modifier.before_tick(&self.state);
            result = combine_actions(result, action);
            if result == ModifierAction::Stop {
                break;
            }
        }
        result
    }

    /// Run all after_tick modifiers and return the combined action.
    fn run_after_tick(&mut self) -> ModifierAction {
        let mut result = ModifierAction::Continue;
        for modifier in &mut self.modifiers {
            let action = modifier.after_tick(&self.state);
            result = combine_actions(result, action);
            if result == ModifierAction::Stop {
                break;
            }
        }
        result
    }

    /// Update the modifier state with new price information.
    pub fn update_price(&mut self, price: Decimal) {
        self.state.update_price(price);
    }
}

/// Combine two modifier actions, taking the more restrictive one.
fn combine_actions(a: ModifierAction, b: ModifierAction) -> ModifierAction {
    match (a, b) {
        (ModifierAction::Stop, _) | (_, ModifierAction::Stop) => ModifierAction::Stop,
        (ModifierAction::Pause, _) | (_, ModifierAction::Pause) => ModifierAction::Pause,
        _ => ModifierAction::Continue,
    }
}

#[async_trait]
impl<S: Strategy> Strategy for ComposedStrategy<S> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn risk_profile(&self) -> RiskProfile {
        self.inner.risk_profile()
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        self.state.state = StrategyState::Initializing;
        self.inner.initialize().await
    }

    async fn run(
        &mut self,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        self.state.state = StrategyState::Running;

        // Poll modifiers until we get Continue or Stop (or shutdown)
        loop {
            let action = self.run_before_tick();
            match action {
                ModifierAction::Stop => {
                    self.state.state = StrategyState::Stopped;
                    return Ok(());
                }
                ModifierAction::Pause => {
                    self.paused_by_modifier = true;
                    self.state.state = StrategyState::Paused;
                    // Check shutdown while paused
                    if *shutdown.borrow() {
                        self.state.state = StrategyState::Stopped;
                        return Ok(());
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    continue;
                }
                ModifierAction::Continue => {
                    self.paused_by_modifier = false;
                    break;
                }
            }
        }

        // Run the inner strategy only when not paused
        let result = self.inner.run(shutdown).await;

        // Check after_tick modifiers
        let _action = self.run_after_tick();

        result
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        self.state.state = StrategyState::Stopped;
        // Reset all modifiers
        for modifier in &mut self.modifiers {
            modifier.reset();
        }
        self.inner.teardown().await
    }

    fn current_state(&self) -> StrategyState {
        if self.paused_by_modifier {
            StrategyState::Paused
        } else {
            self.inner.current_state()
        }
    }
}

/// A modifier that stops the strategy when price drops below a trailing stop.
///
/// The trailing stop follows the high watermark price and triggers when
/// the price drops by the specified percentage from the peak.
#[derive(Debug)]
pub struct TrailingStopModifier {
    /// The trailing stop percentage (e.g., 5.0 means stop at 5% drawdown).
    stop_pct: Decimal,
    /// Whether the stop has been triggered.
    triggered: bool,
}

impl TrailingStopModifier {
    /// Create a new trailing stop modifier with the given stop percentage.
    ///
    /// # Arguments
    /// * `stop_pct` - The percentage drop from high watermark that triggers the stop.
    ///   For example, `5.0` means stop when price drops 5% from peak.
    pub fn new(stop_pct: Decimal) -> Self {
        Self {
            stop_pct,
            triggered: false,
        }
    }

    /// Check if the trailing stop has been triggered.
    pub fn is_triggered(&self) -> bool {
        self.triggered
    }
}

impl StrategyModifier for TrailingStopModifier {
    fn name(&self) -> &str {
        "trailing-stop"
    }

    fn before_tick(&mut self, state: &ModifierState) -> ModifierAction {
        if self.triggered {
            return ModifierAction::Stop;
        }

        let drawdown = state.price_drawdown_pct();
        if drawdown >= self.stop_pct {
            self.triggered = true;
            tracing::warn!(
                "Trailing stop triggered: drawdown {}% >= stop {}%",
                drawdown,
                self.stop_pct
            );
            ModifierAction::Stop
        } else {
            ModifierAction::Continue
        }
    }

    fn after_tick(&mut self, _state: &ModifierState) -> ModifierAction {
        if self.triggered {
            ModifierAction::Stop
        } else {
            ModifierAction::Continue
        }
    }

    fn reset(&mut self) {
        self.triggered = false;
    }
}

/// A modifier that pauses the strategy during specified hours.
///
/// Useful for avoiding low liquidity periods or scheduled maintenance windows.
#[derive(Debug)]
pub struct TimePauseModifier {
    /// Set of UTC hours (0-23) during which the strategy should pause.
    pause_hours: HashSet<u32>,
}

impl TimePauseModifier {
    /// Create a new time pause modifier with the given pause hours.
    ///
    /// # Arguments
    /// * `hours` - A list of UTC hours (0-23) during which to pause.
    ///   For example, `[0, 1, 2, 3]` pauses from midnight to 4 AM UTC.
    pub fn new(hours: Vec<u32>) -> Self {
        Self {
            pause_hours: hours.into_iter().filter(|&h| h < 24).collect(),
        }
    }

    /// Check if the given hour is a pause hour.
    pub fn is_pause_hour(&self, hour: u32) -> bool {
        self.pause_hours.contains(&hour)
    }

    /// Get the pause hours.
    pub fn pause_hours(&self) -> &HashSet<u32> {
        &self.pause_hours
    }
}

impl StrategyModifier for TimePauseModifier {
    fn name(&self) -> &str {
        "time-pause"
    }

    fn before_tick(&mut self, state: &ModifierState) -> ModifierAction {
        if self.pause_hours.contains(&state.current_hour_utc) {
            tracing::debug!(
                "Time pause active: hour {} is in pause set",
                state.current_hour_utc
            );
            ModifierAction::Pause
        } else {
            ModifierAction::Continue
        }
    }

    fn after_tick(&mut self, _state: &ModifierState) -> ModifierAction {
        ModifierAction::Continue
    }
}

/// A modifier that triggers LP rebalancing when certain conditions are met.
///
/// This modifier monitors price movement and portfolio state to determine
/// when LP positions should be rebalanced.
#[derive(Debug)]
pub struct AutoRebalanceModifier {
    /// Price deviation threshold (percentage) that triggers rebalance.
    price_deviation_pct: Decimal,
    /// Portfolio imbalance threshold (percentage) that triggers rebalance.
    portfolio_imbalance_pct: Decimal,
    /// Whether a rebalance has been signaled.
    rebalance_signaled: bool,
    /// The price at the last rebalance.
    last_rebalance_price: Option<Decimal>,
}

impl AutoRebalanceModifier {
    /// Create a new auto-rebalance modifier.
    ///
    /// # Arguments
    /// * `price_deviation_pct` - Trigger rebalance when price moves this percentage
    ///   from the last rebalance price.
    /// * `portfolio_imbalance_pct` - Trigger rebalance when portfolio imbalance
    ///   exceeds this percentage.
    pub fn new(price_deviation_pct: Decimal, portfolio_imbalance_pct: Decimal) -> Self {
        Self {
            price_deviation_pct,
            portfolio_imbalance_pct,
            rebalance_signaled: false,
            last_rebalance_price: None,
        }
    }

    /// Check if a rebalance has been signaled.
    pub fn is_rebalance_signaled(&self) -> bool {
        self.rebalance_signaled
    }

    /// Clear the rebalance signal (call after rebalancing is complete).
    pub fn clear_rebalance_signal(&mut self) {
        self.rebalance_signaled = false;
    }

    /// Update the last rebalance price (call after rebalancing is complete).
    pub fn set_last_rebalance_price(&mut self, price: Decimal) {
        self.last_rebalance_price = Some(price);
        self.rebalance_signaled = false;
    }

    /// Calculate price deviation from last rebalance as a percentage.
    fn calculate_price_deviation(&self, current_price: Decimal) -> Decimal {
        match self.last_rebalance_price {
            Some(last_price) if !last_price.is_zero() => {
                ((current_price - last_price).abs() / last_price) * Decimal::from(100)
            }
            _ => Decimal::ZERO,
        }
    }
}

impl StrategyModifier for AutoRebalanceModifier {
    fn name(&self) -> &str {
        "auto-rebalance"
    }

    fn before_tick(&mut self, state: &ModifierState) -> ModifierAction {
        // Check price deviation
        if let Some(price) = state.last_price {
            // Initialize last_rebalance_price if not set
            if self.last_rebalance_price.is_none() {
                self.last_rebalance_price = Some(price);
            }

            let deviation = self.calculate_price_deviation(price);
            if deviation >= self.price_deviation_pct {
                tracing::info!(
                    "Auto-rebalance triggered: price deviation {}% >= threshold {}%",
                    deviation,
                    self.price_deviation_pct
                );
                self.rebalance_signaled = true;
            }
        }

        // Check portfolio imbalance
        let portfolio_drawdown = state.portfolio.current_drawdown_pct;
        if portfolio_drawdown >= self.portfolio_imbalance_pct {
            tracing::info!(
                "Auto-rebalance triggered: portfolio imbalance {}% >= threshold {}%",
                portfolio_drawdown,
                self.portfolio_imbalance_pct
            );
            self.rebalance_signaled = true;
        }

        // This modifier doesn't pause or stop, just signals
        ModifierAction::Continue
    }

    fn after_tick(&mut self, _state: &ModifierState) -> ModifierAction {
        ModifierAction::Continue
    }

    fn reset(&mut self) {
        self.rebalance_signaled = false;
        self.last_rebalance_price = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_combine_actions() {
        assert_eq!(
            combine_actions(ModifierAction::Continue, ModifierAction::Continue),
            ModifierAction::Continue
        );
        assert_eq!(
            combine_actions(ModifierAction::Continue, ModifierAction::Pause),
            ModifierAction::Pause
        );
        assert_eq!(
            combine_actions(ModifierAction::Pause, ModifierAction::Continue),
            ModifierAction::Pause
        );
        assert_eq!(
            combine_actions(ModifierAction::Pause, ModifierAction::Stop),
            ModifierAction::Stop
        );
        assert_eq!(
            combine_actions(ModifierAction::Stop, ModifierAction::Continue),
            ModifierAction::Stop
        );
    }

    #[test]
    fn test_trailing_stop_modifier() {
        let mut modifier = TrailingStopModifier::new(dec!(5.0));
        let mut state = ModifierState::new();

        // Set initial price and high watermark
        state.update_price(dec!(100));
        assert_eq!(modifier.before_tick(&state), ModifierAction::Continue);
        assert!(!modifier.is_triggered());

        // Price drops 3% - should continue
        state.update_price(dec!(97));
        assert_eq!(modifier.before_tick(&state), ModifierAction::Continue);
        assert!(!modifier.is_triggered());

        // Price drops 5% - should stop
        state.update_price(dec!(95));
        assert_eq!(modifier.before_tick(&state), ModifierAction::Stop);
        assert!(modifier.is_triggered());

        // Reset should clear triggered state
        modifier.reset();
        assert!(!modifier.is_triggered());
    }

    #[test]
    fn test_time_pause_modifier() {
        let modifier = TimePauseModifier::new(vec![0, 1, 2, 3]);
        assert!(modifier.is_pause_hour(0));
        assert!(modifier.is_pause_hour(1));
        assert!(modifier.is_pause_hour(2));
        assert!(modifier.is_pause_hour(3));
        assert!(!modifier.is_pause_hour(4));
        assert!(!modifier.is_pause_hour(12));
    }

    #[test]
    fn test_time_pause_modifier_filters_invalid_hours() {
        let modifier = TimePauseModifier::new(vec![0, 24, 25, 100]);
        assert!(modifier.is_pause_hour(0));
        assert!(!modifier.is_pause_hour(24));
        assert_eq!(modifier.pause_hours().len(), 1);
    }

    #[test]
    fn test_auto_rebalance_modifier() {
        let mut modifier = AutoRebalanceModifier::new(dec!(10.0), dec!(20.0));
        let mut state = ModifierState::new();

        // Set initial price
        state.update_price(dec!(100));
        assert_eq!(modifier.before_tick(&state), ModifierAction::Continue);
        assert!(!modifier.is_rebalance_signaled());

        // Price moves 5% - should not trigger
        state.update_price(dec!(105));
        assert_eq!(modifier.before_tick(&state), ModifierAction::Continue);
        assert!(!modifier.is_rebalance_signaled());

        // Price moves 10% from last rebalance - should trigger
        state.update_price(dec!(110));
        assert_eq!(modifier.before_tick(&state), ModifierAction::Continue);
        assert!(modifier.is_rebalance_signaled());

        // Clear signal and update last rebalance price
        modifier.set_last_rebalance_price(dec!(110));
        assert!(!modifier.is_rebalance_signaled());
    }

    #[test]
    fn test_modifier_state_drawdown() {
        let mut state = ModifierState::new();

        // Set high watermark
        state.update_price(dec!(100));
        assert_eq!(state.high_watermark, dec!(100));
        assert_eq!(state.price_drawdown_pct(), dec!(0));

        // Price drops
        state.update_price(dec!(95));
        assert_eq!(state.high_watermark, dec!(100)); // Should stay at 100
        assert_eq!(state.price_drawdown_pct(), dec!(5));

        // Price recovers
        state.update_price(dec!(102));
        assert_eq!(state.high_watermark, dec!(102)); // New high
        assert_eq!(state.price_drawdown_pct(), dec!(0));
    }
}
