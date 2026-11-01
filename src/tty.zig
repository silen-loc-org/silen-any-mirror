//! Raw terminal mode, window size, and the SIGTERM flag for the service.
//!
//! This module is Linux-only on purpose: the struct layouts and ioctl values
//! match Linux, so other systems fail at compile time instead of corrupting
//! memory silently.
const std = @import("std");
const builtin = @import("builtin");

comptime {
    if (builtin.os.tag != .linux) @compileError("any supports only Linux");
}

const VMIN = 6;
const VTIME = 5;
const TIOCGWINSZ = 0x5413;

var terminate_flag = std.atomic.Value(bool).init(false);

/// Makes SIGTERM set a flag instead of ending the process. Check it with `terminateRequested`.
pub fn installTerminateHandler() void {
    const action: std.posix.Sigaction = .{
        .handler = .{ .handler = onTerminate },
        .mask = std.posix.sigemptyset(),
        .flags = 0,
    };
    std.posix.sigaction(.TERM, &action, null);
}

/// True once SIGTERM has arrived after `installTerminateHandler`.
pub fn terminateRequested() bool {
    return terminate_flag.load(.seq_cst);
}

fn onTerminate(_: std.posix.SIG) callconv(.c) void {
    terminate_flag.store(true, .seq_cst);
}

/// Puts a terminal into raw mode. Deinitializing restores the original settings.
pub const RawMode = struct {
    fd: std.posix.fd_t,
    original: std.posix.termios,

    /// Switches `fd` to raw mode: no line buffering, no echo, no signals from keys.
    pub fn enable(fd: std.posix.fd_t) !RawMode {
        const original = try std.posix.tcgetattr(fd);
        var raw = original;
        raw.lflag.ICANON = false;
        raw.lflag.ECHO = false;
        raw.lflag.ECHONL = false;
        raw.lflag.ISIG = false;
        raw.lflag.IEXTEN = false;
        raw.iflag.IXON = false;
        raw.iflag.ICRNL = false;
        raw.cc[VMIN] = 1;
        raw.cc[VTIME] = 0;
        try std.posix.tcsetattr(fd, .NOW, raw);
        return .{ .fd = fd, .original = original };
    }

    pub fn deinit(self: *RawMode) void {
        std.posix.tcsetattr(self.fd, .NOW, self.original) catch {};
        self.* = undefined;
    }
};

pub const Size = struct { columns: u16, rows: u16 };

/// Returns the terminal size as `(columns, rows)`.
pub fn windowSize(fd: std.posix.fd_t) !Size {
    var size: std.posix.winsize = .{ .row = 0, .col = 0, .xpixel = 0, .ypixel = 0 };
    const rc = std.os.linux.ioctl(fd, TIOCGWINSZ, @intFromPtr(&size));
    if (std.os.linux.errno(rc) != .SUCCESS) return error.IoctlFailed;
    if (size.col == 0 or size.row == 0) return error.ZeroSize;
    return .{ .columns = size.col, .rows = size.row };
}

test "raw mode refuses a pipe" {
    var fds: [2]std.posix.fd_t = undefined;
    const rc = std.os.linux.pipe(&fds);
    try std.testing.expectEqual(std.os.linux.E.SUCCESS, std.os.linux.errno(rc));
    defer {
        _ = std.c.close(fds[0]);
        _ = std.c.close(fds[1]);
    }
    try std.testing.expectError(error.NotATerminal, RawMode.enable(fds[0]));
    try std.testing.expectError(error.IoctlFailed, windowSize(fds[0]));
}
