//! The tools with which a model looks at the files of a project, if its program
//! has none that keep to the rules. They change nothing, stay in the folder of
//! the project, and find no hidden files except those that the user opened.

use std::{
    fs,
    path::{Path, PathBuf},
};

use grep_regex::RegexMatcher;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::Lossy};
use ignore::WalkBuilder;
use serde::Deserialize;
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

/// The files that a model may see.
pub(crate) struct Files {
    root: PathBuf,
    /// The hidden ones among them.
    opened: Vec<String>,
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

impl Files {
    pub(crate) fn new(root: &Path, opened: Vec<String>) -> Result<Self, String> {
        let root = (root.canonicalize())
            .map_err(|error| format!("Cannot read {}: {error}", root.display()))?;
        Ok(Self { root, opened })
    }

    /// Does what a model asks of the tool `name`, or says what is wrong.
    pub(crate) fn call(&self, name: &str, arguments: &Value) -> Result<String, String> {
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
        let found = (self.root.join(path).canonicalize())
            .map_err(|error| format!("Cannot read {path}: {error}"))?;
        let below = (found.strip_prefix(&self.root))
            .map_err(|_| format!("{path} is outside of the project"))?;
        match hidden::is_open(&self.opened, below) {
            true => Ok(found),
            false => Err(format!("{path} is hidden, and closed to you")),
        }
    }

    /// The files at and below `path` that Git does not ignore, with their names
    /// from the folder of the project.
    fn walk(&self, path: &str) -> Result<impl Iterator<Item = (String, PathBuf)>, String> {
        let (root, opened) = (self.root.clone(), self.opened.clone());
        let below = move |path: &Path| path.strip_prefix(&root).unwrap_or(path).to_owned();
        let name = below.clone();
        let walk = WalkBuilder::new(self.find(path)?)
            .hidden(false)
            .require_git(false)
            .git_global(false)
            .sort_by_file_path(Path::cmp)
            .filter_entry(move |entry| {
                let path = below(entry.path());
                // An opened file can be in a closed folder.
                hidden::is_open(&opened, &path)
                    || opened.iter().any(|it| Path::new(it).starts_with(&path))
            })
            .build();
        Ok((walk.filter_map(Result::ok))
            .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
            .map(move |entry| (name(entry.path()).display().to_string(), entry.into_path())))
    }

    fn read(&self, path: &str, first_line: usize) -> Result<String, String> {
        let file = self.find(path)?;
        let problem = |error: std::io::Error| format!("Cannot read {path}: {error}");
        if fs::metadata(&file).map_err(problem)?.len() > MAX_FILE {
            return Err(format!("{path} is too large"));
        }
        let text = fs::read_to_string(&file).map_err(problem)?;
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
        for (name, file) in self.walk(path)? {
            let found = Lossy(|number, line| {
                let line: String = line.trim().chars().take(MAX_LINE).collect();
                Ok(lines.add(&format!("{name}:{number}: {line}")))
            });
            // A file that cannot be read has no lines.
            let _ = searcher.search_path(&matcher, &file, found);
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
        let _ = self.walk(path)?.all(|(name, _)| lines.add(&name));
        Ok(lines.finish("There are no files", "There are more. List a folder"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files with one line each, and a folder beside them.
    fn project() -> (tempfile::TempDir, Files) {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        for (path, line) in [
            ("src/main.rs", "fn main() { secret(); }"),
            ("src/deep/part.rs", "fn part() {}"),
            (".env", "secret=1"),
            (".cargo/config.toml", "secret = 2"),
            (".cargo/credentials.toml", "secret = 3"),
            (".gitignore", "made.rs"),
            ("made.rs", "fn secret() {}"),
            ("../outside.rs", "secret"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{line}\n")).unwrap();
        }
        std::os::unix::fs::symlink("../.env", root.join("src/link")).unwrap();
        let files = Files::new(&root, vec![".cargo/config.toml".into()]).unwrap();
        (folder, files)
    }

    /// What a tool says, whether it can do its work or not.
    fn call(files: &Files, name: &str, arguments: Value) -> String {
        (files.call(name, &arguments)).unwrap_or_else(|problem| format!("Error: {problem}"))
    }

    #[test]
    fn a_model_finds_and_reads_the_files_of_the_project() {
        let (_folder, files) = project();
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
        let (folder, files) = project();
        for (path, reason) in [
            (".env", "is hidden"),
            ("src/link", "is hidden"),
            (".cargo/credentials.toml", "is hidden"),
            ("../outside.rs", "is outside"),
            ("/etc/passwd", "is outside"),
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
            let said = call(
                &files,
                name,
                json!({ "pattern": "secret", "path": ".cargo/.." }),
            );
            assert!(
                !said.contains("credentials") && !said.contains(".env"),
                "{said}"
            );
            let outside = folder.path().display().to_string();
            let said = call(
                &files,
                name,
                json!({ "pattern": "secret", "path": outside }),
            );
            assert!(said.contains("is outside"), "{said}");
        }
        assert!(call(&files, "delete", json!({})).contains("no tool delete"));
        assert!(call(&files, "read_file", json!({ "path": 1 })).contains("not understood"));
    }

    #[test]
    fn long_results_are_cut() {
        let (_folder, files) = project();
        let long = "// A line that is long enough\n".repeat(1_000);
        fs::write(files.root.join("src/long.rs"), long).unwrap();
        let said = call(&files, "read_file", json!({ "path": "src/long.rs" }));
        let (_, line) = said.rsplit_once("The file goes on at line ").unwrap();
        let next = json!({ "path": "src/long.rs", "first_line": line.parse::<usize>().unwrap() });
        let next = call(&files, "read_file", next);
        assert!(next.trim_start().starts_with(line), "{next}");
        let said = call(&files, "search", json!({ "pattern": "enough" }));
        assert!(said.len() < MAX_RESULT + 100 && said.contains("There are more"));
    }
}
