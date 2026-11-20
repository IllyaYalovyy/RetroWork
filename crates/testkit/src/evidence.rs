//! The evidence of a full gate run that reviewers inspect: which files it
//! must hold, and copying them out of the reusable `target` directory.
//!
//! The native report names what each scenario saved. For the Rust
//! diagnostics and navigation scenario, the scenario must have passed, the
//! checkpoints reviewers inspect must be among those named, and every named
//! checkpoint screenshot must exist with its state snapshot and event trace.
//! Its dropped-keyboard negative control must have been detected and have
//! saved its `01-after` checkpoint. The line-coverage summary must exist.
//! Other screenshots and records the scenario names, such as the system file
//! chooser's screenshot and the whole run's event trace, are copied when
//! they exist.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::Value;

/// The scenario whose evidence is exported.
pub const SCENARIO: &str = "rust-analyzer-diagnostics-and-navigation";

/// Its negative control with dropped keyboard input.
pub const CONTROL: &str = "dropped-keyboard-navigating-rust";

/// The scenario's checkpoints that reviewers inspect, without their number.
pub const CHECKPOINTS: &[&str] = &[
    "diagnostic-underlined",
    "problem-listed",
    "problem-opened",
    "definition-opened",
    "unseen-result-refused",
    "references-listed",
    "outdated-result-refused",
    "symbol-opened",
    "final",
];

/// The parts of a checkpoint, by the suffix after its name.
const PARTS: [&str; 3] = ["png", "snapshot.json", "trace.json"];

/// One file to export, and the name it gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub source: PathBuf,
    pub name: String,
}

/// The files to export from the end-to-end evidence in `e2e` and the
/// coverage summary at `coverage`, or every problem found with them.
pub fn collect(e2e: &Path, coverage: &Path) -> Result<Vec<Export>, Vec<String>> {
    let mut problems = Vec::new();
    let mut files = Vec::new();
    let report_path = e2e.join("report.json");
    let report: Value = match fs::read(&report_path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
    {
        Ok(report) => report,
        Err(error) => return Err(vec![format!("{}: {error}", report_path.display())]),
    };
    files.push(Export {
        source: report_path,
        name: "e2e-report.json".into(),
    });

    let scenario = named(&report["scenarios"], SCENARIO);
    if scenario.and_then(|entry| entry["status"].as_str()) != Some("passed") {
        problems.push(format!("the report does not show {SCENARIO} passed"));
    }
    let evidence: Vec<&str> = (scenario.and_then(|entry| entry["evidence"].as_array()))
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let folder = e2e.join(SCENARIO);
    for wanted in CHECKPOINTS {
        let listed = evidence
            .iter()
            .any(|name| checkpoint(name).is_some_and(|(_, checkpoint)| checkpoint == *wanted));
        if !listed {
            problems.push(format!(
                "the report names no `{wanted}` checkpoint of {SCENARIO}"
            ));
        }
    }
    for name in &evidence {
        if let Some((stem, _)) = checkpoint(name) {
            require_parts(&folder, stem, "rust-navigation-", &mut files, &mut problems);
        } else if (name.ends_with(".png") || name.ends_with(".json")) && folder.join(name).is_file()
        {
            files.push(Export {
                source: folder.join(name),
                name: format!("rust-navigation-{name}"),
            });
        }
    }

    let control = named(&report["negative_controls"], CONTROL);
    if control.and_then(|entry| entry["detected"].as_bool()) != Some(true) {
        problems.push(format!("the report does not show {CONTROL} detected"));
    }
    let control_folder = e2e.join("negative-controls").join(CONTROL);
    let prefix = "rust-navigation-dropped-keyboard-";
    require_parts(
        &control_folder,
        "01-after",
        prefix,
        &mut files,
        &mut problems,
    );

    if coverage.is_file() {
        files.push(Export {
            source: coverage.to_path_buf(),
            name: "coverage-summary.txt".into(),
        });
    } else {
        problems.push(format!("missing {}", coverage.display()));
    }
    if problems.is_empty() {
        Ok(files)
    } else {
        Err(problems)
    }
}

/// Copies `files` into `folder` as regular files with their export names.
pub fn export(files: &[Export], folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    for file in files {
        fs::copy(&file.source, folder.join(&file.name))?;
    }
    Ok(())
}

/// The entry of `entries` with `name`.
fn named<'a>(entries: &'a Value, name: &str) -> Option<&'a Value> {
    (entries.as_array()?.iter()).find(|entry| entry["name"].as_str() == Some(name))
}

/// For a checkpoint screenshot such as `07-references-listed.png`, its stem
/// and its name without the number.
fn checkpoint(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_suffix(".png")?;
    let (number, checkpoint) = stem.split_once('-')?;
    (number.len() == 2 && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some((stem, checkpoint))
}

/// Requires the screenshot, snapshot and trace of checkpoint `stem` in
/// `folder`, to be exported with `prefix`.
fn require_parts(
    folder: &Path,
    stem: &str,
    prefix: &str,
    files: &mut Vec<Export>,
    problems: &mut Vec<String>,
) {
    for part in PARTS {
        let source = folder.join(format!("{stem}.{part}"));
        if source.is_file() {
            files.push(Export {
                name: format!("{prefix}{stem}.{part}"),
                source,
            });
        } else {
            problems.push(format!("missing {}", source.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A complete bundle as a passing gate leaves it.
    fn bundle() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let e2e = directory.path().join("e2e");
        let scenario = e2e.join(SCENARIO);
        let control = e2e.join("negative-controls").join(CONTROL);
        fs::create_dir_all(&scenario).unwrap();
        fs::create_dir_all(&control).unwrap();
        let mut evidence = vec![
            "app.trace.json".to_owned(),
            "system-picker-20.png".to_owned(),
        ];
        for (index, checkpoint) in CHECKPOINTS.iter().enumerate() {
            let stem = format!("{:02}-{checkpoint}", index + 2);
            for part in PARTS {
                fs::write(scenario.join(format!("{stem}.{part}")), "x").unwrap();
            }
            evidence.push(format!("{stem}.png"));
        }
        fs::write(scenario.join("system-picker-20.png"), "x").unwrap();
        for part in PARTS {
            fs::write(control.join(format!("01-after.{part}")), "x").unwrap();
        }
        let report = serde_json::json!({
            "scenarios": [{ "name": SCENARIO, "status": "passed", "evidence": evidence }],
            "negative_controls": [{ "name": CONTROL, "detected": true }],
        });
        fs::write(e2e.join("report.json"), report.to_string()).unwrap();
        fs::write(directory.path().join("summary.txt"), "TOTAL").unwrap();
        directory
    }

    fn check(directory: &tempfile::TempDir) -> Result<Vec<Export>, Vec<String>> {
        collect(
            &directory.path().join("e2e"),
            &directory.path().join("summary.txt"),
        )
    }

    #[test]
    fn a_complete_bundle_is_exported_as_flat_uniquely_named_files() {
        let directory = bundle();
        let files = check(&directory).unwrap();
        // The report, 9 checkpoints of 3 parts, the chooser screenshot, the
        // control's 3 parts and the coverage summary.
        assert_eq!(files.len(), 1 + 27 + 1 + 3 + 1);
        let into = directory.path().join("artifacts");
        export(&files, &into).unwrap();
        let mut names: Vec<String> = (fs::read_dir(&into).unwrap())
            .map(|entry| {
                let entry = entry.unwrap();
                assert!(entry.file_type().unwrap().is_file());
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names.len(), files.len(), "names are unique");
        for name in [
            "e2e-report.json",
            "coverage-summary.txt",
            "rust-navigation-02-diagnostic-underlined.png",
            "rust-navigation-07-references-listed.trace.json",
            "rust-navigation-system-picker-20.png",
            "rust-navigation-dropped-keyboard-01-after.snapshot.json",
        ] {
            assert!(names.contains(&name.to_owned()), "{name} in {names:?}");
        }
    }

    #[test]
    fn one_missing_checkpoint_file_fails_although_others_of_its_kind_remain() {
        let scenario = |directory: &tempfile::TempDir| directory.path().join("e2e").join(SCENARIO);
        for missing in [
            "02-diagnostic-underlined.png",
            "05-definition-opened.snapshot.json",
            "10-final.trace.json",
        ] {
            let directory = bundle();
            fs::remove_file(scenario(&directory).join(missing)).unwrap();
            let problems = check(&directory).unwrap_err();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].ends_with(missing), "{problems:?}");
        }
        let directory = bundle();
        let control = directory.path().join("e2e/negative-controls").join(CONTROL);
        fs::remove_file(control.join("01-after.trace.json")).unwrap();
        assert!(check(&directory).unwrap_err()[0].ends_with("01-after.trace.json"));
        // The chooser screenshot has no snapshot or trace and is optional.
        let directory = bundle();
        fs::remove_file(scenario(&directory).join("system-picker-20.png")).unwrap();
        assert_eq!(check(&directory).unwrap().len(), 1 + 27 + 3 + 1);
    }

    #[test]
    fn the_report_must_name_every_inspected_checkpoint_and_both_outcomes() {
        let rewrite = |change: &dyn Fn(&mut Value)| {
            let directory = bundle();
            let path = directory.path().join("e2e/report.json");
            let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            change(&mut report);
            fs::write(&path, report.to_string()).unwrap();
            check(&directory).unwrap_err()
        };
        let problems = rewrite(&|report| {
            let evidence = report["scenarios"][0]["evidence"].as_array_mut().unwrap();
            evidence.retain(|name| name != "07-references-listed.png");
        });
        assert_eq!(
            problems,
            [format!(
                "the report names no `references-listed` checkpoint of {SCENARIO}"
            )]
        );
        let problems = rewrite(&|report| report["scenarios"][0]["status"] = "failed".into());
        assert_eq!(
            problems,
            [format!("the report does not show {SCENARIO} passed")]
        );
        let problems = rewrite(&|report| report["negative_controls"][0]["detected"] = false.into());
        assert_eq!(
            problems,
            [format!("the report does not show {CONTROL} detected")]
        );

        let directory = bundle();
        fs::remove_file(directory.path().join("e2e/report.json")).unwrap();
        assert!(check(&directory).unwrap_err()[0].contains("report.json"));
    }
}
