# Lot 06-R1 offline qualification evidence

- `original-reproduction.log` records four baseline failures and the passing directional-limit case.
- `qualification/<platform>/summary.txt` records all command exit statuses. Individual logs contain the command output, allocator counts and scenario bytes.
- `mutation/linux-wsl/` holds the baseline and mutant test logs. A compilation failure is classified as invalid.
- `results/<platform>/` contains five independent release processes per revision. The original and hardened binaries alternate execution order. The timers include individual call measurement overhead in reported percentiles. Batch throughput uses a separate loop. The environment and benchmark stderr give affinity, release binary identity, inline sizes, retained-order memory and temporary buffers.
- `comparison.md` compares the original and hardened campaigns with the observed dispersion. `cross-platform.txt` records scenario hashes and the matched model and pricing replay fingerprints.

Run the commands in the [delivery report](../../deliveries/06-r1-inventory-safety.md#reproduction-from-a-clean-checkout). Run the two benchmark campaigns individually on a quiet host. The extra rows time a 50-atom strict correction under a 100-atom tolerance and an active minimum interval. One row uses atomic amendment and the other cancels first. The harness asserts the expected recommendation after each measurement.
