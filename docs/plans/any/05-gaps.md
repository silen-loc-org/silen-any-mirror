# Known gaps: any

> Paths in this document describe the original Rust layout. The Zig port has the same behavior in `src/*.zig`; `crates/any-sqlite` became `src/sqlite.zig` plus `vendor/src/sqlite3.c`, and `crates/any-tls` became `src/tls.zig` plus `vendor/bearssl-0.6/`.

Recorded 2026-10-24 after the first implementation run. Each item lists the impact, the decision, and the status as of the latest run. Decisions are the owner's unless marked "picked".

Status key: **Done** (in code and tested), **Partly** (done with a stated limit), **Open** (needs input or a build that is not done), **Blocked** (needs something outside the repo).

## A. Blocks the success metric

### A1. No TLS anywhere: Tailscale for the device link — Partly

- **Decision (owner):** the device-to-leader link runs over Tailscale. The leader stays on plain `http://` at its tailnet address.
- **Status:** the protocol and CLI are unchanged for this. The VPS side (Tailscale install, the leader address) is an ops step.
- **Still open:** Tailscale does not cover the model API. See A2.

### A2. No agent loop, so no agent reply — Open (design decided, not built)

- **Impact:** `OPENCODE_API_KEY` is read into config but unused. A "working thread" is only a fresh clone. The success metric's "first agent reply" is not met.
- **Decided (owner):**
  - Conversation storage: SQLite, in the device database.
  - Tool calls: `bash` only, run inside the thread's clone.
  - API: `POST https://opencode.ai/inference/go/anthropic/v1/messages`, model id `claude-haiku-5-5`. Path chosen per model from the OpenCode Go endpoint table (`https://opencode.ai/docs/go`). Other Go models use other paths.
  - Client requirements from the Go docs: a non-generic User-Agent (for example `any/<version>`) and a stable `x-opencode-session` header per conversation.
  - HTTPS: vendor **BearSSL** as a second C exception, same pattern as SQLite. AGENTS.md must be amended before the code lands.
  - CA trust store: read the system bundle at runtime (for example `/etc/ssl/certs/ca-certificates.crt`).
- **Status:** Done in the Zig port. BearSSL 0.6 is vendored in `vendor/bearssl-0.6/`, `build.zig` compiles it, `src/tls.zig` loads the system CA bundle, and `any thread ask` stores messages and calls the Messages API. The `bash` tool and a multi-turn agent loop are still not built.
- **Not done:** the `bash` tool and a multi-turn agent loop. The TLS client (FFI bindings, trust-anchor loading from the system CA bundle, handshake, application I/O), the minimal JSON request, the conversation storage in SQLite, and `any thread ask` are in the Zig port.
- **Next:** build the `bash` tool inside the thread's clone and a multi-turn loop around the stored messages.
- **Open choices (picked, confirm later):** how the agent is started (CLI `any thread ask <id> <prompt>`), and whether bash edits are committed in the clone (not committed; the owner reviews).

### A3. `TWIG_TOKEN` is untested against the real git host — Blocked

- **Findings (from `https://twig.silenlocatelli.ch/_info` and the live host):**
  - Host: `https://twig.silenlocatelli.ch` (HTTPS). The API needs the A2 TLS work. `git` handles TLS on its own.
  - Token: a personal access token (PAT). The JSON API accepts `Authorization: Bearer <token>`, or the token as the Basic password with any username.
  - Git Smart HTTP auth is not in the API docs. The clone URL form (`https://twig.silenlocatelli.ch/<namespace>/<repo>.git`) is not documented either. Probes for unknown repos returned 404.
- **Blocked on:** a real namespace and repo, and `TWIG_TOKEN` in the environment. With those, test the clone URL and whether Smart HTTP accepts Bearer or needs Basic. If Basic is needed, change `clone_thread` in `any-workspace`.

## B. Security

### B1. Shared key, self-declared device identity — Done

- **Decision (owner):** one key per device, issued by the leader.
- **Implemented:**
  - `any leader device add <name>` creates a device id and a 256-bit key, prints `any auth ... --device <id> --key <key>` once, and stores only `SHA-256(key)`.
  - `any leader device list` and `any leader device remove <id>` (removal revokes the key at once).
  - Every request needs `Authorization: Bearer <key>` and `x-device-id`. The key must map to that device, or the leader returns 401.
  - SHA-256 is hand-written in `any-core` and checked against known vectors.

### B2. Leader has no connection limits or pre-auth timeouts — Done

- **Decision (owner):** all three: connection cap, read timeouts on the leader, and key checks before the body is read.
- **Implemented:** at most 64 concurrent connections (extra get `503`), 10 s read and write timeouts, and the key is checked after the headers and before the body is read. The values are picked, not decided by the owner.
- **Limit:** no per-address limit. Tailscale is the access control.

### B3. The key is visible to the service's environment — Done

- **Decision (owner):** a `0600` key file under `$ANY_HOME`.
- **Implemented:** `$ANY_HOME/device.key` (written by `any auth`, mode 0600). The service reads it on each sync, so a new key needs no restart. `API_KEY` is no longer read at all.

## C. Robustness

### C1. The service mutex is held during a clone — Done

- **Decision (owner):** clone outside the lock.
- **Implemented:** a thread is saved as `cloning`, the lock is released, the clone runs, then the row becomes `ready` or `failed`. The sync runs on its own connection and never holds the lock.

### C2. Changes log grows without limit on the leader — Done

- **Decision (owner):** compact behind cursors.
- **Implemented:** each device's pull position is recorded. Change rows are removed only when every registered device has passed them **and** a newer change for the same thread exists. The newest state of every thread is always kept, so a device added later still sees every thread.
- **Limit:** a device that never pulls holds the log back. Remove it with `any leader device remove`.

### C3. Offline owner makes its threads unreachable — Partly

- **Decision (owner):** show owner status, and keep ownership fixed.
- **Implemented:** the leader records when each device last made a request. The TUI shows `<name> (offline?)` for an owner that has been quiet for 120 s. Ownership does not transfer.
- **Limit:** "offline" means "no request to the leader for 120 s", and the time comes from the leader's clock. The TUI has no open action, so the label is the only explanation.

### C4. `any stop` sends SIGTERM with no graceful shutdown — Done

- **Decision (owner):** a signal handler that lets the current sync finish.
- **Implemented:** the FFI is in `any-tty` (`signal`, as the owner chose). SIGTERM sets a flag. A watcher waits for any running sync, then wakes the accept loop, which returns, and the service removes its pid and socket files. `any stop` waits up to 30 s.
- **Limit:** the leader has no shutdown handling. Pushes are idempotent, so a cut-off push is repeated safely.

### C5. Failed threads have no retry — Done

- **Decision (owner):** add retry.
- **Implemented:** `any thread retry <id>`, the TUI key `R` on a failed thread, and `POST /v1/threads/<id>/retry`. A thread that is cloning cannot be deleted or retried.

### C6. Paste split across reads — Done

- **Decision (owner):** buffer incomplete UTF-8 tails.
- **Implemented:** `parse_keys_buffered` keeps an incomplete multi-byte character until the next read. Escape sequences split across reads are not buffered (not reported as a gap).

## D. Platform and build

### D1. The build needs system `cc` and `ar` — Done (partly pinned)

- **Decision (owner):** pin through mise.
- **Implemented:** `mise.toml` pins `clang = "23.1.4"` (the conda build, which has `clang`) and sets `CC = "clang"`. `AR` is set to `ar`, which is the system archiver (the clang package has no `llvm-ar`), so the archiver is not pinned.
- **Note:** `mise trust` was run for this repo's `mise.toml` after the edit.

### D2. Termios layout is only checked for glibc on x86_64 and aarch64 — Done

- **Decision (owner):** restrict with `cfg`.
- **Implemented:** `any-tty` has `compile_error!` for any target other than Linux with glibc on x86_64 or aarch64. Building on macOS or musl now fails at compile time.

### D3. io_uring not used — Deferred (owner)

- Revisit only if load tests show I/O limits.

### D4. No service install for the VPS — Done (not run on a VPS)

- **Decision (owner):** the CLI installs the systemd unit.
- **Implemented:** `sudo any leader install` writes `/etc/systemd/system/any-leader.service` (picked: a system unit; the user is `$SUDO_USER` when run with sudo), runs `daemon-reload`, and `enable --now`. `Restart=on-failure`. Logs go to journald.
- **Limit:** not tested on a real VPS.

## E. Product polish

### E1. No sync or leader status in the TUI — Done

- **Decision (owner):** a header with the leader state, and background failures shown there.
- **Implemented:** the header reads `any — N thread(s) — synced 12s ago`, or `sync failed: <message>`, or `no leader`. The sync loop saves its result in the device database, and the service reports it through `GET /v1/status`.

### E2. Thread detail shows owner id only — Partly

- **Decision (owner):** show the device name, and leave out model and state until the agent exists.
- **Implemented:** names come from the leader's device list, which every device pulls on sync. The owner field shows the name.
- **Open:** the model and state fields wait for A2.

### E3. Clones use full copies — Done

- **Decision (owner):** full copies. The first choice, `--shared`, was dropped: for a remote URL it shares nothing, and for a local source it would break threads if the source moved.

### E4. Thread branch is not removed on delete — No change needed

- Deleting removes the clone, and no remote branch is created. Confirm once real pushes exist.

## F. Tests and process

### F1. The success metric is not measured — Blocked

- **Blocked on:** A2 and A3, plus a fresh VM.

### F2. The TUI is covered only by unit tests and a manual pty run — Done

- **Decision (owner):** a pty test in `mise run e2e`.
- **Implemented:** `scripts/e2e-sync.sh` runs the TUI under `script`, sends `q`, and checks that the header is drawn and the TUI exits 0.

### F3. Clippy restriction lints are chosen by hand — Done

- **Decision (owner):** review the list. Removed `indexing_slicing`, `string_slice`, and `missing_assert_message`. Applied in `Cargo.toml`.

### F4. Only local-path repos are tested for clones — Blocked

- **Blocked on:** A2 (TLS) and A3 (a real repo).

### F5. Nothing is committed — Done

- **Decision (owner):** one commit per slice. The earlier slices are committed. This gap work is one commit.

## G. Config decisions the owner made that need a check

### G1. Fourth configuration value — Done

- **Decision (owner):** keep the leader address in `$ANY_HOME/config`, written by `any auth`.

### G2. `ANY_LISTEN` and `ANY_HOME` are extra env vars — Done

- **Decision (owner):** keep them as env vars, with their defaults.
