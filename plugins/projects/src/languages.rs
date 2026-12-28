//! What other modules know of the sources in a language.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use retrowork_host::{
    files::Files,
    place::Place,
    work::{Lost, Question, Works},
};
use retrowork_platform::host::Host;
use serde::{Deserialize, Serialize};

use crate::{Location, ProjectWorkspace};

/// Reads the sources in a language.
#[derive(Clone, Copy)]
pub struct Language {
    /// Returns the part of a source that its tests can check: no tests, no
    /// comments, and the same for texts that only differ in their layout.
    pub tested_code: fn(&str) -> String,
    /// Returns the sources that only the tests need of the program or library
    /// with this main file.
    pub test_files: fn(&Files, &Path) -> BTreeSet<PathBuf>,
    /// Returns the rule that does to other code what turned the first text into
    /// the second one, as the language server understands it. There is none if
    /// more than one expression or type is different.
    pub rule: fn(&str, &str) -> Option<String>,
    /// Returns where the program or library with this main file declares the test
    /// with this full name.
    pub test_place: fn(&Files, &Path, &str, ReadSource<'_>) -> Option<Location>,
}

/// Returns the text of a source, which can be one that is not saved yet.
pub type ReadSource<'a> = &'a dyn Fn(&Path) -> Option<String>;

/// A language with the extension of its files.
#[derive(Clone, Copy)]
struct Shared(&'static str, Language);

/// Adds the language of the sources with this file extension. For a module to call in
/// [`Module::works`](retrowork_platform::Module::works).
pub fn share_language(works: &mut Works, extension: &'static str, language: Language) {
    works.share(Shared(extension, language));
}

/// All languages, by the extension of their files.
pub(crate) fn languages(host: &Host) -> BTreeMap<&'static str, Language> {
    let shared = host.shared::<Shared>().into_iter();
    shared
        .map(|Shared(extension, language)| (extension, language))
        .collect()
}

/// The language of the source `file`, if a module knows it.
pub(crate) fn language(place: &Place, file: &Path) -> Option<Language> {
    let extension = file.extension()?;
    (place.shared::<Shared>())
        .find(|Shared(known, _)| extension == *known)
        .map(|Shared(_, language)| *language)
}

/// Asks where a program or library declares a test.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindTest {
    /// Its main file.
    pub(crate) main: PathBuf,
    /// The full name of the test.
    pub(crate) name: String,
    /// The texts that are not saved yet, by file.
    pub(crate) unsaved: BTreeMap<PathBuf, String>,
}

impl Question for FindTest {
    const NAME: &'static str = "find a test";
    type Answer = Result<Option<Location>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let read = |file: &Path| match self.unsaved.get(file) {
            Some(text) => Some(text.clone()),
            None => files.read_to_string(file).ok(),
        };
        let language = language(place, &self.main);
        Ok(language.and_then(|it| (it.test_place)(files, &self.main, &self.name, &read)))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

impl ProjectWorkspace {
    /// The language of the source `file`, if a module knows it.
    pub(crate) fn language(&self, file: &Path) -> Option<Language> {
        self.languages.get(file.extension()?.to_str()?).copied()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::files::{FileSystem as _, Memory};

    use super::*;

    #[test]
    fn a_test_is_found_in_the_text_that_is_not_saved_yet() {
        let language = Language {
            tested_code: str::to_owned,
            test_files: |_, _| BTreeSet::new(),
            rule: |_, _| None,
            test_place: |_, main, name, read| {
                let row = read(main)?.lines().position(|line| line == name)?;
                Some(Location {
                    file: main.to_owned(),
                    line: row + 1,
                    column: 1,
                })
            },
        };
        let mut works = Works::default();
        share_language(&mut works, "txt", language);
        let files = Memory::new();
        for main in ["/main.txt", "/main.other"] {
            files.write(Path::new(main), b"saved\n").unwrap();
        }
        let place = Place::without_programs(Arc::new(files), works);
        let line = |main: &str, name: &str, unsaved: Option<&str>| {
            let main = PathBuf::from(main);
            let unsaved = unsaved.map(|text| (main.clone(), text.to_owned()));
            let find = FindTest {
                main,
                name: name.to_owned(),
                unsaved: unsaved.into_iter().collect(),
            };
            find.answer(&place).unwrap().map(|found| found.line)
        };
        assert_eq!(line("/main.txt", "saved", None), Some(1));
        assert_eq!(line("/main.txt", "typed", None), None);
        assert_eq!(line("/main.txt", "typed", Some("saved\ntyped\n")), Some(2));
        // Nobody knows the language of this one.
        assert_eq!(line("/main.other", "saved", None), None);
    }
}
