//! What is said about some lines of a file.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{anchor::Anchor, topic::Topic};

/// The version of the thread files. Files with a newer one are left alone.
pub(crate) const SCHEMA: u32 = 1;

/// Names a thread. Its file has the same name with the ending `json`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ThreadId(String);

impl ThreadId {
    /// A name of its own for a new thread. Later names sort after earlier ones.
    pub(crate) fn unique() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }

    pub(crate) fn named(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ThreadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Who wrote an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Author {
    /// The person who uses the IDE.
    User,
    /// A program with this name, such as an AI assistant.
    Assistant(String),
}

/// One remark of a thread. The time it was written tells it from the others.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Who wrote it.
    pub author: Author,
    /// When it was written.
    pub written: DateTime<Utc>,
    /// When its text was last changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<DateTime<Utc>>,
    /// The text, as Markdown.
    pub text: String,
}

/// What a program says about some lines of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remark {
    /// The name of the program.
    pub by: String,
    /// The text, as Markdown.
    pub text: String,
    /// Whether the lines do great harm as they are.
    pub critical: bool,
    /// What it is about, if the program said so.
    pub topic: Option<Topic>,
    /// Whether nobody asked for it.
    pub unasked: bool,
}

impl Remark {
    /// The first entry of a thread, written `now`.
    pub(crate) fn entry(self, now: DateTime<Utc>) -> Entry {
        Entry {
            author: Author::Assistant(self.by),
            written: now,
            edited: None,
            text: self.text,
        }
    }
}

/// A comment on some lines of a file with the replies to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    schema: u32,
    /// The file, relative to the folder of its repository, with `/` between
    /// the parts.
    pub path: String,
    /// The commented lines, as they were when the file was last saved here.
    pub lines: Anchor,
    /// The lines the thread was started on, if they read differently now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<Vec<String>>,
    /// Whether the lines were deleted in the editor. Then only the same lines
    /// bring the thread back into the file, not similar ones.
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    /// Whether the matter is settled.
    #[serde(default, skip_serializing_if = "is_false")]
    pub resolved: bool,
    /// Whether the lines do great harm as they are, so that this comes before
    /// other comments.
    #[serde(default, skip_serializing_if = "is_false")]
    pub critical: bool,
    /// What the remark of a program is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<Topic>,
    /// Whether a program made it by itself.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unasked: bool,
    /// Whether the user has not looked at it, if a program made it by itself.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unread: bool,
    /// When the user dismissed it, because they do not want to be told this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed: Option<DateTime<Utc>>,
    /// The comment and the replies to it, the oldest first.
    pub entries: Vec<Entry>,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Thread {
    /// A thread on `lines` in which nothing is said yet.
    pub(crate) fn new(path: String, lines: Anchor) -> Self {
        Self {
            schema: SCHEMA,
            path,
            lines,
            original: None,
            deleted: false,
            resolved: false,
            critical: false,
            topic: None,
            unasked: false,
            unread: false,
            dismissed: None,
            entries: Vec::new(),
        }
    }

    /// The commented lines as they were when the thread was started.
    pub fn first_code(&self) -> &[String] {
        self.original.as_deref().unwrap_or(&self.lines.code)
    }
}

/// Whether two pieces of code differ in more than their indentation.
pub(crate) fn differ(a: &[String], b: &[String]) -> bool {
    a.len() != b.len() || a.iter().zip(b).any(|(a, b)| a.trim() != b.trim())
}

/// One change of a thread.
///
/// It is made to the thread in memory and to the one in the file, which
/// another window or program may have changed meanwhile. Neither loses what
/// the other one wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Change {
    /// Adds an entry.
    Say(Entry),
    /// Replaces the text of the entry written at a time.
    Rewrite {
        written: DateTime<Utc>,
        text: String,
        edited: DateTime<Utc>,
    },
    /// Takes away the entry written at a time.
    Remove(DateTime<Utc>),
    /// Settles the thread, or takes it up again.
    Resolve(bool),
    /// The user has looked at it.
    Read,
    /// The user does not want to be told this, since now.
    Dismiss(DateTime<Utc>),
    /// The lines are now these.
    Lines(Anchor),
    /// The lines were deleted; this is how they were.
    Delete(Anchor),
    /// The file has another path.
    Move(String),
}

impl Change {
    pub(crate) fn apply(&self, thread: &mut Thread) {
        match self {
            Self::Say(entry) => thread.entries.push(entry.clone()),
            Self::Rewrite {
                written,
                text,
                edited,
            } => {
                if let Some(entry) = (thread.entries.iter_mut()).find(|e| e.written == *written) {
                    entry.text.clone_from(text);
                    entry.edited = Some(*edited);
                }
            }
            Self::Remove(written) => thread.entries.retain(|entry| entry.written != *written),
            Self::Resolve(resolved) => {
                thread.resolved = *resolved;
                thread.dismissed = thread.dismissed.filter(|_| *resolved);
            }
            Self::Read => thread.unread = false,
            Self::Dismiss(when) => {
                thread.resolved = true;
                thread.unread = false;
                thread.dismissed = Some(*when);
            }
            Self::Lines(lines) | Self::Delete(lines) => {
                let before = std::mem::replace(&mut thread.lines, lines.clone());
                let original = thread.original.take().unwrap_or(before.code);
                thread.original = differ(&original, &lines.code).then_some(original);
                thread.deleted = matches!(self, Self::Delete(_));
            }
            Self::Move(path) => thread.path.clone_from(path),
        }
    }

    /// Whether the change holds text that somebody wrote.
    pub(crate) fn has_text(&self) -> bool {
        matches!(self, Self::Say(_) | Self::Rewrite { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: u32) -> DateTime<Utc> {
        format!("2026-01-02T03:04:{second:02}Z").parse().unwrap()
    }

    fn lines(line: usize, code: &str) -> Anchor {
        Anchor {
            line,
            code: vec![code.to_owned()],
            ..Anchor::default()
        }
    }

    #[test]
    fn a_thread_remembers_the_code_it_was_started_on() {
        let mut thread = Thread::new("src/lib.rs".into(), lines(4, "let a = 1;"));
        Change::Lines(lines(9, "    let a = 1;")).apply(&mut thread);
        assert_eq!((thread.lines.line, &thread.original), (9, &None));
        for code in ["let a = 2;", "let a = 3;"] {
            Change::Lines(lines(9, code)).apply(&mut thread);
            assert_eq!(thread.first_code(), ["    let a = 1;"]);
        }
        Change::Delete(lines(9, "let a = 3;")).apply(&mut thread);
        assert!(thread.deleted);
        // Once the code is as it was, there is nothing more to remember.
        Change::Lines(lines(2, "let a = 1;")).apply(&mut thread);
        assert!(!thread.deleted);
        assert_eq!(thread.original, None);
    }

    #[test]
    fn remarks_are_added_changed_and_taken_away() {
        let mut thread = Thread::new("src/lib.rs".into(), lines(4, "let a = 1;"));
        for (second, author) in [(1, Author::User), (2, Author::Assistant("Claude".into()))] {
            let entry = Entry {
                author,
                written: at(second),
                edited: None,
                text: format!("Remark {second}"),
            };
            Change::Say(entry).apply(&mut thread);
        }
        let rewrite = Change::Rewrite {
            written: at(1),
            text: "Why one?".into(),
            edited: at(3),
        };
        rewrite.apply(&mut thread);
        assert_eq!(thread.entries[0].text, "Why one?");
        assert_eq!(thread.entries[0].edited, Some(at(3)));
        Change::Remove(at(1)).apply(&mut thread);
        assert_eq!(thread.entries.len(), 1);
        assert_eq!(thread.entries[0].text, "Remark 2");
        // What is gone cannot be changed.
        let before = thread.clone();
        rewrite.apply(&mut thread);
        assert_eq!(thread, before);
    }

    #[test]
    fn a_dismissed_thread_is_settled_until_it_is_taken_up_again() {
        let mut thread = Thread::new("src/lib.rs".into(), lines(4, "let a = 1;"));
        (thread.unasked, thread.unread) = (true, true);
        Change::Dismiss(at(1)).apply(&mut thread);
        assert!(thread.resolved && !thread.unread);
        assert_eq!(thread.dismissed, Some(at(1)));
        Change::Resolve(false).apply(&mut thread);
        assert!(!thread.resolved && thread.dismissed.is_none());
        thread.unread = true;
        Change::Read.apply(&mut thread);
        assert!(!thread.unread && !thread.resolved);
    }

    #[test]
    fn other_programs_need_to_write_only_what_matters() {
        let thread: Thread = serde_json::from_value(serde_json::json!({
            "schema": 1,
            "path": "src/lib.rs",
            "lines": { "line": 4, "code": ["let a = 1;"] },
            "entries": [
                { "author": "user", "written": at(1), "text": "Why one?" },
                { "author": { "assistant": "Claude" }, "written": at(2), "text": "No reason." },
            ],
        }))
        .unwrap();
        assert_eq!(thread.lines, lines(4, "let a = 1;"));
        assert_eq!(thread.entries[0].author, Author::User);
        assert_eq!(thread.entries[1].author, Author::Assistant("Claude".into()));
        let written = serde_json::to_value(&thread).unwrap();
        assert!(written.get("resolved").is_none(), "{written}");
        assert_eq!(serde_json::from_value::<Thread>(written).unwrap(), thread);
    }
}
