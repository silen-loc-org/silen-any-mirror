//! Command implementations. `main` only parses arguments and calls `execute`.
const std = @import("std");
const Allocator = std.mem.Allocator;
const Io = std.Io;
const cli = @import("cli.zig");
const client_mod = @import("client.zig");
const config_mod = @import("config.zig");
const core = @import("core.zig");
const protocol = @import("protocol.zig");
const service = @import("service.zig");
const store = @import("store.zig");
const tls = @import("tls.zig");
const tui = @import("tui.zig");
const workspace = @import("workspace.zig");

const Config = config_mod.Config;
const Client = client_mod.Client;

pub const HELP =
    \\any: one command to run coding threads on every device
    \\
    \\usage:
    \\  any                                   open the TUI (starts the service if needed)
    \\  any thread new --repo <repo> [--title <title>]
    \\  any thread list
    \\  any thread delete <id>
    \\  any thread retry <id>                 clone a failed thread again
    \\  any service                           run the local service in the foreground
    \\  any auth <leader-url> --device <id> --key <key>
    \\                                        save the leader and this device's key
    \\  any sync                              sync with the leader now
    \\  any stop                              stop the local service
    \\  any leader                            run the leader (on the VPS)
    \\  any leader install                    install and start the leader as a systemd unit (sudo)
    \\  any leader device add <name>          register a device and print its key once
    \\  any leader device list                list registered devices
    \\  any leader device remove <id>         revoke a device's key
    \\  any --version
    \\
;

const START_POLLS: usize = 100;
const STOP_POLLS: usize = 600;
const START_POLL_INTERVAL_MS: i64 = 50;
const SYNC_INTERVAL_SECONDS: i64 = 5;
const UNIT_PATH = "/etc/systemd/system/any-leader.service";

threadlocal var command_message: [1024]u8 = @splat(0);

pub fn lastErrorMessage() []const u8 {
    return std.mem.sliceTo(&command_message, 0);
}

fn fail(comptime format: []const u8, args: anytype) error{CommandFailed} {
    const text = std.fmt.bufPrint(&command_message, format, args) catch {
        command_message[0] = 0;
        return error.CommandFailed;
    };
    command_message[@min(text.len, command_message.len - 1)] = 0;
    return error.CommandFailed;
}

fn setMessage(comptime format: []const u8, args: anytype) void {
    _ = fail(format, args) catch {};
}

/// Parses `args` and runs the command, writing output to `out`.
pub fn execute(gpa: Allocator, io: Io, env: *const std.process.Environ.Map, args: []const []const u8, out: *std.Io.Writer) !void {
    return run(gpa, io, env, args, out) catch |err| {
        if (lastErrorMessage().len == 0) {
            const detail = describeError(err);
            setMessage("{s}", .{detail});
        }
        return err;
    };
}

fn describeError(err: anyerror) []const u8 {
    return switch (err) {
        error.Usage => cli.lastErrorMessage(),
        error.Connect, error.Protocol, error.Server => client_mod.lastErrorMessage(),
        error.Sync, error.Refused, error.Stalled, error.BadLeader => service.lastSyncError(),
        error.CloneFailed => workspace.lastErrorMessage(),
        error.NotFound, error.NotOwner, error.Busy, error.NotFailed, error.NoLeader, error.NoApiKey, error.InvalidId => service.lastErrorMessage(),
        error.CommandFailed => lastErrorMessage(),
        else => @errorName(err),
    };
}

fn run(gpa: Allocator, io: Io, env: *const std.process.Environ.Map, args: []const []const u8, out: *std.Io.Writer) !void {
    const command = try cli.parse(gpa, args);
    defer command.deinit(gpa);
    switch (command) {
        .help => try out.writeAll(HELP),
        .version => try out.print("any 0.1.0\n", .{}),
        .tui => {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var client = try ensureService(gpa, io, &config);
            defer client.deinit();
            try runTui(gpa, io, &client);
        },
        .service => {
            const config = try Config.load(gpa, io, env);
            try runService(gpa, io, env, config);
        },
        .leader => {
            const config = try Config.load(gpa, io, env);
            try runLeader(gpa, io, config);
        },
        .stop => {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            try stopService(gpa, io, &config, out);
        },
        .leader_install => {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            try installLeader(gpa, io, &config, out);
        },
        .leader_device_add => |name| {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var leader_store = try openLeaderStore(gpa, io, &config);
            defer leader_store.close();
            const trimmed = std.mem.trim(u8, name, " \t");
            if (trimmed.len == 0) return fail("the device name cannot be empty", .{});
            const id = try core.generateId(gpa);
            defer gpa.free(id);
            const key = try core.generateKey(gpa);
            defer gpa.free(key);
            const hash = try core.sha256Hex(gpa, key);
            defer gpa.free(hash);
            try leader_store.addDevice(id, trimmed, hash);
            try out.print("added device {s} ({s})\n", .{ trimmed, id });
            try out.writeAll("on that device, run (the key is shown only once):\n");
            try out.print("  any auth <leader-url> --device {s} --key {s}\n", .{ id, key });
        },
        .leader_device_list => {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var leader_store = try openLeaderStore(gpa, io, &config);
            defer leader_store.close();
            const devices = try leader_store.devices();
            defer store.freeLeaderDevices(gpa, devices);
            for (devices) |device| try out.print("{s}  {s}\n", .{ device.id, device.name });
        },
        .leader_device_remove => |id| {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var leader_store = try openLeaderStore(gpa, io, &config);
            defer leader_store.close();
            _ = core.parseId(id) catch return fail("invalid device id `{s}`", .{id});
            if (try leader_store.removeDevice(id)) {
                try out.print("removed device {s}; its key no longer works\n", .{id});
            } else {
                return fail("no device with id {s}", .{id});
            }
        },
        .auth => |auth| {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            if (!std.mem.startsWith(u8, auth.leader, "http://")) {
                return fail("the leader URL must start with http:// (TLS is not supported yet)", .{});
            }
            if (!core.isKey(auth.key)) return fail("the key must be 64 lowercase hex characters", .{});
            _ = core.parseId(auth.device) catch return fail("invalid device id `{s}`", .{auth.device});
            const socket_path = try config.socketPath();
            defer gpa.free(socket_path);
            var probe = try Client.init(gpa, io, socket_path);
            defer probe.deinit();
            if (probe.isRunning()) try stopService(gpa, io, &config, out);
            try std.Io.Dir.cwd().createDirPath(io, config.home);
            const db_path = try config.databasePath();
            defer gpa.free(db_path);
            var device_store = try store.DeviceStore.open(gpa, db_path);
            defer device_store.close();
            device_store.adoptDeviceId(auth.device) catch |err| switch (err) {
                error.Refused => return fail("this device already has threads or queued changes, so its id cannot change", .{}),
                else => return err,
            };
            try config_mod.writeDeviceKey(gpa, io, config.home, auth.key);
            try config_mod.writeLeader(gpa, io, config.home, auth.leader);
            try out.print("this device is {s}; leader set to {s}\n", .{ auth.device, auth.leader });
        },
        .sync => {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var client = try ensureService(gpa, io, &config);
            defer client.deinit();
            const summary = try client.sync();
            defer gpa.free(summary);
            try out.print("{s}\n", .{summary});
        },
        .thread_new => |new| {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var client = try ensureService(gpa, io, &config);
            defer client.deinit();
            const title = if (new.title) |value| try gpa.dupe(u8, value) else try core.defaultTitle(gpa, new.repo);
            defer gpa.free(title);
            var thread = try client.createThread(new.repo, title);
            defer thread.deinit(gpa);
            const text = try describe(gpa, thread);
            defer gpa.free(text);
            try out.print("created {s}\n", .{text});
        },
        .thread_list => {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var client = try ensureService(gpa, io, &config);
            defer client.deinit();
            const threads = try client.listThreads();
            defer core.freeThreads(gpa, threads);
            for (threads) |thread| {
                const text = try describe(gpa, thread);
                defer gpa.free(text);
                try out.print("{s}\n", .{text});
            }
        },
        .thread_delete => |id| {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var client = try ensureService(gpa, io, &config);
            defer client.deinit();
            var thread = try client.deleteThread(id);
            defer thread.deinit(gpa);
            try out.print("deleted {s}\n", .{thread.id});
        },
        .thread_retry => |id| {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            var client = try ensureService(gpa, io, &config);
            defer client.deinit();
            var thread = try client.retryThread(id);
            defer thread.deinit(gpa);
            const text = try describe(gpa, thread);
            defer gpa.free(text);
            try out.print("retried {s}\n", .{text});
        },
        .thread_ask => |ask| {
            var config = try Config.load(gpa, io, env);
            defer config.deinit();
            try askThread(gpa, io, &config, ask.id, ask.prompt, out);
        },
    }
}

fn describe(gpa: Allocator, thread: core.Thread) ![]u8 {
    return std.fmt.allocPrint(gpa, "{s}  {s}  {s}  ({s})", .{ thread.id, thread.status.asStr(), thread.title, thread.repo });
}

fn askThread(gpa: Allocator, io: Io, config: *Config, id: []const u8, prompt: []const u8, out: *std.Io.Writer) !void {
    const key = config.opencodeApiKey() orelse return fail("OPENCODE_API_KEY is not set", .{});
    const thread_id = core.parseId(id) catch null;
    var store_handle: ?store.DeviceStore = null;
    if (thread_id != null) {
        const db_path = try config.databasePath();
        defer gpa.free(db_path);
        store_handle = store.DeviceStore.open(gpa, db_path) catch null;
    }
    defer if (store_handle) |*handle| handle.close();
    if (thread_id) |tid| {
        if (store_handle) |*handle| handle.appendMessage(tid, "user", prompt) catch {};
    }

    const escaped = try escapeJson(gpa, prompt);
    defer gpa.free(escaped);
    const body = try std.fmt.allocPrint(gpa, "{{\"model\":\"claude-haiku-5-5\",\"max_tokens\":1024,\"messages\":[{{\"role\":\"user\",\"content\":\"{s}\"}}]}}", .{escaped});
    defer gpa.free(body);
    const authorization = try std.fmt.allocPrint(gpa, "Bearer {s}", .{key});
    defer gpa.free(authorization);
    const headers = [_][2][]const u8{
        .{ "Authorization", authorization },
        .{ "x-opencode-session", "any-thread" },
        .{ "User-Agent", "any/0.1.0" },
        .{ "Content-Type", "application/json" },
    };
    const reply = tls.post(gpa, io, config.env, "opencode.ai", "/inference/go/anthropic/v1/messages", body, &headers) catch |err| {
        return fail("https request failed: {s}", .{@errorName(err)});
    };
    defer gpa.free(reply);
    const text = try extractText(gpa, reply);
    defer gpa.free(text);
    if (thread_id) |tid| {
        if (store_handle) |*handle| handle.appendMessage(tid, "assistant", text) catch {};
    }
    try out.print("{s}\n", .{text});
}

fn escapeJson(gpa: Allocator, text: []const u8) ![]u8 {
    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(gpa);
    for (text) |byte| {
        switch (byte) {
            '\\' => try out.appendSlice(gpa, "\\\\"),
            '"' => try out.appendSlice(gpa, "\\\""),
            '\n' => try out.appendSlice(gpa, "\\n"),
            '\r' => try out.appendSlice(gpa, "\\r"),
            '\t' => try out.appendSlice(gpa, "\\t"),
            else => try out.append(gpa, byte),
        }
    }
    return try out.toOwnedSlice(gpa);
}

fn extractText(gpa: Allocator, json: []const u8) ![]u8 {
    const marker = "\"text\":\"";
    const start = std.mem.find(u8, json, marker) orelse return gpa.dupe(u8, json);
    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(gpa);
    var index = start + marker.len;
    while (index < json.len) : (index += 1) {
        const byte = json[index];
        if (byte == '"') break;
        if (byte == '\\') {
            index += 1;
            if (index >= json.len) break;
            const escaped = switch (json[index]) {
                'n' => '\n',
                't' => '\t',
                '"' => '"',
                '\\' => '\\',
                else => json[index],
            };
            try out.append(gpa, escaped);
        } else {
            try out.append(gpa, byte);
        }
    }
    return try out.toOwnedSlice(gpa);
}

/// Returns a client for a running service, starting one in the background if needed.
fn ensureService(gpa: Allocator, io: Io, config: *Config) !Client {
    const socket = try config.socketPath();
    defer gpa.free(socket);
    var client = try Client.init(gpa, io, socket);
    errdefer client.deinit();
    if (client.isRunning()) return client;
    try std.Io.Dir.cwd().createDirPath(io, config.home);
    const log_path = try std.fs.path.join(gpa, &.{ config.home, "service.log" });
    defer gpa.free(log_path);
    var log = try std.Io.Dir.cwd().createFile(io, log_path, .{ .truncate = false, .read = true });
    defer log.close(io);
    const exe = try std.process.executablePathAlloc(io, gpa);
    defer gpa.free(exe);
    var child = try std.process.spawn(io, .{
        .argv = &.{ exe, "service" },
        .stdin = .ignore,
        .stdout = .{ .file = log },
        .stderr = .{ .file = log },
        .pgid = 0,
    });
    _ = &child;
    for (0..START_POLLS) |_| {
        if (client.isRunning()) return client;
        std.Io.sleep(io, std.Io.Duration.fromMilliseconds(START_POLL_INTERVAL_MS), .awake) catch {};
    }
    return fail("the any service did not start; see {s}", .{log_path});
}

fn runService(gpa: Allocator, io: Io, env: *const std.process.Environ.Map, config: Config) !void {
    const home = config.home;
    try std.Io.Dir.cwd().createDirPath(io, home);
    const lock_path = try config.lockPath();
    defer gpa.free(lock_path);
    var lock = try service.acquireLock(io, lock_path);
    defer lock.close(io);
    const pid_path = try config.pidPath();
    defer gpa.free(pid_path);
    const pid_text = try std.fmt.allocPrint(gpa, "{d}", .{std.os.linux.getpid()});
    defer gpa.free(pid_text);
    try std.Io.Dir.cwd().writeFile(io, .{ .sub_path = pid_path, .data = pid_text });
    @import("tty.zig").installTerminateHandler();

    var shared = service.Shared{ .service = try service.Service.open(config) };
    defer shared.service.deinit();
    service.spawnSyncLoop(gpa, io, env, &shared.service.config, std.Io.Duration.fromSeconds(SYNC_INTERVAL_SECONDS));
    const socket = try shared.service.config.socketPath();
    defer gpa.free(socket);
    try service.serveLocal(gpa, io, socket, &shared);
    std.Io.Dir.cwd().deleteFile(io, pid_path) catch {};
    std.Io.Dir.cwd().deleteFile(io, socket) catch {};
}

fn stopService(gpa: Allocator, io: Io, config: *Config, out: *std.Io.Writer) !void {
    const pid_path = try config.pidPath();
    defer gpa.free(pid_path);
    const socket = try config.socketPath();
    defer gpa.free(socket);
    var client = try Client.init(gpa, io, socket);
    defer client.deinit();
    const text = std.Io.Dir.cwd().readFileAlloc(io, pid_path, gpa, .limited(1024)) catch {
        try out.writeAll("any service is not running\n");
        return;
    };
    defer gpa.free(text);
    const trimmed = std.mem.trim(u8, text, " \t\r\n");
    if (trimmed.len == 0) {
        try out.writeAll("any service is not running\n");
        return;
    }
    const pid = std.fmt.parseInt(std.posix.pid_t, trimmed, 10) catch {
        try out.writeAll("any service is not running\n");
        return;
    };
    if (!client.isRunning()) {
        std.Io.Dir.cwd().deleteFile(io, pid_path) catch {};
        try out.writeAll("any service is not running\n");
        return;
    }
    std.posix.kill(pid, .TERM) catch return fail("could not signal the service (pid {d})", .{pid});
    for (0..STOP_POLLS) |_| {
        if (!client.isRunning()) {
            std.Io.Dir.cwd().deleteFile(io, pid_path) catch {};
            try out.print("stopped any service (pid {d})\n", .{pid});
            return;
        }
        std.Io.sleep(io, std.Io.Duration.fromMilliseconds(START_POLL_INTERVAL_MS), .awake) catch {};
    }
    return fail("the service (pid {d}) did not stop", .{pid});
}

/// Opens the leader database under `$ANY_HOME`, creating the directory first.
fn openLeaderStore(gpa: Allocator, io: Io, config: *Config) !store.LeaderStore {
    try std.Io.Dir.cwd().createDirPath(io, config.home);
    const path = try config.leaderDatabasePath();
    defer gpa.free(path);
    return store.LeaderStore.open(gpa, io, path);
}

fn runLeader(gpa: Allocator, io: Io, config: Config) !void {
    try std.Io.Dir.cwd().createDirPath(io, config.home);
    const lock_path = try config.leaderLockPath();
    defer gpa.free(lock_path);
    var lock = try service.acquireLock(io, lock_path);
    defer lock.close(io);
    const db_path = try config.leaderDatabasePath();
    defer gpa.free(db_path);
    var leader_store = try store.LeaderStore.open(gpa, io, db_path);
    defer leader_store.close();
    try service.serveLeader(gpa, io, config.listenAddress(), &leader_store);
}

/// Writes the leader's systemd unit and starts it. Needs root.
fn installLeader(gpa: Allocator, io: Io, config: *Config, out: *std.Io.Writer) !void {
    const exe = try std.process.executablePathAlloc(io, gpa);
    defer gpa.free(exe);
    const user = config.env.get("SUDO_USER") orelse config.env.get("USER");
    const filtered = if (user) |value| (if (std.mem.eql(u8, value, "root")) null else value) else null;
    const unit = try leaderUnit(gpa, exe, config.home, config.listenAddress(), filtered);
    defer gpa.free(unit);
    std.Io.Dir.cwd().writeFile(io, .{ .sub_path = UNIT_PATH, .data = unit }) catch |err| {
        if (err == error.AccessDenied) {
            return fail("writing " ++ UNIT_PATH ++ " needs root; run `sudo any leader install`", .{});
        }
        return fail("cannot write " ++ UNIT_PATH ++ ": {s}", .{@errorName(err)});
    };
    try systemctl(gpa, io, &.{"daemon-reload"});
    try systemctl(gpa, io, &.{ "enable", "--now", "any-leader" });
    try out.print("installed {s} and started any-leader\n", .{UNIT_PATH});
    try out.writeAll("logs: journalctl -u any-leader\n");
}

fn systemctl(gpa: Allocator, io: Io, args: []const []const u8) !void {
    var argv: std.ArrayList([]const u8) = .empty;
    defer argv.deinit(gpa);
    try argv.append(gpa, "systemctl");
    try argv.appendSlice(gpa, args);
    const result = std.process.run(gpa, io, .{ .argv = argv.items, .stdout_limit = .limited(4096), .stderr_limit = .limited(4096) }) catch |err| {
        return fail("cannot run systemctl: {s}", .{@errorName(err)});
    };
    defer gpa.free(result.stdout);
    defer gpa.free(result.stderr);
    switch (result.term) {
        .exited => |code| if (code == 0) return else {
            return fail("systemctl failed: {s}", .{std.mem.trim(u8, result.stderr, " \t\r\n")});
        },
        else => return fail("systemctl failed", .{}),
    }
}

/// The unit file for the leader.
fn leaderUnit(gpa: Allocator, exe: []const u8, home: []const u8, listen: []const u8, user: ?[]const u8) ![]u8 {
    const user_line = if (user) |name| try std.fmt.allocPrint(gpa, "User={s}\n", .{name}) else try gpa.dupe(u8, "");
    defer gpa.free(user_line);
    return std.fmt.allocPrint(
        gpa,
        "[Unit]\nDescription=any leader: syncs threads between devices\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nExecStart=\"{s}\" leader\nEnvironment=ANY_HOME={s}\nEnvironment=ANY_LISTEN={s}\n{s}Restart=on-failure\nRestartSec=2\n\n[Install]\nWantedBy=multi-user.target\n",
        .{ exe, home, listen, user_line },
    );
}

fn runTui(gpa: Allocator, io: Io, client: *Client) !void {
    const stdin_fd = std.posix.STDIN_FILENO;
    var raw = try @import("tty.zig").RawMode.enable(stdin_fd);
    defer raw.deinit();
    var out_buffer: [8192]u8 = undefined;
    var file_writer = std.Io.File.Writer.init(.stdout(), io, &out_buffer);
    const out = &file_writer.interface;
    try out.writeAll("\x1b[?1049h\x1b[?25l");
    defer {
        out.writeAll("\x1b[?25h\x1b[?1049l") catch {};
        out.flush() catch {};
    }

    var app = try tui.App.init(gpa, try client.listThreads());
    defer app.deinit();
    try reloadStatus(gpa, io, client, &app);

    var pipe_fds: [2]std.posix.fd_t = undefined;
    const rc = std.os.linux.pipe(&pipe_fds);
    if (std.os.linux.errno(rc) != .SUCCESS) return error.PipeFailed;
    defer {
        _ = std.c.close(pipe_fds[0]);
        _ = std.c.close(pipe_fds[1]);
    }
    key_context = .{ .write_fd = pipe_fds[1] };
    const reader = std.Thread.spawn(.{}, keyReaderMain, .{&key_context}) catch return error.ThreadStartFailed;
    reader.detach();

    var pending: std.ArrayList(u8) = .empty;
    defer pending.deinit(gpa);
    while (true) {
        const size = @import("tty.zig").windowSize(std.posix.STDOUT_FILENO) catch @import("tty.zig").Size{ .columns = 80, .rows = 24 };
        const frame = try tui.render(gpa, &app, size.columns, size.rows);
        defer gpa.free(frame);
        try out.writeAll("\x1b[H\x1b[2J");
        try out.writeAll(frame);
        try out.flush();

        var poll_fds = [_]std.posix.pollfd{.{ .fd = pipe_fds[0], .events = std.posix.POLL.IN, .revents = 0 }};
        const ready = std.posix.poll(&poll_fds, 2000) catch 0;
        var actions: std.ArrayList(tui.Action) = .empty;
        defer actions.deinit(gpa);
        if (ready > 0 and (poll_fds[0].revents & std.posix.POLL.IN) != 0) {
            var bytes: [32]u8 = undefined;
            const read = std.posix.read(pipe_fds[0], &bytes) catch 0;
            const keys = try tui.parseKeysBuffered(gpa, &pending, bytes[0..read]);
            defer gpa.free(keys);
            for (keys) |key| try actions.append(gpa, try tui.handleKey(gpa, &app, key));
        } else {
            try actions.append(gpa, .refresh);
        }
        for (actions.items) |action| {
            defer action.deinit(gpa);
            if (!try perform(gpa, io, client, &app, action)) return;
        }
    }
}

var key_context: KeyContext = .{ .write_fd = -1 };

const KeyContext = struct {
    write_fd: std.posix.fd_t,
};

fn keyReaderMain(context: *KeyContext) void {
    while (true) {
        var buffer: [32]u8 = undefined;
        const read = std.posix.read(std.posix.STDIN_FILENO, &buffer) catch return;
        if (read == 0) return;
        var written: usize = 0;
        while (written < read) {
            const rc = std.c.write(context.write_fd, buffer[written..].ptr, read - written);
            if (rc <= 0) return;
            written += @intCast(rc);
        }
    }
}

/// Carries out one action. Returns `false` when the UI should close.
fn perform(gpa: Allocator, io: Io, client: *Client, app: *tui.App, action: tui.Action) !bool {
    switch (action) {
        .none => {},
        .quit => return false,
        .refresh => reload(gpa, io, client, app),
        .retry => |id| {
            var thread = client.retryThread(id) catch |err| {
                app.setStatus(describeError(err));
                reload(gpa, io, client, app);
                return true;
            };
            defer thread.deinit(gpa);
            const status = try std.fmt.allocPrint(gpa, "retried {s}", .{thread.title});
            defer gpa.free(status);
            app.setStatus(status);
            reload(gpa, io, client, app);
        },
        .create => |repo| {
            const title = try core.defaultTitle(gpa, repo);
            defer gpa.free(title);
            var thread = client.createThread(repo, title) catch |err| {
                app.setStatus(describeError(err));
                reload(gpa, io, client, app);
                return true;
            };
            defer thread.deinit(gpa);
            const status = try std.fmt.allocPrint(gpa, "created {s}", .{thread.title});
            defer gpa.free(status);
            app.setStatus(status);
            reload(gpa, io, client, app);
        },
        .delete => |id| {
            var thread = client.deleteThread(id) catch |err| {
                app.setStatus(describeError(err));
                reload(gpa, io, client, app);
                return true;
            };
            defer thread.deinit(gpa);
            const status = try std.fmt.allocPrint(gpa, "deleted {s}", .{thread.title});
            defer gpa.free(status);
            app.setStatus(status);
            reload(gpa, io, client, app);
        },
        .sync => {
            const summary = client.sync() catch |err| {
                app.setStatus(describeError(err));
                reload(gpa, io, client, app);
                return true;
            };
            defer gpa.free(summary);
            app.setStatus(summary);
            reload(gpa, io, client, app);
        },
    }
    return true;
}

fn reload(gpa: Allocator, io: Io, client: *Client, app: *tui.App) void {
    const threads = client.listThreads() catch |err| {
        app.setStatus(describeError(err));
        return;
    };
    app.replaceThreads(threads);
    reloadStatus(gpa, io, client, app) catch {};
}

fn reloadStatus(gpa: Allocator, io: Io, client: *Client, app: *tui.App) !void {
    var status = client.status() catch |err| {
        const text = try std.fmt.allocPrint(gpa, "service error: {s}", .{describeError(err)});
        defer gpa.free(text);
        try app.setRemote(text, &.{});
        return;
    };
    defer status.deinit(gpa);
    const now = core.unixNow(io);
    const remote = try remoteLine(gpa, status, now);
    defer gpa.free(remote);
    const owners = try ownerLabels(gpa, status, now);
    defer {
        for (owners) |owner| {
            gpa.free(owner.id);
            gpa.free(owner.name);
        }
        gpa.free(owners);
    }
    try app.setRemote(remote, owners);
}

fn remoteLine(gpa: Allocator, status: protocol.Status, now: i64) ![]u8 {
    if (status.leader == null) return gpa.dupe(u8, "no leader (run any auth)");
    if (status.last_sync_error) |text| return std.fmt.allocPrint(gpa, "sync failed: {s}", .{text});
    if (status.last_sync_ok) |at| {
        const elapsed = @max(now - at, 0);
        const ago_text = try ago(gpa, elapsed);
        defer gpa.free(ago_text);
        return std.fmt.allocPrint(gpa, "synced {s} ago", .{ago_text});
    }
    return gpa.dupe(u8, "not synced yet");
}

fn ago(gpa: Allocator, seconds: i64) ![]u8 {
    if (seconds < 60) return std.fmt.allocPrint(gpa, "{d}s", .{@max(seconds, 0)});
    if (seconds < 3600) return std.fmt.allocPrint(gpa, "{d}m", .{@divTrunc(seconds, 60)});
    return std.fmt.allocPrint(gpa, "{d}h", .{@divTrunc(seconds, 3600)});
}

fn ownerLabels(gpa: Allocator, status: protocol.Status, now: i64) ![]tui.Owner {
    const owners = try gpa.alloc(tui.Owner, status.devices.len);
    errdefer {
        for (owners) |owner| {
            gpa.free(owner.id);
            gpa.free(owner.name);
        }
        gpa.free(owners);
    }
    for (status.devices, 0..) |device, index| {
        const offline = (status.this_device == null or !std.mem.eql(u8, status.this_device.?, device.id)) and
            now - device.last_seen > 120;
        const label = if (offline)
            try std.fmt.allocPrint(gpa, "{s} (offline?)", .{device.name})
        else
            try gpa.dupe(u8, device.name);
        owners[index] = .{ .id = try gpa.dupe(u8, device.id), .name = label };
    }
    return owners;
}

test "unit runs the leader with its home and address" {
    const gpa = std.testing.allocator;
    const unit = try leaderUnit(gpa, "/usr/bin/any", "/var/lib/any", "0.0.0.0:7447", "ops");
    defer gpa.free(unit);
    try std.testing.expect(std.mem.find(u8, unit, "ExecStart=\"/usr/bin/any\" leader\n") != null);
    try std.testing.expect(std.mem.find(u8, unit, "Environment=ANY_HOME=/var/lib/any\n") != null);
    try std.testing.expect(std.mem.find(u8, unit, "Environment=ANY_LISTEN=0.0.0.0:7447\n") != null);
    try std.testing.expect(std.mem.find(u8, unit, "User=ops\n") != null);
    try std.testing.expect(std.mem.find(u8, unit, "Restart=on-failure\n") != null);
}
