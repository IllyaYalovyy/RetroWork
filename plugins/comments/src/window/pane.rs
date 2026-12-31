//! What the Comments pane shows and what its controls ask for.

use std::{ops::Range, rc::Rc};

use chrono::{DateTime, Utc};
use retrowork_platform::{NativeModel, ago};

use crate::{
    thread::{Author, Thread, ThreadId, differ},
    topic::Topic,
};

/// The most lines of code shown with a comment.
const MAX_CODE_LINES: usize = 6;

/// Which comments the pane lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    /// Those on the file the user is in.
    #[default]
    File,
    /// Those on every file of the repository.
    All,
}

/// Everything the pane shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneModel {
    /// Which comments are listed.
    pub scope: Scope,
    /// Whether settled comments are listed too.
    pub show_resolved: bool,
    /// How many comments are left out because they are settled.
    pub hidden: usize,
    /// The lines a new comment would be about, such as `Lines 3–7`, or why
    /// there can be none now.
    pub target: Result<String, String>,
    /// The lines of the comment that gets a reply instead of a new one beside
    /// it.
    pub add: Option<String>,
    /// Who can be asked in a comment, if anybody.
    pub assistant: Option<Rc<str>>,
    /// What the assistant can review from here.
    pub reviews: Option<Reviewed>,
    /// How far a review is, or how it ended, until the user has read that.
    pub review: Option<Asked>,
    /// The comments by file, in the order of the files and their lines.
    pub files: Rc<[FileCards]>,
    /// The comment at the caret.
    pub active: Option<ThreadId>,
    /// The comment whose text field takes the keyboard. The number grows with
    /// every request, so that one can be repeated.
    pub focus: Option<(ThreadId, u64)>,
    /// What to say while nothing is listed.
    pub hint: String,
    /// Why the assistant does not comment by itself, although the user wants that.
    pub notice: Option<String>,
    /// What is wrong with files that keep comments.
    pub problems: Rc<[String]>,
}

/// What a review from here is about at first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reviewed {
    /// The changes in front.
    Changes,
    /// Other code.
    Code,
}

/// The comments on one file.
#[derive(Clone, Debug, PartialEq)]
pub struct FileCards {
    /// The file, relative to the folder of its repository.
    pub path: String,
    /// Its comments, in the order of their lines. Those whose lines are not
    /// in the file come last.
    pub cards: Vec<Card>,
}

/// How commented lines compare with those the comment was made on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// They read the same.
    Same,
    /// They were edited since.
    Changed,
    /// They are not in the file as it is now.
    Missing,
}

/// One comment with its replies.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// The comment.
    pub id: ThreadId,
    /// Its lines, counted from zero. Lines that are missing are where they
    /// were last.
    pub rows: Range<usize>,
    /// Whether the lines still read as in `code`.
    pub state: Code,
    /// The first of the lines the comment was made on.
    pub code: Vec<String>,
    /// How many more lines there are.
    pub more: usize,
    /// Whether the matter is settled.
    pub resolved: bool,
    /// Whether the lines do great harm as they are.
    pub critical: bool,
    /// What the remark of the assistant is about.
    pub topic: Option<Topic>,
    /// Whether the assistant made it by itself.
    pub unasked: bool,
    /// Whether the user has not looked at it, if the assistant made it by itself.
    pub unread: bool,
    /// What was said, the oldest first.
    pub entries: Vec<Said>,
    /// A question to the assistant that has no answer.
    pub asked: Option<Asked>,
    /// The text field in which the user writes.
    pub draft: Option<Draft>,
}

/// How far the assistant is with a question or a review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// The assistant works on it. The text says at what.
    Working(String),
    /// There will be no answer, for this reason.
    Failed(String),
    /// The review is over.
    Done {
        /// What it read and what came of it.
        result: String,
        /// Whether it kept back what had been remarked before.
        held_back: bool,
    },
}

/// One remark in a comment.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    /// Names the remark within its comment.
    pub written: DateTime<Utc>,
    /// Who wrote it, as shown.
    pub author: String,
    /// Whether the user wrote it.
    pub own: bool,
    /// How long ago it was written.
    pub when: String,
    /// The text, as Markdown.
    pub text: String,
}

/// Text that the user is writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    /// The remark whose text it will replace. Otherwise it will be added.
    pub rewrites: Option<DateTime<Utc>>,
    /// The text so far.
    pub text: String,
}

/// What the user asks for in the pane.
#[derive(Clone, Debug, PartialEq)]
pub enum PaneEvent {
    /// List other comments.
    Show(Scope),
    /// List settled comments, or leave them out.
    ShowResolved(bool),
    /// Comment on the lines at the caret or in the selection.
    Add,
    /// Go to the lines of a comment.
    Open(ThreadId),
    /// Write a reply.
    Reply(ThreadId),
    /// Change what was written at a time.
    Rewrite(ThreadId, DateTime<Utc>),
    /// The text in the field of a comment is now this.
    Typed(ThreadId, String),
    /// Add the text in the field to the comment.
    Submit(ThreadId, String),
    /// Add the text in the field to the comment as a question to the assistant.
    SubmitAndAsk(ThreadId, String),
    /// Have the assistant answer the last remark.
    Ask(ThreadId),
    /// Withdraw the question to the assistant.
    StopAsking(ThreadId),
    /// Let the user choose what the assistant reviews: the changes in front, or
    /// other code.
    Review(Reviewed),
    /// Go on with a review that ended without a result, or repeat one that kept
    /// back earlier remarks, as if there were none.
    ReviewAgain,
    /// End the review, or put away what came of it.
    StopReview,
    /// Go back to the editor. Text in the field stays.
    Leave(ThreadId),
    /// Take away the field with its text.
    Discard(ThreadId),
    /// Settle a comment, or take it up again.
    Resolve(ThreadId, bool),
    /// The user looks at a comment that was unread.
    Seen(ThreadId),
    /// Put a comment away that the assistant made by itself, and never make it again.
    Dismiss(ThreadId),
    /// Delete what was written at a time.
    Delete(ThreadId, DateTime<Utc>),
    /// Move a comment to the lines at the caret or in the selection.
    Attach(ThreadId),
    /// Follow a link in the text of a comment.
    Follow(String),
}

impl NativeModel for PaneModel {
    type Event = PaneEvent;
}

/// Where the lines of a thread are known to be.
pub(crate) enum Lines<'a> {
    /// In an open document, with their text.
    Open(Range<usize>, &'a [String]),
    /// In a file on disk, or where they were last.
    Closed(Range<usize>),
    Missing,
}

impl Card {
    /// Whether the user had the last word, so that there is something to
    /// answer.
    pub fn is_open_question(&self) -> bool {
        self.entries.last().is_some_and(|said| said.own)
    }

    pub(crate) fn new(
        id: &ThreadId,
        thread: &Thread,
        lines: &Lines<'_>,
        (draft, asked): (Option<&Draft>, Option<&Asked>),
        now: DateTime<Utc>,
    ) -> Self {
        let code = thread.first_code();
        let (rows, state) = match lines {
            Lines::Open(rows, text) if differ(text, code) => (rows.clone(), Code::Changed),
            Lines::Open(rows, _) => (rows.clone(), Code::Same),
            Lines::Closed(rows) if thread.original.is_some() => (rows.clone(), Code::Changed),
            Lines::Closed(rows) => (rows.clone(), Code::Same),
            Lines::Missing => {
                let first = thread.lines.line.saturating_sub(1);
                (first..first + thread.lines.code.len(), Code::Missing)
            }
        };
        Self {
            id: id.clone(),
            rows,
            state,
            code: code.iter().take(MAX_CODE_LINES).cloned().collect(),
            more: code.len().saturating_sub(MAX_CODE_LINES),
            resolved: thread.resolved,
            critical: thread.critical,
            topic: thread.topic,
            unasked: thread.unasked,
            unread: thread.unread,
            entries: (thread.entries.iter())
                .map(|entry| Said {
                    written: entry.written,
                    author: name(&entry.author).to_owned(),
                    own: entry.author == Author::User,
                    when: ago((now - entry.written).num_seconds()),
                    text: entry.text.clone(),
                })
                .collect(),
            asked: asked.cloned(),
            draft: draft.cloned(),
        }
    }
}

/// How the pane names an author.
pub(crate) fn name(author: &Author) -> &str {
    match author {
        Author::User => "You",
        Author::Assistant(name) => name,
    }
}

/// Names `rows` as an editor counts them, such as `Line 3` or `Lines 3–7`.
pub fn lines(rows: &Range<usize>) -> String {
    if rows.len() == 1 {
        format!("Line {}", rows.start + 1)
    } else {
        format!("Lines {}–{}", rows.start + 1, rows.end)
    }
}
