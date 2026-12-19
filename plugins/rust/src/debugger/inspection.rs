//! Inspection data whose adapter references are valid for one suspension.

use std::rc::Rc;

use retrowork_platform::{
    TableColumn, TableModel, TableRow, Tone, TreeModel, TreeNode,
    dap::types::{Scope, ScopePresentationhint, StackFrame, Thread, Variable},
};

const MAX_VALUES: usize = 2048;
pub(super) const MAX_CHILDREN: usize = 128;
const MAX_DEPTH: usize = 12;

/// Loaded data for the current stop and frame selection.
#[derive(Default)]
pub(super) struct Inspection {
    pub threads: Vec<Thread>,
    pub frames: Vec<StackFrame>,
    pub frame: Option<i64>,
    pub thread_row_selected: bool,
    pub stack_message: String,
    pub stack_limited: bool,
    pub values: Values,
}

impl Inspection {
    /// Lists all loaded threads, followed by the selected thread's stack frames.
    pub fn table(&self, thread: Option<i64>) -> TableModel {
        let rows = self
            .threads
            .iter()
            .map(|item| {
                let mut name = bounded(&item.name);
                let tone = if Some(item.id) == thread {
                    name.push_str(" (selected)");
                    Tone::Info
                } else {
                    Tone::Normal
                };
                row("Thread", &name, item.id.to_string(), tone)
            })
            .chain(self.frames.iter().map(|frame| {
                let source = frame
                    .source
                    .as_ref()
                    .and_then(|source| source.path.as_deref())
                    .filter(|path| !path.is_empty() && frame.line > 0)
                    .map(|path| {
                        let file = std::path::Path::new(path)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(path);
                        format!("{file}:{}", frame.line)
                    });
                let tone = if source.is_some() {
                    Tone::Normal
                } else {
                    Tone::Muted
                };
                row(
                    "Frame",
                    &frame.name,
                    source.unwrap_or_else(|| "No source".into()),
                    tone,
                )
            }))
            .collect();
        let thread_row = self.threads.iter().position(|item| Some(item.id) == thread);
        let frame_row = self
            .frames
            .iter()
            .position(|frame| Some(frame.id) == self.frame)
            .map(|index| self.threads.len() + index);
        TableModel {
            columns: [
                ("Kind", Some(66.)),
                ("Thread or frame", None),
                ("Location", Some(210.)),
            ]
            .into_iter()
            .map(|(title, width)| TableColumn {
                title: title.into(),
                width,
            })
            .collect(),
            rows: Rc::new(rows),
            selected: if self.thread_row_selected {
                thread_row.or(frame_row)
            } else {
                frame_row.or(thread_row)
            },
            filter: None,
            summary: if self.stack_limited && self.stack_message.is_empty() {
                "More frames omitted".into()
            } else {
                self.stack_message.clone()
            },
        }
    }
}

fn row(kind: &str, name: &str, location: String, tone: Tone) -> TableRow {
    TableRow {
        kind: None,
        cells: vec![kind.into(), bounded(name), location],
        tone,
    }
}

/// A frame's scopes and lazily fetched children. Row keys distinguish different
/// appearances of the same adapter reference.
#[derive(Default)]
pub(super) struct Values {
    roots: Vec<usize>,
    entries: Vec<Value>,
    pub message: String,
}

struct Value {
    label: String,
    reference: i64,
    depth: usize,
    expanded: bool,
    children: Option<Vec<usize>>,
    note: Option<String>,
}

impl Values {
    /// Adds the frame's scope rows and returns the keys of inexpensive scopes
    /// whose children can be requested immediately.
    pub fn scopes(&mut self, scopes: Vec<Scope>) -> Vec<usize> {
        let mut eager = Vec::new();
        for scope in scopes
            .into_iter()
            .filter(|scope| {
                !matches!(
                    scope.presentation_hint,
                    Some(ScopePresentationhint::Registers)
                )
            })
            .take(32)
        {
            let id = self.insert(bounded(&scope.name), scope.variables_reference, 0);
            self.roots.push(id);
            if !scope.expensive && scope.variables_reference > 0 {
                eager.push(id);
            }
        }
        self.message = "No arguments or locals reported".into();
        eager
    }

    /// Toggles an expandable row and returns its adapter reference if opening
    /// it requires a request for children.
    pub fn toggle(&mut self, key: usize) -> Option<i64> {
        let value = self.entries.get_mut(key)?;
        if value.reference <= 0 {
            return None;
        }
        value.expanded = !value.expanded;
        if value.expanded && value.children.is_none() {
            value.note = None;
            Some(value.reference)
        } else {
            None
        }
    }

    /// Stores returned children within the row and frame limits, marking
    /// truncation on the parent.
    pub fn loaded(&mut self, key: usize, variables: Vec<Variable>) {
        let Some(parent) = self.entries.get(key) else {
            return;
        };
        let depth = parent.depth + 1;
        let limit = MAX_CHILDREN.min(MAX_VALUES.saturating_sub(self.entries.len()));
        let omitted = variables.len() > limit;
        let children = variables
            .into_iter()
            .take(limit)
            .map(|var| {
                let value = value_summary(
                    &var.value,
                    var.variables_reference,
                    var.type_field.as_deref(),
                );
                let label = format!("{} = {value}", bounded(&var.name));
                self.insert(label, var.variables_reference, depth)
            })
            .collect::<Vec<_>>();
        if let Some(parent) = self.entries.get_mut(key) {
            parent.note = if omitted {
                Some("More values omitted".into())
            } else if children.is_empty() {
                Some("No children reported".into())
            } else {
                None
            };
            parent.children = Some(children);
        }
    }

    /// Shows an adapter error under the affected row so reopening can retry.
    pub fn failed(&mut self, key: usize, error: String) {
        if let Some(value) = self.entries.get_mut(key) {
            value.note = Some(format!("Unavailable: {}", bounded(&error)));
        }
    }

    fn insert(&mut self, label: String, reference: i64, depth: usize) -> usize {
        let id = self.entries.len();
        let limited = depth == MAX_DEPTH && reference > 0;
        self.entries.push(Value {
            label: if limited {
                format!("{label} (depth limit)")
            } else {
                label
            },
            reference: if limited { 0 } else { reference },
            depth,
            expanded: false,
            children: None,
            note: None,
        });
        id
    }

    fn node(&self, key: usize) -> TreeNode {
        let value = &self.entries[key];
        let mut node = leaf(key.to_string(), value.label.clone());
        node.is_folder = value.reference > 0;
        node.expanded = value.expanded;
        if value.expanded {
            node.children
                .extend(value.children.iter().flatten().map(|&key| self.node(key)));
            if let Some(note) = &value.note {
                node.children
                    .push(leaf(format!("note-{key}"), note.clone()));
            } else if value.children.is_none() {
                node.children
                    .push(leaf(format!("loading-{key}"), "Loading…"));
            }
        }
        node
    }

    /// Builds the visible scope and variable tree without requesting data.
    pub fn tree(&self) -> TreeModel {
        TreeModel {
            roots: self.roots.iter().map(|&key| self.node(key)).collect(),
            empty_hint: self.message.clone(),
            ..TreeModel::default()
        }
    }
}

pub(super) fn leaf(id: impl Into<String>, label: impl Into<String>) -> TreeNode {
    TreeNode {
        status: None,
        kind: None,
        id: id.into(),
        label: label.into(),
        children: Vec::new(),
        is_folder: false,
        expanded: false,
    }
}

/// Limit retained adapter text without interpreting its formatting.
pub(super) fn bounded(text: &str) -> String {
    let end = text.floor_char_boundary(2048);
    if end == text.len() {
        text.into()
    } else {
        format!("{}…", &text[..end])
    }
}

/// Displays the adapter's value or its type when only children were supplied.
pub(super) fn value_summary(text: &str, reference: i64, kind: Option<&str>) -> String {
    if !text.is_empty() {
        bounded(text)
    } else if reference > 0 {
        bounded(
            kind.filter(|kind| !kind.is_empty())
                .unwrap_or("<structured value>"),
        )
    } else {
        "<unavailable>".into()
    }
}
