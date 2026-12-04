#!/usr/bin/env bash
# Offline qualification. Run from Git Bash on Windows or bash on Linux/WSL.
set -u
LABEL=${1:?platform label}
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
OUT="${QUALIFICATION_OUTPUT:-$HERE/qualification/$LABEL}"
PYTHON="${2:-${PYTHON:-python3}}"
mkdir -p "$OUT"
cd "$REPO"
: > "$OUT/summary.txt"
export CARGO_NET_OFFLINE=true
export CARGO_BUILD_JOBS
: "${CARGO_BUILD_JOBS:=2}"

check() {
  local name=$1
  shift
  "$@" > "$OUT/$name.log" 2>&1
  local code=$?
  printf '%s %s\n' "$name" "$code" | tee -a "$OUT/summary.txt"
}

scenario() {
  local name=$1
  cargo run -q --locked -p mm-app -- "--$name-scenario" > "$OUT/$name-scenario.out" &&
    diff -u "crates/app/tests/fixtures/$name-scenario.txt" "$OUT/$name-scenario.out"
}

determinism() {
  cargo test -p mm-engine --locked --test inventory_oracle --test pricing_integration --test pricing_oracle -- --nocapture &&
    cargo run -q --locked -p mm-app -- --inventory-scenario > "$OUT/inventory-replay.out" &&
    cmp "$OUT/inventory-scenario.out" "$OUT/inventory-replay.out"
}

architecture() {
  cargo tree -p mm-engine -e normal --locked &&
    cargo tree -p mm-domain -e normal --locked &&
    ! grep -rnE 'unsafe |f32|f64|Mutex|RwLock|tokio|serde' crates/domain/src crates/engine/src --include='*.rs' |
      grep -v '^crates/engine/src/pricing' | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//'
}

capture() (
  local golden=crates/app/tests/fixtures/golden-v2.mmcap
  local working
  working="$(mktemp -d)"
  trap 'rm -f -- "$working/golden.jsonl"; rmdir -- "$working"' EXIT
  cargo run -q --locked -p mm-app -- --verify-capture "$golden" || exit "$?"
  local export_status=0
  cargo run -q --locked -p mm-app -- --export-capture "$golden" --output "$working/golden.jsonl" ||
    export_status=$?
  case "$export_status:$(uname -s)" in
    0:* | 3:MINGW* | 3:MSYS*) ;;
    *) exit "$export_status" ;;
  esac
  "$PYTHON" tools/capture_crosscheck.py "$golden" "$working/golden.jsonl"
)

{
  date -u +%FT%TZ
  uname -a
  rustc -Vv
  cargo -V
  "$PYTHON" --version
} > "$OUT/environment.txt" 2>&1

check fmt cargo fmt --all -- --check
check check cargo check --workspace --all-targets --locked
check clippy cargo clippy --workspace --all-targets --locked -- -D warnings
check test cargo test --workspace --locked
check release cargo build --workspace --release --locked
check bench-build cargo bench --workspace --locked --no-run
check allocations cargo test -p mm-app --release --locked --test book_allocations --test order_allocations --test restatement_allocations --test pricing_allocations --test inventory_allocations -- --nocapture
check crc-baseline cargo test -p mm-app --locked --features crc32c-bytewise-baseline
check order-scenario scenario order
check pricing-scenario scenario pricing
check inventory-scenario scenario inventory
check determinism determinism
check capture capture
check architecture architecture
check lockfile sha256sum -c "$HERE/baseline-sha256.txt"
check inventory-oracle "$PYTHON" tools/inventory_oracle.py verify crates/engine/tests/fixtures/inventory-vectors.txt
check pricing-oracle "$PYTHON" tools/pricing_oracle.py verify crates/engine/tests/fixtures/pricing-vectors.txt
check accounting-oracle "$PYTHON" tools/accounting_oracle.py verify crates/domain/tests/fixtures/accounting-vectors.txt
awk '$2 != 0 {failed=1} END {exit failed}' "$OUT/summary.txt"
