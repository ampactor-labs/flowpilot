# Live Trading Operations

> Operational reference for running flowpilot live. For code structure and crate reference, see [CLAUDE.md](../CLAUDE.md).

This system trades real money. Every decision — code change, config tweak, process launch — has immediate financial consequences. These rules are non-negotiable.

### Launch Protocol

**Pre-launch checklist (every time, no exceptions):**

1. **Query wallet on-chain.** Never trust cached/remembered balances. Always RPC query for SOL balance, USDC balance, and any stranded tokens before making any decision.
2. **Check for stale processes.** `pgrep -af flowpilot` — kill any orphans before launching.
3. **Verify config.** Read `config/edge.toml`. Confirm `paper_mode`, position sizes, and copy wallets match intent.
4. **Check position state.** Read `data/edge/edge_positions.json` — know what positions exist.
5. **Assess capital sufficiency.** USDC must be >= `min_position_usd` + reserve + fees. If not, the bot will run but cannot enter — wasting gas for nothing.
6. **Use live prices.** Never estimate SOL price from memory. Always query CoinGecko/Jupiter for current price when calculating wallet USD value.

**Launch command (always this form):**
```bash
nohup ./target/release/flowpilot run --strategy edge --fresh -c config/edge.toml > data/edge/edge.log 2>&1 &
```
- `nohup` + `&` = survives terminal close
- `> data/edge/edge.log 2>&1` = full log capture (NEVER pipe through `head` or `tee` with limits)
- `--fresh` = clean position state (use when no positions should carry over)
- Omit `--fresh` only when resuming with existing open positions

**Tail the logs:**
```bash
tail -f data/edge/edge.log                                    # everything
tail -f data/edge/edge.log | grep -E "ENTRY|EXIT|scout|graduated|trailing|hard stop"  # trades only
tail -f data/edge/edge.log | grep "\[tick"                    # heartbeat only
```

### Kill Protocol

**When to kill immediately (within 5 seconds):**
- Any exit path failing repeatedly (triggers not placing, sells failing)
- Budget tracker diverging from wallet reality
- Unexpected error spam in logs
- Any code bug discovered while bot is running

**How to kill:**
```bash
pkill -f "flowpilot run"    # graceful
# verify:
pgrep -af flowpilot         # should return nothing
```

**After killing:**
1. Check wallet balance on-chain (not from logs)
2. Check for stranded tokens (tokens bought but not tracked in positions file)
3. If stranded tokens exist, sell manually via `scripts/recover-and-swap.js` or run `flowpilot cleanup -c config/edge.toml --sell`
4. Fix the root cause, rebuild release, then re-launch

**NEVER leave the bot running while editing code.** Every 5-second tick is a financial decision. A broken code path bleeds real money.

### Capital Awareness

**The wallet is the single source of truth.** Internal budget trackers, position files, and log output can all diverge from reality. When in doubt, query the chain:
```bash
node -e "require('dotenv').config({path:'.env'}); ..." # see scripts/ for examples
```

**Critical thresholds:**
- Jupiter Ultra minimum swap: **$5 USD** (orders below this are rejected)
- Jupiter Trigger minimum order: **$5 USD** (trailing stops below this fail)
- Minimum viable USDC for trading: **$6+** (covers $5 position + fees + slippage)
- SOL gas per trade: **~0.003-0.005 SOL** (~$0.25-0.40 at $82/SOL)
- ATA rent: **~0.00204 SOL** per token account

**Budget math:**
- `dynamic_max_positions = floor((budget × (1 - reserve_pct)) / target_position_usd)`
- With 1 slot: ALL non-CopyTrade/Graduate candidates are blocked by slot reservation (line ~3927 in strategy.rs)
- With 1 slot: a single scout failure = total loss of trading capital
- **Minimum safe budget: 2× target_position_usd** (so one failure doesn't strand the bot)

### The Scout-First Problem

Edge uses a **scout-first flow** for PumpFun graduates: buy first → gather intel → score → dump if bad. This is fast (catches momentum) but dangerous:

- If the dump-back fails (routing delay, liquidity gone, token frozen), the capital is gone
- On a 1-slot budget, one failed scout = 100% of trading capital lost
- Token names are adversarial — a token literally named "DUMP" passed the safety gate
- The deployer blacklist only helps on repeat encounters, not first contact

**When budget < 2× min_position_usd:** Scout-first flow is inappropriate. Consider disabling PumpFun graduation entries or switching to safety-first flow (check before buying).

### API Realities

**Jupiter Ultra API:**
- Base URL with API key: `https://api.jup.ag` (NOT `lite-api.jup.ag` or `lite.jup.ag`)
- Without API key: `https://lite-api.jup.ag`
- `GET /ultra/v1/order` → sign tx → `POST /ultra/v1/execute`
- Entry swaps use USDC as input_mint (not SOL). SOL is only for gas.
- "Failed" status can still have landed on-chain — always verify via signature

**Jupiter Trigger API:**
- `createOrder` requires `expiredAt` and `slippageBps` as **strings**, not numbers (breaking change)
- $5 minimum order size — affects all exit triggers
- `cancelOrder` returns errors for valid order IDs — non-blocking, best-effort
- `open_orders()` returns `tier: None` and `amount: 0` for some orders — handle gracefully

**Solana Tracker API:**
- Returns `null` for f64 fields on fresh tokens — custom `deserialize_f64_or_null` needed
- Returns bare ints OR `{usd: f64}` objects — `FlexibleUsd` deserializer handles both
- Rate limits aggressively — falls back to Helius RPC

**PumpPortal WebSocket (`wss://pumpportal.fun/api/data`):**
- Graduation events can fire for tokens that are immediate rugs
- Trade events from migration check must be disambiguated from actual graduations
- Channel overflow at high traffic — PumpPortal drops events silently

**Jito (DISABLED):**
- 67% phantom bundle rate — bundles accepted but never land on-chain
- Creates phantom positions (tracked but no tokens exist)
- Do NOT re-enable without adding on-chain verification of bundle landing

### Solana Tracker API Response Shapes

The ST API is unreliable in its response format. Known issues:

| Field | Expected | Actual (fresh tokens) | Fix |
|---|---|---|---|
| `PoolPrice.usd` | `f64` | `null` | `deserialize_f64_or_null` → 0.0 |
| `TraderSummary.win_percentage` | `f64` | `null` | `deserialize_f64_or_null` → 0.0 |
| `BundlerInfo.percentage` | `f64` | `null` | `deserialize_f64_or_null` → 0.0 |
| `FlexibleUsd` fields | `{usd: f64}` | bare `int` or `null` | `FlexibleUsd` visitor handles all 3 |

When adding new ST API response fields, always use `#[serde(default)]` or a custom deserializer. Never trust ST to return the documented type.

### Edge Safety Gate (4-Layer)

```
Shield (honeypot detection)
  AND Audit (freeze/mint authority check)
  AND RugCheck (on-chain rug indicators)
  AND Bundler (supply concentration check)
```

- **High-conviction sources** (CopyTrade, PumpFunGraduated, BondingCurveEntry) bypass RugCheck + Bundler via `check()` — Shield-only safety
- **Shield fail-open on transient errors:** 429/5xx/timeout → pass. 4xx → fail. By design — don't block entries on API flakiness
- **Safety results are cached** — but high-conviction results (which skip layers) must NOT be cached and served to scanner candidates
- **Bundler check** (`max_bundler_pct`): rejects tokens where a single wallet holds >N% of supply

### Position Lifecycle

Every position must follow this lifecycle with no gaps:

```
entry (scout buy or direct buy)
  → exit triggers placed (TP1/TP2/TP3 + TrailingStop)
    → OR NeedsExitPlacement flag set for retry
    → OR stranded marking for manual recovery
  → monitoring (trailing stop updates, stagnation check, age check)
  → exit (trigger fill, software trail, hard stop, stagnation, age, force_close)
    → cancel remaining triggers
    → market sell remaining tokens
    → record PnL
    → credit cached_usdc_balance
    → save state
```

**Every exit path must:** cancel orders → sell tokens → record PnL → credit balance → save. If any step fails, the position must be marked for retry or force_close, never silently dropped.

### Config Hot-Reload

Edit `config/edge.toml` while the bot is running. Changes are detected every ~3 minutes (6th slow tick).

**Safe to reload (no restart needed):**
- copy_wallets, copy_trade_enabled, copy_fixed_amount_usd
- min_signal_score, min_liquidity_usd, min_volume_24h, min_price_change_1h
- trailing_stop_pct, pumpfun_trailing_stop_pct, hard_stop_loss_pct
- take_profit_tier1/2/3_pct
- stagnation_exit_after_mins, stagnation_exit_threshold_pct
- max_position_age_hours, max_entries_per_scan
- slippage_entry_bps, slippage_exit_bps, slippage_emergency_bps

**Requires restart:** paper_mode, seed_budget_usd, data_dir, API keys, scan_interval_secs, fast_tick_secs

### Automation Features

These run automatically during the tick cycle (no manual intervention):

| Feature | Frequency | What it does |
|---|---|---|
| Auto-close empty ATAs | ~6 min | Closes 0-balance token accounts, recovers ~0.002 SOL rent each |
| Auto SOL→USDC rebalance | ~3 min | Sells excess SOL above 0.05 back to USDC (target: 0.03 SOL) |
| Config hot-reload | ~3 min | Detects config file changes, applies safe fields |
| Wallet performance tracking | Every tick | Records per-wallet wins/losses/PnL, auto-skips toxic wallets |
| Scout pre-filter | Every entry | Deployer blacklist (24h) + rejected mint cooldown (30min) |
| Stranded token recovery | ~30s | Detects and attempts to sell orphaned tokens |
| Budget reconciliation | ~30s | Syncs internal budget tracker with actual wallet USDC balance |

### Wallet Performance Auto-Skip

Copy-trade wallets are automatically blocked when:
- **3+ entries AND <20% win rate** (consistent losers)
- **Net PnL worse than -$5** (expensive losers)

Data persisted in `data/edge/wallet_perf.json`. Visible in Telegram `/edge` status with `[SKIP]` tag.

### Key Addresses

```
Wallet:   3RSEY7cYZoaiTCNo4n8wdPG7zYBu31PF6MA8TydDio5p
USDC:     EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v  (6 decimals)
WSOL:     So11111111111111111111111111111111111111112       (9 decimals)
```

Pump.fun tokens end with `pump` and always have 6 decimals. Standard SPL tokens typically have 9 decimals. The executor and trigger code must handle both — hardcoding 6 or 9 will cause 1000x pricing errors on the wrong token type.

### Stranded Tokens

Tokens become stranded when the bot buys but loses track of them. This is the #1 source of capital leaks.

**How tokens get stranded:**
1. **Scout dump fails** — bot buys $5-7, dump-back errors (routing delay, liquidity gone, escrow), tokens stuck in wallet with no position tracking them
2. **Process killed mid-trade** — buy tx landed but position never saved to `edge_positions.json`
3. **Trigger orders execute during restart** — Jupiter Trigger fills while bot is rebuilding state. Position closed but proceeds not tracked (RECONCILED_PHANTOM)
4. **Jito phantom positions** (historical) — bundle "accepted" but never landed. Position tracked but tokens never arrived. Jito is now disabled.
5. **`--fresh` after a trade** — wipes position file but tokens remain in wallet

**How to detect stranded tokens:**
```bash
# Query ALL token accounts — anything with balance > 0 that isn't USDC is potentially stranded
node -e "
require('dotenv').config({path:'.env'});
const {Keypair}=require('@solana/web3.js'), fs=require('fs'), https=require('https');
const kp=Keypair.fromSecretKey(Uint8Array.from(JSON.parse(fs.readFileSync(process.env.SOLANA_KEYPAIR_PATH,'utf-8'))));
function rpc(m,p){return new Promise((ok,no)=>{const url='https://mainnet.helius-rpc.com/?api-key='+process.env.HELIUS_API_KEY;const b=JSON.stringify({jsonrpc:'2.0',id:1,method:m,params:p});const r=https.request(url,{method:'POST',headers:{'Content-Type':'application/json'}},res=>{let d='';res.on('data',c=>d+=c);res.on('end',()=>{try{ok(JSON.parse(d))}catch{no(d)}})});r.on('error',no);r.write(b);r.end()});}
(async()=>{
  const sol=await rpc('getBalance',[kp.publicKey.toBase58()]);
  console.log('SOL:',(sol.result?.value||0)/1e9);
  const tok=await rpc('getTokenAccountsByOwner',[kp.publicKey.toBase58(),{programId:'TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA'},{encoding:'jsonParsed'}]);
  let empty=0;
  for(const a of(tok.result?.value||[])){const i=a.account.data.parsed.info;const amt=parseFloat(i.tokenAmount.uiAmount||0);
    if(i.mint==='EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v')console.log('USDC:',amt);
    else if(amt>0)console.log('STRANDED:',i.mint,'amount:',amt,'raw:',i.tokenAmount.amount);
    else empty++;}
  console.log('Empty ATAs:',empty,'(~'+(empty*0.00204).toFixed(4)+' SOL recoverable)');
})();
"
```

**How to recover stranded tokens:**

1. **Automated (bot running):** `recover_stranded_tokens()` runs every slow tick (~30s). Queries on-chain balance, sells via Jupiter Ultra with emergency slippage (500 bps).

2. **CLI cleanup command (bot stopped):**
   ```bash
   ./target/release/flowpilot cleanup -c config/edge.toml --sell         # cancel triggers + sell tokens
   ./target/release/flowpilot cleanup -c config/edge.toml --sell --force  # force even for active positions
   ```

3. **Manual script (bot stopped, for specific tokens):**
   Edit `scripts/sell-remaining.js` with the mint address and raw amount, then:
   ```bash
   node scripts/sell-remaining.js
   ```

4. **Full recovery (bot stopped, sell everything + swap SOL):**
   Edit `scripts/recover-and-swap.js` with stranded token list, then:
   ```bash
   node scripts/recover-and-swap.js
   ```

**Always run cleanup before `--fresh` restart.** `--fresh` wipes the position file but does NOT sell tokens or cancel trigger orders. Sequence:
```bash
pkill -f "flowpilot run"
./target/release/flowpilot cleanup -c config/edge.toml --sell
# verify wallet is clean (run detection script above)
nohup ./target/release/flowpilot run --strategy edge --fresh -c config/edge.toml > data/edge/edge.log 2>&1 &
```

### Rent and ATAs (Associated Token Accounts)

Every SPL token interaction creates an ATA that costs **~0.00204 SOL** (~$0.17 at $82/SOL) in rent. This rent is recoverable by closing empty accounts.

**How ATAs accumulate:**
- Every token buy creates an ATA (if one doesn't exist for that mint)
- Selling all tokens leaves the ATA open with 0 balance
- The bot trades many tokens → many empty ATAs → SOL locked in rent

**Automated cleanup:** `cleanup_empty_atas()` runs every ~6 min in live mode. Closes 0-balance ATAs in batches of 20, skipping the USDC ATA (which would just be recreated on next trade). Each close recovers ~0.00204 SOL.

**Manual cleanup (if bot not running):**
```bash
# List empty accounts
spl-token accounts   # shows all token accounts with balances

# Close a specific empty account
spl-token close --address <ATA_ADDRESS>

# Close all empty accounts (careful — closes USDC ATA too)
spl-token gc
```

**Cost awareness:** With a $3-10 budget, ATA rent is significant. 10 trades = 10 ATAs = ~0.02 SOL (~$1.65) locked. At micro-budgets, rent can consume 10-15% of capital if not recovered.

### SOL Gas Management

SOL is consumed by every on-chain transaction. The bot needs enough SOL to operate but excess SOL is dead capital (not earning returns as USDC).

**Gas costs per operation:**
| Operation | SOL cost | USD at $82/SOL |
|---|---|---|
| Jupiter Ultra swap (entry/exit) | ~0.003-0.005 | ~$0.25-0.41 |
| Jupiter Trigger create order | ~0.002-0.003 | ~$0.16-0.25 |
| Close empty ATA | ~0.000005 | ~$0.0004 |
| ATA creation (auto) | ~0.00204 | ~$0.17 |

**Automated rebalancing:** `rebalance_gas()` runs every ~3 min. Sells excess SOL → USDC when SOL > 0.05 (target: 0.03 SOL). Does NOT buy SOL when low — that's handled by `gas_topup_enabled` config (currently disabled).

**Manual SOL↔USDC swap (bot stopped):**
Edit `scripts/recover-and-swap.js` Step 2 section, or:
```bash
node -e "
require('dotenv').config({path:'.env'});
// ... (see scripts/recover-and-swap.js for Jupiter Ultra swap template)
"
```

**Thresholds:**
- **0.02 SOL** (`min_sol_reserve`): Below this, bot pauses entries to preserve gas for exits
- **0.03 SOL**: Target gas balance (~6 trades)
- **0.05 SOL**: Max before auto-rebalance sells excess to USDC

### State Files

All mutable state lives in `data/edge/`:

| File | Purpose | Backed up by `--fresh` |
|---|---|---|
| `edge_positions.json` | Open/closed positions, PnL, trigger orders | Yes (`.bak.TIMESTAMP`) |
| `wallet_perf.json` | Copy-trade wallet win/loss tracking | No |
| `trades.db` | SQLite trade log (insert-only) | No |
| `edge.log` | Runtime log (overwritten each launch) | No |

**Position file structure:**
```json
{
  "cumulative_realized_pnl": "-7.02",
  "positions": [
    {
      "id": "uuid",
      "mint": "...",
      "symbol": "NAME",
      "entry_price": "0.00001",
      "entry_amount_usd": "5.00",
      "remaining_tokens": "1000000",
      "status": "Open",           // or {"Closed": "TrailingStop"}
      "trigger_orders": [...],
      "partial_exits": [...],
      "stranded_tokens": false,
      "pnl_accumulated": false,
      "source_tag": "CopyTrade:BtMB..."
    }
  ],
  "recently_closed": {"mint": unix_timestamp}
}
```

**`--fresh` does NOT:**
- Cancel Jupiter Trigger orders (they persist on-chain)
- Sell tokens in wallet
- Reset `wallet_perf.json` or `trades.db`

**`--fresh` DOES:**
- Backup `edge_positions.json` with timestamp
- Create empty position file
- Strategy starts with 0 positions, fresh PnL counter

This is why you must run `cleanup --sell` before `--fresh` — otherwise trigger orders fire into the void and tokens rot in the wallet.

### Trade Economics

Every trade has a cost. Understanding the math prevents naive optimism.

**Cost per round trip (entry + exit):**
| Component | Cost | Notes |
|---|---|---|
| Entry slippage (150 bps) | ~$0.08 on $5 | Pump tokens are volatile, real slippage often higher |
| Exit slippage (300 bps) | ~$0.15 on $5 | Exiting illiquid tokens is harder than entering |
| SOL gas (2 swaps) | ~$0.50-0.80 | ~0.003-0.005 SOL per swap at $82/SOL |
| ATA creation | ~$0.17 | Only on first trade of a new token |
| **Total round trip** | **~$0.75-1.20** | **15-24% of a $5 position** |

**Break-even math for scout-first flow:**
- Scout buys $5, intel check takes 3-5s, then either keeps or dumps
- If dumped: -$0.50 to -$0.70 loss (slippage + gas both ways)
- If kept and hits TP1 (+50%): +$2.50 gross, ~+$1.50 net after fees
- **Need ~25-33% keep rate with TP1 hit to break even on scout costs**
- At 80% dump rate with $0.60 avg dump cost: $2.40 wasted per 5 scouts → the 1 keeper needs +50% just to break even

**Budget tier viability:**

| Budget | Slots | Scout losses absorbable | Viable? |
|---|---|---|---|
| < $10 | 1 | 1-2 before capital gone | NO — one bad scout = done |
| $10-25 | 1-2 | 3-5 | Marginal — no diversification |
| $25-50 | 3-5 | 10-15 | Minimum viable — can survive a bad streak |
| $50-100 | 5-10 | 20+ | Comfortable — diversification working |
| $100+ | 10-20 | 40+ | Designed operating range |

**The fundamental tension:** This system trades pump.fun memecoins — tokens that either moon (+100-500%) or die (-90%). The edge comes from speed (catching graduations early) and selection (safety gate + scoring). But speed requires scout-first (buy before checking), and each failed scout costs $0.50-1.00. At micro-budgets, the scout cost alone can bankrupt the system before it finds a winner.

### Copy Trader Risks

Copy trading follows smart money wallets — but "smart money" doesn't mean safe money.

**The exit liquidity trap:** A wallet buys $1.50 of a token. We follow with $5. The wallet sells 10 minutes later at +20% (profit: $0.30). We're still holding when the token dumps -80%. The wallet was the exit liquidity pump, not a long-term holder. This happened with CyaE1Vxv — cost ~$8+ in one session.

**Wallet discovery is adversarial:** `wallet_discovery` fetches "top traders" from Solana Tracker. These are wallets with high volume, not necessarily high profit. High-volume wallets are often:
- Rapid flippers (buy/sell within minutes — by the time we follow, they're already selling)
- MEV bots (front-running, not real alpha)
- Wash traders (inflating their own stats)

**Current defenses:**
- `wallet_perf` auto-blocks after 3 entries with <20% win rate or <-$5 PnL
- `copy_fixed_amount_usd` caps each copy trade at a fixed amount (currently $5)
- Shield-only safety check before entering copy trades
- But the FIRST 3 entries from a new wallet are unprotected — can lose $15 before auto-block kicks in

**If adding a copy wallet manually:** Verify it on Solana Tracker first — check win rate, average hold time, and whether it's a flipper or holder. Flippers look profitable in stats but generate losses for followers due to latency.

### Error Codes Reference

**Jupiter Ultra API:**
| Error | Meaning | Action |
|---|---|---|
| `6001` | Slippage exceeded | Verify tx on-chain — may have landed anyway |
| `6000` | Insufficient balance | Wallet doesn't have enough input tokens |
| `"Failed"` status | Ambiguous — tx may have landed | Check signature on-chain before retrying |
| Empty `out_amount` | Route found no output | Token may be frozen or have zero liquidity |

**Jupiter Trigger API:**
| Error | Meaning | Action |
|---|---|---|
| `3012` / code `1` | Token too new for routing | Wait ~30s, retry |
| `"Insufficient funds"` on sell | Tokens locked in Trigger escrow | Wait for escrow release or force-close |
| `ZodError` on createOrder | Field type mismatch | `expiredAt` and `slippageBps` must be strings |
| Cancel returns error | Order may already be filled/expired | Non-blocking — proceed with sell |

**Solana RPC:**
| Error | Meaning | Action |
|---|---|---|
| `429` | Rate limited | Exponential backoff (handled by `retry_rpc`) |
| `SendTransactionPreflightFailure` | Simulation failed | Check logs — often stale blockhash |
| `BlockhashNotFound` | Blockhash expired | Re-fetch blockhash and retry |

**Solana Tracker API:**
| Code | Meaning | Action |
|---|---|---|
| `429` | Rate limited | Falls back to Helius RPC automatically |
| `null` in f64 field | Token too new for data | `deserialize_f64_or_null` handles this |
| Bare int instead of `{usd: f64}` | API inconsistency | `FlexibleUsd` deserializer handles this |

### Common Log Patterns

**Normal (no action needed):**
```
[tick N] 0 open $0.00 in $7.39 free | idle | scan 25s     # Healthy idle
ST rate limited, falling back to Helius                     # Expected, auto-handled
copy trade signals found count=3 pre_dedup=10              # Most signals are duplicates
scanning for entries candidates=4 slots=1                   # 4 candidates, filtering to 1 slot
```

**Concerning (monitor closely):**
```
CRITICAL: deployable $X < min_position $5.00               # Can't trade — need more USDC
budget reconciled: wallet has less USDC than configured     # First tick after start, normal if expected
safety rejected symbol=X risk_score=N                      # Safety working — but if ALL are rejected, check thresholds
pumpportal: reconnecting                                    # WS dropped — auto-reconnects, but missed signals during gap
```

**Alarming (consider killing):**
```
hard stop sell failed 5x — escalating to force_close       # Exit path broken — capital at risk
execute error: ... (repeated)                               # Executor failing — entries burning gas for nothing
wallet_depleted                                             # $0 USDC — bot is dead weight, just wasting SOL on RPC
insufficient funds (on ENTRY, not exit)                     # Budget tracker thinks it has money, wallet doesn't
pumpportal: channel overflow, dropping events               # High traffic — missing graduations/dumps
```

### What Paper Mode Hides

Paper mode uses the same code paths but does NOT simulate:
- Gas fees (paper trades are free — live trades cost $0.25-0.40 each)
- Jupiter $5 minimum order size (paper allows $0.01 orders)
- Slippage variance (paper uses symmetric model — live slippage is asymmetric and worse on exits)
- ATA rent (paper doesn't create real accounts)
- Routing delays (paper fills are instant — live takes 1-5s, during which price moves)
- Transaction failures (paper swaps always succeed — live swaps fail ~5-10% of the time)
- Trigger order escrow (paper fills instantly — live locks tokens in escrow, blocking immediate resale)

**Paper PnL systematically overestimates live performance by 20-40%.** A paper strategy showing +10% will likely be flat or negative live. Do not trust paper results as a predictor of live profitability.

