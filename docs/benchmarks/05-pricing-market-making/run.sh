#!/usr/bin/env bash
# Lot 05 benchmarks: the pricing suite (features, microprice, volatility,
# strategies, dispatch, normalization, quote generation, repricing and the
# complete pipeline at 5, 20 and 64 levels) in five independent processes
# pinned to one logical CPU; the Lot 04 order and position suite again (the
# order iteration bound changed `OrderManager::orders`), compared with the
# Lot 04-R3 campaign; and the allocation qualifications. Raw CSV,
# environment and summaries are written next to this script.
#
#   docs/benchmarks/05-pricing-market-making/run.sh      # Linux or WSL, idle machine
#   RUNS=5 CPU=2 OPS=100000 docs/benchmarks/05-pricing-market-making/run.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
BENCH_HOME="${BENCH_HOME:-$HOME/mm-05}"
RUNS="${RUNS:-5}"
CPU="${CPU:-2}"
OPS="${OPS:-100000}"
OUT="${OUT:-$HERE/results}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$BENCH_HOME/target}"
mkdir -p "$BENCH_HOME/bin" "$OUT"

cd "$REPO"
build() { # $1 bench name
  cargo bench -p mm-engine --bench "$1" --locked --no-run 2>&1 |
    grep -o "/[^ )]*/release/deps/$1-[0-9a-f]*" | head -1
}
cp "$(build pricing)" "$BENCH_HOME/bin/pricing"
cp "$(build order_position)" "$BENCH_HOME/bin/order_position"

{
  echo "date_utc: $(date -u +%FT%TZ)"
  uname -srvm
  grep PRETTY_NAME /etc/os-release
  rustc -V
  cargo -V
  lscpu | grep -E 'Model name|^CPU\(s\)|Thread|Core|L1d|L2|L3|Hypervisor'
  free -h | head -2
  echo "clocksource: $(cat /sys/devices/system/clocksource/clocksource0/current_clocksource)"
  echo "load before: $(cat /proc/loadavg)"
  echo "pinned logical cpu: $CPU; runs: $RUNS; ops per operation: $OPS; pools: 4096 inputs, 256 books per depth; warm-up: 20000"
  echo "profile: workspace release (opt-level 3, debug = line-tables-only, no LTO, codegen-units default)"
  for bin in pricing order_position; do
    echo "binary $bin: $(sha256sum "$BENCH_HOME/bin/$bin" | cut -c1-16) $(stat -c %s "$BENCH_HOME/bin/$bin") bytes"
  done
} > "$OUT/environment.txt"

: > "$OUT/pricing.csv"
for run in $(seq 1 "$RUNS"); do
  taskset -c "$CPU" "$BENCH_HOME/bin/pricing" "$OPS" > "$BENCH_HOME/pricing-$run.csv"
  grep '^pricing,' "$BENCH_HOME/pricing-$run.csv" | sed "s/^/$run,/" >> "$OUT/pricing.csv"
  echo "pricing run $run done" >&2
done
sed -i '1i run,kind,operation,depth,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s' "$OUT/pricing.csv"
{ echo "kind,type,size_bytes"; grep '^memory,' "$BENCH_HOME/pricing-1.csv"; } > "$OUT/memory.csv"

# Lot 04 suite after the order iteration bound (same harness as Lot 04-R3).
: > "$OUT/orders.csv"
for run in $(seq 1 "$RUNS"); do
  taskset -c "$CPU" "$BENCH_HOME/bin/order_position" "$OPS" > "$BENCH_HOME/orders-$run.csv"
  grep '^orders,' "$BENCH_HOME/orders-$run.csv" | sed "s/^/$run,/" >> "$OUT/orders.csv"
  echo "order_position run $run done" >&2
done
sed -i '1i run,kind,operation,occupancy,distribution,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s' "$OUT/orders.csv"

# Allocation counts (dhat) of the same build profile.
cargo test -p mm-app --release --locked --test pricing_allocations -- --nocapture 2>&1 |
  grep -E '^depth|^diagnostic|^persistent|test result' > "$OUT/allocations.txt"

echo "load after: $(cat /proc/loadavg)" >> "$OUT/environment.txt"
python3 "$HERE/summarize.py" "$OUT" > "$OUT/summary.md"
python3 "$REPO/docs/benchmarks/04-r3-final-safety/compare.py" \
  "$REPO/docs/benchmarks/04-r3-final-safety/results" "$OUT" > "$OUT/lot04-comparison.md"
echo done >&2
