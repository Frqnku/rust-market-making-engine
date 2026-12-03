# Lot 04 order and position benchmark summary (5 runs)

Nanoseconds per operation. Percentiles: individually timed samples, timer cost
included (see the `timer` row); median across runs. Mean: one timer over batches
of 64, median across runs, with the range of run means. Throughput from the
median mean. Occupancy: retained orders out of 4,096 (low 64, half 2,048,
ninety 3,686, near_full 4,032 rising to 4,096 within a batch).

| Operation | Occupancy | Identifiers | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| timer | - | - | 22 | 25 | 31 | 42 | 0.34 (0.30–0.39) | 2941.18 | 10.7 % |
| client_id_generation | - | sequential | 23 | 24 | 30 | 39 | 1.24 (1.07–2.89) | 806.45 | 43.8 % |
| position_increase | - | - | 40 | 42 | 48 | 61 | 19.64 (15.41–28.55) | 50.92 | 21.0 % |
| position_reduction | - | - | 51 | 57 | 67 | 83 | 26.31 (19.99–28.79) | 38.01 | 11.6 % |
| position_reduction_wide | - | - | 264 | 298 | 392 | 613 | 233.84 (191.91–313.68) | 4.28 | 16.3 % |
| position_flip | - | - | 46 | 51 | 53 | 71 | 25.12 (16.97–30.92) | 39.81 | 20.3 % |
| lookup_client_id | low | sequential | 54 | 61 | 66 | 198 | 9.10 (5.58–10.89) | 109.89 | 22.1 % |
| lookup_client_id | low | random | 47 | 51 | 55 | 81 | 8.50 (6.12–9.33) | 117.65 | 14.4 % |
| lookup_client_id | low | colliding | 44 | 54 | 58 | 67 | 8.03 (6.30–14.88) | 124.53 | 33.1 % |
| lookup_client_id | half | sequential | 45 | 57 | 61 | 77 | 7.03 (5.69–10.78) | 142.25 | 23.2 % |
| lookup_client_id | half | random | 42 | 55 | 58 | 68 | 6.91 (6.24–10.27) | 144.72 | 19.8 % |
| lookup_client_id | half | colliding | 48 | 60 | 64 | 104 | 7.86 (6.45–9.16) | 127.23 | 13.7 % |
| lookup_client_id | ninety | sequential | 40 | 50 | 58 | 73 | 6.57 (6.02–15.82) | 152.21 | 44.0 % |
| lookup_client_id | ninety | random | 36 | 46 | 57 | 125 | 6.68 (5.81–18.06) | 149.70 | 54.0 % |
| lookup_client_id | ninety | colliding | 37 | 51 | 68 | 169 | 6.38 (5.69–15.24) | 156.74 | 44.8 % |
| lookup_client_id | near_full | sequential | 41 | 50 | 65 | 71 | 7.33 (5.99–15.83) | 136.43 | 41.2 % |
| lookup_client_id | near_full | random | 36 | 46 | 59 | 72 | 6.35 (5.78–17.11) | 157.48 | 50.3 % |
| lookup_client_id | near_full | colliding | 40 | 51 | 63 | 91 | 7.56 (5.90–16.89) | 132.28 | 46.7 % |
| lookup_exchange_id | low | sequential | 44 | 49 | 51 | 71 | 5.78 (3.73–12.86) | 173.01 | 47.9 % |
| lookup_exchange_id | low | random | 41 | 45 | 48 | 118 | 5.26 (4.34–6.25) | 190.11 | 12.9 % |
| lookup_exchange_id | low | colliding | 60 | 82 | 100 | 198 | 29.65 (22.76–36.23) | 33.73 | 17.3 % |
| lookup_exchange_id | half | sequential | 39 | 48 | 52 | 92 | 4.72 (3.77–11.73) | 211.86 | 49.0 % |
| lookup_exchange_id | half | random | 37 | 48 | 54 | 107 | 4.83 (3.29–7.34) | 207.04 | 26.8 % |
| lookup_exchange_id | half | colliding | 634 | 1184 | 1312 | 9233 | 745.56 (525.86–984.22) | 1.34 | 22.4 % |
| lookup_exchange_id | ninety | sequential | 34 | 40 | 52 | 127 | 4.25 (3.89–18.12) | 235.29 | 78.2 % |
| lookup_exchange_id | ninety | random | 31 | 39 | 47 | 139 | 4.13 (3.75–13.56) | 242.13 | 64.1 % |
| lookup_exchange_id | ninety | colliding | 1009 | 2035 | 2412 | 9627 | 1115.18 (1041.02–2400.31) | 0.90 | 38.9 % |
| lookup_exchange_id | near_full | sequential | 35 | 44 | 58 | 61 | 4.69 (3.97–11.59) | 213.22 | 47.6 % |
| lookup_exchange_id | near_full | random | 31 | 39 | 40 | 60 | 4.32 (3.82–10.88) | 231.48 | 47.2 % |
| lookup_exchange_id | near_full | colliding | 1313 | 2506 | 2729 | 9841 | 1273.55 (1227.28–2748.14) | 0.79 | 36.3 % |
| registration | low | sequential | 76 | 97 | 129 | 254 | 54.48 (42.94–65.20) | 18.36 | 14.6 % |
| registration | half | sequential | 81 | 106 | 133 | 253 | 48.59 (43.60–91.34) | 20.58 | 30.9 % |
| registration | ninety | sequential | 75 | 98 | 113 | 220 | 56.32 (52.63–131.77) | 17.76 | 42.4 % |
| registration | near_full | sequential | 79 | 101 | 122 | 216 | 57.70 (54.59–128.31) | 17.33 | 38.3 % |
| slot_reuse_cycle | low | sequential | 239 | 331 | 407 | 740 | 202.30 (140.08–281.43) | 4.94 | 23.2 % |
| slot_reuse_cycle | half | sequential | 198 | 284 | 376 | 676 | 203.27 (175.17–660.09) | 4.92 | 63.2 % |
| slot_reuse_cycle | ninety | sequential | 229 | 327 | 403 | 594 | 225.30 (204.57–447.62) | 4.44 | 32.9 % |
| slot_reuse_cycle | near_full | sequential | 224 | 307 | 365 | 554 | 213.38 (167.61–410.26) | 4.69 | 36.3 % |
| acknowledgement | low | sequential | 116 | 163 | 212 | 390 | 80.21 (65.20–125.41) | 12.47 | 23.6 % |
| acknowledgement | half | sequential | 142 | 221 | 285 | 485 | 112.40 (89.91–204.35) | 8.90 | 34.1 % |
| acknowledgement | ninety | sequential | 123 | 177 | 212 | 385 | 104.72 (95.31–244.83) | 9.55 | 43.0 % |
| acknowledgement | near_full | sequential | 121 | 234 | 301 | 416 | 97.42 (90.74–157.86) | 10.26 | 23.0 % |
| partial_fill | low | sequential | 232 | 349 | 452 | 952 | 213.18 (179.48–277.82) | 4.69 | 16.5 % |
| partial_fill | half | sequential | 253 | 387 | 509 | 1064 | 244.40 (186.04–494.46) | 4.09 | 37.6 % |
| partial_fill | ninety | sequential | 247 | 374 | 483 | 882 | 229.49 (181.84–503.20) | 4.36 | 42.6 % |
| partial_fill | near_full | sequential | 235 | 340 | 438 | 657 | 207.09 (181.67–245.98) | 4.83 | 11.2 % |
| complete_fill | low | sequential | 405 | 595 | 745 | 1967 | 372.56 (304.42–403.12) | 2.68 | 10.3 % |
| complete_fill | half | sequential | 404 | 597 | 705 | 1258 | 375.03 (297.78–952.34) | 2.67 | 49.3 % |
| complete_fill | ninety | sequential | 459 | 614 | 716 | 1422 | 381.94 (369.11–954.71) | 2.62 | 44.5 % |
| complete_fill | near_full | sequential | 371 | 507 | 619 | 1632 | 418.84 (316.04–477.59) | 2.39 | 13.0 % |
| duplicate_fill | low | sequential | 42 | 44 | 45 | 70 | 15.77 (14.45–21.74) | 63.41 | 16.1 % |
| duplicate_fill | half | sequential | 46 | 55 | 57 | 112 | 19.20 (12.84–42.08) | 52.08 | 45.4 % |
| duplicate_fill | ninety | sequential | 46 | 48 | 49 | 80 | 17.11 (16.06–39.13) | 58.45 | 41.1 % |
| duplicate_fill | near_full | sequential | 44 | 46 | 47 | 58 | 16.28 (13.29–18.13) | 61.43 | 12.8 % |
| cancellation | low | sequential | 368 | 508 | 621 | 1428 | 340.34 (321.73–548.96) | 2.94 | 21.7 % |
| cancellation | half | sequential | 416 | 597 | 736 | 1514 | 469.71 (335.67–823.76) | 2.13 | 36.0 % |
| cancellation | ninety | sequential | 390 | 523 | 605 | 861 | 403.77 (375.71–995.90) | 2.48 | 44.0 % |
| cancellation | near_full | sequential | 428 | 571 | 670 | 1272 | 472.01 (390.97–514.97) | 2.12 | 10.5 % |
| amendment | low | sequential | 244 | 360 | 463 | 735 | 244.01 (187.72–297.35) | 4.10 | 16.0 % |
| amendment | half | sequential | 287 | 451 | 591 | 929 | 241.98 (189.03–471.67) | 4.13 | 37.2 % |
| amendment | ninety | sequential | 209 | 291 | 357 | 619 | 225.13 (220.60–536.95) | 4.44 | 43.4 % |
| amendment | near_full | sequential | 255 | 415 | 524 | 759 | 270.98 (190.59–317.18) | 3.69 | 16.4 % |
| duplicate_request_answer | low | sequential | 56 | 85 | 115 | 194 | 46.04 (35.76–67.91) | 21.72 | 23.2 % |
| duplicate_request_answer | half | sequential | 65 | 122 | 155 | 218 | 59.92 (39.51–113.57) | 16.69 | 41.5 % |
| duplicate_request_answer | ninety | sequential | 57 | 94 | 123 | 188 | 58.40 (52.37–129.16) | 17.12 | 40.7 % |
| duplicate_request_answer | near_full | sequential | 70 | 107 | 134 | 268 | 64.05 (52.28–98.67) | 15.61 | 23.8 % |
| exposure_query | low | sequential | 23 | 25 | 26 | 31 | 1.67 (1.28–2.64) | 598.80 | 27.1 % |
| exposure_query | half | sequential | 21 | 22 | 22 | 33 | 1.43 (1.21–3.14) | 699.30 | 39.3 % |
| exposure_query | ninety | sequential | 22 | 23 | 23 | 27 | 1.56 (1.34–3.12) | 641.03 | 36.3 % |
| exposure_query | near_full | sequential | 24 | 24 | 25 | 35 | 1.81 (1.43–2.32) | 552.49 | 19.1 % |
| reconciliation_fault | low | sequential | 62 | 68 | 80 | 123 | 33.96 (25.75–44.58) | 29.45 | 17.5 % |
| reconciliation_fault | half | sequential | 62 | 70 | 87 | 220 | 30.64 (28.46–67.16) | 32.64 | 38.2 % |
| reconciliation_fault | ninety | sequential | 57 | 71 | 109 | 207 | 30.82 (29.06–68.58) | 32.45 | 39.8 % |
| reconciliation_fault | near_full | sequential | 61 | 72 | 100 | 229 | 37.98 (30.24–49.92) | 26.33 | 19.3 % |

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
