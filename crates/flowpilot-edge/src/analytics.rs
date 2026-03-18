//! Analytics, heartbeat logging, and adaptive feedback for edge strategy.

use std::collections::HashMap;

use chrono::{Timelike, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use tracing::debug;

use flowpilot_core::types::Alert;

use crate::types::{PositionStatus, SourcePerf};

use super::strategy::EdgeStrategy;

impl EdgeStrategy {
    /// Log a one-line heartbeat with position P&L summary.
    pub(crate) fn log_heartbeat(&self, cb_active: bool, secs_until_scan: u64) {
        let open = self.positions.open_positions();
        let now_ts = Utc::now().timestamp();
        let invested = self.positions.total_invested();
        // In live mode, use cached wallet balance as truth for "available" display.
        // Budget tracker can diverge from wallet due to untracked gas, scout dumps, etc.
        let available = if !self.config.paper_mode {
            if let Some(wallet) = self.cached_usdc_balance {
                wallet
            } else {
                (self.positions.effective_budget() - invested).max(Decimal::ZERO)
            }
        } else {
            (self.positions.effective_budget() - invested).max(Decimal::ZERO)
        };
        let realized = self.positions.realized_pnl();

        let pos_summary: String = open
            .iter()
            .map(|p| {
                let sym = if p.symbol.is_empty() {
                    &p.mint[..8.min(p.mint.len())]
                } else {
                    &p.symbol
                };
                let age_mins = (now_ts - p.opened_at) / 60;
                format!(
                    "{} {:+.1}% ${:.2} {}m",
                    sym, p.pnl_pct, p.entry_amount_usd, age_mins
                )
            })
            .collect::<Vec<_>>()
            .join(" | ");

        let realized_str = if realized != Decimal::ZERO {
            format!(" | pnl ${:.2}", realized)
        } else {
            String::new()
        };
        let cb_str = if cb_active { " | CB ACTIVE" } else { "" };
        let depleted_str = if self.config.paper_mode && self.wallet_depleted {
            " | WALLET EMPTY"
        } else if !self.config.paper_mode {
            match self.cached_usdc_balance {
                Some(b) if b < self.config.scout_buy_usd => " | LOW USDC",
                None => "",
                _ => "",
            }
        } else {
            ""
        };
        tracing::info!(
            "[tick {}] {} open ${:.2} in ${:.2} free{} | {} | scan {}s{}{}",
            self.tick_count,
            open.len(),
            invested,
            available,
            realized_str,
            if pos_summary.is_empty() {
                "idle"
            } else {
                &pos_summary
            },
            secs_until_scan,
            cb_str,
            depleted_str
        );
    }

    /// Send periodic Telegram portfolio summary.
    ///
    /// Smart-summary: only sends when there is a material change since the last
    /// summary (position opened/closed, realized PnL changed by >=10%) OR when
    /// ≥15 minutes have passed since the last send. Controlled by the configured
    /// `telegram_summary_interval_ticks` gate; disabled when that is 0.
    pub(crate) async fn send_portfolio_summary(&mut self) {
        let interval = self.config.telegram_summary_interval_ticks;
        if interval == 0 {
            return;
        }

        self.ticks_since_summary += 1;
        if self.ticks_since_summary < interval {
            return;
        }

        // Smart-summary conditions: send on delta or heartbeat (≥15 min).
        let now_ts = Utc::now().timestamp();
        let current_open = self.positions.open_count();
        let current_realized = self.positions.realized_pnl();
        let pnl_delta = (current_realized - self.last_summary_realized_pnl).abs();
        let pnl_threshold = self.last_summary_realized_pnl.abs() * dec!(0.10);
        let position_changed = current_open != self.last_summary_open_count;
        let pnl_crossed_10pct = pnl_delta >= pnl_threshold && pnl_threshold > Decimal::ZERO;
        let heartbeat_15min = now_ts - self.last_summary_sent_at >= 900;

        if !position_changed && !pnl_crossed_10pct && !heartbeat_15min {
            return;
        }

        self.ticks_since_summary = 0;

        let open = self.positions.open_positions();
        if open.is_empty() {
            self.last_summary_open_count = 0;
            return;
        }

        let invested = self.positions.total_invested();
        let available = self.positions.effective_budget() - invested;
        let realized = self.positions.realized_pnl();

        let budget = self.positions.effective_budget();
        let growth_pct = if self.config.seed_budget_usd > Decimal::ZERO {
            (budget / self.config.seed_budget_usd - Decimal::ONE) * dec!(100)
        } else {
            Decimal::ZERO
        };

        let pnl_sign = if realized >= Decimal::ZERO { "+" } else { "" };

        let mut body = format!(
            "<b>EDGE PORTFOLIO</b>  ${budget:.2} ({growth:+.1}%)\n\n             <code>${invested:.2}</code> invested  ·  <code>${available:.2}</code> free  ·  <code>{pnl_s}${realized:.2}</code> realized\n",
            budget = budget,
            growth = growth_pct,
            invested = invested,
            available = available,
            pnl_s = pnl_sign,
            realized = realized,
        );

        body.push_str("\n<code>");
        for p in &open {
            let current_value = p.remaining_tokens * p.current_price;
            let age_mins = (now_ts - p.opened_at) / 60;
            let pnl_sign = if p.pnl_pct >= Decimal::ZERO { "+" } else { "" };
            body.push_str(&format!(
                "{sym:<8} {sign}{pnl:.1}%  ${entry:.0}→${val:.0}  {age}m\n",
                sym = p.symbol,
                sign = pnl_sign,
                pnl = p.pnl_pct,
                entry = p.entry_amount_usd,
                val = current_value,
                age = age_mins,
            ));
        }
        body.push_str("</code>");

        self.last_summary_open_count = current_open;
        self.last_summary_realized_pnl = realized;
        self.last_summary_sent_at = now_ts;

        self.notify(Alert::info("EDGE PORTFOLIO", body)).await;
    }

    /// Send daily P&L summary via Telegram at the configured UTC hour.
    pub(crate) async fn maybe_send_daily_summary(&mut self) {
        if self.config.daily_summary_hour_utc == 255 {
            return;
        }

        let now = Utc::now();
        let today = now.date_naive();
        let current_hour = now.hour();

        if current_hour != self.config.daily_summary_hour_utc as u32 {
            return;
        }
        if self.last_daily_summary_date == Some(today) {
            return;
        }
        self.last_daily_summary_date = Some(today);

        let open = self.positions.open_positions();
        let realized = self.positions.realized_pnl();
        let effective = self.positions.effective_budget();
        let invested = self.positions.total_invested();
        let portfolio_value = self.positions.estimate_portfolio_value();

        let mut lines = vec![format!("\u{1f4c8} DAILY EDGE SUMMARY"), String::new()];

        if open.is_empty() {
            lines.push("No open positions".to_string());
        } else {
            lines.push(format!("{} open positions:", open.len()));
            for p in &open {
                let current_value = p.remaining_tokens * p.current_price;
                lines.push(format!(
                    "  {}: {:+.1}% (${:.2})",
                    p.symbol, p.pnl_pct, current_value
                ));
            }
        }

        lines.push(String::new());
        lines.push(format!(
            "Portfolio: ${:.2} (invested ${:.2})",
            portfolio_value, invested
        ));
        lines.push(format!("Available: ${:.2}", effective - invested));
        lines.push(format!("Realized P&L: ${:.2}", realized));

        self.notify(Alert::info("EDGE DAILY", lines.join("\n")))
            .await;
    }

    /// Rerank copy-trade wallets by realized PnL. Called on slow tick.
    pub(crate) fn rerank_wallets(&mut self) {
        if !self.config.adaptive_wallets {
            return;
        }
        let min_entries = self.config.adaptive_wallet_min_entries;

        // Collect eligible wallets sorted by PnL descending
        let mut eligible: Vec<(String, Decimal, i32)> = self
            .wallet_perf
            .iter()
            .filter(|(_, p)| p.entries >= min_entries)
            .map(|(w, p)| (w.clone(), p.total_pnl_usd, p.consecutive_streak))
            .collect();

        if eligible.is_empty() {
            return;
        }

        eligible.sort_by(|a, b| b.1.cmp(&a.1));

        let top_n = 3.min(eligible.len());
        let bot_start = eligible.len().saturating_sub(3);

        for (i, (wallet, _, streak)) in eligible.iter().enumerate() {
            let Some(perf) = self.wallet_perf.get_mut(wallet) else {
                continue;
            };

            // Determine base rank from position
            let mut rank = if i < top_n {
                crate::types::WalletRank::Top
            } else if i >= bot_start {
                crate::types::WalletRank::Bottom
            } else {
                crate::types::WalletRank::Middle
            };

            // Streak overrides: demote after 3+ consecutive losses
            if *streak <= -3 {
                rank = crate::types::WalletRank::Demoted;
            }
            // Rehabilitate: if Demoted but now has 2+ consecutive wins, promote to Bottom
            if perf.rank == crate::types::WalletRank::Demoted && *streak >= 2 {
                rank = crate::types::WalletRank::Bottom;
            }

            perf.rank = rank;
        }

        debug!(eligible = eligible.len(), "reranked wallets");
    }

    /// Recompute source performance stats and weight overrides from closed positions.
    /// Called on slow tick.
    pub(crate) fn recompute_source_perf(&mut self) {
        if !self.config.adaptive_source_weights {
            return;
        }

        // Rebuild source_perf from all closed positions
        let mut perf_map: HashMap<String, SourcePerf> = HashMap::new();
        for p in self.positions.all_positions() {
            if !matches!(p.status, PositionStatus::Closed(_)) || !p.pnl_accumulated {
                continue;
            }
            let Some(ref tag) = p.source_tag else {
                continue;
            };
            // Extract source category from tag (e.g. "CopyTrade" from "CopyTrade { wallet: ... }")
            let key = tag.split_whitespace().next().unwrap_or(tag).to_string();
            let sp = perf_map.entry(key).or_default();
            sp.entries += 1;
            let total_exits: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
            let pnl = total_exits - p.entry_amount_usd;
            if pnl >= Decimal::ZERO {
                sp.wins += 1;
            } else {
                sp.losses += 1;
            }
            sp.total_pnl_usd += pnl;
        }

        self.source_perf = perf_map;

        // Compute weight overrides for sources with enough data
        let min_trades = self.config.adaptive_source_min_trades;
        let mut overrides = HashMap::new();
        for (source, sp) in &self.source_perf {
            if sp.entries < min_trades {
                continue;
            }
            let avg_pnl = sp.total_pnl_usd / Decimal::from(sp.entries);
            let weight = if avg_pnl > dec!(1) {
                2.0
            } else if avg_pnl >= Decimal::ZERO {
                1.5
            } else {
                0.5
            };
            overrides.insert(source.clone(), weight);
        }

        if !overrides.is_empty() {
            debug!(?overrides, "source weight overrides");
        }
        self.source_weight_overrides = overrides;
    }

    /// Publish current strategy state to the TUI via watch channel.
    ///
    /// Called every fast tick. Builds a `TuiState` snapshot from current positions,
    /// wallet performance, and rejection buffer. No-op when TUI is inactive.
    pub(crate) fn publish_tui_state(&self, cb_active: bool) {
        let tx = match &self.tui_state_tx {
            Some(tx) => tx,
            None => return,
        };

        let now_ts = Utc::now().timestamp();
        let invested = self.positions.total_invested();
        let available = if !self.config.paper_mode {
            if let Some(wallet) = self.cached_usdc_balance {
                wallet
            } else {
                (self.positions.effective_budget() - invested).max(Decimal::ZERO)
            }
        } else {
            (self.positions.effective_budget() - invested).max(Decimal::ZERO)
        };

        let (realized_pnl, _open_count, closed_count, win_rate) = self.positions.summary();

        let positions: Vec<crate::types::TuiPosition> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| {
                let entry_f64 = p.entry_amount_usd.to_string().parse::<f64>().unwrap_or(0.0);
                let pnl_f64 = p.pnl_pct.to_string().parse::<f64>().unwrap_or(0.0);
                let highest_pct = if p.entry_price > Decimal::ZERO {
                    let ratio = p.highest_price / p.entry_price - Decimal::ONE;
                    (ratio * dec!(100))
                        .to_string()
                        .parse::<f64>()
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                crate::types::TuiPosition {
                    symbol: if p.symbol.is_empty() {
                        p.mint[..8.min(p.mint.len())].to_string()
                    } else {
                        p.symbol.clone()
                    },
                    entry_usd: entry_f64,
                    pnl_pct: pnl_f64,
                    age_secs: now_ts - p.opened_at,
                    source: p.source_tag.clone().unwrap_or_default(),
                    highest_pct,
                }
            })
            .collect();

        let wallets: Vec<crate::types::TuiWallet> = self
            .wallet_perf
            .iter()
            .map(|(name, wp)| crate::types::TuiWallet {
                name: name.clone(),
                entries: wp.entries,
                wins: wp.wins,
                losses: wp.losses,
                pnl_usd: wp.total_pnl_usd.to_string().parse::<f64>().unwrap_or(0.0),
                rank: format!("{:?}", wp.rank),
            })
            .collect();

        let rejections: Vec<crate::types::TuiRejection> = self
            .rejection_buffer
            .iter()
            .rev()
            .take(10)
            .map(|r| crate::types::TuiRejection {
                symbol: r.symbol.clone(),
                source: r.source.clone(),
                reason: r.reason.clone(),
                ago_secs: now_ts - r.timestamp,
            })
            .collect();

        let budget = self.positions.effective_budget();
        let drawdown_pct = if budget > Decimal::ZERO {
            let session_pnl = realized_pnl + invested - budget;
            if session_pnl < Decimal::ZERO {
                let pct = (session_pnl.abs() / budget) * dec!(100);
                pct.to_string().parse::<f64>().unwrap_or(0.0)
            } else {
                0.0
            }
        } else {
            0.0
        };

        let state = crate::types::TuiState {
            mode: if self.config.paper_mode {
                "PAPER".to_string()
            } else {
                "LIVE".to_string()
            },
            tick: self.tick_count,
            uptime_secs: now_ts - self.session_start_time,
            paused: self.paused,
            cb_active,
            budget,
            invested,
            available,
            realized_pnl,
            drawdown_pct,
            sol_balance: 0.0, // populated later when gas check is wired
            positions,
            closed_count: closed_count as u32,
            win_rate,
            wallets,
            rejections,
        };

        // Ignore send errors — TUI may have been dropped
        let _ = tx.send(state);
    }

    /// Emit a structured event to the TUI event log.
    ///
    /// Uses `try_send` to avoid blocking the strategy loop. Events are dropped
    /// silently when the channel is full or TUI is inactive.
    #[allow(dead_code)] // wired but callers added when entry/exit events are emitted
    pub(crate) fn emit_tui_event(&self, event: crate::types::TuiEvent) {
        if let Some(ref tx) = self.tui_event_tx {
            let _ = tx.try_send(event);
        }
    }
}
