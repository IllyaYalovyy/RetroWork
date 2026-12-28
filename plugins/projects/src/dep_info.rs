//! Reads the make-style dependency lists produced by a verification run.

use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufRead, BufReader, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_LISTS: usize = 4_096;
const MAX_INPUTS: usize = 8_192;
const MAX_LIST_BYTES: u64 = 512 * 1024;
const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

/// Inputs discovered from a run and whether its lists covered every artifact.
#[derive(Clone, Default)]
pub struct CompilerInputs {
    pub(super) paths: Arc<BTreeSet<PathBuf>>,
    pub(super) complete: bool,
}

/// Dependency files named by the tool. Reading them waits until the run has finished.
#[derive(Default)]
pub struct DependencyFiles {
    candidates: BTreeSet<Vec<PathBuf>>,
    count: usize,
    incomplete: bool,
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
    pub fn read(self, directory: &Path) -> CompilerInputs {
        let mut complete = !self.incomplete && !self.candidates.is_empty();
        let mut remaining = MAX_TOTAL_BYTES;
        let mut inputs = BTreeSet::new();
        'artifacts: for candidates in self.candidates {
            let Some(rule) = candidates
                .iter()
                .find_map(|path| read_rule(path, &mut remaining, &mut complete))
            else {
                complete = false;
                continue;
            };
            // Rustc and Cargo put the full dependency list on the first rule.
            for name in paths(rule.trim_end_matches(['\r', '\n'])) {
                let path = retrowork_platform::document_file::identity(
                    retrowork_platform::here().files(),
                    &directory.join(name),
                );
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

fn read_rule(path: &Path, remaining: &mut u64, complete: &mut bool) -> Option<String> {
    if *remaining == 0 || !path.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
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
    use std::fs;

    use super::*;

    #[test]
    fn oversized_missing_and_unreported_dependency_rules_leave_coverage_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("compiler.d");
        let missing = dir.path().join("missing.d");
        let read = |candidates| {
            let mut lists = DependencyFiles::default();
            lists.insert(candidates);
            lists.read(dir.path())
        };

        assert!(!DependencyFiles::default().read(dir.path()).complete);
        assert!(!read(vec![missing.clone()]).complete);
        fs::write(&file, "target: src.rs\n").unwrap();
        assert!(read(vec![missing.clone(), file.clone()]).complete);

        let oversized = dir.path().join("oversized.d");
        fs::write(
            &oversized,
            format!("target: {}\n", "x".repeat(MAX_LIST_BYTES as usize)),
        )
        .unwrap();
        let inputs = read(vec![oversized, file]);
        assert!(!inputs.complete);
        assert_eq!(inputs.paths.len(), 1);
    }

    #[test]
    fn the_input_limit_preserves_paths_and_reports_omissions() {
        use std::fmt::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("compiler.d");
        let mut rule = String::from("target:");
        for index in 0..MAX_INPUTS {
            write!(rule, " p{index}.txt").unwrap();
        }
        rule.push_str(" omitted.txt\n");
        fs::write(&file, rule).unwrap();
        let mut lists = DependencyFiles::default();
        lists.insert(vec![file]);
        let inputs = lists.read(&root);
        assert!(!inputs.complete);
        assert_eq!(inputs.paths.len(), MAX_INPUTS);
        assert!(!inputs.paths.contains(&root.join("omitted.txt")));
    }
}
