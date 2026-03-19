//! Async integration tests for the risk management pipeline.
//!
//! Tests the full check_order → record_trade → check_order flow
//! that guards every real-money order in production.

use chrono::Utc;
use flowpilot_core::config::RiskConfig;
use flowpilot_core::traits::RiskGate;
use flowpilot_core::types::*;
use flowpilot_risk::RiskManager;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

fn config() -> RiskConfig {
    RiskConfig {
        max_drawdown_pct: dec!(20),
        max_position_pct: dec!(25),
        daily_loss_limit_usd: dec!(500),
        max_open_orders: 10,
        circuit_breaker_cooldown_secs: 60,
    }
}

fn portfolio(value: Decimal, drawdown_pct: Decimal, open_orders: usize) -> Portfolio {
    let mut p = Portfolio::new();
    p.total_value_usd = value;
    p.current_drawdown_pct = drawdown_pct;
    for i in 0..open_orders {
        p.open_orders.push(Order {
            id: format!("o{i}"),
            client_order_id: format!("c{i}"),
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: dec!(50000),
            quantity: dec!(0.001),
            filled_quantity: dec!(0),
            status: OrderStatus::New,
            created_at: Utc::now(),
        });
    }
    p
}

fn order(price: Decimal, qty: Decimal) -> NewOrder {
    NewOrder {
        pair: TradePair::new("BTC", "USDT"),
        side: OrderSide::Buy,
        order_type: OrderType::Limit,
        price: Some(price),
        quantity: qty,
        client_order_id: "test-order".into(),
    }
}

fn trade(side: OrderSide, price: Decimal, qty: Decimal) -> Trade {
    Trade {
        id: "t1".into(),
        order_id: "o1".into(),
        pair: TradePair::new("BTC", "USDT"),
        side,
        price,
        quantity: qty,
        fee: dec!(0.01),
        fee_asset: "USDT".into(),
        timestamp: Utc::now(),
        strategy: "test".into(),
    }
}

// ── Full pipeline: buy → sell at loss → daily limit blocks next order ──

#[tokio::test]
async fn daily_loss_pipeline_blocks_after_threshold() {
    let mut rm = RiskManager::new(&config());
    let p = portfolio(dec!(10000), dec!(0), 0);

    // Buy 1 BTC at 50k
    rm.record_trade(&trade(OrderSide::Buy, dec!(50000), dec!(1)));

    // Sell 1 BTC at 49k → $1000 loss (but daily limit is $500, so this exceeds)
    // Wait — the loss per unit is $1000, but daily_loss_limit is $500
    // After this sell, daily loss = $1000, which exceeds the $500 limit
    rm.record_trade(&trade(OrderSide::Sell, dec!(49000), dec!(1)));

    // Next order should be rejected by daily loss limit
    let decision = rm.check_order(&order(dec!(50000), dec!(0.001)), &p).await;
    assert!(
        matches!(decision, RiskDecision::Rejected { reason } if reason.contains("daily loss")),
        "expected daily loss rejection, got {:?}",
        decision
    );
}

#[tokio::test]
async fn partial_close_records_proportional_loss() {
    let mut rm = RiskManager::new(&config());
    let p = portfolio(dec!(10000), dec!(0), 0);

    // Buy 2 BTC at 50k
    rm.record_trade(&trade(OrderSide::Buy, dec!(50000), dec!(2)));

    // Sell 0.5 BTC at 49k → loss = (50k - 49k) * 0.5 = $500
    rm.record_trade(&trade(OrderSide::Sell, dec!(49000), dec!(0.5)));

    // Daily loss is exactly $500 — should now be at limit
    let decision = rm.check_order(&order(dec!(50000), dec!(0.001)), &p).await;
    assert!(
        matches!(decision, RiskDecision::Rejected { reason } if reason.contains("daily loss")),
        "expected daily loss rejection at exactly $500, got {:?}",
        decision
    );
}

#[tokio::test]
async fn profitable_sell_does_not_increase_daily_loss() {
    let mut rm = RiskManager::new(&config());
    let p = portfolio(dec!(10000), dec!(0), 0);

    // Buy at 50k, sell at 55k → profit, not loss
    rm.record_trade(&trade(OrderSide::Buy, dec!(50000), dec!(1)));
    rm.record_trade(&trade(OrderSide::Sell, dec!(55000), dec!(1)));

    // Should still be approved — no loss recorded
    let decision = rm.check_order(&order(dec!(50000), dec!(0.001)), &p).await;
    assert!(
        matches!(decision, RiskDecision::Approved),
        "profitable trade should not block, got {:?}",
        decision
    );
}

// ── Circuit breaker + stop-loss interaction ──

#[tokio::test]
async fn circuit_breaker_trips_on_drawdown() {
    let rm = RiskManager::new(&config());
    let p = portfolio(dec!(10000), dec!(25), 0); // 25% > 20% max

    let decision = rm.check_order(&order(dec!(50000), dec!(0.001)), &p).await;
    assert!(
        matches!(decision, RiskDecision::Rejected { reason } if reason.contains("drawdown")),
        "expected circuit breaker rejection, got {:?}",
        decision
    );
}

#[tokio::test]
async fn stop_loss_evaluated_on_each_check() {
    let mut rm = RiskManager::new(&config());
    rm.add_stop_loss(dec!(10)); // 10% stop-loss

    // First check with 5% drawdown — should pass
    let p1 = portfolio(dec!(10000), dec!(5), 0);
    let d1 = rm.check_order(&order(dec!(50000), dec!(0.001)), &p1).await;
    assert!(matches!(d1, RiskDecision::Approved));

    // Second check with 15% drawdown — stop-loss should trigger
    let p2 = portfolio(dec!(10000), dec!(15), 0);
    let d2 = rm.check_order(&order(dec!(50000), dec!(0.001)), &p2).await;
    assert!(
        matches!(d2, RiskDecision::Rejected { reason } if reason.contains("stop-loss")),
        "expected stop-loss rejection at 15% drawdown, got {:?}",
        d2
    );

    // Third check with 3% drawdown — stop-loss stays triggered (latched)
    let p3 = portfolio(dec!(10000), dec!(3), 0);
    let d3 = rm.check_order(&order(dec!(50000), dec!(0.001)), &p3).await;
    assert!(
        matches!(d3, RiskDecision::Rejected { reason } if reason.contains("stop-loss")),
        "stop-loss should remain latched, got {:?}",
        d3
    );
}

// ── Position sizing ──

#[tokio::test]
async fn oversized_order_gets_reduced() {
    let rm = RiskManager::new(&config());
    // 25% of 10k = 2500 max notional. Order for 5000 → should reduce
    let p = portfolio(dec!(10000), dec!(0), 0);
    let big_order = order(dec!(50000), dec!(0.1)); // 0.1 * 50k = 5000

    let decision = rm.check_order(&big_order, &p).await;
    match decision {
        RiskDecision::ReduceSize { max_quantity } => {
            let max_notional = max_quantity * dec!(50000);
            assert!(
                max_notional <= dec!(2500),
                "reduced notional should be <= 2500"
            );
        }
        other => panic!("expected ReduceSize, got {:?}", other),
    }
}

#[tokio::test]
async fn market_order_uses_quantity_as_notional() {
    let rm = RiskManager::new(&config());
    let p = portfolio(dec!(10000), dec!(0), 0);
    // Market order: 5000 USDC quantity, no price. Max = 25% of 10k = 2500
    let mkt = NewOrder {
        pair: TradePair::new("TOKEN", "USDC"),
        side: OrderSide::Buy,
        order_type: OrderType::Market,
        price: None,
        quantity: dec!(5000),
        client_order_id: "mkt".into(),
    };

    let decision = rm.check_order(&mkt, &p).await;
    assert!(
        matches!(decision, RiskDecision::ReduceSize { .. }),
        "market order exceeding limit should be reduced, got {:?}",
        decision
    );
}

// ── Reset ──

#[tokio::test]
async fn reset_daily_clears_loss_and_stop_loss() {
    let mut rm = RiskManager::new(&config());
    rm.add_stop_loss(dec!(10));

    // Accumulate losses past limit
    rm.record_trade(&trade(OrderSide::Buy, dec!(50000), dec!(1)));
    rm.record_trade(&trade(OrderSide::Sell, dec!(49000), dec!(1)));

    // Trip stop-loss
    let p_bad = portfolio(dec!(10000), dec!(15), 0);
    let _ = rm
        .check_order(&order(dec!(50000), dec!(0.001)), &p_bad)
        .await;

    // Reset
    rm.reset_daily();

    // Both daily loss and stop-loss should be cleared
    let p_good = portfolio(dec!(10000), dec!(0), 0);
    let decision = rm
        .check_order(&order(dec!(50000), dec!(0.001)), &p_good)
        .await;
    assert!(
        matches!(decision, RiskDecision::Approved),
        "after reset, order should be approved, got {:?}",
        decision
    );
}
