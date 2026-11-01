//! The only module that talks to SQLite's C API.
//!
//! SQLite is vendored from its public-domain amalgamation and compiled by
//! `build.zig`. Everything here is wrapped in a small API so the rest of the
//! program never touches a raw pointer.
const std = @import("std");
const Allocator = std.mem.Allocator;

fn dupeZ(gpa: Allocator, text: []const u8) ![:0]u8 {
    const out = try gpa.allocSentinel(u8, text.len, 0);
    @memcpy(out, text);
    return out;
}

const Sqlite3 = opaque {};
const Statement = opaque {};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_INTEGER: c_int = 1;
const SQLITE_TEXT: c_int = 3;
const SQLITE_NULL: c_int = 5;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_NOMUTEX: c_int = 0x0000_8000;
const BUSY_TIMEOUT_MS: c_int = 5_000;

extern fn sqlite3_open_v2(filename: [*:0]const u8, db: *?*Sqlite3, flags: c_int, vfs: ?[*:0]const u8) c_int;
extern fn sqlite3_close_v2(db: ?*Sqlite3) c_int;
extern fn sqlite3_errmsg(db: ?*Sqlite3) [*:0]const u8;
extern fn sqlite3_busy_timeout(db: *Sqlite3, milliseconds: c_int) c_int;
extern fn sqlite3_changes64(db: *Sqlite3) i64;
extern fn sqlite3_prepare_v2(db: *Sqlite3, sql: [*:0]const u8, bytes: c_int, stmt: *?*Statement, tail: ?*?[*:0]const u8) c_int;
extern fn sqlite3_finalize(stmt: ?*Statement) c_int;
extern fn sqlite3_step(stmt: *Statement) c_int;
extern fn sqlite3_bind_int64(stmt: *Statement, index: c_int, value: i64) c_int;
extern fn sqlite3_bind_text(stmt: *Statement, index: c_int, text: [*]const u8, bytes: c_int, destructor: ?*const fn (?*anyopaque) callconv(.c) void) c_int;
extern fn sqlite3_bind_null(stmt: *Statement, index: c_int) c_int;
extern fn sqlite3_column_count(stmt: *Statement) c_int;
extern fn sqlite3_column_type(stmt: *Statement, column: c_int) c_int;
extern fn sqlite3_column_int64(stmt: *Statement, column: c_int) i64;
extern fn sqlite3_column_text(stmt: *Statement, column: c_int) ?[*]const u8;
extern fn sqlite3_column_bytes(stmt: *Statement, column: c_int) c_int;

/// SQLITE_TRANSIENT: SQLite copies the bytes before returning.
const transient: ?*const fn (?*anyopaque) callconv(.c) void = @ptrFromInt(std.math.maxInt(usize));

threadlocal var error_message: [512]u8 = @splat(0);

/// The message from the most recent SQLite failure on this thread.
pub fn lastErrorMessage() []const u8 {
    return std.mem.sliceTo(&error_message, 0);
}

fn setErrorMessage(message: []const u8) void {
    const length = @min(message.len, error_message.len - 1);
    @memcpy(error_message[0..length], message[0..length]);
    error_message[length] = 0;
}

/// A bound SQLite value.
pub const Value = union(enum) {
    null,
    integer: i64,
    text: []u8,

    pub fn deinit(self: *Value, gpa: Allocator) void {
        switch (self.*) {
            .text => |text| gpa.free(text),
            else => {},
        }
        self.* = undefined;
    }
};

/// Frees a slice of values and the slice itself.
pub fn freeValues(gpa: Allocator, values: []Value) void {
    for (values) |*value| value.deinit(gpa);
    gpa.free(values);
}

pub fn textValue(gpa: Allocator, text: []const u8) !Value {
    return .{ .text = try gpa.dupe(u8, text) };
}

/// A value bound to a statement. Text is borrowed for the duration of the call.
pub const Param = union(enum) {
    null,
    integer: i64,
    text: []const u8,
};

/// One result row, with columns in query order.
pub const Row = struct {
    values: []Value,

    pub fn deinit(self: *Row, gpa: Allocator) void {
        freeValues(gpa, self.values);
        self.* = undefined;
    }

    pub fn text(self: Row, index: usize) ![]const u8 {
        if (index >= self.values.len) return error.MissingColumn;
        return switch (self.values[index]) {
            .text => |value| value,
            else => error.NotText,
        };
    }

    pub fn int(self: Row, index: usize) !i64 {
        if (index >= self.values.len) return error.MissingColumn;
        return switch (self.values[index]) {
            .integer => |value| value,
            else => error.NotInteger,
        };
    }
};

/// Frees every row and the slice itself.
pub fn freeRows(gpa: Allocator, rows: []Row) void {
    for (rows) |*row| row.deinit(gpa);
    gpa.free(rows);
}

pub const SqlError = error{ Sqlite, OutOfMemory, InvalidText };

/// A SQLite connection. It can move between threads but is never shared.
pub const Connection = struct {
    db: *Sqlite3,

    /// Opens or creates the database at `path`. Use `:memory:` for an in-memory database.
    pub fn open(gpa: Allocator, path: []const u8) !Connection {
        const c_path = try dupeZ(gpa, path);
        defer gpa.free(c_path);
        var db: ?*Sqlite3 = null;
        const flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NOMUTEX;
        const code = sqlite3_open_v2(c_path.ptr, &db, flags, null);
        const connection = Connection{ .db = db orelse {
            setErrorMessage("out of memory");
            return error.Sqlite;
        } };
        if (code != SQLITE_OK) {
            setErrorMessage(std.mem.span(sqlite3_errmsg(connection.db)));
            _ = sqlite3_close_v2(connection.db);
            return error.Sqlite;
        }
        _ = sqlite3_busy_timeout(connection.db, BUSY_TIMEOUT_MS);
        return connection;
    }

    pub fn close(self: *Connection) void {
        _ = sqlite3_close_v2(self.db);
        self.* = undefined;
    }

    /// Runs one or more statements that return no rows.
    pub fn executeBatch(self: *Connection, gpa: Allocator, sql: []const u8) !void {
        const c_sql = try dupeZ(gpa, sql);
        defer gpa.free(c_sql);
        var rest: [*:0]const u8 = c_sql.ptr;
        while (rest[0] != 0) {
            var stmt: ?*Statement = null;
            var tail: ?[*:0]const u8 = null;
            const code = sqlite3_prepare_v2(self.db, rest, -1, &stmt, &tail);
            if (code != SQLITE_OK) return self.fail(code);
            if (stmt) |statement| {
                var prepared = PreparedStatement{ .ptr = statement, .conn = self };
                defer prepared.deinit();
                while (try prepared.step()) {}
            }
            rest = tail orelse break;
        }
    }

    /// Runs one statement that returns no rows and reports how many rows changed.
    pub fn execute(self: *Connection, gpa: Allocator, sql: []const u8, params: []const Param) !i64 {
        var statement = try self.prepare(gpa, sql);
        defer statement.deinit();
        try statement.bind(gpa, params);
        while (try statement.step()) {}
        return sqlite3_changes64(self.db);
    }

    /// Runs one statement and collects every row.
    pub fn query(self: *Connection, gpa: Allocator, sql: []const u8, params: []const Param) ![]Row {
        var statement = try self.prepare(gpa, sql);
        defer statement.deinit();
        try statement.bind(gpa, params);
        var rows: std.ArrayList(Row) = .empty;
        errdefer {
            for (rows.items) |*row| row.deinit(gpa);
            rows.deinit(gpa);
        }
        while (try statement.step()) {
            try rows.append(gpa, .{ .values = try statement.row(gpa) });
        }
        return try rows.toOwnedSlice(gpa);
    }

    /// Runs `body` inside `BEGIN IMMEDIATE` and `COMMIT`. Any error rolls back.
    pub fn transaction(self: *Connection, gpa: Allocator, context: anytype, body: anytype) @typeInfo(@TypeOf(body)).@"fn".return_type.? {
        try self.executeBatch(gpa, "BEGIN IMMEDIATE");
        const result = body(context, self) catch |err| {
            self.executeBatch(gpa, "ROLLBACK") catch {};
            return err;
        };
        self.executeBatch(gpa, "COMMIT") catch |err| {
            self.executeBatch(gpa, "ROLLBACK") catch {};
            return err;
        };
        return result;
    }

    fn prepare(self: *Connection, gpa: Allocator, sql: []const u8) !PreparedStatement {
        const c_sql = try dupeZ(gpa, sql);
        defer gpa.free(c_sql);
        var stmt: ?*Statement = null;
        const code = sqlite3_prepare_v2(self.db, c_sql.ptr, -1, &stmt, null);
        if (code != SQLITE_OK) return self.fail(code);
        return .{ .ptr = stmt orelse {
            setErrorMessage("statement is empty");
            return error.Sqlite;
        }, .conn = self };
    }

    fn fail(self: *Connection, code: c_int) SqlError {
        _ = code;
        setErrorMessage(std.mem.span(sqlite3_errmsg(self.db)));
        return error.Sqlite;
    }
};

const PreparedStatement = struct {
    ptr: *Statement,
    conn: *Connection,

    fn deinit(self: *PreparedStatement) void {
        _ = sqlite3_finalize(self.ptr);
        self.* = undefined;
    }

    fn bind(self: *PreparedStatement, gpa: Allocator, params: []const Param) !void {
        _ = gpa;
        for (params, 0..) |value, position| {
            const index: c_int = @intCast(position + 1);
            const code = switch (value) {
                .null => sqlite3_bind_null(self.ptr, index),
                .integer => |number| sqlite3_bind_int64(self.ptr, index, number),
                .text => |content| blk: {
                    const length = std.math.cast(c_int, content.len) orelse {
                        setErrorMessage("text parameter is too long");
                        return error.Sqlite;
                    };
                    break :blk sqlite3_bind_text(self.ptr, index, content.ptr, length, transient);
                },
            };
            if (code != SQLITE_OK) return self.conn.fail(code);
        }
    }

    fn step(self: *PreparedStatement) !bool {
        return switch (sqlite3_step(self.ptr)) {
            SQLITE_ROW => true,
            SQLITE_DONE => false,
            else => |code| self.conn.fail(code),
        };
    }

    fn row(self: *PreparedStatement, gpa: Allocator) ![]Value {
        const count = sqlite3_column_count(self.ptr);
        const values = try gpa.alloc(Value, @intCast(count));
        errdefer freeValues(gpa, values);
        for (0..@intCast(count)) |column| {
            const index: c_int = @intCast(column);
            values[column] = switch (sqlite3_column_type(self.ptr, index)) {
                SQLITE_INTEGER => .{ .integer = sqlite3_column_int64(self.ptr, index) },
                SQLITE_TEXT => .{ .text = try self.text(gpa, index) },
                SQLITE_NULL => .null,
                else => {
                    setErrorMessage("unsupported column type (float or blob)");
                    return error.Sqlite;
                },
            };
        }
        return values;
    }

    fn text(self: *PreparedStatement, gpa: Allocator, column: c_int) ![]u8 {
        const ptr = sqlite3_column_text(self.ptr, column) orelse return gpa.alloc(u8, 0);
        const length = sqlite3_column_bytes(self.ptr, column);
        if (length < 0) {
            setErrorMessage("negative text length");
            return error.Sqlite;
        }
        if (!std.unicode.utf8ValidateSlice(ptr[0..@intCast(length)])) return error.InvalidText;
        return gpa.dupe(u8, ptr[0..@intCast(length)]);
    }
};

fn memoryConnection() !Connection {
    return Connection.open(std.testing.allocator, ":memory:");
}

test "open and query roundtrip" {
    const gpa = std.testing.allocator;
    var conn = try memoryConnection();
    defer conn.close();
    try conn.executeBatch(gpa, "CREATE TABLE people (name TEXT, age INTEGER);");
    _ = try conn.execute(gpa, "INSERT INTO people (name, age) VALUES (?1, ?2)", &.{ .{ .text = "ada" }, .{ .integer = 36 } });
    _ = try conn.execute(gpa, "INSERT INTO people (name, age) VALUES (?1, ?2)", &.{ .{ .text = "bob" }, .{ .integer = 7 } });
    const rows = try conn.query(gpa, "SELECT name, age FROM people ORDER BY age", &.{});
    defer freeRows(gpa, rows);
    try std.testing.expectEqual(@as(usize, 2), rows.len);
    try std.testing.expectEqualStrings("bob", try rows[0].text(0));
    try std.testing.expectEqual(@as(i64, 7), try rows[0].int(1));
}

test "null parameter reads back as null" {
    const gpa = std.testing.allocator;
    var conn = try memoryConnection();
    defer conn.close();
    try conn.executeBatch(gpa, "CREATE TABLE t (v TEXT);");
    _ = try conn.execute(gpa, "INSERT INTO t (v) VALUES (?1)", &.{.null});
    const rows = try conn.query(gpa, "SELECT v FROM t", &.{});
    defer freeRows(gpa, rows);
    try std.testing.expectError(error.NotText, rows[0].text(0));
}

test "transaction rolls back on error" {
    const gpa = std.testing.allocator;
    var conn = try memoryConnection();
    defer conn.close();
    try conn.executeBatch(gpa, "CREATE TABLE t (v INTEGER);");
    const tx = struct {
        fn run(_: void, db: *Connection) !void {
            _ = try db.execute(std.testing.allocator, "INSERT INTO t (v) VALUES (1)", &.{});
            return error.Boom;
        }
    };
    try std.testing.expectError(error.Boom, conn.transaction(gpa, {}, tx.run));
    const rows = try conn.query(gpa, "SELECT COUNT(*) FROM t", &.{});
    defer freeRows(gpa, rows);
    try std.testing.expectEqual(@as(i64, 0), try rows[0].int(0));
}

test "invalid sql reports an error" {
    const gpa = std.testing.allocator;
    var conn = try memoryConnection();
    defer conn.close();
    try std.testing.expectError(error.Sqlite, conn.execute(gpa, "NOT SQL", &.{}));
}
