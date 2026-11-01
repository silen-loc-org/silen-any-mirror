# Slices: any

Build order. Each slice ends in a runnable, testable state.

- [x] S1 — Tracer bullet: build system, tests, `mise run check`, `any --version` prints.
- [x] S2 — Vendored SQLite builds through `build.rs`; `any-store` creates the device schema and round-trips a thread.
- [x] S3 — `any thread new --repo <path>` clones a fresh repo per thread; `any thread list`; `any thread delete <id>`. Works without a service.
- [x] S4 — `any service` serves the local unix-socket API. `any` (no args) starts the service if it is not running, then opens the TUI listing threads.
- [x] S5 — `any leader` serves push/pull over TCP with `API_KEY`. The service syncs every 5 s when a leader is configured. Two devices see each other's threads.
- [x] S6 — TUI actions: create thread, delete with confirmation, sync status line.
- [x] S7 — Zig port: all modules rewritten in Zig 0.17.0; SQLite and BearSSL stay vendored C compiled by `build.zig`; the same SQLite files, wire records, and commands. `mise run check` and `mise run e2e` pass.
- [ ] Not in this plan: a multi-turn agent loop with a `bash` tool, io_uring for the leader, `any auth` UX polish.
