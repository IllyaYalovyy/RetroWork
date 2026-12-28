//! The texts of sources that editors have not saved yet, for works that read sources.

use std::{
    collections::{BTreeMap, HashMap},
    mem,
    path::{Path, PathBuf},
};

use retrowork_host::RawPath;
use ropey::Rope;
use serde::{Deserialize, Serialize};

use crate::{DocumentId, EditorText, Shell};

/// Tells whether a text in an editor is still the same.
pub type Revision = (DocumentId, u64);

/// The text of each source that an editor has not saved yet. It counts in place of what
/// the disk has.
pub type UnsavedTexts = HashMap<PathBuf, (Revision, Rope)>;

/// The unsaved sources whose paths pass the test.
pub fn unsaved_texts(shell: &Shell, is_wanted: impl Fn(&Path) -> bool) -> UnsavedTexts {
    (shell.documents().iter())
        .filter_map(|document| {
            let file = document.backing_file().filter(|file| is_wanted(file))?;
            let session = document.provider.analysis_session()?;
            let revision = (document.id, session.revision());
            (session.status().dirty).then(|| (file.to_owned(), (revision, session.text())))
        })
        .collect()
}

/// Changes the texts that a long-lived work keeps to those that are not saved now. Only
/// what is new travels with it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsavedNews(BTreeMap<RawPath, (Revision, Option<EditorText>)>);

impl UnsavedNews {
    /// Changes `texts`, which are those of the news before.
    pub fn apply(self, texts: &mut UnsavedTexts) {
        texts.retain(|file, _| self.0.contains_key(file.as_path()));
        for (file, (revision, text)) in self.0 {
            if let Some(EditorText(text)) = text {
                texts.insert(file.into(), (revision, text));
            }
        }
    }
}

/// Remembers which texts one work was told.
#[derive(Debug, Default)]
pub struct ToldTexts(HashMap<PathBuf, Revision>);

impl ToldTexts {
    /// What the work has to hear, so that it knows all of `texts` and no others.
    pub fn news(&mut self, texts: UnsavedTexts) -> UnsavedNews {
        let told = mem::take(&mut self.0);
        let news = texts.into_iter().map(|(file, (revision, text))| {
            let is_told = told.get(&file) == Some(&revision);
            self.0.insert(file.clone(), revision);
            let text = (!is_told).then_some(EditorText(text));
            (file.into(), (revision, text))
        });
        UnsavedNews(news.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_work_hears_each_text_once() {
        let text = |count: u64, text: &str| ((DocumentId(1), count), Rope::from_str(text));
        let (one, two) = (PathBuf::from("/one.rs"), PathBuf::from("/two.rs"));
        let mut told = ToldTexts::default();
        let mut known = UnsavedTexts::new();

        let texts: UnsavedTexts = [(one.clone(), text(1, "a")), (two.clone(), text(1, "b"))].into();
        told.news(texts.clone()).apply(&mut known);
        assert_eq!(known, texts);

        // One goes on, and the other one stays as it is.
        let texts: UnsavedTexts = [(one.clone(), text(2, "c")), (two.clone(), text(1, "b"))].into();
        let news = told.news(texts.clone());
        assert_eq!(news.0[one.as_path()].1, Some(Rope::from_str("c").into()));
        assert_eq!(news.0[two.as_path()].1, None);
        news.apply(&mut known);
        assert_eq!(known, texts);

        // A saved one is told again when it has another text.
        told.news(UnsavedTexts::new()).apply(&mut known);
        assert!(known.is_empty());
        let texts: UnsavedTexts = [(two, text(1, "b"))].into();
        told.news(texts.clone()).apply(&mut known);
        assert_eq!(known, texts);
    }
}
