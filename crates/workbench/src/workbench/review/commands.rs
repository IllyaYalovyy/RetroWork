//! What the user can do in a review: go from change to change, undo and check
//! changes, and choose how the texts are shown.

use gpui::component::input::{EditorState, RopeExt as _};
use retrowork_platform::{
    changes::{LineChange, Staged, Version, Whitespace, line_after, settle, undo_changes},
    counted,
    review::{Boxes, FileChange, ReviewCommand},
};

use super::*;

const NO_OTHER_PLACE: &str = "The code at the caret is in no other place of the review";

/// The lines that are selected in `state`, or that of the caret. A line that
/// the selection only ends before is not selected.
fn selected_lines(state: &EditorState) -> Range<usize> {
    let text = state.text();
    let selection = state.selected_range();
    let line = |offset| text.offset_to_point(offset).row;
    let first = line(selection.start);
    let last = line(selection.end.max(selection.start + 1) - 1);
    first..last.max(first) + 1
}

impl ReviewView {
    /// Which change of all that are not hidden the user is at, if at one,
    /// counted from one, and how many there are.
    pub(super) fn place(&self) -> Option<(Option<usize>, usize)> {
        let changes = |id: &String| self.files[id].shown_changes().count();
        let count = self.order.iter().map(changes).sum();
        let at = self.spot().and_then(|(index, line)| {
            let before: usize = self.order[..index].iter().map(changes).sum();
            let file = &self.files[&self.order[index]];
            let change = file.layout.change_at_new(line)?;
            let within = file.shown_changes().position(|shown| shown == change)?;
            Some(before + within + 1)
        });
        (count > 0).then_some((at, count))
    }

    /// Which of the lines that use something the user is at, if at one, counted
    /// from one.
    pub(super) fn use_place(&self) -> Option<usize> {
        let (index, line) = self.spot()?;
        let lines = |id: &String| {
            self.files[id]
                .uses
                .as_ref()
                .map_or(&[][..], |uses| &uses.lines)
        };
        let within = lines(&self.order[index])
            .iter()
            .position(|used| *used == line)?;
        let before: usize = self.order[..index].iter().map(|id| lines(id).len()).sum();
        Some(before + within + 1)
    }

    /// The change or the use after the user, or before, and whether it is on
    /// from the other end of the review. Collapsed files are left out.
    fn neighbor(&self, forward: bool) -> Option<(Goal, bool)> {
        let stops = |index: usize| {
            let file = &self.files[&self.order[index]];
            if file.collapsed {
                Vec::new()
            } else {
                file.stops()
            }
        };
        let goal = |index: usize, stop: &Range<usize>| {
            Goal::new(self.order[index].clone(), Some(stop.start))
        };
        let (current, line) = self.current()?;
        let line = line.unwrap_or(0);
        let here = self.files[&self.order[current]].stop_at(line);
        let near = stops(current);
        let mut others = near.iter().filter(|stop| **stop != here);
        let next = if forward {
            others.find(|stop| stop.start >= here.end)
        } else {
            others.rfind(|stop| stop.end <= here.start)
        };
        if let Some(next) = next {
            return Some((goal(current, next), false));
        }
        // The rest of the files in the direction, and then those from the
        // other end up to this one.
        let count = self.order.len();
        (1..=count)
            .map(|step| {
                let step = if forward { step } else { count - step };
                let index = (current + step) % count;
                let wrapped = if forward {
                    index <= current
                } else {
                    index >= current
                };
                (index, wrapped)
            })
            .find_map(|(index, wrapped)| {
                let stops = stops(index);
                let stop = if forward { stops.first() } else { stops.last() };
                Some((goal(index, stop?), wrapped))
            })
    }

    /// The next place with something unchecked, once `lines` of the file `id`
    /// are checked, or all of it. After the last file the search goes on with
    /// the first one.
    fn next_unchecked(&self, id: &str, lines: Option<&Range<usize>>) -> Option<Goal> {
        let current = self.order.iter().position(|file| file == id)?;
        let mut places = Vec::new();
        for (index, id) in self.order.iter().enumerate() {
            let file = &self.files[id];
            if file.change() == FileChange::Unchanged {
                continue;
            }
            if file.checks.is_empty() {
                let left = file.state != Staged::Yes && index != current;
                places.extend(left.then_some((index, None)));
                continue;
            }
            let left = file.shown_changes().filter(|change| {
                let touched = |lines| file.layout.changes[*change].touches(lines);
                let now = index == current && lines.is_none_or(touched);
                file.checks[*change] != Staged::Yes && !now
            });
            places.extend(left.map(|change| {
                let line = file.layout.changes[change].new.start;
                (index, Some(line))
            }));
        }
        let here = (current, lines.map(|lines| lines.start));
        let (index, line) = (places.iter().find(|place| **place > here)).or(places.first())?;
        Some(Goal::new(self.order[*index].clone(), *line))
    }

    /// The file at the top of the window.
    fn first_in_view(&self) -> Option<usize> {
        let top = self.scroll.top();
        (self.sections.iter()).position(|section| section.rows_end() > top)
    }

    /// The file the user is in and the line, unless it left the review.
    pub(super) fn spot(&self) -> Option<(usize, usize)> {
        let spot = self.spot.as_ref()?;
        let index = self.order.iter().position(|id| *id == spot.file)?;
        Some((index, spot.line))
    }

    /// The file the user is in and the line. After it left the review it is
    /// the file at the top of the window, which the user is not in yet.
    fn current(&self) -> Option<(usize, Option<usize>)> {
        (self.spot())
            .map(|(index, line)| (index, Some(line)))
            .or_else(|| Some((self.first_in_view()?, None)))
    }

    /// Goes on to the next file when the one that the user is in has just left
    /// the review. `before` is the order of the files until now. The review
    /// scrolls there only if the file that left was in view.
    pub(super) fn leave_gone_file(&mut self, before: &[String]) {
        let gone = (self.spot.as_ref())
            .and_then(|spot| before.iter().position(|id| *id == spot.file))
            .filter(|at| !self.order.contains(&before[*at]));
        let Some(at) = gone else {
            return;
        };
        let (top, end) = (self.scroll.top(), self.scroll.top() + self.scroll.height());
        let seen = (self.sections.get(at))
            .is_some_and(|section| section.top < end && section.rows_end() > top);
        let next = (before[at..].iter())
            .find(|id| self.order.contains(id))
            .or(self.order.last())
            .cloned();
        self.spot = next.clone().map(|file| Spot {
            line: (self.files.get(&file))
                .and_then(FileView::first_change)
                .map_or(0, |change| change.new.start),
            file,
            old: None,
        });
        if self.goal.is_none() {
            self.goal = next.map(|file| Goal {
                shown: !seen,
                ..Goal::new(file, None)
            });
        }
    }

    /// The file after the one the user is in, or before.
    fn neighbor_file(&self, forward: bool) -> Option<Goal> {
        let (current, line) = self.current()?;
        let count = self.order.len();
        let next = match line {
            None if forward => current,
            _ if forward => current + 1,
            _ => current + count - 1,
        };
        Some(Goal::new(self.order[next % count].clone(), None))
    }
}

impl Workbench {
    /// Carries out `command` in the review in front, if there is one.
    pub(in crate::workbench) fn run_review_command(
        &mut self,
        command: ReviewCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = self.platform.shell();
        let group = shell.editor_groups().focused().id();
        if let Some(document) = shell.front_document().map(|document| document.id) {
            self.review_command_in((group, document), command, window, cx);
        }
    }

    pub(super) fn review_command_in(
        &mut self,
        key: ReviewKey,
        command: ReviewCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.reviews.get_mut(&key) else {
            return;
        };
        let goes = matches!(
            command,
            ReviewCommand::NextChange
                | ReviewCommand::PreviousChange
                | ReviewCommand::NextFile
                | ReviewCommand::PreviousFile
        );
        if goes && !review.focus.contains_focused(window, cx) {
            // The keyboard was elsewhere, such as in the list of files.
            review.focus.focus(window, cx);
        }
        match command {
            ReviewCommand::NextChange | ReviewCommand::PreviousChange => {
                let forward = command == ReviewCommand::NextChange;
                match review.neighbor(forward) {
                    Some((goal, wrapped)) => {
                        review.goal = Some(goal);
                        if wrapped {
                            let message = if forward {
                                "Went on from the first change"
                            } else {
                                "Went on from the last change"
                            };
                            self.platform.shell_mut().set_status(message);
                        }
                    }
                    None => (self.platform.shell_mut()).set_status("There are no changes to go to"),
                }
            }
            ReviewCommand::NextFile | ReviewCommand::PreviousFile => {
                let goal = review.neighbor_file(command == ReviewCommand::NextFile);
                review.goal = goal;
            }
            ReviewCommand::OtherPlace => {
                let old = review.spot.as_ref().and_then(|spot| spot.old);
                let here = review.spot().and_then(|(index, line)| {
                    let (part, nth, came) =
                        review.files[&review.order[index]].moved_at(line, old)?;
                    Some((part.clone(), nth, came))
                });
                match here {
                    Some((part, nth, came)) => self.go_to_other_place(key, &part, nth, came),
                    None => self.platform.shell_mut().set_status(NO_OTHER_PLACE),
                }
            }
            ReviewCommand::ToggleFile => {
                let Some((index, line)) = review.spot() else {
                    return;
                };
                let id = review.order[index].clone();
                let file = review.files.get_mut(&id).expect("every file has a view");
                if file.collapsed {
                    // Going to a line opens its file.
                    review.goal = Some(Goal::new(id, Some(line)));
                } else {
                    file.collapsed = true;
                }
            }
            ReviewCommand::ToggleSides => {
                let other = match review.sides() {
                    Sides::Split => Sides::Unified,
                    Sides::Unified => Sides::Split,
                };
                self.choose_sides(other);
            }
            ReviewCommand::ToggleUnchanged => {
                review.unchanged = !review.unchanged;
                for file in review.files.values_mut() {
                    file.set_unchanged(review.unchanged);
                }
            }
            ReviewCommand::ToggleWhitespace => {
                let shown = self.review_model(key).map(|model| model.whitespace);
                let next = match shown.unwrap_or_default() {
                    Whitespace::Compared => Whitespace::Ignored,
                    Whitespace::Ignored => Whitespace::Compared,
                };
                let event = ReviewEvent::ShowWhitespace(next).into();
                self.view_event(&ViewTarget::Document(key.1), event, window, cx);
            }
            ReviewCommand::ToggleReviewed => self.toggle_reviewed(key, window, cx),
            ReviewCommand::HideUses => {
                let event = ReviewEvent::HideUses.into();
                self.view_event(&ViewTarget::Document(key.1), event, window, cx);
            }
            ReviewCommand::RevertChange | ReviewCommand::StageChange => {
                if let Some((id, lines)) = self.chosen_lines(key, cx) {
                    if command == ReviewCommand::RevertChange {
                        self.revert_lines(key, &id, lines, window, cx);
                    } else if self.check_lines(key, &id, lines.clone(), window, cx) {
                        self.go_on(key, &id, Some(&lines));
                    }
                } else if let Some(id) = self.file_without_editor(key)
                    && command == ReviewCommand::StageChange
                {
                    if self.check_file(key, &id, window, cx) {
                        self.go_on(key, &id, None);
                    }
                } else {
                    (self.platform.shell_mut())
                        .set_status("Place the caret in a change of the review first");
                }
            }
        }
        cx.notify();
    }

    /// Goes to where line `nth` of the code `part` was if it `came` from there,
    /// or to where it is now.
    pub(super) fn go_to_other_place(
        &mut self,
        key: ReviewKey,
        part: &MovedPart,
        nth: usize,
        came: bool,
    ) {
        let Some(review) = self.reviews.get_mut(&key) else {
            return;
        };
        let other = part.lines[nth].other;
        let there = (part.file.as_ref()).and_then(|id| Some((id, review.files.get(id)?)));
        let Some((id, file)) = there else {
            (self.platform.shell_mut())
                .set_status(format!("You reviewed {}, so it is hidden", part.path));
            return;
        };
        let changes = &file.layout.changes;
        let (old, line) = if !came {
            (None, file.line_now(other))
        } else if file.panes == Panes::Old {
            // The text of a deleted file is there itself.
            (None, Some(other))
        } else if let Some(change) = changes.iter().find(|change| change.old.contains(&other)) {
            // Code that is gone stands beside the line that comes after it now.
            (Some(other), Some(change.new.start))
        } else {
            (None, line_after(changes, other))
        };
        if line.is_some() {
            let goal = Goal::new(id.clone(), line);
            review.goal = Some(Goal { old, ..goal });
        } else {
            self.platform.shell_mut().set_status(NO_OTHER_PLACE);
        }
    }

    /// The file with the caret, and the lines of its working text to act on:
    /// the selected ones, or the whole change at the caret.
    fn chosen_lines(&self, key: ReviewKey, cx: &App) -> Option<(String, Range<usize>)> {
        let active = self.platform.shell().active_document()?.id;
        let review = self.reviews.get(&key)?;
        let (id, file) = (review.files.iter()).find(|(_, file)| file.document == Some(active))?;
        let state = self.source_editors.get(&active)?.input.read(cx);
        let lines = selected_lines(state);
        if !state.selected_range().is_empty() {
            return (!file.changes_in(&lines).is_empty()).then(|| (id.clone(), lines));
        }
        let change = file.layout.change_at_new(lines.start)?;
        Some((id.clone(), file.layout.changes[change].new.clone()))
    }

    /// The file that the user is at, if it has no text to place the caret in.
    fn file_without_editor(&self, key: ReviewKey) -> Option<String> {
        let review = self.reviews.get(&key)?;
        let id = &review.order[review.spot()?.0];
        matches!(review.files[id].panes, Panes::Old | Panes::Message).then(|| id.clone())
    }

    /// What the document of the review `key` shows now.
    fn review_model(&self, key: ReviewKey) -> Option<Rc<ReviewModel>> {
        match self.platform.document_content(key.1) {
            Some(ViewContent::Review(model)) => Some(model),
            _ => None,
        }
    }

    /// Goes to what is still to be reviewed after the user reviewed `lines` of
    /// the file `id`, or all of it. One key reviews change after change.
    fn go_on(&mut self, key: ReviewKey, id: &str, lines: Option<&Range<usize>>) {
        let reviews = (self.review_model(key)).is_some_and(|model| model.boxes == Boxes::Review);
        let Some(review) = self.reviews.get_mut(&key).filter(|_| reviews) else {
            return;
        };
        match review.next_unchecked(id, lines) {
            Some(goal) => review.goal = Some(goal),
            None => (self.platform.shell_mut()).set_status("You reviewed every change"),
        }
    }

    /// Shows what was reviewed, or only what is left.
    fn toggle_reviewed(&mut self, key: ReviewKey, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.review_model(key);
        match model.filter(|model| model.boxes == Boxes::Review) {
            Some(model) => {
                let event = ReviewEvent::ShowReviewed(model.hides_reviewed).into();
                self.view_event(&ViewTarget::Document(key.1), event, window, cx);
            }
            None => (self.platform.shell_mut())
                .set_status("Compare with an older commit to mark changes as reviewed"),
        }
    }

    /// Checks all of the file `id`, or takes the checks from it when it has
    /// all. Returns whether it is checked now.
    pub(super) fn check_file(
        &mut self,
        key: ReviewKey,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let view = (self.reviews.get(&key)).and_then(|review| review.files.get(id));
        let Some(view) = view else { return false };
        let checks = view.state != Staged::Yes;
        if checks && let Some(first) = view.undecided.first() {
            let count = counted(view.undecided.len(), "conflict");
            let line = first.conflict.lines.start;
            (self.platform.shell_mut()).set_status(format!("Decide the {count} in the file first"));
            if let Some(review) = self.reviews.get_mut(&key) {
                review.goal = Some(Goal::new(id.to_owned(), Some(line)));
            }
            return false;
        }
        let (file, lines) = (id.to_owned(), None);
        let event = if checks {
            ReviewEvent::Check { file, lines }
        } else {
            ReviewEvent::Uncheck { file, lines }
        };
        self.view_event(&ViewTarget::Document(key.1), event.into(), window, cx);
        checks
    }

    /// Undoes a change of the file `id`.
    pub(super) fn revert_change(
        &mut self,
        key: ReviewKey,
        id: &str,
        change: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = (self.reviews.get(&key)).and_then(|review| review.files.get(id));
        let change = file.and_then(|file| file.layout.changes.get(change));
        if let Some(lines) = change.map(|change| change.new.clone()) {
            self.revert_lines(key, id, lines, window, cx);
        }
    }

    /// Undoes what changed in `lines` of the working text. A conflict there gets
    /// back what the file had before the merge.
    fn revert_lines(
        &mut self,
        key: ReviewKey,
        id: &str,
        lines: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_file(key, id, window, cx, |file| {
            file.file()?.base.as_ref()?;
            let conflicts: Vec<_> = (file.undecided.iter())
                .map(|undecided| &undecided.conflict)
                .filter(|conflict| conflict.lines.start < lines.end)
                .filter(|conflict| lines.start < conflict.lines.end)
                .cloned()
                .collect();
            if conflicts.is_empty() {
                undo_changes(&file.base, &file.text, &file.changes_in(&lines))
            } else {
                settle(&file.text, &conflicts, Version::Ours)
            }
        });
    }

    /// Makes one edit in the editor of the file `id`, which can be undone there.
    /// `edit` tells the bytes of the shown text to replace, and what comes there.
    /// The caret goes to the place, and is there again after an undo.
    pub(super) fn edit_file(
        &mut self,
        key: ReviewKey,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&FileView) -> Option<(Range<usize>, String)>,
    ) {
        let file = (self.reviews.get(&key)).and_then(|review| review.files.get(id));
        let Some(file) = file else { return };
        let session = file
            .document
            .and_then(|document| self.platform.shell().document(document))
            .and_then(|document| document.provider.session())
            .filter(|session| !session.edits_protected());
        let editor = (file.document).and_then(|document| self.source_editors.get(&document));
        let (Some(_), Some(editor)) = (session, editor) else {
            let message = "The file cannot be edited now";
            self.platform.shell_mut().set_status(message);
            return;
        };
        let input = editor.input.clone();
        // The next frame shows a text that came in between.
        if *input.read(cx).text() != *file.text {
            return;
        }
        if let Some((range, text)) = edit(file) {
            input.update(cx, |state, cx| {
                let start = range.start;
                state.set_selected_range(start..start, cx);
                sources::exchange(state, range, text, window, cx);
                state.set_selected_range(start..start, cx);
                state.focus(window, cx);
            });
        }
    }

    /// Checks a change of the file `id`, or takes the check that it has.
    pub(super) fn check_change(
        &mut self,
        key: ReviewKey,
        id: &str,
        change: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = (self.reviews.get(&key)).and_then(|review| review.files.get(id));
        let change = file.and_then(|file| file.layout.changes.get(change));
        if let Some(lines) = change.map(|change| change.new.clone()) {
            self.check_lines(key, id, lines, window, cx);
        }
    }

    /// Checks what changed in `lines` of the working text, or takes the checks
    /// from these changes when all of them have one. A change that stands for
    /// hidden ones acts for them too. Returns whether they are checked now.
    fn check_lines(
        &mut self,
        key: ReviewKey,
        id: &str,
        lines: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let review = self.reviews.get(&key);
        let file = review.and_then(|review| Some((review, review.files.get(id)?)));
        let is_merged = |file: &FileView| file.file().is_some_and(|file| file.merged.is_some());
        if file.is_some_and(|(_, file)| is_merged(file)) {
            // Such a file is decided as a whole.
            return self.check_file(key, id, window, cx);
        }
        let Some((review, file)) = file.filter(|(_, file)| !file.checks.is_empty()) else {
            let message = "Changes cannot be checked here";
            self.platform.shell_mut().set_status(message);
            return false;
        };
        let changes = &file.layout.changes;
        let touched: Vec<_> = (0..changes.len())
            .filter(|change| changes[*change].touches(&lines))
            .collect();
        if touched.is_empty() {
            return false;
        }
        let checks = (touched.iter()).any(|change| file.checks[*change] != Staged::Yes);
        let side = |change: &LineChange| if checks { &change.new } else { &change.old }.clone();
        let mut chosen = BTreeMap::new();
        for (index, change) in (touched.iter())
            // Some lines of a change are not what the others repeat.
            .filter(|change| changes[**change].part(&lines) == changes[**change])
            .filter_map(|change| file.stands_for.get(change))
            .flatten()
        {
            let id = &review.order[*index];
            let lines = side(&review.files[id].layout.changes[*change]);
            let all: &mut Vec<_> = chosen.entry(id.clone()).or_default();
            all.push(lines);
        }
        (chosen.entry(id.to_owned()).or_default()).extend(if checks {
            vec![lines]
        } else {
            touched
                .iter()
                .map(|change| side(&changes[*change]))
                .collect()
        });
        for (file, lines) in chosen {
            let lines = Some(lines);
            let event = if checks {
                ReviewEvent::Check { file, lines }
            } else {
                ReviewEvent::Uncheck { file, lines }
            };
            self.view_event(&ViewTarget::Document(key.1), event.into(), window, cx);
        }
        checks
    }
}
