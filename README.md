# flowpilot

**Status: retired, 2026.** An automated Solana trading engine: discover trending tokens, gate them for safety, execute swaps through Jupiter, submit through Jito bundles.

I shut it down because the strategy stopped clearing fees. The engine worked; orders filled and bundles landed. The alpha did not survive the cost of trading it, so I killed the project on that evidence. The repo stays public because the engineering is worth reading even though the strategy is dead.

Do not run it expecting to make money. The configs in `config/` are the ones that stopped working.

## What is worth reading

An 18-crate workspace with 1,105 tests, still building. The parts that outlived the strategy:

- `crates/flowpilot-solana/src/jito.rs` submits bundles to the block engine and polls them to a landed slot, with local validation against the five-transaction limit and tip rotation across the eight official tip accounts.
- `crates/flowpilot-risk/` is a standalone gate: position limits, daily loss limits, a drawdown circuit breaker, and per-strategy stop-losses, all in front of order submission rather than inside a strategy.
- `crates/flowpilot-backtest/src/jito_sim.rs` simulates bundle landing instead of assuming it.
- `crates/flowpilot-paper/` and a `paper_mode` flag ran every strategy without money first.

## What was extracted

The execution core was rebuilt clean as **[landed](https://github.com/ampactor-labs/landed)**, published on crates.io: assemble, fail-closed gates, submit by RPC or Jito bundle, track to a landed slot with per-stage latency percentiles. Its CI starts a real `solana-test-validator` on every push and lands live transactions, which is the verification this repo never had.

## License

MIT, per `Cargo.toml`. No license file was ever added to the repo.
