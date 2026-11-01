//! Resolving and connecting to TCP hosts, trying every address the resolver returns.
const std = @import("std");
const Allocator = std.mem.Allocator;
const Io = std.Io;

pub fn connect(allocator: Allocator, io: Io, host: []const u8, port: u16, timeout_seconds: i64) !std.Io.net.Stream {
    const host_z = try allocator.allocSentinel(u8, host.len, 0);
    defer allocator.free(host_z);
    @memcpy(host_z, host);
    var hints = std.mem.zeroes(std.c.addrinfo);
    hints.family = std.c.AF.UNSPEC;
    hints.socktype = std.c.SOCK.STREAM;
    var result: ?*std.c.addrinfo = null;
    const rc = std.c.getaddrinfo(host_z.ptr, null, null, &result);
    if (@backingInt(rc) != 0) return error.UnknownHostName;
    defer if (result) |first| std.c.freeaddrinfo(first);
    var current = result;
    var last_error: anyerror = error.UnknownHostName;
    while (current) |info| : (current = info.next) {
        const address: std.Io.net.IpAddress = switch (info.family) {
            std.c.AF.INET => blk: {
                const sockaddr: *const std.c.sockaddr.in = @ptrCast(@alignCast(info.addr orelse continue));
                break :blk .{ .ip4 = .{ .bytes = @bitCast(sockaddr.addr), .port = port } };
            },
            std.c.AF.INET6 => blk: {
                const sockaddr: *const std.c.sockaddr.in6 = @ptrCast(@alignCast(info.addr orelse continue));
                break :blk .{ .ip6 = .{ .bytes = sockaddr.addr, .port = port } };
            },
            else => continue,
        };
        _ = timeout_seconds;
        const stream = address.connect(io, .{ .mode = .stream }) catch |err| {
            last_error = err;
            continue;
        };
        return stream;
    }
    return last_error;
}
