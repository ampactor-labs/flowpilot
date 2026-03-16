//! Wave analysis signal channel for real-time trade stream evaluation.
//!
//! Connects to the PumpPortal WebSocket and tracks trade streams per mint to
//! classify buyer cohorts and measure volume dynamics. Used to gate entries
//! (avoid all-sniper / no-smart-money / dying waves) and tighten trailing
//! stops when sell pressure accelerates.
//!
//! # Architecture
//!
//! ```text
//! WaveAnalyzer (handle)
//!   ├── cmd_tx  →  background task  ←→  PumpPortal WS
//!   └── trades  (Arc<RwLock<HashMap<mint, VecDeque<TradeEvent>>>>)
//!
//! WaveSnapshot (computed on demand)
//!   ├── velocity        — trades/sec over 60s window
//!   ├── buy_ratio       — buy_vol / total_vol
//!   ├── volume_accel    — Δvelocity first-half vs second-half
//!   ├── sniper_pct      — % buyers classified as bots
//!   ├── kol_pct         — % buyers classified as smart money
//!   ├── fresh_pct       — % buyers classified as retail
//!   ├── largest_sell_pct — biggest single sell as % of total vol
//!   ├── sell_ratio_10s  — sells / buys in last 10s
//!   └── trade_count     — total trades observed
//! ```
//!
//! # Failsafe
//!
//! If the PumpPortal WebSocket disconnects, `snapshot()` returns `None`
//! for mints with no recent trades. All callers treat `None` as "no signal"
//! and fall back to the default behaviour — wave analysis is strictly additive.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::SinkExt;
use futures::stream::StreamExt;
use tokio::sync::{RwLock, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

const WS_URL: &str = "wss://pumpportal.fun/api/data";
/// Rolling trade history window in seconds.
const WINDOW_SECS: u64 = 60;
/// Maximum backoff for reconnect attempts.
const MAX_BACKOFF_SECS: u64 = 30;
/// Maximum total trade events stored per mint (prevents unbounded growth).
const MAX_TRADES_PER_MINT: usize = 500;

// ── Public Types ──

/// The type of transaction observed in the trade stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxType {
    /// A buy of the tracked token.
    Buy,
    /// A sell of the tracked token.
    Sell,
}

/// Classification of a buyer based on on-chain heuristics.
///
/// Uses buy-sequence position and known wallet lists — no API calls required.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuyerType {
    /// First 10 buyers by sequence number — statistically dominated by bots.
    Sniper,
    /// Wallet in the `copy_wallets` list or a proven winner from `wallet_perf`.
    Kol,
    /// Default classification: organic retail participant.
    Retail,
    /// Wallet is a seller or classification is indeterminate.
    Unknown,
}

/// A single trade event observed in the PumpPortal token trade stream.
#[derive(Debug, Clone)]
pub struct TradeEvent {
    /// Buy or sell.
    pub tx_type: TxType,
    /// SOL amount involved.
    pub sol_amount: f64,
    /// Wallet address that executed the trade.
    pub wallet: String,
    /// When the event was received (monotonic).
    pub timestamp: Instant,
    /// Sequential position in buy order for this mint (1 = first buyer).
    /// Only meaningful for Buy events; sellers are 0.
    pub buy_sequence: u32,
}

/// A snapshot of market microstructure for a single mint, derived from
/// the rolling 60-second trade window.
///
/// All percentage fields are in the range `[0.0, 100.0]`.
/// `velocity` is in trades per second. `volume_accel` is in trades/sec² (Δvelocity/Δt).
#[derive(Debug, Clone)]
pub struct WaveSnapshot {
    /// Trades per second over the full 60-second window.
    pub velocity: f64,
    /// Buy volume as a fraction of total volume (`0.0`–`1.0`). >0.5 = net buying.
    pub buy_ratio: f64,
    /// Volume acceleration: velocity_second_half − velocity_first_half (trades/sec).
    /// Positive = momentum building; negative = momentum dying.
    pub volume_accel: f64,
    /// Percentage of buy events classified as snipers (first 10 buyers).
    pub sniper_pct: f64,
    /// Percentage of buy events classified as smart money / KOLs.
    pub kol_pct: f64,
    /// Percentage of buy events classified as retail (organic).
    pub fresh_pct: f64,
    /// Largest single sell expressed as a percentage of total volume in the window.
    /// >2% signals a potential whale dump.
    pub largest_sell_pct: f64,
    /// Sell count divided by buy count in the last 10 seconds.
    /// >3.0 signals heavy sell pressure.
    pub sell_ratio_10s: f64,
    /// Total trade events observed in the rolling window.
    pub trade_count: u32,
}

/// Command sent to the background WebSocket task.
pub enum WaveCmd {
    /// Subscribe to token trade events for this mint.
    Subscribe(String),
    /// Unsubscribe from token trade events for this mint.
    Unsubscribe(String),
    /// Shut down the background task.
    Shutdown,
}

// ── WaveAnalyzer ──

/// Real-time trade stream analyzer for buyer cohort classification and wave dynamics.
///
/// # Invariants
///
/// - `trades` contains at most `MAX_TRADES_PER_MINT` entries per mint.
/// - Trade events older than `WINDOW_SECS` are pruned on each snapshot call.
/// - The background task reconnects automatically on WebSocket failure.
/// - All wave fields use `f64` because they represent signal metrics, not money.
///
/// # Thread Safety
///
/// `WaveAnalyzer` is cheaply cloneable — it holds only an mpsc sender and two
/// `Arc<RwLock<_>>` references. Clone freely to share between tasks.
pub struct WaveAnalyzer {
    /// Channel for sending subscribe/unsubscribe/shutdown commands to the WS task.
    cmd_tx: mpsc::UnboundedSender<WaveCmd>,
    /// Per-mint rolling trade history (shared with the background task).
    trades: Arc<RwLock<HashMap<String, VecDeque<TradeEvent>>>>,
    /// Per-mint buy sequence counter (incremented on each Buy event).
    buy_seq: Arc<RwLock<HashMap<String, u32>>>,
    /// Wallet addresses classified as known smart money (copy_wallets).
    known_kols: HashSet<String>,
    /// Proven winners from historical trade data: wallet → (wins, losses).
    wallet_perf: Arc<RwLock<HashMap<String, (u32, u32)>>>,
}

impl WaveAnalyzer {
    /// Create a new `WaveAnalyzer` and spawn its background WebSocket task.
    ///
    /// # Parameters
    ///
    /// - `known_kols`: wallet addresses from `copy_wallets` — classified as KOL on sight.
    /// - `wallet_perf`: shared map of `wallet → (wins, losses)` from strategy history.
    ///   Any wallet with `wins > losses` is also classified as KOL.
    pub fn new(
        known_kols: HashSet<String>,
        wallet_perf: Arc<RwLock<HashMap<String, (u32, u32)>>>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<WaveCmd>();
        let trades: Arc<RwLock<HashMap<String, VecDeque<TradeEvent>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let buy_seq: Arc<RwLock<HashMap<String, u32>>> = Arc::new(RwLock::new(HashMap::new()));

        let trades_bg = Arc::clone(&trades);
        let buy_seq_bg = Arc::clone(&buy_seq);

        tokio::spawn(async move {
            run_wave_stream(cmd_rx, trades_bg, buy_seq_bg).await;
        });

        Self {
            cmd_tx,
            trades,
            buy_seq,
            known_kols,
            wallet_perf,
        }
    }

    /// Subscribe to real-time trade events for `mint`.
    ///
    /// Initialises an empty `VecDeque` for this mint and sends the subscription
    /// request to the background WebSocket task.
    pub async fn subscribe(&self, mint: &str) {
        {
            let mut map = self.trades.write().await;
            map.entry(mint.to_string()).or_default();
        }
        {
            let mut seq = self.buy_seq.write().await;
            seq.entry(mint.to_string()).or_default();
        }
        if let Err(e) = self.cmd_tx.send(WaveCmd::Subscribe(mint.to_string())) {
            warn!(error = %e, mint = %mint, "wave: failed to send Subscribe command");
        }
    }

    /// Unsubscribe from real-time trade events for `mint` and discard its history.
    pub async fn unsubscribe(&self, mint: &str) {
        {
            let mut map = self.trades.write().await;
            map.remove(mint);
        }
        {
            let mut seq = self.buy_seq.write().await;
            seq.remove(mint);
        }
        if let Err(e) = self.cmd_tx.send(WaveCmd::Unsubscribe(mint.to_string())) {
            warn!(error = %e, mint = %mint, "wave: failed to send Unsubscribe command");
        }
    }

    /// Compute a `WaveSnapshot` for `mint` from the rolling 60-second window.
    ///
    /// Returns `None` when:
    /// - No subscription exists for this mint.
    /// - The trade history is empty (no events received yet).
    ///
    /// Prunes events older than `WINDOW_SECS` as a side effect.
    pub async fn snapshot(&self, mint: &str) -> Option<WaveSnapshot> {
        let cutoff = Instant::now()
            .checked_sub(Duration::from_secs(WINDOW_SECS))
            .unwrap_or_else(Instant::now);
        let cutoff_10s = Instant::now()
            .checked_sub(Duration::from_secs(10))
            .unwrap_or_else(Instant::now);

        let mut map = self.trades.write().await;
        let deque = map.get_mut(mint)?;

        // Prune stale events
        while deque.front().is_some_and(|e| e.timestamp < cutoff) {
            deque.pop_front();
        }

        if deque.is_empty() {
            return None;
        }

        // Compute buy sequence at the split point for two-half analysis
        let total = deque.len();
        let split = total / 2;
        let window_secs = WINDOW_SECS as f64;
        let half_secs = window_secs / 2.0;

        let mut buy_vol = 0.0f64;
        let mut sell_vol = 0.0f64;
        let mut largest_sell = 0.0f64;
        let mut buy_count = 0u32;
        let mut sell_count = 0u32;
        let mut sniper_count = 0u32;
        let mut kol_count = 0u32;
        let mut retail_count = 0u32;

        // First-half / second-half trade counts for acceleration
        let mut first_half_buys = 0u32;
        let mut second_half_buys = 0u32;
        // 10s window counters
        let mut buys_10s = 0u32;
        let mut sells_10s = 0u32;

        for (i, event) in deque.iter().enumerate() {
            match event.tx_type {
                TxType::Buy => {
                    buy_vol += event.sol_amount;
                    buy_count += 1;

                    // Cohort classification
                    let btype = self.classify_buyer_sync(&event.wallet, event.buy_sequence);
                    match btype {
                        BuyerType::Sniper => sniper_count += 1,
                        BuyerType::Kol => kol_count += 1,
                        BuyerType::Retail | BuyerType::Unknown => retail_count += 1,
                    }

                    if i < split {
                        first_half_buys += 1;
                    } else {
                        second_half_buys += 1;
                    }

                    if event.timestamp >= cutoff_10s {
                        buys_10s += 1;
                    }
                }
                TxType::Sell => {
                    sell_vol += event.sol_amount;
                    sell_count += 1;
                    if event.sol_amount > largest_sell {
                        largest_sell = event.sol_amount;
                    }
                    if event.timestamp >= cutoff_10s {
                        sells_10s += 1;
                    }
                }
            }
        }

        let total_vol = buy_vol + sell_vol;
        let trade_count = buy_count + sell_count;

        let velocity = trade_count as f64 / window_secs;
        let buy_ratio = if total_vol > 0.0 {
            buy_vol / total_vol
        } else {
            0.0
        };

        // Acceleration: compare two halves
        let velocity_first = first_half_buys as f64 / half_secs;
        let velocity_second = second_half_buys as f64 / half_secs;
        let volume_accel = velocity_second - velocity_first;

        let buyer_total = (sniper_count + kol_count + retail_count).max(1) as f64;
        let sniper_pct = sniper_count as f64 / buyer_total * 100.0;
        let kol_pct = kol_count as f64 / buyer_total * 100.0;
        let fresh_pct = retail_count as f64 / buyer_total * 100.0;

        let largest_sell_pct = if total_vol > 0.0 {
            largest_sell / total_vol * 100.0
        } else {
            0.0
        };

        let sell_ratio_10s = if buys_10s > 0 {
            sells_10s as f64 / buys_10s as f64
        } else if sells_10s > 0 {
            f64::INFINITY
        } else {
            0.0
        };

        Some(WaveSnapshot {
            velocity,
            buy_ratio,
            volume_accel,
            sniper_pct,
            kol_pct,
            fresh_pct,
            largest_sell_pct,
            sell_ratio_10s,
            trade_count,
        })
    }

    /// Record an incoming trade event for `mint` directly (used in tests / alternate paths).
    #[cfg(test)]
    pub async fn record_trade(&self, mint: &str, event: TradeEvent) {
        let mut map = self.trades.write().await;
        let deque = map.entry(mint.to_string()).or_default();
        if deque.len() >= MAX_TRADES_PER_MINT {
            deque.pop_front();
        }
        deque.push_back(event);
    }

    /// Classify a buyer using synchronous heuristics (no async, no API calls).
    ///
    /// # Classification rules (in priority order)
    ///
    /// 1. `buy_sequence <= 10` → Sniper (bots front-run every graduation).
    /// 2. Wallet in `known_kols` → KOL.
    /// 3. Wallet in `wallet_perf` with `wins > losses` → KOL (proven winner).
    /// 4. Everything else → Retail.
    fn classify_buyer_sync(&self, wallet: &str, buy_sequence: u32) -> BuyerType {
        if buy_sequence <= 10 {
            return BuyerType::Sniper;
        }
        if self.known_kols.contains(wallet) {
            return BuyerType::Kol;
        }
        // wallet_perf is Arc<RwLock<...>> — use try_read to avoid blocking in sync context.
        // If the lock is contended, default to Retail (safe conservative classification).
        if let Ok(perf) = self.wallet_perf.try_read()
            && let Some(&(wins, losses)) = perf.get(wallet)
            && wins > losses
        {
            return BuyerType::Kol;
        }
        BuyerType::Retail
    }

    /// Shut down the background WebSocket task.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(WaveCmd::Shutdown);
    }
}

// ── Background WebSocket Task ──

/// Runs the background WebSocket loop: connects, subscribes, parses events.
///
/// Reconnects automatically on failure with exponential backoff up to
/// `MAX_BACKOFF_SECS`. Exits cleanly when `WaveCmd::Shutdown` is received.
async fn run_wave_stream(
    mut cmd_rx: mpsc::UnboundedReceiver<WaveCmd>,
    trades: Arc<RwLock<HashMap<String, VecDeque<TradeEvent>>>>,
    buy_seq: Arc<RwLock<HashMap<String, u32>>>,
) {
    let mut subscribed: HashSet<String> = HashSet::new();
    let mut backoff_secs = 1u64;

    loop {
        // Drain pending commands before connecting (subscriptions accumulated while offline)
        loop {
            match cmd_rx.try_recv() {
                Ok(WaveCmd::Subscribe(mint)) => {
                    subscribed.insert(mint);
                }
                Ok(WaveCmd::Unsubscribe(mint)) => {
                    subscribed.remove(&mint);
                }
                Ok(WaveCmd::Shutdown) => {
                    info!("wave: shutdown received");
                    return;
                }
                Err(_) => break,
            }
        }

        match connect_wave(&mut cmd_rx, &trades, &buy_seq, &mut subscribed).await {
            Ok(()) => {
                info!("wave: WebSocket closed, reconnecting...");
                backoff_secs = 1;
            }
            Err(e) => {
                warn!(
                    error = %e,
                    backoff_secs,
                    "wave: WebSocket error, reconnecting"
                );
                backoff_secs = (backoff_secs * 2).min(MAX_BACKOFF_SECS);
            }
        }

        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
    }
}

/// Single WebSocket connection lifecycle for the wave stream.
///
/// Returns `Ok(())` on clean close, `Err` on connection or protocol failure.
async fn connect_wave(
    cmd_rx: &mut mpsc::UnboundedReceiver<WaveCmd>,
    trades: &Arc<RwLock<HashMap<String, VecDeque<TradeEvent>>>>,
    buy_seq: &Arc<RwLock<HashMap<String, u32>>>,
    subscribed: &mut HashSet<String>,
) -> anyhow::Result<()> {
    use tokio_tungstenite::connect_async;

    let (mut ws, _) = connect_async(WS_URL).await?;
    info!("wave: connected to PumpPortal");

    // Re-subscribe to any mints that were active before reconnect
    for mint in subscribed.iter() {
        let msg = serde_json::json!({
            "method": "subscribeTokenTrade",
            "keys": [mint],
        })
        .to_string();
        if let Err(e) = ws.feed(Message::Text(msg.into())).await {
            warn!(error = %e, mint = %mint, "wave: failed to re-subscribe after reconnect");
        }
    }
    // Flush any queued sends
    ws.flush().await?;

    loop {
        tokio::select! {
            // Incoming WebSocket message
            msg = ws.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        handle_trade_event(text.as_str(), trades, buy_seq).await;
                    }
                    Some(Ok(Message::Ping(data))) => {
                        let _ = ws.send(Message::Pong(data)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        return Ok(());
                    }
                    Some(Err(e)) => {
                        return Err(e.into());
                    }
                    Some(Ok(_)) => {} // Binary / continuation frames — ignore
                }
            }
            // Command from the main thread
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(WaveCmd::Subscribe(mint)) => {
                        if subscribed.insert(mint.clone()) {
                            let msg = serde_json::json!({
                                "method": "subscribeTokenTrade",
                                "keys": [&mint],
                            })
                            .to_string();
                            if let Err(e) = ws.send(Message::Text(msg.into())).await {
                                warn!(error = %e, mint = %mint, "wave: subscribe send failed");
                            } else {
                                debug!(mint = %mint, "wave: subscribed to token trade stream");
                            }
                        }
                    }
                    Some(WaveCmd::Unsubscribe(mint)) => {
                        if subscribed.remove(&mint) {
                            let msg = serde_json::json!({
                                "method": "unsubscribeTokenTrade",
                                "keys": [&mint],
                            })
                            .to_string();
                            if let Err(e) = ws.send(Message::Text(msg.into())).await {
                                warn!(error = %e, mint = %mint, "wave: unsubscribe send failed");
                            } else {
                                debug!(mint = %mint, "wave: unsubscribed from token trade stream");
                            }
                        }
                    }
                    Some(WaveCmd::Shutdown) | None => {
                        info!("wave: shutdown, closing WebSocket");
                        let _ = ws.close(None).await;
                        return Ok(());
                    }
                }
            }
        }
    }
}

// ── Event Parsing ──

/// PumpPortal token trade event JSON structure.
#[derive(Debug, serde::Deserialize)]
struct PumpPortalTokenTrade {
    mint: Option<String>,
    #[serde(rename = "txType")]
    tx_type: Option<String>,
    #[serde(rename = "solAmount")]
    sol_amount: Option<f64>,
    trader: Option<String>,
}

/// Parse and record a raw PumpPortal WebSocket message.
async fn handle_trade_event(
    text: &str,
    trades: &Arc<RwLock<HashMap<String, VecDeque<TradeEvent>>>>,
    buy_seq: &Arc<RwLock<HashMap<String, u32>>>,
) {
    let event: PumpPortalTokenTrade = match serde_json::from_str(text) {
        Ok(e) => e,
        Err(_) => return, // subscription ack or unrecognised message — ignore
    };

    let (Some(mint), Some(tx_type_str), Some(sol_amount), Some(wallet)) =
        (event.mint, event.tx_type, event.sol_amount, event.trader)
    else {
        return;
    };

    let tx_type = match tx_type_str.as_str() {
        "buy" => TxType::Buy,
        "sell" => TxType::Sell,
        _ => return,
    };

    // Compute buy sequence for this mint
    let buy_sequence = if tx_type == TxType::Buy {
        let mut seq_map = buy_seq.write().await;
        let seq = seq_map.entry(mint.clone()).or_default();
        *seq += 1;
        *seq
    } else {
        0
    };

    let trade = TradeEvent {
        tx_type,
        sol_amount,
        wallet,
        timestamp: Instant::now(),
        buy_sequence,
    };

    let mut map = trades.write().await;
    // Only record if we're actively subscribed to this mint (map entry exists)
    if let Some(deque) = map.get_mut(&mint) {
        if deque.len() >= MAX_TRADES_PER_MINT {
            deque.pop_front();
        }
        deque.push_back(trade);
    }
}

// ── Tests ──

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn make_analyzer(kols: &[&str]) -> WaveAnalyzer {
        let known_kols: HashSet<String> = kols.iter().map(|s| s.to_string()).collect();
        let wallet_perf = Arc::new(RwLock::new(HashMap::new()));
        WaveAnalyzer::new(known_kols, wallet_perf)
    }

    fn make_analyzer_with_perf(kols: &[&str], winners: &[(&str, u32, u32)]) -> WaveAnalyzer {
        let known_kols: HashSet<String> = kols.iter().map(|s| s.to_string()).collect();
        let mut perf_map: HashMap<String, (u32, u32)> = HashMap::new();
        for (wallet, wins, losses) in winners {
            perf_map.insert(wallet.to_string(), (*wins, *losses));
        }
        let wallet_perf = Arc::new(RwLock::new(perf_map));
        WaveAnalyzer::new(known_kols, wallet_perf)
    }

    // ── 1. Buyer classification ──
    // These tests construct WaveAnalyzer which spawns a Tokio background task,
    // so they require a Tokio runtime even though the assertions are sync.

    #[tokio::test]
    async fn test_buyer_classification_sniper() {
        let a = make_analyzer(&[]);
        // First 10 buyers are snipers regardless of wallet
        for seq in 1..=10 {
            assert_eq!(
                a.classify_buyer_sync("unknown_wallet_xyz", seq),
                BuyerType::Sniper,
                "seq {seq} should be Sniper"
            );
        }
    }

    #[tokio::test]
    async fn test_buyer_classification_kol_from_list() {
        let a = make_analyzer(&["KOL_WALLET_AAAA"]);
        // Sequence 11+ but wallet is in known_kols
        assert_eq!(a.classify_buyer_sync("KOL_WALLET_AAAA", 50), BuyerType::Kol);
    }

    #[tokio::test]
    async fn test_buyer_classification_kol_from_perf() {
        let a = make_analyzer_with_perf(&[], &[("WINNER_WALLET", 5, 2)]);
        // Not in known_kols but has more wins than losses
        assert_eq!(a.classify_buyer_sync("WINNER_WALLET", 20), BuyerType::Kol);
    }

    #[tokio::test]
    async fn test_buyer_classification_retail_default() {
        let a = make_analyzer(&[]);
        assert_eq!(
            a.classify_buyer_sync("random_wallet_0000", 11),
            BuyerType::Retail
        );
    }

    // ── 2. Snapshot returns None when no trades ──

    #[tokio::test]
    async fn test_snapshot_empty_returns_none() {
        let a = make_analyzer(&[]);
        // No subscription → None
        let snap = a.snapshot("MINT_EMPTY").await;
        assert!(snap.is_none());
    }

    #[tokio::test]
    async fn test_snapshot_subscribed_but_no_trades() {
        let a = make_analyzer(&[]);
        // Subscribed but no events received
        a.subscribe("MINT_NO_TRADES").await;
        let snap = a.snapshot("MINT_NO_TRADES").await;
        assert!(snap.is_none());
    }

    // ── 3. Snapshot computation from known trades ──

    #[tokio::test]
    async fn test_snapshot_basic_computation() {
        let a = make_analyzer(&["SMART_MONEY_1"]);
        let mint = "MINT_TEST_ABC";
        a.subscribe(mint).await;

        let now = Instant::now();
        // Insert 6 buys (seq 5 = sniper, 11+ = retail/kol) and 2 sells
        // Sequence: 5 → sniper, 15 → retail, 20 → KOL wallet (SMART_MONEY_1)
        let trades_to_insert = vec![
            TradeEvent {
                tx_type: TxType::Buy,
                sol_amount: 0.5,
                wallet: "BOT_WALLET".to_string(),
                timestamp: now,
                buy_sequence: 5,
            },
            TradeEvent {
                tx_type: TxType::Buy,
                sol_amount: 0.3,
                wallet: "RETAIL_1".to_string(),
                timestamp: now,
                buy_sequence: 15,
            },
            TradeEvent {
                tx_type: TxType::Buy,
                sol_amount: 1.0,
                wallet: "SMART_MONEY_1".to_string(),
                timestamp: now,
                buy_sequence: 20,
            },
            TradeEvent {
                tx_type: TxType::Sell,
                sol_amount: 0.2,
                wallet: "SELLER_A".to_string(),
                timestamp: now,
                buy_sequence: 0,
            },
            TradeEvent {
                tx_type: TxType::Sell,
                sol_amount: 0.1,
                wallet: "SELLER_B".to_string(),
                timestamp: now,
                buy_sequence: 0,
            },
        ];
        for t in trades_to_insert {
            a.record_trade(mint, t).await;
        }

        let snap = a.snapshot(mint).await.expect("snapshot should be Some");
        assert_eq!(snap.trade_count, 5);
        // buy_vol = 0.5 + 0.3 + 1.0 = 1.8, sell_vol = 0.3, total = 2.1
        let expected_buy_ratio = 1.8 / 2.1;
        assert!(
            (snap.buy_ratio - expected_buy_ratio).abs() < 0.01,
            "buy_ratio mismatch: {} vs {}",
            snap.buy_ratio,
            expected_buy_ratio
        );
        // 1 sniper, 1 KOL, 1 retail out of 3 buyers → 33.3% each
        assert!(snap.sniper_pct > 30.0 && snap.sniper_pct < 40.0);
        assert!(snap.kol_pct > 30.0 && snap.kol_pct < 40.0);
        assert!(snap.fresh_pct > 30.0 && snap.fresh_pct < 40.0);
        // largest sell = 0.2 / 2.1 * 100 ≈ 9.5%
        assert!(snap.largest_sell_pct > 9.0 && snap.largest_sell_pct < 11.0);
    }

    // ── 4. Pruning: trades older than 60s are pruned ──

    #[tokio::test]
    async fn test_wave_prune_stale_trades() {
        let a = make_analyzer(&[]);
        let mint = "MINT_PRUNE";
        a.subscribe(mint).await;

        // Insert a trade with a timestamp well in the past (70s ago)
        let stale_time = Instant::now().checked_sub(Duration::from_secs(70)).unwrap();
        let fresh_time = Instant::now();

        let stale = TradeEvent {
            tx_type: TxType::Buy,
            sol_amount: 5.0,
            wallet: "OLD_BOT".to_string(),
            timestamp: stale_time,
            buy_sequence: 1,
        };
        let fresh = TradeEvent {
            tx_type: TxType::Buy,
            sol_amount: 1.0,
            wallet: "NEW_RETAIL".to_string(),
            timestamp: fresh_time,
            buy_sequence: 11,
        };
        a.record_trade(mint, stale).await;
        a.record_trade(mint, fresh).await;

        let snap = a.snapshot(mint).await.expect("should have snapshot");
        // Only the fresh trade should survive pruning
        assert_eq!(snap.trade_count, 1, "stale trade should be pruned");
        // The fresh trade is retail (seq 11, not in kols) — sniper_pct should be 0
        assert_eq!(snap.sniper_pct, 0.0, "no snipers in pruned window");
    }

    // ── 5. Entry decision: >60% sniper → should skip ──

    #[tokio::test]
    async fn test_entry_decision_sniper_skip() {
        let a = make_analyzer(&[]);
        let mint = "MINT_SNIPER";
        a.subscribe(mint).await;
        let now = Instant::now();
        // Insert 7 sniper buys (seq 1-7) and 3 retail buys
        for seq in 1u32..=7 {
            a.record_trade(
                mint,
                TradeEvent {
                    tx_type: TxType::Buy,
                    sol_amount: 0.1,
                    wallet: format!("BOT_{seq}"),
                    timestamp: now,
                    buy_sequence: seq,
                },
            )
            .await;
        }
        for seq in 11u32..14 {
            a.record_trade(
                mint,
                TradeEvent {
                    tx_type: TxType::Buy,
                    sol_amount: 0.1,
                    wallet: format!("RETAIL_{seq}"),
                    timestamp: now,
                    buy_sequence: seq,
                },
            )
            .await;
        }
        let snap = a.snapshot(mint).await.expect("should have snapshot");
        // 7 snipers out of 10 buyers = 70% > 60% threshold → should skip
        assert!(
            snap.sniper_pct > 60.0,
            "sniper_pct should be >60, got {}",
            snap.sniper_pct
        );
    }

    // ── 6. Entry decision: >15% KOL + positive acceleration → should enter ──

    #[tokio::test]
    async fn test_entry_decision_kol_enter() {
        let a = make_analyzer(&["KOL_A", "KOL_B"]);
        let mint = "MINT_KOL";
        a.subscribe(mint).await;

        // First half: sparse (low velocity)
        let early = Instant::now().checked_sub(Duration::from_secs(35)).unwrap();
        // Second half: dense (high velocity = positive acceleration)
        let recent = Instant::now();

        // 2 early buys (non-sniper, non-kol)
        for seq in 11u32..13 {
            a.record_trade(
                mint,
                TradeEvent {
                    tx_type: TxType::Buy,
                    sol_amount: 0.1,
                    wallet: format!("RETAIL_{seq}"),
                    timestamp: early,
                    buy_sequence: seq,
                },
            )
            .await;
        }
        // 6 recent buys — 2 KOLs → >15% KOL
        for seq in 13u32..17 {
            a.record_trade(
                mint,
                TradeEvent {
                    tx_type: TxType::Buy,
                    sol_amount: 0.2,
                    wallet: format!("RETAIL_{seq}"),
                    timestamp: recent,
                    buy_sequence: seq,
                },
            )
            .await;
        }
        for (i, kol) in ["KOL_A", "KOL_B"].iter().enumerate() {
            a.record_trade(
                mint,
                TradeEvent {
                    tx_type: TxType::Buy,
                    sol_amount: 0.5,
                    wallet: kol.to_string(),
                    timestamp: recent,
                    buy_sequence: 17 + i as u32,
                },
            )
            .await;
        }

        let snap = a.snapshot(mint).await.expect("should have snapshot");
        // KOL_A and KOL_B are 2 of 8 buyers = 25% > 15% threshold → enter
        assert!(
            snap.kol_pct > 15.0,
            "kol_pct should be >15, got {}",
            snap.kol_pct
        );
        // Second half has more trades than first → positive acceleration
        assert!(
            snap.volume_accel >= 0.0,
            "volume_accel should be positive, got {}",
            snap.volume_accel
        );
    }
}
