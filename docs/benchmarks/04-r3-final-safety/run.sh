#!/usr/bin/env bash
# Lot 04-R3 benchmarks: the primary Lot 04 order and position suite (same
# harness and method as Lots 04, 04-R1 and 04-R2: five independent processes
# pinned to one logical CPU), the cold restatement path at 1,000, 10,000,
# 100,000 (default budget) and 1,000,000 executions (explicit larger
# budget), the constant-cost recovery probes (oversized refusal, budget
# admission, authorization, recovery boundary) and the allocation
# qualifications. Raw CSV, environment and summaries are written next to
# this script.
#
#   docs/benchmarks/04-r3-final-safety/run.sh       # Linux or WSL, idle machine
#   RUNS=5 CPU=2 OPS=100000 docs/benchmarks/04-r3-final-safety/run.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
BENCH_HOME="${BENCH_HOME:-$HOME/mm-04-r3}"
RUNS="${RUNS:-5}"
CPU="${CPU:-2}"
OPS="${OPS:-100000}"
SIZES="${SIZES:-1000 10000 100000 1000000}"
OUT="${OUT:-$HERE/results}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$BENCH_HOME/target}"
mkdir -p "$BENCH_HOME/bin" "$OUT"

cd "$REPO"
build() { # $1 bench name
  cargo bench -p mm-engine --bench "$1" --locked --no-run 2>&1 |
    grep -o "/[^ )]*/release/deps/$1-[0-9a-f]*" | head -1
}
cp "$(build order_position)" "$BENCH_HOME/bin/order_position"
cp "$(build restatement)" "$BENCH_HOME/bin/restatement"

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
  echo "restatement sizes: $SIZES (independent processes, one per run and size)"
  echo "profile: workspace release (opt-level 3, debug = line-tables-only, no LTO, codegen-units default)"
  for bin in order_position restatement; do
    echo "binary $bin: $(sha256sum "$BENCH_HOME/bin/$bin" | cut -c1-16) $(stat -c %s "$BENCH_HOME/bin/$bin") bytes"
  done
} > "$OUT/environment.txt"

# Primary Lot 04 suite: five independent processes.
: > "$OUT/orders.csv"
: > "$OUT/probes.csv"
for run in $(seq 1 "$RUNS"); do
  taskset -c "$CPU" "$BENCH_HOME/bin/order_position" "$OPS" > "$BENCH_HOME/run-$run.csv"
  grep '^orders,' "$BENCH_HOME/run-$run.csv" | sed "s/^/$run,/" >> "$OUT/orders.csv"
  grep '^probe,' "$BENCH_HOME/run-$run.csv" | sed "s/^/$run,/" >> "$OUT/probes.csv"
  echo "order_position run $run done" >&2
done
sed -i '1i run,kind,operation,occupancy,distribution,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s' "$OUT/orders.csv"
sed -i '1i run,kind,index,occupancy,distribution,keys,max_probes,mean_probes' "$OUT/probes.csv"
{ echo "kind,class,name,bytes,align_bytes"; grep '^memory,' "$BENCH_HOME/run-1.csv"; } > "$OUT/memory.csv"

# Cold restatement path and recovery probes: independent processes, each
# size in its own run.
echo "run,kind,phase,executions,runs,min_ns,median_ns,mean_ns,max_ns,median_ns_per_execution" > "$OUT/restatement.csv"
echo "run,kind,phase,size,batches,p50_ns,p95_ns,p99_ns,p999_ns,max_ns" > "$OUT/recovery-probes.csv"
: > "$OUT/budgets.csv"
for run in $(seq 1 "$RUNS"); do
  for size in $SIZES; do
    taskset -c "$CPU" "$BENCH_HOME/bin/restatement" "$size" > "$BENCH_HOME/restatement-$run-$size.csv"
    grep '^restatement,' "$BENCH_HOME/restatement-$run-$size.csv" | sed "s/^/$run,/" >> "$OUT/restatement.csv"
    grep '^probe,' "$BENCH_HOME/restatement-$run-$size.csv" | sed "s/^/$run,/" >> "$OUT/recovery-probes.csv"
    grep '^budget,' "$BENCH_HOME/restatement-$run-$size.csv" | sed "s/^/$run,/" >> "$OUT/budgets.csv"
  done
  echo "restatement run $run done" >&2
done
sed -i '1i run,kind,budget,executions,max_history_executions,max_qualification_bytes,max_working_bytes' "$OUT/budgets.csv"

# Allocation and memory qualifications (dhat) of the same build profile.
cargo test -p mm-app --release --locked --test order_allocations -- --nocapture 2>&1 |
  grep -E '^(initialization|inline|steady|fault|history|journal|diagnostic)|test result' > "$OUT/allocations.txt"
cargo test -p mm-app --release --locked --test restatement_allocations -- --nocapture 2>&1 |
  grep -E '^(live state|stale|oversized|restatement n=|model n=|after restatement)|test result' > "$OUT/restatement-memory.txt"

echo "load after: $(cat /proc/loadavg)" >> "$OUT/environment.txt"
python3 "$HERE/../04-order-position-management/summarize.py" "$OUT" > "$OUT/summary.md"
python3 "$HERE/compare.py" "$HERE/../04-r2-accounting-recovery/results" "$OUT" > "$OUT/comparison.md"
python3 "$HERE/summarize_restatement.py" "$OUT/restatement.csv" "$OUT/recovery-probes.csv" > "$OUT/restatement.md"
echo done >&2
