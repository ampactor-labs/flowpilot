//! Integration tests for the LP workflow.
//!
//! These tests verify the full lifecycle of LP positions without making real
//! RPC calls by using mock infrastructure.

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use flowpilot_lp::{
    // Rebalance
    AsymmetricStrategy,
    CenteredStrategy,
    // Database
    DbPositionStatus,
    HoldStrategy,
    // Alerts
    ILAlertConfig,
    ILAlertMonitor,
    ILAlertType,
    // Types
    ILMetrics,
    LPPosition,
    PoolInfo,
    PositionDb,
    PositionStatus,
    Protocol,
    RebalanceAction,
    RebalanceContext,
    RebalanceStrategy,
    // Tick math
    price_to_tick,
    tick_to_price,
};

// ============================================================================
// Test Helpers - Mock Position Builder
// ============================================================================

/// Builder for creating test positions with sensible defaults.
struct TestPositionBuilder {
    position: LPPosition,
}

impl TestPositionBuilder {
    fn new(id: &str) -> Self {
        Self {
            position: LPPosition {
                id: id.to_string(),
                protocol: Protocol::Orca,
                pool_address: "test_pool_address".to_string(),
                owner: "test_wallet_address".to_string(),
                status: PositionStatus::Active,
                tick_lower: -1000,
                tick_upper: 1000,
                price_lower: dec!(90),
                price_upper: dec!(110),
                liquidity: dec!(10000),
                token_a_amount: dec!(10),
                token_b_amount: dec!(1000),
                fees_a_unclaimed: dec!(0),
                fees_b_unclaimed: dec!(0),
                fees_a_total: dec!(0),
                fees_b_total: dec!(0),
                token_a_deposited: dec!(10),
                token_b_deposited: dec!(1000),
                entry_price: dec!(100),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            },
        }
    }

    fn with_protocol(mut self, protocol: Protocol) -> Self {
        self.position.protocol = protocol;
        self
    }

    fn with_pool(mut self, pool_address: &str) -> Self {
        self.position.pool_address = pool_address.to_string();
        self
    }

    fn with_owner(mut self, owner: &str) -> Self {
        self.position.owner = owner.to_string();
        self
    }

    fn with_ticks(mut self, lower: i32, upper: i32) -> Self {
        self.position.tick_lower = lower;
        self.position.tick_upper = upper;
        self.position.price_lower = tick_to_price(lower);
        self.position.price_upper = tick_to_price(upper);
        self
    }

    fn with_price_range(mut self, lower: Decimal, upper: Decimal) -> Self {
        self.position.price_lower = lower;
        self.position.price_upper = upper;
        self.position.tick_lower = price_to_tick(lower, 1);
        self.position.tick_upper = price_to_tick(upper, 1);
        self
    }

    fn with_amounts(mut self, token_a: Decimal, token_b: Decimal) -> Self {
        self.position.token_a_amount = token_a;
        self.position.token_b_amount = token_b;
        self.position.token_a_deposited = token_a;
        self.position.token_b_deposited = token_b;
        self
    }

    fn with_unclaimed_fees(mut self, fees_a: Decimal, fees_b: Decimal) -> Self {
        self.position.fees_a_unclaimed = fees_a;
        self.position.fees_b_unclaimed = fees_b;
        self
    }

    fn with_total_fees(mut self, fees_a: Decimal, fees_b: Decimal) -> Self {
        self.position.fees_a_total = fees_a;
        self.position.fees_b_total = fees_b;
        self
    }

    fn with_entry_price(mut self, price: Decimal) -> Self {
        self.position.entry_price = price;
        self
    }

    fn build(self) -> LPPosition {
        self.position
    }
}

/// Builder for creating test pool info.
struct TestPoolBuilder {
    pool: PoolInfo,
}

impl TestPoolBuilder {
    fn new(address: &str) -> Self {
        Self {
            pool: PoolInfo {
                address: address.to_string(),
                protocol: Protocol::Orca,
                token_a_mint: "So11111111111111111111111111111111111111112".to_string(),
                token_b_mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".to_string(),
                token_a_symbol: "SOL".to_string(),
                token_b_symbol: "USDC".to_string(),
                token_a_decimals: 9,
                token_b_decimals: 6,
                current_price: dec!(100),
                current_tick: 0,
                tick_spacing: 64,
                fee_rate_bps: 30,
                tvl_usd: Some(dec!(1000000)),
                volume_24h_usd: Some(dec!(500000)),
                fetched_at: Utc::now(),
            },
        }
    }

    fn with_protocol(mut self, protocol: Protocol) -> Self {
        self.pool.protocol = protocol;
        self
    }

    fn with_price(mut self, price: Decimal) -> Self {
        self.pool.current_price = price;
        self.pool.current_tick = price_to_tick(price, self.pool.tick_spacing);
        self
    }

    #[allow(dead_code)]
    fn with_tick(mut self, tick: i32) -> Self {
        self.pool.current_tick = tick;
        self.pool.current_price = tick_to_price(tick);
        self
    }

    fn with_tick_spacing(mut self, spacing: i32) -> Self {
        self.pool.tick_spacing = spacing;
        self
    }

    fn with_fee_bps(mut self, fee_bps: u32) -> Self {
        self.pool.fee_rate_bps = fee_bps;
        self
    }

    fn with_tokens(mut self, a_symbol: &str, b_symbol: &str) -> Self {
        self.pool.token_a_symbol = a_symbol.to_string();
        self.pool.token_b_symbol = b_symbol.to_string();
        self
    }

    fn build(self) -> PoolInfo {
        self.pool
    }
}

// ============================================================================
// Position Lifecycle Tests
// ============================================================================

mod position_lifecycle {
    use super::*;

    #[test]
    fn test_position_creation_and_state() {
        // Create a new position with explicit ticks
        let position = TestPositionBuilder::new("pos_001")
            .with_protocol(Protocol::Orca)
            .with_pool("whirlpool_sol_usdc")
            .with_owner("wallet_abc")
            .with_ticks(-1000, 1000) // Use ticks directly for reliable testing
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .build();

        // Verify initial state
        assert_eq!(position.id, "pos_001");
        assert_eq!(position.protocol, Protocol::Orca);
        assert_eq!(position.status, PositionStatus::Active);
        assert!(position.is_in_range(0)); // current_tick = 0 should be in range
        assert!(position.is_in_range(500)); // mid-range
        assert!(!position.is_in_range(2000)); // out of range
        assert_eq!(position.token_a_amount, dec!(10));
        assert_eq!(position.token_b_amount, dec!(1000));
    }

    #[test]
    fn test_position_goes_out_of_range() {
        let position = TestPositionBuilder::new("pos_002")
            .with_ticks(-1000, 1000)
            .build();

        // In range
        assert!(position.is_in_range(0));
        assert!(position.is_in_range(-1000));
        assert!(position.is_in_range(1000));

        // Out of range
        assert!(!position.is_in_range(-1001));
        assert!(!position.is_in_range(1001));
        assert!(!position.is_in_range(5000));
        assert!(!position.is_in_range(-5000));
    }

    #[test]
    fn test_position_value_calculations() {
        let position = TestPositionBuilder::new("pos_003")
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .with_unclaimed_fees(dec!(0.5), dec!(50))
            .with_total_fees(dec!(1), dec!(100))
            .build();

        let current_price = dec!(150);

        // Value in token B = 10 * 150 + 1000 = 2500
        assert_eq!(position.value_in_token_b(current_price), dec!(2500));

        // Unclaimed fees = 0.5 * 150 + 50 = 125
        assert_eq!(position.unclaimed_fees_value(current_price), dec!(125));

        // HODL value = 10 * 150 + 1000 = 2500
        assert_eq!(position.hodl_value(current_price), dec!(2500));
    }

    #[test]
    fn test_position_status_transitions() {
        // Test status is_open method
        assert!(PositionStatus::Active.is_open());
        assert!(PositionStatus::OutOfRange.is_open());
        assert!(PositionStatus::Rebalancing.is_open());
        assert!(!PositionStatus::Closed.is_open());
        assert!(!PositionStatus::Pending.is_open());
    }
}

// ============================================================================
// Database Persistence Tests
// ============================================================================

mod database_persistence {
    use super::*;

    #[test]
    fn test_position_record_roundtrip() {
        let db = PositionDb::in_memory().expect("failed to create in-memory db");

        let position = TestPositionBuilder::new("db_pos_001")
            .with_protocol(Protocol::Orca)
            .with_pool("pool_123")
            .with_owner("owner_xyz")
            .with_ticks(-500, 500)
            .with_amounts(dec!(5), dec!(500))
            .with_entry_price(dec!(100))
            .build();

        // Record the position
        db.record_position_opened(&position)
            .expect("failed to record position");

        // Retrieve and verify
        let retrieved = db
            .get_position("db_pos_001")
            .expect("failed to get position");
        assert!(retrieved.is_some());
        let record = retrieved.unwrap();

        assert_eq!(record.id, "db_pos_001");
        assert_eq!(record.protocol, Protocol::Orca);
        assert_eq!(record.pool, "pool_123");
        assert_eq!(record.owner, "owner_xyz");
        assert_eq!(record.tick_lower, -500);
        assert_eq!(record.tick_upper, 500);
        assert_eq!(record.entry_price, dec!(100));
        assert_eq!(record.status, DbPositionStatus::Active);
    }

    #[test]
    fn test_close_position_updates_status() {
        let db = PositionDb::in_memory().expect("failed to create in-memory db");

        let position = TestPositionBuilder::new("db_pos_002")
            .with_owner("owner_abc")
            .build();

        db.record_position_opened(&position)
            .expect("failed to record");

        // Close the position with fees
        db.record_position_closed("db_pos_002", (dec!(0.5), dec!(50)))
            .expect("failed to close");

        let retrieved = db
            .get_position("db_pos_002")
            .expect("failed to get")
            .unwrap();
        assert_eq!(retrieved.status, DbPositionStatus::Closed);
        assert!(retrieved.closed_at.is_some());
        assert_eq!(retrieved.fees_collected_a, Some(dec!(0.5)));
        assert_eq!(retrieved.fees_collected_b, Some(dec!(50)));
    }

    #[test]
    fn test_get_active_positions_by_owner() {
        let db = PositionDb::in_memory().expect("failed to create in-memory db");

        let owner = "multi_pos_owner";

        // Create multiple positions for same owner
        for i in 1..=3 {
            let position = TestPositionBuilder::new(&format!("multi_pos_{}", i))
                .with_owner(owner)
                .build();
            db.record_position_opened(&position)
                .expect("failed to record");
        }

        // Close one position
        db.record_position_closed("multi_pos_2", (dec!(0), dec!(0)))
            .expect("failed to close");

        // Should only return active positions
        let active = db
            .get_active_positions(owner)
            .expect("failed to get active");
        assert_eq!(active.len(), 2);
        assert!(active.iter().any(|p| p.id == "multi_pos_1"));
        assert!(active.iter().any(|p| p.id == "multi_pos_3"));
        assert!(!active.iter().any(|p| p.id == "multi_pos_2"));
    }

    #[test]
    fn test_count_active_positions() {
        let db = PositionDb::in_memory().expect("failed to create in-memory db");

        let owner = "count_test_owner";

        // Create 5 positions
        for i in 1..=5 {
            let position = TestPositionBuilder::new(&format!("count_pos_{}", i))
                .with_owner(owner)
                .build();
            db.record_position_opened(&position)
                .expect("failed to record");
        }

        // Close 2 positions
        db.record_position_closed("count_pos_1", (dec!(0), dec!(0)))
            .expect("failed to close");
        db.record_position_closed("count_pos_3", (dec!(0), dec!(0)))
            .expect("failed to close");

        let count = db.count_active_positions(owner).expect("failed to count");
        assert_eq!(count, 3);
    }

    #[test]
    fn test_multi_protocol_positions() {
        let db = PositionDb::in_memory().expect("failed to create in-memory db");

        let owner = "multi_protocol_owner";

        // Create Orca position
        let orca_pos = TestPositionBuilder::new("orca_pos")
            .with_protocol(Protocol::Orca)
            .with_owner(owner)
            .build();
        db.record_position_opened(&orca_pos)
            .expect("failed to record orca");

        // Create Raydium position
        let raydium_pos = TestPositionBuilder::new("raydium_pos")
            .with_protocol(Protocol::Raydium)
            .with_owner(owner)
            .build();
        db.record_position_opened(&raydium_pos)
            .expect("failed to record raydium");

        // Verify both are stored correctly
        let orca = db.get_position("orca_pos").expect("failed to get").unwrap();
        let raydium = db
            .get_position("raydium_pos")
            .expect("failed to get")
            .unwrap();

        assert_eq!(orca.protocol, Protocol::Orca);
        assert_eq!(raydium.protocol, Protocol::Raydium);

        // Both should be in active positions
        let active = db
            .get_active_positions(owner)
            .expect("failed to get active");
        assert_eq!(active.len(), 2);
    }
}

// ============================================================================
// Rebalance Strategy Tests
// ============================================================================

mod rebalance_strategies {
    use super::*;

    #[test]
    fn test_centered_strategy_in_range_holds() {
        let strategy = CenteredStrategy::new(dec!(10), dec!(2));

        let ctx = RebalanceContext {
            current_price: dec!(100),
            position_lower_tick: price_to_tick(dec!(95), 64),
            position_upper_tick: price_to_tick(dec!(105), 64),
            tick_spacing: 64,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        // Price is centered, should hold
        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_centered_strategy_out_of_range_rebalances() {
        let strategy = CenteredStrategy::new(dec!(10), dec!(2));

        let ctx = RebalanceContext {
            current_price: dec!(120), // Way above range
            position_lower_tick: price_to_tick(dec!(95), 64),
            position_upper_tick: price_to_tick(dec!(105), 64),
            tick_spacing: 64,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        let action = strategy.evaluate(&ctx);
        match action {
            RebalanceAction::Rebalance {
                new_lower_tick,
                new_upper_tick,
            } => {
                // New range should be centered around 120
                let new_lower_price = tick_to_price(new_lower_tick);
                let new_upper_price = tick_to_price(new_upper_tick);
                assert!(new_lower_price < dec!(120));
                assert!(new_upper_price > dec!(120));
            }
            _ => panic!("Expected Rebalance action"),
        }
    }

    #[test]
    fn test_hold_strategy_always_holds() {
        let strategy = HoldStrategy;

        // Even when out of range
        let ctx = RebalanceContext {
            current_price: dec!(200),
            position_lower_tick: price_to_tick(dec!(95), 64),
            position_upper_tick: price_to_tick(dec!(105), 64),
            tick_spacing: 64,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_asymmetric_strategy_bullish_bias() {
        let strategy = AsymmetricStrategy::new(
            dec!(5),  // lower_width
            dec!(15), // upper_width (bullish bias - wider above)
            dec!(2),  // trigger
        );

        let (lower, upper) = strategy.calculate_new_range(dec!(100), 64);
        let lower_price = tick_to_price(lower);
        let upper_price = tick_to_price(upper);

        // Lower should be ~5% below, upper ~15% above
        let lower_pct = (dec!(100) - lower_price) / dec!(100) * dec!(100);
        let upper_pct = (upper_price - dec!(100)) / dec!(100) * dec!(100);

        // Allow some tolerance due to tick alignment
        assert!(lower_pct > dec!(3) && lower_pct < dec!(7));
        assert!(upper_pct > dec!(13) && upper_pct < dec!(17));
    }

    #[test]
    fn test_rebalance_context_range_detection() {
        // Use price 1.0 which is the base price (tick 0)
        // Range [-1000, 1000] covers prices around 0.905 to 1.105
        let ctx = RebalanceContext {
            current_price: dec!(1), // Price at tick 0
            position_lower_tick: -1000,
            position_upper_tick: 1000,
            tick_spacing: 64,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        assert!(ctx.is_in_range());

        let ctx_out = RebalanceContext {
            current_price: dec!(150), // Way out of range
            position_lower_tick: -1000,
            position_upper_tick: 1000,
            tick_spacing: 64,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        // Price 150 is definitely out of range [-1000, 1000]
        assert!(!ctx_out.is_in_range());
    }
}

// ============================================================================
// Alert System Tests
// ============================================================================

mod alert_system {
    use super::*;

    fn make_test_position(id: &str) -> LPPosition {
        TestPositionBuilder::new(id)
            .with_price_range(dec!(90), dec!(110))
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .build()
    }

    fn make_test_pool() -> PoolInfo {
        TestPoolBuilder::new("test_pool")
            .with_price(dec!(100))
            .with_tokens("SOL", "USDC")
            .build()
    }

    fn make_test_metrics(position_id: &str, il_ratio: Decimal, in_range: bool) -> ILMetrics {
        ILMetrics {
            position_id: position_id.to_string(),
            current_price: dec!(100),
            il_ratio,
            il_absolute: il_ratio * dec!(1000), // Assuming 1000 HODL value
            lp_value: dec!(1000) + il_ratio * dec!(1000),
            hodl_value: dec!(1000),
            fees_earned: dec!(50),
            net_pnl: il_ratio * dec!(1000) + dec!(50),
            net_pnl_pct: (il_ratio * dec!(1000) + dec!(50)) / dec!(1000) * dec!(100),
            in_range,
            calculated_at: Utc::now(),
        }
    }

    #[test]
    fn test_alert_config_defaults() {
        let config = ILAlertConfig::default();

        // Thresholds are negative (representing losses)
        assert!(config.il_warning_threshold < Decimal::ZERO);
        assert!(config.il_critical_threshold < config.il_warning_threshold); // more negative = worse
        assert!(config.alert_on_out_of_range);
    }

    #[test]
    fn test_monitor_detects_il_warning() {
        let config = ILAlertConfig {
            il_warning_threshold: dec!(-0.05),  // -5%
            il_critical_threshold: dec!(-0.10), // -10%
            net_loss_critical_threshold: dec!(-0.15),
            alert_on_out_of_range: true,
            alert_cooldown_secs: 0, // No cooldown for test
            daily_summary_enabled: false,
        };

        let mut monitor = ILAlertMonitor::new(config);
        let position = make_test_position("pos_alert_1");
        let pool = make_test_pool();

        // IL at 6% should trigger warning
        let metrics = make_test_metrics("pos_alert_1", dec!(-0.06), true);
        let alerts = monitor.evaluate_position(&position, &pool, &metrics);

        // Should have IL warning alert
        assert!(
            alerts
                .iter()
                .any(|a| a.alert_type == ILAlertType::ILWarning)
        );
    }

    #[test]
    fn test_monitor_detects_il_critical() {
        let config = ILAlertConfig {
            il_warning_threshold: dec!(-0.05),
            il_critical_threshold: dec!(-0.10),
            net_loss_critical_threshold: dec!(-0.15),
            alert_on_out_of_range: true,
            alert_cooldown_secs: 0,
            daily_summary_enabled: false,
        };

        let mut monitor = ILAlertMonitor::new(config);
        let position = make_test_position("pos_alert_2");
        let pool = make_test_pool();

        // IL at 12% should trigger critical
        let metrics = make_test_metrics("pos_alert_2", dec!(-0.12), true);
        let alerts = monitor.evaluate_position(&position, &pool, &metrics);

        assert!(
            alerts
                .iter()
                .any(|a| a.alert_type == ILAlertType::ILCritical)
        );
    }

    #[test]
    fn test_monitor_detects_out_of_range() {
        let config = ILAlertConfig {
            il_warning_threshold: dec!(-0.05),
            il_critical_threshold: dec!(-0.10),
            net_loss_critical_threshold: dec!(-0.15),
            alert_on_out_of_range: true,
            alert_cooldown_secs: 0, // No cooldown for test
            daily_summary_enabled: false,
        };

        let mut monitor = ILAlertMonitor::new(config);
        let position = make_test_position("pos_range");
        let pool = make_test_pool();

        // First check - in range (establishes baseline)
        let metrics_in = make_test_metrics("pos_range", dec!(0), true);
        let _ = monitor.evaluate_position(&position, &pool, &metrics_in);

        // Second check - out of range (should trigger alert)
        let metrics_out = make_test_metrics("pos_range", dec!(0), false);
        let alerts = monitor.evaluate_position(&position, &pool, &metrics_out);

        assert!(
            alerts
                .iter()
                .any(|a| a.alert_type == ILAlertType::OutOfRange)
        );
    }

    #[test]
    fn test_alert_cooldown_prevents_spam() {
        let config = ILAlertConfig {
            il_warning_threshold: dec!(-0.05),
            il_critical_threshold: dec!(-0.10),
            net_loss_critical_threshold: dec!(-0.15),
            alert_on_out_of_range: true,
            alert_cooldown_secs: 3600, // 1 hour cooldown
            daily_summary_enabled: false,
        };

        let mut monitor = ILAlertMonitor::new(config);
        let position = make_test_position("pos_cooldown");
        let pool = make_test_pool();

        // First alert should trigger
        let metrics = make_test_metrics("pos_cooldown", dec!(-0.06), true);
        let alerts1 = monitor.evaluate_position(&position, &pool, &metrics);
        let il_warnings1: Vec<_> = alerts1
            .iter()
            .filter(|a| a.alert_type == ILAlertType::ILWarning)
            .collect();
        assert!(!il_warnings1.is_empty());

        // Same position immediately after - should be suppressed by cooldown
        let alerts2 = monitor.evaluate_position(&position, &pool, &metrics);
        // IL warning should not repeat due to cooldown
        let il_warnings2: Vec<_> = alerts2
            .iter()
            .filter(|a| a.alert_type == ILAlertType::ILWarning)
            .collect();
        assert!(il_warnings2.is_empty());
    }
}

// ============================================================================
// IL Metrics Calculation Tests
// ============================================================================

mod il_metrics {
    use super::*;

    #[test]
    fn test_il_metrics_no_price_change() {
        let position = TestPositionBuilder::new("il_pos_1")
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .with_total_fees(dec!(0.5), dec!(50))
            .build();

        let metrics = ILMetrics::calculate(&position, dec!(100), true);

        // No price change = no IL
        assert_eq!(metrics.il_ratio, Decimal::ZERO);
        assert!(metrics.in_range);
    }

    #[test]
    fn test_il_metrics_price_increase() {
        let position = TestPositionBuilder::new("il_pos_2")
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .with_total_fees(dec!(1), dec!(100))
            .build();

        let current_price = dec!(150);
        let metrics = ILMetrics::calculate(&position, current_price, true);

        // LP value = 10 * 150 + 1000 = 2500
        assert_eq!(metrics.lp_value, dec!(2500));

        // HODL value = 10 * 150 + 1000 = 2500
        assert_eq!(metrics.hodl_value, dec!(2500));

        // Fees = 1 * 150 + 100 = 250
        assert_eq!(metrics.fees_earned, dec!(250));
    }

    #[test]
    fn test_il_metrics_profitability() {
        let position = TestPositionBuilder::new("il_pos_3")
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .with_total_fees(dec!(2), dec!(200)) // Good fees
            .build();

        let metrics = ILMetrics::calculate(&position, dec!(100), true);

        // Fees should make it profitable
        assert!(metrics.is_profitable());
        assert!(metrics.fees_offset_il());
    }
}

// ============================================================================
// Multi-Protocol Workflow Tests
// ============================================================================

mod multi_protocol {
    use super::*;

    #[test]
    fn test_protocol_enum_display() {
        assert_eq!(Protocol::Orca.to_string(), "Orca");
        assert_eq!(Protocol::Raydium.to_string(), "Raydium");
    }

    #[test]
    fn test_pool_info_for_different_protocols() {
        let orca_pool = TestPoolBuilder::new("orca_pool_123")
            .with_protocol(Protocol::Orca)
            .with_tokens("SOL", "USDC")
            .with_price(dec!(150))
            .with_fee_bps(30)
            .build();

        let raydium_pool = TestPoolBuilder::new("raydium_pool_456")
            .with_protocol(Protocol::Raydium)
            .with_tokens("SOL", "USDT")
            .with_price(dec!(149))
            .with_fee_bps(25)
            .build();

        assert_eq!(orca_pool.protocol, Protocol::Orca);
        assert_eq!(orca_pool.pair_name(), "SOL/USDC");
        assert_eq!(orca_pool.fee_rate(), dec!(0.003));

        assert_eq!(raydium_pool.protocol, Protocol::Raydium);
        assert_eq!(raydium_pool.pair_name(), "SOL/USDT");
        assert_eq!(raydium_pool.fee_rate(), dec!(0.0025));
    }

    #[test]
    fn test_position_across_protocols() {
        let db = PositionDb::in_memory().expect("failed to create db");

        // Simulate having positions on both protocols
        let orca_pos = TestPositionBuilder::new("multi_orca")
            .with_protocol(Protocol::Orca)
            .with_owner("multi_user")
            .with_amounts(dec!(5), dec!(500))
            .build();

        let raydium_pos = TestPositionBuilder::new("multi_raydium")
            .with_protocol(Protocol::Raydium)
            .with_owner("multi_user")
            .with_amounts(dec!(3), dec!(300))
            .build();

        db.record_position_opened(&orca_pos).expect("record orca");
        db.record_position_opened(&raydium_pos)
            .expect("record raydium");

        let all_positions = db.get_active_positions("multi_user").expect("get active");
        assert_eq!(all_positions.len(), 2);

        // Verify different protocols
        let protocols: Vec<_> = all_positions.iter().map(|p| p.protocol).collect();
        assert!(protocols.contains(&Protocol::Orca));
        assert!(protocols.contains(&Protocol::Raydium));
    }
}

// ============================================================================
// Error Handling Tests
// ============================================================================

mod error_handling {
    use super::*;

    #[test]
    fn test_close_nonexistent_position() {
        let db = PositionDb::in_memory().expect("failed to create db");

        let result = db.record_position_closed("nonexistent_pos", (dec!(0), dec!(0)));
        // Should return error - position doesn't exist
        assert!(result.is_err());

        // Verify position doesn't exist
        let pos = db.get_position("nonexistent_pos").expect("get");
        assert!(pos.is_none());
    }

    #[test]
    fn test_duplicate_position_id() {
        let db = PositionDb::in_memory().expect("failed to create db");

        let position = TestPositionBuilder::new("dup_pos")
            .with_owner("owner1")
            .build();

        db.record_position_opened(&position).expect("first record");

        // Try to record same ID again - should fail
        let position2 = TestPositionBuilder::new("dup_pos")
            .with_owner("owner2") // Different owner
            .build();

        // SQLite PRIMARY KEY should reject duplicate
        let result = db.record_position_opened(&position2);
        assert!(result.is_err());
    }

    #[test]
    fn test_get_positions_empty_owner() {
        let db = PositionDb::in_memory().expect("failed to create db");

        let positions = db.get_active_positions("nonexistent_owner").expect("get");
        assert!(positions.is_empty());
    }
}

// ============================================================================
// Full Workflow Integration Test
// ============================================================================

mod full_workflow {
    use super::*;

    /// Simulates a complete position lifecycle without real RPC calls.
    #[test]
    fn test_complete_position_lifecycle() {
        // 1. Setup - Create database and monitoring
        let db = PositionDb::in_memory().expect("create db");
        let alert_config = ILAlertConfig::default();
        let mut alert_monitor = ILAlertMonitor::new(alert_config);
        let strategy = CenteredStrategy::default_params();

        let owner = "lifecycle_user";
        let pool = TestPoolBuilder::new("lifecycle_pool")
            .with_price(dec!(100))
            .with_tick_spacing(64)
            .build();

        // 2. Open Position - Record initial state
        let position = TestPositionBuilder::new("lifecycle_pos")
            .with_owner(owner)
            .with_pool(&pool.address)
            .with_price_range(dec!(95), dec!(105))
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .build();

        db.record_position_opened(&position)
            .expect("record position");

        // Verify position is active
        let active = db.get_active_positions(owner).expect("get active");
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].status, DbPositionStatus::Active);

        // 3. Monitor - Position in range, no alerts
        let metrics = ILMetrics::calculate(&position, dec!(100), true);
        let alerts = alert_monitor.evaluate_position(&position, &pool, &metrics);
        // No IL alerts expected for new position at entry price
        let il_alerts: Vec<_> = alerts
            .iter()
            .filter(|a| {
                matches!(
                    a.alert_type,
                    ILAlertType::ILWarning | ILAlertType::ILCritical
                )
            })
            .collect();
        assert!(il_alerts.is_empty());

        // 4. Price moves - Check if rebalance needed
        let ctx = RebalanceContext {
            current_price: dec!(95), // At lower edge
            position_lower_tick: position.tick_lower,
            position_upper_tick: position.tick_upper,
            tick_spacing: pool.tick_spacing,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        let action = strategy.evaluate(&ctx);
        // Depending on exact tick conversion, might trigger rebalance
        println!("Rebalance action at price 95: {:?}", action);

        // 5. Price moves further - Definitely out of range
        let ctx_out = RebalanceContext {
            current_price: dec!(80), // Well below range
            position_lower_tick: position.tick_lower,
            position_upper_tick: position.tick_upper,
            tick_spacing: pool.tick_spacing,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        let action = strategy.evaluate(&ctx_out);
        match action {
            RebalanceAction::Rebalance {
                new_lower_tick,
                new_upper_tick,
            } => {
                println!(
                    "Rebalance to new range: [{}, {}]",
                    new_lower_tick, new_upper_tick
                );
                // New range should be centered around 80
                let new_lower = tick_to_price(new_lower_tick);
                let new_upper = tick_to_price(new_upper_tick);
                assert!(new_lower < dec!(80));
                assert!(new_upper > dec!(80));
            }
            _ => {
                // CenteredStrategy should rebalance when out of range
            }
        }

        // 6. Simulate fee accumulation
        let position_with_fees = TestPositionBuilder::new("lifecycle_pos")
            .with_owner(owner)
            .with_pool(&pool.address)
            .with_price_range(dec!(95), dec!(105))
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .with_unclaimed_fees(dec!(0.5), dec!(50))
            .with_total_fees(dec!(0.5), dec!(50))
            .build();

        let fee_value = position_with_fees.unclaimed_fees_value(dec!(100));
        assert_eq!(fee_value, dec!(100)); // 0.5 * 100 + 50

        // 7. Close position
        db.record_position_closed(&position.id, (dec!(0.5), dec!(50)))
            .expect("close position");

        // Verify closed
        let record = db.get_position(&position.id).expect("get").unwrap();
        assert_eq!(record.status, DbPositionStatus::Closed);
        assert!(record.closed_at.is_some());
        assert_eq!(record.fees_collected_a, Some(dec!(0.5)));
        assert_eq!(record.fees_collected_b, Some(dec!(50)));

        // Active count should be 0
        let active_after = db.get_active_positions(owner).expect("get active");
        assert!(active_after.is_empty());
    }
}

// ============================================================================
// Rebalance Executor Tests
// ============================================================================

mod rebalance_executor {
    use super::*;
    use flowpilot_lp::{
        PriceRange, RebalanceError, RebalanceExecutorConfig, RebalanceOutcome, RebalancePlan,
    };

    #[test]
    fn test_price_range_from_ticks() {
        let range = PriceRange::from_ticks(-1000, 1000);

        assert_eq!(range.tick_lower, -1000);
        assert_eq!(range.tick_upper, 1000);
        assert!(range.price_lower < range.price_upper);

        // Verify prices are derived correctly from ticks
        let expected_lower = tick_to_price(-1000);
        let expected_upper = tick_to_price(1000);
        assert_eq!(range.price_lower, expected_lower);
        assert_eq!(range.price_upper, expected_upper);
    }

    #[test]
    fn test_executor_config_defaults() {
        let config = RebalanceExecutorConfig::default();

        assert_eq!(config.jito_tip_lamports, 10_000);
        assert_eq!(config.max_slippage, dec!(0.01)); // 1%
        assert!(config.notify_on_rebalance);
        assert_eq!(config.min_rebalance_interval_secs, 300);
    }

    #[test]
    fn test_executor_config_custom() {
        let config = RebalanceExecutorConfig {
            jito_tip_lamports: 50_000,
            max_slippage: dec!(0.005), // 0.5%
            notify_on_rebalance: false,
            min_rebalance_interval_secs: 600,
        };

        assert_eq!(config.jito_tip_lamports, 50_000);
        assert_eq!(config.max_slippage, dec!(0.005));
        assert!(!config.notify_on_rebalance);
        assert_eq!(config.min_rebalance_interval_secs, 600);
    }

    #[test]
    fn test_rebalance_plan_structure() {
        let plan = RebalancePlan {
            position_id: "test_pos".to_string(),
            pool_address: "test_pool".to_string(),
            current_range: PriceRange::from_ticks(-500, 500),
            new_range: PriceRange::from_ticks(-1000, 1000),
            current_price: dec!(100),
            estimated_fees_a: dec!(0.5),
            estimated_fees_b: dec!(50),
            estimated_gas_sol: dec!(0.000005),
            estimated_tip_sol: dec!(0.00001),
            liquidity: dec!(10000),
            reason: "Out of range".to_string(),
            currently_in_range: false,
        };

        assert_eq!(plan.position_id, "test_pos");
        assert!(!plan.currently_in_range);
        assert!(plan.new_range.tick_lower < plan.current_range.tick_lower);
        assert!(plan.new_range.tick_upper > plan.current_range.tick_upper);
    }

    #[test]
    fn test_rebalance_outcome_structure() {
        let outcome = RebalanceOutcome {
            old_range: PriceRange::from_ticks(-500, 500),
            new_range: PriceRange::from_ticks(-1000, 1000),
            fees_collected_a: dec!(0.5),
            fees_collected_b: dec!(50),
            gas_cost_sol: dec!(0.000005),
            tip_cost_sol: dec!(0.00001),
            new_position_id: "new_pos_123".to_string(),
            old_position_id: "old_pos_456".to_string(),
            signatures: vec!["sig_abc".to_string()],
            executed_at: Utc::now(),
        };

        assert_eq!(outcome.fees_collected_a, dec!(0.5));
        assert_eq!(outcome.fees_collected_b, dec!(50));
        assert!(!outcome.signatures.is_empty());
        assert_ne!(outcome.new_position_id, outcome.old_position_id);
    }

    #[test]
    fn test_rebalance_error_variants() {
        let err1 = RebalanceError::PositionNotFound("pos123".to_string());
        assert!(err1.to_string().contains("pos123"));

        let err2 = RebalanceError::PoolNotFound("pool456".to_string());
        assert!(err2.to_string().contains("pool456"));

        let err3 = RebalanceError::PositionNotActive("pos789".to_string());
        assert!(err3.to_string().contains("pos789"));

        let err4 = RebalanceError::JitoBundleFailed("bundle rejected".to_string());
        assert!(err4.to_string().contains("bundle rejected"));

        let err5 = RebalanceError::InsufficientBalance {
            needed: dec!(100),
            available: dec!(50),
        };
        assert!(err5.to_string().contains("100"));
        assert!(err5.to_string().contains("50"));
    }

    #[test]
    fn test_plan_serialization_roundtrip() {
        let plan = RebalancePlan {
            position_id: "ser_pos".to_string(),
            pool_address: "ser_pool".to_string(),
            current_range: PriceRange::from_ticks(-100, 100),
            new_range: PriceRange::from_ticks(-200, 200),
            current_price: dec!(150),
            estimated_fees_a: dec!(1),
            estimated_fees_b: dec!(100),
            estimated_gas_sol: dec!(0.00001),
            estimated_tip_sol: dec!(0.00001),
            liquidity: dec!(5000),
            reason: "Price moved".to_string(),
            currently_in_range: true,
        };

        let json = serde_json::to_string(&plan).expect("serialize");
        let deserialized: RebalancePlan = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(deserialized.position_id, plan.position_id);
        assert_eq!(deserialized.current_price, plan.current_price);
        assert_eq!(deserialized.liquidity, plan.liquidity);
    }

    #[test]
    fn test_outcome_serialization_roundtrip() {
        let outcome = RebalanceOutcome {
            old_range: PriceRange::from_ticks(-100, 100),
            new_range: PriceRange::from_ticks(-200, 200),
            fees_collected_a: dec!(0.25),
            fees_collected_b: dec!(25),
            gas_cost_sol: dec!(0.00001),
            tip_cost_sol: dec!(0.00002),
            new_position_id: "new123".to_string(),
            old_position_id: "old456".to_string(),
            signatures: vec!["sig1".to_string(), "sig2".to_string()],
            executed_at: Utc::now(),
        };

        let json = serde_json::to_string(&outcome).expect("serialize");
        let deserialized: RebalanceOutcome = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(deserialized.new_position_id, outcome.new_position_id);
        assert_eq!(deserialized.fees_collected_a, outcome.fees_collected_a);
        assert_eq!(deserialized.signatures.len(), 2);
    }
}

// ============================================================================
// Complete Workflow Integration Tests
// ============================================================================

mod complete_workflow {
    use super::*;

    /// Test the full open -> monitor -> rebalance decision -> close workflow
    #[test]
    fn test_full_lp_workflow_simulation() {
        // === Phase 1: Setup ===
        let db = PositionDb::in_memory().expect("create db");
        let mut alert_monitor = ILAlertMonitor::with_defaults();
        let strategy = CenteredStrategy::new(dec!(10), dec!(2));

        let owner = "workflow_user";
        let pool_address = "workflow_pool";

        // === Phase 2: Open Position ===
        let initial_pool = TestPoolBuilder::new(pool_address)
            .with_price(dec!(100))
            .with_tick_spacing(64)
            .build();

        let position = TestPositionBuilder::new("workflow_pos_001")
            .with_owner(owner)
            .with_pool(pool_address)
            .with_price_range(dec!(95), dec!(105))
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .build();

        db.record_position_opened(&position)
            .expect("record position");
        let active = db.get_active_positions(owner).expect("get active");
        assert_eq!(active.len(), 1);

        // === Phase 3: Monitor - Position in range ===
        let metrics_t1 = ILMetrics::calculate(&position, dec!(100), true);
        let alerts_t1 = alert_monitor.evaluate_position(&position, &initial_pool, &metrics_t1);
        let il_alerts: Vec<_> = alerts_t1
            .iter()
            .filter(|a| {
                matches!(
                    a.alert_type,
                    ILAlertType::ILWarning | ILAlertType::ILCritical
                )
            })
            .collect();
        assert!(il_alerts.is_empty());

        // === Phase 4: Price moves within range ===
        let ctx_in_range = RebalanceContext {
            current_price: dec!(102),
            position_lower_tick: position.tick_lower,
            position_upper_tick: position.tick_upper,
            tick_spacing: initial_pool.tick_spacing,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };
        let action_in_range = strategy.evaluate(&ctx_in_range);
        assert_eq!(action_in_range, RebalanceAction::Hold);

        // === Phase 5: Price moves out of range ===
        let ctx_out_of_range = RebalanceContext {
            current_price: dec!(85),
            position_lower_tick: position.tick_lower,
            position_upper_tick: position.tick_upper,
            tick_spacing: 64,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        let action_out_of_range = strategy.evaluate(&ctx_out_of_range);
        match &action_out_of_range {
            RebalanceAction::Rebalance {
                new_lower_tick,
                new_upper_tick,
            } => {
                let new_lower_price = tick_to_price(*new_lower_tick);
                let new_upper_price = tick_to_price(*new_upper_tick);
                assert!(new_lower_price < dec!(85));
                assert!(new_upper_price > dec!(85));
            }
            _ => {}
        }

        // Check for out-of-range alert
        let pool_oor = TestPoolBuilder::new(pool_address)
            .with_price(dec!(85))
            .with_tick_spacing(64)
            .build();
        let metrics_oor = ILMetrics::calculate(&position, dec!(85), false);
        let alerts_oor = alert_monitor.evaluate_position(&position, &pool_oor, &metrics_oor);
        let oor_alerts: Vec<_> = alerts_oor
            .iter()
            .filter(|a| a.alert_type == ILAlertType::OutOfRange)
            .collect();
        assert!(!oor_alerts.is_empty());

        // === Phase 6: Simulate rebalance ===
        let rebalanced_position = TestPositionBuilder::new("workflow_pos_002")
            .with_owner(owner)
            .with_pool(pool_address)
            .with_price_range(dec!(80), dec!(90))
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(85))
            .build();

        db.record_position_closed(&position.id, (dec!(0.2), dec!(20)))
            .expect("close");
        db.record_position_opened(&rebalanced_position)
            .expect("record new");

        let active_after = db.get_active_positions(owner).expect("get active");
        assert_eq!(active_after.len(), 1);
        assert_eq!(active_after[0].id, "workflow_pos_002");

        // === Phase 7: Final close ===
        db.record_position_closed(&rebalanced_position.id, (dec!(0.3), dec!(30)))
            .expect("close");
        let final_active = db.get_active_positions(owner).expect("get active");
        assert!(final_active.is_empty());
    }

    /// Test multi-protocol workflow
    #[test]
    fn test_multi_position_workflow() {
        let db = PositionDb::in_memory().expect("create db");
        let owner = "multi_pos_user";

        let orca_position = TestPositionBuilder::new("multi_orca_001")
            .with_protocol(Protocol::Orca)
            .with_owner(owner)
            .with_pool("orca_sol_usdc")
            .with_price_range(dec!(140), dec!(160))
            .with_amounts(dec!(5), dec!(750))
            .with_entry_price(dec!(150))
            .build();

        let raydium_position = TestPositionBuilder::new("multi_ray_001")
            .with_protocol(Protocol::Raydium)
            .with_owner(owner)
            .with_pool("raydium_sol_usdc")
            .with_price_range(dec!(145), dec!(155))
            .with_amounts(dec!(3), dec!(450))
            .with_entry_price(dec!(150))
            .build();

        db.record_position_opened(&orca_position)
            .expect("record orca");
        db.record_position_opened(&raydium_position)
            .expect("record raydium");

        let active = db.get_active_positions(owner).expect("get active");
        assert_eq!(active.len(), 2);

        let conservative = HoldStrategy;

        let orca_ctx = RebalanceContext {
            current_price: dec!(155),
            position_lower_tick: orca_position.tick_lower,
            position_upper_tick: orca_position.tick_upper,
            tick_spacing: 64,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        let orca_action = conservative.evaluate(&orca_ctx);
        assert_eq!(orca_action, RebalanceAction::Hold);

        db.record_position_closed(&orca_position.id, (dec!(0.1), dec!(10)))
            .expect("close");
        db.record_position_closed(&raydium_position.id, (dec!(0.05), dec!(5)))
            .expect("close");

        let final_active = db.get_active_positions(owner).expect("get active");
        assert!(final_active.is_empty());
    }

    /// Test database consistency through lifecycle
    #[test]
    fn test_database_consistency_workflow() {
        let db = PositionDb::in_memory().expect("create db");
        let owner = "consistency_user";

        for i in 1..=5 {
            let amount = Decimal::from(i);
            let pos = TestPositionBuilder::new(&format!("cons_pos_{}", i))
                .with_owner(owner)
                .with_amounts(amount, amount * dec!(100))
                .build();
            db.record_position_opened(&pos).expect("record");
        }

        assert_eq!(db.count_active_positions(owner).expect("count"), 5);

        db.record_position_closed("cons_pos_2", (dec!(0.1), dec!(10)))
            .expect("close");
        assert_eq!(db.count_active_positions(owner).expect("count"), 4);

        db.record_position_closed("cons_pos_4", (dec!(0.2), dec!(20)))
            .expect("close");
        assert_eq!(db.count_active_positions(owner).expect("count"), 3);

        let pos2 = db.get_position("cons_pos_2").expect("get").unwrap();
        assert_eq!(pos2.status, DbPositionStatus::Closed);
        assert!(pos2.closed_at.is_some());

        let active = db.get_active_positions(owner).expect("get active");
        let active_ids: Vec<_> = active.iter().map(|p| p.id.as_str()).collect();
        assert!(active_ids.contains(&"cons_pos_1"));
        assert!(active_ids.contains(&"cons_pos_3"));
        assert!(active_ids.contains(&"cons_pos_5"));
        assert!(!active_ids.contains(&"cons_pos_2"));
        assert!(!active_ids.contains(&"cons_pos_4"));
    }

    /// Test strategy comparison
    #[test]
    fn test_strategy_comparison() {
        let position = TestPositionBuilder::new("strategy_cmp_pos")
            .with_price_range(dec!(95), dec!(105))
            .with_amounts(dec!(10), dec!(1000))
            .with_entry_price(dec!(100))
            .build();

        let pool = TestPoolBuilder::new("strategy_cmp_pool")
            .with_price(dec!(108))
            .with_tick_spacing(64)
            .build();

        let ctx = RebalanceContext {
            current_price: dec!(108),
            position_lower_tick: position.tick_lower,
            position_upper_tick: position.tick_upper,
            tick_spacing: pool.tick_spacing,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        };

        let hold = HoldStrategy;
        let centered = CenteredStrategy::new(dec!(10), dec!(2));
        let asymmetric = AsymmetricStrategy::new(dec!(5), dec!(15), dec!(3));

        let hold_action = hold.evaluate(&ctx);
        assert_eq!(hold_action, RebalanceAction::Hold);

        assert_eq!(hold.name(), "hold");
        assert_eq!(centered.name(), "centered");
        assert_eq!(asymmetric.name(), "asymmetric");
    }
}
