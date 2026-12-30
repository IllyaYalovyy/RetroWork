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

/// Editing rules selected for a file independently of language server availability.
/// It is recognized by at least one of a name, an extension or an interpreter.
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
    /// Prefix inserted or removed by Toggle Comment.
    pub line_comment: Option<&'static str>,
    /// What closes a commented line, for languages that need it.
    pub line_comment_end: &'static str,
    /// Automatic pairs replace the editor component's default pairs.
    pub closing_pairs: &'static [ClosingPair],
    /// Highlight matching structural brackets using Rust lexical rules.
    pub match_brackets: bool,
    /// Columns of one indentation level and whether it is a tab character,
    /// where these files have a convention. Comes before the user's settings,
    /// and after the configuration files of a project.
    pub indentation: Option<(usize, bool)>,
}

impl SourceLanguage {
    /// The keys it is found by: its name, and what recognizes its files.
    fn keys(&self) -> impl Iterator<Item = String> {
        let of = |kind: &'static str, names: &'static [&'static str]| {
            names.iter().map(move |name| format!("{kind}:{name}"))
        };
        std::iter::once(format!("source-language:{}", self.name))
            .chain(of("source-extension", self.extensions))
            .chain(of("source-file", self.file_names))
            .chain(of("source-interpreter", self.interpreters))
    }
}

/// The Editor's language registry. Contributions become visible together at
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
        let names = [language.file_names, language.interpreters];
        if !valid_name(language.name)
            || language.name == "text"
            || (language.extensions.is_empty() && names.iter().all(|names| names.is_empty()))
            || language
                .extensions
                .iter()
                .any(|extension| extension.is_empty() || extension.contains(['.', '/', '\\', '\0']))
            || (names.into_iter().flatten())
                .any(|name| name.is_empty() || name.contains(['/', '\\', '\0']))
            || language
                .line_comment
                .is_some_and(|token| token.is_empty() || token.chars().any(char::is_whitespace))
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
            line_comment: Some("#"),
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
