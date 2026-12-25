//! One file of a review: its changes, where its lines stand, and the read-only
//! editor of its old text.

use std::sync::Arc;

use gpui::component::input::{EditorState, TabSize};
use retrowork_platform::{
    SourceStyle,
    changes::{
        Block, CONTEXT_LINES, ChangeLayout, Edit, HiddenSet, LineChange, Sides, Staged,
        WordChanges, editor_lines, edits, line_changes, staged, word_changes,
    },
    document_session::DocumentSession,
    review::{Boxes, FileChange, FileUses, ReviewFile, TriedChange},
};

use super::{
    dressing::{Dressing, Look, SideColors},
    old_lines::OldSource,
    *,
};

/// Hidden lines are opened all at once up to this many, and in steps of
/// [`OPEN_STEP`] beyond.
pub(super) const OPEN_AT_ONCE: usize = 60;
pub(super) const OPEN_STEP: usize = 20;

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
    /// The working text that the layout is for.
    pub(super) text: Arc<str>,
    pub(super) old: Option<OldText>,
    /// The old text, while it is painted between the lines of the working one.
    pub(super) painted: Option<Rc<OldSource>>,
    hidden: HiddenSet,
    /// What is hidden again once the user leaves the uses.
    before_uses: Option<HiddenSet>,
    made: Option<Made>,
    words: Option<WordChanges>,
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
        if let Some(made) = &mut self.made {
            if made.file == *file && made.revision == revision && made.sides == sides {
                made.file = Arc::clone(file);
                return false;
            }
            // The hidden lines are lines of the old text.
            if made.file.base != file.base {
                self.hide(HiddenSet::default());
            }
        }
        self.panes = Panes::of(file, sides);
        self.text = match session {
            Some(session) => session.text().to_string().into(),
            None => file.working.clone().unwrap_or_default(),
        };
        let base = file.base.as_deref().unwrap_or_default();
        let changes = match self.panes {
            Panes::Message => Vec::new(),
            Panes::Old => line_changes("", base),
            _ if session.is_none() => file.changes.to_vec(),
            _ => line_changes(base, &self.text),
        };
        self.edits = match self.panes {
            Panes::Both | Panes::Working => edits(base, &self.text, &changes),
            Panes::Old | Panes::Message => Vec::new(),
        };
        self.checks = match &file.checked {
            _ if boxes == Boxes::None || self.panes == Panes::Old => Vec::new(),
            Some(checked) if **checked == *self.text => vec![Staged::Yes; changes.len()],
            checked if checked.as_deref().unwrap_or_default() == base => {
                vec![Staged::No; changes.len()]
            }
            checked => {
                let checked = checked.as_deref().unwrap_or_default();
                let (done, left) = (
                    line_changes(base, checked),
                    line_changes(checked, &self.text),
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
        self.words = None;
        let before = self.made.replace(Made {
            file: file.clone(),
            revision,
            sides,
        });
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
        let base = (self.made.as_ref()).and_then(|made| made.file.base.as_deref());
        let base = base.unwrap_or_default();
        let (old, new) = match self.panes {
            Panes::Old => ("", base),
            _ => (base, &*self.text),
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

    /// Where a visit of the file starts: at the first change that is not
    /// hidden, if there is one.
    pub(super) fn first_change(&self) -> Option<&LineChange> {
        let shown = self.shown_changes().next();
        self.layout.changes.get(shown.unwrap_or(0))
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

    /// Lines added and lines removed.
    pub(super) fn counts(&self) -> (usize, usize) {
        (0..self.layout.changes.len()).fold((0, 0), |(added, removed), change| {
            let (old, new) = self.side_lines(change);
            (added + new, removed + old)
        })
    }

    /// The line of the old text at `row`, or the last one before it. `None`
    /// when there is no old text or none of it is above.
    pub(super) fn old_line_at(&self, row: usize) -> Option<usize> {
        let compared = (self.file()?.base.is_some()) && self.panes != Panes::Old;
        compared.then(|| self.layout.old_line_at(row)).flatten()
    }

    /// The rows of the change that `line` belongs to, or the row of the line.
    pub(super) fn rows_of_line(&self, line: usize) -> Range<usize> {
        (self.layout.change_at_new(line))
            .and_then(|index| self.layout.change_rows(index))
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

    /// The changed words of the old text, in bytes.
    pub(super) fn old_words(&self) -> Vec<Range<usize>> {
        (self.words.as_ref()).map_or_else(Vec::new, |words| words.old.clone())
    }

    /// The changes that `lines` touch, cut to these lines.
    pub(super) fn changes_in(&self, lines: &Range<usize>) -> Vec<LineChange> {
        (self.layout.changes.iter())
            .filter(|change| change.touches(lines))
            .map(|change| change.part(lines))
            .collect()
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

    /// How the old and the working text are to look.
    pub(super) fn looks(
        &mut self,
        file: &ReviewFile,
        (removed, added): (SideColors, SideColors),
    ) -> (Look, Look) {
        let base = file.base.as_deref().unwrap_or_default();
        let (text, changes) = (&*self.text, &self.layout.changes);
        let words = self
            .words
            .get_or_insert_with(|| word_changes(base, text, changes));
        let lines = |of: fn(&LineChange) -> &Range<usize>| {
            (changes
                .iter()
                .map(of)
                .filter(|lines| !lines.is_empty())
                .cloned())
            .collect()
        };
        let old = match self.panes {
            // The only text of a deleted file is laid out as the new one.
            Panes::Old => Look {
                side: self.layout.new_side(),
                lines: lines(|change| &change.new),
                words: Vec::new(),
                names: Vec::new(),
                colors: removed,
            },
            _ => Look {
                side: self.layout.old_side(),
                lines: lines(|change| &change.old),
                words: words.old.clone(),
                names: Vec::new(),
                colors: removed,
            },
        };
        let new = Look {
            side: self.layout.new_side(),
            lines: lines(|change| &change.new),
            words: words.new.clone(),
            names: self.names.clone(),
            colors: SideColors {
                blank: match self.panes {
                    // The blank rows are where the old lines are painted.
                    Panes::Working => removed.line,
                    _ => added.blank,
                },
                ..added
            },
        };
        (old, new)
    }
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
            _redraws: redraws,
        }
    }

    /// Shows `text`, which is written in `language`.
    pub(super) fn show(
        &mut self,
        text: &Arc<str>,
        language: Option<&'static str>,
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
