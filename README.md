# flowpilot

Unified Solana trading platform: grid trading, arbitrage, and LP management.

flowpilot runs six strategies: **grid trading** on centralized exchanges
(Crypto.com), **Solana DEX arbitrage** via Jito bundles, **concentrated LP
management** on Orca Whirlpools, **dollar-cost averaging**, and two
signal-driven momentum strategies (**alpha** and **edge**) that discover
trending Solana tokens, filter through safety checks, and execute swaps via
Jupiter.

All strategies share a unified risk management layer, P&L tracking, and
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
- Dollar-cost averaging (DCA) strategy for scheduled purchases
- LP position management for Orca Whirlpools (open, close, rebalance, fee collection)
- Cost-aware and volatility-adaptive LP rebalancing strategies
- Performance fee model and fee compounding for LP positions
- Tax lot tracking with FIFO/LIFO/HIFO methods and CSV export
- Performance analytics (Sharpe ratio, max drawdown, win rate)
- REST API and WebSocket server for web/mobile integration
- Backtesting framework for all strategies with historical data
- **Alpha strategy**: signal-driven micro-capital momentum trading on Solana
- **Edge strategy**: multi-source scoring + triple safety gate + on-chain exit orders

## Architecture

```
                              +-------------------+
                              |   flowpilot       |  CLI + orchestrator (binary)
                              +--------+----------+
                                       |
         +----------+---------+--------+--------+---------+----------+
         |          |         |                 |         |          |
  +------v-----+ +--v-------+ +--v-----------+ +--v----+ +--v-----+ +--v------+
  |flowpilot-  | |flowpilot-| |flowpilot-    | |flow-  | |flow-   | |flow-    |
  |grid        | |arb       | |lp            | |pilot- | |pilot-  | |pilot-   |
  |Grid strat. | |Arb strat.| |LP management | |dca    | |alpha   | |edge     |
  +------+-----+ +--+-------+ +--+-----------+ +--+----+ +--+-----+ +--+------+
         |          |            |                 |         |          |
  +------v-----+ +--v-----------v------------------v---------v----------v--+
  |flowpilot-  | |               flowpilot-solana                          |
  |exchange    | |         DEX clients, Jito bundles, wallet signing       |
  |CEX adapter | +----------------------------------------------------------+
  +------+-----+                      |
         |                            |
  +------v----------------------------v---------------------------------------+
  |                          flowpilot-core                                   |
  |  Types, traits (Exchange, Strategy, RiskGate, Notifier), config, errors  |
  +--------+------------------+------------------+----------------------------+
           |                  |                  |
   +-------v-----+   +-------v-----+   +--------v------+
   |flowpilot-   |   |flowpilot-   |   |flowpilot-     |
   |risk         |   |pnl          |   |notify         |
   |Risk gate    |   |P&L tracker  |   |Telegram alerts|
   +-------------+   +-------------+   +---------------+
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
flowpilot run --strategy <grid|arb|lp|dca|alpha|edge|all>  # Run strategies
flowpilot run --strategy edge -c config/edge.toml         # Edge (dedicated config)
flowpilot run --paper                        # Paper trading mode
flowpilot status                             # P&L summary
flowpilot backtest -c config.toml -p prices.csv  # Backtest strategies
flowpilot lp status                          # LP portfolio overview
flowpilot lp position <id>                   # Position details
flowpilot lp pools                           # Tracked pools
flowpilot lp positions                       # All positions
flowpilot lp open <pool> --lower X --upper Y --amount Z  # Open LP position
flowpilot lp close <id>                      # Close LP position
flowpilot lp collect <id|all>                # Collect fees
flowpilot lp rebalance <id>                  # Rebalance position
flowpilot bot                                # Telegram bot mode
flowpilot server --host 127.0.0.1 --port 8080  # Start REST API server
flowpilot export -f csv -o trades.csv        # Export trade history
flowpilot metrics --strategy alpha           # Performance metrics by strategy
flowpilot tax-report --year 2024 --method fifo -o report.csv  # Tax report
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
total_investment_usd = "200"   # Total quote currency to deploy across all grid levels
# take_profit_price = "55000"    # Optional: close all positions and exit above this price
# stop_loss_price = "45000"      # Optional: close all positions and exit below this price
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
daily_loss_limit_usd = "50"    # Halt trading after $50 loss in one day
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
recv_window_ms = 5000              # Request validity window in ms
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

### `[alpha]` -- Alpha Signal Strategy (Optional)

```toml
[alpha]
enabled = true
scan_interval_secs = 300      # Seconds between scan cycles (default: 300)
max_positions = 4             # Max simultaneous positions (default: 4)
position_size_usd = "5.00"   # USD per position (default: $5)
total_budget_usd = "20.00"   # Total capital to deploy (default: $20)
min_liquidity_usd = 10000.0  # Skip tokens with < $10k liquidity
min_volume_24h = 5000.0      # Skip tokens with < $5k 24h volume
min_price_change_1h = 2.0    # Minimum 1h momentum % to consider
max_risk_score = 30           # Tokensafe max risk (0-100, lower is safer)
trailing_stop_pct = "15.0"   # Trailing stop from peak price
take_profit_pct = "100.0"    # Take profit target (100% = 2x)
max_position_age_hours = 48  # Force-close after this many hours
tokensafe_url = "http://localhost:3000"
# jupiter_api_key = "${JUP_API_KEY}"  # Optional: removes rate limits
data_dir = "data"
```

### `[edge]` -- Edge Signal Strategy (Optional)

Edge uses a dedicated config file (`config/edge.toml`). See the
[Edge Strategy Guide](#edge-strategy-guide) for full configuration reference
and the [Configuration](#configuration-1) subsection for all fields.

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
| `total_investment_usd` | $100-200 | $500-1000 | $2000+ |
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

## Dollar-Cost Averaging (DCA) Strategy

### How It Works

DCA executes regular purchases at fixed time intervals, spreading your
investment over time to reduce the impact of volatility on your average
purchase price. Instead of timing the market, you buy consistently regardless
of price.

### Configuration

```toml
[dca]
enabled = true
pair = "SOL/USDC"
purchase_amount = "10"     # Amount to buy each interval (in quote currency)
interval_secs = 3600       # Buy every hour (3600 seconds)
total_budget = "1000"      # Total budget limit
max_price = "200"          # Skip purchase if price exceeds this
min_price = "50"           # Skip purchase if price below this (optional)
use_jito = false           # Use Jito bundles for execution
```

### When to Use DCA

- Building a long-term position in an asset you believe in
- Reducing emotional decision-making around market timing
- Accumulating during volatile or uncertain market conditions

DCA works best for assets with long-term upward potential. It smooths out
volatility but will not protect you if the asset trends to zero.

## Alpha Strategy Guide

### What It Does

Alpha is a signal-driven micro-capital momentum trading strategy for Solana. It
discovers trending tokens, filters for safety, and executes small-size swaps
designed for portfolios starting at $20.

```
Jupiter/DexScreener discovery -> Tokensafe safety filter -> Jupiter Ultra execution
```

### How It Works

Every `scan_interval_secs` (default: 5 minutes), alpha runs an 8-step cycle:

1. **Scan**: discover trending tokens from Jupiter Token API (trending, top-traded,
   high organic score, recently listed) and DexScreener (boosted tokens)
2. **Filter**: skip tokens already held in open positions
3. **Budget check**: only enter if `available_budget >= position_size_usd` and
   `open_positions < max_positions`
4. **Safety gate**: check the top 5 candidates via Tokensafe. Skips tokens with
   `risk_score > max_risk_score`, honeypot risk, or insufficient liquidity.
   Respects a 6-second rate limit between checks.
5. **Enter**: buy the first safe candidate: `USDC -> token` via Jupiter Ultra API
6. **Monitor**: fetch current prices for all open positions
7. **Exit**: close positions that hit trailing stop, take-profit, or age limit
8. **Persist**: save position state to `data_dir`

USDC is the base currency throughout.

### Configuration

```toml
[alpha]
enabled = true
scan_interval_secs = 300      # 5 minutes between cycles
max_positions = 4             # Max simultaneous positions
position_size_usd = "5.00"   # $5 per trade
total_budget_usd = "20.00"   # Total capital
min_liquidity_usd = 10000.0  # Skip tokens below $10k liquidity
min_volume_24h = 5000.0      # Skip tokens below $5k 24h volume
min_price_change_1h = 2.0    # Minimum 1h momentum (%)
max_risk_score = 30           # Tokensafe threshold (0 = safest, 100 = riskiest)
trailing_stop_pct = "15.0"   # Exit if price falls 15% from peak
take_profit_pct = "100.0"    # Exit at 2x (100% gain)
max_position_age_hours = 48  # Force-close after 48 hours
tokensafe_url = "http://localhost:3000"
# jupiter_api_key = "${JUP_API_KEY}"  # Optional: higher rate limits
data_dir = "data"
```

### Getting Started

1. Deploy a Tokensafe instance or point to the public endpoint
2. Fund a Solana wallet with USDC ($20+ recommended)
3. Add your Solana keypair path to `.env`: `SOLANA_KEYPAIR_PATH=...`
4. Uncomment `[solana]` in `config/default.toml` and configure `rpc_url`
5. Start with the defaults (small position sizes):

```bash
cargo run -p flowpilot -- run --strategy alpha
```

### Exit Conditions

| Condition | Trigger |
|---|---|
| Take-profit | `pnl_pct >= take_profit_pct` (default: +100%) |
| Trailing stop | Price falls `trailing_stop_pct`% from `highest_price` (default: -15% from peak) |
| Age expired | Position open longer than `max_position_age_hours` (default: 48h) |

### Risks and Limitations

- **High scam risk on Solana**: even with Tokensafe filtering, new tokens are
  frequently rugged or honeypotted. Never risk more than you can lose.
- **Slippage on small-caps**: low-liquidity tokens have wide bid-ask spreads.
  Default slippage is 100 bps on entry, 200 bps on exit.
- **f64 for signal metrics only**: `TokenCandidate.price_usd`, `volume_24h`, etc.
  use `f64` because they come from external APIs. Position accounting
  (`entry_price`, `entry_amount_usd`, `token_amount`) uses `Decimal`.
- **Tokensafe rate limit**: free tier enforces ~10 requests/minute. The 6-second
  inter-check sleep is built in to avoid 429 errors.

---

## Edge Strategy Guide

### What It Does

Edge is a more sophisticated signal-driven strategy that adds:
- Multi-source signal scoring (7 weighted factors including copy trading)
- Triple safety gate: full `/v1/check` with API key (authority verification, honeypot detection, LP lock status, holder concentration), partial data rejection (`data_confidence="partial"` → skip token), authorities must be renounced
- On-chain exit orders via Jupiter Trigger API (no need to poll for exits)
- Graduated take-profit tiers (TP1=+50% / TP2=+100% / TP3=+200%)
- Dynamic trailing stop-loss updated on-chain as price moves up
- Paper mode for safe testing

```
Scanner + CopyTrader -> Scorer -> Triple Safety Gate -> Executor -> Trigger Orders
  discover tokens       rank       Shield+Audit+Tokensafe  buy token   TP1/TP2/TP3 + stop-loss
```

### How It Works (5-Step Tick Cycle)

Every `scan_interval_secs`, edge runs:

1. **Check trigger fills**: query Jupiter Trigger API for any filled take-profit
   or stop-loss orders; record partial exits
2. **Update trailing stops**: for positions at new price highs, cancel old
   stop order and place a higher floor on-chain
3. **Age check**: force-close any positions exceeding `max_position_age_hours`
   (cancel all trigger orders, market-sell remaining tokens)
4. **Circuit breaker**: if portfolio drawdown >= `circuit_breaker_pct`, skip step 5
5. **Scan and enter**: discover candidates (scanner + copy trader), score them,
   safety-check top candidates, buy, and immediately place graduated exits + trailing stop on-chain

### Signal Scoring

`score_candidate` in `crates/flowpilot-edge/src/scoring.rs:12` computes a
composite score (0.0-1.0):

| Factor | Weight | Description |
|---|---|---|
| Source quality | 15% | CopyTrade=1.0, OrganicScore=0.9, Trending=0.8, Boosted=0.7, TopTraded=0.6, Recent=0.5 |
| Momentum | 25% | Sweet spot: 5-30% 1h gain. Multi-timeframe bonus if 5m and 1h both positive |
| Organic score | 20% | Jupiter organic score 0-100 (filters wash trading) |
| Volume/liquidity ratio | 15% | High turnover relative to pool size |
| Liquidity depth | 10% | Raw pool liquidity depth |
| Holder count | 5% | Token distribution |
| Audit cleanliness | 10% | Mint and freeze authorities renounced |

Anti-chase multipliers: score *= 0.2 if 1h > +100%; score *= 0.1 if 24h > +500%.

### Graduated Take-Profit

After entering a position, three on-chain sell orders are placed immediately:

| Tier | Price Target | Sell Amount |
|---|---|---|
| TP1 | entry + 50% | 33% of position |
| TP2 | entry + 100% | 50% of remaining |
| TP3 | entry + 200% | All remaining |
| Stop | dynamic trailing | All remaining |

These are executed by Jupiter's keeper network — no local polling required.

### Paper Mode

Edge defaults to `paper_mode = true`. In paper mode, `PaperExecutor` simulates
swap execution and `PaperTriggerManager` simulates trigger order placement without
touching the blockchain. Use paper mode to validate strategy logic before going live.

```bash
cargo run -p flowpilot -- run --strategy edge -c config/edge.toml
```

To go live, set `paper_mode = false` in `config/edge.toml`:

```toml
[edge]
paper_mode = false  # Set to false only when ready for live trading
```

### Going Live

1. **Fund wallet**: create a dedicated bot wallet (`solana-keygen new --outfile ~/.config/solana/flowpilot-keypair.json`) and send $20+ SOL + USDC to it
2. **Set up `.env`**: copy `.env.example`, fill in `SOLANA_KEYPAIR_PATH`, `TOKENSAFE_API_KEY`, `JUP_API_KEY`, and Telegram credentials
3. **Paper test**: run with `paper_mode = true` for 15-30 minutes — `cargo run -p flowpilot -- run --strategy edge -c config/edge.toml` — verify scans, safety scores, entry/exit logic, and Telegram alerts
4. **Switch to live**: set `paper_mode = false` in `config/edge.toml`
5. **Monitor**: watch Telegram alerts + logs (`log_level = "debug"` initially), check positions and trigger order fills

### Copy Trading

To mirror smart-money wallet activity:

```toml
[edge]
copy_trade_enabled = true
copy_wallets = [
    "WalletAddress1...",
    "WalletAddress2...",
]
copy_fixed_amount_usd = "5.00"  # Fixed size per copy-trade signal
helius_api_key = "${HELIUS_API_KEY}"  # Required for transaction monitoring
```

Copy trade signals receive the highest source quality score (1.0) and bypass the
`min_signal_score` filter.

### Configuration

```toml
[edge]
enabled = true
scan_interval_secs = 300
max_positions = 4
total_budget_usd = "20.00"
min_signal_score = 0.3          # Minimum composite score (0.0-1.0)
min_liquidity_usd = 10000.0
min_volume_24h = 5000.0
min_price_change_1h = 2.0
max_risk_score = 30
trailing_stop_pct = "15.0"
take_profit_tier1_pct = "50.0"  # TP1: sell 33% at +50%
take_profit_tier2_pct = "100.0" # TP2: sell 50% of remainder at +100%
take_profit_tier3_pct = "200.0" # TP3: sell all at +200%
max_position_age_hours = 48
circuit_breaker_pct = "25.0"    # Halt new entries at 25% portfolio drawdown
max_slippage_bps = 300
paper_mode = true               # Always start in paper mode
tokensafe_url = "https://tokensafe-production.up.railway.app"
tokensafe_api_key = "${TOKENSAFE_API_KEY}"  # Optional: enterprise access
jupiter_api_key = "${JUP_API_KEY}"          # Optional: higher rate limits
data_dir = "data/edge"
```

### Risks and Limitations

- **Jupiter Trigger API dependency**: exits depend on Jupiter's keeper network.
  Keepers may be slow or temporarily unavailable; monitor open positions.
- **On-chain fees**: every trigger order placement/cancellation costs SOL gas.
  Each entry places 4 orders (TP1, TP2, TP3, trailing stop).
- **Copy trading latency**: you will always lag behind the copied wallet due to
  RPC and processing delay. Copy trading on Solana is a best-effort signal, not
  guaranteed fill at same price.
- **Rug risk**: triple safety gate significantly reduces but does not eliminate
  the risk of trading newly launched scam tokens.
- **Network resilience**: trigger API calls retry 3x with exponential backoff;
  executor retries on transient errors. Temporary API outages are handled
  gracefully.
- **Crash recovery**: positions are persisted to disk every tick, and exit
  orders live on-chain via Jupiter Trigger API (survive process restarts).

---

## LP Management Guide

### Concentrated Liquidity on Orca Whirlpools

flowpilot manages liquidity positions on Orca Whirlpools, Solana's concentrated
liquidity AMM. You provide liquidity within a specific price range and earn
trading fees when the price stays in your range.

### LP Commands

```bash
# View all positions
flowpilot lp status
flowpilot lp positions

# View specific position
flowpilot lp position <position-address>

# Open a new position
flowpilot lp open SOL/USDC --lower 100 --upper 150 --amount 10

# Collect accumulated fees
flowpilot lp collect <position-address>
flowpilot lp collect all

# Close position and withdraw liquidity
flowpilot lp close <position-address>

# Rebalance to new price range
flowpilot lp rebalance <position-address>
```

### Configuration

```toml
[lp]
enabled = true
pool_address = ""               # Orca Whirlpool address
dex = "orca"                    # "orca" or "raydium"
token_a_mint = ""
token_b_mint = ""
rebalance_strategy = "hold"     # See rebalancing strategies below
range_lower_pct = "10"          # Lower bound: current price - 10%
range_upper_pct = "10"          # Upper bound: current price + 10%
rebalance_threshold_pct = "5"   # Trigger rebalance when price moves 5% from center
max_slippage_bps = 50
compound_fees = true
compound_threshold_usd = "10"   # Minimum $10 accumulated fees to trigger compound
monitor_interval_secs = 60
```

### Rebalancing Strategies

flowpilot supports four rebalancing strategies for LP positions, implemented
in `crates/flowpilot-lp/src/rebalance/strategies.rs`:

**Hold** (`HoldStrategy`): never rebalance. Earn fees while in range, collect
when out of range. Lowest transaction cost, but position earns nothing when
out of range.

**Centered** (`CenteredStrategy`): maintain a symmetric range around the current
price. Rebalances when price moves within `rebalance_trigger_pct` of a range
boundary. Good for sideways markets.

**Asymmetric** (`AsymmetricStrategy`): different widths above and below current
price. Useful for directional bets: `bullish()` uses -3%/+10%, `bearish()` uses
-10%/+3%.

**Fee-Aware** (`FeeAwareStrategy`): the most sophisticated option. Before
rebalancing, estimates the projected fee improvement from narrowing the range
and computes a time-to-breakeven. Only rebalances if:
- `breakeven_hours <= max_breakeven_hours` (default: 24h), AND
- Projected improvement >= `min_improvement_pct` (default: 5%)

Fee improvement formula: `(current_width / proposed_width - 1) * 100%`.

**Volatility-Adaptive** (`VolatilityAdaptiveStrategy`): adjusts range width
based on realized 24h volatility. Narrow in calm markets (more fees), wide in
volatile markets (less IL). Multiplier = `sqrt(realized_vol / target_vol)`,
clamped to `[min_range_multiplier, max_range_multiplier]`.

### Fee Compounding

When `compound_fees = true`, collected fees are automatically reinvested into
the same position once the accumulated value exceeds `compound_threshold` USD.
This compounds returns over time.

### Performance Fee Model

For multi-user deployments, flowpilot includes a `PerformanceFeeConfig` and
`PositionFeeTracker` in `crates/flowpilot-lp/src/billing.rs`. Track billable
events (rebalances, position opens/closes, fee collections) per user with a
SQLite-backed `UsageTracker`.

### Understanding Impermanent Loss

When providing liquidity, you are exposed to impermanent loss (IL) if the
price moves significantly from your entry point. flowpilot tracks IL for
each position and can alert you when it exceeds a threshold.

The IL formula used is for concentrated liquidity positions:

```
IL = (LP_value - HODL_value) / HODL_value
```

Where `LP_value` accounts for the effect of the price range bounds. Out-of-range
positions stop accumulating IL (all liquidity is in a single token). See
`crates/flowpilot-lp/src/il.rs:249` for the full implementation.

The narrower your price range, the higher your fee earnings when in range,
but the greater your IL exposure and the more likely price moves out of range.

## Analytics and Tax Reporting

flowpilot includes tools for tax lot tracking and performance analysis.

### Tax Lot Methods

The analytics module supports multiple cost basis methods:

- **FIFO** (First In, First Out): Default method, sells oldest lots first
- **LIFO** (Last In, First Out): Sells newest lots first
- **HIFO** (Highest In, First Out): Sells highest-cost lots first (minimizes gains)
- **Specific ID**: Manually select which lots to sell

### Generating Tax Reports

```rust
use flowpilot_analytics::{TaxCalculator, TaxMethod};

let mut calc = TaxCalculator::new(TaxMethod::Fifo);
// Trades are automatically recorded from the P&L tracker
let report = calc.generate_tax_report(2024)?;

// Export to CSV (Form 8949 compatible)
report.export_csv("tax_report_2024.csv")?;
```

### Performance Metrics

The analytics module calculates:

- **Total Return**: Absolute and percentage return
- **Sharpe Ratio**: Risk-adjusted return (higher is better)
- **Sortino Ratio**: Downside risk-adjusted return
- **Max Drawdown**: Largest peak-to-trough decline
- **Win Rate**: Percentage of profitable trades
- **Profit Factor**: Gross profit / gross loss ratio

## REST API and WebSocket Server

flowpilot includes a web server for integration with dashboards, mobile apps,
or custom interfaces.

### Starting the Server

```bash
flowpilot server --host 127.0.0.1 --port 8080
```

### REST API Endpoints

All endpoints are prefixed with `/api/v1/`.

**Status**
- `GET /status` - System status
- `GET /portfolio` - Portfolio summary

**LP Management**
- `GET /lp/status` - LP portfolio overview
- `GET /lp/positions` - All LP positions
- `GET /lp/positions/:id` - Specific position details
- `GET /lp/pools` - Tracked pools
- `POST /lp/positions` - Open new position
- `DELETE /lp/positions/:id` - Close position
- `POST /lp/positions/:id/collect` - Collect fees
- `POST /lp/positions/:id/rebalance` - Rebalance position

**Grid Strategy**
- `GET /grid/status` - Grid status and stats
- `GET /grid/levels` - Current grid levels
- `POST /grid/start` - Start grid strategy
- `POST /grid/stop` - Stop grid strategy
- `PUT /grid` - Update grid parameters

**Arbitrage**
- `GET /arb/status` - Arb strategy status
- `GET /arb/opportunities` - Current opportunities
- `GET /arb/history` - Execution history
- `POST /arb/start` - Start arb scanning
- `POST /arb/stop` - Stop arb scanning

**Risk**
- `GET /risk/status` - Risk status and limits
- `POST /risk/circuit-breaker/trigger` - Manually trigger circuit breaker
- `POST /risk/circuit-breaker/reset` - Reset circuit breaker

### WebSocket

Connect to `/ws` for real-time updates:

```javascript
const ws = new WebSocket('ws://localhost:8080/ws');
ws.onmessage = (event) => {
  const msg = JSON.parse(event.data);
  console.log('Event:', msg.type, msg.data);
};
```

Events include: `trade_executed`, `position_updated`, `price_update`,
`circuit_breaker_triggered`, `strategy_started`, `strategy_stopped`.

### Authentication

The API uses JWT tokens. Obtain a token via your configured auth method
and include it in the `Authorization` header:

```
Authorization: Bearer <your-jwt-token>
```

## Backtesting

Test your strategies against historical data before risking real capital.

### Running a Backtest

```bash
flowpilot backtest -c config/default.toml -p data/btc_prices.csv
```

### CSV Data Format

**Price ticks** (timestamp, price, optional bid/ask/volume):
```csv
timestamp,price,bid,ask,volume
1700000000,42000.50,41999.00,42002.00,1500
1700000060,42010.00,42008.50,42011.50,1200
```

**OHLCV candles**:
```csv
timestamp,open,high,low,close,volume
1700000000,42000,42500,41800,42300,50000
1700003600,42300,42800,42200,42600,48000
```

### Backtest Output

The backtester reports:

- **Total P&L**: Net profit/loss over the period
- **Number of Trades**: Buy and sell count
- **Win Rate**: Percentage of profitable round-trips
- **Max Drawdown**: Largest decline from peak equity
- **Sharpe Ratio**: Risk-adjusted return metric
- **Equity Curve**: Time series of portfolio value

### Strategy-Specific Backtesting

Each strategy has its own backtester:

- **Grid**: Tests grid placement and fill simulation
- **Arb**: Includes Jito bundle success/failure simulation
- **LP**: Tracks impermanent loss and fee accrual over time

### Limitations

Backtesting cannot perfectly predict live performance:

- Historical fills may not reflect actual slippage
- Jito bundle success rates are simulated, not actual
- Market impact of your orders is not modeled
- Past performance does not guarantee future results

Use backtesting to validate strategy logic and parameter sensitivity, not
to predict exact returns.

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

### Alpha/edge: "no candidates found" every cycle

This is normal when the market is quiet. Candidates must pass all filters
(liquidity, volume, momentum, risk score). Lower `min_price_change_1h` or
`min_signal_score` to widen the funnel, but expect more noise.

### Alpha/edge: "tokensafe rate limited" / 429 errors

Free TokenSafe tier allows ~10 requests/minute. Alpha has a built-in 6-second
sleep between checks. For edge, set `TOKENSAFE_API_KEY` in `.env` for
enterprise access (600/min, no delays).

### Alpha/edge: "Jupiter Ultra swap failed"

Jupiter Ultra may reject swaps due to insufficient liquidity, excessive
slippage, or temporary API issues. Check that your wallet has enough USDC
and SOL (for gas). Increase `max_slippage_bps` if legitimate swaps are
failing on volatile tokens.

### Build fails on Solana crates

The Solana SDK has heavy dependencies. Make sure you have enough RAM
(2 GB+ recommended) and disk space. On resource-constrained VPS instances,
consider building locally and copying the binary.

## License

MIT
