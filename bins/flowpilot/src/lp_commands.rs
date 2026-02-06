//! CLI handlers for LP subcommands.

use flowpilot_core::config::AppConfig;
use flowpilot_lp::{
    ILMetrics, OrcaClient, PositionReader, format_lp_pools, format_lp_position, format_lp_status,
    format_position_not_found,
};
use flowpilot_solana::Wallet;

use crate::cli::LpSubcommand;

/// Execute an LP subcommand.
pub async fn execute(subcommand: LpSubcommand, config: &AppConfig) -> anyhow::Result<()> {
    // Get Solana config
    let sol_config = config
        .solana
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("LP commands require [solana] config section"))?;

    // Create clients using RPC URL from config
    let orca_client = OrcaClient::new(&sol_config.rpc_url);
    let wallet = Wallet::from_file(&sol_config.keypair_path)
        .map_err(|e| anyhow::anyhow!("failed to load wallet: {}", e))?;

    match subcommand {
        LpSubcommand::Status => {
            run_status(&orca_client, &wallet).await?;
        }

        LpSubcommand::Position { id } => {
            run_position(&orca_client, &id).await?;
        }

        LpSubcommand::Pools => {
            run_pools(&orca_client, &wallet).await?;
        }

        LpSubcommand::Positions => {
            run_positions(&orca_client, &wallet).await?;
        }

        LpSubcommand::Open {
            pool,
            lower,
            upper,
            amount,
        } => {
            println!(
                "Opening position on pool {} with range {}-{} and amount {}",
                pool, lower, upper, amount
            );
            println!("(Live position opening not implemented - use Telegram bot or direct SDK)");
        }

        LpSubcommand::Close { id } => {
            println!("Closing position {}...", id);
            println!("(Live position closing not implemented - use Telegram bot or direct SDK)");
        }

        LpSubcommand::Collect { id } => {
            println!("Collecting fees from {}...", id);
            println!("(Live fee collection not implemented - use Telegram bot or direct SDK)");
        }

        LpSubcommand::Rebalance { id } => {
            println!("Rebalancing position {}...", id);
            println!("(Live rebalancing not implemented - use Telegram bot or direct SDK)");
        }
    }

    Ok(())
}

/// Show portfolio status with all positions.
async fn run_status(orca_client: &OrcaClient, wallet: &Wallet) -> anyhow::Result<()> {
    let wallet_addr = wallet.pubkey().to_string();
    let positions = orca_client
        .get_positions_for_wallet(&wallet_addr)
        .await
        .map_err(|e| anyhow::anyhow!("failed to fetch positions: {}", e))?;

    if positions.is_empty() {
        println!("No active LP positions found for wallet {}", wallet_addr);
        return Ok(());
    }

    // Fetch pool info and calculate metrics for each position
    let mut position_data = Vec::new();
    for position in &positions {
        let pool = orca_client
            .get_pool_state(&position.pool_address)
            .await
            .map_err(|e| {
                anyhow::anyhow!("failed to fetch pool {}: {}", position.pool_address, e)
            })?;

        let in_range = position.is_in_range(pool.current_tick);
        let metrics = ILMetrics::calculate(position, pool.current_price, in_range);

        position_data.push((position.clone(), pool, metrics));
    }

    let output = format_lp_status(&position_data);
    println!("{}", output);

    Ok(())
}

/// Show details for a specific position.
async fn run_position(orca_client: &OrcaClient, position_id: &str) -> anyhow::Result<()> {
    let position = match orca_client.get_position(position_id).await {
        Ok(p) => p,
        Err(_) => {
            println!("{}", format_position_not_found(position_id));
            return Ok(());
        }
    };

    let pool = orca_client
        .get_pool_state(&position.pool_address)
        .await
        .map_err(|e| anyhow::anyhow!("failed to fetch pool: {}", e))?;

    let in_range = position.is_in_range(pool.current_tick);
    let metrics = ILMetrics::calculate(&position, pool.current_price, in_range);

    let output = format_lp_position(&position, &pool, &metrics);
    println!("{}", output);

    Ok(())
}

/// List all tracked pools.
async fn run_pools(orca_client: &OrcaClient, wallet: &Wallet) -> anyhow::Result<()> {
    let wallet_addr = wallet.pubkey().to_string();
    let positions = orca_client
        .get_positions_for_wallet(&wallet_addr)
        .await
        .map_err(|e| anyhow::anyhow!("failed to fetch positions: {}", e))?;

    // Get unique pool addresses
    let mut pool_addresses: Vec<String> =
        positions.iter().map(|p| p.pool_address.clone()).collect();
    pool_addresses.sort();
    pool_addresses.dedup();

    if pool_addresses.is_empty() {
        println!("No pools found for wallet {}", wallet_addr);
        return Ok(());
    }

    // Fetch pool info for each
    let mut pools = Vec::new();
    for addr in &pool_addresses {
        match orca_client.get_pool_state(addr).await {
            Ok(pool) => pools.push(pool),
            Err(e) => eprintln!("warning: failed to fetch pool {}: {}", addr, e),
        }
    }

    let output = format_lp_pools(&pools);
    println!("{}", output);

    Ok(())
}

/// Show all LP positions.
async fn run_positions(orca_client: &OrcaClient, wallet: &Wallet) -> anyhow::Result<()> {
    let wallet_addr = wallet.pubkey().to_string();
    let positions = orca_client
        .get_positions_for_wallet(&wallet_addr)
        .await
        .map_err(|e| anyhow::anyhow!("failed to fetch positions: {}", e))?;

    if positions.is_empty() {
        println!("No LP positions found for wallet {}", wallet_addr);
        return Ok(());
    }

    println!("LP Positions for {}", wallet_addr);
    println!();

    for position in &positions {
        let pool = orca_client
            .get_pool_state(&position.pool_address)
            .await
            .ok();

        let pool_name = pool
            .as_ref()
            .map(|p| p.pair_name())
            .unwrap_or_else(|| "Unknown".to_string());

        let status = match position.status {
            flowpilot_lp::PositionStatus::Active => "Active",
            flowpilot_lp::PositionStatus::OutOfRange => "OUT OF RANGE",
            flowpilot_lp::PositionStatus::Closed => "Closed",
            flowpilot_lp::PositionStatus::Rebalancing => "Rebalancing",
            flowpilot_lp::PositionStatus::Pending => "Pending",
        };

        println!(
            "  {} ({}) - {} [{}-{}]",
            &position.id[..8],
            pool_name,
            status,
            position.price_lower,
            position.price_upper
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use flowpilot_lp::{LPPosition, PoolInfo, PositionStatus, Protocol};
    use rust_decimal::Decimal;

    fn create_test_position() -> LPPosition {
        LPPosition {
            id: "test-position-12345678".to_string(),
            protocol: Protocol::Orca,
            pool_address: "test-pool-address".to_string(),
            owner: "test-owner".to_string(),
            status: PositionStatus::Active,
            tick_lower: -1000,
            tick_upper: 1000,
            price_lower: Decimal::from(100),
            price_upper: Decimal::from(200),
            liquidity: Decimal::from(1000),
            token_a_amount: Decimal::from(10),
            token_b_amount: Decimal::from(1500),
            fees_a_unclaimed: Decimal::new(5, 1), // 0.5
            fees_b_unclaimed: Decimal::from(75),
            fees_a_total: Decimal::from(1),
            fees_b_total: Decimal::from(150),
            token_a_deposited: Decimal::from(10),
            token_b_deposited: Decimal::from(1500),
            entry_price: Decimal::from(150),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn create_test_pool() -> PoolInfo {
        PoolInfo {
            address: "test-pool-address".to_string(),
            protocol: Protocol::Orca,
            token_a_mint: "So11111111111111111111111111111111111111112".to_string(),
            token_b_mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".to_string(),
            token_a_symbol: "SOL".to_string(),
            token_b_symbol: "USDC".to_string(),
            token_a_decimals: 9,
            token_b_decimals: 6,
            current_price: Decimal::from(150),
            current_tick: 0,
            tick_spacing: 64,
            fee_rate_bps: 30,
            tvl_usd: Some(Decimal::from(1000000)),
            volume_24h_usd: Some(Decimal::from(500000)),
            fetched_at: Utc::now(),
        }
    }

    #[test]
    fn test_position_status_display() {
        let statuses = vec![
            (PositionStatus::Active, "Active"),
            (PositionStatus::OutOfRange, "OUT OF RANGE"),
            (PositionStatus::Closed, "Closed"),
            (PositionStatus::Rebalancing, "Rebalancing"),
            (PositionStatus::Pending, "Pending"),
        ];

        for (status, expected) in statuses {
            let display = match status {
                PositionStatus::Active => "Active",
                PositionStatus::OutOfRange => "OUT OF RANGE",
                PositionStatus::Closed => "Closed",
                PositionStatus::Rebalancing => "Rebalancing",
                PositionStatus::Pending => "Pending",
            };
            assert_eq!(display, expected);
        }
    }

    #[test]
    fn test_position_in_range_check() {
        let position = create_test_position();
        let pool = create_test_pool();

        // Position tick range: -1000 to 1000
        // Pool current tick: 0
        let in_range = position.is_in_range(pool.current_tick);
        assert!(in_range);
    }

    #[test]
    fn test_position_out_of_range() {
        let position = create_test_position();

        // Test out of range - tick below lower bound
        assert!(!position.is_in_range(-1001));

        // Test out of range - tick above upper bound
        assert!(!position.is_in_range(1001));
    }

    #[test]
    fn test_position_at_boundaries() {
        let position = create_test_position();

        // At lower boundary
        assert!(position.is_in_range(-1000));

        // At upper boundary
        assert!(position.is_in_range(1000));
    }

    #[test]
    fn test_il_metrics_calculation() {
        let position = create_test_position();
        let pool = create_test_pool();
        let in_range = position.is_in_range(pool.current_tick);

        let metrics = ILMetrics::calculate(&position, pool.current_price, in_range);

        assert_eq!(metrics.position_id, "test-position-12345678");
        assert_eq!(metrics.current_price, Decimal::from(150));
        assert!(metrics.in_range);
    }

    #[test]
    fn test_il_metrics_with_price_increase() {
        let position = create_test_position();
        let new_price = Decimal::from(180); // Price increased from 150

        let metrics = ILMetrics::calculate(&position, new_price, true);

        // LP value = 10 * 180 + 1500 = 3300
        assert_eq!(metrics.lp_value, Decimal::from(3300));

        // HODL value = 10 * 180 + 1500 = 3300
        assert_eq!(metrics.hodl_value, Decimal::from(3300));

        // Fees = 1 * 180 + 150 = 330
        assert_eq!(metrics.fees_earned, Decimal::from(330));
    }

    #[test]
    fn test_il_metrics_with_price_decrease() {
        let position = create_test_position();
        let new_price = Decimal::from(120); // Price decreased from 150

        let metrics = ILMetrics::calculate(&position, new_price, true);

        // LP value = 10 * 120 + 1500 = 2700
        assert_eq!(metrics.lp_value, Decimal::from(2700));

        // HODL value = 10 * 120 + 1500 = 2700
        assert_eq!(metrics.hodl_value, Decimal::from(2700));
    }

    #[test]
    fn test_pool_info_pair_name() {
        let pool = create_test_pool();
        assert_eq!(pool.pair_name(), "SOL/USDC");
    }

    #[test]
    fn test_pool_info_fee_rate() {
        let pool = create_test_pool();
        // 30 bps = 0.003
        assert_eq!(pool.fee_rate(), Decimal::new(3, 3));
    }

    #[test]
    fn test_position_value_in_token_b() {
        let position = create_test_position();
        let current_price = Decimal::from(150);

        // value = token_a_amount * price + token_b_amount
        // value = 10 * 150 + 1500 = 3000
        assert_eq!(
            position.value_in_token_b(current_price),
            Decimal::from(3000)
        );
    }

    #[test]
    fn test_position_unclaimed_fees_value() {
        let position = create_test_position();
        let current_price = Decimal::from(150);

        // unclaimed = fees_a_unclaimed * price + fees_b_unclaimed
        // unclaimed = 0.5 * 150 + 75 = 150
        assert_eq!(
            position.unclaimed_fees_value(current_price),
            Decimal::from(150)
        );
    }

    #[test]
    fn test_position_hodl_value() {
        let position = create_test_position();
        let current_price = Decimal::from(150);

        // hodl = token_a_deposited * price + token_b_deposited
        // hodl = 10 * 150 + 1500 = 3000
        assert_eq!(position.hodl_value(current_price), Decimal::from(3000));
    }

    #[test]
    fn test_position_range_width_pct() {
        let position = create_test_position();

        // width = (upper - lower) / lower * 100
        // width = (200 - 100) / 100 * 100 = 100%
        assert_eq!(position.range_width_pct(), Decimal::from(100));
    }

    #[test]
    fn test_lp_subcommand_variants() {
        // Test that all subcommand variants can be constructed
        let _ = LpSubcommand::Status;
        let _ = LpSubcommand::Position {
            id: "test".to_string(),
        };
        let _ = LpSubcommand::Pools;
        let _ = LpSubcommand::Positions;
        let _ = LpSubcommand::Open {
            pool: "pool".to_string(),
            lower: Decimal::from(100),
            upper: Decimal::from(200),
            amount: Decimal::from(10),
        };
        let _ = LpSubcommand::Close {
            id: "test".to_string(),
        };
        let _ = LpSubcommand::Collect {
            id: "test".to_string(),
        };
        let _ = LpSubcommand::Rebalance {
            id: "test".to_string(),
        };
    }

    #[test]
    fn test_position_id_truncation() {
        let position = create_test_position();

        // Test that we can take first 8 chars of ID
        let short_id = &position.id[..8];
        assert_eq!(short_id, "test-pos");
        assert_eq!(short_id.len(), 8);
    }

    #[test]
    fn test_position_status_is_open() {
        assert!(PositionStatus::Active.is_open());
        assert!(PositionStatus::OutOfRange.is_open());
        assert!(PositionStatus::Rebalancing.is_open());
        assert!(!PositionStatus::Closed.is_open());
        assert!(!PositionStatus::Pending.is_open());
    }

    #[test]
    fn test_il_metrics_profitability() {
        let position = create_test_position();
        let current_price = Decimal::from(150);

        let metrics = ILMetrics::calculate(&position, current_price, true);

        // With fees, should be profitable
        // Net PnL = lp_value + fees - hodl_value
        // = 3000 + 330 - 3000 = 330
        assert!(metrics.net_pnl > rust_decimal::Decimal::ZERO);
        assert!(metrics.is_profitable());
    }

    #[test]
    fn test_protocol_display() {
        assert_eq!(Protocol::Orca.to_string(), "Orca");
        assert_eq!(Protocol::Raydium.to_string(), "Raydium");
    }

    #[test]
    fn test_different_protocol_positions() {
        let mut position = create_test_position();

        // Test with Orca
        assert_eq!(position.protocol, Protocol::Orca);

        // Test with Raydium
        position.protocol = Protocol::Raydium;
        assert_eq!(position.protocol, Protocol::Raydium);
    }
}
