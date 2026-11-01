//! SQLite-backed storage. The device store holds this machine's threads and the
//! outbox. The leader store holds the change log that devices pull from.
const std = @import("std");
const Allocator = std.mem.Allocator;
const core = @import("core.zig");
const sqlite = @import("sqlite.zig");

pub const StoreError = error{
    Sqlite,
    InvalidId,
    InvalidStatus,
    InvalidText,
    OutOfMemory,
    Refused,
    MissingColumn,
    NotText,
    NotInteger,
};

pub const THREAD_COLUMNS = "id, repo, title, clone_path, status, owner, deleted";

const UPSERT_THREAD =
    \\INSERT INTO threads (id, repo, title, clone_path, status, owner, deleted)
    \\VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    \\ON CONFLICT(id) DO UPDATE SET
    \\    repo = excluded.repo,
    \\    title = excluded.title,
    \\    clone_path = excluded.clone_path,
    \\    status = excluded.status,
    \\    owner = excluded.owner,
    \\    deleted = excluded.deleted
;

const INSERT_OUTBOX =
    \\INSERT INTO outbox (thread_id, repo, title, clone_path, status, owner, deleted)
    \\VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
;

/// Column parameters for `UPSERT_THREAD` and for the change tables, in column order.
fn threadParams(thread: core.Thread) [7]sqlite.Param {
    return .{
        .{ .text = thread.id },
        .{ .text = thread.repo },
        .{ .text = thread.title },
        .{ .text = thread.clone_path },
        .{ .text = thread.status.asStr() },
        .{ .text = thread.owner },
        .{ .integer = if (thread.deleted) 1 else 0 },
    };
}

/// Reads a thread from a row whose first seven columns follow `THREAD_COLUMNS`.
fn threadFromRow(gpa: Allocator, row: sqlite.Row, offset: usize) StoreError!core.Thread {
    const id = try row.text(offset);
    _ = core.parseId(id) catch return error.InvalidId;
    const owner = try row.text(offset + 5);
    _ = core.parseId(owner) catch return error.InvalidId;
    const status = core.ThreadStatus.parse(try row.text(offset + 4)) catch return error.InvalidStatus;
    return core.Thread.init(
        gpa,
        id,
        try row.text(offset + 1),
        try row.text(offset + 2),
        try row.text(offset + 3),
        status,
        owner,
        (try row.int(offset + 6)) != 0,
    );
}

fn migrateSteps(conn: *sqlite.Connection, gpa: Allocator, steps: []const []const u8) !void {
    const rows = try conn.query(gpa, "PRAGMA user_version", &.{});
    defer sqlite.freeRows(gpa, rows);
    const version: i64 = if (rows.len > 0) rows[0].int(0) catch 0 else 0;
    for (steps, 0..) |ddl, index| {
        const number: i64 = @intCast(index + 1);
        if (number <= version) continue;
        try conn.executeBatch(gpa, "BEGIN IMMEDIATE");
        conn.executeBatch(gpa, ddl) catch |err| {
            conn.executeBatch(gpa, "ROLLBACK") catch {};
            return err;
        };
        const pragma = try std.fmt.allocPrint(gpa, "PRAGMA user_version = {d}", .{number});
        defer gpa.free(pragma);
        conn.executeBatch(gpa, pragma) catch |err| {
            conn.executeBatch(gpa, "ROLLBACK") catch {};
            return err;
        };
        conn.executeBatch(gpa, "COMMIT") catch |err| {
            conn.executeBatch(gpa, "ROLLBACK") catch {};
            return err;
        };
    }
}

pub const DeviceEntry = struct {
    id: []u8,
    name: []u8,
    last_seen: i64,
};

pub fn freeDevices(gpa: Allocator, devices: []DeviceEntry) void {
    for (devices) |device| {
        gpa.free(device.id);
        gpa.free(device.name);
    }
    gpa.free(devices);
}

/// One queued change, waiting to be pushed to the leader.
pub const OutboxRow = struct {
    /// Device-local sequence number. Increases with every local change.
    seq: i64,
    /// The thread state after the change.
    thread: core.Thread,

    pub fn deinit(self: *OutboxRow, gpa: Allocator) void {
        self.thread.deinit(gpa);
        self.* = undefined;
    }
};

pub fn freeOutbox(gpa: Allocator, rows: []OutboxRow) void {
    for (rows) |*row| row.deinit(gpa);
    gpa.free(rows);
}

const DEVICE_SCHEMA_V1 =
    \\CREATE TABLE threads (
    \\    id TEXT PRIMARY KEY,
    \\    repo TEXT NOT NULL,
    \\    title TEXT NOT NULL,
    \\    clone_path TEXT NOT NULL,
    \\    status TEXT NOT NULL,
    \\    owner TEXT NOT NULL,
    \\    deleted INTEGER NOT NULL DEFAULT 0
    \\);
    \\CREATE TABLE outbox (
    \\    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    \\    thread_id TEXT NOT NULL,
    \\    repo TEXT NOT NULL,
    \\    title TEXT NOT NULL,
    \\    clone_path TEXT NOT NULL,
    \\    status TEXT NOT NULL,
    \\    owner TEXT NOT NULL,
    \\    deleted INTEGER NOT NULL
    \\);
    \\CREATE TABLE sync_state (
    \\    key TEXT PRIMARY KEY,
    \\    value TEXT NOT NULL
    \\);
;

const DEVICE_SCHEMA_V2 =
    \\CREATE TABLE device_names (
    \\    id TEXT PRIMARY KEY,
    \\    name TEXT NOT NULL
    \\);
;

const DEVICE_SCHEMA_V3 =
    \\ALTER TABLE device_names ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;
;

const DEVICE_SCHEMA_V4 =
    \\CREATE TABLE messages (
    \\    id INTEGER PRIMARY KEY AUTOINCREMENT,
    \\    thread_id TEXT NOT NULL,
    \\    role TEXT NOT NULL,
    \\    content TEXT NOT NULL
    \\);
;

const DEVICE_ID_KEY = "device_id";
const PULL_CURSOR_KEY = "pull_cursor";

/// The store on one device.
pub const DeviceStore = struct {
    gpa: Allocator,
    conn: sqlite.Connection,

    /// Opens or creates the device database at `path` and migrates it.
    pub fn open(gpa: Allocator, path: []const u8) !DeviceStore {
        var conn = try sqlite.Connection.open(gpa, path);
        errdefer conn.close();
        try conn.executeBatch(gpa, "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;");
        try migrateSteps(&conn, gpa, &.{ DEVICE_SCHEMA_V1, DEVICE_SCHEMA_V2, DEVICE_SCHEMA_V3, DEVICE_SCHEMA_V4 });
        return .{ .gpa = gpa, .conn = conn };
    }

    pub fn close(self: *DeviceStore) void {
        self.conn.close();
        self.* = undefined;
    }

    /// Replaces this device's id with `id`, as set by `any auth`.
    pub fn adoptDeviceId(self: *DeviceStore, id: []const u8) !void {
        const rows = try self.conn.query(self.gpa, "SELECT (SELECT COUNT(*) FROM threads) + (SELECT COUNT(*) FROM outbox)", &.{});
        defer sqlite.freeRows(self.gpa, rows);
        const used: i64 = if (rows.len > 0) rows[0].int(0) catch 0 else 0;
        if (used > 0) return error.Refused;
        try self.setState(DEVICE_ID_KEY, id);
    }

    /// Replaces the table of known devices.
    pub fn replaceDevices(self: *DeviceStore, entries: []const DeviceEntry) !void {
        const Context = struct {
            gpa: Allocator,
            devices: []const DeviceEntry,
        };
        const context = Context{ .gpa = self.gpa, .devices = entries };
        const Runner = struct {
            fn run(ctx: Context, tx: *sqlite.Connection) !void {
                _ = try tx.execute(ctx.gpa, "DELETE FROM device_names", &.{});
                for (ctx.devices) |device| {
                    _ = try tx.execute(ctx.gpa, "INSERT INTO device_names (id, name, last_seen) VALUES (?1, ?2, ?3)", &.{
                        .{ .text = device.id },
                        .{ .text = device.name },
                        .{ .integer = device.last_seen },
                    });
                }
            }
        };
        try self.conn.transaction(self.gpa, context, Runner.run);
    }

    /// Returns every known device as `(id, name, last seen)`, sorted by name.
    pub fn devices(self: *DeviceStore) ![]DeviceEntry {
        const rows = try self.conn.query(self.gpa, "SELECT id, name, last_seen FROM device_names ORDER BY name, id", &.{});
        defer sqlite.freeRows(self.gpa, rows);
        const list = try self.gpa.alloc(DeviceEntry, rows.len);
        errdefer freeDevices(self.gpa, list);
        for (rows, 0..) |row, index| {
            _ = core.parseId(try row.text(0)) catch return error.InvalidId;
            list[index] = .{
                .id = try self.gpa.dupe(u8, try row.text(0)),
                .name = try self.gpa.dupe(u8, try row.text(1)),
                .last_seen = try row.int(2),
            };
        }
        return list;
    }

    /// Returns a value stored with `setState`.
    pub fn state(self: *DeviceStore, key: []const u8) !?[]u8 {
        const rows = try self.conn.query(self.gpa, "SELECT value FROM sync_state WHERE key = ?1", &.{.{ .text = key }});
        defer sqlite.freeRows(self.gpa, rows);
        if (rows.len == 0) return null;
        return try self.gpa.dupe(u8, try rows[0].text(0));
    }

    /// Stores a value under `key`, replacing any earlier one.
    pub fn setState(self: *DeviceStore, key: []const u8, value: []const u8) !void {
        _ = try self.conn.execute(self.gpa, "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", &.{ .{ .text = key }, .{ .text = value } });
    }

    /// Returns this device's id, creating and saving it on first use.
    pub fn deviceId(self: *DeviceStore) ![]u8 {
        const rows = try self.conn.query(self.gpa, "SELECT value FROM sync_state WHERE key = ?1", &.{.{ .text = DEVICE_ID_KEY }});
        defer sqlite.freeRows(self.gpa, rows);
        if (rows.len > 0) {
            const id = try rows[0].text(0);
            _ = core.parseId(id) catch return error.InvalidId;
            return try self.gpa.dupe(u8, id);
        }
        const id = try core.generateId(self.gpa);
        errdefer self.gpa.free(id);
        try self.setState(DEVICE_ID_KEY, id);
        return id;
    }

    pub fn createThread(self: *DeviceStore, thread: core.Thread) !void {
        return self.writeWithOutbox(thread);
    }

    pub fn updateThread(self: *DeviceStore, thread: core.Thread) !void {
        return self.writeWithOutbox(thread);
    }

    /// Returns one thread by id, including tombstones.
    pub fn getThread(self: *DeviceStore, id: []const u8) !?core.Thread {
        const sql = try std.fmt.allocPrint(self.gpa, "SELECT {s} FROM threads WHERE id = ?1", .{THREAD_COLUMNS});
        defer self.gpa.free(sql);
        const rows = try self.conn.query(self.gpa, sql, &.{.{ .text = id }});
        defer sqlite.freeRows(self.gpa, rows);
        if (rows.len == 0) return null;
        return try threadFromRow(self.gpa, rows[0], 0);
    }

    /// Marks a thread deleted and queues the tombstone for sync, in one transaction.
    pub fn markDeleted(self: *DeviceStore, thread: core.Thread) !void {
        var tombstone = try thread.dupe(self.gpa);
        defer tombstone.deinit(self.gpa);
        tombstone.deleted = true;
        return self.writeWithOutbox(tombstone);
    }

    /// Lists threads that are not deleted, newest first.
    pub fn listThreads(self: *DeviceStore) ![]core.Thread {
        const sql = try std.fmt.allocPrint(self.gpa, "SELECT {s} FROM threads WHERE deleted = 0 ORDER BY rowid DESC", .{THREAD_COLUMNS});
        defer self.gpa.free(sql);
        const rows = try self.conn.query(self.gpa, sql, &.{});
        defer sqlite.freeRows(self.gpa, rows);
        const threads = try self.gpa.alloc(core.Thread, rows.len);
        errdefer core.freeThreads(self.gpa, threads);
        for (rows, 0..) |row, index| {
            threads[index] = try threadFromRow(self.gpa, row, 0);
        }
        return threads;
    }

    /// Returns queued changes after `after_seq`, oldest first, at most `limit` rows.
    pub fn outboxAfter(self: *DeviceStore, after_seq: i64, limit: i64) ![]OutboxRow {
        const rows = try self.conn.query(
            self.gpa,
            "SELECT seq, thread_id, repo, title, clone_path, status, owner, deleted FROM outbox WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            &.{ .{ .integer = after_seq }, .{ .integer = limit } },
        );
        defer sqlite.freeRows(self.gpa, rows);
        const out = try self.gpa.alloc(OutboxRow, rows.len);
        errdefer freeOutbox(self.gpa, out);
        for (rows, 0..) |row, index| {
            out[index] = .{
                .seq = try row.int(0),
                .thread = try threadFromRow(self.gpa, row, 1),
            };
        }
        return out;
    }

    /// Removes outbox rows the leader has accepted, up to and including `up_to`.
    pub fn ackOutbox(self: *DeviceStore, up_to: i64) !void {
        _ = try self.conn.execute(self.gpa, "DELETE FROM outbox WHERE seq <= ?1", &.{.{ .integer = up_to }});
    }

    /// Applies a thread state that another device owns. Threads this device owns are never overwritten.
    pub fn applyRemote(self: *DeviceStore, thread: core.Thread) !bool {
        const me = try self.deviceId();
        defer self.gpa.free(me);
        if (std.mem.eql(u8, thread.owner, me)) return false;
        const params = threadParams(thread);
        _ = try self.conn.execute(self.gpa, UPSERT_THREAD, params[0..]);
        return true;
    }

    /// Returns the last leader sequence this device has pulled.
    pub fn pullCursor(self: *DeviceStore) !i64 {
        const rows = try self.conn.query(self.gpa, "SELECT value FROM sync_state WHERE key = ?1", &.{.{ .text = PULL_CURSOR_KEY }});
        defer sqlite.freeRows(self.gpa, rows);
        if (rows.len == 0) return 0;
        const text = try rows[0].text(0);
        return std.fmt.parseInt(i64, text, 10) catch 0;
    }

    /// Saves the last leader sequence this device has pulled.
    pub fn setPullCursor(self: *DeviceStore, seq: i64) !void {
        const text = try std.fmt.allocPrint(self.gpa, "{d}", .{seq});
        defer self.gpa.free(text);
        try self.setState(PULL_CURSOR_KEY, text);
    }

    /// Appends a message to a thread's conversation.
    pub fn appendMessage(self: *DeviceStore, thread_id: []const u8, role: []const u8, content: []const u8) !void {
        _ = try self.conn.execute(self.gpa, "INSERT INTO messages (thread_id, role, content) VALUES (?1, ?2, ?3)", &.{
            .{ .text = thread_id },
            .{ .text = role },
            .{ .text = content },
        });
    }

    /// Returns the messages of a thread in order, as `(role, content)`.
    pub const Message = struct { role: []u8, content: []u8 };
    pub fn messages(self: *DeviceStore, thread_id: []const u8) ![]Message {
        const rows = try self.conn.query(self.gpa, "SELECT role, content FROM messages WHERE thread_id = ?1 ORDER BY id", &.{.{ .text = thread_id }});
        defer sqlite.freeRows(self.gpa, rows);
        const out = try self.gpa.alloc(Message, rows.len);
        errdefer {
            for (out) |message| {
                self.gpa.free(message.role);
                self.gpa.free(message.content);
            }
            self.gpa.free(out);
        }
        for (rows, 0..) |row, index| {
            out[index] = .{
                .role = try self.gpa.dupe(u8, try row.text(0)),
                .content = try self.gpa.dupe(u8, try row.text(1)),
            };
        }
        return out;
    }

    fn writeWithOutbox(self: *DeviceStore, thread: core.Thread) !void {
        const Context = struct {
            gpa: Allocator,
            thread: core.Thread,
        };
        const context = Context{ .gpa = self.gpa, .thread = thread };
        const Runner = struct {
            fn run(ctx: Context, tx: *sqlite.Connection) !void {
                const params = threadParams(ctx.thread);
                _ = try tx.execute(ctx.gpa, UPSERT_THREAD, params[0..]);
                _ = try tx.execute(ctx.gpa, INSERT_OUTBOX, params[0..]);
            }
        };
        try self.conn.transaction(self.gpa, context, Runner.run);
    }
};

pub const LeaderDevice = struct {
    id: []u8,
    name: []u8,
    last_seen: i64,
};

pub fn freeLeaderDevices(gpa: Allocator, devices: []LeaderDevice) void {
    for (devices) |device| {
        gpa.free(device.id);
        gpa.free(device.name);
    }
    gpa.free(devices);
}

/// One change pushed by a device. `device_seq` is the device's outbox sequence.
pub const PushRow = struct {
    device_seq: i64,
    thread: core.Thread,
};

/// What the leader reports after a push.
pub const PushAck = struct {
    last_device_seq: i64,
    rejected: usize,
};

/// One entry in the leader's change log.
pub const Change = struct {
    seq: i64,
    thread: core.Thread,

    pub fn deinit(self: *Change, gpa: Allocator) void {
        self.thread.deinit(gpa);
        self.* = undefined;
    }
};

pub fn freeChanges(gpa: Allocator, changes: []Change) void {
    for (changes) |*change| change.deinit(gpa);
    gpa.free(changes);
}

const LEADER_SCHEMA_V1 =
    \\CREATE TABLE devices (
    \\    id TEXT PRIMARY KEY,
    \\    last_device_seq INTEGER NOT NULL
    \\);
    \\CREATE TABLE threads (
    \\    id TEXT PRIMARY KEY,
    \\    owner TEXT NOT NULL
    \\);
    \\CREATE TABLE changes (
    \\    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    \\    thread_id TEXT NOT NULL,
    \\    repo TEXT NOT NULL,
    \\    title TEXT NOT NULL,
    \\    clone_path TEXT NOT NULL,
    \\    status TEXT NOT NULL,
    \\    owner TEXT NOT NULL,
    \\    deleted INTEGER NOT NULL
    \\);
;

const LEADER_SCHEMA_V2 =
    \\CREATE TABLE device_keys (
    \\    device_id TEXT PRIMARY KEY,
    \\    key_hash TEXT NOT NULL UNIQUE,
    \\    name TEXT NOT NULL,
    \\    pulled_seq INTEGER NOT NULL DEFAULT 0
    \\);
;

const LEADER_SCHEMA_V3 =
    \\ALTER TABLE device_keys ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;
;

const INSERT_CHANGE =
    \\INSERT INTO changes (thread_id, repo, title, clone_path, status, owner, deleted)
    \\VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
;

/// The leader's database.
pub const LeaderStore = struct {
    gpa: Allocator,
    io: std.Io,
    conn: sqlite.Connection,

    /// Opens or creates the leader database at `path` and migrates it.
    pub fn open(gpa: Allocator, io: std.Io, path: []const u8) !LeaderStore {
        var conn = try sqlite.Connection.open(gpa, path);
        errdefer conn.close();
        try conn.executeBatch(gpa, "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;");
        try migrateSteps(&conn, gpa, &.{ LEADER_SCHEMA_V1, LEADER_SCHEMA_V2, LEADER_SCHEMA_V3 });
        return .{ .gpa = gpa, .io = io, .conn = conn };
    }

    pub fn close(self: *LeaderStore) void {
        self.conn.close();
        self.* = undefined;
    }

    /// Records that `device` made a request at `at` (unix seconds). Never moves backwards.
    pub fn touchDevice(self: *LeaderStore, device: []const u8, at: i64) !void {
        _ = try self.conn.execute(self.gpa, "UPDATE device_keys SET last_seen = MAX(last_seen, ?2) WHERE device_id = ?1", &.{
            .{ .text = device },
            .{ .integer = at },
        });
    }

    /// Registers a device with the hash of its key.
    pub fn addDevice(self: *LeaderStore, id: []const u8, name: []const u8, key_hash: []const u8) !void {
        _ = try self.conn.execute(self.gpa, "INSERT INTO device_keys (device_id, key_hash, name) VALUES (?1, ?2, ?3)", &.{
            .{ .text = id },
            .{ .text = key_hash },
            .{ .text = name },
        });
    }

    /// Lists registered devices, sorted by name.
    pub fn devices(self: *LeaderStore) ![]LeaderDevice {
        const rows = try self.conn.query(self.gpa, "SELECT device_id, name, last_seen FROM device_keys ORDER BY name, device_id", &.{});
        defer sqlite.freeRows(self.gpa, rows);
        const list = try self.gpa.alloc(LeaderDevice, rows.len);
        errdefer freeLeaderDevices(self.gpa, list);
        for (rows, 0..) |row, index| {
            _ = core.parseId(try row.text(0)) catch return error.InvalidId;
            list[index] = .{
                .id = try self.gpa.dupe(u8, try row.text(0)),
                .name = try self.gpa.dupe(u8, try row.text(1)),
                .last_seen = try row.int(2),
            };
        }
        return list;
    }

    /// Returns the device that owns the key with this hash, if any.
    pub fn deviceForKeyHash(self: *LeaderStore, key_hash: []const u8) !?[]u8 {
        const rows = try self.conn.query(self.gpa, "SELECT device_id FROM device_keys WHERE key_hash = ?1", &.{.{ .text = key_hash }});
        defer sqlite.freeRows(self.gpa, rows);
        if (rows.len == 0) return null;
        const id = try rows[0].text(0);
        _ = core.parseId(id) catch return error.InvalidId;
        return try self.gpa.dupe(u8, id);
    }

    /// Removes a device's key and its pull progress. Returns `false` if the device was not registered.
    pub fn removeDevice(self: *LeaderStore, id: []const u8) !bool {
        const changed = try self.conn.execute(self.gpa, "DELETE FROM device_keys WHERE device_id = ?1", &.{.{ .text = id }});
        return changed > 0;
    }

    /// Records that `device` has applied every change up to `seq`. Never moves backwards.
    pub fn recordPull(self: *LeaderStore, device: []const u8, seq: i64) !void {
        _ = try self.conn.execute(self.gpa, "UPDATE device_keys SET pulled_seq = MAX(pulled_seq, ?2) WHERE device_id = ?1", &.{
            .{ .text = device },
            .{ .integer = seq },
        });
    }

    /// Accepts a batch of changes from `device`, in device-sequence order.
    pub fn acceptPush(self: *LeaderStore, device: []const u8, rows: []const PushRow) !PushAck {
        const Context = struct {
            gpa: Allocator,
            device: []const u8,
            rows: []const PushRow,
        };
        const context = Context{ .gpa = self.gpa, .device = device, .rows = rows };
        const Runner = struct {
            fn run(ctx: Context, tx: *sqlite.Connection) !PushAck {
                var last = try lastDeviceSeq(tx, ctx.gpa, ctx.device);
                var rejected: usize = 0;
                for (ctx.rows) |row| {
                    if (row.device_seq <= last) continue;
                    last = row.device_seq;
                    if (!std.mem.eql(u8, row.thread.owner, ctx.device)) {
                        rejected += 1;
                        continue;
                    }
                    if (!try claimThread(tx, ctx.gpa, ctx.device, row.thread)) {
                        rejected += 1;
                        continue;
                    }
                    const params = threadParams(row.thread);
                    _ = try tx.execute(ctx.gpa, INSERT_CHANGE, params[0..]);
                }
                _ = try tx.execute(ctx.gpa, "INSERT INTO devices (id, last_device_seq) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET last_device_seq = excluded.last_device_seq", &.{
                    .{ .text = ctx.device },
                    .{ .integer = last },
                });
                return .{ .last_device_seq = last, .rejected = rejected };
            }
        };
        return try self.conn.transaction(self.gpa, context, Runner.run);
    }

    /// Returns changes after `after_seq`, oldest first, at most `limit` rows.
    pub fn changesAfter(self: *LeaderStore, after_seq: i64, limit: i64) ![]Change {
        const rows = try self.conn.query(
            self.gpa,
            "SELECT seq, thread_id, repo, title, clone_path, status, owner, deleted FROM changes WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            &.{ .{ .integer = after_seq }, .{ .integer = limit } },
        );
        defer sqlite.freeRows(self.gpa, rows);
        const changes = try self.gpa.alloc(Change, rows.len);
        errdefer freeChanges(self.gpa, changes);
        for (rows, 0..) |row, index| {
            changes[index] = .{
                .seq = try row.int(0),
                .thread = try threadFromRow(self.gpa, row, 1),
            };
        }
        return changes;
    }

    /// Drops change rows that every registered device has passed and that are superseded by a
    /// newer change to the same thread. The newest change for each thread is always kept.
    pub fn compact(self: *LeaderStore) !i64 {
        const rows = try self.conn.query(self.gpa, "SELECT MIN(pulled_seq) FROM device_keys", &.{});
        defer sqlite.freeRows(self.gpa, rows);
        if (rows.len == 0) return 0;
        const floor = rows[0].int(0) catch return 0;
        return try self.conn.execute(
            self.gpa,
            "DELETE FROM changes WHERE seq <= ?1 AND EXISTS (SELECT 1 FROM changes newer WHERE newer.thread_id = changes.thread_id AND newer.seq > changes.seq)",
            &.{.{ .integer = floor }},
        );
    }
};

fn lastDeviceSeq(tx: *sqlite.Connection, gpa: Allocator, device: []const u8) !i64 {
    const rows = try tx.query(gpa, "SELECT last_device_seq FROM devices WHERE id = ?1", &.{.{ .text = device }});
    defer sqlite.freeRows(gpa, rows);
    if (rows.len == 0) return 0;
    return try rows[0].int(0);
}

/// Records `device` as the owner of a new thread, or checks it already owns it.
fn claimThread(tx: *sqlite.Connection, gpa: Allocator, device: []const u8, thread: core.Thread) !bool {
    const rows = try tx.query(gpa, "SELECT owner FROM threads WHERE id = ?1", &.{.{ .text = thread.id }});
    defer sqlite.freeRows(gpa, rows);
    if (rows.len > 0) return std.mem.eql(u8, try rows[0].text(0), device);
    _ = try tx.execute(gpa, "INSERT INTO threads (id, owner) VALUES (?1, ?2)", &.{
        .{ .text = thread.id },
        .{ .text = device },
    });
    return true;
}

const test_device = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const test_owner = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn testThread(gpa: Allocator, id: []const u8, owner: []const u8, deleted: bool) !core.Thread {
    return core.Thread.init(gpa, id, "/srv/repos/web-app", "fix login redirect", "/home/me/.local/share/any/clones/x", .ready, owner, deleted);
}

test "device id is created once and reused" {
    const gpa = std.testing.allocator;
    var store = try DeviceStore.open(gpa, ":memory:");
    defer store.close();
    const first = try store.deviceId();
    defer gpa.free(first);
    const second = try store.deviceId();
    defer gpa.free(second);
    try std.testing.expectEqualStrings(first, second);
}

test "created thread is listed and queued for sync" {
    const gpa = std.testing.allocator;
    var store = try DeviceStore.open(gpa, ":memory:");
    defer store.close();
    const owner = try store.deviceId();
    defer gpa.free(owner);
    var thread = try testThread(gpa, test_device, owner, false);
    defer thread.deinit(gpa);
    try store.createThread(thread);

    const listed = try store.listThreads();
    defer core.freeThreads(gpa, listed);
    try std.testing.expectEqual(@as(usize, 1), listed.len);
    try std.testing.expect(thread.eql(listed[0]));

    const queued = try store.outboxAfter(0, 10);
    defer freeOutbox(gpa, queued);
    try std.testing.expectEqual(@as(usize, 1), queued.len);
    try std.testing.expectEqual(@as(i64, 1), queued[0].seq);
    try std.testing.expect(thread.eql(queued[0].thread));
}

test "remote threads are applied but own threads are not overwritten" {
    const gpa = std.testing.allocator;
    var store = try DeviceStore.open(gpa, ":memory:");
    defer store.close();
    const me = try store.deviceId();
    defer gpa.free(me);

    var remote = try testThread(gpa, test_device, test_owner, false);
    defer remote.deinit(gpa);
    try std.testing.expect(try store.applyRemote(remote));

    var forged = try testThread(gpa, test_device, me, false);
    defer forged.deinit(gpa);
    gpa.free(forged.title);
    forged.title = try gpa.dupe(u8, "overwritten");
    try std.testing.expect(!try store.applyRemote(forged));
    const listed = try store.listThreads();
    defer core.freeThreads(gpa, listed);
    try std.testing.expectEqualStrings("fix login redirect", listed[0].title);
}

test "leader push is idempotent by device sequence" {
    const gpa = std.testing.allocator;
    var store = try LeaderStore.open(gpa, std.testing.io, ":memory:");
    defer store.close();
    var thread = try testThread(gpa, test_device, test_owner, false);
    defer thread.deinit(gpa);
    const rows = [_]PushRow{.{ .device_seq = 1, .thread = thread }};
    const first = try store.acceptPush(test_owner, &rows);
    const retried = try store.acceptPush(test_owner, &rows);
    try std.testing.expectEqual(@as(i64, 1), first.last_device_seq);
    try std.testing.expectEqual(@as(i64, 1), retried.last_device_seq);
    const changes = try store.changesAfter(0, 10);
    defer freeChanges(gpa, changes);
    try std.testing.expectEqual(@as(usize, 1), changes.len);
}

test "non-owner cannot write a thread" {
    const gpa = std.testing.allocator;
    var store = try LeaderStore.open(gpa, std.testing.io, ":memory:");
    defer store.close();
    var thread = try testThread(gpa, test_device, test_owner, false);
    defer thread.deinit(gpa);
    _ = try store.acceptPush(test_owner, &[_]PushRow{.{ .device_seq = 1, .thread = thread }});

    var forged = try testThread(gpa, test_device, test_device, true);
    defer forged.deinit(gpa);
    const ack = try store.acceptPush(test_device, &[_]PushRow{.{ .device_seq = 1, .thread = forged }});
    try std.testing.expectEqual(@as(usize, 1), ack.rejected);
    const changes = try store.changesAfter(0, 10);
    defer freeChanges(gpa, changes);
    try std.testing.expectEqual(@as(usize, 1), changes.len);
}

test "key hash maps to its device until removed" {
    const gpa = std.testing.allocator;
    var store = try LeaderStore.open(gpa, std.testing.io, ":memory:");
    defer store.close();
    try store.addDevice(test_owner, "laptop", "hash-a");
    const found = (try store.deviceForKeyHash("hash-a")).?;
    defer gpa.free(found);
    try std.testing.expectEqualStrings(test_owner, found);
    try std.testing.expect((try store.deviceForKeyHash("other")) == null);
    try std.testing.expect(try store.removeDevice(test_owner));
    try std.testing.expect(!try store.removeDevice(test_owner));
}
