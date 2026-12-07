# Lot 08-C-R2 evidence

Results and decisions: [delivery](../../deliveries/08-c-r2-funding-account-security.md). Decisions: [ADR 0020](../../adr/0020-funding-attribution-and-payload-revision.md), [ADR 0021](../../adr/0021-standard-account-mode.md). Specification: [08-C](../../specs/08-c-private-data-reconciliation.md), sections 1.6, 4.5, 9 and 12; [journal](../../specs/08-execution-journal.md#lot-08-c-r2-payload-revision).

| Path | Content |
| --- | --- |
| `plan.md` | Read-only Testnet campaign plan revision 3 and its digest. Prepared only: not approved, not run |
| `qualify.py` | Per-platform gate. Every Lot 08-C-R1 step with the inherited scripts (offline gate, gateway probes, B2/B4 runtime, journal and recovery with their models, B3 audit probes, adapter, allocations, coordinator trace, runtime WAL and crash tests, held commands, campaign tests), with the coordinator trace checked by the R2 model. Then the R2 steps: precedence, attribution scenarios and seeded venue simulation, the attribution model, allocation contracts and the advisory regressions |
| `gate.py` | Runs the inherited Lot 08 offline gate unchanged except its lockfile check, which also accepts the approved `serde_json` 1.0.154 → 1.0.157 replacement (pinned checksum) next to `pin-project-lite`; every baseline hash is still verified |
| `model.py` | Independent coordinator model (the Lot 08-C model with the R2 account-mode and history funding rules) |
| `attribution_model.py` | Independent funding attribution model and ownership oracle over the seeded venue simulation (`crates/engine/tests/r2_attribution_trace.rs`) |
| `precedence.py` | The R2 model must match the trace; each earlier rule (`default` accepted as standard, unattributed history funding, ambiguity before attribution) must disagree |
| `mutate.py` | 39 targeted R2 mutations (attribution timeline, engine funding path, history attribution, account mode, journal payloads, admission, F4 grouping). `--r1` (24) and `--c08` (34) rerun with the R2 suite; `--inherited` (46) and `--risk` (35) with the Lot 08-B4 runner. `--check` verifies every anchor |
| `ab.py` | Targeted benchmarks of the modified paths: serde_json 1.0.154 against 1.0.157 on the final source (market-data envelope and book decoding, account probe decoding), and the engine attribution bench. Results in `<platform>/ab/` |
| `rustsec/` | Advisory sources, fresh database scan, R1 control lockfile, dependency evidence, the 1.0.154 control of the regression tests (`advisory_control.py`) and the `cargo-audit` status |
| `compare.py`, `comparison.txt` | Cross-platform fingerprint and mutation comparison |
| `package.py` | Builds and verifies `lot-08-c-r2-audit.zip`, and fails on any unredacted account address |
| `wsl-campaign.sh` | Linux (WSL2) driver: copies the checkout to `~/mm-08-c-r2` without build outputs, runs each campaign there with scratch files under `~/.cache/mm-08-c-r2`, and copies the Linux evidence back |
| `probes/` | Lot 08-B3 audit probes with Lot 08-B4 semantics, run on the R2 source |
| `windows-msvc/`, `linux-wsl/` | Environment, source manifest, gate and step logs, fingerprints, mutation logs and the A/B results |
