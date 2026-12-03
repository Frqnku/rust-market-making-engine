#!/usr/bin/env bash
# Lot 05 qualification: every check of the delivery report, logged per
# platform. Run from the repository root on Linux (or WSL) and on Windows
# (Git Bash). Python checks run where python3 is available.
#
#   docs/benchmarks/05-pricing-market-making/qualify.sh <label>
#
# Writes qualification/<label>/*.log and qualification/<label>/summary.txt
# (one line per check: name, exit status).
set -u
LABEL=${1:?label}
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
OUT="$HERE/qualification/$LABEL"
mkdir -p "$OUT"
cd "$REPO"
: > "$OUT/summary.txt"

check() { # name, command...
  local name=$1; shift
  "$@" > "$OUT/$name.log" 2>&1
  local status=$?
  echo "$name $status" >> "$OUT/summary.txt"
  echo "$name $status" >&2
}

{
  date -u +%FT%TZ
  uname -a
  rustc -Vv
  cargo -V
} > "$OUT/environment.txt" 2>&1

check fmt cargo fmt --all -- --check
check check cargo check --workspace --all-targets --locked
check clippy cargo clippy --workspace --all-targets --locked -- -D warnings
check test cargo test --workspace --locked
check release cargo build --workspace --release --locked
check bench-build cargo bench --workspace --locked --no-run
check alloc-book cargo test -p mm-app --release --locked --test book_allocations -- --nocapture
check alloc-order cargo test -p mm-app --release --locked --test order_allocations -- --nocapture
check alloc-restatement cargo test -p mm-app --release --locked --test restatement_allocations -- --nocapture
check alloc-pricing cargo test -p mm-app --release --locked --test pricing_allocations -- --nocapture
check crc-baseline cargo test -p mm-app --locked --features crc32c-bytewise-baseline
check determinism cargo test -p mm-engine --locked --test pricing_integration --test pricing_oracle -- --nocapture
check order-scenario sh -c 'cargo run -q --locked -p mm-app -- --order-scenario > "$0" && diff "$0" crates/app/tests/fixtures/order-scenario.txt' "$OUT/order-scenario.out"
check pricing-scenario sh -c 'cargo run -q --locked -p mm-app -- --pricing-scenario > "$0" && diff "$0" crates/app/tests/fixtures/pricing-scenario.txt' "$OUT/pricing-scenario.out"
check verify-capture cargo run -q --locked -p mm-app -- --verify-capture crates/app/tests/fixtures/golden-v2.mmcap
check tree sh -c 'cargo tree -p mm-engine -e normal --locked && cargo tree -p mm-domain -e normal --locked'
check hashes sha256sum Cargo.lock crates/app/tests/fixtures/golden-v2.mmcap crates/app/tests/fixtures/order-scenario.txt crates/app/tests/fixtures/pricing-scenario.txt crates/engine/tests/fixtures/pricing-vectors.txt
check forbidden sh -c '! grep -rnE "unsafe |f32|f64|Mutex|RwLock|tokio|serde" crates/domain/src crates/engine/src --include=*.rs | grep -v "^crates/engine/src/pricing" | grep -vE "^\S+:[0-9]+:\s*//"'
if command -v python3 > /dev/null && python3 -c 'import decimal' 2> /dev/null; then
  check accounting-oracle python3 tools/accounting_oracle.py verify crates/domain/tests/fixtures/accounting-vectors.txt
  check pricing-oracle python3 tools/pricing_oracle.py verify crates/engine/tests/fixtures/pricing-vectors.txt
else
  echo "accounting-oracle skipped (no python3)" >> "$OUT/summary.txt"
  echo "pricing-oracle skipped (no python3)" >> "$OUT/summary.txt"
fi
echo done >&2
