//! The editor groups of the document area. Each group has its row of tabs and
//! shows its front document; two groups are panels of the component library's
//! resizable group, with a divider between them.

use super::carry::{Carried, CarriedDocument};
use super::*;
use gpui::{
    Anchor,
    component::{h_resizable, resizable_panel, v_resizable},
};
use retrowork_platform::{
    DocumentId, EditorGroup, GroupId, SplitAxis,
    groups::MIN_SHARE,
    tabs::{COMMAND_GO_TO, TabName},
};

use crate::workbench::sources::Place;

/// The prefix of the ids of the controls in the first and in the second group.
pub(in crate::workbench) const GROUP_PREFIXES: [&str; 2] = ["doc", "doc2"];

/// A document's tab in a group.
struct DocumentTab {
    name: TabName,
    element_id: String,
    /// Whether the next file that is looked at takes the tab over.
    preview: bool,
    pinned: bool,
}

/// One view of a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workbench) struct DocumentView {
    pub(in crate::workbench) place: Place,
    pub(in crate::workbench) document: DocumentId,
    /// The prefix of the ids of the view's controls.
    pub(in crate::workbench) prefix: SharedString,
}

impl Workbench {
    /// The prefix of the ids of the controls in the group that has the focus.
    pub(in crate::workbench) fn focused_prefix(&self) -> &'static str {
        let groups = self.platform.shell().editor_groups();
        let focused = groups.focused().id();
        let position = (groups.groups().iter()).position(|group| group.id() == focused);
        GROUP_PREFIXES[position.unwrap_or(0)]
    }

    /// The prefix of the ids of the controls of the active document. A file of
    /// a review has its own.
    pub(in crate::workbench) fn active_prefix(&self) -> String {
        let group = self.focused_prefix();
        (self.active_review_path())
            .map_or_else(|| group.to_owned(), |path| format!("{group}.review.{path}"))
    }

    /// The document area: one editor group, or two side by side or one above
    /// the other.
    pub(super) fn render_center(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.settle_views(window, cx);
        let groups = self.platform.shell().editor_groups().clone();
        let split = groups.split();
        let focused = groups.focused().id();
        let panes: Vec<AnyElement> = (groups.groups().iter().zip(GROUP_PREFIXES))
            .map(|(group, prefix)| {
                self.render_group(group, prefix, group.id() == focused, window, cx)
            })
            .collect();
        let content = match split {
            Some((axis, share)) => vec![self.render_split(axis, share, panes, cx)],
            None => panes,
        };
        let owner = cx.weak_entity();
        let measured = self.center_size;
        div()
            .relative()
            .size_full()
            .children(content)
            .children(self.free_view_zones(cx))
            .child(self.watch_document_release(cx))
            .on_prepaint(move |bounds, window, cx| {
                if measured != Some(bounds.size) {
                    window.defer(cx, move |_, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            if this.center_size != Some(bounds.size) {
                                this.center_size = Some(bounds.size);
                                cx.notify();
                            }
                        });
                    });
                }
            })
    }

    /// The tabs of `group` and its front document, with `prefix` on the ids
    /// of its controls. The front tab of the `focused` group is emphasized.
    fn render_group(
        &mut self,
        group: &EditorGroup,
        prefix: &'static str,
        focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shell = self.platform.shell();
        let group_id = group.id();
        let active = group.active();
        let documents: Vec<DocumentTab> = (shell.tab_names(group).into_iter())
            .filter_map(|name| {
                let document = shell.document(name.document)?;
                Some(DocumentTab {
                    element_id: format!("{prefix}.tab.{}:{}", document.kind, document.resource),
                    preview: shell.is_preview(document.id),
                    pinned: group.is_pinned(document.id),
                    name,
                })
            })
            .collect();
        let selected = (documents.iter())
            .position(|tab| Some(tab.name.document) == active)
            .map(|position| (position, documents[position].element_id.as_str()));
        let strip = self.tab_strip(prefix, selected);
        let tabs: Vec<_> = (documents.into_iter())
            .map(|tab| {
                let selected = Some(tab.name.document) == active;
                self.document_tab(group_id, tab, selected, focused, cx)
            })
            .collect();
        let list = (tabs.len() > 1).then(|| {
            let (id, below) = (format!("{prefix}.tabs"), Anchor::TopLeft);
            self.tab_list(id, "All tabs", COMMAND_GO_TO, below, cx)
        });
        // A tab that is let go behind the others comes after the last one.
        let rest = Self::beside_tabs().flex_1().min_w(px(24.));
        let tabs = div()
            .flex_none()
            .flex()
            .child(strip.children(tabs).flex_initial().min_w_0())
            .children(list)
            .child(Self::takes_documents(rest, group_id, None, cx));
        let content = match active.and_then(|id| Some((id, self.platform.document_content(id)?))) {
            Some((document, content)) => {
                let view = DocumentView {
                    place: Place {
                        group: group_id,
                        review: None,
                    },
                    document,
                    prefix: prefix.into(),
                };
                self.render_document(view, content, window, cx)
            }
            None => self.render_start(prefix, cx),
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(surface())
            .capture_any_mouse_down(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.group_pressed(group_id, event.button, window, cx);
                }),
            )
            .child(tabs)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(content)
                    .children(self.document_zones(group_id, prefix, cx)),
            )
            .child(
                Probe::new(format!("{prefix}.group"), Role::Dock, "Editor group")
                    .selected(focused)
                    .element(&self.frame),
            )
            .into_any_element()
    }

    /// The tab of a document in `group`, with the button that closes it or, if it
    /// is pinned, lets it go. The pointer can carry it to another place. The
    /// front tab of the group with the focus is `emphasized`.
    fn document_tab(
        &self,
        group: GroupId,
        tab: DocumentTab,
        selected: bool,
        emphasized: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let DocumentTab {
            name,
            element_id,
            preview,
            pinned,
        } = tab;
        let TabName {
            document,
            title,
            detail,
        } = name;
        let button = if pinned {
            let (id, tip) = (format!("{element_id}.unpin"), format!("Unpin {title}"));
            self.icon_button(id, IconName::Pin, tip, cx, move |this, _, _| {
                (this.platform.shell_mut()).pin_tab(group, document, false);
            })
        } else {
            self.tab_close_button(
                format!("{element_id}.close"),
                format!("Close {title}"),
                cx,
                move |this| {
                    this.platform.close_tab(group, document);
                },
            )
        };
        let file = self.file_tip(document).filter(|_| self.menu.is_none());
        let tooltip = format!("{element_id}.tooltip");
        let element = self
            .tab(element_id, &title, detail, selected, emphasized)
            .when(preview, |tab| tab.italic())
            .when_some(file, |tab, file| {
                tab.tooltip(probed_tooltip(file, tooltip, &self.frame))
            });
        let carried = CarriedDocument { group, document };
        let element = Self::carried(element, carried, Carried::Document, &title, cx);
        Self::takes_documents(element, group, Some(document), cx)
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.shutdown.is_some() {
                    return;
                }
                if event.click_count() > 1 {
                    this.platform.shell_mut().keep_document(document);
                }
                this.platform.activate_tab(group, document);
                this.entered = Some(document);
                this.after_change(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.tab_right_clicked(group, document, event.position, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    if this.shutdown.is_none() {
                        this.platform.close_tab(group, document);
                        this.after_change(window, cx);
                    }
                }),
            )
            .child(button)
    }

    /// What the tooltip of the tab of `document` says: the project of its file,
    /// if it is in one, above the path.
    fn file_tip(&self, document: DocumentId) -> Option<String> {
        let shell = self.platform.shell();
        let file = shell.document(document)?.backing_file()?;
        let path = file.display();
        Some(match shell.named_folders().around(file) {
            Some((_, project)) => format!("{}\n{path}", project.name),
            None => path.to_string(),
        })
    }

    /// The button that closes a tab with `close`. The press does not bring the
    /// tab to the front.
    pub(super) fn tab_close_button(
        &self,
        id: String,
        label: String,
        cx: &Context<Self>,
        close: impl Fn(&mut Self) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(eid(id.clone()))
            .relative()
            .px_1()
            .rounded(px(2.))
            .text_color(text_muted())
            .hover(|style| style.bg(chrome_dark()).text_color(text()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if this.shutdown.is_none() {
                    close(this);
                    this.after_change(window, cx);
                }
            }))
            .child("×")
            .child(Probe::new(id, Role::Button, label).element(&self.frame))
    }

    /// The content of `view`.
    fn render_document(
        &mut self,
        view: DocumentView,
        content: ViewContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match content {
            ViewContent::Source(model) => self.render_source(view, model, window, cx),
            ViewContent::Review(model) => self.render_review(view, model, window, cx),
            content => self.render_content(
                view.prefix.to_string(),
                ViewTarget::Document(view.document),
                content,
                window,
                cx,
            ),
        }
    }

    /// Gives `group` the focus when a button goes down in it. A held left
    /// button keeps the editors where they are until it is released.
    fn group_pressed(
        &mut self,
        group: GroupId,
        button: MouseButton,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if button == MouseButton::Left {
            self.document_pressed = true;
        }
        let focused = self.platform.shell().editor_groups().focused().id();
        if focused != group && self.shutdown.is_none() && !self.dialog_open {
            self.platform.focus_group(group);
            self.after_change(window, cx);
        }
    }

    /// Two groups along `axis`, the first taking `share` of the area, with
    /// the divider between them.
    fn render_split(
        &mut self,
        axis: SplitAxis,
        share: f32,
        panes: Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let size = self.center_size.unwrap_or_default();
        let extent = f32::from(match axis {
            SplitAxis::Right => size.width,
            SplitAxis::Down => size.height,
        });
        // A new share or size starts the panels afresh at that share.
        let key = (u64::from(share.to_bits()) << 32)
            | ((extent.round() as u64) << 1)
            | u64::from(axis == SplitAxis::Down);
        let owner = cx.weak_entity();
        let mut panes = panes.into_iter();
        let (Some(first), Some(second)) = (panes.next(), panes.next()) else {
            return div().into_any_element();
        };
        let first = div()
            .size_full()
            .on_prepaint(move |bounds, window, cx| {
                let resized = (owner.read_with(cx, |this, _| this.group_resized)).unwrap_or(false);
                if resized {
                    window.defer(cx, move |_, cx| {
                        let _ = owner.update(cx, |this, _| this.group_laid_out(axis, bounds.size));
                    });
                }
            })
            .child(first);
        let least = gpui::px(MIN_SHARE * extent);
        let groups = match axis {
            SplitAxis::Right => h_resizable(("doc-groups", key)),
            SplitAxis::Down => v_resizable(("doc-groups", key)),
        };
        let owner = cx.weak_entity();
        groups
            .child(
                resizable_panel()
                    .size(gpui::px(share * extent))
                    .size_range(least..gpui::px(extent) - least)
                    .child(first),
            )
            .child(
                resizable_panel()
                    .size_range(least..Pixels::MAX)
                    .child(second),
            )
            .on_resize(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.group_resized = true;
                    cx.notify();
                });
            })
            .into_any_element()
    }

    /// Tells the platform the first group's share of the area once the user
    /// has let go of the divider and the first group of `size` is laid out.
    fn group_laid_out(&mut self, axis: SplitAxis, size: gpui::Size<Pixels>) {
        if !std::mem::take(&mut self.group_resized) {
            return;
        }
        let (Some(area), Some((_, before))) = (
            self.center_size,
            self.platform.shell().editor_groups().split(),
        ) else {
            return;
        };
        let (first, whole) = match axis {
            SplitAxis::Right => (size.width, area.width),
            SplitAxis::Down => (size.height, area.height),
        };
        let share = first / whole;
        if whole > px(0.) && (share - before).abs() * f32::from(whole) >= 0.5 {
            self.activated("doc.divider");
            self.platform.set_split_share(share);
        }
    }
}
