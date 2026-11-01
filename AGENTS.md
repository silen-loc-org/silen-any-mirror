# AGENTS.md

Guidance for AI coding agents working in this repository.

## Project

`any`: one command to run coding threads on every device, synced from a leader.
The program is written in Zig 0.17.0 and lives in `src/`. It is a single binary
with a local service, a TUI, a leader, and a small CLI.

## Skills

- Always consider the `software-factory` skill before starting any feature, new project, or task expected to change several files or produce a large diff. Its source is in `.opencode/skills/software-factory/SKILL.md`. Load it with the skill tool, or read that file directly.
- Skip it only for trivial tweaks (renames, copy changes, one-line config edits) or when the user says to skip the process.

## Libraries: Zig standard library only

- The only library you may use is the Zig standard library.
- Do not add Zig packages, `build.zig.zon` dependencies, vendored Zig code, or copied third-party Zig code.
- If a task seems to need a library (HTTP, JSON, async runtime, templating, crypto, logging, and so on), implement the smallest version you need with `std`, or ask the user first. Do not add a package "temporarily".
- Exception (owner-approved 2026-10-24): SQLite's C amalgamation is vendored in
  `vendor/src/sqlite3.c` and compiled by `build.zig`. It is the only SQLite
  implementation and must stay compiled by Zig's C compiler.
- Exception (owner-approved 2026-10-24): BearSSL 0.6 is vendored in
  `vendor/bearssl-0.6/` and compiled by `build.zig`. It is the only TLS library.
  The trust store is the system CA bundle read at runtime, never vendored.
- No other C code may be vendored, and no other C library may be linked.

## FFI and pointers

- Raw pointers and `extern` calls are confined to `src/sqlite.zig`, `src/tls.zig`,
  and `src/tty.zig`.
- Every other module must stay in ordinary Zig and must not declare `extern`
  functions or perform pointer casts.

## Environment: use mise

Mise owns the toolchain and project commands. Anything environmental goes through
mise, not through ad hoc setup.

- Install the pinned tool with `mise install`.
- Run project tasks with `mise run <task>`.
- Run a one-off tool with `mise exec -- <cmd>` (for example `mise exec -- zig build`).
- Every repeatable command (build, test, lint, run, verify, install) is a mise task
  defined in `mise.toml`. If you need a new one, add a task to `mise.toml` instead
  of leaving a shell one-liner in chat or in docs.
- Put environment variables and paths in `mise.toml` (`[env]` or a task), not
  hardcoded in code or scripts.
- Do not install tools with `apt`, `curl ... | sh`, `rustup`, `cargo install`,
  `npm -g`, or similar. If a tool is missing, add it to `mise.toml` and run
  `mise install`.
- Before you finish a change, run `mise run check` and, when sync or the TUI is
  touched, `mise run e2e`, and report the result.

## Layout

- `src/main.zig`: process entry point. It wires `std.process.Init` to `commands`.
- `src/core.zig`: threads, ids, status, titles, random ids, SHA-256.
- `src/config.zig`: `$ANY_HOME`, the leader address, the device key.
- `src/protocol.zig`: HTTP/1.1 framing and the line records used by the APIs.
- `src/sqlite.zig`: the only SQLite FFI. A small safe wrapper.
- `src/store.zig`: device and leader stores, schemas, outbox, change log.
- `src/workspace.zig`: fresh git clones for threads.
- `src/service.zig`: thread operations, local unix-socket server, leader, sync.
- `src/client.zig`: client for the local service.
- `src/net.zig`: resolve a host and try every address.
- `src/tls.zig`: BearSSL client, system trust store, minimal HTTPS POST.
- `src/tty.zig`: raw mode, window size, SIGTERM flag (Linux only).
- `src/tui.zig`: pure TUI state, key decoding, rendering.
- `src/commands.zig`: command implementations and the TUI event loop.
- `src/cli.zig`: argument parsing.
- `vendor/`: the two approved C libraries and the BearSSL shim.

## Tests

- Unit tests live beside the code in `test` blocks.
- `mise run test` builds and runs every test. It must pass with no allocator leaks.
- `mise run e2e` runs a leader and two devices on localhost, through the real
  binary, including a TUI run in a pseudo-terminal.
