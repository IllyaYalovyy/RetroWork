//! Renames the file of a module together with the code that names the module.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_language_server::Assist;
use retrowork_platform::{CommandContext, CommandError};
use retrowork_projects::{References, RenameAlone};

const STAY: &str = "References in code stay as they are";

pub(crate) struct ModuleFiles(pub(crate) Rc<Assist>);

impl References for ModuleFiles {
    fn check(&self, path: &Path) -> Result<(), String> {
        let source = parts(path, path).into_iter().next();
        let (source, _) = source.ok_or_else(|| format!("{STAY}."))?;
        (self.0.can_rename_file(&source)).map_err(|reason| format!("{STAY}: {reason}."))
    }

    fn rename(
        &self,
        path: &Path,
        destination: &Path,
        alone: RenameAlone,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.0.rename_files(parts(path, destination), alone, cx)
    }
}

/// What a module consists of, with the paths that this gets when its file or
/// folder `path` gets the path `destination`: its own source, if that is not
/// `mod.rs`, and then the folder with the sources of its child modules. There is
/// nothing if `path` does not belong to a module.
fn parts(path: &Path, destination: &Path) -> Vec<(PathBuf, PathBuf)> {
    let name = |path: &Path| path.file_name().unwrap_or_default().to_owned();
    let pair = (path.to_owned(), destination.to_owned());
    if path.is_dir() {
        let source = |folder: &Path| {
            let mut name = name(folder);
            name.push(".rs");
            folder.with_file_name(name)
        };
        let own = (source(path), source(destination));
        return match (path.join("mod.rs").is_file(), own.0.is_file()) {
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
    let has_folder = folder.0.is_dir() && !folder.0.join("mod.rs").is_file();
    [Some(pair), has_folder.then_some(folder)]
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_module_moves_with_the_folder_of_its_children() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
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
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        let moved = |from: &str, to: &str| -> Vec<_> {
            let parts = parts(&root.join(from), &root.join(to)).into_iter();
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
