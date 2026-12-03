# Lot 04-R3 restatement (cold path)

Median across independent processes of each run's median; range of run medians. Sizes above 262,144 executions run with an explicitly larger budget (`budget,explicit` lines of the raw output); the default budget refuses them.

| Phase | Executions | Runs x repetitions | Median ms | Range ms | ns per execution | Max ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| qualification | 1,000 | 5 x 50 | 0.181 | 0.150–0.223 | 180.8 | 0.643 |
| qualification | 10,000 | 5 x 20 | 1.736 | 1.520–2.318 | 173.6 | 3.708 |
| qualification | 100,000 | 5 x 7 | 9.610 | 8.123–14.924 | 96.1 | 17.229 |
| qualification | 1,000,000 | 5 x 3 | 101.185 | 76.112–115.234 | 101.2 | 133.506 |
| restatement | 1,000 | 5 x 50 | 2.767 | 2.334–3.215 | 2767.1 | 7.285 |
| restatement | 10,000 | 5 x 20 | 4.558 | 4.509–6.897 | 455.8 | 9.023 |
| restatement | 100,000 | 5 x 7 | 27.090 | 23.282–32.279 | 270.9 | 40.480 |
| restatement | 1,000,000 | 5 x 3 | 293.677 | 248.552–374.372 | 293.7 | 571.121 |

# Lot 04-R3 constant-cost recovery operations

Each process times batches of 1,000 calls; percentiles are over the per-call means of the batches, then the median across processes (one per run and restatement size).

| Operation | Evidence size | Processes | p50 ns | p95 ns | p99 ns | p99.9 ns | max ns (worst) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| authorization | 0 | 20 | 12 | 13 | 24 | 55 | 8811 |
| begin_recovery | 0 | 20 | 4 | 5 | 7 | 27 | 291 |
| budget_admission | 1,000 | 20 | 16 | 20 | 36 | 86 | 3402 |
| oversized_refusal | 300,000 | 20 | 40 | 52 | 80 | 104 | 321 |
| oversized_refusal | 3,000,000 | 20 | 44 | 54 | 82 | 124 | 519 |
