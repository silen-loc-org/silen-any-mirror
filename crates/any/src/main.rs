#![forbid(unsafe_code)]

pub mod cli;
pub mod commands;
pub mod tui;

use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out = io::stdout().lock();
    match commands::execute(&args, &mut out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            writeln!(io::stderr().lock(), "any: {err}").ok();
            ExitCode::FAILURE
        }
    }
}
