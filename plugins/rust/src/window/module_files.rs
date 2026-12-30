//! Knows the files of a module, and renames them together with the code that names it.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_language_server::Assist;
use retrowork_platform::{CommandContext, CommandError};
use retrowork_projects::{References, RenameAlone};

pub(crate) struct ModuleFiles(pub(crate) Rc<Assist>);

impl References for ModuleFiles {
    fn check(&self, source: &Path) -> Result<(), String> {
        self.0.can_rename_file(source)
    }

    fn rename(
        &self,
        parts: Vec<(PathBuf, PathBuf)>,
        alone: RenameAlone,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.0.rename_files(parts, alone, cx)
    }
}
