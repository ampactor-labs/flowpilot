# Trading Fundamentals

Domain theory for the flowpilot trading platform. Covers the mathematical and
conceptual foundations behind each strategy, with cross-references to the
implementing source files.

---

## 1. Grid Trading Theory

### Overview

Grid trading places a ladder of limit orders at evenly spaced price levels
within a defined range `[lower_price, upper_price]`. When price oscillates
within the range, alternating buy and sell orders fill, capturing the spread
between adjacent grid levels as profit.

The strategy earns from **volatility in a sideways market**. It loses in
trending markets, where price moves persistently in one direction.

### Price Level Computation

Source: `crates/flowpilot-grid/src/grid.rs:21-94`

**Arithmetic spacing** — equal absolute price gaps:

```
step = (upper - lower) / count
level[i] = lower + i * step    for i in 0..=count
```

Example: lower=48000, upper=52000, count=20 → step=200, levels at 48000,
48200, 48400 ... 52000.

**Geometric spacing** — equal percentage gaps:

```
ratio = (upper / lower) ^ (1 / count)
level[i] = lower * ratio ^ i    for i in 0..=count
```

Example: lower=100, upper=400, count=2 → ratio=2.0, levels at 100, 200, 400.

The geometric computation uses `f64::powf` internally because `Decimal` has no
native exponential function. The result is converted back to `Decimal` with 8
decimal places. For grid levels this rounding is smaller than price_precision,
making it acceptable. See `crates/flowpilot-grid/src/grid.rs:70-98`.

**When to use each:**
- Arithmetic: narrow ranges (< 10%), stable assets, easy mental math.
- Geometric: wide ranges, volatile assets (equal % risk per level), better
  concentration of orders near current price.

### Order Placement Logic

Source: `crates/flowpilot-grid/src/grid.rs:104-151`

After a buy fills at `buy_price`, a sell is placed at:
- Arithmetic: `buy_price + step`
- Geometric: `buy_price * ratio`

After a sell fills at `sell_price`, a buy is placed at:
- Arithmetic: `sell_price - step`
- Geometric: `sell_price / ratio`

### Round-Trip Profit Formula

Each complete buy+sell cycle captures:

```
gross_profit = quantity * grid_spacing
             = quantity * (upper - lower) / count            (arithmetic)
```

Net of two maker fees (one per side):

```
net_profit = gross_profit - 2 * fee_rate * quantity * price
```

For Crypto.com's maker fee of 0.075%:

```
net_profit = quantity * step - 2 * 0.00075 * quantity * avg_price
           = quantity * (step - 0.0015 * avg_price)
```

**Break-even condition**: `step > 0.0015 * avg_price`, or equivalently,
`step / avg_price > 0.15%`. Grid spacing must exceed the round-trip fee rate
or every fill is a net loss.

### When Grids Work vs. Fail

**Profitable conditions** (sideways / ranging market):
- Price oscillates within the range, filling buys and sells repeatedly.
- Low directional bias.
- Higher volatility within the range increases fill frequency.

**Unprofitable conditions** (trending market):
- Strong downtrend: price falls through the entire grid, accumulating the base
  asset at increasing losses. The stop-loss (`stop_loss` config) limits this.
- Strong uptrend: all buys are filled, price exits the top, you hold only quote
  currency and miss the upside. The take-profit (`take_profit` config) can exit
  into strength.

**Fees are significant at small sizes.** With $200 across 20 grids, each level
holds $10. A $200 BTC grid step at $50,000 price: step/price = 0.4%, which
exceeds the 0.15% fee threshold. But each fill earns only `$10 * 0.004 = $0.04`
gross, or ~$0.025 net of fees. Hundreds of fills are needed to generate
meaningful returns.

---

## 2. Concentrated Liquidity (LP)

### Overview

Concentrated liquidity (Uniswap v3 style, implemented on Solana by Orca
Whirlpools and Raydium CLMM) allows LPs to provide liquidity only within a
specific price range `[price_lower, price_upper]`. This concentrates capital
where trading actually happens, earning proportionally more fees than a full-range
position.

### Tick Math

Source: `crates/flowpilot-lp/src/rebalance/tick_math.rs`

Price levels are represented as integer **ticks** following the formula:

```
price = 1.0001 ^ tick
```

Converting price to tick:

```
tick = floor(ln(price) / ln(1.0001))
```

Implementation at `crates/flowpilot-lp/src/rebalance/tick_math.rs:18-33`.
`MIN_TICK = -887272`, `MAX_TICK = 887272`.

Tick spacing is determined by fee tier:

| Fee tier | Tick spacing |
|---|---|
| 0.01% (1 bps) | 1 |
| 0.05% (5 bps) | 10 |
| 0.30% (30 bps) | 60 |
| 1.00% (100 bps) | 200 |

All valid ticks must be multiples of the pool's tick spacing.

### Token Amounts from Liquidity

Source: `crates/flowpilot-lp/src/il.rs:152-183`

Given virtual liquidity `L` and current price `P` within range `[Pa, Pb]`
(where `Pa = sqrt(price_lower)`, `Pb = sqrt(price_upper)`, `P_clamped = clamp(sqrt(P), Pa, Pb)`):

```
token0 = L * (Pb - P_clamped) / (P_clamped * Pb)    if P < Pb
token1 = L * (P_clamped - Pa)                         if P > Pa
```

If price is below the range: all token0, no token1.
If price is above the range: all token1, no token0.
If price is in range: both tokens.

### Impermanent Loss for Concentrated Liquidity

Source: `crates/flowpilot-lp/src/il.rs:249-295`

For a concentrated position, IL is calculated as:

```
LP_value   = token0(P_current) * P_current + token1(P_current)
HODL_value = token0_deposited  * P_current + token1_deposited

IL_ratio    = (LP_value - HODL_value) / HODL_value
IL_absolute = LP_value - HODL_value
```

`IL_ratio` is negative when LP_value < HODL_value (loss vs. holding).

Out-of-range positions stop accumulating IL: all liquidity is in the unfavored
token, so position value tracks that token's price the same way as hodling it.

The broader point: concentrated liquidity **amplifies IL** within the range
relative to a full-range position. Narrower range = higher fees when in range,
but larger IL when price moves significantly.

### Rebalancing Strategies

Source: `crates/flowpilot-lp/src/rebalance/strategies.rs`

**Hold** (`HoldStrategy`): never rebalance. Earn fees when in range; idle when
out of range. Minimizes transaction costs. Good for stable pairs.

**Centered** (`CenteredStrategy`): rebalance to center on current price whenever
price approaches a boundary (`rebalance_trigger_pct` from the edge). New range:
`[current_price * (1 - width/2), current_price * (1 + width/2)]`. Source:
`crates/flowpilot-lp/src/rebalance/strategies.rs:140-204`.

**Asymmetric** (`AsymmetricStrategy`): different offsets above and below. Useful
for directional views (`bullish()` = -3%/+10%). Only rebalances when price moves
`exit_threshold_pct` outside the range. Source: `crates/flowpilot-lp/src/rebalance/strategies.rs:207-298`.

**Volatility-Adaptive** (`VolatilityAdaptiveStrategy`): scales range width by
realized volatility:

```
multiplier = sqrt(realized_vol_24h / target_daily_vol)
             clamped to [min_range_multiplier, max_range_multiplier]
effective_width = base_range_width_pct * multiplier
```

Narrows in calm markets to earn more fees; widens in volatile markets to reduce
IL. Source: `crates/flowpilot-lp/src/rebalance/strategies.rs:300-401`.

**Fee-Aware** (`FeeAwareStrategy`): the most cost-conscious strategy. Before
rebalancing, projects the fee improvement from tightening the range:

```
improvement_pct = (current_width / proposed_width - 1) * 100
```

Computes time-to-breakeven = `estimated_rebalance_cost / hourly_fee_improvement`.
Rebalances only if `breakeven_hours <= max_breakeven_hours` (default: 24h).
Source: `crates/flowpilot-lp/src/rebalance/strategies.rs:421-492`.

### Tick Conversion Helpers

Source: `crates/flowpilot-lp/src/rebalance/tick_math.rs:67-80`

- `offset_tick(price, pct, spacing)`: tick for `price * (1 + pct/100)`, aligned to spacing.
- `ticks_in_range(lower, upper, spacing)`: number of valid ticks in a range.

---

## 3. Solana DEX Arbitrage

### Overview

The arb strategy scans multiple Solana DEXs for the same token pair. When the
same pair trades at meaningfully different prices on two DEXs, the strategy
executes an atomic swap: buy on the cheaper DEX, sell on the more expensive one,
all in one transaction (or Jito bundle).

### Price Discovery

Source: `crates/flowpilot-arb/src/`

The scanner queries Jupiter, Raydium, and Orca in parallel for quote prices on
each configured token pair. Jupiter is an aggregator that internally routes
across many underlying pools; the quote from Jupiter represents the best
achievable price considering routing.

A spread is actionable if:

```
spread_bps = (price_high - price_low) / price_low * 10_000 >= min_profit_bps
```

After deducting:
- Solana transaction fees (~0.000005 SOL per signature)
- Jito tip (`jito_tip_lamports`)
- Slippage on both legs (price impact of the trade size)

### MEV Protection via Jito Bundles

Source: `crates/flowpilot-solana/src/jito.rs`

Arb transactions submitted to the public mempool are vulnerable to sandwich
attacks. Jito bundles solve this:

1. Build the swap transaction(s) and tip instruction
2. `JitoClient::build_bundle`: serialize up to 5 transactions to base58
   (`crates/flowpilot-solana/src/jito.rs:69-94`)
3. `JitoClient::send_bundle`: POST to `{jito_block_engine_url}/api/v1/bundles`
   (`crates/flowpilot-solana/src/jito.rs:97-142`)
4. Poll `JitoClient::get_bundle_status` until status is `Landed` or timeout
   (`crates/flowpilot-solana/src/jito.rs:145-186`)

Tip calculation: the tip must be competitive enough for a block builder to
include the bundle. Start with 10,000 lamports and increase during high-demand
periods.

The Jito tip instruction transfers lamports from the bot wallet to one of the
8 Jito tip accounts:
```
tip_account = 96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5
```
See `crates/flowpilot-solana/src/jito.rs:188-198`.

### Realistic Expectations for Retail Arb

On-chain MEV on Solana is dominated by professional searchers with:
- Sub-millisecond latency to validators
- Bare-metal servers co-located near Solana clusters
- Sophisticated multi-path routing algorithms

As a retail participant:
- Popular pairs (SOL/USDC) will rarely yield net-positive opportunities.
- Long-tail pairs have less competition but also lower liquidity and higher
  slippage risk.
- The scan interval (`scan_interval_ms`, default 500ms) is much slower than
  professional bots operating in microseconds.
- Use arb for learning and exploration; do not expect consistent profit
  competing with professional MEV infrastructure.

---

## 4. Signal-Driven Trading (Alpha and Edge)

### Token Discovery

Both alpha and edge discover tokens through multiple sources:

| Source | Description |
|---|---|
| `JupiterTrending` | Jupiter Token API v2 — top trending |
| `JupiterTopTraded` | Highest 24h volume |
| `JupiterOrganicScore` | Highest organic (non-bot) score |
| `JupiterRecent` | Recently listed tokens |
| `DexScreenerBoosted` | Tokens with paid promotion boosts |
| `CopyTrade` (edge only) | Smart-money wallet activity |

### Signal Scoring (Edge)

Source: `crates/flowpilot-edge/src/scoring.rs:12-44`

Edge computes an 8-factor composite score (0.0-1.0):

```
score = source_quality    * 0.15
      + momentum          * 0.20
      + organic_score     * 0.20
      + buy_pressure      * 0.10
      + vol_liq_ratio     * 0.10
      + liquidity_depth   * 0.10
      + holder_count      * 0.05
      + audit_cleanliness * 0.10
```

**Momentum** sweet spot is 5-30% 1h gain. Below 2%: score=0.3; above 50%: score=0.5.
Multi-timeframe alignment bonus (+0.2) if 5m and 1h both positive.

**Anti-chase multipliers** prevent buying into parabolic moves:
- If 1h change > +100%: score *= 0.2
- If 24h change > +500%: score *= 0.1

### Safety Gates

**Alpha**: single-layer Tokensafe check. Token is rejected if
`risk_score > max_risk_score`, `can_sell == false`, or `has_liquidity == false`.
Source: `crates/flowpilot-alpha/src/safety.rs`.

**Edge**: 4-layer gate (all must pass):
1. Jupiter Shield — warning-free
2. Token API audit — mint and freeze authorities disabled
3. RugCheck — on-chain risk analysis (authorities, LP, holders)
4. Bundler detection — Solana Tracker bundler concentration
Source: `crates/flowpilot-edge/src/safety.rs` (full implementation at lines 80-248).

### Position Management

**Alpha** (soft exits via market swaps):
- Monitor price on each tick cycle
- Exit triggers: `pnl_pct >= take_profit_pct`, price < `highest_price * (1 - trailing_stop_pct/100)`,
  or age > `max_position_age_hours`
- Source: `crates/flowpilot-alpha/src/strategy.rs:150-203`

**Edge** (hard exits via on-chain Trigger orders):
After entry, four orders are placed on-chain immediately:
- TP1: sell 33% at entry + `take_profit_tier1_pct` (default +50%)
- TP2: sell 50% of remaining at entry + `take_profit_tier2_pct` (default +100%)
- TP3: sell all remaining at entry + `take_profit_tier3_pct` (default +200%)
- Stop: dynamic trailing stop-loss, updated when price reaches new highs

Exits are executed by Jupiter's keeper network without requiring the bot to
be online. Source: `crates/flowpilot-edge/src/trigger.rs`.

Trailing stop update logic: when price reaches a new high, the old stop order
is cancelled on-chain and replaced with a floor at `price * (1 - trailing_stop_pct/100)`.
Source: `crates/flowpilot-edge/src/strategy.rs:143-191`.

### Anti-Chase Logic

Position entries apply a `min_signal_score` filter (edge) and a
`min_price_change_1h` filter (both strategies). High-momentum tokens that have
already moved parabolically are penalized by the scoring anti-chase multipliers.

The alpha scanner scans at most 5 candidates per cycle for safety checking
(respecting the 6-second Tokensafe rate limit for alpha's safety gate). Only
the first safe candidate triggers an entry per cycle.

---

## 5. Risk Management

### Architecture

Source: `crates/flowpilot-risk/src/lib.rs`

`RiskManager` implements the `RiskGate` trait and is shared across all strategies
via `Arc<RwLock<RiskManager>>`. Every order passes through `check_order` before
placement. See `docs/DESIGN_DECISIONS.md#ADR-005` for architectural rationale.

### Position Sizing

Source: `crates/flowpilot-risk/src/limits.rs`

`LimitChecker::check_position_size` computes the maximum allowed order size:

```
max_value = portfolio.total_value_usdt * max_position_pct / 100
max_quantity = max_value / order_price
```

If `order.quantity > max_quantity`, the decision is `RiskDecision::ReduceSize { max_quantity }`.
The strategy should reduce and resubmit rather than abandon the order.

### Drawdown Calculation

Source: `crates/flowpilot-core/src/types.rs:294-327` (Portfolio), `crates/flowpilot-risk/src/circuit_breaker.rs`

Drawdown is tracked on the `Portfolio` struct:

```
current_drawdown_pct = (peak_value - current_value) / peak_value * 100
```

`peak_value` is updated whenever `total_value_usdt` exceeds it.

The circuit breaker trips when `current_drawdown_pct >= max_drawdown_pct`
(config default: 10%). Once tripped, all orders are rejected for
`circuit_breaker_cooldown_secs` (default: 300 seconds = 5 minutes). After
cooldown, the breaker resets if drawdown has recovered below the threshold.
Source: `crates/flowpilot-risk/src/circuit_breaker.rs:32-86`.

### Daily Loss Limit

Source: `crates/flowpilot-risk/src/limits.rs`

`LimitChecker` accumulates realized losses throughout the trading day. A loss is
recorded when a sell trade executes below the average entry price for that asset.
If `daily_loss >= daily_loss_limit`, all orders are rejected until midnight UTC
(`reset_daily()` is called).

### Circuit Breaker Flow

```
check_order() called
    |
    +--> is_circuit_breaker_active() ?
    |        |
    |        yes --> Rejected { reason: "circuit breaker active" }
    |
    +--> daily_loss >= daily_loss_limit ?
    |        yes --> Rejected { reason: "daily loss limit" }
    |
    +--> open_orders >= max_open_orders ?
    |        yes --> Rejected { reason: "open orders limit" }
    |
    +--> position_value > max_position_pct ?
    |        yes --> ReduceSize { max_quantity }
    |
    +--> any stop_loss triggered ?
             yes --> Rejected { reason: "stop-loss active" }
             no  --> Approved
```

### Stop-Loss per Strategy

Source: `crates/flowpilot-risk/src/stop_loss.rs`

Strategies can register stop-loss thresholds via `RiskManager::add_stop_loss(threshold_pct)`.
When `portfolio.current_drawdown_pct >= threshold_pct`, `StopLoss::evaluate()` trips it.
Tripped stop-losses block all further orders until `reset_daily()` is called.

### Edge Circuit Breaker (Strategy-Level)

Edge has an additional strategy-level circuit breaker independent of `RiskManager`.
Source: `crates/flowpilot-edge/src/strategy.rs:264-283`.

```
drawdown_pct = (invested - portfolio_value) / invested * 100
```

If `drawdown_pct >= circuit_breaker_pct` (default: 25%), new entries are blocked
for that tick cycle. Unlike the `RiskManager` circuit breaker, this is not time-based;
it re-evaluates every tick.
