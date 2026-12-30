//! Where the comments are in the open documents.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::PathBuf,
    rc::Rc,
};

use retrowork_platform::{
    GutterMark, GutterShape, Tone,
    document_session::{DocumentSession, LineTint},
    host::Running,
};
use ropey::Rope;

use crate::{
    follow::{Place, follow},
    store::Home,
    thread::{Thread, ThreadId},
};

/// The kind of the marks beside commented lines.
pub(crate) const MARK: &str = "comment";
/// The icon that stands for comments.
pub(crate) const ICON: &str = "message-square";
/// The bytes of a comment that the description of its mark has.
const MAX_DESCRIPTION: usize = 200;

/// A file as its comments name it.
#[derive(Clone, Debug)]
pub(crate) struct File {
    pub(crate) home: Rc<Home>,
    /// The path in the threads, relative to the root of the home.
    pub(crate) path: String,
}

/// What the editor of a document shows about its comments.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Shown {
    /// The state of the text that this is for.
    pub(crate) revision: u64,
    pub(crate) tints: Vec<LineTint>,
    /// The icons beside the first lines of the comments.
    pub(crate) marks: Vec<(GutterMark, Tone)>,
}

/// An open document and the places of its comments.
#[derive(Debug)]
pub(crate) struct Open {
    pub(crate) path: PathBuf,
    /// `None` until it is known where the comments belong.
    pub(crate) file: Option<File>,
    /// The state of the text that the places are for.
    pub(crate) revision: u64,
    pub(crate) text: Rope,
    pub(crate) places: BTreeMap<ThreadId, Place>,
    /// The threads whose lines are looked for, all by one question.
    pub(crate) asked: BTreeSet<ThreadId>,
    pub(crate) question: Option<Running>,
    /// The revision of the threads that were last looked through for ones on
    /// this file.
    pub(crate) checked: Option<u64>,
    shown: Shown,
}

impl Open {
    pub(crate) fn new(path: PathBuf, session: &DocumentSession) -> Self {
        Self {
            path,
            file: None,
            revision: session.revision(),
            text: session.text(),
            places: BTreeMap::new(),
            asked: BTreeSet::new(),
            question: None,
            checked: None,
            shown: Shown::default(),
        }
    }

    /// Moves the comments along with the edits since the last call. Returns
    /// whether there were any.
    pub(crate) fn follow(&mut self, session: &DocumentSession) -> bool {
        if self.revision == session.revision() {
            return false;
        }
        let text = session.text();
        follow(&self.text, &text, self.places.values_mut());
        self.text = text;
        self.revision = session.revision();
        true
    }

    /// Takes over the places that were found in an earlier `text`.
    pub(crate) fn found(&mut self, text: &Rope, places: Vec<(ThreadId, Place)>) {
        let asked = std::mem::take(&mut self.asked);
        let mut places: BTreeMap<_, _> = (places.into_iter())
            .filter(|(id, _)| asked.contains(id))
            .collect();
        follow(text, &self.text, places.values_mut());
        self.places.append(&mut places);
    }

    /// The rows of a thread, if its lines are in the text.
    pub(crate) fn rows(&self, id: &ThreadId) -> Option<&Range<usize>> {
        self.places.get(id)?.rows()
    }

    /// The thread at `row`: of several, the one with the fewest lines. Counts
    /// only those that `listed` accepts.
    pub(crate) fn at(&self, row: usize, listed: impl Fn(&ThreadId) -> bool) -> Option<&ThreadId> {
        (self.places.iter())
            .filter_map(|(id, place)| Some((id, place.rows()?)))
            .filter(|(id, rows)| rows.contains(&row) && listed(id))
            .min_by_key(|(_, rows)| rows.len())
            .map(|(id, _)| id)
    }

    /// What the editor has to show for the open threads, if that is something
    /// else than before. The lines of `active` are tinted more strongly.
    pub(crate) fn show(
        &mut self,
        threads: &BTreeMap<ThreadId, Thread>,
        active: Option<&ThreadId>,
    ) -> Option<Shown> {
        let mut tints = Vec::new();
        let mut starts: BTreeMap<usize, Vec<&Thread>> = BTreeMap::new();
        for (id, place) in &self.places {
            if let (Some(rows), Some(thread)) = (place.rows(), threads.get(id))
                && !thread.resolved
            {
                tints.push(LineTint {
                    lines: rows.clone(),
                    tone: tone(thread),
                    strong: active == Some(id),
                });
                starts.entry(rows.start).or_default().push(thread);
            }
        }
        tints.sort_by_key(|tint| (tint.lines.start, tint.lines.end));
        let shown = Shown {
            revision: self.revision,
            tints,
            marks: (starts.into_iter())
                .map(|(row, threads)| {
                    let worst = threads.iter().find(|thread| thread.critical);
                    let shown = worst.unwrap_or(&threads[0]);
                    (mark(row, &threads), tone(shown))
                })
                .collect(),
        };
        if shown == self.shown || shown.tints.is_empty() && self.shown.tints.is_empty() {
            return None;
        }
        self.shown = shown.clone();
        Some(shown)
    }
}

/// The colour of the lines of a thread and of its mark.
fn tone(thread: &Thread) -> Tone {
    if thread.critical {
        Tone::Error
    } else {
        Tone::Warning
    }
}

/// The mark beside a row where `threads` start.
fn mark(row: usize, threads: &[&Thread]) -> GutterMark {
    GutterMark {
        line: row + 1,
        kind: MARK.into(),
        description: match threads {
            [thread] => summary(thread),
            _ => format!("{} comments start here", threads.len()),
        },
        shape: GutterShape::Icon(ICON),
    }
}

/// The first line of a comment, cut to a limit, and how many replies it has.
fn summary(thread: &Thread) -> String {
    let said = thread.entries.first().map_or("", |entry| entry.text.trim());
    let line = said.lines().next().unwrap_or("Comment");
    let cut = &line[..line.floor_char_boundary(MAX_DESCRIPTION)];
    let more = if cut.len() < said.len() { "…" } else { "" };
    match thread.entries.len() {
        0 | 1 => format!("{cut}{more}"),
        2 => format!("{cut}{more} (1 reply)"),
        count => format!("{cut}{more} ({} replies)", count - 1),
    }
}
