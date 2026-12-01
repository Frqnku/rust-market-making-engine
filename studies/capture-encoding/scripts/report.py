"""Aggregates the raw CSV files of one results directory into Markdown tables.

Standard library only. Every figure is a median across independent runs unless
a column says otherwise.
"""

import csv
import glob
import os
import sys
from collections import OrderedDict
from statistics import median


def rows(path):
    with open(path, newline="") as handle:
        return list(csv.DictReader(handle))


def table(header, lines, title):
    print(f"\n### {title}\n")
    print("| " + " | ".join(header) + " |")
    print("|" + "---|" * 2 + "---:|" * (len(header) - 2))
    for line in lines:
        print("| " + " | ".join(str(v) for v in line) + " |")


def group(records, *keys):
    grouped = OrderedDict()
    for record in records:
        grouped.setdefault(tuple(record[k] for k in keys), []).append(record)
    return grouped


def mid(records, column):
    return median(float(r[column]) for r in records)


def ns(value):
    return f"{value:,.0f}" if value >= 100 else f"{value:.1f}"


def codec(directory, prefix, title):
    files = sorted(glob.glob(os.path.join(directory, f"{prefix}-run*.csv")))
    if not files:
        return
    records = [r for f in files for r in rows(f)]
    grouped = group(records, "dataset", "codec", "op")
    timer = grouped.pop(("none", "timer", "empty"))
    print(f"\n## {title} ({len(files)} runs)\n")
    print(
        f"Timer cost in the per-operation columns: p50 {ns(mid(timer, 'p50'))} ns, "
        f"p99 {ns(mid(timer, 'p99'))} ns."
    )
    for dataset in OrderedDict((k[0], None) for k in grouped):
        lines = []
        for (data, name, op), values in grouped.items():
            if data != dataset:
                continue
            tput = [float(v["tput_ns"]) for v in values]
            cost = median(tput)
            size = mid(values, "bytes")
            lines.append(
                [
                    name,
                    op,
                    *[ns(mid(values, c)) for c in ("p50", "p95", "p99", "p999")],
                    *[ns(mid(values, c)) for c in ("b50", "b99")],
                    ns(cost),
                    f"{ns(min(tput))}–{ns(max(tput))}",
                    f"{1e3 / cost:,.2f}",
                    f"{size / cost * 1e3:,.0f}",
                    f"{size:,.0f}",
                ]
            )
        table(
            ["codec", "operation", "p50", "p95", "p99", "p99.9", "batch p50",
             "batch p99", "mean", "mean range", "M rec/s", "MB/s", "bytes"],
            lines,
            f"{dataset} (nanoseconds)",
        )


def capture(directory):
    path = os.path.join(directory, "capture-saturated.csv")
    if os.path.exists(path):
        lines = []
        for (name,), values in group(rows(path), "format").items():
            total = [float(v["total_ns"]) for v in values]
            records, size = mid(values, "records"), mid(values, "bytes")
            sync = mid(values, "sync_ns")
            seconds = median(total) / 1e9
            streaming = median(
                float(v["total_ns"]) - float(v["sync_ns"]) - float(v["publish_ns"])
                for v in values
            )
            lines.append(
                [
                    name,
                    f"{len(values)}",
                    f"{size / 1e6:,.1f}",
                    f"{seconds * 1e3:,.0f}",
                    f"{min(total) / 1e6:,.0f}–{max(total) / 1e6:,.0f}",
                    f"{streaming / 1e6:,.0f}",
                    f"{sync / 1e6:,.0f}",
                    f"{records / seconds / 1e3:,.0f}",
                    f"{size / seconds / 1e6:,.0f}",
                ]
            )
        table(
            ["format", "runs", "file MB", "total ms", "total range ms",
             "before sync ms", "sync ms", "k rec/s", "MB/s"],
            lines,
            "End-to-end capture, saturated writer",
        )
    path = os.path.join(directory, "capture-flushed.csv")
    if os.path.exists(path):
        lines = []
        for (name,), values in group(rows(path), "format").items():
            p50 = [float(v["p50"]) for v in values]
            lines.append(
                [name, f"{len(values)}"]
                + [ns(mid(values, c)) for c in ("p50", "p95", "p99", "p999", "mean")]
                + [f"{ns(min(p50))}–{ns(max(p50))}"]
            )
        table(
            ["format", "runs", "p50", "p95", "p99", "p99.9", "mean", "p50 range"],
            lines,
            "End-to-end capture, one flush per record (nanoseconds)",
        )


def replay(directory):
    path = os.path.join(directory, "replay.csv")
    if not os.path.exists(path):
        return
    records = rows(path)
    lines = []
    for (name, mode), values in group(records, "format", "mode").items():
        elapsed = [float(v["ns"]) for v in values]
        cost, size, count = median(elapsed), mid(values, "bytes"), mid(values, "records")
        lines.append(
            [
                name,
                mode,
                f"{len(values)}",
                f"{cost / 1e6:,.1f}",
                f"{min(elapsed) / 1e6:,.1f}–{max(elapsed) / 1e6:,.1f}",
                f"{count / cost * 1e6:,.0f}" if count else "–",
                f"{size / cost * 1e3:,.0f}",
                f"{max(float(v['peak_rss_kib']) for v in values) / 1024:,.1f}",
            ]
        )
    table(
        ["format", "mode", "passes", "ms", "range ms", "k rec/s", "MB/s",
         "peak RSS MiB"],
        lines,
        "Sequential replay, warm page cache",
    )
    digests = {r["digest"] for r in records if r["mode"] == "materialize"}
    print(f"\nDistinct materialized digests across formats and runs: {len(digests)}.")


def simple(directory, name, title):
    path = os.path.join(directory, name)
    if not os.path.exists(path):
        return
    records = rows(path)
    header = list(records[0])
    table(header, [[r[h] for h in header] for r in records], title)


def recorded_sizes(directory):
    path = os.path.join(directory, "sizes-recorded.csv")
    if not os.path.exists(path):
        return
    lines = []
    totals = {}
    for (name,), values in group(rows(path), "format").items():
        raw = sum(int(v["raw_bytes"]) for v in values)
        gz = sum(int(v["gzip6_bytes"]) for v in values)
        totals[name] = (raw, gz)
    base_raw, base_gz = totals["jsonl"]
    for name, (raw, gz) in totals.items():
        lines.append(
            [name, f"{raw:,}", f"{base_raw / raw:.2f}", f"{gz:,}", f"{base_gz / gz:.2f}"]
        )
    table(
        ["format", "four captures, bytes", "smaller than jsonl by",
         "gzip -6 bytes", "gzip ratio vs jsonl gzip"],
        lines,
        "Recorded Testnet captures (four files, 146 snapshots)",
    )


def cachegrind(directory):
    path = os.path.join(directory, "cachegrind.csv")
    if not os.path.exists(path):
        return
    metrics = ["ir", "d1_misses", "ll_misses", "branches", "mispredicts"]
    lines = []
    for (name, op, depth), values in group(rows(path), "codec", "op", "depth").items():
        base, work = sorted(values, key=lambda r: int(r["operations"]))
        count = int(work["operations"])
        per = {m: (int(work[m]) - int(base[m])) / count for m in metrics}
        lines.append(
            [name, f"{op} {depth}", f"{per['ir']:,.0f}"]
            + [f"{per[m]:,.2f}" for m in metrics[1:]]
        )
    table(
        ["codec", "operation, depth", "instructions", "D1 misses (sim.)",
         "LL misses (sim.)", "branches", "mispredicts (sim.)"],
        lines,
        "Cachegrind, per operation",
    )


def main():
    directory = sys.argv[1]
    print("# Measured results")
    codec(directory, "codec", "Codec only, release profile")
    codec(directory, "lto", "Codec only, fat LTO sensitivity")
    simple(directory, "alloc-codec.csv", "Allocations per operation")
    capture(directory)
    replay(directory)
    simple(directory, "replay-heap.csv", "Replay heap (dhat)")
    simple(directory, "sizes.csv", "File sizes of the 200,000-snapshot stream")
    recorded_sizes(directory)
    cachegrind(directory)


if __name__ == "__main__":
    main()
