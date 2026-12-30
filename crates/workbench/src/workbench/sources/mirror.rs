//! The second view of a source document that both editor groups show.
//!
//! A document has one editor that holds its undo history and reports to its
//! editing session. It is in the group the user works in when that group shows
//! the document in front, and else in a group that does, so that text a tool
//! puts in the session reaches the screen. The other group shows a mirror: a
//! read-only editor with its own caret and scrolling, into which each batch of
//! edits is copied as one change. When the editor with the history moves to
//! the mirror's place, the two editors trade places, carets and scrolling, so
//! that typing and undo always reach the one history. A view that is behind
//! another keeps its caret and scrolling for when it is shown again.
//!
//! A review shows its files with the same editors. A file that also has a tab
//! has one view in the review and one in the tab.

use super::{exchange::Screen, *};
use gpui::{MouseUpEvent, Point, component::input::InputEdit};
use retrowork_platform::SourceStyle;

/// The most lines that stay above the caret when the editor scrolls to it.
const LINES_ABOVE: f64 = 8.;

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

    /// Takes what the view at `place` showed when it was last in front.
    pub(super) fn take_view(&mut self, place: Place) -> Option<ViewState> {
        let index = (self.other_views.iter()).position(|(other, _)| *other == place)?;
        Some(self.other_views.swap_remove(index).1)
    }

    /// Removes what a review added, once another view shows this editor.
    fn undress(&mut self, window: &mut Window, cx: &mut App) {
        if self.place.review.is_none()
            && let Some(dressing) = self.dressing.take()
        {
            dressing.remove(window, cx);
        }
    }

    /// Whether the line with the caret was on screen when the editor was last
    /// laid out.
    pub(super) fn shows_caret(&self, cx: &App) -> bool {
        let state = self.input.read(cx);
        caret_in_view(state, state.scroll_y_f64())
    }

    /// Scrolls to the caret when the editor is next laid out. Text of
    /// `font_size` pixels is assumed until the editor was laid out.
    pub(super) fn reveal_caret(&mut self, font_size: u32, cx: &mut App) {
        let wraps = self.look.is_some_and(|look| look.soft_wrap);
        (self.input).update(cx, |state, cx| {
            // How many rows the lines above it take is not known yet. The first
            // layout brings the caret on the screen by itself.
            if !wraps || state.line_height().is_some() {
                scroll_to_caret(state, font_size, cx);
            }
        });
    }

    /// Shows the text as `style` says. What was on the screen stays there when
    /// the size of the letters changes. The lines of a review do not wrap,
    /// because both sides have to stay level, and of its files only the one that
    /// `is_active` shows which line the caret is in.
    pub(super) fn show_look(
        &mut self,
        style: &SourceStyle,
        is_active: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let look = Look {
            font_size: style.font_size,
            soft_wrap: style.soft_wrap && self.place.review.is_none(),
            whitespace: style.whitespace,
            indent_guides: style.indent_guides,
            quiet_caret: self.place.review.is_some() && !is_active,
        };
        let old = self.look.replace(look);
        if old == Some(look) {
            return;
        }
        self.input.update(cx, |state, cx| {
            state.set_soft_wrap(look.soft_wrap, window, cx);
            state.set_show_whitespaces(look.whitespace, window, cx);
            state.set_indent_guides(look.indent_guides, window, cx);
            state.set_active_line_only_when_focused(look.quiet_caret, window, cx);
            if old.is_some_and(|old| old.font_size != look.font_size) {
                Screen::of(state).resize(state, row_height(look.font_size), cx);
            }
        });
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

/// The height of a row of the component's editor with letters of `font_size`.
pub(in crate::workbench) fn row_height(font_size: u32) -> f64 {
    f64::from((f32::from(text_size(font_size)) * 1.5).round())
}

/// The row that the line with the caret starts at. An editor that was not laid
/// out yet has no rows; then each line takes one, because nothing is folded.
fn caret_row(state: &EditorState) -> usize {
    let line = state.cursor_position().line as usize;
    match state.line_height() {
        Some(_) => state.display_map().buffer_line_to_display_row(line),
        None => line,
    }
}

/// Whether the line with the caret is on the screen once `state` is scrolled to
/// `y`. No line is until the editor was laid out.
pub(in crate::workbench) fn caret_in_view(state: &EditorState, y: f64) -> bool {
    let (Some(text), Some(height)) = (state.text_bounds(), state.line_height()) else {
        return false;
    };
    let height = f64::from(f32::from(height));
    let top = caret_row(state) as f64 * height + y;
    (0. ..=f64::from(f32::from(text.size.height)) - height).contains(&top)
}

/// Scrolls `state` to its caret. Some lines stay above it, so that what follows
/// it and what leads to it can be read. Text of `font_size` pixels is assumed
/// until the editor was laid out.
pub(in crate::workbench) fn scroll_to_caret(
    state: &mut EditorState,
    font_size: u32,
    cx: &mut Context<EditorState>,
) {
    let height = (state.line_height()).map_or(row_height(font_size), |height| height.into());
    let third =
        (state.text_bounds()).map(|text| f64::from(f32::from(text.size.height)) / height / 3.);
    let above = third.map_or(LINES_ABOVE, |third| third.min(LINES_ABOVE));
    let first = (caret_row(state) as f64 - above.floor()).max(0.);
    state.set_scroll_y_f64(-first * height, cx);
}

/// Scrolls `state` so that its text stays where it is on the screen while the room
/// above it grows by `taller`. The line with the caret stays in view.
pub(in crate::workbench) fn keep_in_place(
    state: &mut EditorState,
    taller: Pixels,
    cx: &mut Context<EditorState>,
) {
    let Some(height) = state.line_height() else {
        return;
    };
    let y = state.scroll_y_f64();
    let above = caret_row(state) as f64 * f64::from(height) + y;
    let taller = f64::from(taller);
    let by = if above < 0. {
        taller
    } else {
        taller.min(above)
    };
    state.set_scroll_y_f64((y - by).min(0.), cx);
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
            state.replace(after.slice(new.clone()).to_string(), window, cx);
        } else {
            state.set_value(after.to_string(), window, cx);
        }
    });
    mirror.folds.borrow_mut().follow(edits);
    mirror.semantic.text_replaced(&new, after, cx);
    mirror.show_view(view, cx);
}

impl Workbench {
    /// Puts each source editor in a view that shows its document, before the
    /// groups are drawn.
    ///
    /// The editor with the history goes to the group with the focus when that
    /// group shows its document in front, and else to a group that does; it
    /// stays while the left button is held, which would break a drag
    /// selection. When its view closes it goes to one that stays. Moving, it
    /// takes the caret and scrolling of the view it goes to, from the mirror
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
        // How the tab `tab` shows the document: as itself or as one of its files.
        let review = |tab: DocumentId, id: DocumentId| {
            if tab == id {
                Some(None)
            } else {
                (shell.held_documents(tab).any(|held| held.id == id)).then_some(Some(tab))
            }
        };
        let shows = |place: Place, id: DocumentId| {
            (groups.group(place.group)).is_some_and(|group| {
                (group.tabs().iter()).any(|tab| review(*tab, id) == Some(place.review))
            })
        };
        let in_front = |group: &EditorGroup, id: DocumentId| {
            Some(Place {
                group: group.id(),
                review: review(group.active()?, id)?,
            })
        };
        let behind = |group: &EditorGroup, id: DocumentId| {
            Some(Place {
                group: group.id(),
                review: group.tabs().iter().find_map(|tab| review(*tab, id))?,
            })
        };
        for (&id, live) in &mut self.source_editors {
            let mut mirror = (self.mirrors.remove(&id))
                .filter(|mirror| mirror.place != live.place && shows(mirror.place, id));
            (live.other_views).retain(|(place, _)| *place != live.place && shows(*place, id));
            let shown = shows(live.place, id);
            let target = if shown && self.document_pressed {
                None
            } else {
                in_front(focused, id)
                    .or_else(|| groups.groups().iter().find_map(|group| in_front(group, id)))
                    .or_else(|| {
                        (!shown)
                            .then(|| groups.groups().iter().find_map(|group| behind(group, id)))?
                    })
            };
            if let Some(target) = target.filter(|target| *target != live.place) {
                let left = live.view_state(cx);
                match mirror.take() {
                    Some(mut other) if other.place == target => {
                        live.show_view(other.view_state(cx), cx);
                        if shown {
                            other.place = live.place;
                            other.show_view(left, cx);
                            mirror = Some(other);
                        }
                    }
                    other => {
                        mirror = other;
                        if let Some(view) = live.take_view(target) {
                            live.show_view(view, cx);
                        } else if live.place.review.is_some() {
                            // The review scrolled the editor; its caret is what counts.
                            live.reveal_caret(0, cx);
                        }
                        if shown {
                            live.other_views.push((live.place, left));
                        }
                    }
                }
                live.place = target;
            }
            live.undress(window, cx);
            if let Some(mut mirror) = mirror {
                mirror.undress(window, cx);
                // Keyboard input to a read-only mirror would be lost.
                if !self.document_pressed
                    && live.place.group == focused.id()
                    && mirror.input.read(cx).focus_handle(cx).is_focused(window)
                {
                    live.input.update(cx, |input, cx| input.focus(window, cx));
                }
                self.mirrors.insert(id, mirror);
            }
        }
    }

    /// Ends the hold of the left button that keeps the editors in place, on
    /// any release of it in the window, and offers what was selected with it.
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
                            let in_documents = std::mem::take(&mut this.document_pressed);
                            if in_documents {
                                cx.notify();
                            }
                            this.offer_selection(in_documents, cx);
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
