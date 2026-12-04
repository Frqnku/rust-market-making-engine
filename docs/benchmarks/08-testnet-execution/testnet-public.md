# Testnet public observation evidence

Observed 2026-12-04 from Windows x86-64 MSVC with Rust 1.91.1. The public capture command used a disposable local output path. No account address, key, signature or private data was loaded.

~~~sh
cargo run --locked --offline -p mm-app -- --symbol BTC --run-seconds 12 --capture PATH_TO_DISPOSABLE_CAPTURE
~~~

| Observation | Result |
|---|---|
| Testnet metadata | BTC at native asset index 3, size decimals 5, universe length 213 |
| WebSocket | TLS connected, standard BTC subscription acknowledged, one generation |
| Book | Three accepted snapshots with 20 bids and 20 asks, zero malformed or dropped snapshots |
| Shutdown | Gate revoked, source and capture workers finished, five capture records |
| Publication | Exit 3 on Windows, file sync successful, directory entry durability unestablished |

This evidence establishes public connectivity and observed metadata at the sampled time. Dedicated account identity, user-address subscriptions, collateral and reconciliation remain unobserved on Testnet. No order action was sent.

The final locked Ubuntu WSL release repeated the public smoke on 2026-12-04. It resolved the same asset and quantity precision, acknowledged one standard subscription, accepted three 20-by-20 snapshots and produced five capture records. File and directory entry synchronization succeeded. The process exited 0.
