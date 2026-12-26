//! Moving tabs, the user's own toolbar buttons and the files of a tree with the
//! pointer. While a tab is carried, the docks and the document area show the
//! places that can take it.

use gpui::{InteractiveElement, Point, component::StyledExt as _, point, relative};
use retrowork_platform::{DocumentId, GroupId, SplitAxis, buttons::ButtonPlace};

use super::*;

/// The tab of a view on its way to another place.
#[derive(Clone)]
pub(super) struct CarriedView(pub(super) ViewId);

/// The tab of a document in a group on its way to another place.
#[derive(Clone, Copy)]
pub(super) struct CarriedDocument {
    pub(super) group: GroupId,
    pub(super) document: DocumentId,
}

/// A button of the user on its way to another place.
#[derive(Clone)]
pub(super) struct CarriedButton(pub(super) ButtonPlace);

/// A row of a tree on its way into a folder of that tree.
#[derive(Clone)]
pub(super) struct CarriedRow {
    pub(super) tree: ViewTarget,
    pub(super) node: String,
}

/// What can be carried.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Carried {
    View,
    Document,
    Button,
    Row,
}

/// The title of what is carried, drawn at the pointer. The toolkit keeps it for
/// as long as that goes on.
pub(in crate::workbench) struct CarriedTitle {
    title: SharedString,
    kind: Carried,
    /// How far from its usual place it is drawn: that is where the element was
    /// when the pointer took it.
    shift: Point<Pixels>,
}

impl Render for CarriedTitle {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let title = div()
            .h(px(TAB_STRIP_HEIGHT))
            .px_3()
            .flex()
            .items_center()
            .bg(surface())
            .border_1()
            .border_color(accent())
            .text_color(text())
            .text_size(px(FONT_SIZE))
            .opacity(0.85)
            .child(self.title.clone());
        div().pl(self.shift.x).pt(self.shift.y).child(title)
    }
}

/// Where a zone lies in the area that it is drawn over.
#[derive(Clone, Copy)]
pub(super) enum Zone {
    /// All of the area.
    Whole,
    /// The upper part of the left dock.
    Top,
    /// The lower part of the left dock.
    Bottom,
    /// The place of a hidden dock beside or below the documents.
    Dock(ViewLocation),
    /// The place of a second editor group.
    Split(SplitAxis),
}

impl Zone {
    /// An element that covers the zone.
    fn area(self) -> Div {
        let area = div().absolute();
        match self {
            Self::Whole => area.inset_0(),
            Self::Top => area.top_0().left_0().w_full().h(relative(0.4)),
            Self::Bottom => area.bottom_0().left_0().w_full().h(relative(0.4)),
            Self::Dock(ViewLocation::Left) => {
                area.top_0().left_0().w(relative(0.2)).h(relative(0.5))
            }
            Self::Dock(ViewLocation::LeftLower) => {
                area.bottom_0().left_0().w(relative(0.2)).h(relative(0.5))
            }
            Self::Dock(ViewLocation::Right) => area.top_0().right_0().w(relative(0.2)).h_full(),
            Self::Dock(_) => area
                .bottom_0()
                .left(relative(0.2))
                .right(relative(0.2))
                .h(relative(0.25)),
            Self::Split(SplitAxis::Right) => area.top_0().right_0().w(relative(0.35)).h_full(),
            Self::Split(SplitAxis::Down) => {
                area.bottom_0().left_0().w(relative(0.65)).h(relative(0.35))
            }
        }
    }
}

impl Workbench {
    /// Lets the pointer carry `element`, which stands for `value` and has
    /// `title`.
    pub(super) fn carried<T: 'static>(
        element: Stateful<Div>,
        value: T,
        kind: Carried,
        title: &str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let owner = cx.weak_entity();
        let title = SharedString::from(title.to_owned());
        element.on_drag(value, move |_, grip, _, cx| {
            let title = title.clone();
            let shift = match kind {
                // The names of the rows under the pointer stay readable.
                Carried::Row => grip + point(px(12.), px(12.)),
                _ => Point::default(),
            };
            let carried = cx.new(|_| CarriedTitle { title, kind, shift });
            let _ = owner.update(cx, |this, cx| {
                this.carried = Some(carried.downgrade());
                cx.notify();
            });
            carried
        })
    }

    /// Whether the pointer carries something of `kind` now.
    pub(super) fn carries(&self, kind: Carried, cx: &App) -> bool {
        (self.carried.as_ref())
            .and_then(WeakEntity::upgrade)
            .is_some_and(|carried| carried.read(cx).kind == kind)
    }

    /// Makes `target` take a carried view into the dock at `location`, into the
    /// place of the tab `at` or after the last one.
    pub(super) fn takes_views<E: InteractiveElement>(
        target: E,
        location: ViewLocation,
        at: Option<ViewId>,
        cx: &Context<Self>,
    ) -> E {
        target
            .drag_over::<CarriedView>(|style, _, _, _| style.bg(highlight()))
            .on_drop(cx.listener(move |this, view: &CarriedView, window, cx| {
                if this.shutdown.is_none() {
                    this.platform.move_view(&view.0, location, at.as_ref());
                    this.after_change(window, cx);
                }
            }))
    }

    /// Makes `target` take a carried document into `group`, into the place of
    /// the tab `at` or after the last one.
    pub(super) fn takes_documents<E: InteractiveElement>(
        target: E,
        group: GroupId,
        at: Option<DocumentId>,
        cx: &Context<Self>,
    ) -> E {
        target
            .drag_over::<CarriedDocument>(|style, _, _, _| style.bg(highlight()))
            .on_drop(cx.listener(move |this, tab: &CarriedDocument, window, cx| {
                if this.shutdown.is_none() {
                    (this.platform).move_tab(tab.group, tab.document, group, at);
                    this.entered = Some(tab.document);
                    this.after_change(window, cx);
                }
            }))
    }

    /// Makes `target` take a carried button into the place `to`.
    pub(super) fn takes_buttons<E: InteractiveElement>(
        target: E,
        to: ButtonPlace,
        cx: &Context<Self>,
    ) -> E {
        target
            .drag_over::<CarriedButton>(|style, _, _, _| style.bg(highlight()))
            .on_drop(cx.listener(move |this, from: &CarriedButton, window, cx| {
                if this.shutdown.is_none() {
                    this.platform.move_button(&from.0, &to);
                    this.after_change(window, cx);
                }
            }))
    }

    /// Makes `target`, the row of the folder `into`, take a carried row of the same
    /// `tree`.
    pub(super) fn takes_rows<E: InteractiveElement>(
        target: E,
        tree: ViewTarget,
        into: String,
        cx: &Context<Self>,
    ) -> E {
        target
            .drag_over::<CarriedRow>(|style, _, _, _| style.bg(highlight()))
            .on_drop(cx.listener(move |this, row: &CarriedRow, window, cx| {
                if this.shutdown.is_none() && row.tree == tree && row.node != into {
                    let (node, into) = (row.node.clone(), into.clone());
                    this.view_event(&tree, ViewEvent::TreeMove { node, into }, window, cx);
                }
            }))
    }

    /// The part of a dock that takes a carried view: everything below the
    /// tabs, or the `zone` where a hidden dock will appear.
    pub(super) fn view_zone(
        &self,
        location: ViewLocation,
        zone: Zone,
        cx: &Context<Self>,
    ) -> Option<Div> {
        if !self.carries(Carried::View, cx) {
            return None;
        }
        let id = format!("dock.{}.target", location.as_str());
        Some(self.zone(id, zone, place_name(location), |area| {
            Self::takes_views(area, location, None, cx)
        }))
    }

    /// The places beside and below the documents where docks appear that are
    /// not on screen, while a view is carried.
    pub(super) fn free_view_zones(&self, cx: &Context<Self>) -> Vec<Div> {
        let [left, left_lower, bottom, right] =
            ViewLocation::DOCKS.map(|location| self.is_dock_shown(location));
        let free = [
            (ViewLocation::Left, !left && !left_lower),
            (ViewLocation::LeftLower, !left && !left_lower),
            (ViewLocation::Bottom, !bottom),
            (ViewLocation::Right, !right),
        ];
        (free.into_iter())
            .filter(|(_, free)| *free)
            .filter_map(|(location, _)| self.view_zone(location, Zone::Dock(location), cx))
            .collect()
    }

    /// The parts of `group` that take a carried document. The only group offers
    /// to divide the document area; one of two takes the document as it is.
    pub(super) fn document_zones(
        &self,
        group: GroupId,
        prefix: &str,
        cx: &Context<Self>,
    ) -> Vec<Div> {
        if !self.carries(Carried::Document, cx) {
            return Vec::new();
        }
        let groups = self.platform.shell().editor_groups();
        let [only] = groups.groups() else {
            let zone = self.zone(format!("{prefix}.target"), Zone::Whole, "Here", |area| {
                Self::takes_documents(area, group, None, cx)
            });
            return vec![zone];
        };
        // The only tab has nothing to be put beside.
        if only.tabs().len() < 2 {
            return Vec::new();
        }
        [
            (SplitAxis::Right, "Split Right"),
            (SplitAxis::Down, "Split Down"),
        ]
        .map(|(axis, label)| {
            let id = format!("{prefix}.target.{}", axis.as_str());
            self.zone(id, Zone::Split(axis), label, |area| {
                area.drag_over::<CarriedDocument>(|style, _, _, _| style.bg(highlight()))
                    .on_drop(cx.listener(move |this, tab: &CarriedDocument, window, cx| {
                        if this.shutdown.is_none() {
                            this.platform.split_tab(axis, tab.document);
                            this.entered = Some(tab.document);
                            this.after_change(window, cx);
                        }
                    }))
            })
        })
        .into()
    }

    /// An area that takes a carried tab as `takes` makes it. Areas where
    /// nothing is drawn yet have an outline with their `label`.
    fn zone(
        &self,
        id: String,
        zone: Zone,
        label: &'static str,
        takes: impl FnOnce(Div) -> Div,
    ) -> Div {
        let area = zone.area().flex().items_center().justify_center();
        let area = match zone {
            Zone::Whole => area,
            _ => area
                .p_1()
                .border_2()
                .border_dashed()
                .border_color(accent())
                .bg(surface())
                .text_color(text())
                .font_semibold()
                .child(label),
        };
        takes(area).child(Probe::new(id, Role::Dock, label).element(&self.frame))
    }
}

/// The background of a place that takes the carried tab when it is let go now.
fn highlight() -> gpui::Rgba {
    gpui::Rgba { a: 0.3, ..accent() }
}

/// What the user reads as the name of a dock.
fn place_name(location: ViewLocation) -> &'static str {
    match location {
        ViewLocation::Left => "Left",
        ViewLocation::LeftLower => "Lower Left",
        ViewLocation::Right => "Right",
        _ => "Bottom",
    }
}
