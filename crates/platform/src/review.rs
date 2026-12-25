//! A review: changed files shown together, each open for editing beside the
//! text it is compared with.
//!
//! A module describes the files with a [`ReviewModel`], the content of a
//! document of its own. The workbench draws every file in one scroll, finds
//! the changes again as the user types, and reports what the user asks for as
//! [`ReviewEvent`]s. The files are ordinary open documents that the review
//! holds, see [`Shell::hold_document`](crate::Shell::hold_document).

use std::{ops::Range, path::PathBuf, sync::Arc};

use crate::{
    CommandId, SourceStyle, ViewEvent,
    changes::{LineChange, Staged, line_after, line_changes, unchanged_line},
};

/// What happened to a file since the text it is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewFile {
    /// Names the file in events and stays the same while it is listed.
    pub id: String,
    /// Its path below the root of the review.
    pub path: String,
    /// Its path before it was renamed.
    pub old_path: Option<String>,
    /// Where it is on disk.
    pub file: PathBuf,
    /// What happened to it.
    pub change: FileChange,
    /// The text it is compared with. `None` when there was no such file.
    pub base: Option<Arc<str>>,
    /// The base with the changes that are checked, which are those that the next
    /// commit would have or that the user reviewed. `None` when it has no such
    /// file.
    pub checked: Option<Arc<str>>,
    /// The text on disk. `None` when the file is gone.
    pub working: Option<Arc<str>>,
    /// The changes between the base and the text on disk.
    pub changes: Arc<[LineChange]>,
    /// How much of what changed on disk is checked.
    pub state: Staged,
    /// Whether [`ReviewEvent::Discard`] can undo all that changed.
    pub discards: bool,
    /// Why the file cannot be shown as text; it then has no texts.
    pub problem: Option<String>,
    /// What the user asked to see of the file beside its changes.
    pub uses: Option<Arc<FileUses>>,
    /// Which of its lines the tests ran, once that was measured.
    pub measured: Option<Arc<MeasuredLines>>,
}

impl ReviewFile {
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
}

/// Which lines of a file the tests ran when that was measured.
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// A line of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLine {
    /// Where the file is on disk.
    pub file: PathBuf,
    /// The line, counted from zero.
    pub line: usize,
}

/// A line that uses something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewUse {
    /// The line.
    pub place: FileLine,
    /// The line of the same file on which the function around it begins, if it
    /// is in one.
    pub within: Option<usize>,
}

/// Where something is used, as a module found it for the review in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewUses {
    /// Its name.
    pub name: String,
    /// Where the user was when they asked.
    pub asked: FileLine,
    /// Where it is defined.
    pub definition: FileLine,
    /// The lines that use it.
    pub uses: Vec<ReviewUse>,
}

/// The uses that a review shows, all together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownUses {
    /// What is used.
    pub name: String,
    /// How many lines use it.
    pub count: usize,
    /// How many of them the review cannot show, because their files are not
    /// tracked in its worktree.
    pub missing: usize,
}

/// A text that a review can compare the working files with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewBase {
    /// Names the base in [`ReviewEvent::Compare`].
    pub id: String,
    /// What the user chooses, such as `Last commit`.
    pub label: String,
    /// Which text that is now, such as the id and the subject of a commit.
    pub detail: String,
}

/// The commands that test what a review shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewTests {
    /// Runs the tests that can run the changed code.
    pub run: CommandId,
    /// Runs them and measures which lines they run, if the project can.
    pub measure: Option<CommandId>,
    /// Goes to the next changed line that no test runs.
    pub next: CommandId,
}

/// What the boxes beside the files and the changes of a review stand for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Boxes {
    /// There are no boxes.
    #[default]
    None,
    /// The next commit has what is checked.
    Stage,
    /// The user reviewed what is checked.
    Review,
}

/// The changed files of one review.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewModel {
    /// The files, in the order they are shown.
    pub files: Vec<Arc<ReviewFile>>,
    /// The texts that the files can be compared with, and other choices that
    /// lead to one.
    pub bases: Vec<ReviewBase>,
    /// The position in `bases` of the chosen one.
    pub base: usize,
    /// What a checked change means.
    pub boxes: Boxes,
    /// How many files the user reviewed, and how many changed.
    pub progress: Option<(usize, usize)>,
    /// Whether the files only show what is left to review.
    pub hides_reviewed: bool,
    /// The uses that the files show beside their changes.
    pub uses: Option<ShownUses>,
    /// How to test the changes, if the project has tests.
    pub tests: Option<ReviewTests>,
    /// Shown while there are no files, such as `No changes`.
    pub empty_hint: String,
    /// What the user should know about the list, such as a limit it reached.
    pub note: Option<String>,
    /// The place to go to.
    pub reveal: Option<ReviewPlace>,
    /// The font and the indentation while no file is open.
    pub style: SourceStyle,
}

/// A place in a review to go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewPlace {
    /// Grows with each request, so that the same place can be asked for again.
    pub number: u64,
    /// The id of the file.
    pub file: String,
    /// Zero-based line of its working text, or `None` for its first change.
    pub line: Option<usize>,
}

/// Something the user asks for in a review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    /// These files come into view and need their documents.
    Open(Vec<String>),
    /// Compare with the base of this id.
    Compare(String),
    /// Show what was reviewed, or only what is left.
    ShowReviewed(bool),
    /// Show where something is used, also in files that did not change. Asked
    /// for a second time, hide that again.
    ShowUses(ReviewUses),
    /// Show nothing but the changes.
    HideUses,
    /// Check changes: those that touch `lines` of the working text, or the
    /// whole file without them.
    Check {
        /// The file.
        file: String,
        /// Zero-based lines of the working text.
        lines: Option<Vec<Range<usize>>>,
    },
    /// Take the check from changes: those that touch `lines` of the base, or
    /// the whole file without them.
    Uncheck {
        /// The file.
        file: String,
        /// Zero-based lines of the base.
        lines: Option<Vec<Range<usize>>>,
    },
    /// Undo every change of the file. Asks first when that loses work.
    Discard(String),
    /// Show the file in a tab of its own.
    OpenTab(String),
}

impl From<ReviewEvent> for ViewEvent {
    fn from(event: ReviewEvent) -> Self {
        Self::Native(crate::NativeValue::new(event))
    }
}

/// Something a command asks of the review in front, which the front end
/// carries out because it knows where the user is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewCommand {
    /// Go to the change or the use after the caret, in this file or a later one.
    NextChange,
    /// Go to the change or the use before the caret, in this file or an earlier
    /// one.
    PreviousChange,
    /// Go to the next file.
    NextFile,
    /// Go to the previous file.
    PreviousFile,
    /// Undo the change at the caret, or the selected lines of it.
    RevertChange,
    /// Check the change at the caret, or the selected lines of it: stage it or
    /// mark it as reviewed. Takes the check from a change that has it.
    StageChange,
    /// Show the texts side by side, or the old lines above the new ones.
    ToggleSides,
    /// Show all unchanged lines, or hide them again.
    ToggleUnchanged,
    /// Show what was reviewed, or only what is left.
    ToggleReviewed,
    /// Show nothing but the changes after a look at the uses of something.
    HideUses,
}

impl ReviewCommand {
    /// Every command of a review, in the order menus list them.
    pub const ALL: [Self; 10] = [
        Self::NextChange,
        Self::PreviousChange,
        Self::NextFile,
        Self::PreviousFile,
        Self::RevertChange,
        Self::StageChange,
        Self::ToggleSides,
        Self::ToggleUnchanged,
        Self::ToggleReviewed,
        Self::HideUses,
    ];

    /// Id of the platform command that asks for it.
    pub fn id(self) -> &'static str {
        match self {
            Self::NextChange => "review.next-change",
            Self::PreviousChange => "review.previous-change",
            Self::NextFile => "review.next-file",
            Self::PreviousFile => "review.previous-file",
            Self::RevertChange => "review.revert-change",
            Self::StageChange => "review.stage-change",
            Self::ToggleSides => "review.toggle-sides",
            Self::ToggleUnchanged => "review.toggle-unchanged",
            Self::ToggleReviewed => "review.toggle-reviewed",
            Self::HideUses => "review.hide-uses",
        }
    }

    /// Its name in menus.
    pub fn title(self) -> &'static str {
        match self {
            Self::NextChange => "Next Change",
            Self::PreviousChange => "Previous Change",
            Self::NextFile => "Next Changed File",
            Self::PreviousFile => "Previous Changed File",
            Self::RevertChange => "Undo Change",
            Self::StageChange => "Stage or Mark as Reviewed",
            Self::ToggleSides => "Toggle Side by Side",
            Self::ToggleUnchanged => "Toggle Unchanged Lines",
            Self::ToggleReviewed => "Toggle Reviewed Changes",
            Self::HideUses => "Hide Uses",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
