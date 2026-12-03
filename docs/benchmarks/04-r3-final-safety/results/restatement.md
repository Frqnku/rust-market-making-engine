# Lot 04-R3 restatement (cold path)

Median across independent processes of each run's median; range of run medians. Sizes above 262,144 executions run with an explicitly larger budget (`budget,explicit` lines of the raw output); the default budget refuses them.

| Phase | Executions | Runs x repetitions | Median ms | Range ms | ns per execution | Max ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| qualification | 1,000 | 5 x 50 | 0.136 | 0.113–0.226 | 136.3 | 0.374 |
| qualification | 10,000 | 5 x 20 | 1.177 | 1.091–1.340 | 117.7 | 1.784 |
| qualification | 100,000 | 5 x 7 | 8.256 | 6.914–13.310 | 82.6 | 17.207 |
| qualification | 1,000,000 | 5 x 3 | 73.912 | 69.246–106.454 | 73.9 | 112.992 |
| restatement | 1,000 | 5 x 50 | 1.902 | 1.742–2.312 | 1902.2 | 3.514 |
| restatement | 10,000 | 5 x 20 | 3.573 | 3.506–3.689 | 357.3 | 4.514 |
| restatement | 100,000 | 5 x 7 | 21.732 | 19.882–26.506 | 217.3 | 35.286 |
| restatement | 1,000,000 | 5 x 3 | 214.337 | 210.625–321.503 | 214.3 | 334.990 |

# Lot 04-R3 constant-cost recovery operations

Each process times batches of 1,000 calls; percentiles are over the per-call means of the batches, then the median across processes (one per run and restatement size).

| Operation | Evidence size | Processes | p50 ns | p95 ns | p99 ns | p99.9 ns | max ns (worst) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| authorization | 0 | 20 | 8 | 8 | 12 | 33 | 903 |
| begin_recovery | 0 | 20 | 3 | 4 | 4 | 13 | 384 |
| budget_admission | 1,000 | 20 | 12 | 14 | 20 | 64 | 716 |
| oversized_refusal | 300,000 | 20 | 32 | 36 | 44 | 60 | 210 |
| oversized_refusal | 3,000,000 | 20 | 33 | 37 | 45 | 86 | 3219 |
