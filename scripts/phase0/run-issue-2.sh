#!/usr/bin/env bash
set -euo pipefail

WORK_DIR="${WORK_DIR:-/data/pilotd/dev/tmp/2}"
BIN="${BIN:-$WORK_DIR/build/target/release/pilotd-sqlite-bench}"
TEST_DIR="$WORK_DIR/test"
REPORT_DIR="$WORK_DIR/reports"
mkdir -p "$TEST_DIR" "$REPORT_DIR"

echo "[1/3] Running replay, sync cost (NORMAL vs FULL), and capacity benchmarks..."
BENCH_JSON="$("$BIN" all "$TEST_DIR")"
echo "$BENCH_JSON" > "$REPORT_DIR/bench.json"

echo "[2/3] Crash test: abort BEFORE commit..."
DB_BEFORE="$TEST_DIR/crash_before.db"
rm -f "$DB_BEFORE" "$DB_BEFORE-wal" "$DB_BEFORE-shm"
"$BIN" crash "$DB_BEFORE" init > /dev/null
set +e
"$BIN" crash "$DB_BEFORE" crash-before-commit
RC_BEFORE=$?
set -e
BEFORE_STATE="$("$BIN" crash "$DB_BEFORE" verify)"
BEFORE_REPLAY="$("$BIN" crash "$DB_BEFORE" replay)"

echo "[3/3] Crash test: abort AFTER commit, BEFORE ACK..."
DB_AFTER="$TEST_DIR/crash_after.db"
rm -f "$DB_AFTER" "$DB_AFTER-wal" "$DB_AFTER-shm"
"$BIN" crash "$DB_AFTER" init > /dev/null
set +e
"$BIN" crash "$DB_AFTER" crash-after-commit
RC_AFTER=$?
set -e
AFTER_STATE="$("$BIN" crash "$DB_AFTER" verify)"
AFTER_REPLAY="$("$BIN" crash "$DB_AFTER" replay)"

node -e '
const fs = require("fs");
const out = {
  bench: JSON.parse(fs.readFileSync(process.argv[1], "utf8")),
  crash_before_commit: {
    abort_exit_code: Number(process.argv[2]),
    state_after_crash: JSON.parse(process.argv[3]),
    after_replay: JSON.parse(process.argv[4]),
  },
  crash_after_commit_before_ack: {
    abort_exit_code: Number(process.argv[5]),
    state_after_crash: JSON.parse(process.argv[6]),
    after_replay: JSON.parse(process.argv[7]),
  },
};
fs.writeFileSync(process.argv[8], JSON.stringify(out, null, 2));
console.log(JSON.stringify(out, null, 2));
' "$REPORT_DIR/bench.json" "$RC_BEFORE" "$BEFORE_STATE" "$BEFORE_REPLAY" "$RC_AFTER" "$AFTER_STATE" "$AFTER_REPLAY" "$REPORT_DIR/issue-2-results.json"
