//! What there is to begin with while no document is open.

use super::*;
use crate::workbench::render::compact_paths;
use retrowork_platform::core::MENU_START;

/// How wide the list is when there is room for it.
const WIDTH: f32 = 480.;
/// The space between two groups of rows.
const GAP: f32 = 12.;

impl Workbench {
    /// The items of the start menu that can run now, each with its shortcut, in
    /// place of a document. What a command can run with is listed below its
    /// title, without what is in effect already.
    pub(in crate::workbench) fn render_start(
        &self,
        prefix: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut rows = Vec::new();
        let mut group = None;
        for row in self.bar_rows(&MenuId::literal(MENU_START), Scope::Workbench) {
            if row.disabled.is_some() {
                continue;
            }
            let last = group.replace(row.group);
            if last.is_some_and(|last| last != row.group) {
                rows.push(div().flex_none().h(px(GAP)).into_any_element());
            }
            let id = row.id.replacen("menu", prefix, 1);
            match row.action {
                RowAction::Run(command, args) => {
                    rows.push(self.start_row(id, row.title, row.chord, (command, args), cx));
                }
                RowAction::Choose(command, choices) => {
                    let names = choice_ids(&choices);
                    let choices = (choices.into_iter().zip(names))
                        .filter(|(choice, _)| !choice.selected)
                        .collect::<Vec<_>>();
                    if !choices.is_empty() {
                        let title = div().px_2().text_color(text_muted()).child(row.title);
                        rows.push(title.into_any_element());
                    }
                    for (choice, name) in choices {
                        let id = format!("{id}.{name}");
                        let run = (command.clone(), Some(choice.args));
                        let title = compact_paths(&choice.label).into_owned();
                        let whole = (title != choice.label).then_some(choice.label);
                        rows.push(self.start_row(id, title, whole.unwrap_or_default(), run, cx));
                    }
                }
                RowAction::Open(_) => {}
            }
        }
        let empty = Probe::new(format!("{prefix}.empty"), Role::Text, "No document is open");
        // With these margins the list is in the middle, or starts at the top and
        // scrolls where it does not fit.
        let list = div().m_auto().w_full().max_w(px(WIDTH)).p_2();
        div()
            .id(eid(format!("{prefix}.start")))
            .relative()
            .size_full()
            .flex()
            .overflow_y_scroll()
            .child(list.children(rows))
            .child(empty.element(&self.frame))
            .into_any_element()
    }

    /// A row that runs a command. `detail` stands at the right.
    fn start_row(
        &self,
        id: String,
        title: String,
        detail: String,
        (command, args): (CommandId, Option<Value>),
        cx: &Context<Self>,
    ) -> AnyElement {
        let probe = Probe::new(id.clone(), Role::Button, title.clone()).value(detail.clone());
        div()
            .id(eid(id.clone()))
            .relative()
            .flex()
            .items_center()
            .gap_4()
            .h(px(24.))
            .px_2()
            .rounded(px(3.))
            .hover(|style| style.bg(hover()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activated(&id);
                this.execute(&command, args.as_ref(), window, cx);
            }))
            .child(div().flex_none().child(title))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .text_color(text_muted())
                    .child(div().min_w_0().text_ellipsis_start().child(detail)),
            )
            .child(probe.element(&self.frame))
            .into_any_element()
    }
}
