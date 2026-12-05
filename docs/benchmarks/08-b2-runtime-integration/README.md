# Lot 08-B2 qualification

Run from the repository root with Rust 1.91.1, Python 3 and cached Cargo dependencies. Use the native Windows toolchain on NTFS and copy the source to the Linux filesystem for the WSL2 campaign. The read-only audit requires an available local RustSec advisory database.

```text
python3 docs/benchmarks/08-b2-runtime-integration/qualify.py linux-wsl
python3 docs/benchmarks/08-b2-runtime-integration/mutate.py linux-wsl
python3 docs/benchmarks/08-b2-runtime-integration/mutate.py linux-wsl --risk
```

On Windows use the installed Python interpreter and platform name `windows-msvc` for the same commands. Pass `--advisory-db PATH` if RustSec uses a nondefault offline cache. One RustSec audit covers the shared lockfile. The qualification runner invokes the previous offline checks, checks the new runtime and independent model and records five separate release processes. Each process runs twenty workloads against a new WAL per sample. Raw durations are nanoseconds. Allocation totals and inline or heap sizes are bytes or blocks as labeled.

| CSV field | Measurement boundary |
| --- | --- |
| `refill_ns` | First identity request through the synchronized high-water acknowledgement |
| `allocate_ns` | Reserved-range identity use, engine reservation and bounded intent enqueue |
| `writer_event_ns` | Timer input serialization, enqueue and application while the intent is pending |
| `transition_ns` | Advance from outstanding intent through signed simulated handoff and outcome enqueue |
| `response_ack_wait_ns` | Time still needed to receive the outcome WAL receipt after the last advance |
| `emergency_schedule_ns` | Emergency proposal through durable range refill and intent enqueue with the ordinary lane unavailable |
| `emergency_ack_ns` | Emergency proposal through simulated acknowledgement and synchronized outcome |
| `replay_ns` | Reopen, frame validation, engine replay and synchronized restart record |
| `writer_heap_bytes` | Engine heap capacity and retained evidence according to the existing writer accounting |
| `runtime_inline_bytes` | Inline size of the execution runtime instance including its owned writer |

The deterministic storage-stall test injects a worker pause before the selected append, proves that the acknowledgement is outstanding and measures the time to apply a valuation on the writer. It also verifies emergency admission while that pause blocks the physical journal FIFO. The protected-worker test measures acknowledgement through the real worker pair with an independent ordinary job blocked. The latency probe's ordinary saturation model holds the ordinary offer gate closed. The separate `runtime_allocations` release test measures a complete golden scenario, including its runner, JSON, signing and recovery. The inherited allocation probe measures the isolated engine hot path.

The process-kill tests use a child process and a parent-controlled ready file. The torn range test removes one byte from a previously complete frame to inject the short-write cut before killing the child. These tests qualify process loss and fail-closed reopen on the tested filesystems.
