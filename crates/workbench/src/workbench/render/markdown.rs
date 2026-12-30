//! Formatted text, such as documentation.

use super::{
    text::{joined, looks},
    *,
};
use crate::views::{EnteredPane, formatted};
use gpui::{
    ListOffset,
    base::SelectableText,
    component::{
        scroll::ScrollableElement as _,
        text::{TextView, TextViewState},
    },
};
use retrowork_platform::{MarkdownModel, TextLine};

/// Characters of the text that automation can read.
const RECORDED: usize = 4_000;

/// The text a view shows, parsed.
pub(in crate::workbench) struct ShownMarkdown {
    text: Rc<str>,
    state: Entity<TextViewState>,
    /// The report above the text, and how far both are scrolled.
    report: Rc<[TextLine]>,
    scroll: ScrollHandle,
}

impl Workbench {
    /// Formatted text that scrolls under its header, or why there is none.
    pub(super) fn render_markdown(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: MarkdownModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entered = EnteredPane::take(&mut self.entered_pane, &prefix, window, cx);
        let shown = prefix.clone();
        // A hint takes no keyboard. The text of an earlier visit is kept, but
        // focus on what is not drawn goes to the editor.
        let is_drawn = !model.report.is_empty() || !model.text.is_empty();
        let header = model.header.map(|line| self.text_header(&prefix, line));
        let body = if !model.report.is_empty() {
            self.report_body(prefix, target, &model.report, &model.text, cx)
        } else if model.text.is_empty() {
            self.hint(&prefix, &model.empty_hint)
        } else {
            self.markdown_body(prefix, target, &model.text, cx)
        };
        if let Some(text) = self.markdown.get(&shown).filter(|_| entered && is_drawn) {
            text.state.read(cx).focus_handle().clone().focus(window, cx);
        }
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

    /// A report with formatted text below it, which scroll together.
    fn report_body(
        &mut self,
        prefix: String,
        target: ViewTarget,
        report: &Rc<[TextLine]>,
        text: &Rc<str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.markdown_view(&prefix, target, text, cx);
        let shown = (self.markdown.get_mut(&prefix)).expect("the text was just parsed");
        if shown.report != *report {
            shown.report = Rc::clone(report);
            shown.scroll.set_offset(gpui::Point::default());
        }
        let scroll = shown.scroll.clone();
        div()
            .id(eid(format!("{prefix}.scroll")))
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .px_2()
            .py_1()
            .child(self.report(&prefix, report, cx))
            .child(self.text_block(&prefix, text, view).pt_2())
            .vertical_scrollbar(&scroll)
            .into_any_element()
    }

    /// The lines of a report, which can be selected and copied.
    fn report(&self, prefix: &str, lines: &[TextLine], cx: &App) -> Div {
        let id = format!("{prefix}.report");
        let text = joined(lines.iter());
        let mut colors = Vec::new();
        let mut start = 0;
        for line in lines {
            colors.extend(looks(line, start));
            start += line.text.len() + 1;
        }
        div()
            .relative()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(FONT_SIZE - 0.5))
            .child(SelectableText::new(eid(id.clone()), text.clone()).highlights(colors))
            .child(
                Probe::new(id, Role::Text, "Report")
                    .value(text)
                    .element(&self.frame),
            )
    }

    /// Formatted text that fills the space it is given and scrolls in it.
    pub(in crate::workbench) fn markdown_body(
        &mut self,
        prefix: String,
        target: ViewTarget,
        text: &Rc<str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.markdown_view(&prefix, target, text, cx);
        self.text_block(&prefix, text, view.scrollable(true))
            .size_full()
            .px_2()
            .pt_1()
            .into_any_element()
    }

    /// `view` of `text` in the size of the other views, observed by automation.
    fn text_block(&self, prefix: &str, text: &str, view: TextView) -> Div {
        let recorded: String = text.chars().take(RECORDED).collect();
        div()
            .relative()
            .text_size(px(FONT_SIZE))
            .line_height(px(FONT_SIZE * 1.5))
            .child(view)
            .child(
                Probe::new(format!("{prefix}.text"), Role::Text, "Text")
                    .value(recorded)
                    .element(&self.frame),
            )
    }

    /// The formatted `text` of the view `prefix`. A link that the user follows
    /// is reported to `target`.
    fn markdown_view(
        &mut self,
        prefix: &str,
        target: ViewTarget,
        text: &Rc<str>,
        cx: &mut Context<Self>,
    ) -> TextView {
        let shown = (self.markdown.entry(prefix.to_owned())).or_insert_with(|| ShownMarkdown {
            text: Rc::clone(text),
            state: cx.new(|cx| TextViewState::markdown(text, cx)),
            report: Rc::default(),
            scroll: ScrollHandle::new(),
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
        formatted(TextView::new(&shown.state), follow, cx)
    }
}
