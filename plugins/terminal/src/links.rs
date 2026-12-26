//! Files and web pages that the text on a screen names.

use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;
use retrowork_platform::{
    TextPoint,
    places::{name_and_place, places_in},
};

use crate::picture::{Picture, Written};

/// How many names are remembered.
const MOST_NAMES: usize = 1000;

/// How many folders above the one of the shell a file is looked for in.
const FOLDERS_ABOVE: usize = 8;

/// An address of a web page, up to a character that seldom is in one.
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s"'`<>\[\]{}|\\^]+"#).expect("a valid pattern"));

/// Something on the screen that a click opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The rows that name it, each with its columns. There are several when the
    /// line is longer than the screen is wide.
    pub cells: Vec<(usize, Range<usize>)>,
    /// The text there.
    pub name: String,
    /// What it stands for.
    pub target: Target,
}

/// What a link opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A place in a file.
    File(PathBuf, TextPoint),
    /// The address of a web page.
    Page(String),
}

/// Finds links and remembers which names stand for a file.
pub(crate) struct Links {
    folder: PathBuf,
    files: HashMap<String, Option<PathBuf>>,
}

impl Links {
    /// For a program that starts in `folder`.
    pub(crate) fn from(folder: PathBuf) -> Self {
        Self {
            folder,
            files: HashMap::new(),
        }
    }

    /// The links in `picture`. Names of files are relative to `folder` or to one
    /// that it is in, since Cargo names files from the folder of the workspace.
    /// Without a `folder` it is the last one that was known.
    pub(crate) fn find(&mut self, picture: &Picture, folder: Option<PathBuf>) -> Vec<Link> {
        let folder = folder.unwrap_or_else(|| self.folder.clone());
        if self.folder != folder || self.files.len() > MOST_NAMES {
            self.folder = folder;
            self.files.clear();
        }
        let mut links = Vec::new();
        for line in &picture.lines {
            for found in ADDRESS.find_iter(&line.text) {
                let address = found
                    .as_str()
                    .trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
                let part = found.start()..found.start() + address.len();
                links.push(line.link(part, Target::Page(address.to_owned())));
            }
            for part in places_in(&line.text) {
                let (name, point) = name_and_place(&line.text[part.clone()]);
                let file = point.and_then(|point| Some((self.file(name)?, point)));
                links.extend(file.map(|(file, point)| line.link(part, Target::File(file, point))));
            }
        }
        links
    }

    /// Looks again for files that were not there, since the user does something
    /// new.
    pub(crate) fn forget_missing(&mut self) {
        self.files.retain(|_, file| file.is_some());
    }

    fn file(&mut self, name: &str) -> Option<PathBuf> {
        if let Some(known) = self.files.get(name) {
            return known.clone();
        }
        let folders = self.folder.ancestors().take(FOLDERS_ABOVE);
        let nearest = if Path::new(name).is_absolute() {
            1
        } else {
            FOLDERS_ABOVE
        };
        let file = (folders.take(nearest).map(|folder| folder.join(name))).find(|it| it.is_file());
        self.files.insert(name.to_owned(), file.clone());
        file
    }
}

impl Written {
    /// A link that the bytes `part` of the line name.
    fn link(&self, part: Range<usize>, target: Target) -> Link {
        let mut cells = Vec::<(usize, Range<usize>)>::new();
        for (byte, row, column) in &self.cells {
            if part.contains(byte) {
                match cells.last_mut() {
                    Some((last, columns)) if last == row => columns.end = column + 1,
                    _ => cells.push((*row, *column..column + 1)),
                }
            }
        }
        Link {
            cells,
            name: self.text[part].to_owned(),
            target,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, columns: usize) -> Written {
        let cells = (text.char_indices().enumerate())
            .map(|(index, (byte, _))| (byte, index / columns, index % columns))
            .collect();
        Written {
            text: text.to_owned(),
            cells,
        }
    }

    #[test]
    fn files_above_the_shell_and_web_pages_are_links() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("src/main.rs");
        std::fs::create_dir_all(folder.path().join("src/deep")).unwrap();
        std::fs::write(&file, "").unwrap();
        let mut picture = crate::picture::Picture::empty();
        picture.lines = vec![
            line("  --> src/main.rs:3:5 and src/none.rs:1", 20),
            line("Listening on http://127.0.0.1:3000/a.", 80),
        ];

        let mut links = Links::from(folder.path().join("src/deep"));
        let found = links.find(&picture, None);
        let address = "http://127.0.0.1:3000/a";
        assert_eq!(
            found,
            [
                Link {
                    cells: vec![(0, 6..20), (1, 0..1)],
                    name: "src/main.rs:3:5".into(),
                    target: Target::File(file, TextPoint::new(3, 5)),
                },
                Link {
                    cells: vec![(0, 13..13 + address.len())],
                    name: address.into(),
                    target: Target::Page(address.into()),
                },
            ]
        );

        std::fs::write(folder.path().join("src/none.rs"), "").unwrap();
        links.forget_missing();
        assert_eq!(links.find(&picture, None).len(), 3);
    }
}
