//! Which files a model may see. Files and folders whose names start with a dot
//! can hold secrets, as `.env` does, so they are closed unless the user opened
//! them. An opened folder stands for the files in it, apart from those that are
//! hidden there.
//!
//! All paths start from the folder of the project.

use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

/// Why `path` cannot be opened. It names one file or folder: a pattern could
/// open more than the user thinks of.
pub(crate) fn check(path: &str) -> Result<(), String> {
    let is_plain = |letter: char| letter.is_alphanumeric() || "._-+@/".contains(letter);
    let mut parts = Path::new(path).components().peekable();
    let is_path = parts.peek().is_some()
        && parts.all(|part| matches!(part, Component::Normal(_)))
        && path.chars().all(is_plain);
    is_path.then_some(()).ok_or_else(|| {
        format!(
            "{path:?} is no path of a file or folder in the project, such as .cargo/config.toml"
        )
    })
}

fn is_hidden(path: &Path) -> bool {
    path.components().any(
        |part| matches!(part, Component::Normal(name) if name.as_encoded_bytes().starts_with(b".")),
    )
}

/// Whether a model may see the file at `path` when the user `opened` these.
pub(crate) fn is_open(opened: &[String], path: &Path) -> bool {
    let mut rests = opened.iter().filter_map(|it| path.strip_prefix(it).ok());
    !is_hidden(path) || rests.any(|rest| !is_hidden(rest))
}

/// The patterns that close all other hidden files, as in a `.gitignore`: the
/// last one that matches counts. A file in a closed folder cannot be opened, so
/// its folder is opened first and everything else in there closed.
///
/// Patterns that open start with a slash, or they would open files of the same
/// name in other folders, too. The others must not start with one, because
/// Claude does not weigh them against the first kind then.
pub(crate) fn closed(opened: &[String]) -> Vec<String> {
    let mut patterns = vec!["**/.*".to_owned(), "**/.*/**".to_owned()];
    let mut on_the_way = BTreeSet::new();
    for path in opened {
        let mut part = PathBuf::new();
        for (depth, name) in Path::new(path).components().enumerate() {
            part.push(name);
            on_the_way.insert((depth, part.clone()));
        }
    }
    for (_, path) in on_the_way {
        let name = path.display();
        if opened.iter().any(|it| Path::new(it) == path) {
            patterns.extend([format!("!/{name}"), format!("!/{name}/**")]);
            patterns.extend([format!("{name}/**/.*"), format!("{name}/**/.*/**")]);
        } else if !is_open(opened, &path) {
            patterns.extend([format!("!/{name}"), format!("{name}/*")]);
        }
    }
    patterns
}

#[cfg(test)]
mod tests {
    use ignore::gitignore::GitignoreBuilder;

    use super::*;

    fn owned(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|&path| path.to_owned()).collect()
    }

    #[test]
    fn hidden_files_are_closed_unless_the_user_opened_them() {
        let opened = owned(&[
            ".cargo/config.toml",
            ".github/",
            ".github/.inner/x.txt",
            "app/.env.example",
            ".clippy.toml",
        ]);
        let open = [
            "src/main.rs",
            "a.b/c.d",
            ".cargo/config.toml",
            ".clippy.toml",
            ".github/workflows/ci.yml",
            ".github/.inner/x.txt",
            "app/.env.example",
        ];
        let closed_ones = [
            ".env",
            "app/.env",
            ".env/main.rs",
            ".cargo/credentials.toml",
            ".cargo/sub/config.toml",
            ".github/.secret",
            ".github/.inner/y.txt",
            ".github/workflows/.x/ci.yml",
            // The same names in another folder.
            "app/.clippy.toml",
            "app/.cargo/config.toml",
            "app/.github/ci.yml",
        ];
        let mut rules = GitignoreBuilder::new("/project");
        for pattern in closed(&opened) {
            rules.add_line(None, &pattern).unwrap();
        }
        let rules = rules.build().unwrap();
        for (paths, expected) in [(&open[..], true), (&closed_ones[..], false)] {
            for path in paths {
                assert_eq!(is_open(&opened, Path::new(path)), expected, "{path}");
                let closed = rules.matched_path_or_any_parents(path, false).is_ignore();
                assert_eq!(!closed, expected, "{path} by its pattern");
            }
        }
        assert!(!is_open(&[], Path::new(".cargo/config.toml")));
        assert_eq!(closed(&[]), ["**/.*", "**/.*/**"]);
    }

    #[test]
    fn only_paths_of_single_files_and_folders_can_be_opened() {
        for path in [".env", ".cargo/config.toml", ".github/", "app/.env.example"] {
            assert_eq!(check(path), Ok(()));
        }
        for path in [
            "",
            "/",
            "/etc/passwd",
            "../.env",
            "./.env",
            "**/.*",
            ".x,y",
            ".x)",
            "#/.x",
        ] {
            let refused = check(path).unwrap_err();
            assert!(refused.contains("is no path"), "{refused}");
        }
    }
}
