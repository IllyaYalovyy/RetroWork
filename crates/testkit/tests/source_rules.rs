//! Mechanical source rules, checked over the whole workspace.
//!
//! Missing documentation is caught by the compiler's `missing_docs` lint, which
//! the gate's Clippy step turns into an error. These rules cover what no lint
//! does:
//!
//! - Comments are self-contained: they do not point to documents, design
//!   records, milestones, tickets or task identifiers.
//! - Every crate that runs in the window or beside its files refuses to reach files and
//!   programs directly.
//! - The license file is present.
//!
//! Whether a comment is accurate, clear or worth keeping is a review question.

use std::{
    fs,
    path::{Path, PathBuf},
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every workspace `.rs`, `.toml` and `.sh` file and the Makefile, outside
/// build output, project fixtures and prose.
fn files(directory: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(name.as_str(), "target" | ".git" | "docs" | "fixtures") {
                files(&path, out);
            }
        } else if name.ends_with(".rs")
            || name.ends_with(".toml")
            || name.ends_with(".sh")
            || name == "Makefile"
        {
            out.push(path);
        }
    }
}

/// `(path relative to the workspace, contents)` of every checked file.
fn sources() -> Vec<(String, String)> {
    let root = workspace();
    let mut paths = Vec::new();
    files(&root, &mut paths);
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            (relative, fs::read_to_string(&path).unwrap())
        })
        .collect()
}

/// Phrases that make a comment depend on something outside the code.
const EXTERNAL_REFERENCES: &[&str] = &[
    "docs/",
    ".md",
    "adr-",
    "adr/",
    "milestone",
    "design doc",
    "spec section",
    "ticket",
    "jira",
    "todo",
    "fixme",
    "xxx",
];

fn comment_of(line: &str, path: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let marker = if path.ends_with(".rs") { "//" } else { "#" };
    trimmed
        .strip_prefix(marker)
        .filter(|_| !trimmed.starts_with("#!") && !trimmed.starts_with("#["))
        .map(str::to_ascii_lowercase)
}

#[test]
fn comments_do_not_point_outside_the_code() {
    let mut found = Vec::new();
    for (path, text) in sources() {
        if path.ends_with("source_rules.rs") {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            let Some(comment) = comment_of(line, &path) else {
                continue;
            };
            if let Some(phrase) = EXTERNAL_REFERENCES
                .iter()
                .find(|phrase| comment.contains(*phrase))
            {
                found.push(format!(
                    "{path}:{}: `{phrase}` in {}",
                    index + 1,
                    line.trim()
                ));
            }
        }
    }
    assert!(
        found.is_empty(),
        "comments must be self-contained:\n{}",
        found.join("\n")
    );
}

/// Folders of crates that may reach files and programs directly: the one that does so for
/// all others, the tests, and a program that shares no code with the rest.
const DIRECT: &[&str] = &[
    "crates/host/",
    "crates/testkit/",
    "plugins/external-sample/",
];

#[test]
fn crates_refuse_to_reach_files_directly() {
    let is_root = |path: &str| {
        (path.ends_with("/src/lib.rs") || path.ends_with("/src/main.rs"))
            && !DIRECT.iter().any(|folder| path.starts_with(folder))
    };
    let rule = "deny(clippy::disallowed_methods, clippy::disallowed_types)";
    let (with, without): (Vec<_>, Vec<_>) = (sources().into_iter())
        .filter(|(path, _)| is_root(path))
        .partition(|(_, text)| text.contains(rule));
    let without: Vec<_> = without.into_iter().map(|(path, _)| path).collect();
    assert!(with.len() > 20 && without.is_empty(), "{without:?}");
}

#[test]
fn comment_lines_are_recognized_per_language() {
    assert_eq!(
        comment_of("    // See docs/x.md", "a.rs").as_deref(),
        Some(" see docs/x.md")
    );
    assert_eq!(comment_of("/// Docs", "a.rs").as_deref(), Some("/ docs"));
    assert_eq!(comment_of("# note", "Makefile").as_deref(), Some(" note"));
    assert_eq!(comment_of("#[derive(Debug)]", "a.rs"), None);
    assert_eq!(comment_of("#!/bin/sh", "a.sh"), None);
    assert_eq!(comment_of("let x = 1; // trailing", "a.rs"), None);
}

#[test]
fn the_apache_license_is_present() {
    let license = fs::read_to_string(workspace().join("LICENSE")).unwrap();
    assert!(license.contains("Apache License"));
    assert!(license.contains("Version 2.0, January 2004"));
    let manifest = fs::read_to_string(workspace().join("Cargo.toml")).unwrap();
    assert!(manifest.contains("license = \"Apache-2.0\""));
}
