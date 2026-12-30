//! Turns the lines that the user chose into a checked edit.

use crate::scan::{Part, Replaced, ReplacementSource};
use retrowork_editor::{MAX_SOURCE_BYTES, found::SeenText};
use retrowork_platform::{
    DocumentId, Shell,
    workspace_edit::{EditError, FileImage, Target, WorkspaceEdit},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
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
    /// Whether the texts are here, and the edit is under way.
    pub is_planned: bool,
    /// How many matches are replaced in each file.
    pub matches: HashMap<PathBuf, usize>,
    /// The projects of the files. The edit ends when one is closed.
    pub roots: HashSet<PathBuf>,
    /// Why files are left out, such as those that changed since the search.
    pub skipped: Vec<String>,
}

/// The edit that replaces the parts in `files`, in their order. `texts` and `versions`
/// say what the open documents were like when the search began.
pub(super) fn plan(
    files: Vec<Replaced>,
    texts: &HashMap<PathBuf, SeenText>,
    versions: &SessionVersions,
    shell: &Shell,
) -> Result<(WorkspaceEdit, Pending), EditError> {
    let mut changes = Vec::new();
    let mut pending = Pending {
        forward: true,
        is_planned: true,
        ..Pending::default()
    };
    for file in files {
        let path = PathBuf::from(file.path);
        let is_changed = |before: &str| after(before, &file.parts);
        let target = match file.source {
            ReplacementSource::Closed(disk) => {
                let Some(after) = is_changed(&disk.text()) else {
                    continue;
                };
                Target::scanned_file(shell, &disk, MAX_SOURCE_BYTES).map(|target| (target, after))
            }
            ReplacementSource::Open(disk) => {
                let text = texts.get(&path).map(|seen| seen.text.to_string());
                let Some(after) = text.and_then(|text| is_changed(&text)) else {
                    continue;
                };
                let target = || {
                    let version = (versions.get(&path).copied())
                        .ok_or_else(|| EditError::at(&path, "the document cannot be edited"))?;
                    let disk = disk.map_err(|error| EditError::at(&path, error))?;
                    Target::scanned_session(shell, path.clone(), MAX_SOURCE_BYTES, version, disk)
                };
                target().map(|target| (target, after))
            }
        };
        let (target, after) = match target {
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
        pending.roots.insert(file.root);
        pending.matches.insert(path, file.parts.len());
    }
    Ok((WorkspaceEdit::new(changes)?, pending))
}

/// The text with its parts replaced. There is none if nothing changes.
fn after(before: &str, parts: &[Part]) -> Option<Arc<str>> {
    let (mut after, mut copied) = (String::new(), 0);
    for part in parts {
        after.push_str(&before[copied..part.range.start]);
        after.push_str(&part.text);
        copied = part.range.end;
    }
    after.push_str(&before[copied..]);
    (after != before).then(|| after.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_of_a_text_are_replaced() {
        let part = |row, range, text: &str| Part {
            row,
            range,
            text: text.into(),
        };
        let before = "one one\r\none\n";
        let parts = [part(0, 0..3, "1"), part(0, 4..7, ""), part(1, 9..12, "two")];
        let after = |parts: &[Part]| after(before, parts).map(|text| text.to_string());
        assert_eq!(after(&parts), Some("1 \r\ntwo\n".into()));
        assert_eq!(after(&parts[2..]), Some("one one\r\ntwo\n".into()));
        assert_eq!(after(&[part(1, 9..12, "one")]), None);
    }
}
