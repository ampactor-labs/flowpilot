//! Telegram command handling and response formatting for edge strategy.
//!
//! Extracted from `strategy.rs`. Contains:
//! - `process_commands` — drains the command channel each tick
//! - `handle_command` — dispatches all [`EdgeCommand`] variants
//! - `build_stats_string` — `/edge stats` analytics response
//! - `build_wallets_string` — `/edge wallets` ranking response
//! - `build_position_detail` — `/edge detail <symbol>` response
//! - `build_rejections_string` — `/edge rejections` response
//! - `push_rejection` — circular rejection buffer insertion
//!
//! The two helper free-functions (`html_escape`, `format_held`) are duplicated
//! here from `strategy.rs` so this module compiles independently.

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tracing::{error, info, warn};

use flowpilot_core::types::Alert;

use crate::positions::EdgePositionManager;
use crate::types::{
    CloseReason, EdgeCommand, EdgeStatusSnapshot, EntryRejection, Position, PositionStatus,
    TriggerOrderStatus, WalletRank,
};

// ── helpers ─────────────────────────────────────────────────────────────────

/// Escape HTML special characters for Telegram HTML parse mode.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Format a held-duration from a Unix open timestamp to a human-readable string.
/// e.g. "2h15m" or "37m"
fn format_held(opened_at: i64) -> String {
    let secs = Utc::now().timestamp() - opened_at;
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}m", secs / 60)
    }
}

// ── impl block ───────────────────────────────────────────────────────────────

impl super::strategy::EdgeStrategy {
    /// Drain and process any pending remote commands (Telegram /edge).
    pub(super) async fn process_commands(&mut self) {
        let rx = match self.command_rx.as_mut() {
            Some(rx) => rx,
            None => return,
        };

        // Collect all pending commands to avoid borrow conflict with &mut self.
        let mut cmds = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        for cmd in cmds {
            self.handle_command(cmd).await;
        }
    }

    /// Handle a single remote command.
    pub(super) async fn handle_command(&mut self, cmd: EdgeCommand) {
        match cmd {
            EdgeCommand::Status(reply) => {
                let (_, _open, closed, win_rate) = self.positions.summary();
                // In live mode, report wallet-anchored budget (wallet_usdc + invested)
                // to avoid showing phantom budget that doesn't match reality.
                let effective = if !self.config.paper_mode {
                    if let Some(wallet) = self.cached_usdc_balance {
                        wallet + self.positions.total_invested()
                    } else {
                        self.positions.effective_budget()
                    }
                } else {
                    self.positions.effective_budget()
                };
                let total_invested = self.positions.total_invested();
                let available_budget = (effective - total_invested).max(Decimal::ZERO);
                let drawdown_scale = self.positions.drawdown_scale_factor();
                let drawdown_pct = (Decimal::ONE - drawdown_scale) * dec!(20);
                let snapshot = EdgeStatusSnapshot {
                    positions: self
                        .positions
                        .open_positions()
                        .iter()
                        .map(|p| crate::types::PositionSummary {
                            symbol: p.symbol.clone(),
                            entry_usd: p.entry_amount_usd,
                            pnl_pct: p.pnl_pct,
                            opened_at: p.opened_at,
                            source_tag: p.source_tag.clone().unwrap_or_default(),
                            highest_price: p.highest_price,
                            current_price: p.current_price,
                        })
                        .collect(),
                    realized_pnl: self.positions.realized_pnl(),
                    effective_budget: effective,
                    total_invested,
                    paused: self.paused,
                    closed_count: closed,
                    win_rate,
                    wallet_perf: self.wallet_perf_summary(),
                    drawdown_pct: drawdown_pct.to_f64().unwrap_or(0.0),
                    max_drawdown_pct: self.config.circuit_breaker_pct.to_f64().unwrap_or(35.0),
                    session_uptime_secs: Utc::now().timestamp() - self.session_start_time,
                    available_budget,
                    mode: if self.config.paper_mode {
                        "PAPER".to_string()
                    } else {
                        "LIVE".to_string()
                    },
                };
                let _ = reply.send(snapshot);
            }
            EdgeCommand::CloseBySymbol(symbol) => {
                let upper = symbol.to_uppercase();
                let target: Option<Position> = self
                    .positions
                    .open_positions()
                    .iter()
                    .find(|p| p.symbol.to_uppercase() == upper)
                    .cloned()
                    .cloned();

                if let Some(pos) = target {
                    info!(symbol = %pos.symbol, "manual close requested via Telegram");
                    self.force_close_position(&pos, CloseReason::ManualClose)
                        .await;
                    self.notify(Alert::info(
                        "EDGE MANUAL CLOSE",
                        format!("Closed {} via /edge close", pos.symbol),
                    ))
                    .await;
                } else {
                    self.notify(Alert::warning(
                        "EDGE CLOSE",
                        format!("No open position found for symbol '{}'", symbol),
                    ))
                    .await;
                }
            }
            EdgeCommand::CloseAll => {
                let positions: Vec<Position> = self
                    .positions
                    .open_positions()
                    .iter()
                    .cloned()
                    .cloned()
                    .collect();
                let count = positions.len();
                info!(count, "closing all positions via Telegram");
                for pos in positions {
                    self.force_close_position(&pos, CloseReason::ManualClose)
                        .await;
                }
                self.notify(Alert::info(
                    "EDGE CLOSE ALL",
                    format!("Closed {} positions via /edge close all", count),
                ))
                .await;
            }
            EdgeCommand::Pause => {
                self.paused = true;
                info!("edge strategy paused via Telegram");
                self.notify(Alert::info(
                    "EDGE PAUSED",
                    "New entries paused. Exits still active.",
                ))
                .await;
            }
            EdgeCommand::Resume => {
                self.paused = false;
                info!("edge strategy resumed via Telegram");
                self.notify(Alert::info("EDGE RESUMED", "Full operation resumed."))
                    .await;
            }
            EdgeCommand::Config(reply) => {
                let msg = format!(
                    "Edge Config:\n\
                     budget: ${}\n\
                     min_signal: {}\n\
                     max_risk: {}\n\
                     max_positions: {}\n\
                     trailing_stop: {}%\n\
                     TP: {}%/{}%/{}%\n\
                     hard_stop: {}%\n\
                     stagnation: {}min@{}%\n\
                     paper: {}",
                    self.config.seed_budget_usd,
                    self.config.min_signal_score,
                    self.config.max_risk_score,
                    self.positions.dynamic_max_positions(),
                    self.config.trailing_stop_pct,
                    self.config.take_profit_tier1_pct,
                    self.config.take_profit_tier2_pct,
                    self.config.take_profit_tier3_pct,
                    self.config.hard_stop_loss_pct,
                    self.config.stagnation_exit_after_mins,
                    self.config.stagnation_exit_threshold_pct,
                    self.config.paper_mode,
                );
                let _ = reply.send(msg);
            }
            EdgeCommand::GasCheck(reply) => {
                let msg = if self.config.paper_mode {
                    "Paper mode — no real SOL needed.".to_string()
                } else if let (Some(client), Some(pubkey)) = (&self.sol_client, &self.wallet_pubkey)
                {
                    match client.balance_sol(pubkey).await {
                        Ok(balance) => {
                            let est = Decimal::try_from(self.config.est_sol_per_trade)
                                .unwrap_or(dec!(0.005));
                            let trades = if est > Decimal::ZERO {
                                (balance / est).to_string().parse::<f64>().unwrap_or(0.0) as u64
                            } else {
                                0
                            };
                            format!(
                                "SOL: {:.4} (~{} trades)\nWallet: {}",
                                balance, trades, pubkey
                            )
                        }
                        Err(e) => format!("Failed to check balance: {}", e),
                    }
                } else {
                    "No RPC client configured.".to_string()
                };
                let _ = reply.send(msg);
            }
            EdgeCommand::Stats(reply) => {
                let _ = reply.send(self.build_stats_string());
            }
            EdgeCommand::Wallets(reply) => {
                let _ = reply.send(self.build_wallets_string());
            }
            EdgeCommand::Reset => {
                info!("resetting edge positions via Telegram");
                // Cancel open trigger orders before reset (same as teardown)
                if !self.config.paper_mode {
                    let open_order_ids: Vec<String> = self
                        .positions
                        .open_positions()
                        .iter()
                        .flat_map(|p| p.trigger_orders.iter())
                        .filter(|o| o.status == TriggerOrderStatus::Open)
                        .map(|o| o.order_id.clone())
                        .collect();
                    if !open_order_ids.is_empty() {
                        info!(
                            count = open_order_ids.len(),
                            "cancelling open trigger orders on reset"
                        );
                        for order_id in &open_order_ids {
                            if let Err(e) = self.trigger.cancel_order(order_id).await {
                                warn!(order_id, error = %e, "failed to cancel trigger on reset");
                            }
                        }
                    }
                }
                self.positions = EdgePositionManager::new(self.config.clone());
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after reset");
                }
                self.last_loss_exit_at = None;
                self.paused = false;
                self.notify(Alert::info("EDGE RESET", "Positions and PnL cleared."))
                    .await;
            }
            EdgeCommand::PositionDetail(symbol, tx) => {
                let response = self.build_position_detail(&symbol);
                let _ = tx.send(response);
            }
            EdgeCommand::Rejections(n, tx) => {
                let response = self.build_rejections_string(n);
                let _ = tx.send(response);
            }
        }
    }

    /// Build a detailed HTML-formatted view of a single position by symbol.
    pub(super) fn build_position_detail(&self, symbol: &str) -> String {
        let upper = symbol.to_uppercase();
        let pos = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.symbol.to_uppercase() == upper)
            .cloned();

        let Some(pos) = pos else {
            return format!("<b>Position not found:</b> {}", html_escape(symbol));
        };

        let held = format_held(pos.opened_at);
        let pnl_sign = if pos.pnl_pct >= Decimal::ZERO {
            "+"
        } else {
            ""
        };
        let source = pos.source_tag.as_deref().unwrap_or("unknown");
        let score = pos
            .signal_score
            .map(|s| format!("{:.2}", s))
            .unwrap_or_else(|| "n/a".to_string());

        let partial_exits: String = if pos.partial_exits.is_empty() {
            "  none yet".to_string()
        } else {
            pos.partial_exits
                .iter()
                .map(|e| {
                    format!(
                        "  {:?}: ${:.2} ({} tokens)",
                        e.tier,
                        e.usd_received,
                        e.amount_sold.round_dp(2)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let open_triggers: Vec<String> = pos
            .trigger_orders
            .iter()
            .filter(|o| o.status == crate::types::TriggerOrderStatus::Open)
            .map(|o| {
                format!(
                    "  {:?}: ${:.6}",
                    o.tier
                        .as_ref()
                        .map(|t| format!("{t:?}"))
                        .unwrap_or_else(|| "n/a".to_string()),
                    o.target_price
                )
            })
            .collect();
        let triggers_str = if open_triggers.is_empty() {
            "  none".to_string()
        } else {
            open_triggers.join("\n")
        };

        format!(
            "<b>Position: {symbol}</b>\n\n             <code>             Entry:    ${entry:.2}\n             Current:  ${current:.6}\n             High:     ${high:.6}\n             PnL:      {sign}{pnl:.1}%\n             Held:     {held}\n             Source:   {source}\n             Score:    {score}\n             Tokens:   {remaining:.2} remaining\n             Mint:     {mint}             </code>\n\n             <b>Open Triggers:</b>\n<code>{triggers}</code>\n\n             <b>Partial Exits:</b>\n<code>{exits}</code>",
            symbol = html_escape(&pos.symbol),
            entry = pos.entry_amount_usd,
            current = pos.current_price,
            high = pos.highest_price,
            sign = pnl_sign,
            pnl = pos.pnl_pct,
            held = held,
            source = html_escape(source),
            score = score,
            remaining = pos.remaining_tokens,
            mint = html_escape(&pos.mint),
            triggers = triggers_str,
            exits = partial_exits,
        )
    }

    /// Build a formatted string of the last N entry rejections.
    pub(super) fn build_rejections_string(&self, n: usize) -> String {
        if self.rejection_buffer.is_empty() {
            return "No entry rejections recorded yet.".to_string();
        }

        let now = Utc::now().timestamp();
        let items: Vec<String> = self
            .rejection_buffer
            .iter()
            .rev()
            .take(n)
            .map(|r| {
                let age_secs = now - r.timestamp;
                let age_str = if age_secs < 60 {
                    format!("{}s ago", age_secs)
                } else {
                    format!("{}m ago", age_secs / 60)
                };
                format!(
                    "{age}  {sym}  {score:.2}/{thr:.2}  {src}  {reason}",
                    age = age_str,
                    sym = r.symbol,
                    score = r.score,
                    thr = r.threshold,
                    src = r.source,
                    reason = r.reason,
                )
            })
            .collect();

        format!(
            "<b>Last {} Rejections</b>\n<code>{}</code>",
            items.len(),
            items.join("\n")
        )
    }

    /// Push an entry rejection into the circular buffer.
    pub fn push_rejection(&mut self, rejection: EntryRejection) {
        if self.rejection_buffer.len() >= 20 {
            self.rejection_buffer.pop_front();
        }
        self.rejection_buffer.push_back(rejection);
    }

    /// Build formatted analytics string for /edge stats.
    pub(super) fn build_stats_string(&self) -> String {
        let (total_pnl, _open, closed_count, win_rate) = self.positions.summary();
        if closed_count == 0 {
            return "No closed trades yet.".to_string();
        }

        let expectancy = if closed_count > 0 {
            total_pnl / Decimal::from(closed_count as u64)
        } else {
            Decimal::ZERO
        };

        let drawdown_scale = self.positions.drawdown_scale_factor();
        let kelly_fraction = self.positions.kelly_multiplier();

        // Source breakdown from closed positions
        let mut source_stats: std::collections::HashMap<String, (u32, u32, Decimal)> =
            std::collections::HashMap::new();
        // Hold time tracking
        let mut win_hold_secs: Vec<i64> = Vec::new();
        let mut loss_hold_secs: Vec<i64> = Vec::new();

        for p in self.positions.all_positions() {
            if !matches!(p.status, PositionStatus::Closed(_)) {
                continue;
            }
            let source = p.source_tag.as_deref().unwrap_or("unknown");
            let canonical = if source.starts_with("CopyTrade") {
                "copy"
            } else if source == "PumpFunGraduated" {
                "grad"
            } else if source == "BondingCurveEntry" {
                "curve"
            } else {
                "scan"
            };

            let exit_value: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
            let pnl = exit_value - p.entry_amount_usd;
            let is_win = pnl > Decimal::ZERO;

            let entry = source_stats.entry(canonical.to_string()).or_default();
            entry.0 += 1; // total
            if is_win {
                entry.1 += 1; // wins
            }
            entry.2 += pnl; // total pnl

            // Hold time
            let close_time = p
                .partial_exits
                .last()
                .map(|e| e.timestamp)
                .unwrap_or(p.opened_at);
            let hold = close_time - p.opened_at;
            if is_win {
                win_hold_secs.push(hold);
            } else {
                loss_hold_secs.push(hold);
            }
        }

        let exp_sign = if expectancy >= Decimal::ZERO { "+" } else { "" };

        let avg_win_hold = if win_hold_secs.is_empty() {
            0
        } else {
            win_hold_secs.iter().sum::<i64>() / win_hold_secs.len() as i64 / 60
        };
        let avg_loss_hold = if loss_hold_secs.is_empty() {
            0
        } else {
            loss_hold_secs.iter().sum::<i64>() / loss_hold_secs.len() as i64 / 60
        };

        let mut out = format!(
            "<b>Edge Analytics</b>  {closed} trades\n\n             <code>Win Rate:   {wr:.0}%\n             Expectancy: {exp_s}${exp:.2}/trade\n             Kelly:      {kelly}\n             DD Scale:   {dd}x\n             Avg Hold:   {wh}min (W) / {lh}min (L)</code>\n",
            closed = closed_count,
            wr = win_rate * 100.0,
            exp_s = exp_sign,
            exp = expectancy,
            kelly = kelly_fraction,
            dd = drawdown_scale,
            wh = avg_win_hold,
            lh = avg_loss_hold,
        );

        // Source breakdown
        if !source_stats.is_empty() {
            out.push_str("\n<b>By Source:</b>\n<code>");
            let mut sources: Vec<_> = source_stats.into_iter().collect();
            sources.sort_by(|a, b| b.1.2.cmp(&a.1.2));
            for (src, (total, wins, pnl)) in &sources {
                let src_win_rate = if *total > 0 {
                    *wins as f64 / *total as f64 * 100.0
                } else {
                    0.0
                };
                let avg = if *total > 0 {
                    *pnl / Decimal::from(*total as u64)
                } else {
                    Decimal::ZERO
                };
                let override_tag = self
                    .source_weight_overrides
                    .get(src)
                    .map(|w| format!(" [{}x]", w))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "{src:<5} {wr:.0}%  {total} trades  {avg_s}${avg:.2}{tag}\n",
                    src = src,
                    wr = src_win_rate,
                    total = total,
                    avg_s = if avg >= Decimal::ZERO { "+" } else { "" },
                    avg = avg,
                    tag = override_tag,
                ));
            }
            out.push_str("</code>");
        }

        // Best/worst wallet
        if !self.wallet_perf.is_empty() {
            let best = self
                .wallet_perf
                .iter()
                .filter(|(_, p)| p.entries > 0)
                .max_by_key(|(_, p)| p.total_pnl_usd);
            let worst = self
                .wallet_perf
                .iter()
                .filter(|(_, p)| p.entries > 0)
                .min_by_key(|(_, p)| p.total_pnl_usd);
            if let Some((addr, perf)) = best {
                let short = if addr.len() > 8 {
                    format!("{}...", &addr[..6])
                } else {
                    addr.clone()
                };
                out.push_str(&format!(
                    "\n<b>Best Wallet:</b>  <code>{short} +${pnl:.2} ({n} trades)</code>",
                    short = short,
                    pnl = perf.total_pnl_usd,
                    n = perf.entries
                ));
            }
            if let Some((addr, perf)) = worst {
                let short = if addr.len() > 8 {
                    format!("{}...", &addr[..6])
                } else {
                    addr.clone()
                };
                out.push_str(&format!(
                    "\n<b>Worst Wallet:</b> <code>{short} ${pnl:.2} ({n} trades)</code>",
                    short = short,
                    pnl = perf.total_pnl_usd,
                    n = perf.entries
                ));
            }
        }

        out
    }

    /// Build formatted wallet ranking string for /edge wallets.
    pub(super) fn build_wallets_string(&self) -> String {
        if self.wallet_perf.is_empty() {
            return "No wallet performance data.".to_string();
        }

        let mut wallets: Vec<_> = self
            .wallet_perf
            .iter()
            .filter(|(_, p)| p.entries > 0)
            .collect();
        wallets.sort_by(|a, b| b.1.total_pnl_usd.cmp(&a.1.total_pnl_usd));

        let mut out = format!("<b>Wallet Rankings</b>  {}\n\n<code>", wallets.len());

        for (addr, perf) in &wallets {
            let short = if addr.len() > 8 {
                format!("{}..{}", &addr[..4], &addr[addr.len() - 4..])
            } else {
                (*addr).clone()
            };
            let win_pct = if perf.entries > 0 {
                perf.wins as f64 / perf.entries as f64 * 100.0
            } else {
                0.0
            };
            let rank_tag = match perf.rank {
                WalletRank::Top => " TOP",
                WalletRank::Middle => "",
                WalletRank::Bottom => " BOT",
                WalletRank::Demoted => " SKIP",
            };
            let streak_tag = if perf.consecutive_streak >= 2 {
                format!(" W{}", perf.consecutive_streak)
            } else if perf.consecutive_streak <= -2 {
                format!(" L{}", perf.consecutive_streak.abs())
            } else {
                String::new()
            };
            let pnl_sign = if perf.total_pnl_usd >= Decimal::ZERO {
                "+"
            } else {
                ""
            };
            out.push_str(&format!(
                "{short:<10} {entries}/{wins}/{losses} {wr:.0}% {pnl_s}${pnl:.2}{streak}{rank}\n",
                short = short,
                entries = perf.entries,
                wins = perf.wins,
                losses = perf.losses,
                wr = win_pct,
                pnl_s = pnl_sign,
                pnl = perf.total_pnl_usd,
                streak = streak_tag,
                rank = rank_tag,
            ));
        }
        out.push_str("</code>");

        let adaptive_str = if self.config.adaptive_wallets {
            format!(
                "\n<i>Adaptive ON (min {} entries)</i>",
                self.config.adaptive_wallet_min_entries
            )
        } else {
            "\n<i>Adaptive OFF</i>".to_string()
        };
        out.push_str(&adaptive_str);

        out
    }
}
