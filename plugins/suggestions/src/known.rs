//! The functions that a project has already, and which of them are most like a
//! new one.
//!
//! Functions are alike if the same words are in their names, their types and
//! their documentation. A word counts the more the fewer functions have it: that
//! two functions return a `Result` says little.

use std::{
    collections::{BTreeMap, HashMap},
    io::ErrorKind,
    iter, mem,
    path::{Path, PathBuf},
};

use heck::ToSnakeCase;
use ra_ap_syntax::{
    AstNode, Edition, SourceFile, SyntaxNode,
    ast::{self, HasAttrs, HasGenericParams, HasName},
};
use retrowork_host::{
    files::{
        Files, Moment,
        walk::{Found, Walk},
    },
    place::Place,
    work::{Cancellation, Link, Lost, Work},
};
use retrowork_platform::unsaved::{Revision, UnsavedNews, UnsavedTexts};
use retrowork_projects::OpenProject;
use serde::{Deserialize, Serialize};

use crate::functions::each;

/// How many functions are found, for a model to choose from.
const MAX_CHOICE: usize = 20;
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Known {
    #[serde(with = "retrowork_host::raw_path")]
    pub(crate) path: PathBuf,
    /// The row of its name.
    pub(crate) row: usize,
    pub(crate) head: Head,
}

/// Finds the functions of a project that are most like a new one, each time the window
/// asks. What it has read of a file counts until that changes.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindAlike;

/// Asks for functions.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Search {
    /// The file with the new function.
    #[serde(with = "retrowork_host::raw_path")]
    pub(crate) path: PathBuf,
    /// The new function.
    pub(crate) head: Head,
    /// Where to look for others.
    pub(crate) project: OpenProject,
    /// The sources that are not saved.
    pub(crate) unsaved: UnsavedNews,
}

/// The functions of the project that are most like a new one.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Alike {
    /// The file with the new function.
    #[serde(with = "retrowork_host::raw_path")]
    pub(crate) path: PathBuf,
    /// The new function.
    pub(crate) head: Head,
    /// The others, and how alike they are.
    pub(crate) functions: Vec<(f64, Known)>,
}

impl Work for FindAlike {
    const NAME: &'static str = "find functions that are alike";
    type Request = Search;
    type Event = Alike;
    /// Why nothing is found any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Search, Alike>) -> Self::Answer {
        let mut index = Index::default();
        let mut texts = UnsavedTexts::new();
        for search in link.requests() {
            let Search {
                path,
                head,
                project,
                unsaved,
            } = search;
            unsaved.apply(&mut texts);
            index.refresh(&Sources {
                files: place.files(),
                project: &project,
                unsaved: &texts,
                over: link.over(),
            });
            let functions = index.like(&path, &head, MAX_CHOICE);
            link.tell(Alike {
                path,
                head,
                functions,
            });
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Where the sources of a project are.
struct Sources<'a> {
    files: &'a Files,
    project: &'a OpenProject,
    unsaved: &'a UnsavedTexts,
    /// Tells when nobody waits for what is read any more.
    over: &'a Cancellation,
}

/// The functions of a project that other code can call, file by file.
#[derive(Default)]
struct Index {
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
    Saved(u64, Moment),
    /// The revision of the text in the editor.
    Unsaved(Revision),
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

impl Sources<'_> {
    /// The Rust files of the project, without what Git ignores and what is hidden, and
    /// without folders with generated code or other projects.
    fn paths(&self) -> impl Iterator<Item = PathBuf> {
        let OpenProject {
            root,
            generated,
            dependencies,
            ..
        } = self.project;
        let left_out = iter::chain(generated, dependencies);
        let left_out: Vec<_> = left_out.map(|folder| root.join(folder)).collect();
        let is_wanted = move |found: &Found| {
            let name = found.path.file_stem();
            let is = |left_out: &str| name == Some(left_out.as_ref());
            let is_left_out = LEFT_OUT.into_iter().any(is)
                || (found.is_folder() && is(BUILD_FOLDER))
                || left_out.contains(&found.path);
            !is_left_out
        };
        let walk = Walk::new(self.files, root).without_dots().only(is_wanted);
        let is_rust = |path: &Path| path.extension().is_some_and(|extension| extension == "rs");
        walk.take_while(|_| !self.over.is_cancelled())
            .filter_map(Result::ok)
            .filter(move |found| found.is_file() && is_rust(&found.path))
            .map(|found| found.path)
    }

    /// Reads a file, unless it is `known` and still the same.
    fn read(&self, path: &Path, known: Option<File>) -> Option<File> {
        let unsaved = self.unsaved.get(path);
        let version = match unsaved {
            Some((revision, _)) => Version::Unsaved(*revision),
            None => {
                let file = self.files.metadata(path).ok()?;
                Version::Saved(file.size, file.modified)
            }
        };
        if known.as_ref().is_some_and(|known| known.version == version) {
            return known;
        }
        let text = match unsaved {
            Some((_, text)) if text.len() > MAX_FILE => String::new(),
            Some((_, text)) => text.to_string(),
            None => match self.files.read_to_string_up_to(path, MAX_FILE as u64) {
                // It is looked at again when it has changed.
                Err(error) if error.kind() == ErrorKind::FileTooLarge => String::new(),
                text => text.ok()?,
            },
        };
        let functions = functions(&text);
        Some(File { version, functions })
    }
}

impl Index {
    /// Reads the files that are new or have changed.
    fn refresh(&mut self, sources: &Sources<'_>) {
        if self.root != sources.project.root {
            self.root.clone_from(&sources.project.root);
            self.files.clear();
        }
        let mut before = mem::take(&mut self.files);
        for path in sources.paths().take(MAX_FILES) {
            let known = before.remove(&path);
            if let Some(file) = sources.read(&path, known) {
                self.files.insert(path, file);
            }
        }
    }

    /// The functions that are most like `new` in the file at `path`, and how
    /// alike they are: 1 is as good as the same. The first is the best.
    fn like(&self, path: &Path, new: &Head, count: usize) -> Vec<(f64, Known)> {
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
    use std::sync::Arc;

    use retrowork_host::files::Memory;
    use retrowork_platform::DocumentId;
    use ropey::Rope;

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

    /// Files with these texts.
    fn disk<const N: usize>(texts: [(&str, &str); N]) -> Files {
        let files: Files = Arc::new(Memory::new());
        for (path, text) in texts {
            let path = Path::new(path);
            files.create_dir_all(path.parent().unwrap()).unwrap();
            files.write(path, text.as_bytes()).unwrap();
        }
        files
    }

    fn project(root: &str) -> OpenProject {
        OpenProject {
            name: "shop".into(),
            root: root.into(),
            generated: vec!["made".into()],
            dependencies: Vec::new(),
        }
    }

    /// Reads what changed on the disk and in the editor.
    fn refresh(index: &mut Index, files: &Files, root: &str, unsaved: &UnsavedTexts) {
        index.refresh(&Sources {
            files,
            project: &project(root),
            unsaved,
            over: &Cancellation::default(),
        });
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
        let path = Path::new("/shop/time.rs");
        let files = disk([("/shop/time.rs", text)]);
        let mut index = Index::default();
        refresh(&mut index, &files, "/shop", &UnsavedTexts::new());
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
        assert_eq!((twin.1.path.as_path(), twin.1.row), (path, row));
        assert_ne!(index.like(path, &itself, 1)[0].1.head, itself);
        assert_eq!(like("fn unheard() {}", 1), []);
    }

    #[test]
    fn only_what_changed_in_the_project_is_read_again() {
        let files = disk([
            ("/shop/a.rs", "fn a() {}"),
            ("/shop/src/b.rs", "fn b() {}"),
            ("/shop/src/target.rs", "fn aim() {}"),
            ("/shop/src/tests.rs", "fn of_tests() {}"),
            ("/shop/target/c.rs", "fn built() {}"),
            ("/shop/tests/c.rs", "fn in_tests() {}"),
            ("/shop/.cache/d.rs", "fn hidden() {}"),
            ("/shop/made/e.rs", "fn generated() {}"),
            ("/shop/ignored.rs", "fn ignored() {}"),
            ("/shop/a.txt", "fn no_rust() {}"),
            ("/shop/.gitignore", "ignored.rs"),
            ("/other/f.rs", "fn elsewhere() {}"),
        ]);
        let write = |path: &str, text: &str| files.write(Path::new(path), text.as_bytes());
        let mut index = Index::default();
        let mut unsaved = UnsavedTexts::new();
        refresh(&mut index, &files, "/shop", &unsaved);
        assert_eq!(names(&index), ["a", "b", "aim"]);

        write("/shop/a.rs", "fn a() {}\nfn more() {}").unwrap();
        let id: DocumentId = serde_json::from_str("1").unwrap();
        let edit = |unsaved: &mut UnsavedTexts, revision, text: &str| {
            let text = ((id, revision), Rope::from_str(text));
            unsaved.insert("/shop/src/b.rs".into(), text);
        };
        edit(&mut unsaved, 1, "fn unsaved() {}");
        refresh(&mut index, &files, "/shop", &unsaved);
        assert_eq!(names(&index), ["a", "more", "unsaved", "aim"]);

        // A text that has the same revision is not looked at.
        edit(&mut unsaved, 1, "fn unseen() {}");
        files.remove_file(Path::new("/shop/a.rs")).unwrap();
        refresh(&mut index, &files, "/shop", &unsaved);
        assert_eq!(names(&index), ["unsaved", "aim"]);

        let large = format!("fn large() {{}}\n{}", "//\n".repeat(MAX_FILE / 3));
        edit(&mut unsaved, 2, &large);
        write("/shop/a.rs", &large).unwrap();
        refresh(&mut index, &files, "/shop", &unsaved);
        assert_eq!(names(&index), ["aim"]);

        refresh(&mut index, &files, "/other", &unsaved);
        assert_eq!(names(&index), ["elsewhere"]);
    }
}
