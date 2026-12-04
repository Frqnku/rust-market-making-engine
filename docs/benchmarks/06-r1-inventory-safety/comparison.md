# Lot 06 and Lot 06-R1 performance

Each cell shows median batch mean in ns, range across five processes and population CV.
Both versions use 10,000 operations and 5,000 warm-up calls. Windows is unpinned
and WSL pins a logical CPU. The paired campaign alternates the order of the original
and hardened binaries. Historical host load and scheduling are uncontrolled.
Ranges and CV show observed dispersion. The two correction workloads are new.
Per-process CSVs and platform summaries report timer-inclusive percentiles and throughput.

## windows-msvc

The paired baseline binary matches the archived Lot 06 SHA-256.

| Operation | Occupancy | Archived Lot 06 | Paired Lot 06 | Paired Lot 06-R1 |
| --- | --- | ---: | ---: | ---: |
| timer | none | 0.30 [0.22, 0.35] 14.6% | 0.78 [0.74, 0.94] 10.9% | 0.73 [0.73, 0.79] 3.1% |
| inventory_varied | none | 102.29 [91.89, 121.50] 10.0% | 256.32 [248.14, 267.06] 2.6% | 259.06 [253.43, 292.83] 5.3% |
| as_recompute | none | 18.45 [15.60, 22.04] 11.2% | 46.87 [45.92, 56.97] 8.8% | 45.34 [44.99, 53.18] 6.8% |
| inventory_decision | low | 119.39 [89.99, 139.93] 14.7% | 276.40 [257.06, 284.52] 3.4% | 298.08 [285.63, 314.38] 3.2% |
| pipeline_accepted | low | 595.81 [519.05, 638.22] 6.7% | 1469.72 [1444.50, 1583.96] 3.9% | 1528.59 [1497.41, 1610.42] 2.5% |
| pipeline_duplicate | low | 477.49 [434.47, 554.07] 9.2% | 1159.55 [1148.08, 1192.71] 1.4% | 1249.06 [1244.24, 1273.27] 0.9% |
| pipeline_older | low | 474.60 [432.32, 552.08] 9.4% | 1170.89 [1156.97, 1190.21] 1.0% | 1266.84 [1242.71, 1277.37] 1.0% |
| inventory_decision | released | 115.00 [97.96, 163.03] 20.2% | 283.15 [276.51, 295.85] 2.4% | 294.31 [276.11, 301.58] 2.9% |
| pipeline_accepted | released | 1982.92 [1733.90, 2424.32] 11.4% | 4789.72 [4722.41, 4995.14] 2.1% | 4919.71 [4612.50, 5214.29] 4.6% |
| pipeline_duplicate | released | 1727.06 [1669.98, 1791.35] 2.8% | 4376.85 [4313.55, 4543.49] 1.9% | 4480.29 [4347.95, 4508.21] 1.3% |
| pipeline_older | released | 1677.59 [1525.96, 2016.54] 11.0% | 4375.02 [4296.29, 4421.08] 1.1% | 4489.12 [4386.33, 4547.49] 1.3% |
| inventory_decision | retained | 147.12 [126.52, 192.82] 15.9% | 337.06 [321.23, 341.62] 2.2% | 330.48 [323.14, 338.62] 1.5% |
| pipeline_accepted | retained | 6106.90 [5701.97, 6175.10] 2.8% | 15758.74 [14932.06, 16280.46] 2.8% | 16555.34 [15685.50, 18308.03] 6.3% |
| pipeline_duplicate | retained | 6237.27 [5185.61, 6320.10] 8.5% | 15467.98 [14253.28, 17291.09] 6.8% | 16023.03 [15517.42, 16845.61] 3.1% |
| pipeline_older | retained | 5902.22 [5534.64, 7246.19] 9.6% | 15284.01 [14847.63, 16448.22] 3.9% | 16532.06 [15437.48, 16826.33] 2.9% |
| pipeline_inventory_amend | low | — | — | 1262.48 [1242.42, 1504.41] 7.5% |
| pipeline_inventory_cancel | low | — | — | 1210.67 [1195.29, 1254.89] 1.7% |

## linux-wsl

The paired baseline binary matches the archived Lot 06 SHA-256.

| Operation | Occupancy | Archived Lot 06 | Paired Lot 06 | Paired Lot 06-R1 |
| --- | --- | ---: | ---: | ---: |
| timer | none | 0.28 [0.27, 0.32] 7.0% | 0.64 [0.60, 0.94] 18.1% | 0.61 [0.55, 0.88] 17.0% |
| inventory_varied | none | 94.57 [82.55, 101.45] 7.3% | 205.87 [148.01, 240.69] 15.8% | 191.81 [142.97, 236.49] 17.1% |
| as_recompute | none | 16.70 [14.23, 18.70] 9.4% | 38.43 [35.93, 51.66] 13.4% | 34.24 [26.03, 43.26] 15.9% |
| inventory_decision | low | 107.61 [90.19, 138.64] 14.2% | 183.86 [140.56, 262.19] 23.8% | 195.18 [158.17, 221.27] 11.3% |
| pipeline_accepted | low | 561.31 [527.52, 1104.78] 33.4% | 1108.30 [833.60, 1699.52] 28.6% | 1265.33 [885.11, 1752.81] 22.0% |
| pipeline_duplicate | low | 506.97 [393.96, 575.27] 12.5% | 811.04 [613.23, 1321.12] 27.4% | 887.40 [650.35, 1100.40] 20.0% |
| pipeline_older | low | 501.42 [454.65, 565.67] 7.4% | 888.84 [591.91, 1327.27] 30.9% | 765.31 [640.13, 1029.15] 19.6% |
| inventory_decision | released | 120.32 [108.73, 150.14] 12.1% | 225.81 [143.16, 317.42] 24.6% | 214.20 [136.92, 249.21] 18.9% |
| pipeline_accepted | released | 1901.46 [1613.76, 2054.17] 8.1% | 3928.82 [2444.78, 5156.69] 22.2% | 3014.12 [2566.08, 4260.48] 18.3% |
| pipeline_duplicate | released | 2057.61 [1716.09, 2207.47] 10.6% | 3333.83 [2172.77, 3811.64] 22.1% | 2887.63 [2390.91, 3458.59] 12.9% |
| pipeline_older | released | 1680.81 [1525.62, 1793.86] 5.4% | 3151.34 [2686.16, 3429.16] 9.0% | 2824.03 [2399.19, 3295.76] 13.1% |
| inventory_decision | retained | 106.59 [101.88, 144.24] 13.4% | 269.26 [257.51, 285.65] 3.7% | 222.43 [173.78, 426.41] 37.4% |
| pipeline_accepted | retained | 5998.44 [5233.53, 6582.25] 7.8% | 8146.06 [7251.83, 13010.74] 23.1% | 11481.24 [8478.29, 12087.66] 15.7% |
| pipeline_duplicate | retained | 5810.68 [5601.40, 6188.31] 3.7% | 8072.99 [7319.30, 11232.07] 16.1% | 11274.49 [7808.11, 13693.62] 19.6% |
| pipeline_older | retained | 5716.86 [5643.46, 6345.87] 5.0% | 11196.12 [7364.30, 17409.96] 28.4% | 8851.18 [7778.45, 12574.17] 17.7% |
| pipeline_inventory_amend | low | — | — | 732.21 [640.56, 1044.78] 21.0% |
| pipeline_inventory_cancel | low | — | — | 900.88 [671.16, 1125.15] 16.3% |
