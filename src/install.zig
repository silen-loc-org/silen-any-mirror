//! Installing the embedded skill into a repository.
const std = @import("std");
const cli = @import("cli.zig");
const skill = @import("skill.zig");

const max_existing_bytes = 4 * 1024 * 1024;

pub const Outcome = enum {
    /// The file did not exist and was written.
    created,
    /// The file existed with other content and the skill was appended.
    appended,
    /// The file existed and --force replaced it.
    replaced,
    /// The file already contains the skill.
    unchanged,
    /// --check ran but the skill is not installed.
    absent,
};

/// `.opencode/skills/silen-infra/SKILL.md` relative to the current directory.
pub fn defaultPath(allocator: std.mem.Allocator) ![]u8 {
    return std.fs.path.join(allocator, &.{ ".opencode", "skills", skill.name, skill.file_name });
}

/// Creates or appends the skill at `target`. Never writes outside the target.
pub fn run(
    allocator: std.mem.Allocator,
    io: std.Io,
    target: []const u8,
    options: cli.Install,
) !Outcome {
    const existing = try readOrNull(allocator, io, target);

    if (options.check) {
        if (existing) |text| {
            if (skill.contains(text)) return .unchanged;
        }
        return .absent;
    }

    if (existing) |text| {
        if (skill.contains(text)) return .unchanged;
        if (options.force) {
            try writeFile(io, target, skill.full);
            return .replaced;
        }
        const merged = try skill.appended(allocator, text);
        try writeFile(io, target, merged);
        return .appended;
    }

    try writeFile(io, target, skill.full);
    return .created;
}

fn readOrNull(
    allocator: std.mem.Allocator,
    io: std.Io,
    path: []const u8,
) !?[]u8 {
    return std.Io.Dir.cwd().readFileAlloc(io, path, allocator, .limited(max_existing_bytes)) catch |err| switch (err) {
        error.FileNotFound => null,
        else => return err,
    };
}

fn writeFile(io: std.Io, path: []const u8, data: []const u8) !void {
    if (std.fs.path.dirname(path)) |dir| {
        if (dir.len != 0) try std.Io.Dir.cwd().createDirPath(io, dir);
    }
    try std.Io.Dir.cwd().writeFile(io, .{ .sub_path = path, .data = data });
}

test "default path is the opencode skills directory" {
    const path = try defaultPath(std.testing.allocator);
    defer std.testing.allocator.free(path);
    try std.testing.expectEqualStrings(
        ".opencode/skills/silen-infra/SKILL.md",
        path,
    );
}
