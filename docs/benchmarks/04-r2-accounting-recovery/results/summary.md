# Lot 04 order and position benchmark summary (5 runs)

Nanoseconds per operation. Percentiles: individually timed samples, timer cost
included (see the `timer` row); median across runs. Mean: one timer over batches
of 64, median across runs, with the range of run means. Throughput from the
median mean. Occupancy: retained orders out of 4,096 (low 64, half 2,048,
ninety 3,686, near_full 4,032 rising to 4,096 within a batch).

| Operation | Occupancy | Identifiers | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| timer | - | - | 16 | 17 | 19 | 25 | 0.25 (0.23–0.28) | 4000.00 | 6.4 % |
| client_id_generation | - | sequential | 17 | 18 | 20 | 29 | 0.92 (0.89–1.03) | 1086.96 | 5.8 % |
| position_increase | - | - | 30 | 31 | 32 | 39 | 14.77 (13.98–16.01) | 67.70 | 4.6 % |
| position_reduction | - | - | 38 | 40 | 44 | 58 | 19.32 (17.70–21.72) | 51.76 | 7.3 % |
| position_reduction_wide | - | - | 200 | 236 | 243 | 427 | 195.68 (185.27–220.68) | 5.11 | 6.7 % |
| position_flip | - | - | 38 | 40 | 41 | 52 | 18.59 (17.61–20.85) | 53.79 | 6.2 % |
| lookup_client_id | low | sequential | 34 | 37 | 41 | 45 | 5.52 (5.42–5.97) | 181.16 | 4.2 % |
| lookup_client_id | low | random | 33 | 37 | 40 | 74 | 5.35 (4.89–5.79) | 186.92 | 5.5 % |
| lookup_client_id | low | colliding | 39 | 42 | 45 | 63 | 6.83 (5.26–9.06) | 146.41 | 18.7 % |
| lookup_client_id | half | sequential | 32 | 41 | 44 | 46 | 5.07 (4.85–8.57) | 197.24 | 24.3 % |
| lookup_client_id | half | random | 33 | 40 | 45 | 51 | 5.49 (4.49–11.86) | 182.15 | 39.9 % |
| lookup_client_id | half | colliding | 34 | 43 | 48 | 55 | 5.49 (5.04–6.73) | 182.15 | 10.3 % |
| lookup_client_id | ninety | sequential | 36 | 47 | 54 | 66 | 6.16 (5.36–11.29) | 162.34 | 31.1 % |
| lookup_client_id | ninety | random | 31 | 40 | 45 | 75 | 5.24 (4.95–8.58) | 190.84 | 22.3 % |
| lookup_client_id | ninety | colliding | 37 | 49 | 53 | 63 | 6.70 (4.87–7.48) | 149.25 | 15.5 % |
| lookup_client_id | near_full | sequential | 38 | 48 | 60 | 65 | 6.90 (5.65–7.91) | 144.93 | 11.5 % |
| lookup_client_id | near_full | random | 33 | 40 | 52 | 56 | 5.70 (5.61–6.78) | 175.44 | 7.3 % |
| lookup_client_id | near_full | colliding | 33 | 40 | 53 | 59 | 5.77 (5.36–6.83) | 173.31 | 9.3 % |
| lookup_exchange_id | low | sequential | 29 | 31 | 32 | 36 | 3.71 (3.50–3.78) | 269.54 | 2.6 % |
| lookup_exchange_id | low | random | 27 | 30 | 33 | 36 | 3.65 (3.37–3.75) | 273.97 | 3.9 % |
| lookup_exchange_id | low | colliding | 49 | 67 | 76 | 85 | 25.73 (19.59–27.12) | 38.87 | 12.4 % |
| lookup_exchange_id | half | sequential | 27 | 36 | 48 | 90 | 3.58 (3.33–8.00) | 279.33 | 39.3 % |
| lookup_exchange_id | half | random | 30 | 39 | 47 | 49 | 3.84 (2.94–6.92) | 260.42 | 31.6 % |
| lookup_exchange_id | half | colliding | 498 | 987 | 1104 | 2645 | 470.24 (457.36–555.71) | 2.13 | 7.5 % |
| lookup_exchange_id | ninety | sequential | 29 | 33 | 44 | 53 | 3.59 (3.50–5.01) | 278.55 | 15.2 % |
| lookup_exchange_id | ninety | random | 27 | 34 | 42 | 54 | 3.77 (3.44–5.16) | 265.25 | 15.9 % |
| lookup_exchange_id | ninety | colliding | 893 | 1842 | 2105 | 6359 | 877.54 (839.70–1012.96) | 1.14 | 6.8 % |
| lookup_exchange_id | near_full | sequential | 32 | 40 | 48 | 52 | 4.20 (3.68–4.67) | 238.10 | 7.5 % |
| lookup_exchange_id | near_full | random | 29 | 35 | 38 | 51 | 4.01 (3.54–4.46) | 249.38 | 9.8 % |
| lookup_exchange_id | near_full | colliding | 1112 | 2286 | 2566 | 7764 | 1144.08 (1126.77–1174.96) | 0.87 | 1.4 % |
| registration | low | sequential | 64 | 76 | 90 | 114 | 37.07 (30.36–43.74) | 26.98 | 12.8 % |
| registration | half | sequential | 68 | 92 | 113 | 175 | 40.59 (35.85–55.85) | 24.64 | 18.8 % |
| registration | ninety | sequential | 77 | 101 | 116 | 200 | 54.23 (49.56–67.16) | 18.44 | 10.5 % |
| registration | near_full | sequential | 73 | 93 | 110 | 220 | 54.33 (50.73–67.53) | 18.41 | 11.3 % |
| slot_reuse_cycle | low | sequential | 167 | 234 | 293 | 545 | 137.87 (122.52–204.08) | 7.25 | 21.4 % |
| slot_reuse_cycle | half | sequential | 165 | 230 | 275 | 460 | 155.21 (140.11–169.06) | 6.44 | 6.6 % |
| slot_reuse_cycle | ninety | sequential | 187 | 263 | 316 | 482 | 184.64 (159.60–217.54) | 5.42 | 10.7 % |
| slot_reuse_cycle | near_full | sequential | 207 | 297 | 370 | 554 | 198.32 (172.05–203.78) | 5.04 | 7.1 % |
| acknowledgement | low | sequential | 96 | 126 | 161 | 257 | 70.20 (60.81–74.43) | 14.25 | 8.4 % |
| acknowledgement | half | sequential | 99 | 144 | 186 | 278 | 79.95 (66.62–90.64) | 12.51 | 9.7 % |
| acknowledgement | ninety | sequential | 117 | 174 | 208 | 309 | 94.65 (81.23–106.04) | 10.57 | 8.9 % |
| acknowledgement | near_full | sequential | 112 | 161 | 196 | 281 | 94.57 (88.47–112.27) | 10.57 | 9.0 % |
| partial_fill | low | sequential | 194 | 282 | 348 | 631 | 176.34 (166.97–194.71) | 5.67 | 5.2 % |
| partial_fill | half | sequential | 221 | 326 | 415 | 742 | 198.04 (180.77–219.59) | 5.05 | 7.3 % |
| partial_fill | ninety | sequential | 211 | 307 | 377 | 678 | 206.88 (183.24–239.51) | 4.83 | 9.5 % |
| partial_fill | near_full | sequential | 220 | 317 | 418 | 690 | 213.55 (184.20–255.63) | 4.68 | 12.5 % |
| complete_fill | low | sequential | 340 | 454 | 538 | 945 | 304.30 (272.27–326.74) | 3.29 | 6.7 % |
| complete_fill | half | sequential | 356 | 501 | 589 | 1285 | 315.83 (288.67–362.71) | 3.17 | 7.9 % |
| complete_fill | ninety | sequential | 355 | 491 | 572 | 1036 | 378.92 (328.80–463.30) | 2.64 | 13.3 % |
| complete_fill | near_full | sequential | 390 | 526 | 611 | 1441 | 368.04 (344.24–439.96) | 2.72 | 8.9 % |
| duplicate_fill | low | sequential | 36 | 37 | 37 | 45 | 12.98 (12.17–18.96) | 77.04 | 20.4 % |
| duplicate_fill | half | sequential | 39 | 41 | 41 | 56 | 13.03 (12.62–14.38) | 76.75 | 4.5 % |
| duplicate_fill | ninety | sequential | 41 | 42 | 43 | 59 | 15.12 (12.40–33.32) | 66.14 | 42.7 % |
| duplicate_fill | near_full | sequential | 43 | 44 | 46 | 59 | 15.24 (12.70–17.24) | 65.62 | 9.6 % |
| cancellation | low | sequential | 287 | 383 | 448 | 1051 | 291.22 (249.43–319.19) | 3.43 | 8.4 % |
| cancellation | half | sequential | 323 | 465 | 542 | 696 | 305.41 (302.72–410.79) | 3.27 | 12.7 % |
| cancellation | ninety | sequential | 364 | 493 | 579 | 1093 | 369.69 (309.36–535.90) | 2.70 | 19.3 % |
| cancellation | near_full | sequential | 378 | 507 | 585 | 1340 | 364.94 (346.73–533.32) | 2.74 | 16.9 % |
| amendment | low | sequential | 173 | 243 | 298 | 437 | 166.24 (155.41–174.68) | 6.02 | 4.4 % |
| amendment | half | sequential | 177 | 253 | 302 | 538 | 186.63 (156.05–215.27) | 5.36 | 11.1 % |
| amendment | ninety | sequential | 189 | 287 | 339 | 469 | 181.08 (175.49–228.47) | 5.52 | 12.2 % |
| amendment | near_full | sequential | 192 | 269 | 322 | 493 | 195.56 (176.08–239.90) | 5.11 | 11.7 % |
| duplicate_request_answer | low | sequential | 42 | 56 | 82 | 116 | 34.00 (29.83–59.90) | 29.41 | 28.3 % |
| duplicate_request_answer | half | sequential | 45 | 74 | 93 | 126 | 39.76 (37.10–47.99) | 25.15 | 10.2 % |
| duplicate_request_answer | ninety | sequential | 52 | 80 | 96 | 144 | 49.12 (43.86–64.90) | 20.36 | 14.3 % |
| duplicate_request_answer | near_full | sequential | 54 | 80 | 98 | 142 | 48.79 (48.05–56.79) | 20.50 | 6.7 % |
| exposure_query | low | sequential | 17 | 18 | 19 | 20 | 1.26 (1.21–2.02) | 793.65 | 21.6 % |
| exposure_query | half | sequential | 19 | 20 | 21 | 26 | 1.35 (1.15–1.66) | 740.74 | 14.7 % |
| exposure_query | ninety | sequential | 19 | 20 | 21 | 21 | 1.34 (1.31–1.43) | 746.27 | 3.1 % |
| exposure_query | near_full | sequential | 18 | 19 | 19 | 20 | 1.24 (1.08–1.46) | 806.45 | 10.5 % |
| reconciliation_fault | low | sequential | 46 | 50 | 58 | 83 | 26.11 (24.28–49.25) | 38.30 | 30.1 % |
| reconciliation_fault | half | sequential | 50 | 62 | 77 | 127 | 27.49 (25.93–36.70) | 36.38 | 13.4 % |
| reconciliation_fault | ninety | sequential | 52 | 77 | 96 | 173 | 29.60 (26.48–32.63) | 33.78 | 7.8 % |
| reconciliation_fault | near_full | sequential | 51 | 70 | 86 | 174 | 31.42 (28.93–47.30) | 31.83 | 19.5 % |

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
