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
    /// Name of the scenario in the run results.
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
    /// Name of the scenario in the run results.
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
    /// The file as the run wrote it.
    pub source: PathBuf,
    /// The file name in the exported set.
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
