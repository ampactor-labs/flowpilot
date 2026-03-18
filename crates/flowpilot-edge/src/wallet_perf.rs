//! Copy-trade wallet performance tracking and persistence.

use rust_decimal::Decimal;
use tracing::{info, warn};

use crate::types::PositionStatus;

use super::strategy::EdgeStrategy;

impl EdgeStrategy {
    /// Extract the copy-trade wallet address from a position's source_tag.
    /// Returns None if the position didn't originate from a CopyTrade signal.
    pub(crate) fn extract_copy_wallet(source_tag: &str) -> Option<String> {
        // source_tag format: `CopyTrade { wallet: "abc123...", wallet_label: "..." }`
        if !source_tag.starts_with("CopyTrade") {
            return None;
        }
        let marker = "wallet: \"";
        let start = source_tag.find(marker)? + marker.len();
        let end = source_tag[start..].find('"')? + start;
        Some(source_tag[start..end].to_string())
    }

    /// Check whether a wallet should be skipped based on its performance history.
    pub(crate) fn should_skip_wallet(&self, wallet: &str) -> bool {
        let Some(perf) = self.wallet_perf.get(wallet) else {
            return false;
        };
        // Skip if 3+ closed outcomes and win rate < 20%
        // Uses closed trades (wins + losses) as denominator — open/pending entries
        // with no outcome yet should not condemn a wallet.
        let closed = perf.wins + perf.losses;
        if closed >= 3 && (perf.wins as f64 / closed as f64) < 0.2 {
            return true;
        }
        // Skip if net PnL is worse than -$5
        if perf.total_pnl_usd < rust_decimal_macros::dec!(-5) {
            return true;
        }
        false
    }

    /// Record an entry for a copy-trade wallet.
    pub(crate) fn record_wallet_entry(&mut self, wallet: &str) {
        let perf = self.wallet_perf.entry(wallet.to_string()).or_default();
        perf.entries += 1;
        perf.last_entry = chrono::Utc::now().timestamp();
    }

    /// Record a trade outcome for a copy-trade wallet.
    pub(crate) fn record_wallet_outcome(&mut self, wallet: &str, pnl: Decimal) {
        let perf = self.wallet_perf.entry(wallet.to_string()).or_default();
        if pnl >= Decimal::ZERO {
            perf.wins += 1;
            perf.consecutive_streak = if perf.consecutive_streak > 0 {
                perf.consecutive_streak + 1
            } else {
                1
            };
        } else {
            perf.losses += 1;
            perf.consecutive_streak = if perf.consecutive_streak < 0 {
                perf.consecutive_streak - 1
            } else {
                -1
            };
        }
        perf.total_pnl_usd += pnl;
    }

    /// Persist wallet performance data to JSON.
    pub(crate) fn save_wallet_perf(&self) {
        let dir = std::path::Path::new(&self.config.data_dir);
        if let Err(e) = std::fs::create_dir_all(dir) {
            warn!(error = %e, "failed to create dir for wallet_perf");
            return;
        }
        let path = dir.join("wallet_perf.json");
        match serde_json::to_string_pretty(&self.wallet_perf) {
            Ok(json) => {
                let tmp = path.with_extension("json.tmp");
                if let Err(e) = std::fs::write(&tmp, &json) {
                    warn!(error = %e, "failed to write wallet_perf.json.tmp");
                    return;
                }
                if let Err(e) = std::fs::rename(&tmp, &path) {
                    warn!(error = %e, "failed to rename wallet_perf.json.tmp");
                }
            }
            Err(e) => warn!(error = %e, "failed to serialize wallet_perf"),
        }
    }

    /// Load wallet performance data from JSON.
    pub(crate) fn load_wallet_perf(&mut self) {
        let path = std::path::Path::new(&self.config.data_dir).join("wallet_perf.json");
        if !path.exists() {
            return;
        }
        match std::fs::read_to_string(&path) {
            Ok(data) => match serde_json::from_str(&data) {
                Ok(perf) => {
                    self.wallet_perf = perf;
                    info!(
                        wallets = self.wallet_perf.len(),
                        "loaded wallet performance data"
                    );
                }
                Err(e) => warn!(error = %e, "failed to parse wallet_perf.json"),
            },
            Err(e) => warn!(error = %e, "failed to read wallet_perf.json"),
        }
    }

    /// Scan for newly-closed CopyTrade positions and record their outcomes.
    /// Called at each persist point to catch exits from all code paths (hard stop,
    /// stagnation, age-expired, trailing stop, trigger fills, etc.) without needing
    /// hooks at every individual exit site.
    pub(crate) fn flush_wallet_perf_for_closed_positions(&mut self) {
        // Collect data first to avoid borrow conflict
        let closed_data: Vec<(String, String, Decimal)> = self
            .positions
            .all_positions()
            .iter()
            .filter(|p| {
                matches!(p.status, PositionStatus::Closed(_))
                    && p.pnl_accumulated
                    && !self.wallet_perf_recorded.contains(&p.id)
            })
            .filter_map(|p| {
                let tag = p.source_tag.as_ref()?;
                let wallet = Self::extract_copy_wallet(tag)?;
                let total_exits: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
                let pnl = total_exits - p.entry_amount_usd;
                Some((p.id.clone(), wallet, pnl))
            })
            .collect();

        for (pos_id, wallet, pnl) in closed_data {
            self.record_wallet_outcome(&wallet, pnl);
            self.wallet_perf_recorded.insert(pos_id);
        }
    }

    /// Build a summary of wallet performance for the status snapshot.
    pub(crate) fn wallet_perf_summary(&self) -> Vec<(String, u32, u32, u32, Decimal)> {
        let mut entries: Vec<_> = self
            .wallet_perf
            .iter()
            .filter(|(_, p)| p.entries > 0)
            .map(|(wallet, p)| {
                let short = if wallet.len() > 8 {
                    format!("{}..{}", &wallet[..4], &wallet[wallet.len() - 4..])
                } else {
                    wallet.clone()
                };
                (short, p.entries, p.wins, p.losses, p.total_pnl_usd)
            })
            .collect();
        // Sort by PnL ascending (worst first) so toxic wallets are visible
        entries.sort_by(|a, b| a.4.cmp(&b.4));
        entries
    }
}
