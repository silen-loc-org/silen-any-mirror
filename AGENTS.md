# AGENTS.md

Guidance for AI coding agents working in this repository.

## Project

This repository is greenfield. Ask the user for the requirements before making large changes.

## Skills

- Always consider the `software-factory` skill before starting any feature, new project, or task expected to change several files or produce a large diff. Its source is in `.opencode/skills/software-factory/SKILL.md`. Load it with the skill tool, or read that file directly.
- Skip it only for trivial tweaks (renames, copy changes, one-line config edits) or when the user says to skip the process.

## Libraries: Rust standard library only

- The only library you may use is the Rust standard library (`std`).
- Do not add crates. No `[dependencies]` or `[dev-dependencies]` entries, no `cargo add`, no vendored or copied third-party code.
- If a task seems to need a crate (HTTP, JSON, async runtime, templating, crypto, logging, and so on), implement the smallest version you need with `std`, or ask the user first. Do not add a crate "temporarily".
- Exception (owner-approved 2026-10-24): SQLite's C amalgamation is vendored in `crates/any-sqlite/vendor/` and compiled by its `build.rs` with the system `cc` and `ar`. No other C code may be vendored, and no other C library may be linked. Only `any-sqlite` and `any-tty` may contain FFI.
- Exception (owner-approved 2026-10-24): BearSSL 0.6 is vendored in `crates/any-tls/vendor/` and compiled by its `build.rs` with the system `cc` and `ar`. It is the only TLS library. Only `any-tls` may contain FFI for it. The trust store is the system CA bundle read at runtime, never vendored.

## Unsafe code

- All `unsafe` code lives in its own crate: `crates/any-sqlite` (SQLite FFI) and `crates/any-tty` (termios FFI).
- Every other crate has `#![forbid(unsafe_code)]` at the top of its `lib.rs` or `main.rs`.

## Environment: use mise

Mise owns the toolchain, environment variables, and project commands. Anything environmental goes through mise, not through ad hoc setup.

- Install the pinned tools with `mise install`.
- Run project tasks with `mise run <task>`.
- Run a one-off tool with `mise exec -- <cmd>` (for example `mise exec -- cargo build`).
- Every repeatable command (build, test, lint, run, verify, install) is a mise task defined in `mise.toml`. If you need a new one, add a task to `mise.toml` instead of leaving a shell one-liner in chat or in docs.
- Put environment variables and paths in `mise.toml` (`[env]` or a task), not hardcoded in code or scripts.
- Do not install tools with `apt`, `curl ... | sh`, `rustup`, `cargo install`, `npm -g`, or similar. If a tool is missing, add it to `mise.toml` and run `mise install`.
- Before you finish a change, run the relevant mise task(s) and report the result.
