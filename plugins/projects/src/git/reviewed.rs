//! What is left to review of the files that changed since an older commit.
//!
//! The texts are read beside the files. What the user reviewed of them stays on
//! their own computer, so the two come together there.

use std::{collections::BTreeMap, ops::Range, sync::Arc};

use retrowork_host::{
    once::OnceEach,
    place::Place,
    work::{Lost, Question},
};
use retrowork_platform::{
    changes::{Staged, take_changes},
    review::{FileChange, ReviewFile},
};
use serde::{Deserialize, Serialize};

use super::{
    comparison::{Difference, Differing},
    marks::{Branch, Mark, Marks},
    review::changes,
};

/// The files of a worktree that changed since an older commit, with what the user
/// reviewed of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Comparison {
    /// The branch that the marks belong to.
    pub(super) branch: Branch,
    pub(super) files: Vec<Compared>,
    /// Which files are missing from the list.
    pub(super) note: Option<String>,
}

impl Comparison {
    /// Works the `marks` of `branch` into `difference`. That was done before for the
    /// files that `known` finds by their ids. The question about the others with marks
    /// comes back if there are any, as it takes long for large texts.
    pub(super) fn new<'k>(
        difference: &Difference,
        branch: &Branch,
        marks: &Marks,
        known: impl Fn(&str) -> Option<&'k Compared>,
    ) -> Result<Self, FindLeft> {
        let mut unknown = Vec::new();
        let mut files = Vec::new();
        for source in &difference.files {
            let marked = marks.in_file(branch, &source.file);
            let before = known(&source.file.id)
                .filter(|known| known.source == *source && known.marked == marked);
            match (before, marked) {
                (Some(before), _) => files.push(before.clone()),
                (None, None) => files.push(Compared::new(Arc::clone(source), None)),
                (None, Some(mark)) => unknown.push((Arc::clone(source), mark)),
            }
        }
        if !unknown.is_empty() {
            return Err(FindLeft(OnceEach(unknown)));
        }
        Ok(Self {
            branch: branch.clone(),
            files,
            note: difference.note.clone(),
        })
    }

    /// Takes over the marks that the user changed in it.
    pub(super) fn follow(&mut self, marks: &Marks) {
        for compared in &mut self.files {
            let marked = marks.in_file(&self.branch, &compared.file);
            if marked != compared.marked {
                *compared = Compared::new(Arc::clone(&compared.source), marked);
            }
        }
    }

    pub(super) fn file(&self, id: &str) -> Option<&Compared> {
        self.files.iter().find(|compared| compared.file.id == id)
    }

    pub(super) fn file_mut(&mut self, id: &str) -> Option<&mut Compared> {
        (self.files.iter_mut()).find(|compared| compared.file.id == id)
    }
}

/// A file of a comparison, with what the user reviewed of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Compared {
    /// The file with all changes. Those that were reviewed are checked.
    pub(super) file: Arc<ReviewFile>,
    /// The file with what is left to review.
    pub(super) open: Arc<ReviewFile>,
    source: Arc<Differing>,
    marked: Option<Arc<Mark>>,
}

impl Compared {
    /// Tells what is left to review of the file.
    fn new(source: Arc<Differing>, marked: Option<Arc<Mark>>) -> Self {
        let Some(mark) = &marked else {
            return Self {
                file: Arc::clone(&source.file),
                open: Arc::clone(&source.file),
                source,
                marked,
            };
        };
        let (base, working) = (&source.base, &source.working);
        let mut file = ReviewFile::clone(&source.file);
        let (kept, lines) = match file.problem {
            None => mark.apply(base, working),
            Some(_) => (file.base.clone(), Staged::No),
        };
        let has_seen = source.facts.is_subset(&mark.facts);
        let has_lines = file.problem.is_none() && base != working;
        file.state = match (lines, has_seen) {
            (Staged::Yes, false) => Staged::Partly,
            (Staged::No, true) if !has_lines && !source.facts.is_empty() => Staged::Yes,
            (lines, _) => lines,
        };
        file.checked = kept;
        let mut open = file.clone();
        if file.state != Staged::No {
            open.state = Staged::No;
            open.base.clone_from(&file.checked);
            open.changes = changes(file.whitespace, &open.base, &open.working);
        }
        Self {
            file: Arc::new(file),
            open: Arc::new(open),
            source,
            marked,
        }
    }

    /// Takes `text` for the one on disk, which is about to have it.
    pub(super) fn expect(&mut self, text: Arc<str>) {
        if self.file.problem.is_none() && self.source.working.as_ref() != Some(&text) {
            let mut source = Differing::clone(&self.source);
            let file = Arc::make_mut(&mut source.file);
            file.working = Some(text);
            if file.change == FileChange::Unchanged {
                file.change = FileChange::Modified;
            }
            file.changes = changes(file.whitespace, &file.base, &file.working);
            source.working.clone_from(&file.working);
            *self = Self::new(Arc::new(source), self.marked.clone());
        }
    }

    /// The marks once the changes that touch `lines` are reviewed, or all of
    /// them without lines. Returns `None` when the lines have no change.
    pub(super) fn check(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
        let (base, working) = (&self.source.base, &self.source.working);
        let mut mark = self.mark();
        let mut is_all = true;
        if self.file.problem.is_none() {
            let seen = match (lines, working) {
                (Some(lines), Some(text)) => {
                    let (kept, _) = mark.apply(base, working);
                    let (whitespace, kept) = (self.file.whitespace, kept.unwrap_or_default());
                    let next = take_changes(whitespace, &kept, text, lines)?;
                    // The user does not see what is left then.
                    if whitespace.line_changes(&next, text).is_empty() {
                        working.clone()
                    } else {
                        Some(next.into())
                    }
                }
                _ => working.clone(),
            };
            is_all = seen == *working;
            mark = mark.next(base, working, seen);
        }
        // The user saw the rest of the file as well, once no lines are left.
        if is_all {
            mark.facts.extend(self.source.facts.iter().cloned());
        }
        Some(mark)
    }

    /// The marks without those of the changes that touch `lines` of the older
    /// text, or without all that this comparison shows. Returns `None` when none
    /// is left.
    pub(super) fn uncheck(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
        let (base, working) = (&self.source.base, &self.source.working);
        let mut mark = self.mark();
        if self.file.problem.is_none() {
            let kept = lines.and_then(|_| mark.apply(base, working).0);
            let seen = match (lines, base, kept) {
                (Some(lines), Some(base), Some(kept)) => {
                    let next = take_changes(self.file.whitespace, &kept, base, lines);
                    Some(next.map_or(kept, Arc::from))
                }
                _ => base.clone(),
            };
            mark = mark.next(base, working, seen);
        }
        if lines.is_none() {
            mark.facts.retain(|fact| !self.source.facts.contains(fact));
        }
        (mark.old != mark.new || !mark.facts.is_empty()).then_some(mark)
    }

    fn mark(&self) -> Mark {
        (self.marked.as_ref()).map_or_else(Mark::default, |mark| Mark::clone(mark))
    }
}

/// Finds out what is left to review of files that have marks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FindLeft(OnceEach<Vec<(Arc<Differing>, Arc<Mark>)>>);

impl Question for FindLeft {
    const NAME: &'static str = "find what is left to review";
    /// The files by their ids, or why the work was lost.
    type Answer = Result<OnceEach<BTreeMap<String, Compared>>, String>;

    fn answer(self, _: &Place) -> Self::Answer {
        let files = self.0.0.into_iter();
        let compared = files.map(|(source, mark)| {
            let id = source.file.id.clone();
            (id, Compared::new(source, Some(mark)))
        });
        Ok(OnceEach(compared.collect()))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
