//! Minimal HTTP/1.1 framing for the local socket and the leader, and the line
//! records the API uses. One request per connection, always with
//! `Content-Length`. No chunked encoding, no keep-alive, no TLS.
const std = @import("std");
const Allocator = std.mem.Allocator;
const core = @import("core.zig");

/// Largest allowed header section, in bytes.
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Largest allowed body, in bytes.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

pub const ProtocolError = error{
    Malformed,
    UnsupportedMethod,
    UnsupportedVersion,
    BadContentLength,
    TooLarge,
    Timeout,
    ConnectionClosed,
} || Allocator.Error;

/// The request methods this protocol uses.
pub const Method = enum {
    get,
    post,
    delete,

    pub fn asStr(self: Method) []const u8 {
        return switch (self) {
            .get => "GET",
            .post => "POST",
            .delete => "DELETE",
        };
    }

    fn parse(text: []const u8) ProtocolError!Method {
        if (std.mem.eql(u8, text, "GET")) return .get;
        if (std.mem.eql(u8, text, "POST")) return .post;
        if (std.mem.eql(u8, text, "DELETE")) return .delete;
        return error.UnsupportedMethod;
    }
};

pub const Header = struct {
    name: []u8,
    value: []u8,
};

/// A parsed request.
pub const Request = struct {
    method: Method,
    path: []u8,
    headers: []Header,
    body: []u8,

    pub fn deinit(self: *Request, gpa: Allocator) void {
        gpa.free(self.path);
        for (self.headers) |item| {
            gpa.free(item.name);
            gpa.free(item.value);
        }
        gpa.free(self.headers);
        gpa.free(self.body);
        self.* = undefined;
    }

    /// Returns the value of the first header named `name` (case-insensitive).
    pub fn header(self: Request, name: []const u8) ?[]const u8 {
        for (self.headers) |item| {
            if (std.ascii.eqlIgnoreCase(item.name, name)) return item.value;
        }
        return null;
    }

    /// Returns the bearer token from the `Authorization` header, if any.
    pub fn bearerToken(self: Request) ?[]const u8 {
        const value = self.header("authorization") orelse return null;
        const prefix = "Bearer ";
        if (!std.mem.startsWith(u8, value, prefix)) return null;
        return value[prefix.len..];
    }
};

/// A response with a status code and a body. The body is always owned.
pub const Response = struct {
    status: u16,
    body: []u8,

    pub fn init(gpa: Allocator, status: u16, body: []const u8) !Response {
        return .{ .status = status, .body = try gpa.dupe(u8, body) };
    }

    pub fn deinit(self: *Response, gpa: Allocator) void {
        gpa.free(self.body);
        self.* = undefined;
    }

    pub fn text(self: Response) []const u8 {
        return self.body;
    }
};

/// A buffered connection over one file descriptor.
pub const Conn = struct {
    fd: std.posix.fd_t,
    start: usize = 0,
    end: usize = 0,
    buffer: [8192]u8 = undefined,

    pub fn init(fd: std.posix.fd_t) Conn {
        return .{ .fd = fd };
    }

    fn fill(self: *Conn) ProtocolError!usize {
        if (self.start < self.end) return self.end - self.start;
        const read = std.posix.read(self.fd, &self.buffer) catch |err| switch (err) {
            error.WouldBlock => return error.Timeout,
            else => return error.Malformed,
        };
        self.start = 0;
        self.end = read;
        return read;
    }

    /// Reads one line without its line ending. `null` means the peer closed the stream first.
    pub fn readLine(self: *Conn, gpa: Allocator) ProtocolError!?[]u8 {
        var out: std.ArrayList(u8) = .empty;
        errdefer out.deinit(gpa);
        while (true) {
            if (self.start >= self.end) {
                const read = try self.fill();
                if (read == 0) {
                    if (out.items.len == 0) return null;
                    break;
                }
            }
            const byte = self.buffer[self.start];
            self.start += 1;
            if (byte == '\n') break;
            if (out.items.len >= MAX_HEADER_BYTES) return error.TooLarge;
            try out.append(gpa, byte);
        }
        if (out.items.len > 0 and out.items[out.items.len - 1] == '\r') {
            _ = out.pop();
        }
        return try out.toOwnedSlice(gpa);
    }

    /// Reads exactly `length` bytes.
    pub fn readExact(self: *Conn, gpa: Allocator, length: usize) ProtocolError![]u8 {
        const out = try gpa.alloc(u8, length);
        errdefer gpa.free(out);
        var filled: usize = 0;
        while (filled < length) {
            if (self.start >= self.end) {
                const read = try self.fill();
                if (read == 0) return error.ConnectionClosed;
            }
            const take = @min(length - filled, self.end - self.start);
            @memcpy(out[filled .. filled + take], self.buffer[self.start .. self.start + take]);
            self.start += take;
            filled += take;
        }
        return out;
    }

    /// Writes every byte or returns an error.
    pub fn writeAll(self: *Conn, bytes: []const u8) ProtocolError!void {
        var offset: usize = 0;
        while (offset < bytes.len) {
            const rc = std.c.write(self.fd, bytes.ptr + offset, bytes.len - offset);
            if (rc < 0) {
                switch (std.c.errno(rc)) {
                    .INTR => continue,
                    .AGAIN => return error.Timeout,
                    else => return error.Malformed,
                }
            }
            if (rc == 0) return error.ConnectionClosed;
            offset += @intCast(rc);
        }
    }
};

/// Reads one request. Returns `null` if the peer closed the stream before sending anything.
pub fn readRequest(conn: *Conn, gpa: Allocator) ProtocolError!?Request {
    const head = try readHead(conn, gpa) orelse return null;
    var request = head.request;
    errdefer request.deinit(gpa);
    gpa.free(request.body);
    request.body = try readBody(conn, gpa, head.length);
    return request;
}

pub const Head = struct {
    request: Request,
    length: usize,
};

/// Reads the request line and headers only.
pub fn readHead(conn: *Conn, gpa: Allocator) ProtocolError!?Head {
    const line = try conn.readLine(gpa) orelse return null;
    defer gpa.free(line);
    const parsed = try parseRequestLine(line);
    const headers = try readHeaders(conn, gpa);
    errdefer freeHeaders(gpa, headers);
    var length: usize = 0;
    for (headers) |header| {
        if (std.ascii.eqlIgnoreCase(header.name, "content-length")) {
            length = std.fmt.parseInt(usize, header.value, 10) catch return error.BadContentLength;
            if (length > MAX_BODY_BYTES) return error.TooLarge;
        }
    }
    const path = try gpa.dupe(u8, parsed.path);
    return .{
        .request = .{
            .method = parsed.method,
            .path = path,
            .headers = headers,
            .body = try gpa.alloc(u8, 0),
        },
        .length = length,
    };
}

pub fn readBody(conn: *Conn, gpa: Allocator, length: usize) ProtocolError![]u8 {
    if (length == 0) return gpa.alloc(u8, 0);
    return conn.readExact(gpa, length);
}

fn freeHeaders(gpa: Allocator, headers: []Header) void {
    for (headers) |header| {
        gpa.free(header.name);
        gpa.free(header.value);
    }
    gpa.free(headers);
}

/// Writes one request, with `Connection: close` and a `Content-Length`.
pub fn writeRequest(conn: *Conn, gpa: Allocator, request: Request) !void {
    const head = try std.fmt.allocPrint(gpa, "{s} {s} HTTP/1.1\r\nHost: any\r\nContent-Length: {d}\r\nConnection: close\r\n", .{
        request.method.asStr(),
        request.path,
        request.body.len,
    });
    defer gpa.free(head);
    try conn.writeAll(head);
    for (request.headers) |header| {
        const line = try std.fmt.allocPrint(gpa, "{s}: {s}\r\n", .{ header.name, header.value });
        defer gpa.free(line);
        try conn.writeAll(line);
    }
    try conn.writeAll("\r\n");
    try conn.writeAll(request.body);
}

/// Writes one response, with `Connection: close` and a `Content-Length`.
pub fn writeResponse(conn: *Conn, gpa: Allocator, response: Response) !void {
    const head = try std.fmt.allocPrint(gpa, "HTTP/1.1 {d} {s}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {d}\r\nConnection: close\r\n\r\n", .{
        response.status,
        reasonPhrase(response.status),
        response.body.len,
    });
    defer gpa.free(head);
    try conn.writeAll(head);
    try conn.writeAll(response.body);
}

/// Reads one response. A body without `Content-Length` is read to end of stream.
pub fn readResponse(conn: *Conn, gpa: Allocator) ProtocolError!Response {
    const line = try conn.readLine(gpa) orelse return error.ConnectionClosed;
    defer gpa.free(line);
    const status = try parseStatusLine(line);
    const headers = try readHeaders(conn, gpa);
    defer freeHeaders(gpa, headers);
    for (headers) |header| {
        if (std.ascii.eqlIgnoreCase(header.name, "content-length")) {
            const length = std.fmt.parseInt(usize, header.value, 10) catch return error.BadContentLength;
            if (length > MAX_BODY_BYTES) return error.TooLarge;
            return .{ .status = status, .body = try conn.readExact(gpa, length) };
        }
    }
    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(gpa);
    while (true) {
        const read = try conn.fill();
        if (read == 0) break;
        try out.appendSlice(gpa, conn.buffer[conn.start .. conn.start + read]);
        conn.start += read;
        if (out.items.len > MAX_BODY_BYTES) return error.TooLarge;
    }
    return .{ .status = status, .body = try out.toOwnedSlice(gpa) };
}

fn parseRequestLine(line: []const u8) ProtocolError!struct { method: Method, path: []const u8 } {
    var parts = std.mem.splitScalar(u8, line, ' ');
    const method_text = parts.next() orelse return error.Malformed;
    const path = parts.next() orelse return error.Malformed;
    const version = parts.next() orelse return error.Malformed;
    if (parts.next() != null) return error.Malformed;
    if (!std.mem.startsWith(u8, version, "HTTP/1.")) return error.UnsupportedVersion;
    return .{ .method = try Method.parse(method_text), .path = path };
}

fn parseStatusLine(line: []const u8) ProtocolError!u16 {
    var parts = std.mem.splitScalar(u8, line, ' ');
    const version = parts.next() orelse return error.Malformed;
    const code = parts.next() orelse return error.Malformed;
    if (!std.mem.startsWith(u8, version, "HTTP/1.")) return error.Malformed;
    return std.fmt.parseInt(u16, code, 10) catch error.Malformed;
}

fn readHeaders(conn: *Conn, gpa: Allocator) ProtocolError![]Header {
    var headers: std.ArrayList(Header) = .empty;
    errdefer {
        for (headers.items) |item| {
            gpa.free(item.name);
            gpa.free(item.value);
        }
        headers.deinit(gpa);
    }
    while (true) {
        const line = try conn.readLine(gpa) orelse return error.Malformed;
        defer gpa.free(line);
        if (line.len == 0) break;
        const colon = std.mem.findScalar(u8, line, ':') orelse return error.Malformed;
        const name = std.mem.trim(u8, line[0..colon], " \t");
        const value = std.mem.trim(u8, line[colon + 1 ..], " \t");
        const name_copy = try gpa.alloc(u8, name.len);
        errdefer gpa.free(name_copy);
        for (name, 0..) |byte, index| name_copy[index] = std.ascii.toLower(byte);
        const value_copy = try gpa.dupe(u8, value);
        try headers.append(gpa, .{ .name = name_copy, .value = value_copy });
    }
    return try headers.toOwnedSlice(gpa);
}

/// Sends one request over `conn` and reads the response.
pub fn roundTrip(conn: *Conn, gpa: Allocator, request: Request) !Response {
    try writeRequest(conn, gpa, request);
    return readResponse(conn, gpa);
}

pub fn serveOnce(conn: *Conn, gpa: Allocator, context: anytype, handler: fn (@TypeOf(context), *Request) anyerror!Response) !void {
    const request = readRequest(conn, gpa) catch |err| {
        var failure = try Response.init(gpa, 400, @errorName(err));
        defer failure.deinit(gpa);
        writeResponse(conn, gpa, failure) catch {};
        return err;
    } orelse return;
    var owned = request;
    defer owned.deinit(gpa);
    var response = try handler(context, &owned);
    defer response.deinit(gpa);
    try writeResponse(conn, gpa, response);
}

/// Encodes fields as one line. Tabs separate fields; `\`, tab, CR, and LF inside a field are escaped.
pub fn encodeRecord(gpa: Allocator, fields: []const []const u8) ![]u8 {
    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(gpa);
    for (fields, 0..) |field, index| {
        if (index > 0) try out.append(gpa, '\t');
        for (field) |byte| {
            switch (byte) {
                '\\' => try out.appendSlice(gpa, "\\\\"),
                '\t' => try out.appendSlice(gpa, "\\t"),
                '\n' => try out.appendSlice(gpa, "\\n"),
                '\r' => try out.appendSlice(gpa, "\\r"),
                else => try out.append(gpa, byte),
            }
        }
    }
    return try out.toOwnedSlice(gpa);
}

/// Decodes one line produced by `encodeRecord`.
pub fn decodeRecord(gpa: Allocator, line: []const u8) ![][]u8 {
    var fields: std.ArrayList([]u8) = .empty;
    errdefer {
        for (fields.items) |field| gpa.free(field);
        fields.deinit(gpa);
    }
    var current: std.ArrayList(u8) = .empty;
    errdefer current.deinit(gpa);
    var index: usize = 0;
    while (index < line.len) : (index += 1) {
        const byte = line[index];
        switch (byte) {
            '\t' => {
                try fields.append(gpa, try current.toOwnedSlice(gpa));
                current = .empty;
            },
            '\\' => {
                index += 1;
                if (index >= line.len) return error.Malformed;
                const escaped: u8 = switch (line[index]) {
                    '\\' => '\\',
                    't' => '\t',
                    'n' => '\n',
                    'r' => '\r',
                    else => return error.Malformed,
                };
                try current.append(gpa, escaped);
            },
            else => try current.append(gpa, byte),
        }
    }
    try fields.append(gpa, try current.toOwnedSlice(gpa));
    return try fields.toOwnedSlice(gpa);
}

pub fn freeFields(gpa: Allocator, fields: [][]u8) void {
    for (fields) |field| gpa.free(field);
    gpa.free(fields);
}

pub const Sequenced = struct {
    seq: i64,
    thread: core.Thread,

    pub fn deinit(self: *Sequenced, gpa: Allocator) void {
        self.thread.deinit(gpa);
        self.* = undefined;
    }
};

/// Encodes a thread as one record line.
pub fn threadRecord(gpa: Allocator, thread: core.Thread) ![]u8 {
    return encodeRecord(gpa, &.{
        thread.id,
        thread.repo,
        thread.title,
        thread.clone_path,
        thread.status.asStr(),
        thread.owner,
        if (thread.deleted) "1" else "0",
    });
}

/// Decodes a thread from one record line.
pub fn threadFromRecord(gpa: Allocator, line: []const u8) !core.Thread {
    const fields = try decodeRecord(gpa, line);
    defer freeFields(gpa, fields);
    if (fields.len != 7) return error.Malformed;
    _ = core.parseId(fields[0]) catch return error.Malformed;
    _ = core.parseId(fields[5]) catch return error.Malformed;
    const status = core.ThreadStatus.parse(fields[4]) catch return error.Malformed;
    return core.Thread.init(gpa, fields[0], fields[1], fields[2], fields[3], status, fields[5], std.mem.eql(u8, fields[6], "1"));
}

/// Encodes a sequence number and a thread as one line.
pub fn sequencedLine(gpa: Allocator, seq: i64, thread: core.Thread) ![]u8 {
    const record = try threadRecord(gpa, thread);
    defer gpa.free(record);
    return std.fmt.allocPrint(gpa, "{d}\t{s}", .{ seq, record });
}

/// Decodes a line produced by `sequencedLine`.
pub fn parseSequencedLine(gpa: Allocator, line: []const u8) !Sequenced {
    const tab = std.mem.findScalar(u8, line, '\t') orelse return error.Malformed;
    const seq = std.fmt.parseInt(i64, line[0..tab], 10) catch return error.Malformed;
    const thread = try threadFromRecord(gpa, line[tab + 1 ..]);
    return .{ .seq = seq, .thread = thread };
}

/// Encodes the leader's answer to a push.
pub fn ackLine(gpa: Allocator, last_seq: i64, rejected: usize) ![]u8 {
    const last = try std.fmt.allocPrint(gpa, "{d}", .{last_seq});
    defer gpa.free(last);
    const count = try std.fmt.allocPrint(gpa, "{d}", .{rejected});
    defer gpa.free(count);
    return encodeRecord(gpa, &.{ "ok", last, count });
}

pub const Ack = struct { last_seq: i64, rejected: usize };

/// Decodes the leader's answer to a push.
pub fn parseAck(gpa: Allocator, line: []const u8) !Ack {
    const fields = try decodeRecord(gpa, line);
    defer freeFields(gpa, fields);
    if (fields.len != 3 or !std.mem.eql(u8, fields[0], "ok")) return error.Malformed;
    return .{
        .last_seq = std.fmt.parseInt(i64, fields[1], 10) catch return error.Malformed,
        .rejected = std.fmt.parseInt(usize, fields[2], 10) catch return error.Malformed,
    };
}

/// One known device as the status report shows it.
pub const SeenDevice = struct {
    id: []u8,
    name: []u8,
    last_seen: i64,
};

/// What the service knows about the leader and the devices.
pub const Status = struct {
    leader: ?[]u8 = null,
    last_sync_ok: ?i64 = null,
    last_sync_error: ?[]u8 = null,
    this_device: ?[]u8 = null,
    devices: []SeenDevice = &.{},

    pub fn deinit(self: *Status, gpa: Allocator) void {
        if (self.leader) |text| gpa.free(text);
        if (self.last_sync_error) |text| gpa.free(text);
        if (self.this_device) |text| gpa.free(text);
        for (self.devices) |device| {
            gpa.free(device.id);
            gpa.free(device.name);
        }
        gpa.free(self.devices);
        self.* = undefined;
    }

    /// Encodes the status, one record per line.
    pub fn toText(self: Status, gpa: Allocator) ![]u8 {
        var out: std.ArrayList(u8) = .empty;
        errdefer out.deinit(gpa);
        if (self.leader) |leader| {
            const line = try encodeRecord(gpa, &.{ "leader", leader });
            defer gpa.free(line);
            try out.appendSlice(gpa, line);
        }
        if (self.last_sync_ok) |at| {
            const value = try std.fmt.allocPrint(gpa, "{d}", .{at});
            defer gpa.free(value);
            const line = try encodeRecord(gpa, &.{ "last_sync_ok", value });
            defer gpa.free(line);
            if (out.items.len > 0) try out.append(gpa, '\n');
            try out.appendSlice(gpa, line);
        }
        if (self.last_sync_error) |err| {
            const line = try encodeRecord(gpa, &.{ "last_sync_error", err });
            defer gpa.free(line);
            if (out.items.len > 0) try out.append(gpa, '\n');
            try out.appendSlice(gpa, line);
        }
        if (self.this_device) |id| {
            const line = try encodeRecord(gpa, &.{ "this_device", id });
            defer gpa.free(line);
            if (out.items.len > 0) try out.append(gpa, '\n');
            try out.appendSlice(gpa, line);
        }
        for (self.devices) |device| {
            const seen = try std.fmt.allocPrint(gpa, "{d}", .{device.last_seen});
            defer gpa.free(seen);
            const line = try encodeRecord(gpa, &.{ "device", device.id, device.name, seen });
            defer gpa.free(line);
            if (out.items.len > 0) try out.append(gpa, '\n');
            try out.appendSlice(gpa, line);
        }
        return try out.toOwnedSlice(gpa);
    }

    /// Decodes a status produced by `toText`.
    pub fn parse(gpa: Allocator, text: []const u8) !Status {
        var status = Status{};
        errdefer status.deinit(gpa);
        var devices: std.ArrayList(SeenDevice) = .empty;
        errdefer {
            for (devices.items) |device| {
                gpa.free(device.id);
                gpa.free(device.name);
            }
            devices.deinit(gpa);
        }
        var lines = std.mem.splitScalar(u8, text, '\n');
        while (lines.next()) |line| {
            if (line.len == 0) continue;
            const fields = try decodeRecord(gpa, line);
            defer freeFields(gpa, fields);
            if (fields.len == 2 and std.mem.eql(u8, fields[0], "leader")) {
                status.leader = try gpa.dupe(u8, fields[1]);
            } else if (fields.len == 2 and std.mem.eql(u8, fields[0], "last_sync_ok")) {
                status.last_sync_ok = std.fmt.parseInt(i64, fields[1], 10) catch return error.Malformed;
            } else if (fields.len == 2 and std.mem.eql(u8, fields[0], "last_sync_error")) {
                status.last_sync_error = try gpa.dupe(u8, fields[1]);
            } else if (fields.len == 2 and std.mem.eql(u8, fields[0], "this_device")) {
                status.this_device = try gpa.dupe(u8, fields[1]);
            } else if (fields.len == 4 and std.mem.eql(u8, fields[0], "device")) {
                try devices.append(gpa, .{
                    .id = try gpa.dupe(u8, fields[1]),
                    .name = try gpa.dupe(u8, fields[2]),
                    .last_seen = std.fmt.parseInt(i64, fields[3], 10) catch return error.Malformed,
                });
            } else {
                return error.Malformed;
            }
        }
        status.devices = try devices.toOwnedSlice(gpa);
        return status;
    }
};

fn reasonPhrase(status: u16) []const u8 {
    return switch (status) {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        else => "Unknown",
    };
}

test "record roundtrip with tabs newlines and backslashes" {
    const gpa = std.testing.allocator;
    const fields = [_][]const u8{ "a\tb", "line\nbreak", "back\\slash", "cr\r", "" };
    const line = try encodeRecord(gpa, &fields);
    defer gpa.free(line);
    try std.testing.expect(std.mem.findScalar(u8, line, '\n') == null);
    const decoded = try decodeRecord(gpa, line);
    defer freeFields(gpa, decoded);
    try std.testing.expectEqual(fields.len, decoded.len);
    for (fields, decoded) |expected, actual| try std.testing.expectEqualStrings(expected, actual);
}

test "decode rejects unknown escape" {
    const gpa = std.testing.allocator;
    try std.testing.expectError(error.Malformed, decodeRecord(gpa, "bad\\q"));
    try std.testing.expectError(error.Malformed, decodeRecord(gpa, "dangling\\"));
}

test "request roundtrips over a pipe" {
    const gpa = std.testing.allocator;
    var fds: [2]std.posix.fd_t = undefined;
    const rc = std.os.linux.pipe(&fds);
    try std.testing.expectEqual(std.os.linux.E.SUCCESS, std.os.linux.errno(rc));
    defer {
        _ = std.c.close(fds[0]);
        _ = std.c.close(fds[1]);
    }
    var writer = Conn.init(fds[1]);
    var reader = Conn.init(fds[0]);
    var request = Request{
        .method = .post,
        .path = try gpa.dupe(u8, "/v1/threads"),
        .headers = try gpa.alloc(Header, 1),
        .body = try gpa.dupe(u8, "hello"),
    };
    request.headers[0] = .{ .name = try gpa.dupe(u8, "authorization"), .value = try gpa.dupe(u8, "Bearer secret") };
    defer request.deinit(gpa);
    try writeRequest(&writer, gpa, request);
    var parsed = (try readRequest(&reader, gpa)).?;
    defer parsed.deinit(gpa);
    try std.testing.expectEqual(Method.post, parsed.method);
    try std.testing.expectEqualStrings("/v1/threads", parsed.path);
    try std.testing.expectEqualStrings("hello", parsed.body);
    try std.testing.expectEqualStrings("secret", parsed.bearerToken().?);
}

test "thread and status records roundtrip" {
    const gpa = std.testing.allocator;
    var thread = try core.Thread.init(gpa, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "/srv/app", "fix\ttabs", "/home/me/clones/a", .failed, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", true);
    defer thread.deinit(gpa);
    const line = try threadRecord(gpa, thread);
    defer gpa.free(line);
    const parsed = try threadFromRecord(gpa, line);
    var owned = parsed;
    defer owned.deinit(gpa);
    try std.testing.expect(thread.eql(owned));

    const seq_line = try sequencedLine(gpa, 7, thread);
    defer gpa.free(seq_line);
    var seq = try parseSequencedLine(gpa, seq_line);
    defer seq.deinit(gpa);
    try std.testing.expectEqual(@as(i64, 7), seq.seq);
    try std.testing.expect(thread.eql(seq.thread));

    const ack = try ackLine(gpa, 12, 2);
    defer gpa.free(ack);
    const parsed_ack = try parseAck(gpa, ack);
    try std.testing.expectEqual(@as(i64, 12), parsed_ack.last_seq);
    try std.testing.expectEqual(@as(usize, 2), parsed_ack.rejected);
}

test "status roundtrips with tricky text" {
    const gpa = std.testing.allocator;
    var status = Status{
        .leader = try gpa.dupe(u8, "http://vps:7447"),
        .last_sync_ok = 1_700_000_000,
        .last_sync_error = try gpa.dupe(u8, "refused\nby\tleader"),
        .this_device = try gpa.dupe(u8, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        .devices = try gpa.alloc(SeenDevice, 1),
    };
    defer status.deinit(gpa);
    status.devices[0] = .{
        .id = try gpa.dupe(u8, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        .name = try gpa.dupe(u8, "laptop\tone"),
        .last_seen = 42,
    };
    const text = try status.toText(gpa);
    defer gpa.free(text);
    var parsed = try Status.parse(gpa, text);
    defer parsed.deinit(gpa);
    try std.testing.expectEqualStrings(status.leader.?, parsed.leader.?);
    try std.testing.expectEqual(status.last_sync_ok.?, parsed.last_sync_ok.?);
    try std.testing.expectEqualStrings(status.devices[0].name, parsed.devices[0].name);
}

test "status rejects unknown lines" {
    const gpa = std.testing.allocator;
    var parsed = Status.parse(gpa, "mystery\tvalue") catch |err| {
        try std.testing.expectEqual(error.Malformed, err);
        return;
    };
    parsed.deinit(gpa);
    return error.TestUnexpectedResult;
}
