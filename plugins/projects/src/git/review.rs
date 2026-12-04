//! Immutable Git bases and bounded line hunks for source review.

use std::{
    fmt::Write as _,
    ops::Range,
    os::unix::ffi::OsStrExt as _,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use gix::{
    bstr::BStr,
    diff::blob::{Algorithm, Diff, InternedInput, sources::lines},
};
use retrowork_platform::{ComparisonModel, TextPoint, document_session::DocumentSession};

use super::{
    index::read as read_index,
    repository::{Kind, MAX_TEXT_BYTES, binary_attribute, sparse_parent},
};

const MAX_LINES: usize = 20_000;
const MAX_HUNKS: usize = 2_000;

/// The changed path and the base selected by its Changes group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub root: PathBuf,
    pub path: PathBuf,
    pub staged: bool,
    pub kind: Kind,
    pub renamed_from: Option<PathBuf>,
}

impl Target {
    /// Labels the immutable side with its revision and original path.
    pub fn title(&self) -> String {
        let label = if self.staged { "HEAD" } else { "index" };
        let path = self.renamed_from.as_ref().unwrap_or(&self.path);
        format!("{label} · {} (read-only)", path.display())
    }

    /// Describes the change, including both paths when a file was renamed.
    pub fn summary(&self) -> String {
        match &self.renamed_from {
            Some(old) => format!("Renamed from {} to {}", old.display(), self.path.display()),
            None => format!("{} · {}", self.kind.label(), self.path.display()),
        }
    }
}

/// The base is read once per explicit row activation and kept across edits.
pub(super) struct Base {
    text: Result<Option<String>, String>,
    patch: Option<Arc<str>>,
}

impl Base {
    /// Reads the selected Git blob and retains any read error for display.
    /// Performs repository I/O and belongs on the Git worker.
    pub fn load(target: &Target) -> Self {
        let text = read_base(target);
        let patch = text
            .as_ref()
            .ok()
            .and_then(|text| text.as_deref())
            .filter(|text| !text.is_empty())
            .map(base_patch);
        Self { text, patch }
    }

    /// Computes hunks against one working snapshot. Missing sides compare
    /// as empty text. Unavailable content produces an explanation without hunks.
    pub fn compare(&self, target: &Target, working: Working<'_>) -> Review {
        let mut model = ComparisonModel {
            title: target.title(),
            message: target.summary(),
            base_patch: self.patch.clone(),
            base_changes: Arc::from([]),
            snapshot: None,
            reveal: None,
        };
        let result = match (self.text.as_ref(), working) {
            (Err(error), _) => Err(error.as_str()),
            (_, Working::Unavailable(reason)) => Err(reason),
            (Ok(base), Working::Missing) => calculate(base.as_deref().unwrap_or(""), ""),
            (Ok(base), Working::Text(working)) => {
                compare_working(base.as_deref().unwrap_or(""), working)
            }
            (Ok(base), Working::ReadOnly(working)) => {
                compare_text(base.as_deref().unwrap_or(""), working)
            }
        };
        let hunks = match result {
            Ok((hunks, endings)) => {
                let detail = if endings {
                    "Line endings only (LF, CRLF or final newline)".to_owned()
                } else if hunks.is_empty() {
                    "No text changes".to_owned()
                } else {
                    format!(
                        "{} {}",
                        hunks.len(),
                        if hunks.len() == 1 { "hunk" } else { "hunks" }
                    )
                };
                model.message.push_str(&format!(" · {detail}"));
                model.base_changes = hunks
                    .iter()
                    .filter_map(|hunk| {
                        (!hunk.before.is_empty())
                            .then_some((hunk.before.start as usize + 1, hunk.before.end as usize))
                    })
                    .collect();
                hunks
            }
            Err(reason) => {
                model.message.push_str(&format!(" · {reason}"));
                Vec::new()
            }
        };
        if matches!(self.text, Ok(None)) {
            model.message.push_str(" · No file in base");
        }
        Review { model, hunks }
    }
}

/// The editor supplies its current Rope snapshot only for an available source.
pub(super) enum Working<'a> {
    Unavailable(&'a str),
    Missing,
    Text(&'a ropey::Rope),
    ReadOnly(&'a str),
}

/// Result against one exact working revision.
pub(super) struct Review {
    pub model: ComparisonModel,
    pub hunks: Vec<Hunk>,
}

/// One checked replacement and the locations used to reveal its two sides.
pub(super) struct Hunk {
    before: Range<u32>,
    base_line: usize,
    after: Range<usize>,
    expected: String,
    working: Range<usize>,
    replacement: String,
    pub line: usize,
    deletion_line: usize,
}

impl Hunk {
    /// Returns the one-based base line nearest the start of the hunk.
    pub fn base_line(&self) -> usize {
        self.base_line
    }

    /// Checks a one-based working line, including the anchor of a deletion.
    pub fn contains(&self, line: usize) -> bool {
        (self.line..self.line + self.working.len().max(1)).contains(&line)
    }

    /// Pairs working lines with replaced base lines and marks excess deletions
    /// at the nearest surviving line.
    pub fn marks(&self) -> impl Iterator<Item = (usize, Kind)> {
        let old = self.before.len();
        let new = self.working.len();
        (0..new)
            .map(move |offset| {
                (
                    self.line + offset,
                    if offset < old {
                        Kind::Modified
                    } else {
                        Kind::Added
                    },
                )
            })
            .chain((old > new).then_some((self.deletion_line, Kind::Deleted)))
    }

    /// Encodes the exact zero-context range and bytes displayed by the editor.
    pub fn patch(&self) -> String {
        fn range(start: usize, count: usize) -> String {
            match count {
                0 => format!("{start},0"),
                1 => (start + 1).to_string(),
                _ => format!("{},{count}", start + 1),
            }
        }
        let old = range(self.before.start as usize, self.before.len());
        let new = range(self.working.start, self.working.len());
        let mut patch = format!("@@ -{old} +{new} @@");
        patch.push('\n');
        for (marker, text) in [('-', &self.replacement), ('+', &self.expected)] {
            for line in lines(text) {
                patch.push(marker);
                patch.push_str(line);
                if !line.ends_with('\n') {
                    patch.push_str("\n\\ No newline at end of file\n");
                }
            }
        }
        patch
    }

    /// A newer revision or a mismatching byte range requires a fresh result.
    pub fn revert(&self, session: &DocumentSession, revision: u64) -> Result<(), String> {
        let mut text = session.text();
        if session.revision() != revision
            || self.after.end > text.len()
            || text
                .try_slice(self.after.clone())
                .map_or(true, |part| part != self.expected.as_str())
        {
            return Err("The working hunk changed. Wait for the diff to refresh.".into());
        }
        text.remove(self.after.clone());
        text.insert(self.after.start, &self.replacement);
        session.replace(revision, text, Some(TextPoint::new(self.line, 1)))
    }
}

fn read_base(target: &Target) -> Result<Option<String>, String> {
    base_bytes(target)
        .map_err(|error| error.to_string())
        .and_then(|bytes| {
            bytes
                .map(|bytes| {
                    let text = String::from_utf8(bytes)
                        .map_err(|_| "Binary or non-UTF-8 base".to_owned())?;
                    if text.contains('\0') {
                        return Err("Binary base".into());
                    }
                    if lines(&text).count() > MAX_LINES {
                        return Err("Base exceeds the 20,000-line diff limit".into());
                    }
                    Ok(text)
                })
                .transpose()
        })
}

fn base_bytes(target: &Target) -> gix::Result<Option<Vec<u8>>> {
    let repo = gix::open(&target.root)?;
    let index = read_index(&repo, &AtomicBool::new(false))?;
    let mut attrs = repo.attributes(
        &index,
        gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
        gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        None,
    )?;
    let mut matches = attrs.selected_attribute_matches(["diff"]);
    attrs
        .at_path(&target.path, None)?
        .matching_attributes(&mut matches);
    if binary_attribute(&repo, &matches) {
        return Err(unavailable("Binary file (Git diff attribute)"));
    }
    let relative = target.renamed_from.as_ref().unwrap_or(&target.path);
    let id = if target.staged {
        let tree = repo.find_tree(repo.head_tree_id_or_empty()?.detach())?;
        let Some(entry) = tree.lookup_entry_by_path(relative)? else {
            return Ok(None);
        };
        if !entry.mode().is_blob() {
            return Err(unavailable("Base is not a regular Git blob"));
        }
        entry.object_id()
    } else {
        let key = BStr::new(relative.as_os_str().as_bytes());
        let Some(entry) =
            index.entry_by_path_and_stage(key, gix::index::entry::Stage::Unconflicted)
        else {
            if index.entry_by_path(key).is_some() || sparse_parent(&index, relative) {
                return Err(unavailable(
                    "Index base unavailable for this conflict or sparse path",
                ));
            }
            return Ok(None);
        };
        if entry
            .flags
            .contains(gix::index::entry::Flags::INTENT_TO_ADD)
        {
            return Ok(None);
        }
        if !matches!(
            entry.mode,
            gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE
        ) {
            return Err(unavailable("Base is not a regular Git blob"));
        }
        entry.id
    };
    if repo.find_header(id)?.size() > MAX_TEXT_BYTES as u64 {
        return Err(unavailable("Base exceeds the 1 MiB diff limit"));
    }
    Ok(Some(repo.find_blob(id)?.take_data()))
}

fn unavailable(message: &'static str) -> gix::Error {
    gix::Error::from_error(std::io::Error::other(message))
}

/// Encodes a single original side for the read-only patch component.
fn base_patch(text: &str) -> Arc<str> {
    let count = lines(text).count();
    let mut patch = format!("--- a/base\n+++ /dev/null\n@@ -1,{count} +0,0 @@\n");
    for line in lines(text) {
        write!(patch, "-{line}").expect("writes to String cannot fail");
    }
    if !text.ends_with('\n') {
        patch.push_str("\n\\ No newline at end of file\n");
    }
    patch.into()
}

fn compare_working(base: &str, working: &ropey::Rope) -> Result<(Vec<Hunk>, bool), &'static str> {
    if working.len() > MAX_TEXT_BYTES {
        return Err("Working text exceeds the 1 MiB diff limit");
    }
    compare_text(base, &working.to_string())
}

fn compare_text(base: &str, working: &str) -> Result<(Vec<Hunk>, bool), &'static str> {
    if working.len() > MAX_TEXT_BYTES {
        return Err("Working text exceeds the 1 MiB diff limit");
    }
    if working.contains('\0') {
        return Err("Binary working file");
    }
    calculate(base, working)
}

fn offsets(text: &str) -> Vec<usize> {
    let mut offset = 0;
    std::iter::once(0)
        .chain(lines(text).map(|line| {
            offset += line.len();
            offset
        }))
        .collect()
}

fn calculate(base: &str, working: &str) -> Result<(Vec<Hunk>, bool), &'static str> {
    if lines(working).count() > MAX_LINES {
        return Err("Working text exceeds the 20,000-line diff limit");
    }
    let input = InternedInput::new(base, working);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let before = offsets(base);
    let after = offsets(working);
    let mut hunks = Vec::new();
    for hunk in diff.hunks() {
        if hunks.len() == MAX_HUNKS {
            return Err("Diff exceeds the 2,000-hunk limit");
        }
        let range = after[hunk.after.start as usize]..after[hunk.after.end as usize];
        let replacement =
            &base[before[hunk.before.start as usize]..before[hunk.before.end as usize]];
        // At EOF without a final newline the editor's last line is the anchor.
        let last_line = after.len() - usize::from(!working.is_empty() && !working.ends_with('\n'));
        let line = (hunk.after.start as usize + 1).min(last_line);
        hunks.push(Hunk {
            base_line: (hunk.before.start as usize + 1).min((before.len() - 1).max(1)),
            before: hunk.before,
            expected: working[range.clone()].to_owned(),
            working: hunk.after.start as usize..hunk.after.end as usize,
            after: range,
            replacement: replacement.to_owned(),
            line,
            deletion_line: (hunk.after.end as usize + 1).min(last_line),
        });
    }
    let endings = !hunks.is_empty() && same_except_endings(base, working);
    Ok((hunks, endings))
}

fn same_except_endings(base: &str, working: &str) -> bool {
    let base = base.replace("\r\n", "\n");
    let working = working.replace("\r\n", "\n");
    base == working
        || (!base.ends_with('\n') && working.strip_suffix('\n') == Some(&base))
        || (!working.ends_with('\n') && base.strip_suffix('\n') == Some(&working))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use retrowork_platform::document_file::DocumentFile;
    use ropey::Rope;

    use super::*;
    use crate::git::repository::tests::{git, init, snapshot};

    fn target(root: &Path, path: &str, staged: bool, kind: Kind) -> Target {
        Target {
            root: root.into(),
            path: path.into(),
            staged,
            kind,
            renamed_from: None,
        }
    }

    #[test]
    fn reads_head_index_and_the_original_path_of_a_staged_rename() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        fs::write(root.join("a"), "HEAD\n").unwrap();
        git(root, &["add", "a"]);
        let added = Base::load(&target(root, "a", true, Kind::Added));
        let text = Rope::from("HEAD\n");
        let added = added.compare(&target(root, "a", true, Kind::Added), Working::Text(&text));
        assert!(added.model.message.contains("No file in base"));
        assert!(added.model.base_patch.is_none());
        assert_eq!(added.hunks.len(), 1);
        git(root, &["commit", "-m", "Original"]);
        git(root, &["mv", "a", "b"]);

        let status = snapshot(root);
        let file = &status.files[Path::new("b")];
        assert_eq!(file.staged, Some(Kind::Renamed));
        assert_eq!(file.renamed_from.as_deref(), Some(Path::new("a")));
        let mut renamed = target(root, "b", true, Kind::Renamed);
        renamed.renamed_from.clone_from(&file.renamed_from);
        let base = Base::load(&renamed);
        assert_eq!(base.text.as_ref().unwrap().as_deref(), Some("HEAD\n"));
        let unchanged = base.compare(&renamed, Working::Text(&text));
        assert!(unchanged.model.message.contains("Renamed from a to b"));
        assert!(unchanged.hunks.is_empty());

        fs::write(root.join("b"), "index\n").unwrap();
        git(root, &["add", "b"]);
        let index = target(root, "b", false, Kind::Modified);
        assert_eq!(read_base(&index).unwrap().as_deref(), Some("index\n"));
        assert_eq!(base.text.as_ref().unwrap().as_deref(), Some("HEAD\n"));

        let deleted = target(root, "a", true, Kind::Deleted);
        let deleted = Base::load(&deleted).compare(&deleted, Working::Missing);
        assert_eq!(deleted.hunks[0].replacement, "HEAD\n");
        assert_eq!(&*deleted.model.base_changes, &[(1, 1)]);
    }

    #[test]
    fn finds_a_staged_rename_with_edits_and_compares_the_original_head_blob() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        let original = (1..=12)
            .map(|line| format!("unchanged line {line}\n"))
            .collect::<String>();
        fs::write(root.join("before"), &original).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Original"]);
        git(root, &["mv", "before", "after"]);
        let edited = original.replace("unchanged line 5\n", "edited line 5\n");
        fs::write(root.join("after"), &edited).unwrap();
        git(root, &["add", "after"]);

        let status = snapshot(root);
        let file = &status.files[Path::new("after")];
        assert_eq!(file.staged, Some(Kind::Renamed));
        assert_eq!(file.renamed_from.as_deref(), Some(Path::new("before")));
        let mut target = target(root, "after", true, Kind::Renamed);
        target.renamed_from.clone_from(&file.renamed_from);
        let result = Base::load(&target).compare(&target, Working::Text(&Rope::from(edited)));
        assert_eq!(result.hunks.len(), 1);
        assert_eq!(result.hunks[0].replacement, "unchanged line 5\n");
    }

    #[test]
    fn reports_binary_and_bounded_inputs_instead_of_an_empty_diff() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        for (name, contents) in [
            ("binary", vec![0, 0xff]),
            ("large", vec![b'x'; MAX_TEXT_BYTES + 1]),
            ("many", "\n".repeat(MAX_LINES + 1).into_bytes()),
            ("attribute", b"valid UTF-8".to_vec()),
        ] {
            fs::write(root.join(name), contents).unwrap();
        }
        fs::write(root.join(".gitattributes"), "attribute -diff\n").unwrap();
        git(root, &["add", "."]);
        for (name, label) in [
            ("binary", "Binary or non-UTF-8 base"),
            ("large", "1 MiB diff limit"),
            ("many", "20,000-line diff limit"),
            ("attribute", "Binary file"),
        ] {
            let target = target(root, name, false, Kind::Modified);
            let result = Base::load(&target).compare(&target, Working::Missing);
            assert!(
                result.model.message.contains(label),
                "{}",
                result.model.message
            );
            assert!(result.hunks.is_empty());
        }
        assert!(compare_text("", "a\0b").is_err());
        assert!(compare_working("", &Rope::from("x".repeat(MAX_TEXT_BYTES + 1))).is_err());
    }

    #[test]
    fn reverts_exact_line_endings_and_rejects_stale_or_mismatched_text() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source.txt");
        fs::write(&path, "é\nend").unwrap();
        let session = DocumentSession::new(DocumentFile::open(path, 100).unwrap());
        let (hunks, endings) = calculate("é\r\nend\r\n", "é\nend").unwrap();
        assert!(endings);
        assert_eq!(hunks.len(), 1);
        session.edit(Rope::from("ê\nend"));
        assert!(hunks[0].revert(&session, 0).is_err());
        assert!(hunks[0].revert(&session, session.revision()).is_err());
        assert_eq!(session.text(), "ê\nend");

        let (fresh, _) = calculate("é\r\nend\r\n", "ê\nend").unwrap();
        fresh[0].revert(&session, session.revision()).unwrap();
        assert_eq!(session.text(), "é\r\nend\r\n");
        assert_eq!(session.replacements(), 1);
        assert!(!calculate("x\n", "x\n\n").unwrap().1);
    }
}
