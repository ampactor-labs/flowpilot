#!/usr/bin/env bash
set -uo pipefail
# NOTE: no `set -e` — we handle errors explicitly to avoid issues with
# arithmetic increments, grep no-match exit codes, and expected failures.

# arbgrid soak test — run paper trading on testnet for an extended period
# Captures periodic status snapshots so you can review performance later.
#
# Usage:
#   ./scripts/soak_test.sh                  # default: 10 hours
#   ./scripts/soak_test.sh --hours 6        # custom duration
#   ./scripts/soak_test.sh --strategy grid  # grid only (default: grid)
#
# Recommended: run inside tmux/screen so it survives logout:
#   tmux new-session -d -s soak './scripts/soak_test.sh 2>&1 | tee soak.log'
#   # when you get back:
#   tmux attach -t soak
#   # or just read the log:
#   cat soak.log

BOLD='\033[1m'
GREEN='\033[0;32m'
YELLOW='\033[0;33m'
RED='\033[0;31m'
NC='\033[0m'

info()  { echo -e "${GREEN}[+]${NC} $(date '+%H:%M:%S') $1"; }
warn()  { echo -e "${YELLOW}[!]${NC} $(date '+%H:%M:%S') $1"; }
error() { echo -e "${RED}[x]${NC} $(date '+%H:%M:%S') $1"; }
heading() { echo -e "\n${BOLD}=== $1 ===${NC}"; }

# ── Defaults ──────────────────────────────────────────────────────────

HOURS=10
STRATEGY="grid"
CONFIG="config/paper.toml"
SNAPSHOT_INTERVAL_MINS=15

# ── Parse args ────────────────────────────────────────────────────────

while [[ $# -gt 0 ]]; do
    case "$1" in
        --hours)    HOURS="$2";    shift 2 ;;
        --strategy) STRATEGY="$2"; shift 2 ;;
        --config)   CONFIG="$2";   shift 2 ;;
        --interval) SNAPSHOT_INTERVAL_MINS="$2"; shift 2 ;;
        *)
            echo "Usage: $0 [--hours N] [--strategy grid|arb|both] [--config path] [--interval mins]"
            exit 1
            ;;
    esac
done

DURATION_SECS=$((HOURS * 3600))

PROJECT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$PROJECT_DIR"

# Timestamped output directory
RUN_ID="soak_$(date '+%Y%m%d_%H%M%S')"
OUTDIR="data/$RUN_ID"
mkdir -p "$OUTDIR"

BOT_LOG="$OUTDIR/bot.log"
SNAPSHOTS="$OUTDIR/snapshots.log"
SUMMARY="$OUTDIR/summary.txt"

# Track state for cleanup
BOT_PID=""
SNAPSHOT_COUNT=0
START_TIME=$(date +%s)
CREATED_DUMMY_ENV=false

# ── Ensure .env exists ───────────────────────────────────────────────
# Paper mode still needs CEX keys for the price feed connection.
# If no .env exists, create a dummy one so config loading doesn't fail.
if [ ! -f "$PROJECT_DIR/.env" ]; then
    if [ -f "$PROJECT_DIR/.env.example" ]; then
        CREATED_DUMMY_ENV=true
        cp "$PROJECT_DIR/.env.example" "$PROJECT_DIR/.env"
        warn "Created .env from .env.example — edit with real CEX keys for live price feeds"
    else
        error ".env not found and no .env.example to copy from."
        error "Create .env with at least CEX_API_KEY and CEX_SECRET_KEY."
        exit 1
    fi
fi

# ── Detect DB path from config ───────────────────────────────────────
# Parse the db_path value from TOML, handling quotes and whitespace.
DB_PATH=$(python3 -c "
import re, sys
content = open('$CONFIG').read()
m = re.search(r'^db_path\s*=\s*\"([^\"]+)\"', content, re.MULTILINE)
print(m.group(1) if m else 'data/paper.db')
" 2>/dev/null || echo "data/paper.db")

# ── generate_summary (defined before trap so it's available) ─────────

generate_summary() {
    heading "Soak Test Complete"

    local end_time
    end_time=$(date +%s)
    local actual_hours
    actual_hours=$(echo "scale=1; ($end_time - $START_TIME) / 3600" | bc 2>/dev/null || echo "?")

    {
        echo "arbgrid soak test results"
        echo "========================="
        echo "Run ID:     $RUN_ID"
        echo "Started:    $(date -d "@$START_TIME" 2>/dev/null || date -r "$START_TIME" 2>/dev/null || echo "$START_TIME")"
        echo "Ended:      $(date)"
        echo "Duration:   ${actual_hours}h actual (${HOURS}h planned)"
        echo "Strategy:   $STRATEGY"
        echo "Config:     $CONFIG"
        echo "Snapshots:  $SNAPSHOT_COUNT"
        echo ""
        echo "── Final Status ──"
        cargo run --release -p arbgrid-bot -- status --db "$DB_PATH" 2>&1 || echo "(status query failed — no trades recorded?)"
        echo ""
        echo "── Bot Log Stats ──"
        echo "Log file:    $BOT_LOG"
        if [ -f "$BOT_LOG" ]; then
            echo "Log lines:   $(wc -l < "$BOT_LOG")"
            echo "Log size:    $(du -h "$BOT_LOG" | cut -f1)"
            echo ""

            # Count errors/warnings in log (|| true to avoid exit on no-match)
            local err_count warn_count
            err_count=$(grep -ci "error" "$BOT_LOG" || true)
            warn_count=$(grep -ci "warn" "$BOT_LOG" || true)
            echo "Errors:      ${err_count:-0}"
            echo "Warnings:    ${warn_count:-0}"

            if [ "${err_count:-0}" -gt 0 ]; then
                echo ""
                echo "── Error Samples (last 10) ──"
                grep -i "error" "$BOT_LOG" | tail -10 || true
            fi
        else
            echo "(no log file found)"
        fi

        echo ""
        echo "── Files ──"
        echo "Bot log:     $BOT_LOG"
        echo "Snapshots:   $SNAPSHOTS"
        echo "Summary:     $SUMMARY"
        echo "Database:    $DB_PATH"
    } | tee "$SUMMARY"

    echo ""
    info "Results saved to $OUTDIR/"
}

# ── Cleanup on exit ──────────────────────────────────────────────────

cleanup() {
    if [ -n "$BOT_PID" ] && kill -0 "$BOT_PID" 2>/dev/null; then
        warn "Stopping bot (PID $BOT_PID)..."
        kill -INT "$BOT_PID" 2>/dev/null || true
        # Wait up to 30s for graceful shutdown
        local i
        for i in $(seq 1 30); do
            kill -0 "$BOT_PID" 2>/dev/null || break
            sleep 1
        done
        # Force kill if still alive
        if kill -0 "$BOT_PID" 2>/dev/null; then
            warn "Force-killing bot."
            kill -9 "$BOT_PID" 2>/dev/null || true
        fi
        wait "$BOT_PID" 2>/dev/null || true
    fi
    generate_summary
    if [ "$CREATED_DUMMY_ENV" = true ] && [ -f "$PROJECT_DIR/.env" ]; then
        warn "Note: .env was auto-created from .env.example — edit with real keys before production use"
    fi
}
trap cleanup EXIT

# ── Pre-flight checks ────────────────────────────────────────────────

heading "Soak Test Pre-flight"

info "Duration:      ${HOURS}h (${DURATION_SECS}s)"
info "Strategy:      $STRATEGY"
info "Config:        $CONFIG"
info "Snapshots:     every ${SNAPSHOT_INTERVAL_MINS}m"
info "Output dir:    $OUTDIR"
info "DB path:       $DB_PATH"

if [ ! -f "$CONFIG" ]; then
    error "Config file not found: $CONFIG"
    exit 1
fi

# Quick build check
info "Building (release)..."
if ! cargo build --release -p arbgrid-bot 2>&1; then
    error "Build failed, aborting."
    exit 1
fi
info "Build OK."

# ── Start the bot ─────────────────────────────────────────────────────

heading "Starting Bot"

END_TIME=$((START_TIME + DURATION_SECS))

info "Start:  $(date)"
info "End:    $(date -d "@$END_TIME" 2>/dev/null || date -r "$END_TIME" 2>/dev/null || echo "~$(date -d "+${HOURS} hours" '+%H:%M' 2>/dev/null || echo "in ${HOURS}h")")"

# Launch bot in background, logging to file
cargo run --release -p arbgrid-bot -- run \
    --config "$CONFIG" \
    --paper \
    --strategy "$STRATEGY" \
    > "$BOT_LOG" 2>&1 &

BOT_PID=$!
info "Bot PID: $BOT_PID"

# Verify it actually started (give it a few seconds)
sleep 3
if ! kill -0 "$BOT_PID" 2>/dev/null; then
    error "Bot exited immediately. Last 20 lines of $BOT_LOG:"
    tail -20 "$BOT_LOG" || true
    BOT_PID=""
    exit 1
fi
info "Bot is running."

# ── Periodic status snapshots ────────────────────────────────────────

heading "Monitoring (snapshot every ${SNAPSHOT_INTERVAL_MINS}m)"

INTERVAL_SECS=$((SNAPSHOT_INTERVAL_MINS * 60))

while true; do
    NOW=$(date +%s)
    ELAPSED=$(( NOW - START_TIME ))
    REMAINING=$(( END_TIME - NOW ))

    if [ "$REMAINING" -le 0 ]; then
        info "Duration reached (${HOURS}h). Shutting down."
        break
    fi

    # Wait for next snapshot interval (or until duration expires)
    WAIT=$(( INTERVAL_SECS < REMAINING ? INTERVAL_SECS : REMAINING ))
    sleep "$WAIT"

    # Check bot is still alive
    if ! kill -0 "$BOT_PID" 2>/dev/null; then
        warn "Bot exited unexpectedly at $(date)."
        warn "Last 10 log lines:"
        tail -10 "$BOT_LOG" || true
        BOT_PID=""
        break
    fi

    # Take a status snapshot
    SNAPSHOT_COUNT=$((SNAPSHOT_COUNT + 1))
    ELAPSED_H=$(echo "scale=1; $ELAPSED / 3600" | bc 2>/dev/null || echo "?")

    {
        echo "──── Snapshot #${SNAPSHOT_COUNT} at $(date) (${ELAPSED_H}h elapsed) ────"
        cargo run --release -p arbgrid-bot -- status --db "$DB_PATH" 2>&1 || echo "(status query failed)"
        echo ""
    } | tee -a "$SNAPSHOTS"

    # Also log bot health
    BOT_LINES=$(wc -l < "$BOT_LOG" 2>/dev/null || echo "?")
    BOT_SIZE=$(du -h "$BOT_LOG" 2>/dev/null | cut -f1 || echo "?")
    info "Snapshot #${SNAPSHOT_COUNT} | ${ELAPSED_H}h elapsed | ${REMAINING}s left | log: ${BOT_LINES} lines (${BOT_SIZE})"
done
