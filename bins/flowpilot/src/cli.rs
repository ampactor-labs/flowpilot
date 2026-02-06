use clap::{Parser, ValueEnum};

#[derive(Parser, Debug)]
#[command(
    name = "flowpilot",
    about = "Unified Solana trading platform: grid trading, arbitrage, and LP management"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Run the trading bot
    Run {
        /// Path to TOML config file
        #[arg(short, long, default_value = "config/default.toml")]
        config: String,

        /// Run in paper trading mode (overrides config)
        #[arg(long)]
        paper: bool,

        /// Which strategy to run
        #[arg(short, long, default_value = "all")]
        strategy: StrategyChoice,
    },

    /// Show trade history and P&L summary from the database
    Status {
        /// Path to SQLite database file
        #[arg(long, default_value = "data/flowpilot.db")]
        db: String,
    },

    /// Run a grid backtest on historical price data
    Backtest {
        /// Path to TOML config file
        #[arg(short, long, default_value = "config/default.toml")]
        config: String,

        /// Path to CSV file with timestamp,price columns
        #[arg(short, long)]
        prices: String,
    },

    /// LP position management commands
    Lp {
        #[command(subcommand)]
        subcommand: LpSubcommand,
    },

    /// Start interactive Telegram bot mode
    Bot,
}

#[derive(clap::Subcommand, Debug)]
pub enum LpSubcommand {
    /// Show LP portfolio status and all positions
    Status,

    /// Show details for a specific position
    Position {
        /// Position address
        id: String,
    },

    /// List all tracked LP pools
    Pools,

    /// Open a new LP position
    Open {
        /// Pool address or pair symbol (e.g., "SOL/USDC")
        pool: String,

        /// Lower price boundary
        #[arg(long)]
        lower: rust_decimal::Decimal,

        /// Upper price boundary
        #[arg(long)]
        upper: rust_decimal::Decimal,

        /// Amount to deposit (in token A)
        #[arg(long)]
        amount: rust_decimal::Decimal,
    },

    /// Close an LP position and collect fees
    Close {
        /// Position address
        id: String,
    },

    /// Collect fees from a position (or "all" for all positions)
    Collect {
        /// Position address or "all"
        id: String,
    },

    /// Manually trigger a rebalance for a position
    Rebalance {
        /// Position address
        id: String,
    },

    /// Show all LP positions
    Positions,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StrategyChoice {
    Grid,
    Arb,
    Lp,
    All,
}
