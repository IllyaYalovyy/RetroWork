//! Checks the evidence a full gate run left and exports it.
//!
//! Usage: `retrowork-evidence --e2e <DIR> --coverage <FILE> [--into <DIR>]`
//!
//! Exit status: 0 when every required file is present and, with `--into`,
//! was copied there; 1 when evidence is missing or a copy failed; 2 for a
//! command-line error. See `retrowork_testkit::evidence` for what is required.

use std::{path::PathBuf, process::ExitCode};

use retrowork_testkit::evidence;

fn main() -> ExitCode {
    let (mut e2e, mut coverage, mut into) = (None, None, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let slot = match arg.as_str() {
            "--e2e" => &mut e2e,
            "--coverage" => &mut coverage,
            "--into" => &mut into,
            other => {
                eprintln!("retrowork-evidence: unknown argument {other}");
                return ExitCode::from(2);
            }
        };
        *slot = args.next().map(PathBuf::from);
    }
    let (Some(e2e), Some(coverage)) = (e2e, coverage) else {
        eprintln!("usage: retrowork-evidence --e2e <DIR> --coverage <FILE> [--into <DIR>]");
        return ExitCode::from(2);
    };
    let files = match evidence::collect(&e2e, &coverage) {
        Ok(files) => files,
        Err(problems) => {
            for problem in problems {
                eprintln!("MISSING evidence: {problem}");
            }
            return ExitCode::FAILURE;
        }
    };
    let Some(into) = into else {
        println!(
            "retrowork-evidence: {} files present; no --into, nothing copied",
            files.len()
        );
        return ExitCode::SUCCESS;
    };
    match evidence::export(&files, &into) {
        Ok(()) => {
            println!(
                "retrowork-evidence: {} files copied to {}",
                files.len(),
                into.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "retrowork-evidence: cannot copy to {}: {error}",
                into.display()
            );
            ExitCode::FAILURE
        }
    }
}
