# ADR 0001 — Workspace and dependency direction

**Status** Accepted in Phase 01.

## Decision

Use a virtual Cargo workspace with `mm-domain` and `mm-engine` now. Add an adapter crate and application binary when the public data path exists. Domain modules keep trading rules pure. Engine orchestration uses typed messages and owns side-effect policy. The application assembles concrete transport, storage and clock implementations.

Pin Rust 1.91.1, edition 2024 and the lockfile. Rust 1.91.1 is an available stable patch release that verified the code on the local host. Reassess the pin before adding dependencies and update both the workspace minimum and CI toolchain together. [Rust release notes](https://blog.rust-lang.org/2025/11/10/Rust-1.91.1/)

## Alternatives and consequences

| Alternative | Trade-off |
| --- | --- |
| One crate with modules | Lowest setup cost. Runtime and protocol imports would be controlled only by review. |
| Crate per component | Stronger isolation. Initial API churn and dependency maintenance outweigh the benefit. |
| Microservices | Independent deployability. Serialization, failure modes, and deployment overhead are premature for one instrument. |

Two crates make the domain boundary compile-time visible and keep all current builds dependency-free outside the standard library. The adapter and application split will permit public protocol fixtures and local runs without adding runtime dependencies to the engine.
