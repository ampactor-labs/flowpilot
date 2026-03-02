//! Position tracking and P&L management.
//!
//! Tracks open trading positions with entry/exit logic:
//! - Trailing stop-loss: exit when price drops X% from peak
//! - Take-profit: exit when P&L reaches target %
//! - Age limit: force-close positions held too long
//!
//! Persists to JSON file for crash recovery.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::path::Path;

use crate::config::AlphaConfig;
use crate::types::{Position, PositionStatus};

/// Manages the lifecycle of trading positions.
pub struct PositionManager {
    positions: Vec<Position>,
    config: AlphaConfig,
}

impl PositionManager {
    /// Create a new position manager.
    pub fn new(config: AlphaConfig) -> Self {
        Self {
            positions: Vec::new(),
            config,
        }
    }

    /// Open a new position and track it.
    pub fn open_position(
        &mut self,
        mint: String,
        symbol: String,
        entry_price: Decimal,
        amount_usd: Decimal,
        token_amount: Decimal,
    ) -> Position {
        let position = Position {
            id: uuid::Uuid::new_v4().to_string(),
            mint,
            symbol,
            entry_price,
            entry_amount_usd: amount_usd,
            token_amount,
            current_price: entry_price,
            highest_price: entry_price,
            pnl_pct: dec!(0),
            trailing_stop_pct: self.config.trailing_stop_pct,
            take_profit_pct: self.config.take_profit_pct,
            opened_at: chrono::Utc::now().timestamp(),
            status: PositionStatus::Open,
        };
        self.positions.push(position.clone());
        position
    }

    /// Update the current price for a position identified by mint.
    pub fn update_price(&mut self, mint: &str, current_price: Decimal) {
        if let Some(pos) = self
            .positions
            .iter_mut()
            .find(|p| p.mint == mint && p.status == PositionStatus::Open)
        {
            pos.current_price = current_price;
            if current_price > pos.highest_price {
                pos.highest_price = current_price;
            }
            pos.pnl_pct = (current_price - pos.entry_price) / pos.entry_price * dec!(100);
        }
    }

    /// Check all open positions for exit conditions.
    /// Returns positions that should be closed along with the exit reason.
    pub fn check_exits(&self) -> Vec<(Position, PositionStatus)> {
        let now = chrono::Utc::now().timestamp();
        let mut exits = Vec::new();

        for pos in &self.positions {
            if pos.status != PositionStatus::Open {
                continue;
            }

            // Trailing stop: price fell too far from peak
            let trailing_threshold =
                pos.highest_price * (Decimal::ONE - pos.trailing_stop_pct / dec!(100));
            if pos.current_price < trailing_threshold {
                exits.push((pos.clone(), PositionStatus::TrailingStopHit));
                continue;
            }

            // Take profit: P&L reached target
            if pos.pnl_pct >= pos.take_profit_pct {
                exits.push((pos.clone(), PositionStatus::TakeProfitHit));
                continue;
            }

            // Age expired: held too long
            let max_age_secs = (self.config.max_position_age_hours * 3600) as i64;
            if now - pos.opened_at > max_age_secs {
                exits.push((pos.clone(), PositionStatus::AgeExpired));
            }
        }

        exits
    }

    /// Close a position by setting its status.
    pub fn close_position(&mut self, id: &str, status: PositionStatus) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.status = status;
        }
    }

    /// Get all currently open positions.
    pub fn open_positions(&self) -> Vec<&Position> {
        self.positions
            .iter()
            .filter(|p| p.status == PositionStatus::Open)
            .collect()
    }

    /// Calculate remaining budget available for new positions.
    pub fn available_budget(&self) -> Decimal {
        let used: Decimal = self
            .open_positions()
            .iter()
            .map(|p| p.entry_amount_usd)
            .sum();
        self.config.total_budget_usd - used
    }

    /// Persist positions to a JSON file on disk.
    pub fn save(&self, data_dir: &str) -> anyhow::Result<()> {
        let dir = Path::new(data_dir);
        std::fs::create_dir_all(dir)?;
        let path = dir.join("alpha_positions.json");
        let json = serde_json::to_string_pretty(&self.positions)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    /// Load positions from a JSON file on disk.
    pub fn load(&mut self, data_dir: &str) -> anyhow::Result<()> {
        let path = Path::new(data_dir).join("alpha_positions.json");
        if path.exists() {
            let data = std::fs::read_to_string(&path)?;
            self.positions = serde_json::from_str(&data)?;
            tracing::info!(
                "Loaded {} positions from {}",
                self.positions.len(),
                path.display()
            );
        } else {
            tracing::info!(
                "No existing positions file at {}, starting fresh",
                path.display()
            );
        }
        Ok(())
    }

    /// Get a summary of all positions: (total_pnl, open_count, closed_count, win_rate).
    pub fn summary(&self) -> (Decimal, usize, usize, f64) {
        let total_pnl: Decimal = self
            .positions
            .iter()
            .map(|p| (p.current_price - p.entry_price) * p.token_amount)
            .sum();

        let open_count = self
            .positions
            .iter()
            .filter(|p| p.status == PositionStatus::Open)
            .count();

        let closed: Vec<&Position> = self
            .positions
            .iter()
            .filter(|p| p.status != PositionStatus::Open)
            .collect();

        let closed_count = closed.len();

        let win_rate = if closed_count > 0 {
            let winners = closed
                .iter()
                .filter(|p| p.current_price > p.entry_price)
                .count();
            winners as f64 / closed_count as f64
        } else {
            0.0
        };

        (total_pnl, open_count, closed_count, win_rate)
    }
}
