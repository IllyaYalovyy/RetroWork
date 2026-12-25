//! What a review adds to an editor so that its lines stand on the rows of the
//! review: blank rows, hidden lines, and colours for the changes.

use std::{
    cell::{Cell, RefCell},
    ops::Range,
};

use gpui::{
    Empty, Hsla, Point,
    base::input::{DiagnosticColors, InputEditorStyle},
    canvas,
    component::{
        ActiveTheme as _,
        input::{
            EditorState, FoldRange, LineDecoration, LineDecorationCollection,
            LineDecorationProvider, RangeDecoration, RangeDecorationCollection,
            RangeDecorationStyle, Spacer, SpacerProvider,
        },
        scroll::Scrollbar,
    },
    point,
};
use retrowork_platform::changes::SideLayout;

use super::*;

/// How strong the colour is behind a name whose uses the user looks at.
const NAME_OPACITY: f32 = 0.4;

/// The colours of the changes on one side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SideColors {
    /// Behind a changed line.
    pub(super) line: Hsla,
    /// Behind a changed word.
    pub(super) word: Hsla,
    /// Behind a changed line whose code is in another place, too.
    pub(super) moved: Hsla,
    /// Behind the blank rows of a change.
    pub(super) blank: Hsla,
}

/// How one side of a file is to look.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Look {
    pub(super) side: SideLayout,
    /// The changed lines, without those that moved.
    pub(super) lines: Vec<Range<usize>>,
    /// The changed lines whose code is in another place, too.
    pub(super) moved: Vec<Range<usize>>,
    /// The changed words, in bytes.
    pub(super) words: Vec<Range<usize>>,
    /// The names whose uses the user looks at, in bytes.
    pub(super) names: Vec<Range<usize>>,
    pub(super) colors: SideColors,
}

/// Takes the fold arrows away from the editor `input`, which comes after this
/// in the same element: a review has its own controls for hidden lines. The
/// component gives the editor its style on every render, before this.
pub(super) fn without_fold_arrows(input: &Entity<EditorState>) -> impl IntoElement {
    let input = input.downgrade();
    canvas(
        move |_, _, cx| {
            let theme = cx.theme();
            let highlight = theme.highlight_theme.clone();
            let status = &highlight.style.status;
            let style = InputEditorStyle {
                foreground: theme.foreground,
                muted_foreground: theme.muted_foreground,
                background: (highlight.style.editor_background).unwrap_or(theme.background),
                border: theme.border,
                selection: theme.selection,
                caret: theme.caret,
                diagnostics: DiagnosticColors {
                    error: status.error(cx),
                    warning: status.warning(cx),
                    info: status.info(cx),
                    hint: status.hint(cx),
                },
                editor_invisible: highlight.style.editor_invisible,
                editor_active_line: highlight.style.editor_active_line,
                editor_gutter_background: highlight.style.editor_gutter_background,
                highlight_styles: highlight,
                fold_icon_renderer: Some(Rc::new(|_, _| Empty.into_any_element())),
            };
            let _ = input.update(cx, |state, _| state.set_editor_style(style));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// Answers an editor's questions about its rows.
#[derive(Default)]
struct Rows {
    blanks: RefCell<Vec<Spacer>>,
    lines: RefCell<Vec<(Range<usize>, Hsla)>>,
}

impl SpacerProvider for Rows {
    fn spacers(&self, lines: Range<usize>, _: &App) -> Vec<Spacer> {
        (self.blanks.borrow().iter())
            .filter(|blank| lines.contains(&blank.line()))
            .cloned()
            .collect()
    }
}

impl LineDecorationProvider for Rows {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        (self.lines.borrow().iter())
            .flat_map(|(lines, color)| {
                (lines.start.max(rows.start)..lines.end.min(rows.end))
                    .map(|row| LineDecoration::new(row).with_background(*color))
            })
            .collect()
    }
}

/// Where an editor was scrolled to when it was last laid out.
type SeenScroll = Rc<Cell<Option<Point<Pixels>>>>;

/// Notes where an editor is scrolled to, after its layout.
pub(super) struct Settling {
    input: Entity<EditorState>,
    seen: SeenScroll,
    /// Where it was before, unless it was just told where to go.
    before: Option<Point<Pixels>>,
}

impl Settling {
    /// Returns whether the editor scrolled to its caret by itself. The review
    /// then has to follow it.
    pub(super) fn note(&self, cx: &App) -> bool {
        let now = self.input.read(cx).scroll_offset();
        let moved = self.before.is_some_and(|before| before != now);
        self.seen.set(if moved { self.before } else { Some(now) });
        moved
    }
}

/// What a review added to one editor, until [`Self::remove`].
pub(in crate::workbench) struct Dressing {
    input: Entity<EditorState>,
    rows: Rc<Rows>,
    lines: LineDecorationCollection,
    words: RangeDecorationCollection,
    /// Where the marks of the changed words were after they were last set.
    marked: Vec<Range<usize>>,
    look: Option<Look>,
    folds: Vec<FoldRange>,
    seen: SeenScroll,
    /// The scroll position and the height the editor was last given.
    given: Option<(Point<Pixels>, Pixels)>,
    /// Where the editor is, when this frame leaves it there.
    before: Option<Point<Pixels>>,
}

impl Dressing {
    pub(super) fn new(input: &Entity<EditorState>, window: &mut Window, cx: &mut App) -> Self {
        let rows = Rc::new(Rows::default());
        let (lines, words) = input.update(cx, |state, cx| {
            state.set_spacer_provider(Some(rows.clone()), cx);
            // The review scrolls the editor, so only its width needs a bar.
            state.set_scrollbar_renderer(Some(Rc::new(|editor, _, _| {
                Scrollbar::horizontal(&editor).into_any_element()
            })));
            state.set_scroll_beyond_last_line(Some(0), window, cx);
            state.set_cursor_surrounding_lines(Some(0), window, cx);
            (
                state.create_line_decorations_collection(rows.clone(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        Self {
            input: input.clone(),
            rows,
            lines,
            words,
            marked: Vec::new(),
            look: None,
            folds: Vec::new(),
            seen: SeenScroll::default(),
            given: None,
            before: None,
        }
    }

    /// Makes the editor look like `look`.
    pub(super) fn wear(&mut self, look: Look, cx: &mut App) {
        let before = self.look.as_ref();
        let recolored = before.is_none_or(|before| before.colors != look.colors);
        if recolored || before.is_none_or(|before| before.side.blanks != look.side.blanks) {
            *self.rows.blanks.borrow_mut() = (look.side.blanks.iter())
                .map(|blank| {
                    let spacer = if blank.above {
                        Spacer::above(blank.line, blank.rows)
                    } else {
                        Spacer::below(blank.line, blank.rows)
                    };
                    spacer.with_background(look.colors.blank)
                })
                .collect();
            (self.input).update(cx, |state, cx| state.refresh_spacers(cx));
        }
        if recolored
            || before
                .is_none_or(|before| (&before.lines, &before.moved) != (&look.lines, &look.moved))
        {
            let lines = look.lines.iter().map(|lines| (lines, look.colors.line));
            let moved = look.moved.iter().map(|lines| (lines, look.colors.moved));
            *self.rows.lines.borrow_mut() = (lines.chain(moved))
                .map(|(lines, color)| (lines.clone(), color))
                .collect();
        }
        // The editor moves the marks when its text changes, and stretches them
        // when all of it is replaced.
        if recolored
            || before
                .is_none_or(|before| (&before.words, &before.names) != (&look.words, &look.names))
            || self.words.get_ranges(cx) != self.marked
        {
            let name = Hsla::from(accent()).opacity(NAME_OPACITY);
            let words = (look.words.iter().map(|word| (word, look.colors.word)))
                .chain(look.names.iter().map(|found| (found, name)))
                .map(|(range, color)| {
                    RangeDecoration::new(range.clone())
                        .with_style(RangeDecorationStyle::Fill)
                        .with_color(color)
                })
                .collect();
            self.words.set(words, cx);
            self.marked = self.words.get_ranges(cx);
        }
        self.folds = (look.side.hidden.iter())
            .map(|hidden| FoldRange::new(hidden.first, hidden.last))
            .collect();
        self.look = Some(look);
        // The editor forgets folds when it finds new places to fold after an
        // edit, so they are compared every time.
        if self.input.read(cx).display_map().folded_ranges() != self.folds {
            let folds = self.folds.clone();
            self.input.update(cx, |state, cx| {
                state.unfold_all(cx);
                state.apply_highlighter_fold_candidates(folds.clone(), cx);
                for fold in folds {
                    state.set_folded(fold.start_line, true, cx);
                }
            });
        }
    }

    /// The hidden lines that a jump into them opened since they were hidden.
    pub(super) fn opened(&self, cx: &App) -> Vec<Range<usize>> {
        let state = self.input.read(cx);
        let known = state.fold_candidates();
        let folded = state.display_map().folded_ranges();
        (self.folds.iter())
            .filter(|fold| known.contains(fold) && !folded.contains(fold))
            .map(|fold| fold.start_line + 1..fold.end_line)
            .collect()
    }

    /// Tells whether the editor scrolled since the review last placed it, which
    /// it does by itself to show its caret or a selection that is dragged.
    pub(super) fn follows(&self) -> impl Fn(&App) -> bool + 'static {
        let (input, seen) = (self.input.downgrade(), self.seen.clone());
        move |cx| {
            (input.upgrade().zip(seen.get()))
                .is_some_and(|(input, seen)| seen != input.read(cx).scroll_offset())
        }
    }

    /// How far down the editor scrolled by itself.
    pub(super) fn drift(&self, cx: &App) -> f64 {
        self.seen.get().map_or(0., |seen| {
            f64::from(f32::from(seen.y - self.input.read(cx).scroll_offset().y))
        })
    }

    /// Where the editor scrolled sideways to, if it did.
    pub(super) fn moved_sideways(&self, cx: &App) -> Option<Pixels> {
        let now = self.input.read(cx).scroll_offset().x;
        (self.seen.get()).filter(|seen| seen.x != now).map(|_| now)
    }

    /// Scrolls the editor to `down` pixels below its first row and to
    /// `sideways`, for its next layout, in which it is `height` tall.
    pub(super) fn place(&mut self, sideways: Pixels, down: f64, height: Pixels, cx: &mut App) {
        let now = self.input.read(cx).scroll_offset();
        let wanted = point(sideways, px(-down as f32));
        self.before = Some(now);
        if self.given == Some((wanted, height)) && self.seen.get() == Some(now) {
            return;
        }
        // An editor with shorter lines stopped sooner and stays there.
        let x = match self.given {
            Some((given, _)) if given.x == sideways => now.x,
            _ => sideways,
        };
        self.given = Some((wanted, height));
        // Resizing would make the editor scroll to its caret, unless it is
        // told where to be.
        self.before = None;
        (self.input).update(cx, |state, cx| {
            state.set_scroll_offset(point(x, wanted.y), cx)
        });
    }

    /// Forgets where the editor is, while none of its rows are in view or
    /// before the review places it anew.
    pub(super) fn park(&mut self) {
        self.given = None;
        self.before = None;
        self.seen.set(None);
    }

    /// What has to be noted after the layout of this frame.
    pub(super) fn settling(&self) -> Settling {
        Settling {
            input: self.input.clone(),
            seen: self.seen.clone(),
            before: self.before,
        }
    }

    /// Gives the editor back as it was.
    pub(in crate::workbench) fn remove(self, window: &mut Window, cx: &mut App) {
        self.lines.dispose(cx);
        self.words.dispose(cx);
        self.input.update(cx, |state, cx| {
            state.set_spacer_provider(None, cx);
            state.set_scrollbar_renderer(None);
            state.set_scroll_beyond_last_line(None, window, cx);
            state.set_cursor_surrounding_lines(None, window, cx);
            state.unfold_all(cx);
        });
    }
}
