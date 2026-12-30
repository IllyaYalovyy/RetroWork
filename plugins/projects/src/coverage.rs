//! Which lines the tests ran, as the build tool reports it.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::SystemTime};

use retrowork_host::files::Files;
use retrowork_platform::review::MeasuredLines;
use serde::{Deserialize, Serialize};

/// Line counts reported by the coverage tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageCounts {
    /// Number of measured lines.
    pub count: u64,
    /// Number of measured lines executed by the tests.
    pub covered: u64,
}

/// A source file from a successful coverage export.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverageFile {
    /// Canonical source path.
    pub path: PathBuf,
    /// Measured lines sorted by one-based line number. True means covered.
    pub lines: Vec<(usize, bool)>,
    /// The tool's file summary, which can count overlapping locations.
    pub counts: CoverageCounts,
}

/// The data the coverage tool finished writing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverageReport {
    /// Feature options used for the run.
    pub features: String,
    /// Source files reported by the tool.
    pub files: Vec<CoverageFile>,
    /// The tool's totals for the entire export.
    pub totals: CoverageCounts,
}

/// Reads a private report beside the files. Removes it afterwards, also unread.
pub type CoverageRead = Box<dyn FnOnce(&Files) -> Result<CoverageReport, String> + Send>;

/// The measured lines of the files whose measured text is known.
pub(crate) type MeasuredFiles = BTreeMap<PathBuf, Arc<MeasuredLines>>;

/// A report together with the texts that were measured.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Measured {
    pub(crate) report: CoverageReport,
    pub(crate) files: MeasuredFiles,
}

impl Measured {
    /// Reads the texts that belong to `report`. The tools read the sources
    /// after `started`. Nobody knows which text they saw of a file that was
    /// written since then, so its lines are left out.
    pub(crate) fn read(files: &Files, report: CoverageReport, started: SystemTime) -> Self {
        let files = (report.files.iter())
            .filter(|file| !file.lines.is_empty())
            .filter_map(|file| {
                let text = files.read_to_string(&file.path).ok()?;
                let written = SystemTime::from(files.metadata(&file.path).ok()?.modified);
                let lines = (file.lines.iter())
                    .filter_map(|(line, covered)| Some((line.checked_sub(1)?, *covered)))
                    .collect();
                let text = text.into();
                (written <= started)
                    .then(|| (file.path.clone(), Arc::new(MeasuredLines { text, lines })))
            })
            .collect();
        Self { report, files }
    }
}
