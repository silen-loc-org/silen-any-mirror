use std::error::Error;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;

fn main() -> Result<(), Box<dyn Error>> {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let root = manifest_dir.join("vendor").join("bearssl-0.6");
    let include = root.join("inc");
    let src_root = root.join("src");
    let include_src = src_root.clone();
    let object_dir = out_dir.join("obj");
    std::fs::create_dir_all(&object_dir)?;

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let ar = std::env::var("AR").unwrap_or_else(|_| "ar".to_owned());

    let mut objects = Vec::new();
    let mut sources = Vec::new();
    walk(&src_root, &mut sources)?;
    sources.sort();

    for source in &sources {
        let rel = source.strip_prefix(&src_root)?;
        let name = rel.to_string_lossy().replace('/', "_");
        let stem = name.trim_end_matches(".c");
        let object = object_dir.join(format!("{stem}.o"));
        run(Command::new(&cc)
            .arg("-O2")
            .arg("-fPIC")
            .arg("-c")
            .arg("-I")
            .arg(&include)
            .arg("-I")
            .arg(&include_src)
            .arg(source)
            .arg("-o")
            .arg(&object))?;
        objects.push(object);
    }

    // Compile a small shim exposing BearSSL's inline helpers as real symbols.
    let shim_src = manifest_dir.join("src").join("shim.c");
    let shim_obj = object_dir.join("shim.o");
    run(Command::new(&cc)
        .arg("-O2")
        .arg("-fPIC")
        .arg("-c")
        .arg("-I")
        .arg(&include)
        .arg("-I")
        .arg(&include_src)
        .arg(&shim_src)
        .arg("-o")
        .arg(&shim_obj))?;
    objects.push(shim_obj);

    let archive = out_dir.join("libbearssl.a");
    let mut args = vec!["crs".to_owned(), archive.to_string_lossy().into_owned()];
    for object in &objects {
        args.push(object.to_string_lossy().into_owned());
    }
    let mut command = Command::new(&ar);
    for arg in &args {
        command.arg(arg);
    }
    run(&mut command)?;

    directive(&format!(
        "cargo:rustc-link-search=native={}",
        out_dir.display()
    ))?;
    directive("cargo:rustc-link-lib=static=bearssl")?;
    for source in &sources {
        directive(&format!("cargo:rerun-if-changed={}", source.display()))?;
    }
    directive(&format!("cargo:rerun-if-changed={}", include.display()))?;
    Ok(())
}

fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("c") {
            out.push(path);
        }
    }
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
