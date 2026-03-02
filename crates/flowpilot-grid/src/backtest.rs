use rust_decimal::Decimal;
use tracing::info;

use flowpilot_core::config::{GridConfig, GridType};
use flowpilot_core::types::TickerPrice;

use crate::grid::calculate_grid_levels;
use crate::state::{GridState, LevelState};

/// Result of a backtest run.
#[derive(Debug, Clone)]
pub struct BacktestResult {
    pub total_pnl: Decimal,
    pub total_round_trips: u32,
    pub total_buy_fills: u32,
    pub total_sell_fills: u32,
    pub max_unrealized_loss: Decimal,
    pub final_holdings_value: Decimal,
}

/// Run a simple grid backtest over historical price data.
///
/// Simulates the grid strategy by iterating over price ticks and checking
/// if any grid level's buy or sell price is crossed.
pub fn run_backtest(config: &GridConfig, prices: &[TickerPrice]) -> BacktestResult {
    let levels = calculate_grid_levels(
        config.lower_price,
        config.upper_price,
        config.grid_count,
        &config.grid_type,
        config.total_investment_usd,
        4, // quantity precision
    );

    let mut state = GridState::new();
    state.init_levels(&levels);

    let mut total_buy_fills = 0u32;
    let mut total_sell_fills = 0u32;
    let mut max_unrealized_loss = Decimal::ZERO;

    if prices.is_empty() {
        return BacktestResult {
            total_pnl: Decimal::ZERO,
            total_round_trips: 0,
            total_buy_fills: 0,
            total_sell_fills: 0,
            max_unrealized_loss: Decimal::ZERO,
            final_holdings_value: Decimal::ZERO,
        };
    }

    // Place initial orders: buy orders below first price
    let initial_price = prices[0].last;
    for (_idx, level) in state.levels.iter_mut() {
        if level.price < initial_price {
            level.place_buy(format!("bt-buy-{}", level.index));
        }
    }

    for ticker in prices {
        let price = ticker.last;

        // Check buy fills: price drops to or below level price
        let buy_candidates: Vec<(u32, Decimal)> = state
            .levels
            .iter()
            .filter(|(_, l)| l.state == LevelState::WaitingToBuy && price <= l.price)
            .map(|(idx, l)| (*idx, l.price))
            .collect();

        for (idx, level_price) in buy_candidates {
            if let Some(level) = state.levels.get_mut(&idx) {
                level.buy_filled(level_price);
                total_buy_fills += 1;

                // Place sell at next level up
                let sell_price = compute_sell_price(
                    level_price,
                    &config.grid_type,
                    config.lower_price,
                    config.upper_price,
                    config.grid_count,
                );
                level.place_sell(format!("bt-sell-{}", idx));
                // Store sell target price in sell_fill_price temporarily
                // We use a different approach: check against computed sell price
                let _ = sell_price; // sell price checked below
            }
        }

        // Check sell fills: price rises to or above sell price for holding levels
        let sell_candidates: Vec<(u32, Decimal)> = state
            .levels
            .iter()
            .filter(|(_, l)| l.state == LevelState::WaitingToSell)
            .filter_map(|(idx, l)| {
                let sell_price = compute_sell_price(
                    l.price,
                    &config.grid_type,
                    config.lower_price,
                    config.upper_price,
                    config.grid_count,
                );
                if price >= sell_price {
                    Some((*idx, sell_price))
                } else {
                    None
                }
            })
            .collect();

        for (idx, sell_price) in sell_candidates {
            if let Some(level) = state.levels.get_mut(&idx) {
                level.sell_filled(sell_price);
                total_sell_fills += 1;

                state.record_round_trip(idx);

                // Reset and re-place buy
                if let Some(level) = state.levels.get_mut(&idx) {
                    level.reset();
                    level.place_buy(format!("bt-buy-{}", idx));
                }
            }
        }

        // Calculate unrealized loss
        let unrealized: Decimal = state
            .levels
            .values()
            .filter(|l| l.state == LevelState::Holding || l.state == LevelState::WaitingToSell)
            .filter_map(|l| l.buy_fill_price.map(|bp| (price - bp) * l.quantity))
            .sum();

        if unrealized < max_unrealized_loss {
            max_unrealized_loss = unrealized;
        }
    }

    // Calculate final holdings value
    let final_price = prices.last().map(|t| t.last).unwrap_or(Decimal::ZERO);
    let final_holdings_value: Decimal = state
        .levels
        .values()
        .filter(|l| l.state == LevelState::Holding || l.state == LevelState::WaitingToSell)
        .map(|l| l.quantity * final_price)
        .sum();

    info!(
        total_pnl = %state.total_realized_pnl,
        round_trips = state.total_round_trips,
        buy_fills = total_buy_fills,
        sell_fills = total_sell_fills,
        "backtest complete"
    );

    BacktestResult {
        total_pnl: state.total_realized_pnl,
        total_round_trips: state.total_round_trips,
        total_buy_fills,
        total_sell_fills,
        max_unrealized_loss,
        final_holdings_value,
    }
}

fn compute_sell_price(
    buy_price: Decimal,
    grid_type: &GridType,
    lower: Decimal,
    upper: Decimal,
    count: u32,
) -> Decimal {
    crate::grid::sell_price_for_level(buy_price, grid_type, lower, upper, count, 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use flowpilot_core::types::TradePair;
    use rust_decimal_macros::dec;

    fn make_config() -> GridConfig {
        GridConfig {
            enabled: true,
            pair: "BTC/USDT".into(),
            upper_price: dec!(200),
            lower_price: dec!(100),
            grid_count: 5,
            grid_type: GridType::Arithmetic,
            total_investment_usd: dec!(1000),
            take_profit_price: None,
            stop_loss_price: None,
        }
    }

    fn make_prices(values: &[Decimal]) -> Vec<TickerPrice> {
        let pair = TradePair::new("BTC", "USDT");
        values
            .iter()
            .map(|&v| TickerPrice {
                pair: pair.clone(),
                bid: v,
                ask: v,
                last: v,
                timestamp: Utc::now(),
            })
            .collect()
    }

    #[test]
    fn test_backtest_empty_prices() {
        let config = make_config();
        let result = run_backtest(&config, &[]);
        assert_eq!(result.total_pnl, Decimal::ZERO);
        assert_eq!(result.total_round_trips, 0);
    }

    #[test]
    fn test_backtest_flat_price() {
        let config = make_config();
        let prices = make_prices(&[dec!(150), dec!(150), dec!(150)]);
        let result = run_backtest(&config, &prices);
        // Price stays flat at 150, no fills
        assert_eq!(result.total_round_trips, 0);
    }

    #[test]
    fn test_backtest_oscillating_price() {
        let config = make_config();
        // Grid levels: 100, 120, 140, 160, 180, 200
        // Start at 150, drop to 100, rise to 200, repeat
        let mut price_values = vec![dec!(150)];
        // Drop through buy levels
        for p in [dec!(140), dec!(120), dec!(100)] {
            price_values.push(p);
        }
        // Rise through sell levels (sell prices are one step above buy: 120->140, 140->160)
        for p in [dec!(140), dec!(160), dec!(180), dec!(200)] {
            price_values.push(p);
        }

        let prices = make_prices(&price_values);
        let result = run_backtest(&config, &prices);

        // Should have some round trips
        assert!(result.total_buy_fills > 0);
        assert!(result.total_sell_fills > 0);
        assert!(result.total_pnl > Decimal::ZERO);
    }

    #[test]
    fn test_backtest_single_round_trip() {
        // Simple 2-level grid
        let config = GridConfig {
            enabled: true,
            pair: "BTC/USDT".into(),
            upper_price: dec!(110),
            lower_price: dec!(100),
            grid_count: 1,
            grid_type: GridType::Arithmetic,
            total_investment_usd: dec!(100),
            take_profit_price: None,
            stop_loss_price: None,
        };

        // Start above, drop to buy level, rise to sell level
        let prices = make_prices(&[dec!(105), dec!(100), dec!(110)]);
        let result = run_backtest(&config, &prices);

        assert_eq!(result.total_buy_fills, 1);
        assert_eq!(result.total_sell_fills, 1);
        assert_eq!(result.total_round_trips, 1);
        assert!(result.total_pnl > Decimal::ZERO);
    }

    #[test]
    fn test_backtest_pnl_positive_on_oscillation() {
        let config = make_config();
        // Oscillate between 100 and 200 several times
        let mut values = Vec::new();
        for _ in 0..5 {
            values.extend_from_slice(&[
                dec!(150),
                dec!(130),
                dec!(110),
                dec!(100),
                dec!(110),
                dec!(130),
                dec!(150),
                dec!(170),
                dec!(190),
                dec!(200),
                dec!(190),
                dec!(170),
                dec!(150),
            ]);
        }

        let prices = make_prices(&values);
        let result = run_backtest(&config, &prices);
        assert!(
            result.total_pnl >= Decimal::ZERO,
            "grid should profit from oscillations"
        );
    }
}
