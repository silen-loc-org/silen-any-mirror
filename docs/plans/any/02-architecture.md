# Architecture: any

## Fit

Greenfield. This is the first code in the repository. Layout:

- One Zig 0.17 project, `build.zig`, std-only Zig. AGENTS.md allows two C exceptions: SQLite (`vendor/src/sqlite3.c`) and BearSSL (`vendor/bearssl-0.6/`), both compiled by `build.zig`.
- Raw pointers and `extern` calls live only in `src/sqlite.zig`, `src/tls.zig`, and `src/tty.zig`. Every other module stays in ordinary Zig.
- `any` is the only binary. It runs as a client (default: ensure the service is up, then open the TUI), as the local service (`any service`), or as the leader (`any leader`).
- The Zig rewrite replaced the former Rust workspace. The endpoints, database schemas, and wire records are unchanged.

## Endpoints

Two transports, one HTTP/1.1 router (`src/protocol.zig`):

- Local service, unix socket `$ANY_HOME/any.sock`:
  - `GET /v1/threads`: list threads.
  - `POST /v1/threads`: create thread (body: repo, title).
  - `DELETE /v1/threads/<id>`: delete thread.
  - `POST /v1/sync`: sync with the leader now (needs a leader and `API_KEY`).
- Leader, TCP (default `0.0.0.0:7447`), all routes require `Authorization: Bearer <API_KEY>`:
  - `POST /v1/push`: device uploads its outbox (idempotent by device sequence).
  - `GET /v1/changes?after=<seq>`: pull changes after a leader sequence.
  - `GET /v1/health`: unauthenticated liveness check.
- Sync and CLI paths: `any sync`, `any auth <url>`, `any leader`, `any service`, `any stop` (see `00-status.md`).

## Data

Device database (`$ANY_HOME/any.db`, SQLite):

- `threads(id TEXT PK, repo TEXT, title TEXT, clone_path TEXT, status TEXT, owner TEXT, deleted INTEGER, updated_seq INTEGER)`
  - `owner` is the device that created the thread. Only the owner writes its clone and its row.
- `outbox(seq INTEGER PK AUTOINCREMENT, thread_id TEXT, owner TEXT, repo TEXT, title TEXT, clone_path TEXT, status TEXT, deleted INTEGER)`: every local change, waiting to be pushed.
- `sync_state(key TEXT PK, value TEXT)`: `device_id`, `pull_cursor`, `push_acked`.

Leader database (`$ANY_HOME/leader.db`):

- `devices(id TEXT PK, last_device_seq INTEGER)`: idempotency for pushes.
- `changes(seq INTEGER PK AUTOINCREMENT, owner TEXT, thread_id TEXT, repo TEXT, title TEXT, clone_path TEXT, status TEXT, deleted INTEGER)`: append-only log. Pulls read this.
- `threads(id TEXT PK, owner TEXT, ...)`: latest state per thread, used to reject writes from non-owners.

Queries that hit them:

- `SELECT * FROM threads WHERE deleted = 0 ORDER BY updated_seq DESC`
- `INSERT INTO outbox (...) VALUES (...)`
- `SELECT seq, ... FROM outbox ORDER BY seq LIMIT ?`
- `SELECT seq, ... FROM changes WHERE seq > ? ORDER BY seq LIMIT ?`
- `UPDATE devices SET last_device_seq = ? WHERE id = ?`

## Flow

Create thread (local):

1. TUI or CLI calls `POST /v1/threads` on the unix socket.
2. Service generates a random id, runs `git clone <repo> $ANY_HOME/clones/<id>`, and creates branch `any/<id>`. Clones use `GIT_CONFIG_*` env vars for `TWIG_TOKEN`, never argv.
3. Service writes `threads` and `outbox` in one SQLite transaction.

Sync (background loop in the service, every 5 s, only when a leader is configured):

1. Push: read `outbox` rows after `push_acked`, send to `POST /v1/push` with `device_id` and `device_seq` per row. Leader rejects rows whose owner is another device, accepts the rest, and returns `last_device_seq`. Device deletes acknowledged outbox rows.
2. Pull: `GET /v1/changes?after=pull_cursor`. For each change whose owner is not this device, upsert into `threads`. Advance `pull_cursor`.

Delete thread: owner marks the row `deleted = 1`, removes the clone directory, and writes an outbox row. Other devices see the tombstone on the next pull.

## External

- Env vars (values never stored in the repo):
  - `API_KEY`: device-to-leader bearer token. Required for sync only.
  - `OPENCODE_API_KEY`: model API key. Read, not used until the agent slice.
  - `TWIG_TOKEN`: git host token. Used for `git clone` over HTTP via `GIT_CONFIG` env.
  - `ANY_HOME`: data dir. Default `$XDG_DATA_HOME/any`, else `$HOME/.local/share/any`.
  - `ANY_LEADER`: leader URL, e.g. `http://vps.example:7447`. Default: read from `$ANY_HOME/config`, written by `any auth <url>`. There is no default host.
  - `ANY_LISTEN`: leader listen address. Default `0.0.0.0:7447`.
- No webhooks.
- Known gap: no TLS in std. The leader speaks plain HTTP. Put it behind a TLS terminator or a WireGuard/Tailscale link on the VPS. The model API call (HTTPS) is not in this scope yet.
