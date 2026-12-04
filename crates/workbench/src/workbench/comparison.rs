//! Read-only comparison beside the ordinary document element.

use std::sync::Arc;

use gpui::component::diff::{
    Diff, DiffChangeIndicator, DiffDecoration, DiffFile, DiffHunkSeparator, DiffLinePosition,
    DiffLineRange, DiffSide, DiffState,
};
use retrowork_platform::ComparisonModel;

use super::*;

/// Retains the immutable pane's own selection and scroll while hunks change.
pub(super) struct BasePane {
    patch: Arc<str>,
    state: Result<Entity<DiffState>, String>,
    reveal: Option<(u64, usize)>,
    _observation: Option<Subscription>,
}

impl Workbench {
    pub(super) fn render_comparison(
        &mut self,
        model: ComparisonModel,
        working: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let base = match model.base_patch {
            Some(patch) => {
                let pane = self
                    .comparison
                    .get_or_insert_with(|| BasePane::new(patch.clone(), cx));
                if !Arc::ptr_eq(&pane.patch, &patch) {
                    *pane = BasePane::new(patch, cx);
                }
                pane.render(&model.base_changes, model.reveal, cx)
            }
            None => {
                self.comparison = None;
                div().into_any_element()
            }
        };
        let base_probe = self.comparison.as_ref().and_then(|pane| {
            let state = pane.state.as_ref().ok()?.read(cx);
            Some(
                Probe::new(
                    "doc.comparison.base.source",
                    Role::Text,
                    "Read-only base text",
                )
                .focused(state.focus_handle(cx).is_focused(window))
                .value(state.selected_lines().map_or_else(String::new, |range| {
                    format!("{}..={}", range.start(), range.end())
                }))
                .element(&self.frame),
            )
        });
        let working_title = if model.snapshot.is_some() {
            "Staged patch"
        } else {
            "Working file"
        };
        let working = model.snapshot.map_or(working, |snapshot| {
            self.render_text("doc.comparison.snapshot".into(), snapshot, window, cx)
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .px_2()
                    .flex_none()
                    .bg(chrome())
                    .text_sm()
                    .child(model.message.clone())
                    .child(
                        Probe::new("doc.comparison", Role::Text, model.message)
                            .element(&self.frame),
                    ),
            )
            .child(
                div()
                    .min_h_0()
                    .flex_1()
                    .flex()
                    .child(
                        div()
                            .w(gpui::relative(0.5))
                            .min_w_0()
                            .border_r_1()
                            .border_color(border())
                            .flex()
                            .flex_col()
                            .child(self.comparison_title("doc.comparison.base", model.title))
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .child(base)
                                    .children(base_probe),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                self.comparison_title(
                                    "doc.comparison.working",
                                    working_title.into(),
                                ),
                            )
                            .child(div().flex_1().min_h_0().child(working)),
                    ),
            )
            .into_any_element()
    }

    fn comparison_title(&self, id: &str, title: String) -> impl IntoElement {
        div()
            .relative()
            .flex_none()
            .px_2()
            .truncate()
            .bg(chrome())
            .text_sm()
            .child(title.clone())
            .child(Probe::new(id, Role::Text, title).element(&self.frame))
    }
}

impl BasePane {
    fn new(patch: Arc<str>, cx: &mut Context<Workbench>) -> Self {
        let state = DiffFile::parse(&patch)
            .map(|files| {
                cx.new(|cx| {
                    DiffState::new(files, cx)
                        .with_context_lines(None)
                        .with_inline_unit(None)
                })
            })
            .map_err(|error| format!("Cannot show base text: {error}"));
        let observation = state.as_ref().ok().map(|state| {
            let mut selection = None;
            cx.observe(state, move |_, state, cx| {
                let next = state.read(cx).selected_lines();
                if selection != next {
                    selection = next;
                    cx.notify();
                }
            })
        });
        Self {
            patch,
            state,
            reveal: None,
            _observation: observation,
        }
    }

    fn render(
        &mut self,
        changes: &[(usize, usize)],
        reveal: Option<(u64, usize)>,
        cx: &mut Context<Workbench>,
    ) -> AnyElement {
        let state = match &self.state {
            Ok(state) => state,
            Err(error) => return div().child(error.clone()).into_any_element(),
        };
        let Some(file) = state.read(cx).files().first() else {
            return div()
                .child("The base patch contains no source")
                .into_any_element();
        };
        let path = file.path().clone();
        if self.reveal != reveal {
            self.reveal = reveal;
            if let Some((_, line)) = reveal {
                state.update(cx, |state, cx| {
                    state.scroll_to_line(
                        DiffLinePosition::new(path.clone(), DiffSide::Original, line),
                        cx,
                    );
                });
            }
        }
        Diff::new(state)
            .header_visible(false)
            .change_background(false)
            .change_indicator(DiffChangeIndicator::None)
            .hunk_separator(DiffHunkSeparator::Simple)
            .decorations(changes.iter().map(|&(start, end)| {
                DiffDecoration::new(DiffLineRange::new(
                    path.clone(),
                    DiffSide::Original,
                    start,
                    end,
                ))
            }))
            .size_full()
            .into_any_element()
    }
}
