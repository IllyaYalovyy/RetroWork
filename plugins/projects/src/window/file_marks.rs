//! Lets a module say in the project trees what it knows of the files, such as Git with
//! what changed.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, RowMark, TreeNode,
};

use super::navigation;
use crate::ProjectWorkspace;

/// Starts the id of the row of a file that is gone from the disk.
pub(super) const GONE: &str = "git-deleted:";

/// Marks the files of projects in the Files and Projects trees.
pub trait FileMarks {
    /// The files and folders of the project at `project` that a search of the trees
    /// leaves out.
    fn ignored(&self, project: &Path) -> BTreeSet<PathBuf>;

    /// Marks the rows of the project at `project`, whose paths [`file_id_path`] tells, and
    /// adds a [`gone_row`] for each file that is no longer on the disk. `generated` are the
    /// folders of generated files.
    ///
    /// [`file_id_path`]: crate::file_id_path
    fn decorate(&self, project: &Path, generated: &[PathBuf], rows: &mut Vec<TreeNode>);

    /// Shows what became of `file`, which a [`gone_row`] stands for.
    fn show_gone(&self, file: &Path, cx: &mut CommandContext<'_>) -> Result<(), CommandError>;
}

/// The row of a file that is no longer on the disk. `path` is relative to its project.
pub fn gone_row(generated: &[PathBuf], path: &Path, mark: RowMark) -> TreeNode {
    let id = format!("{GONE}{}", navigation::file_id(path));
    TreeNode {
        mark: Some(mark),
        kind: Some(navigation::file_kind(generated, path)),
        ..TreeNode::leaf(id, path.display().to_string())
    }
}

/// The project of the row of a file that is gone, so that its context actions use that
/// project.
pub(super) fn gone_project(id: &str) -> Option<&str> {
    let (project, row) = id.split_once('/')?;
    row.starts_with(GONE).then_some(project)
}

/// The project of the row of a file that is gone, and the path of the file in it.
pub(super) fn gone_file(id: &str) -> Option<(&str, PathBuf)> {
    let (project, row) = id.split_once('/')?;
    let path = navigation::file_id_path(row.strip_prefix(GONE)?)?;
    Some((project, path.into_owned()))
}

impl ProjectWorkspace {
    /// Adds a module that marks the files of projects in the trees.
    pub fn register_file_marks(
        &self,
        cx: &mut ActivationContext<'_>,
        marks: Rc<dyn FileMarks>,
    ) -> Result<(), ActivationError> {
        let key = format!("file-marks:{}", cx.module());
        self.file_marks.register(cx, &key, marks)
    }

    /// What the modules leave out of a search in the project at `project`.
    pub(super) fn ignored(&self, project: &Path) -> BTreeSet<PathBuf> {
        let marks = self.file_marks.values().into_iter();
        marks
            .filter_map(|marks| marks.call(|it| it.ignored(project)).ok())
            .flatten()
            .collect()
    }

    /// Has the modules mark the rows of the project at `project`.
    pub(super) fn mark_files(
        &self,
        project: &Path,
        generated: &[PathBuf],
        rows: &mut Vec<TreeNode>,
    ) {
        for marks in self.file_marks.values() {
            // A module that failed leaves the rows as they are.
            let _ = marks.call(|it| it.decorate(project, generated, rows));
        }
    }

    /// Shows what became of `file`, which is gone from the disk.
    pub(super) fn show_gone(
        &self,
        file: &Path,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        for marks in self.file_marks.values() {
            if let Ok(shown) = marks.call_with(cx, |it, cx| it.show_gone(file, cx)) {
                return shown;
            }
        }
        Ok(())
    }
}
