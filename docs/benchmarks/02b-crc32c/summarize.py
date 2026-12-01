"""Summarizes the raw CSV files written by run.sh into Markdown tables:
medians across independent runs, the range of run values, and the ratio of
the byte-at-a-time baseline to slicing-by-8. Python 3 standard library only.

usage: python3 summarize.py RESULTS_DIR > RESULTS_DIR/summary.md
"""
import csv
import os
import statistics
import sys
from collections import defaultdict

SLICE, BYTE = "slicing-by-8", "bytewise-1KiB"
directory = sys.argv[1]


def rows(name):
    with open(os.path.join(directory, name), newline="") as handle:
        return list(csv.DictReader(handle))


def stat(values):
    values = [float(value) for value in values]
    return statistics.median(values), min(values), max(values)


def fmt(value, digits=0):
    return f"{value:,.{digits}f}"


def cell(values, digits=0):
    median, low, high = stat(values)
    return f"{fmt(median, digits)} ({fmt(low, digits)}–{fmt(high, digits)})"


print("# Lot 02B CRC-32C comparison — summary\n")
with open(os.path.join(directory, "environment.txt")) as handle:
    print("```text\n" + handle.read().strip() + "\n```\n")
with open(os.path.join(directory, "identity.txt")) as handle:
    print(handle.read().strip() + ".\n")
print("Medians across independent processes; parentheses give the range of the run values.\n")

codec = defaultdict(lambda: defaultdict(list))
for row in rows("codec.csv"):
    key = (row["operation"], int(row["depth"]), row["crc"])
    for field in ("p50_ns", "p95_ns", "p99_ns", "p99_9_ns", "mean_ns"):
        codec[key][field].append(row[field])

print("## Codec and CRC, nanoseconds per operation\n")
print("| Operation | Depth | CRC | p50 | p95 | p99 | p99.9 | Mean (run range) | Baseline ÷ slicing (mean) |")
print("| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |")
operations = ["crc32c", "encode", "encode_framed", "decode", "decode_framed", "decode_owned", "decode_framed_owned"]
for operation in operations:
    for depth in (5, 20, 64):
        means = {}
        for crc in (SLICE, BYTE):
            data = codec.get((operation, depth, crc))
            if not data:
                continue
            means[crc] = stat(data["mean_ns"])[0]
            ratio = ""
            if crc == BYTE and SLICE in means:
                ratio = f"{means[BYTE] / means[SLICE]:.2f}×"
            print(f"| {operation} | {depth} | {crc} | {fmt(stat(data['p50_ns'])[0])} | "
                  f"{fmt(stat(data['p95_ns'])[0])} | {fmt(stat(data['p99_ns'])[0])} | "
                  f"{fmt(stat(data['p99_9_ns'])[0])} | {cell(data['mean_ns'], 1)} | {ratio} |")
timer = codec.get(("timer", 0, SLICE))
if timer:
    print(f"\nTimer cost (two clock reads), included in every percentile: p50 {fmt(stat(timer['p50_ns'])[0])} ns.\n")

print("## End to end, 200,000 snapshots (200,040 records, 20 levels per side)\n")
capture = defaultdict(lambda: defaultdict(list))
for row in rows("capture.csv"):
    data = capture[row["crc"]]
    data["total_ms"].append(float(row["total_ns"]) / 1e6)
    data["sync_ms"].append(float(row["sync_ns"]) / 1e6)
    data["before_sync_ms"].append((float(row["total_ns"]) - float(row["sync_ns"])) / 1e6)
    data["records_per_s"].append(row["records_per_s"])
    data["bytes"].append(row["bytes"])
flushed = defaultdict(lambda: defaultdict(list))
for row in rows("flushed.csv"):
    for field in ("p50_ns", "p95_ns", "p99_ns", "p99_9_ns", "mean_ns"):
        flushed[row["crc"]][field].append(row[field])
replay = defaultdict(lambda: defaultdict(list))
for row in rows("replay.csv"):
    replay[(row["crc"], row["mode"])]["records_per_s"].append(row["records_per_s"])
    replay[(row["crc"], row["mode"])]["mb_per_s"].append(row["mb_per_s"])
    replay[(row["crc"], row["mode"])]["ms"].append(float(row["ns"]) / 1e6)
    if row["peak_rss_kib"] not in ("", "n/a"):
        replay[(row["crc"], row["mode"])]["rss"].append(row["peak_rss_kib"])

print(f"| Measurement | {SLICE} | {BYTE} | Ratio |")
print("| --- | ---: | ---: | ---: |")


def line(label, a, b, digits=0, invert=False):
    ma, mb = stat(a)[0], stat(b)[0]
    ratio = (ma / mb) if invert else (mb / ma)
    print(f"| {label} | {cell(a, digits)} | {cell(b, digits)} | {ratio:.2f}× |")


s, b = capture[SLICE], capture[BYTE]
print(f"| File bytes | {fmt(stat(s['bytes'])[0])} | {fmt(stat(b['bytes'])[0])} | |")
line("Saturated capture, ms before `sync_all`", s["before_sync_ms"], b["before_sync_ms"])
line("Saturated capture, `sync_all` ms", s["sync_ms"], b["sync_ms"])
line("Saturated capture, total ms", s["total_ms"], b["total_ms"])
line("Saturated capture, records/s", s["records_per_s"], b["records_per_s"], invert=True)
for field, label in (("p50_ns", "p50"), ("p99_ns", "p99"), ("p99_9_ns", "p99.9"), ("mean_ns", "mean")):
    line(f"Live path per record (encode, CRC, write, flush) {label} ns", flushed[SLICE][field], flushed[BYTE][field])
for mode, label in (("read", "File read alone, MB/s"), ("validate", "Validating replay, records/s"), ("owned", "Replay with owned events, records/s")):
    field = "mb_per_s" if mode == "read" else "records_per_s"
    line(label, replay[(SLICE, mode)][field], replay[(BYTE, mode)][field], digits=0, invert=True)
for mode in ("validate", "owned"):
    if replay[(SLICE, mode)]["rss"] and replay[(BYTE, mode)]["rss"]:
        print(f"| Peak RSS during {mode} replay, KiB | {cell(replay[(SLICE, mode)]['rss'])} | "
              f"{cell(replay[(BYTE, mode)]['rss'])} | |")
print("\nRatios: baseline ÷ slicing-by-8 for times, slicing-by-8 ÷ baseline for throughputs (above 1 means slicing-by-8 is better).")
