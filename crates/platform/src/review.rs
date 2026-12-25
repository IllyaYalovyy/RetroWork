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
    SourceStyle, ViewEvent,
    changes::{LineChange, Staged},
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
        }
    }
}

/// One changed file and its texts.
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
    /// Go to the change after the caret, in this file or a later one.
    NextChange,
    /// Go to the change before the caret, in this file or an earlier one.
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
}

impl ReviewCommand {
    /// Every command of a review, in the order menus list them.
    pub const ALL: [Self; 9] = [
        Self::NextChange,
        Self::PreviousChange,
        Self::NextFile,
        Self::PreviousFile,
        Self::RevertChange,
        Self::StageChange,
        Self::ToggleSides,
        Self::ToggleUnchanged,
        Self::ToggleReviewed,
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
        }
    }
}
