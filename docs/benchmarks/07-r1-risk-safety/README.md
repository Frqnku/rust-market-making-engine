# Lot 07-R1 evidence

Run from the root with pinned Rust and an offline Cargo cache. Supply the original `lot-07-audit.zip` for paired benchmarking and baseline reproduction.

- `python3 docs/benchmarks/07-r1-risk-safety/reproduce-original.py` extracts the accepted Lot 07 source and verifies four assertion failures.
- `python3 docs/benchmarks/07-risk-management/qualify.py linux-wsl --output docs/benchmarks/07-r1-risk-safety/qualification/linux-wsl` runs the 20 offline checks. The Windows label is `windows-msvc`.
- `python3 docs/benchmarks/07-r1-risk-safety/mutate.py linux-wsl` qualifies the original 24 mutants and 11 recovery mutants. Compilation failures are invalid.
- `python3 docs/benchmarks/07-r1-risk-safety/run.py linux-wsl` alternates Lot 07 and R1 across five independent processes, with 1,000 warm-up iterations and 10,000 samples per hot workload. The cold rows use 1,000 samples and time replacement and empty restatement separately. The Windows host is unpinned and the WSL runner pins the first available logical CPU. Timings include the caller-local stages named in each row.
- `python3 docs/benchmarks/07-r1-risk-safety/package.py` builds the manifest-verified archive after qualification.

The CSV files are per-process measurements. Summaries give the median process means, ranges, coefficient of variation, median p50/p95/p99/p99.9 and local throughput estimates. The paired comparisons report range overlap. The allocator logs distinguish the zero-allocation steady-state workload from cold replacement and restatement. See the [Lot 07-R1 delivery](../../deliveries/07-r1-risk-safety.md).
