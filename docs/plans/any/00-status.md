# Status: any

- Gate 1 — Product: APPROVED 2026-10-24 (owner: "go and implement without asking me again")
- Gate 2 — Architecture: APPROVED 2026-10-24 (owner waiver, see 02-architecture.md)
- Gate 3 — Program Design: APPROVED 2026-10-24 (owner waiver, see 03-program-design.md)
- Gate 4 — Slice plan: APPROVED 2026-10-24 (owner waiver, see 04-slices.md)

## Slices

- [x] S1 — tracer bullet: build system, tests, `mise run check`, `any --version`
- [x] S2 — vendored SQLite via `build.zig`; device store schema and thread round-trip
- [x] S3 — `any thread new|list|delete` with a fresh git clone per thread
- [x] S4 — `any service` on a unix socket; `any` opens the TUI
- [x] S5 — `any leader` + push/pull sync over TCP with `API_KEY`; background sync every 5 s
- [x] S6 — TUI actions: new thread (`n`), delete with `y` confirmation (`d`), sync (`s`), auto refresh every 2 s
- [x] S7 — Zig port: every module rewritten in Zig 0.17.0, vendored C compiled by `build.zig`, same database schemas, wire records, and commands; `mise run check` and `mise run e2e` pass

Verified: `mise run check` (`zig fmt --check`, build, 46 tests) and `mise run e2e` (leader plus two devices on localhost, through the real binary, including the TUI in a pty).

## Deviations from the plan, recorded

- Added commands the plan did not list: `any auth <leader-url>`, `any sync`, `any stop`. `any stop` signals the pid in `$ANY_HOME/any.pid`.
- `any auth` writes the leader to `$ANY_HOME/config`. The service reads it on every sync, so no restart is needed.
- `ANY_LISTEN` (default `0.0.0.0:7447`) is an env var for the leader's bind address.
- Thread commands from the CLI go through the local service and auto-start it, so the CLI and TUI share one state.
- The TUI reads keys on a background thread and refreshes every 2 s. A single read can hold several keys (paste), and each one is decoded.

## Known gaps

Full list with options: `docs/plans/any/05-gaps.md`. Summary:

- No TLS. The leader speaks HTTP, and `any auth` refuses `https://`. Run the leader behind a TLS proxy or over WireGuard/Tailscale until TLS is decided.
- The model API (OPENCODE_API_KEY) is read but not used. The agent loop is not built. It needs an HTTPS client, which needs the TLS decision above.
- `TWIG_TOKEN` is sent only as an HTTP header to the repo's origin, via `GIT_CONFIG_*` env. Not tested against a real Twig host.
- io_uring is not used. There is no I/O bottleneck yet.
- Trust model: every device shares `API_KEY`, and devices claim their own id. Anyone holding the key can act as any device, including changing its threads. Accepted for now.
- The service's shared mutex is held during a clone, so other local requests wait for it. Fine for one user, not for a busy service.
- The leader accepts connections before checking the key. Each connection gets a thread. Add limits before exposing it to the internet.
- Build needs `cc` and `ar` on the system (the SQLite exception).

## Notes for a fresh session

- Owner decisions (2026-10-24):
  - SQLite C source is vendored as the one exception to "no C libraries" and AGENTS.md's std-only rule. AGENTS.md is amended for this.
  - Offline writes are allowed. Merge rule: single writer per thread (the owner device).
  - Agents run on the device that starts the thread. Clones live there.
  - Thread deletion is one action (TUI or CLI).
  - Success metric: install `any`, authenticate to the VPS leader, reach a working thread in under 2 minutes with zero manual steps.
  - Owner said: implement without asking again. Do not stop for approvals.
- After the Zig port, the modules in `src/` are the program's own code. There are no Zig package dependencies.
- Raw pointers and `extern` calls are allowed only in `src/sqlite.zig`, `src/tls.zig`, and `src/tty.zig`.
