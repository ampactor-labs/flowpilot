# flowpilot

Unified Solana trading platform: grid trading, arbitrage, and LP management.

flowpilot runs multiple strategies: a **grid trading strategy** that places
layered limit orders on centralized exchanges (currently Crypto.com), and a
**Solana arbitrage strategy** that scans for price discrepancies across DEXs
(Jupiter, Raydium, Orca) and executes atomic swaps via Jito bundles.

Both strategies share a unified risk management layer, P&L tracking, and
optional Telegram notifications.

## Features

- Grid trading with arithmetic or geometric spacing on Crypto.com Exchange
- Solana DEX arbitrage across Jupiter, Raydium, and Orca
- Jito bundle submission for MEV-protected arb execution
- Paper trading mode that mirrors live execution paths exactly
- Per-order risk gate with drawdown circuit breaker
- Real-time P&L tracking with SQLite persistence
- Telegram alerts for trades, errors, and daily reports
- TOML configuration with `.env` secret injection
- Graceful shutdown with open order cancellation

## Architecture

```
                          +---------------+
                          | flowpilot   |  CLI + orchestrator (binary)
                          +-------+-------+
                                  |
              +-------------------+-------------------+
              |                   |                   |
      +-------v------+   +-------v------+   +--------v-------+
      | flowpilot-grid |   | flowpilot-arb  |   | flowpilot-paper  |
      | Grid strategy|   | Arb strategy |   | Paper exchange |
      +-------+------+   +-------+------+   +---+----+-------+
              |                   |              |    |
      +-------v------+   +-------v------+       |    |
      |flowpilot-    |   |flowpilot-    |       |    |
      |exchange      |   |solana        |<------+    |
      |CEX adapter   |   |DEX + Jito    |            |
      +-------+------+   +-------+------+            |
              |                   |                   |
      +-------v-------------------v-------------------v--+
      |              flowpilot-core                        |
      | Types, traits (Exchange, Strategy, RiskGate),    |
      | config, errors                                   |
      +---------+-------------+--------------+-----------+
                |             |              |
        +-------v---+ +------v----+ +-------v-------+
        |flowpilot- | |flowpilot- | |flowpilot-     |
        |risk       | |pnl        | |notify         |
        |Risk gate  | |P&L tracker| |Telegram alerts|
        +-----------+ +-----------+ +---------------+
```

All crates depend on `flowpilot-core`, which defines the shared traits
(`Exchange`, `Strategy`, `RiskGate`, `Notifier`) and types (`Order`, `Trade`,
`TradePair`, `Portfolio`, etc.). Financial math uses `rust_decimal::Decimal`
everywhere -- never floating point.

## Quick Start

### Prerequisites

- Rust 1.85+ (edition 2024 features required)
- A Crypto.com Exchange account with API key and secret
- (Optional) A Telegram bot for notifications
- (Optional) A Solana wallet for the arb strategy

### Build

```bash
git clone <repo-url> && cd flowpilot
cargo build --release
```

Or use the interactive setup script:

```bash
./scripts/setup.sh
```

### Configure

1. Copy the example environment file:

```bash
cp .env.example .env
```

2. Edit `.env` and fill in your Crypto.com API credentials:

```
CEX_API_KEY=your_api_key_here
CEX_SECRET_KEY=your_secret_key_here
```

3. Review `config/default.toml` and adjust grid parameters to match current
   market conditions (see [Configuration Guide](#configuration-guide) below).

### Paper Trade

Always start with paper trading to verify your configuration:

```bash
cargo run -p flowpilot -- run --paper
```

This uses the same code paths as live trading but simulates order fills
against real market data. Watch the logs for a few hours and check that
the grid is placing and filling orders as expected.

### Go Live

When you are satisfied with paper trading results:

1. In `config/default.toml`, change `mode = "live"`
2. Run without the `--paper` flag:

```bash
cargo run -p flowpilot -- run
```

Or run a specific strategy only:

```bash
cargo run -p flowpilot -- run --strategy grid
cargo run -p flowpilot -- run --strategy arb
```

### CLI Commands

```bash
flowpilot run --strategy <grid|arb|lp|all>  # Run strategies
flowpilot status                             # P&L summary
flowpilot backtest -c config.toml -p prices.csv
flowpilot lp status                          # LP portfolio overview
flowpilot lp position <id>                   # Position details
flowpilot lp pools                           # Tracked pools
flowpilot lp positions                       # All positions
flowpilot bot                                # Telegram bot mode
```

## Configuration Guide

Configuration lives in two places:

- **`config/default.toml`** -- all settings (strategies, risk, exchange URLs)
- **`.env`** -- secrets only (API keys, tokens, keypair paths)

The TOML file supports `${VAR_NAME}` syntax that gets replaced with values
from `.env` at load time.

### Top-Level Settings

```toml
mode = "paper"           # "paper" or "live"
log_level = "info"       # "debug", "info", "warn", "error"
db_path = "data/flowpilot.db"  # SQLite path for trade history
```

### `[grid]` -- Grid Trading Strategy

```toml
[grid]
enabled = true
pair = "BTC/USDT"
upper_price = "52000"      # Top of the grid range
lower_price = "48000"      # Bottom of the grid range
grid_count = 20            # Number of grid levels (= number of limit orders)
grid_type = "arithmetic"   # "arithmetic" (equal price gaps) or "geometric" (equal % gaps)
total_investment = "200"   # Total quote currency to deploy across all grid levels
# take_profit = "55000"    # Optional: close all positions and exit above this price
# stop_loss = "45000"      # Optional: close all positions and exit below this price
```

**How to set the range:** Look at the asset's recent trading range over the
past 2-4 weeks. Set `lower_price` and `upper_price` to cover that range.
If the price breaks out of the range, the grid stops making trades until
price returns -- or until `stop_loss` / `take_profit` triggers.

**Grid count trade-offs:**
- More grids = smaller profit per fill, but more frequent fills
- Fewer grids = larger profit per fill, but fills happen less often
- 10-30 grids is typical for a $200-$1000 investment

**Investment size:** Each grid level gets `total_investment / grid_count` of
quote currency. With 20 grids and $200, each level holds $10 worth of orders.
This is small enough that exchange minimum order sizes may become an issue --
check Crypto.com's minimums for your pair.

### `[arb]` -- Solana Arbitrage Strategy

```toml
[arb]
enabled = false
token_pairs = [
    "So11111111111111111111111111111111111111112/EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
]
min_profit_bps = 30        # Ignore opportunities below 0.3% spread
max_trade_size_sol = "0.5" # Max SOL risked per trade
dexes = ["jupiter", "raydium", "orca"]
use_jito = true
jito_tip_lamports = 10000  # Tip for Jito bundle inclusion (~0.00001 SOL)
scan_interval_ms = 500     # How often to scan for opportunities
```

Token pairs use Solana mint addresses separated by `/`. The default pair is
SOL/USDC.

### `[risk]` -- Risk Management

```toml
[risk]
max_drawdown_pct = "10"    # Halt all trading if portfolio drops 10% from peak
max_position_pct = "50"    # No single position can exceed 50% of portfolio
daily_loss_limit = "50"    # Halt trading after $50 loss in one day
max_open_orders = 50       # Maximum simultaneous open orders
circuit_breaker_cooldown_secs = 300  # Wait 5 minutes after circuit breaker trips
```

Every order passes through the risk gate before submission. If any limit is
breached, the order is rejected and the circuit breaker pauses trading for
the cooldown period.

### `[cex]` -- Crypto.com Exchange Connection

```toml
[cex]
api_key = "${CEX_API_KEY}"         # From .env
secret_key = "${CEX_SECRET_KEY}"   # From .env
testnet = false
recv_window = 5000                 # Request validity window in ms
base_url = "https://api.crypto.com/exchange/v1"
ws_url = "wss://stream.crypto.com/exchange/v1/market"
```

Do not hardcode API keys in the TOML file. Always use `${VAR}` references.

### `[telegram]` -- Notifications (Optional)

```toml
[telegram]
bot_token = "${TELEGRAM_BOT_TOKEN}"
chat_id = 123456789        # Your Telegram chat ID (integer)
alert_on_trade = true      # Notify on every trade fill
alert_on_error = true      # Notify on errors
daily_report_hour_utc = 0  # Send daily P&L report at midnight UTC
```

To set up Telegram notifications:
1. Message `@BotFather` on Telegram and create a new bot
2. Copy the bot token to your `.env`
3. Message your bot, then use the Telegram API to get your chat ID
4. Set `chat_id` in the TOML config

### `[solana]` -- Solana Connection (Optional)

```toml
[solana]
rpc_url = "https://api.mainnet-beta.solana.com"
ws_url = "wss://api.mainnet-beta.solana.com"
keypair_path = "${SOLANA_KEYPAIR_PATH}"
jito_block_engine_url = "https://mainnet.block-engine.jito.wtf"
commitment = "confirmed"
```

## Grid Strategy Guide

### How It Works

Grid trading places a ladder of buy and sell limit orders across a price
range. When price drops and hits a buy order, it fills. When price
subsequently rises and hits the sell order one level above, it fills too,
capturing the spread between the two levels as profit.

```
  $52,000  ----  SELL  ----  SELL  ----  SELL
  $51,800  ----  SELL  ----  SELL  ----
  $51,600  ----  SELL  ----
  $51,400  ----              <-- current price
  $51,200  ----  BUY
  $51,000  ----  BUY   ----  BUY
  $50,800  ----  BUY   ----  BUY   ----  BUY
```

Each time a buy fills, a corresponding sell is placed one grid level above.
Each time a sell fills, a corresponding buy is placed one grid level below.
The bot profits from the oscillation within the range.

### Parameter Tuning

| Parameter | Conservative | Moderate | Aggressive |
|-----------|-------------|----------|------------|
| `grid_count` | 10 | 20 | 40 |
| Range width | 5% of price | 10% of price | 15%+ of price |
| `total_investment` | $100-200 | $500-1000 | $2000+ |
| `stop_loss` | Set tight | Set moderate | Optional |

**Arithmetic vs. geometric grids:**
- Arithmetic: equal dollar gaps between levels (e.g., every $200). Works
  well when you expect price to stay roughly centered in the range.
- Geometric: equal percentage gaps between levels (e.g., every 0.5%). Better
  for volatile assets or wide ranges, since it concentrates more orders near
  the current price.

### Realistic Expectations

Grid trading is **not a money printer**. It profits during sideways markets
and loses during strong trends.

- **Best case** (choppy sideways market): 0.5-2% return per month on
  deployed capital, depending on volatility and grid density.
- **Worst case** (strong downtrend): you accumulate the base asset as price
  falls through your grid, and sit on unrealized losses. The stop loss
  exists to limit this.
- **Fees matter**: each round-trip (buy + sell) costs two trading fees.
  With Crypto.com's standard 0.075% maker fee, a round-trip costs 0.15%.
  Your grid spacing must exceed this or you lose money on every fill.

With $200 deployed across 20 grid levels and BTC in a $48k-$52k range, each
grid level holds ~$10 and each fill captures roughly $10 * (grid_spacing /
price). With $200 gaps between levels, that is about $0.04 per round-trip
after fees. You need sustained oscillation to accumulate meaningful returns.

### Risks

- **Trend risk**: if BTC trends strongly downward, you keep buying all the
  way to `lower_price` and end up holding BTC at a loss.
- **Range break risk**: if price moves above `upper_price`, you hold USDT
  and miss the upside. If it moves below `lower_price`, you hold BTC at a
  loss with no active orders.
- **Exchange risk**: Crypto.com could experience downtime, API changes, or
  (worst case) insolvency.
- **Minimum order size**: small investment amounts may hit exchange minimums.

## Solana Arbitrage Strategy Guide

### How It Works

The arb strategy continuously scans multiple Solana DEXs for price
discrepancies on the same token pair. When it finds a spread exceeding
`min_profit_bps`, it constructs an atomic swap transaction: buy on the
cheaper DEX, sell on the more expensive one, all in a single Solana
transaction. If Jito is enabled, the transaction is submitted as a Jito
bundle with a tip to increase the chance of landing the transaction.

### Supported DEXs

- **Jupiter** -- aggregator that routes across many underlying pools
- **Raydium** -- AMM with concentrated liquidity pools
- **Orca** -- AMM with Whirlpool concentrated liquidity

### Jito Bundles

Jito bundles let you submit transactions to specialized block builders who
include your transaction atomically (all-or-nothing). You pay a tip in SOL
for this service. Benefits:

- **Atomicity**: your swap either executes fully or not at all
- **Front-running protection**: your transaction is not visible in the public
  mempool before inclusion
- **Priority**: tips incentivize block builders to include your bundle

The default tip of 10,000 lamports (0.00001 SOL) is a starting point.
During high-demand periods, you may need to increase this.

### Realistic Expectations

On-chain arbitrage on Solana is **extremely competitive**. You are competing
against:

- Professional market makers with co-located servers
- MEV bots running on bare-metal hardware near Solana validators
- Jito searchers with sophisticated routing algorithms

As a retail participant running this bot from a VPS:

- **You will not consistently beat professional MEV searchers** on popular
  pairs like SOL/USDC. They have lower latency, more capital, and better
  routing.
- **Opportunities exist on long-tail pairs** with less competition, but
  these pairs also have less liquidity and higher slippage risk.
- **Most scans will find nothing actionable.** This is normal.
- **Expect the arb strategy to be break-even or slightly profitable** at
  best, unless you find a niche. The grid strategy is more likely to
  produce steady returns for a retail setup.

### Getting Started with Solana

If you do not have a Solana wallet yet:

1. Install the Solana CLI: `sh -c "$(curl -sSfL https://release.anza.xyz/stable/install)"`
2. Create a **dedicated bot wallet** (not your main wallet):
   ```bash
   solana-keygen new --outfile ~/.config/solana/flowpilot-keypair.json
   ```
3. Fund it with a small amount of SOL (0.5-2 SOL) for testing
4. Set `SOLANA_KEYPAIR_PATH` in your `.env` to the keypair file path
5. Uncomment the `[solana]` and `[arb]` sections in `config/default.toml`

**Never use your main wallet.** The bot's keypair should contain only the
funds you are willing to risk.

## Deployment

### Running on a VPS

For 24/7 operation, run on a VPS (any provider with 1 CPU / 1 GB RAM is
sufficient). Build locally and copy the binary, or build on the VPS:

```bash
cargo build --release
# Binary is at target/release/flowpilot
```

### systemd Service

Copy the provided unit file:

```bash
sudo cp scripts/flowpilot.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable flowpilot
sudo systemctl start flowpilot
```

Check status and logs:

```bash
sudo systemctl status flowpilot
journalctl -u flowpilot -f
```

Edit the unit file to set the correct `WorkingDirectory` and `User` for
your deployment.

### Monitoring

- **Logs**: flowpilot uses the `tracing` crate. Logs go to stderr by default
  (captured by journald when running under systemd). Set `log_level = "debug"`
  for verbose output during troubleshooting.
- **Database**: trade history is stored in `data/flowpilot.db` (SQLite). You
  can query it directly with `sqlite3`.
- **Telegram**: enable notifications for trade-by-trade alerts and daily
  P&L reports.

## Security Best Practices

- **Never commit `.env`, keypair files, or `production.toml`** to version
  control. These are in `.gitignore` for a reason.
- **Use read-only API keys** if your exchange supports it (Crypto.com does
  not separate read/trade permissions, so be careful with key access).
- **Restrict API key permissions** to trading only -- disable withdrawals.
- **Use a dedicated Solana wallet** with only the funds needed for the arb
  strategy. If the keypair is compromised, you lose only what is in that
  wallet.
- **Run the bot as a non-root user** on your VPS.
- **Set tight risk limits** in `[risk]`. The circuit breaker exists to
  protect you from bugs and unexpected market conditions.
- **Keep your VPS updated** and use SSH key authentication.
- **Monitor actively**, especially during the first days of live trading.
  Do not deploy and forget.

## Troubleshooting

### "missing environment variable: CEX_API_KEY"

The `.env` file is missing or does not contain the required variables. Make
sure `.env` exists in the project root and contains `CEX_API_KEY` and
`CEX_SECRET_KEY`.

### "exchange error: signature invalid"

Your API key or secret is incorrect, or the system clock on your VPS is
skewed. Verify your credentials and run `timedatectl` to check clock sync.

### "rate limited, retry after Nms"

You are hitting the exchange rate limit. This usually resolves itself. If it
persists, check that you are not running multiple bot instances against the
same API key.

### "risk check failed" / "circuit breaker activated"

The risk gate rejected an order or the circuit breaker tripped. Check your
`[risk]` settings. If the circuit breaker trips repeatedly, your grid range
may be too narrow for current volatility, or the daily loss limit is too
tight.

### "price outside grid range"

The market price moved outside your configured `lower_price` / `upper_price`.
The grid strategy stops placing new orders until price returns to the range,
or until `stop_loss` / `take_profit` triggers. Consider widening your range.

### Grid fills are not happening

- Check that the grid range covers the current market price
- Verify the exchange has enough balance (run with `log_level = "debug"`)
- Check that each grid level exceeds the exchange's minimum order size

### Arb scans find no opportunities

This is expected on popular pairs. Try:
- Lowering `min_profit_bps` (but beware of fees eating profit)
- Adding less popular token pairs
- Reducing `scan_interval_ms` for faster scanning
- Increasing `jito_tip_lamports` during congested periods

### Build fails on Solana crates

The Solana SDK has heavy dependencies. Make sure you have enough RAM
(2 GB+ recommended) and disk space. On resource-constrained VPS instances,
consider building locally and copying the binary.

## License

MIT
