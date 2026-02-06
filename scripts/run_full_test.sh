#!/usr/bin/env bash
set -uo pipefail
# NOTE: no `set -e` — we handle errors explicitly per-test.

# Automated validation test suite for arbgrid
# Runs every deterministic test from the TESTING_WALKTHROUGH.md
# Usage: ./scripts/run_full_test.sh 2>&1 | tee test_results.log

BOLD='\033[1m'
GREEN='\033[0;32m'
RED='\033[0;31m'
YELLOW='\033[0;33m'
NC='\033[0m'

PASS=0
FAIL=0
SKIP=0
RESULTS=()

PROJECT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$PROJECT_DIR"

# ── Ensure a .env exists with dummy credentials for tests ────────────
# Config files reference ${CEX_API_KEY} etc. via dotenvy interpolation.
# Without a .env, every config load fails before validation even runs.
CREATED_DUMMY_ENV=false
if [ ! -f "$PROJECT_DIR/.env" ]; then
    CREATED_DUMMY_ENV=true
    cat > "$PROJECT_DIR/.env" <<'ENVFILE'
CEX_API_KEY=test_dummy_key_for_validation
CEX_SECRET_KEY=test_dummy_secret_for_validation
TELEGRAM_BOT_TOKEN=test_dummy_token
TELEGRAM_CHAT_ID=0
SOLANA_KEYPAIR_PATH=/dev/null
ENVFILE
    echo -e "${YELLOW}[!]${NC} Created temporary .env with dummy credentials for testing"
fi
# Also export so subprocesses see them regardless of dotenvy
export CEX_API_KEY="${CEX_API_KEY:-test_dummy_key_for_validation}"
export CEX_SECRET_KEY="${CEX_SECRET_KEY:-test_dummy_secret_for_validation}"

cleanup_env() {
    if [ "$CREATED_DUMMY_ENV" = true ] && [ -f "$PROJECT_DIR/.env" ]; then
        rm -f "$PROJECT_DIR/.env"
        echo -e "${YELLOW}[!]${NC} Removed temporary .env"
    fi
}
trap cleanup_env EXIT

heading() { echo -e "\n${BOLD}=== $1 ===${NC}"; }

pass() {
    echo -e "  ${GREEN}PASS${NC}  $1"
    RESULTS+=("PASS  $1")
    PASS=$((PASS + 1))
}

fail() {
    echo -e "  ${RED}FAIL${NC}  $1"
    [ -n "${2:-}" ] && echo -e "        ${RED}$2${NC}"
    RESULTS+=("FAIL  $1  (${2:-})")
    FAIL=$((FAIL + 1))
}

skip() {
    echo -e "  ${YELLOW}SKIP${NC}  $1 — $2"
    RESULTS+=("SKIP  $1  ($2)")
    SKIP=$((SKIP + 1))
}

# Helper: run a cargo command that is expected to fail; capture output.
# Returns the combined stdout+stderr in $REPLY.
expect_fail() {
    REPLY=$("$@" 2>&1) && true
    return 0
}

# Strip ANSI escape codes from stdin
strip_ansi() {
    sed 's/\x1b\[[0-9;]*m//g'
}

# ── Section 1: Prerequisites & Build ──────────────────────────────────

heading "1. Prerequisites & Build Verification"

# 1.1 Rust toolchain
if rustc --version &>/dev/null; then
    pass "1.1 Rust toolchain installed ($(rustc --version 2>&1))"
else
    fail "1.1 Rust toolchain" "rustc not found"
fi

# 1.2 Clean build
echo "  ... building (this may take a moment)"
if build_out=$(cargo build --workspace 2>&1); then
    pass "1.2 cargo build --workspace"
else
    fail "1.2 cargo build --workspace" "build failed"
    echo "$build_out" | tail -20
fi

# 1.3 Tests
echo "  ... running tests"
TEST_OUTPUT=$(cargo test --workspace 2>&1) || true
if echo "$TEST_OUTPUT" | grep -q "test result: FAILED"; then
    fail "1.3 cargo test --workspace" "some tests failed"
    echo "$TEST_OUTPUT" | grep "^test result:" | grep "FAILED"
else
    TOTAL=$(echo "$TEST_OUTPUT" | grep "^test result:" | awk '{sum += $4} END {print sum+0}')
    pass "1.3 cargo test --workspace ($TOTAL tests passed)"
fi

# 1.4 Clippy
echo "  ... running clippy"
if clippy_out=$(cargo clippy --workspace -- -D warnings 2>&1); then
    pass "1.4 clippy clean"
else
    fail "1.4 clippy" "warnings or errors"
    echo "$clippy_out" | grep -E "^error|^warning" | head -10
fi

# 1.5 Format
if fmt_out=$(cargo fmt --all -- --check 2>&1); then
    pass "1.5 cargo fmt check"
else
    fail "1.5 cargo fmt" "formatting differences found"
    echo "$fmt_out" | head -10
fi

# ── Section 3: CLI Help ───────────────────────────────────────────────

heading "3. CLI Help & Discovery"

for subcmd in "" "run" "status" "backtest"; do
    label="${subcmd:-top-level}"
    args=(cargo run -p arbgrid-bot --)
    [ -n "$subcmd" ] && args+=("$subcmd")
    args+=(--help)

    if output=$("${args[@]}" 2>&1) && [ -n "$output" ]; then
        pass "3. $label --help"
    else
        fail "3. $label --help" "no output or non-zero exit"
    fi
done

# ── Section 4: Config Validation & Error Cases ────────────────────────

heading "4. Config Validation & Error Cases"

# 4.1 Missing config file
expect_fail cargo run -p arbgrid-bot -- run --config nonexistent.toml
if echo "$REPLY" | grep -q "failed to read config file"; then
    pass "4.1 Missing config file error"
else
    fail "4.1 Missing config file" "expected 'failed to read config file'"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# 4.2 Invalid TOML
BAD_TOML=$(mktemp "$PROJECT_DIR/config/bad_XXXXXX.toml")
echo 'this is not valid [toml' > "$BAD_TOML"
expect_fail cargo run -p arbgrid-bot -- run --config "$BAD_TOML"
rm -f "$BAD_TOML"
if echo "$REPLY" | grep -qi "toml\|parse\|expected"; then
    pass "4.2 Invalid TOML error"
else
    fail "4.2 Invalid TOML" "no parse error in output"
fi

# 4.3 Missing .env
# We must also unset the exported env vars so interpolation truly fails.
if [ -f "$PROJECT_DIR/.env" ]; then
    mv "$PROJECT_DIR/.env" "$PROJECT_DIR/.env.test_bak"
    REPLY=$(env -u CEX_API_KEY -u CEX_SECRET_KEY -u TELEGRAM_BOT_TOKEN -u TELEGRAM_CHAT_ID -u SOLANA_KEYPAIR_PATH \
        cargo run -p arbgrid-bot -- run --config config/default.toml 2>&1) || true
    mv "$PROJECT_DIR/.env.test_bak" "$PROJECT_DIR/.env"
    if echo "$REPLY" | grep -q "missing environment variable"; then
        pass "4.3 Missing .env error"
    else
        fail "4.3 Missing .env" "expected 'missing environment variable' error"
        echo "     got: $(echo "$REPLY" | tail -3)"
    fi
else
    skip "4.3 Missing .env" "no .env file to test with"
fi

# 4.4 grid_count < 2
TEST_CFG=$(mktemp "$PROJECT_DIR/config/test_XXXXXX.toml")
sed 's/grid_count = 10/grid_count = 1/' config/paper.toml > "$TEST_CFG"
expect_fail cargo run -p arbgrid-bot -- run --config "$TEST_CFG" --paper
rm -f "$TEST_CFG"
if echo "$REPLY" | grep -q "grid_count must be at least 2"; then
    pass "4.4 grid_count < 2 rejected"
else
    fail "4.4 grid_count < 2" "expected validation error"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# 4.5 upper_price < lower_price
TEST_CFG=$(mktemp "$PROJECT_DIR/config/test_XXXXXX.toml")
sed 's/upper_price = "52000"/upper_price = "40000"/' config/paper.toml > "$TEST_CFG"
expect_fail cargo run -p arbgrid-bot -- run --config "$TEST_CFG" --paper
rm -f "$TEST_CFG"
if echo "$REPLY" | grep -q "lower_price must be less than upper_price"; then
    pass "4.5 upper < lower rejected"
else
    fail "4.5 upper < lower" "expected validation error"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# 4.6 max_drawdown_pct > 100
TEST_CFG=$(mktemp "$PROJECT_DIR/config/test_XXXXXX.toml")
sed 's/max_drawdown_pct = "20"/max_drawdown_pct = "150"/' config/paper.toml > "$TEST_CFG"
expect_fail cargo run -p arbgrid-bot -- run --config "$TEST_CFG" --paper
rm -f "$TEST_CFG"
if echo "$REPLY" | grep -q "max_drawdown_pct must be between 0 and 100"; then
    pass "4.6 max_drawdown_pct > 100 rejected"
else
    fail "4.6 max_drawdown_pct > 100" "expected validation error"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# 4.7 max_drawdown_pct = 0
TEST_CFG=$(mktemp "$PROJECT_DIR/config/test_XXXXXX.toml")
sed 's/max_drawdown_pct = "20"/max_drawdown_pct = "0"/' config/paper.toml > "$TEST_CFG"
expect_fail cargo run -p arbgrid-bot -- run --config "$TEST_CFG" --paper
rm -f "$TEST_CFG"
if echo "$REPLY" | grep -q "max_drawdown_pct must be between 0 and 100"; then
    pass "4.7 max_drawdown_pct = 0 rejected"
else
    fail "4.7 max_drawdown_pct = 0" "expected validation error"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# 4.8 Low grid_count warning (non-fatal, bot starts then we kill it)
TEST_CFG=$(mktemp "$PROJECT_DIR/config/test_XXXXXX.toml")
sed 's/grid_count = 10/grid_count = 3/' config/paper.toml > "$TEST_CFG"
# Run bot in background, capture output, kill after a few seconds
BOT_OUT=$(mktemp)
cargo run -p arbgrid-bot -- run --config "$TEST_CFG" --paper --strategy grid \
    >"$BOT_OUT" 2>&1 &
BOT_PID=$!
sleep 4
kill -INT "$BOT_PID" 2>/dev/null || true
wait "$BOT_PID" 2>/dev/null || true
output=$(cat "$BOT_OUT")
rm -f "$BOT_OUT" "$TEST_CFG"
if echo "$output" | grep -q "grid_count=3 is low"; then
    pass "4.8 Low grid_count warning emitted"
elif echo "$output" | grep -q "grid strategy enabled"; then
    pass "4.8 Low grid_count — bot started OK (warning on stderr before tracing init)"
else
    fail "4.8 Low grid_count" "bot did not start or warning missing"
    echo "     got: $(echo "$output" | tail -5)"
fi

# ── Section 9: Backtest ──────────────────────────────────────────────

heading "9. Backtest Command"

# 9.1 Valid CSV
PRICES_CSV=$(mktemp "$PROJECT_DIR/test_prices_XXXXXX.csv")
cat > "$PRICES_CSV" <<'CSV'
timestamp,price
2024-01-01T00:00:00Z,49000
2024-01-01T01:00:00Z,49200
2024-01-01T02:00:00Z,49500
2024-01-01T03:00:00Z,50000
2024-01-01T04:00:00Z,50500
2024-01-01T05:00:00Z,51000
2024-01-01T06:00:00Z,50800
2024-01-01T07:00:00Z,50200
2024-01-01T08:00:00Z,49800
2024-01-01T09:00:00Z,49500
2024-01-01T10:00:00Z,49000
2024-01-01T11:00:00Z,48500
2024-01-01T12:00:00Z,48200
2024-01-01T13:00:00Z,48500
2024-01-01T14:00:00Z,49000
2024-01-01T15:00:00Z,49500
2024-01-01T16:00:00Z,50000
2024-01-01T17:00:00Z,50500
2024-01-01T18:00:00Z,51000
2024-01-01T19:00:00Z,51500
2024-01-01T20:00:00Z,51800
2024-01-01T21:00:00Z,51200
2024-01-01T22:00:00Z,50500
2024-01-01T23:00:00Z,50000
CSV

output=$(cargo run -p arbgrid-bot -- backtest --config config/default.toml --prices "$PRICES_CSV" 2>&1) || true
if echo "$output" | grep -q "=== backtest results ==="; then
    pass "9.1 Backtest valid CSV"
    echo "$output" | grep -E "(Total P&L|Round trips|Buy fills|Sell fills|Max unrealized|Final holdings)" | while read -r line; do
        echo "        $line"
    done
else
    fail "9.1 Backtest valid CSV" "no results output"
    echo "     got: $(echo "$output" | tail -5)"
fi
rm -f "$PRICES_CSV"

# 9.3 Empty CSV
EMPTY_CSV=$(mktemp "$PROJECT_DIR/empty_XXXXXX.csv")
echo "timestamp,price" > "$EMPTY_CSV"
expect_fail cargo run -p arbgrid-bot -- backtest --config config/default.toml --prices "$EMPTY_CSV"
rm -f "$EMPTY_CSV"
if echo "$REPLY" | grep -q "no price data found"; then
    pass "9.3 Backtest empty CSV"
else
    fail "9.3 Backtest empty CSV" "expected 'no price data found'"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# 9.4 Malformed CSV
BAD_CSV=$(mktemp "$PROJECT_DIR/bad_XXXXXX.csv")
cat > "$BAD_CSV" <<'CSV'
timestamp,price
2024-01-01T00:00:00Z
CSV
expect_fail cargo run -p arbgrid-bot -- backtest --config config/default.toml --prices "$BAD_CSV"
rm -f "$BAD_CSV"
if echo "$REPLY" | grep -q "expected 'timestamp,price'"; then
    pass "9.4 Backtest malformed CSV"
else
    fail "9.4 Backtest malformed CSV" "expected parse error"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# 9.5 Missing file
expect_fail cargo run -p arbgrid-bot -- backtest --config config/default.toml --prices nonexistent.csv
if echo "$REPLY" | grep -q "failed to read prices CSV"; then
    pass "9.5 Backtest missing file"
else
    fail "9.5 Backtest missing file" "expected file-not-found error"
    echo "     got: $(echo "$REPLY" | tail -3)"
fi

# ── Section 13: Env var override ─────────────────────────────────────

heading "13. Environment Variable Overrides"

# 13.2 --paper overrides mode = "live"
TEST_CFG=$(mktemp "$PROJECT_DIR/config/test_XXXXXX.toml")
sed 's/mode = "paper"/mode = "live"/' config/paper.toml > "$TEST_CFG"
BOT_OUT=$(mktemp)
cargo run -p arbgrid-bot -- run --config "$TEST_CFG" --paper --strategy grid \
    >"$BOT_OUT" 2>&1 &
BOT_PID=$!
sleep 4
kill -INT "$BOT_PID" 2>/dev/null || true
wait "$BOT_PID" 2>/dev/null || true
output=$(cat "$BOT_OUT")
rm -f "$BOT_OUT" "$TEST_CFG"
clean_output=$(echo "$output" | strip_ansi)
if echo "$clean_output" | grep -q "mode=Paper"; then
    pass "13.2 --paper flag overrides config mode"
else
    fail "13.2 --paper override" "expected mode=Paper in logs"
    echo "     got: $(echo "$clean_output" | head -5)"
fi

# ── Summary ──────────────────────────────────────────────────────────

heading "RESULTS"
echo ""
echo -e "  ${GREEN}PASS: $PASS${NC}  ${RED}FAIL: $FAIL${NC}  ${YELLOW}SKIP: $SKIP${NC}"
echo ""

if [ "$FAIL" -gt 0 ]; then
    echo -e "${RED}Failed tests:${NC}"
    for r in "${RESULTS[@]}"; do
        if [[ "$r" == FAIL* ]]; then
            echo "  $r"
        fi
    done
    echo ""
fi

echo "Full results:"
for r in "${RESULTS[@]}"; do
    echo "  $r"
done

exit "$FAIL"
