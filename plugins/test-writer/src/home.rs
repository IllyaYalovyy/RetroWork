//! Finds the place for the tests of a function.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use retrowork_host::{
    files::Files,
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

use crate::test_code::{self, Section};

/// Asks where the tests of the functions in a file are.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindHome {
    /// The project folder.
    pub(crate) root: PathBuf,
    pub(crate) file: PathBuf,
    pub(crate) text: String,
    /// The texts that are not on disk yet, by file.
    pub(crate) unsaved: BTreeMap<PathBuf, String>,
}

/// The place for tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Home {
    pub(crate) file: PathBuf,
    pub(crate) section: Section,
    /// What the tests there import.
    pub(crate) imports: Vec<String>,
}

impl Question for FindHome {
    const NAME: &'static str = "find the tests of a file";
    type Answer = Result<Home, String>;

    fn answer(mut self, place: &Place) -> Self::Answer {
        let files = place.files();
        let (file, section, text) = match test_code::tests_file(files, &self.file, &self.text) {
            None => (self.file, Section::Braces, self.text),
            Some(file) if !file.starts_with(&self.root) => {
                return Err("The tests of this file are outside of the project".into());
            }
            Some(file) => {
                let text = self.unsaved.remove(&file);
                let text = text.map_or_else(|| read(files, &file), Ok)?;
                (file, Section::File, text)
            }
        };
        Ok(Home {
            imports: test_code::imports(&text, section),
            file,
            section,
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The text of `file` on disk.
pub(crate) fn read(files: &Files, file: &Path) -> Result<String, String> {
    (files.read_to_string(file)).map_err(|error| format!("Cannot read {}: {error}", file.display()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::{
        files::{FileSystem as _, Memory},
        work::Works,
    };

    use super::*;

    #[test]
    fn tests_are_where_the_file_says_and_import_what_is_typed_there() {
        let files = Memory::new();
        files.create_dir_all(Path::new("/project/src")).unwrap();
        let saved = b"use std::fs;\n";
        (files.write(Path::new("/project/src/tests.rs"), saved)).unwrap();
        files.write(Path::new("/elsewhere.rs"), saved).unwrap();
        (files.write(Path::new("/project/src/odd.rs"), b"\xff")).unwrap();
        let place = Place::without_programs(Arc::new(files), Works::default());
        let find = |text: &str, unsaved: &[(&str, &str)]| {
            let unsaved = unsaved.iter();
            let find = FindHome {
                root: "/project".into(),
                file: "/project/src/lib.rs".into(),
                text: text.to_owned(),
                unsaved: unsaved
                    .map(|(file, text)| (PathBuf::from(file), (*text).to_owned()))
                    .collect(),
            };
            let home = find.answer(&place)?;
            Ok::<_, String>((home.file.display().to_string(), home.imports))
        };
        let home = |file: &str, import: &str| Ok((file.to_owned(), vec![import.to_owned()]));

        let inside = "#[cfg(test)]\nmod tests {\n    use super::*;\n}\n";
        let expected = home("/project/src/lib.rs", "use super::*;");
        assert_eq!(find(inside, &[]), expected);
        let beside = "#[cfg(test)]\nmod tests;\n";
        let expected = home("/project/src/tests.rs", "use std::fs;");
        assert_eq!(find(beside, &[]), expected);
        let typed = ("/project/src/tests.rs", "use std::rc::Rc;\n");
        let expected = home("/project/src/tests.rs", "use std::rc::Rc;");
        assert_eq!(find(beside, &[typed]), expected);

        for (path, problem) in [
            ("../../elsewhere.rs", "outside of the project"),
            ("odd.rs", "Cannot read /project/src/odd.rs"),
        ] {
            let text = format!("#[cfg(test)]\n#[path = \"{path}\"]\nmod tests;\n");
            let refused = find(&text, &[]).unwrap_err();
            assert!(refused.contains(problem), "{refused}");
        }
    }
}
