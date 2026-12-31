//! Reads the make-style dependency lists produced by a verification run.

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use retrowork_host::files::Files;
use retrowork_platform::document_file::identity;
use serde::{Deserialize, Serialize};

const MAX_LISTS: usize = 4_096;
const MAX_INPUTS: usize = 8_192;
const MAX_LIST_BYTES: u64 = 512 * 1024;
const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

/// Inputs discovered from a run and whether its lists covered every artifact.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CompilerInputs {
    pub(crate) paths: Arc<BTreeSet<PathBuf>>,
    pub(crate) complete: bool,
}

/// Dependency files named by the tool. Reading them waits until the run has finished.
#[derive(Default)]
pub struct DependencyFiles {
    candidates: BTreeSet<Vec<PathBuf>>,
    count: usize,
    incomplete: bool,
}

impl CompilerInputs {
    /// Whether the compiler is known to have read this file.
    pub fn has(&self, file: &Path) -> bool {
        self.paths.contains(file)
    }
}

impl DependencyFiles {
    /// Keeps the possible names of one artifact's dependency list within the run's budget.
    pub fn insert(&mut self, candidates: Vec<PathBuf>) {
        if self.candidates.contains(&candidates) {
            return;
        }
        if candidates.is_empty() || candidates.len() > MAX_LISTS - self.count {
            self.mark_incomplete();
        } else {
            self.count += candidates.len();
            self.candidates.insert(candidates);
        }
    }

    /// Records that the tool's output dropped artifact information.
    pub fn mark_incomplete(&mut self) {
        self.incomplete = true;
    }

    /// Reads compiler inputs as document identities and reports any gaps in coverage.
    pub fn read(self, files: &Files, directory: &Path) -> CompilerInputs {
        let mut complete = !self.incomplete && !self.candidates.is_empty();
        let mut remaining = MAX_TOTAL_BYTES;
        let mut inputs = BTreeSet::new();
        'artifacts: for candidates in self.candidates {
            let Some(rule) = candidates
                .iter()
                .find_map(|path| read_rule(files, path, &mut remaining, &mut complete))
            else {
                complete = false;
                continue;
            };
            // Rustc and Cargo put the full dependency list on the first rule.
            for name in paths(rule.trim_end_matches(['\r', '\n'])) {
                let path = identity(files, &directory.join(name));
                if inputs.len() == MAX_INPUTS && !inputs.contains(&path) {
                    complete = false;
                    break 'artifacts;
                }
                inputs.insert(path);
            }
        }
        complete &= !inputs.is_empty();
        CompilerInputs {
            paths: Arc::new(inputs),
            complete,
        }
    }
}

fn read_rule(
    files: &Files,
    path: &Path,
    remaining: &mut u64,
    complete: &mut bool,
) -> Option<String> {
    if *remaining == 0 || !files.is_file(path) {
        return None;
    }
    let file = files.open(path).ok()?;
    let mut rule = Vec::new();
    let limit = (*remaining).min(MAX_LIST_BYTES);
    let result = BufReader::new(file.take(limit)).read_until(b'\n', &mut rule);
    *remaining -= rule.len() as u64;
    if result.ok()? as u64 == limit {
        *complete = false;
        return None;
    }
    let mut text = String::from_utf8(rule).ok()?;
    let start = text.find(": ")? + 2;
    let words = text.split_off(start);
    (!words.trim().is_empty()).then_some(words)
}

fn paths(rule: &str) -> impl Iterator<Item = String> + '_ {
    let mut chars = rule.chars().peekable();
    std::iter::from_fn(move || {
        while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
        chars.peek()?;
        let mut path = String::new();
        while let Some(c) = chars.next() {
            match c {
                ' ' | '\t' => break,
                '\\' => path.push(chars.next_if(|c| matches!(c, ' ' | '\t')).unwrap_or(c)),
                _ => path.push(c),
            }
        }
        Some(path)
    })
}

#[cfg(test)]
mod tests {
    use retrowork_host::files::Memory;

    use super::*;

    #[test]
    fn oversized_missing_and_unreported_dependency_rules_leave_coverage_incomplete() {
        let files: Files = Arc::new(Memory::new());
        let dir = Path::new("/project");
        files.create_dir(dir).unwrap();
        let file = dir.join("compiler.d");
        let missing = dir.join("missing.d");
        let read = |candidates| {
            let mut lists = DependencyFiles::default();
            lists.insert(candidates);
            lists.read(&files, dir)
        };

        assert!(!DependencyFiles::default().read(&files, dir).complete);
        assert!(!read(vec![missing.clone()]).complete);
        files.write(&file, b"target: src.rs\n").unwrap();
        assert!(read(vec![missing.clone(), file.clone()]).complete);

        let oversized = dir.join("oversized.d");
        let rule = format!("target: {}\n", "x".repeat(MAX_LIST_BYTES as usize));
        files.write(&oversized, rule.as_bytes()).unwrap();
        let inputs = read(vec![oversized, file]);
        assert!(!inputs.complete);
        assert_eq!(inputs.paths.len(), 1);
    }

    #[test]
    fn the_input_limit_preserves_paths_and_reports_omissions() {
        use std::fmt::Write as _;

        let files: Files = Arc::new(Memory::new());
        let root = Path::new("/project");
        files.create_dir(root).unwrap();
        let file = root.join("compiler.d");
        let mut rule = String::from("target:");
        for index in 0..MAX_INPUTS {
            write!(rule, " p{index}.txt").unwrap();
        }
        rule.push_str(" omitted.txt\n");
        files.write(&file, rule.as_bytes()).unwrap();
        let mut lists = DependencyFiles::default();
        lists.insert(vec![file]);
        let inputs = lists.read(&files, root);
        assert!(!inputs.complete);
        assert_eq!(inputs.paths.len(), MAX_INPUTS);
        assert!(!inputs.paths.contains(&root.join("omitted.txt")));
    }
}
