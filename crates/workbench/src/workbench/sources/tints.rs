//! The lines that plugins set apart, such as those with a comment. They have
//! a light background in the text and a mark along the scroll bar.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{
    App, Entity, Hsla,
    component::{
        ActiveTheme as _,
        input::{
            EditorState, LineDecoration, LineDecorationProvider, OverviewRulerDecoration,
            OverviewRulerDecorationCollection, OverviewRulerLane, RopeExt as _,
        },
    },
};
use retrowork_platform::{Tone, document_session::LineTint};

/// How much colour a tinted line has, and one that stands out.
const FAINT: f32 = 0.09;
const STRONG: f32 = 0.2;

/// How much colour the mark along the scroll bar has.
const MARK: f32 = 0.7;

type Tints = Vec<Rc<[LineTint]>>;

/// Tells an editor the background of its rows.
#[derive(Default)]
struct Rows(RefCell<Tints>);

impl LineDecorationProvider for Rows {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let tints = self.0.borrow();
        rows.filter_map(|row| {
            let tint = (tints.iter().flat_map(|tints| tints.iter()))
                .filter(|tint| tint.lines.contains(&row))
                .max_by_key(|tint| tint.strong)?;
            let share = if tint.strong { STRONG } else { FAINT };
            Some(LineDecoration::new(row).with_background(signal(tint.tone, cx).opacity(share)))
        })
        .collect()
    }
}

/// The signal colour of the theme for `tone`. The one for text is too dull behind
/// text.
pub(in crate::workbench) fn signal(tone: Tone, cx: &App) -> Hsla {
    let theme = cx.theme();
    match tone {
        Tone::Normal => theme.foreground,
        Tone::Muted => theme.muted_foreground,
        Tone::Info => theme.info,
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Error => theme.danger,
    }
}

/// The tinted lines of one editor.
pub(super) struct Tinted {
    rows: Rc<Rows>,
    marks: OverviewRulerDecorationCollection,
}

impl Tinted {
    pub(super) fn new(input: &Entity<EditorState>, cx: &mut App) -> Self {
        let rows = Rc::new(Rows::default());
        let marks = input.update(cx, |state, cx| {
            state.create_line_decorations_collection(rows.clone(), cx);
            state.create_overview_ruler_decorations_collection(Vec::new(), cx)
        });
        Self { rows, marks }
    }

    /// Shows `tints`, which belong to the text that the editor has now.
    pub(super) fn show(&self, tints: Tints, input: &Entity<EditorState>, cx: &mut App) {
        let shown = self.rows.0.borrow();
        if shown.len() == tints.len() && shown.iter().zip(&tints).all(|(a, b)| Rc::ptr_eq(a, b)) {
            return;
        }
        drop(shown);
        // The editor moves the marks when its text changes, and stretches them
        // when all of it is replaced. New tints come with every new text.
        let text = input.read(cx).text();
        let marks = (tints.iter().flat_map(|tints| tints.iter()))
            .filter(|tint| !tint.lines.is_empty())
            .map(|tint| {
                let start = text.line_start_offset(tint.lines.start);
                let end = text.line_end_offset(tint.lines.end - 1);
                OverviewRulerDecoration::new(start..end)
                    .with_lane(OverviewRulerLane::Center)
                    .with_color(signal(tint.tone, cx).opacity(MARK))
            })
            .collect();
        self.marks.set(marks, cx);
        *self.rows.0.borrow_mut() = tints;
        input.update(cx, |_, cx| cx.notify());
    }

    /// Chooses the colours of the marks again.
    pub(super) fn recolor(&self, input: &Entity<EditorState>, cx: &mut App) {
        let tints = self.rows.0.take();
        self.show(tints, input, cx);
    }

    /// The tinted lines in words, counted from one, for example
    /// `4-6 strong, 12`.
    pub(super) fn describe(&self) -> String {
        (self.rows.0.borrow().iter().flat_map(|tints| tints.iter()))
            .map(|tint| {
                let (first, last) = (tint.lines.start + 1, tint.lines.end);
                let strong = if tint.strong { " strong" } else { "" };
                if first == last {
                    format!("{first}{strong}")
                } else {
                    format!("{first}-{last}{strong}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}
