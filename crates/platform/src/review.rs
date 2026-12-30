//! A review: changed files shown together, each open for editing beside the
//! text it is compared with.
//!
//! A module describes the files with a [`ReviewModel`], the content of a
//! document of its own. The workbench draws every file in one scroll, finds
//! the changes again as the user types, and reports what the user asks for as
//! [`ReviewEvent`]s. The files are ordinary open documents that the review
//! holds, see [`Shell::hold_document`](crate::Shell::hold_document).

use std::{ops::Range, path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};

#[cfg(feature = "window")]
mod model;

#[cfg(feature = "window")]
pub use model::*;

use crate::changes::{LineChange, Staged, Whitespace, line_after, line_changes, unchanged_line};

/// What happened to a file since the text it is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileChange {
    /// It is new.
    Added,
    /// Its text changed.
    Modified,
    /// It is gone.
    Deleted,
    /// It has another path, and perhaps another text.
    Renamed,
    /// A merge left conflicts in it.
    Conflicted,
    /// Nothing. The user works in it or asked for something in it.
    Unchanged,
}

impl FileChange {
    /// The change in one word.
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Modified => "Modified",
            Self::Deleted => "Deleted",
            Self::Renamed => "Renamed",
            Self::Conflicted => "Conflicted",
            Self::Unchanged => "Unchanged",
        }
    }
}

/// One file of a review and its texts.
///
/// It travels without what the window adds, which are its uses and what the tests say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFile {
    /// Names the file in events and stays the same while it is listed.
    pub id: String,
    /// Its path below the root of the review.
    pub path: String,
    /// Its path before it was renamed.
    pub old_path: Option<String>,
    /// Where it is on disk.
    #[serde(with = "retrowork_host::raw_path")]
    pub file: PathBuf,
    /// What happened to it.
    pub change: FileChange,
    /// The text it is compared with. `None` when there was no such file.
    #[serde(with = "retrowork_host::once")]
    pub base: Option<Arc<str>>,
    /// The base with the changes that are checked, which are those that the next
    /// commit would have or that the user reviewed. `None` when it has no such
    /// file.
    #[serde(with = "retrowork_host::once")]
    pub checked: Option<Arc<str>>,
    /// The text on disk. `None` when the file is gone.
    #[serde(with = "retrowork_host::once")]
    pub working: Option<Arc<str>>,
    /// The changes between the base and the text on disk.
    pub changes: Arc<[LineChange]>,
    /// Whether `changes` has those that are only in the white space of a line.
    pub whitespace: Whitespace,
    /// How much of what changed on disk is checked.
    pub state: Staged,
    /// Whether [`ReviewEvent::Discard`] can undo all that changed.
    pub discards: bool,
    /// Why the file cannot be shown as text; it then has no texts.
    pub problem: Option<String>,
    /// What the user asked to see of the file beside its changes.
    #[serde(skip)]
    pub uses: Option<Arc<FileUses>>,
    /// Which of its lines the tests ran, once that was measured.
    #[serde(skip)]
    pub measured: Option<Arc<MeasuredLines>>,
    /// What the tests say without single changes, as far as that was tried.
    #[serde(skip)]
    pub tried: Option<Arc<TriedChanges>>,
    /// What a merge knows of the file that it could not decide by itself. The
    /// file is checked once the user has decided that, all of it at once.
    pub merged: Option<Arc<MergedFile>>,
}

/// A file that a merge could not decide by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedFile {
    /// What both sides started from. `None` if there was no such file, or if it
    /// cannot be shown as text.
    #[serde(with = "retrowork_host::once")]
    pub before: Option<Arc<str>>,
    /// Whether the side that is checked out has the file, and whether the one
    /// that is merged has it.
    pub has_file: [bool; 2],
}

impl ReviewFile {
    /// The changes between the base and `text`, which the file has now.
    pub fn changes_to(&self, text: &str) -> Vec<LineChange> {
        let base = self.base.as_deref().unwrap_or_default();
        self.whitespace.line_changes(base, text)
    }

    /// The changed lines that were measured, as runs of lines that the tests
    /// ran or did not run. `changes` lead from the base to `text`, which the
    /// file has now.
    pub fn measured_changes(
        &self,
        text: &str,
        changes: &[LineChange],
    ) -> Vec<(Range<usize>, bool)> {
        let runs = (self.measured.as_ref()).map_or_else(Vec::new, |lines| lines.in_text(text));
        let mut changed = Vec::new();
        for lines in (changes.iter()).map(|change| &change.new) {
            let first = runs.partition_point(|(run, _)| run.end <= lines.start);
            let within = (runs[first..].iter()).take_while(|(run, _)| run.start < lines.end);
            changed.extend(
                within
                    .map(|(run, ran)| (run.start.max(lines.start)..run.end.min(lines.end), *ran))
                    .filter(|(run, _)| !run.is_empty()),
            );
        }
        changed
    }

    /// What the tests say without each of `changes`, which lead from the base
    /// to `text`, the one that the file has now. An edited change is unknown.
    pub fn tried_changes(&self, text: &str, changes: &[LineChange]) -> Vec<Option<TriedChange>> {
        let tried = (self.tried.as_ref()).filter(|tried| self.base.as_ref() == Some(&tried.base));
        let lines = |text: &str, lines: &Range<usize>| {
            let lines = text
                .split_inclusive('\n')
                .skip(lines.start)
                .take(lines.len());
            lines.collect::<String>()
        };
        let known = |change: &LineChange| {
            let tried = tried?;
            // The place in the base tells the changes of a file apart.
            let known = (tried.changes.iter()).find(|known| known.change.old == change.old)?;
            let is_same = lines(&tried.text, &known.change.new) == lines(text, &change.new);
            is_same.then(|| known.clone())
        };
        changes.iter().map(known).collect()
    }
}

/// The changes of a file that were taken back one by one to run the tests
/// without them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriedChanges {
    /// The text that the file was compared with.
    pub base: Arc<str>,
    /// The text that it had.
    pub text: Arc<str>,
    /// The changes between these texts that were tried.
    pub changes: Vec<TriedChange>,
}

/// A change that was taken back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriedChange {
    /// Where it is in the texts of its [`TriedChanges`].
    pub change: LineChange,
    /// How many others were taken back with it, because the code did not build
    /// without this one alone.
    pub others: usize,
    /// What the tests say then.
    pub without: Without,
}

/// What the tests say about the code without a change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Without {
    /// These fail.
    Fails(Arc<[String]>),
    /// They do not end.
    Hangs,
    /// They end all at once, without a result.
    Crashes,
    /// The code does not build.
    Breaks,
    /// All of them pass, so none of them checks the change.
    Passes,
}

impl TriedChange {
    /// Whether no test notices when the change is taken back.
    pub fn is_unnoticed(&self) -> bool {
        self.without == Without::Passes
    }

    /// One sentence for the user, with the names of a few tests.
    pub fn description(&self) -> String {
        const NAMES: usize = 5;
        let what = match self.others {
            0 => "this change".to_owned(),
            1 => "this change and the one that belongs to it".to_owned(),
            others => format!("this change and the {others} that belong to it"),
        };
        match &self.without {
            Without::Fails(tests) => {
                let names = tests.iter().take(NAMES).map(String::as_str);
                let names = names.collect::<Vec<_>>().join(", ");
                match tests.len() {
                    1 => format!("{names} fails without {what}"),
                    count if count > NAMES => {
                        format!("{count} tests fail without {what}: {names}…")
                    }
                    count => format!("{count} tests fail without {what}: {names}"),
                }
            }
            Without::Hangs => format!("The tests do not end without {what}"),
            Without::Crashes => format!("The tests crash without {what}"),
            Without::Breaks => format!("The code does not build without {what}"),
            Without::Passes => format!("No test fails without {what}"),
        }
    }
}

/// Which lines of a file the tests ran when that was measured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredLines {
    /// The text that was measured.
    pub text: Arc<str>,
    /// Its measured lines in order, counted from zero. True means that a test
    /// ran the line.
    pub lines: Arc<[(usize, bool)]>,
}

impl MeasuredLines {
    /// The same lines in `text`, which the file has now, as runs of lines that
    /// the tests ran or did not run. Lines that changed since then are left out.
    pub fn in_text(&self, text: &str) -> Vec<(Range<usize>, bool)> {
        let changes = if *self.text == *text {
            Vec::new()
        } else {
            line_changes(&self.text, text)
        };
        let mut runs: Vec<(Range<usize>, bool)> = Vec::new();
        for (line, ran) in self.lines.iter() {
            let Some(line) = unchanged_line(&changes, *line) else {
                continue;
            };
            match runs.last_mut() {
                Some((run, state)) if run.end == line && state == ran => run.end += 1,
                _ => runs.push((line..line + 1, *ran)),
            }
        }
        runs
    }
}

/// The lines of a file that use something the user reviews, such as a changed
/// function. They count from zero and are in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileUses {
    /// Its name.
    pub name: String,
    /// The text that the lines are from.
    pub text: Arc<str>,
    /// The lines that use it.
    pub lines: Vec<usize>,
    /// The lines that tell where those are: its definition, and where the
    /// functions that use it begin.
    pub around: Vec<usize>,
}

impl FileUses {
    /// The same lines in `text`, which the file has now, apart from those that
    /// are gone.
    pub fn in_text(&self, text: &Arc<str>) -> Self {
        let mut uses = self.clone();
        if self.text != *text {
            let changes = line_changes(&self.text, text);
            for lines in [&mut uses.lines, &mut uses.around] {
                *lines = (lines.iter())
                    .filter_map(|line| line_after(&changes, *line))
                    .collect();
                lines.dedup();
            }
            uses.text = Arc::clone(text);
        }
        uses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::edited_words;

    #[test]
    fn measured_lines_are_lost_with_an_edit_and_come_back_with_undo() {
        let measured = MeasuredLines {
            text: "a\nb\nc\nd\ne\n".into(),
            lines: [(0, true), (1, true), (2, false), (4, false)].into(),
        };
        let edited = "new\na\nB\nc\nd\ne\n";
        assert_eq!(
            measured.in_text(edited),
            [(1..2, true), (3..4, false), (5..6, false)]
        );
        assert_eq!(
            measured.in_text(&measured.text),
            [(0..2, true), (2..3, false), (4..5, false)]
        );
    }

    /// A file of which `checked` has the changes that are checked.
    fn compared(path: &str, [base, checked, working]: [Option<&str>; 3]) -> Arc<ReviewFile> {
        let [base, checked, working] = [base, checked, working].map(|text| text.map(Arc::from));
        let text = |text: &Option<Arc<str>>| text.as_deref().unwrap_or_default().to_owned();
        Arc::new(ReviewFile {
            id: format!("id of {path}"),
            path: path.into(),
            old_path: None,
            file: path.into(),
            change: FileChange::Modified,
            changes: line_changes(&text(&base), &text(&working)).into(),
            whitespace: Whitespace::Compared,
            base,
            checked,
            working,
            state: Staged::No,
            discards: false,
            problem: None,
            uses: None,
            measured: None,
            tried: None,
            merged: None,
        })
    }

    #[test]
    fn code_that_moved_leads_to_its_other_place() {
        let code = "\
/// Reads a number that may have spaces around it.
fn parse(text: &str) -> Option<u32> {
    let number = text.trim();
    number.parse().ok()
}
";
        let edited = code.replace("trim()", "trim_start()");
        let (rest, new) = ("// The rest.\n", format!("mod new;\n\n{edited}"));
        let old = format!("{rest}{code}");
        let places = |model: &ReviewModel| -> Vec<_> {
            let line = |part: &MovedPart| {
                let lines = part.lines.iter().map(|moved| (moved.line, moved.other));
                (
                    lines.collect::<Vec<_>>(),
                    part.path.clone(),
                    part.file.clone(),
                )
            };
            (model.moved_code().iter())
                .map(|moved| {
                    let side = |parts: &[MovedPart]| parts.iter().map(line).collect::<Vec<_>>();
                    (side(&moved.gone), side(&moved.came))
                })
                .collect()
        };
        let from = compared("from.rs", [Some(&old), Some(&old), Some("")]);
        let to = compared("to.rs", [None, None, Some(&new)]);
        let mut model = ReviewModel {
            files: vec![from, to.clone()],
            ..ReviewModel::default()
        };
        let (old_lines, new_lines) = (1..6, 2..7);
        let gone: Vec<_> = old_lines.clone().zip(new_lines.clone()).collect();
        let gone = (gone, "to.rs".to_owned(), Some("id of to.rs".to_owned()));
        let came: Vec<_> = new_lines.zip(old_lines).collect();
        let came =
            |file: Option<&str>| (came.clone(), "from.rs".to_owned(), file.map(str::to_owned));
        let from = Some("id of from.rs");
        assert_eq!(
            places(&model),
            [(vec![gone], vec![]), (vec![], vec![came(from)])]
        );
        // What was reviewed is not shown, but known.
        model.files = vec![to];
        model.reviewed = vec![compared("from.rs", [Some(&old), Some(rest), Some(rest)])];
        assert_eq!(places(&model), [(vec![], vec![came(None)])]);

        // Lines that the user is editing are new until the file is saved.
        let moved = &model.moved_code()[0];
        let typed = new.replace("/// Reads", "\n/// Takes");
        let now = moved.after(&line_changes(&new, &typed));
        let lines: Vec<_> = now.came[0].lines.iter().map(|moved| moved.line).collect();
        assert_eq!(lines, [4, 5, 6, 7]);
        let words = edited_words(&typed, &now.came[0].lines);
        assert_eq!(&typed[words[0].clone()], "trim_start");
        assert!(moved.after(&line_changes(&new, "")).came.is_empty());
    }

    #[test]
    fn what_the_tests_say_without_a_change_is_lost_with_an_edit_of_it() {
        let (base, text) = ("a\nb\nc\nd\n", "a\nB\nc\nD\n");
        let tried = |change, without| TriedChange {
            change,
            others: 0,
            without,
        };
        let changes = line_changes(base, text);
        let known = [
            tried(changes[0].clone(), Without::Passes),
            tried(changes[1].clone(), Without::Breaks),
        ];
        let file = ReviewFile {
            id: "a".into(),
            path: "a".into(),
            old_path: None,
            file: "/a".into(),
            change: FileChange::Modified,
            base: Some(base.into()),
            checked: None,
            working: Some(text.into()),
            changes: changes.clone().into(),
            whitespace: Whitespace::Compared,
            state: Staged::No,
            discards: true,
            problem: None,
            uses: None,
            measured: None,
            tried: Some(Arc::new(TriedChanges {
                base: base.into(),
                text: text.into(),
                changes: known.to_vec(),
            })),
            merged: None,
        };
        assert_eq!(
            file.tried_changes(text, &changes),
            known.clone().map(Some).to_vec()
        );
        // The second change moves down, and the first one is another now.
        let edited = "a\nB!\nnew\nc\nD\n";
        let after = file.tried_changes(edited, &line_changes(base, edited));
        assert_eq!(after, [None, Some(known[1].clone())]);
        // Nothing is known of the changes since another text.
        let other = ReviewFile {
            base: Some("b\n".into()),
            ..file
        };
        assert_eq!(other.tried_changes(text, &changes), [None, None]);
    }

    #[test]
    fn a_tried_change_tells_what_the_tests_say() {
        let says = |others, without| {
            let change = LineChange {
                old: 0..1,
                new: 0..1,
            };
            let tried = TriedChange {
                change,
                others,
                without,
            };
            tried.description()
        };
        let fails =
            |tests: &[&str]| Without::Fails(tests.iter().map(|&name| name.into()).collect());
        assert_eq!(
            says(0, Without::Passes),
            "No test fails without this change"
        );
        assert_eq!(
            says(0, fails(&["halves"])),
            "halves fails without this change"
        );
        assert_eq!(
            says(1, fails(&["a", "b"])),
            "2 tests fail without this change and the one that belongs to it: a, b"
        );
        assert_eq!(
            says(2, fails(&["a", "b", "c", "d", "e", "f"])),
            "6 tests fail without this change and the 2 that belong to it: a, b, c, d, e…"
        );
        assert_eq!(
            says(0, Without::Hangs),
            "The tests do not end without this change"
        );
        assert_eq!(
            says(0, Without::Crashes),
            "The tests crash without this change"
        );
        assert_eq!(
            says(0, Without::Breaks),
            "The code does not build without this change"
        );
    }

    #[test]
    fn uses_follow_their_lines_through_edits() {
        let uses = FileUses {
            name: "call".into(),
            text: "fn one\ncall\nfn two\ncall\n".into(),
            lines: vec![1, 3],
            around: vec![0, 2],
        };
        let edited: Arc<str> = "new\nfn one\nfn two\ncall(2)\n".into();
        let after = uses.in_text(&edited);
        assert_eq!(
            (after.lines.as_slice(), after.around.as_slice()),
            (&[3][..], &[1, 2][..])
        );
        assert_eq!(after.text, edited);
        assert_eq!(uses.in_text(&uses.text), uses);
    }
}
