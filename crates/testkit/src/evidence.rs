//! The evidence of a full gate run: which files it must hold, and which of
//! them are copied out of the reusable `target` directory for review.
//!
//! The native report names what each scenario saved. For each scenario in
//! [`SUBJECTS`], the scenario must have passed, the checkpoints reviewers
//! inspect must be among those named, and every named checkpoint screenshot
//! must exist with its state snapshot and event trace. A scenario that
//! restarts the application names its checkpoints with the instance first,
//! such as `second-01-restored.png`. The line-coverage summary must exist.
//!
//! Only the scenarios in [`UNDER_REVIEW`] have their files exported, together
//! with other screenshots and records they name when those exist, such as the
//! system file chooser's screenshot, the whole run's event trace and the state
//! file each instance left. The report and the coverage summary are always
//! exported. A file with the same bytes as one already exported is not copied
//! again. Files already in the export directory that the export does not
//! overwrite count toward its budget, and an export that would leave the
//! directory over [`MAX_FILES`] or [`MAX_BYTES`] is refused before anything
//! is copied. The export directory may hold only regular files; an export
//! into one holding a directory, a symbolic link or another kind of entry is
//! refused before anything is copied. The list under review may be empty,
//! leaving only the report and the summary.

use std::{
    fmt,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};

use serde_json::Value;

/// A scenario whose evidence is required.
pub struct Subject {
    pub scenario: &'static str,
    /// The checkpoints that reviewers inspect, without their number.
    pub checkpoints: &'static [&'static str],
    /// Starts the names of its exported files.
    pub prefix: &'static str,
}

/// The scenarios whose evidence is required.
pub const SUBJECTS: &[Subject] = &[
    Subject {
        scenario: "rust-analyzer-diagnostics-and-navigation",
        checkpoints: &[
            "diagnostic-underlined",
            "problem-listed",
            "problem-opened",
            "definition-opened",
            "unsaved-reference-opened",
            "references-listed",
            "outdated-result-refused",
            "symbol-opened",
            "navigation-on-the-right",
            "problems-on-the-right",
            "final",
        ],
        prefix: "rust-navigation",
    },
    Subject {
        scenario: "cargo-configuration-and-test-results",
        checkpoints: &[
            "configurations",
            "test-failed",
            "failure-opened",
            "failed-test-rerun",
            "configured",
            "run-menu-choices",
            "configured-tests-passed",
            "argument-input",
            "run-configuration",
            "arguments-reached-program",
            "renamed-duplicated-deleted",
            "test-run-stopped",
            "final",
        ],
        prefix: "cargo-tests",
    },
    Subject {
        scenario: crate::scenarios::DEBUG_RUST,
        checkpoints: &[
            "debug-threads",
            "debug-stack-end",
            "debug-enum",
            "debug-map",
            "debug-variables",
            "debug-watch-error",
            "debug-console",
            "debug-breakpoint-options",
            "debug-stack",
            "debug-watch-refreshed",
            "debug-session-ended",
        ],
        prefix: "debug-rust",
    },
    Subject {
        scenario: crate::scenarios::PROJECT_TEXT_SEARCH,
        checkpoints: &[
            "search-projects-opened",
            "first-search-hit",
            "unsaved-match",
            "jumped-to-match",
            "all-projects",
            "oversized-paste",
            "retained-query",
            "stopped-search",
            "project-closed",
        ],
        prefix: "project-text-search",
    },
    Subject {
        scenario: crate::scenarios::GIT_REVIEW,
        checkpoints: &[
            "grouped-changes",
            "changes-deleted",
            "head-addition",
            "reverted-hunk",
            "append-revealed",
            "base-selection",
            "index-gutter",
            "project-deleted",
            "saved-edit",
            "ordinary-gutter",
            "dock-tab-navigation",
            "staged-hunk",
            "confirm-discard-hunk",
            "commit-hook-failed",
            "commit-created",
            "commit-amended",
        ],
        prefix: "git-review",
    },
    Subject {
        scenario: "session-restore-across-restart",
        checkpoints: &[
            "before-exit",
            "restored",
            "recent-projects",
            "empty-start",
            "recent-project-in-empty-start",
        ],
        prefix: "session-restore",
    },
    Subject {
        scenario: "settings-precedence-and-live-reload",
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
];

/// The installed application, whose evidence a run of its own checks.
pub const INSTALLATION: Subject = Subject {
    scenario: crate::scenarios::INSTALLED_APP,
    checkpoints: &[
        "bundled-plugin-output",
        "installed-modules",
        "about-build",
        "plugin-output",
    ],
    prefix: "installed-application",
};

/// Selects evidence from one scenario after the gate verifies it in full.
pub struct Review<'a> {
    pub scenario: &'a str,
    /// Checkpoint names to export. An empty list exports the whole scenario.
    pub checkpoints: &'a [&'a str],
    /// Require system chooser screenshots and keep them with selected checkpoints.
    pub pickers: bool,
}

/// The scenarios of [`SUBJECTS`] whose evidence is exported for review.
///
/// Each change replaces this list with the scenarios it adds or alters, so the
/// export holds only what reviewers of that change inspect. Evidence of every
/// other subject is still required but stays in the end-to-end directory.
pub const UNDER_REVIEW: &[Review<'_>] = &[];

// The supervisor archives at most 256 files per check and 1 GiB per attempt,
// and an attempt can pass the gate several times. These limits keep each
// export well inside both.

/// The most files one export may hold.
pub const MAX_FILES: usize = 120;

/// The most bytes one export may hold.
pub const MAX_BYTES: u64 = 96 * MIB;

const MIB: u64 = 1024 * 1024;

/// The parts of a checkpoint, by the suffix after its name.
const PARTS: [&str; 3] = ["png", "snapshot.json", "trace.json"];

/// One file to export, and the name it gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub source: PathBuf,
    pub name: String,
}

/// Checks the end-to-end evidence in `e2e` and the coverage summary at
/// `coverage`, and returns the files to export: the report, the files of the
/// scenarios named in `under_review` and the summary. Returns every problem
/// found instead when evidence of any subject is missing or `under_review`
/// names a scenario that is not a subject.
pub fn collect(
    e2e: &Path,
    coverage: &Path,
    under_review: &[Review<'_>],
) -> Result<Vec<Export>, Vec<String>> {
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

    for review in under_review {
        if !SUBJECTS
            .iter()
            .any(|subject| subject.scenario == review.scenario)
        {
            problems.push(format!(
                "{} is under review but is not a subject",
                review.scenario
            ));
        }
    }
    for subject in SUBJECTS {
        let mut subject_files = Vec::new();
        collect_scenario(
            &report,
            e2e,
            subject.scenario,
            subject.checkpoints,
            subject.prefix,
            &mut subject_files,
            &mut problems,
        );
        if let Some(review) = under_review
            .iter()
            .find(|review| review.scenario == subject.scenario)
        {
            let is_picker = |file: &Export| {
                file.name.contains("-system-picker-") && file.name.ends_with(".png")
            };
            if review.pickers && !subject_files.iter().any(is_picker) {
                problems.push(format!(
                    "{} has no system chooser screenshots",
                    subject.scenario
                ));
            }
            if !review.checkpoints.is_empty() {
                let prefixes: Vec<_> = review
                    .checkpoints
                    .iter()
                    .map(|name| format!("-{name}."))
                    .collect();
                for (name, prefix) in review.checkpoints.iter().zip(&prefixes) {
                    if !subject_files.iter().any(|file| file.name.contains(prefix)) {
                        problems.push(format!(
                            "{} has no review evidence for `{name}`",
                            subject.scenario
                        ));
                    }
                }
                subject_files.retain(|file| {
                    prefixes.iter().any(|prefix| file.name.contains(prefix))
                        || (review.pickers && is_picker(file))
                });
            }
            files.append(&mut subject_files);
        }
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

/// Checks the required checkpoints in a run of one scenario.
pub fn check_focused(e2e: &Path, report: &Value, name: &str) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut files = Vec::new();
    let checkpoints = SUBJECTS
        .iter()
        .chain([&INSTALLATION])
        .find(|subject| subject.scenario == name)
        .map_or(&[][..], |subject| subject.checkpoints);
    collect_scenario(
        report,
        e2e,
        name,
        checkpoints,
        name,
        &mut files,
        &mut problems,
    );
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// Requires the named checkpoints and checks every checkpoint the scenario recorded.
fn collect_scenario(
    report: &Value,
    e2e: &Path,
    name: &str,
    checkpoints: &[&str],
    prefix: &str,
    files: &mut Vec<Export>,
    problems: &mut Vec<String>,
) {
    let scenario = named(&report["scenarios"], name);
    if scenario.and_then(|entry| entry["status"].as_str()) != Some("passed") {
        problems.push(format!("the report does not show {name} passed"));
    }
    let evidence: Vec<&str> = (scenario.and_then(|entry| entry["evidence"].as_array()))
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let folder = e2e.join(name);
    if checkpoints.is_empty() && !evidence.iter().any(|file| checkpoint(file).is_some()) {
        problems.push(format!("the report names no checkpoints of {name}"));
    }
    for wanted in checkpoints {
        let listed = evidence
            .iter()
            .any(|name| checkpoint(name).is_some_and(|(_, checkpoint)| checkpoint == *wanted));
        if !listed {
            problems.push(format!(
                "the report names no `{wanted}` checkpoint of {name}"
            ));
        }
    }
    if name == crate::scenarios::EXTERNAL_TERMINAL {
        let screen = "terminal-screen.txt";
        let source = folder.join(screen);
        if evidence.contains(&screen)
            && source
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            files.push(Export {
                source,
                name: format!("{prefix}-{screen}"),
            });
        } else {
            problems.push("the external terminal shell recording is missing".into());
        }
    }
    for file in &evidence {
        if let Some((stem, _)) = checkpoint(file) {
            require_parts(&folder, stem, &format!("{prefix}-"), files, problems);
        } else if (file.ends_with(".png")
            || file.ends_with(".json")
            || file.ends_with(".killed.txt"))
            && !is_checkpoint_part(file)
            && folder.join(file).is_file()
        {
            files.push(Export {
                source: folder.join(file),
                name: format!("{prefix}-{file}"),
            });
        }
    }
}

/// The files an export copies, after duplicates were left out.
#[derive(Debug)]
pub struct Plan {
    /// Each file to copy, with its size in bytes.
    pub files: Vec<(Export, u64)>,
    /// Each file left out as `(name, kept)`: its bytes equal those of the
    /// copied file named `kept`.
    pub duplicates: Vec<(String, String)>,
}

impl Plan {
    /// The total size of the files to copy.
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, size)| size).sum()
    }

    /// Why the plan, together with the `existing` files it leaves in the
    /// export directory, exceeds [`MAX_FILES`] or [`MAX_BYTES`], with the
    /// five largest of them, or `None` within both.
    fn over_budget(&self, existing: &[(String, u64)]) -> Option<String> {
        let planned = (self.files.iter()).map(|(file, size)| (file.name.as_str(), *size));
        let mut all: Vec<(&str, u64)> = planned
            .chain(existing.iter().map(|(name, size)| (name.as_str(), *size)))
            .collect();
        let (count, bytes) = (all.len(), all.iter().map(|(_, size)| size).sum::<u64>());
        if count <= MAX_FILES && bytes <= MAX_BYTES {
            return None;
        }
        all.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        let mut message = format!(
            "{count} files, {bytes} bytes ({}) to export; the limit is \
             {MAX_FILES} files and {MAX_BYTES} bytes ({}).\n",
            mebibytes(bytes),
            mebibytes(MAX_BYTES)
        );
        if !existing.is_empty() {
            let existing_bytes: u64 = existing.iter().map(|(_, size)| size).sum();
            message.push_str(&format!(
                "Already in the export directory: {} of them, {existing_bytes} bytes ({}).\n",
                existing.len(),
                mebibytes(existing_bytes)
            ));
        }
        message.push_str("Largest files:\n");
        for (name, size) in all.into_iter().take(5) {
            message.push_str(&format!("  {} {name}\n", mebibytes(size)));
        }
        message.push_str(
            "Shorten UNDER_REVIEW, the list of scenarios under review in \
             crates/testkit/src/evidence.rs, or reduce screenshot size.",
        );
        Some(message)
    }
}

/// Why an export did not happen.
#[derive(Debug)]
pub enum ExportError {
    /// The files exceed the budget; nothing was copied.
    OverBudget(String),
    /// The export directory holds an entry that is not a regular file;
    /// nothing was copied.
    Destination(String),
    /// A file could not be read or copied.
    Io(io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OverBudget(message) | Self::Destination(message) => {
                write!(formatter, "refused: {message}")
            }
            Self::Io(error) => write!(formatter, "cannot export: {error}"),
        }
    }
}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Leaves out files whose bytes equal an earlier one's, checks the rest
/// against the budget and, with `into`, copies them there as regular files
/// with their export names. A file already in `into` with an export name is
/// replaced by a new file, not written into. Other regular files already in
/// `into` count toward the budget and are left in place. When
/// `into` holds anything but regular files, or the export is over the budget,
/// nothing is copied.
pub fn export(files: Vec<Export>, into: Option<&Path>) -> Result<Plan, ExportError> {
    let plan = plan(files)?;
    let existing = match into {
        Some(folder) => left_in(folder, &plan)?,
        None => Vec::new(),
    };
    if let Some(message) = plan.over_budget(&existing) {
        return Err(ExportError::OverBudget(message));
    }
    if let Some(folder) = into {
        fs::create_dir_all(folder)?;
        for (file, _) in &plan.files {
            let target = folder.join(&file.name);
            // An existing file may be linked under another name, which must
            // keep its bytes and the size the budget counted.
            match fs::remove_file(&target) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
            fs::copy(&file.source, target)?;
        }
    }
    Ok(plan)
}

/// The names and sizes of the regular files in `folder` that `plan` does not
/// overwrite. A missing folder holds none. Refuses a folder holding any other
/// kind of entry, because a directory would hide files from the budget and a
/// symbolic link would redirect a copy outside the folder.
fn left_in(folder: &Path, plan: &Plan) -> Result<Vec<(String, u64)>, ExportError> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut existing = Vec::new();
    for entry in entries {
        let entry = entry?;
        // `file_type` does not follow symbolic links.
        let kind = entry.file_type()?;
        if !kind.is_file() {
            let what = if kind.is_dir() {
                "a directory"
            } else if kind.is_symlink() {
                "a symbolic link"
            } else {
                "not a regular file"
            };
            return Err(ExportError::Destination(format!(
                "{} is {what}; the export directory may hold only regular files",
                entry.path().display()
            )));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !plan.files.iter().any(|(file, _)| file.name == name) {
            existing.push((name, entry.metadata()?.len()));
        }
    }
    Ok(existing)
}

/// `files` with their sizes, without the files whose bytes equal an earlier
/// one's. Only files of equal size are compared, through [`same_bytes`].
fn plan(files: Vec<Export>) -> io::Result<Plan> {
    let mut plan = Plan {
        files: Vec::new(),
        duplicates: Vec::new(),
    };
    'files: for file in files {
        let size = fs::metadata(&file.source)?.len();
        for (kept, kept_size) in &plan.files {
            if *kept_size == size && same_bytes(&kept.source, &file.source)? {
                plan.duplicates.push((file.name, kept.name.clone()));
                continue 'files;
            }
        }
        plan.files.push((file, size));
    }
    Ok(plan)
}

/// How many bytes [`same_bytes`] holds of each file at a time.
const CHUNK: usize = 64 * 1024;

/// Whether the files at `a` and `b` hold the same bytes. Reads both in
/// chunks of [`CHUNK`] bytes and stops at the first difference.
fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let mut a = BufReader::with_capacity(CHUNK, File::open(a)?);
    let mut b = BufReader::with_capacity(CHUNK, File::open(b)?);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let length = left.len().min(right.len());
        if length == 0 {
            return Ok(left.is_empty() && right.is_empty());
        }
        if left[..length] != right[..length] {
            return Ok(false);
        }
        a.consume(length);
        b.consume(length);
    }
}

/// `bytes` in mebibytes with one decimal, such as `1.5 MiB`.
pub fn mebibytes(bytes: u64) -> String {
    let tenths = bytes * 10 / MIB;
    format!("{}.{} MiB", tenths / 10, tenths % 10)
}

/// The entry of `entries` with `name`.
fn named<'a>(entries: &'a Value, name: &str) -> Option<&'a Value> {
    (entries.as_array()?.iter()).find(|entry| entry["name"].as_str() == Some(name))
}

/// For a checkpoint screenshot such as `07-references-listed.png`, or
/// `second-01-restored.png` from a named instance, its stem and its name
/// without the instance and the number. A system chooser capture is never one:
/// the number in its name follows the trace and can have two digits.
fn checkpoint(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_suffix(".png")?;
    if stem.contains("system-picker-") {
        return None;
    }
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
    use crate::scenarios::GIT_REVIEW;

    const NAVIGATION: &str = "rust-analyzer-diagnostics-and-navigation";
    const CARGO: &str = "cargo-configuration-and-test-results";

    fn subject(scenario: &str) -> &'static Subject {
        SUBJECTS
            .iter()
            .find(|subject| subject.scenario == scenario)
            .expect("the fixture includes this scenario")
    }

    /// Writes a file whose bytes, its path, differ from every other file's.
    fn write(path: &Path) {
        fs::write(path, path.to_string_lossy().as_bytes()).unwrap();
    }

    fn write_checkpoint(folder: &Path, stem: &str) {
        fs::create_dir_all(folder).unwrap();
        for part in PARTS {
            write(&folder.join(format!("{stem}.{part}")));
        }
    }

    /// A complete bundle as a passing gate leaves it.
    fn bundle() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let e2e = directory.path().join("e2e");
        let mut scenarios = Vec::new();
        for subject in SUBJECTS {
            let folder = e2e.join(subject.scenario);
            fs::create_dir_all(&folder).unwrap();
            let mut evidence = vec![
                "app.trace.json".to_owned(),
                "system-picker-20.png".to_owned(),
            ];
            for (index, checkpoint) in subject.checkpoints.iter().enumerate() {
                let stem = format!("{:02}-{checkpoint}", index + 2);
                write_checkpoint(&folder, &stem);
                evidence.push(format!("{stem}.png"));
            }
            write(&folder.join("system-picker-20.png"));
            scenarios.push(serde_json::json!({
                "name": subject.scenario, "status": "passed", "evidence": evidence,
            }));
        }
        let report = serde_json::json!({ "scenarios": scenarios });
        fs::write(e2e.join("report.json"), report.to_string()).unwrap();
        fs::write(directory.path().join("summary.txt"), "TOTAL").unwrap();
        directory
    }

    fn navigation_evidence(report: &mut Value) -> &mut Vec<Value> {
        let scenario = report["scenarios"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["name"] == NAVIGATION)
            .unwrap();
        scenario["evidence"].as_array_mut().unwrap()
    }

    /// Every subject's scenario, all under review.
    fn all() -> Vec<&'static str> {
        SUBJECTS.iter().map(|subject| subject.scenario).collect()
    }

    fn check_reviewing(
        directory: &tempfile::TempDir,
        under_review: &[&str],
    ) -> Result<Vec<Export>, Vec<String>> {
        collect(
            &directory.path().join("e2e"),
            &directory.path().join("summary.txt"),
            &under_review
                .iter()
                .map(|scenario| Review {
                    scenario,
                    checkpoints: &[],
                    pickers: false,
                })
                .collect::<Vec<_>>(),
        )
    }

    fn check(directory: &tempfile::TempDir) -> Result<Vec<Export>, Vec<String>> {
        check_reviewing(directory, &all())
    }

    #[test]
    fn focused_checks_require_checkpoints_for_unlisted_scenarios() {
        let directory = tempfile::tempdir().unwrap();
        let e2e = directory.path();
        let scenario = "native-plugin-view";
        let folder = e2e.join(scenario);
        write_checkpoint(&folder, "01-final");
        let mut report = serde_json::json!({
            "scenarios": [{"name": scenario, "status": "passed", "evidence": ["01-final.png"]}],
        });
        check_focused(e2e, &report, scenario).unwrap();
        fs::remove_file(folder.join("01-final.png")).unwrap();
        let error = check_focused(e2e, &report, scenario).unwrap_err();
        assert!(error.contains("01-final.png"), "{error}");
        report["scenarios"][0]["evidence"] = serde_json::json!([]);
        let error = check_focused(e2e, &report, scenario).unwrap_err();
        assert!(error.contains("the report names no checkpoints"), "{error}");
    }

    #[test]
    fn focused_checks_require_the_listed_checkpoints() {
        let directory = bundle();
        let e2e = directory.path().join("e2e");
        let subject = subject(NAVIGATION);
        let report: Value =
            serde_json::from_slice(&fs::read(e2e.join("report.json")).unwrap()).unwrap();
        check_focused(&e2e, &report, subject.scenario).unwrap();
        let snapshot = format!("02-{}.snapshot.json", subject.checkpoints[0]);
        fs::remove_file(e2e.join(subject.scenario).join(&snapshot)).unwrap();
        let error = check_focused(&e2e, &report, subject.scenario).unwrap_err();
        assert!(error.contains(&snapshot), "{error}");
    }

    /// The names of the regular files in `folder`, sorted.
    fn listed(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = (fs::read_dir(folder).unwrap())
            .map(|entry| {
                let entry = entry.unwrap();
                assert!(entry.file_type().unwrap().is_file());
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// The files one subject exports: its checkpoints and the chooser screenshot.
    fn exported_by(subject: &Subject) -> usize {
        subject.checkpoints.len() * 3 + 1
    }

    #[test]
    fn a_bundle_within_budget_is_exported_as_flat_uniquely_named_files() {
        let directory = bundle();
        for (reviewed, expected) in [
            (
                NAVIGATION,
                [
                    "rust-navigation-02-diagnostic-underlined.png",
                    "rust-navigation-07-references-listed.trace.json",
                    "rust-navigation-system-picker-20.png",
                ],
            ),
            (
                CARGO,
                [
                    "cargo-tests-02-configurations.png",
                    "cargo-tests-06-configured.trace.json",
                    "cargo-tests-10-run-configuration.png",
                ],
            ),
        ] {
            let under_review = [reviewed, GIT_REVIEW];
            let files = check_reviewing(&directory, &under_review).unwrap();
            // The report, the reviewed subjects' files and the coverage summary.
            let subjects: usize = under_review.into_iter().map(subject).map(exported_by).sum();
            assert_eq!(files.len(), 1 + subjects + 1);
            let into = directory.path().join(format!("artifacts-{reviewed}"));
            let plan = export(files, Some(&into)).unwrap();
            assert!(plan.duplicates.is_empty(), "{:?}", plan.duplicates);
            let names = listed(&into);
            assert_eq!(names.len(), 1 + subjects + 1, "names are unique");
            let always = [
                "e2e-report.json",
                "coverage-summary.txt",
                "git-review-02-grouped-changes.png",
                "git-review-17-commit-amended.snapshot.json",
            ];
            for name in always.into_iter().chain(expected) {
                assert!(names.contains(&name.to_owned()), "{name} in {names:?}");
            }
        }
    }

    #[test]
    fn a_scenario_outside_the_review_list_is_checked_but_not_exported() {
        let reviewed = subject(NAVIGATION);
        let directory = bundle();
        let names: Vec<String> = check_reviewing(&directory, &[reviewed.scenario])
            .unwrap()
            .into_iter()
            .map(|file| file.name)
            .collect();
        assert_eq!(names.len(), 1 + exported_by(reviewed) + 1, "{names:?}");
        for subject in SUBJECTS
            .iter()
            .filter(|subject| subject.scenario != reviewed.scenario)
        {
            let prefix = format!("{}-", subject.prefix);
            assert!(
                !names.iter().any(|name| name.starts_with(&prefix)),
                "{prefix} in {names:?}"
            );
        }

        let folder = directory.path().join("e2e").join(CARGO);
        fs::remove_file(folder.join("10-run-configuration.snapshot.json")).unwrap();
        let problems = check_reviewing(&directory, &[reviewed.scenario]).unwrap_err();
        assert!(problems[0].ends_with("10-run-configuration.snapshot.json"));

        let problems = check_reviewing(&bundle(), &["no-such-scenario"]).unwrap_err();
        assert_eq!(
            problems,
            ["no-such-scenario is under review but is not a subject"]
        );
    }

    #[test]
    fn git_review_exports_the_dock_navigation_screenshot_state_and_trace() {
        let directory = bundle();
        let files = collect(
            &directory.path().join("e2e"),
            &directory.path().join("summary.txt"),
            &[Review {
                scenario: GIT_REVIEW,
                checkpoints: &["dock-tab-navigation"],
                pickers: false,
            }],
        )
        .unwrap();
        let mut git: Vec<_> = files
            .iter()
            .filter_map(|file| file.name.strip_prefix("git-review-"))
            .map(|name| &name[3..])
            .collect();
        git.sort_unstable();
        assert_eq!(
            git,
            [
                "dock-tab-navigation.png",
                "dock-tab-navigation.snapshot.json",
                "dock-tab-navigation.trace.json",
            ]
        );
        let all_git = check_reviewing(&directory, &[GIT_REVIEW]).unwrap();
        assert!(
            all_git
                .iter()
                .any(|file| file.name.ends_with("-staged-hunk.png"))
        );
        assert!(
            all_git
                .iter()
                .any(|file| file.name.ends_with("-commit-created.trace.json"))
        );
    }

    #[test]
    fn an_empty_review_list_exports_only_the_report_and_the_summary() {
        let directory = bundle();
        let files = check_reviewing(&directory, &[]).unwrap();
        let into = directory.path().join("artifacts");
        export(files, Some(&into)).unwrap();
        assert_eq!(listed(&into), ["coverage-summary.txt", "e2e-report.json"]);

        let folder = directory.path().join("e2e").join(CARGO);
        fs::remove_file(folder.join("10-run-configuration.snapshot.json")).unwrap();
        let problems = check_reviewing(&directory, &[]).unwrap_err();
        assert!(problems[0].ends_with("10-run-configuration.snapshot.json"));
    }

    /// `count` files of distinct bytes in a new `files` folder of `directory`.
    fn distinct_files(directory: &Path, count: usize) -> Vec<Export> {
        let folder = directory.join("files");
        fs::create_dir_all(&folder).unwrap();
        (0..count)
            .map(|index| {
                let source = folder.join(format!("{index:03}.png"));
                write(&source);
                Export {
                    source,
                    name: format!("export-{index:03}.png"),
                }
            })
            .collect()
    }

    #[test]
    fn an_export_of_one_file_over_the_count_limit_copies_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        let files = distinct_files(directory.path(), MAX_FILES + 1);
        let Err(ExportError::OverBudget(message)) = export(files.clone(), Some(&into)) else {
            panic!("{} files were accepted", MAX_FILES + 1);
        };
        assert!(!into.exists(), "nothing is copied");
        assert!(
            message.starts_with(&format!("{} files, ", MAX_FILES + 1)),
            "{message}"
        );
        assert!(message.contains("Shorten UNDER_REVIEW"), "{message}");
        assert_eq!(
            message.matches("\n  ").count(),
            5,
            "five largest: {message}"
        );

        let plan = export(files[..MAX_FILES].to_vec(), Some(&into)).unwrap();
        assert_eq!(plan.files.len(), MAX_FILES);
        assert_eq!(listed(&into).len(), MAX_FILES);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_leaves_its_hard_links_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        fs::create_dir_all(&into).unwrap();
        let files = distinct_files(directory.path(), 2);
        fs::write(into.join("other.txt"), "earlier").unwrap();
        fs::hard_link(into.join("other.txt"), into.join(&files[0].name)).unwrap();
        export(files.clone(), Some(&into)).unwrap();
        assert_eq!(fs::read(into.join("other.txt")).unwrap(), b"earlier");
        assert_eq!(
            fs::read(into.join(&files[0].name)).unwrap(),
            fs::read(&files[0].source).unwrap()
        );
        assert_eq!(
            listed(&into),
            ["export-000.png", "export-001.png", "other.txt"]
        );
    }

    #[test]
    fn files_left_in_the_export_directory_count_toward_the_budget() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        fs::create_dir_all(&into).unwrap();
        let earlier = into.join("earlier.png");
        fs::write(&earlier, "kept").unwrap();
        let files = distinct_files(directory.path(), MAX_FILES);
        let Err(ExportError::OverBudget(message)) = export(files.clone(), Some(&into)) else {
            panic!("{} files were accepted", MAX_FILES + 1);
        };
        assert!(
            message.starts_with(&format!("{} files, ", MAX_FILES + 1)),
            "{message}"
        );
        assert!(
            message.contains("\nAlready in the export directory: 1 of them, 4 bytes (0.0 MiB).\n"),
            "{message}"
        );
        assert_eq!(listed(&into), ["earlier.png"], "nothing new is copied");
        assert_eq!(
            fs::read(&earlier).unwrap(),
            b"kept",
            "old files are untouched"
        );

        // A rerun overwrites its own names, which do not count twice.
        fs::remove_file(&earlier).unwrap();
        export(files.clone(), Some(&into)).unwrap();
        export(files, Some(&into)).unwrap();
        assert_eq!(listed(&into).len(), MAX_FILES);
    }

    /// One small export file with the name `coverage-summary.txt`.
    fn summary_export(directory: &Path) -> Vec<Export> {
        let source = directory.join("summary.txt");
        fs::write(&source, "TOTAL").unwrap();
        vec![Export {
            source,
            name: "coverage-summary.txt".into(),
        }]
    }

    #[test]
    fn an_export_directory_holding_a_directory_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        let nested = into.join("previous");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("trace.json"), "earlier").unwrap();
        let Err(ExportError::Destination(message)) =
            export(summary_export(directory.path()), Some(&into))
        else {
            panic!("an export directory holding a directory was accepted");
        };
        assert!(
            message.ends_with(
                "previous is a directory; the export directory may hold only regular files"
            ),
            "{message}"
        );
        assert_eq!(fs::read(nested.join("trace.json")).unwrap(), b"earlier");
        let entries: Vec<_> = fs::read_dir(&into).unwrap().collect();
        assert_eq!(entries.len(), 1, "nothing is copied");
    }

    #[cfg(unix)]
    #[test]
    fn an_export_directory_holding_a_symbolic_link_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let outside = directory.path().join("outside.txt");
        fs::write(&outside, "original").unwrap();
        for link in ["coverage-summary.txt", "unplanned.txt"] {
            let into = directory.path().join(format!("artifacts-{link}"));
            fs::create_dir_all(&into).unwrap();
            std::os::unix::fs::symlink(&outside, into.join(link)).unwrap();
            let Err(ExportError::Destination(message)) =
                export(summary_export(directory.path()), Some(&into))
            else {
                panic!("an export directory holding the link {link} was accepted");
            };
            assert!(
                message.contains(&format!("{link} is a symbolic link")),
                "{message}"
            );
            assert_eq!(
                fs::read(&outside).unwrap(),
                b"original",
                "the link target is untouched"
            );
            let entries: Vec<_> = fs::read_dir(&into).unwrap().collect();
            assert_eq!(entries.len(), 1, "nothing is copied");
        }
    }

    #[test]
    fn an_export_of_one_byte_over_the_size_limit_copies_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        // A sparse file has the limit's size without using that much disk.
        let large = directory.path().join("large.png");
        fs::File::create(&large)
            .unwrap()
            .set_len(MAX_BYTES)
            .unwrap();
        let small = directory.path().join("small.txt");
        fs::write(&small, "x").unwrap();
        let files = vec![
            Export {
                source: large,
                name: "large.png".into(),
            },
            Export {
                source: small,
                name: "small.txt".into(),
            },
        ];
        let Err(ExportError::OverBudget(message)) = export(files.clone(), Some(&into)) else {
            panic!("{} bytes were accepted", MAX_BYTES + 1);
        };
        assert!(!into.exists(), "nothing is copied");
        assert!(
            message.starts_with(&format!("2 files, {} bytes (96.0 MiB)", MAX_BYTES + 1)),
            "{message}"
        );
        assert!(
            message.contains("\n  96.0 MiB large.png\n  0.0 MiB small.txt\n"),
            "{message}"
        );
        assert!(message.contains("reduce screenshot size"), "{message}");

        let plan = export(files[..1].to_vec(), None).unwrap();
        assert_eq!(plan.bytes(), MAX_BYTES, "the limit itself is accepted");
    }

    #[test]
    fn files_of_equal_bytes_are_exported_once() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        let source = |name: &str, bytes: &str| {
            let path = directory.path().join(name);
            fs::write(&path, bytes).unwrap();
            Export {
                source: path,
                name: format!("export-{name}"),
            }
        };
        let files = vec![
            source("09-step.png", "same"),
            source("10-final.png", "same"),
            source("other.png", "else"),
            source("app.trace.json", "same"),
        ];
        let plan = export(files, Some(&into)).unwrap();
        assert_eq!(
            plan.duplicates,
            [
                (
                    "export-10-final.png".to_owned(),
                    "export-09-step.png".to_owned()
                ),
                (
                    "export-app.trace.json".to_owned(),
                    "export-09-step.png".to_owned()
                ),
            ]
        );
        assert_eq!(listed(&into), ["export-09-step.png", "export-other.png"]);
        assert_eq!(plan.bytes(), 8);
    }

    #[test]
    fn files_longer_than_one_chunk_are_compared_to_their_last_byte() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = vec![7u8; 2 * CHUNK + 1];
        let mut last_differs = bytes.clone();
        *last_differs.last_mut().unwrap() = 8;
        let mut files = Vec::new();
        for (name, content) in [
            ("a.png", &bytes),
            ("b.png", &last_differs),
            ("c.png", &bytes),
        ] {
            let source = directory.path().join(name);
            fs::write(&source, content).unwrap();
            files.push(Export {
                source,
                name: name.into(),
            });
        }
        let plan = export(files, None).unwrap();
        let kept: Vec<&str> = (plan.files.iter())
            .map(|(file, _)| file.name.as_str())
            .collect();
        assert_eq!(kept, ["a.png", "b.png"]);
        assert_eq!(plan.duplicates, [("c.png".to_owned(), "a.png".to_owned())]);
    }

    #[test]
    fn sizes_are_shown_in_mebibytes_with_one_decimal() {
        assert_eq!(mebibytes(0), "0.0 MiB");
        assert_eq!(mebibytes(MIB * 3 / 2), "1.5 MiB");
        assert_eq!(mebibytes(MAX_BYTES), "96.0 MiB");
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
        write(&folder.join("first.state.json"));
        write(&folder.join("second.exit-report.json"));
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
        ] {
            assert!(names.contains(&name), "{name} in {names:?}");
        }
        let subject = session();
        let session_files = names
            .iter()
            .filter(|name| name.starts_with("session-restore-"))
            .count();
        assert_eq!(session_files, subject.checkpoints.len() * 3 + 2);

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
            "system-picker-42-replace.png",
            "system-picker-42-entry-1.png",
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
    fn a_capture_of_the_choosers_own_prompt_is_exported_without_a_snapshot_or_trace() {
        let directory = bundle();
        let e2e = directory.path().join("e2e");
        let capture = "system-picker-42-replace.png";
        write(&e2e.join(NAVIGATION).join(capture));
        let path = e2e.join("report.json");
        let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let evidence = navigation_evidence(&mut report);
        evidence.push(capture.into());
        fs::write(&path, report.to_string()).unwrap();
        let exported = format!("{}-{capture}", subject(NAVIGATION).prefix);
        let files = check(&directory).unwrap();
        assert!(files.iter().any(|file| file.name == exported), "{exported}");
        let selected = collect(
            &e2e,
            &directory.path().join("summary.txt"),
            &[Review {
                scenario: NAVIGATION,
                checkpoints: &["diagnostic-underlined"],
                pickers: true,
            }],
        )
        .unwrap();
        assert!(
            selected.iter().any(|file| file.name == exported),
            "{exported}"
        );
        assert_eq!(selected.len(), 7);
    }

    #[test]
    fn one_missing_checkpoint_file_fails_although_others_of_its_kind_remain() {
        for (scenario, missing) in [
            (NAVIGATION, "02-diagnostic-underlined.png"),
            (NAVIGATION, "05-definition-opened.snapshot.json"),
            (NAVIGATION, "12-final.trace.json"),
            (CARGO, "10-run-configuration.snapshot.json"),
            (GIT_REVIEW, "12-dock-tab-navigation.trace.json"),
        ] {
            let directory = bundle();
            let file = directory.path().join("e2e").join(scenario).join(missing);
            fs::remove_file(&file).unwrap();
            let problems = check(&directory).unwrap_err();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].ends_with(missing), "{problems:?}");
            write(&file);
            check(&directory).unwrap();
        }
        // The chooser screenshot has no snapshot or trace and is optional.
        let directory = bundle();
        fs::remove_file(
            directory
                .path()
                .join("e2e")
                .join(NAVIGATION)
                .join("system-picker-20.png"),
        )
        .unwrap();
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
            let evidence = navigation_evidence(report);
            evidence.retain(|name| name != "07-references-listed.png");
        });
        assert_eq!(
            problems,
            [format!(
                "the report names no `references-listed` checkpoint of {}",
                NAVIGATION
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
        }

        let directory = bundle();
        fs::remove_file(directory.path().join("e2e/report.json")).unwrap();
        assert!(check(&directory).unwrap_err()[0].contains("report.json"));
    }
}
