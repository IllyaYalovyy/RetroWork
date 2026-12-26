//! Keeps durable breakpoint lines in sync with the editor's live gutter anchors.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use retrowork_platform::{
    CommandContext, CommandError, DocumentId, GutterClick, GutterMark, GutterShape,
    document_file::moved_path, document_session::DocumentSession,
};
use retrowork_projects::ProjectWorkspace;

use super::MODULE_ID;

pub(super) const KIND: &str = "breakpoint";
/// What a breakpoint says of itself: without a debug session, and once the
/// debugger could or could not place it in the program.
pub(super) const SET: &str = "Breakpoint";
pub(super) const VERIFIED: &str = "Verified breakpoint";
pub(super) const UNVERIFIED: &str = "Unverified breakpoint";
const MAX_FILES: usize = 48;
const MAX_LINES: usize = 128;

pub(super) type Lines = BTreeMap<PathBuf, BTreeSet<usize>>;
pub(super) type Saved = BTreeMap<PathBuf, Lines>;

/// The debugger's requested lines, indexed by workspace and absolute source path.
#[derive(Default)]
pub(super) struct Breakpoints {
    pub(super) saved: Saved,
    open: BTreeMap<DocumentId, (PathBuf, PathBuf, u64)>,
}

impl Breakpoints {
    fn project(workspace: &ProjectWorkspace, path: &Path) -> Option<PathBuf> {
        if path.to_str().is_none() || path.extension().is_none_or(|extension| extension != "rs") {
            return None;
        }
        path.ancestors().skip(1).find_map(|dir| {
            workspace
                .project_for_package("cargo", dir)
                .map(|project| project.root.clone())
        })
    }

    pub(super) fn target(
        workspace: &ProjectWorkspace,
        source: &DocumentSession,
    ) -> Option<PathBuf> {
        Self::project(workspace, &source.path())
    }

    pub(super) fn toggle(
        &mut self,
        click: GutterClick,
        workspace: &ProjectWorkspace,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let source = cx
            .shell
            .document(click.document)
            .and_then(|document| document.provider.session())
            .ok_or_else(|| {
                CommandError::failed("open a Rust source file to toggle a breakpoint")
            })?;
        let root = Self::target(workspace, &source).ok_or_else(|| {
            CommandError::failed("open the source's Cargo project to toggle a breakpoint")
        })?;
        let file = source.path();
        let lines = self.saved.get(&root).and_then(|files| files.get(&file));
        let marked = lines.is_some_and(|lines| lines.contains(&click.line));
        if marked {
            cx.remove_gutter_mark(click.document, click.revision, click.line, KIND)?;
        } else {
            if lines.is_some_and(|lines| lines.len() >= MAX_LINES)
                || (lines.is_none()
                    && self.saved.values().map(BTreeMap::len).sum::<usize>() >= MAX_FILES)
            {
                return Err(CommandError::failed(
                    "the breakpoint limit has been reached",
                ));
            }
            mark(click.document, click.revision, click.line, SET, cx)?;
        }
        self.record(root, file, &source);
        cx.shell.trace_mut().record(
            "debug.breakpoint",
            format!(
                "{} line {}",
                if marked { "removed" } else { "added" },
                click.line
            ),
        );
        Ok(())
    }

    /// Updates anchors and returns the files whose open source was edited.
    pub(super) fn update_documents(
        &mut self,
        workspace: &ProjectWorkspace,
        cx: &mut CommandContext<'_>,
    ) -> Vec<PathBuf> {
        let mut edited = Vec::new();
        let documents: Vec<_> = cx
            .shell
            .documents()
            .iter()
            .filter_map(|document| Some((document.id, document.provider.session()?)))
            .collect();
        self.open
            .retain(|id, _| documents.iter().any(|(open, _)| open == id));
        for (id, source) in documents {
            let file = source.path();
            let Some(root) = Self::target(workspace, &source) else {
                continue;
            };
            let revision = source.revision();
            match self.open.get(&id) {
                Some((previous_root, previous_file, previous_revision))
                    if previous_root == &root && previous_file == &file =>
                {
                    if revision != *previous_revision {
                        self.record(root.clone(), file.clone(), &source);
                        edited.push(file.clone());
                    }
                }
                _ => {
                    if let Some(lines) = self.saved.get(&root).and_then(|files| files.get(&file)) {
                        for &line in lines {
                            let _ = mark(id, revision, line, SET, cx);
                        }
                    }
                }
            }
            self.open.insert(id, (root, file, revision));
        }
        edited
    }

    /// Keeps the breakpoints of files that moved.
    pub(super) fn moved(&mut self, source: &Path, destination: &Path) {
        let follow = |file: PathBuf| moved_path(&file, source, destination).unwrap_or(file);
        for files in self.saved.values_mut() {
            *files = (std::mem::take(files).into_iter())
                .map(|(file, lines)| (follow(file), lines))
                .collect();
        }
        for (_, file, _) in self.open.values_mut() {
            *file = follow(std::mem::take(file));
        }
    }

    fn record(&mut self, root: PathBuf, file: PathBuf, source: &DocumentSession) {
        let lines: BTreeSet<_> = source
            .gutter_marks()
            .iter()
            .filter(|mark| mark.owner.as_str() == MODULE_ID && mark.mark.kind == KIND)
            .map(|mark| mark.mark.line)
            .collect();
        if lines.is_empty() {
            if let Some(files) = self.saved.get_mut(&root) {
                files.remove(&file);
                if files.is_empty() {
                    self.saved.remove(&root);
                }
            }
        } else {
            self.saved.entry(root).or_default().insert(file, lines);
        }
    }

    /// Restores a bounded snapshot. Invalid saved rows are omitted.
    pub(super) fn restore(&mut self, snapshot: Saved) {
        self.saved.clear();
        let mut files_left = MAX_FILES;
        for (root, files) in snapshot {
            if !root.is_absolute() {
                continue;
            }
            let mut restored = Lines::new();
            for (file, lines) in files {
                if files_left == 0 {
                    break;
                }
                if !file.is_absolute() {
                    continue;
                }
                let lines: BTreeSet<_> = lines
                    .into_iter()
                    .filter(|&line| line != 0)
                    .take(MAX_LINES)
                    .collect();
                if !lines.is_empty() {
                    restored.insert(file, lines);
                    files_left -= 1;
                }
            }
            if !restored.is_empty() {
                self.saved.insert(root, restored);
            }
        }
        self.open.clear();
    }
}

pub(super) fn mark(
    document: DocumentId,
    revision: u64,
    line: usize,
    description: &str,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    cx.set_gutter_mark_with_tone(
        document,
        revision,
        GutterMark {
            line,
            kind: KIND.into(),
            description: description.into(),
            shape: GutterShape::Disc,
        },
        if description == UNVERIFIED {
            retrowork_platform::Tone::Muted
        } else {
            retrowork_platform::Tone::Error
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoints_stay_in_a_file_that_moves() {
        let root = Path::new("/app");
        let set = |file: &str| Saved::from([(root.into(), [(root.join(file), [3].into())].into())]);
        let mut breakpoints = Breakpoints {
            saved: set("src/parser/tree.rs"),
            ..Breakpoints::default()
        };
        breakpoints.moved(&root.join("src/parser"), &root.join("src/syntax"));
        assert_eq!(breakpoints.saved, set("src/syntax/tree.rs"));
    }
}
