# Known gaps: any

Recorded 2026-10-24 after the first implementation run. Nothing here is decided yet. Each item lists the impact and the options. The owner will choose the direction later.

## A. Blocks the success metric

### A1. No TLS anywhere

- **Impact:** the device-to-leader link carries `API_KEY` in plain HTTP. `any auth` refuses `https://`. Model API calls over HTTPS are impossible in the current code.
- **Why:** std Rust has no TLS. The no-crates rule rules out a TLS library.
- **Options:**
  1. Run the leader behind a TLS reverse proxy on the VPS, or use a WireGuard/Tailscale link, and keep `http://` on the private address.
  2. Vendor a TLS C library as a second exception, the same way SQLite was approved. Needs a `-sys` crate and a build path that uses only `cc` and `ar`.
  3. Shell out to `curl` for HTTPS. Simple, but assumes `curl` is installed, which conflicts with the owner's "don't assume" rule.

### A2. No agent loop, so no agent reply

- **Impact:** `OPENCODE_API_KEY` is read into config but unused. A "working thread" today is only a fresh clone. The success metric's "first agent reply" is not met.
- **Depends on:** A1 for direct HTTPS. Option 3 above would also work here.
- **Next:** define what the agent does with a thread (conversation storage, tool calls, edits in the clone), and which OpenCode API is called.

### A3. `TWIG_TOKEN` is untested against the real git host

- **Impact:** the token is sent as an `Authorization: Bearer` header only to the repo URL's origin, through `GIT_CONFIG_*` env vars. Only local-path clones are tested. Real Twig clone URLs, token format, and whether Twig wants Basic auth are unknown.
- **Next:** confirm the Twig clone URL form and auth scheme. Add a test against that host, or a documented manual check.

## B. Security

### B1. Shared key, self-declared device identity

- **Impact:** every device uses the same `API_KEY`. A device claims its own id in the `x-device-id` header. Anyone who holds the key can push as any device, including changing another device's threads.
- **Options:** issue one key per device and check the device id against it. Or accept the single-owner trust model and document it.

### B2. Leader has no connection limits or pre-auth timeouts

- **Impact:** each connection gets a thread, and the key is checked only after the request is read. A client can hold many open sockets. Read timeouts exist only on the device side.
- **Options:** cap concurrent connections, add read timeouts on the leader, and reject requests with a bad key before reading the body.

### B3. The key is visible to the service's environment

- **Impact:** the service reads `API_KEY` from its own environment at startup. Changing the key needs a restart. `any auth` also needs `API_KEY` in its own environment, which may differ from the service's.
- **Options:** store the key in a file with `0600` permissions under `$ANY_HOME`, or keep env-only and document the restart.

## C. Robustness

### C1. The service mutex is held during a clone

- **Impact:** a slow clone blocks every other local request, including the TUI's refresh and list calls. Background sync uses its own connection, so it is not affected.
- **Options:** run the clone outside the lock by inserting the row first with status `cloning`, then updating it.

### C2. Changes log grows without limit on the leader

- **Impact:** `changes` is append-only and never compacted. Each device pulls from its cursor, so the table grows with every edit forever.
- **Options:** compact after every device's cursor passes a sequence, or keep the log and add a snapshot endpoint.

### C3. Offline owner makes its threads unreachable

- **Impact:** other devices can list an owner's threads, but cannot open or change them, and the TUI does not say why. No device can take over a thread.
- **Options:** show "owned by device X (offline?)" in the TUI, and decide whether ownership can transfer.

### C4. `any stop` sends SIGTERM with no graceful shutdown

- **Impact:** a sync push in progress can be cut off mid-request. The outbox is safe (rows are acked only after the leader confirms), but the next run repeats the work.
- **Options:** add a shutdown route or a signal handler that finishes the current sync.

### C5. Failed threads have no retry

- **Impact:** a thread whose clone failed stays as `failed`. The only action is delete. The user must create a new thread.
- **Options:** add a retry action, or keep delete-only and document it.

### C6. Paste split across reads

- **Impact:** a multi-byte UTF-8 character split across two terminal reads is decoded as `Other`. Long pastes can lose characters.
- **Options:** buffer incomplete UTF-8 tails between reads.

## D. Platform and build

### D1. The build needs system `cc` and `ar`

- **Impact:** SQLite is compiled by `build.rs` with whatever `cc` is on the machine. Nothing pins the compiler, so builds may differ between machines.
- **Options:** pin the C toolchain through `mise` (for example `gcc` via a mise tool entry, if one exists), or check the version in `build.rs` and fail early.

### D2. Termios layout is only checked for glibc on x86_64 and aarch64

- **Impact:** `any-tty` hard-codes the glibc `struct termios` layout. Musl or other architectures would corrupt memory silently.
- **Options:** add a compile-time check, or a runtime test against `tcgetattr` output, or restrict the crate with `cfg` to the verified targets.

### D3. io_uring not used

- **Impact:** the owner allowed io_uring as an optional optimization. Nothing needs it yet, so it is not built.
- **Next:** only if the leader shows I/O limits under load.

### D4. No service install for the VPS

- **Impact:** `any leader` runs in the foreground. There is no systemd unit, no restart policy, and no log rotation.
- **Next:** write a unit file and an install task in `mise.toml`.

## E. Product polish

### E1. No sync or leader status in the TUI

- **Impact:** the TUI does not show whether the leader is reachable or when the last sync ran. Sync errors appear only in the status line after a manual action.
- **Options:** add a header field with last-sync time and state, and show background sync failures.

### E2. Thread detail shows owner id only

- **Impact:** the owner is shown as a raw 32-character id. The mockup in `mockups/tui-threads.html` shows a model field and a running state that the code does not implement.
- **Next:** resolve the device id to a name, and add a model or state field once the agent exists.

### E3. Clones use full copies

- **Impact:** `--no-hardlinks` gives full isolation, but each thread copies the whole repository. Large repos use a lot of disk.
- **Options:** keep full copies, or use `--shared` with the risk noted in the architecture doc.

### E4. Thread branch is not removed on delete

- **Impact:** deleting a thread removes the clone directory. The `any/<id>` branch only exists inside that clone, so nothing is left behind. No remote branch is created, so nothing is left on the git host. Confirm this when real pushes exist.

## F. Tests and process

### F1. The success metric is not measured

- **Impact:** the "under 2 minutes on a fresh VM" check is not scripted. `mise run e2e` covers two devices on localhost only.
- **Next:** script a fresh-VM run once A1 and A2 are decided.

### F2. The TUI is covered only by unit tests and a manual pty run

- **Impact:** the pty run was done by hand. `mise run check` does not drive the TUI, and nothing automated covers raw mode.
- **Options:** add a pty-driven test to `mise run e2e`.

### F3. Clippy restriction lints are chosen by hand

- **Impact:** the workspace enables pedantic and nursery in full and a set of restriction lints. The owner asked for "very strict". The full `restriction` group conflicts with itself, so it is not enabled.
- **Next:** review the restriction list with the owner.

### F4. Only local-path repos are tested for clones

- **Impact:** the `https://` clone path is untested. The `GIT_CONFIG` header path is exercised only in code review.

### F5. Nothing is committed

- **Impact:** the whole implementation is untracked in git. There is one initial commit.
- **Next:** the owner decides the commit boundary.

## G. Config decisions the owner made that need a check

### G1. Fourth configuration value

- **Impact:** the owner allowed only the three secrets plus defaults. The leader address is a fourth value and has no default. It is stored in `$ANY_HOME/config` by `any auth`, not as a secret.
- **Options:** keep it in the config file, or require `ANY_LEADER` in the environment only.

### G2. `ANY_LISTEN` and `ANY_HOME` are extra env vars

- **Impact:** both have defaults. They are documented in `02-architecture.md`. If the owner wants only the three secrets as env vars, these move to a config file.
