# Lot 08-B qualification evidence

Run from the repository root with Rust 1.91.1, the native linker and a populated locked Cargo cache. The inherited qualification harness also reads the Lot 07-R1 archive to verify dependency and capture baselines.

```sh
python3 docs/benchmarks/08-testnet-execution/qualify.py linux-wsl --output docs/benchmarks/08-b-execution-gateway/qualification/linux-wsl-verified
cargo test --locked --offline -p mm-hyperliquid --lib signed_transport -- --nocapture
cargo test --locked --offline -p mm-app --lib execution -- --nocapture
python3 docs/benchmarks/08-b-execution-gateway/model.py docs/benchmarks/08-b-execution-gateway/qualification/linux-wsl-verified/crash.log
python3 docs/benchmarks/08-b-execution-gateway/verify.py docs/benchmarks/08-b-execution-gateway/qualification/linux-wsl-verified
python3 docs/benchmarks/08-b-execution-gateway/measure.py linux-wsl-verified
python3 docs/benchmarks/08-b-execution-gateway/measure.py linux-wsl-verified --risk
python3 docs/benchmarks/08-b-execution-gateway/mutate.py linux-wsl-verified
python3 docs/benchmarks/07-r1-risk-safety/mutate.py linux-wsl --output docs/benchmarks/08-b-execution-gateway/risk-r1-mutation/linux-wsl
cargo audit --no-fetch --db PATH_TO_LOCAL_ADVISORY_DB
python3 docs/benchmarks/08-b-execution-gateway/package.py --verify
```

On Windows use native Python and substitute `windows-msvc`. Each mutation campaign makes a disposable source copy and owns its Cargo target directory. Do not share that target with the qualification workspace because path dependencies can reuse artifact names. The first WSL execution mutation attempt used a shared target and contaminated a concurrent risk scenario invocation. Verified evidence uses isolated mutation targets.

`measure.py` runs five separate release processes. Each emits raw mean, p50, p95, p99, p99.9 and throughput. The summary uses median process statistics and the population coefficient of variation across process means. The saturated worker row measures a group of 16 ordinary admissions followed by one emergency admission and drain. Divide total actions by elapsed time to compare per-action throughput. The storage comparison uses one sync for 1, 4 and 16 128-byte writes with no deliberate batching delay. It compares storage service time and throughput without changing WAL durability.

`model.py` independently calculates quantity, notional, position, external effects and uncertainty at the four new cuts. The inherited model covers the original eight cuts. The new faults use deterministic substitutions, held work, explicit gate changes and simulated process loss. These checks cover process termination with the journal path present. Physical power loss, native Linux bare metal, AArch64 and venue network latency remain unmeasured.
