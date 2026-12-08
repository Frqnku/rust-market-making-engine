# Lot 08-C-R1 evidence

Results and decisions: [delivery](../../deliveries/08-c-r1-active-account-observation.md). Plan: [plan.md](plan.md). Specification: [08-C](../../specs/08-c-private-data-reconciliation.md), section 12.

| Path | Content |
| --- | --- |
| `plan.md` | Redacted observation plan (revision 2), its digest, findings F1 and F2, the audit checks and the expected results |
| `testnet-observation.txt` | The owner-approved campaign, run once: summary sections of the report verbatim (address redacted by the command), and the post-run analysis. The owner-only detail stays outside the repository |
| `qualify.py` | Per-platform gate. Every Lot 08-C step, run with the Lot 08-C scripts and with the logs written here, then the R1 steps: the campaign tests (`r1-observation`) and the F1 precedence evidence (`r1-precedence`). `--benchmarks` runs the Lot 08-C account workload and the inherited B3 workload, and compares them with the Lot 08-C campaign on the same platform (`raw/c08-baseline-comparison.csv`) |
| `precedence.py` | Runs the Lot 08-C model on the seeded trace with the current rule and with the pre-R1 rule (tie check before attribution). The pre-R1 rule must disagree; the current rule must not |
| `mutate.py` | 24 targeted R1 mutations (stream accounting, heartbeat, report decoder, F1 precedence, `orderStatus` by oid, audit checks and campaign classification). `--c08` reruns the 34 Lot 08-C mutations, `--inherited` the 46 Lot 08-B2/B3/B4 execution mutations and `--risk` the 35 Lot 07-R1 risk mutations, with their logs written here. `--check` verifies every anchor |
| `compare.py`, `comparison.txt` | Cross-platform fingerprint and mutation comparison |
| `package.py` | Builds and verifies `lot-08-c-r1-audit.zip` (Lot 08-C and R1 evidence), and fails on any unredacted account address |
| `wsl-campaign.sh` | Linux (WSL2) driver: copies the checkout to `~/mm-08-c-r1` without build outputs, runs each campaign there and copies the Linux evidence back |
| `probes/` | Lot 08-B3 audit probes with Lot 08-B4 semantics, run on the R1 source |
| `benchmark-host.txt` | Host conditions of the benchmark runs (power profile), with the unchanged Lot 08-B3 workload as control |
| `rustsec/` | Fresh advisory database scan, control run and the exposure analysis of finding F5 |
| `windows-msvc/`, `linux-wsl/` | Environment, source manifest, gate and step logs, fingerprints, mutation logs, benchmark raw data and summaries, Lot 08-C baseline comparison |
