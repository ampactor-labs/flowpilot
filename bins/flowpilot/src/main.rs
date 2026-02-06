mod cli;
mod lp_commands;
mod lp_strategy;
mod orchestrator;
mod telegram_bot;

use clap::Parser;
use rust_decimal::Decimal;
use tracing_subscriber::{EnvFilter, fmt};

use flowpilot_core::config::AppConfig;
use cli::{Cli, Command, LpSubcommand};
use orchestrator::Orchestrator;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Run {
            config,
            paper,
            strategy,
        } => {
            let mut app_config = AppConfig::load(&config)?;

            // Override to paper mode if flag is set
            if paper {
                app_config.mode = flowpilot_core::config::TradingMode::Paper;
            }

            // Initialize logging with colored output
            let filter = EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(&app_config.log_level));
            fmt()
                .with_env_filter(filter)
                .with_target(true)
                .with_thread_ids(false)
                .with_ansi(true)
                .init();

            // Startup banner
            tracing::info!(
                mode = ?app_config.mode,
                config_path = %config,
                "flowpilot starting"
            );
            log_startup_banner(&app_config);

            // Ensure data directory exists for SQLite
            let db_dir = std::path::Path::new(&app_config.db_path)
                .parent()
                .unwrap_or(std::path::Path::new("."));
            std::fs::create_dir_all(db_dir)?;

            let orchestrator = Orchestrator::new(app_config, strategy);
            orchestrator.run().await?;
        }

        Command::Status { db } => {
            fmt().with_target(false).with_ansi(true).init();
            run_status(&db)?;
        }

        Command::Backtest { config, prices } => {
            fmt().with_target(false).with_ansi(true).init();
            run_backtest(&config, &prices)?;
        }

        Command::Lp { subcommand } => {
            fmt().with_target(false).with_ansi(true).init();
            run_lp_command(subcommand).await?;
        }

        Command::Bot => {
            let app_config = AppConfig::load("config/default.toml")?;

            let filter = EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(&app_config.log_level));
            fmt()
                .with_env_filter(filter)
                .with_target(true)
                .with_thread_ids(false)
                .with_ansi(true)
                .init();

            tracing::info!("starting Telegram bot mode");
            telegram_bot::run_bot(app_config).await?;
        }
    }

    Ok(())
}

/// Print a startup summary with enabled strategies, risk limits, and notification status.
fn log_startup_banner(config: &AppConfig) {
    tracing::info!("--- startup summary ---");

    if let Some(ref grid) = config.grid
        && grid.enabled
    {
        tracing::info!(
            pair = %grid.pair,
            range = %format!("{}..{}", grid.lower_price, grid.upper_price),
            levels = grid.grid_count,
            investment = %grid.total_investment,
            "strategy enabled: grid"
        );
    }
    if let Some(ref arb) = config.arb
        && arb.enabled
    {
        tracing::info!(
            pairs = ?arb.token_pairs,
            min_profit_bps = arb.min_profit_bps,
            "strategy enabled: arb"
        );
    }
    if let Some(ref lp) = config.lp
        && lp.enabled
    {
        tracing::info!(
            pool = %lp.pool_address,
            dex = ?lp.dex,
            "strategy enabled: lp"
        );
    }

    tracing::info!(
        max_drawdown_pct = %config.risk.max_drawdown_pct,
        daily_loss_limit = %config.risk.daily_loss_limit,
        max_open_orders = config.risk.max_open_orders,
        "risk limits"
    );

    if config.telegram.is_some() {
        tracing::info!("telegram notifications: enabled");
    } else {
        tracing::info!("telegram notifications: disabled");
    }

    tracing::info!("--- end summary ---");
}

/// Open the trade database and print a P&L summary.
fn run_status(db_path: &str) -> anyhow::Result<()> {
    let store = flowpilot_pnl::persistence::TradeStore::open(db_path)
        .map_err(|e| anyhow::anyhow!("failed to open database at {}: {}", db_path, e))?;

    let total_trades = store
        .trade_count()
        .map_err(|e| anyhow::anyhow!("failed to query trades: {}", e))?;

    let mut tracker = flowpilot_pnl::tracker::PnlTracker::new();

    for strategy in &["grid", "arb", "lp"] {
        let trades = store
            .get_trades_by_strategy(strategy)
            .map_err(|e| anyhow::anyhow!("failed to load {} trades: {}", strategy, e))?;
        for trade in &trades {
            tracker.record_trade(trade);
        }
    }

    let win_rate = if tracker.winning_trades() + tracker.losing_trades() > 0 {
        Decimal::from(tracker.winning_trades())
            / Decimal::from(tracker.winning_trades() + tracker.losing_trades())
            * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };

    println!("=== flowpilot status ===");
    println!("Database:      {}", db_path);
    println!("Total trades:  {}", total_trades);
    println!("Realized P&L:  {}", tracker.realized_pnl());
    println!("Fees paid:     {}", tracker.total_fees());
    println!("Win rate:      {}%", win_rate.round_dp(2));
    println!("  Wins:        {}", tracker.winning_trades());
    println!("  Losses:      {}", tracker.losing_trades());

    Ok(())
}

/// Read a CSV of historical prices and run a grid backtest.
fn run_backtest(config_path: &str, prices_path: &str) -> anyhow::Result<()> {
    let app_config = AppConfig::load(config_path)?;
    let grid_config = app_config.grid.ok_or_else(|| {
        anyhow::anyhow!("config has no [grid] section; backtest requires grid config")
    })?;

    let csv_content = std::fs::read_to_string(prices_path)
        .map_err(|e| anyhow::anyhow!("failed to read prices CSV {}: {}", prices_path, e))?;

    let pair = flowpilot_core::types::TradePair::new(
        grid_config.pair.split('/').next().unwrap_or("BASE"),
        grid_config.pair.split('/').nth(1).unwrap_or("QUOTE"),
    );

    let mut prices = Vec::new();
    for (line_num, line) in csv_content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("timestamp") {
            continue;
        }
        let parts: Vec<&str> = line.splitn(2, ',').collect();
        if parts.len() < 2 {
            anyhow::bail!(
                "line {}: expected 'timestamp,price', got '{}'",
                line_num + 1,
                line
            );
        }
        let price: Decimal = parts[1].trim().parse().map_err(|e| {
            anyhow::anyhow!(
                "line {}: invalid price '{}': {}",
                line_num + 1,
                parts[1].trim(),
                e
            )
        })?;

        let ts = chrono::DateTime::parse_from_rfc3339(parts[0].trim())
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .unwrap_or_else(|_| chrono::Utc::now());

        prices.push(flowpilot_core::types::TickerPrice {
            pair: pair.clone(),
            bid: price,
            ask: price,
            last: price,
            timestamp: ts,
        });
    }

    if prices.is_empty() {
        anyhow::bail!("no price data found in {}", prices_path);
    }

    println!(
        "Running backtest: {} price ticks, pair {}",
        prices.len(),
        grid_config.pair
    );
    let result = flowpilot_grid::backtest::run_backtest(&grid_config, &prices);

    println!("=== backtest results ===");
    println!("Total P&L:           {}", result.total_pnl);
    println!("Round trips:         {}", result.total_round_trips);
    println!("Buy fills:           {}", result.total_buy_fills);
    println!("Sell fills:          {}", result.total_sell_fills);
    println!("Max unrealized loss: {}", result.max_unrealized_loss);
    println!("Final holdings:      {}", result.final_holdings_value);

    Ok(())
}

/// Execute an LP subcommand.
async fn run_lp_command(subcommand: LpSubcommand) -> anyhow::Result<()> {
    let app_config = AppConfig::load("config/default.toml")?;
    lp_commands::execute(subcommand, &app_config).await
}
