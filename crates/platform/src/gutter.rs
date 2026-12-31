//! Plugin-owned marks for the editing session of an open source document.

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    hash::Hash,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use ropey::{LineType, Rope, RopeSlice};
use similar::{Algorithm, DiffOp};

use crate::{
    CommandContext, CommandError, DocumentId, ModuleId, Tone,
    text::{MAX_GUTTER_MARKS, MAX_GUTTER_SNAPSHOT_MARKS},
};

const MAX_KIND_BYTES: usize = 64;
const MAX_DESCRIPTION_BYTES: usize = 256;
const MAX_DIFF_LINES: usize = 32_768;
/// Longest time to look for the lines that stayed the same in a long text.
const DIFF_TIME: Duration = Duration::from_millis(4);
/// Pairs of an old and a new line up to which the comparison is short in any
/// case. Without a time limit its result does not depend on how busy the
/// computer is.
const SHORT_DIFF: usize = 1 << 18;
const MAX_EDIT_GROUPS: usize = 1000;
const MAX_GROUP_CHANGES: usize = 1000;
const MAX_SAVED_POSITIONS: usize = MAX_EDIT_GROUPS * MAX_GUTTER_MARKS;
pub(crate) const LINE_ENDING: LineType = LineType::LF;

/// How a mark is drawn beside the text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GutterShape {
    /// A thin bar along the line, for what holds for its text.
    #[default]
    Bar,
    /// A short mark above the line, for text that is missing there.
    Gap,
    /// A tint behind the line number, for what was measured about the line.
    Shade,
    /// A disc, for something the user put on the line. Hollow if muted.
    Disc,
    /// The same with two lines in it, for something that counts only sometimes.
    RuledDisc,
    /// An arrow at the line, which stands out as a whole: where a program is.
    Arrow,
    /// A button with this icon of the front end's catalog, for something that
    /// can be opened or run. Hidden while the line has a disc or an arrow.
    Icon(&'static str),
}

/// A plugin's annotation on a one-based source line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GutterMark {
    /// One-based buffer line.
    pub line: usize,
    /// A nonempty plugin-defined identifier of at most 64 UTF-8 bytes.
    pub kind: String,
    /// A nonempty human-readable label of at most 256 UTF-8 bytes.
    pub description: String,
    /// How it is drawn. A click on a bar, a gap or an icon opens the menu of
    /// the mark's kind, or runs its only command.
    pub shape: GutterShape,
}

/// A visible mark and the plugin that supplied it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedGutterMark {
    /// The plugin that placed the mark.
    pub owner: ModuleId,
    /// The mark and its description.
    pub mark: GutterMark,
    /// The visual emphasis selected by the owning plugin.
    pub tone: Tone,
    /// Names the mark while its document is open, wherever edits move it. The
    /// marks of a snapshot, which an edit removes, have none.
    pub anchor: Option<u64>,
}

/// A click on a source gutter line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GutterClick {
    /// The source document that displayed the gutter.
    pub document: DocumentId,
    /// One-based buffer line.
    pub line: usize,
    /// The revision displayed when the click was handled.
    pub revision: u64,
}

pub(crate) type GutterHandler =
    Rc<dyn Fn(GutterClick, &mut CommandContext<'_>) -> Result<(), CommandError>>;

#[derive(Debug, Default)]
pub(crate) struct GutterMarks {
    owners: BTreeMap<ModuleId, Vec<Anchor>>,
    /// The snapshots of each owner by their names.
    snapshots: BTreeMap<(ModuleId, &'static str), Vec<(GutterMark, Tone)>>,
    visible: OnceCell<Rc<[PlacedGutterMark]>>,
    generation: u64,
    next_anchor: u64,
    history: VecDeque<Vec<TrackedEdit>>,
    saved_positions: usize,
}

#[derive(Debug)]
struct Anchor {
    id: u64,
    mark: GutterMark,
    position: Position,
    tone: Tone,
}

/// The affected marks before an editor change, keyed by their stable identities.
/// Positions are in that change's original text and are used only when the
/// most recent change is reversed.
#[derive(Debug)]
struct TrackedEdit {
    key: EditKey,
    typing: bool,
    last_anchor: u64,
    positions: Option<Rc<[(u64, Position)]>>,
}

impl TrackedEdit {
    fn position(&self, id: u64) -> Option<Position> {
        let positions = self.positions.as_deref()?;
        positions
            .binary_search_by_key(&id, |(id, _)| *id)
            .ok()
            .map(|index| positions[index].1.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EditKey {
    start: usize,
    removed: (usize, u64),
    inserted: (usize, u64),
}

impl EditKey {
    fn inverse(self) -> Self {
        Self {
            start: self.start,
            removed: self.inserted,
            inserted: self.removed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Position {
    Live(usize),
    Deleted(DeletedLine),
}

/// A hidden mark remembers a gap with two endpoints. Inserting at an endpoint
/// keeps both sides available for a later edit that restores the removed line.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeletedLine {
    origin: (u64, usize),
    gap: Range<usize>,
    offset: usize,
    row: RemovedRow,
    column: usize,
}

/// A row's occurrence among identical rows removed by the same change.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RemovedRow {
    fingerprint: u64,
    rank: usize,
    last_rank: usize,
}

impl DeletedLine {
    fn byte(&self, text: &Rope, row: usize) -> usize {
        let start = line_start(text, row);
        let column = self
            .column
            .min(line_text(text.line(row, LINE_ENDING)).len());
        text.floor_char_boundary(start + column)
    }
}

impl GutterMarks {
    pub(crate) fn visible(&self) -> Rc<[PlacedGutterMark]> {
        Rc::clone(self.visible.get_or_init(|| self.collect_visible()))
    }

    pub(crate) fn set(
        &mut self,
        owner: &ModuleId,
        line: usize,
        byte: usize,
        kind: &str,
        annotation: Option<(&str, GutterShape, Tone)>,
    ) -> Result<(), CommandError> {
        if kind.is_empty()
            || kind.len() > MAX_KIND_BYTES
            || annotation
                .is_some_and(|(text, ..)| text.is_empty() || text.len() > MAX_DESCRIPTION_BYTES)
        {
            return Err(CommandError::failed(
                "Invalid gutter mark kind or description",
            ));
        }
        let matches = |anchor: &Anchor| {
            matches!(anchor.position, Position::Live(_))
                && anchor.mark.line == line
                && anchor.mark.kind == kind
        };
        if let Some((text, shape, tone)) = annotation {
            if let Some(mark) = self
                .owners
                .get_mut(owner)
                .and_then(|marks| marks.iter_mut().find(|anchor| matches(anchor)))
            {
                mark.mark.description = text.into();
                mark.mark.shape = shape;
                mark.tone = tone;
            } else {
                if self.owners.values().map(Vec::len).sum::<usize>() >= MAX_GUTTER_MARKS {
                    return Err(CommandError::failed("Document gutter mark limit reached"));
                }
                self.next_anchor += 1;
                self.owners.entry(owner.clone()).or_default().push(Anchor {
                    id: self.next_anchor,
                    mark: GutterMark {
                        line,
                        kind: kind.into(),
                        description: text.into(),
                        shape,
                    },
                    position: Position::Live(byte),
                    tone,
                });
            }
        } else if let Some(marks) = self.owners.get_mut(owner) {
            marks.retain(|anchor| !matches(anchor));
            if marks.is_empty() {
                self.owners.remove(owner);
            }
        }
        self.refresh();
        Ok(())
    }

    pub(crate) fn clear_owner(&mut self, owner: &ModuleId) {
        if self.owners.remove(owner).is_some() {
            self.refresh();
        }
    }

    pub(crate) fn set_snapshot(
        &mut self,
        owner: &ModuleId,
        name: &'static str,
        marks: Vec<(GutterMark, Tone)>,
        lines: usize,
    ) -> Result<(), CommandError> {
        if marks.len() > MAX_GUTTER_SNAPSHOT_MARKS
            || marks
                .windows(2)
                .any(|pair| pair[0].0.line >= pair[1].0.line)
            || marks.iter().any(|(mark, _)| {
                !(1..=lines).contains(&mark.line)
                    || !(1..=MAX_KIND_BYTES).contains(&mark.kind.len())
                    || !(1..=MAX_DESCRIPTION_BYTES).contains(&mark.description.len())
            })
        {
            return Err(CommandError::failed("Invalid gutter snapshot"));
        }
        if marks.is_empty() {
            self.snapshots.remove(&(owner.clone(), name));
        } else {
            self.snapshots.insert((owner.clone(), name), marks);
        }
        self.refresh();
        Ok(())
    }

    /// Installs a file snapshot and drops history from the discarded editor buffer.
    pub(crate) fn reload(&mut self, old: &Rope, new: &Rope) {
        self.clear_history();
        self.update(old, new, None, false);
    }

    fn refresh(&mut self) {
        if self.owners.is_empty() {
            self.clear_history();
        }
        // Publishers can update many anchors before the workbench reads them.
        self.visible.take();
    }

    fn collect_visible(&self) -> Rc<[PlacedGutterMark]> {
        let mut visible: Vec<_> = self
            .owners
            .iter()
            .flat_map(|(owner, marks)| {
                marks
                    .iter()
                    .filter(|anchor| matches!(anchor.position, Position::Live(_)))
                    .map(|anchor| PlacedGutterMark {
                        owner: owner.clone(),
                        mark: anchor.mark.clone(),
                        tone: anchor.tone,
                        anchor: Some(anchor.id),
                    })
            })
            .chain(self.snapshots.iter().flat_map(|((owner, _), marks)| {
                marks.iter().map(|(mark, tone)| PlacedGutterMark {
                    owner: owner.clone(),
                    mark: mark.clone(),
                    tone: *tone,
                    anchor: None,
                })
            }))
            .collect();
        visible.sort_by(|a, b| {
            (a.mark.line, &a.owner, &a.mark.kind, &a.mark.description).cmp(&(
                b.mark.line,
                &b.owner,
                &b.mark.kind,
                &b.mark.description,
            ))
        });
        visible.into()
    }

    /// Remaps anchors after a checked text change. A range from the editor
    /// confines alignment to the changed lines, even when adjacent lines repeat.
    pub(crate) fn remap(&mut self, old: &Rope, new: &Rope, edit: Option<(Range<usize>, usize)>) {
        self.update(old, new, edit, true);
    }

    fn update(&mut self, old: &Rope, new: &Rope, edit: Option<(Range<usize>, usize)>, track: bool) {
        if !self.snapshots.is_empty() {
            self.snapshots.clear();
            self.refresh();
        }
        if self.owners.is_empty() {
            self.clear_history();
            return;
        }
        let edit = edit.and_then(|(before, end)| Splice::from_edit(old, new, before, end));
        self.generation += 1;
        let generation = self.generation;
        let previous = if track {
            let full;
            let span = if let Some(edit) = &edit {
                edit
            } else {
                full = Splice {
                    before: 0..old.len(),
                    after: 0..new.len(),
                };
                &full
            };
            let key = span.key(old, new);
            if key.removed == key.inserted {
                return;
            }
            if let Some(inverse) = self.take_inverse(old, span, key) {
                Some(inverse)
            } else {
                let typing = edit.is_some()
                    && span.before.is_empty()
                    && new
                        .slice(span.after.clone())
                        .chunks()
                        .all(|chunk| !chunk.contains(['\r', '\n']));
                let may_restore = !typing || line_start(new, row_at(new, key.start)) == key.start;
                self.remember(key, typing, may_restore, edit.as_ref());
                None
            }
        } else {
            None
        };
        let mut changed = false;
        let mut anchors: Vec<_> = self
            .owners
            .values_mut()
            .flatten()
            .filter_map(|anchor| {
                if let Some(entry) = &previous {
                    if let Some(position) = entry.position(anchor.id) {
                        changed |= anchor.restore_position(new, position);
                        return None;
                    }
                    // Undo of a deletion returns text that was already present
                    // while this mark was hidden. Just move its existing gap.
                    if entry.key.inserted.0 == 0
                        && anchor.id <= entry.last_anchor
                        && let Some(splice) = &edit
                        && let Position::Deleted(deleted) = &mut anchor.position
                    {
                        deleted.gap = splice.map_gap(&deleted.gap);
                        return None;
                    }
                }
                Some(anchor)
            })
            .collect();
        if anchors.is_empty() {
            if changed {
                self.refresh();
            }
            return;
        }
        // When identical deleted rows return one at a time, the earlier
        // original row gets the first opportunity regardless of plugin order.
        anchors.sort_by_key(|anchor| match &anchor.position {
            Position::Deleted(deleted) => Some(deleted.origin),
            Position::Live(_) => None,
        });
        let mut restored = Restorations::new(&anchors);
        let mut removed = RemovedRanks::new(&anchors);
        if let Some(splice) = edit {
            let before = complete_rows(old, &splice.before);
            let after = complete_rows(new, &splice.after);
            let alignment = (!before.is_empty() && !after.is_empty())
                .then(|| Alignment::new(old, new, before, after));
            let inserted = rows_starting_in(new, &splice.after);
            for anchor in anchors {
                changed |= match &mut anchor.position {
                    Position::Deleted(_) => anchor.splice_gap(
                        new,
                        &splice,
                        &inserted,
                        alignment.as_ref(),
                        &mut restored,
                    ),
                    Position::Live(_) => {
                        if let Some(alignment) = &alignment
                            && alignment.old_lines.contains(&(anchor.mark.line - 1))
                        {
                            anchor.align(alignment, generation, &mut restored, &mut removed)
                        } else {
                            anchor.splice(old, new, &splice, generation, &mut removed)
                        }
                    }
                };
            }
        } else {
            let (before, after) = changed_lines(old, new);
            let alignment = Alignment::new(old, new, before, after);
            for anchor in anchors {
                changed |= anchor.align(&alignment, generation, &mut restored, &mut removed);
            }
        }
        if changed {
            self.refresh();
        }
    }

    fn remember(&mut self, key: EditKey, typing: bool, may_restore: bool, splice: Option<&Splice>) {
        let deletion = splice.filter(|span| span.after.is_empty());
        let inverse = deletion.map(Splice::inverse);
        let mut positions: Vec<_> = self
            .owners
            .values()
            .flatten()
            .filter(|anchor| match &anchor.position {
                Position::Live(byte) => {
                    !typing
                        && *byte >= key.start
                        && deletion.is_none_or(|span| *byte <= span.before.end)
                }
                Position::Deleted(deleted) => {
                    if let Some((span, inverse)) = deletion.zip(inverse.as_ref()) {
                        inverse.map_gap(&span.map_gap(&deleted.gap)) != deleted.gap
                    } else if let Some(span) = splice.filter(|span| span.before.is_empty()) {
                        may_restore && span.touches(&deleted.gap)
                    } else {
                        deleted.gap.end >= key.start
                    }
                }
            })
            .map(|anchor| (anchor.id, anchor.position.clone()))
            .collect();
        positions.sort_unstable_by_key(|&(id, _)| id);
        let previous = self.history.back().and_then(|group| group.last());
        let continues = self
            .history
            .back()
            .is_some_and(|group| group.len() < MAX_GROUP_CHANGES)
            && previous.is_some_and(|entry| {
                if typing {
                    entry.typing && entry.key.start + entry.key.inserted.0 == key.start
                } else {
                    key.inserted.0 == 0
                        && entry.key.inserted.0 == 0
                        && (entry.key.start == key.start
                            || entry.key.start == key.start + key.removed.0)
                }
            });
        // Keep each boundary for individual deletion replay and for separately
        // undone pastes. Consecutive edits can reuse an unchanged snapshot.
        let shared = continues
            .then_some(previous)
            .flatten()
            .and_then(|entry| entry.positions.as_ref())
            .filter(|saved| saved.as_ref() == positions.as_slice())
            .cloned();
        let added = if shared.is_some() { 0 } else { positions.len() };
        while self.saved_positions + added > MAX_SAVED_POSITIONS
            || (!continues && self.history.len() == MAX_EDIT_GROUPS)
        {
            let group = self
                .history
                .pop_front()
                .expect("saved positions have an edit group");
            for entry in group {
                self.release_positions(&entry);
            }
        }
        self.saved_positions += added;
        let positions = shared.or_else(|| (!positions.is_empty()).then(|| positions.into()));
        let entry = TrackedEdit {
            key,
            typing,
            last_anchor: self.next_anchor,
            positions,
        };
        if continues {
            self.history
                .back_mut()
                .expect("continued edit group")
                .push(entry);
        } else {
            self.history.push_back(vec![entry]);
        }
    }

    fn clear_history(&mut self) {
        self.history.clear();
        self.saved_positions = 0;
    }

    fn release_positions(&mut self, entry: &TrackedEdit) {
        if let Some(positions) = &entry.positions
            && Rc::strong_count(positions) == 1
        {
            self.saved_positions -= positions.len();
        }
    }

    fn pop_edit(&mut self) -> Option<TrackedEdit> {
        let group = self.history.back_mut()?;
        let edit = group.pop()?;
        if group.is_empty() {
            self.history.pop_back();
        }
        self.release_positions(&edit);
        Some(edit)
    }

    fn take_inverse(&mut self, old: &Rope, span: &Splice, key: EditKey) -> Option<TrackedEdit> {
        let mut entries = self
            .history
            .iter()
            .rev()
            .flat_map(|group| group.iter().rev());
        if entries
            .next()
            .is_some_and(|entry| entry.key.inverse() == key)
        {
            return self.pop_edit();
        }
        if !span.after.is_empty() {
            return None;
        }
        // The editor can undo adjacent typed insertions as a single removal.
        // Only a contiguous suffix with matching bytes can represent that edit.
        let mut end = span.before.end;
        for (index, entry) in self
            .history
            .iter()
            .rev()
            .flat_map(|group| group.iter().rev())
            .enumerate()
        {
            let start = entry.key.start;
            let (length, fingerprint) = entry.key.inserted;
            if entry.key.removed.0 != 0
                || start < span.before.start
                || start.checked_add(length) != Some(end)
                || !old.is_char_boundary(start)
                || hash_text(old.slice(start..end)) != fingerprint
            {
                break;
            }
            if start == span.before.start {
                for _ in 0..index {
                    self.pop_edit();
                }
                return self.pop_edit();
            }
            end = start;
        }
        None
    }
}

/// Position of one change in the old and new text, in bytes.
pub(crate) struct Splice {
    pub(crate) before: Range<usize>,
    pub(crate) after: Range<usize>,
}

impl Splice {
    pub(crate) fn from_edit(
        old: &Rope,
        new: &Rope,
        before: Range<usize>,
        end: usize,
    ) -> Option<Self> {
        (before.start <= before.end
            && before.end <= old.len()
            && (before.start..=new.len()).contains(&end)
            && old.len() - before.end == new.len() - end
            && old.is_char_boundary(before.start)
            && old.is_char_boundary(before.end)
            && new.is_char_boundary(before.start)
            && new.is_char_boundary(end)
            && row_at(old, before.start) == row_at(new, before.start))
        .then_some(Self {
            after: before.start..end,
            before,
        })
    }

    fn touches(&self, gap: &Range<usize>) -> bool {
        self.before.start <= gap.end && gap.start <= self.before.end
    }

    fn key(&self, old: &Rope, new: &Rope) -> EditKey {
        EditKey {
            start: self.before.start,
            removed: (self.before.len(), hash_text(old.slice(self.before.clone()))),
            inserted: (self.after.len(), hash_text(new.slice(self.after.clone()))),
        }
    }

    fn inverse(&self) -> Self {
        Self {
            before: self.after.clone(),
            after: self.before.clone(),
        }
    }

    fn map_gap(&self, gap: &Range<usize>) -> Range<usize> {
        self.map_point(gap.start, false)..self.map_point(gap.end, true)
    }

    fn map_point(&self, byte: usize, right: bool) -> usize {
        if byte < self.before.start {
            byte
        } else {
            self.project(byte, right)
        }
    }

    /// Maps an offset at or after the start. The two ends of a gap attach to
    /// opposite sides when an insertion splits it.
    fn project(&self, byte: usize, right: bool) -> usize {
        if byte > self.before.end || (byte == self.before.end && (right || !self.before.is_empty()))
        {
            self.after.end + (byte - self.before.end)
        } else if right {
            self.after.end
        } else {
            self.after.start
        }
    }
}

impl Anchor {
    fn restore_position(&mut self, text: &Rope, position: Position) -> bool {
        match position {
            Position::Live(byte) => self.place(text, byte),
            Position::Deleted(_) => {
                let changed = matches!(self.position, Position::Live(_));
                self.position = position;
                changed
            }
        }
    }

    fn place(&mut self, text: &Rope, byte: usize) -> bool {
        let line = row_at(text, byte) + 1;
        let changed = line != self.mark.line || matches!(self.position, Position::Deleted(_));
        self.position = Position::Live(byte);
        self.mark.line = line;
        changed
    }

    fn hide(
        &mut self,
        old: &Rope,
        byte: usize,
        offset: usize,
        generation: u64,
        removed: RemovedRow,
    ) -> bool {
        let Position::Live(previous) = self.position else {
            return false;
        };
        let row = self.mark.line - 1;
        self.position = Position::Deleted(DeletedLine {
            origin: (generation, row),
            gap: byte..byte,
            offset,
            row: removed,
            column: previous - line_start(old, row),
        });
        true
    }

    fn splice(
        &mut self,
        old: &Rope,
        new: &Rope,
        splice: &Splice,
        generation: u64,
        removed: &mut RemovedRanks,
    ) -> bool {
        let Position::Live(byte) = self.position else {
            return false;
        };
        let before = &splice.before;
        if byte < before.start {
            return false;
        }
        let row = self.mark.line - 1;
        let first = row_at(old, before.start);
        let start = line_start(old, row);
        let end = start + line_text(old.line(row, LINE_ENDING)).len();
        if start == end && *before == (start..start) {
            return self.place(new, line_start(new, empty_row_after(new, &splice.after)));
        }
        if splice.after.is_empty()
            && (line_start(old, first) + 1..start).contains(&before.start)
            && before.end == end
        {
            // The row above keeps its beginning and takes this row's place.
            // Nothing is left of this row to join it.
            return self.hide(
                old,
                splice.after.start,
                row - first,
                generation,
                removed.rank(old, row..row + 1, row, |_| true),
            );
        }
        if byte >= before.end {
            return self.place(new, splice.project(byte, true));
        }

        let last = row_at(old, before.end);
        if row == last && before.end < old.len() {
            // The part of this row beyond the replaced selection still exists.
            return self.place(new, splice.after.end);
        }
        if (row == first && before.start > line_start(old, row)) || first == last {
            return self.place(new, splice.after.start);
        }
        self.hide(
            old,
            splice.after.start,
            row - first,
            generation,
            removed.rank(old, complete_rows(old, before), row, |_| true),
        )
    }

    fn splice_gap(
        &mut self,
        new: &Rope,
        splice: &Splice,
        inserted: &Range<usize>,
        alignment: Option<&Alignment<'_>>,
        restored: &mut Restorations,
    ) -> bool {
        let Position::Deleted(deleted) = &mut self.position else {
            return false;
        };
        let mut gap = splice.map_gap(&deleted.gap);
        if splice.touches(&deleted.gap) {
            let start = inserted.start.max(rows_starting_in(new, &gap).start);
            let end = inserted.end;
            let mut extra = RowRanges::default();
            if let Some(alignment) = alignment {
                extra.push(start..end.min(alignment.new_lines.start));
                extra.push(start.max(alignment.new_lines.end)..end);
            } else {
                extra.push(start..end);
            }
            let regions = alignment
                .into_iter()
                .flat_map(|item| item.returning(deleted));
            let regions: Vec<_> = regions.chain(std::iter::once(&extra)).collect();
            if let Some(row) = restored.restore(new, deleted, &mut gap, &regions) {
                let byte = deleted.byte(new, row);
                return self.place(new, byte);
            }
        }
        deleted.gap = gap;
        false
    }

    fn align(
        &mut self,
        alignment: &Alignment<'_>,
        generation: u64,
        restored: &mut Restorations,
        removed: &mut RemovedRanks,
    ) -> bool {
        match &mut self.position {
            Position::Deleted(deleted) => {
                let mut gap = alignment.map_gap(deleted);
                let regions: Vec<_> = alignment.returning(deleted).collect();
                if let Some(row) = restored.restore(alignment.new, deleted, &mut gap, &regions) {
                    let byte = deleted.byte(alignment.new, row);
                    return self.place(alignment.new, byte);
                }
                deleted.gap = gap;
                false
            }
            Position::Live(byte) => {
                let row = self.mark.line - 1;
                match alignment.row(row) {
                    Ok(target) => {
                        let byte = alignment.map_column(*byte, row, target);
                        self.place(alignment.new, byte)
                    }
                    Err((boundary, offset)) => self.hide(
                        alignment.old,
                        boundary,
                        offset,
                        generation,
                        removed.rank(
                            alignment.old,
                            alignment.removal_scope(row, offset),
                            row,
                            |row| {
                                alignment
                                    .pairs
                                    .as_ref()
                                    .is_none_or(|pairs| !pairs.contains_key(&row))
                            },
                        ),
                    ),
                }
            }
        }
    }
}

pub(crate) fn row_at(text: &Rope, byte: usize) -> usize {
    text.byte_to_line_idx(byte, LINE_ENDING)
}

pub(crate) fn line_start(text: &Rope, row: usize) -> usize {
    text.line_to_byte_idx(row, LINE_ENDING)
}

/// The row of `text` that continues an empty row after `inserted` was put there.
/// Text without a line break becomes the row's own. Enter leaves the row above
/// its break, and whole lines leave it below them.
fn empty_row_after(text: &Rope, inserted: &Range<usize>) -> usize {
    let (first, last) = (row_at(text, inserted.start), row_at(text, inserted.end));
    let empty = |row| line_text(text.line(row, LINE_ENDING)).len() == 0;
    if empty(first) && (last == first + 1 || !empty(last)) {
        first
    } else {
        last
    }
}

/// Rows whose starts lie in the inserted bytes, excluding unchanged edges.
fn rows_starting_in(text: &Rope, bytes: &Range<usize>) -> Range<usize> {
    let ceil_row = |byte| {
        let row = row_at(text, byte);
        row + usize::from(line_start(text, row) < byte)
    };
    ceil_row(bytes.start)..ceil_row(bytes.end)
}

/// Finds complete rows inside a selection. Partial edge rows still have
/// original text outside the selection and follow their exact byte positions.
fn complete_rows(text: &Rope, bytes: &Range<usize>) -> Range<usize> {
    let first = row_at(text, bytes.start);
    if bytes.is_empty() {
        return first..first;
    }
    let start = first + usize::from(line_start(text, first) < bytes.start);
    let last = row_at(text, bytes.end);
    let end = last + usize::from(bytes.end == text.len() && line_start(text, last) < bytes.end);
    start.min(end)..end
}

/// A line alignment for a snapshot or a whole-line replacement. Identical
/// moved rows reserve their destinations before the remaining rows are paired.
pub(crate) struct Alignment<'a> {
    pub(crate) old: &'a Rope,
    pub(crate) new: &'a Rope,
    old_lines: Range<usize>,
    new_lines: Range<usize>,
    ops: Vec<DiffOp>,
    pairs: Option<BTreeMap<usize, usize>>,
    changes: Vec<LineChange>,
}

struct LineChange {
    bytes: Splice,
    candidates: RowRanges,
}

impl<'a> Alignment<'a> {
    pub(crate) fn new(
        old: &'a Rope,
        new: &'a Rope,
        old_lines: Range<usize>,
        new_lines: Range<usize>,
    ) -> Self {
        let ops = line_diff(old, new, old_lines.clone(), new_lines.clone());
        let pairs = if !old_lines.is_empty()
            && !new_lines.is_empty()
            && old_lines.len().max(new_lines.len()) <= MAX_DIFF_LINES
        {
            changed_pairs(old, new, old_lines.start, new_lines.start, &ops)
        } else {
            None
        };
        let claimed: BTreeSet<_> = pairs.iter().flat_map(BTreeMap::values).copied().collect();
        let changes = ops
            .iter()
            .filter(|op| !matches!(op, DiffOp::Equal { .. }))
            .map(|op| {
                let before = op.old_range();
                let after = op.new_range();
                let paired = if pairs.is_some() {
                    0
                } else {
                    before.len().min(after.len())
                };
                LineChange {
                    bytes: Splice {
                        before: line_start(old, old_lines.start + before.start)
                            ..line_start(old, old_lines.start + before.end),
                        after: line_start(new, new_lines.start + after.start)
                            ..line_start(new, new_lines.start + after.end),
                    },
                    candidates: {
                        let range =
                            new_lines.start + after.start + paired..new_lines.start + after.end;
                        let excluded = claimed.range(range.clone()).copied();
                        RowRanges::excluding(range.clone(), excluded)
                    },
                }
            })
            .collect();
        Self {
            old,
            new,
            old_lines,
            new_lines,
            ops,
            pairs,
            changes,
        }
    }

    /// Returns the new row or the deletion gap and relative row of a lost mark.
    pub(crate) fn row(&self, row: usize) -> Result<usize, (usize, usize)> {
        if row < self.old_lines.start {
            return Ok(row);
        }
        if row >= self.old_lines.end {
            return Ok(self.new_lines.end + row - self.old_lines.end);
        }
        let index = row - self.old_lines.start;
        let op = self.ops[self.ops.partition_point(|op| op.old_range().end <= index)];
        let before = op.old_range();
        let after = op.new_range();
        let offset = index - before.start;
        let target = if !matches!(op, DiffOp::Equal { .. })
            && let Some(pairs) = &self.pairs
        {
            pairs.get(&row).copied()
        } else {
            (offset < after.len()).then_some(self.new_lines.start + after.start + offset)
        };
        target.ok_or_else(|| {
            let offset = if let Some(pairs) = &self.pairs {
                let earlier = self.old_lines.start + before.start..row;
                earlier.len() - pairs.range(earlier).count()
            } else {
                offset.saturating_sub(after.len())
            };
            (
                line_start(self.new, self.new_lines.start + after.end),
                offset,
            )
        })
    }

    fn map_column(&self, byte: usize, row: usize, target: usize) -> usize {
        let start = line_start(self.new, target);
        let column = byte - line_start(self.old, row);
        if column == 0 {
            return start;
        }
        let before = line_text(self.old.line(row, LINE_ENDING));
        let after = line_text(self.new.line(target, LINE_ENDING));
        if before == after {
            start + column.min(after.len())
        } else {
            start
        }
    }

    fn map_point(&self, byte: usize, right: bool) -> usize {
        let index = self
            .changes
            .partition_point(|change| change.bytes.before.end < byte);
        if let Some(change) = self.changes.get(index)
            && change.bytes.before.start <= byte
        {
            return change.bytes.project(byte, right);
        }
        if byte == self.old.len() {
            return self.new.len();
        }
        let row = row_at(self.old, byte);
        match self.row(row) {
            Ok(target) => self.map_column(byte, row, target),
            Err((boundary, _)) => boundary,
        }
    }

    fn map_gap(&self, deleted: &DeletedLine) -> Range<usize> {
        self.map_point(deleted.gap.start, false)..self.map_point(deleted.gap.end, true)
    }

    fn removal_scope(&self, row: usize, offset: usize) -> Range<usize> {
        let index = row - self.old_lines.start;
        let op = self.ops[self.ops.partition_point(|op| op.old_range().end <= index)];
        let before = op.old_range();
        let start = if self.pairs.is_some() {
            self.old_lines.start + before.start
        } else {
            row - offset
        };
        start..self.old_lines.start + before.end
    }

    fn returning(&self, deleted: &DeletedLine) -> impl Iterator<Item = &RowRanges> {
        let first = self
            .changes
            .partition_point(|change| change.bytes.before.end < deleted.gap.start);
        let end = deleted.gap.end;
        self.changes[first..]
            .iter()
            .take_while(move |change| change.bytes.before.start <= end)
            .map(|change| &change.candidates)
    }
}

/// Counts occurrences in each removal once, retaining ranks only for marked rows.
struct RemovedRanks {
    marked: BTreeSet<usize>,
    ranges: BTreeMap<(usize, usize), BTreeMap<usize, RemovedRow>>,
}

impl RemovedRanks {
    fn new(anchors: &[&mut Anchor]) -> Self {
        Self {
            marked: anchors
                .iter()
                .filter_map(|anchor| {
                    matches!(anchor.position, Position::Live(_)).then_some(anchor.mark.line - 1)
                })
                .collect(),
            ranges: BTreeMap::new(),
        }
    }

    fn rank(
        &mut self,
        text: &Rope,
        range: Range<usize>,
        row: usize,
        removed: impl Fn(usize) -> bool,
    ) -> RemovedRow {
        let ranks = self
            .ranges
            .entry((range.start, range.end))
            .or_insert_with(|| {
                let mut ranks: BTreeMap<_, _> = self
                    .marked
                    .range(range.clone())
                    .copied()
                    .filter(|&row| removed(row))
                    .map(|row| {
                        (
                            row,
                            RemovedRow {
                                fingerprint: fingerprint(text, row),
                                rank: 0,
                                last_rank: 0,
                            },
                        )
                    })
                    .collect();
                let mut counts: BTreeMap<_, _> =
                    ranks.values().map(|row| (row.fingerprint, 0)).collect();
                if !counts.is_empty() {
                    let lines = text
                        .lines_at(range.start, LINE_ENDING)
                        .map(|line| hash_text(line_text(line)));
                    for (row, hash) in range.zip(lines) {
                        if removed(row)
                            && let Some(count) = counts.get_mut(&hash)
                        {
                            if let Some(marked) = ranks.get_mut(&row) {
                                marked.rank = *count;
                            }
                            *count += 1;
                        }
                    }
                    for marked in ranks.values_mut() {
                        marked.last_rank = counts[&marked.fingerprint] - 1;
                    }
                }
                ranks
            });
        ranks[&row].clone()
    }
}

/// Ordered, disjoint row intervals that can be scanned without indexing the buffer.
#[derive(Default, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RowRanges(Vec<(usize, usize)>);

impl RowRanges {
    fn excluding(range: Range<usize>, excluded: impl Iterator<Item = usize>) -> Self {
        let mut rows = Self::default();
        let mut start = range.start;
        for row in excluded {
            if row < start {
                continue;
            }
            if row >= range.end {
                break;
            }
            rows.push(start..row);
            start = row + 1;
        }
        rows.push(start..range.end);
        rows
    }

    fn push(&mut self, range: Range<usize>) {
        if !range.is_empty() {
            self.0.push((range.start, range.end));
        }
    }

    fn union(gap: Range<usize>, regions: &[&Self]) -> Self {
        let mut intervals = Self(
            regions
                .iter()
                .flat_map(|region| region.0.iter().copied())
                .collect(),
        );
        intervals.push(gap);
        intervals.0.sort_unstable();
        let mut merged = Self::default();
        for (start, end) in intervals.0 {
            if let Some(last) = merged.0.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(end);
            } else {
                merged.push(start..end);
            }
        }
        merged
    }

    fn row_at_offset(&self, mut offset: usize) -> Option<usize> {
        for &(start, end) in &self.0 {
            if offset < end - start {
                return Some(start + offset);
            }
            offset -= end - start;
        }
        None
    }

    fn fingerprints<'a>(&'a self, text: &'a Rope) -> impl Iterator<Item = (usize, u64)> + 'a {
        self.0
            .iter()
            .flat_map(|&(start, end)| (start..end).zip(text.lines_at(start, LINE_ENDING)))
            .map(|(row, line)| (row, hash_text(line_text(line))))
    }
}

#[derive(Default)]
struct RequestedRows {
    marks: usize,
    unique: bool,
    ranks: BTreeSet<usize>,
}

#[derive(Default)]
struct MatchingRows {
    first: Vec<usize>,
    ranked: BTreeMap<usize, usize>,
}

impl MatchingRows {
    /// Scan once for all pending fingerprints and retain only requested ranks
    /// and enough early matches to decide uniqueness after other marks claim rows.
    fn scan(
        requests: &BTreeMap<u64, RequestedRows>,
        rows: impl Iterator<Item = (usize, u64)>,
    ) -> BTreeMap<u64, Self> {
        let mut pending: BTreeMap<_, _> = requests
            .iter()
            .map(|(&hash, request)| {
                let limit = if request.unique { request.marks + 1 } else { 0 };
                (hash, (0, limit, request.ranks.iter().copied().peekable()))
            })
            .collect();
        let mut matches = BTreeMap::<_, Self>::new();
        for (row, hash) in rows {
            let Some((count, limit, ranks)) = pending.get_mut(&hash) else {
                continue;
            };
            let found = matches.entry(hash).or_default();
            if *count < *limit {
                found.first.push(row);
            }
            if ranks.next_if_eq(count).is_some() {
                found.ranked.insert(*count, row);
            }
            *count += 1;
            if *count >= *limit && ranks.peek().is_none() {
                pending.remove(&hash);
                if pending.is_empty() {
                    break;
                }
            }
        }
        matches
    }
}

/// A returning row belongs to one original row. Marks from that same row
/// share the reservation, even when they belong to different plugins.
struct Restorations {
    rows: BTreeSet<usize>,
    origins: BTreeMap<(u64, usize), usize>,
    requests: BTreeMap<u64, RequestedRows>,
    matches: BTreeMap<RowRanges, BTreeMap<u64, MatchingRows>>,
}

impl Restorations {
    fn new(anchors: &[&mut Anchor]) -> Self {
        let mut requests = BTreeMap::<_, RequestedRows>::new();
        let mut seen = BTreeSet::new();
        for anchor in anchors {
            if let Position::Deleted(deleted) = &anchor.position
                && seen.insert(deleted.origin)
            {
                let request = requests.entry(deleted.row.fingerprint).or_default();
                request.marks += 1;
                if deleted.row.last_rank == 0 {
                    request.unique = true;
                } else {
                    request
                        .ranks
                        .extend([deleted.row.rank, deleted.row.last_rank]);
                }
            }
        }
        Self {
            rows: BTreeSet::new(),
            origins: BTreeMap::new(),
            requests,
            matches: BTreeMap::new(),
        }
    }

    fn restore(
        &mut self,
        text: &Rope,
        deleted: &DeletedLine,
        gap: &mut Range<usize>,
        regions: &[&RowRanges],
    ) -> Option<usize> {
        if let Some(&row) = self.origins.get(&deleted.origin) {
            return Some(row);
        }
        if regions.iter().all(|region| region.0.is_empty()) {
            return None;
        }
        let row = if deleted.row.last_rank > 0 {
            let scope = RowRanges::union(complete_rows(text, gap), regions);
            let row = Self::matches_in(&mut self.matches, &self.requests, &scope, || {
                scope.fingerprints(text)
            })
            .get(&deleted.row.fingerprint)
            .and_then(|found| {
                let row = *found.ranked.get(&deleted.row.rank)?;
                // A partial return can start with a later duplicate, and a
                // row that never left sits beside whichever copy returns
                // first. Wait until every removed copy is back.
                found
                    .ranked
                    .contains_key(&deleted.row.last_rank)
                    .then_some(row)
            })
            .filter(|row| !self.rows.contains(row));
            // Complete rows in the mapped gap were introduced while the mark
            // was hidden. Keep them eligible when another part returns later.
            if let (Some(first), Some(last)) = (scope.0.first(), scope.0.last()) {
                gap.start = gap.start.min(line_start(text, first.0));
                gap.end = gap.end.max(line_start(text, last.1));
            }
            row?
        } else {
            regions
                .iter()
                .find_map(|region| self.unique_or_ordinal(text, region, deleted))?
        };
        self.rows.insert(row);
        self.origins.insert(deleted.origin, row);
        Some(row)
    }

    fn unique_or_ordinal(
        &mut self,
        text: &Rope,
        region: &RowRanges,
        deleted: &DeletedLine,
    ) -> Option<usize> {
        if region.0.is_empty() {
            return None;
        }
        if let Some(row) = region.row_at_offset(deleted.offset)
            && !self.rows.contains(&row)
            && fingerprint(text, row) == deleted.row.fingerprint
        {
            return Some(row);
        }
        let found = Self::matches_in(&mut self.matches, &self.requests, region, || {
            region.fingerprints(text)
        })
        .get(&deleted.row.fingerprint)?;
        let mut available = found
            .first
            .iter()
            .copied()
            .filter(|row| !self.rows.contains(row));
        let row = available.next()?;
        available.next().is_none().then_some(row)
    }

    fn matches_in<'a, I: Iterator<Item = (usize, u64)>>(
        cache: &'a mut BTreeMap<RowRanges, BTreeMap<u64, MatchingRows>>,
        requests: &BTreeMap<u64, RequestedRows>,
        ranges: &RowRanges,
        rows: impl FnOnce() -> I,
    ) -> &'a BTreeMap<u64, MatchingRows> {
        if !cache.contains_key(ranges) {
            cache.insert(ranges.clone(), MatchingRows::scan(requests, rows()));
        }
        &cache[ranges]
    }
}

pub(crate) fn line_text(line: RopeSlice<'_>) -> RopeSlice<'_> {
    let end = line
        .trailing_line_break_idx(LINE_ENDING)
        .unwrap_or(line.len());
    let end = if end > 0 && line.get_byte(end) == Some(b'\n') && line.byte(end - 1) == b'\r' {
        end - 1
    } else {
        end
    };
    line.slice(..end)
}

fn fingerprint(text: &Rope, line: usize) -> u64 {
    hash_text(line_text(text.line(line, LINE_ENDING)))
}

fn hash_text(text: RopeSlice<'_>) -> u64 {
    let mut hash = std::hash::DefaultHasher::new();
    text.hash(&mut hash);
    std::hash::Hasher::finish(&hash)
}

pub(crate) fn changed_lines(old: &Rope, new: &Rope) -> (Range<usize>, Range<usize>) {
    let prefix = old
        .lines(LINE_ENDING)
        .zip(new.lines(LINE_ENDING))
        .take_while(|(a, b)| line_text(*a) == line_text(*b))
        .count();
    let old_end = old.len_lines(LINE_ENDING);
    let new_end = new.len_lines(LINE_ENDING);
    let mut old_tail = old.lines_at(old_end, LINE_ENDING);
    let mut new_tail = new.lines_at(new_end, LINE_ENDING);
    let mut suffix = 0;
    while prefix + suffix < old_end.min(new_end)
        && old_tail
            .prev()
            .zip(new_tail.prev())
            .is_some_and(|(a, b)| line_text(a) == line_text(b))
    {
        suffix += 1;
    }
    (prefix..old_end - suffix, prefix..new_end - suffix)
}

fn line_diff(
    old: &Rope,
    new: &Rope,
    old_lines: Range<usize>,
    new_lines: Range<usize>,
) -> Vec<DiffOp> {
    // Insertions and deletions need no alignment. Bound the work for wholesale changes.
    if old_lines.is_empty()
        || new_lines.is_empty()
        || old_lines.len().max(new_lines.len()) > MAX_DIFF_LINES
    {
        return vec![DiffOp::Replace {
            old_index: 0,
            old_len: old_lines.len(),
            new_index: 0,
            new_len: new_lines.len(),
        }];
    }
    let lines = |text, range: Range<usize>| {
        let text: &Rope = text;
        text.lines_at(range.start, LINE_ENDING)
            .take(range.len())
            .map(line_text)
            .collect::<Vec<_>>()
    };
    let is_long = old_lines.len() * new_lines.len() > SHORT_DIFF;
    similar::capture_diff_slices_deadline(
        Algorithm::Myers,
        &lines(old, old_lines),
        &lines(new, new_lines),
        is_long.then(|| Instant::now() + DIFF_TIME),
    )
}

/// Reserves unambiguous moved rows, then pairs remaining rows within each hunk.
fn changed_pairs(
    old: &Rope,
    new: &Rope,
    old_start: usize,
    new_start: usize,
    ops: &[DiffOp],
) -> Option<BTreeMap<usize, usize>> {
    let changed = || ops.iter().filter(|op| !matches!(op, DiffOp::Equal { .. }));
    let removed = unique_lines(old, old_start, changed().flat_map(DiffOp::old_range));
    let added = unique_lines(new, new_start, changed().flat_map(DiffOp::new_range));
    let mut pairs: BTreeMap<_, _> = removed
        .into_iter()
        .filter_map(|(text, row)| Some((row?, (*added.get(&text)?)?)))
        .collect();
    if pairs.is_empty() {
        return None;
    }
    let claimed: BTreeSet<_> = pairs.values().copied().collect();
    let remaining: Vec<_> = changed()
        .flat_map(|op| {
            let before = op
                .old_range()
                .map(|row| old_start + row)
                .filter(|row| !pairs.contains_key(row));
            let after = op
                .new_range()
                .map(|row| new_start + row)
                .filter(|row| !claimed.contains(row));
            before.zip(after)
        })
        .collect();
    pairs.extend(remaining);
    Some(pairs)
}

fn unique_lines(
    text: &Rope,
    start: usize,
    lines: impl Iterator<Item = usize>,
) -> BTreeMap<RopeSlice<'_>, Option<usize>> {
    let mut unique = BTreeMap::new();
    for line in lines {
        let absolute = start + line;
        unique
            .entry(line_text(text.line(absolute, LINE_ENDING)))
            .and_modify(|line| *line = None)
            .or_insert(Some(absolute));
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_large_unsuccessful_restoration_is_scanned_once_for_all_marks() {
        let missing = 1;
        let other_missing = 2;
        let request = |rank| RequestedRows {
            marks: 128,
            unique: rank == 0,
            ranks: if rank == 0 {
                BTreeSet::new()
            } else {
                BTreeSet::from([rank])
            },
        };
        let requests = BTreeMap::from([(missing, request(0)), (other_missing, request(3))]);
        let scope = RowRanges(vec![(0, 100_000)]);
        let visits = Cell::new(0);
        let mut cache = BTreeMap::new();
        for _ in 0..MAX_GUTTER_MARKS {
            let matches = Restorations::matches_in(&mut cache, &requests, &scope, || {
                (0..100_000).map(|row| {
                    visits.set(visits.get() + 1);
                    (row, 3)
                })
            });
            assert!(matches.is_empty());
        }
        assert_eq!(visits.get(), 100_000);
    }

    #[test]
    fn a_returning_block_stops_after_finding_the_pending_rank_and_unique_matches() {
        let requests = BTreeMap::from([
            (
                1,
                RequestedRows {
                    marks: 1,
                    unique: false,
                    ranks: BTreeSet::from([2]),
                },
            ),
            (
                2,
                RequestedRows {
                    marks: 1,
                    unique: true,
                    ranks: BTreeSet::new(),
                },
            ),
        ]);
        let visits = Cell::new(0);
        let rows = (0..100_000).map(|row| {
            visits.set(visits.get() + 1);
            (row, row as u64 % 2 + 1)
        });
        let found = MatchingRows::scan(&requests, rows);
        assert_eq!(found[&1].ranked[&2], 4);
        assert_eq!(found[&2].first, [1, 3]);
        assert_eq!(visits.get(), 5);
    }

    #[test]
    fn a_large_removal_shares_occurrence_ranks_across_marks() {
        let text = Rope::from_str(&"repeat\n".repeat(100_000));
        let mut removed = RemovedRanks {
            marked: BTreeSet::from([99_998, 99_999]),
            ranges: BTreeMap::new(),
        };
        let visits = Cell::new(0);
        let included = |_| {
            visits.set(visits.get() + 1);
            true
        };
        let hash = fingerprint(&text, 99_999);

        for index in 0..MAX_GUTTER_MARKS {
            let row = 99_998 + index % 2;
            assert_eq!(
                removed.rank(&text, 0..100_000, row, included),
                RemovedRow {
                    fingerprint: hash,
                    rank: row,
                    last_rank: 99_999,
                }
            );
        }
        assert_eq!(visits.get(), 100_002);
    }

    #[test]
    fn editing_reuses_equal_snapshots_and_evicts_old_groups_at_the_position_limit() {
        let mut marks = GutterMarks::default();
        let owner = ModuleId::literal("test.gutter");
        for index in 0..MAX_GUTTER_MARKS {
            marks
                .set(
                    &owner,
                    1,
                    0,
                    &index.to_string(),
                    Some(("Mark", GutterShape::Bar, Tone::Normal)),
                )
                .unwrap();
        }
        let key = EditKey {
            start: 0,
            removed: (MAX_GROUP_CHANGES, 1),
            inserted: (0, 0),
        };
        let splice = Splice {
            before: 0..MAX_GROUP_CHANGES,
            after: 0..0,
        };
        for byte in 0..MAX_GROUP_CHANGES {
            for anchor in marks.owners.values_mut().flatten() {
                anchor.position = Position::Live(byte);
            }
            marks.remember(key, false, true, Some(&splice));
        }
        assert_eq!(marks.saved_positions, MAX_SAVED_POSITIONS);
        // A new distinct snapshot evicts the oldest complete group.
        marks.remember(key, false, true, Some(&splice));
        assert_eq!(marks.history.len(), 1);
        assert_eq!(marks.saved_positions, MAX_GUTTER_MARKS);
        marks.remember(key, false, true, Some(&splice));
        assert_eq!(marks.saved_positions, MAX_GUTTER_MARKS);
        drop(marks.pop_edit());
        assert_eq!(marks.saved_positions, MAX_GUTTER_MARKS);
        drop(marks.pop_edit());
        assert_eq!(marks.saved_positions, 0);
    }

    #[test]
    fn typing_at_a_gap_keeps_only_affected_positions() {
        let mut marks = GutterMarks::default();
        let owner = ModuleId::literal("test.gutter");
        for index in 0..MAX_GUTTER_MARKS {
            marks
                .set(
                    &owner,
                    1,
                    0,
                    &index.to_string(),
                    Some(("Mark", GutterShape::Bar, Tone::Normal)),
                )
                .unwrap();
        }

        let original = Rope::from_str("repeat\nTAIL");
        let tail = Rope::from_str("TAIL");
        marks.remap(&original, &tail, Some((0..7, 0)));
        let mut text = tail.clone();
        for byte in 0..MAX_GROUP_CHANGES {
            let mut next = text.clone();
            next.insert(byte, "x");
            marks.remap(&text, &next, Some((byte..byte, byte + 1)));
            text = next;
        }
        assert_eq!(marks.history.len(), 2);
        assert_eq!(marks.saved_positions, 2 * MAX_GUTTER_MARKS);
        assert!(marks.visible().is_empty());

        marks.remap(&text, &tail, Some((0..MAX_GROUP_CHANGES, 0)));
        assert_eq!(marks.saved_positions, MAX_GUTTER_MARKS);
        marks.remap(&tail, &original, Some((0..0, 7)));
        assert_eq!(marks.saved_positions, 0);
        assert_eq!(marks.visible().len(), MAX_GUTTER_MARKS);
    }

    #[test]
    fn revision_snapshots_and_anchored_marks_clear_independently() {
        let owner = ModuleId::literal("test.gutter");
        let mut marks = GutterMarks::default();
        marks
            .set(
                &owner,
                1,
                0,
                "bookmark",
                Some(("Bookmark", GutterShape::Bar, Tone::Normal)),
            )
            .unwrap();
        let snapshot = || {
            vec![(
                GutterMark {
                    line: 2,
                    kind: "coverage".into(),
                    description: "Covered".into(),
                    shape: GutterShape::Bar,
                },
                Tone::Info,
            )]
        };
        assert!(
            marks
                .set_snapshot(&owner, "coverage", snapshot(), 1)
                .is_err()
        );
        marks
            .set_snapshot(&owner, "coverage", snapshot(), 2)
            .unwrap();
        assert_eq!(marks.visible().len(), 2);
        // Another snapshot of the same owner takes no part of the first one away.
        marks.set_snapshot(&owner, "tests", snapshot(), 2).unwrap();
        assert_eq!(marks.visible().len(), 3);
        marks.set_snapshot(&owner, "tests", Vec::new(), 2).unwrap();
        marks.clear_owner(&owner);
        assert_eq!(marks.visible()[0].mark.kind, "coverage");
        marks
            .set_snapshot(&owner, "coverage", Vec::new(), 2)
            .unwrap();
        assert!(marks.visible().is_empty());
        marks
            .set(
                &owner,
                1,
                0,
                "bookmark",
                Some(("Bookmark", GutterShape::Bar, Tone::Normal)),
            )
            .unwrap();
        marks
            .set_snapshot(&owner, "coverage", snapshot(), 2)
            .unwrap();
        marks.remap(&Rope::from_str("a\nb"), &Rope::from_str("a\nc"), None);
        assert_eq!(marks.visible().len(), 1);
        assert_eq!(marks.visible()[0].mark.kind, "bookmark");
    }

    #[test]
    fn anchor_batches_defer_combining_large_snapshots_until_read() {
        let owner = ModuleId::literal("test.coverage");
        let mut marks = GutterMarks::default();
        let snapshot = (1..=10_000)
            .map(|line| {
                (
                    GutterMark {
                        line,
                        kind: "coverage".into(),
                        description: "Covered".into(),
                        shape: GutterShape::Bar,
                    },
                    Tone::Info,
                )
            })
            .collect();
        marks
            .set_snapshot(&owner, "coverage", snapshot, 10_000)
            .unwrap();
        let before = marks.visible();
        let git = ModuleId::literal("test.changes");
        for line in 1..=MAX_GUTTER_MARKS {
            marks
                .set(
                    &git,
                    line,
                    0,
                    "changed",
                    Some(("Changed", GutterShape::Bar, Tone::Normal)),
                )
                .unwrap();
            assert!(marks.visible.get().is_none());
        }
        let after = marks.visible();
        assert_eq!(before.len(), 10_000);
        assert_eq!(after.len(), 10_000 + MAX_GUTTER_MARKS);
        assert_eq!(after[0].owner, git);
        assert_eq!(after[1].owner, owner);
        assert!(Rc::ptr_eq(&after, &marks.visible()));
    }
}
