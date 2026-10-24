# Program Design: any

## Files

- `Cargo.toml`: workspace, `[workspace.lints]` (strict clippy, deny `allow` attributes).
- `mise.toml`: pinned Rust, tasks `build`, `test`, `lint`, `check`, `run`.
- `crates/any-sqlite/`: unsafe. `build.rs` compiles `vendor/sqlite3.c` with `cc` (a system command, no crate), `src/lib.rs` wraps the FFI in a safe `Connection` API.
- `crates/any-tty/`: unsafe. termios raw mode and window size for the TUI.
- `crates/any-core/`: safe. `Thread`, `ThreadId`, `Owner`, `ThreadStatus`, `Change`. Pure data, no I/O.
- `crates/any-store/`: safe. Device and leader schemas, migrations, outbox, thread repository.
- `crates/any-protocol/`: safe. Minimal HTTP/1.1 request/response types and parser; record escaping for wire lines.
- `crates/any-config/`: safe. `Config` from env and `$ANY_HOME/config`, with defaults.
- `crates/any-workspace/`: safe. Clone a repo into a fresh directory, using `git` as a subprocess.
- `crates/any-service/`: safe. Local unix-socket server, leader TCP server, sync client loop.
- `crates/any-tui/`: safe. Screen model, render to a `Write`, key handling.
- `crates/any/`: binary `any`. CLI parsing and command dispatch.
- `docs/plans/any/`: gate docs.
- `AGENTS.md`: amended to allow SQLite C source as the one exception.

## Types & signatures

```rust
// any-core
pub struct ThreadId(String);            // 32 hex chars
pub struct DeviceId(String);
pub struct Thread {
    pub id: ThreadId,
    pub repo: String,
    pub title: String,
    pub clone_path: String,
    pub status: ThreadStatus,
    pub owner: DeviceId,
    pub deleted: bool,
    pub updated_seq: i64,
}
pub enum ThreadStatus { Ready, Failed }

// any-sqlite
pub struct Connection;                  // not Send+Sync; one per thread
impl Connection {
    pub fn open(path: &Path) -> Result<Self, SqlError>;
    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<u64, SqlError>;
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Rows, SqlError>;
    pub fn transaction<T>(&self, f: impl FnOnce(&Connection) -> Result<T, SqlError>) -> Result<T, SqlError>;
}
pub enum Value { Null, Int(i64), Text(String) }
pub struct Row { /* column values */ }
impl Row { pub fn text(&self, i: usize) -> Result<String, SqlError>; pub fn int(&self, i: usize) -> Result<i64, SqlError>; }

// any-store
pub struct DeviceStore { conn: Connection }
impl DeviceStore {
    pub fn open(path: &Path) -> Result<Self, StoreError>;     // runs migrations
    pub fn device_id(&self) -> Result<DeviceId, StoreError>;
    pub fn create_thread(&self, thread: &Thread) -> Result<(), StoreError>; // writes threads + outbox
    pub fn delete_thread(&self, id: &ThreadId) -> Result<(), StoreError>;   // tombstone + outbox
    pub fn list_threads(&self) -> Result<Vec<Thread>, StoreError>;
    pub fn outbox_after(&self, seq: i64, limit: usize) -> Result<Vec<OutboxRow>, StoreError>;
    pub fn ack_outbox(&self, up_to: i64) -> Result<(), StoreError>;
    pub fn apply_remote(&self, thread: &Thread) -> Result<(), StoreError>;
    pub fn pull_cursor(&self) -> Result<i64, StoreError>;
    pub fn set_pull_cursor(&self, seq: i64) -> Result<(), StoreError>;
}
pub struct LeaderStore { conn: Connection }
impl LeaderStore {
    pub fn open(path: &Path) -> Result<Self, StoreError>;
    pub fn accept_push(&self, device: &DeviceId, rows: &[PushRow]) -> Result<i64, StoreError>; // returns last_device_seq
    pub fn changes_after(&self, seq: i64, limit: usize) -> Result<Vec<Change>, StoreError>;
}

// any-protocol
pub struct Request { pub method: Method, pub path: String, pub headers: Vec<(String, String)>, pub body: Vec<u8> }
pub struct Response { pub status: u16, pub body: Vec<u8> }
pub fn read_request(r: &mut impl BufRead) -> Result<Request, ProtocolError>;
pub fn write_response(w: &mut impl Write, resp: &Response) -> io::Result<()>;
pub fn send(w: &mut impl Write, r: &mut impl BufRead, req: &Request) -> Result<Response, ProtocolError>;
pub fn encode_record(fields: &[&str]) -> String;
pub fn decode_record(line: &str) -> Result<Vec<String>, ProtocolError>;

// any-config
pub struct Config { pub home: PathBuf, pub leader: Option<String>, pub listen: String, pub api_key: Option<String>, pub twig_token: Option<String>, pub opencode_api_key: Option<String> }
impl Config { pub fn load() -> Result<Self, ConfigError>; }

// any-workspace
pub fn clone_thread(repo: &str, dest: &Path, branch: &str, twig_token: Option<&str>) -> Result<(), WorkspaceError>;

// any-service
pub fn serve_local(socket: &Path, state: Arc<LocalState>) -> io::Result<()>;
pub fn serve_leader(listen: &str, store: LeaderStore, api_key: String) -> io::Result<()>;
pub fn sync_once(device: &DeviceStore, leader: &str, api_key: &str) -> Result<SyncReport, SyncError>;

// any-tui
pub struct App { pub threads: Vec<Thread>, pub selected: usize, pub mode: Mode }
pub enum Mode { Browse, ConfirmDelete, NewThread { repo: String, title: String } }
pub enum Key { Up, Down, Enter, Char(char), Esc, Backspace }
pub fn render(app: &App, out: &mut impl Write, size: (u16, u16)) -> io::Result<()>;
pub fn handle_key(app: &mut App, key: Key) -> Action;   // Action: None, Quit, Create, Delete

// any-tty
pub struct RawMode;                      // restores termios on Drop
impl RawMode { pub fn enable(fd: RawFd) -> io::Result<Self>; }
pub fn window_size(fd: RawFd) -> io::Result<(u16, u16)>;
```

## Call stack

- `any` (no args): `Config::load` → `ensure_service` (connect unix socket; else spawn `any service` detached, wait up to 2 s) → `any_tui::run` (RawMode, loop: `GET /v1/threads`, render, read key, `handle_key`, perform action via HTTP).
- `any service`: `Config::load` → `DeviceStore::open` → thread: `serve_local` ; if leader: thread `sync loop` (`sync_once` every 5 s).
- `create_thread` (service route): `clone_thread` → `DeviceStore::create_thread`.
- `sync_once`: `outbox_after` → `send POST /v1/push` → `ack_outbox` → `send GET /v1/changes` → `apply_remote` per change → `set_pull_cursor`.
- `any leader`: `LeaderStore::open` → `serve_leader`. Push handler: `accept_push`; changes handler: `changes_after`.

## Test plan

- `any-sqlite`: `open_and_query_roundtrip` (text and int bind + read), `transaction_rolls_back_on_error`.
- `any-protocol`: `record_roundtrip_with_tabs_newlines_backslashes`, `request_parses_content_length_body`, `response_writes_status_line_and_length`, `rejects_missing_content_length_on_post`.
- `any-store`: `create_thread_writes_outbox`, `delete_thread_tombstones_and_outboxes`, `apply_remote_skips_own_threads`, `outbox_ack_removes_rows`, `leader_rejects_non_owner_push`, `leader_push_is_idempotent_by_device_seq`, `changes_after_returns_only_newer`.
- `any-config`: `defaults_use_xdg_data_home`, `env_overrides_leader`.
- `any-workspace`: `clone_creates_fresh_clone_per_thread` (local bare repo fixture in a temp dir).
- `any-service`: `local_api_create_list_delete` (over a unix socket in a temp dir), `two_devices_sync_through_leader` (leader on 127.0.0.1:0, two device stores, one creates, other sees after `sync_once`).
- `any-tui`: `down_moves_selection_clamped`, `d_then_y_requests_delete`, `d_then_n_cancels`, `render_shows_titles_and_selection_marker`.

## Least confident decisions

1. Single-writer per thread (owner device) instead of merging concurrent edits. It avoids conflicts by construction, but a thread can only be modified on its owner device.
2. Leader speaks plain HTTP. Security depends on the VPS network layer until TLS is available.
3. `termios` FFI uses the glibc struct layout on x86_64 and aarch64 Linux.
4. `any` leader address is stored in `$ANY_HOME/config`, not an env var. The brief allowed only three env vars, so this is a fourth piece of state, not a fourth secret.
5. Threads are cloned on the owner device only. Other devices list them but cannot open them.
