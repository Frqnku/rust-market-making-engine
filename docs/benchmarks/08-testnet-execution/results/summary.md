# Lot 08 edge measurements

Medians across five independent release processes. CV uses the sample standard deviation of run means.
WAL synchronization includes file writes and OS sync. The scan includes full frame validation and sync.
Scan has 40 samples per run, so high quantiles share the maximum. Process timing and filesystem effects remain in the data.

## windows-msvc

| Stage | Samples per run | Mean ns | p50 ns | p95 ns | p99 ns | p99.9 ns | Ops/s | Mean CV % |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| action_msgpack | 2000 | 377.60 | 400.00 | 400.00 | 500.00 | 600.00 | 2648305.08 | 8.86 |
| action_hash_and_eip712 | 2000 | 4042.10 | 3900.00 | 4300.00 | 4400.00 | 7700.00 | 247396.16 | 5.15 |
| sign_and_encode_json | 2000 | 34445.95 | 33600.00 | 38000.00 | 44500.00 | 122200.00 | 29030.99 | 7.48 |
| response_decode | 2000 | 203.20 | 200.00 | 200.00 | 300.00 | 300.00 | 4921259.84 | 4.82 |
| journal_sync_128_bytes | 1000 | 329668.80 | 303500.00 | 478800.00 | 658900.00 | 848000.00 | 3033.35 | 4.12 |
| journal_sync_4096_bytes | 1000 | 338999.00 | 315600.00 | 474900.00 | 715600.00 | 836900.00 | 2949.86 | 5.51 |
| journal_scan_2020_records | 40 | 10161867.50 | 9994700.00 | 11617800.00 | 12257500.00 | 12257500.00 | 98.41 | 1.59 |

windows-msvc passed 562 Rust tests, 2 ignored.

## linux-wsl

| Stage | Samples per run | Mean ns | p50 ns | p95 ns | p99 ns | p99.9 ns | Ops/s | Mean CV % |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| action_msgpack | 2000 | 249.43 | 245.00 | 279.00 | 304.00 | 541.00 | 4009100.66 | 34.59 |
| action_hash_and_eip712 | 2000 | 4608.56 | 4451.00 | 5918.00 | 7771.00 | 17629.00 | 216987.31 | 36.34 |
| sign_and_encode_json | 2000 | 45244.07 | 45187.00 | 54968.00 | 69543.00 | 159963.00 | 22102.34 | 29.49 |
| response_decode | 2000 | 255.40 | 247.00 | 285.00 | 287.00 | 340.00 | 3915465.11 | 43.93 |
| journal_sync_128_bytes | 1000 | 1391830.92 | 1276948.00 | 1781530.00 | 3978797.00 | 9431498.00 | 718.48 | 22.25 |
| journal_sync_4096_bytes | 1000 | 1709503.27 | 1546859.00 | 2450340.00 | 5116849.00 | 9710342.00 | 584.97 | 30.51 |
| journal_scan_2020_records | 40 | 5697290.30 | 5622697.00 | 6420812.00 | 7377059.00 | 7377059.00 | 175.52 | 38.14 |

linux-wsl passed 562 Rust tests, 2 ignored.

Execution transcript SHA-256 611c2d202b591ace2edcd513468d0be239016496c53c118c1eb048a4413df5db.
