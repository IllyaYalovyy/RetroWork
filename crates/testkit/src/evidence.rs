//! The evidence of a full gate run that reviewers inspect: which files it
//! must hold, and copying them out of the reusable `target` directory.
//!
//! The native report names what each scenario saved. For each scenario in
//! [`SUBJECTS`], the scenario must have passed, the checkpoints reviewers
//! inspect must be among those named, and every named checkpoint screenshot
//! must exist with its state snapshot and event trace. A scenario that
//! restarts the application names its checkpoints with the instance first,
//! such as `second-01-restored.png`. Its dropped-input negative control must
//! have been detected and have saved its `after` checkpoint, whose number
//! depends on the screenshots taken before it. The line-coverage summary must
//! exist. Other screenshots and records a scenario names, such as the system
//! file chooser's screenshot, the whole run's event trace and the state file
//! each instance left, are copied when they exist.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::Value;

/// A scenario whose evidence is exported, with its negative control.
pub struct Subject {
    pub scenario: &'static str,
    /// Its negative control with dropped keyboard or pointer input.
    pub control: &'static str,
    /// The checkpoints that reviewers inspect, without their number.
    pub checkpoints: &'static [&'static str],
    /// Starts the names of its exported files.
    pub prefix: &'static str,
}

/// The scenarios whose evidence is exported.
pub const SUBJECTS: &[Subject] = &[
    Subject {
        scenario: "rust-analyzer-diagnostics-and-navigation",
        control: "dropped-keyboard-navigating-rust",
        checkpoints: &[
            "diagnostic-underlined",
            "problem-listed",
            "problem-opened",
            "definition-opened",
            "unseen-result-refused",
            "references-listed",
            "outdated-result-refused",
            "symbol-opened",
            "final",
        ],
        prefix: "rust-navigation",
    },
    Subject {
        scenario: "rust-analyzer-assistance",
        control: "dropped-keyboard-assisting-rust",
        checkpoints: &[
            "documentation-shown",
            "signature-shown",
            "rename-applied",
            "rename-undone",
            "code-actions-listed",
            "code-action-applied",
            "typing-asks-nothing",
            "completions-listed",
            "completion-applied",
            "final",
        ],
        prefix: "rust-assistance",
    },
    Subject {
        scenario: "file-finder-search-and-open",
        control: "dropped-keyboard-finding-files",
        checkpoints: &[
            "duplicate-names-by-project",
            "opened-by-enter",
            "generated-included",
            "opened-by-menu",
            "shared-documents-and-refresh",
            "final",
        ],
        prefix: "file-finder",
    },
    Subject {
        scenario: "cargo-configuration-and-test-results",
        control: "dropped-pointer-configuring-cargo",
        checkpoints: &[
            "configurations",
            "test-failed",
            "failure-opened",
            "failed-test-rerun",
            "configured",
            "run-menu-choices",
            "configured-tests-passed",
            "run-configuration",
            "arguments-reached-program",
            "renamed-duplicated-deleted",
            "test-run-stopped",
            "final",
        ],
        prefix: "cargo-tests",
    },
    Subject {
        scenario: "configurations-dialog-controls",
        control: "dropped-keyboard-configuring-builds",
        checkpoints: &[
            "dialog-open",
            "build-configurations-managed",
            "build-configuration-edited",
            "run-configuration-edited",
            "machine-environment-reached-program",
            "deletion-refused",
            "final",
        ],
        prefix: "configurations-dialog",
    },
    Subject {
        scenario: "rust-analysis-follows-build-configuration",
        control: "dropped-pointer-reconfiguring-rust",
        checkpoints: &[
            "reconfigured-for-release",
            "reconfigured-for-debug",
            "final",
        ],
        prefix: "rust-configuration",
    },
    Subject {
        scenario: "settings-precedence-and-live-reload",
        control: "dropped-typing-editing-settings",
        checkpoints: &[
            "settings-listed",
            "settings-filtered",
            "user-value-applied",
            "project-value-applied",
            "find-file-limited",
            "invalid-file-rejected",
            "restart-pending",
            "active-project-followed",
            "final",
        ],
        prefix: "settings",
    },
    Subject {
        scenario: "editor-and-appearance-settings",
        control: "dropped-keyboard-indenting-and-theming",
        checkpoints: &[
            "settings-listed",
            "default-indentation",
            "light-syntax-and-diagnostics",
            "dark-syntax-and-diagnostics",
            "dark-settings",
            "editorconfig-indentation",
            "rustfmt-indentation",
            "system-theme",
            "invalid-theme-refused",
            "final",
        ],
        prefix: "appearance",
    },
    Subject {
        scenario: "find-replace-and-go-to-line",
        control: "dropped-keyboard-finding-and-replacing",
        checkpoints: &[
            "found-text",
            "regular-expression-found",
            "invalid-expression-reported",
            "replaced-all",
            "go-to-line-refused",
            "final",
        ],
        prefix: "find-replace",
    },
    Subject {
        scenario: "line-editing-and-brackets",
        control: "dropped-keyboard-editing-lines",
        checkpoints: &[
            "indented-and-commented",
            "lines-moved",
            "lines-duplicated-and-deleted",
            "brackets-matched",
            "comment-refused-without-token",
            "final",
        ],
        prefix: "line-editing",
    },
    Subject {
        scenario: "dock-layout-controls",
        control: "dropped-pointer-resizing-docks",
        checkpoints: &[
            "docks-at-default-size",
            "docks-resized",
            "last-bottom-tab-reached",
            "docks-at-their-limits",
            "left-dock-hidden",
            "both-docks-hidden",
            "layout-reset",
            "final",
        ],
        prefix: "docks",
    },
    Subject {
        scenario: "session-restore-across-restart",
        control: "dropped-pointer-reopening-a-recent-project",
        checkpoints: &[
            "before-exit",
            "restored",
            "recent-projects",
            "empty-start",
            "recent-project-in-empty-start",
        ],
        prefix: "session-restore",
    },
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

    for subject in SUBJECTS {
        collect_subject(&report, e2e, subject, &mut files, &mut problems);
    }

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

/// Requires the evidence of `subject` and adds its files to `files`.
fn collect_subject(
    report: &Value,
    e2e: &Path,
    subject: &Subject,
    files: &mut Vec<Export>,
    problems: &mut Vec<String>,
) {
    let Subject {
        scenario: name,
        control: control_name,
        checkpoints,
        prefix,
    } = subject;
    let scenario = named(&report["scenarios"], name);
    if scenario.and_then(|entry| entry["status"].as_str()) != Some("passed") {
        problems.push(format!("the report does not show {name} passed"));
    }
    let evidence: Vec<&str> = (scenario.and_then(|entry| entry["evidence"].as_array()))
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let folder = e2e.join(name);
    for wanted in *checkpoints {
        let listed = evidence
            .iter()
            .any(|name| checkpoint(name).is_some_and(|(_, checkpoint)| checkpoint == *wanted));
        if !listed {
            problems.push(format!(
                "the report names no `{wanted}` checkpoint of {name}"
            ));
        }
    }
    for file in &evidence {
        if let Some((stem, _)) = checkpoint(file) {
            require_parts(&folder, stem, &format!("{prefix}-"), files, problems);
        } else if (file.ends_with(".png") || file.ends_with(".json"))
            && !is_checkpoint_part(file)
            && folder.join(file).is_file()
        {
            files.push(Export {
                source: folder.join(file),
                name: format!("{prefix}-{file}"),
            });
        }
    }

    let control = named(&report["negative_controls"], control_name);
    if control.and_then(|entry| entry["detected"].as_bool()) != Some(true) {
        problems.push(format!("the report does not show {control_name} detected"));
    }
    let control_folder = e2e.join("negative-controls").join(control_name);
    match after_checkpoint(&control_folder) {
        Some(stem) => require_parts(
            &control_folder,
            &stem,
            &format!("{prefix}-negative-control-"),
            files,
            problems,
        ),
        None => problems.push(format!("missing {}/NN-after.png", control_folder.display())),
    }
}

/// The stem, such as `02-after`, of the screenshot a negative control saved
/// after its scenario failed. A system chooser screenshot taken earlier
/// moves its number.
fn after_checkpoint(folder: &Path) -> Option<String> {
    (fs::read_dir(folder).ok()?.flatten())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| checkpoint(name).is_some_and(|(_, checkpoint)| checkpoint == "after"))
        .min()
        .map(|name| name.trim_end_matches(".png").to_owned())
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

/// For a checkpoint screenshot such as `07-references-listed.png`, or
/// `second-01-restored.png` from a named instance, its stem and its name
/// without the instance and the number.
fn checkpoint(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_suffix(".png")?;
    let mut rest = stem;
    loop {
        let (segment, after) = rest.split_once('-')?;
        if segment.len() == 2 && segment.bytes().all(|byte| byte.is_ascii_digit()) {
            return (!after.is_empty()).then_some((stem, after));
        }
        rest = after;
    }
}

/// Whether `name` is the snapshot or trace of a checkpoint, which is
/// exported with its screenshot.
fn is_checkpoint_part(name: &str) -> bool {
    PARTS[1..].iter().any(|part| {
        (name.strip_suffix(part))
            .and_then(|stem| stem.strip_suffix('.'))
            .is_some_and(|stem| checkpoint(&format!("{stem}.png")).is_some())
    })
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
        let (mut scenarios, mut controls) = (Vec::new(), Vec::new());
        for subject in SUBJECTS {
            let folder = e2e.join(subject.scenario);
            let control = e2e.join("negative-controls").join(subject.control);
            fs::create_dir_all(&folder).unwrap();
            fs::create_dir_all(&control).unwrap();
            let mut evidence = vec![
                "app.trace.json".to_owned(),
                "system-picker-20.png".to_owned(),
            ];
            for (index, checkpoint) in subject.checkpoints.iter().enumerate() {
                let stem = format!("{:02}-{checkpoint}", index + 2);
                for part in PARTS {
                    fs::write(folder.join(format!("{stem}.{part}")), "x").unwrap();
                }
                evidence.push(format!("{stem}.png"));
            }
            fs::write(folder.join("system-picker-20.png"), "x").unwrap();
            for part in PARTS {
                fs::write(control.join(format!("01-after.{part}")), "x").unwrap();
            }
            scenarios.push(serde_json::json!({
                "name": subject.scenario, "status": "passed", "evidence": evidence,
            }));
            controls.push(serde_json::json!({ "name": subject.control, "detected": true }));
        }
        let report = serde_json::json!({
            "scenarios": scenarios,
            "negative_controls": controls,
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

    /// The files one subject exports: its checkpoints of 3 parts, the
    /// chooser screenshot and the control's 3 parts.
    fn exported_by(subject: &Subject) -> usize {
        subject.checkpoints.len() * 3 + 1 + 3
    }

    #[test]
    fn a_complete_bundle_is_exported_as_flat_uniquely_named_files() {
        let directory = bundle();
        let files = check(&directory).unwrap();
        // The report, the subjects' files and the coverage summary.
        let subjects: usize = SUBJECTS.iter().map(exported_by).sum();
        assert_eq!(files.len(), 1 + subjects + 1);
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
            "rust-navigation-negative-control-01-after.snapshot.json",
            "rust-assistance-03-signature-shown.png",
            "rust-assistance-06-code-actions-listed.trace.json",
            "rust-assistance-negative-control-01-after.png",
            "cargo-tests-negative-control-01-after.png",
            "cargo-tests-05-failed-test-rerun.png",
        ] {
            assert!(names.contains(&name.to_owned()), "{name} in {names:?}");
        }
    }

    /// The session subject, whose checkpoints carry an instance name.
    fn session() -> &'static Subject {
        SUBJECTS
            .iter()
            .find(|subject| subject.scenario == "session-restore-across-restart")
            .unwrap()
    }

    /// Renames the session checkpoints as a restarting scenario names them,
    /// listing each part and the instances' state files, as its report does.
    fn tag_session_checkpoints(directory: &tempfile::TempDir) {
        let subject = session();
        let folder = directory.path().join("e2e").join(subject.scenario);
        let mut evidence = vec![
            "first.state.json".to_owned(),
            "second.exit-report.json".to_owned(),
        ];
        fs::write(folder.join("first.state.json"), "x").unwrap();
        fs::write(folder.join("second.exit-report.json"), "x").unwrap();
        for (index, checkpoint) in subject.checkpoints.iter().enumerate() {
            let stem = format!("{:02}-{checkpoint}", index + 2);
            let tagged = format!("second-{stem}");
            for part in PARTS {
                fs::rename(
                    folder.join(format!("{stem}.{part}")),
                    folder.join(format!("{tagged}.{part}")),
                )
                .unwrap();
                evidence.push(format!("{tagged}.{part}"));
            }
        }
        let path = directory.path().join("e2e/report.json");
        let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let entry = (report["scenarios"].as_array_mut().unwrap().iter_mut())
            .find(|entry| entry["name"] == subject.scenario)
            .unwrap();
        entry["evidence"] = serde_json::json!(evidence);
        fs::write(&path, report.to_string()).unwrap();
    }

    #[test]
    fn checkpoints_of_a_named_instance_are_exported_once_with_their_state_files() {
        let directory = bundle();
        tag_session_checkpoints(&directory);
        let files = check(&directory).unwrap();
        let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "names are unique: {names:?}");
        for name in [
            "session-restore-second-03-restored.png",
            "session-restore-second-03-restored.snapshot.json",
            "session-restore-second-06-recent-project-in-empty-start.trace.json",
            "session-restore-first.state.json",
            "session-restore-second.exit-report.json",
            "session-restore-negative-control-01-after.png",
        ] {
            assert!(names.contains(&name), "{name} in {names:?}");
        }
        let subject = session();
        let session_files = names
            .iter()
            .filter(|name| name.starts_with("session-restore-"))
            .count();
        assert_eq!(session_files, subject.checkpoints.len() * 3 + 2 + 3);

        for missing in [
            "second-02-before-exit.png",
            "second-04-recent-projects.snapshot.json",
            "second-05-empty-start.trace.json",
        ] {
            let directory = bundle();
            tag_session_checkpoints(&directory);
            let folder = directory.path().join("e2e").join(subject.scenario);
            fs::remove_file(folder.join(missing)).unwrap();
            let problems = check(&directory).unwrap_err();
            assert!(
                problems.iter().any(|problem| problem.ends_with(missing)),
                "{missing}: {problems:?}"
            );
        }
    }

    #[test]
    fn checkpoint_names_need_a_two_digit_number_and_a_name() {
        assert_eq!(
            checkpoint("07-references-listed.png"),
            Some(("07-references-listed", "references-listed"))
        );
        assert_eq!(
            checkpoint("redirect-edit-01-draft.png"),
            Some(("redirect-edit-01-draft", "draft"))
        );
        for name in [
            "system-picker-20.png",
            "first-system-picker-21.png",
            "01-.png",
            "07-final.trace.json",
        ] {
            assert_eq!(checkpoint(name), None, "{name}");
        }
        assert!(is_checkpoint_part("second-01-restored.snapshot.json"));
        assert!(!is_checkpoint_part("second.snapshot.json"));
        assert!(!is_checkpoint_part("first.state.json"));
    }

    #[test]
    fn a_control_screenshot_numbered_after_a_chooser_screenshot_is_found() {
        let directory = bundle();
        let control = (directory.path().join("e2e/negative-controls")).join(SUBJECTS[0].control);
        fs::write(control.join("system-picker-21.png"), "x").unwrap();
        for part in PARTS {
            fs::rename(
                control.join(format!("01-after.{part}")),
                control.join(format!("02-after.{part}")),
            )
            .unwrap();
        }
        let names: Vec<String> = check(&directory)
            .unwrap()
            .into_iter()
            .map(|file| file.name)
            .collect();
        assert!(
            names.contains(&"rust-navigation-negative-control-02-after.trace.json".to_owned()),
            "{names:?}"
        );
    }

    #[test]
    fn one_missing_checkpoint_file_fails_although_others_of_its_kind_remain() {
        let navigation = &SUBJECTS[0];
        let scenario =
            |directory: &tempfile::TempDir| directory.path().join("e2e").join(navigation.scenario);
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
        let assistance = &SUBJECTS[1];
        let directory = bundle();
        let folder = directory.path().join("e2e").join(assistance.scenario);
        fs::remove_file(folder.join("09-completions-listed.snapshot.json")).unwrap();
        assert!(check(&directory).unwrap_err()[0].ends_with("09-completions-listed.snapshot.json"));
        for subject in SUBJECTS {
            let directory = bundle();
            let control = (directory.path().join("e2e/negative-controls")).join(subject.control);
            fs::remove_file(control.join("01-after.trace.json")).unwrap();
            assert!(check(&directory).unwrap_err()[0].ends_with("01-after.trace.json"));
            fs::remove_file(control.join("01-after.png")).unwrap();
            assert!(check(&directory).unwrap_err()[0].ends_with("NN-after.png"));
        }
        // The chooser screenshot has no snapshot or trace and is optional.
        let directory = bundle();
        fs::remove_file(scenario(&directory).join("system-picker-20.png")).unwrap();
        let subjects: usize = SUBJECTS.iter().map(exported_by).sum();
        assert_eq!(check(&directory).unwrap().len(), 1 + subjects - 1 + 1);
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
                "the report names no `references-listed` checkpoint of {}",
                SUBJECTS[0].scenario
            )]
        );
        for (index, subject) in SUBJECTS.iter().enumerate() {
            let problems =
                rewrite(&|report| report["scenarios"][index]["status"] = "failed".into());
            assert_eq!(
                problems,
                [format!(
                    "the report does not show {} passed",
                    subject.scenario
                )]
            );
            let problems =
                rewrite(&|report| report["negative_controls"][index]["detected"] = false.into());
            assert_eq!(
                problems,
                [format!(
                    "the report does not show {} detected",
                    subject.control
                )]
            );
        }

        let directory = bundle();
        fs::remove_file(directory.path().join("e2e/report.json")).unwrap();
        assert!(check(&directory).unwrap_err()[0].contains("report.json"));
    }
}
