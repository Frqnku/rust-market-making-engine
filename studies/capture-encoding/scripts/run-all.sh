#!/usr/bin/env bash
# Reproduces every measurement of docs/research/market-data-capture-encoding.md.
#
#   scripts/run-all.sh [all|env|tests|integrity|codec|alloc|e2e|replay|recorded|cachegrind|lto|report]
#
# Run on Linux or WSL from any directory, on an otherwise idle machine. Build
# output and the large capture files go to $STUDY_HOME (default
# ~/mm-capture-study), which should be on a native Linux file system.
set -euo pipefail

cd "$(dirname "$0")/.."
STUDY_HOME="${STUDY_HOME:-$HOME/mm-capture-study}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$STUDY_HOME/target}"
BIN="$CARGO_TARGET_DIR/release"
DATA="$STUDY_HOME/files"
OUT="${OUT:-results}"
CPU="${CPU:-2}"                    # logical CPU the single-threaded runs use
RUNS="${RUNS:-5}"                  # independent processes per measurement
SNAPSHOTS="${SNAPSHOTS:-200000}"   # synthetic high-frequency stream length
mkdir -p "$DATA" "$OUT"

FORMATS="jsonl jsonl-tuned jsonl-tuned+crc32c custom+none custom+crc32c
  custom+crc32c-table custom+crc32fast sbe-turbofan+none sbe-turbofan+crc32c
  sbe-sbe_gen+crc32c sbe-ironsbe+crc32c"

pin() { taskset -c "$CPU" "$@"; }

build() { cargo build --release --locked --bins; }

env_report() {
  {
    echo "date_utc: $(date -u +%FT%TZ)"
    echo "kernel: $(uname -srvm)"
    grep PRETTY_NAME /etc/os-release
    rustc -Vv
    cargo -V
    lscpu | grep -E 'Model name|^CPU\(s\)|Thread|Core|L1d|L2|L3|Hypervisor'
    free -h
    echo "clocksource: $(cat /sys/devices/system/clocksource/clocksource0/current_clocksource)"
    echo "pmu: $(dmesg 2>/dev/null | grep -m1 'Performance Events' || echo unknown)"
    echo "perf: $(command -v perf || echo unavailable)"
    valgrind --version || true
    echo "load: $(cat /proc/loadavg)"
    echo "data directory file system: $(df -T "$DATA" | tail -1)"
    echo "pinned logical cpu: $CPU, runs: $RUNS, snapshots: $SNAPSHOTS"
  } >"$OUT/environment.txt"
  cat "$OUT/environment.txt"
}

tests() {
  cargo fmt -p capture-encoding-study -- --check
  cargo clippy --all-targets --locked -- -D warnings
  cargo test --release --locked 2>&1 | tee "$OUT/tests.log"
}

integrity() { build; "$BIN/integrity" >"$OUT/integrity.csv"; }

codec() {
  build
  for run in $(seq 1 "$RUNS"); do
    echo "codec run $run" >&2
    pin "$BIN/codec_bench" --warmup 20000 --samples 100000 --rotation $((run - 1)) \
      >"$OUT/codec-run$run.csv"
  done
}

alloc() {
  build
  "$BIN/alloc" codec >"$OUT/alloc-codec.csv"
}

e2e() {
  build
  echo "run,format,records,snapshots,bytes,total_ns,sync_ns,publish_ns" >"$OUT/capture-saturated.csv"
  echo "run,format,samples,p50,p95,p99,p999,max,mean" >"$OUT/capture-flushed.csv"
  # One pass over all formats per run, so that drift spreads across formats.
  for run in $(seq 1 "$RUNS"); do
    for format in production $FORMATS; do
      sync
      # Single threaded: the channel is filled before the writer runs.
      pin "$BIN/capture_bench" saturated "$format" "$DATA" "$SNAPSHOTS" 2>>"$OUT/capture-histograms.log" |
        sed "s/^/$run,/" >>"$OUT/capture-saturated.csv"
    done
    for format in $FORMATS; do
      pin "$BIN/capture_bench" flushed "$format" "$DATA" 100000 |
        sed "s/^/$run,/" >>"$OUT/capture-flushed.csv"
    done
    echo "capture run $run done" >&2
  done
}

replay() {
  build
  [ -f "$DATA/jsonl.cap" ] || { echo "run the e2e step first" >&2; exit 1; }
  echo "run,format,mode,repetition,records,bytes,ns,peak_rss_kib,digest" >"$OUT/replay.csv"
  for run in $(seq 1 "$RUNS"); do
    for format in $FORMATS; do
      for mode in read validate materialize; do
        pin "$BIN/replay_bench" "$format" "$DATA/$format.cap" "$mode" 3 |
          sed "s/^/$run,/" >>"$OUT/replay.csv"
      done
    done
    pin "$BIN/replay_bench" jsonl "$DATA/jsonl.cap" production 3 |
      sed "s/^/$run,/" >>"$OUT/replay.csv"
    echo "replay run $run done" >&2
  done
  echo "format,records,peak_heap_bytes,total_blocks,total_bytes" >"$OUT/replay-heap.csv"
  for format in $FORMATS; do
    "$BIN/alloc" replay "$format" "$DATA/$format.cap" >>"$OUT/replay-heap.csv" 2>/dev/null
  done
  echo "format,raw_bytes,gzip6_bytes" >"$OUT/sizes.csv"
  for format in $FORMATS; do
    echo "$format,$(stat -c %s "$DATA/$format.cap"),$(gzip -6 -c "$DATA/$format.cap" | wc -c)" \
      >>"$OUT/sizes.csv"
  done
  # The production capture of the same records must equal the harness bytes.
  cmp "$DATA/production.cap" "$DATA/jsonl.cap" && echo "production and harness JSONL files are identical" \
    >"$OUT/calibration.txt"
}

# Sizes of the four recorded Testnet captures in every format, and a lossless
# round trip through the binary formats and the JSON Lines exporter.
recorded() {
  build
  local work="$DATA/recorded"
  rm -rf "$work"; mkdir -p "$work"
  echo "format,file,raw_bytes,gzip6_bytes" >"$OUT/sizes-recorded.csv"
  for file in fast-60s std-60s std-run2 first; do
    for format in $FORMATS; do
      "$BIN/convert" "$format" "data/$file.jsonl" "$work/$file.$format" 2>/dev/null
      echo "$format,$file,$(stat -c %s "$work/$file.$format"),$(gzip -6 -c "$work/$file.$format" | wc -c)" \
        >>"$OUT/sizes-recorded.csv"
      "$BIN/export" "$format" "$work/$file.$format" "$work/$file.$format.jsonl" 2>/dev/null
      cmp "data/$file.jsonl" "$work/$file.$format.jsonl"
    done
  done
  echo "all recorded captures round-trip byte for byte through every format" >"$OUT/recorded-roundtrip.txt"
  rm -rf "$work"
}

cachegrind() {
  build
  echo "codec,op,depth,operations,ir,d1_misses,ll_misses,branches,mispredicts" >"$OUT/cachegrind.csv"
  local tmp="$DATA/cachegrind.out"
  one() { # codec op depth operations
    valgrind --tool=cachegrind --cache-sim=yes --branch-sim=yes \
      --cachegrind-out-file="$tmp" "$BIN/cg" "$1" "$2" "$3" "$4" >/dev/null 2>&1
    # Columns of the summary line follow the events line.
    awk -v key="$1,$2,$3,$4" '
      /^events:/ { for (i = 2; i <= NF; i++) at[$i] = i }
      /^summary:/ { printf "%s,%d,%d,%d,%d,%d\n", key, $at["Ir"],
          $at["D1mr"] + $at["D1mw"], $at["DLmr"] + $at["DLmw"],
          $at["Bc"] + $at["Bi"], $at["Bcm"] + $at["Bim"] }' "$tmp" >>"$OUT/cachegrind.csv"
  }
  for depth in 5 20 64; do
    for codec in jsonl jsonl-tuned custom sbe-turbofan sbe-sbe_gen sbe-ironsbe; do
      ops="encode decode"
      case $codec in jsonl*) ;; *) ops="encode decode borrow" ;; esac
      for op in $ops; do
        one "$codec" "$op" "$depth" 0
        one "$codec" "$op" "$depth" 20000
      done
    done
    for codec in crc32c crc32fast crc32c-table; do
      one "$codec" checksum "$depth" 0
      one "$codec" checksum "$depth" 20000
    done
    echo "cachegrind depth $depth done" >&2
  done
  rm -f "$tmp"
}

# Sensitivity of the codec results to fat LTO and one codegen unit.
lto() {
  cargo build --profile release-lto --locked --bin codec_bench
  for run in 1 2 3; do
    pin "$CARGO_TARGET_DIR/release-lto/codec_bench" --warmup 20000 --samples 100000 \
      --rotation $((run - 1)) >"$OUT/lto-run$run.csv"
  done
}

report() { python3 -I scripts/report.py "$OUT" >"$OUT/summary.md" && echo "wrote $OUT/summary.md"; }

case "${1:-all}" in
  all) env_report; tests; integrity; codec; alloc; e2e; replay; recorded; cachegrind; lto; report ;;
  env) env_report ;;
  tests | integrity | codec | alloc | e2e | replay | recorded | cachegrind | lto | report) "$1" ;;
  *) echo "unknown step $1" >&2; exit 2 ;;
esac
