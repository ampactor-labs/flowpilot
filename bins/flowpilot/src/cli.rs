use clap::{Parser, ValueEnum};
use std::path::PathBuf;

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
        /// Path to TOML config file (auto-selected by strategy if omitted)
        #[arg(short, long)]
        config: Option<String>,

        /// Trading mode (paper or live) — always required, no default
        #[arg(long)]
        mode: RunMode,

        /// Which strategy to run
        #[arg(short, long, default_value = "all")]
        strategy: StrategyChoice,

        /// Continue from existing state instead of starting fresh
        #[arg(long)]
        resume: bool,

        /// Launch TUI dashboard instead of log output
        #[arg(long)]
        tui: bool,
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

    /// Start the web server (REST API + WebSocket)
    Server {
        /// Host address to bind to
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Port to listen on
        #[arg(short, long, default_value = "8080")]
        port: u16,

        /// Path to TOML config file
        #[arg(short, long, default_value = "config/default.toml")]
        config: String,

        /// Enable CORS for development
        #[arg(long, default_value = "true")]
        cors: bool,
    },

    /// Export trade history to file
    Export {
        /// Output format (csv or json)
        #[arg(short, long, default_value = "csv")]
        format: String,

        /// Output file path
        #[arg(short, long)]
        output: PathBuf,

        /// Start date filter (ISO 8601, e.g., 2024-01-01)
        #[arg(long)]
        from: Option<String>,

        /// End date filter (ISO 8601, e.g., 2024-12-31)
        #[arg(long)]
        to: Option<String>,

        /// Path to SQLite database file
        #[arg(long, default_value = "data/flowpilot.db")]
        db: String,
    },

    /// Show performance metrics
    Metrics {
        /// Filter by strategy name (grid, arb, lp, dca)
        #[arg(long)]
        strategy: Option<String>,

        /// Path to SQLite database file
        #[arg(long, default_value = "data/flowpilot.db")]
        db: String,
    },

    /// Cancel all open trigger orders and sell token balances to recover USDC
    Cleanup {
        /// Path to TOML config file
        #[arg(short, long, default_value = "config/edge.toml")]
        config: String,

        /// Sell recovered tokens for USDC (default: just cancel orders)
        #[arg(long)]
        sell: bool,

        /// Force cleanup even for mints with active positions
        #[arg(long)]
        force: bool,
    },

    /// Reset strategy state (clear positions and start fresh)
    Reset {
        /// Which strategy to reset
        #[arg(short, long)]
        strategy: StrategyChoice,

        /// Path to TOML config file (to find data_dir)
        #[arg(short, long, default_value = "config/default.toml")]
        config: String,
    },

    /// View edge strategy portfolio status without running the bot.
    EdgeStatus {
        /// Path to edge config file.
        #[arg(short, long, default_value = "config/edge.toml")]
        config: String,
    },

    /// Generate tax report for a given year
    TaxReport {
        /// Tax year to generate report for
        #[arg(long)]
        year: i32,

        /// Cost basis method (fifo, lifo, hifo)
        #[arg(long, default_value = "fifo")]
        method: String,

        /// Output file path for Form 8949 CSV
        #[arg(short, long)]
        output: PathBuf,

        /// Path to SQLite database file
        #[arg(long, default_value = "data/flowpilot.db")]
        db: String,
    },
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
pub enum RunMode {
    Live,
    Paper,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StrategyChoice {
    Grid,
    Arb,
    Lp,
    Dca,
    Alpha,
    Edge,
    FundingArb,
    All,
}
