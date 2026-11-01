//! Terminal UI state, key handling, and rendering.
//!
//! Nothing here touches the terminal or the socket. The binary reads keys,
//! calls `handleKey`, performs the returned `Action`, and writes the string
//! from `render`.
const std = @import("std");
const Allocator = std.mem.Allocator;
const core = @import("core.zig");

const LIST_MIN_WIDTH: usize = 20;
const LIST_MAX_WIDTH: usize = 48;
const SEPARATOR = " │ ";
const HEADER_LINES: usize = 1;
const FOOTER_LINES: usize = 2;
const MIN_WIDTH: usize = 40;
const MIN_HEIGHT: usize = 8;
const BROWSE_HELP = "j/k move  n new  R retry  d delete  s sync  r refresh  q quit";
const NEW_HELP = "enter create  esc cancel";
const EMPTY_HINT = "no threads yet. press n to create one.";

pub const Mode = enum { browse, new_thread, confirm_delete };

pub const Owner = struct {
    id: []u8,
    name: []u8,
};

/// The state the screen is drawn from.
pub const App = struct {
    gpa: Allocator,
    threads: []core.Thread,
    selected: usize = 0,
    status_text: []u8,
    mode: Mode = .browse,
    new_repo: std.ArrayList(u8) = .empty,
    remote: []u8,
    owners: []Owner,

    /// Creates the app with an initial thread list. The app takes ownership.
    pub fn init(gpa: Allocator, threads: []core.Thread) !App {
        return .{
            .gpa = gpa,
            .threads = threads,
            .status_text = try gpa.dupe(u8, ""),
            .remote = try gpa.dupe(u8, ""),
            .owners = try gpa.alloc(Owner, 0),
        };
    }

    pub fn deinit(self: *App) void {
        core.freeThreads(self.gpa, self.threads);
        self.gpa.free(self.status_text);
        self.gpa.free(self.remote);
        for (self.owners) |owner| {
            self.gpa.free(owner.id);
            self.gpa.free(owner.name);
        }
        self.gpa.free(self.owners);
        self.new_repo.deinit(self.gpa);
        self.* = undefined;
    }

    /// Sets the leader summary shown in the header, and the names of known devices as `(id, name)`.
    pub fn setRemote(self: *App, remote: []const u8, owners: []const Owner) !void {
        self.gpa.free(self.remote);
        self.remote = try self.gpa.dupe(u8, remote);
        for (self.owners) |owner| {
            self.gpa.free(owner.id);
            self.gpa.free(owner.name);
        }
        self.gpa.free(self.owners);
        const copied = try self.gpa.alloc(Owner, owners.len);
        for (owners, 0..) |owner, index| {
            copied[index] = .{
                .id = try self.gpa.dupe(u8, owner.id),
                .name = try self.gpa.dupe(u8, owner.name),
            };
        }
        self.owners = copied;
    }

    /// Returns the threads in display order.
    pub fn threadsList(self: App) []const core.Thread {
        return self.threads;
    }

    /// Returns the selected thread, if the list is not empty.
    pub fn selectedThread(self: App) ?core.Thread {
        if (self.selected >= self.threads.len) return null;
        return self.threads[self.selected];
    }

    /// Replaces the thread list and keeps the selection in range. Takes ownership.
    pub fn replaceThreads(self: *App, threads: []core.Thread) void {
        core.freeThreads(self.gpa, self.threads);
        self.threads = threads;
        if (self.selected + 1 > self.threads.len) {
            self.selected = if (self.threads.len == 0) 0 else self.threads.len - 1;
        }
    }

    /// Sets the one-line status message.
    pub fn setStatus(self: *App, text: []const u8) void {
        const copy = self.gpa.dupe(u8, text) catch return;
        self.gpa.free(self.status_text);
        self.status_text = copy;
    }

    pub fn statusMessage(self: App) []const u8 {
        return self.status_text;
    }

    fn moveSelection(self: *App, delta: isize) void {
        const last = if (self.threads.len == 0) 0 else self.threads.len - 1;
        if (delta < 0) {
            self.selected = if (self.selected == 0) 0 else self.selected - 1;
        } else {
            if (self.selected < last) self.selected += 1;
        }
    }
};

/// A key press, reduced to what the UI uses.
pub const Key = union(enum) {
    up,
    down,
    char: u21,
    enter,
    backspace,
    escape,
    interrupt,
    other,
};

/// What the event loop should do after a key or a timer tick.
pub const Action = union(enum) {
    none,
    quit,
    refresh,
    create: []u8,
    delete: []u8,
    sync,
    retry: []u8,

    pub fn deinit(self: Action, gpa: Allocator) void {
        switch (self) {
            .create => |repo| gpa.free(repo),
            .delete => |id| gpa.free(id),
            .retry => |id| gpa.free(id),
            else => {},
        }
    }
};

/// Decodes the bytes from one terminal read into keys, in order.
pub fn parseKeys(gpa: Allocator, bytes: []const u8) ![]Key {
    var keys: std.ArrayList(Key) = .empty;
    errdefer keys.deinit(gpa);
    var index: usize = 0;
    while (index < bytes.len) {
        const rest = bytes[index..];
        const key, const used = parseOne(rest);
        try keys.append(gpa, key);
        index += @max(used, 1);
    }
    return try keys.toOwnedSlice(gpa);
}

/// Like `parseKeys`, for input that arrives in pieces. A multi-byte character cut at the end of
/// `bytes` is kept in `pending` and decoded with the next piece, so it is not lost.
pub fn parseKeysBuffered(gpa: Allocator, pending: *std.ArrayList(u8), bytes: []const u8) ![]Key {
    try pending.appendSlice(gpa, bytes);
    const keep = incompleteTailLen(pending.items);
    const complete = pending.items.len - keep;
    const keys = try parseKeys(gpa, pending.items[0..complete]);
    if (complete > 0) {
        const remaining = pending.items.len - complete;
        std.mem.copyForwards(u8, pending.items[0..remaining], pending.items[complete..]);
        pending.shrinkRetainingCapacity(remaining);
    }
    return keys;
}

fn incompleteTailLen(bytes: []const u8) usize {
    const limit = @min(bytes.len, 3);
    var back: usize = 1;
    while (back <= limit) : (back += 1) {
        const byte = bytes[bytes.len - back];
        if (byte >= 0x80 and byte < 0xc0) continue;
        return if (utf8Len(byte) > back) back else 0;
    }
    return 0;
}

fn parseOne(rest: []const u8) struct { Key, usize } {
    if (rest.len == 0) return .{ .other, 1 };
    if (rest[0] == 0x1b) {
        if (rest.len >= 3 and (rest[1] == '[' or rest[1] == 'O')) {
            if (rest[2] == 'A') return .{ .up, 3 };
            if (rest[2] == 'B') return .{ .down, 3 };
        }
        if (rest.len >= 2 and rest[1] == '[') {
            var at: usize = 2;
            while (at < rest.len) : (at += 1) {
                if (rest[at] >= 0x40 and rest[at] <= 0x7e) return .{ .other, at + 1 };
            }
            return .{ .other, rest.len };
        }
        return .{ .escape, 1 };
    }
    if (rest[0] == '\r') return .{ .enter, 1 };
    if (rest[0] == 0x7f or rest[0] == 0x08) return .{ .backspace, 1 };
    if (rest[0] == 0x03) return .{ .interrupt, 1 };
    const len = utf8Len(rest[0]);
    if (rest.len < len) return .{ .other, rest.len };
    const codepoint = std.unicode.utf8Decode(rest[0..len]) catch return .{ .other, len };
    const ch: u21 = @intCast(codepoint);
    if (std.ascii.isControl(@intCast(ch & 0xff))) return .{ .other, len };
    return .{ .{ .char = ch }, len };
}

fn utf8Len(first: u8) usize {
    if (first >= 0xf0) return 4;
    if (first >= 0xe0) return 3;
    if (first >= 0xc0) return 2;
    return 1;
}

/// Applies one key to the app and says what the event loop should do next.
pub fn handleKey(gpa: Allocator, app: *App, key: Key) !Action {
    return switch (app.mode) {
        .browse => browseKey(gpa, app, key),
        .new_thread => newThreadKey(gpa, app, key),
        .confirm_delete => confirmDeleteKey(gpa, app, key),
    };
}

fn browseKey(gpa: Allocator, app: *App, key: Key) !Action {
    switch (key) {
        .up => {
            app.moveSelection(-1);
            return .none;
        },
        .down => {
            app.moveSelection(1);
            return .none;
        },
        .char => |ch| switch (ch) {
            'k' => {
                app.moveSelection(-1);
                return .none;
            },
            'j' => {
                app.moveSelection(1);
                return .none;
            },
            'q' => return .quit,
            'r' => return .refresh,
            's' => return .sync,
            'R' => {
                const thread = app.selectedThread() orelse {
                    app.setStatus("no thread selected");
                    return .none;
                };
                if (thread.status != .failed) {
                    app.setStatus("only a failed thread can be retried");
                    return .none;
                }
                return .{ .retry = try gpa.dupe(u8, thread.id) };
            },
            'n' => {
                app.mode = .new_thread;
                app.new_repo.clearRetainingCapacity();
                return .none;
            },
            'd' => {
                if (app.selectedThread() != null) {
                    app.mode = .confirm_delete;
                } else {
                    app.setStatus("no thread selected");
                }
                return .none;
            },
            else => return .none,
        },
        .interrupt => return .quit,
        else => return .none,
    }
}

fn newThreadKey(gpa: Allocator, app: *App, key: Key) !Action {
    switch (key) {
        .char => |ch| {
            var buffer: [4]u8 = undefined;
            const len = std.unicode.utf8Encode(ch, &buffer) catch return .none;
            try app.new_repo.appendSlice(gpa, buffer[0..len]);
            return .none;
        },
        .backspace => {
            if (app.new_repo.items.len > 0) {
                var index = app.new_repo.items.len - 1;
                while (index > 0 and (app.new_repo.items[index] & 0xc0) == 0x80) : (index -= 1) {}
                app.new_repo.shrinkRetainingCapacity(index);
            }
            return .none;
        },
        .escape, .interrupt => {
            app.mode = .browse;
            app.setStatus("cancelled");
            return .none;
        },
        .enter => {
            const trimmed = std.mem.trim(u8, app.new_repo.items, " \t");
            app.mode = .browse;
            if (trimmed.len == 0) {
                app.setStatus("type a repository path or URL first");
                return .none;
            }
            const repo = try gpa.dupe(u8, trimmed);
            app.new_repo.clearRetainingCapacity();
            return .{ .create = repo };
        },
        else => return .none,
    }
}

fn confirmDeleteKey(gpa: Allocator, app: *App, key: Key) !Action {
    app.mode = .browse;
    switch (key) {
        .char => |ch| if (ch == 'y') {
            if (app.selectedThread()) |thread| {
                return .{ .delete = try gpa.dupe(u8, thread.id) };
            }
        },
        else => {},
    }
    app.setStatus("delete cancelled");
    return .none;
}

fn codepoints(text: []const u8) usize {
    var count: usize = 0;
    for (text) |byte| {
        if ((byte & 0xc0) != 0x80) count += 1;
    }
    return count;
}

fn appendFitted(out: *std.ArrayList(u8), gpa: Allocator, text: []const u8, width: usize) !void {
    var used: usize = 0;
    var index: usize = 0;
    while (index < text.len and used < width) {
        const len = @min(utf8Len(text[index]), text.len - index);
        try out.appendSlice(gpa, text[index .. index + len]);
        index += len;
        used += 1;
    }
    while (used < width) : (used += 1) try out.append(gpa, ' ');
}

/// Renders one frame for a terminal of `width` by `height` cells.
/// Lines are joined with `\r\n` so the frame works in raw mode.
pub fn render(gpa: Allocator, app: *const App, width: u16, height: u16) ![]u8 {
    const width_cells = @max(@as(usize, width), MIN_WIDTH);
    const height_cells = @max(@as(usize, height), MIN_HEIGHT);
    const list_width = std.math.clamp(width_cells / 3, LIST_MIN_WIDTH, LIST_MAX_WIDTH);
    const detail_width = width_cells - list_width - codepoints(SEPARATOR);
    const body_height = height_cells - HEADER_LINES - FOOTER_LINES;

    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(gpa);

    const header = try headerLine(gpa, app);
    defer gpa.free(header);
    try appendFitted(&out, gpa, header, width_cells);
    try out.appendSlice(gpa, "\r\n");

    var row: usize = 0;
    while (row < body_height) : (row += 1) {
        const left = try listLine(gpa, app, row);
        defer if (left) |text| gpa.free(text);
        const right = try detailLine(gpa, app, row);
        defer if (right) |text| gpa.free(text);
        try appendFitted(&out, gpa, left orelse "", list_width);
        try out.appendSlice(gpa, SEPARATOR);
        try appendFitted(&out, gpa, right orelse "", detail_width);
        try out.appendSlice(gpa, "\r\n");
    }

    const prompt = try promptLine(gpa, app);
    defer gpa.free(prompt);
    try appendFitted(&out, gpa, prompt, width_cells);
    try out.appendSlice(gpa, "\r\n");
    try appendFitted(&out, gpa, app.status_text, width_cells);
    return try out.toOwnedSlice(gpa);
}

fn headerLine(gpa: Allocator, app: *const App) ![]u8 {
    const count = try std.fmt.allocPrint(gpa, "any — {d} thread(s)", .{app.threads.len});
    defer gpa.free(count);
    if (app.remote.len == 0) return gpa.dupe(u8, count);
    return std.fmt.allocPrint(gpa, "{s} — {s}", .{ count, app.remote });
}

fn ownerLabel(gpa: Allocator, app: *const App, owner: []const u8) ![]u8 {
    for (app.owners) |entry| {
        if (std.mem.eql(u8, entry.id, owner)) return gpa.dupe(u8, entry.name);
    }
    return gpa.dupe(u8, owner);
}

fn promptLine(gpa: Allocator, app: *const App) ![]u8 {
    return switch (app.mode) {
        .browse => gpa.dupe(u8, BROWSE_HELP),
        .new_thread => std.fmt.allocPrint(gpa, "new thread, repo path or URL: {s}_   {s}", .{ app.new_repo.items, NEW_HELP }),
        .confirm_delete => if (app.selectedThread()) |thread|
            std.fmt.allocPrint(gpa, "delete \"{s}\"? press y to confirm", .{thread.title})
        else
            gpa.dupe(u8, ""),
    };
}

fn listLine(gpa: Allocator, app: *const App, index: usize) !?[]u8 {
    if (index >= app.threads.len) return null;
    const marker = if (index == app.selected) "▸ " else "  ";
    return @as(?[]u8, try std.fmt.allocPrint(gpa, "{s}{s}", .{ marker, app.threads[index].title }));
}

fn detailLine(gpa: Allocator, app: *const App, index: usize) !?[]u8 {
    if (app.selectedThread()) |thread| {
        return switch (index) {
            0 => @as(?[]u8, try std.fmt.allocPrint(gpa, "title   {s}", .{thread.title})),
            1 => @as(?[]u8, try std.fmt.allocPrint(gpa, "id      {s}", .{thread.id})),
            2 => @as(?[]u8, try std.fmt.allocPrint(gpa, "status  {s}", .{thread.status.asStr()})),
            3 => @as(?[]u8, try std.fmt.allocPrint(gpa, "repo    {s}", .{thread.repo})),
            4 => @as(?[]u8, try std.fmt.allocPrint(gpa, "clone   {s}", .{thread.clone_path})),
            5 => blk: {
                const label = try ownerLabel(gpa, app, thread.owner);
                defer gpa.free(label);
                break :blk @as(?[]u8, try std.fmt.allocPrint(gpa, "owner   {s}", .{label}));
            },
            else => null,
        };
    }
    if (index == 0) return @as(?[]u8, try gpa.dupe(u8, EMPTY_HINT));
    return null;
}

fn testThread(gpa: Allocator, title: []const u8, fill: u8) !core.Thread {
    const id = try gpa.alloc(u8, 32);
    @memset(id, fill);
    defer gpa.free(id);
    const owner = try gpa.alloc(u8, 32);
    @memset(owner, 'd');
    defer gpa.free(owner);
    return core.Thread.init(gpa, id, "/srv/app", title, "/clones/x", .ready, owner, false);
}

test "arrow keys and jk move the selection within bounds" {
    const gpa = std.testing.allocator;
    const threads = try gpa.alloc(core.Thread, 2);
    threads[0] = try testThread(gpa, "one", 'a');
    threads[1] = try testThread(gpa, "two", 'b');
    var app = try App.init(gpa, threads);
    defer app.deinit();
    try std.testing.expectEqualStrings("one", app.selectedThread().?.title);
    _ = try handleKey(gpa, &app, .down);
    try std.testing.expectEqualStrings("two", app.selectedThread().?.title);
    _ = try handleKey(gpa, &app, .{ .char = 'j' });
    try std.testing.expectEqualStrings("two", app.selectedThread().?.title);
    _ = try handleKey(gpa, &app, .up);
    _ = try handleKey(gpa, &app, .{ .char = 'k' });
    try std.testing.expectEqualStrings("one", app.selectedThread().?.title);
}

test "q quits r refreshes and s syncs" {
    const gpa = std.testing.allocator;
    var app = try App.init(gpa, try gpa.alloc(core.Thread, 0));
    defer app.deinit();
    try std.testing.expect((try handleKey(gpa, &app, .{ .char = 'q' })) == .quit);
    try std.testing.expect((try handleKey(gpa, &app, .interrupt)) == .quit);
    try std.testing.expect((try handleKey(gpa, &app, .{ .char = 'r' })) == .refresh);
    try std.testing.expect((try handleKey(gpa, &app, .{ .char = 's' })) == .sync);
    try std.testing.expect((try handleKey(gpa, &app, .other)) == .none);
}

test "n then text then enter creates a thread" {
    const gpa = std.testing.allocator;
    var app = try App.init(gpa, try gpa.alloc(core.Thread, 0));
    defer app.deinit();
    _ = try handleKey(gpa, &app, .{ .char = 'n' });
    for ("/srv/a b") |ch| _ = try handleKey(gpa, &app, .{ .char = ch });
    _ = try handleKey(gpa, &app, .backspace);
    const action = try handleKey(gpa, &app, .enter);
    defer action.deinit(gpa);
    try std.testing.expect(action == .create);
    try std.testing.expectEqualStrings("/srv/a", action.create);
    try std.testing.expectEqual(Mode.browse, app.mode);
}

test "escape sequences and control bytes decode" {
    const gpa = std.testing.allocator;
    const up = try parseKeys(gpa, "\x1b[A");
    defer gpa.free(up);
    try std.testing.expect(up.len == 1 and up[0] == .up);
    const down = try parseKeys(gpa, "\x1bOB");
    defer gpa.free(down);
    try std.testing.expect(down.len == 1 and down[0] == .down);
    const enter = try parseKeys(gpa, "\r");
    defer gpa.free(enter);
    try std.testing.expect(enter.len == 1 and enter[0] == .enter);
    const other = try parseKeys(gpa, "\x1b[3~");
    defer gpa.free(other);
    try std.testing.expect(other.len == 1 and other[0] == .other);
}

test "render shows title and selection marker and exact width" {
    const gpa = std.testing.allocator;
    const threads = try gpa.alloc(core.Thread, 1);
    threads[0] = try testThread(gpa, "fix login", 'a');
    var app = try App.init(gpa, threads);
    defer app.deinit();
    const frame = try render(gpa, &app, 80, 12);
    defer gpa.free(frame);
    try std.testing.expect(std.mem.find(u8, frame, "▸ fix login") != null);
    try std.testing.expect(std.mem.find(u8, frame, "1 thread(s)") != null);
    const frame2 = try render(gpa, &app, 60, 10);
    defer gpa.free(frame2);
    var lines = std.mem.splitSequence(u8, frame2, "\r\n");
    while (lines.next()) |line| try std.testing.expectEqual(@as(usize, 60), codepoints(line));
}

test "empty list shows a hint" {
    const gpa = std.testing.allocator;
    var app = try App.init(gpa, try gpa.alloc(core.Thread, 0));
    defer app.deinit();
    const frame = try render(gpa, &app, 100, 10);
    defer gpa.free(frame);
    try std.testing.expect(std.mem.find(u8, frame, "press n to create one") != null);
}

test "a character split across reads is not lost" {
    const gpa = std.testing.allocator;
    const bytes = "é!";
    var pending: std.ArrayList(u8) = .empty;
    defer pending.deinit(gpa);
    const first = try parseKeysBuffered(gpa, &pending, bytes[0..1]);
    defer gpa.free(first);
    try std.testing.expectEqual(@as(usize, 0), first.len);
    const second = try parseKeysBuffered(gpa, &pending, bytes[1..]);
    defer gpa.free(second);
    try std.testing.expectEqual(@as(usize, 2), second.len);
    try std.testing.expect(second[0] == .char and second[0].char == 'é');
    try std.testing.expect(pending.items.len == 0);
}
