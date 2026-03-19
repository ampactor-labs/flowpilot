//! Reconciliation: config reload, balance sync, trigger order recovery, gas management.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tracing::{debug, error, info, warn};

use flowpilot_core::types::Alert;
use solana_sdk::pubkey::Pubkey;

use crate::types::{SwapOrder, TriggerOrderStatus, USDC_MINT, WSOL_MINT};

use super::EdgeStrategy;

impl EdgeStrategy {
    /// Check if the config file has been modified and apply hot-reloadable fields.
    ///
    /// Only fields that are safe to change at runtime are applied:
    /// - copy_wallets, copy_trade_enabled, copy_fixed_amount_usd
    /// - min_signal_score, trailing_stop_pct, pumpfun_trailing_stop_pct
    /// - hard_stop_loss_pct, take_profit_tier1/2/3_pct
    /// - stagnation_exit_after_mins, stagnation_exit_threshold_pct
    /// - quick_profit_pct, quick_profit_min_age_secs, scout_stagnation_secs
    /// - max_position_age_hours, max_entries_per_scan
    /// - slippage_entry_bps, slippage_exit_bps, slippage_emergency_bps
    /// - min_liquidity_usd, min_volume_24h, min_price_change_1h
    /// - scout_pre_screen
    ///
    /// NOT reloaded (require restart): paper_mode, seed_budget_usd, data_dir,
    /// API keys, scan_interval_secs, fast_tick_secs.
    pub(super) async fn check_config_reload(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        let Ok(metadata) = tokio::fs::metadata(&path).await else {
            return;
        };
        let Ok(modified) = metadata.modified() else {
            return;
        };

        if self.config_last_modified == Some(modified) {
            return;
        }
        self.config_last_modified = Some(modified);

        // Read and parse the config file (with env interpolation)
        let new_edge = match flowpilot_core::config::AppConfig::load(&path) {
            Ok(app_config) => match app_config.edge {
                Some(edge) => edge,
                None => {
                    warn!("config hot-reload: no [edge] section in config");
                    return;
                }
            },
            Err(e) => {
                warn!(
                    error = %e,
                    path = %path.display(),
                    "config hot-reload: failed to parse config"
                );
                return;
            }
        };

        // Collect changes for logging
        let mut changes = Vec::new();

        // ── Copy trading ──
        if self.config.copy_trade_enabled != new_edge.copy_trade_enabled {
            changes.push(format!(
                "copy_trade_enabled: {} -> {}",
                self.config.copy_trade_enabled, new_edge.copy_trade_enabled
            ));
            self.config.copy_trade_enabled = new_edge.copy_trade_enabled;
        }
        if self.config.copy_wallets != new_edge.copy_wallets {
            changes.push(format!(
                "copy_wallets: {} -> {} wallets",
                self.config.copy_wallets.len(),
                new_edge.copy_wallets.len()
            ));
            self.config.copy_wallets = new_edge.copy_wallets.clone();
        }
        if self.config.copy_fixed_amount_usd != new_edge.copy_fixed_amount_usd {
            changes.push(format!(
                "copy_fixed_amount_usd: {} -> {}",
                self.config.copy_fixed_amount_usd, new_edge.copy_fixed_amount_usd
            ));
            self.config.copy_fixed_amount_usd = new_edge.copy_fixed_amount_usd;
        }

        // ── Signal quality ──
        if (self.config.min_signal_score - new_edge.min_signal_score).abs() > f64::EPSILON {
            changes.push(format!(
                "min_signal_score: {} -> {}",
                self.config.min_signal_score, new_edge.min_signal_score
            ));
            self.config.min_signal_score = new_edge.min_signal_score;
        }
        if (self.config.scanner_min_signal_score - new_edge.scanner_min_signal_score).abs()
            > f64::EPSILON
        {
            changes.push(format!(
                "scanner_min_signal_score: {} -> {}",
                self.config.scanner_min_signal_score, new_edge.scanner_min_signal_score
            ));
            self.config.scanner_min_signal_score = new_edge.scanner_min_signal_score;
        }
        if (self.config.min_liquidity_usd - new_edge.min_liquidity_usd).abs() > f64::EPSILON {
            changes.push(format!(
                "min_liquidity_usd: {} -> {}",
                self.config.min_liquidity_usd, new_edge.min_liquidity_usd
            ));
            self.config.min_liquidity_usd = new_edge.min_liquidity_usd;
        }
        if (self.config.min_volume_24h - new_edge.min_volume_24h).abs() > f64::EPSILON {
            changes.push(format!(
                "min_volume_24h: {} -> {}",
                self.config.min_volume_24h, new_edge.min_volume_24h
            ));
            self.config.min_volume_24h = new_edge.min_volume_24h;
        }
        if (self.config.min_price_change_1h - new_edge.min_price_change_1h).abs() > f64::EPSILON {
            changes.push(format!(
                "min_price_change_1h: {} -> {}",
                self.config.min_price_change_1h, new_edge.min_price_change_1h
            ));
            self.config.min_price_change_1h = new_edge.min_price_change_1h;
        }

        // ── Exit strategy ──
        if self.config.trailing_stop_pct != new_edge.trailing_stop_pct {
            changes.push(format!(
                "trailing_stop_pct: {}% -> {}%",
                self.config.trailing_stop_pct, new_edge.trailing_stop_pct
            ));
            self.config.trailing_stop_pct = new_edge.trailing_stop_pct;
        }
        if self.config.pumpfun_trailing_stop_pct != new_edge.pumpfun_trailing_stop_pct {
            changes.push(format!(
                "pumpfun_trailing_stop_pct: {}% -> {}%",
                self.config.pumpfun_trailing_stop_pct, new_edge.pumpfun_trailing_stop_pct
            ));
            self.config.pumpfun_trailing_stop_pct = new_edge.pumpfun_trailing_stop_pct;
        }
        if self.config.hard_stop_loss_pct != new_edge.hard_stop_loss_pct {
            changes.push(format!(
                "hard_stop_loss_pct: {}% -> {}%",
                self.config.hard_stop_loss_pct, new_edge.hard_stop_loss_pct
            ));
            self.config.hard_stop_loss_pct = new_edge.hard_stop_loss_pct;
        }
        if self.config.take_profit_tier1_pct != new_edge.take_profit_tier1_pct {
            changes.push(format!(
                "take_profit_tier1_pct: {}% -> {}%",
                self.config.take_profit_tier1_pct, new_edge.take_profit_tier1_pct
            ));
            self.config.take_profit_tier1_pct = new_edge.take_profit_tier1_pct;
        }
        if self.config.take_profit_tier2_pct != new_edge.take_profit_tier2_pct {
            changes.push(format!(
                "take_profit_tier2_pct: {}% -> {}%",
                self.config.take_profit_tier2_pct, new_edge.take_profit_tier2_pct
            ));
            self.config.take_profit_tier2_pct = new_edge.take_profit_tier2_pct;
        }
        if self.config.take_profit_tier3_pct != new_edge.take_profit_tier3_pct {
            changes.push(format!(
                "take_profit_tier3_pct: {}% -> {}%",
                self.config.take_profit_tier3_pct, new_edge.take_profit_tier3_pct
            ));
            self.config.take_profit_tier3_pct = new_edge.take_profit_tier3_pct;
        }

        // ── Smart exits ──
        if self.config.stagnation_exit_after_mins != new_edge.stagnation_exit_after_mins {
            changes.push(format!(
                "stagnation_exit_after_mins: {} -> {}",
                self.config.stagnation_exit_after_mins, new_edge.stagnation_exit_after_mins
            ));
            self.config.stagnation_exit_after_mins = new_edge.stagnation_exit_after_mins;
        }
        if self.config.stagnation_exit_threshold_pct != new_edge.stagnation_exit_threshold_pct {
            changes.push(format!(
                "stagnation_exit_threshold_pct: {}% -> {}%",
                self.config.stagnation_exit_threshold_pct, new_edge.stagnation_exit_threshold_pct
            ));
            self.config.stagnation_exit_threshold_pct = new_edge.stagnation_exit_threshold_pct;
        }
        if self.config.quick_profit_pct != new_edge.quick_profit_pct {
            info!(
                "♻️  quick_profit_pct: {}% → {}%",
                self.config.quick_profit_pct, new_edge.quick_profit_pct
            );
            self.config.quick_profit_pct = new_edge.quick_profit_pct;
        }
        if self.config.quick_profit_min_age_secs != new_edge.quick_profit_min_age_secs {
            info!(
                "♻️  quick_profit_min_age_secs: {} → {}",
                self.config.quick_profit_min_age_secs, new_edge.quick_profit_min_age_secs
            );
            self.config.quick_profit_min_age_secs = new_edge.quick_profit_min_age_secs;
        }
        if self.config.scout_stagnation_secs != new_edge.scout_stagnation_secs {
            info!(
                "♻️  scout_stagnation_secs: {} → {}",
                self.config.scout_stagnation_secs, new_edge.scout_stagnation_secs
            );
            self.config.scout_stagnation_secs = new_edge.scout_stagnation_secs;
        }
        if self.config.max_position_age_hours != new_edge.max_position_age_hours {
            changes.push(format!(
                "max_position_age_hours: {} -> {}",
                self.config.max_position_age_hours, new_edge.max_position_age_hours
            ));
            self.config.max_position_age_hours = new_edge.max_position_age_hours;
        }

        // ── Capital deployment ──
        if self.config.max_entries_per_scan != new_edge.max_entries_per_scan {
            changes.push(format!(
                "max_entries_per_scan: {} -> {}",
                self.config.max_entries_per_scan, new_edge.max_entries_per_scan
            ));
            self.config.max_entries_per_scan = new_edge.max_entries_per_scan;
        }
        if self.config.deploy_reserve_pct != new_edge.deploy_reserve_pct {
            changes.push(format!(
                "deploy_reserve_pct: {}% -> {}%",
                self.config.deploy_reserve_pct, new_edge.deploy_reserve_pct
            ));
            self.config.deploy_reserve_pct = new_edge.deploy_reserve_pct;
        }

        // ── Fee economics ──
        if self.config.est_round_trip_fee_usd != new_edge.est_round_trip_fee_usd {
            changes.push(format!(
                "est_round_trip_fee_usd: {} -> {}",
                self.config.est_round_trip_fee_usd, new_edge.est_round_trip_fee_usd
            ));
            self.config.est_round_trip_fee_usd = new_edge.est_round_trip_fee_usd;
        }

        // ── Slippage ──
        if self.config.slippage_entry_bps != new_edge.slippage_entry_bps {
            changes.push(format!(
                "slippage_entry_bps: {} -> {}",
                self.config.slippage_entry_bps, new_edge.slippage_entry_bps
            ));
            self.config.slippage_entry_bps = new_edge.slippage_entry_bps;
        }
        if self.config.slippage_exit_bps != new_edge.slippage_exit_bps {
            changes.push(format!(
                "slippage_exit_bps: {} -> {}",
                self.config.slippage_exit_bps, new_edge.slippage_exit_bps
            ));
            self.config.slippage_exit_bps = new_edge.slippage_exit_bps;
        }
        if self.config.slippage_emergency_bps != new_edge.slippage_emergency_bps {
            changes.push(format!(
                "slippage_emergency_bps: {} -> {}",
                self.config.slippage_emergency_bps, new_edge.slippage_emergency_bps
            ));
            self.config.slippage_emergency_bps = new_edge.slippage_emergency_bps;
        }

        // ── Scout hardening ──
        if self.config.scout_pre_screen != new_edge.scout_pre_screen {
            changes.push(format!(
                "scout_pre_screen: {} -> {}",
                self.config.scout_pre_screen, new_edge.scout_pre_screen
            ));
            self.config.scout_pre_screen = new_edge.scout_pre_screen;
        }
        if self.config.max_creator_deploys_24h != new_edge.max_creator_deploys_24h {
            changes.push(format!(
                "max_creator_deploys_24h: {} -> {}",
                self.config.max_creator_deploys_24h, new_edge.max_creator_deploys_24h
            ));
            self.config.max_creator_deploys_24h = new_edge.max_creator_deploys_24h;
        }
        if (self.config.max_top1_holder_pct - new_edge.max_top1_holder_pct).abs() > f64::EPSILON {
            changes.push(format!(
                "max_top1_holder_pct: {} -> {}",
                self.config.max_top1_holder_pct, new_edge.max_top1_holder_pct
            ));
            self.config.max_top1_holder_pct = new_edge.max_top1_holder_pct;
        }

        // ── Adaptive feedback ──
        if self.config.adaptive_wallets != new_edge.adaptive_wallets {
            changes.push(format!(
                "adaptive_wallets: {} -> {}",
                self.config.adaptive_wallets, new_edge.adaptive_wallets
            ));
            self.config.adaptive_wallets = new_edge.adaptive_wallets;
        }
        if self.config.adaptive_wallet_min_entries != new_edge.adaptive_wallet_min_entries {
            changes.push(format!(
                "adaptive_wallet_min_entries: {} -> {}",
                self.config.adaptive_wallet_min_entries, new_edge.adaptive_wallet_min_entries
            ));
            self.config.adaptive_wallet_min_entries = new_edge.adaptive_wallet_min_entries;
        }
        if self.config.adaptive_source_weights != new_edge.adaptive_source_weights {
            changes.push(format!(
                "adaptive_source_weights: {} -> {}",
                self.config.adaptive_source_weights, new_edge.adaptive_source_weights
            ));
            self.config.adaptive_source_weights = new_edge.adaptive_source_weights;
        }
        if self.config.adaptive_source_min_trades != new_edge.adaptive_source_min_trades {
            changes.push(format!(
                "adaptive_source_min_trades: {} -> {}",
                self.config.adaptive_source_min_trades, new_edge.adaptive_source_min_trades
            ));
            self.config.adaptive_source_min_trades = new_edge.adaptive_source_min_trades;
        }

        // ── Wave analysis ──
        if self.config.wave_analysis_enabled != new_edge.wave_analysis_enabled {
            changes.push(format!(
                "wave_analysis_enabled: {} -> {}",
                self.config.wave_analysis_enabled, new_edge.wave_analysis_enabled
            ));
            self.config.wave_analysis_enabled = new_edge.wave_analysis_enabled;
            // Create or drop the wave analyzer based on the new setting
            if self.config.wave_analysis_enabled {
                self.wave_analyzer = Some(self.create_wave_analyzer());
                info!("wave analysis enabled via hot-reload");
            } else {
                if let Some(wa) = self.wave_analyzer.take() {
                    wa.shutdown();
                }
                info!("wave analysis disabled via hot-reload");
            }
        }
        if (self.config.wave_observation_secs as i64 - new_edge.wave_observation_secs as i64).abs()
            > 0
        {
            changes.push(format!(
                "wave_observation_secs: {} -> {}",
                self.config.wave_observation_secs, new_edge.wave_observation_secs
            ));
            self.config.wave_observation_secs = new_edge.wave_observation_secs;
        }
        if (self.config.wave_min_kol_pct - new_edge.wave_min_kol_pct).abs() > f64::EPSILON {
            changes.push(format!(
                "wave_min_kol_pct: {} -> {}",
                self.config.wave_min_kol_pct, new_edge.wave_min_kol_pct
            ));
            self.config.wave_min_kol_pct = new_edge.wave_min_kol_pct;
        }
        if (self.config.wave_max_sniper_pct - new_edge.wave_max_sniper_pct).abs() > f64::EPSILON {
            changes.push(format!(
                "wave_max_sniper_pct: {} -> {}",
                self.config.wave_max_sniper_pct, new_edge.wave_max_sniper_pct
            ));
            self.config.wave_max_sniper_pct = new_edge.wave_max_sniper_pct;
        }

        if changes.is_empty() {
            debug!(path = %path.display(), "config file touched but no hot-reloadable fields changed");
            return;
        }

        info!(
            path = %path.display(),
            changes = changes.len(),
            "config hot-reloaded: {}",
            changes.join(", ")
        );

        // Propagate to sub-components that hold their own config copies
        self.copy_trader.update_config(&self.config);
        self.positions.update_config(&self.config);

        // Notify via Telegram
        self.notify(Alert::info(
            "CONFIG HOT-RELOAD",
            format!("Applied {} changes:\n{}", changes.len(), changes.join("\n")),
        ))
        .await;
    }

    /// Query on-chain USDC balance. Returns None in paper mode or when no RPC
    /// client available. "Could not find account" = ATA doesn't exist = zero balance
    /// (not an error). On other RPC failures, returns previous cached value.
    pub(super) async fn query_usdc_balance(&self) -> Option<Decimal> {
        if self.config.paper_mode {
            return None;
        }
        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return None,
        };
        let usdc_mint: Pubkey = USDC_MINT.parse().ok()?;
        match client.token_balance(pubkey, &usdc_mint).await {
            Ok(raw) => Some(Decimal::from(raw) / Decimal::from(1_000_000u64)),
            Err(e) => {
                let err_str = e.to_string();
                // "could not find account" means the USDC ATA doesn't exist => zero balance
                if err_str.contains("could not find account")
                    || err_str.contains("AccountNotFound")
                    || err_str.contains("account data too short")
                {
                    debug!("USDC ATA not found, treating as zero balance");
                    return Some(Decimal::ZERO);
                }
                warn!(error = %e, "failed to query USDC balance, preserving cached value");
                // Preserve previous cached value on transient RPC errors
                self.cached_usdc_balance
            }
        }
    }

    /// Periodic token balance reconciliation for live mode.
    /// Queries on-chain token balance for each open position and closes phantoms.
    pub(super) async fn reconcile_token_balances_periodic(&mut self) {
        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return,
        };
        let open_mints: Vec<(String, u8)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.mint.clone(), p.token_decimals))
            .collect();

        let mut balances = HashMap::new();
        for (mint_str, _decimals) in &open_mints {
            if let Ok(mint_pk) = mint_str.parse::<Pubkey>() {
                match client.token_balance(pubkey, &mint_pk).await {
                    Ok(raw) => {
                        balances.insert(mint_str.clone(), raw);
                    }
                    Err(e) => {
                        debug!(mint = %mint_str, error = %e, "token balance check failed");
                    }
                }
            }
        }
        if !balances.is_empty() {
            // Snapshot open mints before reconciliation to detect phantom closes
            let before: HashSet<String> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.mint.clone())
                .collect();

            self.positions.reconcile_token_balances(&balances);

            // Add newly-closed phantoms to recently_closed to prevent re-entry
            let after: HashSet<String> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.mint.clone())
                .collect();
            for mint in before.difference(&after) {
                self.mark_recently_closed(mint);
            }
        }
    }

    /// Attempt to sell tokens from stranded positions (closed but tokens still on-chain).
    /// Queries on-chain balance when RPC is available, otherwise falls back to tracked
    /// remaining_tokens amount. Actively sells via Jupiter Ultra on every attempt.
    pub(super) async fn recover_stranded_tokens(&mut self) {
        let stranded: Vec<(String, String, String, Decimal, u8)> = self
            .positions
            .stranded_positions()
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.remaining_tokens,
                    p.token_decimals,
                )
            })
            .collect();

        if stranded.is_empty() {
            return;
        }

        let has_rpc = self.sol_client.is_some() && self.wallet_pubkey.is_some();

        for (id, mint_str, symbol, remaining, decimals) in stranded {
            // Determine sell amount: prefer on-chain query, fall back to tracked amount
            let on_chain_raw = if has_rpc {
                let client = self.sol_client.as_ref().unwrap();
                let pubkey = self.wallet_pubkey.as_ref().unwrap();
                if let Ok(mint_pk) = mint_str.parse::<Pubkey>() {
                    client.token_balance(pubkey, &mint_pk).await.unwrap_or(0)
                } else {
                    continue;
                }
            } else {
                // No RPC: use tracked remaining_tokens converted to raw units
                (remaining * Decimal::from(10u64.pow(decimals as u32)))
                    .to_u64()
                    .unwrap_or(0)
            };

            if on_chain_raw == 0 {
                info!(symbol = %symbol, "RECOVERED: stranded tokens already gone (manual cleanup or airdrop)");
                self.positions
                    .mark_stranded_recovered(&id, Decimal::ZERO, String::new());
                continue;
            }

            // Actively try to sell via Jupiter Ultra
            let order = SwapOrder {
                input_mint: mint_str.clone(),
                output_mint: USDC_MINT.to_string(),
                amount_lamports: on_chain_raw,
                slippage_bps: Some(self.config.slippage_emergency_bps),
                output_decimals: Some(6),
                input_decimals: Some(decimals),
                pool_liquidity_usd: None,
            };
            match self.executor.execute_swap(&order).await {
                Ok(r) => {
                    let usd_received =
                        r.out_amount.parse::<Decimal>().unwrap_or(Decimal::ZERO) / dec!(1_000_000);
                    info!(
                        symbol = %symbol,
                        sig = %r.signature,
                        usd = %usd_received,
                        "RECOVERED stranded tokens via sell"
                    );
                    self.executor.credit_balance(usd_received);
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }
                    self.positions
                        .mark_stranded_recovered(&id, usd_received, r.signature.clone());
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after stranded recovery");
                    }
                }
                Err(e) => {
                    debug!(symbol = %symbol, error = %e, "stranded recovery sell failed, will retry next slow tick");
                }
            }
        }
    }

    /// Close empty SPL token accounts to recover rent SOL.
    ///
    /// After selling all tokens from a position, the ATA remains with 0 balance,
    /// holding ~0.002 SOL in rent. Over many trades this leaks SOL. This method
    /// periodically closes those empty accounts to reclaim the rent.
    ///
    /// Skipped in paper mode (no real ATAs) and when wallet keypair is not available.
    pub(super) async fn cleanup_empty_atas(&mut self) {
        if self.config.paper_mode {
            return;
        }

        let (client, pubkey, keypair) =
            match (&self.sol_client, &self.wallet_pubkey, &self.wallet_keypair) {
                (Some(c), Some(p), Some(k)) => (c, p, k),
                _ => return,
            };

        let usdc_mint = match USDC_MINT.parse::<Pubkey>() {
            Ok(m) => m,
            Err(e) => {
                warn!(error = %e, "failed to parse USDC mint for ATA cleanup");
                return;
            }
        };

        match client
            .close_empty_token_accounts(pubkey, keypair, &usdc_mint)
            .await
        {
            Ok((0, _)) => {
                debug!("no empty token accounts to close");
            }
            Ok((count, sol_recovered)) => {
                info!(
                    closed = count,
                    sol_recovered = format!("{sol_recovered:.6}"),
                    "ATA_CLEANUP: closed empty token accounts, recovered rent SOL"
                );
                if let Some(ref notifier) = self.notifier {
                    let msg = format!(
                        "ATA cleanup: closed {} empty accounts, recovered ~{:.4} SOL",
                        count, sol_recovered
                    );
                    if let Err(e) = notifier
                        .send_alert(Alert {
                            title: "ATA Cleanup".to_string(),
                            strategy: Some("edge".to_string()),
                            message: msg,
                            severity: flowpilot_core::types::AlertSeverity::Info,
                            timestamp: chrono::Utc::now(),
                        })
                        .await
                    {
                        debug!(error = %e, "failed to send ATA cleanup notification");
                    }
                }
            }
            Err(e) => {
                warn!(error = %e, "ATA cleanup failed, will retry next cycle");
            }
        }
    }

    /// Check SOL gas balance. Returns true if sufficient, false if below reserve.
    /// Sends a Telegram alert on first breach (resets when balance recovers).
    pub(crate) async fn check_gas_balance(&mut self) -> bool {
        if self.config.paper_mode {
            return true; // Paper mode doesn't spend real SOL
        }

        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return true, // No RPC configured, assume OK
        };

        let balance = match client.balance_sol(pubkey).await {
            Ok(b) => b,
            Err(e) => {
                warn!(error = %e, "failed to check SOL gas balance, proceeding anyway");
                return true; // Don't block on RPC errors
            }
        };

        let floor = self.config.min_sol_reserve;
        let est_per_trade = self.config.est_sol_per_trade;
        let runway_trades = Decimal::from(self.config.gas_topup_runway_trades);
        let trigger_threshold = (est_per_trade * runway_trades).max(floor);

        if balance >= trigger_threshold {
            // Balance recovered — reset alert flag
            if self.gas_alert_sent {
                info!(%balance, "SOL gas balance recovered above threshold");
                self.gas_alert_sent = false;
            }
            return true;
        }

        // Balance below threshold — attempt dynamic top-up if enabled (max 1 per tick)
        // Session cap: never spend more than 20% of effective budget on gas across all topups.
        // Uses effective_budget (wallet-derived in live) instead of seed_budget (config-only).
        let session_gas_cap = self.positions.effective_budget() * dec!(0.20);
        if self.config.gas_topup_enabled
            && !self.gas_topup_done_this_tick
            && self.session_gas_topup_usd < session_gas_cap
        {
            // Compute how much SOL we need: aim for 4x runway
            let target_sol = est_per_trade * runway_trades * dec!(4);
            let deficit_sol = (target_sol - balance).max(Decimal::ZERO);

            // Get SOL price to compute USD amount
            let sol_price = match self.executor.price(WSOL_MINT).await {
                Ok(p) if p > 0.0 => Decimal::try_from(p).unwrap_or(dec!(100)),
                _ => {
                    warn!("failed to get SOL price for gas topup, using $100 estimate");
                    dec!(100)
                }
            };

            // 3% buffer for slippage, clamped to $1–$20, and capped at 10% of budget per topup.
            // Also clamp to remaining session cap headroom.
            let remaining_cap = session_gas_cap - self.session_gas_topup_usd;
            let max_topup = self.positions.effective_budget() * dec!(0.10);
            let topup_usd = (deficit_sol * sol_price * dec!(1.03))
                .max(dec!(1.0))
                .min(dec!(20.0))
                .min(max_topup)
                .min(remaining_cap);
            let topup_lamports = (topup_usd * dec!(1_000_000)).to_u64().unwrap_or(1_000_000);

            info!(
                amount_usd = %topup_usd,
                deficit_sol = %deficit_sol,
                sol_price = %sol_price,
                "attempting dynamic gas top-up: USDC → wSOL"
            );

            let swap_order = SwapOrder {
                input_mint: USDC_MINT.to_string(),
                output_mint: WSOL_MINT.to_string(),
                amount_lamports: topup_lamports,
                slippage_bps: Some(self.config.slippage_exit_bps),
                output_decimals: Some(9), // SOL has 9 decimals
                input_decimals: None,     // USDC buy side
                pool_liquidity_usd: None,
            };

            match self.executor.execute_swap(&swap_order).await {
                Ok(result) => {
                    self.gas_topup_done_this_tick = true;
                    self.session_gas_topup_usd += topup_usd;
                    // Decrement cached balance to reflect USDC spent on gas
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal - topup_usd).max(Decimal::ZERO);
                    }
                    let raw_out: u64 = result.out_amount.parse().unwrap_or(0);
                    let sol_received = Decimal::from(raw_out) / dec!(1_000_000_000);
                    info!(
                        sol_received = %sol_received,
                        usd_spent = %topup_usd,
                        "gas top-up succeeded"
                    );
                    self.notify(Alert::info(
                        "EDGE GAS TOP-UP",
                        format!(
                            "Swapped ${} USDC → ~{:.4} SOL for gas",
                            topup_usd, sol_received
                        ),
                    ))
                    .await;

                    // Re-check balance after top-up
                    if let Ok(new_balance) = client.balance_sol(pubkey).await
                        && new_balance >= trigger_threshold
                    {
                        self.gas_alert_sent = false;
                        return true;
                    }
                }
                Err(e) => {
                    warn!(error = %e, "gas top-up swap failed");
                }
            }
        }

        if self.session_gas_topup_usd >= session_gas_cap {
            warn!(
                session_total = %self.session_gas_topup_usd,
                cap = %session_gas_cap,
                "gas topup session cap reached — no more auto-topups"
            );
        }

        // Still below threshold after top-up attempt (or top-up disabled)
        if !self.gas_alert_sent {
            warn!(
                %balance,
                threshold = %trigger_threshold,
                "SOL gas balance below threshold — pausing new entries"
            );
            self.notify(Alert::warning(
                "EDGE GAS LOW",
                format!(
                    "SOL balance {:.4} < {:.4} threshold. New entries paused. Send SOL to {}",
                    balance, trigger_threshold, pubkey
                ),
            ))
            .await;
            self.gas_alert_sent = true;
        }
        false
    }

    /// Rebalance SOL gas: swap excess SOL → USDC when balance exceeds the max threshold.
    ///
    /// The low-SOL case (USDC → SOL) is already handled by `check_gas_balance` which runs
    /// on every `scan_and_enter`. This method handles the reverse: when SOL accumulates
    /// from rent recovery, failed exits returning SOL, or manual transfers, it swaps the
    /// excess back to USDC so the capital can be used for trading.
    ///
    /// Thresholds (hardcoded — tuned for typical edge trading):
    /// - target: 0.03 SOL (~6 trades of gas at 0.005 SOL/trade)
    /// - max: 0.05 SOL — anything above this is excess capital
    pub(super) async fn rebalance_gas(&mut self) {
        if self.config.paper_mode {
            return;
        }
        // Don't rebalance SOL→USDC when gas_topup_enabled — the topup system manages
        // SOL levels. Rebalancing would sell SOL, then topup buys it back = wasted fees.
        if self.config.gas_topup_enabled {
            return;
        }

        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return,
        };

        let sol_balance = match client.balance_sol(pubkey).await {
            Ok(b) => b,
            Err(e) => {
                debug!(error = %e, "rebalance_gas: failed to query SOL balance");
                return;
            }
        };

        let target_sol = dec!(0.03);
        let max_sol = dec!(0.05);

        if sol_balance <= max_sol {
            return;
        }

        let excess = sol_balance - target_sol;

        // Don't bother with tiny rebalances (< 0.005 SOL ≈ one trade of gas)
        if excess < dec!(0.005) {
            return;
        }

        // Get SOL price to log USD value
        let sol_price = match self.executor.price(WSOL_MINT).await {
            Ok(p) if p > 0.0 => Decimal::try_from(p).unwrap_or(dec!(100)),
            _ => {
                warn!("rebalance_gas: failed to get SOL price, skipping");
                return;
            }
        };

        let excess_usd = excess * sol_price;
        let excess_lamports = (excess * dec!(1_000_000_000)).to_u64().unwrap_or(0);
        if excess_lamports == 0 {
            return;
        }

        info!(
            sol_balance = %sol_balance,
            excess_sol = %excess,
            excess_usd = %excess_usd,
            "rebalancing excess SOL → USDC"
        );

        let swap_order = SwapOrder {
            input_mint: WSOL_MINT.to_string(),
            output_mint: USDC_MINT.to_string(),
            amount_lamports: excess_lamports,
            slippage_bps: Some(self.config.slippage_exit_bps),
            output_decimals: Some(6), // USDC has 6 decimals
            input_decimals: Some(9),  // SOL has 9 decimals
            pool_liquidity_usd: None,
        };

        match self.executor.execute_swap(&swap_order).await {
            Ok(result) => {
                let raw_out: u64 = result.out_amount.parse().unwrap_or(0);
                let usdc_received = Decimal::from(raw_out) / dec!(1_000_000);
                // Credit the cached USDC balance so budget tracker stays accurate
                if let Some(ref mut bal) = self.cached_usdc_balance {
                    *bal += usdc_received;
                }
                info!(
                    excess_sol = %excess,
                    usdc_received = %usdc_received,
                    "gas rebalance succeeded: SOL → USDC"
                );
                self.notify(Alert::info(
                    "EDGE GAS REBALANCE",
                    format!(
                        "Swapped ~{:.4} excess SOL → ${:.2} USDC (balance was {:.4}, target {:.4})",
                        excess, usdc_received, sol_balance, target_sol
                    ),
                ))
                .await;
            }
            Err(e) => {
                warn!(error = %e, "gas rebalance SOL → USDC failed");
            }
        }
    }

    /// Sync the shared held-mints set so PumpPortal subscribes to dump detection
    /// for currently open positions.
    pub(super) async fn sync_held_mints(&self) {
        if let Some(ref shared) = self.held_mints_shared {
            let current: HashSet<String> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.mint.clone())
                .collect();
            let mut guard = shared.write().await;
            if *guard != current {
                *guard = current;
            }
        }
    }

    /// Reconcile trigger orders: re-place missing on-chain orders for open positions.
    ///
    /// Runs on slow_tick. For each open position with tracked trigger orders marked Open,
    /// checks if any appear in the Jupiter Trigger API response. If a position's orders
    /// are entirely missing (and position is >5 min old to avoid race conditions),
    /// re-places graduated exits.
    pub(super) async fn reconcile_trigger_orders(&mut self) {
        let api_orders = match self.trigger.open_orders().await {
            Ok(orders) => orders,
            Err(e) => {
                warn!(error = %e, "trigger reconciliation: failed to query open orders");
                return;
            }
        };
        let on_chain_ids: std::collections::HashSet<String> =
            api_orders.iter().map(|o| o.order_id.clone()).collect();

        let now_ts = Utc::now().timestamp();
        let min_age_secs: i64 = 5 * 60; // Skip positions < 5 min old

        // Collect positions that need order re-placement
        let needs_replacement: Vec<(String, String)> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| {
                // Must be old enough to avoid race with initial placement
                if now_ts - p.opened_at < min_age_secs {
                    return false;
                }
                // Must have tracked Open orders
                let tracked_open: Vec<_> = p
                    .trigger_orders
                    .iter()
                    .filter(|o| o.status == TriggerOrderStatus::Open)
                    .collect();
                if tracked_open.is_empty() {
                    return false;
                }
                // Check if ANY tracked order exists on-chain
                let any_on_chain = tracked_open
                    .iter()
                    .any(|o| on_chain_ids.contains(&o.order_id));
                // If none are on-chain, orders are missing
                !any_on_chain
            })
            .map(|p| (p.id.clone(), p.symbol.clone()))
            .collect();

        for (pos_id, pos_symbol) in needs_replacement {
            let position = match self.positions.get_position(&pos_id) {
                Some(p) => p.clone(),
                None => continue,
            };

            if crate::types::is_token2022(&position.mint) {
                // Token2022 positions don't use trigger orders — software exits only
                continue;
            }

            warn!(
                symbol = %pos_symbol,
                mint = %pos_id,
                tracked = position.trigger_orders.iter().filter(|o| o.status == TriggerOrderStatus::Open).count(),
                "trigger reconciliation: no on-chain orders found, re-placing exits"
            );

            let exit_mode = self.positions.exit_mode(position.entry_amount_usd, false);
            let result = match exit_mode {
                "graduated" => {
                    // Determine which tiers already filled to avoid re-placing them.
                    use crate::types::ExitTier;
                    let filled_tiers: std::collections::HashSet<String> = position
                        .partial_exits
                        .iter()
                        .map(|pe| format!("{:?}", pe.tier))
                        .collect();

                    let tp1_filled = filled_tiers.contains("TakeProfit1");
                    let tp2_filled = filled_tiers.contains("TakeProfit2");
                    let tp3_filled = filled_tiers.contains("TakeProfit3");

                    let decimals = position.token_decimals;
                    let raw_remaining = (position.remaining_tokens
                        * Decimal::from(10u64.pow(decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);

                    let mut new_orders = Vec::new();

                    // Count unfilled tiers to distribute tokens correctly
                    let unfilled: Vec<(ExitTier, Decimal)> = {
                        let mut tiers = Vec::new();
                        if !tp1_filled {
                            tiers.push((ExitTier::TakeProfit1, self.config.take_profit_tier1_pct));
                        }
                        if !tp2_filled {
                            tiers.push((ExitTier::TakeProfit2, self.config.take_profit_tier2_pct));
                        }
                        if !tp3_filled {
                            tiers.push((ExitTier::TakeProfit3, self.config.take_profit_tier3_pct));
                        }
                        tiers
                    };

                    if unfilled.is_empty() || raw_remaining == 0 {
                        // All tiers filled or no tokens left — no orders needed
                        Ok(Vec::new())
                    } else if unfilled.len() == 1 {
                        // Only one tier left — all remaining tokens go to it
                        let (tier, pct) = &unfilled[0];
                        let tp_price = position.entry_price * (Decimal::ONE + pct / dec!(100));
                        match self
                            .trigger
                            .place_take_profit(&position.mint, raw_remaining, tp_price, decimals)
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(tier.clone());
                                new_orders.push(order);
                                Ok(new_orders)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        // Multiple unfilled tiers — split remaining proportionally
                        // Use same 33/50-of-remainder/rest split relative to unfilled set
                        let mut remaining = raw_remaining;
                        let mut err = None;
                        for (i, (tier, pct)) in unfilled.iter().enumerate() {
                            let amount = if i == unfilled.len() - 1 {
                                remaining // last tier gets everything left
                            } else if i == 0 && unfilled.len() == 3 {
                                raw_remaining * 33 / 100 // first of 3: 33%
                            } else {
                                remaining / 2 // split remaining evenly
                            };
                            if amount == 0 {
                                continue;
                            }
                            remaining = remaining.saturating_sub(amount);
                            let tp_price = position.entry_price * (Decimal::ONE + pct / dec!(100));
                            match self
                                .trigger
                                .place_take_profit(&position.mint, amount, tp_price, decimals)
                                .await
                            {
                                Ok(mut order) => {
                                    order.tier = Some(tier.clone());
                                    new_orders.push(order);
                                }
                                Err(e) => {
                                    err = Some(e);
                                    break;
                                }
                            }
                        }
                        if let Some(e) = err {
                            if new_orders.is_empty() {
                                Err(e)
                            } else {
                                Ok(new_orders)
                            }
                        } else {
                            Ok(new_orders)
                        }
                    }
                }
                "graduated_2tier" => {
                    // 2-tier: TP1 sells 50%, trailing stop rides the other 50%
                    let raw_tokens = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let tp1_amount = raw_tokens / 2;
                    if tp1_amount > 0 {
                        let tp_price = position.entry_price
                            * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                        match self
                            .trigger
                            .place_take_profit(
                                &position.mint,
                                tp1_amount,
                                tp_price,
                                position.token_decimals,
                            )
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                let mut orders = vec![order];
                                // Trailing stop on remaining tokens (not escrowed by TP1)
                                let stop_amount = raw_tokens - tp1_amount;
                                let stop_price = position.entry_price
                                    * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
                                if stop_amount > 0
                                    && let Ok(stop) = self
                                        .trigger
                                        .place_stop_loss(
                                            &position.mint,
                                            stop_amount,
                                            stop_price,
                                            position.token_decimals,
                                        )
                                        .await
                                {
                                    orders.push(stop);
                                }
                                Ok(orders)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Err(anyhow::anyhow!("zero raw amount for 2tier reconciliation"))
                    }
                }
                "simple" => {
                    // Simple: single TP at tier1 price — full position
                    let tp_price = position.entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let raw_tokens = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    match self
                        .trigger
                        .place_take_profit(
                            &position.mint,
                            raw_tokens,
                            tp_price,
                            position.token_decimals,
                        )
                        .await
                    {
                        Ok(order) => Ok(vec![order]),
                        Err(e) => Err(e),
                    }
                }
                _ => {
                    // stop_only or unknown — just trailing stop
                    let raw_tokens = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let stop_price = position.entry_price
                        * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
                    if raw_tokens > 0 {
                        self.trigger
                            .place_stop_loss(
                                &position.mint,
                                raw_tokens,
                                stop_price,
                                position.token_decimals,
                            )
                            .await
                            .map(|o| vec![o])
                    } else {
                        Err(anyhow::anyhow!(
                            "zero raw amount for stop-only reconciliation"
                        ))
                    }
                }
            };

            match result {
                Ok(new_orders) => {
                    info!(
                        symbol = %pos_symbol,
                        mint = %pos_id,
                        count = new_orders.len(),
                        "trigger reconciliation: re-placed {} exit orders",
                        new_orders.len()
                    );
                    // Update tracked orders on the position
                    if let Some(pos) = self.positions.get_position_mut(&pos_id) {
                        // Mark old orders as cancelled since they're gone
                        for order in &mut pos.trigger_orders {
                            if order.status == TriggerOrderStatus::Open {
                                order.status = TriggerOrderStatus::Cancelled;
                            }
                        }
                        pos.trigger_orders.extend(new_orders);
                    }
                }
                Err(e) => {
                    warn!(
                        symbol = %pos_symbol,
                        mint = %pos_id,
                        error = %e,
                        "trigger reconciliation: failed to re-place exits"
                    );
                }
            }
        }
    }
}
