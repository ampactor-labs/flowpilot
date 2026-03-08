//! Bonding curve velocity tracker for pre-graduation entry detection.
//!
//! Tracks real-time trade volume on pump.fun bonding curves via PumpPortal
//! WebSocket `subscribeTokenTrade` events. Computes rolling velocity metrics
//! and emits entry signals when momentum exceeds thresholds.
//!
//! ## Flow
//!
//! 1. Receive `NewToken` events from `new_token_rx`
//! 2. Subscribe to `subscribeTokenTrade` for each new mint via the WS channel
//! 3. Accumulate trade data in rolling windows per token
//! 4. Compute velocity metrics: buy volume (5m), buy/sell ratio, unique buyers, acceleration
//! 5. When composite velocity exceeds threshold AND bonding progress is 15-50% (Moralis):
//!    emit `CurveEntrySignal` for the strategy to act on
//! 6. Acceleration override: if velocity doubles within 30s, enter regardless of bonding %

use std::collections::{HashMap, HashSet, VecDeque};

use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::config::EdgeConfig;
use crate::pumpfun_stream::{NewToken, TokenSubscription, TokenTrade};
use crate::safety::EdgeSafetyGate;

/// Entry signal emitted when a bonding curve token shows strong velocity.
#[derive(Debug, Clone)]
pub struct CurveEntrySignal {
    /// Token mint address.
    pub mint: String,
    /// Token symbol.
    pub symbol: String,
    /// Token name.
    pub name: String,
    /// Creator wallet address.
    pub creator: String,
    /// Rolling buy volume in SOL over the tracking window.
    pub buy_volume_sol: f64,
    /// Buy/sell volume ratio (>1.0 = net buying pressure).
    pub buy_sell_ratio: f64,
    /// Number of unique buyer wallets in the window.
    pub unique_buyers: u32,
    /// Velocity acceleration: current 1m buy rate / previous 1m buy rate.
    pub acceleration: f64,
    /// Bonding curve progress percentage (from Moralis).
    pub bonding_pct: f64,
    /// Unix timestamp of the signal.
    pub signal_at: i64,
}

/// Per-trade record stored in the rolling window.
struct TradeRecord {
    wallet: String,
    is_buy: bool,
    sol_amount: f64,
    timestamp: i64,
}

/// Tracking state for a single token on the bonding curve.
struct TrackedToken {
    symbol: String,
    name: String,
    creator: String,
    trades: VecDeque<TradeRecord>,
    /// Whether we've already emitted a signal for this token.
    signal_emitted: bool,
    /// When tracking started (for cleanup).
    started_at: i64,
    /// Last time we checked Moralis bonding status.
    last_bonding_check: i64,
    /// Cached bonding progress percentage.
    cached_bonding_pct: Option<f64>,
}

/// Bonding curve velocity tracker.
///
/// Spawned as a background task. Receives new token events, subscribes to their
/// trade feeds, computes velocity metrics, and emits entry signals.
pub struct BondingCurveTracker {
    config: EdgeConfig,
    safety: EdgeSafetyGate,
    /// Tracked tokens: mint -> state.
    tracked: HashMap<String, TrackedToken>,
    /// Channel to request token trade subscriptions from the WS loop.
    token_subscribe_tx: mpsc::Sender<TokenSubscription>,
    /// Incoming token trade events.
    token_trade_rx: mpsc::Receiver<TokenTrade>,
    /// Incoming new token creation events.
    new_token_rx: mpsc::Receiver<NewToken>,
    /// Output: entry signals for the strategy.
    signal_tx: mpsc::Sender<CurveEntrySignal>,
}

impl BondingCurveTracker {
    /// Create a new tracker. Returns the tracker and a receiver for entry signals.
    pub fn new(
        config: EdgeConfig,
        safety: EdgeSafetyGate,
        token_subscribe_tx: mpsc::Sender<TokenSubscription>,
        token_trade_rx: mpsc::Receiver<TokenTrade>,
        new_token_rx: mpsc::Receiver<NewToken>,
    ) -> (Self, mpsc::Receiver<CurveEntrySignal>) {
        let (signal_tx, signal_rx) = mpsc::channel(100);
        let tracker = Self {
            config,
            safety,
            tracked: HashMap::new(),
            token_subscribe_tx,
            token_trade_rx,
            new_token_rx,
            signal_tx,
        };
        (tracker, signal_rx)
    }

    /// Run the tracker loop. Call this from a spawned task.
    pub async fn run(mut self) {
        info!(
            max_tracked = self.config.curve_max_tracked_tokens,
            window_secs = self.config.curve_tracking_window_secs,
            min_velocity = self.config.curve_min_velocity_sol_5m,
            min_buyers = self.config.curve_min_unique_buyers,
            "bonding curve tracker started"
        );

        let mut cleanup_interval = tokio::time::interval(std::time::Duration::from_secs(30));

        loop {
            tokio::select! {
                // New token created -> start tracking
                token_opt = self.new_token_rx.recv() => {
                    match token_opt {
                        Some(token) => self.handle_new_token(token).await,
                        None => {
                            info!("new_token_rx closed, stopping curve tracker");
                            break;
                        }
                    }
                }

                // Trade event on a tracked token
                trade_opt = self.token_trade_rx.recv() => {
                    match trade_opt {
                        Some(trade) => self.handle_trade(trade).await,
                        None => {
                            info!("token_trade_rx closed, stopping curve tracker");
                            break;
                        }
                    }
                }

                // Periodic cleanup of stale tracked tokens
                _ = cleanup_interval.tick() => {
                    self.cleanup_stale().await;
                }
            }
        }
    }

    /// Start tracking a newly created token.
    async fn handle_new_token(&mut self, token: NewToken) {
        if self.tracked.contains_key(&token.mint) {
            return;
        }

        // Respect the max tracked tokens limit
        if self.tracked.len() >= self.config.curve_max_tracked_tokens {
            debug!(
                max = self.config.curve_max_tracked_tokens,
                "at max tracked tokens, skipping new token"
            );
            return;
        }

        let now = chrono::Utc::now().timestamp();
        self.tracked.insert(
            token.mint.clone(),
            TrackedToken {
                symbol: token.symbol.clone(),
                name: token.name.clone(),
                creator: token.creator.clone(),
                trades: VecDeque::new(),
                signal_emitted: false,
                started_at: now,
                last_bonding_check: 0,
                cached_bonding_pct: None,
            },
        );

        // Subscribe to trades on this mint
        if let Err(e) = self
            .token_subscribe_tx
            .send(TokenSubscription::Subscribe(vec![token.mint.clone()]))
            .await
        {
            warn!(mint = &token.mint[..8.min(token.mint.len())], error = %e, "subscribe channel closed, cannot track token trades");
        }

        info!(
            mint = &token.mint[..8.min(token.mint.len())],
            symbol = %token.symbol,
            tracked = self.tracked.len(),
            "tracking new bonding curve token"
        );
    }

    /// Process an incoming trade event for a tracked token.
    async fn handle_trade(&mut self, trade: TokenTrade) {
        let Some(state) = self.tracked.get_mut(&trade.mint) else {
            return;
        };

        if state.signal_emitted {
            return;
        }

        let now = trade.received_at;
        let window = self.config.curve_tracking_window_secs as i64;

        // Add trade to rolling window
        state.trades.push_back(TradeRecord {
            wallet: trade.wallet,
            is_buy: trade.action == "buy",
            sol_amount: trade.sol_amount,
            timestamp: now,
        });

        // Prune trades outside the window
        while state
            .trades
            .front()
            .is_some_and(|t| now - t.timestamp > window)
        {
            state.trades.pop_front();
        }

        // Compute velocity metrics inline (avoids borrow conflict with self)
        let metrics = compute_metrics_from_trades(&state.trades, now);

        debug!(
            mint = &trade.mint[..8.min(trade.mint.len())],
            buy_vol = format!("{:.3}", metrics.buy_volume_sol),
            buyers = metrics.unique_buyers,
            ratio = format!("{:.2}", metrics.buy_sell_ratio),
            accel = format!("{:.2}", metrics.acceleration),
            trades_in_window = state.trades.len(),
            "curve velocity check"
        );

        // Check thresholds — acceleration > 2.0 allows volume down to 60% of min
        let volume_ok = metrics.buy_volume_sol >= self.config.curve_min_velocity_sol_5m
            || (metrics.acceleration > 2.0
                && metrics.buy_volume_sol >= self.config.curve_min_velocity_sol_5m * 0.6);
        if !volume_ok {
            debug!(
                mint = &trade.mint[..8.min(trade.mint.len())],
                vol = format!("{:.3}", metrics.buy_volume_sol),
                min = self.config.curve_min_velocity_sol_5m,
                accel = format!("{:.2}", metrics.acceleration),
                "below volume threshold"
            );
            return;
        }
        if metrics.unique_buyers < self.config.curve_min_unique_buyers {
            debug!(
                mint = &trade.mint[..8.min(trade.mint.len())],
                buyers = metrics.unique_buyers,
                min = self.config.curve_min_unique_buyers,
                "below unique buyers threshold"
            );
            return;
        }
        if metrics.buy_sell_ratio < 1.3 {
            debug!(
                mint = &trade.mint[..8.min(trade.mint.len())],
                ratio = format!("{:.2}", metrics.buy_sell_ratio),
                "below buy/sell ratio threshold (1.3)"
            );
            return; // Need clear buying pressure
        }

        // Check bonding progress via Moralis (rate-limited: max once per 30s per token)
        let bonding_pct = if now - state.last_bonding_check > 30 {
            state.last_bonding_check = now;
            match self.safety.check_bonding_status(&trade.mint).await {
                Ok((is_active, pct)) => {
                    if !is_active {
                        debug!(
                            mint = &trade.mint[..8.min(trade.mint.len())],
                            "bonding curve not active, skipping"
                        );
                        return;
                    }
                    state.cached_bonding_pct = Some(pct);
                    pct
                }
                Err(e) => {
                    // Estimate from cumulative SOL buy volume (~85 SOL = graduation)
                    let total_buy_sol: f64 = state
                        .trades
                        .iter()
                        .filter(|t| t.is_buy)
                        .map(|t| t.sol_amount)
                        .sum();
                    let estimated_pct = (total_buy_sol / 85.0 * 100.0).min(99.0);
                    warn!(
                        mint = &trade.mint[..8.min(trade.mint.len())],
                        error = %e,
                        estimated_pct = format!("{:.1}", estimated_pct),
                        "moralis failed, estimating bonding progress from buy volume"
                    );
                    state.cached_bonding_pct = Some(estimated_pct);
                    estimated_pct
                }
            }
        } else {
            match state.cached_bonding_pct {
                Some(pct) => pct,
                None => return, // No cached data yet, wait for next check
            }
        };

        // Bonding progress must be in the configured window,
        // UNLESS velocity doubled within 30s (acceleration >= 2.0)
        let acceleration_override = metrics.acceleration >= 2.0;
        if !acceleration_override
            && (bonding_pct < self.config.curve_min_bonding_pct
                || bonding_pct > self.config.curve_max_bonding_pct)
        {
            debug!(
                mint = &trade.mint[..8.min(trade.mint.len())],
                bonding_pct,
                min = self.config.curve_min_bonding_pct,
                max = self.config.curve_max_bonding_pct,
                "bonding progress outside configured window"
            );
            return;
        }

        // Emit signal
        state.signal_emitted = true;
        let symbol = state.symbol.clone();
        let name = state.name.clone();
        let creator = state.creator.clone();

        let signal = CurveEntrySignal {
            mint: trade.mint.clone(),
            symbol: symbol.clone(),
            name,
            creator,
            buy_volume_sol: metrics.buy_volume_sol,
            buy_sell_ratio: metrics.buy_sell_ratio,
            unique_buyers: metrics.unique_buyers,
            acceleration: metrics.acceleration,
            bonding_pct,
            signal_at: now,
        };

        info!(
            mint = &trade.mint[..8.min(trade.mint.len())],
            symbol = %symbol,
            buy_vol = format!("{:.3}", metrics.buy_volume_sol),
            ratio = format!("{:.2}", metrics.buy_sell_ratio),
            buyers = metrics.unique_buyers,
            accel = format!("{:.2}", metrics.acceleration),
            bonding = format!("{:.1}%", bonding_pct),
            "CURVE ENTRY SIGNAL"
        );

        if let Err(e) = self.signal_tx.send(signal).await {
            warn!(mint = &trade.mint[..8.min(trade.mint.len())], error = %e, "curve signal channel full/closed, DROPPING signal");
        }
    }

    /// Remove tokens that have been tracked too long or already signaled.
    async fn cleanup_stale(&mut self) {
        let now = chrono::Utc::now().timestamp();
        let window = self.config.curve_tracking_window_secs as i64;
        // Track tokens for 2x the window before giving up
        let max_tracking_time = window * 2;

        let stale_mints: Vec<String> = self
            .tracked
            .iter()
            .filter(|(_, state)| {
                state.signal_emitted || (now - state.started_at > max_tracking_time)
            })
            .map(|(mint, _)| mint.clone())
            .collect();

        if stale_mints.is_empty() {
            return;
        }

        // Unsubscribe from stale tokens
        if let Err(e) = self
            .token_subscribe_tx
            .send(TokenSubscription::Unsubscribe(stale_mints.clone()))
            .await
        {
            warn!(error = %e, "unsubscribe channel closed during cleanup");
        }

        for mint in &stale_mints {
            self.tracked.remove(mint);
        }

        debug!(
            removed = stale_mints.len(),
            remaining = self.tracked.len(),
            "cleaned up stale curve-tracked tokens"
        );
    }
}

/// Compute velocity metrics from a trade history. Free function to avoid borrow conflicts.
fn compute_metrics_from_trades(trades: &VecDeque<TradeRecord>, now: i64) -> VelocityMetrics {
    let mut buy_volume = 0.0;
    let mut sell_volume = 0.0;
    let mut unique_buyers = HashSet::new();

    // Buy volume in recent 30s and previous 30s (for acceleration detection)
    let mut recent_buy_vol = 0.0;
    let mut prev_buy_vol = 0.0;

    for trade in trades {
        if trade.is_buy {
            buy_volume += trade.sol_amount;
            unique_buyers.insert(&trade.wallet);

            if now - trade.timestamp <= 30 {
                recent_buy_vol += trade.sol_amount;
            } else if now - trade.timestamp <= 60 {
                prev_buy_vol += trade.sol_amount;
            }
        } else {
            sell_volume += trade.sol_amount;
        }
    }

    let buy_sell_ratio = if sell_volume > 0.001 {
        buy_volume / sell_volume
    } else if buy_volume > 0.0 {
        10.0 // Cap at 10x if no sells
    } else {
        0.0
    };

    // Acceleration requires meaningful prior data — without a baseline in the 30-60s
    // window, we can't know if velocity is increasing. Defaulting to 5.0 would trigger
    // the acceleration override for any token with buys in its first 30s of tracking.
    let acceleration = if prev_buy_vol > 0.001 {
        (recent_buy_vol / prev_buy_vol).min(10.0)
    } else {
        0.0
    };

    VelocityMetrics {
        buy_volume_sol: buy_volume,
        buy_sell_ratio,
        unique_buyers: unique_buyers.len() as u32,
        acceleration,
    }
}

/// Intermediate velocity metrics for threshold checking.
#[derive(Default)]
struct VelocityMetrics {
    buy_volume_sol: f64,
    buy_sell_ratio: f64,
    unique_buyers: u32,
    acceleration: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn velocity_metrics_default_is_zero() {
        let m = VelocityMetrics::default();
        assert_eq!(m.buy_volume_sol, 0.0);
        assert_eq!(m.buy_sell_ratio, 0.0);
        assert_eq!(m.unique_buyers, 0);
        assert_eq!(m.acceleration, 0.0);
    }

    #[test]
    fn curve_entry_signal_debug() {
        let signal = CurveEntrySignal {
            mint: "TestMint123456".to_string(),
            symbol: "TEST".to_string(),
            name: "Test Token".to_string(),
            creator: "Creator123456".to_string(),
            buy_volume_sol: 2.5,
            buy_sell_ratio: 3.0,
            unique_buyers: 5,
            acceleration: 1.8,
            bonding_pct: 45.0,
            signal_at: 1_700_000_000,
        };
        // Verify Debug is derived correctly
        let debug_str = format!("{:?}", signal);
        assert!(debug_str.contains("TEST"));
        assert!(debug_str.contains("45.0"));
    }
}
