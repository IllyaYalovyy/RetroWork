//! Finds out what the tests say about the code without single changes.
//!
//! Each change is taken back by itself and the tests run without it. This
//! happens in a [`Trial`], so the files of the user stay as they are and can
//! even change meanwhile. If the code does not build without a change, the other
//! changes where the compiler sees errors are taken back as well: they belong
//! together.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use retrowork_host::{
    place::Place,
    task::capture_bytes,
    work::{Cancellation, Link, Lost, Never, Work},
};
use retrowork_platform::{
    changes::{LineChange, Whitespace, undo_changes},
    review::{TriedChange, Without},
    trial::Trial,
};
use serde::{Deserialize, Serialize};

use super::mutation::git;
use crate::{
    Diagnostic, TestOutcome, Unit,
    languages::{Language, language},
    trial::{Limits, TestPlan, TestSetup, TrialRun},
};

/// The longest that the code may take to build, and the tests to run with all
/// changes in place.
const LIMIT: Duration = Duration::from_secs(60 * 60);
/// What the tests get on top of twice the time that they took then. If they
/// take longer they do not end by themselves.
const PATIENCE: Duration = Duration::from_secs(60);
/// The most changes that are taken back together.
const MAX_TOGETHER: usize = 50;
/// The longest list of files that is read from Git, in bytes, and how long it
/// may take.
const MAX_LIST: usize = 64 << 20;
const LIST_LIMIT: Duration = Duration::from_secs(60);

/// A changed file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Changed {
    pub(super) file: PathBuf,
    pub(super) base: Arc<str>,
    pub(super) text: Arc<str>,
    pub(super) whitespace: Whitespace,
}

/// Runs the tests without each change that a test could notice.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct TryChanges {
    /// The folder that the trial covers.
    pub(super) root: PathBuf,
    pub(super) setup: TestSetup,
    pub(super) files: Vec<Changed>,
    /// All texts that are not on disk yet, by file.
    pub(super) unsaved: Vec<(PathBuf, String)>,
}

/// What is told while the changes are tried.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum News {
    /// All tests pass with the changes in place. So many changes of these files
    /// are tried now.
    Begins(BTreeSet<PathBuf>, usize),
    /// What the tests say without a change of this file.
    Tried(PathBuf, TriedChange),
}

impl Work for TryChanges {
    const NAME: &'static str = "try changes";
    type Request = Never;
    type Event = News;
    /// How many files were left out because no package of the project has them,
    /// so that no test is built with them. The error says why it ended early.
    type Answer = Result<usize, String>;

    fn run(self, place: &Place, link: &Link<Never, News>) -> Self::Answer {
        let stop = link.over();
        let project = Arc::clone(&self.setup.project);
        let (mut files, mut for_tests, mut left_out) = (Vec::new(), BTreeMap::new(), 0);
        for file in self.files {
            let Some(language) = language(place, &file.file) else {
                continue;
            };
            let mut read = |main: &Path| (language.test_files)(place.files(), main);
            match project.unit_of(&file.file) {
                Some(unit) if only_tests_need(&file.file, unit, &mut read, &mut for_tests) => {}
                Some(_) => files.extend(File::new(file, language)),
                None => left_out += 1,
            }
        }
        if files.is_empty() {
            return Err(match left_out {
                0 => "There is no change that a test could notice",
                _ => "The changes are in no package of the project",
            }
            .into());
        }
        let paths: Vec<_> = files.iter().map(|file| file.path.clone()).collect();
        let plan = self.setup.plan_for_changes(place, &paths)?;
        let trial = Trial::new(place, &self.root).map_err(|error| error.to_string())?;
        let kept = trial.keep(sources(place, &self.root, stop));
        kept.map_err(|error| error.to_string())?;
        let code = Code { trial, plan, files };
        for (file, text) in &self.unsaved {
            code.set(file, text)?;
        }
        for file in &code.files {
            code.set(&file.path, &file.text)?;
        }

        let mut limits = Limits {
            build: LIMIT,
            tests: LIMIT,
        };
        let run = code.plan.run(&code.trial, limits, stop)?;
        if let Some(error) = run.errors.first() {
            return Err(format!("The code does not build: {}", error.message));
        }
        if let Some(test) = failed(&run).first() {
            return Err(format!("{test} fails already with all changes"));
        }
        if run.hangs {
            return Err("The tests do not end within an hour".into());
        }
        if !run.succeeded {
            return Err(run.last_words);
        }
        if run.tests.is_empty() {
            return Err("The changed packages have no tests".into());
        }
        limits.tests = run.took.unwrap_or_default() * 2 + PATIENCE;

        let count = code.files.iter().map(|file| file.wanted.len()).sum();
        let begun = code.files.iter().map(|file| file.path.clone());
        link.tell(News::Begins(begun.collect(), count));
        // The same changes can belong to several.
        let mut known = BTreeMap::new();
        for (index, file) in code.files.iter().enumerate() {
            for position in &file.wanted {
                let mut together = BTreeSet::from([(index, *position)]);
                let without = code.without(&mut together, &mut known, limits, stop)?;
                let tried = TriedChange {
                    change: file.changes[*position].clone(),
                    others: together.len() - 1,
                    without,
                };
                link.tell(News::Tried(file.path.clone(), tried));
            }
        }
        Ok(left_out)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The files below `root` that Git knows or would add. Without Git nobody knows
/// what the sources are.
fn sources(place: &Place, root: &Path, stop: &Cancellation) -> Vec<PathBuf> {
    let list = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ];
    let listed = capture_bytes(place, &git(root).args(list), MAX_LIST, LIST_LIMIT, stop);
    let listed = listed.map_or_else(|_| Vec::new(), |listed| listed.stdout);
    let paths = listed
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty());
    paths.map(|path| OsStr::from_bytes(path).into()).collect()
}

/// Whether `file` of `unit` is only built into tests. `read` finds the files of
/// which that is true by the main file of their target, and `known` remembers them.
fn only_tests_need(
    file: &Path,
    unit: &Unit,
    read: &mut impl FnMut(&Path) -> BTreeSet<PathBuf>,
    known: &mut BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> bool {
    let is_for_tests = |main: &PathBuf| {
        let files = known.entry(main.clone());
        files.or_insert_with(|| read(main)).contains(file)
    };
    let targets = unit.targets_with(file).into_iter();
    let mut sources = targets.filter_map(|target| target.source.as_ref());
    unit.only_tests_need(file) || sources.any(is_for_tests)
}

/// A file with changes to try.
struct File {
    path: PathBuf,
    base: Arc<str>,
    text: Arc<str>,
    changes: Vec<LineChange>,
    /// The positions of those that make a difference in the tested code. The
    /// others are comments, or tests themselves.
    wanted: Vec<usize>,
}

impl File {
    /// `None` if there is nothing to try.
    fn new(changed: Changed, language: Language) -> Option<Self> {
        let Changed {
            file,
            base,
            text,
            whitespace,
        } = changed;
        let changes = whitespace.line_changes(&base, &text);
        let read = language.tested_code;
        let code = read(&text);
        let is_wanted = |position: &usize| {
            let change = std::slice::from_ref(&changes[*position]);
            undone(&base, &text, change).is_some_and(|without| read(&without) != code)
        };
        let wanted: Vec<_> = (0..changes.len()).filter(is_wanted).collect();
        (!wanted.is_empty()).then_some(Self {
            path: file,
            base,
            text,
            changes,
            wanted,
        })
    }
}

/// `text` without `changes`, or `None` if these are none.
pub(super) fn undone(base: &str, text: &str, changes: &[LineChange]) -> Option<String> {
    let (range, old) = undo_changes(base, text, changes)?;
    Some([&text[..range.start], &old, &text[range.end..]].concat())
}

/// The position of a file and of one of its changes.
type At = (usize, usize);

/// The code in a trial.
struct Code {
    trial: Trial,
    plan: TestPlan,
    files: Vec<File>,
}

impl Code {
    /// What the tests say without the changes `together`, which grow by those
    /// that belong to them. All changes are in place again afterwards.
    fn without(
        &self,
        together: &mut BTreeSet<At>,
        known: &mut BTreeMap<BTreeSet<At>, Without>,
        limits: Limits,
        stop: &Cancellation,
    ) -> Result<Without, String> {
        loop {
            if let Some(without) = known.get(together) {
                return Ok(without.clone());
            }
            self.change(together, true)?;
            let run = self.plan.run(&self.trial, limits, stop);
            self.change(together, false)?;
            let run = run?;
            let failed = failed(&run);
            let without = if !run.errors.is_empty() {
                if self.join(together, &run.errors) {
                    continue;
                }
                Without::Breaks
            } else if !failed.is_empty() {
                Without::Fails(failed.into())
            } else if run.hangs {
                Without::Hangs
            } else if run.succeeded {
                Without::Passes
            } else if run.took.is_some() {
                // All of them ended at once, as after a stack overflow.
                Without::Crashes
            } else {
                // The code can also need a program for its build that failed.
                Without::Breaks
            };
            known.insert(together.clone(), without.clone());
            return Ok(without);
        }
    }

    fn set(&self, file: &Path, text: &str) -> Result<(), String> {
        (self.trial.set(file, text)).map_err(|error| error.to_string())
    }

    /// Takes changes back, or puts them into their files again.
    fn change(&self, together: &BTreeSet<At>, back: bool) -> Result<(), String> {
        for (index, file) in self.files.iter().enumerate() {
            let changes: Vec<_> = (together.range((index, 0)..(index + 1, 0)))
                .map(|(_, position)| file.changes[*position].clone())
                .collect();
            if let Some(without) = undone(&file.base, &file.text, &changes) {
                self.set(&file.path, if back { &without } else { &file.text })?;
            }
        }
        Ok(())
    }

    /// Adds the changes to `together` in which the compiler sees `errors`.
    /// Returns whether that is worth another try. Changes of the tests are not
    /// added, because a test that does not build has noticed something.
    fn join(&self, together: &mut BTreeSet<At>, errors: &[Diagnostic]) -> bool {
        let before = together.len();
        for (index, file) in self.files.iter().enumerate() {
            let places = errors.iter().filter_map(|error| error.location.as_ref());
            let lines: Vec<_> = (places.filter(|place| place.file == file.path))
                .map(|place| place.line)
                .collect();
            // The errors are in the text without these changes.
            let (mut added, mut removed) = (0, 0);
            for (position, LineChange { old, new }) in file.changes.iter().enumerate() {
                if together.contains(&(index, position)) {
                    added += old.len();
                    removed += new.len();
                    continue;
                }
                let first = new.start + added - removed + 1;
                let has_error = lines
                    .iter()
                    .any(|line| (first..first + new.len()).contains(line));
                if has_error && file.wanted.contains(&position) {
                    together.insert((index, position));
                }
            }
        }
        before < together.len() && together.len() <= MAX_TOGETHER
    }
}

fn failed(run: &TrialRun) -> Vec<String> {
    (run.tests.iter())
        .filter(|test| test.outcome == TestOutcome::Failed)
        .map(|test| test.name.clone())
        .collect()
}
