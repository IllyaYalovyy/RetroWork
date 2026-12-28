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

use crate::{
    CommandId, SourceStyle, ViewEvent,
    changes::{
        ChangedText, LineChange, MovedLine, Staged, Whitespace, line_after, line_changes, moves,
        unchanged_line,
    },
    counted,
};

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

/// The code of a file that is in another place of the review as well.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MovedCode {
    /// What went to another place, in the text that the file is compared with.
    pub gone: Vec<MovedPart>,
    /// What came from another place, in the text on disk.
    pub came: Vec<MovedPart>,
}

impl MovedCode {
    /// The same code after `changes` of the text on disk. A line that was
    /// edited is no longer among what came from another place.
    pub fn after(&self, changes: &[LineChange]) -> Self {
        let came = self.came.iter().filter_map(|part| {
            let lines: Vec<_> = (part.lines.iter())
                .filter_map(|moved| {
                    let line = unchanged_line(changes, moved.line)?;
                    let moved = moved.clone();
                    Some(MovedLine { line, ..moved })
                })
                .collect();
            (!lines.is_empty()).then(|| MovedPart {
                lines,
                ..part.clone()
            })
        });
        Self {
            gone: self.gone.clone(),
            came: came.collect(),
        }
    }
}

/// Lines that moved together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedPart {
    /// The lines, in their order.
    pub lines: Vec<MovedLine>,
    /// The file that has the other place, below the root of the review. The
    /// lines there are of the working text if the code went there, and of the
    /// older one if it came from there.
    pub path: String,
    /// The id of that file, or `None` if the review does not show it, because
    /// the user has reviewed it.
    pub file: Option<String>,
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
    /// Goes to the next change that no test runs or notices. The argument `gap`
    /// can ask for one of the two, with `uncovered` or `unnoticed`.
    pub next: CommandId,
    /// Runs the tests without each of the changes, to find those that no test
    /// notices.
    pub try_changes: CommandId,
    /// Ends that.
    pub stop: CommandId,
    /// How many changes were tried and how many will be, while that goes on.
    /// Both are zero until the tests passed with all changes.
    pub trying: Option<(usize, usize)>,
}

/// A merge that stopped because it could not decide everything by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewMerge {
    /// What goes on, such as `Merging topic into main`.
    pub title: String,
    /// What the user knows the side by that is checked out, and the one that is
    /// merged into it, such as the names of their branches.
    pub sides: [String; 2],
    /// Take what the first side has at the caret, what the second one has, and
    /// what both have.
    pub settle: [CommandId; 3],
    /// Goes to the next conflict.
    pub next: CommandId,
    /// Goes on with the merge once everything is decided. `None` if nothing waits
    /// for that.
    pub proceed: Option<CommandId>,
    /// Gives the merge up, if that is possible.
    pub abort: Option<CommandId>,
}

/// Says how much is left to decide of a merge.
pub fn left_to_merge(files: usize, conflicts: usize) -> String {
    match (files, conflicts) {
        (0, _) => "Everything is resolved".to_owned(),
        (_, 0) => format!("{} to resolve", counted(files, "file")),
        _ => {
            let conflicts = counted(conflicts, "conflict");
            format!("{conflicts} left, {} to resolve", counted(files, "file"))
        }
    }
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

/// What the texts are that the files of a review can be compared with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BaseKind {
    /// States of all files. The files show everything that changed since then.
    #[default]
    State,
    /// Commits. The files only show what the chosen one changed.
    Commit,
    /// Texts that the only file had.
    Version,
}

/// The changed files of one review.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewModel {
    /// The files, in the order they are shown.
    pub files: Vec<Arc<ReviewFile>>,
    /// The texts that the files can be compared with, and other choices that
    /// lead to one.
    pub bases: Vec<ReviewBase>,
    /// The position in `bases` of the one that the files are compared with.
    pub base: usize,
    /// What the texts in `bases` are.
    pub base_kind: BaseKind,
    /// Whether the changes since another text are being read, which the files
    /// will show instead.
    pub is_reading: bool,
    /// The commands that compare with the text before the chosen one and with the
    /// one after it.
    pub steps: Option<[CommandId; 2]>,
    /// The command that gives the only file the chosen text again.
    pub restore: Option<CommandId>,
    /// What a checked change means.
    pub boxes: Boxes,
    /// How many files the user reviewed, and how many changed.
    pub progress: Option<(usize, usize)>,
    /// Whether the files only show what is left to review.
    pub hides_reviewed: bool,
    /// Whether the files show changes that are only in the white space of a line.
    pub whitespace: Whitespace,
    /// The files with changes that are not shown because the user reviewed
    /// them. These are the ones that are checked.
    pub reviewed: Vec<Arc<ReviewFile>>,
    /// The uses that the files show beside their changes.
    pub uses: Option<ShownUses>,
    /// How to test the changes, if the project has tests.
    pub tests: Option<ReviewTests>,
    /// The merge that some of the files are waiting for.
    pub merge: Option<ReviewMerge>,
    /// Shown while there are no files, such as `No changes`.
    pub empty_hint: String,
    /// What the user should know about the list, such as a limit it reached.
    pub note: Option<String>,
    /// The place to go to.
    pub reveal: Option<ReviewPlace>,
    /// The font and the indentation while no file is open.
    pub style: SourceStyle,
}

impl ReviewModel {
    /// Finds the code of each file that only went to another place.
    pub fn moved_code(&self) -> Vec<MovedCode> {
        fn text(text: &Option<Arc<str>>) -> &str {
            text.as_deref().unwrap_or_default()
        }
        let shown =
            (self.files.iter()).map(|file| (file, text(&file.working), file.changes.to_vec()));
        // What is out of sight still tells where the rest came from.
        let reviewed = self.reviewed.iter().map(|file| {
            let checked = text(&file.checked);
            (file, checked, file.changes_to(checked))
        });
        let files: Vec<_> = shown.chain(reviewed).collect();
        let texts: Vec<_> = (files.iter())
            .map(|(file, new, changes)| ChangedText {
                old: text(&file.base),
                new,
                changes,
            })
            .collect();
        let mut moved = vec![MovedCode::default(); files.len()];
        for found in moves(&texts) {
            let (from, to) = (found.from, found.to);
            let [gone, came] = found.lines(texts[from].old, texts[to].new);
            let part = |lines, other: usize| MovedPart {
                lines,
                path: files[other].0.path.clone(),
                file: self.files.get(other).map(|file| file.id.clone()),
            };
            moved[from].gone.push(part(gone, to));
            moved[to].came.push(part(came, from));
        }
        moved.truncate(self.files.len());
        moved
    }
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
    /// Show the changes that are only in the white space of a line, or leave them
    /// out.
    ShowWhitespace(Whitespace),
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
    /// Decide a file that a merge could not decide: make it what one side has,
    /// which may be no file at all.
    Settle {
        /// The file.
        file: String,
        /// Whether that is the side that is merged, not the one that is checked
        /// out.
        theirs: bool,
    },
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
    /// Go to where the code at the caret was, or to where it is now.
    OtherPlace,
    /// Show only the header of the file that the user is in, or all of it.
    ToggleFile,
    /// Show the texts side by side, or the old lines above the new ones.
    ToggleSides,
    /// Show all unchanged lines, or hide them again.
    ToggleUnchanged,
    /// Leave out the changes that are only in the white space of a line, or show
    /// them again.
    ToggleWhitespace,
    /// Show what was reviewed, or only what is left.
    ToggleReviewed,
    /// Show nothing but the changes after a look at the uses of something.
    HideUses,
}

impl ReviewCommand {
    /// Every command of a review, in the order menus list them.
    pub const ALL: [Self; 13] = [
        Self::NextChange,
        Self::PreviousChange,
        Self::NextFile,
        Self::PreviousFile,
        Self::RevertChange,
        Self::StageChange,
        Self::OtherPlace,
        Self::ToggleFile,
        Self::ToggleSides,
        Self::ToggleUnchanged,
        Self::ToggleWhitespace,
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
            Self::OtherPlace => "review.other-place",
            Self::ToggleFile => "review.toggle-file",
            Self::ToggleSides => "review.toggle-sides",
            Self::ToggleUnchanged => "review.toggle-unchanged",
            Self::ToggleWhitespace => "review.toggle-whitespace",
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
            Self::OtherPlace => "Go to Other Place of Moved Code",
            Self::ToggleFile => "Collapse or Expand File",
            Self::ToggleSides => "Toggle Side by Side",
            Self::ToggleUnchanged => "Toggle Unchanged Lines",
            Self::ToggleWhitespace => "Toggle White Space Changes",
            Self::ToggleReviewed => "Toggle Reviewed Changes",
            Self::HideUses => "Hide Uses",
        }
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
