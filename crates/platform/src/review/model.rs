//! What the window shows of a review, and what the user can do there.

use std::{ops::Range, path::PathBuf, sync::Arc};

use super::*;
use crate::{
    CommandId, SourceStyle, ViewEvent,
    changes::{ChangedText, MovedLine, moves},
    counted,
};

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

/// The menu for the review in front. The module that opens reviews adds it, and others
/// put items of their own there with
/// [`optional_menu_item`](crate::ActivationContext::optional_menu_item).
pub const MENU_REVIEW: &str = "review";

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

impl From<ReviewEvent> for ViewEvent {
    fn from(event: ReviewEvent) -> Self {
        Self::Native(crate::NativeValue::new(event))
    }
}
