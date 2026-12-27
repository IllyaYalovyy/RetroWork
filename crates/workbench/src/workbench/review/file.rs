//! One file of a review: its changes, where its lines stand, and the read-only
//! editor of its old text.

use std::{cell::RefCell, sync::Arc};

use gpui::component::input::{EditorState, TabSize};
use retrowork_platform::{
    SourceStyle,
    changes::{
        Block, CONTEXT_LINES, ChangeLayout, Conflict, Edit, Head, HiddenSet, LineChange, MovedLine,
        Sides, Staged, Whitespace, WordChanges, combine, compare_merged, edited_words,
        editor_lines, edits, heads, line_after, line_changes, staged, word_changes,
    },
    document_session::DocumentSession,
    review::{Boxes, FileChange, FileUses, MovedCode, MovedPart, ReviewFile, TriedChange},
};

use super::{
    dressing::{Dressing, Look},
    old_lines::OldSource,
    *,
};

/// Hidden lines are opened all at once up to this many, and in steps of
/// [`OPEN_STEP`] beyond.
pub(super) const OPEN_AT_ONCE: usize = 60;
pub(super) const OPEN_STEP: usize = 20;

/// How strong the colour is behind a name whose uses the user looks at.
const NAME_OPACITY: f32 = 0.4;

/// A change of a review: the position of its file and its own in there.
pub(super) type ChangeId = (usize, usize);

/// Which texts of a file are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Panes {
    /// The old text on the left of the working text.
    Both,
    /// The working text. Its old lines, if it has any, are painted between.
    Working,
    /// The old text of a file that is gone.
    Old,
    /// None. A message says why.
    #[default]
    Message,
}

impl Panes {
    fn of(file: &ReviewFile, sides: Sides) -> Self {
        match (&file.problem, &file.base, &file.working) {
            (Some(_), ..) | (None, None, None) => Self::Message,
            (None, Some(_), None) => Self::Old,
            (None, Some(_), Some(_)) if sides == Sides::Split => Self::Both,
            (None, _, Some(_)) => Self::Working,
        }
    }
}

/// A place in the working text that a merge could not decide.
pub(super) struct Undecided {
    /// The position of its change.
    pub(super) change: usize,
    pub(super) conflict: Conflict,
    /// What both sides make of the place together, unless they changed the same
    /// words.
    pub(super) combined: Option<String>,
}

/// The words that differ, in bytes.
#[derive(Default)]
struct Words {
    /// Those of ordinary changes.
    changed: WordChanges,
    /// Those that each side of a conflict changed.
    sides: [WordChanges; 2],
}

/// What a layout was made from.
struct Made {
    file: Arc<ReviewFile>,
    /// The revision of the open document, if its text was used.
    revision: Option<u64>,
    sides: Sides,
}

/// What the workbench keeps of a file while the review is open.
#[derive(Default)]
pub(super) struct FileView {
    /// Whether only the header is shown.
    pub(super) collapsed: bool,
    /// Whether the user reviewed all of the file.
    reviewed: bool,
    /// How much of what changed in the file is checked.
    pub(super) state: Staged,
    /// Whether the file's document was asked for.
    pub(super) asked: bool,
    /// The document, while it is open.
    pub(super) document: Option<DocumentId>,
    /// How far the texts are scrolled sideways.
    pub(super) sideways: Pixels,
    pub(super) panes: Panes,
    /// The text that the working one is compared with. At each conflict it has
    /// an empty line and then what both sides started from.
    pub(super) base: Arc<str>,
    /// What is left to decide of a merge, in order.
    pub(super) undecided: Vec<Undecided>,
    pub(super) layout: ChangeLayout,
    /// Whether something changed that the rows of the layout do not have yet.
    outdated: bool,
    /// How much of each change is checked.
    pub(super) checks: Vec<Staged>,
    /// The edit that each change makes, if a few words can tell it.
    edits: Vec<Option<Edit>>,
    /// The changes that may be hidden because they repeat another one, with
    /// that one.
    repeats: BTreeMap<usize, ChangeId>,
    /// The hidden changes that each of the visible ones stands for.
    pub(super) stands_for: BTreeMap<usize, Vec<ChangeId>>,
    /// What the user asked to see beside the changes, in the working text.
    pub(super) uses: Option<FileUses>,
    /// The name that is used, where it is in its lines, in bytes.
    names: Vec<Range<usize>>,
    /// The changed lines that were measured, as runs of lines that the tests
    /// ran or did not run.
    pub(super) measured: Vec<(Range<usize>, bool)>,
    /// What the tests say without each change, or nothing if none was tried.
    pub(super) tried: Vec<Option<TriedChange>>,
    /// The code that is in another place, too, by the text on disk.
    moved: MovedCode,
    /// The same by the text that is shown, with its lines in the old text and
    /// in the working one as runs.
    pub(super) moved_now: MovedCode,
    moved_lines: [Vec<Range<usize>>; 2],
    /// The working text that the layout is for.
    pub(super) text: Arc<str>,
    pub(super) old: Option<OldText>,
    /// The old text, while it is painted between the lines of the working one.
    pub(super) painted: Option<Rc<OldSource>>,
    hidden: HiddenSet,
    /// What the code after each run of hidden lines is in, by the working line after
    /// the run. This is found when the run is drawn.
    heads: RefCell<HashMap<usize, Rc<[SharedString]>>>,
    /// What is hidden again once the user leaves the uses.
    before_uses: Option<HiddenSet>,
    made: Option<Made>,
    words: Option<Words>,
}

impl FileView {
    /// A view that hides the far unchanged lines, unless they are to be shown.
    pub(super) fn new(unchanged: bool) -> Self {
        let mut view = Self::default();
        view.set_unchanged(unchanged);
        view
    }

    /// Notes which document the file has. One that was closed is asked for
    /// again when it is needed.
    pub(super) fn set_document(&mut self, document: Option<DocumentId>) {
        if self.document.is_some() && document.is_none() {
            self.asked = false;
        }
        self.document = document;
    }

    /// The file as of the last layout.
    pub(super) fn file(&self) -> Option<&Arc<ReviewFile>> {
        Some(&self.made.as_ref()?.file)
    }

    /// Finds the changes again when a text or the way to show them changed,
    /// and returns whether that was so. `session` has the working text while
    /// the file is open. [`lay_out`](Self::lay_out) places the lines then.
    pub(super) fn update(
        &mut self,
        file: &Arc<ReviewFile>,
        session: Option<&DocumentSession>,
        sides: Sides,
        boxes: Boxes,
    ) -> bool {
        let revision = session.map(DocumentSession::revision);
        let mut is_new_base = false;
        if let Some(made) = &mut self.made {
            if made.file == *file && made.revision == revision && made.sides == sides {
                made.file = Arc::clone(file);
                return false;
            }
            is_new_base = made.file.base != file.base;
        }
        self.panes = Panes::of(file, sides);
        self.text = match session {
            Some(session) => session.text().to_string().into(),
            None => file.working.clone().unwrap_or_default(),
        };
        let changes = self.compare(file, session.is_some(), is_new_base);
        let base = &*self.base;
        self.edits = match self.panes {
            Panes::Both | Panes::Working => edits(base, &self.text, &changes),
            Panes::Old | Panes::Message => Vec::new(),
        };
        for undecided in &self.undecided {
            self.edits[undecided.change] = None;
        }
        self.checks = match &file.checked {
            _ if boxes == Boxes::None || self.panes == Panes::Old => Vec::new(),
            // Such a file is decided as a whole.
            _ if file.merged.is_some() => Vec::new(),
            Some(checked) if **checked == *self.text => vec![Staged::Yes; changes.len()],
            checked if checked.as_deref().unwrap_or_default() == base => {
                vec![Staged::No; changes.len()]
            }
            checked => {
                let checked = checked.as_deref().unwrap_or_default();
                let whitespace = file.whitespace;
                let (done, left) = (
                    whitespace.line_changes(base, checked),
                    whitespace.line_changes(checked, &self.text),
                );
                (changes.iter())
                    .map(|change| staged(change, &done, &left))
                    .collect()
            }
        };
        self.measured = match self.panes {
            Panes::Both | Panes::Working => file.measured_changes(&self.text, &changes),
            Panes::Old | Panes::Message => Vec::new(),
        };
        self.tried = match self.panes {
            Panes::Both | Panes::Working if file.tried.is_some() => {
                file.tried_changes(&self.text, &changes)
            }
            _ => Vec::new(),
        };
        let alike = self.checks.windows(2).all(|pair| pair[0] == pair[1]);
        self.state = match self.checks.first() {
            Some(_) if !alike => Staged::Partly,
            Some(Staged::Yes) if file.working.as_ref() != Some(&self.text) => Staged::Yes,
            // The editor has something else than what was resolved.
            None if file.merged.is_some()
                && file.state == Staged::Yes
                && (file.checked.as_ref()).is_some_and(|checked| *checked != self.text) =>
            {
                Staged::Partly
            }
            // A new name, for example, is not among the changes of the text.
            Some(Staged::Yes) | None => file.state,
            Some(first) => *first,
        };
        self.layout.changes = changes;
        self.uses = match self.panes {
            Panes::Both | Panes::Working => {
                (file.uses.as_ref()).map(|uses| uses.in_text(&self.text))
            }
            Panes::Old | Panes::Message => None,
        };
        self.names = self.uses.as_ref().map_or_else(Vec::new, names);
        self.outdated = true;
        let before = self.made.replace(Made {
            file: file.clone(),
            revision,
            sides,
        });
        self.follow_moved();
        // What was reviewed is out of the way until something in it is new.
        let reviewed = boxes == Boxes::Review && self.state == Staged::Yes;
        if self.reviewed != reviewed {
            self.reviewed = reviewed;
            self.collapsed = reviewed;
        }
        if before.is_none_or(|before| before.file.uses != file.uses) {
            self.collapsed = reviewed && self.uses.is_none();
            if let Some(hidden) = self.before_uses.take() {
                self.hidden = hidden;
            }
            self.before_uses = self.uses.as_ref().map(|_| self.hidden.clone());
        }
        true
    }

    /// Finds what changed between the text that `file` is compared with and the
    /// working one, which is the text on disk unless the file `is_open`. Hidden
    /// lines of the old text stay hidden, unless this `is_new_base`.
    fn compare(&mut self, file: &ReviewFile, is_open: bool, is_new_base: bool) -> Vec<LineChange> {
        let mut base = file.base.clone().unwrap_or_default();
        let mut undecided = Vec::new();
        let changes = match (self.panes, &file.merged) {
            (Panes::Message, _) => Vec::new(),
            (Panes::Old, _) => line_changes("", &base),
            (_, Some(merged)) => {
                let merged = compare_merged(&base, merged.before.as_deref(), &self.text);
                if !merged.conflicts.is_empty() {
                    base = merged.old.into();
                    undecided = merged.conflicts;
                }
                merged.changes
            }
            _ if !is_open => file.changes.to_vec(),
            _ => file.changes_to(&self.text),
        };
        if is_new_base {
            self.hide(HiddenSet::default());
        } else if self.made.is_some() && *base != *self.base {
            let moves = line_changes(&self.base, &base);
            for hidden in self.before_uses.iter_mut().chain([&mut self.hidden]) {
                hidden.follow(&moves);
            }
        }
        let lines = |text: &str, lines: &Range<usize>| -> String {
            let lines = text
                .split_inclusive('\n')
                .skip(lines.start)
                .take(lines.len());
            lines.collect()
        };
        self.undecided = (undecided.into_iter())
            .map(|(change, conflict)| {
                let before = origin(&changes[change]);
                let [ours, theirs] =
                    [&conflict.ours, &conflict.theirs].map(|side| lines(&self.text, side));
                Undecided {
                    change,
                    combined: combine(&lines(&base, &before), &ours, &theirs),
                    conflict,
                }
            })
            .collect();
        self.base = base;
        changes
    }

    /// The conflict that is the change with this position, if it is one.
    pub(super) fn undecided(&self, change: usize) -> Option<&Undecided> {
        self.undecided
            .iter()
            .find(|undecided| undecided.change == change)
    }

    /// Takes the code that is in another place, too, by the text on disk.
    pub(super) fn set_moved(&mut self, moved: MovedCode) {
        self.moved = moved;
        self.follow_moved();
    }

    /// Finds the code that moved in the text that is shown.
    fn follow_moved(&mut self) {
        let working = self.file().and_then(|file| file.working.clone());
        let edits = match working {
            Some(working) if !self.moved.came.is_empty() && working != self.text => {
                line_changes(&working, &self.text)
            }
            _ => Vec::new(),
        };
        self.moved_now = self.moved.after(&edits);
        self.moved_lines = [&self.moved_now.gone, &self.moved_now.came].map(|parts| runs(parts));
        self.words = None;
    }

    /// Where a line of the text on disk is in the one that is shown, unless the
    /// user deleted it there.
    pub(super) fn line_now(&self, line: usize) -> Option<usize> {
        match self.file().and_then(|file| file.working.as_ref()) {
            Some(working) if *working != self.text => {
                line_after(&line_changes(working, &self.text), line)
            }
            _ => Some(line),
        }
    }

    /// The code that moved, each part with the rows that it is on and whether
    /// it came from its other place. Hidden code is left out.
    pub(super) fn moved_parts(&self) -> impl Iterator<Item = (&MovedPart, Range<usize>, bool)> {
        let MovedCode { gone, came } = &self.moved_now;
        (gone.iter().map(|part| (part, false)))
            .chain(came.iter().map(|part| (part, true)))
            .filter_map(move |(part, came)| {
                let (first, last) = (part.lines.first()?, part.lines.last()?);
                let rows = self.moved_row(first, came)?..self.moved_row(last, came)? + 1;
                Some((part, rows, came))
            })
    }

    /// The row of a line that `came` from another place or went to one, unless
    /// it is hidden.
    pub(super) fn moved_row(&self, moved: &MovedLine, came: bool) -> Option<usize> {
        let (row, hidden) = if came {
            self.layout.row_of_new(moved.line)
        } else {
            self.row_of_old(moved.line)
        };
        (!hidden).then_some(row)
    }

    /// The code at `line` of the text that is shown that is in another place,
    /// too: which part it is, which line of that, and whether it came from
    /// there. A change that took code away has the `old` line there, or else
    /// its first one that moved.
    pub(super) fn moved_at(
        &self,
        line: usize,
        old: Option<usize>,
    ) -> Option<(&MovedPart, usize, bool)> {
        fn find(parts: &[MovedPart], lines: Range<usize>) -> Option<(&MovedPart, usize)> {
            parts.iter().find_map(|part| {
                let mut moved = part.lines.iter();
                let nth = moved.position(|moved| lines.contains(&moved.line))?;
                Some((part, nth))
            })
        }
        let MovedCode { gone, came } = &self.moved_now;
        if self.panes != Panes::Old
            && let Some((part, nth)) = find(came, line..line + 1)
        {
            return Some((part, nth, true));
        }
        let lines = match old {
            _ if self.panes == Panes::Old => line..line + 1,
            Some(old) => old..old + 1,
            None => (self.layout.changes[self.layout.change_at_new(line)?].old).clone(),
        };
        find(gone, lines).map(|(part, nth)| (part, nth, false))
    }

    /// The old and the working lines of a change as runs, with the colour behind
    /// each. Code that is in another place, too, has a colour of its own, and so
    /// has each side of a conflict.
    pub(super) fn side_runs(&self, change: usize, colors: &Colors) -> [Vec<ColoredRange>; 2] {
        let LineChange { old, new } = &self.layout.changes[change];
        if let Some(undecided) = self.undecided(change) {
            let conflict = conflict_runs(&undecided.conflict, colors);
            return [vec![(old.clone(), colors.blank)], conflict];
        }
        let [gone, came] = &self.moved_lines;
        let runs = |lines, moved: &[Range<usize>], side: SideColors| {
            let color = |moved| if moved { side.moved } else { side.line };
            let runs = split(lines, moved).into_iter();
            runs.map(|(lines, moved)| (lines, color(moved))).collect()
        };
        match self.panes {
            // The only text of a deleted file is laid out as the new one.
            Panes::Old => [runs(new, gone, colors.removed), Vec::new()],
            _ => [
                runs(old, gone, colors.removed),
                runs(new, came, colors.added),
            ],
        }
    }

    fn hide(&mut self, lines: HiddenSet) {
        if self.before_uses.is_some() {
            self.before_uses = Some(lines.clone());
        }
        self.hidden = lines;
    }

    /// The lines of the change at `line` of the working text, or that line if
    /// there is none that is shown.
    pub(super) fn stop_at(&self, line: usize) -> Range<usize> {
        let at = self.layout.change_at_new(line);
        match self.shown_changes().find(|shown| Some(*shown) == at) {
            Some(change) => self.layout.changes[change].new.clone(),
            None => line..line + 1,
        }
    }

    /// The places that the user goes through, as lines of the working text: the
    /// changes that are not hidden, and the uses in between.
    pub(super) fn stops(&self) -> Vec<Range<usize>> {
        let changes = self
            .shown_changes()
            .map(|change| &self.layout.changes[change].new);
        let uses = self.uses.iter().flat_map(|uses| &uses.lines);
        let mut stops: Vec<_> = (changes.cloned())
            .chain(uses.map(|line| self.stop_at(*line)))
            .collect();
        stops.sort_by_key(|stop| (stop.start, stop.end));
        stops.dedup();
        stops
    }

    /// The edits that others may repeat, each with the position of its change
    /// and whether that is checked. A change that is partly checked needs a
    /// look of its own.
    pub(super) fn whole_edits(&self) -> impl Iterator<Item = (usize, &Edit, bool)> {
        (self.edits.iter().enumerate()).filter_map(|(change, edit)| match self.checks.get(change) {
            Some(Staged::Partly) => None,
            check => Some((change, edit.as_ref()?, check == Some(&Staged::Yes))),
        })
    }

    /// Lets the next layout hide the changes that repeat another one.
    pub(super) fn set_repeats(&mut self, repeats: BTreeMap<usize, ChangeId>) {
        self.outdated |= !self.repeats.keys().eq(repeats.keys());
        self.repeats = repeats;
    }

    /// Places the lines on rows again after something changed, and returns
    /// whether that was so.
    pub(super) fn lay_out(&mut self) -> bool {
        if !std::mem::take(&mut self.outdated) {
            return false;
        }
        self.heads.take();
        let (old, new) = match self.panes {
            Panes::Old => ("", &*self.base),
            _ => (&*self.base, &*self.text),
        };
        let sides = match self.panes {
            Panes::Both => Sides::Split,
            _ => Sides::Unified,
        };
        if let Some(uses) = &self.uses {
            let near = |line: &usize| line.saturating_sub(CONTEXT_LINES)..line + CONTEXT_LINES + 1;
            let around = uses.around.iter().map(|line| *line..line + 1);
            for lines in uses.lines.iter().map(near).chain(around) {
                self.hidden.show(self.layout.old_lines(&lines));
            }
        }
        self.layout = ChangeLayout::new(
            std::mem::take(&mut self.layout.changes),
            |change| self.repeats.contains_key(&change),
            (editor_lines(old), editor_lines(new)),
            &mut self.hidden,
            sides,
        );
        true
    }

    /// The changes that are hidden, each with the one that stands for it.
    pub(super) fn hidden_changes(&self) -> impl Iterator<Item = (usize, ChangeId)> {
        (self.layout.blocks.iter())
            .filter_map(|placed| match &placed.block {
                Block::Hidden { changes, .. } => Some(changes.clone()),
                _ => None,
            })
            .flatten()
            .filter_map(|change| Some((change, *self.repeats.get(&change)?)))
    }

    /// The changes that are not hidden.
    pub(super) fn shown_changes(&self) -> impl DoubleEndedIterator<Item = usize> {
        (self.layout.blocks.iter()).filter_map(|placed| match placed.block {
            Block::Change(change) => Some(change),
            _ => None,
        })
    }

    /// Where a visit of the file starts: at the first conflict, or else at the
    /// first change that is not hidden, if there is one.
    pub(super) fn first_change(&self) -> Option<&LineChange> {
        let undecided = self.undecided.first().map(|undecided| undecided.change);
        let first = undecided.or_else(|| self.shown_changes().next());
        self.layout.changes.get(first.unwrap_or(0))
    }

    /// The edit that all of `changes` make, if it is the same one.
    pub(super) fn common_edit(&self, changes: &Range<usize>) -> Option<&Edit> {
        let edits = self.edits.get(changes.clone())?;
        let first = edits.first()?.as_ref()?;
        (edits.iter().all(|edit| edit.as_ref() == Some(first))).then_some(first)
    }

    /// Rows below the header.
    pub(super) fn rows(&self) -> usize {
        match self.panes {
            _ if self.collapsed => 0,
            Panes::Message => 2,
            _ => self.layout.rows(),
        }
    }

    /// The lines of the old and of the working text that a change has.
    pub(super) fn side_lines(&self, change: usize) -> (usize, usize) {
        let LineChange { old, new } = &self.layout.changes[change];
        match self.panes {
            // The only text of a deleted file is laid out as the new one.
            Panes::Old => (new.len(), old.len()),
            _ => (old.len(), new.len()),
        }
    }

    /// What happened to the file, on disk or in its editor.
    pub(super) fn change(&self) -> FileChange {
        let on_disk = self
            .file()
            .map_or(FileChange::Unchanged, |file| file.change);
        if on_disk == FileChange::Unchanged && !self.layout.changes.is_empty() {
            FileChange::Modified
        } else {
            on_disk
        }
    }

    /// How many of the changed lines were measured, and how many of those the
    /// tests ran.
    pub(super) fn coverage(&self) -> (usize, usize) {
        (self.measured.iter()).fold((0, 0), |(measured, covered), (run, ran)| {
            let lines = run.len();
            (measured + lines, covered + if *ran { lines } else { 0 })
        })
    }

    /// How many changes no test notices.
    pub(super) fn unnoticed(&self) -> usize {
        let tried = self.tried.iter().flatten();
        tried.filter(|tried| tried.is_unnoticed()).count()
    }

    /// Lines added and lines removed. Nobody knows yet what becomes of those in a
    /// conflict.
    pub(super) fn counts(&self) -> (usize, usize) {
        (0..self.layout.changes.len())
            .filter(|change| self.undecided(*change).is_none())
            .fold((0, 0), |(added, removed), change| {
                let (old, new) = self.side_lines(change);
                (added + new, removed + old)
            })
    }

    /// The line of the old text at `row`, or the last one before it. `None`
    /// when there is no old text or none of it is above.
    pub(super) fn old_line_at(&self, row: usize) -> Option<usize> {
        self.file()?.base.as_ref()?;
        match self.panes {
            // Every line of a deleted file is shown.
            Panes::Old => Some(row),
            _ => self.layout.old_line_at(row),
        }
    }

    /// The row that shows a line of the old text, and whether the line is hidden.
    pub(super) fn row_of_old(&self, line: usize) -> (usize, bool) {
        match self.panes {
            // The only text of a deleted file is laid out as the new one.
            Panes::Old => self.layout.row_of_new(line),
            _ => self.layout.row_of_old(line),
        }
    }

    /// The rows of the change that `line` belongs to, or the row of the line. A
    /// line further down in a change with more than `most` rows is alone.
    pub(super) fn rows_of_line(&self, line: usize, most: usize) -> Range<usize> {
        (self.layout.change_at_new(line))
            .and_then(|index| {
                let is_first = line <= self.layout.changes[index].new.start;
                let rows = self.layout.change_rows(index)?;
                (is_first || rows.len() <= most).then_some(rows)
            })
            .unwrap_or_else(|| {
                let row = self.layout.row_of_new(line).0;
                row..row + 1
            })
    }

    /// The old lines of a layout in one column that are in the `height` below
    /// `above`, each with its distance from there. Rows are `row` tall.
    pub(super) fn old_rows_within(&self, above: f64, height: f64, row: f64) -> Vec<(usize, f64)> {
        (self.layout.blocks.iter())
            .filter_map(|placed| match placed.block {
                Block::Change(index) => Some((placed.row, &self.layout.changes[index].old)),
                _ => None,
            })
            .flat_map(|(first, old)| old.clone().zip(first..))
            .map(|(line, at)| (line, at as f64 * row - above))
            .filter(|(_, down)| *down + row > 0. && *down < height)
            .collect()
    }

    /// The changes that `lines` touch, cut to these lines.
    pub(super) fn changes_in(&self, lines: &Range<usize>) -> Vec<LineChange> {
        (self.layout.changes.iter())
            .filter(|change| change.touches(lines))
            .map(|change| change.part(lines))
            .collect()
    }

    /// Tells what the code after hidden lines is in, from the type to the function,
    /// as far as that starts above. The hidden lines end at `old` and `new`.
    pub(super) fn heads_after(&self, old: usize, new: usize) -> Rc<[SharedString]> {
        let mut known = self.heads.borrow_mut();
        let found = known.entry(new).or_insert_with(|| {
            let heads = self.find_heads(old, new).into_iter();
            heads.map(|head| head.text.to_owned().into()).collect()
        });
        Rc::clone(found)
    }

    fn find_heads(&self, old: usize, new: usize) -> Vec<Head<'_>> {
        let next = (self.layout.changes.iter()).find(|change| new <= change.new.start);
        let used = (self.uses.iter().flat_map(|uses| &uses.lines)).find(|line| new <= **line);
        let (text, line, above) = match (next, used) {
            (Some(next), Some(used)) if *used < next.new.start => (&self.text, *used, new),
            (Some(next), _) if next.new.is_empty() => (&self.base, next.old.start, old),
            (Some(next), _) => (&self.text, next.new.start, new),
            (None, Some(used)) => (&self.text, *used, new),
            (None, None) => return Vec::new(),
        };
        let mut found = match self.file() {
            Some(file) => heads(&file.file, text, line),
            None => Vec::new(),
        };
        found.retain(|head| head.line < above);
        found
    }

    /// Hides the far unchanged lines again, or shows them all.
    pub(super) fn set_unchanged(&mut self, shown: bool) {
        self.hide(if shown {
            HiddenSet::none()
        } else {
            HiddenSet::default()
        });
        self.outdated = true;
    }

    /// Shows `lines` of the old text that were hidden.
    pub(super) fn show_old_lines(&mut self, lines: Range<usize>) {
        self.hidden.show(lines);
        self.outdated = true;
    }

    /// Shows hidden lines of the text in the pane of the old text.
    pub(super) fn show_pane_lines(&mut self, lines: Range<usize>) {
        // Nothing is hidden in the text of a deleted file.
        if self.panes == Panes::Both {
            self.show_old_lines(lines);
        }
    }

    /// Shows hidden lines of the working text. A change that is among them is
    /// shown as a whole.
    pub(super) fn show_lines(&mut self, lines: Range<usize>) {
        let hidden = lines.clone().any(|line| self.layout.row_of_new(line).1);
        if hidden {
            self.show_old_lines(self.layout.old_lines(&lines));
        }
    }

    /// Shows `line` of the working text and some lines around it, if it is
    /// hidden. A short run of hidden lines opens as a whole.
    pub(super) fn show_line(&mut self, line: usize) {
        let run = self
            .layout
            .blocks
            .iter()
            .find_map(|placed| match &placed.block {
                Block::Hidden { new, .. } if new.contains(&line) => Some(new.clone()),
                _ => None,
            });
        if let Some(run) = run {
            self.show_lines(if run.len() <= OPEN_AT_ONCE {
                run
            } else {
                line.saturating_sub(OPEN_STEP / 2)..line + OPEN_STEP / 2 + 1
            });
        }
    }

    /// The changed words of ordinary changes.
    fn changed_words(&self) -> WordChanges {
        let ([gone, came], moved) = (&self.moved_lines, &self.moved_now);
        let has_moved = |lines: &Range<usize>, runs: &[Range<usize>]| {
            split(lines, runs).iter().any(|(_, moved)| *moved)
        };
        // The new code in a place that others left has nothing to do with
        // the old one.
        let alone =
            |change: &LineChange| !has_moved(&change.old, gone) && !has_moved(&change.new, came);
        let alone: Vec<_> = (self.layout.changes.iter().enumerate())
            .filter(|(at, change)| self.undecided(*at).is_none() && alone(change))
            .map(|(_, change)| change.clone())
            .collect();
        let mut words = word_changes(&self.base, &self.text, &alone);
        let edited = |text: &str, parts: &[MovedPart]| {
            edited_words(text, parts.iter().flat_map(|part| &part.lines))
        };
        words.old.extend(edited(&self.base, &moved.gone));
        words.new.extend(edited(&self.text, &moved.came));
        if self.ignores_whitespace() {
            let has_text = |text: &str, word: &Range<usize>| !text[word.clone()].trim().is_empty();
            words.old.retain(|word| has_text(&self.base, word));
            words.new.retain(|word| has_text(&self.text, word));
        }
        words
    }

    fn ignores_whitespace(&self) -> bool {
        (self.file()).is_some_and(|file| file.whitespace == Whitespace::Ignored)
    }

    /// Whether all changes of the file are left out, because they are only in the
    /// white space of its lines.
    pub(super) fn has_only_whitespace(&self) -> bool {
        self.ignores_whitespace()
            && self.layout.changes.is_empty()
            && matches!(self.panes, Panes::Both | Panes::Working)
            && self.base != self.text
    }

    /// The words that each side of a conflict changed. Where neither started
    /// from anything, these are the words in which the sides differ.
    fn undecided_words(&self) -> [WordChanges; 2] {
        let before = |undecided: &Undecided| origin(&self.layout.changes[undecided.change]);
        let since = |side: fn(&Conflict) -> &Range<usize>| {
            let changes = (self.undecided.iter()).map(|undecided| LineChange {
                old: before(undecided),
                new: side(&undecided.conflict).clone(),
            });
            word_changes(&self.base, &self.text, &changes.collect::<Vec<_>>())
        };
        let mut sides = [
            since(|conflict| &conflict.ours),
            since(|conflict| &conflict.theirs),
        ];
        let new = (self.undecided.iter()).filter(|undecided| before(undecided).is_empty());
        let new = new.map(|Undecided { conflict, .. }| LineChange {
            old: conflict.ours.clone(),
            new: conflict.theirs.clone(),
        });
        let differ = word_changes(&self.text, &self.text, &new.collect::<Vec<_>>());
        sides[0].new.extend(differ.old);
        sides[1].new.extend(differ.new);
        sides
    }

    /// How the old and the working text are to look.
    pub(super) fn looks(&mut self, colors: &Colors) -> (Look, Look) {
        if self.words.is_none() {
            self.words = Some(Words {
                changed: self.changed_words(),
                sides: self.undecided_words(),
            });
        }
        let Words { changed, sides } = self.words.as_ref().expect("words were just found");
        let words = |pick: fn(&WordChanges) -> &Vec<Range<usize>>, side: SideColors| {
            let [ours, theirs] = colors.conflict;
            let lists = [(changed, side), (&sides[0], ours), (&sides[1], theirs)];
            let words = (lists.into_iter())
                .flat_map(|(words, side)| pick(words).iter().map(move |word| (word, side.word)));
            words.map(|(word, color)| (word.clone(), color)).collect()
        };
        let mut old = Look {
            side: match self.panes {
                Panes::Old => self.layout.new_side(),
                _ => self.layout.old_side(),
            },
            lines: Vec::new(),
            words: words(|words| &words.old, colors.removed),
            blank: colors.blank,
        };
        let mut new = Look {
            side: self.layout.new_side(),
            lines: Vec::new(),
            words: words(|words| &words.new, colors.added),
            blank: match self.panes {
                // The old lines are painted there, with their own colours.
                Panes::Working => gpui::transparent_black(),
                _ => colors.blank,
            },
        };
        let name = gpui::Hsla::from(accent()).opacity(NAME_OPACITY);
        (new.words).extend(self.names.iter().map(|found| (found.clone(), name)));
        for change in 0..self.layout.changes.len() {
            let [removed, added] = self.side_runs(change, colors);
            old.lines.extend(removed);
            new.lines.extend(added);
        }
        (old, new)
    }
}

/// What both sides of a conflict started from, as lines of the old text. It stands
/// below the empty line that begins the change there.
fn origin(change: &LineChange) -> Range<usize> {
    change.old.start + 1..change.old.end
}

/// The lines of a conflict, with the colours of both sides. The markers beside a
/// side stand out more.
fn conflict_runs(conflict: &Conflict, colors: &Colors) -> Vec<ColoredRange> {
    let Conflict {
        lines,
        ours,
        theirs,
        ..
    } = conflict;
    let [our, their] = colors.conflict;
    vec![
        (lines.start..ours.start, our.marker),
        (ours.clone(), our.line),
        (ours.end..theirs.start, colors.blank),
        (theirs.clone(), their.line),
        (theirs.end..lines.end, their.marker),
    ]
}

/// The lines of `parts` as runs, in order.
fn runs(parts: &[MovedPart]) -> Vec<Range<usize>> {
    let lines = parts.iter().flat_map(|part| &part.lines);
    let mut lines: Vec<_> = lines.map(|moved| moved.line).collect();
    lines.sort_unstable();
    let mut runs: Vec<Range<usize>> = Vec::new();
    for line in lines {
        match runs.last_mut() {
            Some(run) if run.end == line => run.end += 1,
            _ => runs.push(line..line + 1),
        }
    }
    runs
}

/// Splits `lines` into runs that are in one of `moved`, which are in order, and
/// runs that are not.
fn split(lines: &Range<usize>, moved: &[Range<usize>]) -> Vec<(Range<usize>, bool)> {
    let first = moved.partition_point(|run| run.end <= lines.start);
    let within = moved[first..].iter();
    let mut runs = Vec::new();
    let mut at = lines.start;
    for run in within.take_while(|run| run.start < lines.end) {
        let run = run.start.max(lines.start)..run.end.min(lines.end);
        runs.push((at..run.start, false));
        at = run.end;
        runs.push((run, true));
    }
    runs.push((at..lines.end, false));
    runs.retain(|(run, _)| !run.is_empty());
    runs
}

/// Where the lines of `uses` have the name, as a word of its own.
fn names(uses: &FileUses) -> Vec<Range<usize>> {
    let part_of_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut start = 0;
    let mut found = Vec::new();
    for (line, text) in uses.text.split_inclusive('\n').enumerate() {
        if [&uses.lines, &uses.around]
            .iter()
            .any(|lines| lines.binary_search(&line).is_ok())
        {
            let whole = |at: &usize| {
                !text[..*at].ends_with(part_of_word)
                    && !text[at + uses.name.len()..].starts_with(part_of_word)
            };
            let places = text.match_indices(&uses.name).map(|(at, _)| at);
            found.extend(
                places
                    .filter(whole)
                    .map(|at| start + at..start + at + uses.name.len()),
            );
        }
        start += text.len();
    }
    found
}

/// The read-only editor of the text that a file is compared with.
pub(super) struct OldText {
    pub(super) input: Entity<EditorState>,
    pub(super) dressing: Dressing,
    text: Arc<str>,
    language: Option<&'static str>,
    width: Option<usize>,
    /// Whether spaces are marked, levels of indentation have lines, and lines
    /// have numbers.
    marks: Option<(bool, bool, bool)>,
    _redraws: Subscription,
}

impl OldText {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(false)
                .searchable(false)
        });
        let dressing = Dressing::new(&input, window, cx);
        // The working text follows when the user scrolls this one sideways.
        let follows = dressing.follows();
        let redraws = cx.observe(&input, move |_, _, cx| {
            if follows(cx) {
                cx.notify();
            }
        });
        Self {
            input,
            dressing,
            text: Arc::from(""),
            language: None,
            width: None,
            marks: None,
            _redraws: redraws,
        }
    }

    /// Shows `text`, which is written in `language`. Its lines have numbers if
    /// they `are_numbered`.
    pub(super) fn show(
        &mut self,
        text: &Arc<str>,
        (language, are_numbered): (Option<&'static str>, bool),
        style: &SourceStyle,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.width != Some(style.indentation.width) {
            self.width = Some(style.indentation.width);
            let size = TabSize {
                tab_size: style.indentation.width,
                hard_tabs: false,
            };
            (self.input).update(cx, |input, cx| input.set_tab_size(size, cx));
        }
        let marks = (style.whitespace, style.indent_guides, are_numbered);
        if self.marks.replace(marks) != Some(marks) {
            (self.input).update(cx, |input, cx| {
                input.set_show_whitespaces(marks.0, window, cx);
                input.set_indent_guides(marks.1, window, cx);
                input.set_line_number(marks.2, window, cx);
            });
        }
        if self.language != language {
            self.language = language;
            (self.input).update(cx, |input, cx| {
                input.set_highlighter(language.unwrap_or_default(), cx)
            });
        }
        if self.text != *text {
            self.text = text.clone();
            (self.input).update(cx, |input, cx| {
                input.set_value(text.to_string(), window, cx)
            });
        }
    }
}
