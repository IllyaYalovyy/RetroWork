//! Files and web pages that the text on a screen names.

use std::{ops::Range, path::PathBuf};

use retrowork_platform::{
    TextPoint,
    places::{NamedFiles, addresses_in, name_and_place, places_in},
};

use crate::window::picture::{Picture, Written};

/// How many folders above the one of the shell a file is looked for in. Cargo names files
/// from the folder of the workspace.
pub(crate) const FOLDERS_ABOVE: usize = 7;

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

/// The links in `picture`, as far as is known which names are files.
pub(crate) fn find(picture: &Picture, files: &mut NamedFiles) -> Vec<Link> {
    files.begin();
    let mut links = Vec::new();
    for line in &picture.lines {
        for part in addresses_in(&line.text) {
            let address = line.text[part.clone()].to_owned();
            links.push(line.link(part, Target::Page(address)));
        }
        for part in places_in(&line.text) {
            let (name, point) = name_and_place(&line.text[part.clone()]);
            let file = point.and_then(|point| Some((files.file(name)?, point)));
            links.extend(file.map(|(file, point)| line.link(part, Target::File(file, point))));
        }
    }
    links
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
        let mut picture = Picture::empty();
        picture.lines = vec![
            line("  --> src/main.rs:3:5 and src/none.rs:1", 20),
            line("Listening on http://127.0.0.1:3000/a.", 80),
        ];
        let address = "http://127.0.0.1:3000/a";
        let page = Link {
            cells: vec![(0, 13..13 + address.len())],
            name: address.into(),
            target: Target::Page(address.into()),
        };
        let mut files = NamedFiles::new(FOLDERS_ABOVE);
        assert_eq!(find(&picture, &mut files), std::slice::from_ref(&page));

        let question = files.question().unwrap();
        let main = PathBuf::from("/app/src/main.rs");
        let found = (question.names.into_iter()).map(|name| {
            let file = name.ends_with("main.rs").then(|| main.clone().into());
            (name, file)
        });
        files.learn(&question.folder, found.collect());
        let file = Link {
            cells: vec![(0, 6..20), (1, 0..1)],
            name: "src/main.rs:3:5".into(),
            target: Target::File(main, TextPoint::new(3, 5)),
        };
        assert_eq!(find(&picture, &mut files), [file, page]);
    }
}
