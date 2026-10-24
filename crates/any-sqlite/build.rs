use std::error::Error;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;

const SQLITE_DEFINES: &[&str] = &[
    "-DSQLITE_THREADSAFE=1",
    "-DSQLITE_OMIT_LOAD_EXTENSION",
    "-DSQLITE_DQS=0",
    "-DSQLITE_DEFAULT_FOREIGN_KEYS=1",
    "-DSQLITE_DEFAULT_MEMSTATUS=0",
];

fn main() -> Result<(), Box<dyn Error>> {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let source = manifest_dir.join("vendor").join("sqlite3.c");
    let object = out_dir.join("sqlite3.o");
    let archive = out_dir.join("libsqlite3.a");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let ar = std::env::var("AR").unwrap_or_else(|_| "ar".to_owned());

    run(Command::new(&cc)
        .args(["-O2", "-fPIC", "-c"])
        .args(SQLITE_DEFINES)
        .arg(&source)
        .arg("-o")
        .arg(&object))?;
    run(Command::new(&ar).arg("crs").arg(&archive).arg(&object))?;

    directive(&format!(
        "cargo:rustc-link-search=native={}",
        out_dir.display()
    ))?;
    directive("cargo:rustc-link-lib=static=sqlite3")?;
    directive("cargo:rerun-if-changed=vendor/sqlite3.c")?;
    directive("cargo:rerun-if-changed=build.rs")?;
    Ok(())
}

fn run(command: &mut Command) -> Result<(), Box<dyn Error>> {
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("build step failed: {command:?} ({status})").into())
    }
}

fn directive(line: &str) -> io::Result<()> {
    writeln!(io::stdout().lock(), "{line}")
}
