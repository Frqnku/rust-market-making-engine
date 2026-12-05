# Lot 08-B3 evidence

Results and decisions: [delivery](../../deliveries/08-b3-final-qualification.md).

| Path | Content |
| --- | --- |
| `qualify.py` | Per-platform gate, gateway probes, B2 runtime checks, B3 regression and probes, fingerprints. `--benchmarks` runs five release processes. `--summary` and `--fingerprints` recompute derived files |
| `mutate.py` | 26 B2 and 1 B3 execution mutations. `--risk` runs the 35 inherited risk mutations |
| `compare.py`, `comparison.txt` | Cross-platform fingerprint and mutation comparison |
| `package.py` | Builds and verifies `lot-08-b3-audit.zip` |
| `probes/` | Audit probe source, runner and logs: original snapshot, corrected source and final runs per platform |
| `windows-msvc/`, `linux-wsl/` | Environment, source manifest, gate logs, B3 step logs, fingerprints, mutation logs and benchmark raw data |
| `rustsec/` | Tool and database provenance, audit text and JSON per platform, `paste` dependency path |
| `recovery/` | WSL diagnosis and non-destructive recovery evidence |
| `prior-agent-unverified/` | Files from the interrupted earlier attempt, kept unchanged and not used as results |
