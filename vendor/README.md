# Vendored C

Two C libraries are vendored, and only these two. `build.zig` compiles both.

## SQLite

- Version: 3.54.1 (`sqlite-amalgamation-3540100.zip` from https://www.sqlite.org/2026/)
- Files: `src/sqlite3.c`, `src/sqlite3.h` (unmodified amalgamation)
- License: public domain (https://www.sqlite.org/copyright.html)
- To upgrade: replace both files with the new amalgamation and update this line.

## BearSSL

- Version: 0.6
- Files: `bearssl-0.6/inc/`, `bearssl-0.6/src/` (unmodified release)
- License: MIT (see `bearssl-0.6/` sources)
- `src/bearssl_shim.c` exposes three BearSSL inline helpers as real symbols.
- `src/bearssl_all.h` is the header that `build.zig` translates for Zig.
- `bearssl-sources.txt` lists the C files that `build.zig` compiles.
- To upgrade: replace the `bearssl-0.6` directory, regenerate
  `bearssl-sources.txt`, and rebuild.

The trust store is the system CA bundle, read at runtime. It is never vendored.
