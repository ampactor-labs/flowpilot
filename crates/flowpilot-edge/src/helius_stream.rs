//! Helius Enhanced WebSocket for real-time copy-wallet transaction monitoring.
//!
//! Subscribes to `transactionSubscribe` with `accountInclude` filter for
//! tracked wallets. Emits `WalletTrade` for each detected token buy.
//! Reconnects with exponential backoff on failure.
//!
//! # Connection
//!
//! Connects to `wss://mainnet.helius-rpc.com/?api-key={KEY}` and sends a
//! JSON-RPC `transactionSubscribe` request.  Helius delivers full parsed
//! transactions; we diff `preTokenBalances` vs `postTokenBalances` for the
//! tracked owner wallets to identify token buys.
//!
//! # Wallet Re-subscription
//!
//! On reconnect or when the [`SharedWalletList`] changes (checked every 30 s),
//! the stream sends `transactionUnsubscribe` followed by a fresh
//! `transactionSubscribe` with the updated wallet set.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::Value;
use tokio::sync::{RwLock, mpsc};
use tracing::{debug, info, warn};

use crate::pumpfun_stream::{SharedWalletList, WalletTrade};

const MAX_BACKOFF_SECS: u64 = 60;

// ── Public API ──────────────────────────────────────────────────────────────

/// Channels returned by the Helius Enhanced WebSocket stream.
pub struct HeliusStreams {
    /// Real-time wallet trade events detected via token-balance diffing.
    pub wallet_trade_rx: mpsc::Receiver<WalletTrade>,
}

/// Spawn the Helius Enhanced WebSocket stream.
///
/// Subscribes `transactionSubscribe` for all wallets in `wallets`.  Emits one
/// [`WalletTrade`] (action = `"buy"`) for every confirmed transaction where a
/// tracked wallet's token balance increases.
///
/// The spawned task reconnects with exponential backoff (1 s → 60 s) on any
/// connection or protocol error.  The `wallets` list is checked every 30 s and
/// triggers a re-subscribe when it changes.
///
/// Returns immediately — the WebSocket runs in a background `tokio::task`.
pub fn spawn_helius_stream(api_key: String, wallets: SharedWalletList) -> HeliusStreams {
    let (trade_tx, trade_rx) = mpsc::channel::<WalletTrade>(500);

    tokio::spawn(async move {
        let mut backoff_secs = 1u64;

        loop {
            match connect_and_stream(&api_key, &wallets, &trade_tx).await {
                Ok(()) => {
                    info!("helius: connection closed, reconnecting…");
                    backoff_secs = 1;
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        backoff_secs,
                        "helius: connection error, reconnecting"
                    );
                    backoff_secs = (backoff_secs * 2).min(MAX_BACKOFF_SECS);
                }
            }

            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        }
    });

    HeliusStreams {
        wallet_trade_rx: trade_rx,
    }
}

// ── Internal connection loop ─────────────────────────────────────────────────

/// Connect to Helius Enhanced WS and stream events until the connection drops.
///
/// Returns `Ok(())` on clean close, `Err` on protocol or I/O error.
async fn connect_and_stream(
    api_key: &str,
    wallets: &SharedWalletList,
    trade_tx: &mpsc::Sender<WalletTrade>,
) -> anyhow::Result<()> {
    use futures::sink::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let url = format!("wss://mainnet.helius-rpc.com/?api-key={api_key}");
    info!("helius: connecting to enhanced WS");

    let (ws_stream, _response) = tokio_tungstenite::connect_async(&url).await?;
    let (mut write, mut read) = ws_stream.split();

    // Read current wallet list and subscribe
    let wallet_snapshot: Vec<String> = wallets.read().await.clone();
    let mut last_wallet_count = wallet_snapshot.len();
    let mut subscription_id: Option<u64> = None;

    if !wallet_snapshot.is_empty() {
        let sub_msg = build_subscribe_msg(&wallet_snapshot);
        write.send(Message::Text(sub_msg.into())).await?;
        info!(
            wallets = wallet_snapshot.len(),
            "helius: sent transactionSubscribe for copy wallets"
        );
    }

    // Build a fast lookup set for the tracked wallets
    let wallet_set: Arc<RwLock<std::collections::HashSet<String>>> =
        Arc::new(RwLock::new(wallet_snapshot.into_iter().collect()));
    let wallet_set_clone = wallet_set.clone();

    let mut last_wallet_check = std::time::Instant::now();

    while let Some(msg) = read.next().await {
        let msg = msg?;

        let text = match msg {
            Message::Text(t) => t,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => {
                info!("helius: server sent close frame");
                break;
            }
            _ => continue,
        };

        // Parse as generic JSON — Helius messages share `jsonrpc: "2.0"` envelope
        let Ok(json) = serde_json::from_str::<Value>(&text) else {
            debug!("helius: failed to parse message as JSON, skipping");
            continue;
        };

        // Capture subscription ID from the acknowledgement response
        // {"jsonrpc":"2.0","result":<subscription_id>,"id":1}
        if subscription_id.is_none() {
            if let Some(result) = json.get("result") {
                if let Some(id) = result.as_u64() {
                    subscription_id = Some(id);
                    info!(
                        subscription_id = id,
                        "helius: transaction subscription confirmed"
                    );
                    continue;
                }
            }
        }

        // Handle transactionNotification
        // {"jsonrpc":"2.0","method":"transactionNotification","params":{"result":{...},...}}
        let Some(method) = json.get("method").and_then(|m| m.as_str()) else {
            continue;
        };
        if method != "transactionNotification" {
            continue;
        }

        let Some(params) = json.get("params") else {
            continue;
        };
        let Some(result) = params.get("result") else {
            continue;
        };

        let signature = result
            .get("signature")
            .and_then(|s| s.as_str())
            .unwrap_or("unknown");

        let Some(transaction) = result.get("transaction") else {
            continue;
        };
        let Some(meta) = transaction.get("meta") else {
            continue;
        };

        // Extract pre/post token balance arrays
        let pre = meta
            .get("preTokenBalances")
            .and_then(|v| v.as_array())
            .map(|a| a.as_slice())
            .unwrap_or(&[]);
        let post = meta
            .get("postTokenBalances")
            .and_then(|v| v.as_array())
            .map(|a| a.as_slice())
            .unwrap_or(&[]);

        if pre.is_empty() && post.is_empty() {
            continue;
        }

        // Snapshot current tracked wallets for this message
        let tracked = wallet_set_clone.read().await;

        // Build a map: (owner, mint) → pre_amount
        let mut pre_map: std::collections::HashMap<(String, String), f64> =
            std::collections::HashMap::new();
        for entry in pre {
            if let (Some(owner), Some(mint), Some(amount)) = (
                entry.get("owner").and_then(|v| v.as_str()),
                entry.get("mint").and_then(|v| v.as_str()),
                token_balance_amount(entry),
            ) {
                pre_map.insert((owner.to_string(), mint.to_string()), amount);
            }
        }

        let ts = chrono::Utc::now().timestamp();

        // For each post entry owned by a tracked wallet, check if balance increased
        for entry in post {
            let Some(owner) = entry.get("owner").and_then(|v| v.as_str()) else {
                continue;
            };
            if !tracked.contains(owner) {
                continue;
            }
            let Some(mint) = entry.get("mint").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(post_amount) = token_balance_amount(entry) else {
                continue;
            };

            let pre_amount = pre_map
                .get(&(owner.to_string(), mint.to_string()))
                .copied()
                .unwrap_or(0.0);

            // Balance increased → it's a buy
            if post_amount <= pre_amount {
                continue;
            }

            let token_amount = post_amount - pre_amount;
            let symbol = entry
                .get("uiTokenAmount")
                .and_then(|u| u.get("symbol"))
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string();

            let trade = WalletTrade {
                wallet: owner.to_string(),
                mint: mint.to_string(),
                action: "buy".to_string(),
                sol_amount: 0.0, // Helius token-balance events don't carry SOL amount directly
                token_amount,
                symbol,
                received_at: ts,
            };

            info!(
                wallet = &owner[..8.min(owner.len())],
                mint = &mint[..8.min(mint.len())],
                sig = &signature[..8.min(signature.len())],
                "helius: SMART MONEY bought token"
            );

            if trade_tx.try_send(trade).is_err() {
                warn!("helius: wallet trade channel full, dropping event");
            }
        }

        drop(tracked);

        // Periodically re-subscribe if wallet list changed
        if last_wallet_check.elapsed() > Duration::from_secs(30) {
            last_wallet_check = std::time::Instant::now();

            let current_wallets: Vec<String> = wallets.read().await.clone();
            if current_wallets.len() != last_wallet_count {
                // Unsubscribe existing subscription
                if let Some(id) = subscription_id {
                    let unsub_msg = format!(
                        r#"{{"jsonrpc":"2.0","id":2,"method":"transactionUnsubscribe","params":[{id}]}}"#
                    );
                    let _ = write.send(Message::Text(unsub_msg.into())).await;
                    subscription_id = None;
                }

                // Re-subscribe with new wallet list
                if !current_wallets.is_empty() {
                    let sub_msg = build_subscribe_msg(&current_wallets);
                    let _ = write.send(Message::Text(sub_msg.into())).await;
                    info!(
                        wallets = current_wallets.len(),
                        "helius: re-subscribed with updated wallet list"
                    );
                }

                // Update local lookup set
                let mut ws = wallet_set.write().await;
                *ws = current_wallets.iter().cloned().collect();
                drop(ws);

                last_wallet_count = current_wallets.len();
            }
        }
    }

    Ok(())
}

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Build the JSON-RPC `transactionSubscribe` message for the given wallet list.
fn build_subscribe_msg(wallets: &[String]) -> String {
    let account_include: Vec<String> = wallets.iter().map(|w| format!("\"{}\"", w)).collect();
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"transactionSubscribe","params":[{{"accountInclude":[{accounts}]}},{{"commitment":"confirmed","encoding":"jsonParsed","transactionDetails":"full","maxSupportedTransactionVersion":0}}]}}"#,
        accounts = account_include.join(",")
    )
}

/// Extract the UI token amount (as f64) from a token-balance entry.
///
/// Helius places the human-readable amount in `uiTokenAmount.uiAmountString`
/// with `uiAmount` as a convenience float.  We prefer `uiAmountString` for
/// precision and fall back to `uiAmount`.
fn token_balance_amount(entry: &Value) -> Option<f64> {
    let ui = entry.get("uiTokenAmount")?;

    // Prefer the string form (exact) over the float form (may be rounded)
    if let Some(s) = ui.get("uiAmountString").and_then(|v| v.as_str()) {
        if let Ok(parsed) = s.parse::<f64>() {
            return Some(parsed);
        }
    }

    ui.get("uiAmount").and_then(|v| v.as_f64())
}
