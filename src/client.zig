//! Client for the local service API over the unix socket.
const std = @import("std");
const Allocator = std.mem.Allocator;
const Io = std.Io;
const core = @import("core.zig");
const protocol = @import("protocol.zig");

pub const ClientError = error{ Connect, Protocol, Server, OutOfMemory };

threadlocal var client_message: [512]u8 = @splat(0);

pub fn lastErrorMessage() []const u8 {
    return std.mem.sliceTo(&client_message, 0);
}

fn setMessage(comptime format: []const u8, args: anytype) void {
    const text = std.fmt.bufPrint(&client_message, format, args) catch {
        client_message[0] = 0;
        return;
    };
    client_message[@min(text.len, client_message.len - 1)] = 0;
}

/// Talks to the service listening on one unix socket.
pub const Client = struct {
    gpa: Allocator,
    io: Io,
    socket: []u8,

    /// Creates a client for the socket at `socket`. No connection is made yet.
    pub fn init(gpa: Allocator, io: Io, socket: []const u8) !Client {
        return .{ .gpa = gpa, .io = io, .socket = try gpa.dupe(u8, socket) };
    }

    pub fn deinit(self: *Client) void {
        self.gpa.free(self.socket);
        self.* = undefined;
    }

    /// Returns true if a service is accepting connections.
    pub fn isRunning(self: Client) bool {
        const address = std.Io.net.UnixAddress.init(self.socket) catch return false;
        const stream = address.connect(self.io) catch return false;
        stream.close(self.io);
        return true;
    }

    /// Lists threads that are not deleted.
    pub fn listThreads(self: Client) ![]core.Thread {
        var response = try self.call(.get, "/v1/threads", "");
        defer response.deinit(self.gpa);
        var threads: std.ArrayList(core.Thread) = .empty;
        errdefer {
            for (threads.items) |*thread| thread.deinit(self.gpa);
            threads.deinit(self.gpa);
        }
        var lines = std.mem.splitScalar(u8, response.text(), '\n');
        while (lines.next()) |line| {
            if (line.len == 0) continue;
            try threads.append(self.gpa, try protocol.threadFromRecord(self.gpa, line));
        }
        return try threads.toOwnedSlice(self.gpa);
    }

    /// Creates a thread from `repo` with `title`.
    pub fn createThread(self: Client, repo: []const u8, title: []const u8) !core.Thread {
        const body = try protocol.encodeRecord(self.gpa, &.{ repo, title });
        defer self.gpa.free(body);
        var response = try self.call(.post, "/v1/threads", body);
        defer response.deinit(self.gpa);
        return protocol.threadFromRecord(self.gpa, response.text());
    }

    /// Deletes a thread owned by this device.
    pub fn deleteThread(self: Client, id: []const u8) !core.Thread {
        const path = try std.fmt.allocPrint(self.gpa, "/v1/threads/{s}", .{id});
        defer self.gpa.free(path);
        var response = try self.call(.delete, path, "");
        defer response.deinit(self.gpa);
        return protocol.threadFromRecord(self.gpa, response.text());
    }

    /// Starts the clone of a failed thread again.
    pub fn retryThread(self: Client, id: []const u8) !core.Thread {
        const path = try std.fmt.allocPrint(self.gpa, "/v1/threads/{s}/retry", .{id});
        defer self.gpa.free(path);
        var response = try self.call(.post, path, "");
        defer response.deinit(self.gpa);
        return protocol.threadFromRecord(self.gpa, response.text());
    }

    /// Returns the leader, last sync, and known device names.
    pub fn status(self: Client) !protocol.Status {
        var response = try self.call(.get, "/v1/status", "");
        defer response.deinit(self.gpa);
        return protocol.Status.parse(self.gpa, response.text());
    }

    /// Syncs with the leader now. Returns the service's one-line summary.
    pub fn sync(self: Client) ![]u8 {
        var response = try self.call(.post, "/v1/sync", "");
        defer response.deinit(self.gpa);
        return try self.gpa.dupe(u8, response.text());
    }

    fn call(self: Client, method: protocol.Method, path: []const u8, body: []const u8) !protocol.Response {
        const address = std.Io.net.UnixAddress.init(self.socket) catch |err| {
            setMessage("cannot reach the any service: {s}", .{@errorName(err)});
            return error.Connect;
        };
        const stream = address.connect(self.io) catch |err| {
            setMessage("cannot reach the any service: {s}", .{@errorName(err)});
            return error.Connect;
        };
        defer stream.close(self.io);
        var conn = protocol.Conn.init(stream.socket.handle);
        var request = protocol.Request{
            .method = method,
            .path = try self.gpa.dupe(u8, path),
            .headers = try self.gpa.alloc(protocol.Header, 0),
            .body = try self.gpa.dupe(u8, body),
        };
        defer request.deinit(self.gpa);
        var response = protocol.roundTrip(&conn, self.gpa, request) catch |err| {
            setMessage("service exchange failed: {s}", .{@errorName(err)});
            return error.Protocol;
        };
        if (response.status < 200 or response.status >= 300) {
            setMessage("{s}", .{response.text()});
            response.deinit(self.gpa);
            return error.Server;
        }
        return response;
    }
};
