//! Knows the files of a module, and renames them together with the code that names it.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::files::Files;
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

/// What a module consists of, with the paths that this gets when its file or
/// folder `path` gets the path `destination`: its own source, if that is not
/// `mod.rs`, and then the folder with the sources of its child modules. There is
/// nothing if `path` does not belong to a module.
pub(crate) fn parts(files: &Files, path: &Path, destination: &Path) -> Vec<(PathBuf, PathBuf)> {
    let name = |path: &Path| path.file_name().unwrap_or_default().to_owned();
    let pair = (path.to_owned(), destination.to_owned());
    if files.is_dir(path) {
        let source = |folder: &Path| {
            let mut name = name(folder);
            name.push(".rs");
            folder.with_file_name(name)
        };
        let own = (source(path), source(destination));
        let has_source = files.is_file(&path.join("mod.rs"));
        return match (has_source, files.is_file(&own.0)) {
            (true, _) => vec![pair],
            (false, true) => vec![own, pair],
            (false, false) => Vec::new(),
        };
    }
    let is_source = |path: &Path| path.extension().is_some_and(|extension| extension == "rs");
    let has_own_name = !["mod.rs", "lib.rs", "main.rs"]
        .iter()
        .any(|root| name(path) == **root);
    if !(is_source(path) && is_source(destination) && has_own_name) {
        return Vec::new();
    }
    let folder = (path.with_extension(""), destination.with_extension(""));
    let has_folder = files.is_dir(&folder.0) && !files.is_file(&folder.0.join("mod.rs"));
    [Some(pair), has_folder.then_some(folder)]
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::files::Memory;

    use super::*;

    #[test]
    fn a_module_moves_with_the_folder_of_its_children() {
        let files: Files = Arc::new(Memory::new());
        let root = Path::new("/src");
        for file in [
            "lib.rs",
            "a.rs",
            "a/child.rs",
            "b/mod.rs",
            "b/child.rs",
            "c.rs",
            "d/x.rs",
        ] {
            let file = root.join(file);
            files.create_dir_all(file.parent().unwrap()).unwrap();
            files.write(&file, b"").unwrap();
        }
        let moved = |from: &str, to: &str| -> Vec<_> {
            let parts = parts(&files, &root.join(from), &root.join(to)).into_iter();
            let name = |path: PathBuf| path.strip_prefix(root).unwrap().display().to_string();
            parts.map(|(from, to)| (name(from), name(to))).collect()
        };
        let pair = |from: &str, to: &str| (from.to_owned(), to.to_owned());
        let whole = [pair("a.rs", "z.rs"), pair("a", "z")];
        assert_eq!(moved("a.rs", "z.rs"), whole);
        assert_eq!(moved("a", "z"), whole);
        assert_eq!(moved("b", "z"), [pair("b", "z")]);
        assert_eq!(moved("c.rs", "z.rs"), [pair("c.rs", "z.rs")]);
        for other in ["lib.rs", "b/mod.rs", "d"] {
            assert_eq!(moved(other, "z.rs"), [], "{other}");
        }
        assert_eq!(moved("c.rs", "c.txt"), []);
    }
}
