const std = @import("std");

const bearssl_sources: []const []const u8 = blk: {
    @setEvalBranchQuota(20_000);
    var list: []const []const u8 = &.{};
    var lines = std.mem.splitScalar(u8, @embedFile("vendor/bearssl-sources.txt"), '\n');
    while (lines.next()) |line| {
        const name = std.mem.trim(u8, line, " \r");
        if (name.len != 0) list = list ++ &[_][]const u8{name};
    }
    break :blk list;
};

const sqlite_flags: []const []const u8 = &.{
    "-fno-sanitize=undefined",
    "-DSQLITE_THREADSAFE=1",
    "-DSQLITE_OMIT_LOAD_EXTENSION",
    "-DSQLITE_DQS=0",
    "-DSQLITE_DEFAULT_FOREIGN_KEYS=1",
    "-DSQLITE_DEFAULT_MEMSTATUS=0",
};

/// Adds the vendored C libraries (SQLite and BearSSL) and the BearSSL shim.
fn addVendoredC(b: *std.Build, module: *std.Build.Module) void {
    module.link_libc = true;
    module.addIncludePath(b.path("vendor/src"));
    module.addIncludePath(b.path("vendor/bearssl-0.6/inc"));
    module.addIncludePath(b.path("vendor/bearssl-0.6/src"));
    module.addCSourceFile(.{
        .file = b.path("vendor/src/sqlite3.c"),
        .flags = sqlite_flags,
    });
    module.addCSourceFiles(.{
        .root = b.path("vendor/bearssl-0.6/src"),
        .files = bearssl_sources,
        .flags = &.{"-fno-sanitize=undefined"},
    });
    module.addCSourceFile(.{
        .file = b.path("vendor/src/bearssl_shim.c"),
        .flags = &.{"-fno-sanitize=undefined"},
    });
}

pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const optimize = b.standardOptimizeOption(.{});
    const root_module = b.createModule(.{
        .root_source_file = b.path("src/main.zig"),
        .target = target,
        .optimize = optimize,
        .link_libc = true,
    });
    addVendoredC(b, root_module);

    const bearssl_c = b.addTranslateC(.{
        .root_source_file = b.path("vendor/src/bearssl_all.h"),
        .target = target,
        .optimize = optimize,
        .link_libc = true,
    });
    bearssl_c.addIncludePath(b.path("vendor/bearssl-0.6/inc"));
    bearssl_c.addIncludePath(b.path("vendor/bearssl-0.6/src"));
    root_module.addImport("bearssl", bearssl_c.createModule());

    const exe = b.addExecutable(.{
        .name = "any",
        .root_module = root_module,
    });
    b.installArtifact(exe);

    const run_step = b.step("run", "Run any");
    const run_cmd = b.addRunArtifact(exe);
    run_cmd.step.dependOn(b.getInstallStep());
    run_cmd.addPassthruArgs();
    run_step.dependOn(&run_cmd.step);

    const exe_tests = b.addTest(.{
        .root_module = root_module,
    });
    const run_tests = b.addRunArtifact(exe_tests);
    const test_step = b.step("test", "Run all tests");
    test_step.dependOn(&run_tests.step);
}
