//! The threads of a stopped program and the calls of the current one. What the
//! adapter calls them is valid until the program goes on.

use std::{collections::BTreeMap, path::Path};

use retrowork_platform::{
    Followed, RowKind, RowMark, TextPoint, Tone, TreeModel, TreeNode,
    dap::types::{StackFrame, Thread},
};

use super::{
    names::short_function,
    values::{QUIET, bounded},
};

/// The state of a frame that has no source to show.
const NO_SOURCE: RowMark = RowMark {
    meaning: "No source",
    sign: "",
    tone: Tone::Muted,
};

/// Loaded data for the current stop and frame selection.
#[derive(Default)]
pub(super) struct Inspection {
    pub threads: Vec<Thread>,
    pub frames: Vec<StackFrame>,
    pub frame: Option<i64>,
    /// The row of the call stack that the user chose last at this stop.
    pub row: Option<String>,
    /// What to say about the stack, or about the current frame.
    pub stack_message: String,
    pub stack_limited: bool,
}

/// A call of a function: its thread, how many calls are below it on the stack
/// and the name of the function. It stays the same from step to step.
pub(super) type Call = (i64, usize, String);

/// What a row of the call stack stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StackRow {
    /// The thread with this id.
    Thread(i64),
    /// The frame with this id.
    Frame(i64),
}

impl StackRow {
    /// The row with the id `key`, unless it only explains something.
    pub fn read(key: &str) -> Option<Self> {
        let (kind, id) = key.split_once('-')?;
        let id = id.parse().ok()?;
        match kind {
            "thread" => Some(Self::Thread(id)),
            "frame" => Some(Self::Frame(id)),
            _ => None,
        }
    }

    fn key(self) -> String {
        match self {
            Self::Thread(id) => format!("thread-{id}"),
            Self::Frame(id) => format!("frame-{id}"),
        }
    }
}

impl Inspection {
    /// The calls on the stack of `thread` by the id of their frame. There are
    /// none when some are left out, since the others cannot be told apart then.
    pub fn calls(&self, thread: Option<i64>) -> BTreeMap<i64, Call> {
        let Some(thread) = thread.filter(|_| !self.stack_limited) else {
            return BTreeMap::new();
        };
        (self.frames.iter().rev().enumerate())
            .map(|(below, frame)| (frame.id, (thread, below, frame.name.clone())))
            .collect()
    }

    /// The threads, with the stack of `thread` below it. Calls in the project
    /// `root` stand out from those in libraries.
    pub fn stack(&self, thread: Option<i64>, root: &Path) -> TreeModel {
        let mut roots: Vec<_> = (self.threads.iter())
            .map(|item| {
                TreeNode::leaf(StackRow::Thread(item.id).key(), bounded(&item.name))
                    .with_detail(format!("Thread {}", item.id))
            })
            .collect();
        let current = thread.map(|id| StackRow::Thread(id).key());
        if let (Some(id), Some(key)) = (thread, &current) {
            let at = roots.iter().position(|row| row.id == *key);
            // The stack may be here before the names of the threads are.
            let at = at.unwrap_or_else(|| {
                roots.push(TreeNode::leaf(key, format!("Thread {id}")));
                roots.len() - 1
            });
            roots[at].children = self.frame_rows(root);
            roots[at].expanded = true;
        }
        let frame = (self.frames.iter()).find(|frame| Some(frame.id) == self.frame);
        let line = frame.and_then(|frame| usize::try_from(frame.line).ok());
        let frame = frame.map(|frame| StackRow::Frame(frame.id).key());
        TreeModel {
            roots,
            selected: self.row.clone().or(frame).or(current),
            follows: Some(Followed::Caret(TextPoint::new(line.unwrap_or(1).max(1), 1))),
            empty_hint: self.stack_message.clone(),
            ..TreeModel::default()
        }
    }

    /// The frames of the current thread, with an explanation below the frame it
    /// is about.
    fn frame_rows(&self, root: &Path) -> Vec<TreeNode> {
        let message = |text: &str| TreeNode::leaf("message", text).of_kind(RowKind::Message);
        let mut rows: Vec<_> = (self.frames.iter())
            .map(|frame| {
                let name = bounded(&frame.name);
                let key = StackRow::Frame(frame.id).key();
                let mut row = TreeNode::leaf(key, short_function(&name));
                if let Some((path, file)) = source(frame) {
                    row.title = Some(format!("{name} {path}:{}", frame.line));
                    row.detail = Some(format!("{file}:{}", frame.line));
                    row.mark = (!root.join(path).starts_with(root)).then_some(QUIET);
                } else {
                    row.title = Some(name);
                    row.mark = Some(NO_SOURCE);
                }
                if Some(frame.id) == self.frame && !self.stack_message.is_empty() {
                    row.children.push(message(&self.stack_message));
                    row.expanded = true;
                }
                row
            })
            .collect();
        if rows.is_empty() {
            rows.push(message(&self.stack_message));
        } else if self.stack_limited {
            rows.push(TreeNode::leaf("omitted", "More frames omitted"));
        }
        rows
    }
}

/// The path and the name of the file that `frame` is in, if it can be shown.
fn source(frame: &StackFrame) -> Option<(&str, &str)> {
    let path = (frame.source.as_ref())
        .and_then(|source| source.path.as_deref())
        .filter(|path| !path.is_empty() && frame.line > 0)?;
    let name = Path::new(path).file_name().and_then(|name| name.to_str());
    Some((path, name.unwrap_or(path)))
}
