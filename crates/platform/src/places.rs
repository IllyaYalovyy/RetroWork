//! Places in files that a text names, such as `src/main.rs:12:5`, and addresses
//! of web pages.

use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;
use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

use crate::TextPoint;

/// How many names are remembered, besides those that the text has now.
const MOST_NAMES: usize = 1000;

/// A name without spaces or quotes, followed by a line and maybe a column.
static PLACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[^\s:"'`()\[\]{}<>|,;=]+:[0-9]+(?::[0-9]+)?"#).expect("a valid pattern")
});

/// An address up to a character that seldom is in one.
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s"'`<>\[\]{}|\\^]+"#).expect("a valid pattern"));

/// Takes `main.rs:12` or `main.rs:12:5` apart into the name and the place in
/// the file, also as the compiler prints it after an arrow.
pub fn name_and_place(text: &str) -> (&str, Option<TextPoint>) {
    let text = text.trim_start().trim_start_matches("-->").trim();
    let Some((name, place)) = text.split_once(':') else {
        return (text, None);
    };
    if !(place.chars()).all(|letter| letter.is_ascii_digit() || letter == ':') {
        return (text, None);
    }
    let mut numbers = (place.split(':')).map(|number| number.parse().ok().filter(|n| *n > 0));
    let line = numbers.next().flatten();
    let column = numbers.next().flatten().unwrap_or(1);
    (name, line.map(|line| TextPoint::new(line, column)))
}

/// The bytes of everything in `line` that looks like the name of a file with a
/// place in it. Whether there is such a file is for the caller to find out.
pub fn places_in(line: &str) -> impl Iterator<Item = Range<usize>> {
    PLACE.find_iter(line).map(|found| found.range())
}

/// The bytes of the web addresses in `line`, without the punctuation of the
/// sentence they are in.
pub fn addresses_in(line: &str) -> impl Iterator<Item = Range<usize>> {
    ADDRESS.find_iter(line).map(|found| {
        let address = (found.as_str()).trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        found.start()..found.start() + address.len()
    })
}

/// Finds out which names are files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindNamedFiles {
    /// Where the files with relative names are.
    pub folder: RawPath,
    /// How many of the folders around it can have them instead, the nearest first.
    pub above: usize,
    /// The names.
    pub names: Vec<RawPath>,
}

impl Question for FindNamedFiles {
    const NAME: &'static str = "find named files";
    /// The file of each name, if there is one.
    type Answer = Vec<(RawPath, Option<RawPath>)>;

    fn answer(self, place: &Place) -> Self::Answer {
        let Self {
            folder,
            above,
            names,
        } = self;
        let find = |name: &Path| {
            let above = if name.is_absolute() { 0 } else { above };
            (folder.ancestors().take(above + 1))
                .map(|folder| folder.join(name))
                .find(|file| place.files().is_file(file))
        };
        (names.into_iter())
            .map(|name| {
                let file = find(&name).map(RawPath::from);
                (name, file)
            })
            .collect()
    }

    fn lost(_: Lost) -> Self::Answer {
        Vec::new()
    }
}

/// A folder, or a file and maybe a place in it, which the user has named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Named {
    /// The absolute path of something that exists.
    pub path: PathBuf,
    /// Where to go in the file.
    pub point: Option<TextPoint>,
    /// Whether it is a folder.
    pub is_folder: bool,
}

impl Named {
    /// Finds what a word such as `src/main.rs:12:5` means in `folder`.
    pub fn find(files: &Files, folder: &Path, word: &str) -> Result<Self, String> {
        let find = |name: &str| files.canonicalize(&folder.join(name)).ok();
        // The name of a file can end like a place, too.
        let found = find(word).map(|path| (path, None)).or_else(|| {
            let (name, point) = name_and_place(word);
            Some((find(name).filter(|path| files.is_file(path))?, point))
        });
        let (path, point) = found.ok_or_else(|| format!("there is no file or folder `{word}`"))?;
        Ok(Self {
            is_folder: files.is_dir(&path),
            path,
            point,
        })
    }
}

/// Finds what words name on the computer that has the projects. A word can have several
/// readings, of which the first one counts that names something.
#[derive(Debug, Serialize, Deserialize)]
pub struct FindNamed(pub Vec<Vec<String>>);

impl Question for FindNamed {
    const NAME: &'static str = "find what the user has named";
    type Answer = Vec<Result<Named, String>>;

    fn answer(self, place: &Place) -> Self::Answer {
        let home = std::env::home_dir().unwrap_or_else(|| "/".into());
        // A login begins at home, and a container where its project is.
        let here = std::env::current_dir().unwrap_or_else(|_| home.clone());
        let find = |word: &String| match word.strip_prefix("~/") {
            Some(word) => Named::find(place.files(), &home, word),
            None => Named::find(place.files(), &here, word),
        };
        (self.0.iter())
            .filter_map(|readings| {
                let found = readings.iter().map(find).find(Result::is_ok);
                found.or_else(|| readings.first().map(find))
            })
            .collect()
    }

    fn lost(lost: Lost) -> Self::Answer {
        vec![Err(lost.into())]
    }
}

/// Remembers which names in a text are files, so that they can be links.
///
/// Looking for a file takes time. A name is no file until one was found, and stays one
/// while it is looked for again.
#[derive(Debug, Default)]
pub struct NamedFiles {
    folder: RawPath,
    above: usize,
    names: HashMap<RawPath, Name>,
    /// How many times the text was gone through.
    turn: u64,
    /// How often the file of a name became another one.
    changes: u64,
}

#[derive(Debug)]
struct Name {
    file: Option<PathBuf>,
    search: Search,
    /// When the text had it last.
    turn: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Search {
    /// Somebody has to look for the file.
    Wanted,
    /// Somebody does so now.
    Asked,
    Done,
}

impl NamedFiles {
    /// Files can also be in this many folders `above` the one that names are relative to.
    pub fn new(above: usize) -> Self {
        Self {
            above,
            ..Self::default()
        }
    }

    /// Makes relative names count from `folder`.
    pub fn look_in(&mut self, folder: &Path) {
        if *self.folder != *folder {
            self.folder = folder.into();
            self.names.clear();
            self.changes += 1;
        }
    }

    /// Starts to go through the text again. Names that it does not have any more are
    /// forgotten when there are too many.
    pub fn begin(&mut self) {
        if self.names.len() > MOST_NAMES {
            let last = self.turn;
            self.names.retain(|_, name| name.turn == last);
        }
        self.turn += 1;
    }

    /// The file with this name, if one is known.
    pub fn file(&mut self, name: &str) -> Option<PathBuf> {
        let turn = self.turn;
        if let Some(name) = self.names.get_mut(Path::new(name)) {
            name.turn = turn;
            return name.file.clone();
        }
        let new = Name {
            file: None,
            search: Search::Wanted,
            turn,
        };
        self.names.insert(Path::new(name).into(), new);
        None
    }

    /// Grows whenever a name is another file than before.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// Whether the text has names that nobody has looked for.
    pub fn has_unknown(&self) -> bool {
        self.names.values().any(|name| name.is_unknown(self.turn))
    }

    /// The question about those names. Its answer goes to [`Self::learn`].
    pub fn question(&mut self) -> Option<FindNamedFiles> {
        let turn = self.turn;
        let unknown = (self.names.iter_mut()).filter(|(_, name)| name.is_unknown(turn));
        let names: Vec<_> = unknown
            .map(|(path, name)| {
                name.search = Search::Asked;
                path.clone()
            })
            .collect();
        (!names.is_empty()).then(|| FindNamedFiles {
            folder: self.folder.clone(),
            above: self.above,
            names,
        })
    }

    /// Takes what was found for names that count from `folder`.
    pub fn learn(&mut self, folder: &Path, found: Vec<(RawPath, Option<RawPath>)>) {
        if *self.folder != *folder {
            return;
        }
        for (path, file) in found {
            if let Some(name) = self.names.get_mut(&path) {
                let file = file.map(PathBuf::from);
                self.changes += u64::from(name.file != file);
                name.file = file;
                name.search = Search::Done;
            }
        }
    }

    /// Has the files looked for again, since they can be others by now.
    pub fn look_again(&mut self) {
        self.want(|_| true);
    }

    /// Has the files looked for again that were not there.
    pub fn look_for_missing(&mut self) {
        self.want(|name| name.file.is_none());
    }

    fn want(&mut self, is_wanted: impl Fn(&Name) -> bool) {
        for name in self.names.values_mut() {
            if name.search == Search::Done && is_wanted(name) {
                name.search = Search::Wanted;
            }
        }
    }
}

impl Name {
    fn is_unknown(&self, turn: u64) -> bool {
        self.search == Search::Wanted && self.turn == turn
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::{
        files::{FileSystem as _, Memory},
        work::Works,
    };

    use super::*;

    /// A project and a file whose name ends like a place.
    fn project() -> Arc<Memory> {
        let memory = Arc::new(Memory::new());
        memory.create_dir_all(Path::new("/home/app/src")).unwrap();
        for file in ["/home/app/src/main.rs", "/home/app/odd:7"] {
            memory.write(Path::new(file), b"").unwrap();
        }
        memory
    }

    #[test]
    fn a_word_names_a_file_with_a_place_or_a_folder() {
        let files: Files = project();
        let folder = Path::new("/home/app");
        let at = |line, column| Some(TextPoint { line, column });
        for (word, path, point) in [
            (".", "/home/app", None),
            ("src", "/home/app/src", None),
            ("src/main.rs", "/home/app/src/main.rs", None),
            ("/home/app/src/main.rs", "/home/app/src/main.rs", None),
            ("src/../src/main.rs:12", "/home/app/src/main.rs", at(12, 1)),
            ("src/main.rs:12:5", "/home/app/src/main.rs", at(12, 5)),
            ("odd:7", "/home/app/odd:7", None),
        ] {
            let expected = Named {
                path: path.into(),
                point,
                is_folder: matches!(word, "." | "src"),
            };
            assert_eq!(Named::find(&files, folder, word), Ok(expected), "{word}");
        }
        for word in ["gone.rs", "gone.rs:3", "src:3"] {
            let error = Named::find(&files, folder, word).unwrap_err();
            assert_eq!(error, format!("there is no file or folder `{word}`"));
        }
    }

    #[test]
    fn a_word_from_another_computer_is_read_as_often_as_it_makes_sense() {
        let place = Place::without_programs(project(), Works::default());
        let words = |readings: &[&str]| readings.iter().map(|&word| word.to_owned()).collect();
        let found = FindNamed(vec![
            words(&["/home/app"]),
            words(&["/home/me/none", "/home/app/src"]),
            words(&["/none", "~/none"]),
        ])
        .answer(&place);
        let path = |index: usize| found[index].as_ref().map(|named| named.path.clone());
        assert_eq!(path(0), Ok("/home/app".into()));
        assert_eq!(path(1), Ok("/home/app/src".into()));
        // What the user has typed is told.
        assert_eq!(path(2), Err(&"there is no file or folder `/none`".into()));
    }

    /// Goes through a text with these names.
    fn files<const N: usize>(named: &mut NamedFiles, names: [&str; N]) -> [Option<PathBuf>; N] {
        named.begin();
        names.map(|name| named.file(name))
    }

    #[test]
    fn a_name_is_a_file_once_that_was_found_out() {
        let memory = Arc::new(Memory::new());
        let main = PathBuf::from("/app/src/main.rs");
        memory.create_dir_all(Path::new("/app/src/deep")).unwrap();
        memory.write(&main, b"").unwrap();
        let place = Place::without_programs(memory.clone(), Works::default());
        let mut named = NamedFiles::new(2);
        named.look_in(Path::new("/app/src/deep"));
        let names = ["src/main.rs", "/app/src/main.rs", "new.rs", "/none.rs"];
        assert_eq!(files(&mut named, names), [None, None, None, None]);
        let answer = |named: &mut NamedFiles| {
            let question = named.question().unwrap();
            assert!(!named.has_unknown());
            let (folder, count) = (question.folder.clone(), question.names.len());
            named.learn(&folder, question.answer(&place));
            count
        };
        assert_eq!(answer(&mut named), 4);
        let found = [Some(main.clone()), Some(main.clone()), None, None];
        assert_eq!((files(&mut named, names), named.changes()), (found, 3));
        assert_eq!(named.question(), None);

        // What was missing can be there by now. What is no longer in the text does not
        // matter.
        let new = PathBuf::from("/app/new.rs");
        memory.write(&new, b"").unwrap();
        named.look_for_missing();
        assert_eq!(files(&mut named, ["new.rs"]), [None]);
        assert_eq!(answer(&mut named), 1);
        assert_eq!(files(&mut named, ["new.rs"]), [Some(new.clone())]);

        // What is gone stays until that is known.
        memory.remove_file(&main).unwrap();
        named.look_again();
        let names = ["src/main.rs", "new.rs"];
        assert_eq!(files(&mut named, names), [Some(main), Some(new.clone())]);
        assert_eq!(answer(&mut named), 2);
        assert_eq!(files(&mut named, names), [None, Some(new)]);

        // An answer about another folder does not count.
        named.look_in(Path::new("/other"));
        files(&mut named, names);
        let question = named.question().unwrap();
        named.look_in(Path::new("/app"));
        files(&mut named, names);
        named.learn(&question.folder.clone(), question.answer(&place));
        assert_eq!(files(&mut named, names), [None, None]);
    }

    #[test]
    fn a_long_text_forgets_names_it_had_before() {
        let mut named = NamedFiles::new(0);
        named.begin();
        for number in 0..=MOST_NAMES {
            named.file(&number.to_string());
        }
        // The text can have more names than are remembered.
        assert_eq!(files(&mut named, ["0", "1"]), [None, None]);
        assert_eq!(named.names.len(), MOST_NAMES + 1);
        files(&mut named, ["0"]);
        assert_eq!(named.names.len(), 2);
    }

    #[test]
    fn a_name_can_say_where_to_go() {
        let at = |line, column| Some(TextPoint::new(line, column));
        for (text, name, place) in [
            ("main.rs", "main.rs", None),
            ("main.rs:", "main.rs", None),
            ("main.rs:12", "main.rs", at(12, 1)),
            ("main.rs:12:", "main.rs", at(12, 1)),
            ("  --> src/main.rs:12:5", "src/main.rs", at(12, 5)),
            ("main.rs:0", "main.rs", None),
            ("a:b", "a:b", None),
        ] {
            assert_eq!(name_and_place(text), (name, place), "{text}");
        }
    }

    #[test]
    fn places_are_found_the_way_tools_print_them() {
        for (line, places) in [
            ("  --> src/main.rs:12:5", vec!["src/main.rs:12:5"]),
            (
                "thread 'main' (71) panicked at src/a b.rs:4:9:",
                vec!["b.rs:4:9"],
            ),
            (
                "[src/lib.rs:7:3] (a.rs:1, b.rs:2)",
                vec!["src/lib.rs:7:3", "a.rs:1", "b.rs:2"],
            ),
            (
                "at /src/lib.rs:7: \"x.rs:3\"",
                vec!["/src/lib.rs:7", "x.rs:3"],
            ),
            ("no place: src/main.rs", vec![]),
        ] {
            let found: Vec<_> = places_in(line).map(|range| &line[range]).collect();
            assert_eq!(found, places, "{line}");
        }
    }
}
