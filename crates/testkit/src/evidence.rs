//! The evidence of native UI runs: what each scenario must leave, and which
//! files of a full gate run are copied out of the reusable `target`
//! directory for review.
//!
//! A native scenario's report entry names the files it saved in its folder.
//! A scenario that passed must have recorded each checkpoint it declares,
//! and every checkpoint screenshot it recorded must have its state snapshot
//! and event trace; the native runner checks this as each scenario finishes,
//! through [`scenario_files`]. A scenario that restarts the application names
//! its checkpoints with the instance first, such as `second-01-restored.png`.
//!
//! After a full run, [`collect`] requires every scenario of the native suite
//! to have passed with that evidence, and the line-coverage summary to exist.
//! The report and the summary are always exported. The scenarios under review
//! are those whose modules differ from main; their checkpoints are exported
//! with the other screenshots and records they name when those exist, such as
//! the system file chooser's screenshot, the whole run's event trace and the
//! state file each instance left. When that does not fit the budget, only the
//! last declared checkpoint of each is exported instead.
//!
//! A file with the same bytes as one already exported is not copied again.
//! Files already in the export directory that the export does not overwrite
//! count toward its budget, and an export that would leave the directory over
//! [`MAX_FILES`] or [`MAX_BYTES`] is refused before anything is copied. The
//! export directory may hold only regular files; an export into one holding a
//! directory, a symbolic link or another kind of entry is refused before
//! anything is copied.

use std::{
    fmt,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};

use serde_json::Value;

use crate::scenarios::{self, NATIVE, NativeScenario};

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

/// What a full gate run exports for review.
#[derive(Debug)]
pub struct Selection {
    /// The native scenarios under review, in the order the runner lists them.
    pub under_review: Vec<&'static str>,
    /// The report, every file of the scenarios under review and the coverage
    /// summary.
    pub whole: Vec<Export>,
    /// The report, the last declared checkpoint of each scenario under
    /// review and the coverage summary.
    pub reduced: Vec<Export>,
}

/// Checks the evidence of a full native run in `e2e` and the coverage
/// summary at `coverage`, and selects the files to export. The scenarios
/// under review are those declared in the `changed` files, given relative to
/// the workspace. Returns every problem found instead when a scenario of the
/// suite did not pass or lacks evidence, or the summary is missing.
pub fn collect(e2e: &Path, coverage: &Path, changed: &[String]) -> Result<Selection, Vec<String>> {
    let report_path = e2e.join("report.json");
    let report: Value = match fs::read(&report_path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
    {
        Ok(report) => report,
        Err(error) => return Err(vec![format!("{}: {error}", report_path.display())]),
    };
    let report_file = Export {
        source: report_path,
        name: "e2e-report.json".into(),
    };
    let mut selection = Selection {
        under_review: Vec::new(),
        whole: vec![report_file.clone()],
        reduced: vec![report_file],
    };
    let mut problems = Vec::new();
    for scenario in NATIVE.iter().filter(|scenario| !scenario.is_installed()) {
        let entry = (report["scenarios"].as_array().into_iter().flatten())
            .find(|entry| entry["name"].as_str() == Some(scenario.name));
        if entry.and_then(|entry| entry["status"].as_str()) != Some("passed") {
            problems.push(format!("the report does not show {} passed", scenario.name));
        }
        let evidence: Vec<&str> = (entry.and_then(|entry| entry["evidence"].as_array()))
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let files = match scenario_files(&e2e.join(scenario.name), scenario, &evidence) {
            Ok(files) => files,
            Err(mut missing) => {
                problems.append(&mut missing);
                continue;
            }
        };
        let declared_in = |path: &String| {
            scenarios::native_declared_in(path).is_some_and(|other| other.name == scenario.name)
        };
        if changed.iter().any(declared_in) {
            let last = scenario.checkpoints.last().copied();
            selection.under_review.push(scenario.name);
            selection.reduced.extend(
                (files.iter())
                    .filter(|file| checkpoint_of_part(&file.source) == last)
                    .cloned(),
            );
            selection.whole.extend(files);
        }
    }
    if coverage.is_file() {
        let summary = Export {
            source: coverage.to_path_buf(),
            name: "coverage-summary.txt".into(),
        };
        selection.whole.push(summary.clone());
        selection.reduced.push(summary);
    } else {
        problems.push(format!("missing {}", coverage.display()));
    }
    if problems.is_empty() {
        Ok(selection)
    } else {
        Err(problems)
    }
}

/// The files that `scenario` saved in `folder`, which its report entry names
/// in `evidence`, with export names that start with the scenario's name.
/// These are its checkpoints with their screenshot, state snapshot and trace,
/// and the other screenshots and records it names that exist. Returns every
/// problem found instead: a declared checkpoint that is not among them, or a
/// checkpoint part that is missing.
pub fn scenario_files(
    folder: &Path,
    scenario: &NativeScenario,
    evidence: &[&str],
) -> Result<Vec<Export>, Vec<String>> {
    let name = scenario.name;
    let mut problems = Vec::new();
    let mut files = Vec::new();
    for wanted in scenario.checkpoints {
        let listed = evidence
            .iter()
            .any(|file| (file.strip_suffix(".png")).and_then(checkpoint) == Some(*wanted));
        if !listed {
            problems.push(format!(
                "the report names no `{wanted}` checkpoint of {name}"
            ));
        }
    }
    for file in evidence {
        if let Some(stem) = file.strip_suffix(".png")
            && checkpoint(stem).is_some()
        {
            for part in PARTS {
                let source = folder.join(format!("{stem}.{part}"));
                if source.is_file() {
                    files.push(Export {
                        name: format!("{name}-{stem}.{part}"),
                        source,
                    });
                } else {
                    problems.push(format!("missing {}", source.display()));
                }
            }
        } else if (file.ends_with(".png")
            || file.ends_with(".json")
            || file.ends_with(".killed.txt"))
            && checkpoint_of_part(Path::new(file)).is_none()
            && folder.join(file).is_file()
        {
            files.push(Export {
                source: folder.join(file),
                name: format!("{name}-{file}"),
            });
        }
    }
    if problems.is_empty() {
        Ok(files)
    } else {
        Err(problems)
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
        message.push_str("Largest files:");
        for (name, size) in all.into_iter().take(5) {
            message.push_str(&format!("\n  {} {name}", mebibytes(size)));
        }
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

/// For the stem of a checkpoint screenshot, such as `07-references-listed`
/// or `second-01-restored` from a named instance, its name without the
/// instance and the number. A system chooser capture is never one: the
/// number in its name follows the trace and can have two digits.
fn checkpoint(stem: &str) -> Option<&str> {
    if stem.contains("system-picker-") {
        return None;
    }
    let mut rest = stem;
    loop {
        let (segment, after) = rest.split_once('-')?;
        if segment.len() == 2 && segment.bytes().all(|byte| byte.is_ascii_digit()) {
            return (!after.is_empty()).then_some(after);
        }
        rest = after;
    }
}

/// The checkpoint whose screenshot, state snapshot or trace the file at
/// `path` is.
fn checkpoint_of_part(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    let stem = PARTS
        .iter()
        .find_map(|part| name.strip_suffix(part)?.strip_suffix('.'))?;
    checkpoint(stem)
}
