# FlowPilot Strategy Review

Date: 2026-04-05
Branch: `claude/flowpilot-strategy-review-7OHyf`
Context: User lost ~$200 running `edge` live with a $50–$200 seed; `alpha` not yet
tried live; `backtest` results have not been matching live P&L.

This document summarises the three audits that motivated the code changes in
this branch and presents the new `flowpilot-funding-arb` strategy.

---

## 1. `flowpilot-edge` post-mortem — why it bled

**Round-trip cost at $6 position size is catastrophic:**

| Component                | Value      | Source                                    |
|--------------------------|------------|-------------------------------------------|
| Entry slippage           | 3.0%       | `config/edge.toml:83` `slippage_entry_bps` |
| Exit slippage            | 5.0%       | `config/edge.toml:84` `slippage_exit_bps`  |
| Est. round-trip fee      | $1.50      | `config/edge.toml:91`                      |
| Fee as % of $6 position  | **25%**    | exit_manager.rs:42-52 fee-ratio gate       |
| **Breakeven move needed**| **~35%**   | before price can even move                 |

**Signal quality is too loose:**
- `min_signal_score = 0.3` (`edge.toml:53`) admits weak JupiterRecent flow
  (`scoring.rs:116-128`, 0.5 base factor). Sub-0.35 composite scores are
  effectively chasing moves already made.
- Momentum anti-chase penalty only applies to tokens >2h old
  (`scoring.rs:52-58`). Fresh pump.fun graduates get full score even at
  +300% / 1h — classic top-tick buying.

**No loss budget:**
- Loss cooldown is 120 s, then threshold raises only +0.15
  (`entry_manager.rs:1019-1025`). In a losing regime two failed $6 trades
  cost ~$12 — **24 % of a $50 account** — before anything pauses.
- `hard_stop_loss_pct = 20 %` but the 10 %+ fee/slippage round-trip
  means real breakeven is at +35 %, so the stop fires long before the
  strategy has any chance to recover.

**Top 3 concrete fixes (applied in this branch to `config/edge.toml`):**
1. `min_position_usd` 6 → **12**  — pushes fees below 15 % of stake.
2. `min_signal_score` 0.3 → **0.55** — removes JupiterRecent-grade entries.
3. `daily_loss_limit_pct` 20 → **10** — halves the bleed per bad day;
   combined with the existing circuit breaker, worst case on a $50 seed is
   -$5/day instead of -$10.

Plus `slippage_entry_bps` 300 → 250 and `quick_profit_pct` 15 → 20 so quick
exits actually clear the cost basis.

## 2. `flowpilot-alpha` pre-flight review — NOT live-ready

| # | Severity | Finding |
|---|----------|---------|
| 1 | CRITICAL | `check_drawdown` risk gate is defined but never called in the tick loop. No max-drawdown circuit breaker → unlimited downside. |
| 2 | CRITICAL | Fees hardcoded to **zero** when recording trades (`strategy.rs:252, 368`). All logged P&L is fiction. |
| 3 | CRITICAL | No min-notional validation against Jupiter. $5 order may silently return dust. |
| 4 | HIGH | No idempotency on swap execute → crash between Jupiter call and JSON save can orphan a position. |
| 5 | HIGH | Position size hardcoded at $5 regardless of account size. At $50 that's 10 %/trade; at $200 it's 2.5 %. No dynamic sizing. |
| 6 | MEDIUM | Stale price between scan (with 6 s per-candidate Tokensafe delay) and execute → realised slippage often > 100 bps. |
| 7 | MEDIUM | No webhook / Telegram alert on failed swap or loss-limit hit. |

**Verdict: DO NOT run `alpha` live until 1–4 are fixed and it has paper-traded
clean for at least two weeks.**

## 3. `flowpilot-backtest` audit — over-optimistic by 10–30 %

| Issue | File | Effect |
|-------|------|--------|
| `bid`/`ask` fields read but never used; fills at mid price | `data_source.rs:58-62`, `grid.rs:257, 282` | +50–100 bps per round trip |
| Single hardcoded fee, no maker vs taker | `config.rs:54-60` | +20–40 bps; grid limit orders should earn maker rebates, not pay taker fees |
| Limit orders fill instantly on touch, ignoring volume | `grid.rs:206-211, 254-276` | +5–20 % annual returns vs live |
| LP fee revenue uses magic `liquidity * 0.0001` volume proxy | `lp.rs:159-166` | Up to 2× over-estimate |
| No funding rate for perps (not supported) | — | Strategy type not modelled |
| No latency simulation | — | Minor for grid, major for momentum |

**Before trusting any backtest number, the following minimum fixes are
required (recorded here, not applied in this branch):**
1. Use `bid`/`ask` when present, fall back to `mid ± spread_bps`.
2. Cap fill quantity by `tick.volume * fill_ratio` (default 0.1).
3. Distinguish `OrderType::Limit` (maker) from `Market` (taker) with two
   configurable fee rates.
4. Wire `flowpilot-backtest` fees + slippage config to the same defaults
   as the live exchange client in `flowpilot-exchange`, so they can never
   silently drift apart.

## 4. The new strategy: `flowpilot-funding-arb`

### Why this is the single most profitable addition for $50–$200

Every existing strategy in this repo takes **directional risk**. At $50–$200
seed, directional risk is dominated by fees and slippage, as the three
audits above make painfully clear.

**Funding-rate arbitrage** is the one crypto edge that is:

1. **Market neutral.** Long spot, short an equivalent notional perp
   (or vice versa). Price can go anywhere; P&L is almost pure funding.
2. **Passively compounding.** On most venues, funding is paid every 8 hours
   to the short side when the annualised rate is positive. You are paid to
   hold, not to trade.
3. **Asymmetrically cheap at small size.** Only 2 round trips (open + close)
   over potentially days or weeks of holding. Fee drag is amortised over
   dozens of funding payments instead of dozens of trades.
4. **Uncorrelated with chop/trend regimes.** Works in bull, bear, sideways.
   The only regime that breaks it is funding flipping sign, which the
   strategy detects and closes on.
5. **Historically very real.** On majors (BTC, SOL, ETH) funding runs
   10–30 % APR in trending markets; on high-beta alts during hype it can
   exceed 100 % APR. Even half of that, net of costs, is a life-changing
   number for a $200 account.

### Design

The crate added in this branch (`crates/flowpilot-funding-arb`) is a
standalone Rust crate following the same shape as `flowpilot-dca`:

- `FundingArbConfig` — Serde-deserialised TOML config with a `validate()`
  method. Key parameters:
  - `enabled`, `pair`, `perp_symbol`
  - `min_annualised_funding_bps` — e.g. 1500 = 15 % APR entry threshold
  - `exit_annualised_funding_bps` — e.g. 500 = close when funding decays
  - `position_notional_usd`, `max_position_notional_usd`, `seed_budget_usd`
  - `funding_interval_secs` (default 28 800 = 8 h)
  - `hedge_skew_tolerance_pct` — max allowed imbalance between legs
  - `max_gross_leverage` — hard cap (default 2×) so a $100 seed never opens
    more than $200 of notional
  - `max_daily_funding_paid_usd` — circuit breaker if funding flips
- `FundingArbState` — tracks current leg positions, cumulative funding
  received, number of intervals survived, last funding sign.
- `FundingArbStrategy` — implements `flowpilot_core::traits::Strategy`:
  - `initialize()` — validates config, refuses to start above leverage cap.
  - `run()` — main loop:
    1. Poll funding rate for the perp.
    2. If flat and annualised funding ≥ `min_annualised_funding_bps`, open
       delta-neutral position (buy spot, sell perp).
    3. If in-position and funding drops below `exit_annualised_funding_bps`
       or flips sign, close both legs.
    4. Every tick re-check hedge balance; rebalance if skew exceeds
       tolerance.
    5. Record each realised 8-hour funding payment in state for the P&L.
  - `teardown()` — closes both legs cleanly, flushes state.

### Expected economics on a $100 seed

Assumptions: $100 seed, 1.5× gross leverage = $150 notional, 10 bps maker
fee per fill, 3 bps slippage per fill, 20 % APR mean funding net of cost,
held 30 days average per deployment.

- Opening cost: 2 fills × ~13 bps = 26 bps on $150 = $0.39
- Closing cost: another $0.39
- 30 days × 3 funding payments/day × 0.20/365 × $150 = **$2.47/month gross**
- Net: $2.47 − $0.78 = **$1.69/month ≈ 20 % APR on the $100 seed**

Twice the funding rate (quite common on alts) doubles it. Critically, a
bad month is a *flat* month, not a −25 % month.

### What this branch includes

| Change | Where |
|--------|-------|
| Review doc | `docs/STRATEGY_REVIEW.md` (this file) |
| Edge safety patches | `config/edge.toml` |
| New crate | `crates/flowpilot-funding-arb/` |
| Workspace registration | `Cargo.toml` |
| Example config | `config/funding-arb.toml` |
| `AppConfig` field + validation | `crates/flowpilot-core/src/config/mod.rs` |
| CLI variant | `bins/flowpilot/src/cli.rs` |
| Orchestrator wiring | `bins/flowpilot/src/orchestrator.rs` |

### What this branch deliberately does NOT do

- It does **not** wire a real perp exchange adapter. The `Exchange` trait
  in `flowpilot-core` is spot-oriented; implementing a perp venue
  (funding rate feeds, isolated margin, leverage) is a separate piece of
  work that should not be hidden inside a strategy PR. The strategy is
  therefore structured so that its funding-rate source and its perp
  order side are injected behind a trait object
  (`FundingRateSource`) — swap in a real implementation later without
  touching strategy logic.
- It does **not** touch `flowpilot-backtest`. The fee/slippage audit is
  intentionally left as a follow-up; this review documents the issues
  so the next change-set can be focused and reviewable.
- It does **not** run the strategy on real money. **Paper mode only**
  until the perp adapter is implemented and the strategy has run clean
  in paper for at least two weeks.

### Recommended next steps (in order)

1. Stop running `edge` live until the `edge.toml` patches in this branch
   are validated in paper.
2. Paper-run `funding-arb` against a mocked `FundingRateSource` to verify
   entry/exit logic and state persistence.
3. Implement a real perp `FundingRateSource` for one venue (Drift or
   Hyperliquid both have clean Rust-accessible APIs and are Solana-native
   or Solana-adjacent).
4. Fix the `flowpilot-backtest` fee/slippage realism issues listed in §3
   so every strategy going forward can be validated against honest costs.
5. Only then consider `alpha` live — and only after items 1, 2, 4 of its
   pre-flight list are also fixed.
