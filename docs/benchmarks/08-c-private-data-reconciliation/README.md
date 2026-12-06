# Lot 08-C evidence

Results and decisions: [delivery](../../deliveries/08-c-private-data-reconciliation.md). Specification: [08-C](../../specs/08-c-private-data-reconciliation.md).

| Path | Content |
| --- | --- |
| `qualify.py` | Per-platform gate. Inherited steps (offline gate, gateway probes, B2 runtime and model, runtime allocations, D1 regressions, B4 journal, recovery and model, B3 audit probes with B4 semantics), then the 08-C steps: adapter tests, allocation measurement, coordinator tests with the seeded trace, the independent model, runtime WAL, replay, fencing and crash tests, held Testnet commands, fingerprints. `--benchmarks` runs five release processes of the 08-C account workload and five of the inherited B3 workload. `--summary` and `--fingerprints` recompute derived files |
| `model.py` | Independent model. It recomputes the outcome of each seeded coordinator scenario (4,000) and the class of every documented order status from the specification rules. It never calls production code |
| `mutate.py` | 34 targeted 08-C mutations (tests and model as detectors). `--inherited` reruns the 46 Lot 08-B2/B3/B4 execution mutations and `--risk` the 35 Lot 07-R1 risk mutations, unchanged, with their logs written here. `--check` verifies every anchor |
| `compare.py`, `comparison.txt` | Cross-platform fingerprint and mutation comparison |
| `package.py` | Builds and verifies `lot-08-c-audit.zip`, and fails on any unredacted account address |
| `wsl-campaign.sh` | Linux (WSL2) driver: copies the checkout to `~/mm-08-c` without build outputs, runs each campaign there and copies the Linux evidence back |
| `held-observe.json` | Synthetic observation configuration (repeated-byte address) for the held-command checks |
| `probes/` | Lot 08-B3 audit probes with Lot 08-B4 semantics, run on the 08-C source |
| `windows-msvc/`, `linux-wsl/` | Environment, source manifest, gate and step logs, fingerprints, mutation logs, benchmark raw data and summaries, B4 baseline comparison |
| `linux-wsl/lock-race.txt` | Diagnosis and measurements of the pre-existing Linux `Lock(WouldBlock)` test race and its test-only fix |
| `testnet-observation.txt` | Owner-approved read-only Testnet campaign: redacted report, what it observed and what it leaves unqualified |
| `rustsec/` | Advisory database provenance, `scan.py` (independent advisory matcher for `Cargo.lock`), its control run and audit output |
