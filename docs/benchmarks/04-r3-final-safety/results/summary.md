# Lot 04 order and position benchmark summary (5 runs)

Nanoseconds per operation. Percentiles: individually timed samples, timer cost
included (see the `timer` row); median across runs. Mean: one timer over batches
of 64, median across runs, with the range of run means. Throughput from the
median mean. Occupancy: retained orders out of 4,096 (low 64, half 2,048,
ninety 3,686, near_full 4,032 rising to 4,096 within a batch).

| Operation | Occupancy | Identifiers | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| timer | - | - | 19 | 19 | 22 | 33 | 0.31 (0.23–0.65) | 3225.81 | 41.0 % |
| client_id_generation | - | sequential | 19 | 20 | 20 | 28 | 1.03 (0.83–4.21) | 970.87 | 77.4 % |
| position_increase | - | - | 34 | 35 | 36 | 44 | 16.48 (13.39–47.69) | 60.68 | 55.6 % |
| position_reduction | - | - | 43 | 45 | 45 | 51 | 21.26 (16.96–50.59) | 47.04 | 45.9 % |
| position_reduction_wide | - | - | 253 | 280 | 287 | 627 | 237.04 (198.46–466.21) | 4.22 | 34.9 % |
| position_flip | - | - | 45 | 47 | 51 | 61 | 22.32 (20.13–45.25) | 44.80 | 36.6 % |
| lookup_client_id | low | sequential | 39 | 43 | 47 | 51 | 6.50 (5.29–15.87) | 153.85 | 46.5 % |
| lookup_client_id | low | random | 38 | 41 | 45 | 47 | 6.33 (5.32–15.09) | 157.98 | 45.5 % |
| lookup_client_id | low | colliding | 45 | 50 | 55 | 58 | 7.55 (6.00–15.03) | 132.45 | 36.3 % |
| lookup_client_id | half | sequential | 37 | 46 | 50 | 93 | 5.99 (4.62–14.16) | 166.94 | 45.6 % |
| lookup_client_id | half | random | 33 | 41 | 44 | 52 | 5.50 (5.16–13.86) | 181.82 | 45.2 % |
| lookup_client_id | half | colliding | 34 | 43 | 57 | 94 | 5.64 (4.90–13.80) | 177.30 | 45.6 % |
| lookup_client_id | ninety | sequential | 38 | 48 | 57 | 70 | 6.24 (5.38–7.42) | 160.26 | 13.0 % |
| lookup_client_id | ninety | random | 34 | 43 | 48 | 53 | 5.35 (5.17–6.57) | 186.92 | 11.1 % |
| lookup_client_id | ninety | colliding | 37 | 46 | 52 | 97 | 6.05 (5.23–6.47) | 165.29 | 7.4 % |
| lookup_client_id | near_full | sequential | 34 | 42 | 52 | 61 | 5.82 (5.69–7.31) | 171.82 | 9.9 % |
| lookup_client_id | near_full | random | 34 | 42 | 55 | 59 | 6.15 (5.17–7.11) | 162.60 | 10.5 % |
| lookup_client_id | near_full | colliding | 35 | 44 | 54 | 66 | 6.49 (5.95–7.08) | 154.08 | 6.3 % |
| lookup_exchange_id | low | sequential | 33 | 36 | 38 | 98 | 4.30 (3.42–10.14) | 232.56 | 45.9 % |
| lookup_exchange_id | low | random | 33 | 37 | 40 | 51 | 4.17 (3.49–9.89) | 239.81 | 44.6 % |
| lookup_exchange_id | low | colliding | 59 | 79 | 85 | 102 | 28.97 (22.85–56.48) | 34.52 | 36.7 % |
| lookup_exchange_id | half | sequential | 31 | 38 | 41 | 51 | 3.79 (3.17–9.26) | 263.85 | 45.5 % |
| lookup_exchange_id | half | random | 30 | 37 | 47 | 83 | 4.74 (3.65–9.54) | 210.97 | 40.6 % |
| lookup_exchange_id | half | colliding | 530 | 974 | 1090 | 2442 | 484.15 (432.88–1275.83) | 2.07 | 48.4 % |
| lookup_exchange_id | ninety | sequential | 31 | 36 | 48 | 64 | 4.47 (3.55–4.74) | 223.71 | 10.6 % |
| lookup_exchange_id | ninety | random | 28 | 34 | 41 | 54 | 3.49 (3.33–4.47) | 286.53 | 12.1 % |
| lookup_exchange_id | ninety | colliding | 892 | 1786 | 1997 | 9477 | 924.32 (877.57–1169.61) | 1.08 | 10.6 % |
| lookup_exchange_id | near_full | sequential | 28 | 35 | 43 | 50 | 3.86 (3.54–4.78) | 259.07 | 10.5 % |
| lookup_exchange_id | near_full | random | 31 | 39 | 41 | 51 | 4.43 (3.43–4.51) | 225.73 | 10.0 % |
| lookup_exchange_id | near_full | colliding | 1134 | 2419 | 2645 | 7642 | 1241.55 (1171.05–1366.10) | 0.81 | 5.7 % |
| registration | low | sequential | 81 | 93 | 126 | 181 | 41.78 (33.03–95.87) | 23.93 | 45.4 % |
| registration | half | sequential | 73 | 99 | 115 | 159 | 50.90 (46.72–112.39) | 19.65 | 40.3 % |
| registration | ninety | sequential | 78 | 103 | 124 | 205 | 58.31 (52.49–68.33) | 17.15 | 9.6 % |
| registration | near_full | sequential | 72 | 91 | 105 | 150 | 55.77 (51.18–58.57) | 17.93 | 5.3 % |
| slot_reuse_cycle | low | sequential | 192 | 265 | 328 | 608 | 154.19 (139.89–353.61) | 6.49 | 41.4 % |
| slot_reuse_cycle | half | sequential | 196 | 279 | 347 | 635 | 183.30 (147.08–425.89) | 5.46 | 48.1 % |
| slot_reuse_cycle | ninety | sequential | 210 | 297 | 355 | 457 | 212.10 (169.43–235.94) | 4.71 | 11.3 % |
| slot_reuse_cycle | near_full | sequential | 207 | 281 | 328 | 471 | 195.00 (172.15–264.01) | 5.13 | 16.2 % |
| acknowledgement | low | sequential | 109 | 134 | 155 | 254 | 67.86 (60.26–162.31) | 14.74 | 43.6 % |
| acknowledgement | half | sequential | 106 | 153 | 192 | 339 | 79.38 (68.53–186.89) | 12.60 | 45.5 % |
| acknowledgement | ninety | sequential | 130 | 188 | 222 | 340 | 92.74 (81.74–108.88) | 10.78 | 10.3 % |
| acknowledgement | near_full | sequential | 132 | 184 | 214 | 310 | 104.25 (97.13–119.25) | 9.59 | 6.8 % |
| partial_fill | low | sequential | 217 | 310 | 401 | 663 | 182.49 (171.30–434.64) | 5.48 | 42.5 % |
| partial_fill | half | sequential | 221 | 312 | 382 | 678 | 175.31 (167.68–449.93) | 5.70 | 45.8 % |
| partial_fill | ninety | sequential | 218 | 313 | 389 | 623 | 205.99 (190.73–265.80) | 4.85 | 12.1 % |
| partial_fill | near_full | sequential | 249 | 353 | 438 | 709 | 216.03 (194.21–488.77) | 4.63 | 41.8 % |
| complete_fill | low | sequential | 321 | 451 | 549 | 1101 | 337.33 (285.57–731.71) | 2.96 | 40.5 % |
| complete_fill | half | sequential | 368 | 494 | 593 | 1381 | 327.68 (306.13–796.05) | 3.05 | 42.4 % |
| complete_fill | ninety | sequential | 353 | 468 | 547 | 1431 | 375.91 (343.76–602.91) | 2.66 | 23.6 % |
| complete_fill | near_full | sequential | 416 | 558 | 661 | 1665 | 402.75 (339.79–889.20) | 2.48 | 42.4 % |
| duplicate_fill | low | sequential | 42 | 44 | 44 | 53 | 15.48 (12.27–37.76) | 64.60 | 48.4 % |
| duplicate_fill | half | sequential | 43 | 45 | 46 | 109 | 15.81 (13.36–35.04) | 63.25 | 40.0 % |
| duplicate_fill | ninety | sequential | 42 | 44 | 45 | 54 | 14.79 (12.94–42.30) | 67.61 | 55.9 % |
| duplicate_fill | near_full | sequential | 39 | 41 | 42 | 76 | 14.34 (13.54–34.77) | 69.74 | 41.8 % |
| cancellation | low | sequential | 311 | 420 | 582 | 1023 | 316.72 (284.11–711.48) | 3.16 | 41.5 % |
| cancellation | half | sequential | 344 | 471 | 558 | 1145 | 329.99 (311.61–790.76) | 3.03 | 43.2 % |
| cancellation | ninety | sequential | 353 | 487 | 577 | 1224 | 359.80 (353.32–454.84) | 2.78 | 10.4 % |
| cancellation | near_full | sequential | 429 | 581 | 676 | 1233 | 366.04 (350.48–966.67) | 2.73 | 47.0 % |
| amendment | low | sequential | 206 | 292 | 362 | 599 | 166.34 (161.67–419.21) | 6.01 | 42.5 % |
| amendment | half | sequential | 188 | 263 | 312 | 426 | 176.91 (172.89–437.48) | 5.65 | 45.1 % |
| amendment | ninety | sequential | 194 | 268 | 321 | 483 | 207.27 (191.85–231.57) | 4.82 | 6.4 % |
| amendment | near_full | sequential | 202 | 280 | 331 | 528 | 197.70 (182.98–504.58) | 5.06 | 48.8 % |
| duplicate_request_answer | low | sequential | 48 | 59 | 85 | 135 | 33.50 (31.78–83.17) | 29.85 | 43.8 % |
| duplicate_request_answer | half | sequential | 52 | 84 | 106 | 143 | 40.10 (39.44–76.21) | 24.94 | 29.5 % |
| duplicate_request_answer | ninety | sequential | 55 | 85 | 109 | 159 | 50.76 (49.77–54.30) | 19.70 | 3.1 % |
| duplicate_request_answer | near_full | sequential | 56 | 82 | 101 | 140 | 56.02 (49.39–125.27) | 17.85 | 38.9 % |
| exposure_query | low | sequential | 20 | 21 | 21 | 22 | 1.35 (1.14–3.33) | 740.74 | 47.6 % |
| exposure_query | half | sequential | 18 | 19 | 19 | 20 | 1.28 (1.04–1.50) | 781.25 | 13.7 % |
| exposure_query | ninety | sequential | 18 | 20 | 20 | 20 | 1.32 (1.08–1.53) | 757.58 | 11.5 % |
| exposure_query | near_full | sequential | 19 | 20 | 20 | 30 | 1.35 (1.16–3.15) | 740.74 | 42.4 % |
| reconciliation_fault | low | sequential | 48 | 54 | 62 | 127 | 27.85 (24.12–65.03) | 35.91 | 45.0 % |
| reconciliation_fault | half | sequential | 48 | 56 | 73 | 112 | 28.39 (22.95–30.50) | 35.22 | 9.8 % |
| reconciliation_fault | ninety | sequential | 49 | 60 | 77 | 163 | 27.97 (26.34–30.25) | 35.75 | 4.7 % |
| reconciliation_fault | near_full | sequential | 51 | 70 | 88 | 192 | 29.33 (27.79–66.10) | 34.09 | 39.7 % |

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
