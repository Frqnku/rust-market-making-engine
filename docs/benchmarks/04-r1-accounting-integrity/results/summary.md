# Lot 04 order and position benchmark summary (5 runs)

Nanoseconds per operation. Percentiles: individually timed samples, timer cost
included (see the `timer` row); median across runs. Mean: one timer over batches
of 64, median across runs, with the range of run means. Throughput from the
median mean. Occupancy: retained orders out of 4,096 (low 64, half 2,048,
ninety 3,686, near_full 4,032 rising to 4,096 within a batch).

| Operation | Occupancy | Identifiers | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| timer | - | - | 16 | 17 | 18 | 25 | 0.24 (0.23–0.30) | 4166.67 | 10.1 % |
| client_id_generation | - | sequential | 18 | 19 | 23 | 33 | 1.06 (0.85–1.22) | 943.40 | 14.5 % |
| position_increase | - | - | 33 | 35 | 38 | 43 | 15.78 (12.79–20.11) | 63.37 | 14.9 % |
| position_reduction | - | - | 40 | 43 | 44 | 58 | 19.90 (16.99–25.72) | 50.25 | 16.0 % |
| position_reduction_wide | - | - | 218 | 242 | 266 | 421 | 191.56 (179.32–251.61) | 5.22 | 13.2 % |
| position_flip | - | - | 36 | 43 | 48 | 58 | 17.97 (17.19–20.64) | 55.65 | 7.5 % |
| lookup_client_id | low | sequential | 36 | 39 | 43 | 49 | 5.77 (5.51–6.39) | 173.31 | 5.2 % |
| lookup_client_id | low | random | 36 | 38 | 43 | 47 | 5.99 (5.54–6.38) | 166.94 | 6.2 % |
| lookup_client_id | low | colliding | 38 | 41 | 45 | 51 | 6.15 (5.56–7.99) | 162.60 | 13.1 % |
| lookup_client_id | half | sequential | 33 | 43 | 45 | 59 | 5.46 (5.08–6.06) | 183.15 | 6.2 % |
| lookup_client_id | half | random | 32 | 40 | 43 | 46 | 5.16 (5.06–5.24) | 193.80 | 1.2 % |
| lookup_client_id | half | colliding | 35 | 44 | 47 | 55 | 5.53 (5.46–6.14) | 180.83 | 4.5 % |
| lookup_client_id | ninety | sequential | 36 | 48 | 53 | 89 | 6.10 (5.41–7.50) | 163.93 | 12.1 % |
| lookup_client_id | ninety | random | 32 | 43 | 48 | 52 | 5.69 (5.11–9.10) | 175.75 | 23.6 % |
| lookup_client_id | ninety | colliding | 37 | 49 | 53 | 74 | 6.13 (5.47–6.49) | 163.13 | 5.5 % |
| lookup_client_id | near_full | sequential | 35 | 46 | 55 | 65 | 6.44 (6.17–7.26) | 155.28 | 5.8 % |
| lookup_client_id | near_full | random | 34 | 44 | 54 | 70 | 6.17 (5.18–7.50) | 162.07 | 12.8 % |
| lookup_client_id | near_full | colliding | 33 | 42 | 54 | 58 | 5.81 (5.55–5.89) | 172.12 | 2.0 % |
| lookup_exchange_id | low | sequential | 31 | 35 | 38 | 115 | 4.05 (3.71–4.49) | 246.91 | 7.2 % |
| lookup_exchange_id | low | random | 31 | 34 | 37 | 45 | 3.94 (3.74–4.31) | 253.81 | 5.0 % |
| lookup_exchange_id | low | colliding | 48 | 64 | 69 | 84 | 22.15 (19.67–25.08) | 45.15 | 8.6 % |
| lookup_exchange_id | half | sequential | 28 | 35 | 38 | 45 | 3.60 (3.40–4.26) | 277.78 | 7.9 % |
| lookup_exchange_id | half | random | 27 | 34 | 43 | 79 | 3.58 (3.20–3.79) | 279.33 | 5.4 % |
| lookup_exchange_id | half | colliding | 519 | 939 | 1061 | 2634 | 519.37 (492.86–582.66) | 1.93 | 6.2 % |
| lookup_exchange_id | ninety | sequential | 30 | 36 | 44 | 56 | 3.80 (3.60–5.24) | 263.16 | 14.9 % |
| lookup_exchange_id | ninety | random | 29 | 35 | 43 | 46 | 3.68 (3.48–4.24) | 271.74 | 7.0 % |
| lookup_exchange_id | ninety | colliding | 896 | 1793 | 2045 | 6469 | 897.13 (881.15–1063.42) | 1.11 | 7.6 % |
| lookup_exchange_id | near_full | sequential | 30 | 39 | 47 | 60 | 4.35 (3.77–8.19) | 229.89 | 32.4 % |
| lookup_exchange_id | near_full | random | 30 | 37 | 39 | 51 | 4.14 (3.40–4.37) | 241.55 | 8.4 % |
| lookup_exchange_id | near_full | colliding | 1159 | 2305 | 2695 | 7899 | 1205.12 (1145.90–1222.87) | 0.83 | 2.3 % |
| registration | low | sequential | 66 | 85 | 102 | 160 | 38.61 (36.42–48.27) | 25.90 | 10.9 % |
| registration | half | sequential | 67 | 92 | 115 | 253 | 44.40 (41.19–46.41) | 22.52 | 4.2 % |
| registration | ninety | sequential | 80 | 108 | 127 | 195 | 55.81 (48.72–57.24) | 17.92 | 5.9 % |
| registration | near_full | sequential | 73 | 95 | 118 | 214 | 55.39 (49.15–59.26) | 18.05 | 6.3 % |
| slot_reuse_cycle | low | sequential | 177 | 238 | 287 | 412 | 171.17 (135.24–224.05) | 5.84 | 17.5 % |
| slot_reuse_cycle | half | sequential | 178 | 259 | 315 | 413 | 183.24 (161.57–191.81) | 5.46 | 6.9 % |
| slot_reuse_cycle | ninety | sequential | 213 | 294 | 354 | 545 | 206.50 (164.39–209.02) | 4.84 | 9.1 % |
| slot_reuse_cycle | near_full | sequential | 184 | 258 | 316 | 437 | 183.10 (173.90–252.39) | 5.46 | 14.8 % |
| acknowledgement | low | sequential | 99 | 131 | 162 | 270 | 72.02 (64.15–74.45) | 13.89 | 5.0 % |
| acknowledgement | half | sequential | 108 | 167 | 212 | 334 | 85.97 (78.37–90.73) | 11.63 | 4.7 % |
| acknowledgement | ninety | sequential | 122 | 171 | 211 | 346 | 93.31 (78.20–119.40) | 10.72 | 14.4 % |
| acknowledgement | near_full | sequential | 120 | 181 | 215 | 358 | 96.50 (92.15–108.61) | 10.36 | 5.8 % |
| partial_fill | low | sequential | 218 | 315 | 395 | 602 | 184.82 (171.71–201.44) | 5.41 | 5.4 % |
| partial_fill | half | sequential | 214 | 307 | 389 | 655 | 183.73 (170.78–255.57) | 5.44 | 15.3 % |
| partial_fill | ninety | sequential | 214 | 324 | 464 | 787 | 201.28 (191.04–311.16) | 4.97 | 19.8 % |
| partial_fill | near_full | sequential | 227 | 335 | 417 | 693 | 200.21 (175.66–208.64) | 4.99 | 5.7 % |
| complete_fill | low | sequential | 331 | 444 | 526 | 1019 | 287.94 (279.82–351.90) | 3.47 | 9.0 % |
| complete_fill | half | sequential | 367 | 496 | 601 | 1106 | 323.95 (320.64–356.93) | 3.09 | 4.2 % |
| complete_fill | ninety | sequential | 359 | 477 | 557 | 1575 | 357.51 (338.51–437.89) | 2.80 | 9.9 % |
| complete_fill | near_full | sequential | 348 | 476 | 602 | 1475 | 342.86 (325.69–383.25) | 2.92 | 6.1 % |
| duplicate_fill | low | sequential | 41 | 43 | 44 | 52 | 13.99 (12.92–15.12) | 71.48 | 6.2 % |
| duplicate_fill | half | sequential | 41 | 42 | 43 | 67 | 14.31 (13.76–22.46) | 69.88 | 20.6 % |
| duplicate_fill | ninety | sequential | 40 | 42 | 42 | 93 | 14.95 (12.35–17.26) | 66.89 | 10.7 % |
| duplicate_fill | near_full | sequential | 37 | 38 | 39 | 49 | 12.93 (11.78–15.04) | 77.34 | 8.1 % |
| cancellation | low | sequential | 311 | 448 | 562 | 1412 | 303.34 (291.92–423.62) | 3.30 | 15.3 % |
| cancellation | half | sequential | 341 | 480 | 559 | 901 | 346.88 (317.40–351.28) | 2.88 | 4.1 % |
| cancellation | ninety | sequential | 379 | 511 | 657 | 1393 | 408.60 (343.32–439.14) | 2.45 | 9.3 % |
| cancellation | near_full | sequential | 360 | 488 | 561 | 1320 | 373.55 (347.76–389.26) | 2.68 | 4.1 % |
| amendment | low | sequential | 188 | 257 | 329 | 482 | 172.86 (166.41–191.49) | 5.79 | 4.9 % |
| amendment | half | sequential | 195 | 281 | 344 | 544 | 186.74 (167.23–196.23) | 5.36 | 5.6 % |
| amendment | ninety | sequential | 216 | 321 | 393 | 566 | 196.35 (183.59–218.73) | 5.09 | 6.6 % |
| amendment | near_full | sequential | 192 | 267 | 321 | 544 | 187.81 (183.71–198.22) | 5.32 | 2.8 % |
| duplicate_request_answer | low | sequential | 42 | 54 | 79 | 117 | 34.50 (33.42–36.46) | 28.99 | 3.3 % |
| duplicate_request_answer | half | sequential | 46 | 75 | 97 | 142 | 41.22 (36.28–44.34) | 24.26 | 6.5 % |
| duplicate_request_answer | ninety | sequential | 53 | 81 | 101 | 142 | 51.41 (46.95–56.20) | 19.45 | 5.9 % |
| duplicate_request_answer | near_full | sequential | 51 | 76 | 95 | 142 | 51.09 (45.71–55.52) | 19.57 | 7.8 % |
| exposure_query | low | sequential | 17 | 18 | 19 | 28 | 1.25 (1.16–1.77) | 800.00 | 16.9 % |
| exposure_query | half | sequential | 17 | 18 | 18 | 20 | 1.20 (1.11–1.58) | 833.33 | 13.1 % |
| exposure_query | ninety | sequential | 19 | 20 | 23 | 33 | 1.32 (1.06–1.63) | 757.58 | 14.3 % |
| exposure_query | near_full | sequential | 17 | 19 | 19 | 19 | 1.23 (1.17–1.49) | 813.01 | 8.9 % |
| reconciliation_fault | low | sequential | 46 | 51 | 59 | 91 | 27.05 (22.56–29.52) | 36.97 | 9.0 % |
| reconciliation_fault | half | sequential | 49 | 58 | 74 | 146 | 31.12 (27.05–32.13) | 32.13 | 7.1 % |
| reconciliation_fault | ninety | sequential | 53 | 69 | 90 | 170 | 31.44 (27.55–31.82) | 31.81 | 5.9 % |
| reconciliation_fault | near_full | sequential | 51 | 70 | 96 | 171 | 31.70 (28.15–33.33) | 31.55 | 6.3 % |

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
