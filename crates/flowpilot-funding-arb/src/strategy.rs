//! Funding-rate arbitrage strategy implementation.
//!
//! The strategy maintains a delta-neutral pair of legs: long spot / short
//! perp (or the inverse if funding is negative, though the entry gate
//! currently only fires on positive annualised funding — the profitable
//! side for a retail account because the short is paid on most venues).
//!
//! It is venue-agnostic: a [`crate::FundingRateSource`] is injected for
//! funding-rate data, and the spot leg uses the standard
//! [`flowpilot_core::traits::Exchange`]. The perp leg is modelled purely in
//! state for now — the binary wires a paper / mock perp adapter until a real
//! one exists. The separation means strategy logic can be validated on a
//! mocked source before any real perp code is written.

use async_trait::async_trait;
use chrono::{Duration as ChronoDuration, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{Duration, sleep};
use tracing::{debug, error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::{Exchange, RiskGate, Strategy};
use flowpilot_core::types::*;

use crate::config::FundingArbConfig;
use crate::source::{FundingRateSnapshot, FundingRateSource};
use crate::state::{FundingArbState, FundingPayment, LegSnapshot};

/// Maximum number of funding payments retained in in-memory history.
const MAX_PAYMENT_HISTORY: usize = 256;

/// Minimum number of funding intervals of projected income required to
/// cover 2× round-trip cost before the strategy opens a position. This is
/// the cost-aware entry gate.
const ENTRY_LOOKAHEAD_INTERVALS: u32 = 30;

/// Funding-rate arbitrage strategy.
pub struct FundingArbStrategy {
    config: FundingArbConfig,
    pair: TradePair,
    #[allow(dead_code)]
    exchange: Arc<dyn Exchange>,
    #[allow(dead_code)]
    risk_gate: Arc<RwLock<dyn RiskGate>>,
    funding_source: Arc<dyn FundingRateSource>,
    state: FundingArbState,
    strategy_state: StrategyState,
}

impl FundingArbStrategy {
    /// Construct a new strategy instance.
    pub fn new(
        config: FundingArbConfig,
        exchange: Arc<dyn Exchange>,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
        funding_source: Arc<dyn FundingRateSource>,
    ) -> Self {
        let pair = parse_pair(&config.pair);
        Self {
            config,
            pair,
            exchange,
            risk_gate,
            funding_source,
            state: FundingArbState::new(),
            strategy_state: StrategyState::Initializing,
        }
    }

    /// Construct with a pre-existing state (for resuming after restart).
    pub fn with_state(
        config: FundingArbConfig,
        exchange: Arc<dyn Exchange>,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
        funding_source: Arc<dyn FundingRateSource>,
        state: FundingArbState,
    ) -> Self {
        let pair = parse_pair(&config.pair);
        Self {
            config,
            pair,
            exchange,
            risk_gate,
            funding_source,
            state,
            strategy_state: StrategyState::Initializing,
        }
    }

    /// Read-only view of persistent state (for external persistence).
    pub fn state(&self) -> &FundingArbState {
        &self.state
    }

    /// Decide what to do this tick given the latest funding snapshot.
    ///
    /// This is the pure decision kernel of the strategy and is the main
    /// target of unit tests — it has no side effects and no I/O.
    pub fn decide(&self, snapshot: &FundingRateSnapshot) -> Decision {
        // Circuit breaker: if we bled too much funding in the last 24h, bail out.
        let bleed_24h = self.state.funding_in_window(ChronoDuration::hours(24));
        if bleed_24h < -self.config.max_daily_funding_paid_usd && self.state.is_in_position() {
            return Decision::Close("24h funding bleed exceeded circuit breaker");
        }

        if self.state.is_in_position() {
            // Close if funding decays below exit threshold or flips sign.
            if snapshot.annualised_bps < self.config.exit_annualised_funding_bps {
                return Decision::Close("funding rate decayed below exit threshold");
            }
            // Rebalance if skew exceeds tolerance.
            if self.state.hedge_skew_pct() > self.config.hedge_skew_tolerance_pct {
                return Decision::Rebalance;
            }
            Decision::Hold
        } else {
            // Flat: only open if cost-aware economic check passes.
            if !self.config.is_entry_economically_viable(
                snapshot.annualised_bps,
                ENTRY_LOOKAHEAD_INTERVALS,
                dec!(2),
            ) {
                return Decision::Wait;
            }
            // Refuse if a single pair of legs would exceed the leverage cap.
            let gross = self.config.position_notional_usd * dec!(2);
            if gross > self.config.seed_budget_usd * self.config.max_gross_leverage {
                return Decision::Wait;
            }
            Decision::Open
        }
    }

    /// Paper-mode leg open: records both legs in state at the snapshot price
    /// and charges configured fees + slippage to the state counters. Replace
    /// with real exchange calls when a perp adapter lands.
    async fn open_position(&mut self, snapshot: &FundingRateSnapshot) -> Result<(), FlowpilotError> {
        let notional = self.config.position_notional_usd;
        let now = Utc::now();

        // Spot leg: long at ask (mark_price + slippage)
        let fill_px = snapshot.mark_price
            * (Decimal::ONE + self.config.slippage_bps / dec!(10_000));
        self.state.upsert_leg(
            true,
            LegSnapshot {
                venue_symbol: self.config.pair.clone(),
                signed_notional_usd: notional,
                avg_price: fill_px,
                updated_at: now,
            },
        );

        // Perp leg: short at bid (mark_price - slippage)
        let perp_fill_px = snapshot.mark_price
            * (Decimal::ONE - self.config.slippage_bps / dec!(10_000));
        self.state.upsert_leg(
            false,
            LegSnapshot {
                venue_symbol: self.config.perp_symbol.clone(),
                signed_notional_usd: -notional,
                avg_price: perp_fill_px,
                updated_at: now,
            },
        );

        // Opening fee: 2 legs × taker fee on full notional.
        let open_fee = notional * self.config.taker_fee_bps / dec!(10_000) * dec!(2);
        self.state.record_fees(open_fee);

        info!(
            pair = %self.pair,
            notional = %notional,
            annualised_bps = snapshot.annualised_bps,
            open_fee = %open_fee,
            "funding-arb opened delta-neutral position (paper)"
        );
        Ok(())
    }

    async fn close_position(&mut self, snapshot: &FundingRateSnapshot, reason: &str) {
        let notional = self.config.position_notional_usd;
        let close_fee = notional * self.config.taker_fee_bps / dec!(10_000) * dec!(2);
        self.state.record_fees(close_fee);
        info!(
            pair = %self.pair,
            reason,
            annualised_bps = snapshot.annualised_bps,
            close_fee = %close_fee,
            cumulative_funding = %self.state.cumulative_funding_usd,
            cumulative_fees = %self.state.cumulative_fees_usd,
            net_pnl = %self.state.net_pnl_usd(),
            "funding-arb closing position"
        );
        self.state.close_both_legs();
    }

    /// Accrue the funding payment that would have occurred on a just-elapsed
    /// funding interval, based on the current annualised rate. Used in both
    /// live and paper modes: in live mode the perp adapter will report the
    /// actual fill, and this helper can be swapped out for that feed.
    fn accrue_funding(&mut self, snapshot: &FundingRateSnapshot) {
        if !self.state.is_in_position() {
            return;
        }
        let amount = self
            .config
            .funding_income_per_interval(snapshot.annualised_bps);
        self.state.record_payment(
            FundingPayment {
                at: Utc::now(),
                amount_usd: amount,
                annualised_bps: snapshot.annualised_bps,
            },
            MAX_PAYMENT_HISTORY,
        );
        debug!(
            amount = %amount,
            annualised_bps = snapshot.annualised_bps,
            "funding payment accrued"
        );
    }
}

/// Decision kernel output. See [`FundingArbStrategy::decide`].
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// Hold the current position, no action.
    Hold,
    /// Open a new delta-neutral position.
    Open,
    /// Close the current position. Static reason string for logs.
    Close(&'static str),
    /// Rebalance legs back within skew tolerance.
    Rebalance,
    /// Stay flat, conditions not met.
    Wait,
}

fn parse_pair(s: &str) -> TradePair {
    let parts: Vec<&str> = s.split('/').collect();
    if parts.len() == 2 {
        TradePair::new(parts[0], parts[1])
    } else {
        TradePair::new(s, "USDC")
    }
}

#[async_trait]
impl Strategy for FundingArbStrategy {
    fn name(&self) -> &str {
        "funding-arb"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::Low
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        info!(
            pair = %self.pair,
            perp_symbol = %self.config.perp_symbol,
            budget = %self.config.seed_budget_usd,
            position = %self.config.position_notional_usd,
            entry_bps = self.config.min_annualised_funding_bps,
            exit_bps = self.config.exit_annualised_funding_bps,
            "initializing funding-arb strategy"
        );
        if let Some(err) = self.config.validate() {
            return Err(FlowpilotError::Config(err.to_string()));
        }
        self.strategy_state = StrategyState::Running;
        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        info!("funding-arb strategy started");
        let poll = Duration::from_secs(self.config.poll_interval_secs);
        let funding_interval_secs = self.config.funding_interval_secs;
        let mut last_accrual = Utc::now();

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("funding-arb received shutdown signal");
                        self.strategy_state = StrategyState::Stopped;
                        break;
                    }
                }
                _ = sleep(poll) => {
                    let snapshot = match self
                        .funding_source
                        .fetch(&self.config.perp_symbol)
                        .await
                    {
                        Ok(s) => s,
                        Err(e) => {
                            warn!(error = %e, "funding source fetch failed");
                            continue;
                        }
                    };

                    // Accrue funding if a full interval has elapsed since last accrual.
                    let elapsed = (Utc::now() - last_accrual).num_seconds() as u64;
                    if elapsed >= funding_interval_secs {
                        self.accrue_funding(&snapshot);
                        last_accrual = Utc::now();
                    }

                    match self.decide(&snapshot) {
                        Decision::Open => {
                            if let Err(e) = self.open_position(&snapshot).await {
                                error!(error = %e, "failed to open funding-arb position");
                            }
                        }
                        Decision::Close(reason) => {
                            self.close_position(&snapshot, reason).await;
                        }
                        Decision::Rebalance => {
                            warn!(
                                skew_pct = %self.state.hedge_skew_pct(),
                                "hedge skew beyond tolerance; rebalance not yet implemented"
                            );
                        }
                        Decision::Hold | Decision::Wait => {}
                    }
                }
            }
        }
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        if self.state.is_in_position() {
            // Best-effort flat on shutdown using last observed price.
            if let Ok(snap) = self
                .funding_source
                .fetch(&self.config.perp_symbol)
                .await
            {
                self.close_position(&snap, "shutdown").await;
            }
        }
        info!(
            completed_cycles = self.state.completed_cycles,
            cumulative_funding = %self.state.cumulative_funding_usd,
            cumulative_fees = %self.state.cumulative_fees_usd,
            net_pnl = %self.state.net_pnl_usd(),
            "funding-arb teardown complete"
        );
        self.strategy_state = StrategyState::Stopped;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.strategy_state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::StaticFundingRateSource;
    use async_trait::async_trait;
    use chrono::Utc;

    fn cfg() -> FundingArbConfig {
        FundingArbConfig {
            enabled: true,
            pair: "SOL/USDC".into(),
            perp_symbol: "SOL-PERP".into(),
            seed_budget_usd: dec!(100),
            position_notional_usd: dec!(75),
            max_position_notional_usd: dec!(150),
            max_gross_leverage: dec!(2.0),
            min_annualised_funding_bps: 1500,
            exit_annualised_funding_bps: 500,
            funding_interval_secs: 28_800,
            poll_interval_secs: 300,
            hedge_skew_tolerance_pct: dec!(2),
            max_daily_funding_paid_usd: dec!(5),
            taker_fee_bps: dec!(7),
            slippage_bps: dec!(3),
        }
    }

    fn snap(bps: i32) -> FundingRateSnapshot {
        FundingRateSnapshot {
            symbol: "SOL-PERP".into(),
            mark_price: dec!(150),
            annualised_bps: bps,
            next_funding_at: None,
            observed_at: Utc::now(),
        }
    }

    fn make_strategy(config: FundingArbConfig) -> FundingArbStrategy {
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let src: Arc<dyn FundingRateSource> = Arc::new(StaticFundingRateSource::new(snap(1500)));
        FundingArbStrategy::new(config, exchange, risk, src)
    }

    #[test]
    fn decide_waits_when_flat_and_funding_below_entry() {
        let s = make_strategy(cfg());
        assert_eq!(s.decide(&snap(1000)), Decision::Wait);
    }

    #[test]
    fn decide_opens_when_flat_and_funding_above_entry() {
        let s = make_strategy(cfg());
        assert_eq!(s.decide(&snap(2500)), Decision::Open);
    }

    #[test]
    fn decide_holds_while_in_position_and_funding_healthy() {
        let mut s = make_strategy(cfg());
        s.state.upsert_leg(
            true,
            LegSnapshot {
                venue_symbol: "SOL/USDC".into(),
                signed_notional_usd: dec!(75),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        s.state.upsert_leg(
            false,
            LegSnapshot {
                venue_symbol: "SOL-PERP".into(),
                signed_notional_usd: dec!(-75),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        assert_eq!(s.decide(&snap(1200)), Decision::Hold);
    }

    #[test]
    fn decide_closes_when_funding_decays_below_exit() {
        let mut s = make_strategy(cfg());
        s.state.upsert_leg(
            true,
            LegSnapshot {
                venue_symbol: "SOL/USDC".into(),
                signed_notional_usd: dec!(75),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        s.state.upsert_leg(
            false,
            LegSnapshot {
                venue_symbol: "SOL-PERP".into(),
                signed_notional_usd: dec!(-75),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        match s.decide(&snap(300)) {
            Decision::Close(_) => {}
            other => panic!("expected Close, got {other:?}"),
        }
    }

    #[test]
    fn decide_rebalances_on_skew() {
        let mut s = make_strategy(cfg());
        s.state.upsert_leg(
            true,
            LegSnapshot {
                venue_symbol: "SOL/USDC".into(),
                signed_notional_usd: dec!(80),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        s.state.upsert_leg(
            false,
            LegSnapshot {
                venue_symbol: "SOL-PERP".into(),
                signed_notional_usd: dec!(-70),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        // skew ≈ 13.3% > 2% tolerance
        assert_eq!(s.decide(&snap(1500)), Decision::Rebalance);
    }

    #[test]
    fn decide_closes_on_daily_bleed_circuit_breaker() {
        let mut s = make_strategy(cfg());
        s.state.upsert_leg(
            true,
            LegSnapshot {
                venue_symbol: "SOL/USDC".into(),
                signed_notional_usd: dec!(75),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        s.state.upsert_leg(
            false,
            LegSnapshot {
                venue_symbol: "SOL-PERP".into(),
                signed_notional_usd: dec!(-75),
                avg_price: dec!(150),
                updated_at: Utc::now(),
            },
        );
        s.state.record_payment(
            FundingPayment {
                at: Utc::now(),
                amount_usd: dec!(-10),
                annualised_bps: -500,
            },
            MAX_PAYMENT_HISTORY,
        );
        match s.decide(&snap(1500)) {
            Decision::Close(r) => assert!(r.contains("circuit")),
            other => panic!("expected Close, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn open_position_records_both_legs_and_fees() {
        let mut s = make_strategy(cfg());
        s.open_position(&snap(2000)).await.unwrap();
        assert!(s.state.is_in_position());
        assert!(s.state.cumulative_fees_usd > Decimal::ZERO);
        // 75 × 7bps × 2 legs = 0.105
        assert_eq!(s.state.cumulative_fees_usd, dec!(0.105));
    }

    #[test]
    fn parse_pair_handles_slash_and_fallback() {
        let p1 = parse_pair("SOL/USDC");
        assert_eq!(p1.base, "SOL");
        assert_eq!(p1.quote, "USDC");
        let p2 = parse_pair("SOL");
        assert_eq!(p2.base, "SOL");
        assert_eq!(p2.quote, "USDC");
    }

    // Minimal mocks so the constructor can be exercised in unit tests.
    struct MockExchange;
    #[async_trait]
    impl Exchange for MockExchange {
        async fn balance(&self, _asset: &str) -> Result<Decimal, FlowpilotError> {
            Ok(dec!(10000))
        }
        async fn ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError> {
            Ok(TickerPrice {
                pair: pair.clone(),
                bid: dec!(150),
                ask: dec!(150.1),
                last: dec!(150),
                timestamp: Utc::now(),
            })
        }
        async fn place_order(&self, order: &NewOrder) -> Result<OrderResult, FlowpilotError> {
            Ok(OrderResult {
                order_id: "mock".into(),
                client_order_id: order.client_order_id.clone(),
                status: OrderStatus::Filled,
                filled_quantity: order.quantity,
                filled_price: Some(dec!(150)),
            })
        }
        async fn cancel_order(&self, _pair: &TradePair, _id: &str) -> Result<(), FlowpilotError> {
            Ok(())
        }
        async fn open_orders(&self, _pair: &TradePair) -> Result<Vec<Order>, FlowpilotError> {
            Ok(vec![])
        }
        async fn subscribe_price(&self, _pair: &TradePair) -> Result<PriceStream, FlowpilotError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
        async fn subscribe_user_data(&self) -> Result<UserDataStream, FlowpilotError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    struct MockRisk;
    #[async_trait]
    impl RiskGate for MockRisk {
        async fn check_order(&self, _o: &NewOrder, _p: &Portfolio) -> RiskDecision {
            RiskDecision::Approved
        }
        async fn check_drawdown(&self, _p: &Portfolio) -> RiskDecision {
            RiskDecision::Approved
        }
        fn record_trade(&mut self, _t: &Trade) {}
        fn is_circuit_breaker_active(&self) -> bool {
            false
        }
        fn reset_daily(&mut self) {}
    }
}
