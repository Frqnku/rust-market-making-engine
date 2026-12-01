#!/usr/bin/env bash
# Lot 02B CRC-32C comparison inside the production benchmark harness.
#
# Builds `crates/app/benches/capture.rs` twice from the same source, compiler
# and release profile: the production build (slicing-by-8) and the baseline
# build (`--features crc32c-bytewise-baseline`, byte-at-a-time). Only the body
# of `Crc32c::update` differs. Runs both on the same dataset, interleaved, in
# independent processes pinned to one logical CPU, and writes raw CSV files
# and environment metadata next to this script. Large captures go to
# $BENCH_HOME (default ~/mm-02b-crc), outside the repository.
#
#   docs/benchmarks/02b-crc32c/run.sh            # Linux or WSL, idle machine
#   RUNS=5 CPU=2 SNAPSHOTS=200000 OPS=100000 docs/benchmarks/02b-crc32c/run.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
BENCH_HOME="${BENCH_HOME:-$HOME/mm-02b-crc}"
RUNS="${RUNS:-5}"
CPU="${CPU:-2}"
SNAPSHOTS="${SNAPSHOTS:-200000}"
OPS="${OPS:-100000}"
OUT="${OUT:-$HERE/results}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$BENCH_HOME/target}"
mkdir -p "$BENCH_HOME/bin" "$OUT"
pin() { taskset -c "$CPU" "$@"; }

cd "$REPO"
build() { # $1 name, then cargo feature arguments
  local name="$1"; shift
  local binary
  binary=$(cargo bench -p mm-app --bench capture --locked "$@" --no-run 2>&1 |
    grep -o '/[^ )]*/release/deps/capture-[0-9a-f]*' | head -1)
  cp "$binary" "$BENCH_HOME/bin/$name"
}
build slicing-by-8
build bytewise-1KiB --features crc32c-bytewise-baseline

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
  echo "data file system: $(df -T "$BENCH_HOME" | tail -1)"
  echo "pinned logical cpu: $CPU; runs: $RUNS; snapshots: $SNAPSHOTS; codec ops: $OPS"
  echo "profile: workspace release (debug = line-tables-only, no LTO)"
  for name in slicing-by-8 bytewise-1KiB; do
    echo "binary $name: $(sha256sum "$BENCH_HOME/bin/$name" | cut -c1-16) $(stat -c %s "$BENCH_HOME/bin/$name") bytes"
  done
} > "$OUT/environment.txt"

: > "$OUT/codec.csv"; : > "$OUT/capture.csv"; : > "$OUT/flushed.csv"; : > "$OUT/replay.csv"
for run in $(seq 1 "$RUNS"); do
  # Alternate which build goes first, so drift spreads over both.
  if (( run % 2 )); then order="slicing-by-8 bytewise-1KiB"; else order="bytewise-1KiB slicing-by-8"; fi
  for name in $order; do
    bin="$BENCH_HOME/bin/$name"
    data="$BENCH_HOME/files-$name"; mkdir -p "$data"
    pin "$bin" codec "$OPS" | grep '^codec,' | sed "s/^/$run,/" >> "$OUT/codec.csv"
    sync
    pin "$bin" capture "$data" "$SNAPSHOTS" | grep '^capture,' | sed "s/^/$run,/" >> "$OUT/capture.csv"
    pin "$bin" flushed "$data" 100000 | grep '^flushed,' | sed "s/^/$run,/" >> "$OUT/flushed.csv"
    pin "$bin" replay "$data/bench-capture.mmcap" 3 | grep '^replay,' | sed "s/^/$run,/" >> "$OUT/replay.csv"
    echo "run $run $name done" >&2
  done
done
sed -i '1i run,kind,crc,operation,depth,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s' "$OUT/codec.csv"
sed -i '1i run,kind,crc,records,snapshots,bytes,total_ns,sync_ns,publish_ns,records_per_s,bytes_per_record' "$OUT/capture.csv"
sed -i '1i run,kind,crc,records,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns' "$OUT/flushed.csv"
sed -i '1i run,kind,crc,mode,pass,records,bytes,ns,records_per_s,mb_per_s,peak_rss_kib' "$OUT/replay.csv"

# Both builds must write byte-identical captures.
if cmp -s "$BENCH_HOME/files-slicing-by-8/bench-capture.mmcap" "$BENCH_HOME/files-bytewise-1KiB/bench-capture.mmcap"; then
  echo "captures of both builds are byte-identical ($(stat -c %s "$BENCH_HOME/files-slicing-by-8/bench-capture.mmcap") bytes)" > "$OUT/identity.txt"
else
  echo "CAPTURES DIFFER" > "$OUT/identity.txt"
fi
echo "load after: $(cat /proc/loadavg)" >> "$OUT/environment.txt"
python3 "$HERE/summarize.py" "$OUT" > "$OUT/summary.md"
echo done >&2
