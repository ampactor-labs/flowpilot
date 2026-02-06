use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// State of a single grid level.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum LevelState {
    /// No position and no pending order at this level.
    Empty,
    /// Buy order placed, waiting for fill.
    WaitingToBuy,
    /// Buy order filled, holding asset at this level.
    Holding,
    /// Sell order placed at the next level up, waiting for fill.
    WaitingToSell,
    /// Round-trip completed (bought and sold). Ready to cycle back.
    Completed,
}

/// State tracking for a single grid level.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridLevelState {
    pub index: u32,
    pub price: Decimal,
    pub quantity: Decimal,
    pub state: LevelState,
    pub buy_order_id: Option<String>,
    pub sell_order_id: Option<String>,
    pub buy_fill_price: Option<Decimal>,
    pub sell_fill_price: Option<Decimal>,
}

impl GridLevelState {
    pub fn new(index: u32, price: Decimal, quantity: Decimal) -> Self {
        Self {
            index,
            price,
            quantity,
            state: LevelState::Empty,
            buy_order_id: None,
            sell_order_id: None,
            buy_fill_price: None,
            sell_fill_price: None,
        }
    }

    /// Transition to WaitingToBuy when a buy order is placed.
    pub fn place_buy(&mut self, order_id: String) {
        self.state = LevelState::WaitingToBuy;
        self.buy_order_id = Some(order_id);
    }

    /// Transition to Holding when the buy order fills.
    pub fn buy_filled(&mut self, fill_price: Decimal) {
        self.state = LevelState::Holding;
        self.buy_fill_price = Some(fill_price);
    }

    /// Transition to WaitingToSell when a sell order is placed.
    pub fn place_sell(&mut self, order_id: String) {
        self.state = LevelState::WaitingToSell;
        self.sell_order_id = Some(order_id);
    }

    /// Transition to Completed when the sell order fills.
    pub fn sell_filled(&mut self, fill_price: Decimal) {
        self.state = LevelState::Completed;
        self.sell_fill_price = Some(fill_price);
    }

    /// Reset to Empty after a completed round-trip, ready for next cycle.
    pub fn reset(&mut self) {
        self.state = LevelState::Empty;
        self.buy_order_id = None;
        self.sell_order_id = None;
        self.buy_fill_price = None;
        self.sell_fill_price = None;
    }

    /// Calculate profit from a completed round-trip (sell - buy) * quantity.
    pub fn round_trip_profit(&self) -> Option<Decimal> {
        match (self.buy_fill_price, self.sell_fill_price) {
            (Some(buy), Some(sell)) => Some((sell - buy) * self.quantity),
            _ => None,
        }
    }
}

/// Full state of the grid, tracking all levels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridState {
    pub levels: BTreeMap<u32, GridLevelState>,
    pub total_realized_pnl: Decimal,
    pub total_round_trips: u32,
}

impl GridState {
    pub fn new() -> Self {
        Self {
            levels: BTreeMap::new(),
            total_realized_pnl: Decimal::ZERO,
            total_round_trips: 0,
        }
    }

    /// Initialize levels from computed grid.
    pub fn init_levels(&mut self, levels: &[crate::grid::GridLevel]) {
        self.levels.clear();
        for level in levels {
            self.levels.insert(
                level.index,
                GridLevelState::new(level.index, level.price, level.quantity),
            );
        }
    }

    /// Find the grid level that owns a particular order ID (buy or sell).
    pub fn find_level_by_order_id(&self, order_id: &str) -> Option<u32> {
        for (idx, level) in &self.levels {
            if level.buy_order_id.as_deref() == Some(order_id)
                || level.sell_order_id.as_deref() == Some(order_id)
            {
                return Some(*idx);
            }
        }
        None
    }

    /// Find the grid level that owns a particular client order ID.
    pub fn find_level_by_client_oid(&self, client_oid: &str) -> Option<u32> {
        // Client OIDs follow convention: "grid-buy-{index}" or "grid-sell-{index}"
        if let Some(suffix) = client_oid.strip_prefix("grid-buy-") {
            return suffix.parse::<u32>().ok();
        }
        if let Some(suffix) = client_oid.strip_prefix("grid-sell-") {
            return suffix.parse::<u32>().ok();
        }
        None
    }

    /// Record a completed round-trip and accumulate P&L.
    pub fn record_round_trip(&mut self, level_index: u32) {
        if let Some(level) = self.levels.get(&level_index)
            && let Some(profit) = level.round_trip_profit()
        {
            self.total_realized_pnl += profit;
            self.total_round_trips += 1;
        }
    }

    /// Get count of levels in each state.
    pub fn state_summary(&self) -> StateSummary {
        let mut summary = StateSummary::default();
        for level in self.levels.values() {
            match level.state {
                LevelState::Empty => summary.empty += 1,
                LevelState::WaitingToBuy => summary.waiting_to_buy += 1,
                LevelState::Holding => summary.holding += 1,
                LevelState::WaitingToSell => summary.waiting_to_sell += 1,
                LevelState::Completed => summary.completed += 1,
            }
        }
        summary
    }
}

impl Default for GridState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Default)]
pub struct StateSummary {
    pub empty: u32,
    pub waiting_to_buy: u32,
    pub holding: u32,
    pub waiting_to_sell: u32,
    pub completed: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::GridLevel;
    use rust_decimal_macros::dec;

    #[test]
    fn test_level_state_transitions() {
        let mut level = GridLevelState::new(0, dec!(100), dec!(1));
        assert_eq!(level.state, LevelState::Empty);

        level.place_buy("order-1".into());
        assert_eq!(level.state, LevelState::WaitingToBuy);
        assert_eq!(level.buy_order_id.as_deref(), Some("order-1"));

        level.buy_filled(dec!(100));
        assert_eq!(level.state, LevelState::Holding);
        assert_eq!(level.buy_fill_price, Some(dec!(100)));

        level.place_sell("order-2".into());
        assert_eq!(level.state, LevelState::WaitingToSell);
        assert_eq!(level.sell_order_id.as_deref(), Some("order-2"));

        level.sell_filled(dec!(110));
        assert_eq!(level.state, LevelState::Completed);
        assert_eq!(level.sell_fill_price, Some(dec!(110)));
    }

    #[test]
    fn test_round_trip_profit() {
        let mut level = GridLevelState::new(0, dec!(100), dec!(2));
        level.buy_filled(dec!(100));
        level.sell_filled(dec!(110));
        assert_eq!(level.round_trip_profit(), Some(dec!(20)));
    }

    #[test]
    fn test_round_trip_profit_none_if_incomplete() {
        let level = GridLevelState::new(0, dec!(100), dec!(1));
        assert_eq!(level.round_trip_profit(), None);
    }

    #[test]
    fn test_level_reset() {
        let mut level = GridLevelState::new(0, dec!(100), dec!(1));
        level.place_buy("o1".into());
        level.buy_filled(dec!(100));
        level.place_sell("o2".into());
        level.sell_filled(dec!(110));

        level.reset();
        assert_eq!(level.state, LevelState::Empty);
        assert!(level.buy_order_id.is_none());
        assert!(level.sell_order_id.is_none());
        assert!(level.buy_fill_price.is_none());
        assert!(level.sell_fill_price.is_none());
    }

    #[test]
    fn test_grid_state_init_levels() {
        let mut state = GridState::new();
        let levels = vec![
            GridLevel {
                index: 0,
                price: dec!(100),
                quantity: dec!(1),
            },
            GridLevel {
                index: 1,
                price: dec!(110),
                quantity: dec!(1),
            },
            GridLevel {
                index: 2,
                price: dec!(120),
                quantity: dec!(1),
            },
        ];
        state.init_levels(&levels);
        assert_eq!(state.levels.len(), 3);
        assert_eq!(state.levels[&0].price, dec!(100));
        assert_eq!(state.levels[&2].price, dec!(120));
    }

    #[test]
    fn test_find_level_by_order_id() {
        let mut state = GridState::new();
        let levels = vec![
            GridLevel {
                index: 0,
                price: dec!(100),
                quantity: dec!(1),
            },
            GridLevel {
                index: 1,
                price: dec!(110),
                quantity: dec!(1),
            },
        ];
        state.init_levels(&levels);
        state.levels.get_mut(&0).unwrap().place_buy("buy-0".into());
        state
            .levels
            .get_mut(&1)
            .unwrap()
            .place_sell("sell-1".into());

        assert_eq!(state.find_level_by_order_id("buy-0"), Some(0));
        assert_eq!(state.find_level_by_order_id("sell-1"), Some(1));
        assert_eq!(state.find_level_by_order_id("unknown"), None);
    }

    #[test]
    fn test_find_level_by_client_oid() {
        let state = GridState::new();
        assert_eq!(state.find_level_by_client_oid("grid-buy-3"), Some(3));
        assert_eq!(state.find_level_by_client_oid("grid-sell-7"), Some(7));
        assert_eq!(state.find_level_by_client_oid("other-id"), None);
    }

    #[test]
    fn test_record_round_trip() {
        let mut state = GridState::new();
        let levels = vec![GridLevel {
            index: 0,
            price: dec!(100),
            quantity: dec!(1),
        }];
        state.init_levels(&levels);

        let lvl = state.levels.get_mut(&0).unwrap();
        lvl.buy_filled(dec!(100));
        lvl.sell_filled(dec!(110));

        state.record_round_trip(0);
        assert_eq!(state.total_realized_pnl, dec!(10));
        assert_eq!(state.total_round_trips, 1);
    }

    #[test]
    fn test_state_summary() {
        let mut state = GridState::new();
        let levels = vec![
            GridLevel {
                index: 0,
                price: dec!(100),
                quantity: dec!(1),
            },
            GridLevel {
                index: 1,
                price: dec!(110),
                quantity: dec!(1),
            },
            GridLevel {
                index: 2,
                price: dec!(120),
                quantity: dec!(1),
            },
        ];
        state.init_levels(&levels);

        state.levels.get_mut(&0).unwrap().place_buy("b0".into());
        state.levels.get_mut(&1).unwrap().place_buy("b1".into());
        state.levels.get_mut(&1).unwrap().buy_filled(dec!(110));

        let summary = state.state_summary();
        assert_eq!(summary.empty, 1);
        assert_eq!(summary.waiting_to_buy, 1);
        assert_eq!(summary.holding, 1);
    }
}
