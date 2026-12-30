//! Marks the lines of the text in front that Git does not have as they are.

use std::{path::PathBuf, sync::Arc};

use retrowork_host::work::Told;

use super::*;
use crate::git::{
    lines::{ChangedLines, CompareLines, Edited},
    repository::{Baseline, MAX_TEXT_BYTES},
};

/// A text in an editor.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
}

/// What Git has of a file, if it can be compared, or why that is not known.
type Known = Result<Option<Arc<Baseline>>, String>;

/// The text in front and what its lines are compared with.
#[derive(Default)]
pub(super) struct Lines {
    source: Option<Source>,
    /// What Git has of the file, once it told that.
    baseline: Option<Known>,
    comparer: Option<Running<Edited>>,
    /// The number of the last text to compare.
    number: u64,
    /// The file that the marks of each open document are about.
    marked: BTreeMap<DocumentId, PathBuf>,
    /// The text that was marked last.
    compared: Option<(DocumentId, u64)>,
}

impl Lines {
    /// What Git has of the file in front, once it told that.
    pub(super) fn baseline(&self) -> Option<&Known> {
        self.baseline.as_ref()
    }

    /// Whether the marks of a document are about its text with this revision.
    pub(super) fn are_of(&self, document: DocumentId, revision: u64) -> bool {
        self.compared == Some((document, revision))
    }

    /// Why the text in front has no marks.
    pub(super) fn problem(&self) -> Option<&str> {
        self.baseline.as_ref()?.as_ref().err().map(String::as_str)
    }
}

impl Git {
    /// Compares the text in front again when it is another one.
    pub(super) fn follow_lines(&self, cx: &mut CommandContext<'_>) {
        let front = cx.shell.active_document().and_then(|document| {
            Some(Source {
                document: document.id,
                path: document.backing_file()?.to_owned(),
                revision: document.provider.session()?.revision(),
            })
        });
        let mut lines = self.lines.borrow_mut();
        if lines.source == front {
            return;
        }
        let path = |source: &Option<Source>| source.as_ref().map(|source| source.path.clone());
        if path(&lines.source) != path(&front) {
            lines.baseline = None;
        }
        lines.source = front;
        (lines.marked).retain(|document, _| cx.shell.document(*document).is_some());
        // Marks of the same file stay: the platform moves them with each edit until new
        // ones replace them.
        if let Some(Source { document, path, .. }) = lines.source.clone()
            && (lines.marked.insert(document, path.clone())).is_some_and(|before| before != path)
        {
            let _ = cx.clear_gutter_marks(document);
        }
        drop(lines);
        self.compare_lines(cx);
    }

    /// Takes what Git has of the file at `path`.
    pub(super) fn take_baseline(
        &self,
        path: &Path,
        read: Result<Option<Baseline>, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let mut lines = self.lines.borrow_mut();
        if (lines.source.as_ref()).is_some_and(|source| source.path == path) {
            lines.baseline = Some(read.map(|read| read.map(Arc::new)));
            drop(lines);
            self.compare_lines(cx);
        }
    }

    /// Has the text in front compared with what Git has of it. An answer about an
    /// earlier text does not count any more.
    fn compare_lines(&self, cx: &mut CommandContext<'_>) {
        let mut lines = self.lines.borrow_mut();
        lines.number += 1;
        let (Some(source), Some(known)) = (lines.source.clone(), &lines.baseline) else {
            return;
        };
        let document = cx.shell.document(source.document);
        let Some(session) = document.and_then(|document| document.provider.session()) else {
            return;
        };
        let text = session.text();
        let baseline = match known {
            Ok(Some(baseline)) if text.len() <= MAX_TEXT_BYTES => Arc::clone(baseline),
            _ => {
                drop(lines);
                return self.show_lines(&source, Vec::new(), cx);
            }
        };
        if !(lines.comparer.as_ref()).is_some_and(Running::is_running) {
            lines.comparer = Some(self.comparer());
        }
        let edited = Edited {
            number: lines.number,
            text: text.into(),
            baseline,
        };
        if let Some(comparer) = &lines.comparer {
            comparer.send(edited);
        }
    }

    fn comparer(&self) -> Running<Edited> {
        self.own.start(CompareLines, |told, cx| {
            let Some(git) = cx.services.get::<Git>() else {
                return;
            };
            match told {
                Told::Event(ChangedLines { number, lines }) => {
                    let source = {
                        let known = git.lines.borrow();
                        (known.source.clone()).filter(|_| known.number == number)
                    };
                    if let Some(source) = source {
                        git.show_lines(&source, lines, cx);
                    }
                }
                Told::Ended(answer) => {
                    if let Err(reason) = answer {
                        git.lines.borrow_mut().baseline = Some(Err(reason));
                    }
                }
            }
        })
    }

    /// Marks `lines` in `source`, unless that has another text by now.
    fn show_lines(&self, source: &Source, lines: Vec<(usize, Kind)>, cx: &mut CommandContext<'_>) {
        let &Source {
            document, revision, ..
        } = source;
        let session = cx.shell.document(document);
        let session = session.and_then(|document| document.provider.session());
        if session.is_none_or(|session| session.revision() != revision) {
            return;
        }
        self.lines.borrow_mut().compared = Some((document, revision));
        let _ = cx.clear_gutter_marks(document);
        for (line, kind) in lines {
            let (tone, shape) = match kind {
                Kind::Added => (Tone::Success, GutterShape::Bar),
                Kind::Modified => (Tone::Info, GutterShape::Bar),
                Kind::Deleted => (Tone::Error, GutterShape::Gap),
                _ => continue,
            };
            let mark = GutterMark {
                line,
                kind: review::mark_kind(kind),
                description: format!("{}, not staged", kind.label()),
                shape,
            };
            let marked = cx.set_gutter_mark_with_tone(document, revision, mark, tone);
            if marked.is_err() {
                break;
            }
        }
    }
}
