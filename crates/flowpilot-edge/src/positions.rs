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
        token_decimals: u8,
    ) -> Position {
        let position = Position {
            id: uuid::Uuid::new_v4().to_string(),
            mint,
            symbol,
            entry_price,
            entry_amount_usd: invested_usd,
            token_amount,
            remaining_tokens: token_amount,
            token_decimals,
            current_price: entry_price,
            highest_price: entry_price,
            pnl_pct: dec!(0),
            trigger_orders,
            partial_exits: Vec::new(),
            opened_at: chrono::Utc::now().timestamp(),
            status: PositionStatus::Open,
            exit_retry_count: 0,
        };
        self.positions.push(position.clone());
        position
    }

    /// Update the current price for a position.
    pub fn update_price(&mut self, mint: &str, current_price: Decimal) {
        for pos in &mut self.positions {
            let is_open = matches!(
                pos.status,
                PositionStatus::Open | PositionStatus::PartiallyExited | PositionStatus::NeedsExitPlacement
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

    /// Mark the most recent Open position for a mint as NeedsExitPlacement.
    pub fn mark_needs_exit_placement_by_mint(&mut self, mint: &str) {
        if let Some(pos) = self
            .positions
            .iter_mut()
            .rev()
            .find(|p| p.mint == mint && p.status == PositionStatus::Open)
        {
            pos.status = PositionStatus::NeedsExitPlacement;
        }
    }

    /// Increment the exit retry counter for a position and return the new count.
    pub fn increment_exit_retry(&mut self, id: &str) -> u32 {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.exit_retry_count += 1;
            pos.exit_retry_count
        } else {
            0
        }
    }

    /// Get clones of positions that need exit placement retries.
    pub fn positions_needing_exits(&self) -> Vec<Position> {
        self.positions
            .iter()
            .filter(|p| p.status == PositionStatus::NeedsExitPlacement)
            .cloned()
            .collect()
    }

    /// Attach trigger orders to a position by ID.
    pub fn attach_trigger_orders(&mut self, id: &str, orders: Vec<TriggerOrder>) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.trigger_orders = orders;
        }
    }

    /// Set position status by ID.
    pub fn set_status(&mut self, id: &str, status: PositionStatus) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.status = status;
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
            PositionStatus::Open | PositionStatus::PartiallyExited | PositionStatus::NeedsExitPlacement
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EdgeConfig;
    use rust_decimal_macros::dec;
    use tempfile::TempDir;

    fn make_config(max_positions: usize, tmp_dir: &TempDir) -> EdgeConfig {
        EdgeConfig {
            enabled: true,
            scan_interval_secs: 300,
            max_positions,
            total_budget_usd: dec!(100.00),
            min_signal_score: 0.3,
            min_liquidity_usd: 10_000.0,
            min_volume_24h: 5_000.0,
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15.0),
            take_profit_tier1_pct: dec!(50.0),
            take_profit_tier2_pct: dec!(100.0),
            take_profit_tier3_pct: dec!(200.0),
            max_position_age_hours: 48,
            circuit_breaker_pct: dec!(20.0),
            max_slippage_bps: 100,
            copy_trade_enabled: false,
            copy_wallets: vec![],
            copy_fixed_amount_usd: dec!(10.0),
            paper_mode: true,
            tokensafe_url: "http://localhost:3000".to_string(),
            tokensafe_api_key: None,
            jupiter_api_key: None,
            helius_api_key: None,
            data_dir: tmp_dir.path().to_str().unwrap().to_string(),
            tokensafe_enabled: true,
        }
    }

    fn make_trigger_order(
        order_id: &str,
        tier: ExitTier,
        amount: u64,
        target_price: Decimal,
    ) -> TriggerOrder {
        TriggerOrder {
            order_id: order_id.to_string(),
            mint: "MINT-A".to_string(),
            side: crate::types::OrderSide::Sell,
            amount,
            target_price,
            status: TriggerOrderStatus::Open,
            tier: Some(tier),
            created_at: 0,
        }
    }

    #[test]
    fn open_position_with_triggers() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        let orders = vec![
            make_trigger_order("ORD-1", ExitTier::TakeProfit1, 330, dec!(1.50)),
            make_trigger_order("ORD-2", ExitTier::TrailingStop, 1000, dec!(0.85)),
        ];
        let pos = mgr.open_position(
            "MINT-A".to_string(),
            "TKN".to_string(),
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            orders.clone(),
            9,
        );

        assert_eq!(pos.trigger_orders.len(), 2);
        assert_eq!(pos.remaining_tokens, dec!(1000));
        assert_eq!(pos.status, PositionStatus::Open);
        assert_eq!(mgr.open_count(), 1);
    }

    #[test]
    fn update_price_open_and_partially_exited() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Open position
        let pos = mgr.open_position(
            "MINT-B".to_string(),
            "TKN".to_string(),
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![],
            9,
        );
        let id = pos.id.clone();

        // Update price while Open
        mgr.update_price("MINT-B", dec!(1.50));
        let updated = mgr.open_positions();
        assert_eq!(updated[0].current_price, dec!(1.50));
        assert_eq!(updated[0].highest_price, dec!(1.50));

        // Transition to PartiallyExited by recording a fill
        drop(updated);
        // Add a trigger order first so record_trigger_fill can find it
        {
            let pos_mut = mgr.positions.iter_mut().find(|p| p.id == id).unwrap();
            pos_mut.trigger_orders.push(make_trigger_order(
                "ORD-X",
                ExitTier::TakeProfit1,
                333,
                dec!(1.50),
            ));
        }
        mgr.record_trigger_fill(&id, "ORD-X", dec!(499.50), "SIG".to_string());

        // Update price while PartiallyExited
        mgr.update_price("MINT-B", dec!(2.00));
        let open = mgr.open_positions();
        assert_eq!(open[0].current_price, dec!(2.00));
        assert_eq!(open[0].highest_price, dec!(2.00));
    }

    #[test]
    fn record_trigger_fill_reduces_remaining() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        let pos = mgr.open_position(
            "MINT-C".to_string(),
            "TKN".to_string(),
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "ORD-1",
                ExitTier::TakeProfit1,
                333,
                dec!(1.50),
            )],
            9,
        );
        let id = pos.id.clone();

        mgr.record_trigger_fill(&id, "ORD-1", dec!(499.50), "SIG-A".to_string());

        let pos_ref = mgr.open_positions();
        let p = pos_ref.iter().find(|p| p.id == id).unwrap();
        // 1000 - 333 = 667
        assert_eq!(p.remaining_tokens, dec!(1000) - dec!(333));
        assert_eq!(p.partial_exits.len(), 1);
        assert_eq!(p.status, PositionStatus::PartiallyExited);
    }

    #[test]
    fn record_trigger_fill_all_closes_position() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Position with token_amount = 1000, single order selling all 1000
        let pos = mgr.open_position(
            "MINT-D".to_string(),
            "TKN".to_string(),
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "ORD-FINAL",
                ExitTier::TakeProfit3,
                1000,
                dec!(3.00),
            )],
            9,
        );
        let id = pos.id.clone();

        mgr.record_trigger_fill(&id, "ORD-FINAL", dec!(3000.00), "SIG-FINAL".to_string());

        // Should be closed now
        assert_eq!(mgr.open_count(), 0);
        let all = &mgr.positions;
        let p = all.iter().find(|p| p.id == id).unwrap();
        assert_eq!(p.status, PositionStatus::Closed(CloseReason::TakeProfit));
    }

    #[test]
    fn should_update_trailing_stop_new_high() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // trailing_stop_pct = 15.0, so floor = highest * 0.85
        // If highest_price = 2.00, current floor should be 1.70
        // We'll place stop at 1.50 (below 1.70), so new floor is higher -> update
        let pos = mgr.open_position(
            "MINT-E".to_string(),
            "TKN".to_string(),
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "STOP-1",
                ExitTier::TrailingStop,
                1000,
                dec!(1.50),
            )],
            9,
        );
        let id = pos.id.clone();

        // Simulate new high
        mgr.update_price("MINT-E", dec!(2.00));

        let result = mgr.should_update_trailing_stop(&id);
        assert!(
            result.is_some(),
            "should want to update trailing stop after new high"
        );
        let (new_floor, old_id) = result.unwrap();
        assert_eq!(old_id, "STOP-1");
        // new_floor = 2.00 * (1 - 15/100) = 2.00 * 0.85 = 1.70
        assert_eq!(
            new_floor,
            dec!(2.00) * (Decimal::ONE - dec!(15.0) / dec!(100))
        );
    }

    #[test]
    fn should_update_trailing_stop_no_new_high() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Place stop at 0.85 (= 1.00 * 0.85), which is already the floor for entry=1.00
        let pos = mgr.open_position(
            "MINT-F".to_string(),
            "TKN".to_string(),
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "STOP-2",
                ExitTier::TrailingStop,
                1000,
                dec!(0.85),
            )],
            9,
        );
        let id = pos.id.clone();

        // Price went DOWN — no new high, floor stays same
        mgr.update_price("MINT-F", dec!(0.90));

        let result = mgr.should_update_trailing_stop(&id);
        // highest_price is still 1.00 (entry), new_floor = 1.00 * 0.85 = 0.85
        // current floor is also 0.85 -> no update needed
        assert!(
            result.is_none(),
            "should NOT update when no new high was made"
        );
    }

    #[test]
    fn calculate_position_size_divides_evenly() {
        let tmp = TempDir::new().unwrap();
        let mgr = EdgePositionManager::new(make_config(4, &tmp));

        // No open positions: 4 slots, $100 available -> $25 each
        let size = mgr.calculate_position_size(dec!(100.00));
        assert_eq!(size, dec!(25.00));
    }

    #[test]
    fn calculate_position_size_zero_when_full() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(2, &tmp));

        // Fill both slots
        mgr.open_position(
            "MINT-G1".to_string(),
            "T1".to_string(),
            dec!(1.0),
            dec!(50.0),
            dec!(50),
            vec![],
            9,
        );
        mgr.open_position(
            "MINT-G2".to_string(),
            "T2".to_string(),
            dec!(1.0),
            dec!(50.0),
            dec!(50),
            vec![],
            9,
        );

        assert_eq!(mgr.open_count(), 2);
        let size = mgr.calculate_position_size(dec!(100.00));
        assert_eq!(size, Decimal::ZERO);
    }

    #[test]
    fn estimate_portfolio_value() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Position 1: 500 tokens @ $2.00 = $1000
        mgr.open_position(
            "MINT-H1".to_string(),
            "T1".to_string(),
            dec!(2.00),
            dec!(1000.0),
            dec!(500),
            vec![],
            9,
        );
        // Position 2: 200 tokens @ $5.00 = $1000
        mgr.open_position(
            "MINT-H2".to_string(),
            "T2".to_string(),
            dec!(5.00),
            dec!(1000.0),
            dec!(200),
            vec![],
            9,
        );

        let value = mgr.estimate_portfolio_value();
        // current_price defaults to entry_price
        // 500*2.00 + 200*5.00 = 1000 + 1000 = 2000
        assert_eq!(value, dec!(2000.0));
    }

    #[test]
    fn save_load_round_trip() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Open a position with nested structure
        let orders = vec![
            make_trigger_order("ORD-TP1", ExitTier::TakeProfit1, 333, dec!(1.50)),
            make_trigger_order("ORD-STOP", ExitTier::TrailingStop, 1000, dec!(0.85)),
        ];
        let pos = mgr.open_position(
            "MINT-I".to_string(),
            "TKN-I".to_string(),
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            orders,
            9,
        );
        let pos_id = pos.id.clone();

        // Add a partial exit
        {
            let p = mgr.positions.iter_mut().find(|p| p.id == pos_id).unwrap();
            p.partial_exits.push(PartialExit {
                tier: ExitTier::TakeProfit1,
                amount_sold: dec!(333),
                usd_received: dec!(499.50),
                signature: "SIG-RT".to_string(),
                timestamp: 1_700_001_000,
            });
            p.status = PositionStatus::PartiallyExited;
        }

        // Save to disk
        mgr.save().expect("save should succeed");

        // Load into a new manager
        let mut mgr2 = EdgePositionManager::new(make_config(4, &tmp));
        mgr2.load().expect("load should succeed");

        assert_eq!(mgr2.positions.len(), 1);
        let loaded = &mgr2.positions[0];
        assert_eq!(loaded.id, pos_id);
        assert_eq!(loaded.mint, "MINT-I");
        assert_eq!(loaded.entry_price, dec!(1.00));
        assert_eq!(loaded.trigger_orders.len(), 2);
        assert_eq!(loaded.partial_exits.len(), 1);
        assert_eq!(loaded.partial_exits[0].usd_received, dec!(499.50));
        assert_eq!(loaded.status, PositionStatus::PartiallyExited);
    }
}
