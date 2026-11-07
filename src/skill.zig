//! The skill payload and its Markdown helpers.
const std = @import("std");
const build_options = @import("build_options");

/// Directory name and file name of the installed skill.
pub const name = "silen-infra";
pub const file_name = "SKILL.md";

/// The full skill, including YAML frontmatter, embedded at build time.
pub const full: []const u8 = build_options.skill;

/// Marker wrapped around an appended copy. It makes repeated runs idempotent
/// even when the skill was appended to a file that already had content.
pub const marker = "<!-- any:skill silen-infra -->";
pub const end_marker = "<!-- /any:skill silen-infra -->";

/// The Markdown body without the YAML frontmatter.
pub fn body() []const u8 {
    if (!std.mem.startsWith(u8, full, "---\n")) return full;
    const rest = full[4..];
    const end = std.mem.indexOf(u8, rest, "\n---\n") orelse return full;
    return std.mem.trimStart(u8, rest[end + 5 ..], "\n");
}

/// Whether `text` already contains this skill, either as the whole file or as
/// a section appended by a previous run.
pub fn contains(text: []const u8) bool {
    return std.mem.indexOf(u8, text, marker) != null or
        std.mem.indexOf(u8, text, full) != null;
}

/// Builds the content used when the target already exists and should not be
/// replaced: keep the existing text, then append the skill body under a marker.
pub fn appended(allocator: std.mem.Allocator, existing: []const u8) ![]u8 {
    return std.fmt.allocPrint(allocator, "{s}\n\n{s}\n{s}\n{s}\n", .{
        std.mem.trimEnd(u8, existing, "\n"),
        marker,
        body(),
        end_marker,
    });
}

test "body strips frontmatter" {
    try std.testing.expect(std.mem.startsWith(u8, body(), "# silen infra"));
    try std.testing.expect(std.mem.indexOf(u8, body(), "name: silen-infra") == null);
}

test "full skill is detected" {
    try std.testing.expect(contains(full));
    try std.testing.expect(!contains("# some other skill\n"));
}

test "appending keeps existing text and adds a marker" {
    const text = try appended(std.testing.allocator, "# Project notes\n");
    defer std.testing.allocator.free(text);
    try std.testing.expect(std.mem.startsWith(u8, text, "# Project notes\n"));
    try std.testing.expect(std.mem.indexOf(u8, text, marker) != null);
    try std.testing.expect(std.mem.indexOf(u8, text, "# silen infra") != null);
    try std.testing.expect(contains(text));
}
