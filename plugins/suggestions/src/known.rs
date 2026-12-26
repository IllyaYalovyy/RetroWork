//! The functions that a project has already, and which of them are most like a
//! new one.
//!
//! Functions are alike if the same words are in their names, their types and
//! their documentation. A word counts the more the fewer functions have it: that
//! two functions return a `Result` says little.

use std::{
    collections::{BTreeMap, HashMap},
    fs, mem,
    path::{Path, PathBuf},
    time::SystemTime,
};

use heck::ToSnakeCase;
use ignore::{DirEntry, WalkBuilder};
use ra_ap_syntax::{
    AstNode, Edition, SourceFile, SyntaxNode,
    ast::{self, HasAttrs, HasGenericParams, HasName},
};
use ropey::Rope;

use crate::functions::each;

/// The most files of a project that are read.
const MAX_FILES: usize = 5000;
/// The largest one, in bytes.
const MAX_FILE: usize = 2 << 20;
/// The most characters of a signature or a documentation.
const MAX_LINE: usize = 300;
/// Code that nothing else can call is in folders and files with these names.
const LEFT_OUT: [&str; 3] = ["tests", "benches", "examples"];
/// Where Cargo builds.
const BUILD_FOLDER: &str = "target";

/// What a word counts that is in the name of one function and around the other.
/// One that both have in their names counts 1.
const HALF: f64 = 0.5;
/// What a word counts that is around both.
const AROUND: f64 = 0.15;
/// What a name in the types of both counts.
const TYPE: f64 = 1.5;

/// What can be read of a function without its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Head {
    /// With the type or the trait that it belongs to, such as `Rope::len`.
    pub(crate) name: String,
    /// What it takes and returns, as the code has it, on one line.
    pub(crate) signature: String,
    /// The first sentence of its documentation.
    pub(crate) docs: String,
    /// The byte at which its name starts.
    pub(crate) start: usize,
    words: Words,
}

/// The words that tell what a function does, each once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Words {
    name: Vec<String>,
    /// Those of its documentation and of the type that it belongs to, unless its
    /// name has them.
    around: Vec<String>,
    /// The names in the types that it takes and returns.
    takes: Vec<String>,
    returns: Vec<String>,
}

/// A function of the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    pub(crate) path: PathBuf,
    /// The row of its name.
    pub(crate) row: usize,
    pub(crate) head: Head,
}

/// Where the files of a project are, and what they have in the editor.
#[derive(Default)]
pub(crate) struct Sources {
    pub(crate) root: PathBuf,
    /// Folders with generated code or other projects.
    pub(crate) left_out: Vec<PathBuf>,
    /// The texts of the open files with their revisions.
    pub(crate) open: HashMap<PathBuf, (u64, Rope)>,
}

/// The functions of a project that other code can call, file by file.
#[derive(Default)]
pub(crate) struct Index {
    root: PathBuf,
    files: BTreeMap<PathBuf, File>,
}

struct File {
    version: Version,
    /// With the rows of their names.
    functions: Vec<(usize, Head)>,
}

/// Tells whether a file is still as it was when it was read.
#[derive(PartialEq, Eq)]
enum Version {
    /// The size and the time of the file on disk.
    Saved(u64, Option<SystemTime>),
    /// The revision of the text in the editor.
    Open(u64),
}

/// How many functions have a word, by which its weight is reckoned.
struct Counts<'a> {
    functions: usize,
    words: HashMap<&'a str, usize>,
    types: HashMap<&'a str, usize>,
}

impl Head {
    /// What can be read of `function`, unless it has no name yet.
    pub(crate) fn of(function: &ast::Fn) -> Option<Self> {
        let name = function.name()?;
        let owner = owner(function);
        let owner = owner.as_deref();
        let docs = docs(function);
        let own = words(name.text());
        let mut around = words(&format!("{} {docs}", owner.unwrap_or_default()));
        around.retain(|word| !own.contains(word));
        let parameters = function.param_list();
        let has_self = (parameters.as_ref()).is_some_and(|list| list.self_param().is_some());
        let types = (parameters.iter())
            .flat_map(ast::ParamList::params)
            .filter_map(|parameter| parameter.ty());
        let takes = types.flat_map(|ty| names(ty.syntax(), owner));
        let returned = function.ret_type();
        let returns = (returned.iter()).flat_map(|ty| names(ty.syntax(), owner));
        Some(Self {
            name: match owner {
                Some(owner) => format!("{owner}::{}", name.text()),
                None => name.text().to_string(),
            },
            signature: signature(function),
            start: name.syntax().text_range().start().into(),
            words: Words {
                name: own,
                around,
                takes: once(takes.chain(owner.filter(|_| has_self).map(str::to_owned))),
                returns: once(returns),
            },
            docs,
        })
    }

    /// Whether `other` says the same of a function, although it can be written in
    /// another way.
    pub(crate) fn says_what(&self, other: &Self) -> bool {
        self.words == other.words
    }
}

/// The type or the trait that `function` belongs to, without its parameters.
fn owner(function: &ast::Fn) -> Option<String> {
    let item = function.syntax().parent()?.parent()?;
    if let Some(item) = ast::Trait::cast(item.clone()) {
        return Some(item.name()?.text().to_string());
    }
    let ty = ast::Impl::cast(item)?.self_ty()?;
    names(ty.syntax(), None).into_iter().next()
}

/// Whether a trait asks for `function`, so that its name and types are given.
pub(crate) fn is_of_trait(function: &ast::Fn) -> bool {
    let item = function.syntax().parent().and_then(|list| list.parent());
    (item.and_then(ast::Impl::cast)).is_some_and(|item| item.trait_().is_some())
}

/// The names of the types in `ty`, without the modules that they are in. `Self`
/// is the type `owner`.
fn names(ty: &SyntaxNode, owner: Option<&str>) -> Vec<String> {
    let name = |ty: ast::PathType| {
        let name = ty.path()?.segment()?.name_ref()?;
        let name = name.text().to_string();
        Some((owner.filter(|_| name == "Self")).map_or(name, str::to_owned))
    };
    (ty.descendants().filter_map(ast::PathType::cast))
        .filter_map(name)
        .collect()
}

/// The first sentence of the documentation of `function`.
fn docs(function: &ast::Fn) -> String {
    let lines = function
        .doc_comments()
        .map(|line| line.text().trim().to_owned());
    let lines: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
    let text = lines.join(" ");
    let end = text.find(". ").map_or(text.len(), |end| end + 1);
    cut(&text[..end])
}

/// What `function` takes and returns, on one line.
fn signature(function: &ast::Fn) -> String {
    let parts = [
        (function.generic_param_list()).map(|list| list.syntax().text().to_string()),
        (function.param_list()).map(|list| list.syntax().text().to_string()),
        (function.ret_type()).map(|ty| format!(" {}", ty.syntax().text())),
    ];
    let text: String = parts.into_iter().flatten().collect();
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // A list on lines of its own ends with a comma.
    cut(&line.replace("( ", "(").replace(", )", ")"))
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_LINE) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The words in `text`, or those that a name consists of.
fn words(text: &str) -> Vec<String> {
    let words = text.to_snake_case();
    let words = words.split('_').filter(|word| !word.is_empty());
    once(words.map(str::to_owned))
}

fn once(words: impl Iterator<Item = String>) -> Vec<String> {
    let mut words: Vec<_> = words.collect();
    words.sort();
    words.dedup();
    words
}

/// The functions in `text` that other code can call, with the rows of their
/// names.
fn functions(text: &str) -> Vec<(usize, Head)> {
    let mut functions = Vec::new();
    let (mut row, mut seen) = (0, 0);
    let tree = SourceFile::parse(text, Edition::CURRENT).tree();
    each(&tree, |function, _, is_test| {
        if !is_test
            && !is_of_trait(function)
            && let Some(head) = Head::of(function)
        {
            row += text[seen..head.start].matches('\n').count();
            seen = head.start;
            functions.push((row, head));
        }
    });
    functions
}

impl Sources {
    /// The Rust files of the project, without what Git ignores and what is hidden.
    fn files(&self) -> impl Iterator<Item = DirEntry> + use<> {
        let left_out = self.left_out.clone();
        let is_wanted = move |entry: &DirEntry| {
            let name = entry.path().file_stem();
            let is = |left_out: &str| name == Some(left_out.as_ref());
            let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
            let is_left_out = LEFT_OUT.into_iter().any(is)
                || (is_folder && is(BUILD_FOLDER))
                || left_out.iter().any(|folder| folder == entry.path());
            entry.depth() == 0 || !is_left_out
        };
        let files = WalkBuilder::new(&self.root)
            .require_git(false)
            .git_global(false)
            .filter_entry(is_wanted)
            .build();
        files.filter_map(Result::ok).filter(|entry| {
            let is_rust = (entry.path().extension()).is_some_and(|extension| extension == "rs");
            is_rust && entry.file_type().is_some_and(|kind| kind.is_file())
        })
    }

    /// Reads a file, unless it is `known` and still the same.
    fn read(&self, entry: &DirEntry, known: Option<File>) -> Option<File> {
        let open = self.open.get(entry.path());
        let version = match open {
            Some((revision, _)) => Version::Open(*revision),
            None => {
                let file = entry.metadata().ok()?;
                Version::Saved(file.len(), file.modified().ok())
            }
        };
        if known.as_ref().is_some_and(|known| known.version == version) {
            return known;
        }
        let text = match (open, &version) {
            (Some((_, text)), _) if text.len() <= MAX_FILE => text.to_string(),
            (None, Version::Saved(size, _)) if *size <= MAX_FILE as u64 => {
                fs::read_to_string(entry.path()).ok()?
            }
            _ => String::new(),
        };
        let functions = functions(&text);
        Some(File { version, functions })
    }
}

impl Index {
    /// Reads the files that are new or have changed.
    pub(crate) fn refresh(&mut self, sources: &Sources) {
        if self.root != sources.root {
            self.root.clone_from(&sources.root);
            self.files.clear();
        }
        let mut before = mem::take(&mut self.files);
        for entry in sources.files().take(MAX_FILES) {
            let known = before.remove(entry.path());
            if let Some(file) = sources.read(&entry, known) {
                self.files.insert(entry.into_path(), file);
            }
        }
    }

    /// The functions that are most like `new` in the file at `path`, and how
    /// alike they are: 1 is as good as the same. The first is the best.
    pub(crate) fn like(&self, path: &Path, new: &Head, count: usize) -> Vec<(f64, Known)> {
        let functions = (self.files.iter()).flat_map(|(path, file)| {
            (file.functions.iter()).map(move |(row, head)| (path, *row, head))
        });
        let others: Vec<_> = functions
            .filter(|(file, _, head)| (file.as_path(), head.start) != (path, new.start))
            .collect();
        let counts = Counts::of(others.iter().map(|(_, _, head)| &head.words));
        let whole = |words| counts.common(words, words);
        let mut alike: Vec<_> = (others.into_iter())
            .map(|(path, row, head)| {
                let common = counts.common(&new.words, &head.words);
                (common, path, row, head)
            })
            // Functions without a word in common may have no words at all.
            .filter(|(common, ..)| *common > 0.)
            .map(|(common, path, row, head)| {
                let both = whole(&new.words) + whole(&head.words);
                (2. * common / both, path, row, head)
            })
            .collect();
        alike.sort_by(|(a, ..), (b, ..)| b.total_cmp(a));
        let known = |(alike, path, row, head): (f64, &PathBuf, usize, &Head)| {
            let (path, head) = (path.clone(), head.clone());
            (alike, Known { path, row, head })
        };
        alike.into_iter().take(count).map(known).collect()
    }
}

impl<'a> Counts<'a> {
    fn of(functions: impl Iterator<Item = &'a Words>) -> Self {
        let mut counts = Self {
            functions: 0,
            words: HashMap::new(),
            types: HashMap::new(),
        };
        for function in functions {
            counts.functions += 1;
            for word in function.name.iter().chain(&function.around) {
                *counts.words.entry(word).or_default() += 1;
            }
            for name in function.takes.iter().chain(&function.returns) {
                *counts.types.entry(name).or_default() += 1;
            }
        }
        counts
    }

    /// How much two functions have in common.
    fn common(&self, a: &Words, b: &Words) -> f64 {
        let weight = |count: Option<&usize>| {
            let count = count.copied().unwrap_or_default();
            // A type that is taken and returned counts twice.
            let share = (self.functions + 1) as f64 / (count as f64 + 0.5);
            share.ln().max(0.)
        };
        let sum = |counts: &HashMap<&str, usize>, a: &[String], b: &[String]| -> f64 {
            let both = a.iter().filter(|word| b.contains(word));
            both.map(|word| weight(counts.get(word.as_str()))).sum()
        };
        let (words, types) = (&self.words, &self.types);
        sum(words, &a.name, &b.name)
            + HALF * (sum(words, &a.name, &b.around) + sum(words, &a.around, &b.name))
            + AROUND * sum(words, &a.around, &b.around)
            + TYPE * (sum(types, &a.takes, &b.takes) + sum(types, &a.returns, &b.returns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIME: &str = "\
/// Reads a duration such as `1h30m`. The units
/// are optional.
///
/// More about it.
pub fn read_duration(text: &str) -> Option<Duration> { None }

impl<'a> Clock<'a> {
    fn ticks<T: Copy>(
        &self,
        since: std::time::Instant,
        by: impl Into<Step>,
    ) -> Result<Vec<Tick>, Self> {
        fn inner() {}
    }
}

impl Drop for Clock<'_> {
    fn drop(&mut self) {}
}

trait Timer {
    fn start(&mut self);
}

#[cfg(test)]
mod tests {
    fn duration_of(text: &str) -> Option<Duration> { None }
}
";

    fn head(code: &str) -> Head {
        let [(_, head)] = &functions(code)[..] else {
            panic!("{code} is one function");
        };
        head.clone()
    }

    /// The names of the functions in `index`.
    fn names(index: &Index) -> Vec<&str> {
        let functions = index.files.values().flat_map(|file| &file.functions);
        functions.map(|(_, head)| head.name.as_str()).collect()
    }

    #[test]
    fn a_function_is_read_without_its_body() {
        let functions = functions(TIME);
        let read: Vec<_> = (functions.iter())
            .map(|(row, head)| (*row, &*head.name, &*head.signature, &*head.docs))
            .collect();
        assert_eq!(
            read,
            [
                (
                    4,
                    "read_duration",
                    "(text: &str) -> Option<Duration>",
                    "Reads a duration such as `1h30m`."
                ),
                (
                    7,
                    "Clock::ticks",
                    "<T: Copy>(&self, since: std::time::Instant, by: impl Into<Step>) \
                     -> Result<Vec<Tick>, Self>",
                    ""
                ),
                (21, "Timer::start", "(&mut self)", ""),
            ]
        );
        assert!(TIME[functions[1].1.start..].starts_with("ticks<T"));
        let Words {
            name,
            around,
            takes,
            returns,
        } = &functions[1].1.words;
        assert_eq!(
            (&name[..], &around[..]),
            (&["ticks".into()][..], &["clock".into()][..])
        );
        assert_eq!(takes[..], ["Clock", "Instant", "Into", "Step"]);
        assert_eq!(returns[..], ["Clock", "Result", "Tick", "Vec"]);
        let long = format!("/// {}\nfn f() {{}}", "é".repeat(MAX_LINE + 1));
        assert_eq!(head(&long).docs, format!("{}…", "é".repeat(MAX_LINE)));
    }

    #[test]
    fn rare_words_and_types_make_functions_alike() {
        let text = "\
/// Reads a duration such as `1h30m`.
fn read_duration(text: &str) -> Option<Duration> {}
fn read_line(text: &str) -> Option<&str> {}
fn read_price(text: &str) -> Option<Price> {}
fn duration_of(film: &Film) -> Duration {}
fn wait(duration: Duration) {}
fn close(file: File) {}
";
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("time.rs");
        fs::write(&path, text).unwrap();
        let mut index = Index::default();
        index.refresh(&Sources {
            root: folder.path().to_owned(),
            ..Sources::default()
        });
        let like = |code: &str, count| -> Vec<(f64, String)> {
            let found = index
                .like(Path::new("new.rs"), &head(code), count)
                .into_iter();
            found
                .map(|(alike, known)| (alike, known.head.name))
                .collect()
        };
        let found = like("fn parse_duration(text: &str) -> Option<Duration> {}", 9);
        let names: Vec<_> = found.iter().map(|(_, name)| &**name).collect();
        assert_eq!(names[..2], ["read_duration", "duration_of"], "{found:?}");
        assert!(!names.contains(&"close"));
        assert!(found[0].0 > 1.5 * found[1].0, "{found:?}");
        // The documentation tells more than the name.
        let documented = "/// Reads how long something takes, such as `1h30m`.\nfn time() {}";
        assert_eq!(like(documented, 1)[0].1, "read_duration");
        // All that is known of a function makes it the same, but it is not like itself.
        let (row, itself) = functions(text).swap_remove(1);
        let twin = index.like(Path::new("new.rs"), &itself, 1).remove(0);
        assert!((twin.0 - 1.).abs() < 1e-9);
        assert_eq!((twin.1.path.as_path(), twin.1.row), (path.as_path(), row));
        assert_ne!(index.like(&path, &itself, 1)[0].1.head, itself);
        assert_eq!(like("fn unheard() {}", 1), []);
    }

    #[test]
    fn only_what_changed_in_the_project_is_read_again() {
        let folder = tempfile::Builder::new().prefix("shop").tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        for (name, function) in [
            ("a.rs", "a"),
            ("src/b.rs", "b"),
            ("src/target.rs", "aim"),
            ("src/tests.rs", "of_tests"),
            ("target/c.rs", "built"),
            ("tests/c.rs", "in_tests"),
            (".cache/d.rs", "hidden"),
            ("made/e.rs", "generated"),
            ("ignored.rs", "ignored"),
        ] {
            fs::create_dir_all(path(name).parent().unwrap()).unwrap();
            fs::write(path(name), format!("fn {function}() {{}}")).unwrap();
        }
        fs::write(path("a.txt"), "fn no_rust() {}").unwrap();
        fs::write(path(".gitignore"), "ignored.rs").unwrap();
        let mut sources = Sources {
            root: folder.path().to_owned(),
            left_out: vec![path("made")],
            open: HashMap::new(),
        };
        let mut index = Index::default();
        index.refresh(&sources);
        assert_eq!(names(&index), ["a", "b", "aim"]);

        fs::write(path("a.rs"), "fn a() {}\nfn more() {}").unwrap();
        let open = (1, Rope::from_str("fn unsaved() {}"));
        sources.open.insert(path("src/b.rs"), open);
        index.refresh(&sources);
        assert_eq!(names(&index), ["a", "more", "unsaved", "aim"]);

        // A text that has the same revision is not looked at.
        let same = (1, Rope::from_str("fn unseen() {}"));
        sources.open.insert(path("src/b.rs"), same);
        fs::remove_file(path("a.rs")).unwrap();
        index.refresh(&sources);
        assert_eq!(names(&index), ["unsaved", "aim"]);

        let large = format!("fn large() {{}}\n{}", "//\n".repeat(MAX_FILE / 3));
        sources
            .open
            .insert(path("src/b.rs"), (2, Rope::from_str(&large)));
        fs::write(path("a.rs"), &large).unwrap();
        index.refresh(&sources);
        assert_eq!(names(&index), ["aim"]);

        let other = tempfile::Builder::new().prefix("other").tempdir().unwrap();
        fs::write(other.path().join("f.rs"), "fn elsewhere() {}").unwrap();
        sources.root = other.path().to_owned();
        index.refresh(&sources);
        assert_eq!(names(&index), ["elsewhere"]);
    }
}
