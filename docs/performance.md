# Performance and bare-metal qualification

Phase 01 fixes boundaries and measurement points. The engine workload arrives in later lots. A no-allocation engine loop after warmup is a target to verify against representative market, order, and risk workloads.

## Timing boundaries

Lot 06 measures standalone inventory sampling and policy separately from repricing. Snapshot and policy work is constant in the number of retained orders. The combined pipeline scans historically occupied slots once, including empty slots left by releases. Report accepted, duplicate and older volatility observations independently, and record arena history and live occupancy. [Lot 06 campaigns](benchmarks/06-inventory-management/README.md)

| Segment | Measurement |
| --- | --- |
| Market transport | Track local socket message receipt and remote source timestamps separately. Cross-host wall measurements are estimates and require measured clock skew. Compare observed ping RTT and resubscription time. |
| Ingress | Measure receipt to normalization completion, publication and engine dequeue. Count parse allocations, queue high-water marks and drops. |
| Engine | Measure dequeue to state update, strategy and risk completion, and command enqueue. Include no-op, full book, fill and adverse risk cases. |
| Execution pipeline | Measure command enqueue to durable acknowledgement, adapter dequeue and socket send. Report queue and persistence delay independently. |
| Exchange round trip | Measure local send to response or event receipt. Exchange processing is inseparable from network without suitable venue timestamps and synchronized clocks. |
| Background | Track journal throughput, sync latency, dashboard version lag and telemetry loss. |

The hot path has queue handoff, one writer, state transitions and nonblocking publication. A moved `Vec` transfers ownership without copying its levels. Phase 02 decoding and snapshot construction may allocate on the cold path. Engine-side copies into book storage, queue synchronization, timestamp calls, cache misses and scheduler wakeups are measurement targets. Capture serialization and dashboard serialization stay off-path. Estimate queued memory as configured capacity times bounded payload size, plus decoding buffers and writer batches.

## Candidate techniques

| Technique and first planned evaluation | Relevance and trade-off | Validation |
| --- | --- | --- |
| Borrow wire fields while parsing, move owned snapshots, avoid clones (02) | Low to medium effort. The wire buffer lifetime ends at publication. Independent capture may require a copy or shared ownership. | Allocations/bytes per message and CPU cycles for borrowed vs owned decoding. |
| Preallocate bounded depth and reuse buffers (03, qualify 11) | Medium effort. Capacity planning and lifetime ownership become explicit. Excess capacity consumes memory. | Heap profile after warmup, queue-depth stress and sizing sweep. |
| Contiguous book levels, compare AoS and SoA (03, qualify 11) | Low effort for contiguous AoS; medium for SoA. AoS supports per-level reads. SoA can improve column scans and adds indexing complexity. | Same snapshots and access patterns, cache misses, cycles/p99 per scan and update. |
| Object pools/arenas (11, conditional) | High effort. Can reduce allocation and allocator contention. Introduces lifetime, reuse and exhaustion semantics. | Compare with reuse of owned buffers. Require improvement under saturation and safe exhaustion. |
| Single writer and bounded FIFO; compare SPSC/MPSC ring buffers (02 baseline, 11) | Medium effort. Low contention and explicit memory bounds. One writer limits throughput. A ring buffer changes wakeup and fairness behavior. | Open-loop burst and sustained traffic, p99.9, queue wait/drops and backlog recovery. |
| Reduce atomics, audit memory ordering, align counters against false sharing (11, conditional) | Medium to high effort. Cross-thread writes and fences can raise coherency cost. Preserve invalidation visibility. Use existing safe implementations and justify each ordering change. | Compare counters enabled/disabled, inspect cache effects and run concurrency tests for all altered handoffs. |
| Reduce context switches, isolate and pin threads, consider CPU affinity and core isolation (11) | Medium effort. Might reduce jitter. Busy polling trades CPU and power for wakeup latency. Isolated cores reduce available capacity. | Switches, involuntary scheduling, CPU utilization, interrupt placement and tail latency under load. |
| Improve branch prediction and locality (11, conditional) | Medium effort. Layout or specialization may raise complexity and harm uncommon fast paths. | `perf stat` branch misses, cache misses and cycles per event. Verify invariants and test representative mixes. |
| Reuse TLS connections, tune socket buffers and `TCP_NODELAY` (02 baseline, 11) | Low to medium effort. Larger buffers can hide overload and age queued data. `TCP_NODELAY` may trade packets for latency; compare on small signed requests where applicable. | Realistic TLS and replay loads, RSS, packet counts, RTT, receive-to-core queue wait and disconnects. |
| NUMA placement and interrupt/IRQ affinity (11, conditional on host) | Medium to high effort. Allocate on the writer's node where appropriate. Placement can improve locality or create bandwidth hotspots. | Record topology, compare local vs remote memory, inspect IRQ counters, migrations, jitter, and throughput. |
| Kernel bypass (after MVP) | High effort. TLS/WebSocket and Internet latency limit plausible gains. Operational cost and portability warrant a separate evaluation. | Require profiling evidence that kernel networking dominates a local workload before evaluating end-to-end benefit. |

## Baselines and reproducibility

Lot 08 measures MessagePack encoding, EIP-712 digest, signing plus JSON, reply decoding, individual WAL sync and WAL scan in five release processes. Wall-clock storage and observation timing are edge costs. The existing risk allocation gate remains separate. [Lot 08 results](benchmarks/08-testnet-execution/README.md)

Start Criterion microbenchmarks when order-book work exists. Exercise decode, snapshot apply, quote/risk, fill apply and queue handoff independently. Use a separate open-loop end-to-end driver with recorded inputs, fixed rate and burst schedules, and explicit offered load. Include a stalled writer and reader, and stress just below and above saturation. Track attempted, accepted and skipped events to mitigate coordinated omission. Report p50, p95, p99, p99.9, sample count, throughput sustained and burst, queue pressure, jitter, CPU cycles per event and allocations/bytes per event. With too few samples label high quantiles unstable.

On Linux Bare Metal, record CPU/NUMA layout, firmware, kernel, compiler/profile, CPU governor, turbo/SMT, machine load, IRQ placement, network topology, fixture hash and run duration. Compare pinned and baseline runs on the same host after warmup. Use `perf stat` for cycles, cache and branch misses, switches and migrations. Use `perf record` and flamegraphs for attribution. Use allocation profiling separately and report instrumentation overhead. Record repetitions, raw artifacts and variance. Set latency targets from measured workloads. Require an audited before/after change before adding specialized synchronization, `unsafe`, pooling or custom lock-free structures.

Lot 07 separates pure admission from reservation/permit issuance and permit handoff. Directional risk extraction and strict checks do constant work in the number of retained orders, with bounded hash lookups for amendments. The emergency cursor and upstream repricing depend on historical occupancy. The release evidence labels measured workloads and timer resolution explicitly. [Lot 07 measurements](benchmarks/07-risk-management/README.md)

Lot 07-R1 pairs the prior and current release risk workloads and measures permit abandonment, writer replacement and empty-history restatement separately. Allocator evidence distinguishes cold journal growth and candidate replay from steady-state risk evaluation. [Lot 07-R1 measurements](benchmarks/07-r1-risk-safety/README.md)
