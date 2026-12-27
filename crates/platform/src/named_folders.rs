//! The folders that people know by a name: the open projects and the libraries that
//! these use.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::CommandId;

/// A folder that has a name of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedFolder {
    /// The name of the project or the library in it.
    pub name: String,
    /// The command that shows a file or folder in it, whose path is the argument.
    /// `None` if nothing lists them.
    pub show: Option<CommandId>,
}

/// The open projects and their libraries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamedFolders {
    /// The folder of the project that commands such as Build are about.
    pub active: Option<PathBuf>,
    /// The named folders by their paths.
    pub folders: BTreeMap<PathBuf, NamedFolder>,
}

impl NamedFolders {
    /// The innermost named folder that `file` is in.
    pub fn around(&self, file: &Path) -> Option<(&Path, &NamedFolder)> {
        file.ancestors().find_map(|folder| {
            (self.folders.get_key_value(folder)).map(|(path, folder)| (path.as_path(), folder))
        })
    }

    /// The name of the project that a window is about when the document in front has
    /// the file `file`: the one with the file, else the active one.
    pub fn title(&self, file: Option<&Path>) -> Option<&str> {
        let own = file.and_then(|file| self.around(file));
        let active = || {
            let folder = self.active.as_ref()?;
            Some((folder.as_path(), self.folders.get(folder)?))
        };
        own.or_else(active).map(|(_, folder)| folder.name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_belongs_to_the_innermost_named_folder() {
        let folder = |name: &str| NamedFolder {
            name: name.into(),
            show: None,
        };
        let folders = NamedFolders {
            active: Some("/work/shop".into()),
            folders: [
                ("/work/shop".into(), folder("shop")),
                ("/work/shop/tools/lint".into(), folder("lint")),
            ]
            .into(),
        };
        let around = |file: &str| {
            (folders.around(Path::new(file))).map(|(path, folder)| (path, folder.name.as_str()))
        };
        assert_eq!(
            around("/work/shop/src/lib.rs"),
            Some((Path::new("/work/shop"), "shop"))
        );
        assert_eq!(
            around("/work/shop/tools/lint/src/main.rs"),
            Some((Path::new("/work/shop/tools/lint"), "lint"))
        );
        assert_eq!(around("/work/shopping/lib.rs"), None);
        assert_eq!(folders.title(Some(Path::new("/etc/hosts"))), Some("shop"));
        assert_eq!(NamedFolders::default().title(None), None);
    }
}
