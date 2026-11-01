//! Domain types shared by the store, the service, and the TUI.
const std = @import("std");
const Allocator = std.mem.Allocator;

pub const ParseError = error{ InvalidId, InvalidStatus };

pub const ID_BYTES = 16;
pub const ID_HEX_LEN = ID_BYTES * 2;
/// Bytes of randomness in a device key.
pub const KEY_BYTES = 32;

/// Where a thread is in its life.
pub const ThreadStatus = enum {
    /// The clone is being made. The thread cannot be used or deleted yet.
    cloning,
    /// The clone exists and the thread can be used.
    ready,
    /// Creating the clone failed. The thread stays visible so it can be retried or deleted.
    failed,

    /// Returns the stored text form.
    pub fn asStr(self: ThreadStatus) []const u8 {
        return @tagName(self);
    }

    /// Parses the stored text form.
    pub fn parse(text: []const u8) ParseError!ThreadStatus {
        return std.meta.stringToEnum(ThreadStatus, text) orelse return error.InvalidStatus;
    }
};

/// One thread: a conversation plus a fresh clone of its repository.
pub const Thread = struct {
    /// Stable identifier.
    id: []u8,
    /// Repository the clone came from (URL or local path).
    repo: []u8,
    /// Human-readable title.
    title: []u8,
    /// Directory of the clone on the owner device.
    clone_path: []u8,
    /// Creation status.
    status: ThreadStatus,
    /// Device that owns the thread. Only the owner writes its clone.
    owner: []u8,
    /// Tombstone flag. Deleted threads are kept so the deletion can sync.
    deleted: bool,

    /// Builds a thread, copying every string into the allocator.
    pub fn init(
        gpa: Allocator,
        id: []const u8,
        repo: []const u8,
        title: []const u8,
        clone_path: []const u8,
        status: ThreadStatus,
        owner: []const u8,
        deleted: bool,
    ) !Thread {
        const id_copy = try gpa.dupe(u8, id);
        errdefer gpa.free(id_copy);
        const repo_copy = try gpa.dupe(u8, repo);
        errdefer gpa.free(repo_copy);
        const title_copy = try gpa.dupe(u8, title);
        errdefer gpa.free(title_copy);
        const clone_copy = try gpa.dupe(u8, clone_path);
        errdefer gpa.free(clone_copy);
        const owner_copy = try gpa.dupe(u8, owner);
        return .{
            .id = id_copy,
            .repo = repo_copy,
            .title = title_copy,
            .clone_path = clone_copy,
            .status = status,
            .owner = owner_copy,
            .deleted = deleted,
        };
    }

    pub fn deinit(self: *Thread, gpa: Allocator) void {
        gpa.free(self.id);
        gpa.free(self.repo);
        gpa.free(self.title);
        gpa.free(self.clone_path);
        gpa.free(self.owner);
        self.* = undefined;
    }

    pub fn dupe(self: Thread, gpa: Allocator) !Thread {
        return Thread.init(gpa, self.id, self.repo, self.title, self.clone_path, self.status, self.owner, self.deleted);
    }

    pub fn eql(a: Thread, b: Thread) bool {
        return std.mem.eql(u8, a.id, b.id) and
            std.mem.eql(u8, a.repo, b.repo) and
            std.mem.eql(u8, a.title, b.title) and
            std.mem.eql(u8, a.clone_path, b.clone_path) and
            a.status == b.status and
            std.mem.eql(u8, a.owner, b.owner) and
            a.deleted == b.deleted;
    }
};

/// Frees a list of threads and the list itself.
pub fn freeThreads(gpa: Allocator, threads: []Thread) void {
    for (threads) |*thread| thread.deinit(gpa);
    gpa.free(threads);
}

/// Returns the last path segment of a repository URL or path. Used as the default thread title.
pub fn defaultTitle(gpa: Allocator, repo: []const u8) ![]u8 {
    const trimmed = std.mem.trimEnd(u8, repo, "/");
    var end = trimmed.len;
    while (end > 0) : (end -= 1) {
        const ch = trimmed[end - 1];
        if (ch == '/' or ch == ':') break;
    }
    const segment = trimmed[end..];
    if (segment.len == 0) return gpa.dupe(u8, "thread");
    return gpa.dupe(u8, segment);
}

fn isLowerHex(text: []const u8) bool {
    for (text) |byte| {
        const digit = byte >= '0' and byte <= '9';
        const lower = byte >= 'a' and byte <= 'f';
        if (!digit and !lower) return false;
    }
    return true;
}

/// Returns `text` if it is 32 lowercase hex characters.
pub fn parseId(text: []const u8) ParseError![]const u8 {
    if (text.len != ID_HEX_LEN or !isLowerHex(text)) return error.InvalidId;
    return text;
}

pub fn isKey(text: []const u8) bool {
    return text.len == KEY_BYTES * 2 and isLowerHex(text);
}

fn writeHex(out: []u8, bytes: []const u8) void {
    const digits = "0123456789abcdef";
    for (bytes, 0..) |byte, index| {
        out[index * 2] = digits[byte >> 4];
        out[index * 2 + 1] = digits[byte & 15];
    }
}

/// Returns `len` random bytes from the operating system, as 2 × `len` lowercase hex characters.
pub fn randomHex(gpa: Allocator, len: usize) ![]u8 {
    const bytes = try gpa.alloc(u8, len);
    defer gpa.free(bytes);
    var filled: usize = 0;
    while (filled < len) {
        const rc = std.os.linux.getrandom(bytes.ptr + filled, len - filled, 0);
        if (std.os.linux.errno(rc) != .SUCCESS or rc == 0) return error.RandomFailed;
        filled += rc;
    }
    const out = try gpa.alloc(u8, len * 2);
    writeHex(out, bytes);
    return out;
}

pub fn generateId(gpa: Allocator) ![]u8 {
    return randomHex(gpa, ID_BYTES);
}

/// Returns a new random device key: 32 random bytes as hex.
pub fn generateKey(gpa: Allocator) ![]u8 {
    return randomHex(gpa, KEY_BYTES);
}

/// SHA-256 of `data`.
pub fn sha256(data: []const u8) [32]u8 {
    var digest: [32]u8 = undefined;
    std.crypto.hash.sha2.Sha256.hash(data, &digest, .{});
    return digest;
}

/// SHA-256 of `data` as 64 lowercase hex characters. Caller frees the result.
pub fn sha256Hex(gpa: Allocator, data: []const u8) ![]u8 {
    const digest = sha256(data);
    const out = try gpa.alloc(u8, 64);
    writeHex(out, &digest);
    return out;
}

/// Unix time in seconds.
pub fn unixNow(io: std.Io) i64 {
    const timestamp = std.Io.Clock.real.now(io);
    return @intCast(@divTrunc(timestamp.nanoseconds, std.time.ns_per_s));
}

test "default title is the last repo segment" {
    const gpa = std.testing.allocator;
    const a = try defaultTitle(gpa, "https://host/team/web-app.git");
    defer gpa.free(a);
    try std.testing.expectEqualStrings("web-app.git", a);
    const b = try defaultTitle(gpa, "/srv/repos/api/");
    defer gpa.free(b);
    try std.testing.expectEqualStrings("api", b);
    const c = try defaultTitle(gpa, "");
    defer gpa.free(c);
    try std.testing.expectEqualStrings("thread", c);
}

test "generated ids are valid and distinct" {
    const gpa = std.testing.allocator;
    const a = try generateId(gpa);
    defer gpa.free(a);
    const b = try generateId(gpa);
    defer gpa.free(b);
    try std.testing.expectEqualStrings(a, try parseId(a));
    try std.testing.expect(!std.mem.eql(u8, a, b));
}

test "parse rejects wrong length and uppercase" {
    try std.testing.expectError(error.InvalidId, parseId("abc"));
    try std.testing.expectError(error.InvalidId, parseId("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
    try std.testing.expectEqualStrings("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", try parseId("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
}

test "status roundtrips through text" {
    inline for (std.meta.tags(ThreadStatus)) |status| {
        try std.testing.expectEqual(status, try ThreadStatus.parse(status.asStr()));
    }
    try std.testing.expectError(error.InvalidStatus, ThreadStatus.parse("nope"));
}

test "sha256 matches known vectors" {
    const gpa = std.testing.allocator;
    const empty = try sha256Hex(gpa, "");
    defer gpa.free(empty);
    try std.testing.expectEqualStrings("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", empty);
    const abc = try sha256Hex(gpa, "abc");
    defer gpa.free(abc);
    try std.testing.expectEqualStrings("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", abc);
}
