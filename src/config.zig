//! Runtime configuration.
//!
//! Secrets: `OPENCODE_API_KEY` and `TWIG_TOKEN` come from the environment. The
//! device key lives in `$ANY_HOME/device.key` (mode 0600), written by `any auth`.
//! The leader address is the one value without a default; it comes from
//! `ANY_LEADER` or from `$ANY_HOME/config`, which `any auth` writes.
const std = @import("std");
const Allocator = std.mem.Allocator;
const Io = std.Io;

/// Default listen address for the leader.
pub const DEFAULT_LISTEN = "0.0.0.0:7447";

const CONFIG_FILE = "config";
const DEVICE_KEY_FILE = "device.key";
const DATABASE_FILE = "any.db";
const LEADER_DATABASE_FILE = "leader.db";
const LEADER_LOCK_FILE = "leader.lock";
const PID_FILE = "any.pid";
const SOCKET_FILE = "any.sock";
const LOCK_FILE = "any.lock";
const CLONES_DIR = "clones";
const MAX_CONFIG_BYTES: usize = 1024 * 1024;

pub const ConfigError = error{ NoHome, ReadFailed } || Allocator.Error;

pub const Config = struct {
    gpa: Allocator,
    io: Io,
    env: *const std.process.Environ.Map,
    home: []u8,
    env_leader: ?[]u8,
    listen: []u8,
    twig_token: ?[]u8,
    opencode_api_key: ?[]u8,

    /// Resolves configuration from the process environment and `$ANY_HOME/config`.
    pub fn load(gpa: Allocator, io: Io, env: *const std.process.Environ.Map) !Config {
        return resolve(gpa, io, env);
    }

    /// Resolves configuration from an arbitrary environment map. Used by `load` and by tests.
    pub fn resolve(gpa: Allocator, io: Io, env: *const std.process.Environ.Map) !Config {
        const home = try resolveHome(gpa, env);
        errdefer gpa.free(home);
        const env_leader = try nonEmpty(gpa, env, "ANY_LEADER");
        errdefer if (env_leader) |text| gpa.free(text);
        const listen = (try nonEmpty(gpa, env, "ANY_LISTEN")) orelse try gpa.dupe(u8, DEFAULT_LISTEN);
        errdefer gpa.free(listen);
        const twig_token = try nonEmpty(gpa, env, "TWIG_TOKEN");
        errdefer if (twig_token) |text| gpa.free(text);
        const opencode_api_key = try nonEmpty(gpa, env, "OPENCODE_API_KEY");
        return .{
            .gpa = gpa,
            .io = io,
            .env = env,
            .home = home,
            .env_leader = env_leader,
            .listen = listen,
            .twig_token = twig_token,
            .opencode_api_key = opencode_api_key,
        };
    }

    pub fn deinit(self: *Config) void {
        self.gpa.free(self.home);
        if (self.env_leader) |text| self.gpa.free(text);
        self.gpa.free(self.listen);
        if (self.twig_token) |text| self.gpa.free(text);
        if (self.opencode_api_key) |text| self.gpa.free(text);
        self.* = undefined;
    }

    fn path(self: Config, name: []const u8) ![]u8 {
        return std.fs.path.join(self.gpa, &.{ self.home, name });
    }

    /// Path of the device database.
    pub fn databasePath(self: Config) ![]u8 {
        return self.path(DATABASE_FILE);
    }

    /// Path of the leader database. Used only by `any leader`.
    pub fn leaderDatabasePath(self: Config) ![]u8 {
        return self.path(LEADER_DATABASE_FILE);
    }

    /// Path of the file that holds this device's key.
    pub fn deviceKeyPath(self: Config) ![]u8 {
        return self.path(DEVICE_KEY_FILE);
    }

    /// Path of the lock file that marks a running leader.
    pub fn leaderLockPath(self: Config) ![]u8 {
        return self.path(LEADER_LOCK_FILE);
    }

    /// Path of the file that holds the running service's process id.
    pub fn pidPath(self: Config) ![]u8 {
        return self.path(PID_FILE);
    }

    /// Path of the local service socket.
    pub fn socketPath(self: Config) ![]u8 {
        return self.path(SOCKET_FILE);
    }

    /// Path of the lock file that marks a running service.
    pub fn lockPath(self: Config) ![]u8 {
        return self.path(LOCK_FILE);
    }

    /// Directory where thread clones are created.
    pub fn clonesDir(self: Config) ![]u8 {
        return self.path(CLONES_DIR);
    }

    /// Leader URL, if one is configured. `ANY_LEADER` wins; otherwise the config file is read now,
    /// so a change made by `any auth` is seen without restarting the service.
    pub fn leader(self: Config) !?[]u8 {
        if (self.env_leader) |text| return try self.gpa.dupe(u8, text);
        const config_path = try self.path(CONFIG_FILE);
        defer self.gpa.free(config_path);
        const text = std.Io.Dir.cwd().readFileAlloc(self.io, config_path, self.gpa, .limited(MAX_CONFIG_BYTES)) catch |err| switch (err) {
            error.FileNotFound => return null,
            else => return err,
        };
        defer self.gpa.free(text);
        var lines = std.mem.splitScalar(u8, text, '\n');
        while (lines.next()) |line| {
            const equals = std.mem.findScalar(u8, line, '=') orelse continue;
            const key = std.mem.trim(u8, line[0..equals], " \t\r");
            if (!std.mem.eql(u8, key, "leader")) continue;
            const value = std.mem.trim(u8, line[equals + 1 ..], " \t\r");
            const unquoted = std.mem.trim(u8, value, "\"");
            return try self.gpa.dupe(u8, unquoted);
        }
        return null;
    }

    /// Address the leader listens on.
    pub fn listenAddress(self: Config) []const u8 {
        return self.listen;
    }

    /// This device's key for the leader, read from its key file. `null` until `any auth` runs.
    pub fn apiKey(self: Config) !?[]u8 {
        const key_path = try self.deviceKeyPath();
        defer self.gpa.free(key_path);
        const text = std.Io.Dir.cwd().readFileAlloc(self.io, key_path, self.gpa, .limited(MAX_CONFIG_BYTES)) catch |err| switch (err) {
            error.FileNotFound => return null,
            else => return err,
        };
        defer self.gpa.free(text);
        const trimmed = std.mem.trim(u8, text, " \t\r\n");
        if (trimmed.len == 0) return null;
        return try self.gpa.dupe(u8, trimmed);
    }

    /// Git host token used for clones.
    pub fn twigToken(self: Config) ?[]const u8 {
        return self.twig_token;
    }

    /// Model API key used by the agent.
    pub fn opencodeApiKey(self: Config) ?[]const u8 {
        return self.opencode_api_key;
    }
};

fn resolveHome(gpa: Allocator, env: *const std.process.Environ.Map) ConfigError![]u8 {
    if (nonEmptyPath(env, "ANY_HOME")) |home| return gpa.dupe(u8, home);
    if (nonEmptyPath(env, "XDG_DATA_HOME")) |data| return std.fs.path.join(gpa, &.{ data, "any" });
    if (nonEmptyPath(env, "HOME")) |home| return std.fs.path.join(gpa, &.{ home, ".local", "share", "any" });
    return error.NoHome;
}

fn nonEmpty(gpa: Allocator, env: *const std.process.Environ.Map, key: []const u8) !?[]u8 {
    const value = env.get(key) orelse return null;
    const trimmed = std.mem.trim(u8, value, " \t\r\n");
    if (trimmed.len == 0) return null;
    return try gpa.dupe(u8, trimmed);
}

fn nonEmptyPath(env: *const std.process.Environ.Map, key: []const u8) ?[]const u8 {
    const value = env.get(key) orelse return null;
    if (value.len == 0) return null;
    return value;
}

/// Writes the leader address to `$ANY_HOME/config`, replacing any earlier value.
pub fn writeLeader(gpa: Allocator, io: Io, home: []const u8, leader: []const u8) !void {
    try std.Io.Dir.cwd().createDirPath(io, home);
    const text = try std.fmt.allocPrint(gpa, "leader = \"{s}\"\n", .{leader});
    defer gpa.free(text);
    const path = try std.fs.path.join(gpa, &.{ home, CONFIG_FILE });
    defer gpa.free(path);
    try std.Io.Dir.cwd().writeFile(io, .{ .sub_path = path, .data = text });
}

/// Writes this device's key to `$ANY_HOME/device.key`, readable only by the owner.
pub fn writeDeviceKey(gpa: Allocator, io: Io, home: []const u8, key: []const u8) !void {
    try std.Io.Dir.cwd().createDirPath(io, home);
    const path = try std.fs.path.join(gpa, &.{ home, DEVICE_KEY_FILE });
    defer gpa.free(path);
    var file = try std.Io.Dir.cwd().createFile(io, path, .{ .truncate = true, .permissions = std.Io.File.Permissions.fromMode(0o600) });
    defer file.close(io);
    // The mode only applies when the file is created, so set it again for an existing file.
    try file.setPermissions(io, std.Io.File.Permissions.fromMode(0o600));
    const text = try std.fmt.allocPrint(gpa, "{s}\n", .{key});
    defer gpa.free(text);
    try file.writeStreamingAll(io, text);
}

fn testEnv(gpa: Allocator, pairs: []const [2][]const u8) !std.process.Environ.Map {
    var map = std.process.Environ.Map.init(gpa);
    for (pairs) |pair| try map.put(pair[0], pair[1]);
    return map;
}

test "defaults come from XDG_DATA_HOME" {
    const gpa = std.testing.allocator;
    const io = std.testing.io;
    var env = try testEnv(gpa, &.{.{ "XDG_DATA_HOME", "/data" }});
    defer env.deinit();
    var config = try Config.resolve(gpa, io, &env);
    defer config.deinit();
    try std.testing.expectEqualStrings("/data/any", config.home);
    const db = try config.databasePath();
    defer gpa.free(db);
    try std.testing.expectEqualStrings("/data/any/any.db", db);
    const clones = try config.clonesDir();
    defer gpa.free(clones);
    try std.testing.expectEqualStrings("/data/any/clones", clones);
    try std.testing.expectEqualStrings(DEFAULT_LISTEN, config.listenAddress());
    try std.testing.expect((try config.leader()) == null);
}

test "home falls back to HOME/.local/share/any" {
    const gpa = std.testing.allocator;
    const io = std.testing.io;
    var env = try testEnv(gpa, &.{.{ "HOME", "/home/me" }});
    defer env.deinit();
    var config = try Config.resolve(gpa, io, &env);
    defer config.deinit();
    try std.testing.expectEqualStrings("/home/me/.local/share/any", config.home);
}

test "no home is an error" {
    const gpa = std.testing.allocator;
    const io = std.testing.io;
    var env = std.process.Environ.Map.init(gpa);
    defer env.deinit();
    try std.testing.expectError(error.NoHome, Config.resolve(gpa, io, &env));
}

test "device key is read from its file and is private" {
    const gpa = std.testing.allocator;
    const io = std.testing.io;
    const root = try std.fmt.allocPrint(gpa, "/tmp/any-key-test-{d}", .{std.os.linux.getpid()});
    defer gpa.free(root);
    std.Io.Dir.cwd().deleteTree(io, root) catch {};
    defer std.Io.Dir.cwd().deleteTree(io, root) catch {};

    var env = try testEnv(gpa, &.{.{ "ANY_HOME", root }});
    defer env.deinit();
    var config = try Config.resolve(gpa, io, &env);
    defer config.deinit();
    try std.testing.expect((try config.apiKey()) == null);

    try writeDeviceKey(gpa, io, root, "abc123");
    const first = (try config.apiKey()).?;
    defer gpa.free(first);
    try std.testing.expectEqualStrings("abc123", first);

    try writeDeviceKey(gpa, io, root, "def456");
    const second = (try config.apiKey()).?;
    defer gpa.free(second);
    try std.testing.expectEqualStrings("def456", second);
}

test "leader comes from the config file and the environment overrides it" {
    const gpa = std.testing.allocator;
    const io = std.testing.io;
    const root = try std.fmt.allocPrint(gpa, "/tmp/any-config-test-{d}", .{std.os.linux.getpid()});
    defer gpa.free(root);
    std.Io.Dir.cwd().deleteTree(io, root) catch {};
    defer std.Io.Dir.cwd().deleteTree(io, root) catch {};

    try writeLeader(gpa, io, root, "http://vps.example:7447");
    var env = try testEnv(gpa, &.{.{ "ANY_HOME", root }});
    defer env.deinit();
    var config = try Config.resolve(gpa, io, &env);
    defer config.deinit();
    const from_file = (try config.leader()).?;
    defer gpa.free(from_file);
    try std.testing.expectEqualStrings("http://vps.example:7447", from_file);

    var overridden_env = try testEnv(gpa, &.{
        .{ "ANY_HOME", root },
        .{ "ANY_LEADER", "http://other:7447" },
    });
    defer overridden_env.deinit();
    var overridden = try Config.resolve(gpa, io, &overridden_env);
    defer overridden.deinit();
    const from_env = (try overridden.leader()).?;
    defer gpa.free(from_env);
    try std.testing.expectEqualStrings("http://other:7447", from_env);
}
