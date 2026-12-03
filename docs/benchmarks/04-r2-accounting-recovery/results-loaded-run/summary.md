# Lot 04 order and position benchmark summary (5 runs)

Nanoseconds per operation. Percentiles: individually timed samples, timer cost
included (see the `timer` row); median across runs. Mean: one timer over batches
of 64, median across runs, with the range of run means. Throughput from the
median mean. Occupancy: retained orders out of 4,096 (low 64, half 2,048,
ninety 3,686, near_full 4,032 rising to 4,096 within a batch).

| Operation | Occupancy | Identifiers | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| timer | - | - | 19 | 20 | 21 | 29 | 0.30 (0.26–0.33) | 3333.33 | 7.9 % |
| client_id_generation | - | sequential | 20 | 21 | 26 | 40 | 1.19 (0.95–1.24) | 840.34 | 9.0 % |
| position_increase | - | - | 34 | 36 | 40 | 42 | 15.84 (14.58–19.28) | 63.13 | 11.0 % |
| position_reduction | - | - | 43 | 45 | 48 | 54 | 21.27 (17.51–54.73) | 47.01 | 50.6 % |
| position_reduction_wide | - | - | 227 | 246 | 327 | 508 | 210.22 (178.35–324.68) | 4.76 | 25.4 % |
| position_flip | - | - | 52 | 58 | 64 | 96 | 26.90 (17.34–37.40) | 37.17 | 27.2 % |
| lookup_client_id | low | sequential | 55 | 60 | 64 | 76 | 8.86 (5.48–10.79) | 112.87 | 24.8 % |
| lookup_client_id | low | random | 47 | 51 | 55 | 66 | 7.67 (5.19–11.15) | 130.38 | 28.0 % |
| lookup_client_id | low | colliding | 39 | 43 | 48 | 57 | 6.56 (5.64–8.84) | 152.44 | 15.8 % |
| lookup_client_id | half | sequential | 32 | 41 | 43 | 75 | 5.33 (5.01–7.29) | 187.62 | 14.9 % |
| lookup_client_id | half | random | 33 | 43 | 45 | 49 | 5.51 (5.47–6.31) | 181.49 | 5.8 % |
| lookup_client_id | half | colliding | 33 | 42 | 45 | 71 | 5.45 (4.76–6.23) | 183.49 | 8.7 % |
| lookup_client_id | ninety | sequential | 36 | 51 | 59 | 116 | 6.19 (5.78–9.41) | 161.55 | 19.3 % |
| lookup_client_id | ninety | random | 34 | 44 | 53 | 94 | 5.97 (5.30–6.99) | 167.50 | 10.2 % |
| lookup_client_id | ninety | colliding | 42 | 54 | 72 | 169 | 6.74 (5.41–7.60) | 148.37 | 12.9 % |
| lookup_client_id | near_full | sequential | 34 | 45 | 57 | 79 | 6.26 (5.60–8.31) | 159.74 | 14.8 % |
| lookup_client_id | near_full | random | 30 | 39 | 48 | 53 | 5.54 (5.03–6.76) | 180.51 | 10.4 % |
| lookup_client_id | near_full | colliding | 34 | 43 | 55 | 59 | 6.38 (5.45–6.46) | 156.74 | 6.1 % |
| lookup_exchange_id | low | sequential | 44 | 48 | 51 | 61 | 5.54 (3.63–6.81) | 180.51 | 20.5 % |
| lookup_exchange_id | low | random | 38 | 41 | 44 | 141 | 4.43 (3.47–6.65) | 225.73 | 24.7 % |
| lookup_exchange_id | low | colliding | 46 | 64 | 72 | 81 | 23.10 (21.64–32.38) | 43.29 | 15.9 % |
| lookup_exchange_id | half | sequential | 27 | 34 | 37 | 41 | 3.66 (3.47–6.79) | 273.22 | 30.3 % |
| lookup_exchange_id | half | random | 29 | 37 | 47 | 59 | 3.78 (3.76–4.06) | 264.55 | 3.0 % |
| lookup_exchange_id | half | colliding | 528 | 998 | 1104 | 2417 | 502.57 (472.93–601.22) | 1.99 | 9.2 % |
| lookup_exchange_id | ninety | sequential | 31 | 36 | 47 | 64 | 3.92 (3.77–4.57) | 255.10 | 7.2 % |
| lookup_exchange_id | ninety | random | 29 | 36 | 44 | 82 | 3.74 (3.54–4.87) | 267.38 | 13.5 % |
| lookup_exchange_id | ninety | colliding | 956 | 2053 | 2462 | 8787 | 1053.65 (948.11–1090.21) | 0.95 | 5.3 % |
| lookup_exchange_id | near_full | sequential | 28 | 36 | 46 | 52 | 3.78 (3.55–5.13) | 264.55 | 14.0 % |
| lookup_exchange_id | near_full | random | 27 | 34 | 36 | 43 | 3.82 (3.32–5.63) | 261.78 | 19.8 % |
| lookup_exchange_id | near_full | colliding | 1178 | 2263 | 2723 | 8800 | 1160.89 (1121.67–1172.15) | 0.86 | 1.9 % |
| registration | low | sequential | 60 | 72 | 79 | 128 | 37.21 (35.02–45.08) | 26.87 | 9.0 % |
| registration | half | sequential | 69 | 94 | 111 | 180 | 46.47 (43.99–47.53) | 21.52 | 3.1 % |
| registration | ninety | sequential | 83 | 110 | 133 | 201 | 55.89 (52.09–69.12) | 17.89 | 10.4 % |
| registration | near_full | sequential | 81 | 100 | 114 | 162 | 62.17 (48.16–69.54) | 16.08 | 11.9 % |
| slot_reuse_cycle | low | sequential | 177 | 240 | 289 | 385 | 168.10 (143.46–207.17) | 5.95 | 12.8 % |
| slot_reuse_cycle | half | sequential | 186 | 257 | 304 | 573 | 165.16 (147.42–179.86) | 6.05 | 6.6 % |
| slot_reuse_cycle | ninety | sequential | 214 | 313 | 383 | 519 | 199.66 (162.42–263.84) | 5.01 | 16.1 % |
| slot_reuse_cycle | near_full | sequential | 213 | 299 | 397 | 731 | 183.93 (173.36–188.34) | 5.44 | 3.3 % |
| acknowledgement | low | sequential | 103 | 133 | 154 | 309 | 68.69 (62.70–89.50) | 14.56 | 12.7 % |
| acknowledgement | half | sequential | 101 | 144 | 187 | 281 | 81.55 (69.89–83.93) | 12.26 | 7.3 % |
| acknowledgement | ninety | sequential | 111 | 165 | 218 | 411 | 96.19 (83.92–115.32) | 10.40 | 11.3 % |
| acknowledgement | near_full | sequential | 110 | 161 | 197 | 312 | 95.22 (86.00–120.32) | 10.50 | 11.6 % |
| partial_fill | low | sequential | 206 | 305 | 394 | 747 | 185.64 (172.58–191.64) | 5.39 | 4.2 % |
| partial_fill | half | sequential | 203 | 304 | 397 | 693 | 189.49 (185.03–222.01) | 5.28 | 7.5 % |
| partial_fill | ninety | sequential | 222 | 317 | 417 | 734 | 197.71 (185.49–284.92) | 5.06 | 17.2 % |
| partial_fill | near_full | sequential | 217 | 323 | 433 | 855 | 187.51 (183.96–210.47) | 5.33 | 5.6 % |
| complete_fill | low | sequential | 338 | 449 | 532 | 1202 | 319.57 (287.78–393.69) | 3.13 | 11.6 % |
| complete_fill | half | sequential | 371 | 508 | 640 | 1329 | 347.06 (317.32–399.86) | 2.88 | 7.7 % |
| complete_fill | ninety | sequential | 368 | 510 | 687 | 1602 | 372.74 (360.78–566.90) | 2.68 | 19.6 % |
| complete_fill | near_full | sequential | 375 | 514 | 614 | 1591 | 374.70 (369.13–453.88) | 2.67 | 8.1 % |
| duplicate_fill | low | sequential | 41 | 43 | 44 | 55 | 14.20 (12.42–16.16) | 70.42 | 9.5 % |
| duplicate_fill | half | sequential | 39 | 44 | 45 | 55 | 14.53 (13.42–17.45) | 68.82 | 9.0 % |
| duplicate_fill | ninety | sequential | 44 | 47 | 51 | 65 | 15.67 (14.37–17.51) | 63.82 | 8.2 % |
| duplicate_fill | near_full | sequential | 40 | 43 | 47 | 62 | 15.12 (13.36–16.28) | 66.14 | 7.1 % |
| cancellation | low | sequential | 297 | 436 | 504 | 1139 | 300.56 (267.10–362.69) | 3.33 | 10.4 % |
| cancellation | half | sequential | 315 | 436 | 513 | 1260 | 344.20 (309.67–376.60) | 2.91 | 6.7 % |
| cancellation | ninety | sequential | 342 | 458 | 530 | 1342 | 350.84 (338.71–507.81) | 2.85 | 16.9 % |
| cancellation | near_full | sequential | 358 | 483 | 568 | 1758 | 393.15 (367.99–400.17) | 2.54 | 2.9 % |
| amendment | low | sequential | 186 | 253 | 318 | 506 | 168.30 (160.70–206.80) | 5.94 | 9.8 % |
| amendment | half | sequential | 193 | 280 | 339 | 571 | 185.04 (169.24–214.03) | 5.40 | 8.7 % |
| amendment | ninety | sequential | 195 | 281 | 335 | 504 | 188.72 (177.01–209.13) | 5.30 | 5.8 % |
| amendment | near_full | sequential | 194 | 275 | 331 | 538 | 201.28 (197.18–212.70) | 4.97 | 2.6 % |
| duplicate_request_answer | low | sequential | 43 | 55 | 82 | 116 | 33.34 (32.64–33.75) | 29.99 | 1.3 % |
| duplicate_request_answer | half | sequential | 48 | 81 | 101 | 138 | 42.59 (42.00–47.20) | 23.48 | 5.1 % |
| duplicate_request_answer | ninety | sequential | 54 | 87 | 110 | 149 | 48.15 (45.68–65.22) | 20.77 | 13.7 % |
| duplicate_request_answer | near_full | sequential | 52 | 78 | 94 | 129 | 53.00 (51.82–66.39) | 18.87 | 9.9 % |
| exposure_query | low | sequential | 17 | 18 | 19 | 19 | 1.29 (1.05–1.42) | 775.19 | 10.5 % |
| exposure_query | half | sequential | 19 | 20 | 21 | 48 | 1.36 (1.31–1.80) | 735.29 | 12.9 % |
| exposure_query | ninety | sequential | 18 | 19 | 21 | 21 | 1.42 (1.24–1.63) | 704.23 | 11.3 % |
| exposure_query | near_full | sequential | 19 | 20 | 21 | 21 | 1.38 (1.32–1.39) | 724.64 | 1.9 % |
| reconciliation_fault | low | sequential | 47 | 51 | 58 | 115 | 25.36 (23.33–33.76) | 39.43 | 13.6 % |
| reconciliation_fault | half | sequential | 50 | 62 | 83 | 164 | 26.48 (22.98–34.13) | 37.76 | 14.2 % |
| reconciliation_fault | ninety | sequential | 52 | 68 | 94 | 194 | 28.83 (26.01–31.92) | 34.69 | 6.8 % |
| reconciliation_fault | near_full | sequential | 56 | 76 | 95 | 219 | 31.32 (29.03–34.51) | 31.93 | 5.7 % |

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
