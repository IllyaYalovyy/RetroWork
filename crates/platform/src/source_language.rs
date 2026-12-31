//! Module-owned file recognition and source editor rules.

use std::{ffi::OsStr, path::Path, rc::Rc};

use crate::{ActivationContext, ActivationError, Contributed, ModuleId, Registry};

// The editor component shares configurations across these aliases and their
// canonical names. Its public API does not expose the editing name resolver.
const EDITOR_LANGUAGE_ALIASES: &[&str] = &[
    "plain",
    "plaintext",
    "jsonc",
    "sh",
    "c++",
    "cs",
    "scss",
    "ex",
    "js",
    "kt",
    "kts",
    "ktm",
    "makefile",
    "md",
    "mdx",
    "markdown-inline",
    "php3",
    "php4",
    "php5",
    "phtml",
    "protobuf",
    "py",
    "rb",
    "rs",
    "ts",
    "yml",
    "pyi",
];

/// An opener and the text the editor inserts after it.
#[derive(Clone, Copy, Debug)]
pub struct ClosingPair {
    /// The opening text.
    pub open: &'static str,
    /// The text inserted after it.
    pub close: &'static str,
    /// Suppress insertion inside strings and comments when syntax is available.
    pub code_only: bool,
}

/// A comment that ends with its line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineComment {
    /// What starts it, such as `//`.
    pub sign: &'static str,
    /// What starts one for the documentation, such as `///`. Each begins with `sign`.
    pub documentation: &'static [&'static str],
    /// Whether the sign only starts a comment at the start of a line or after a space,
    /// as in a shell, where `$#` is none.
    pub after_space: bool,
}

impl LineComment {
    /// A comment that `sign` starts anywhere in the code.
    pub const fn new(sign: &'static str) -> Self {
        Self {
            sign,
            documentation: &[],
            after_space: false,
        }
    }

    /// What starts the comment at the start of `line`: one of the signs for the
    /// documentation, or `sign`. A longer row of the same character, as in `////`, is
    /// not for the documentation.
    pub fn start_of(&self, line: &str) -> Option<&'static str> {
        let is_row = |start: &str, rest: &str| {
            let mut signs = start.chars();
            let first = signs.next();
            signs.all(|sign| Some(sign) == first) && rest.chars().next() == first
        };
        (self.documentation.iter().copied())
            .find(|start| (line.strip_prefix(start)).is_some_and(|rest| !is_row(start, rest)))
            .or_else(|| line.starts_with(self.sign).then_some(self.sign))
    }
}

/// A comment with an end of its own.
#[derive(Clone, Copy, Debug)]
pub struct BlockComment {
    /// What starts it, such as `/*`.
    pub open: &'static str,
    /// What ends it.
    pub close: &'static str,
    /// Whether it can have others inside, each with its own end.
    pub nests: bool,
}

/// How a string or another text in quotes is written.
#[derive(Clone, Copy, Debug)]
pub struct Quoted {
    /// What starts it. If that begins with a letter, it only counts at the start of a word.
    pub open: &'static str,
    /// What ends it.
    pub close: &'static str,
    /// Whether a backslash takes the meaning from the character after it.
    pub escapes: bool,
    /// An ASCII character that can stand any number of times before the last one of `open`,
    /// and then as often after `close`, such as the `#` of `r#"…"#`.
    pub fence: Option<char>,
    /// Whether it is always a single character. An `open` without one and a `close`
    /// behind it then has another meaning, like that of a lifetime.
    pub is_character: bool,
}

impl Quoted {
    /// A text that goes from `open` to the next `close`, whatever is between them.
    pub const fn new(open: &'static str, close: &'static str) -> Self {
        Self {
            open,
            close,
            escapes: false,
            fence: None,
            is_character: false,
        }
    }
}

/// What the editor, the language servers and the brackets know about a language. A file
/// is recognized by at least one of a name, an extension or an interpreter, whether or not
/// a server is there for it.
#[derive(Debug, Default)]
pub struct SourceLanguage {
    /// Name shown in the editor. Use the canonical grammar name for highlighting.
    pub name: &'static str,
    /// A language whose grammar colors this one, if it has none of its own.
    pub grammar: Option<&'static str>,
    /// Exact, case-sensitive file extensions without a leading dot.
    pub extensions: &'static [&'static str],
    /// Exact, case-sensitive names of files, such as `Makefile`. They come
    /// before extensions, and also hold for the name with something appended,
    /// as in `Makefile.release`, unless that extension is known.
    pub file_names: &'static [&'static str],
    /// Programs that run a file which starts with `#!` and has no other rule.
    pub interpreters: &'static [&'static str],
    /// The comment that Toggle Comment puts on a line.
    pub line_comment: Option<LineComment>,
    /// The comment with an end. Toggle Comment uses it where there is no other.
    pub block_comment: Option<BlockComment>,
    /// Strings and other quoted texts. The first that fits a place counts.
    pub quoted: &'static [Quoted],
    /// Whether a backslash also takes the meaning from the next character outside of
    /// quotes, as in a shell.
    pub escapes_code: bool,
    /// Automatic pairs replace the editor component's default pairs.
    pub closing_pairs: &'static [ClosingPair],
    /// Marks the partner of a bracket. Those in comments and quotes do not count, so the
    /// language needs its rules for both.
    pub match_brackets: bool,
    /// Columns of one indentation level and whether it is a tab character,
    /// where these files have a convention. Comes before the user's settings,
    /// and after the configuration files of a project.
    pub indentation: Option<(usize, bool)>,
}

impl SourceLanguage {
    /// What Toggle Comment puts before and after a line, if there are comments.
    pub fn commented_line(&self) -> Option<(&'static str, &'static str)> {
        let line = self.line_comment.map(|comment| (comment.sign, ""));
        line.or_else(|| (self.block_comment).map(|comment| (comment.open, comment.close)))
    }

    /// The keys it is found by: its name, and what recognizes its files.
    fn keys(&self) -> impl Iterator<Item = String> {
        std::iter::once(format!("source-language:{}", self.name))
            .chain(keys_of("source-extension", self.extensions))
            .chain(keys_of("source-file", self.file_names))
            .chain(keys_of("source-interpreter", self.interpreters))
    }
}

fn keys_of(kind: &'static str, names: &'static [&'static str]) -> impl Iterator<Item = String> {
    names.iter().map(move |name| format!("{kind}:{name}"))
}

/// Whether `name` can be that of a file or a program, without a folder.
fn is_file_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0'])
}

/// The registry of all languages, which the Editor owns. Contributions become visible together at
/// activation commit and are removed together at shutdown.
pub struct SourceLanguages(Registry<Rc<SourceLanguage>>);

impl SourceLanguages {
    /// Creates an empty registry for the module providing source documents.
    pub fn new(owner: ModuleId) -> Self {
        Self(Registry::new(owner))
    }

    /// Registers a language during activation. The contributor must be the
    /// registry owner or depend on it. Editor component aliases, duplicate
    /// names and duplicate files are rejected before any keys are staged.
    pub fn register(
        &self,
        cx: &mut ActivationContext<'_>,
        language: SourceLanguage,
    ) -> Result<(), ActivationError> {
        if EDITOR_LANGUAGE_ALIASES.contains(&language.name) {
            return Err(ActivationError::new(format!(
                "`{}` is an editor component alias. Choose a canonical language name.",
                language.name
            )));
        }
        let valid_name = |name: &str| {
            !name.is_empty()
                && name.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte)
                })
        };
        let is_sign = |sign: &str| !sign.is_empty() && !sign.contains(char::is_whitespace);
        let names = [language.file_names, language.interpreters];
        if !valid_name(language.name)
            || language.name == "text"
            || (language.extensions.is_empty() && names.iter().all(|names| names.is_empty()))
            || language
                .extensions
                .iter()
                .any(|extension| extension.is_empty() || extension.contains(['.', '/', '\\', '\0']))
            || !(names.into_iter().flatten()).all(|name| is_file_name(name))
            || language.line_comment.is_some_and(|comment| {
                !is_sign(comment.sign)
                    || (comment.documentation.iter())
                        .any(|start| !is_sign(start) || !start.starts_with(comment.sign))
            })
            || (language.block_comment)
                .is_some_and(|comment| !is_sign(comment.open) || !is_sign(comment.close))
            || (language.quoted.iter()).any(|quoted| {
                !is_sign(quoted.open)
                    || !is_sign(quoted.close)
                    || quoted.fence.is_some_and(|fence| !fence.is_ascii())
            })
            || language
                .closing_pairs
                .iter()
                .any(|pair| pair.open.is_empty() || pair.close.is_empty())
        {
            return Err(ActivationError::new(format!(
                "invalid source language registration for `{}`",
                language.name
            )));
        }
        let keys = language.keys().collect();
        self.0.register_keys(cx, keys, Rc::new(language))
    }

    /// Lets files with one of `names` have a language that another module registered,
    /// until the contributor stops. For a tool whose files are written in a common language.
    /// The contributor must depend on the registry owner and on the module of the language.
    /// A name that is already taken is rejected.
    pub fn register_file_names(
        &self,
        cx: &mut ActivationContext<'_>,
        language: &str,
        names: &'static [&'static str],
    ) -> Result<(), ActivationError> {
        let known = (self.get(language))
            .ok_or_else(|| ActivationError::new(format!("no source language `{language}`")))?;
        if !names.iter().all(|name| is_file_name(name)) {
            return Err(ActivationError::new(format!(
                "invalid file name for `{language}`"
            )));
        }
        self.0
            .register_keys(cx, keys_of("source-file", names).collect(), known)
    }

    /// All languages, by name.
    pub fn all(&self) -> Vec<Rc<SourceLanguage>> {
        let languages = self.0.values().into_iter();
        let mut languages: Vec<_> = languages.map(Contributed::into_data).collect();
        languages.sort_by_key(|language| language.name);
        languages.dedup_by_key(|language| language.name);
        languages
    }

    fn find(&self, kind: &str, name: &str) -> Option<Rc<SourceLanguage>> {
        let found = self.0.get(&format!("{kind}:{name}"))?;
        Some(found.into_data())
    }

    /// Returns the registered rules for a language name.
    pub fn get(&self, name: &str) -> Option<Rc<SourceLanguage>> {
        self.find("source-language", name)
    }

    /// Returns the rules for a file by its name, its last extension, or its
    /// name without that extension.
    pub fn for_path(&self, path: &Path) -> Option<Rc<SourceLanguage>> {
        let named = |name: Option<&OsStr>| self.find("source-file", name?.to_str()?);
        let extended =
            |extension: Option<&OsStr>| self.find("source-extension", extension?.to_str()?);
        named(path.file_name())
            .or_else(|| extended(path.extension()))
            .or_else(|| named(path.file_stem()))
    }

    /// Returns the rules for a file by its path, or else by the program its
    /// first line asks for, as in `#!/usr/bin/env bash`.
    pub fn for_file(&self, path: &Path, text: &str) -> Option<Rc<SourceLanguage>> {
        self.for_path(path).or_else(|| {
            let command = text.strip_prefix("#!")?.lines().next()?;
            let mut words = command.split_whitespace();
            let program = |word: &str| word.rsplit('/').next().map(str::to_owned);
            let first = program(words.next()?)?;
            let program = if first == "env" {
                program(words.find(|word| !word.starts_with('-') && !word.contains('='))?)?
            } else {
                first
            };
            self.find("source-interpreter", &program)
        })
    }

    /// Identifies the module that registered the named language.
    pub fn contributor(&self, name: &str) -> Option<ModuleId> {
        let language = self.0.get(&format!("source-language:{name}"))?;
        Some(language.guard().owner().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dependency, Module, ModuleManifest, Platform};
    use semver::Version;

    struct Editor;

    impl Module for Editor {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.editor", "Editor", Version::new(0, 1, 0))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.provide(Rc::new(SourceLanguages::new(cx.module().clone())))
        }
    }

    struct Adapter {
        id: &'static str,
        depends_on_editor: bool,
        activate: fn(&SourceLanguages, &mut ActivationContext<'_>) -> Result<(), ActivationError>,
    }

    impl Module for Adapter {
        fn manifest(&self) -> ModuleManifest {
            let manifest = ModuleManifest::bundled(self.id, self.id, Version::new(0, 1, 0));
            if self.depends_on_editor {
                manifest.depends_on(Dependency::literal("test.editor", "^0.1"))
            } else {
                manifest
            }
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let languages: Rc<SourceLanguages> = cx.require_service()?;
            (self.activate)(&languages, cx)
        }
    }

    fn language(name: &'static str, extensions: &'static [&'static str]) -> SourceLanguage {
        SourceLanguage {
            name,
            extensions,
            line_comment: Some(LineComment::new("#")),
            ..SourceLanguage::default()
        }
    }

    #[test]
    fn files_are_recognized_by_name_extension_or_first_line() {
        let platform = Platform::builder()
            .module(Editor)
            .module(Adapter {
                id: "test.adapter",
                depends_on_editor: true,
                activate: |languages, cx| {
                    languages.register(
                        cx,
                        SourceLanguage {
                            name: "build",
                            file_names: &["Build", ".build"],
                            ..SourceLanguage::default()
                        },
                    )?;
                    languages.register(
                        cx,
                        SourceLanguage {
                            interpreters: &["script"],
                            ..language("script", &["scr"])
                        },
                    )?;
                    let nothing = languages.register(cx, language("nothing", &[]));
                    assert!(nothing.is_err(), "no file could have this language");
                    Ok(())
                },
            })
            .build();
        let languages = platform.services().get::<SourceLanguages>().unwrap();
        let names: Vec<_> = languages.all().iter().map(|rules| rules.name).collect();
        assert_eq!(names, ["build", "script"]);
        let of = |path: &str, text: &str| {
            (languages.for_file(Path::new(path), text)).map(|rules| rules.name)
        };
        for path in [
            "Build",
            "a/Build",
            "Build.release",
            ".build",
            ".build.local",
        ] {
            assert_eq!(of(path, ""), Some("build"), "{path}");
        }
        assert_eq!(of("Build.scr", ""), Some("script"));
        assert_eq!(of("build", ""), None);
        for line in [
            "#!/bin/script",
            "#!/usr/bin/env script -x",
            "#! /usr/bin/env -S A=b script",
        ] {
            assert_eq!(
                of("run", &format!("{line}\nrest")),
                Some("script"),
                "{line}"
            );
        }
        for text in ["", "#!", "#!/usr/bin/env", "#!/bin/other", "script"] {
            assert_eq!(of("run", text), None, "{text}");
        }
    }

    #[test]
    fn a_module_adds_its_files_to_the_language_of_another() {
        let platform = Platform::builder()
            .module(Editor)
            .module(Adapter {
                id: "test.a-language",
                depends_on_editor: true,
                activate: |languages, cx| languages.register(cx, language("script", &["scr"])),
            })
            .module(Adapter {
                id: "test.b-tool",
                depends_on_editor: true,
                activate: |languages, cx| {
                    let unknown = languages.register_file_names(cx, "other", &["Tool.lock"]);
                    assert!(unknown.is_err());
                    assert!((languages.register_file_names(cx, "script", &["a/b"])).is_err());
                    languages.register_file_names(cx, "script", &["Tool.lock"])
                },
            })
            .build();
        let languages = platform.services().get::<SourceLanguages>().unwrap();
        let of_tool = || languages.for_path(Path::new("project/Tool.lock"));
        assert!(Rc::ptr_eq(
            &of_tool().unwrap(),
            &languages.get("script").unwrap()
        ));
        assert_eq!(languages.all().len(), 1);
        assert_eq!(
            languages.contributor("script").unwrap().as_str(),
            "test.a-language"
        );
        drop(platform.begin_shutdown());
        assert!(of_tool().is_none());
    }

    #[test]
    fn a_comment_is_for_the_documentation_unless_its_sign_goes_on() {
        let comment = LineComment {
            documentation: &["///", "//!"],
            ..LineComment::new("//")
        };
        for (line, start) in [
            ("// a", Some("//")),
            ("/// a", Some("///")),
            ("///", Some("///")),
            ("//! a", Some("//!")),
            ("//// a", Some("//")),
            ("/ a", None),
        ] {
            assert_eq!(comment.start_of(line), start, "{line}");
        }
    }

    #[test]
    fn language_keys_commit_and_clean_up_together() {
        let platform = Platform::builder()
            .module(Editor)
            .module(Adapter {
                id: "test.adapter",
                depends_on_editor: true,
                activate: |languages, cx| {
                    assert!(languages.register(cx, language("text", &["txt"])).is_err());
                    let alias = languages
                        .register(cx, language("rs", &["script"]))
                        .unwrap_err();
                    assert!(alias.to_string().contains("editor component alias"));
                    languages.register(cx, language("script", &["script", "scr"]))?;
                    let error = languages
                        .register(cx, language("another", &["scr", "new"]))
                        .unwrap_err();
                    assert!(error.to_string().contains("source-extension:scr"));
                    assert!(languages.get("script").is_none(), "still staged");
                    languages.register(cx, language("another", &["new"]))
                },
            })
            .build();
        let languages = platform.services().get::<SourceLanguages>().unwrap();
        assert_eq!(
            languages.contributor("script").unwrap().as_str(),
            "test.adapter"
        );
        for path in ["file.script", "file.scr"] {
            assert!(Rc::ptr_eq(
                &languages.for_path(Path::new(path)).unwrap(),
                &languages.get("script").unwrap(),
            ));
        }
        assert_eq!(
            languages.for_path(Path::new("file.new")).unwrap().name,
            "another"
        );
        assert!(languages.for_path(Path::new("file.SCRIPT")).is_none());
        assert!(languages.for_path(Path::new("no-extension")).is_none());
        drop(platform.begin_shutdown());
        assert!(languages.contributor("script").is_none());
        for path in ["file.script", "file.scr", "file.new"] {
            assert!(languages.for_path(Path::new(path)).is_none());
        }
    }

    #[test]
    fn conflicts_and_missing_dependencies_leave_no_language_keys() {
        let platform = Platform::builder()
            .module(Editor)
            .module(Adapter {
                id: "test.a-first",
                depends_on_editor: true,
                activate: |languages, cx| languages.register(cx, language("script", &["scr"])),
            })
            .module(Adapter {
                id: "test.b-conflict",
                depends_on_editor: true,
                activate: |languages, cx| {
                    languages.register(cx, language("pending", &["pending"]))?;
                    assert!(
                        languages
                            .register(cx, language("script", &["new"]))
                            .is_err()
                    );
                    languages.register(cx, language("other", &["new", "scr"]))
                },
            })
            .module(Adapter {
                id: "test.c-retry",
                depends_on_editor: true,
                activate: |languages, cx| {
                    languages.register(cx, language("pending", &["pending", "new"]))
                },
            })
            .module(Adapter {
                id: "test.undeclared",
                depends_on_editor: false,
                activate: |_, _| panic!("dependency check must reject access"),
            })
            .build();
        for (id, reason) in [
            ("test.b-conflict", "source-extension:scr"),
            ("test.undeclared", "not a declared dependency"),
        ] {
            let modules = platform.modules();
            let report = modules
                .iter()
                .find(|item| item.manifest.id.as_str() == id)
                .unwrap();
            let crate::ModuleState::Rejected(error) = &report.state else {
                panic!("expected rejection for {id}");
            };
            assert!(error.to_string().contains(reason), "{error}");
        }
        let languages = platform.services().get::<SourceLanguages>().unwrap();
        assert_eq!(
            languages.contributor("script").unwrap().as_str(),
            "test.a-first"
        );
        assert_eq!(
            languages.contributor("pending").unwrap().as_str(),
            "test.c-retry"
        );
        assert!(languages.get("other").is_none());
        assert_eq!(
            languages.for_path(Path::new("file.new")).unwrap().name,
            "pending"
        );
    }
}
