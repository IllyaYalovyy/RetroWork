//! Lets a module change the code that refers to a file when that gets another
//! name.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, Contributed,
};

use crate::ProjectWorkspace;

/// Gives a file its new name and leaves the code as it is.
pub type RenameAlone = Box<dyn FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError>>;

/// Renames the files and folders of a module together with the code that refers to it.
pub trait References {
    /// Whether that is possible now for the module with this source, or why not.
    fn check(&self, source: &Path) -> Result<(), String>;

    /// Finds the code that refers to a module, and lets the user decide about the
    /// changes. `parts` are the files and folders of the module with their new paths, its
    /// source first. Leaves the rest to `alone` if there is no such code.
    fn rename(
        &self,
        parts: Vec<(PathBuf, PathBuf)>,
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

    /// What changes the code that refers to the module with this source, or else what
    /// becomes of that code.
    pub(crate) fn references(
        &self,
        source: Option<&Path>,
    ) -> Result<Contributed<Rc<dyn References>>, String> {
        const STAY: &str = "References in code stay as they are";
        let mut stays = format!("{STAY}.");
        if let Some(source) = source {
            for references in self.references.values() {
                let checked = references.call(|it| it.check(source));
                match checked.unwrap_or_else(|failure| Err(failure.to_string())) {
                    Ok(()) => return Ok(references),
                    Err(reason) => stays = format!("{STAY}: {reason}."),
                }
            }
        }
        Err(stays)
    }
}
