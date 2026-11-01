const std = @import("std");

pub const core = @import("core.zig");
pub const config = @import("config.zig");
pub const protocol = @import("protocol.zig");
pub const sqlite = @import("sqlite.zig");
pub const store = @import("store.zig");
pub const workspace = @import("workspace.zig");
pub const cli = @import("cli.zig");
pub const tty = @import("tty.zig");
pub const service = @import("service.zig");
pub const client = @import("client.zig");
pub const tui = @import("tui.zig");
pub const tls = @import("tls.zig");
pub const commands = @import("commands.zig");
pub const net = @import("net.zig");

pub fn main(init: std.process.Init) !void {
    const arena = init.arena.allocator();
    const args = try init.minimal.args.toSlice(arena);
    var stdout_buffer: [8192]u8 = undefined;
    var file_writer = std.Io.File.Writer.init(.stdout(), init.io, &stdout_buffer);
    const out = &file_writer.interface;
    commands.execute(init.gpa, init.io, init.environ_map, args[1..], out) catch {
        out.flush() catch {};
        std.debug.print("any: {s}\n", .{commands.lastErrorMessage()});
        std.process.exit(1);
    };
    try out.flush();
}

test {
    _ = core;
    _ = config;
    _ = protocol;
    _ = sqlite;
    _ = store;
    _ = workspace;
    _ = cli;
    _ = tty;
    _ = service;
    _ = client;
    _ = tui;
    _ = tls;
    _ = commands;
    _ = net;
}
