# Lot 08 evidence

Both platforms use the pinned toolchain and a pre-fetched lockfile. Windows uses native MSVC and a native Windows Python. WSL uses Ubuntu, GNU, and Python 3. No default test requires network access. The RustSec database update and the public Testnet smoke are separately run online.

~~~sh
python3 docs/benchmarks/08-testnet-execution/qualify.py linux-wsl --benchmarks
python3 docs/benchmarks/08-testnet-execution/mutate.py linux-wsl
python3 docs/benchmarks/07-r1-risk-safety/mutate.py linux-wsl --output docs/benchmarks/08-testnet-execution/risk-r1-mutation/linux-wsl
python3 docs/benchmarks/08-testnet-execution/summarize.py
~~~

Use the platform label `windows-msvc` for the native Windows runs. The qualification script runs the retained gate, compares the golden capture and all unchanged baseline fingerprints, and records the explicit pin-project-lite replacement. It adds WAL, SDK signing, crash, independent model, execution allocations and repeated transcript validation. The benchmark stage runs five separate processes on each platform.

Every benchmark process measures 2,000 CPU samples per codec stage, 1,000 individual file sync operations per record size and 40 reopen scans of 2,020 records. Times are local to the measured stages. OS caches, storage, timer resolution and scheduling affect the results. This profile does not measure a real exchange sender or queue. [Summary](results/summary.md)

The mutation runner edits a disposable source copy. Detection requires a compiled Rust test to fail. The preceding 35 risk mutations run separately. The independent Python cut model compares retained exposure, uncertainty, sticky halt and persisted fake venue effects at each finalized checkpoint.

The SDK fixture generator can be repeated after installing hyperliquid-python-sdk==0.24.1 in an isolated Python environment. Compare stdout from `tools/hyperliquid_signing_vectors.py` with `crates/hyperliquid/tests/fixtures/exchange-signing.json`. This is a test harness dependency only.

RustSec 0.22.2 audited the lockfile. Both the candidate and final results are retained. The public connection proof is redacted to necessary facts. [Candidate audit](rustsec-candidate-k256-013.log) [Final audit](rustsec.log) [Public Testnet sample](testnet-public.md)
