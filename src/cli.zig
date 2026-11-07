//! Command-line parsing for `any`.
const std = @import("std");

pub const usage =
    \\any installs the silen-infra skill into the current repository.
    \\
    \\usage:
    \\  any                    Create or append .opencode/skills/silen-infra/SKILL.md
    \\  any skill              Same as `any`
    \\  any skill --print      Print the embedded skill to stdout
    \\  any skill --path <p>   Write to a specific file instead
    \\  any skill --force      Replace an existing different file
    \\  any skill --check      Exit 1 unless the skill is installed
    \\  any --version          Print the version
    \\  any --help             Print this help
    \\
;

pub const Install = struct {
    path: ?[]const u8 = null,
    force: bool = false,
    check: bool = false,
};

pub const Action = union(enum) {
    help,
    version,
    print,
    install: Install,
};

pub const ParseError = error{Usage};

threadlocal var message: [512]u8 = @splat(0);

/// The message from the most recent parse failure on this thread.
pub fn lastErrorMessage() []const u8 {
    return std.mem.sliceTo(&message, 0);
}

fn fail(comptime format: []const u8, args: anytype) ParseError {
    const text = std.fmt.bufPrint(&message, format, args) catch "invalid arguments";
    message[@min(text.len, message.len - 1)] = 0;
    return error.Usage;
}

fn is(arg: []const u8, short: []const u8, long: []const u8) bool {
    return std.mem.eql(u8, arg, short) or std.mem.eql(u8, arg, long);
}

/// Parses arguments after the program name.
pub fn parse(args: []const [:0]const u8) ParseError!Action {
    var install: Install = .{};
    var action: ?Action = null;

    var index: usize = 0;
    while (index < args.len) : (index += 1) {
        const arg = args[index];

        if (is(arg, "-h", "--help")) return .help;
        if (is(arg, "-V", "--version")) return .version;
        if (is(arg, "-n", "--print")) {
            action = .print;
            continue;
        }
        if (is(arg, "-f", "--force")) {
            install.force = true;
            continue;
        }
        if (is(arg, "-c", "--check")) {
            install.check = true;
            continue;
        }
        if (is(arg, "-p", "--path")) {
            index += 1;
            if (index >= args.len) return fail("--path needs a value", .{});
            install.path = args[index];
            continue;
        }
        if (std.mem.eql(u8, arg, "skill")) continue;
        if (std.mem.eql(u8, arg, "--")) {
            if (index + 1 < args.len) return fail("unexpected argument `{s}`", .{args[index + 1]});
            continue;
        }
        return fail("unexpected argument `{s}`", .{arg});
    }

    if (action) |chosen| return chosen;
    return .{ .install = install };
}

fn expectInstall(action: Action) Install {
    return switch (action) {
        .install => |install| install,
        else => std.debug.panic("expected an install action", .{}),
    };
}

test "no arguments installs" {
    const install = expectInstall(try parse(&.{}));
    try std.testing.expect(install.path == null);
    try std.testing.expect(!install.force);
}

test "skill subcommand and flags" {
    const install = expectInstall(try parse(&.{ "skill", "--force", "--path", "docs/SKILL.md" }));
    try std.testing.expect(install.force);
    try std.testing.expectEqualStrings("docs/SKILL.md", install.path.?);
}

test "print and check" {
    try std.testing.expect(std.meta.activeTag(try parse(&.{ "skill", "--print" })) == .print);

    const install = expectInstall(try parse(&.{ "skill", "--check" }));
    try std.testing.expect(install.check);
}

test "unknown argument is a usage error" {
    try std.testing.expectError(error.Usage, parse(&.{"install"}));
    try std.testing.expect(std.mem.indexOf(u8, lastErrorMessage(), "unexpected argument") != null);
}

test "path needs a value" {
    try std.testing.expectError(error.Usage, parse(&.{"--path"}));
}
