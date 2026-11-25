//! Checks the evidence a full gate run left and exports it for review.
//!
//! Usage: `retrowork-evidence --e2e <DIR> --coverage <FILE> [--into <DIR>]`
//!
//! Exit status: 0 when every required file is present, the export is within
//! its budget and, with `--into`, was copied there; 1 when evidence is
//! missing, the export is over its budget or a copy failed; 2 for a
//! command-line error. See `retrowork_testkit::evidence` for what is required
//! and exported.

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
    let files = match evidence::collect(&e2e, &coverage, evidence::UNDER_REVIEW) {
        Ok(files) => files,
        Err(problems) => {
            for problem in problems {
                eprintln!("MISSING evidence: {problem}");
            }
            return ExitCode::FAILURE;
        }
    };
    let plan = match evidence::export(files, into.as_deref()) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("retrowork-evidence: {error}");
            return ExitCode::FAILURE;
        }
    };
    for (name, kept) in &plan.duplicates {
        println!("retrowork-evidence: {name} has the same bytes as {kept}; stored once as {kept}");
    }
    let size = format!(
        "{} files, {}",
        plan.files.len(),
        evidence::mebibytes(plan.bytes())
    );
    match into {
        Some(into) => println!("retrowork-evidence: {size} copied to {}", into.display()),
        None => println!("retrowork-evidence: {size} to export; no --into, nothing copied"),
    }
    ExitCode::SUCCESS
}
