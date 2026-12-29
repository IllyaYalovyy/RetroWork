//! The tools with which a model looks at the files of a project, if its program
//! has none that keep to the rules. They change nothing, stay in the folder of
//! the project, and find no hidden files except those that the user opened.

use std::{
    io,
    path::{Path, PathBuf},
};

use grep_regex::RegexMatcher;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::Lossy};
use retrowork_host::{
    files::{
        File, Files,
        walk::{Found, Walk},
    },
    place::Place,
    work::{Cancellation, Link, Lost, Never, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::hidden;

/// The most text that a tool returns, in bytes. A model on the user's machine
/// often has room for a few such texts only.
const MAX_RESULT: usize = 16 * 1024;
/// The most of a line that a search returns, in characters.
const MAX_LINE: usize = 200;
/// The largest file that is read, in bytes.
const MAX_FILE: u64 = 4 << 20;

/// Something that a model can ask for.
pub(crate) struct Tool {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    /// The names of its arguments, with their types and what they mean.
    arguments: &'static [(&'static str, &'static str, &'static str)],
    /// The argument that it needs, if it needs one.
    needs: &'static [&'static str],
}

pub(crate) const TOOLS: [Tool; 3] = [
    Tool {
        name: "read_file",
        description: "Returns the lines of a file, each with its number.",
        arguments: &[
            (
                "path",
                "string",
                "The path of the file from the folder of the project",
            ),
            (
                "first_line",
                "integer",
                "The line to start at. The first one if it is left out",
            ),
        ],
        needs: &["path"],
    },
    Tool {
        name: "search",
        description: "Finds the lines that match a regular expression, in all files of the project.",
        arguments: &[
            (
                "pattern",
                "string",
                "The regular expression, such as `fn parse\\(`",
            ),
            ("path", "string", "Searches only this file or folder"),
        ],
        needs: &["pattern"],
    },
    Tool {
        name: "list_files",
        description: "Lists the files of the project.",
        arguments: &[(
            "path",
            "string",
            "Lists only the files in this folder and below it",
        )],
        needs: &[],
    },
];

impl Tool {
    /// The JSON schema of its arguments.
    pub(crate) fn schema(&self) -> Value {
        let argument = |(name, kind, description): &(&str, &str, &str)| {
            let schema = json!({ "type": kind, "description": description });
            ((*name).to_owned(), schema)
        };
        json!({
            "type": "object",
            "properties": self.arguments.iter().map(argument).collect::<Map<_, _>>(),
            "required": self.needs,
            "additionalProperties": false,
        })
    }
}

/// Uses a tool for a model.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct UseTool {
    /// The folder of the project.
    pub(crate) folder: PathBuf,
    /// The hidden files in it that the model may see.
    pub(crate) opened: Vec<String>,
    /// The name of the tool.
    pub(crate) name: String,
    /// What the model tells it.
    #[serde(with = "retrowork_host::json")]
    pub(crate) arguments: Value,
}

impl Work for UseTool {
    const NAME: &'static str = "use a tool for a model";
    type Request = Never;
    type Event = Never;
    /// What the tool says, or what is wrong.
    type Answer = Result<String, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let files = place.files();
        let root = (files.canonicalize(&self.folder))
            .map_err(|error| format!("Cannot read {}: {error}", self.folder.display()))?;
        let project = Project {
            files,
            root,
            opened: &self.opened,
            over: link.over(),
        };
        project.call(&self.name, &self.arguments)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The files that a model may see.
struct Project<'a> {
    files: &'a Files,
    root: PathBuf,
    /// The hidden ones among them.
    opened: &'a [String],
    /// Tells when nobody waits for a tool any more.
    over: &'a Cancellation,
}

/// What a model tells a tool.
#[derive(Deserialize)]
struct Arguments {
    #[serde(default)]
    path: String,
    #[serde(default)]
    first_line: usize,
    #[serde(default)]
    pattern: String,
}

/// The lines that a tool returns.
#[derive(Default)]
struct Lines {
    text: String,
    is_full: bool,
}

impl Lines {
    /// Adds a line, and tells whether there was room for it.
    fn add(&mut self, line: &str) -> bool {
        self.is_full |= self.text.len() + line.len() > MAX_RESULT;
        if !self.is_full {
            self.text.push_str(line);
            self.text.push('\n');
        }
        !self.is_full
    }

    /// All lines, or `nothing` if there are none. Tells how to get the `rest`.
    fn finish(mut self, nothing: &str, rest: &str) -> String {
        if self.is_full {
            self.text.push_str(rest);
        } else if self.text.is_empty() {
            self.text.push_str(nothing);
        }
        self.text
    }
}

impl Project<'_> {
    /// Does what a model asks of the tool `name`, or says what is wrong.
    fn call(&self, name: &str, arguments: &Value) -> Result<String, String> {
        let Arguments {
            path,
            first_line,
            pattern,
        } = Deserialize::deserialize(arguments)
            .map_err(|error| format!("The arguments are not understood: {error}"))?;
        match name {
            "read_file" => self.read(&path, first_line.max(1)),
            "search" => self.search(&pattern, &path),
            "list_files" => self.list(&path),
            _ => Err(format!("There is no tool {name}")),
        }
    }

    /// The file or folder that a model names, if it may see that.
    fn find(&self, path: &str) -> Result<PathBuf, String> {
        let found = (self.files.canonicalize(&self.root.join(path)))
            .map_err(|error| format!("Cannot read {path}: {error}"))?;
        let below = (found.strip_prefix(&self.root))
            .map_err(|_| format!("{path} is outside of the project"))?;
        match hidden::is_open(self.opened, below) {
            true => Ok(found),
            false => Err(format!("{path} is hidden, and closed to you")),
        }
    }

    /// The path of a file from the folder of the project, as a model knows it.
    fn below<'b>(&self, path: &'b Path) -> &'b Path {
        path.strip_prefix(&self.root).unwrap_or(path)
    }

    /// The files at and below `path` that Git does not ignore. There are no more once
    /// nobody waits for them.
    fn walk(&self, path: &str) -> Result<impl Iterator<Item = PathBuf>, String> {
        let is_open = |found: &Found| {
            let path = self.below(&found.path);
            // An opened file can be in a closed folder.
            hidden::is_open(self.opened, path)
                || self.opened.iter().any(|it| Path::new(it).starts_with(path))
        };
        let walk = Walk::new(self.files, &self.find(path)?).only(is_open);
        Ok(walk
            .take_while(|_| !self.over.is_cancelled())
            .filter_map(Result::ok)
            .filter(Found::is_file)
            .map(|found| found.path))
    }

    fn read(&self, path: &str, first_line: usize) -> Result<String, String> {
        let file = self.find(path)?;
        let text = self.files.read_to_string_up_to(&file, MAX_FILE);
        let text = text.map_err(|error| match error.kind() {
            io::ErrorKind::FileTooLarge => format!("{path} is too large"),
            _ => format!("Cannot read {path}: {error}"),
        })?;
        let mut lines = Lines::default();
        let numbered = text.lines().enumerate().skip(first_line - 1);
        let end = (numbered.map(|(row, line)| (row + 1, line)))
            .find(|(number, line)| !lines.add(&format!("{number:>6} {line}")));
        let rest = end.map_or_else(String::new, |(line, _)| {
            format!("The file goes on at line {line}")
        });
        Ok(lines.finish("The file has no such line", &rest))
    }

    fn search(&self, pattern: &str, path: &str) -> Result<String, String> {
        let matcher = RegexMatcher::new_line_matcher(pattern).map_err(|error| error.to_string())?;
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(0))
            .build();
        let mut lines = Lines::default();
        for path in self.walk(path)? {
            // A file that cannot be read has no lines.
            let Ok(file) = self.files.open(&path) else {
                continue;
            };
            let name = self.below(&path).display();
            let found = Lossy(|number, line| {
                let line: String = line.trim().chars().take(MAX_LINE).collect();
                Ok(lines.add(&format!("{name}:{number}: {line}")))
            });
            let _ = searcher.search_reader(&matcher, Reading(file, self.over), found);
            if lines.is_full {
                break;
            }
        }
        Ok(lines.finish(
            "No line matches",
            "There are more. Search for something rarer",
        ))
    }

    fn list(&self, path: &str) -> Result<String, String> {
        let mut lines = Lines::default();
        let mut names = (self.walk(path)?).map(|path| self.below(&path).display().to_string());
        let _ = names.all(|name| lines.add(&name));
        Ok(lines.finish("There are no files", "There are more. List a folder"))
    }
}

/// A file that ends early when nobody waits for what is in it any more.
struct Reading<'a>(File, &'a Cancellation);

impl io::Read for Reading<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.1.is_cancelled() {
            return Ok(0);
        }
        self.0.read(bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};

    use retrowork_host::{
        files::Memory,
        work::{Told, Works},
    };

    use super::*;

    /// Files with one line each, and one beside the folder of the project.
    fn shop() -> Files {
        let files: Files = Arc::new(Memory::new());
        for (path, line) in [
            ("/shop/src/main.rs", "fn main() { secret(); }"),
            ("/shop/src/deep/part.rs", "fn part() {}"),
            ("/shop/.env", "secret=1"),
            ("/shop/.cargo/config.toml", "secret = 2"),
            ("/shop/.cargo/credentials.toml", "secret = 3"),
            ("/shop/.gitignore", "made.rs"),
            ("/shop/made.rs", "fn secret() {}"),
            ("/outside.rs", "secret"),
        ] {
            let path = Path::new(path);
            files.create_dir_all(path.parent().unwrap()).unwrap();
            files.write(path, format!("{line}\n").as_bytes()).unwrap();
        }
        (files.symlink(Path::new("../.env"), Path::new("/shop/src/link"))).unwrap();
        files
    }

    /// What a tool says, whether it can do its work or not.
    fn call(files: &Files, name: &str, arguments: Value) -> String {
        let mut works = Works::default();
        works.add::<UseTool>();
        let place = Place::without_programs(Files::clone(files), works);
        let work = UseTool {
            folder: "/shop".into(),
            opened: vec![".cargo/config.toml".into()],
            name: name.into(),
            arguments,
        };
        let (sender, said) = mpsc::channel();
        let sink = Arc::new(move |told| sender.send(told).is_ok());
        let _work = place.start(work, sink).unwrap();
        let Told::Ended(said) = said.recv().unwrap();
        said.unwrap_or_else(|problem| format!("Error: {problem}"))
    }

    #[test]
    fn a_model_finds_and_reads_the_files_of_the_project() {
        let files = shop();
        assert_eq!(
            call(&files, "list_files", json!({})),
            ".cargo/config.toml\nsrc/deep/part.rs\nsrc/main.rs\n"
        );
        assert_eq!(
            call(&files, "search", json!({ "pattern": "secret" })),
            ".cargo/config.toml:1: secret = 2\nsrc/main.rs:1: fn main() { secret(); }\n"
        );
        let search = |pattern: &str, path: &str| {
            call(
                &files,
                "search",
                json!({ "pattern": pattern, "path": path }),
            )
        };
        assert_eq!(
            search("^fn", "src/deep"),
            "src/deep/part.rs:1: fn part() {}\n"
        );
        assert_eq!(search("secret", "src/deep/part.rs"), "No line matches");
        assert!(search("(", "").starts_with("Error: "));
        let read = |arguments| call(&files, "read_file", arguments);
        let main = json!({ "path": "src/main.rs", "first_line": 1 });
        assert_eq!(read(main), "     1 fn main() { secret(); }\n");
        let after = json!({ "path": "src/main.rs", "first_line": 9 });
        assert_eq!(read(after), "The file has no such line");
    }

    #[test]
    fn a_model_sees_nothing_that_is_closed_to_it() {
        let files = shop();
        for (path, reason) in [
            (".env", "is hidden"),
            ("src/link", "is hidden"),
            (".cargo/credentials.toml", "is hidden"),
            ("../outside.rs", "is outside"),
            ("/outside.rs", "is outside"),
            ("src/gone.rs", "Cannot read"),
            ("src", "Cannot read"),
        ] {
            let said = call(&files, "read_file", json!({ "path": path }));
            assert!(
                said.starts_with("Error: ") && said.contains(reason),
                "{said}"
            );
        }
        for name in ["search", "list_files"] {
            let look = |path: &str| {
                let arguments = json!({ "pattern": "secret", "path": path });
                call(&files, name, arguments)
            };
            let said = look(".cargo/..");
            assert!(
                !said.contains("credentials") && !said.contains(".env"),
                "{said}"
            );
            assert!(look("/").contains("is outside"));
        }
        assert!(call(&files, "delete", json!({})).contains("no tool delete"));
        assert!(call(&files, "read_file", json!({ "path": 1 })).contains("not understood"));
    }

    #[test]
    fn long_results_are_cut() {
        let files = shop();
        let long = "// A line that is long enough\n".repeat(1_000);
        (files.write(Path::new("/shop/src/long.rs"), long.as_bytes())).unwrap();
        let said = call(&files, "read_file", json!({ "path": "src/long.rs" }));
        let (_, line) = said.rsplit_once("The file goes on at line ").unwrap();
        let next = json!({ "path": "src/long.rs", "first_line": line.parse::<usize>().unwrap() });
        let next = call(&files, "read_file", next);
        assert!(next.trim_start().starts_with(line), "{next}");
        let said = call(&files, "search", json!({ "pattern": "enough" }));
        assert!(said.len() < MAX_RESULT + 100 && said.contains("There are more"));

        let larger = " ".repeat(MAX_FILE as usize + 1);
        (files.write(Path::new("/shop/src/long.rs"), larger.as_bytes())).unwrap();
        let said = call(&files, "read_file", json!({ "path": "src/long.rs" }));
        assert_eq!(said, "Error: src/long.rs is too large");
    }

    #[test]
    fn a_tool_ends_when_nobody_waits_for_it() {
        let files = shop();
        let over = Cancellation::default();
        let project = Project {
            files: &files,
            root: "/shop".into(),
            opened: &[],
            over: &over,
        };
        let main = Path::new("/shop/src/main.rs");
        let read = || io::read_to_string(Reading(files.open(main).unwrap(), &over)).unwrap();
        assert_eq!(read(), "fn main() { secret(); }\n");
        over.cancel();
        assert_eq!(read(), "");
        assert_eq!(project.list(""), Ok("There are no files".into()));
        assert_eq!(project.search("fn", ""), Ok("No line matches".into()));
    }
}
