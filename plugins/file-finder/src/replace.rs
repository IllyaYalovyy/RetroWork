//! Selects substitutions and prepares the checked edit for a completed scan.

use crate::scan::{FileHits, ReplacementSource};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::{
    DocumentId, Shell,
    workspace_edit::{EditError, FileImage, PreviewFile, Target, WorkspaceEdit},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
    thread::JoinHandle,
};

pub(crate) type SessionVersions = HashMap<PathBuf, (DocumentId, u64, u64)>;

/// Exclusions within a completed replacement preview. Every match starts included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Review {
    excluded: HashMap<PathBuf, HashSet<usize>>,
}

impl Review {
    /// Whether a match participates in the pending replacement.
    pub fn includes(&self, file: &FileHits, hit: usize) -> bool {
        !self
            .excluded
            .get(&file.path)
            .is_some_and(|hits| hits.contains(&hit))
    }

    /// Whether at least one match in the file participates.
    pub fn includes_file(&self, file: &FileHits) -> bool {
        self.excluded.get(&file.path).map_or(0, HashSet::len) < file.hits.len()
    }

    pub(super) fn set_included(&mut self, file: &FileHits, hit: Option<usize>, include: bool) {
        if let Some(hit) = hit {
            if hit < file.hits.len() {
                let excluded = self.excluded.entry(file.path.clone()).or_default();
                if include {
                    excluded.remove(&hit);
                } else {
                    excluded.insert(hit);
                }
            }
        } else if include {
            self.excluded.remove(&file.path);
        } else {
            self.excluded
                .insert(file.path.clone(), (0..file.hits.len()).collect());
        }
    }

    /// Builds the diff for the included substitutions, preserving all other bytes.
    /// A file with no included matches or no change has no diff.
    pub fn diff(&self, file: &FileHits) -> Option<PreviewFile> {
        if !self.includes_file(file) {
            return None;
        }
        let input = file.replacement.as_ref()?;
        let mut after = String::new();
        let mut copied = 0;
        for (index, hit) in file.hits.iter().enumerate() {
            if self.includes(file, index) {
                let change = hit.replacement.as_ref()?;
                after.push_str(&input.before[copied..change.range.start]);
                after.push_str(&change.text);
                copied = change.range.end;
            }
        }
        after.push_str(&input.before[copied..]);
        (after != *input.before).then(|| PreviewFile {
            path: file.path.clone(),
            label: None,
            before: Some(input.before.clone()),
            after: Some(Arc::from(after)),
        })
    }
}

impl FileHits {
    /// Shows the exact original text and its expansion for one match.
    pub fn substitution(&self, index: usize) -> Option<(&str, &str)> {
        let input = self.replacement.as_ref()?;
        let change = self.hits.get(index)?.replacement.as_ref()?;
        Some((&input.before[change.range.clone()], &change.text))
    }
}

#[derive(Default)]
pub(super) struct Replace {
    pub review: Option<Rc<Review>>,
    pub versions: SessionVersions,
    pub skipped: Rc<Vec<String>>,
    pub feedback: Option<String>,
    pub last: Option<WorkspaceEdit>,
    pub pending: Option<Pending>,
}

pub(super) struct Pending {
    pub edit: WorkspaceEdit,
    pub roots: Vec<(PathBuf, Arc<AtomicBool>)>,
    pub _worker: JoinHandle<()>,
}

impl Replace {
    /// Whether an apply or undo is awaiting its disk worker's result.
    pub fn running(&self) -> bool {
        self.pending.is_some()
    }

    /// Discards the review, its session baselines, and the status message.
    /// The last applied edit remains available for undo.
    pub fn clear_preview(&mut self) {
        self.review = None;
        self.versions.clear();
        self.feedback = None;
    }

    /// Checks session ownership and prepares selected changes for disk preflight.
    pub fn plan(
        &mut self,
        files: &[Arc<FileHits>],
        shell: &Shell,
    ) -> Result<(WorkspaceEdit, HashSet<PathBuf>), EditError> {
        let review = self.review.as_ref().expect("a preview was confirmed");
        let mut changes = Vec::new();
        let mut roots = HashSet::new();
        let mut skipped = Vec::new();
        for file in files {
            if let Some(diff) = review.diff(file) {
                let target = match self.target(file, shell) {
                    Ok(target) => target,
                    Err(error) => {
                        skipped.push(error.to_string());
                        continue;
                    }
                };
                let after = diff.after.expect("a replacement has new text");
                let image = match target.closed() {
                    Some((_, before)) => before.with_text(after),
                    None => FileImage::new(after),
                };
                changes.push(target.change(Some(image), None, None)?);
                roots.insert(file.root.clone());
            }
        }
        self.skipped = Rc::new(skipped);
        WorkspaceEdit::new(changes).map(|edit| (edit, roots))
    }

    fn target(&self, file: &FileHits, shell: &Shell) -> Result<Target, EditError> {
        let input = file
            .replacement
            .as_ref()
            .expect("selected file has replacements");
        match &input.source {
            ReplacementSource::Closed(disk) => Target::scanned_file(shell, disk, MAX_SOURCE_BYTES),
            ReplacementSource::Open(disk) => {
                let version = self.versions.get(&file.path).copied().ok_or_else(|| {
                    EditError::at(&file.path, "the searched document is unavailable")
                })?;
                let disk = disk
                    .as_ref()
                    .as_ref()
                    .map_err(|error| EditError::at(&file.path, error))?;
                Target::scanned_session(
                    shell,
                    file.path.clone(),
                    MAX_SOURCE_BYTES,
                    version,
                    disk.clone(),
                )
            }
        }
    }
}
