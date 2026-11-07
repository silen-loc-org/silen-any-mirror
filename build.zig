const std = @import("std");

const manifest = @embedFile("build.zig.zon");

fn manifestVersion() []const u8 {
    const marker = ".version = \"";
    const start = std.mem.indexOf(u8, manifest, marker) orelse return "0.0.0";
    const rest = manifest[start + marker.len ..];
    const end = std.mem.indexOfScalar(u8, rest, '"') orelse return "0.0.0";
    return rest[0..end];
}

pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const optimize = b.standardOptimizeOption(.{});

    const options = b.addOptions();
    options.addOption([]const u8, "version", manifestVersion());
    options.addOption([]const u8, "skill", @embedFile("skills/silen-infra/SKILL.md"));

    const root_module = b.createModule(.{
        .root_source_file = b.path("src/main.zig"),
        .target = target,
        .optimize = optimize,
    });
    root_module.addOptions("build_options", options);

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
