//! Turns the lines that the user chose into a checked edit.

use crate::scan::{FileHits, Replaced, ReplacementSource};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::{
    DocumentId, Shell,
    workspace_edit::{EditError, FileImage, Target, WorkspaceEdit},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

/// The document that shows a file, its revision and the state of its file when
/// the search began.
pub(crate) type SessionVersions = HashMap<PathBuf, (DocumentId, u64, u64)>;

/// What is known of a replacement, or of the way back, besides its edit.
#[derive(Default)]
pub(super) struct Pending {
    /// Whether this replaces something. It takes a replacement back otherwise.
    pub forward: bool,
    /// How many matches are replaced in each file.
    pub matches: HashMap<PathBuf, usize>,
    /// The projects of the files. The edit ends when one is closed.
    pub roots: HashSet<PathBuf>,
    /// Why files are left out, such as those that changed since the search.
    pub skipped: Vec<String>,
}

/// The edit of the lines of `files` that are not in `unchecked`, by path and
/// number. The files are changed in the order of their paths.
pub(super) fn plan(
    files: &[FileHits],
    unchecked: &HashSet<(PathBuf, usize)>,
    versions: &SessionVersions,
    shell: &Shell,
) -> Result<(WorkspaceEdit, Pending), EditError> {
    let mut changes = Vec::new();
    let mut pending = Pending {
        forward: true,
        ..Pending::default()
    };
    let mut files: Vec<_> = files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for file in files {
        let Some(replaced) = &file.replaced else {
            continue;
        };
        let is_checked = |row| !unchecked.contains(&(file.path.clone(), row));
        let Some((after, matches)) = after(replaced, is_checked) else {
            continue;
        };
        let target = match target(&file.path, replaced, versions, shell) {
            Ok(target) => target,
            Err(error) => {
                pending.skipped.push(error.to_string());
                continue;
            }
        };
        let image = match target.closed() {
            Some((_, before)) => before.with_text(after),
            None => FileImage::new(after),
        };
        changes.push(target.change(Some(image), Vec::new(), None)?);
        pending.roots.insert(file.root.clone());
        pending.matches.insert(file.path.clone(), matches);
    }
    Ok((WorkspaceEdit::new(changes)?, pending))
}

/// The text with its parts replaced in the rows that pass the test, and how many
/// parts those are. There is none if nothing changes.
fn after(replaced: &Replaced, is_checked: impl Fn(usize) -> bool) -> Option<(Arc<str>, usize)> {
    let before = &replaced.before;
    let (mut after, mut copied, mut count) = (String::new(), 0, 0);
    for part in replaced.parts.iter().filter(|part| is_checked(part.row)) {
        after.push_str(&before[copied..part.range.start]);
        after.push_str(&part.text);
        copied = part.range.end;
        count += 1;
    }
    after.push_str(&before[copied..]);
    (after != **before).then(|| (after.into(), count))
}

fn target(
    path: &Path,
    replaced: &Replaced,
    versions: &SessionVersions,
    shell: &Shell,
) -> Result<Target, EditError> {
    match &replaced.source {
        ReplacementSource::Closed(disk) => Target::scanned_file(shell, disk, MAX_SOURCE_BYTES),
        ReplacementSource::Open(disk) => {
            let version = (versions.get(path).copied())
                .ok_or_else(|| EditError::at(path, "the document cannot be edited"))?;
            let disk = (disk.as_ref().as_ref()).map_err(|error| EditError::at(path, error))?;
            Target::scanned_session(shell, path.to_owned(), MAX_SOURCE_BYTES, version, *disk)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Part;

    #[test]
    fn only_the_checked_lines_are_replaced() {
        let part = |row, range, text: &str| Part {
            row,
            range,
            text: text.into(),
        };
        let replaced = Replaced {
            before: "one one\r\none\n".into(),
            source: ReplacementSource::Open(Arc::new(Err("not needed".into()))),
            parts: vec![part(0, 0..3, "1"), part(0, 4..7, ""), part(1, 9..12, "two")],
        };
        let after = |is_checked: fn(usize) -> bool| {
            after(&replaced, is_checked).map(|(text, count)| (text.to_string(), count))
        };
        assert_eq!(after(|_| true), Some(("1 \r\ntwo\n".into(), 3)));
        assert_eq!(after(|row| row == 1), Some(("one one\r\ntwo\n".into(), 1)));
        assert_eq!(after(|_| false), None);
    }
}
