//! TLS client for any, built on vendored BearSSL, plus a minimal HTTPS POST
//! helper. The trust store is the system CA bundle, read at runtime.
const std = @import("std");
const Allocator = std.mem.Allocator;
const Io = std.Io;
const net = @import("net.zig");

const c = @import("bearssl");

const IOBUF_SIZE = 33178;

fn dupeZ(gpa: Allocator, text: []const u8) ![:0]u8 {
    const out = try gpa.allocSentinel(u8, text.len, 0);
    @memcpy(out, text);
    return out;
}

const OwnedAnchor = struct {
    dn: []u8,
    key_type: u8,
    rsa_n: []u8,
    rsa_e: []u8,
    ec_q: []u8,
    ec_curve: i32,
};

pub const TlsError = error{
    Connect,
    Handshake,
    Read,
    Write,
    OutOfMemory,
    CertificateDecode,
};

/// A TLS connection. Allocated on the heap because BearSSL keeps pointers into
/// the buffers, so the value must never move.
pub const TlsStream = struct {
    gpa: Allocator,
    io: Io,
    tcp: std.Io.net.Stream,
    client: c.br_ssl_client_context,
    x509: c.br_x509_minimal_context,
    ioc: c.br_sslio_context,
    iobuf: *[IOBUF_SIZE]u8,
    anchors_storage: []OwnedAnchor,
    anchors: []c.br_x509_trust_anchor,

    /// Connects to `host:port` and completes the TLS handshake.
    pub fn connect(gpa: Allocator, io: Io, env: *const std.process.Environ.Map, host: []const u8, port: u16) !*TlsStream {
        const tcp = net.connect(gpa, io, host, port, 30) catch return error.Connect;
        errdefer tcp.close(io);
        setTimeout(tcp.socket.handle);

        const self = try gpa.create(TlsStream);
        errdefer gpa.destroy(self);
        self.* = .{
            .gpa = gpa,
            .io = io,
            .tcp = tcp,
            .client = std.mem.zeroes(c.br_ssl_client_context),
            .x509 = std.mem.zeroes(c.br_x509_minimal_context),
            .ioc = std.mem.zeroes(c.br_sslio_context),
            .iobuf = undefined,
            .anchors_storage = &.{},
            .anchors = &.{},
        };
        errdefer self.freeAnchors();

        self.iobuf = try gpa.create([IOBUF_SIZE]u8);
        errdefer gpa.destroy(self.iobuf);
        self.anchors_storage = try loadSystemAnchors(gpa, io, env);
        self.anchors = try buildAnchors(gpa, self.anchors_storage);

        const host_z = try dupeZ(gpa, host);
        defer gpa.free(host_z);

        c.br_ssl_client_init_full(&self.client, &self.x509, self.anchors.ptr, self.anchors.len);
        c.br_ssl_engine_set_buffer(&self.client.eng, self.iobuf, IOBUF_SIZE, 1);
        if (c.br_ssl_client_reset(&self.client, host_z.ptr, 0) == 0) return error.Handshake;
        c.br_sslio_init(
            &self.ioc,
            &self.client.eng,
            sockRead,
            &self.tcp,
            sockWrite,
            &self.tcp,
        );
        return self;
    }

    pub fn deinit(self: *TlsStream) void {
        const gpa = self.gpa;
        self.tcp.close(self.io);
        self.freeAnchors();
        gpa.destroy(self.iobuf);
        gpa.destroy(self);
    }

    fn freeAnchors(self: *TlsStream) void {
        const gpa = self.gpa;
        for (self.anchors_storage) |anchor| {
            gpa.free(anchor.dn);
            gpa.free(anchor.rsa_n);
            gpa.free(anchor.rsa_e);
            gpa.free(anchor.ec_q);
        }
        if (self.anchors_storage.len > 0) gpa.free(self.anchors_storage);
        if (self.anchors.len > 0) gpa.free(self.anchors);
    }

    pub fn read(self: *TlsStream, buffer: []u8) !usize {
        if (buffer.len == 0) return 0;
        const rc = c.br_sslio_read(&self.ioc, buffer.ptr, buffer.len);
        if (rc < 0) {
            const err = c.any_br_ssl_engine_last_error(&self.client);
            if (err == 0) return 0;
            return error.Read;
        }
        return @intCast(rc);
    }

    pub fn writeAll(self: *TlsStream, bytes: []const u8) !void {
        if (bytes.len == 0) return;
        const rc = c.br_sslio_write_all(&self.ioc, bytes.ptr, bytes.len);
        if (rc < 0) {
            const err = c.any_br_ssl_engine_last_error(&self.client);
            if (err == 0) return;
            return error.Write;
        }
    }

    pub fn flush(self: *TlsStream) !void {
        const rc = c.br_sslio_flush(&self.ioc);
        if (rc < 0) {
            const err = c.any_br_ssl_engine_last_error(&self.client);
            if (err == 0) return;
            return error.Write;
        }
    }
};

fn setTimeout(fd: std.posix.fd_t) void {
    const timeout = std.posix.system.timeval{ .sec = 30, .usec = 0 };
    std.posix.setsockopt(fd, std.posix.SOL.SOCKET, std.posix.SO.RCVTIMEO, std.mem.asBytes(&timeout)) catch {};
    std.posix.setsockopt(fd, std.posix.SOL.SOCKET, std.posix.SO.SNDTIMEO, std.mem.asBytes(&timeout)) catch {};
}

fn sockRead(ctx: ?*anyopaque, buf: [*c]u8, len: usize) callconv(.c) c_int {
    const stream: *std.Io.net.Stream = @ptrCast(@alignCast(ctx orelse return -1));
    const slice = buf[0..len];
    const read = std.posix.read(stream.socket.handle, slice) catch return -1;
    if (read == 0) return -1;
    return @intCast(read);
}

fn sockWrite(ctx: ?*anyopaque, buf: [*c]const u8, len: usize) callconv(.c) c_int {
    const stream: *std.Io.net.Stream = @ptrCast(@alignCast(ctx orelse return -1));
    var offset: usize = 0;
    while (offset < len) {
        const rc = std.c.write(stream.socket.handle, buf + offset, len - offset);
        if (rc < 0) return -1;
        if (rc == 0) return -1;
        offset += @intCast(rc);
    }
    return @intCast(len);
}

const DnSink = struct {
    gpa: Allocator,
    list: *std.ArrayList(u8),
};

fn appendDn(ctx: ?*anyopaque, data: ?*const anyopaque, len: usize) callconv(.c) void {
    const sink: *DnSink = @ptrCast(@alignCast(ctx orelse return));
    const bytes: [*]const u8 = @ptrCast(data orelse return);
    sink.list.appendSlice(sink.gpa, bytes[0..len]) catch {};
}

fn decodeCert(gpa: Allocator, der: []const u8) !?OwnedAnchor {
    var decoder = std.mem.zeroes(c.br_x509_decoder_context);
    var dn: std.ArrayList(u8) = .empty;
    defer dn.deinit(gpa);
    var sink = DnSink{ .gpa = gpa, .list = &dn };
    c.br_x509_decoder_init(&decoder, appendDn, &sink);
    c.br_x509_decoder_push(&decoder, der.ptr, der.len);
    if (c.any_br_x509_decoder_last_error(&decoder) != 0) return null;
    const pkey_ptr = c.any_br_x509_decoder_get_pkey(&decoder);
    if (pkey_ptr == null) return null;
    const pkey = pkey_ptr[0];

    var anchor = OwnedAnchor{
        .dn = try gpa.dupe(u8, dn.items),
        .key_type = pkey.key_type,
        .rsa_n = &.{},
        .rsa_e = &.{},
        .ec_q = &.{},
        .ec_curve = 0,
    };
    errdefer {
        gpa.free(anchor.dn);
        gpa.free(anchor.rsa_n);
        gpa.free(anchor.rsa_e);
        gpa.free(anchor.ec_q);
    }
    switch (pkey.key_type) {
        c.BR_KEYTYPE_RSA => {
            const rsa = pkey.key.rsa;
            anchor.rsa_n = try gpa.dupe(u8, rsa.n[0..rsa.nlen]);
            anchor.rsa_e = try gpa.dupe(u8, rsa.e[0..rsa.elen]);
        },
        c.BR_KEYTYPE_EC => {
            const ec = pkey.key.ec;
            anchor.ec_curve = ec.curve;
            anchor.ec_q = try gpa.dupe(u8, ec.q[0..ec.qlen]);
        },
        else => return null,
    }
    return anchor;
}

fn loadSystemAnchors(gpa: Allocator, io: Io, env: *const std.process.Environ.Map) ![]OwnedAnchor {
    const path = if (env.get("SSL_CERT_FILE")) |value|
        try gpa.dupe(u8, value)
    else
        try gpa.dupe(u8, "/etc/ssl/certs/ca-certificates.crt");
    defer gpa.free(path);
    const text = std.Io.Dir.cwd().readFileAlloc(io, path, gpa, .limited(16 * 1024 * 1024)) catch return gpa.alloc(OwnedAnchor, 0);
    defer gpa.free(text);

    var list: std.ArrayList(OwnedAnchor) = .empty;
    errdefer {
        for (list.items) |anchor| {
            gpa.free(anchor.dn);
            gpa.free(anchor.rsa_n);
            gpa.free(anchor.rsa_e);
            gpa.free(anchor.ec_q);
        }
        list.deinit(gpa);
    }
    var rest = text;
    const begin = "-----BEGIN CERTIFICATE-----";
    const end = "-----END CERTIFICATE-----";
    while (std.mem.find(u8, rest, begin)) |start| {
        const after = rest[start + begin.len ..];
        const stop = std.mem.find(u8, after, end) orelse break;
        const pem = after[0..stop];
        rest = after[stop + end.len ..];
        const der = try base64Decode(gpa, pem);
        defer gpa.free(der);
        if (try decodeCert(gpa, der)) |anchor| try list.append(gpa, anchor);
    }
    return try list.toOwnedSlice(gpa);
}

fn base64Decode(gpa: Allocator, input: []const u8) ![]u8 {
    var clean: std.ArrayList(u8) = .empty;
    defer clean.deinit(gpa);
    for (input) |byte| {
        const alphabet = std.ascii.isAlphanumeric(byte) or byte == '+' or byte == '/' or byte == '=';
        if (alphabet) try clean.append(gpa, byte);
    }
    const size = try std.base64.standard.Decoder.calcSizeForSlice(clean.items);
    const out = try gpa.alloc(u8, size);
    errdefer gpa.free(out);
    try std.base64.standard.Decoder.decode(out, clean.items);
    return out;
}

fn buildAnchors(gpa: Allocator, storage: []OwnedAnchor) ![]c.br_x509_trust_anchor {
    const anchors = try gpa.alloc(c.br_x509_trust_anchor, storage.len);
    for (storage, 0..) |*anchor, index| {
        var item = c.br_x509_trust_anchor{
            .dn = .{ .data = anchor.dn.ptr, .len = anchor.dn.len },
            .flags = c.BR_X509_TA_CA,
            .pkey = std.mem.zeroes(c.br_x509_pkey),
        };
        item.pkey.key_type = anchor.key_type;
        switch (anchor.key_type) {
            c.BR_KEYTYPE_RSA => item.pkey.key.rsa = .{
                .n = anchor.rsa_n.ptr,
                .nlen = anchor.rsa_n.len,
                .e = anchor.rsa_e.ptr,
                .elen = anchor.rsa_e.len,
            },
            c.BR_KEYTYPE_EC => item.pkey.key.ec = .{
                .curve = anchor.ec_curve,
                .q = anchor.ec_q.ptr,
                .qlen = anchor.ec_q.len,
            },
            else => {},
        }
        anchors[index] = item;
    }
    return anchors;
}

/// Sends one HTTP/1.1 POST request over TLS and returns the response body.
pub fn post(gpa: Allocator, io: Io, env: *const std.process.Environ.Map, host: []const u8, path: []const u8, body: []const u8, headers: []const [2][]const u8) ![]u8 {
    var tls = try TlsStream.connect(gpa, io, env, host, 443);
    defer tls.deinit();
    var request: std.ArrayList(u8) = .empty;
    defer request.deinit(gpa);
    const head = try std.fmt.allocPrint(gpa, "POST {s} HTTP/1.1\r\nHost: {s}\r\nContent-Length: {d}\r\nConnection: close\r\n", .{ path, host, body.len });
    defer gpa.free(head);
    try request.appendSlice(gpa, head);
    for (headers) |header| {
        const line = try std.fmt.allocPrint(gpa, "{s}: {s}\r\n", .{ header[0], header[1] });
        defer gpa.free(line);
        try request.appendSlice(gpa, line);
    }
    try request.appendSlice(gpa, "\r\n");
    try request.appendSlice(gpa, body);
    try tls.writeAll(request.items);
    try tls.flush();

    var response: std.ArrayList(u8) = .empty;
    defer response.deinit(gpa);
    var buffer: [4096]u8 = undefined;
    while (true) {
        const read = tls.read(&buffer) catch break;
        if (read == 0) break;
        try response.appendSlice(gpa, buffer[0..read]);
        if (response.items.len > 8 * 1024 * 1024) return error.Read;
    }
    const split = std.mem.find(u8, response.items, "\r\n\r\n") orelse return error.Read;
    return gpa.dupe(u8, response.items[split + 4 ..]);
}

test "base64 decoder strips PEM whitespace" {
    const gpa = std.testing.allocator;
    const decoded = try base64Decode(gpa, "aGVs\nbG8=");
    defer gpa.free(decoded);
    try std.testing.expectEqualStrings("hello", decoded);
}
