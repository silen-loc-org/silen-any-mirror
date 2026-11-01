//! Background service pieces for one device and for the leader: thread
//! operations, the local unix-socket API, the leader API, and sync.
const std = @import("std");
const Allocator = std.mem.Allocator;
const Io = std.Io;
const core = @import("core.zig");
const config_mod = @import("config.zig");
const protocol = @import("protocol.zig");
const store = @import("store.zig");
const workspace = @import("workspace.zig");
const tty = @import("tty.zig");
const net = @import("net.zig");

const Config = config_mod.Config;

pub const ServiceError = error{
    OutOfMemory,
    Sqlite,
    Io,
    InvalidId,
    NotFound,
    NotOwner,
    Busy,
    NotFailed,
    Config,
    NoLeader,
    NoApiKey,
    Sync,
    CloneFailed,
    Locked,
    InvalidText,
    Refused,
    MissingColumn,
    NotText,
    NotInteger,
    Malformed,
};

threadlocal var service_message: [1024]u8 = @splat(0);

pub fn lastErrorMessage() []const u8 {
    return std.mem.sliceTo(&service_message, 0);
}

fn setMessage(comptime format: []const u8, args: anytype) void {
    const text = std.fmt.bufPrint(&service_message, format, args) catch {
        service_message[0] = 0;
        return;
    };
    service_message[@min(text.len, service_message.len - 1)] = 0;
}

pub const SyncReport = struct {
    /// Changes accepted by the leader and removed from the outbox.
    pushed: usize,
    /// Changes from other devices applied to the local store.
    pulled: usize,
};

const LAST_SYNC_OK = "last_sync_ok";
const LAST_SYNC_ERROR = "last_sync_error";
const PAGE: i64 = 500;
const IO_TIMEOUT_SECONDS = 10;
const DEFAULT_PORT: u16 = 7447;
const MAX_LEADER_CONNECTIONS = 64;

/// Held for the whole of every sync, so shutdown can wait for a sync in progress to finish.
var sync_gate: Io.Mutex = .init;

fn lockSync(io: Io) void {
    sync_gate.lockUncancelable(io);
}

fn unlockSync(io: Io) void {
    sync_gate.unlock(io);
}

/// A thread whose clone is still to be made.
pub const PendingThread = struct {
    thread: core.Thread,
    branch: []u8,
    twig_token: ?[]const u8,
    allocator: Allocator,

    pub fn deinit(self: *PendingThread) void {
        self.allocator.free(self.branch);
        self.thread.deinit(self.allocator);
        self.* = undefined;
    }

    /// The thread's id.
    pub fn id(self: PendingThread) []const u8 {
        return self.thread.id;
    }

    /// Makes the clone. Does not touch the store, so it can run without holding the service.
    pub fn cloneRepo(self: PendingThread, io: Io, env: *const std.process.Environ.Map) !void {
        return workspace.cloneThread(
            self.allocator,
            io,
            env,
            self.thread.repo,
            self.thread.clone_path,
            self.branch,
            self.twig_token,
        );
    }
};

/// Thread operations for one device. Owns the device store and its configuration.
pub const Service = struct {
    store: store.DeviceStore,
    device: []u8,
    clones_dir: []u8,
    twig_token: ?[]u8,
    config: Config,

    /// Opens the device store described by `config`, creating directories as needed.
    pub fn open(config_in: Config) !Service {
        var config = config_in;
        errdefer config.deinit();
        const allocator = config.gpa;
        const io = config.io;
        try std.Io.Dir.cwd().createDirPath(io, config.home);
        const db_path = try config.databasePath();
        defer allocator.free(db_path);
        var device_store = try store.DeviceStore.open(allocator, db_path);
        errdefer device_store.close();
        const device = try device_store.deviceId();
        errdefer allocator.free(device);
        const clones_dir = try config.clonesDir();
        errdefer allocator.free(clones_dir);
        const twig_token = if (config.twigToken()) |token| try allocator.dupe(u8, token) else null;
        return .{
            .store = device_store,
            .device = device,
            .clones_dir = clones_dir,
            .twig_token = twig_token,
            .config = config,
        };
    }

    pub fn deinit(self: *Service) void {
        self.store.close();
        self.config.gpa.free(self.device);
        self.config.gpa.free(self.clones_dir);
        if (self.twig_token) |token| self.config.gpa.free(token);
        self.config.deinit();
        self.* = undefined;
    }

    pub fn mem(self: Service) Allocator {
        return self.config.gpa;
    }

    pub fn ioOf(self: Service) Io {
        return self.config.io;
    }

    pub fn env(self: Service) *const std.process.Environ.Map {
        return self.config.env;
    }

    /// This device's id.
    pub fn deviceId(self: Service) []const u8 {
        return self.device;
    }

    /// Saves a new thread as `cloning` and queues it for sync.
    pub fn startThread(self: *Service, repo: []const u8, title: []const u8) !PendingThread {
        const allocator = self.config.gpa;
        const io = self.config.io;
        const id = try core.generateId(allocator);
        defer allocator.free(id);
        try std.Io.Dir.cwd().createDirPath(io, self.clones_dir);
        const clone_path = try std.fs.path.join(allocator, &.{ self.clones_dir, id });
        defer allocator.free(clone_path);
        var thread = try core.Thread.init(allocator, id, repo, title, clone_path, .cloning, self.device, false);
        errdefer thread.deinit(allocator);
        try self.store.createThread(thread);
        const branch = try std.fmt.allocPrint(allocator, "any/{s}", .{id});
        return .{ .thread = thread, .branch = branch, .twig_token = self.twig_token, .allocator = allocator };
    }

    /// Saves the outcome of a clone. On failure the partial clone is removed.
    pub fn finishThread(self: *Service, pending: PendingThread, outcome: anyerror!void) !core.Thread {
        const allocator = self.config.gpa;
        var thread = pending.thread;
        defer allocator.free(pending.branch);
        if (outcome) |_| {
            thread.status = .ready;
            self.store.updateThread(thread) catch |err| {
                thread.deinit(allocator);
                return err;
            };
            return thread;
        } else |_| {
            workspace.removeClone(self.config.io, thread.clone_path) catch {};
            thread.status = .failed;
            self.store.updateThread(thread) catch |err| {
                thread.deinit(allocator);
                return err;
            };
            setMessage("thread {s} was saved as failed; clone error: {s}", .{ thread.id, workspace.lastErrorMessage() });
            thread.deinit(allocator);
            return error.CloneFailed;
        }
    }

    /// Creates a thread: saves it, then gives it a fresh clone of `repo`.
    pub fn createThread(self: *Service, repo: []const u8, title: []const u8) !core.Thread {
        const pending = try self.startThread(repo, title);
        const outcome = pending.cloneRepo(self.config.io, self.config.env);
        return self.finishThread(pending, outcome);
    }

    /// Starts again a thread whose clone failed.
    pub fn startRetry(self: *Service, id: []const u8) !PendingThread {
        var thread = try self.ownedLiveThread(id);
        errdefer thread.deinit(self.config.gpa);
        if (thread.status != .failed) {
            setMessage("thread {s} did not fail, so there is nothing to retry", .{thread.id});
            return error.NotFailed;
        }
        thread.status = .cloning;
        try self.store.updateThread(thread);
        const branch = try std.fmt.allocPrint(self.config.gpa, "any/{s}", .{thread.id});
        return .{ .thread = thread, .branch = branch, .twig_token = self.twig_token, .allocator = self.config.gpa };
    }

    /// Retries a failed thread's clone.
    pub fn retryThread(self: *Service, id: []const u8) !core.Thread {
        const pending = try self.startRetry(id);
        const outcome = pending.cloneRepo(self.config.io, self.config.env);
        return self.finishThread(pending, outcome);
    }

    /// Lists threads that are not deleted, newest first.
    pub fn listThreads(self: *Service) ![]core.Thread {
        return self.store.listThreads();
    }

    /// Returns a sync job for the configured leader. The job opens its own store connection.
    pub fn syncJob(self: *Service) SyncJob {
        return .{ .config = &self.config };
    }

    /// What the leader, the last sync, and the other devices look like from here.
    pub fn status(self: *Service) !protocol.Status {
        const allocator = self.config.gpa;
        var result = protocol.Status{};
        errdefer result.deinit(allocator);

        const last_ok_text = (try self.store.state(LAST_SYNC_OK)) orelse null;
        if (last_ok_text) |text| {
            defer allocator.free(text);
            result.last_sync_ok = std.fmt.parseInt(i64, text, 10) catch null;
        }
        const last_error = try self.store.state(LAST_SYNC_ERROR);
        if (last_error) |text| {
            if (text.len > 0) {
                result.last_sync_error = text;
            } else {
                allocator.free(text);
            }
        }
        result.leader = try self.config.leader();
        result.this_device = try allocator.dupe(u8, self.device);
        const entries = try self.store.devices();
        const seen = try allocator.alloc(protocol.SeenDevice, entries.len);
        for (entries, 0..) |entry, index| {
            seen[index] = .{ .id = entry.id, .name = entry.name, .last_seen = entry.last_seen };
        }
        allocator.free(entries);
        result.devices = seen;
        return result;
    }

    /// Syncs with the configured leader once: push the outbox, then pull changes.
    pub fn sync(self: *Service) !SyncReport {
        return self.syncJob().run();
    }

    /// Deletes a thread owned by this device: removes its clone and records the tombstone.
    pub fn deleteThread(self: *Service, id: []const u8) !core.Thread {
        const thread = try self.ownedLiveThread(id);
        if (thread.status == .cloning) {
            var owned = thread;
            defer owned.deinit(self.config.gpa);
            setMessage("thread {s} is still being cloned", .{owned.id});
            return error.Busy;
        }
        workspace.removeClone(self.config.io, thread.clone_path) catch |err| {
            var owned = thread;
            defer owned.deinit(self.config.gpa);
            setMessage("cannot remove the clone: {s}", .{@errorName(err)});
            return error.Io;
        };
        try self.store.markDeleted(thread);
        return thread;
    }

    fn ownedLiveThread(self: *Service, id: []const u8) !core.Thread {
        const parsed = core.parseId(id) catch {
            setMessage("invalid id `{s}`", .{id});
            return error.InvalidId;
        };
        const found = try self.store.getThread(parsed);
        if (found == null or found.?.deleted) {
            setMessage("no thread with id {s}", .{parsed});
            return error.NotFound;
        }
        var thread = found.?;
        if (!std.mem.eql(u8, thread.owner, self.device)) {
            defer thread.deinit(self.config.gpa);
            setMessage("thread {s} belongs to another device and cannot be changed here", .{thread.id});
            return error.NotOwner;
        }
        return thread;
    }
};

/// A sync that can run without the service, on its own database connection.
pub const SyncJob = struct {
    config: *const Config,

    /// Pushes this device's outbox to the leader, then pulls other devices' changes.
    pub fn run(self: SyncJob) !SyncReport {
        const io = self.config.io;
        lockSync(io);
        defer unlockSync(io);
        const leader = (try self.config.leader()) orelse {
            setMessage("no leader configured; run `any auth` first", .{});
            return error.NoLeader;
        };
        defer self.config.gpa.free(leader);
        const api_key = (try self.config.apiKey()) orelse {
            setMessage("this device has no key; run `any auth` first", .{});
            return error.NoApiKey;
        };
        defer self.config.gpa.free(api_key);
        const db_path = try self.config.databasePath();
        defer self.config.gpa.free(db_path);
        var device_store = try store.DeviceStore.open(self.config.gpa, db_path);
        defer device_store.close();
        return syncOnce(self.config.gpa, io, self.config.env, &device_store, leader, api_key) catch |err| {
            setMessage("sync failed: {s}", .{lastSyncError()});
            return if (err == error.OutOfMemory) error.OutOfMemory else error.Sync;
        };
    }
};

/// The service and the mutex that serializes its store steps.
pub const Shared = struct {
    mutex: Io.Mutex = .init,
    service: Service,
};

pub fn acquireLock(io: Io, path: []const u8) !std.Io.File {
    var file = try std.Io.Dir.cwd().createFile(io, path, .{ .truncate = false, .read = true });
    errdefer file.close(io);
    const locked = file.tryLock(io, .exclusive) catch |err| {
        file.close(io);
        return err;
    };
    if (!locked) {
        file.close(io);
        setMessage("another any service is already running", .{});
        return error.Locked;
    }
    return file;
}

/// Serves the local API on `socket` until SIGTERM. Each connection runs on its own thread.
pub fn serveLocal(allocator: Allocator, io: Io, socket: []const u8, shared: *Shared) !void {
    std.Io.Dir.cwd().deleteFile(io, socket) catch {};
    const address = try std.Io.net.UnixAddress.init(socket);
    var server = try address.listen(io, .{});
    defer server.deinit(io);
    spawnShutdownWatch(allocator, io, socket);
    while (true) {
        const stream = server.accept(io) catch continue;
        if (tty.terminateRequested()) {
            stream.close(io);
            break;
        }
        const context = try allocator.create(ConnectionContext);
        context.* = .{ .shared = shared, .stream = stream };
        const thread = std.Thread.spawn(.{}, localConnectionMain, .{context}) catch {
            stream.close(io);
            allocator.destroy(context);
            continue;
        };
        thread.detach();
    }
}

const ConnectionContext = struct {
    shared: *Shared,
    stream: std.Io.net.Stream,
};

fn localConnectionMain(context: *ConnectionContext) void {
    const shared = context.shared;
    const allocator = shared.service.mem();
    const io = shared.service.ioOf();
    var stream = context.stream;
    defer {
        stream.close(io);
        allocator.destroy(context);
    }
    var conn = protocol.Conn.init(stream.socket.handle);
    protocol.serveOnce(&conn, allocator, shared, route) catch {};
}

/// After SIGTERM, waits for any sync in progress to finish, then connects once so the
/// accept loop wakes up and sees the request.
fn spawnShutdownWatch(allocator: Allocator, io: Io, socket: []const u8) void {
    const context = allocator.create(ShutdownContext) catch return;
    const socket_copy = allocator.dupe(u8, socket) catch {
        allocator.destroy(context);
        return;
    };
    context.* = .{ .allocator = allocator, .io = io, .socket = socket_copy };
    const thread = std.Thread.spawn(.{}, shutdownWatchMain, .{context}) catch {
        allocator.destroy(context);
        return;
    };
    thread.detach();
}

const ShutdownContext = struct {
    allocator: Allocator,
    io: Io,
    socket: []const u8,
};

fn shutdownWatchMain(context: *ShutdownContext) void {
    defer {
        context.allocator.free(context.socket);
        context.allocator.destroy(context);
    }
    while (!tty.terminateRequested()) {
        std.Io.sleep(context.io, std.Io.Duration.fromMilliseconds(100), .awake) catch {};
    }
    lockSync(context.io);
    defer unlockSync(context.io);
    const address = std.Io.net.UnixAddress.init(context.socket) catch return;
    if (address.connect(context.io)) |stream| {
        stream.close(context.io);
    } else |_| {}
}

/// Routes one request to a thread operation and builds the response.
pub fn route(shared: *Shared, request: *protocol.Request) !protocol.Response {
    const allocator = shared.service.mem();
    var segments: [4][]const u8 = undefined;
    var count: usize = 0;
    var iterator = std.mem.splitScalar(u8, std.mem.trim(u8, request.path, "/"), '/');
    while (iterator.next()) |segment| {
        if (count == segments.len) break;
        segments[count] = segment;
        count += 1;
    }
    if (request.method == .get and count == 2 and std.mem.eql(u8, segments[0], "v1") and std.mem.eql(u8, segments[1], "threads")) {
        return listThreads(shared);
    }
    if (request.method == .post and count == 2 and std.mem.eql(u8, segments[0], "v1") and std.mem.eql(u8, segments[1], "threads")) {
        return createThread(shared, request);
    }
    if (request.method == .delete and count == 3 and std.mem.eql(u8, segments[0], "v1") and std.mem.eql(u8, segments[1], "threads")) {
        return deleteThread(shared, segments[2]);
    }
    if (request.method == .post and count == 4 and std.mem.eql(u8, segments[0], "v1") and std.mem.eql(u8, segments[1], "threads") and std.mem.eql(u8, segments[3], "retry")) {
        return retryThread(shared, segments[2]);
    }
    if (request.method == .post and count == 2 and std.mem.eql(u8, segments[0], "v1") and std.mem.eql(u8, segments[1], "sync")) {
        return syncNow(shared);
    }
    if (request.method == .get and count == 2 and std.mem.eql(u8, segments[0], "v1") and std.mem.eql(u8, segments[1], "status")) {
        return status(shared);
    }
    return protocol.Response.init(allocator, 404, "no such route");
}

fn status(shared: *Shared) !protocol.Response {
    const allocator = shared.service.mem();
    const io = shared.service.ioOf();
    shared.mutex.lockUncancelable(io);
    var report = shared.service.status() catch |err| {
        shared.mutex.unlock(io);
        return errorResponse(allocator, err);
    };
    shared.mutex.unlock(io);
    defer report.deinit(allocator);
    const text = try report.toText(allocator);
    defer allocator.free(text);
    return protocol.Response.init(allocator, 200, text);
}

fn listThreads(shared: *Shared) !protocol.Response {
    const allocator = shared.service.mem();
    const io = shared.service.ioOf();
    shared.mutex.lockUncancelable(io);
    const threads = shared.service.listThreads() catch |err| {
        shared.mutex.unlock(io);
        return errorResponse(allocator, err);
    };
    shared.mutex.unlock(io);
    defer core.freeThreads(allocator, threads);
    var body: std.ArrayList(u8) = .empty;
    defer body.deinit(allocator);
    for (threads, 0..) |thread, index| {
        const line = try protocol.threadRecord(allocator, thread);
        defer allocator.free(line);
        if (index > 0) try body.append(allocator, '\n');
        try body.appendSlice(allocator, line);
    }
    return protocol.Response.init(allocator, 200, body.items);
}

fn createThread(shared: *Shared, request: *protocol.Request) !protocol.Response {
    const allocator = shared.service.mem();
    const io = shared.service.ioOf();
    const fields = protocol.decodeRecord(allocator, std.mem.trimEnd(u8, request.body, "\n")) catch |err| {
        return protocol.Response.init(allocator, 400, @errorName(err));
    };
    defer protocol.freeFields(allocator, fields);
    if (fields.len != 2) return protocol.Response.init(allocator, 400, "create needs two fields: repo and title");

    shared.mutex.lockUncancelable(io);
    const pending = shared.service.startThread(fields[0], fields[1]) catch |err| {
        shared.mutex.unlock(io);
        return errorResponse(allocator, err);
    };
    shared.mutex.unlock(io);
    const outcome = pending.cloneRepo(io, shared.service.env());
    shared.mutex.lockUncancelable(io);
    const finished = shared.service.finishThread(pending, outcome);
    shared.mutex.unlock(io);
    if (finished) |thread| {
        var owned = thread;
        defer owned.deinit(allocator);
        const record = try protocol.threadRecord(allocator, owned);
        defer allocator.free(record);
        return protocol.Response.init(allocator, 201, record);
    } else |err| {
        return errorResponse(allocator, err);
    }
}

fn retryThread(shared: *Shared, id: []const u8) !protocol.Response {
    const allocator = shared.service.mem();
    const io = shared.service.ioOf();
    shared.mutex.lockUncancelable(io);
    const pending = shared.service.startRetry(id) catch |err| {
        shared.mutex.unlock(io);
        return errorResponse(allocator, err);
    };
    shared.mutex.unlock(io);
    const outcome = pending.cloneRepo(io, shared.service.env());
    shared.mutex.lockUncancelable(io);
    const finished = shared.service.finishThread(pending, outcome);
    shared.mutex.unlock(io);
    if (finished) |thread| {
        var owned = thread;
        defer owned.deinit(allocator);
        const record = try protocol.threadRecord(allocator, owned);
        defer allocator.free(record);
        return protocol.Response.init(allocator, 200, record);
    } else |err| {
        return errorResponse(allocator, err);
    }
}

fn deleteThread(shared: *Shared, id: []const u8) !protocol.Response {
    const allocator = shared.service.mem();
    const io = shared.service.ioOf();
    shared.mutex.lockUncancelable(io);
    const deleted = shared.service.deleteThread(id);
    shared.mutex.unlock(io);
    if (deleted) |thread| {
        var owned = thread;
        defer owned.deinit(allocator);
        const record = try protocol.threadRecord(allocator, owned);
        defer allocator.free(record);
        return protocol.Response.init(allocator, 200, record);
    } else |err| {
        return errorResponse(allocator, err);
    }
}

fn syncNow(shared: *Shared) !protocol.Response {
    const allocator = shared.service.mem();
    const job = shared.service.syncJob();
    const report = job.run() catch |err| return errorResponse(allocator, err);
    const text = try std.fmt.allocPrint(allocator, "pushed {d}, pulled {d}", .{ report.pushed, report.pulled });
    defer allocator.free(text);
    return protocol.Response.init(allocator, 200, text);
}

fn errorResponse(allocator: Allocator, err: anyerror) !protocol.Response {
    const status_code: u16 = switch (err) {
        error.InvalidId => 400,
        error.NotFound => 404,
        error.NotOwner, error.Busy, error.NotFailed => 409,
        error.CloneFailed, error.NoLeader, error.NoApiKey => 422,
        error.Sync, error.Protocol, error.Refused, error.Stalled, error.Connect, error.BadLeader => 502,
        else => 500,
    };
    const message = if (lastErrorMessage().len > 0) lastErrorMessage() else @errorName(err);
    return protocol.Response.init(allocator, status_code, message);
}

pub const LeaderShared = struct {
    mutex: Io.Mutex = .init,
    store: *store.LeaderStore,
};

/// Binds `listen` and serves the leader API until the process exits.
pub fn serveLeader(allocator: Allocator, io: Io, listen: []const u8, leader_store: *store.LeaderStore) !void {
    const colon = std.mem.lastIndexOfScalar(u8, listen, ':') orelse return error.BadListen;
    const host = listen[0..colon];
    const port = std.fmt.parseInt(u16, listen[colon + 1 ..], 10) catch return error.BadListen;
    const address = try std.Io.net.IpAddress.resolve(io, host, port);
    var server = try address.listen(io, .{ .kernel_backlog = 128 });
    defer server.deinit(io);
    try serveLeaderOn(allocator, io, &server, leader_store);
}

/// Serves the leader API on an already bound listener.
pub fn serveLeaderOn(allocator: Allocator, io: Io, server: *std.Io.net.Server, leader_store: *store.LeaderStore) !void {
    var shared = LeaderShared{ .store = leader_store };
    var open = std.atomic.Value(usize).init(0);
    while (true) {
        const stream = server.accept(io) catch continue;
        setTimeout(stream.socket.handle);
        if (open.fetchAdd(1, .acq_rel) >= MAX_LEADER_CONNECTIONS) {
            _ = open.fetchSub(1, .acq_rel);
            var conn = protocol.Conn.init(stream.socket.handle);
            var response = try protocol.Response.init(allocator, 503, "too many connections");
            defer response.deinit(allocator);
            protocol.writeResponse(&conn, allocator, response) catch {};
            stream.close(io);
            continue;
        }
        const context = try allocator.create(LeaderConnectionContext);
        context.* = .{ .allocator = allocator, .io = io, .shared = &shared, .stream = stream, .open = &open };
        const thread = std.Thread.spawn(.{}, leaderConnectionMain, .{context}) catch {
            _ = open.fetchSub(1, .acq_rel);
            stream.close(io);
            allocator.destroy(context);
            continue;
        };
        thread.detach();
    }
}

const LeaderConnectionContext = struct {
    allocator: Allocator,
    io: Io,
    shared: *LeaderShared,
    stream: std.Io.net.Stream,
    open: *std.atomic.Value(usize),
};

fn leaderConnectionMain(context: *LeaderConnectionContext) void {
    defer {
        _ = context.open.fetchSub(1, .acq_rel);
        context.stream.close(context.io);
        context.allocator.destroy(context);
    }
    serveLeaderConnection(context.allocator, context.io, context.shared, context.stream) catch {};
}

fn setTimeout(fd: std.posix.fd_t) void {
    const timeout = std.posix.system.timeval{ .sec = IO_TIMEOUT_SECONDS, .usec = 0 };
    std.posix.setsockopt(fd, std.posix.SOL.SOCKET, std.posix.SO.RCVTIMEO, std.mem.asBytes(&timeout)) catch {};
    std.posix.setsockopt(fd, std.posix.SOL.SOCKET, std.posix.SO.SNDTIMEO, std.mem.asBytes(&timeout)) catch {};
}

fn serveLeaderConnection(allocator: Allocator, io: Io, shared: *LeaderShared, stream: std.Io.net.Stream) !void {
    var conn = protocol.Conn.init(stream.socket.handle);
    const head = protocol.readHead(&conn, allocator) catch |err| {
        var response = try protocol.Response.init(allocator, 400, @errorName(err));
        defer response.deinit(allocator);
        protocol.writeResponse(&conn, allocator, response) catch {};
        return err;
    } orelse return;
    var request = head.request;
    defer request.deinit(allocator);

    shared.mutex.lockUncancelable(io);
    const auth = authenticate(io, shared.store, &request);
    shared.mutex.unlock(io);
    const device = auth catch |err| {
        var response = try authErrorResponse(allocator, err);
        defer response.deinit(allocator);
        protocol.writeResponse(&conn, allocator, response) catch {};
        return;
    };
    defer if (device) |id| allocator.free(id);

    allocator.free(request.body);
    request.body = try protocol.readBody(&conn, allocator, head.length);
    shared.mutex.lockUncancelable(io);
    const dispatched = dispatch(allocator, shared.store, device, &request);
    shared.mutex.unlock(io);
    var response = try dispatched;
    defer response.deinit(allocator);
    try protocol.writeResponse(&conn, allocator, response);
}

/// Routes one leader request, checking the device key first. Health needs no key.
pub fn routeLeader(allocator: Allocator, io: Io, leader_store: *store.LeaderStore, request: *protocol.Request) !protocol.Response {
    const device = authenticate(io, leader_store, request) catch |err| return authErrorResponse(allocator, err);
    defer if (device) |id| allocator.free(id);
    return dispatch(allocator, leader_store, device, request);
}

fn authErrorResponse(allocator: Allocator, err: anyerror) !protocol.Response {
    const status_code: u16 = switch (err) {
        error.Unauthorized, error.UnknownKey, error.WrongDevice => 401,
        error.MissingDevice, error.InvalidDevice => 400,
        else => 500,
    };
    const message = switch (err) {
        error.Unauthorized => "missing API key",
        error.UnknownKey => "unknown API key",
        error.WrongDevice => "this key belongs to another device",
        error.MissingDevice => "missing x-device-id header",
        error.InvalidDevice => "invalid x-device-id header",
        else => @errorName(err),
    };
    return protocol.Response.init(allocator, status_code, message);
}

fn authenticate(io: Io, leader_store: *store.LeaderStore, request: *protocol.Request) !?[]u8 {
    if (request.method == .get and std.mem.eql(u8, pathOf(request.path), "/v1/health")) return null;
    const token = request.bearerToken() orelse return error.Unauthorized;
    const hash = try core.sha256Hex(leader_store.gpa, token);
    defer leader_store.gpa.free(hash);
    const owner = (try leader_store.deviceForKeyHash(hash)) orelse return error.UnknownKey;
    defer leader_store.gpa.free(owner);
    const claimed = request.header("x-device-id") orelse return error.MissingDevice;
    const parsed = core.parseId(claimed) catch return error.InvalidDevice;
    if (!std.mem.eql(u8, parsed, owner)) return error.WrongDevice;
    try leader_store.touchDevice(owner, core.unixNow(io));
    return try leader_store.gpa.dupe(u8, owner);
}

fn dispatch(allocator: Allocator, leader_store: *store.LeaderStore, device: ?[]const u8, request: *protocol.Request) !protocol.Response {
    const target = splitTarget(request.path);
    if (request.method == .get and std.mem.eql(u8, target.path, "/v1/health")) {
        return protocol.Response.init(allocator, 200, "ok");
    }
    if (request.method == .post and std.mem.eql(u8, target.path, "/v1/push")) {
        const id = device orelse return protocol.Response.init(allocator, 401, "missing API key");
        return push(allocator, leader_store, id, request);
    }
    if (request.method == .get and std.mem.eql(u8, target.path, "/v1/changes")) {
        const id = device orelse return protocol.Response.init(allocator, 401, "missing API key");
        return changes(allocator, leader_store, id, target.query);
    }
    if (request.method == .get and std.mem.eql(u8, target.path, "/v1/devices")) {
        _ = device orelse return protocol.Response.init(allocator, 401, "missing API key");
        return devices(allocator, leader_store);
    }
    return protocol.Response.init(allocator, 404, "no such route");
}

fn pathOf(target: []const u8) []const u8 {
    return splitTarget(target).path;
}

fn splitTarget(target: []const u8) struct { path: []const u8, query: []const u8 } {
    const question = std.mem.findScalar(u8, target, '?') orelse return .{ .path = target, .query = "" };
    return .{ .path = target[0..question], .query = target[question + 1 ..] };
}

fn push(allocator: Allocator, leader_store: *store.LeaderStore, device: []const u8, request: *protocol.Request) !protocol.Response {
    var rows: std.ArrayList(store.PushRow) = .empty;
    defer {
        for (rows.items) |*row| row.thread.deinit(allocator);
        rows.deinit(allocator);
    }
    var lines = std.mem.splitScalar(u8, request.body, '\n');
    while (lines.next()) |line| {
        if (line.len == 0) continue;
        var parsed = protocol.parseSequencedLine(allocator, line) catch |err| {
            return protocol.Response.init(allocator, 400, @errorName(err));
        };
        try rows.append(allocator, .{ .device_seq = parsed.seq, .thread = parsed.thread });
        parsed.thread = undefined;
    }
    const ack = leader_store.acceptPush(device, rows.items) catch |err| return errorResponse(allocator, err);
    const line = try protocol.ackLine(allocator, ack.last_device_seq, ack.rejected);
    defer allocator.free(line);
    return protocol.Response.init(allocator, 200, line);
}

fn changes(allocator: Allocator, leader_store: *store.LeaderStore, device: []const u8, query: []const u8) !protocol.Response {
    var after: i64 = 0;
    var limit: i64 = PAGE;
    var pairs = std.mem.splitScalar(u8, query, '&');
    while (pairs.next()) |pair| {
        const equals = std.mem.findScalar(u8, pair, '=') orelse continue;
        const key = pair[0..equals];
        const value = pair[equals + 1 ..];
        if (std.mem.eql(u8, key, "after")) {
            after = std.fmt.parseInt(i64, value, 10) catch return protocol.Response.init(allocator, 400, "after must be a number");
        } else if (std.mem.eql(u8, key, "limit")) {
            const parsed = std.fmt.parseInt(i64, value, 10) catch return protocol.Response.init(allocator, 400, "limit must be a number");
            limit = @max(1, @min(parsed, PAGE));
        }
    }
    leader_store.recordPull(device, after) catch |err| return errorResponse(allocator, err);
    _ = leader_store.compact() catch |err| return errorResponse(allocator, err);
    const entries = leader_store.changesAfter(after, limit) catch |err| return errorResponse(allocator, err);
    defer store.freeChanges(allocator, entries);
    var body: std.ArrayList(u8) = .empty;
    defer body.deinit(allocator);
    for (entries, 0..) |entry, index| {
        const line = try protocol.sequencedLine(allocator, entry.seq, entry.thread);
        defer allocator.free(line);
        if (index > 0) try body.append(allocator, '\n');
        try body.appendSlice(allocator, line);
    }
    return protocol.Response.init(allocator, 200, body.items);
}

fn devices(allocator: Allocator, leader_store: *store.LeaderStore) !protocol.Response {
    const entries = leader_store.devices() catch |err| return errorResponse(allocator, err);
    defer store.freeLeaderDevices(allocator, entries);
    var body: std.ArrayList(u8) = .empty;
    defer body.deinit(allocator);
    for (entries, 0..) |entry, index| {
        const seen = try std.fmt.allocPrint(allocator, "{d}", .{entry.last_seen});
        defer allocator.free(seen);
        const line = try protocol.encodeRecord(allocator, &.{ entry.id, entry.name, seen });
        defer allocator.free(line);
        if (index > 0) try body.append(allocator, '\n');
        try body.appendSlice(allocator, line);
    }
    return protocol.Response.init(allocator, 200, body.items);
}

/// Parses the body of `GET /v1/devices`: one `id, name, last seen` record per line.
pub fn parseDevices(allocator: Allocator, text: []const u8) ![]store.DeviceEntry {
    var list: std.ArrayList(store.DeviceEntry) = .empty;
    errdefer {
        for (list.items) |entry| {
            allocator.free(entry.id);
            allocator.free(entry.name);
        }
        list.deinit(allocator);
    }
    var lines = std.mem.splitScalar(u8, text, '\n');
    while (lines.next()) |line| {
        if (line.len == 0) continue;
        const fields = try protocol.decodeRecord(allocator, line);
        defer protocol.freeFields(allocator, fields);
        if (fields.len != 3) return error.Malformed;
        _ = core.parseId(fields[0]) catch return error.InvalidId;
        try list.append(allocator, .{
            .id = try allocator.dupe(u8, fields[0]),
            .name = try allocator.dupe(u8, fields[1]),
            .last_seen = std.fmt.parseInt(i64, fields[2], 10) catch return error.Malformed,
        });
    }
    return try list.toOwnedSlice(allocator);
}

// ---------------------------------------------------------------------------
// Sync

threadlocal var sync_message: [1024]u8 = @splat(0);

pub fn lastSyncError() []const u8 {
    return std.mem.sliceTo(&sync_message, 0);
}

fn setSyncMessage(comptime format: []const u8, args: anytype) void {
    const text = std.fmt.bufPrint(&sync_message, format, args) catch {
        sync_message[0] = 0;
        return;
    };
    sync_message[@min(text.len, sync_message.len - 1)] = 0;
}

fn leaderAddress(allocator: Allocator, leader: []const u8) ![]u8 {
    const prefix = "http://";
    if (!std.mem.startsWith(u8, leader, prefix)) {
        setSyncMessage("the leader URL must start with http:// (TLS is not supported yet)", .{});
        return error.BadLeader;
    }
    const rest = std.mem.trimEnd(u8, leader[prefix.len..], "/");
    if (rest.len == 0) {
        setSyncMessage("the leader URL has no host", .{});
        return error.BadLeader;
    }
    if (std.mem.findScalar(u8, rest, ':') != null) return allocator.dupe(u8, rest);
    return std.fmt.allocPrint(allocator, "{s}:{d}", .{ rest, DEFAULT_PORT });
}

fn connectTcp(allocator: Allocator, io: Io, address: []const u8) !std.Io.net.Stream {
    const colon = std.mem.lastIndexOfScalar(u8, address, ':') orelse return error.BadLeader;
    const host = address[0..colon];
    const port = std.fmt.parseInt(u16, address[colon + 1 ..], 10) catch return error.BadLeader;
    const stream = net.connect(allocator, io, host, port, IO_TIMEOUT_SECONDS) catch |err| {
        setSyncMessage("cannot reach the leader: {s}", .{@errorName(err)});
        return error.Connect;
    };
    setTimeout(stream.socket.handle);
    return stream;
}

fn authedRequest(allocator: Allocator, method: protocol.Method, path: []const u8, body: []const u8, api_key: []const u8, device: []const u8) !protocol.Request {
    const headers = try allocator.alloc(protocol.Header, 2);
    errdefer allocator.free(headers);
    headers[0] = .{
        .name = try allocator.dupe(u8, "authorization"),
        .value = try std.fmt.allocPrint(allocator, "Bearer {s}", .{api_key}),
    };
    headers[1] = .{
        .name = try allocator.dupe(u8, "x-device-id"),
        .value = try allocator.dupe(u8, device),
    };
    return .{
        .method = method,
        .path = try allocator.dupe(u8, path),
        .headers = headers,
        .body = try allocator.dupe(u8, body),
    };
}

fn call(allocator: Allocator, io: Io, address: []const u8, api_key: []const u8, device: []const u8, method: protocol.Method, path: []const u8, body: []const u8) !protocol.Response {
    var stream = try connectTcp(allocator, io, address);
    defer stream.close(io);
    var conn = protocol.Conn.init(stream.socket.handle);
    var request = try authedRequest(allocator, method, path, body, api_key, device);
    defer request.deinit(allocator);
    var response = protocol.roundTrip(&conn, allocator, request) catch |err| {
        setSyncMessage("leader exchange failed: {s}", .{@errorName(err)});
        return error.Protocol;
    };
    if (response.status < 200 or response.status >= 300) {
        setSyncMessage("leader refused the request ({d}): {s}", .{ response.status, response.text() });
        response.deinit(allocator);
        return error.Refused;
    }
    return response;
}

fn pushOutbox(allocator: Allocator, io: Io, device_store: *store.DeviceStore, address: []const u8, device: []const u8, api_key: []const u8) !usize {
    var total: usize = 0;
    while (true) {
        const rows = try device_store.outboxAfter(0, PAGE);
        defer store.freeOutbox(allocator, rows);
        if (rows.len == 0) return total;
        const last = rows[rows.len - 1].seq;
        var body: std.ArrayList(u8) = .empty;
        defer body.deinit(allocator);
        for (rows, 0..) |row, index| {
            const line = try protocol.sequencedLine(allocator, row.seq, row.thread);
            defer allocator.free(line);
            if (index > 0) try body.append(allocator, '\n');
            try body.appendSlice(allocator, line);
        }
        var response = try call(allocator, io, address, api_key, device, .post, "/v1/push", body.items);
        defer response.deinit(allocator);
        const ack = protocol.parseAck(allocator, std.mem.trim(u8, response.text(), " \t\r\n")) catch |err| {
            setSyncMessage("leader exchange failed: {s}", .{@errorName(err)});
            return error.Protocol;
        };
        if (ack.last_seq < last) {
            setSyncMessage("leader accepted fewer changes than were sent", .{});
            return error.Stalled;
        }
        try device_store.ackOutbox(ack.last_seq);
        total += rows.len;
    }
}

fn pullChanges(allocator: Allocator, io: Io, device_store: *store.DeviceStore, address: []const u8, device: []const u8, api_key: []const u8) !usize {
    var cursor = try device_store.pullCursor();
    var applied: usize = 0;
    while (true) {
        const path = try std.fmt.allocPrint(allocator, "/v1/changes?after={d}&limit={d}", .{ cursor, PAGE });
        defer allocator.free(path);
        var response = try call(allocator, io, address, api_key, device, .get, path, "");
        defer response.deinit(allocator);
        const text = response.text();
        var lines = std.mem.splitScalar(u8, text, '\n');
        var seen: usize = 0;
        while (lines.next()) |line| {
            if (line.len == 0) continue;
            var parsed = protocol.parseSequencedLine(allocator, line) catch |err| {
                setSyncMessage("leader exchange failed: {s}", .{@errorName(err)});
                return error.Protocol;
            };
            defer parsed.thread.deinit(allocator);
            if (try device_store.applyRemote(parsed.thread)) applied += 1;
            cursor = parsed.seq;
            seen += 1;
        }
        try device_store.setPullCursor(cursor);
        if (seen < @as(usize, @intCast(PAGE))) return applied;
    }
}

fn refreshNames(allocator: Allocator, io: Io, device_store: *store.DeviceStore, address: []const u8, device: []const u8, api_key: []const u8) !void {
    var response = try call(allocator, io, address, api_key, device, .get, "/v1/devices", "");
    defer response.deinit(allocator);
    const entries = parseDevices(allocator, response.text()) catch |err| {
        setSyncMessage("leader exchange failed: {s}", .{@errorName(err)});
        return error.Protocol;
    };
    defer store.freeDevices(allocator, entries);
    try device_store.replaceDevices(entries);
}

fn syncSteps(allocator: Allocator, io: Io, device_store: *store.DeviceStore, leader: []const u8, api_key: []const u8) !SyncReport {
    const address = try leaderAddress(allocator, leader);
    defer allocator.free(address);
    const device = try device_store.deviceId();
    defer allocator.free(device);
    const pushed = try pushOutbox(allocator, io, device_store, address, device, api_key);
    const pulled = try pullChanges(allocator, io, device_store, address, device, api_key);
    try refreshNames(allocator, io, device_store, address, device, api_key);
    return .{ .pushed = pushed, .pulled = pulled };
}

/// Pushes this device's outbox to `leader`, then pulls and applies other devices' changes.
pub fn syncOnce(allocator: Allocator, io: Io, env: *const std.process.Environ.Map, device_store: *store.DeviceStore, leader: []const u8, api_key: []const u8) !SyncReport {
    _ = env;
    const result = syncSteps(allocator, io, device_store, leader, api_key);
    if (result) |report| {
        const now = try std.fmt.allocPrint(allocator, "{d}", .{core.unixNow(io)});
        defer allocator.free(now);
        device_store.setState(LAST_SYNC_OK, now) catch {};
        device_store.setState(LAST_SYNC_ERROR, "") catch {};
        return report;
    } else |err| {
        const message = if (lastSyncError().len > 0) lastSyncError() else @errorName(err);
        device_store.setState(LAST_SYNC_ERROR, message) catch {};
        return err;
    }
}

/// Syncs every `interval` on a background thread, using its own database connection.
pub fn spawnSyncLoop(allocator: Allocator, io: Io, env: *const std.process.Environ.Map, config: *const Config, interval: Io.Duration) void {
    const context = allocator.create(SyncLoopContext) catch return;
    context.* = .{ .allocator = allocator, .io = io, .env = env, .config = config, .interval = interval };
    const thread = std.Thread.spawn(.{}, syncLoopMain, .{context}) catch {
        allocator.destroy(context);
        return;
    };
    thread.detach();
}

const SyncLoopContext = struct {
    allocator: Allocator,
    io: Io,
    env: *const std.process.Environ.Map,
    config: *const Config,
    interval: Io.Duration,
};

fn syncLoopMain(context: *SyncLoopContext) void {
    const allocator = context.allocator;
    const io = context.io;
    defer allocator.destroy(context);
    while (!tty.terminateRequested()) {
        lockSync(io);
        if (tty.terminateRequested()) {
            unlockSync(io);
            break;
        }
        syncTick(allocator, io, context.env, context.config) catch |err| {
            std.debug.print("any: sync failed: {s} ({s})\n", .{ lastSyncError(), @errorName(err) });
        };
        unlockSync(io);
        std.Io.sleep(io, context.interval, .awake) catch {};
    }
}

fn syncTick(allocator: Allocator, io: Io, env: *const std.process.Environ.Map, config: *const Config) !void {
    const leader = (try config.leader()) orelse return;
    defer allocator.free(leader);
    const api_key = (try config.apiKey()) orelse return;
    defer allocator.free(api_key);
    const db_path = try config.databasePath();
    defer allocator.free(db_path);
    var device_store = try store.DeviceStore.open(allocator, db_path);
    defer device_store.close();
    _ = try syncOnce(allocator, io, env, &device_store, leader, api_key);
}

test "leader address adds the default port and rejects https" {
    const allocator = std.testing.allocator;
    const a = try leaderAddress(allocator, "http://vps.example");
    defer allocator.free(a);
    try std.testing.expectEqualStrings("vps.example:7447", a);
    const b = try leaderAddress(allocator, "http://10.0.0.2:9000/");
    defer allocator.free(b);
    try std.testing.expectEqualStrings("10.0.0.2:9000", b);
    try std.testing.expectError(error.BadLeader, leaderAddress(allocator, "https://vps.example"));
    try std.testing.expectError(error.BadLeader, leaderAddress(allocator, "http://"));
}
