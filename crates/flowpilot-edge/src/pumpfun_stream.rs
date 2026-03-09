//! Unified PumpPortal WebSocket stream for real-time data.
//!
//! Connects to `wss://pumpportal.fun/api/data` and subscribes to:
//! - `subscribeMigration`: Token graduation events (bonding curve → DEX)
//! - `subscribeAccountTrade`: Real-time trades by tracked wallets (smart money)
//! - `subscribeNewToken`: New token creation events (for pre-graduation buying)
//! - `subscribeTokenTrade`: Real-time trades on specific token mints (dynamic)
//!
//! All subscriptions share ONE WebSocket connection per PumpPortal requirements.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures::stream::StreamExt;
use tokio::sync::{RwLock, mpsc};
use tracing::{debug, info, warn};

const WS_URL: &str = "wss://pumpportal.fun/api/data";
const MAX_BACKOFF_SECS: u64 = 30;
const DEDUP_WINDOW_SECS: i64 = 600; // 10 minutes

// ── Event Types ──

/// A graduated token event (migration from bonding curve to DEX).
#[derive(Debug, Clone)]
pub struct GraduatedToken {
    /// Token mint address (base58).
    pub mint: String,
    /// Token symbol (if available from PumpPortal event, may be empty).
    pub symbol: String,
    /// Unix timestamp when we received the event.
    pub received_at: i64,
}

/// A real-time trade event from a tracked wallet.
#[derive(Debug, Clone)]
pub struct WalletTrade {
    /// Wallet address that made the trade.
    pub wallet: String,
    /// Token mint address.
    pub mint: String,
    /// "buy" or "sell".
    pub action: String,
    /// SOL amount involved.
    pub sol_amount: f64,
    /// Token amount involved.
    pub token_amount: f64,
    /// Token symbol (if available from event).
    pub symbol: String,
    /// Unix timestamp when we received the event.
    pub received_at: i64,
}

/// A new token creation event (for pre-graduation buying).
#[derive(Debug, Clone)]
pub struct NewToken {
    /// Token mint address.
    pub mint: String,
    /// Token name.
    pub name: String,
    /// Token symbol.
    pub symbol: String,
    /// Metadata URI.
    pub uri: String,
    /// Creator/deployer wallet address.
    pub creator: String,
    /// Unix timestamp when we received the event.
    pub received_at: i64,
}

/// A real-time trade on a specific token mint (from `subscribeTokenTrade`).
#[derive(Debug, Clone)]
pub struct TokenTrade {
    /// Token mint address.
    pub mint: String,
    /// Wallet address that made the trade.
    pub wallet: String,
    /// "buy" or "sell".
    pub action: String,
    /// SOL amount involved.
    pub sol_amount: f64,
    /// Token amount involved.
    pub token_amount: f64,
    /// Unix timestamp when we received the event.
    pub received_at: i64,
}

/// Request to dynamically subscribe/unsubscribe token trade feeds.
#[derive(Debug, Clone)]
pub enum TokenSubscription {
    /// Subscribe to trades on these mints.
    Subscribe(Vec<String>),
    /// Unsubscribe from trades on these mints.
    Unsubscribe(Vec<String>),
}

// ── Dump Detection ──

/// A dump alert emitted when suspicious sell activity is detected on a held position.
#[derive(Debug, Clone)]
pub struct DumpAlert {
    /// Token mint address under dump pressure.
    pub mint: String,
    /// Why this alert was triggered.
    pub reason: DumpReason,
    /// Unix timestamp.
    pub detected_at: i64,
}

/// The specific dump pattern that triggered the alert.
#[derive(Debug, Clone)]
pub enum DumpReason {
    /// Single sell exceeded `dump_sell_threshold_pct` of pool liquidity.
    LargeSell {
        /// Wallet that executed the large sell.
        wallet: String,
        /// SOL amount of the sell.
        sol_amount: f64,
    },
    /// 3+ sells from the same wallet within `dump_pattern_window_secs`.
    RepeatedSells {
        /// Wallet executing repeated sells.
        wallet: String,
        /// Number of sells within the window.
        sell_count: usize,
        /// Detection window in seconds.
        window_secs: u64,
    },
}

/// Configuration for dump detection, passed from EdgeConfig.
#[derive(Debug, Clone)]
pub struct DumpDetectConfig {
    /// Whether dump detection is enabled.
    pub enabled: bool,
    /// Single sell > this SOL amount triggers a dump alert.
    /// Named `_pct` for config compat but compared against raw SOL amount
    /// (pool liquidity % is unavailable from the WS event).
    pub sell_threshold_pct: f64,
    /// Window in seconds for repeated sell pattern detection.
    pub pattern_window_secs: u64,
}

/// Shared set of token mints we currently hold positions in.
/// The strategy updates this as positions open/close.
pub type SharedMintSet = Arc<RwLock<HashSet<String>>>;

/// Create an empty shared mint set.
pub fn create_shared_mint_set() -> SharedMintSet {
    Arc::new(RwLock::new(HashSet::new()))
}

// ── Stream Handle ──

/// Channels returned by the unified PumpPortal stream.
pub struct PumpPortalStreams {
    /// Graduated token events (migration).
    pub graduation_rx: mpsc::Receiver<GraduatedToken>,
    /// Real-time wallet trade events.
    pub wallet_trade_rx: mpsc::Receiver<WalletTrade>,
    /// New token creation events.
    pub new_token_rx: mpsc::Receiver<NewToken>,
    /// Real-time token trade events (from subscribeTokenTrade).
    pub token_trade_rx: mpsc::Receiver<TokenTrade>,
    /// Send token subscription requests to the WS loop.
    pub token_subscribe_tx: mpsc::Sender<TokenSubscription>,
    /// Dump alerts for held positions.
    pub dump_alert_rx: mpsc::Receiver<DumpAlert>,
}

/// Shared wallet list that the stream watches in real-time.
/// Updated by wallet_discovery module; stream re-subscribes when it changes.
pub type SharedWalletList = Arc<RwLock<Vec<String>>>;

/// Spawn the unified PumpPortal WebSocket stream.
/// Subscribes to migrations, account trades, and (optionally) new tokens.
///
/// `wallets`: shared list of wallet addresses to track (updated by wallet_discovery).
/// `subscribe_new_tokens`: whether to subscribe to new token creation events.
/// `held_mints`: shared set of mints we hold positions in (for dump detection subscriptions).
/// `dump_config`: dump detection configuration (None = disabled).
pub fn spawn_unified_stream(
    wallets: SharedWalletList,
    subscribe_new_tokens: bool,
    held_mints: SharedMintSet,
    dump_config: Option<DumpDetectConfig>,
) -> PumpPortalStreams {
    let (grad_tx, grad_rx) = mpsc::channel::<GraduatedToken>(1000);
    let (trade_tx, trade_rx) = mpsc::channel::<WalletTrade>(500);
    let (token_tx, token_rx) = mpsc::channel::<NewToken>(200);
    let (token_trade_tx, token_trade_rx) = mpsc::channel::<TokenTrade>(500);
    let (sub_tx, mut sub_rx) = mpsc::channel::<TokenSubscription>(100);
    let (dump_tx, dump_rx) = mpsc::channel::<DumpAlert>(100);

    tokio::spawn(async move {
        let mut backoff_secs = 1u64;
        let mut seen_mints: Vec<(String, i64)> = Vec::new();

        loop {
            match connect_and_stream(
                &grad_tx,
                &trade_tx,
                &token_tx,
                &token_trade_tx,
                &dump_tx,
                &mut sub_rx,
                &wallets,
                &held_mints,
                &dump_config,
                subscribe_new_tokens,
                &mut seen_mints,
            )
            .await
            {
                Ok(()) => {
                    info!("pumpportal: connection closed, reconnecting...");
                    backoff_secs = 1;
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        backoff_secs,
                        "pumpportal: connection error, reconnecting"
                    );
                    backoff_secs = (backoff_secs * 2).min(MAX_BACKOFF_SECS);
                }
            }

            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        }
    });

    PumpPortalStreams {
        graduation_rx: grad_rx,
        wallet_trade_rx: trade_rx,
        new_token_rx: token_rx,
        token_trade_rx,
        token_subscribe_tx: sub_tx,
        dump_alert_rx: dump_rx,
    }
}

// ── PumpPortal Event JSON Structures ──

#[derive(Debug, serde::Deserialize)]
struct MigrationEvent {
    #[serde(default)]
    mint: Option<String>,
    #[serde(default, rename = "tokenMint")]
    token_mint: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
}

impl MigrationEvent {
    fn get_mint(&self) -> Option<&str> {
        self.mint
            .as_deref()
            .or(self.token_mint.as_deref())
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, serde::Deserialize)]
struct AccountTradeEvent {
    /// The wallet that made the trade.
    #[serde(default, rename = "traderPublicKey")]
    trader: Option<String>,
    /// Token mint address.
    #[serde(default)]
    mint: Option<String>,
    /// "buy" or "sell".
    #[serde(default, rename = "txType")]
    tx_type: Option<String>,
    /// SOL amount.
    #[serde(default, rename = "solAmount")]
    sol_amount: Option<f64>,
    /// Token amount.
    #[serde(default, rename = "tokenAmount")]
    token_amount: Option<f64>,
    /// Token symbol.
    #[serde(default)]
    symbol: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct NewTokenEvent {
    #[serde(default)]
    mint: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    uri: Option<String>,
    #[serde(default, rename = "traderPublicKey")]
    creator: Option<String>,
}

// ── Unified message wrapper ──
// PumpPortal sends flat JSON; we try each event type.

/// Connect to PumpPortal and stream events until disconnect.
#[allow(clippy::too_many_arguments)]
async fn connect_and_stream(
    grad_tx: &mpsc::Sender<GraduatedToken>,
    trade_tx: &mpsc::Sender<WalletTrade>,
    token_tx: &mpsc::Sender<NewToken>,
    token_trade_tx: &mpsc::Sender<TokenTrade>,
    dump_tx: &mpsc::Sender<DumpAlert>,
    sub_rx: &mut mpsc::Receiver<TokenSubscription>,
    wallets: &SharedWalletList,
    held_mints: &SharedMintSet,
    dump_config: &Option<DumpDetectConfig>,
    subscribe_new_tokens: bool,
    seen_mints: &mut Vec<(String, i64)>,
) -> anyhow::Result<()> {
    use futures::sink::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    info!("pumpportal: connecting to {WS_URL}");

    let (ws_stream, _response) = tokio_tungstenite::connect_async(WS_URL).await?;
    let (mut write, mut read) = ws_stream.split();

    // 1. Subscribe to migrations (always)
    write
        .send(Message::Text(r#"{"method":"subscribeMigration"}"#.into()))
        .await?;
    info!("pumpportal: subscribed to migrations");

    // 2. Subscribe to account trades (if wallets configured)
    let wallet_list = wallets.read().await;
    if !wallet_list.is_empty() {
        let keys_json: Vec<String> = wallet_list.iter().map(|w| format!("\"{}\"", w)).collect();
        let subscribe_msg = format!(
            r#"{{"method":"subscribeAccountTrade","keys":[{}]}}"#,
            keys_json.join(",")
        );
        write.send(Message::Text(subscribe_msg.into())).await?;
        info!(
            wallets = wallet_list.len(),
            "pumpportal: subscribed to wallet trades"
        );
    }
    let mut last_wallet_count = wallet_list.len();
    drop(wallet_list);

    // 3. Subscribe to new tokens (if enabled)
    if subscribe_new_tokens {
        write
            .send(Message::Text(r#"{"method":"subscribeNewToken"}"#.into()))
            .await?;
        info!("pumpportal: subscribed to new token creation");
    }

    // 4. Subscribe to token trades for currently held mints (dump detection)
    let mut subscribed_mints: HashSet<String> = HashSet::new();
    if let Some(cfg) = dump_config
        && cfg.enabled
    {
        let mints = held_mints.read().await;
        if !mints.is_empty() {
            let keys_json: Vec<String> = mints.iter().map(|m| format!("\"{}\"", m)).collect();
            let subscribe_msg = format!(
                r#"{{"method":"subscribeTokenTrade","keys":[{}]}}"#,
                keys_json.join(",")
            );
            write.send(Message::Text(subscribe_msg.into())).await?;
            subscribed_mints = mints.clone();
            info!(
                mints = subscribed_mints.len(),
                "pumpportal: subscribed to token trades for dump detection"
            );
        }
    }

    // Prune dedup window
    let now = chrono::Utc::now().timestamp();
    seen_mints.retain(|(_, ts)| now - ts < DEDUP_WINDOW_SECS);
    let mut seen_set: HashSet<String> = seen_mints.iter().map(|(m, _)| m.clone()).collect();

    // Track last wallet list check time
    let mut last_wallet_check = std::time::Instant::now();

    // Dump detection state: per-mint, per-wallet sell timestamps
    let mut sell_history: HashMap<String, VecDeque<(String, i64)>> = HashMap::new();

    while let Some(msg) = read.next().await {
        // Process any pending token subscription requests
        while let Ok(sub_req) = sub_rx.try_recv() {
            match sub_req {
                TokenSubscription::Subscribe(mints) => {
                    let keys_json: Vec<String> =
                        mints.iter().map(|m| format!("\"{}\"", m)).collect();
                    let msg = format!(
                        r#"{{"method":"subscribeTokenTrade","keys":[{}]}}"#,
                        keys_json.join(",")
                    );
                    let _ = write.send(Message::Text(msg.into())).await;
                    debug!(
                        count = mints.len(),
                        "pumpportal: subscribed to token trades"
                    );
                }
                TokenSubscription::Unsubscribe(mints) => {
                    let keys_json: Vec<String> =
                        mints.iter().map(|m| format!("\"{}\"", m)).collect();
                    let msg = format!(
                        r#"{{"method":"unsubscribeTokenTrade","keys":[{}]}}"#,
                        keys_json.join(",")
                    );
                    let _ = write.send(Message::Text(msg.into())).await;
                    debug!(
                        count = mints.len(),
                        "pumpportal: unsubscribed from token trades"
                    );
                }
            }
        }

        let msg = msg?;

        let text = match msg {
            Message::Text(t) => t,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => {
                info!("pumpportal: server sent close frame");
                break;
            }
            _ => continue,
        };

        let ts = chrono::Utc::now().timestamp();

        // Try parsing as different event types.
        // PumpPortal sends flat JSON — we detect the type by which fields are present.
        // IMPORTANT: Check for trade events FIRST (they have traderPublicKey).
        // MigrationEvent has all-optional fields and will match trade events too.

        // Check for account trade event (has traderPublicKey)
        if let Ok(event) = serde_json::from_str::<AccountTradeEvent>(&text)
            && let (Some(trader), Some(mint), Some(tx_type)) =
                (&event.trader, &event.mint, &event.tx_type)
        {
            // Forward as wallet trade if this is from a tracked wallet
            let trade = WalletTrade {
                wallet: trader.clone(),
                mint: mint.clone(),
                action: tx_type.clone(),
                sol_amount: event.sol_amount.unwrap_or(0.0),
                token_amount: event.token_amount.unwrap_or(0.0),
                symbol: event.symbol.clone().unwrap_or_default(),
                received_at: ts,
            };

            if tx_type == "buy" {
                info!(
                    wallet = &trader[..8.min(trader.len())],
                    mint = &mint[..8.min(mint.len())],
                    sol = trade.sol_amount,
                    "SMART MONEY bought token"
                );
            } else {
                debug!(
                    wallet = &trader[..8.min(trader.len())],
                    mint = &mint[..8.min(mint.len())],
                    "smart money sold token"
                );
            }

            if trade_tx.try_send(trade).is_err() {
                warn!("pumpportal: wallet trade channel full, dropping event");
            }

            // Also check dump detection if this is a sell on a held mint
            if tx_type == "sell"
                && let Some(cfg) = dump_config
                && cfg.enabled
                && subscribed_mints.contains(mint)
            {
                let sol = event.sol_amount.unwrap_or(0.0);
                check_dump(mint, trader, sol, ts, cfg, &mut sell_history, dump_tx);
            }

            continue;
        }

        // Check for token trade event (from subscribeTokenTrade — used for dump detection
        // and forwarded to token_trade_rx for general consumption)
        if let Ok(event) = serde_json::from_str::<AccountTradeEvent>(&text)
            && let (Some(trader), Some(mint)) = (&event.trader, &event.mint)
        {
            let tx_type = event.tx_type.as_deref().unwrap_or("unknown");
            let sol = event.sol_amount.unwrap_or(0.0);
            let token_amt = event.token_amount.unwrap_or(0.0);

            // Forward as TokenTrade
            if token_trade_tx.capacity() == 0 {
                warn!("pumpportal: token trade channel full, dropping event");
            }
            let _ = token_trade_tx.try_send(TokenTrade {
                mint: mint.clone(),
                wallet: trader.clone(),
                action: tx_type.to_string(),
                sol_amount: sol,
                token_amount: token_amt,
                received_at: ts,
            });

            // Dump detection on sells for held mints
            if tx_type == "sell"
                && let Some(cfg) = dump_config
                && cfg.enabled
                && subscribed_mints.contains(mint)
            {
                check_dump(mint, trader, sol, ts, cfg, &mut sell_history, dump_tx);
            }

            continue;
        }

        // Check for migration event (has mint/tokenMint, no traderPublicKey).
        // MUST come after AccountTradeEvent checks — MigrationEvent's all-optional
        // fields would match trade events that happen to have a mint field.
        if let Ok(event) = serde_json::from_str::<MigrationEvent>(&text)
            && let Some(mint) = event.get_mint()
            && seen_set.insert(mint.to_string())
        {
            seen_mints.push((mint.to_string(), ts));
            info!(mint, "GRADUATED from bonding curve");
            let token = GraduatedToken {
                mint: mint.to_string(),
                symbol: event.symbol.clone().unwrap_or_default(),
                received_at: ts,
            };
            if grad_tx.try_send(token).is_err() {
                warn!(
                    mint,
                    "pumpportal: graduation channel full, DROPPING graduation event"
                );
            }
            continue;
        }

        // Check for new token event (has name/symbol/uri)
        if subscribe_new_tokens
            && let Ok(event) = serde_json::from_str::<NewTokenEvent>(&text)
            && let Some(mint) = &event.mint
            && !mint.is_empty()
        {
            let token = NewToken {
                mint: mint.clone(),
                name: event.name.clone().unwrap_or_default(),
                symbol: event.symbol.clone().unwrap_or_default(),
                uri: event.uri.clone().unwrap_or_default(),
                creator: event.creator.clone().unwrap_or_default(),
                received_at: ts,
            };
            debug!(
                mint = &mint[..8.min(mint.len())],
                symbol = %token.symbol,
                "new token created"
            );
            if token_tx.try_send(token).is_err() {
                warn!("pumpportal: new token channel full, dropping event");
            }
            continue;
        }

        // Periodically check if wallet list or held mints changed → re-subscribe
        if last_wallet_check.elapsed() > Duration::from_secs(30) {
            last_wallet_check = std::time::Instant::now();

            // Check wallet list changes
            let current_wallets = wallets.read().await;
            if current_wallets.len() != last_wallet_count {
                if !current_wallets.is_empty() {
                    let keys_json: Vec<String> = current_wallets
                        .iter()
                        .map(|w| format!("\"{}\"", w))
                        .collect();

                    let _ = write
                        .send(Message::Text(
                            r#"{"method":"unsubscribeAccountTrade"}"#.into(),
                        ))
                        .await;
                    let subscribe_msg = format!(
                        r#"{{"method":"subscribeAccountTrade","keys":[{}]}}"#,
                        keys_json.join(",")
                    );
                    let _ = write.send(Message::Text(subscribe_msg.into())).await;
                    info!(
                        wallets = current_wallets.len(),
                        "pumpportal: re-subscribed to updated wallet list"
                    );
                }
                last_wallet_count = current_wallets.len();
            }
            drop(current_wallets);

            // Check held mints changes for dump detection re-subscription
            if let Some(cfg) = dump_config
                && cfg.enabled
            {
                let current_mints = held_mints.read().await;
                if *current_mints != subscribed_mints {
                    // Unsubscribe removed mints
                    let removed: Vec<String> = subscribed_mints
                        .difference(&current_mints)
                        .cloned()
                        .collect();
                    if !removed.is_empty() {
                        let keys_json: Vec<String> =
                            removed.iter().map(|m| format!("\"{}\"", m)).collect();
                        let msg = format!(
                            r#"{{"method":"unsubscribeTokenTrade","keys":[{}]}}"#,
                            keys_json.join(",")
                        );
                        let _ = write.send(Message::Text(msg.into())).await;
                        // Clean up sell history for removed mints
                        for m in &removed {
                            sell_history.remove(m);
                        }
                    }

                    // Subscribe new mints
                    let added: Vec<String> = current_mints
                        .difference(&subscribed_mints)
                        .cloned()
                        .collect();
                    if !added.is_empty() {
                        let keys_json: Vec<String> =
                            added.iter().map(|m| format!("\"{}\"", m)).collect();
                        let msg = format!(
                            r#"{{"method":"subscribeTokenTrade","keys":[{}]}}"#,
                            keys_json.join(",")
                        );
                        let _ = write.send(Message::Text(msg.into())).await;
                    }

                    if !removed.is_empty() || !added.is_empty() {
                        info!(
                            total = current_mints.len(),
                            added = added.len(),
                            removed = removed.len(),
                            "pumpportal: updated dump detection subscriptions"
                        );
                    }

                    subscribed_mints = current_mints.clone();
                }
            }
        }
    }

    Ok(())
}

/// Check a sell event against dump detection thresholds and emit alerts.
fn check_dump(
    mint: &str,
    wallet: &str,
    sol_amount: f64,
    ts: i64,
    config: &DumpDetectConfig,
    sell_history: &mut HashMap<String, VecDeque<(String, i64)>>,
    dump_tx: &mpsc::Sender<DumpAlert>,
) {
    // Check 1: Single large sell (SOL amount as proxy for liquidity %)
    // The threshold is in % of pool liquidity. Since we don't know exact pool size
    // from the WS event, we use SOL amount > threshold as the trigger.
    // A sell of >5 SOL on a micro-cap pump.fun token is typically >5% of liquidity.
    if sol_amount > config.sell_threshold_pct {
        warn!(
            mint = &mint[..8.min(mint.len())],
            wallet = &wallet[..8.min(wallet.len())],
            sol_amount,
            "DUMP DETECTED: large single sell"
        );
        let _ = dump_tx.try_send(DumpAlert {
            mint: mint.to_string(),
            reason: DumpReason::LargeSell {
                wallet: wallet.to_string(),
                sol_amount,
            },
            detected_at: ts,
        });
    }

    // Check 2: Repeated sells from same wallet within window
    let history = sell_history.entry(mint.to_string()).or_default();
    history.push_back((wallet.to_string(), ts));

    // Prune entries outside the window
    let cutoff = ts - config.pattern_window_secs as i64;
    while history.front().is_some_and(|(_, t)| *t < cutoff) {
        history.pop_front();
    }

    // Count sells from this specific wallet within the window
    let wallet_sell_count = history.iter().filter(|(w, _)| w == wallet).count();
    if wallet_sell_count >= 3 {
        warn!(
            mint = &mint[..8.min(mint.len())],
            wallet = &wallet[..8.min(wallet.len())],
            sell_count = wallet_sell_count,
            window_secs = config.pattern_window_secs,
            "DUMP DETECTED: repeated sells from same wallet"
        );
        let _ = dump_tx.try_send(DumpAlert {
            mint: mint.to_string(),
            reason: DumpReason::RepeatedSells {
                wallet: wallet.to_string(),
                sell_count: wallet_sell_count,
                window_secs: config.pattern_window_secs,
            },
            detected_at: ts,
        });
    }
}
