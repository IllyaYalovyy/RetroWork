//! Formatted text, such as documentation.

use super::*;
use crate::views::formatted;
use gpui::{
    ListOffset,
    component::text::{TextView, TextViewState},
};
use retrowork_platform::{MarkdownModel, TextLine};

/// Characters of the text that automation can read.
const RECORDED: usize = 4_000;

/// The text a view shows, parsed.
pub(in crate::workbench) struct ShownMarkdown {
    text: Rc<str>,
    state: Entity<TextViewState>,
}

impl Workbench {
    /// Formatted text that scrolls under its header, or why there is none.
    pub(super) fn render_markdown(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: MarkdownModel,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = model.header.map(|line| self.text_header(&prefix, line));
        let body = if model.text.is_empty() {
            self.hint(&prefix, &model.empty_hint)
        } else {
            self.markdown_body(prefix, target, &model.text, cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// The line above the text of a view.
    pub(super) fn text_header(&self, prefix: &str, line: TextLine) -> Div {
        div()
            .relative()
            .flex_none()
            .h(px(ROW_HEIGHT + 4.))
            .px_2()
            .flex()
            .items_center()
            .bg(chrome())
            .border_b_1()
            .border_color(border_light())
            .text_color(theme::tone(line.tone))
            .child(div().truncate().child(line.text.clone()))
            .child(
                Probe::new(format!("{prefix}.header"), Role::Text, line.text).element(&self.frame),
            )
    }

    pub(in crate::workbench) fn markdown_body(
        &mut self,
        prefix: String,
        target: ViewTarget,
        text: &Rc<str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = (self.markdown.entry(prefix.clone())).or_insert_with(|| ShownMarkdown {
            text: Rc::clone(text),
            state: cx.new(|cx| TextViewState::markdown(text, cx)),
        });
        if shown.text != *text {
            shown.text = Rc::clone(text);
            shown.state.update(cx, |state, cx| {
                state.set_text(text, cx);
                state.list_state().scroll_to(ListOffset::default());
            });
        }
        let owner = cx.weak_entity();
        let follow = move |address, window: &mut Window, cx: &mut App| {
            let event = ViewEvent::OpenLink(address);
            let _ = owner.update(cx, |this, cx| this.view_event(&target, event, window, cx));
        };
        let view = formatted(TextView::new(&shown.state), follow, cx).scrollable(true);
        let recorded: String = text.chars().take(RECORDED).collect();
        div()
            .relative()
            .size_full()
            .px_2()
            .pt_1()
            .text_size(px(FONT_SIZE))
            .line_height(px(FONT_SIZE * 1.5))
            .child(view)
            .child(
                Probe::new(format!("{prefix}.text"), Role::Text, "Text")
                    .value(recorded)
                    .element(&self.frame),
            )
            .into_any_element()
    }
}
