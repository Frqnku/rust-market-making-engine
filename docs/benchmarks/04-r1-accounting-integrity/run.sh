#!/usr/bin/env bash
# Lot 04-R1 benchmarks (same harness and method as Lot 04): release build,
# independent processes pinned to one logical CPU, raw CSV and environment
# written next to this script.
#
#   docs/benchmarks/04-r1-accounting-integrity/run.sh       # Linux or WSL, idle machine
#   RUNS=5 CPU=2 OPS=100000 docs/benchmarks/04-r1-accounting-integrity/run.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
BENCH_HOME="${BENCH_HOME:-$HOME/mm-04-r1}"
RUNS="${RUNS:-5}"
CPU="${CPU:-2}"
OPS="${OPS:-100000}"
OUT="${OUT:-$HERE/results}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$BENCH_HOME/target}"
mkdir -p "$BENCH_HOME/bin" "$OUT"

cd "$REPO"
binary=$(cargo bench -p mm-engine --bench order_position --locked --no-run 2>&1 |
  grep -o '/[^ )]*/release/deps/order_position-[0-9a-f]*' | head -1)
cp "$binary" "$BENCH_HOME/bin/order_position"
BIN="$BENCH_HOME/bin/order_position"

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
  echo "pinned logical cpu: $CPU; runs: $RUNS; ops per operation: $OPS; warm-up: 10000; batch: 64"
  echo "profile: workspace release (opt-level 3, debug = line-tables-only, no LTO, codegen-units default)"
  echo "binary order_position: $(sha256sum "$BIN" | cut -c1-16) $(stat -c %s "$BIN") bytes"
} > "$OUT/environment.txt"

: > "$OUT/orders.csv"
: > "$OUT/probes.csv"
for run in $(seq 1 "$RUNS"); do
  taskset -c "$CPU" "$BIN" "$OPS" > "$BENCH_HOME/run-$run.csv"
  grep '^orders,' "$BENCH_HOME/run-$run.csv" | sed "s/^/$run,/" >> "$OUT/orders.csv"
  grep '^probe,' "$BENCH_HOME/run-$run.csv" | sed "s/^/$run,/" >> "$OUT/probes.csv"
  echo "run $run done" >&2
done
sed -i '1i run,kind,operation,occupancy,distribution,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s' "$OUT/orders.csv"
sed -i '1i run,kind,index,occupancy,distribution,keys,max_probes,mean_probes' "$OUT/probes.csv"
{ echo "kind,class,name,bytes,align_bytes"; grep '^memory,' "$BENCH_HOME/run-1.csv"; } > "$OUT/memory.csv"

# Allocation counts (dhat) of the same build profile, with their origin.
cargo test -p mm-app --release --locked --test order_allocations -- --nocapture 2>&1 |
  grep -E '^(initialization|inline|steady|fault|history|journal|diagnostic)|test result' > "$OUT/allocations.txt"

echo "load after: $(cat /proc/loadavg)" >> "$OUT/environment.txt"
python3 "$HERE/../04-order-position-management/summarize.py" "$OUT" > "$OUT/summary.md"
python3 "$HERE/compare.py" "$HERE/../04-order-position-management/results" "$OUT" > "$OUT/comparison.md"
echo done >&2
