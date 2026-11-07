//! `any` installs the silen-infra skill into the repository it is run in.
const std = @import("std");
const build_options = @import("build_options");
const cli = @import("cli.zig");
const install = @import("install.zig");
const skill = @import("skill.zig");

pub fn main(init: std.process.Init) !void {
    const arena = init.arena.allocator();
    const args = try init.minimal.args.toSlice(arena);
    run(arena, init.io, args[1..]) catch |err| {
        if (err == error.Usage) {
            std.debug.print("any: {s}\n\n{s}", .{ cli.lastErrorMessage(), cli.usage });
        } else {
            std.debug.print("any: {s}\n", .{@errorName(err)});
        }
        std.process.exit(1);
    };
}

fn run(
    allocator: std.mem.Allocator,
    io: std.Io,
    args: []const [:0]const u8,
) !void {
    const action = try cli.parse(args);

    switch (action) {
        .help => try printOut(io, "{s}", .{cli.usage}),
        .version => try printOut(io, "any {s}\n", .{build_options.version}),
        .print => try printOut(io, "{s}", .{skill.full}),
        .install => |options| {
            const target = options.path orelse try install.defaultPath(allocator);
            const outcome = try install.run(allocator, io, target, options);
            switch (outcome) {
                .created => try printOut(io, "created {s}\n", .{target}),
                .appended => try printOut(io, "appended {s} to {s}\n", .{ skill.name, target }),
                .replaced => try printOut(io, "replaced {s}\n", .{target}),
                .unchanged => try printOut(io, "{s} is already installed at {s}\n", .{ skill.name, target }),
                .absent => {
                    try printOut(io, "{s} is not installed at {s}\n", .{ skill.name, target });
                    std.process.exit(1);
                },
            }
        },
    }
}

fn printOut(io: std.Io, comptime format: []const u8, args: anytype) !void {
    var buffer: [8192]u8 = undefined;
    var file_writer = std.Io.File.Writer.init(.stdout(), io, &buffer);
    try file_writer.interface.print(format, args);
    try file_writer.interface.flush();
}

test {
    _ = cli;
    _ = install;
    _ = skill;
}
