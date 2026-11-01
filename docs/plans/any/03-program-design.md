# Program Design: any

## Files

- `build.zig`: one executable (`any`), one test target, the vendored SQLite and
  BearSSL C sources, and a `translate-c` module for the BearSSL headers.
- `build.zig.zon`: package metadata, no dependencies.
- `mise.toml`: pinned Zig 0.17.0, tasks `build`, `test`, `lint`, `check`, `run`,
  `install`, `e2e`.
- `vendor/src/sqlite3.c`, `vendor/src/bearssl_shim.c`: the approved C sources.
- `vendor/bearssl-0.6/`: BearSSL, compiled by `build.zig`.
- `src/sqlite.zig`: the only SQLite FFI. `Connection`, prepared statements,
  `Value` results, borrowed `Param` inputs, and transactions.
- `src/tty.zig`: Linux termios raw mode, window size, SIGTERM flag.
- `src/core.zig`: `Thread`, ids, `ThreadStatus`, titles, random ids, SHA-256.
- `src/store.zig`: device and leader schemas, migrations, outbox, change log.
- `src/protocol.zig`: HTTP/1.1 framing and record escaping for wire lines.
- `src/config.zig`: `$ANY_HOME`, the leader address, the device key.
- `src/workspace.zig`: clone a repo into a fresh directory, using `git`.
- `src/service.zig`: thread operations, local unix-socket server, leader, sync.
- `src/client.zig`: client for the local unix-socket API.
- `src/net.zig`: resolve a host and try every returned address.
- `src/tls.zig`: BearSSL client, system trust store, minimal HTTPS POST.
- `src/tui.zig`: screen model, rendering to bytes, key decoding.
- `src/commands.zig`: command implementations and the TUI event loop.
- `src/cli.zig`: CLI parsing. `src/main.zig`: entry point.
- `docs/plans/any/`: gate docs.
- `AGENTS.md`: the two C exceptions are recorded there.

## Types & signatures

```zig
// core.zig
pub const ThreadStatus = enum { cloning, ready, failed };
pub const Thread = struct {
    id: []u8, repo: []u8, title: []u8, clone_path: []u8,
    status: ThreadStatus, owner: []u8, deleted: bool,
};

// sqlite.zig
pub const Connection = struct { /* opaque SQLite handle */ };
pub fn open(gpa: Allocator, path: []const u8) !Connection;
pub fn execute(self: *Connection, gpa: Allocator, sql: []const u8, params: []const Param) !i64;
pub fn query(self: *Connection, gpa: Allocator, sql: []const u8, params: []const Param) ![]Row;
pub fn transaction(self: *Connection, gpa: Allocator, context: anytype, body: anytype) !T;
pub const Value = union(enum) { null, integer: i64, text: []u8 };
pub const Param = union(enum) { null, integer: i64, text: []const u8 };
pub const Row = struct { pub fn text(self: Row, i: usize) ![]const u8; pub fn int(self: Row, i: usize) !i64 };

// store.zig
pub const DeviceStore = struct {
    pub fn open(gpa: Allocator, path: []const u8) !DeviceStore;
    pub fn deviceId(self: *DeviceStore) ![]u8;
    pub fn createThread(self: *DeviceStore, thread: core.Thread) !void;
    pub fn updateThread(self: *DeviceStore, thread: core.Thread) !void;
    pub fn markDeleted(self: *DeviceStore, thread: core.Thread) !void;
    pub fn listThreads(self: *DeviceStore) ![]core.Thread;
    pub fn outboxAfter(self: *DeviceStore, seq: i64, limit: i64) ![]OutboxRow;
    pub fn ackOutbox(self: *DeviceStore, up_to: i64) !void;
    pub fn applyRemote(self: *DeviceStore, thread: core.Thread) !bool;
    pub fn pullCursor(self: *DeviceStore) !i64;
    pub fn setPullCursor(self: *DeviceStore, seq: i64) !void;
};
pub const LeaderStore = struct {
    pub fn open(gpa: Allocator, io: std.Io, path: []const u8) !LeaderStore;
    pub fn acceptPush(self: *LeaderStore, device: []const u8, rows: []const PushRow) !PushAck;
    pub fn changesAfter(self: *LeaderStore, seq: i64, limit: i64) ![]Change;
};

// protocol.zig
pub const Request = struct { method: Method, path: []u8, headers: []Header, body: []u8 };
pub const Response = struct { status: u16, body: []u8 };
pub fn readRequest(conn: *Conn, gpa: Allocator) !?Request;
pub fn writeResponse(conn: *Conn, gpa: Allocator, response: Response) !void;
pub fn roundTrip(conn: *Conn, gpa: Allocator, request: Request) !Response;
pub fn encodeRecord(gpa: Allocator, fields: []const []const u8) ![]u8;
pub fn decodeRecord(gpa: Allocator, line: []const u8) ![][]u8;

// config.zig
pub const Config = struct {
    gpa: Allocator, io: std.Io, env: *const std.process.Environ.Map,
    home: []u8, listen: []u8, /* secrets and leader */
};

// workspace.zig
pub fn cloneThread(gpa, io, env, repo, dest, branch, twig_token) !void;

// service.zig
pub fn serveLocal(gpa, io, socket, shared: *Shared) !void;
pub fn serveLeader(gpa, io, listen, store: *store.LeaderStore) !void;
pub fn syncOnce(gpa, io, env, store: *store.DeviceStore, leader, api_key) !SyncReport;

// tui.zig
pub const App = struct { threads: []core.Thread, selected: usize, mode: Mode };
pub enum Mode { browse, new_thread, confirm_delete };
pub fn render(gpa, app: *const App, width: u16, height: u16) ![]u8;
pub fn handleKey(gpa, app: *App, key: Key) !Action;

// tty.zig
pub const RawMode = struct { pub fn enable(fd) !RawMode; pub fn deinit(self: *RawMode) void };
pub fn windowSize(fd) !Size;
```

## Call stack

- `any` (no args): `Config.load` → `ensureService` (connect unix socket; else
  spawn `any service` detached, wait up to 5 s) → `runTui` (raw mode, loop:
  `GET /v1/threads`, render, read key, `handleKey`, perform action via HTTP).
- `any service`: `Config.load` → `Shared` with `Service.open` → `serveLocal`;
  a background thread runs `syncTick` every 5 s when a leader is configured.
- `create_thread` (service route): `startThread` under the mutex, `cloneThread`
  outside it, then `finishThread` under the mutex.
- `syncOnce`: `outboxAfter` → `POST /v1/push` → `ackOutbox` →
  `GET /v1/changes` → `applyRemote` per change → `setPullCursor`.
- `any leader`: `LeaderStore.open` → `serveLeader`. Push handler: `acceptPush`;
  changes handler: `recordPull`, `compact`, `changesAfter`.
- `any thread ask`: TLS handshake with the system CA bundle, POST the Messages
  API request, store both messages in SQLite when the id parses.

## Test plan

- `sqlite.zig`: open/query roundtrip, NULL reads as NULL, transaction rollback,
  invalid SQL reports an error.
- `protocol.zig`: record escaping roundtrip, unknown escapes, request/response
  over a pipe, thread and status records, oversized input.
- `store.zig`: device id is stable, thread plus outbox, remote vs own writes,
  idempotent push, non-owner rejection, key lookup, compaction.
- `config.zig`: XDG and HOME defaults, no home is an error, private device key,
  leader file and env override.
- `workspace.zig`: token origin is only the repo host, missing clone is ignored.
- `service.zig`: leader address default port and https rejection.
- `tui.zig`: selection movement, key decoding, render width, split UTF-8.
- `tls.zig`: PEM whitespace is ignored by the base64 decoder.
- `commands.zig`: the systemd unit runs the leader with its home and address.
- `mise run e2e`: a leader and two devices on localhost through the real binary,
  including ownership, tombstones, revocation, and the TUI in a pty.

## Least confident decisions

1. Single-writer per thread (owner device) instead of merging concurrent edits.
   It avoids conflicts by construction, but a thread can only be modified on its
   owner device.
2. The leader speaks plain HTTP. Security depends on the VPS network layer
   (Tailscale) until the leader itself gets TLS.
3. SQLite connections use `SQLITE_OPEN_NOMUTEX`; callers serialize access with
   a mutex, and sync uses its own connection.
4. `any` stores the leader address in `$ANY_HOME/config`, not an env var.
5. Threads are cloned on the owner device only. Other devices list them but
   cannot open them.
