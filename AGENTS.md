# Shared agent instructions

Use this repository as the handoff record. Read [architecture](ARCHITECTURE.md), [roadmap](ROADMAP.md), and the relevant [specification](docs/specs/) and [decisions](docs/adr/) before changing a component. Check the latest report in [deliveries](docs/deliveries/). Keep progress updates concise and use normal production terminology in code and documents.

- Preserve dependency direction toward the domain. Keep exchange protocols, async runtimes, storage, and the dashboard at the edges. Use explicit units, checked financial arithmetic, bounded queues, and one writer per mutable state.
- Keep the MVP single-market and Testnet/paper only. Mainnet, real capital, and credentials in source or tests are prohibited. Keep order submission behind risk approval and follow the recovery rules in [security](docs/security.md).
- Add dependencies only for an identified need. Record version and MSRV compatibility, maintenance evidence, advisories, and licenses before adoption. Keep the lockfile and Rust version pinned. Justify and measure hot-path changes. The workspace forbids first-party `unsafe`.
- Run the commands in [README](README.md) before delivery. Record the commands, environment, actual results, and skipped checks. Keep default tests offline and deterministic.
- Write shared engineering docs in English. Record material architecture changes as ADRs. Update `ARCHITECTURE.md` and `ROADMAP.md` whenever boundaries, sequencing, or status change.
- Complete each major feature or phase with `docs/deliveries/NN-feature-name.md`. Include scope, implementation, decisions and trade-offs, end-to-end data flow, manual steps and expected results from a clean clone, actual automated results, performance evidence when applicable, known limits, interview-level knowledge transfer, acceptance checklist, and GO / NO-GO. A feature is delivered once its documentation and acceptance criteria are complete.
- Preserve existing user changes. Keep changes scoped to the requested lot. Commit or push only with explicit authorization.
