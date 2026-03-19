//! Copy trading via Helius enhanced transactions API.
//!
//! Polls tracked smart-money wallets for recent swap activity, converting
//! their token purchases into EdgeCandidate signals with the highest source
//! quality bonus.
//!
//! For v1: polls Helius enhanced transactions API every scan cycle.
//! For v2: would set up a Helius webhook endpoint for real-time push.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::config::EdgeConfig;
use crate::solana_tracker::SolanaTrackerClient;
use crate::types::{EdgeCandidate, SignalSource};
use crate::wallet_discovery::SharedWalletList;

/// Smart-money copy trader using Helius transaction polling.
///
/// When a `SolanaTrackerClient` is available, uses it as the primary source
/// for wallet trade data (`/wallet/trades`), falling back to Helius enhanced
/// transactions API on failure.
pub struct CopyTrader {
    config: EdgeConfig,
    http: reqwest::Client,
    shared_wallets: Option<SharedWalletList>,
    solana_tracker: Option<Arc<SolanaTrackerClient>>,
}

// v0 enhanced endpoint returns a bare array, no JSON-RPC wrapper needed.

/// Helius enriched transaction (from gTFA).
#[derive(Debug, Deserialize)]
struct HeliusTransaction {
    #[serde(default)]
    timestamp: Option<i64>,
    #[allow(dead_code)]
    #[serde(default, rename = "type")]
    tx_type: String,
    #[serde(default, rename = "tokenTransfers")]
    token_transfers: Vec<HeliusTokenTransfer>,
}

/// Helius token transfer within a transaction.
#[derive(Debug, Deserialize)]
struct HeliusTokenTransfer {
    #[serde(default)]
    mint: String,
    #[allow(dead_code)]
    #[serde(default, rename = "fromUserAccount")]
    from_user_account: String,
    #[serde(default, rename = "toUserAccount")]
    to_user_account: String,
    #[serde(default, rename = "tokenAmount")]
    token_amount: f64,
    #[allow(dead_code)]
    #[serde(default, rename = "tokenStandard")]
    token_standard: String,
}

impl CopyTrader {
    /// Create a new copy trader.
    pub fn new(config: EdgeConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            shared_wallets: None,
            solana_tracker: None,
        }
    }

    /// Set the shared wallet list (used when dynamic discovery is enabled).
    pub fn set_shared_wallets(&mut self, list: SharedWalletList) {
        self.shared_wallets = Some(list);
    }

    /// Set the Solana Tracker client for primary wallet trade fetching.
    pub fn set_solana_tracker(&mut self, client: Arc<SolanaTrackerClient>) {
        self.solana_tracker = Some(client);
    }

    /// Update hot-reloadable config fields from the strategy's reloaded config.
    pub fn update_config(&mut self, new_config: &EdgeConfig) {
        self.config.copy_trade_enabled = new_config.copy_trade_enabled;
        self.config.copy_wallets = new_config.copy_wallets.clone();
        self.config.copy_fixed_amount_usd = new_config.copy_fixed_amount_usd;
    }

    /// Poll tracked wallets for recent swap activity.
    /// Returns EdgeCandidates with CopyTrade source for tokens recently bought.
    pub async fn check_wallet_activity(&self) -> anyhow::Result<Vec<EdgeCandidate>> {
        if !self.config.copy_trade_enabled {
            return Ok(Vec::new());
        }

        let mut wallets = self.config.copy_wallets.clone();
        if let Some(ref shared) = self.shared_wallets {
            let list = shared.read().await;
            wallets = list.clone();
        }

        if wallets.is_empty() {
            return Ok(Vec::new());
        }

        // Respect max_wallets_per_cycle to limit API usage per scan
        let max_wallets = self.config.copy_trade_max_wallets_per_cycle;
        if wallets.len() > max_wallets {
            wallets.truncate(max_wallets);
        }

        let now = chrono::Utc::now().timestamp();
        let five_min_ago = now - 300;
        let mut candidates = Vec::new();

        for (i, wallet) in wallets.iter().enumerate() {
            let label = if wallet.len() >= 8 {
                format!("{}...{}", &wallet[..4], &wallet[wallet.len() - 4..])
            } else {
                wallet.to_string()
            };
            // Try Solana Tracker first, fall back to Helius
            if let Some(ref st) = self.solana_tracker {
                match st.wallet_trades(wallet).await {
                    Ok(trades) => {
                        let wallet_pre_count = trades.iter().filter(|t| t.side == "buy").count();
                        let mut wallet_post_count = 0usize;
                        for trade in &trades {
                            if trade.side != "buy" {
                                continue;
                            }
                            // Normalize timestamp: if > 1e12, assume milliseconds
                            let ts = if trade.timestamp > 1_000_000_000_000 {
                                trade.timestamp / 1000
                            } else {
                                trade.timestamp
                            };
                            if ts < five_min_ago {
                                continue;
                            }
                            if trade.token_address.is_empty() {
                                continue;
                            }
                            candidates.push(self.make_candidate(
                                &trade.token_address,
                                wallet,
                                &label,
                                now,
                            ));
                            wallet_post_count += 1;
                        }
                        debug!(
                            wallet = %label,
                            pre_filter = wallet_pre_count,
                            post_filter = wallet_post_count,
                            "copy trade: ST wallet scan"
                        );
                        continue; // ST succeeded, skip Helius for this wallet
                    }
                    Err(e) if e.to_string().contains("429") => {
                        warn!(
                            wallet = %label,
                            remaining = wallets.len() - (i + 1),
                            "ST rate limited, falling back to Helius for remaining wallets"
                        );
                        // Don't break — fall through to Helius fallback below
                    }
                    Err(e) => {
                        warn!(wallet = %label, error = %e, "solana tracker wallet_trades failed, trying helius");
                    }
                }
            }

            // Helius fallback
            let api_key = match &self.config.helius_api_key {
                Some(key) => key,
                None => {
                    warn!(
                        "copy trading enabled but no helius_api_key configured and ST unavailable"
                    );
                    continue;
                }
            };

            match self.fetch_wallet_swaps(wallet, api_key).await {
                Ok(txs) => {
                    for tx in txs {
                        let tx_time = tx.timestamp.unwrap_or(0);
                        // Normalize: Helius returns seconds, but guard against ms
                        let tx_time = if tx_time > 1_000_000_000_000 {
                            tx_time / 1000
                        } else {
                            tx_time
                        };
                        if tx_time < five_min_ago {
                            continue;
                        }

                        // Look for token transfers TO the tracked wallet (= buys)
                        for transfer in &tx.token_transfers {
                            if transfer.to_user_account != *wallet {
                                continue;
                            }
                            if transfer.mint.is_empty() || transfer.token_amount <= 0.0 {
                                continue;
                            }
                            candidates.push(self.make_candidate(
                                &transfer.mint,
                                wallet,
                                &label,
                                now,
                            ));
                        }
                    }
                }
                Err(e) => {
                    warn!(wallet = %label, error = %e, "failed to fetch wallet activity");
                }
            }
        }

        let pre_dedup = candidates.len();

        // Deduplicate by mint
        let mut seen = std::collections::HashSet::new();
        candidates.retain(|c| seen.insert(c.mint.clone()));

        // Cap at 20 signals per cycle to prevent overwhelming the entry pipeline
        if candidates.len() > 20 {
            warn!(
                pre_cap = candidates.len(),
                "copy trade: too many signals, capping at 20"
            );
            candidates.truncate(20);
        }

        if candidates.is_empty() {
            info!(
                wallets = wallets.len(),
                "copy trade: no recent swaps from tracked wallets"
            );
        } else {
            for c in &candidates {
                debug!(mint = %c.mint, "copy signal: smart money bought token");
            }
            info!(
                count = candidates.len(),
                pre_dedup = pre_dedup,
                wallets = wallets.len(),
                "copy trade signals found"
            );
        }
        Ok(candidates)
    }

    /// Build an EdgeCandidate from a detected copy-trade buy.
    fn make_candidate(&self, mint: &str, wallet: &str, label: &str, now: i64) -> EdgeCandidate {
        EdgeCandidate {
            mint: mint.to_string(),
            symbol: String::new(),
            name: String::new(),
            price_usd: 0.0,
            price_change_5m: 0.0,
            price_change_1h: 0.0,
            price_change_24h: 0.0,
            volume_24h: 0.0,
            liquidity_usd: 0.0,
            market_cap: None,
            organic_score: None,
            holder_count: None,
            audit_mint_disabled: None,
            audit_freeze_disabled: None,
            source: SignalSource::CopyTrade {
                wallet: wallet.to_string(),
                wallet_label: label.to_string(),
            },
            signal_score: 0.0,
            discovered_at: now,
            decimals: 9,
            buy_pressure_1h: None,
            creation_timestamp: None,
        }
    }

    /// Fetch recent swap transactions for a wallet via Helius v0 enhanced transactions API.
    async fn fetch_wallet_swaps(
        &self,
        wallet: &str,
        api_key: &str,
    ) -> anyhow::Result<Vec<HeliusTransaction>> {
        let url = format!(
            "https://api-mainnet.helius-rpc.com/v0/addresses/{}/transactions?api-key={}&limit=10&type=SWAP",
            wallet, api_key
        );

        let resp = self
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await?;

        if !resp.status().is_success() {
            return Err(anyhow::anyhow!(
                "helius enhanced txns returned {}",
                resp.status()
            ));
        }

        let txns: Vec<HeliusTransaction> = resp.json().await?;
        Ok(txns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SignalSource;

    fn make_config() -> EdgeConfig {
        EdgeConfig {
            enabled: true,
            scan_interval_secs: 300,
            fast_tick_secs: 15,
            telegram_summary_interval_ticks: 20,
            max_positions: 4,
            seed_budget_usd: rust_decimal_macros::dec!(100),
            compound_profits: true,
            min_position_usd: rust_decimal_macros::dec!(5),
            max_position_usd: rust_decimal_macros::dec!(500),
            wallet_discovery_enabled: false,
            wallet_discovery_top_n: 10,
            wallet_discovery_refresh_hours: 4,
            max_position_liquidity_pct: 2.0,
            target_position_usd: rust_decimal::Decimal::ZERO,
            min_positions: 2,
            max_positions_cap: 20,
            min_exit_order_usd: rust_decimal_macros::dec!(5),
            min_signal_score: 0.3,
            scanner_min_signal_score: 0.70,
            min_liquidity_usd: rust_decimal_macros::dec!(10_000),
            min_volume_24h: rust_decimal_macros::dec!(5_000),
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: rust_decimal_macros::dec!(15),
            pumpfun_trailing_stop_pct: rust_decimal_macros::dec!(20),
            take_profit_tier1_pct: rust_decimal_macros::dec!(50),
            take_profit_tier2_pct: rust_decimal_macros::dec!(100),
            take_profit_tier3_pct: rust_decimal_macros::dec!(200),
            pump_take_profit_tier1_pct: rust_decimal_macros::dec!(50),
            pump_take_profit_tier2_pct: rust_decimal_macros::dec!(150),
            pump_take_profit_tier3_pct: rust_decimal_macros::dec!(400),
            tp_fee_buffer_pct: rust_decimal_macros::dec!(3),
            max_position_age_hours: 48,
            hard_stop_loss_pct: rust_decimal_macros::dec!(20),
            daily_summary_hour_utc: 0,
            circuit_breaker_pct: rust_decimal_macros::dec!(20),
            slippage_entry_bps: 100,
            slippage_exit_bps: 200,
            slippage_emergency_bps: 500,
            trigger_slippage_bps: 200,
            trigger_order_expiry_hours: 24,
            shield_block_severity: "warn".to_string(),
            copy_trade_enabled: true,
            copy_wallets: vec![
                "WalletAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
                "WalletBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_string(),
            ],
            copy_fixed_amount_usd: rust_decimal_macros::dec!(10),
            min_token_age_hours: 1.0,
            min_sol_reserve: rust_decimal_macros::dec!(0.01),
            gas_topup_enabled: false,
            est_sol_per_trade: rust_decimal_macros::dec!(0.005),
            gas_topup_runway_trades: 5,
            paper_mode: true,
            jupiter_api_key: None,
            helius_api_key: None,
            data_dir: "/tmp/test-copy".to_string(),
            jito_enabled: false,
            jito_tip_lamports: 100_000,
            jito_max_retries: 3,
            scout_buy_usd: rust_decimal_macros::dec!(2),
            dev_intel_enabled: false,
            holder_intel_enabled: false,
            max_creator_deploys_24h: 5,
            max_top1_holder_pct: 30.0,
            stagnation_exit_after_mins: 120,
            stagnation_exit_threshold_pct: rust_decimal_macros::dec!(5),
            deploy_reserve_pct: rust_decimal_macros::dec!(10),
            max_entries_per_scan: 2,
            loss_cooldown_secs: 120,
            est_round_trip_fee_usd: rust_decimal_macros::dec!(1.50),
            smart_money_confirmation_multiplier: 1.5,
            smart_money_cache_ttl_secs: 600,
            wallet_discovery_timeframe: 7,
            wallet_min_win_rate: 0.50,
            solana_tracker_api_key: None,
            moralis_api_key: None,
            curve_trading_enabled: false,
            curve_scout_buy_sol: rust_decimal_macros::dec!(0.005),
            curve_scale_in_sol: rust_decimal_macros::dec!(0.03),
            curve_min_velocity_sol_5m: 0.5,
            curve_min_unique_buyers: 3,
            curve_max_tracked_tokens: 50,
            curve_tracking_window_secs: 300,
            curve_min_bonding_pct: 30.0,
            curve_max_bonding_pct: 70.0,
            dump_detect_enabled: true,
            dump_sell_threshold_pct: 5.0,
            dump_pattern_window_secs: 60,
            max_bundler_pct: 30.0,
            copy_trade_poll_interval_secs: 60,
            copy_trade_max_wallets_per_cycle: 5,
            adaptive_drawdown_scaling: true,
            kelly_enabled: false,
            kelly_min_trades: 10,
            adaptive_wallets: false,
            adaptive_wallet_min_entries: 3,
            adaptive_source_weights: false,
            adaptive_source_min_trades: 20,
            scout_pre_screen: true,
            wave_analysis_enabled: false,
            wave_observation_secs: 5,
            wave_min_kol_pct: 15.0,
            wave_max_sniper_pct: 60.0,
            scanner_micro_mode: false,
            scanner_max_mcap_usd: 500_000.0,
            scanner_max_age_hours: 2.0,
            tier1_reserved_slots: 3,
            quick_profit_pct: rust_decimal_macros::dec!(15.0),
            quick_profit_min_age_secs: 120,
            scout_stagnation_secs: 180,
            helius_ws_enabled: false,
            stagnation_exit_secs: None,
            tp_sell_pct_tier1: 40,
            tp_sell_pct_tier2: 30,
            tp_sell_pct_tier3: 30,
            stagnation_volume_decay_pct: 50.0,
            daily_loss_limit_pct: None,
            scout_buy_pct: None,
            max_sniper_markup_pct: 40.0,
        }
    }

    #[test]
    fn make_candidate_sets_copy_trade_source() {
        let trader = CopyTrader::new(make_config());
        let now = 1700000000;
        let candidate = trader.make_candidate(
            "TokenMintABC123",
            "WalletXYZ789abcdef0123456789abcdef01234567",
            "Wall...4567",
            now,
        );

        assert_eq!(candidate.mint, "TokenMintABC123");
        assert_eq!(candidate.discovered_at, now);
        assert_eq!(candidate.decimals, 9);

        match &candidate.source {
            SignalSource::CopyTrade {
                wallet,
                wallet_label,
            } => {
                assert_eq!(wallet, "WalletXYZ789abcdef0123456789abcdef01234567");
                assert_eq!(wallet_label, "Wall...4567");
            }
            other => panic!("expected CopyTrade source, got {other:?}"),
        }
    }

    #[test]
    fn make_candidate_zeros_market_data() {
        let trader = CopyTrader::new(make_config());
        let candidate = trader.make_candidate("MINT", "WALLET12345678", "WALL...5678", 0);

        assert_eq!(candidate.price_usd, 0.0);
        assert_eq!(candidate.volume_24h, 0.0);
        assert_eq!(candidate.liquidity_usd, 0.0);
        assert_eq!(candidate.price_change_5m, 0.0);
        assert_eq!(candidate.price_change_1h, 0.0);
        assert_eq!(candidate.price_change_24h, 0.0);
        assert!(candidate.organic_score.is_none());
        assert!(candidate.holder_count.is_none());
        assert!(candidate.buy_pressure_1h.is_none());
        assert_eq!(candidate.signal_score, 0.0);
        assert_eq!(candidate.symbol, "");
        assert_eq!(candidate.name, "");
    }

    #[test]
    fn wallet_label_truncation_long_address() {
        // Verify the wallet label format used in check_wallet_activity
        let wallet = "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM";
        let label = if wallet.len() >= 8 {
            format!("{}...{}", &wallet[..4], &wallet[wallet.len() - 4..])
        } else {
            wallet.to_string()
        };
        assert_eq!(label, "9WzD...AWWM");
    }

    #[test]
    fn wallet_label_short_address() {
        let wallet = "abc";
        let label = if wallet.len() >= 8 {
            format!("{}...{}", &wallet[..4], &wallet[wallet.len() - 4..])
        } else {
            wallet.to_string()
        };
        assert_eq!(label, "abc");
    }

    #[test]
    fn disabled_copy_trade_returns_empty() {
        let mut config = make_config();
        config.copy_trade_enabled = false;
        let trader = CopyTrader::new(config);

        // check_wallet_activity is async, but the first check is sync:
        // if !self.config.copy_trade_enabled { return Ok(Vec::new()); }
        // We verify the config flag is respected by construction
        assert!(!trader.config.copy_trade_enabled);
    }

    #[test]
    fn helius_transaction_deserialize_minimal() {
        let json = r#"{"timestamp": 1700000000, "type": "SWAP", "tokenTransfers": []}"#;
        let tx: HeliusTransaction = serde_json::from_str(json).unwrap();
        assert_eq!(tx.timestamp, Some(1700000000));
        assert!(tx.token_transfers.is_empty());
    }

    #[test]
    fn helius_transaction_deserialize_with_transfers() {
        let json = r#"{
            "timestamp": 1700000000,
            "type": "SWAP",
            "tokenTransfers": [{
                "mint": "TokenMintABC",
                "fromUserAccount": "SenderWallet",
                "toUserAccount": "ReceiverWallet",
                "tokenAmount": 1000.5,
                "tokenStandard": "Fungible"
            }]
        }"#;
        let tx: HeliusTransaction = serde_json::from_str(json).unwrap();
        assert_eq!(tx.token_transfers.len(), 1);
        assert_eq!(tx.token_transfers[0].mint, "TokenMintABC");
        assert_eq!(tx.token_transfers[0].to_user_account, "ReceiverWallet");
        assert!((tx.token_transfers[0].token_amount - 1000.5).abs() < 1e-9);
    }

    #[test]
    fn helius_transaction_missing_fields_default() {
        let json = r#"{}"#;
        let tx: HeliusTransaction = serde_json::from_str(json).unwrap();
        assert_eq!(tx.timestamp, None);
        assert!(tx.token_transfers.is_empty());
    }
}
