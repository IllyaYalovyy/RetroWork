//! The second view of a source document that both editor groups show.
//!
//! A document has one editor that holds its undo history and reports to its
//! editing session. It is in the group the user works in when that group shows
//! the document in front, and else in a group that does, so that text a tool
//! puts in the session reaches the screen. The other group shows a mirror: a
//! read-only editor with its own caret and scrolling, into which each batch of
//! edits is copied as one change. When the editor with the history moves to
//! the mirror's group, the two editors trade groups, carets and scrolling, so
//! that typing and undo always reach the one history. A view whose tab is
//! behind another keeps its caret and scrolling for when it is shown again.

use super::*;
use gpui::{MouseUpEvent, Point, component::input::InputEdit};

/// What one view shows of its text: the selection, the end the caret is at,
/// and how far it is scrolled.
#[derive(Clone)]
pub(super) struct ViewState {
    selection: Range<usize>,
    reversed: bool,
    scroll: Point<Pixels>,
}

impl SourceEditor {
    /// What this editor shows, with a scroll position it was given in place
    /// of the one it reports until it is drawn again.
    pub(super) fn view_state(&self, cx: &App) -> ViewState {
        let state = self.input.read(cx);
        ViewState {
            selection: state.selected_range(),
            reversed: state.is_selection_reversed(),
            scroll: (self.pending_scroll).unwrap_or_else(|| state.scroll_offset()),
        }
    }

    /// Shows `view` in this editor without giving it the keyboard. The scroll
    /// position is applied when the editor is next laid out, so the editor
    /// does not scroll to the caret instead.
    pub(super) fn show_view(&mut self, view: ViewState, cx: &mut App) {
        self.input.update(cx, |state, cx| {
            state.set_selected_range_with_direction(view.selection, view.reversed, cx);
            state.set_scroll_offset(view.scroll, cx);
        });
        self.pending_scroll = Some(view.scroll);
    }
}

/// The bytes that a batch of edits replaced in the text before the batch, and
/// the bytes of the text after the batch that took their place. Each edit is
/// given in the text that the edits before it left. `None` for no edits.
fn combined_edit<'a>(
    edits: impl IntoIterator<Item = &'a InputEdit>,
) -> Option<(Range<usize>, Range<usize>)> {
    let mut combined: Option<(Range<usize>, Range<usize>)> = None;
    for edit in edits {
        let (start, old_end, new_end) = (edit.start_byte, edit.old_end_byte, edit.new_end_byte);
        combined = Some(match combined {
            None => (start..old_end, start..new_end),
            Some((before, after)) => {
                // Outside the changed bytes, the text after an edit lines up
                // with the text before the batch.
                let first = after.start.min(start);
                let old_start = before.start - (after.start - first);
                let (old_end, new_end) = if old_end >= after.end {
                    (before.end + (old_end - after.end), new_end)
                } else {
                    (before.end, after.end + new_end - old_end)
                };
                (old_start..old_end, first..new_end)
            }
        });
    }
    combined
}

/// Where `offset` is after the bytes `old` were replaced with `inserted` bytes.
/// An offset inside the replaced bytes stays as far into the new ones as fits.
fn moved(offset: usize, old: &Range<usize>, inserted: usize) -> usize {
    if offset <= old.start {
        offset
    } else if offset >= old.end {
        offset - old.end + old.start + inserted
    } else {
        old.start + (offset - old.start).min(inserted)
    }
}

/// Copies a batch of edits made in another view into `mirror` as one change.
/// The mirror's selection and scrolling stay where they were in the text
/// around the change. A mirror whose text does not match the text before the
/// batch takes the whole text after it.
pub(super) fn mirror_edits(
    mirror: &mut SourceEditor,
    edits: &[(InputEdit, Rope)],
    window: &mut Window,
    cx: &mut App,
) {
    let (Some((old, new)), Some((_, after))) = (
        combined_edit(edits.iter().map(|(edit, _)| edit)),
        edits.last(),
    ) else {
        return;
    };
    let view = mirror.view_state(cx);
    let inserted = new.len();
    let matches = mirror.input.read(cx).text().len() + inserted == after.len() + old.len();
    let view = ViewState {
        selection: moved(view.selection.start, &old, inserted)
            ..moved(view.selection.end, &old, inserted),
        ..view
    };
    mirror.input.update(cx, |state, cx| {
        if matches {
            state.set_selected_range(old, cx);
            state.replace(after.slice(new).to_string(), window, cx);
        } else {
            state.set_value(after.to_string(), window, cx);
        }
    });
    mirror.show_view(view, cx);
}

impl Workbench {
    /// Puts each source editor in a group that shows its document, before the
    /// groups are drawn.
    ///
    /// The editor with the history goes to the group with the focus when that
    /// group shows its document in front, and else to a group that does; it
    /// stays while the left button is held, which would break a drag
    /// selection. When its view closes it goes to the view that stays. Moving,
    /// it takes the caret and scrolling of the view it goes to, from the mirror
    /// or from what that view kept, and leaves its own to the view it leaves.
    pub(in crate::workbench) fn settle_views(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = self.platform.shell();
        self.source_editors
            .retain(|id, _| shell.document(*id).is_some());
        let groups = shell.editor_groups();
        let focused = groups.focused();
        let shows = |group: GroupId, id: DocumentId| {
            (groups.group(group)).is_some_and(|group| group.tabs().contains(&id))
        };
        let in_front = |id: DocumentId| {
            (Some(focused).filter(|group| group.active() == Some(id)))
                .or_else(|| {
                    groups
                        .groups()
                        .iter()
                        .find(|group| group.active() == Some(id))
                })
                .map(EditorGroup::id)
        };
        for (&id, live) in &mut self.source_editors {
            let mut mirror = (self.mirrors.remove(&id))
                .filter(|mirror| mirror.group != live.group && shows(mirror.group, id));
            live.other_view = (live.other_view.take())
                .filter(|(group, _)| mirror.is_none() && *group != live.group && shows(*group, id));
            let target = if !shows(live.group, id) {
                (groups.groups().iter())
                    .map(EditorGroup::id)
                    .find(|group| shows(*group, id))
            } else if self.document_pressed {
                None
            } else {
                in_front(id)
            };
            if let Some(target) = target.filter(|target| *target != live.group) {
                let (left, kept) = (live.view_state(cx), shows(live.group, id));
                match mirror.take() {
                    Some(mut other) => {
                        live.show_view(other.view_state(cx), cx);
                        if kept {
                            other.group = live.group;
                            other.show_view(left, cx);
                            mirror = Some(other);
                        }
                    }
                    None => {
                        if let Some((_, view)) = live.other_view.take() {
                            live.show_view(view, cx);
                        }
                        live.other_view = kept.then_some((live.group, left));
                    }
                }
                live.group = target;
            }
            if let Some(mirror) = mirror {
                // Keyboard input to a read-only mirror would be lost.
                if !self.document_pressed
                    && live.group == focused.id()
                    && mirror.input.read(cx).focus_handle(cx).is_focused(window)
                {
                    live.input.update(cx, |input, cx| input.focus(window, cx));
                }
                self.mirrors.insert(id, mirror);
            }
        }
    }

    /// Ends the hold of the left button that keeps the editors in place, on
    /// any release of it in the window.
    pub(in crate::workbench) fn watch_document_release(
        &self,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let owner = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = owner.update(cx, |this, cx| {
                            if std::mem::take(&mut this.document_pressed) {
                                cx.notify();
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(start: usize, old_end: usize, new_end: usize) -> InputEdit {
        // Only the byte offsets matter here.
        let unused = gpui::component::input::Point::new(0, 0);
        InputEdit {
            start_byte: start,
            old_end_byte: old_end,
            new_end_byte: new_end,
            start_position: unused,
            old_end_position: unused,
            new_end_position: unused,
        }
    }

    /// Applies `edits` to `text` one after another, as the editor reports them.
    fn apply(text: &str, edits: &[(usize, usize, &str)]) -> (String, Vec<InputEdit>) {
        let mut text = text.to_owned();
        let mut reported = Vec::new();
        for &(start, old_end, new) in edits {
            text.replace_range(start..old_end, new);
            reported.push(edit(start, old_end, start + new.len()));
        }
        (text, reported)
    }

    /// The combined change turns the text before the batch into the text
    /// after it, for edits before, after, inside and around earlier ones.
    #[test]
    fn a_batch_of_edits_combines_into_one_change() {
        let before = "0123456789";
        for edits in [
            vec![(2, 4, "ab")],
            vec![(2, 2, "x"), (3, 3, "y")],
            vec![(8, 9, ""), (1, 2, "long")],
            vec![(1, 2, "A"), (7, 9, "BBB")],
            vec![(4, 6, "abcd"), (5, 6, "")],
            vec![(4, 5, "z"), (2, 8, "W")],
            vec![(3, 3, "ab"), (3, 5, "")],
        ] {
            let (after, reported) = apply(before, &edits);
            let (old, new) = combined_edit(&reported).unwrap();
            let mut rebuilt = before.to_owned();
            rebuilt.replace_range(old, &after[new]);
            assert_eq!(rebuilt, after, "{edits:?}");
        }
        assert_eq!(combined_edit(&[]), None);
    }

    /// Offsets before a change stay, offsets after it shift by its growth and
    /// offsets inside it stay as far in as the new bytes reach.
    #[test]
    fn an_offset_moves_with_the_change_around_it() {
        let old = 4..8;
        let moved: Vec<_> = [0, 4, 5, 7, 8, 12]
            .into_iter()
            .map(|offset| moved(offset, &old, 2))
            .collect();
        assert_eq!(moved, [0, 4, 5, 6, 6, 10]);
    }
}
