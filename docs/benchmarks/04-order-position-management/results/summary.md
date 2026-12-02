# Lot 04 order and position benchmark summary (5 runs)

Nanoseconds per operation. Percentiles: individually timed samples, timer cost
included (see the `timer` row); median across runs. Mean: one timer over batches
of 64, median across runs, with the range of run means. Throughput from the
median mean. Occupancy: retained orders out of 4,096 (low 64, half 2,048,
ninety 3,686, near_full 4,032 rising to 4,096 within a batch).

| Operation | Occupancy | Identifiers | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| timer | - | - | 16 | 17 | 18 | 27 | 0.24 (0.23–0.26) | 4166.67 | 4.2 % |
| client_id_generation | - | sequential | 16 | 17 | 19 | 28 | 0.96 (0.84–1.86) | 1041.67 | 33.5 % |
| position_increase | - | - | 30 | 31 | 32 | 43 | 14.77 (13.25–15.87) | 67.70 | 7.0 % |
| position_reduction | - | - | 38 | 40 | 44 | 50 | 18.52 (16.30–21.02) | 54.00 | 10.6 % |
| position_reduction_wide | - | - | 223 | 253 | 280 | 475 | 217.42 (192.55–274.86) | 4.60 | 12.7 % |
| position_flip | - | - | 37 | 40 | 45 | 55 | 19.90 (18.08–59.22) | 50.25 | 58.9 % |
| lookup_client_id | low | sequential | 37 | 41 | 45 | 55 | 5.80 (5.30–18.44) | 172.41 | 60.8 % |
| lookup_client_id | low | random | 35 | 39 | 43 | 57 | 5.65 (5.05–8.40) | 176.99 | 20.1 % |
| lookup_client_id | low | colliding | 41 | 46 | 50 | 57 | 6.47 (5.29–7.58) | 154.56 | 11.3 % |
| lookup_client_id | half | sequential | 34 | 42 | 46 | 49 | 5.37 (4.81–5.63) | 186.22 | 6.3 % |
| lookup_client_id | half | random | 33 | 41 | 45 | 50 | 5.01 (4.71–6.14) | 199.60 | 9.7 % |
| lookup_client_id | half | colliding | 33 | 41 | 46 | 57 | 5.32 (4.78–5.86) | 187.97 | 6.9 % |
| lookup_client_id | ninety | sequential | 36 | 47 | 53 | 60 | 6.13 (5.41–6.93) | 163.13 | 8.9 % |
| lookup_client_id | ninety | random | 33 | 44 | 50 | 55 | 5.35 (5.22–6.25) | 186.92 | 6.8 % |
| lookup_client_id | ninety | colliding | 36 | 46 | 53 | 65 | 5.75 (5.27–7.84) | 173.91 | 14.8 % |
| lookup_client_id | near_full | sequential | 38 | 48 | 62 | 69 | 6.72 (5.72–11.07) | 148.81 | 26.5 % |
| lookup_client_id | near_full | random | 35 | 44 | 56 | 138 | 6.18 (5.98–7.05) | 161.81 | 6.0 % |
| lookup_client_id | near_full | colliding | 33 | 41 | 54 | 58 | 6.25 (5.56–6.95) | 160.00 | 8.9 % |
| lookup_exchange_id | low | sequential | 31 | 34 | 36 | 44 | 3.91 (3.48–5.97) | 255.75 | 20.9 % |
| lookup_exchange_id | low | random | 33 | 36 | 38 | 45 | 4.01 (3.40–5.31) | 249.38 | 17.6 % |
| lookup_exchange_id | low | colliding | 50 | 70 | 77 | 90 | 24.27 (22.48–38.06) | 41.20 | 21.7 % |
| lookup_exchange_id | half | sequential | 28 | 36 | 40 | 49 | 3.74 (3.27–3.95) | 267.38 | 6.4 % |
| lookup_exchange_id | half | random | 29 | 37 | 44 | 48 | 3.56 (3.16–3.70) | 280.90 | 6.6 % |
| lookup_exchange_id | half | colliding | 536 | 1005 | 1047 | 1668 | 499.93 (460.38–525.38) | 2.00 | 4.2 % |
| lookup_exchange_id | ninety | sequential | 32 | 36 | 48 | 54 | 4.00 (3.66–5.17) | 250.00 | 12.3 % |
| lookup_exchange_id | ninety | random | 27 | 36 | 41 | 56 | 3.66 (3.34–4.46) | 273.22 | 11.8 % |
| lookup_exchange_id | ninety | colliding | 966 | 1963 | 2231 | 7392 | 930.04 (903.72–1047.72) | 1.08 | 5.6 % |
| lookup_exchange_id | near_full | sequential | 33 | 42 | 54 | 59 | 4.28 (3.76–4.56) | 233.64 | 7.7 % |
| lookup_exchange_id | near_full | random | 32 | 40 | 42 | 55 | 4.21 (3.77–4.32) | 237.53 | 4.6 % |
| lookup_exchange_id | near_full | colliding | 1175 | 2257 | 2643 | 8270 | 1184.48 (1147.53–1234.30) | 0.84 | 2.7 % |
| registration | low | sequential | 49 | 66 | 78 | 151 | 34.47 (30.27–40.42) | 29.01 | 10.5 % |
| registration | half | sequential | 47 | 75 | 95 | 158 | 37.53 (35.80–42.24) | 26.65 | 5.7 % |
| registration | ninety | sequential | 55 | 79 | 99 | 191 | 38.81 (35.47–41.59) | 25.77 | 5.5 % |
| registration | near_full | sequential | 53 | 73 | 90 | 147 | 39.58 (38.86–46.04) | 25.27 | 6.6 % |
| slot_reuse_cycle | low | sequential | 165 | 231 | 283 | 463 | 133.44 (120.64–177.16) | 7.49 | 14.0 % |
| slot_reuse_cycle | half | sequential | 176 | 257 | 311 | 412 | 153.67 (148.20–177.69) | 6.51 | 8.1 % |
| slot_reuse_cycle | ninety | sequential | 183 | 263 | 322 | 426 | 160.05 (153.31–199.72) | 6.25 | 11.6 % |
| slot_reuse_cycle | near_full | sequential | 184 | 264 | 313 | 410 | 155.13 (151.65–173.14) | 6.45 | 5.0 % |
| acknowledgement | low | sequential | 84 | 106 | 143 | 258 | 59.91 (56.01–76.98) | 16.69 | 11.5 % |
| acknowledgement | half | sequential | 92 | 127 | 160 | 259 | 69.39 (67.08–92.43) | 14.41 | 13.1 % |
| acknowledgement | ninety | sequential | 105 | 147 | 182 | 270 | 85.83 (82.18–98.31) | 11.65 | 7.1 % |
| acknowledgement | near_full | sequential | 109 | 146 | 179 | 277 | 89.88 (82.54–100.89) | 11.13 | 6.7 % |
| partial_fill | low | sequential | 196 | 281 | 400 | 616 | 175.23 (168.21–196.99) | 5.71 | 6.1 % |
| partial_fill | half | sequential | 198 | 283 | 353 | 544 | 183.70 (163.31–203.03) | 5.44 | 7.8 % |
| partial_fill | ninety | sequential | 211 | 298 | 367 | 673 | 193.23 (173.49–216.52) | 5.18 | 7.2 % |
| partial_fill | near_full | sequential | 226 | 321 | 394 | 619 | 187.06 (174.10–204.41) | 5.35 | 5.5 % |
| complete_fill | low | sequential | 327 | 440 | 518 | 1181 | 322.89 (292.92–346.43) | 3.10 | 5.5 % |
| complete_fill | half | sequential | 349 | 474 | 552 | 785 | 346.83 (316.59–407.51) | 2.88 | 9.0 % |
| complete_fill | ninety | sequential | 362 | 483 | 569 | 1185 | 352.90 (330.80–446.03) | 2.83 | 11.0 % |
| complete_fill | near_full | sequential | 348 | 477 | 562 | 1047 | 355.66 (322.80–384.38) | 2.81 | 6.4 % |
| duplicate_fill | low | sequential | 40 | 41 | 43 | 51 | 14.41 (12.46–18.24) | 69.40 | 14.2 % |
| duplicate_fill | half | sequential | 41 | 42 | 46 | 59 | 15.52 (12.10–16.66) | 64.43 | 10.7 % |
| duplicate_fill | ninety | sequential | 36 | 38 | 39 | 47 | 12.97 (12.37–16.91) | 77.10 | 12.8 % |
| duplicate_fill | near_full | sequential | 40 | 41 | 42 | 43 | 14.50 (12.27–16.89) | 68.97 | 10.2 % |
| cancellation | low | sequential | 191 | 261 | 309 | 435 | 193.11 (165.83–215.46) | 5.18 | 8.6 % |
| cancellation | half | sequential | 222 | 315 | 372 | 532 | 214.63 (186.21–274.55) | 4.66 | 13.5 % |
| cancellation | ninety | sequential | 246 | 334 | 390 | 559 | 256.92 (231.37–321.35) | 3.89 | 11.5 % |
| cancellation | near_full | sequential | 251 | 356 | 414 | 523 | 270.59 (250.41–323.08) | 3.70 | 8.8 % |
| amendment | low | sequential | 103 | 112 | 132 | 188 | 75.56 (65.28–92.49) | 13.23 | 12.0 % |
| amendment | half | sequential | 106 | 127 | 162 | 225 | 76.68 (69.73–89.25) | 13.04 | 8.7 % |
| amendment | ninety | sequential | 114 | 143 | 173 | 252 | 83.28 (80.99–105.73) | 12.01 | 11.7 % |
| amendment | near_full | sequential | 104 | 136 | 165 | 218 | 96.65 (83.60–113.82) | 10.35 | 10.1 % |
| exposure_query | low | sequential | 18 | 19 | 19 | 19 | 1.24 (1.14–1.46) | 806.45 | 8.6 % |
| exposure_query | half | sequential | 17 | 18 | 18 | 19 | 1.24 (1.11–1.50) | 806.45 | 10.7 % |
| exposure_query | ninety | sequential | 18 | 20 | 23 | 24 | 1.54 (1.29–2.91) | 649.35 | 34.9 % |
| exposure_query | near_full | sequential | 19 | 20 | 21 | 21 | 1.30 (1.21–1.37) | 769.23 | 5.4 % |
| reconciliation_fault | low | sequential | 48 | 55 | 62 | 81 | 26.58 (24.27–28.86) | 37.62 | 6.1 % |
| reconciliation_fault | half | sequential | 50 | 57 | 64 | 91 | 29.61 (25.73–30.89) | 33.77 | 6.9 % |
| reconciliation_fault | ninety | sequential | 57 | 64 | 79 | 137 | 32.90 (31.37–35.66) | 30.40 | 4.7 % |
| reconciliation_fault | near_full | sequential | 55 | 65 | 79 | 151 | 30.53 (29.08–33.04) | 32.75 | 4.3 % |

## Venue identifier index probe lengths (run 1)

| Occupancy | Identifiers | Keys | Max probes | Mean probes |
| --- | --- | ---: | ---: | ---: |
| low | sequential | 64 | 1 | 1.00 |
| low | random | 64 | 1 | 1.00 |
| low | colliding | 64 | 63 | 31.20 |
| half | sequential | 2048 | 6 | 1.18 |
| half | random | 2048 | 6 | 1.16 |
| half | colliding | 2048 | 2047 | 1023.03 |
| ninety | sequential | 3686 | 18 | 1.40 |
| ninety | random | 3686 | 12 | 1.41 |
| ninety | colliding | 3686 | 3685 | 1842.02 |
| near_full | sequential | 4032 | 21 | 1.48 |
| near_full | random | 4032 | 19 | 1.49 |
| near_full | colliding | 4032 | 4031 | 2015.01 |
