//! Fresh git clones for threads. Each thread gets its own clone, so threads on
//! the same repository never share a working tree or a branch.
const std = @import("std");
const Allocator = std.mem.Allocator;
const Io = std.Io;

pub const WorkspaceError = error{ Io, GitFailed } || Allocator.Error;

threadlocal var error_message: [1024]u8 = @splat(0);

/// The message from the most recent git failure on this thread.
pub fn lastErrorMessage() []const u8 {
    return std.mem.sliceTo(&error_message, 0);
}

fn setErrorMessage(message: []const u8) void {
    const length = @min(message.len, error_message.len - 1);
    @memcpy(error_message[0..length], message[0..length]);
    error_message[length] = 0;
}

/// Clones `repo` into `dest` and creates and checks out `branch` there.
///
/// `twig_token`, when set, is sent as a bearer header, and only to the origin
/// of `repo`. It goes through `GIT_CONFIG_*` environment variables, so it never
/// appears in argv.
pub fn cloneThread(
    gpa: Allocator,
    io: Io,
    env: *const std.process.Environ.Map,
    repo: []const u8,
    dest: []const u8,
    branch: []const u8,
    twig_token: ?[]const u8,
) WorkspaceError!void {
    var child_env = std.process.Environ.Map.init(gpa);
    defer child_env.deinit();
    try child_env.putAll(env);
    try child_env.put("GIT_TERMINAL_PROMPT", "0");

    if (twig_token) |token| {
        if (try originOf(gpa, repo)) |origin| {
            defer gpa.free(origin);
            const key = try std.fmt.allocPrint(gpa, "http.{s}.extraHeader", .{origin});
            defer gpa.free(key);
            const value = try std.fmt.allocPrint(gpa, "Authorization: Bearer {s}", .{token});
            defer gpa.free(value);
            try child_env.put("GIT_CONFIG_COUNT", "1");
            try child_env.put("GIT_CONFIG_KEY_0", key);
            try child_env.put("GIT_CONFIG_VALUE_0", value);
        }
    }

    const clone_argv = [_][]const u8{ "git", "clone", "--quiet", "--no-hardlinks", "--", repo, dest };
    try run(gpa, io, &child_env, &clone_argv);

    const switch_argv = [_][]const u8{ "git", "-C", dest, "switch", "--quiet", "--create", branch };
    try run(gpa, io, &child_env, &switch_argv);
}

/// Removes a clone directory. A missing directory is not an error.
pub fn removeClone(io: Io, dest: []const u8) !void {
    _ = std.Io.Dir.cwd().statFile(io, dest, .{}) catch return;
    try std.Io.Dir.cwd().deleteTree(io, dest);
}

fn run(gpa: Allocator, io: Io, env: *const std.process.Environ.Map, argv: []const []const u8) WorkspaceError!void {
    const result = std.process.run(gpa, io, .{
        .argv = argv,
        .environ_map = env,
        .stdout_limit = .limited(1024 * 1024),
        .stderr_limit = .limited(1024 * 1024),
    }) catch |err| {
        setErrorMessage(@errorName(err));
        return error.Io;
    };
    defer gpa.free(result.stdout);
    defer gpa.free(result.stderr);
    switch (result.term) {
        .exited => |code| {
            if (code == 0) return;
            const trimmed = std.mem.trim(u8, result.stderr, " \t\r\n");
            if (trimmed.len > 0) {
                setErrorMessage(trimmed);
            } else {
                var buffer: [128]u8 = undefined;
                const text = std.fmt.bufPrint(&buffer, "git exited with {d}", .{code}) catch "git failed";
                setErrorMessage(text);
            }
            return error.GitFailed;
        },
        else => {
            setErrorMessage("git was terminated");
            return error.GitFailed;
        },
    }
}

/// Returns `scheme://host[:port]` for http(s) URLs, and `null` for anything else.
pub fn originOf(gpa: Allocator, repo: []const u8) !?[]u8 {
    const scheme_end = std.mem.find(u8, repo, "://") orelse return null;
    const scheme = repo[0..scheme_end];
    if (!std.mem.eql(u8, scheme, "https") and !std.mem.eql(u8, scheme, "http")) return null;
    const rest = repo[scheme_end + 3 ..];
    const slash = std.mem.findScalar(u8, rest, '/') orelse rest.len;
    const authority = rest[0..slash];
    if (authority.len == 0) return null;
    return try std.fmt.allocPrint(gpa, "{s}://{s}", .{ scheme, authority });
}

test "token origin is only the repo host" {
    const gpa = std.testing.allocator;
    const a = (try originOf(gpa, "https://twig.example:8443/team/app.git")).?;
    defer gpa.free(a);
    try std.testing.expectEqualStrings("https://twig.example:8443", a);
    try std.testing.expect((try originOf(gpa, "/srv/repos/app")) == null);
    try std.testing.expect((try originOf(gpa, "git@github.com:me/app.git")) == null);
}

test "remove clone ignores a missing directory" {
    try removeClone(std.testing.io, "/definitely/not/here/any-test");
}
