//! Runs Cargo and rust-analyzer for one module snapshot.

use std::process::ExitCode;

fn main() -> ExitCode {
    match retrowork_rust::run_module_analysis() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
