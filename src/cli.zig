//! Command-line parsing. Commands borrow their arguments, except the joined
//! prompt of `thread ask`, which the caller frees with `deinit`.
const std = @import("std");
const Allocator = std.mem.Allocator;

pub const UsageError = error{Usage} || Allocator.Error;

threadlocal var usage_message: [512]u8 = @splat(0);

pub fn lastErrorMessage() []const u8 {
    return std.mem.sliceTo(&usage_message, 0);
}

fn fail(comptime format: []const u8, args: anytype) UsageError {
    const text = std.fmt.bufPrint(&usage_message, format, args) catch "invalid arguments";
    usage_message[@min(text.len, usage_message.len - 1)] = 0;
    return error.Usage;
}

pub const NewThread = struct {
    repo: []const u8,
    title: ?[]const u8,
};

pub const Auth = struct {
    leader: []const u8,
    device: []const u8,
    key: []const u8,
};

pub const Ask = struct {
    id: []const u8,
    prompt: []u8,
};

/// A parsed command line.
pub const Command = union(enum) {
    help,
    /// `any` with no arguments: make sure the service runs, then open the TUI.
    tui,
    /// `any service`: run the local service in the foreground.
    service,
    /// `any stop`: stop the local service.
    stop,
    /// `any leader`: run the leader on this machine (the VPS).
    leader,
    /// `any leader install`: install and start a systemd unit that runs the leader.
    leader_install,
    /// `any leader device add <name>`: register a device and print its id and key once.
    leader_device_add: []const u8,
    /// `any leader device list`: list registered devices.
    leader_device_list,
    /// `any leader device remove <id>`: revoke a device's key.
    leader_device_remove: []const u8,
    /// `any auth <leader-url> --device <id> --key <key>`: save the leader and this device's credentials.
    auth: Auth,
    /// `any sync`: sync with the leader now.
    sync,
    /// `any --version`.
    version,
    /// `any thread new --repo <repo> [--title <title>]`.
    thread_new: NewThread,
    /// `any thread list`.
    thread_list,
    /// `any thread delete <id>`.
    thread_delete: []const u8,
    /// `any thread retry <id>`: clone a failed thread again.
    thread_retry: []const u8,
    /// `any thread ask <id> <prompt...>`.
    thread_ask: Ask,

    pub fn deinit(self: Command, gpa: Allocator) void {
        switch (self) {
            .thread_ask => |ask| gpa.free(ask.prompt),
            else => {},
        }
    }
};

const AUTH_USAGE = "usage: any auth <leader-url> --device <id> --key <key>";

/// Parses command-line arguments, not including the program name.
pub fn parse(gpa: Allocator, args: []const []const u8) UsageError!Command {
    if (args.len == 0) return .tui;
    const first = args[0];
    if (std.mem.eql(u8, first, "service") and args.len == 1) return .service;
    if (std.mem.eql(u8, first, "leader")) {
        if (args.len == 1) return .leader;
        if (std.mem.eql(u8, args[1], "install") and args.len == 2) return .leader_install;
        if (std.mem.eql(u8, args[1], "device")) {
            if (args.len == 4 and std.mem.eql(u8, args[2], "add")) return .{ .leader_device_add = args[3] };
            if (args.len == 3 and std.mem.eql(u8, args[2], "list")) return .leader_device_list;
            if (args.len == 4 and std.mem.eql(u8, args[2], "remove")) return .{ .leader_device_remove = args[3] };
            return fail("usage: any leader device add <name> | list | remove <id>", .{});
        }
    }
    if (std.mem.eql(u8, first, "stop") and args.len == 1) return .stop;
    if (std.mem.eql(u8, first, "auth")) return parseAuth(args[1..]);
    if (std.mem.eql(u8, first, "sync") and args.len == 1) return .sync;
    if ((std.mem.eql(u8, first, "--version") or std.mem.eql(u8, first, "-V")) and args.len == 1) return .version;
    if ((std.mem.eql(u8, first, "--help") or std.mem.eql(u8, first, "-h")) and args.len == 1) return .help;
    if (std.mem.eql(u8, first, "thread")) {
        if (args.len >= 2 and std.mem.eql(u8, args[1], "new")) return parseNew(args[2..]);
        if (args.len == 2 and std.mem.eql(u8, args[1], "list")) return .thread_list;
        if (args.len >= 2 and std.mem.eql(u8, args[1], "delete")) {
            if (args.len != 3) return fail("usage: any thread delete <id>", .{});
            return .{ .thread_delete = args[2] };
        }
        if (args.len >= 2 and std.mem.eql(u8, args[1], "retry")) {
            if (args.len != 3) return fail("usage: any thread retry <id>", .{});
            return .{ .thread_retry = args[2] };
        }
        if (args.len >= 2 and std.mem.eql(u8, args[1], "ask")) {
            if (args.len < 4) return fail("usage: any thread ask <id> <prompt>", .{});
            var prompt: std.ArrayList(u8) = .empty;
            errdefer prompt.deinit(gpa);
            for (args[3..], 0..) |part, index| {
                if (index > 0) try prompt.append(gpa, ' ');
                try prompt.appendSlice(gpa, part);
            }
            const trimmed = std.mem.trim(u8, prompt.items, " \t");
            if (trimmed.len == 0) {
                prompt.deinit(gpa);
                return fail("usage: any thread ask <id> <prompt>", .{});
            }
            return .{ .thread_ask = .{ .id = args[2], .prompt = try prompt.toOwnedSlice(gpa) } };
        }
    }
    return fail("unknown command `{s}`; try `any --help`", .{first});
}

fn parseAuth(rest: []const []const u8) UsageError!Command {
    var leader: ?[]const u8 = null;
    var device: ?[]const u8 = null;
    var key: ?[]const u8 = null;
    var index: usize = 0;
    while (index < rest.len) : (index += 1) {
        const arg = rest[index];
        if (std.mem.eql(u8, arg, "--device")) {
            index += 1;
            if (index >= rest.len) return fail("--device needs a value", .{});
            device = rest[index];
        } else if (std.mem.eql(u8, arg, "--key")) {
            index += 1;
            if (index >= rest.len) return fail("--key needs a value", .{});
            key = rest[index];
        } else if (leader == null and !std.mem.startsWith(u8, arg, "--")) {
            leader = arg;
        } else {
            return fail("unknown argument `{s}`; {s}", .{ arg, AUTH_USAGE });
        }
    }
    if (leader == null or device == null or key == null) return fail(AUTH_USAGE, .{});
    return .{ .auth = .{ .leader = leader.?, .device = device.?, .key = key.? } };
}

fn parseNew(rest: []const []const u8) UsageError!Command {
    var repo: ?[]const u8 = null;
    var title: ?[]const u8 = null;
    var index: usize = 0;
    while (index < rest.len) : (index += 1) {
        const flag = rest[index];
        if (std.mem.eql(u8, flag, "--repo")) {
            index += 1;
            if (index >= rest.len) return fail("--repo needs a value", .{});
            repo = rest[index];
        } else if (std.mem.eql(u8, flag, "--title")) {
            index += 1;
            if (index >= rest.len) return fail("--title needs a value", .{});
            title = rest[index];
        } else {
            return fail("unknown flag `{s}` for `any thread new`", .{flag});
        }
    }
    if (repo == null) return fail("usage: any thread new --repo <repo>", .{});
    return .{ .thread_new = .{ .repo = repo.?, .title = title } };
}

test "parses thread new with title" {
    const gpa = std.testing.allocator;
    const command = try parse(gpa, &.{ "thread", "new", "--repo", "/srv/app", "--title", "fix" });
    defer command.deinit(gpa);
    try std.testing.expectEqualStrings("/srv/app", command.thread_new.repo);
    try std.testing.expectEqualStrings("fix", command.thread_new.title.?);
}

test "thread new requires repo and rejects unknown flags" {
    const gpa = std.testing.allocator;
    try std.testing.expectError(error.Usage, parse(gpa, &.{ "thread", "new" }));
    try std.testing.expectError(error.Usage, parse(gpa, &.{ "thread", "new", "--repo" }));
    try std.testing.expectError(error.Usage, parse(gpa, &.{ "thread", "new", "--repo", "x", "--bogus", "y" }));
}

test "parses list delete retry and ask" {
    const gpa = std.testing.allocator;
    const list = try parse(gpa, &.{ "thread", "list" });
    try std.testing.expect(list == .thread_list);
    const deleted = try parse(gpa, &.{ "thread", "delete", "abc" });
    try std.testing.expectEqualStrings("abc", deleted.thread_delete);
    const retried = try parse(gpa, &.{ "thread", "retry", "abc" });
    try std.testing.expectEqualStrings("abc", retried.thread_retry);
    const asked = try parse(gpa, &.{ "thread", "ask", "abc", "why", "not" });
    defer asked.deinit(gpa);
    try std.testing.expectEqualStrings("why not", asked.thread_ask.prompt);
    try std.testing.expectError(error.Usage, parse(gpa, &.{ "thread", "delete" }));
    try std.testing.expectError(error.Usage, parse(gpa, &.{ "thread", "ask", "abc" }));
}

test "no arguments opens the TUI" {
    const gpa = std.testing.allocator;
    try std.testing.expect((try parse(gpa, &.{})) == .tui);
    try std.testing.expect((try parse(gpa, &.{"service"})) == .service);
    try std.testing.expect((try parse(gpa, &.{"leader"})) == .leader);
    try std.testing.expect((try parse(gpa, &.{"stop"})) == .stop);
    try std.testing.expect((try parse(gpa, &.{"sync"})) == .sync);
}

test "parses auth and leader device commands" {
    const gpa = std.testing.allocator;
    const auth = try parse(gpa, &.{ "auth", "http://vps:7447", "--device", "d", "--key", "k" });
    try std.testing.expectEqualStrings("http://vps:7447", auth.auth.leader);
    try std.testing.expectEqualStrings("d", auth.auth.device);
    try std.testing.expectEqualStrings("k", auth.auth.key);
    try std.testing.expectError(error.Usage, parse(gpa, &.{"auth"}));

    const add = try parse(gpa, &.{ "leader", "device", "add", "laptop" });
    try std.testing.expectEqualStrings("laptop", add.leader_device_add);
    try std.testing.expect((try parse(gpa, &.{ "leader", "device", "list" })) == .leader_device_list);
    const remove = try parse(gpa, &.{ "leader", "device", "remove", "abc" });
    try std.testing.expectEqualStrings("abc", remove.leader_device_remove);
    try std.testing.expectError(error.Usage, parse(gpa, &.{ "leader", "device", "add" }));
}

test "unknown command is rejected" {
    const gpa = std.testing.allocator;
    try std.testing.expectError(error.Usage, parse(gpa, &.{"bogus"}));
    try std.testing.expectEqualStrings("unknown command `bogus`; try `any --help`", lastErrorMessage());
}
