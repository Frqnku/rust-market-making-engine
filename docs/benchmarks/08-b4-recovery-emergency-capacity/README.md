# Lot 08-B4 evidence

Results and decisions: [delivery](../../deliveries/08-b4-recovery-emergency-capacity.md).

| Path | Content |
| --- | --- |
| `qualify.py` | Per-platform gate, gateway probes, B2 runtime checks and model, D1 regressions, B4 journal and recovery tests, B4 model, audit probes, fingerprints. `--benchmarks` runs five release processes of the B3 workload and five of the B4 capacity workload. `--summary` and `--fingerprints` recompute derived files |
| `model.py` | Independent model: seeded admission ledger trace replay, recovery reserves, halt durability, crash checkpoints, 4,000 seeded scenarios and boundary cases. It never calls production code |
| `mutate.py` | 26 B2, 1 B3 and 19 B4 execution mutations, plus the one B4 mutation classified equivalent with its justification. `--risk` runs the 35 inherited risk mutations |
| `compare.py`, `comparison.txt` | Cross-platform fingerprint and mutation comparison |
| `package.py` | Builds and verifies `lot-08-b4-audit.zip` |
| `probes/` | Probe runner, `b4_probes.rs` (the B3 probes with P3 and P4a rewritten for B4 semantics) and logs: unchanged B3 probes on the B3 snapshot (`probes-b3-original.log`) and B4 probes on the final source (`probes-b4.log`) |
| `windows-msvc/`, `linux-wsl/` | Environment, source manifest, gate logs, B4 step logs, fingerprints, mutation logs, benchmark raw data and summaries, B3 baseline comparison |
| `rustsec/` | Tool and database provenance, audit text and JSON per platform, `paste` dependency path |
