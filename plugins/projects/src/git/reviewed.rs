//! What is left to review of the files that changed since an older commit.
//!
//! The texts are read beside the files. What the user reviewed of them stays on
//! their own computer, so the two come together there.

use std::{collections::BTreeMap, sync::Arc};

use retrowork_host::{
    once::OnceEach,
    place::Place,
    work::{Lost, Question},
};
use retrowork_platform::{changes::Staged, review::ReviewFile};
use serde::{Deserialize, Serialize};

use super::{comparison::Differing, marks::Mark, review::changes};

/// A file of a comparison, with what the user reviewed of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Compared {
    /// The file with all changes. Those that were reviewed are checked.
    pub(crate) file: Arc<ReviewFile>,
    /// The file with what is left to review.
    pub(crate) open: Arc<ReviewFile>,
    pub(crate) source: Arc<Differing>,
    pub(crate) marked: Option<Arc<Mark>>,
}

impl Compared {
    /// Tells what is left to review of the file.
    pub(crate) fn new(source: Arc<Differing>, marked: Option<Arc<Mark>>) -> Self {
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
}

/// Finds out what is left to review of files that have marks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FindLeft(pub(crate) OnceEach<Vec<(Arc<Differing>, Arc<Mark>)>>);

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
