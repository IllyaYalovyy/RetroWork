//! Colours words by what they mean, over the colours of the syntax.
//!
//! A language server tells the meanings for one state of the text. Until it
//! answers for the next one, the editor moves the colours with the text. Other
//! text has only the colours of the syntax until then, except that a word in
//! the place of another one keeps its colour.

use super::*;
use retrowork_platform::changes::LineChange;

/// Foregrounds chosen for contrast on the light and dark editor surfaces.
fn semantic_color(kind: SemanticKind, mode: ThemeMode) -> gpui::Hsla {
    let (light, dark) = match kind {
        SemanticKind::Type => (0x006b6b, 0x62dacf),
        SemanticKind::Trait => (0x3053a5, 0x93afff),
        SemanticKind::Function => (0x70438e, 0xd0a8f0),
        SemanticKind::Macro => (0x854807, 0xf5bc73),
        SemanticKind::Mutable => (0x9f2863, 0xff9bd1),
        SemanticKind::Lifetime => (0x496312, 0xb6d87b),
        SemanticKind::Unsafe => (0xa3291c, 0xff9d8b),
        SemanticKind::Format => (0x1d5fa8, 0x8cc8ff),
    };
    gpui::rgb(if mode == ThemeMode::Dark { dark } else { light }).into()
}

/// The colours by meaning of one editor.
#[derive(Default)]
pub(super) struct SemanticColors {
    /// One layer for each meaning, which tells the meaning of a colour wherever
    /// the editor moved it.
    pub(super) layers: Vec<(SemanticKind, TextDecorationCollection)>,
    /// What the layers were filled with, and the theme that it is coloured for.
    shown: Option<(Rc<[SemanticColor]>, ThemeMode)>,
}

/// The places of the colours in each layer.
pub(super) type Places = Vec<Vec<Range<usize>>>;

impl SemanticColors {
    /// Shows the colours that `session` has for the text of `input`. While they
    /// are not known, the former ones stay.
    pub(super) fn show(
        &mut self,
        input: &Entity<EditorState>,
        session: Option<&DocumentSession>,
        cx: &mut App,
    ) {
        let mode = cx.theme().mode;
        let current = session
            .filter(|session| input.read(cx).text() == &session.text())
            .and_then(DocumentSession::semantic_highlighting);
        let Some(SemanticHighlighting::Colors(colors)) = current else {
            let kept = session.is_some_and(DocumentSession::keeps_semantic_colors)
                && matches!(self.shown, Some((_, theme)) if theme == mode);
            if !kept && self.shown.take().is_some() {
                self.layers.iter().for_each(|(_, layer)| layer.clear(cx));
            }
            return;
        };
        if (self.shown.as_ref())
            .is_some_and(|(shown, theme)| Rc::ptr_eq(shown, &colors) && *theme == mode)
        {
            return;
        }
        for color in colors.iter() {
            if self.layers.iter().all(|(kind, _)| *kind != color.kind) {
                let layer = input.update(cx, |input, cx| {
                    input.create_decorations_collection(Vec::new(), cx)
                });
                self.layers.push((color.kind, layer));
            }
        }
        let places = (self.layers.iter())
            .map(|(kind, _)| {
                (colors.iter().filter(|color| color.kind == *kind))
                    .map(|color| color.range.clone())
                    .collect()
            })
            .collect();
        self.shown = Some((colors, mode));
        self.place(places, cx);
    }

    /// Puts the colours of each layer at `places`.
    pub(super) fn place(&self, places: Places, cx: &mut App) {
        let Some((_, mode)) = self.shown else {
            return;
        };
        for ((kind, layer), ranges) in self.layers.iter().zip(places) {
            let style = gpui::HighlightStyle {
                color: Some(semantic_color(*kind, mode)),
                ..Default::default()
            };
            let colors = (ranges.into_iter()).map(|range| TextDecoration::new(range, style));
            layer.set(colors.collect(), cx);
        }
    }

    /// Where the colours of the text `old` are in `new`, from which it differs
    /// by `changes`. Those of the changed lines are left out.
    pub(super) fn after(&self, changes: &[LineChange], old: &Rope, new: &Rope, cx: &App) -> Places {
        let changes: Vec<_> = (changes.iter())
            .map(|change| {
                let end = old.line_start_offset(change.old.end);
                let start = old.line_start_offset(change.old.start);
                (start..end, new.line_start_offset(change.new.end))
            })
            .collect();
        self.moved(cx, |range| {
            let next = changes.partition_point(|(old, _)| old.end <= range.start);
            if (changes.get(next)).is_some_and(|(old, _)| old.start < range.end) {
                return None;
            }
            let (old, new) = next
                .checked_sub(1)
                .map_or((0, 0), |last| (changes[last].0.end, changes[last].1));
            Some(range.start - old + new..range.end - old + new)
        })
    }

    /// Takes the colours off the bytes `new` of `text`, which took the place of
    /// others. The editor stretched the colours of those over all of them.
    pub(super) fn text_replaced(&self, new: &Range<usize>, text: &Rope, cx: &mut App) {
        let word = |sign: char| sign == '_' || sign.is_alphanumeric();
        if self.shown.is_some() && !text.slice(new.clone()).chars().all(word) {
            let places = self.moved(cx, |range| (range != *new).then_some(range));
            self.place(places, cx);
        }
    }

    /// The places of the colours, each changed or left out by `moved`.
    fn moved(&self, cx: &App, moved: impl Fn(Range<usize>) -> Option<Range<usize>>) -> Places {
        (self.layers.iter())
            .map(|(_, layer)| {
                let ranges = layer.get_ranges(cx).into_iter();
                ranges.filter_map(&moved).collect()
            })
            .collect()
    }
}
