//! Position tracking with trigger order lifecycle management.
//!
//! Manages edge trading positions with graduated exit tiers, partial exit
//! tracking, and JSON persistence for crash recovery.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::path::Path;
use tracing::{debug, info};

use crate::config::EdgeConfig;
use crate::types::{
    CloseReason, ExitTier, PartialExit, Position, PositionStatus, TriggerOrder, TriggerOrderStatus,
};

/// Manages the lifecycle of edge trading positions.
pub struct EdgePositionManager {
    positions: Vec<Position>,
    config: EdgeConfig,
}

impl EdgePositionManager {
    /// Create a new position manager.
    pub fn new(config: EdgeConfig) -> Self {
        Self {
            positions: Vec::new(),
            config,
        }
    }

    /// Open a new position with trigger order references.
    pub fn open_position(
        &mut self,
        mint: String,
        symbol: String,
        entry_price: Decimal,
        invested_usd: Decimal,
        token_amount: Decimal,
        trigger_orders: Vec<TriggerOrder>,
    ) -> Position {
        let position = Position {
            id: uuid::Uuid::new_v4().to_string(),
            mint,
            symbol,
            entry_price,
            entry_amount_usd: invested_usd,
            token_amount,
            remaining_tokens: token_amount,
            current_price: entry_price,
            highest_price: entry_price,
            pnl_pct: dec!(0),
            trigger_orders,
            partial_exits: Vec::new(),
            opened_at: chrono::Utc::now().timestamp(),
            status: PositionStatus::Open,
        };
        self.positions.push(position.clone());
        position
    }

    /// Update the current price for a position.
    pub fn update_price(&mut self, mint: &str, current_price: Decimal) {
        for pos in &mut self.positions {
            let is_open = matches!(
                pos.status,
                PositionStatus::Open | PositionStatus::PartiallyExited
            );
            if pos.mint != mint || !is_open {
                continue;
            }
            pos.current_price = current_price;
            if current_price > pos.highest_price {
                pos.highest_price = current_price;
            }
            if pos.entry_price > Decimal::ZERO {
                pos.pnl_pct = (current_price - pos.entry_price) / pos.entry_price * dec!(100);
            }
        }
    }

    /// Check if a position should update its trailing stop (new high made).
    /// Returns Some(new_floor_price) if the trailing stop should be raised.
    pub fn should_update_trailing_stop(&self, id: &str) -> Option<(Decimal, String)> {
        let pos = self.positions.iter().find(|p| p.id == id)?;
        if !self.is_open(&pos.status) {
            return None;
        }

        // Find the current trailing stop order
        let stop_order = pos.trigger_orders.iter().find(|o| {
            o.tier == Some(ExitTier::TrailingStop) && o.status == TriggerOrderStatus::Open
        })?;

        let current_floor = stop_order.target_price;
        let new_floor =
            pos.highest_price * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));

        // Only update if new floor is higher than current floor
        if new_floor > current_floor {
            Some((new_floor, stop_order.order_id.clone()))
        } else {
            None
        }
    }

    /// Check if a position has exceeded the max age limit.
    pub fn check_age_expired(&self, id: &str) -> bool {
        let Some(pos) = self.positions.iter().find(|p| p.id == id) else {
            return false;
        };
        if !self.is_open(&pos.status) {
            return false;
        }
        let now = chrono::Utc::now().timestamp();
        let max_age_secs = (self.config.max_position_age_hours * 3600) as i64;
        now - pos.opened_at > max_age_secs
    }

    /// Record a trigger order fill (partial exit).
    pub fn record_trigger_fill(
        &mut self,
        position_id: &str,
        order_id: &str,
        usd_received: Decimal,
        signature: String,
    ) {
        let Some(pos) = self.positions.iter_mut().find(|p| p.id == position_id) else {
            return;
        };

        // Update the trigger order status
        let mut tier = None;
        let mut amount_sold = Decimal::ZERO;
        if let Some(order) = pos
            .trigger_orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
        {
            order.status = TriggerOrderStatus::Filled;
            tier = order.tier.clone();
            amount_sold = Decimal::from(order.amount);
        }

        // Record partial exit
        if let Some(tier) = tier {
            pos.remaining_tokens -= amount_sold;
            pos.partial_exits.push(PartialExit {
                tier: tier.clone(),
                amount_sold,
                usd_received,
                signature,
                timestamp: chrono::Utc::now().timestamp(),
            });

            info!(
                position = %pos.id,
                symbol = %pos.symbol,
                exit_tier = ?tier,
                tokens_sold = %amount_sold,
                usd = %usd_received,
                remaining = %pos.remaining_tokens,
                "partial exit recorded"
            );

            // Check if all tokens are sold
            if pos.remaining_tokens <= Decimal::ZERO {
                pos.status = PositionStatus::Closed(CloseReason::TakeProfit);
            } else {
                pos.status = PositionStatus::PartiallyExited;
            }
        }
    }

    /// Update a trailing stop order reference in a position.
    pub fn update_trailing_stop_order(
        &mut self,
        position_id: &str,
        old_order_id: &str,
        new_order: TriggerOrder,
    ) {
        let Some(pos) = self.positions.iter_mut().find(|p| p.id == position_id) else {
            return;
        };

        // Mark old order as cancelled
        if let Some(old) = pos
            .trigger_orders
            .iter_mut()
            .find(|o| o.order_id == old_order_id)
        {
            old.status = TriggerOrderStatus::Cancelled;
        }

        // Add new order
        pos.trigger_orders.push(new_order);

        debug!(
            position = %pos.id,
            "updated trailing stop order"
        );
    }

    /// Close a position with the given reason.
    pub fn close_position(&mut self, id: &str, reason: CloseReason) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.status = PositionStatus::Closed(reason);
        }
    }

    /// Get all open positions (Open or PartiallyExited).
    pub fn open_positions(&self) -> Vec<&Position> {
        self.positions
            .iter()
            .filter(|p| self.is_open(&p.status))
            .collect()
    }

    /// Count of open positions.
    pub fn open_count(&self) -> usize {
        self.open_positions().len()
    }

    /// Check if we already hold a position in this mint.
    pub fn has_position(&self, mint: &str) -> bool {
        self.positions
            .iter()
            .any(|p| p.mint == mint && self.is_open(&p.status))
    }

    /// Total USD currently invested in open positions.
    pub fn total_invested(&self) -> Decimal {
        self.open_positions()
            .iter()
            .map(|p| p.entry_amount_usd)
            .sum()
    }

    /// Calculate position size for a new entry using dynamic compounding.
    /// Divides available USDC equally across remaining slots.
    pub fn calculate_position_size(&self, available_usdc: Decimal) -> Decimal {
        let remaining_slots = self.config.max_positions.saturating_sub(self.open_count());
        if remaining_slots == 0 || available_usdc <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        available_usdc / Decimal::from(remaining_slots as u64)
    }

    /// Estimate portfolio value based on current prices.
    pub fn estimate_portfolio_value(&self) -> Decimal {
        self.open_positions()
            .iter()
            .map(|p| p.remaining_tokens * p.current_price)
            .sum()
    }

    /// Persist positions to JSON file.
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = Path::new(&self.config.data_dir);
        std::fs::create_dir_all(dir)?;
        let path = dir.join("edge_positions.json");
        let json = serde_json::to_string_pretty(&self.positions)?;
        std::fs::write(&path, json)?;
        debug!(path = %path.display(), count = self.positions.len(), "positions saved");
        Ok(())
    }

    /// Load positions from JSON file.
    pub fn load(&mut self) -> anyhow::Result<()> {
        let path = Path::new(&self.config.data_dir).join("edge_positions.json");
        if path.exists() {
            let data = std::fs::read_to_string(&path)?;
            self.positions = serde_json::from_str(&data)?;
            info!(
                count = self.positions.len(),
                path = %path.display(),
                "positions loaded"
            );
        } else {
            info!(path = %path.display(), "no positions file, starting fresh");
        }
        Ok(())
    }

    /// Summary: (total_pnl, open_count, closed_count, win_rate).
    pub fn summary(&self) -> (Decimal, usize, usize, f64) {
        let open_count = self.open_count();

        let closed: Vec<&Position> = self
            .positions
            .iter()
            .filter(|p| matches!(p.status, PositionStatus::Closed(_)))
            .collect();
        let closed_count = closed.len();

        // Total realized P&L from partial exits
        let total_pnl: Decimal = self
            .positions
            .iter()
            .flat_map(|p| &p.partial_exits)
            .map(|e| e.usd_received)
            .sum::<Decimal>()
            - self
                .positions
                .iter()
                .filter(|p| matches!(p.status, PositionStatus::Closed(_)))
                .map(|p| p.entry_amount_usd)
                .sum::<Decimal>();

        let win_rate = if closed_count > 0 {
            let winners = closed
                .iter()
                .filter(|p| {
                    let exit_value: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
                    exit_value > p.entry_amount_usd
                })
                .count();
            winners as f64 / closed_count as f64
        } else {
            0.0
        };

        (total_pnl, open_count, closed_count, win_rate)
    }

    fn is_open(&self, status: &PositionStatus) -> bool {
        matches!(
            status,
            PositionStatus::Open | PositionStatus::PartiallyExited
        )
    }
}
