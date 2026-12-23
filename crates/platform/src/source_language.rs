//! Module-owned file recognition and source editor rules.

use std::{path::Path, rc::Rc};

use crate::{ActivationContext, ActivationError, ModuleId, Registry};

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
#[derive(Debug)]
pub struct SourceLanguage {
    /// Name shown in the editor. Use the canonical grammar name for highlighting.
    pub name: &'static str,
    /// Exact, case-sensitive file extensions without a leading dot.
    pub extensions: &'static [&'static str],
    /// Prefix inserted or removed by Toggle Comment.
    pub line_comment: Option<&'static str>,
    /// Automatic pairs replace the editor component's default pairs.
    pub closing_pairs: &'static [ClosingPair],
    /// Highlight matching structural brackets using Rust lexical rules.
    pub match_brackets: bool,
}

/// The Editor's language registry. Contributions become visible together at
/// activation commit and are removed together at shutdown.
pub struct SourceLanguages(Registry<Rc<SourceLanguage>>);

impl SourceLanguages {
    /// Creates an empty registry for the module providing source documents.
    pub fn new(owner: ModuleId) -> Self {
        Self(Registry::new(owner))
    }

    /// Registers a language during activation. The contributor must depend on
    /// the registry owner. Editor component aliases, duplicate names and
    /// duplicate extensions are rejected before any keys are staged.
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
        if !valid_name(language.name)
            || language.name == "text"
            || language.extensions.is_empty()
            || language
                .extensions
                .iter()
                .any(|extension| extension.is_empty() || extension.contains(['.', '/', '\\', '\0']))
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
        let keys = std::iter::once(format!("source-language:{}", language.name))
            .chain(
                language
                    .extensions
                    .iter()
                    .map(|ext| format!("source-extension:{ext}")),
            )
            .collect();
        self.0.register_keys(cx, keys, Rc::new(language))
    }

    /// Returns the registered rules for a language name.
    pub fn get(&self, name: &str) -> Option<Rc<SourceLanguage>> {
        self.0.get(&format!("source-language:{name}"))
    }

    /// Returns the rules for the last extension of a file.
    pub fn for_path(&self, path: &Path) -> Option<Rc<SourceLanguage>> {
        self.0
            .get(&format!("source-extension:{}", path.extension()?.to_str()?))
    }

    /// Identifies the module that registered the named language.
    pub fn contributor(&self, name: &str) -> Option<ModuleId> {
        self.0.contributor(&format!("source-language:{name}"))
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
            closing_pairs: &[],
            match_brackets: false,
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
            let report = platform
                .modules()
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
