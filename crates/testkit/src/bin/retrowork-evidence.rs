//! Checks the evidence a full gate run left and exports it for review.
//!
//! Usage: `retrowork-evidence --e2e <DIR> --coverage <FILE> [--changed <PATH>]... [--into <DIR>]`
//!
//! Each `--changed` names a file, relative to the workspace, that differs
//! from main; the native scenarios declared in them are under review. When
//! their whole evidence exceeds the budget, only the last declared checkpoint
//! of each is exported, and the scenarios reduced that way are named.
//!
//! Exit status: 0 when every required file is present, the export is within
//! its budget and, with `--into`, was copied there; 1 when evidence is
//! missing, even the reduced export is over its budget or a copy failed; 2
//! for a command-line error. See `retrowork_testkit::evidence` for what is
//! required and exported.

use std::{path::PathBuf, process::ExitCode};

use retrowork_testkit::evidence::{self, ExportError};

const USAGE: &str =
    "usage: retrowork-evidence --e2e <DIR> --coverage <FILE> [--changed <PATH>]... [--into <DIR>]";

fn main() -> ExitCode {
    let (mut e2e, mut coverage, mut into, mut changed) = (None, None, None, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next();
        match arg.as_str() {
            "--e2e" => e2e = value.map(PathBuf::from),
            "--coverage" => coverage = value.map(PathBuf::from),
            "--into" => into = value.map(PathBuf::from),
            "--changed" => changed.extend(value),
            other => {
                eprintln!("retrowork-evidence: unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(e2e), Some(coverage)) = (e2e, coverage) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let selection = match evidence::collect(&e2e, &coverage, &changed) {
        Ok(selection) => selection,
        Err(problems) => {
            for problem in problems {
                eprintln!("MISSING evidence: {problem}");
            }
            return ExitCode::FAILURE;
        }
    };
    let under_review = selection.under_review.join(", ");
    if under_review.is_empty() {
        println!("retrowork-evidence: no native scenario is under review");
    } else {
        println!("retrowork-evidence: under review: {under_review}");
    }
    let plan = match evidence::export(selection.whole, into.as_deref()) {
        Err(ExportError::OverBudget(message)) if !under_review.is_empty() => {
            println!("retrowork-evidence: the whole scenarios do not fit: {message}");
            println!("retrowork-evidence: exporting only the last checkpoint of {under_review}");
            evidence::export(selection.reduced, into.as_deref())
        }
        other => other,
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("retrowork-evidence: {error}");
            if let ExportError::OverBudget(_) = error {
                eprintln!(
                    "retrowork-evidence: make the screenshots smaller or empty the export \
                     directory; do not raise the budget"
                );
            }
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
