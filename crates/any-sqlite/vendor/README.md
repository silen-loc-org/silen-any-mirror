# Vendored SQLite

- Version: 3.54.1 (`sqlite-amalgamation-3540100.zip` from https://www.sqlite.org/2026/)
- Files: `sqlite3.c`, `sqlite3.h` (unmodified amalgamation)
- License: public domain (https://www.sqlite.org/copyright.html)
- Built by `../build.rs` with the system `cc` and `ar`. No other C code is vendored.
- To upgrade: replace both files with the new amalgamation and update this version line.
