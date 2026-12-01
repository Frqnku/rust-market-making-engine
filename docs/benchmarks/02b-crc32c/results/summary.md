# Lot 02B CRC-32C comparison — summary

```text
date_utc: 2026-12-01T21:22:55Z
Linux 6.6.87.2-microsoft-standard-WSL2 #1 SMP PREEMPT_DYNAMIC Thu Jun  5 18:30:46 UTC 2025 x86_64
PRETTY_NAME="Ubuntu 22.04.5 LTS"
rustc 1.91.1 (ed61e7d7e 2025-11-07)
cargo 1.91.1 (ea2d97820 2025-10-10)
CPU(s):                               24
Model name:                           12th Gen Intel(R) Core(TM) i9-12950HX
Thread(s) per core:                   2
Core(s) per socket:                   12
Hypervisor vendor:                    Microsoft
L1d cache:                            576 KiB (12 instances)
L2 cache:                             15 MiB (12 instances)
L3 cache:                             30 MiB (1 instance)
               total        used        free      shared  buff/cache   available
Mem:            15Gi       1.0Gi        12Gi        36Mi       1.5Gi        14Gi
clocksource: tsc
load before: 5.80 1.65 0.64 1/699 51393
data file system: /dev/sdf       ext4 1055762868 19418884 982640512   2% /
pinned logical cpu: 2; runs: 5; snapshots: 200000; codec ops: 100000
profile: workspace release (debug = line-tables-only, no LTO)
binary slicing-by-8: 362971f8bafc0fc9 19050752 bytes
binary bytewise-1KiB: 1cfafd2e46a76ac5 19047080 bytes
load after: 2.26 1.50 0.67 1/699 51593
```

captures of both builds are byte-identical (172002385 bytes).

Medians across independent processes; parentheses give the range of the run values.

## Codec and CRC, nanoseconds per operation

| Operation | Depth | CRC | p50 | p95 | p99 | p99.9 | Mean (run range) | Baseline ÷ slicing (mean) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| crc32c | 5 | slicing-by-8 | 154 | 162 | 175 | 195 | 108.0 (102.3–117.7) |  |
| crc32c | 5 | bytewise-1KiB | 463 | 515 | 548 | 1,600 | 404.2 (380.4–536.0) | 3.74× |
| crc32c | 20 | slicing-by-8 | 454 | 524 | 539 | 1,309 | 367.9 (338.3–400.3) |  |
| crc32c | 20 | bytewise-1KiB | 1,398 | 1,670 | 1,727 | 9,242 | 1,529.1 (1,392.5–1,770.2) | 4.16× |
| crc32c | 64 | slicing-by-8 | 1,153 | 1,313 | 1,427 | 10,138 | 1,166.7 (1,141.5–1,690.4) |  |
| crc32c | 64 | bytewise-1KiB | 4,593 | 5,671 | 6,689 | 28,341 | 4,760.7 (4,520.9–5,034.4) | 4.08× |
| encode | 5 | slicing-by-8 | 37 | 48 | 62 | 121 | 29.6 (23.8–31.5) |  |
| encode | 5 | bytewise-1KiB | 38 | 49 | 64 | 122 | 25.2 (23.8–34.6) | 0.85× |
| encode | 20 | slicing-by-8 | 88 | 117 | 152 | 231 | 95.0 (72.0–107.7) |  |
| encode | 20 | bytewise-1KiB | 81 | 98 | 108 | 181 | 85.9 (72.4–110.3) | 0.90× |
| encode | 64 | slicing-by-8 | 238 | 342 | 426 | 648 | 260.3 (239.6–307.2) |  |
| encode | 64 | bytewise-1KiB | 291 | 355 | 417 | 647 | 325.0 (248.0–405.5) | 1.25× |
| encode_framed | 5 | slicing-by-8 | 172 | 189 | 216 | 414 | 160.9 (138.1–178.4) |  |
| encode_framed | 5 | bytewise-1KiB | 500 | 542 | 563 | 1,843 | 481.6 (451.7–617.6) | 2.99× |
| encode_framed | 20 | slicing-by-8 | 517 | 575 | 651 | 2,658 | 489.2 (443.7–563.5) |  |
| encode_framed | 20 | bytewise-1KiB | 1,659 | 1,882 | 2,028 | 12,539 | 1,596.7 (1,508.6–1,772.9) | 3.26× |
| encode_framed | 64 | slicing-by-8 | 1,564 | 1,777 | 1,899 | 10,302 | 1,503.2 (1,483.6–3,927.6) |  |
| encode_framed | 64 | bytewise-1KiB | 4,841 | 5,957 | 8,447 | 29,213 | 5,098.7 (4,947.4–5,286.9) | 3.39× |
| decode | 5 | slicing-by-8 | 54 | 60 | 74 | 90 | 29.3 (23.5–31.6) |  |
| decode | 5 | bytewise-1KiB | 47 | 54 | 60 | 74 | 26.5 (24.8–29.2) | 0.90× |
| decode | 20 | slicing-by-8 | 76 | 89 | 120 | 226 | 59.5 (51.3–65.3) |  |
| decode | 20 | bytewise-1KiB | 114 | 155 | 187 | 314 | 67.0 (54.6–78.5) | 1.13× |
| decode | 64 | slicing-by-8 | 192 | 251 | 317 | 500 | 163.4 (153.8–372.6) |  |
| decode | 64 | bytewise-1KiB | 200 | 268 | 320 | 476 | 188.4 (170.7–191.0) | 1.15× |
| decode_framed | 5 | slicing-by-8 | 194 | 218 | 233 | 358 | 162.1 (142.3–176.4) |  |
| decode_framed | 5 | bytewise-1KiB | 485 | 553 | 578 | 1,819 | 482.3 (438.4–571.0) | 2.98× |
| decode_framed | 20 | slicing-by-8 | 522 | 599 | 660 | 2,458 | 499.8 (468.3–610.2) |  |
| decode_framed | 20 | bytewise-1KiB | 1,512 | 1,738 | 1,846 | 10,373 | 1,621.1 (1,496.5–1,846.1) | 3.24× |
| decode_framed | 64 | slicing-by-8 | 1,471 | 1,632 | 1,742 | 11,045 | 1,441.7 (1,376.2–3,796.2) |  |
| decode_framed | 64 | bytewise-1KiB | 4,729 | 5,733 | 7,502 | 28,351 | 5,061.0 (4,934.8–5,731.5) | 3.51× |
| decode_owned | 5 | slicing-by-8 | 90 | 105 | 115 | 176 | 76.5 (66.4–79.7) |  |
| decode_owned | 5 | bytewise-1KiB | 103 | 130 | 142 | 228 | 89.6 (76.2–100.4) | 1.17× |
| decode_owned | 20 | slicing-by-8 | 140 | 164 | 194 | 354 | 120.7 (113.6–143.3) |  |
| decode_owned | 20 | bytewise-1KiB | 143 | 179 | 212 | 374 | 136.2 (121.4–151.4) | 1.13× |
| decode_owned | 64 | slicing-by-8 | 308 | 393 | 504 | 850 | 253.1 (236.6–575.2) |  |
| decode_owned | 64 | bytewise-1KiB | 288 | 406 | 507 | 1,108 | 292.6 (247.8–339.9) | 1.16× |
| decode_framed_owned | 5 | slicing-by-8 | 230 | 247 | 263 | 641 | 202.7 (189.2–226.8) |  |
| decode_framed_owned | 5 | bytewise-1KiB | 605 | 645 | 779 | 3,248 | 567.8 (514.0–609.5) | 2.80× |
| decode_framed_owned | 20 | slicing-by-8 | 554 | 675 | 708 | 3,457 | 551.9 (501.4–566.8) |  |
| decode_framed_owned | 20 | bytewise-1KiB | 1,704 | 2,062 | 2,340 | 10,515 | 1,716.4 (1,563.8–2,113.4) | 3.11× |
| decode_framed_owned | 64 | slicing-by-8 | 1,573 | 1,798 | 2,003 | 11,549 | 1,557.9 (1,466.5–4,072.7) |  |
| decode_framed_owned | 64 | bytewise-1KiB | 4,996 | 6,214 | 8,081 | 32,110 | 5,032.5 (4,947.3–5,134.9) | 3.23× |

Timer cost (two clock reads), included in every percentile: p50 15 ns.

## End to end, 200,000 snapshots (200,040 records, 20 levels per side)

| Measurement | slicing-by-8 | bytewise-1KiB | Ratio |
| --- | ---: | ---: | ---: |
| File bytes | 172,002,385 | 172,002,385 | |
| Saturated capture, ms before `sync_all` | 215 (207–530) | 431 (413–435) | 2.00× |
| Saturated capture, `sync_all` ms | 79 (57–232) | 82 (59–206) | 1.04× |
| Saturated capture, total ms | 408 (267–609) | 506 (479–636) | 1.24× |
| Saturated capture, records/s | 490,009 (328,656–748,463) | 395,477 (314,284–417,787) | 1.24× |
| Live path per record (encode, CRC, write, flush) p50 ns | 968 (845–2,080) | 2,077 (1,988–2,376) | 2.15× |
| Live path per record (encode, CRC, write, flush) p99 ns | 3,086 (2,769–6,903) | 4,727 (4,451–7,486) | 1.53× |
| Live path per record (encode, CRC, write, flush) p99.9 ns | 10,867 (10,460–28,504) | 22,026 (15,491–28,888) | 2.03× |
| Live path per record (encode, CRC, write, flush) mean ns | 1,223 (1,132–2,751) | 2,369 (2,305–2,598) | 1.94× |
| File read alone, MB/s | 11,291 (4,491–12,700) | 11,382 (8,757–13,582) | 0.99× |
| Validating replay, records/s | 1,729,630 (654,782–1,782,333) | 588,655 (554,022–610,264) | 2.94× |
| Replay with owned events, records/s | 1,447,310 (1,241,479–1,530,878) | 548,570 (464,404–574,074) | 2.64× |
| Peak RSS during validate replay, KiB | 2,304 (2,304–2,496) | 2,304 (2,304–2,496) | |
| Peak RSS during owned replay, KiB | 2,304 (2,304–2,496) | 2,304 (2,304–2,496) | |

Ratios: baseline ÷ slicing-by-8 for times, slicing-by-8 ÷ baseline for throughputs (above 1 means slicing-by-8 is better).
