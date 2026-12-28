//! Lists of lines found in files, such as the uses of a name or the matches of
//! a text search.
//!
//! A module that finds something puts it into a [`FoundList`] and shows the rows
//! of that in a view. The lines follow the edits of open documents: one leads to
//! its place when others come or go above it, and says so when what was found is
//! no longer there. Walking through a list shows each place in a tab that gives
//! way to the next, and Next and Previous Result do that from the editor.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use retrowork_platform::{
    ActivationContext, ActivationError, CodeLine, CodeMark, CommandContext, CommandDefinition,
    CommandError, CommandId, DocumentId, DocumentObserver, FocusTarget, MenuId, RowKind, RowMark,
    Shell, TextPoint, Tone, TreeNode, ViewEvent,
    changes::{MovedRows, Staged},
    document_file::moved_path,
};
use ropey::{LineType, Rope};
use serde::{Deserialize, Serialize};

/// Shows the next place of the list that was used last.
pub const COMMAND_NEXT_RESULT: &str = "editor.next-result";
/// Shows the previous place of the list that was used last.
pub const COMMAND_PREVIOUS_RESULT: &str = "editor.previous-result";

/// How many characters of a line are listed.
const LINE_CHARACTERS: usize = 240;
/// How many of them are before the first thing found in a longer line.
const CHARACTERS_BEFORE: usize = 40;
/// How many rows away a line is looked for in another text of its file.
const NEAR_ROWS: usize = 2_000;

/// A line of a file in which something was found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundLine {
    /// The number of the line, counted from 0.
    row: usize,
    /// The line without the blank around it, and of a long one only the part
    /// around the first mark.
    text: String,
    /// What was found, as parts of `text`.
    marks: Vec<CodeMark>,
    /// Where the first mark starts in the line, in characters from 1.
    column: usize,
    /// Whether the line has more before `text` and behind it.
    cut: (bool, bool),
    detail: Option<String>,
}

impl FoundLine {
    /// The `line` with the number `row`, counted from 0, in which something was
    /// found at the bytes of `marks`. These are in order and do not overlap.
    pub fn new(row: usize, line: &str, marks: Vec<CodeMark>) -> Self {
        let line = line.trim_end();
        let first = marks.first().map_or(0, |mark| mark.range.start);
        let first = line.floor_char_boundary(first);
        let indentation = line.len() - line.trim_start().len();
        let is_long = line[indentation..].chars().nth(LINE_CHARACTERS).is_some();
        let start = if is_long {
            let mut before = line[..first].char_indices().rev();
            before.nth(CHARACTERS_BEFORE).map_or(0, |(start, _)| start)
        } else {
            0
        };
        let start = start.max(indentation);
        let rest = &line[start..];
        let text = match rest.char_indices().nth(LINE_CHARACTERS) {
            Some((end, _)) => &rest[..end],
            None => rest,
        };
        let marks = (marks.into_iter())
            .map(|mark| CodeMark {
                range: text.floor_char_boundary(mark.range.start.saturating_sub(start))
                    ..text.floor_char_boundary(mark.range.end.saturating_sub(start)),
                ..mark
            })
            .take_while(|mark| mark.range.start < text.len() || text.is_empty())
            .collect();
        Self {
            row,
            marks,
            column: line[..first].chars().count() + 1,
            cut: (start > indentation, text.len() < rest.len()),
            text: text.to_owned(),
            detail: None,
        }
    }

    /// Says more about the line, such as the function that it is in.
    #[must_use]
    pub fn with_detail(self, detail: impl Into<String>) -> Self {
        Self {
            detail: Some(detail.into()),
            ..self
        }
    }

    /// The number of the line, counted from 0.
    pub fn row(&self) -> usize {
        self.row
    }

    /// The line as far as it is listed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// What was found in [`Self::text`].
    pub fn marks(&self) -> &[CodeMark] {
        &self.marks
    }

    /// Where the first thing was found.
    pub fn point(&self) -> TextPoint {
        TextPoint::new(self.row + 1, self.column)
    }

    /// The line after everything found in it was replaced. What is new in it is
    /// marked.
    fn replaced(&self) -> Self {
        let (mut text, mut marks, mut copied) = (String::new(), Vec::new(), 0);
        for mark in &self.marks {
            let new = mark.replacement.as_deref().unwrap_or_default();
            text.push_str(&self.text[copied..mark.range.start]);
            if !new.is_empty() {
                marks.push(CodeMark {
                    range: text.len()..text.len() + new.len(),
                    replacement: None,
                });
            }
            text.push_str(new);
            copied = mark.range.end;
        }
        text.push_str(&self.text[copied..]);
        Self {
            text,
            marks,
            ..self.clone()
        }
    }

    /// Where what was found in this line is in `line`, a later version of it.
    /// A part of a word does not stand for a whole one, and the other way round.
    fn marks_in(&self, line: &str) -> Vec<CodeMark> {
        let mut from = 0;
        let mut marks = Vec::new();
        for mark in &self.marks {
            let ends = ends_in_word(&self.text, &mark.range);
            let found = &self.text[mark.range.clone()];
            let place = (line[from..].match_indices(found))
                .map(|(start, _)| from + start..from + start + found.len())
                .find(|range| ends_in_word(line, range) == ends);
            if let Some(range) = place {
                from = range.end;
                marks.push(CodeMark {
                    range,
                    replacement: mark.replacement.clone(),
                });
            }
        }
        marks
    }

    /// The label of the row and its marks. Signs that are not text are blank.
    fn shown(&self) -> (String, Vec<CodeMark>) {
        let before = if self.cut.0 { "…" } else { "" };
        let behind = if self.cut.1 { "…" } else { "" };
        let text = self.text.replace(|c: char| c.is_ascii_control(), " ");
        let marks = (self.marks.iter().cloned())
            .map(|mark| CodeMark {
                range: mark.range.start + before.len()..mark.range.end + before.len(),
                ..mark
            })
            .collect();
        (format!("{before}{text}{behind}"), marks)
    }
}

/// Whether the word at each end of `range` goes on outside of it.
fn ends_in_word(text: &str, range: &Range<usize>) -> (bool, bool) {
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let (before, found) = (&text[..range.start], &text[range.clone()]);
    (
        is_word(before.chars().next_back()) && is_word(found.chars().next()),
        is_word(text[range.end..].chars().next()) && is_word(found.chars().next_back()),
    )
}

/// The text of an open document in which lines were found.
#[derive(Clone, Debug)]
pub struct SeenText {
    /// The document.
    pub document: DocumentId,
    /// The revision of its session that has the text.
    pub revision: u64,
    /// The text.
    pub text: Rope,
}

impl SeenText {
    /// The text that every open document has now, by the file that it shows.
    pub fn of_open_documents(shell: &Shell) -> HashMap<PathBuf, Self> {
        (shell.documents().iter())
            .filter_map(|document| {
                let session = document.provider.analysis_session()?;
                let seen = Self {
                    document: document.id,
                    revision: session.revision(),
                    text: session.text(),
                };
                Some((session.backing_path()?, seen))
            })
            .collect()
    }
}

/// A file with the lines in which something was found.
#[derive(Clone, Debug)]
pub struct FoundFile {
    /// The path, as a document that shows the file names it.
    pub path: PathBuf,
    /// The path as it is listed, such as the one in the project. No other file of
    /// the same group has it.
    pub name: String,
    /// The row above the files that belong together; empty for none.
    pub group: String,
    /// What kind of file it is.
    pub kind: RowKind,
    /// The lines in their order, each once.
    pub lines: Vec<FoundLine>,
    /// The text that the lines are from, unless it was read from the disk.
    pub seen: Option<SeenText>,
    /// The folder of the project that a file of a dependency is opened for.
    pub workspace: Option<PathBuf>,
}

/// What became of a line since something was found in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// It is there, at another place perhaps.
    Kept,
    /// It has another text, without what was found.
    Changed,
    /// It was deleted. Its row is the one that follows its former place.
    Deleted,
}

impl Fate {
    fn mark(self) -> Option<RowMark> {
        let meaning = match self {
            Self::Kept => return None,
            Self::Changed => "changed",
            Self::Deleted => "deleted",
        };
        Some(RowMark {
            meaning,
            sign: "",
            tone: Tone::Muted,
        })
    }
}

/// A line of a list.
struct Line {
    /// The line in which something was found.
    found: FoundLine,
    /// The line as it is now.
    now: FoundLine,
    fate: Fate,
}

/// The text of the line `row`, without its line break.
fn line_of(text: &Rope, row: usize) -> String {
    let line = text.line(row, LineType::LF).to_string();
    line.trim_end_matches(['\n', '\r']).to_owned()
}

/// The one of `rows` that is the closest to `row` and passes the test.
fn nearest(rows: Range<usize>, row: usize, is_it: impl Fn(usize) -> bool) -> Option<usize> {
    let row = row.clamp(rows.start, rows.end.max(rows.start));
    let (mut above, mut below) = ((rows.start..row).rev(), row..rows.end);
    loop {
        let (next, last) = (below.next(), above.next());
        if next.is_none() && last.is_none() {
            return None;
        }
        if let Some(found) = next.into_iter().chain(last).find(|row| is_it(*row)) {
            return Some(found);
        }
    }
}

impl Line {
    fn new(found: FoundLine) -> Self {
        Self {
            now: found.clone(),
            found,
            fate: Fate::Kept,
        }
    }

    /// Takes over the line `row` of `text` as what this one became.
    fn read(&mut self, text: &Rope, row: usize) {
        let line = line_of(text, row);
        let marks = self.found.marks_in(&line);
        self.fate = if marks.is_empty() && !self.found.marks.is_empty() {
            Fate::Changed
        } else {
            Fate::Kept
        };
        let detail = self.found.detail.clone();
        self.now = FoundLine {
            detail,
            ..FoundLine::new(row, &line, marks)
        };
    }

    /// Follows the changes that led to `text`.
    fn follow(&mut self, changes: &MovedRows<'_>, text: &Rope) {
        let holds = |row: usize, line: &str| line_of(text, row).contains(line);
        if self.fate == Fate::Deleted {
            let place = changes.row(self.now.row);
            self.now.row = place.unwrap_or_else(|change| change.new.start);
            let is_back = |row| holds(row, &self.found.text);
            if let Some(row) = nearest(changes.changed().clone(), self.now.row, is_back) {
                self.read(text, row);
            }
            return;
        }
        let change = match changes.row(self.now.row) {
            Ok(row) => {
                self.now.row = row;
                return;
            }
            Err(change) => change,
        };
        let rows = change.new.clone();
        let level = rows.start + (self.now.row - change.old.start);
        let row = nearest(rows.clone(), level, |row| holds(row, &self.now.text))
            .or_else(|| {
                let is_found = |row| !self.found.marks_in(&line_of(text, row)).is_empty();
                nearest(rows.clone(), level, is_found)
            })
            .or_else(|| (!rows.is_empty()).then(|| level.min(rows.end - 1)));
        match row {
            Some(row) => self.read(text, row),
            None => (self.fate, self.now.row) = (Fate::Deleted, rows.start),
        }
    }

    /// Looks for the line in a text of its file that did not come from the one in
    /// which it was found.
    fn settle(&mut self, text: &Rope) {
        let rows = text.len_lines(LineType::LF);
        let (row, last) = (self.now.row, rows - 1);
        let near = row.saturating_sub(NEAR_ROWS).min(last)..(row + NEAR_ROWS).min(rows);
        let is_it = |row| line_of(text, row).contains(&self.found.text);
        match nearest(near, row, is_it) {
            Some(row) => self.read(text, row),
            None => (self.fate, self.now.row) = (Fate::Changed, row.min(last)),
        }
    }

    /// The place in the file, which has `rows` rows if that is known.
    fn point(&self, rows: Option<usize>) -> TextPoint {
        let last = rows.unwrap_or(usize::MAX) - 1;
        match self.fate {
            Fate::Deleted => TextPoint::new(self.now.row.min(last) + 1, 1),
            _ => self.now.point(),
        }
    }
}

/// A file of a list.
struct Listed {
    /// The id of its row, which stays when the file moves.
    id: String,
    path: PathBuf,
    name: String,
    group: String,
    kind: RowKind,
    lines: Vec<Line>,
    /// The text that the lines were followed to. There is none of a file that is
    /// not open.
    seen: Option<SeenText>,
    workspace: Option<PathBuf>,
}

impl Listed {
    fn new(file: FoundFile) -> Self {
        let id = if file.group.is_empty() {
            file.name.clone()
        } else {
            format!("{}/{}", file.group, file.name)
        };
        Self {
            id,
            path: file.path,
            name: file.name,
            group: file.group,
            kind: file.kind,
            lines: file.lines.into_iter().map(Line::new).collect(),
            seen: file.seen,
            workspace: file.workspace,
        }
    }

    /// Goes along with a file or folder that moved.
    fn moved(&mut self, source: &Path, destination: &Path) {
        let Some(path) = moved_path(&self.path, source, destination) else {
            return;
        };
        // The listed name leads there from a folder, such as that of the project.
        let depth = Path::new(&self.name).components().count();
        let folder = (self.path.ancestors().nth(depth))
            .filter(|folder| folder.join(&self.name) == self.path);
        if let Some(name) = folder.and_then(|folder| path.strip_prefix(folder).ok()) {
            self.name = name.display().to_string();
        }
        self.path = path;
    }

    /// Where the line at `index` is.
    fn point(&self, index: usize) -> TextPoint {
        let rows = self.seen.as_ref();
        self.lines[index].point(rows.map(|seen| seen.text.len_lines(LineType::LF)))
    }

    /// Follows the document that shows the file to its present text.
    fn follow(&mut self, now: &SeenText) {
        match self.seen.replace(now.clone()) {
            Some(before) if before.document == now.document => {
                if let Some(changes) = MovedRows::between(&before.text, &now.text) {
                    for line in &mut self.lines {
                        line.follow(&changes, &now.text);
                    }
                }
            }
            _ => (self.lines.iter_mut()).for_each(|line| line.settle(&now.text)),
        }
    }
}

/// The id of the row of a line in the file `file`. It stays when the line moves.
fn line_id(file: &str, line: &Line) -> String {
    format!("{file}:{}", line.found.row + 1)
}

/// How a place of a list is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// For a look. The keyboard stays where it is.
    Look,
    /// To work there.
    Open,
}

#[derive(Default)]
struct State {
    files: Vec<Listed>,
    /// The rows whose lines are hidden.
    closed: BTreeSet<String>,
    selected: Option<String>,
    /// The lines that the user took out of what is to happen to all. There are
    /// check boxes only in a list that has this.
    unchecked: Option<BTreeSet<String>>,
    /// The revision to which the lines followed each open document.
    followed: Vec<(DocumentId, u64)>,
    /// The place that was shown last in a file that was not open, until its text
    /// tells whether it is right.
    waiting: Option<(PathBuf, usize, TextPoint)>,
}

impl State {
    fn find(&self, id: &str) -> Option<(usize, usize)> {
        self.places()
            .find(|(file, line)| self.id_of(*file, *line) == id)
    }

    fn id_of(&self, file: usize, line: usize) -> String {
        let file = &self.files[file];
        line_id(&file.id, &file.lines[line])
    }

    /// Every line by the positions of its file and in it.
    fn places(&self) -> impl DoubleEndedIterator<Item = (usize, usize)> + '_ {
        (self.files.iter().enumerate())
            .flat_map(|(file, listed)| (0..listed.lines.len()).map(move |line| (file, line)))
    }

    /// Brings the lines up to date with the open documents.
    fn follow(&mut self, shell: &Shell) {
        if self.files.is_empty() {
            return;
        }
        let open: Vec<_> = (shell.documents().iter())
            .filter_map(|document| Some((document.id, document.provider.analysis_session()?)))
            .collect();
        let revisions: Vec<_> = (open.iter())
            .map(|(document, session)| (*document, session.revision()))
            .collect();
        if revisions == self.followed {
            return;
        }
        for ((document, session), known) in open.into_iter().zip(&revisions) {
            if self.followed.contains(known) {
                continue;
            }
            let Some(path) = session.backing_path() else {
                continue;
            };
            let mut now = None;
            for file in self.files.iter_mut().filter(|file| file.path == path) {
                file.follow(now.get_or_insert_with(|| SeenText {
                    document,
                    revision: known.1,
                    text: session.text(),
                }));
            }
        }
        let is_open = |id: DocumentId| revisions.iter().any(|(document, _)| *document == id);
        for file in &mut self.files {
            file.seen.take_if(|seen| !is_open(seen.document));
        }
        self.followed = revisions;
    }

    /// Goes to the line at `place` and selects its row.
    fn go(&mut self, place: (usize, usize), shown: Shown, shell: &mut Shell) {
        self.follow(shell);
        let (file, line) = (&self.files[place.0], place.1);
        let point = file.point(line);
        self.selected = Some(self.id_of(place.0, place.1));
        self.waiting = (file.seen.is_none()).then(|| (file.path.clone(), line, point));
        if let Some(workspace) = &file.workspace {
            shell.use_dependency_workspace(&file.path, workspace);
        }
        match shown {
            Shown::Look => crate::look_at_source(shell, &file.path, point),
            Shown::Open => {
                crate::open_search_match(shell, &file.path, point);
                shell.request_focus(FocusTarget::DocumentEditor);
            }
        }
    }

    /// Corrects the place that was shown in a file before its text was there.
    fn correct(&mut self, shell: &mut Shell) {
        let Some((path, line, shown)) = self.waiting.take() else {
            return;
        };
        let is_active = shell
            .active_document()
            .is_some_and(|document| document.backing_file() == Some(path.as_path()));
        if !is_active {
            return;
        }
        let file = self.files.iter().find(|file| file.path == path);
        let Some(file) = file.filter(|file| file.lines.len() > line) else {
            return;
        };
        if file.seen.is_none() {
            self.waiting = Some((path, line, shown));
            return;
        }
        let point = file.point(line);
        if point != shown {
            crate::reveal_source(shell, &path, point);
        }
    }

    fn check(&self, id: &str) -> Option<Staged> {
        let unchecked = self.unchecked.as_ref()?;
        Some(if unchecked.contains(id) {
            Staged::No
        } else {
            Staged::Yes
        })
    }

    /// The row of a file with the rows of its lines.
    fn file_row(&self, file: &Listed) -> TreeNode {
        let id = file.id.clone();
        let lines: Vec<_> = (file.lines.iter())
            .map(|line| {
                let id = line_id(&id, line);
                let (label, marks) = line.now.shown();
                TreeNode {
                    code: Some(CodeLine {
                        number: line.now.row + 1,
                        marks,
                        ..CodeLine::default()
                    }),
                    detail: line.now.detail.clone(),
                    mark: line.fate.mark(),
                    check: self.check(&id),
                    ..TreeNode::leaf(id, label)
                }
            })
            .collect();
        let check = (lines.iter())
            .filter_map(|line| line.check)
            .reduce(|all, one| if all == one { all } else { Staged::Partly });
        let path = Path::new(&file.name);
        let name = path.file_name().unwrap_or(path.as_os_str());
        let folder = path.parent().map(Path::to_string_lossy).unwrap_or_default();
        let count = lines.len();
        let detail = if folder.is_empty() {
            count.to_string()
        } else {
            format!("{folder} · {count}")
        };
        let is_open = !self.closed.contains(&id);
        TreeNode {
            check,
            title: Some(file.name.clone()),
            detail: Some(detail),
            ..TreeNode::folder(id, name.to_string_lossy(), is_open, lines).of_kind(file.kind)
        }
    }

    fn rows(&self) -> Vec<TreeNode> {
        let mut rows: Vec<TreeNode> = Vec::new();
        for file in &self.files {
            let row = self.file_row(file);
            if file.group.is_empty() {
                rows.push(row);
                continue;
            }
            match rows.last_mut() {
                Some(group) if group.id == file.group => group.children.push(row),
                _ => {
                    let (id, is_open) = (file.group.clone(), !self.closed.contains(&file.group));
                    rows.push(TreeNode::folder(id.clone(), id, is_open, vec![row]));
                }
            }
        }
        rows
    }

    /// The line after the selected one, or before it, from the other end behind
    /// the last. Lines that were deleted are left out.
    fn neighbour(&self, forward: bool) -> Option<(usize, usize)> {
        let is_there =
            |(file, line): &(usize, usize)| self.files[*file].lines[*line].fate != Fate::Deleted;
        let places: Vec<_> = self.places().filter(is_there).collect();
        let selected = self.selected.as_ref().and_then(|id| {
            let file = || {
                let file = self.files.iter().position(|file| file.id == *id)?;
                // Between the lines of the file before and its first one.
                Some((file, 0, true))
            };
            (self.find(id).map(|(file, line)| (file, line, false))).or_else(file)
        });
        let next = selected.and_then(|(file, line, is_file)| {
            if forward {
                (places.iter()).find(|place| **place > (file, line) || (is_file && place.0 == file))
            } else {
                (places.iter()).rfind(|place| **place < (file, line))
            }
        });
        let ends = if forward {
            places.first()
        } else {
            places.last()
        };
        next.or(ends).copied()
    }
}

/// A list of found lines. Clones share it.
#[derive(Clone)]
pub struct FoundList {
    state: Rc<RefCell<State>>,
    lists: Rc<FoundLists>,
}

impl FoundList {
    /// Lists `files` in place of what was listed. A row that is there again stays
    /// selected, and closed if it was. The lines have no check boxes.
    pub fn show(&self, files: Vec<FoundFile>, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        state.files = files.into_iter().map(Listed::new).collect();
        state.unchecked = None;
        state.waiting = None;
        state.followed.clear();
        state.follow(shell);
        let selected = state
            .selected
            .take()
            .filter(|id| state.find(id).is_some() || state.files.iter().any(|file| file.id == *id));
        state.selected = selected;
        if !state.files.is_empty() {
            *self.lists.latest.borrow_mut() = Rc::downgrade(&self.state);
        }
    }

    /// Lists `files` among the ones that are listed, which are in the order of
    /// their groups and paths.
    pub fn add(&self, files: Vec<FoundFile>, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        state.files.extend(files.into_iter().map(Listed::new));
        state
            .files
            .sort_by(|a, b| (&a.group, &a.path).cmp(&(&b.group, &b.path)));
        state.followed.clear();
        state.follow(shell);
        if !state.files.is_empty() {
            *self.lists.latest.borrow_mut() = Rc::downgrade(&self.state);
        }
    }

    /// Gives every line a check box. It is on except in the rows `unchecked`.
    pub fn show_checks(&self, unchecked: BTreeSet<String>) {
        self.state.borrow_mut().unchecked = Some(unchecked);
    }

    /// The rows of the lines that the user unchecked.
    pub fn unchecked(&self) -> BTreeSet<String> {
        self.state.borrow().unchecked.clone().unwrap_or_default()
    }

    /// The lines that the user unchecked, by the path of the file and the number
    /// that they had when they were found, counted from 0.
    pub fn unchecked_lines(&self) -> HashSet<(PathBuf, usize)> {
        let state = self.state.borrow();
        let Some(unchecked) = &state.unchecked else {
            return HashSet::new();
        };
        (state.places())
            .filter(|(file, line)| unchecked.contains(&state.id_of(*file, *line)))
            .map(|(file, line)| {
                let file = &state.files[file];
                (file.path.clone(), file.lines[line].found.row)
            })
            .collect()
    }

    /// Whether a line is left that the user did not uncheck.
    pub fn has_checked(&self) -> bool {
        let state = self.state.borrow();
        let unchecked = state.unchecked.as_ref();
        state.places().any(|(file, line)| {
            unchecked.is_none_or(|unchecked| !unchecked.contains(&state.id_of(file, line)))
        })
    }

    /// Turns the checked lines of the files that pass the test into what they are
    /// after the replacement. The other lines go away, and the check boxes.
    pub fn replace(&self, is_replaced: impl Fn(&Path) -> bool, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let unchecked = state.unchecked.take().unwrap_or_default();
        state.files.retain(|file| is_replaced(&file.path));
        for file in &mut state.files {
            file.lines
                .retain(|line| !unchecked.contains(&line_id(&file.id, line)));
            for line in &mut file.lines {
                line.now = FoundLine {
                    row: line.now.row,
                    ..line.found.replaced()
                };
                // Its row keeps the id.
                line.found = FoundLine {
                    row: line.found.row,
                    ..line.now.clone()
                };
                line.fate = Fate::Kept;
            }
            file.seen = None;
        }
        state.files.retain(|file| !file.lines.is_empty());
        state.followed.clear();
        state.follow(shell);
    }

    /// Selects the row of the line of `path` that is at `row` now, if there is one.
    pub fn select_line(&self, path: &Path, row: usize) {
        let mut state = self.state.borrow_mut();
        let place = state.places().find(|(file, line)| {
            let file = &state.files[*file];
            file.path == path && file.lines[*line].now.row == row
        });
        if let Some((file, line)) = place {
            state.selected = Some(state.id_of(file, line));
        }
    }

    /// How many files and lines are listed.
    pub fn counts(&self) -> (usize, usize) {
        let state = self.state.borrow();
        (state.files.len(), state.places().count())
    }

    /// The rows of the list: files with their lines.
    pub fn rows(&self) -> Vec<TreeNode> {
        self.state.borrow().rows()
    }

    /// The id of the selected row.
    pub fn selected(&self) -> Option<String> {
        self.state.borrow().selected.clone()
    }

    /// Does what an event of the rows asks for: shows a place, opens it, or opens
    /// and closes the rows of a file.
    pub fn handle(&self, event: &ViewEvent, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let (id, shown) = match event {
            ViewEvent::TreeSelect(id) | ViewEvent::TreePreview(id) => (id, Shown::Look),
            ViewEvent::TreeActivate(id) => (id, Shown::Open),
            ViewEvent::TreeToggle(id) => {
                if !state.closed.remove(id) {
                    state.closed.insert(id.clone());
                }
                state.selected = Some(id.clone());
                return;
            }
            ViewEvent::TreeCheck(id) => {
                toggle_check(&mut state, id);
                return;
            }
            _ => return,
        };
        *self.lists.latest.borrow_mut() = Rc::downgrade(&self.state);
        match state.find(id) {
            Some(place) => state.go(place, shown, shell),
            None => state.selected = Some(id.clone()),
        }
    }
}

/// Turns the check box of a line, or of all lines of a file. Those are on
/// afterwards unless they all were.
fn toggle_check(state: &mut State, id: &str) {
    let rows = state.rows();
    let of_file = rows.iter().find(|file| file.id == id);
    let lines: Vec<String> = match of_file {
        Some(file) => (file.children.iter()).map(|line| line.id.clone()).collect(),
        None => vec![id.to_owned()],
    };
    let Some(unchecked) = state.unchecked.as_mut() else {
        return;
    };
    if lines.iter().any(|line| unchecked.contains(line)) {
        unchecked.retain(|line| !lines.contains(line));
    } else {
        unchecked.extend(lines);
    }
}

/// The lists of found lines, and the one that was used last.
#[derive(Default)]
pub struct FoundLists {
    lists: RefCell<Vec<Weak<RefCell<State>>>>,
    latest: RefCell<Weak<RefCell<State>>>,
    /// The place that the user goes to without a list.
    jump: RefCell<State>,
}

impl FoundLists {
    /// A new list without rows.
    pub fn list(self: &Rc<Self>) -> FoundList {
        let state = Rc::default();
        self.lists.borrow_mut().push(Rc::downgrade(&state));
        FoundList {
            state,
            lists: Rc::clone(self),
        }
    }

    /// Goes to the first line of `file`, wherever it is now.
    pub fn jump(&self, file: FoundFile, shell: &mut Shell) {
        let mut state = self.jump.borrow_mut();
        *state = State {
            files: vec![Listed::new(file)],
            ..State::default()
        };
        let first = state.places().next();
        if let Some(place) = first {
            state.go(place, Shown::Open, shell);
        }
    }

    /// Shows the place after the one that is selected in the latest list, or the
    /// one before it.
    fn step(&self, forward: bool, shell: &mut Shell) -> Result<(), CommandError> {
        let latest = self.latest.borrow().upgrade();
        let Some(latest) = latest else {
            return Err(CommandError::failed(NO_RESULTS));
        };
        let mut state = latest.borrow_mut();
        state.follow(shell);
        let place = state.neighbour(forward);
        let (file, line) = place.ok_or_else(|| CommandError::failed(NO_RESULTS))?;
        let (id, group) = (
            state.files[file].id.clone(),
            state.files[file].group.clone(),
        );
        state
            .closed
            .retain(|closed| *closed != id && *closed != group);
        state.go((file, line), Shown::Look, shell);
        let before = state.places().take_while(|place| *place != (file, line));
        let (number, count) = (before.count() + 1, state.places().count());
        shell.set_status(format!("Result {number} of {count}"));
        Ok(())
    }

    fn can_step(&self) -> Result<(), String> {
        let latest = self.latest.borrow().upgrade();
        let has_lines = latest.is_some_and(|latest| latest.borrow().places().next().is_some());
        has_lines.then_some(()).ok_or_else(|| NO_RESULTS.to_owned())
    }
}

const NO_RESULTS: &str = "Search for a text or for the uses of a name first";

impl DocumentObserver for FoundLists {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        self.lists
            .borrow_mut()
            .retain(|list| list.strong_count() > 0);
        let update = |state: &RefCell<State>, shell: &mut Shell| {
            let mut state = state.borrow_mut();
            state.follow(shell);
            state.correct(shell);
        };
        for list in self.lists.borrow().iter().filter_map(Weak::upgrade) {
            update(&list, cx.shell);
        }
        update(&self.jump, cx.shell);
    }

    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        let lists = self.lists.borrow();
        for list in lists.iter().filter_map(Weak::upgrade) {
            let mut state = list.borrow_mut();
            for file in &mut state.files {
                file.moved(source, destination);
            }
        }
    }
}

/// Provides the lists, and adds the commands that walk through the latest one to
/// the Go menu.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let lists = Rc::new(FoundLists::default());
    cx.observe_documents(lists.clone());
    for (id, title, key, forward, order) in [
        (
            COMMAND_NEXT_RESULT,
            "Next Result",
            "ctrl-alt-down",
            true,
            305,
        ),
        (
            COMMAND_PREVIOUS_RESULT,
            "Previous Result",
            "ctrl-alt-up",
            false,
            306,
        ),
    ] {
        let command = CommandId::literal(id);
        let (steps, available) = (Rc::clone(&lists), Rc::clone(&lists));
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                steps.step(forward, cx.shell)
            })
            .available_when(move |_, _, _| available.can_step()),
        )?;
        cx.command_keywords(&command, &["match", "usage", "reference", "search"])?;
        cx.key_binding(key, command.clone(), None)?;
        let item = id.trim_start_matches("editor.");
        let go = MenuId::literal(crate::MENU_GO);
        cx.menu_item(go, item, title, command, None, order)?;
    }
    cx.provide(lists)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(range: Range<usize>) -> CodeMark {
        CodeMark {
            range,
            replacement: None,
        }
    }

    /// The lines of `text` that have `word`, as a list has them.
    fn lines(text: &str, word: &str) -> Vec<Line> {
        (text.lines().enumerate())
            .filter_map(|(row, line)| {
                let marks: Vec<_> = (line.match_indices(word))
                    .map(|(start, _)| mark(start..start + word.len()))
                    .collect();
                (!marks.is_empty()).then(|| Line::new(FoundLine::new(row, line, marks)))
            })
            .collect()
    }

    /// The lines after `texts` replaced each other: number, text and fate.
    fn through(texts: &[&str], word: &str) -> Vec<(usize, String, Fate)> {
        let mut lines = lines(texts[0], word);
        for pair in texts.windows(2) {
            let (old, new) = (Rope::from_str(pair[0]), Rope::from_str(pair[1]));
            let changes = MovedRows::between(&old, &new).unwrap();
            lines
                .iter_mut()
                .for_each(|line| line.follow(&changes, &new));
        }
        (lines.into_iter())
            .map(|line| (line.now.row + 1, line.now.text, line.fate))
            .collect()
    }

    const TEXT: &str = "fn greet() {}\n\nfn main() {\n    greet();\n    greeting();\n}\n";

    #[test]
    fn a_line_keeps_the_part_around_what_was_found() {
        let line = FoundLine::new(4, "    let a = 1;", vec![mark(8..9)]);
        assert_eq!(
            (line.text(), line.point()),
            ("let a = 1;", TextPoint::new(5, 9))
        );
        assert_eq!(line.marks(), [mark(4..5)]);

        let long = format!("{}\u{e9}needle{}", "x".repeat(500), "y".repeat(500));
        let line = FoundLine::new(0, &long, vec![mark(502..508)]);
        let (shown, marks) = line.shown();
        assert!(shown.starts_with("…x") && shown.ends_with("y…"));
        assert_eq!(&shown[marks[0].range.clone()], "needle");
        assert_eq!(line.point(), TextPoint::new(1, 502));
        assert_eq!(line.text().chars().count(), LINE_CHARACTERS);
    }

    #[test]
    fn lines_follow_edits_above_and_in_them() {
        let above = TEXT.replace("fn main", "/// Runs.\nfn main");
        let within = above.replace("    greet();", "    if yes { greet() }");
        let kept = |row, text: &str| (row, text.to_owned(), Fate::Kept);
        assert_eq!(
            through(&[TEXT, &above, &within], "greet()"),
            [kept(1, "fn greet() {}"), kept(5, "if yes { greet() }")]
        );
        // The line went elsewhere among others that changed.
        let swapped = TEXT.replace(
            "    greet();\n    greeting();",
            "    hello();\n    greet();",
        );
        assert_eq!(
            through(&[TEXT, &swapped], "greet()")[1],
            kept(5, "greet();")
        );
    }

    #[test]
    fn lines_tell_that_what_was_found_is_gone_until_it_is_back() {
        let renamed = TEXT.replace("    greet();", "    greet_all();");
        let changed = through(&[TEXT, &renamed], "greet");
        assert_eq!(changed[1], (4, "greet_all();".into(), Fate::Changed));
        assert_eq!(through(&[TEXT, &renamed, TEXT], "greet")[1].2, Fate::Kept);

        let deleted = TEXT.replace("    greet();\n", "");
        let more = format!("\n{deleted}");
        assert_eq!(
            through(&[TEXT, &deleted, &more], "greet()")[1],
            (5, "greet();".into(), Fate::Deleted)
        );
        let back = through(&[TEXT, &deleted, &more, &format!("\n{TEXT}")], "greet()");
        assert_eq!(back[1], (5, "greet();".into(), Fate::Kept));
    }

    #[test]
    fn a_listed_file_keeps_its_row_when_it_moves() {
        let mut file = Listed::new(FoundFile {
            path: "/home/app/src/parser/tree.rs".into(),
            name: "src/parser/tree.rs".into(),
            group: "app".into(),
            kind: RowKind::File,
            lines: Vec::new(),
            seen: None,
            workspace: None,
        });
        file.moved(
            "/home/app/src/parser".as_ref(),
            "/home/app/src/syntax".as_ref(),
        );
        assert_eq!(file.id, "app/src/parser/tree.rs");
        assert_eq!(file.name, "src/syntax/tree.rs");
        assert_eq!(file.path, Path::new("/home/app/src/syntax/tree.rs"));
    }

    #[test]
    fn lines_are_found_in_another_text_of_their_file() {
        let mut lines = lines(TEXT, "greet()");
        let other = Rope::from_str(&format!(
            "// One\n// Two\n{}",
            TEXT.replace("fn greet", "fn g")
        ));
        lines.iter_mut().for_each(|line| line.settle(&other));
        assert_eq!((lines[1].now.row, lines[1].fate), (5, Fate::Kept));
        assert_eq!(lines[0].fate, Fate::Changed);
        lines.iter_mut().for_each(|line| line.settle(&Rope::new()));
        assert_eq!((lines[1].now.row, lines[1].fate), (0, Fate::Changed));
    }
}
