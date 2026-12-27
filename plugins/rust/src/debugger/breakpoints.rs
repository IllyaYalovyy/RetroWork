//! The breakpoints of each project, in step with their marks in open editors.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use retrowork_platform::{
    CommandContext, CommandError, DocumentId, GutterClick, GutterMark, GutterShape,
    PlacedGutterMark, Tone, document_file::moved_path, document_session::DocumentSession,
};
use retrowork_projects::ProjectWorkspace;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::MODULE_ID;

pub(super) const KIND: &str = "breakpoint";
const MAX_FILES: usize = 48;
const MAX_LINES: usize = 128;
/// The part of a long rule that fits into the text about a mark, in bytes.
const SHOWN: usize = 80;

/// A breakpoint, and what it does other than to stop the program each time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Breakpoint {
    /// Names it as long as the program runs, wherever edits move it.
    #[serde(skip)]
    pub(super) id: u64,
    /// Whether it is left out for now.
    #[serde(skip_serializing_if = "is_default")]
    pub(super) off: bool,
    /// What has to be true for it to count.
    #[serde(skip_serializing_if = "is_default")]
    pub(super) condition: Option<String>,
    /// How many times the program passes it before it counts.
    #[serde(skip_serializing_if = "is_default")]
    pub(super) skip: u32,
    /// What it writes in place of stopping. Expressions stand in braces.
    #[serde(skip_serializing_if = "is_default")]
    pub(super) message: Option<String>,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// What the debugger makes of a breakpoint.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Use {
    /// No program is debugged.
    None,
    /// It has a place in the program.
    Placed,
    /// It has none, or not yet.
    Refused,
}

impl Breakpoint {
    /// What is special about it, such as `if count > 3, skips the first 5`.
    pub(super) fn rules(&self) -> String {
        let quoted = |text: &str| {
            let end = text.floor_char_boundary(SHOWN);
            let rest = if end < text.len() { "…" } else { "" };
            format!("{}{rest}", &text[..end])
        };
        let condition = (self.condition.as_deref()).map(|it| format!("if {}", quoted(it)));
        let skip = match self.skip {
            0 => None,
            1 => Some("skips the first".into()),
            count => Some(format!("skips the first {count}")),
        };
        let message = (self.message.as_deref()).map(|it| format!("writes “{}”", quoted(it)));
        let rules: Vec<_> = [condition, skip, message].into_iter().flatten().collect();
        rules.join(", ")
    }

    /// What the gutter shows for it on `line`.
    pub(super) fn mark(&self, line: usize, used: Use) -> (GutterMark, Tone) {
        let name = match used {
            _ if self.off => "Disabled breakpoint",
            Use::None => "Breakpoint",
            Use::Placed => "Verified breakpoint",
            Use::Refused => "Unverified breakpoint",
        };
        let tone = match used {
            _ if self.off => Tone::Muted,
            Use::Refused => Tone::Muted,
            _ if self.message.is_some() => Tone::Info,
            _ => Tone::Error,
        };
        let shape = if self.condition.is_some() || self.skip > 0 {
            GutterShape::RuledDisc
        } else {
            GutterShape::Disc
        };
        let mark = GutterMark {
            line,
            kind: KIND.into(),
            description: format!("{name} {}", self.rules()).trim_end().to_owned(),
            shape,
        };
        (mark, tone)
    }
}

/// The breakpoints of a project by absolute source path and line.
pub(super) type Lines = BTreeMap<PathBuf, BTreeMap<usize, Breakpoint>>;

static NOTHING: Lines = Lines::new();

/// A breakpoint and where it is.
#[derive(Clone, Copy)]
pub(super) struct Placed<'a> {
    pub(super) root: &'a Path,
    pub(super) file: &'a Path,
    pub(super) line: usize,
    pub(super) breakpoint: &'a Breakpoint,
}

/// An editor that shows the breakpoints of its file.
struct Open {
    root: PathBuf,
    file: PathBuf,
    revision: u64,
    /// The breakpoint of each mark, by the mark's anchor. The ones of deleted
    /// lines are still among them, since an undo brings their marks back.
    marks: BTreeMap<u64, Breakpoint>,
}

/// The breakpoints of all projects by the folder of the project.
#[derive(Default)]
pub(super) struct Breakpoints {
    saved: BTreeMap<PathBuf, Lines>,
    open: BTreeMap<DocumentId, Open>,
    /// The last one that was removed in the gutter. A slip of the mouse there
    /// must not cost a condition, so it comes back when its line is pressed
    /// again.
    removed: Option<(PathBuf, usize, Breakpoint)>,
    last_id: u64,
}

impl Breakpoints {
    fn project(workspace: &ProjectWorkspace, path: &Path) -> Option<PathBuf> {
        if path.to_str().is_none() || path.extension().is_none_or(|extension| extension != "rs") {
            return None;
        }
        path.ancestors().skip(1).find_map(|dir| {
            workspace
                .project_for_package("cargo", dir)
                .map(|project| project.root.clone())
        })
    }

    pub(super) fn target(
        workspace: &ProjectWorkspace,
        source: &DocumentSession,
    ) -> Option<PathBuf> {
        Self::project(workspace, &source.path())
    }

    /// The breakpoints of the project in `root`.
    pub(super) fn of(&self, root: &Path) -> &Lines {
        self.saved.get(root).unwrap_or(&NOTHING)
    }

    /// All breakpoints, ordered by project, file and line.
    pub(super) fn all(&self) -> impl Iterator<Item = Placed<'_>> {
        self.saved.iter().flat_map(|(root, files)| {
            files.iter().flat_map(move |(file, lines)| {
                lines.iter().map(move |(&line, breakpoint)| Placed {
                    root,
                    file,
                    line,
                    breakpoint,
                })
            })
        })
    }

    pub(super) fn find(&self, id: u64) -> Option<Placed<'_>> {
        self.all().find(|placed| placed.breakpoint.id == id)
    }

    /// The breakpoint on `line` of `file`.
    pub(super) fn at(&self, file: &Path, line: usize) -> Option<&Breakpoint> {
        let mut files = self.saved.values().filter_map(|files| files.get(file));
        files.find_map(|lines| lines.get(&line))
    }

    /// Removes the breakpoint on the line of `click`, or puts one there.
    pub(super) fn toggle(
        &mut self,
        click: GutterClick,
        workspace: &ProjectWorkspace,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let source = (cx.shell.document(click.document))
            .and_then(|document| document.provider.session())
            .ok_or_else(|| CommandError::failed("open a Rust source file first"))?;
        let file = source.path();
        if let Some(breakpoint) = self.at(&file, click.line).cloned() {
            self.remove(breakpoint.id, cx)?;
            self.removed = Some((file, click.line, breakpoint));
            return Ok(());
        }
        self.put(click, workspace, cx).map(drop)
    }

    /// Puts a breakpoint on the line of `click` and returns its id.
    pub(super) fn put(
        &mut self,
        click: GutterClick,
        workspace: &ProjectWorkspace,
        cx: &mut CommandContext<'_>,
    ) -> Result<u64, CommandError> {
        let (document, line) = (click.document, click.line);
        let source = (cx.shell.document(document))
            .and_then(|document| document.provider.session())
            .ok_or_else(|| CommandError::failed("open a Rust source file first"))?;
        let root = Self::target(workspace, &source)
            .ok_or_else(|| CommandError::failed("open the source's Cargo project first"))?;
        let file = source.path();
        let lines = self.of(&root).get(&file);
        if lines.is_some_and(|lines| lines.len() >= MAX_LINES)
            || lines.is_none() && self.saved.values().map(BTreeMap::len).sum::<usize>() >= MAX_FILES
        {
            return Err(CommandError::failed(
                "the breakpoint limit has been reached",
            ));
        }
        let removed = (self.removed).take_if(|(from, at, _)| *from == file && *at == line);
        self.last_id += 1;
        let breakpoint = Breakpoint {
            id: self.last_id,
            ..removed
                .map(|(.., breakpoint)| breakpoint)
                .unwrap_or_default()
        };
        let (mark, tone) = breakpoint.mark(line, Use::None);
        cx.set_gutter_mark_with_tone(document, click.revision, mark, tone)?;
        let anchor = (marks(&source).into_iter())
            .find(|mark| mark.mark.line == line)
            .and_then(|mark| mark.anchor);
        if let (Some(open), Some(anchor)) = (self.open.get_mut(&document), anchor) {
            open.marks.insert(anchor, breakpoint.clone());
        }
        let lines = (self.saved.entry(root).or_default())
            .entry(file)
            .or_default();
        lines.insert(line, breakpoint);
        (cx.shell.trace_mut()).record("debug.breakpoint", format!("added line {line}"));
        Ok(self.last_id)
    }

    /// Changes what a breakpoint does. Its mark follows at the end of the turn.
    pub(super) fn change(&mut self, id: u64, change: impl Fn(&mut Breakpoint)) {
        let saved = (self.saved.values_mut())
            .flat_map(BTreeMap::values_mut)
            .flat_map(BTreeMap::values_mut);
        let marked = (self.open.values_mut()).flat_map(|open| open.marks.values_mut());
        saved
            .chain(marked)
            .filter(|breakpoint| breakpoint.id == id)
            .for_each(change);
    }

    pub(super) fn remove(
        &mut self,
        id: u64,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let Some(placed) = self.find(id) else {
            return Ok(());
        };
        let (file, line) = (placed.file.to_owned(), placed.line);
        for (document, open) in &mut self.open {
            if open.file == file {
                cx.remove_gutter_mark(*document, open.revision, line, KIND)?;
                open.marks.retain(|_, breakpoint| breakpoint.id != id);
            }
        }
        for lines in self
            .saved
            .values_mut()
            .filter_map(|files| files.get_mut(&file))
        {
            lines.remove(&line);
        }
        self.drop_empty();
        (cx.shell.trace_mut()).record("debug.breakpoint", format!("removed line {line}"));
        Ok(())
    }

    /// Marks the breakpoints of files that were opened, and takes over where
    /// edits have moved the marks.
    pub(super) fn update_documents(
        &mut self,
        workspace: &ProjectWorkspace,
        cx: &mut CommandContext<'_>,
    ) {
        let documents: Vec<_> = (cx.shell.documents().iter())
            .filter_map(|document| Some((document.id, document.provider.session()?)))
            .collect();
        self.open
            .retain(|id, _| documents.iter().any(|(open, _)| open == id));
        for (id, source) in documents {
            let (file, revision) = (source.path(), source.revision());
            let Some(root) = Self::target(workspace, &source) else {
                continue;
            };
            if let Some(open) =
                (self.open.get_mut(&id)).filter(|open| open.root == root && open.file == file)
            {
                if std::mem::replace(&mut open.revision, revision) != revision {
                    self.follow(id, &source);
                }
                continue;
            }
            let lines = self.of(&root).get(&file).cloned().unwrap_or_default();
            for (&line, breakpoint) in &lines {
                let (mark, tone) = breakpoint.mark(line, Use::None);
                let _ = cx.set_gutter_mark_with_tone(id, revision, mark, tone);
            }
            let marks = (marks(&source).iter())
                .filter_map(|mark| Some((mark.anchor?, lines.get(&mark.mark.line)?.clone())))
                .collect();
            let open = Open {
                root,
                file,
                revision,
                marks,
            };
            self.open.insert(id, open);
        }
    }

    /// Takes over the lines of the marks in an open file.
    fn follow(&mut self, id: DocumentId, source: &DocumentSession) {
        let Some(open) = self.open.get(&id) else {
            return;
        };
        let lines = (marks(source).iter())
            .filter_map(|mark| Some((mark.mark.line, open.marks.get(&mark.anchor?)?.clone())))
            .collect();
        (self.saved.entry(open.root.clone()).or_default()).insert(open.file.clone(), lines);
        self.drop_empty();
    }

    fn drop_empty(&mut self) {
        self.saved.retain(|_, files| {
            files.retain(|_, lines| !lines.is_empty());
            !files.is_empty()
        });
    }

    /// Keeps the breakpoints of files that moved.
    pub(super) fn moved(&mut self, source: &Path, destination: &Path) {
        let follow = |file: PathBuf| moved_path(&file, source, destination).unwrap_or(file);
        for files in self.saved.values_mut() {
            *files = (std::mem::take(files).into_iter())
                .map(|(file, lines)| (follow(file), lines))
                .collect();
        }
        for open in self.open.values_mut() {
            open.file = follow(std::mem::take(&mut open.file));
        }
    }

    /// The breakpoints for the next start of the IDE.
    pub(super) fn save(&self) -> Value {
        let saved: BTreeMap<_, BTreeMap<_, Vec<_>>> = (self.saved.iter())
            .map(|(root, files)| {
                let files = (files.iter())
                    .map(|(file, lines)| {
                        let rows = (lines.iter())
                            .map(|(&line, breakpoint)| Row::new(line, breakpoint.clone()));
                        (file, rows.collect())
                    })
                    .collect();
                (root, files)
            })
            .collect();
        serde_json::to_value(saved).unwrap_or_default()
    }

    /// Takes over what [`Self::save`] returned, except rows that make no sense.
    pub(super) fn restore(&mut self, saved: Value) {
        let Ok(saved) =
            serde_json::from_value::<BTreeMap<PathBuf, BTreeMap<PathBuf, Vec<Row>>>>(saved)
        else {
            return;
        };
        self.saved.clear();
        self.open.clear();
        let files = (saved.into_iter())
            .flat_map(|(root, files)| files.into_iter().map(move |file| (root.clone(), file)))
            .filter(|(root, (file, _))| root.is_absolute() && file.is_absolute());
        for (root, (file, rows)) in files.take(MAX_FILES) {
            let rows = (rows.into_iter().map(Row::parts)).filter(|(line, _)| *line != 0);
            let lines = rows
                .take(MAX_LINES)
                .map(|(line, breakpoint)| {
                    self.last_id += 1;
                    let id = self.last_id;
                    (line, Breakpoint { id, ..breakpoint })
                })
                .collect();
            self.saved.entry(root).or_default().insert(file, lines);
        }
        self.drop_empty();
    }
}

/// A breakpoint in the saved state of the IDE.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Row {
    /// One that stops each time, by its line.
    Plain(usize),
    Ruled {
        line: usize,
        #[serde(flatten)]
        breakpoint: Breakpoint,
    },
}

impl Row {
    fn new(line: usize, breakpoint: Breakpoint) -> Self {
        if !breakpoint.off && breakpoint.rules().is_empty() {
            Self::Plain(line)
        } else {
            Self::Ruled { line, breakpoint }
        }
    }

    fn parts(self) -> (usize, Breakpoint) {
        match self {
            Self::Plain(line) => (line, Breakpoint::default()),
            Self::Ruled { line, breakpoint } => (line, breakpoint),
        }
    }
}

/// The marks of breakpoints in an open file.
pub(super) fn marks(source: &DocumentSession) -> Vec<PlacedGutterMark> {
    (source.gutter_marks().iter())
        .filter(|mark| mark.owner.as_str() == MODULE_ID && mark.mark.kind == KIND)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn with(rows: Value) -> Breakpoints {
        let mut breakpoints = Breakpoints::default();
        breakpoints.restore(json!({ "/app": rows }));
        breakpoints
    }

    #[test]
    fn breakpoints_are_saved_with_their_rules_and_stay_in_a_file_that_moves() {
        let rows =
            json!([3, { "line": 7, "condition": "n > 3", "skip": 2 }, { "line": 9, "off": true }]);
        let mut breakpoints = with(json!({ "/app/src/parser/tree.rs": rows, "relative.rs": [1] }));
        breakpoints.moved(Path::new("/app/src/parser"), Path::new("/app/src/syntax"));
        assert_eq!(
            breakpoints.save(),
            json!({ "/app": { "/app/src/syntax/tree.rs": rows } })
        );
        let texts: Vec<_> = (breakpoints.all())
            .map(|placed| placed.breakpoint.mark(placed.line, Use::None).0.description)
            .collect();
        assert_eq!(
            texts,
            [
                "Breakpoint",
                "Breakpoint if n > 3, skips the first 2",
                "Disabled breakpoint"
            ]
        );
    }

    #[test]
    fn a_change_is_about_one_breakpoint() {
        let mut breakpoints = with(json!({ "/app/main.rs": [3, 4] }));
        let id = breakpoints.at(Path::new("/app/main.rs"), 4).unwrap().id;
        breakpoints.change(id, |it| it.message = Some("n is {n}".into()));
        assert_eq!(
            breakpoints.save(),
            json!({ "/app": { "/app/main.rs": [3, { "line": 4, "message": "n is {n}" }] } })
        );
    }
}
