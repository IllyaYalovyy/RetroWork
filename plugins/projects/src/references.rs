//! Lets a module change the code that refers to a file when that gets another
//! name.

use std::{path::Path, rc::Rc};

use retrowork_platform::{ActivationContext, ActivationError, CommandContext, CommandError};

use crate::ProjectWorkspace;

/// Gives a file its new name and leaves the code as it is.
pub type RenameAlone = Box<dyn FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError>>;

/// Renames files and folders together with the code that refers to them.
pub trait References {
    /// Whether that is possible for `path` now. If not, a sentence tells the user
    /// what becomes of the code instead.
    fn check(&self, path: &Path) -> Result<(), String>;

    /// Finds the code that refers to `path`, which gets the name of `destination`
    /// in the same folder, and lets the user decide about the changes. Leaves the
    /// rest to `alone` if there is no such code.
    fn rename(
        &self,
        path: &Path,
        destination: &Path,
        alone: RenameAlone,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError>;
}

impl ProjectWorkspace {
    /// Adds what changes the code when a file of a project gets another name.
    pub fn register_references(
        &self,
        cx: &mut ActivationContext<'_>,
        references: Rc<dyn References>,
    ) -> Result<(), ActivationError> {
        let key = format!("references:{}", cx.module());
        self.references.register(cx, &key, references)
    }

    /// What changes the code that refers to `path`, or else what becomes of it.
    pub(crate) fn references(&self, path: &Path) -> Result<Rc<dyn References>, String> {
        let mut reason = "References in code stay as they are.".to_owned();
        for references in self.references.values() {
            match references.check(path) {
                Ok(()) => return Ok(references),
                Err(why) => reason = why,
            }
        }
        Err(reason)
    }
}
