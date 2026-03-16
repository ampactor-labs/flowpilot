# Edge Strategy Roadmap

Tiered growth plan: each tier unlocked by sustained profitability at the previous level.
Infrastructure spend justified only after the bot proves it can generate returns.

## Tier 0 — Adaptive Feedback Loop ($50 budget, $0/mo infra)

**Status:** Implemented.

**What it adds:**
- Session drawdown scaling (progressive position reduction during losing streaks)
- Half-Kelly criterion sizing (optimal bet size from rolling trade history)
- Adaptive wallet ranking (Top/Middle/Bottom/Demoted tiers by cumulative P&L)
- Source quality feedback (score weight adjustment by signal source profitability)
- `/edge stats` analytics command (source breakdown, Kelly factor, expectancy)
- `/edge wallets` ranking command (full wallet performance with tier assignments)

**Key files:** `positions.rs` (Kelly, drawdown), `strategy.rs` (wallet ranking, source quality),
`types.rs` (WalletRank, SourcePerf), `scoring.rs` (score_candidate_with_overrides)

## Tier 1 — Real-Time Data ($50-200 budget, $249/mo infra)

**Unlock condition:** >20% monthly ROI sustained for 2+ months.

**What it adds:**
- Yellowstone gRPC streaming (sub-50ms graduation signals vs current polling)
- Real-time price feeds for trailing stop accuracy
- Equity curve snapshots for Sharpe ratio calculation
- Enhanced copy-trade: real-time wallet monitoring vs polling

**Expected improvement:** 30-50% reduction in entry latency for graduated tokens.
Current polling at 60s intervals means missing the first movers on pump.fun graduates.

**Cost:** Helius Business plan ($249/mo) for Yellowstone gRPC access.

## Tier 2 — Transaction Optimization ($200-1K budget, $249/mo infra)

**Unlock condition:** Compounding past $200 from Tier 1 returns.

**What it adds:**
- Raw transaction construction for entries (bypass Jupiter routing overhead)
- Jito `sendTransaction` for priority landing (not bundles — too high phantom rate)
- Versioned transactions with address lookup tables for smaller tx size
- Compute unit optimization (right-sized CU limits per instruction)

**Expected improvement:** 100-200ms faster entries. At current volumes, ~2-5% more
winning entries from beating other bots to liquidity.

**Cost:** Same Helius plan. Jito tips ~0.0001 SOL/tx ($0.02).

## Tier 3 — Infrastructure ($1K-5K budget, $400-650/mo infra)

**Unlock condition:** Sustained profitability proving the strategy works at scale.

**What it adds:**
- ShredStream pre-validation data (see transactions before they hit the mempool)
- Co-located VPS (Amsterdam/Frankfurt, near Solana validators)
- Dedicated RPC node (eliminates rate limits and shared load)
- Multi-wallet operation (spread risk, parallel entries)

**Expected improvement:** Sub-100ms total latency. First-mover advantage on
high-signal tokens where speed is the primary edge.

**Cost:** ShredStream ($150/mo) + VPS ($250-500/mo).

## Tier 4 — Intelligence ($5K+ budget, $750-1400/mo infra)

**Unlock condition:** Capital base supports infrastructure costs as <5% of monthly returns.

**What it adds:**
- ML transaction graph model (predict rug probability from on-chain patterns)
- FinBERT sentiment analysis (Crypto Twitter signal for entry timing)
- Adversarial liquidity simulation (model LP removal scenarios before entry)
- Cross-chain arbitrage (bridge SOL profits to other chains during cooldowns)

**Expected improvement:** Higher signal quality → fewer losing trades → better Kelly
factor → faster compounding. The feedback loop compounds intelligence improvements.

**Cost:** GPU inference ($500-900/mo) + data feeds ($250-500/mo).

---

## Decision Framework

Each tier upgrade requires answering:

1. **Does the current bottleneck match the upgrade?** Don't buy speed if the problem
   is signal quality. Don't buy signal if the problem is capital.

2. **Can you absorb 2 months of infra cost from trading profits?** If a bad month
   means you can't pay for infrastructure, the tier is premature.

3. **Is the expected improvement measurable?** Before upgrading, define the metric
   (entry latency, win rate, expectancy) and the target. After upgrading, measure
   within 2 weeks. If no improvement, downgrade.

4. **Does the upgrade compound with existing features?** Yellowstone + adaptive
   feedback compounds (faster signals + better sizing = multiplicative edge).
   Yellowstone alone without feedback is additive at best.
