//! What other modules know of the sources in a language.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use retrowork_platform::{ActivationContext, ActivationError, TextPoint};

use crate::ProjectWorkspace;

/// Reads the sources in a language. Any thread can ask.
#[derive(Clone, Copy)]
pub struct Language {
    /// Returns the part of a source that its tests can check: no tests, no
    /// comments, and the same for texts that only differ in their layout.
    pub tested_code: fn(&str) -> String,
    /// Returns the sources that only the tests need of the program or library
    /// with this main file.
    pub test_files: fn(&Path) -> BTreeSet<PathBuf>,
    /// Returns the rule that does to other code what turned the first text into
    /// the second one, as the language server understands it. There is none if
    /// more than one expression or type is different.
    pub rule: fn(&str, &str) -> Option<String>,
    /// Returns where the program or library with this main file declares the test
    /// with this full name.
    pub test_place: fn(&Path, &str, ReadSource<'_>) -> Option<(PathBuf, TextPoint)>,
}

/// Returns the text of a source, which can be one that is not saved yet.
pub type ReadSource<'a> = &'a dyn Fn(&Path) -> Option<String>;

impl ProjectWorkspace {
    /// Adds the language of the sources with this file extension.
    pub fn register_language(
        &self,
        cx: &mut ActivationContext<'_>,
        extension: &str,
        language: Language,
    ) -> Result<(), ActivationError> {
        self.languages.register(cx, extension, language)
    }

    /// The language of the source `file`, if a module knows it.
    pub(crate) fn language(&self, file: &Path) -> Option<Language> {
        self.languages.get(file.extension()?.to_str()?)
    }
}
