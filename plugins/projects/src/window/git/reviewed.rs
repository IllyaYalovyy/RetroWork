//! What the user reviewed of the files that a review shows.

use std::{ops::Range, sync::Arc};

use retrowork_host::once::OnceEach;
use retrowork_platform::{changes::take_changes, review::FileChange};

use super::marks::Marks;
use crate::git::{
    comparison::{Difference, Differing},
    marks::{Branch, Mark},
    review::changes,
    reviewed::{Compared, FindLeft},
};

/// The files of a worktree that changed since an older commit, with what the user
/// reviewed of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Comparison {
    /// The branch that the marks belong to.
    pub(crate) branch: Branch,
    pub(crate) files: Vec<Compared>,
    /// Which files are missing from the list.
    pub(crate) note: Option<String>,
}

impl Comparison {
    /// Works the `marks` of `branch` into `difference`. That was done before for the
    /// files that `known` finds by their ids. The question about the others with marks
    /// comes back if there are any, as it takes long for large texts.
    pub(crate) fn new<'k>(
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
    pub(crate) fn follow(&mut self, marks: &Marks) {
        for compared in &mut self.files {
            let marked = marks.in_file(&self.branch, &compared.file);
            if marked != compared.marked {
                *compared = Compared::new(Arc::clone(&compared.source), marked);
            }
        }
    }

    pub(crate) fn file(&self, id: &str) -> Option<&Compared> {
        self.files.iter().find(|compared| compared.file.id == id)
    }

    pub(crate) fn file_mut(&mut self, id: &str) -> Option<&mut Compared> {
        (self.files.iter_mut()).find(|compared| compared.file.id == id)
    }
}

impl Compared {
    /// Takes `text` for the one on disk, which is about to have it.
    pub(crate) fn expect(&mut self, text: Arc<str>) {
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
    pub(crate) fn check(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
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
    pub(crate) fn uncheck(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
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
