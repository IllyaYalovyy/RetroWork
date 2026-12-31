//! The size and visibility of the docks, and which views they hold in which
//! order.
//!
//! The layout is shell state: commands show and hide docks and move views, the
//! front end reports a resize or a dropped tab once a drag ends, and the
//! platform saves the layout with the rest of the session. Sizes are logical
//! pixels.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    contribution::{ViewLocation, ViewSpec},
    id::ViewId,
};

/// Version of the saved layout. A saved layout of another version is not
/// used. A field added with a default keeps the version.
pub const LAYOUT_VERSION: u32 = 1;

/// The least and most a dock may measure, in logical pixels. The most is
/// also limited to part of the window; see [`DockLayout::limits`].
const SIDE_LIMITS: (f32, f32) = (140., 640.);
const BOTTOM_LIMITS: (f32, f32) = (70., 480.);

/// The least height of each pane of the left dock.
const LEAST_PANE_HEIGHT: f32 = 70.;

/// The largest share of the window a dock may take.
const MAX_SHARE: f32 = 0.6;

/// One dock: how large it is and whether it is shown.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockState {
    /// Width of the left or right dock, or height of the bottom dock or the
    /// lower left pane.
    pub size: f32,
    /// Whether the dock is shown.
    pub visible: bool,
}

/// The layout of the docks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockLayout {
    version: u32,
    /// The left dock, with both of its panes.
    pub left: DockState,
    /// The lower pane of the left dock, which is shown only while the dock is.
    #[serde(default = "default_left_lower")]
    pub left_lower: DockState,
    /// The bottom dock's size and visibility.
    pub bottom: DockState,
    /// The right dock's size and visibility. Without views it is not shown.
    #[serde(default = "default_right")]
    pub right: DockState,
    /// The docks of the views that the user moved out of their own one. The
    /// view of a module that is not loaded is kept.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    moved: BTreeMap<ViewId, ViewLocation>,
    /// The order the user gave the views of a dock. Views that are not named
    /// follow in the order they were registered with.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    order: BTreeMap<ViewLocation, Vec<ViewId>>,
    /// What a layout has instead of `moved` that was saved when views could be
    /// moved to the right dock only.
    #[serde(default, skip_serializing)]
    on_right: BTreeSet<ViewId>,
    /// The views whose tab was opened (`true`) or closed (`false`) against
    /// what [`ViewSpec::on_demand`] says.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) tabs: BTreeMap<ViewId, bool>,
}

fn default_left_lower() -> DockState {
    DockState {
        size: 240.,
        visible: true,
    }
}

fn default_right() -> DockState {
    DockState {
        size: 320.,
        visible: true,
    }
}

impl Default for DockLayout {
    fn default() -> Self {
        Self {
            version: LAYOUT_VERSION,
            left: DockState {
                size: 300.,
                visible: true,
            },
            left_lower: default_left_lower(),
            bottom: DockState {
                size: 260.,
                visible: true,
            },
            right: default_right(),
            moved: BTreeMap::new(),
            order: BTreeMap::new(),
            on_right: BTreeSet::new(),
            tabs: BTreeMap::new(),
        }
    }
}

impl std::fmt::Display for DockLayout {
    /// The layout in one line, e.g. `left 300 shown, left-lower 240 hidden,
    /// bottom 260 shown, right 320 shown`, followed by the views that were
    /// moved, the docks whose tabs were arranged and the tabs that were opened
    /// and closed, e.g. `, output in right, right arranged, tab
    /// projects.coverage opened`.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let word = |dock: &DockState| if dock.visible { "shown" } else { "hidden" };
        write!(
            formatter,
            "left {} {}, left-lower {} {}, bottom {} {}, right {} {}",
            self.left.size,
            word(&self.left),
            self.left_lower.size,
            word(&self.left_lower),
            self.bottom.size,
            word(&self.bottom),
            self.right.size,
            word(&self.right),
        )?;
        for (view, place) in &self.moved {
            write!(formatter, ", {view} in {}", place.as_str())?;
        }
        for place in self.order.keys() {
            write!(formatter, ", {} arranged", place.as_str())?;
        }
        for (view, open) in &self.tabs {
            let state = if *open { "opened" } else { "closed" };
            write!(formatter, ", tab {view} {state}")?;
        }
        Ok(())
    }
}

impl DockLayout {
    /// Whether `view` has a tab in its dock.
    pub fn has_tab(&self, view: &ViewSpec) -> bool {
        (self.tabs.get(&view.id).copied()).unwrap_or(!view.on_demand)
    }

    /// Gives `view` a tab in its dock or takes it away.
    pub fn set_tab(&mut self, view: &ViewSpec, open: bool) {
        if open == view.on_demand {
            self.tabs.insert(view.id.clone(), open);
        } else {
            self.tabs.remove(&view.id);
        }
    }

    /// The dock that holds `view`.
    pub fn place_of(&self, view: &ViewSpec) -> ViewLocation {
        match view.location {
            own @ (ViewLocation::Dialog | ViewLocation::Output) => own,
            own => self.moved.get(&view.id).copied().unwrap_or(own),
        }
    }

    /// Brings `views` of the dock at `location` into the order the user gave
    /// them.
    pub(crate) fn arrange(&self, location: ViewLocation, views: &mut [&ViewSpec]) {
        if let Some(order) = self.order.get(&location) {
            views.sort_by_key(|view| {
                (order.iter().position(|id| *id == view.id)).unwrap_or(usize::MAX)
            });
        }
    }

    /// Puts `view` in the dock at `location`, whose views are in `order` then.
    pub(crate) fn put(&mut self, view: &ViewSpec, location: ViewLocation, order: Vec<ViewId>) {
        self.forget_place(&view.id);
        if location != view.location {
            self.moved.insert(view.id.clone(), location);
        }
        self.order.insert(location, order);
    }

    /// Shows the dock at `location` with a tab for `view`, in no particular
    /// place.
    pub(crate) fn open(&mut self, view: &ViewSpec, location: ViewLocation) {
        self.forget_place(&view.id);
        if location != view.location {
            self.moved.insert(view.id.clone(), location);
        }
        self.set_tab(view, true);
        self.set_visible(location, true);
    }

    /// Sends `view` back to the dock it was registered for.
    pub(crate) fn send_home(&mut self, view: &ViewSpec) {
        self.forget_place(&view.id);
    }

    fn forget_place(&mut self, view: &ViewId) {
        self.moved.remove(view);
        self.order.retain(|_, views| {
            views.retain(|id| id != view);
            !views.is_empty()
        });
    }

    /// Whether `other` holds the same views in the same tabs and order.
    pub(crate) fn has_same_tabs(&self, other: &Self) -> bool {
        self.moved == other.moved && self.order == other.order && self.tabs == other.tabs
    }

    /// The size of the dock at `location`; `None` for a location that is not a
    /// dock.
    pub fn size(&self, location: ViewLocation) -> Option<f32> {
        match location {
            ViewLocation::Left => Some(self.left.size),
            ViewLocation::LeftLower => Some(self.left_lower.size),
            ViewLocation::Bottom => Some(self.bottom.size),
            ViewLocation::Right => Some(self.right.size),
            ViewLocation::Dialog | ViewLocation::Output => None,
        }
    }

    /// Whether the dock at `location` is shown while it has views.
    pub fn is_visible(&self, location: ViewLocation) -> bool {
        match location {
            ViewLocation::Left => self.left.visible,
            ViewLocation::LeftLower => self.left.visible && self.left_lower.visible,
            ViewLocation::Bottom => self.bottom.visible,
            ViewLocation::Right => self.right.visible,
            ViewLocation::Dialog | ViewLocation::Output => false,
        }
    }

    /// The smallest and largest size of the dock at `location` in a window
    /// whose docks share `available` pixels along the dock's own axis; for the
    /// lower left pane, the height of the left dock. The largest is never
    /// below the smallest.
    pub fn limits(location: ViewLocation, available: f32) -> (f32, f32) {
        let (least, most) = match location {
            ViewLocation::LeftLower => (LEAST_PANE_HEIGHT, available - LEAST_PANE_HEIGHT),
            ViewLocation::Bottom => (BOTTOM_LIMITS.0, BOTTOM_LIMITS.1.min(available * MAX_SHARE)),
            _ => (SIDE_LIMITS.0, SIDE_LIMITS.1.min(available * MAX_SHARE)),
        };
        (least, most.max(least))
    }

    /// Sets the size of a dock, kept between its limits regardless of the
    /// window. A size that is not a finite number is ignored. Returns
    /// whether the layout changed.
    pub fn set_size(&mut self, location: ViewLocation, size: f32) -> bool {
        let slot = match location {
            ViewLocation::Left => &mut self.left.size,
            ViewLocation::LeftLower => &mut self.left_lower.size,
            ViewLocation::Bottom => &mut self.bottom.size,
            ViewLocation::Right => &mut self.right.size,
            ViewLocation::Dialog | ViewLocation::Output => return false,
        };
        if !size.is_finite() {
            return false;
        }
        let (least, most) = Self::limits(location, f32::MAX);
        let size = size.clamp(least, most);
        let changed = *slot != size;
        *slot = size;
        changed
    }

    /// Shows or hides a dock. Showing the lower left pane shows the left dock
    /// too. Returns whether the layout changed.
    pub fn set_visible(&mut self, location: ViewLocation, visible: bool) -> bool {
        let shown = |layout: &Self| {
            [
                &layout.left,
                &layout.left_lower,
                &layout.bottom,
                &layout.right,
            ]
            .map(|dock| dock.visible)
        };
        let before = shown(self);
        match location {
            ViewLocation::Left => self.left.visible = visible,
            ViewLocation::LeftLower => {
                self.left_lower.visible = visible;
                self.left.visible |= visible;
            }
            ViewLocation::Bottom => self.bottom.visible = visible,
            ViewLocation::Right => self.right.visible = visible,
            ViewLocation::Dialog | ViewLocation::Output => {}
        }
        before != shown(self)
    }

    /// The layout saved as `saved`, or why it cannot be used. Sizes outside
    /// the limits are brought inside them. A layout saved without the lower left
    /// pane or the right dock has their defaults.
    pub fn restore(saved: &Value) -> Result<Self, String> {
        let version = saved.get("version").and_then(Value::as_u64);
        if version != Some(u64::from(LAYOUT_VERSION)) {
            return Err(match version {
                Some(found) => format!("it was saved as layout version {found}"),
                None => "it has no layout version".to_owned(),
            });
        }
        let mut layout: Self = serde_json::from_value(saved.clone())
            .map_err(|error| format!("it is not a dock layout: {error}"))?;
        for location in ViewLocation::DOCKS {
            let size = layout.size(location).unwrap_or(f32::NAN);
            if !size.is_finite() || size <= 0. {
                return Err(format!(
                    "the {} dock size {size} is not usable",
                    location.as_str()
                ));
            }
            layout.set_size(location, size);
        }
        for view in std::mem::take(&mut layout.on_right) {
            layout.moved.insert(view, ViewLocation::Right);
        }
        (layout.moved).retain(|_, dock| ViewLocation::DOCKS.contains(dock));
        Ok(layout)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn view(id: &'static str, location: ViewLocation) -> ViewSpec {
        ViewSpec {
            id: ViewId::literal(id),
            title: id.to_owned(),
            location,
            on_demand: false,
            order: 0,
            owner: crate::ModuleId::literal("test"),
        }
    }

    #[test]
    fn views_keep_the_dock_and_the_order_the_user_gave_them() {
        let (bottom, right) = (ViewLocation::Bottom, ViewLocation::Right);
        let views = ["a", "b", "c"].map(|id| view(id, bottom));
        let [a, b, c] = &views;
        let ids = |names: &[&'static str]| -> Vec<ViewId> {
            names.iter().map(|name| ViewId::literal(name)).collect()
        };
        let mut layout = DockLayout::default();
        layout.put(c, bottom, ids(&["c", "a"]));
        let mut shown = vec![a, b, c];
        layout.arrange(bottom, &mut shown);
        assert_eq!(shown, [c, a, b], "a view without a place goes to the end");

        layout.put(a, right, ids(&["a"]));
        assert_eq!([a, b].map(|view| layout.place_of(view)), [right, bottom]);
        assert_eq!(
            layout.to_string().split_once("right 320 shown").unwrap().1,
            ", a in right, bottom arranged, right arranged"
        );
        let saved = serde_json::to_value(&layout).unwrap();
        assert_eq!(DockLayout::restore(&saved), Ok(layout.clone()));

        layout.send_home(a);
        layout.send_home(c);
        assert_eq!(layout, DockLayout::default());
        let dialog = view("d", ViewLocation::Dialog);
        assert_eq!(layout.place_of(&dialog), ViewLocation::Dialog);
    }

    #[test]
    fn a_layout_saved_before_views_could_go_anywhere_is_still_read() {
        let mut saved = serde_json::to_value(DockLayout::default()).unwrap();
        saved["on_right"] = json!(["a"]);
        let layout = DockLayout::restore(&saved).unwrap();
        let moved = view("a", ViewLocation::Bottom);
        assert_eq!(layout.place_of(&moved), ViewLocation::Right);
        assert!(!serde_json::to_string(&layout).unwrap().contains("on_right"));
    }

    #[test]
    fn sizes_stay_between_the_limits() {
        let mut layout = DockLayout::default();
        assert!(layout.set_size(ViewLocation::Left, 10.));
        assert_eq!(layout.left.size, SIDE_LIMITS.0);
        assert!(layout.set_size(ViewLocation::Right, 9999.));
        assert_eq!(layout.right.size, SIDE_LIMITS.1);
        assert!(layout.set_size(ViewLocation::LeftLower, 5.));
        assert_eq!(layout.left_lower.size, LEAST_PANE_HEIGHT);
        assert!(layout.set_size(ViewLocation::Bottom, 9999.));
        assert_eq!(layout.bottom.size, BOTTOM_LIMITS.1);
        assert!(!layout.set_size(ViewLocation::Bottom, 9999.), "no change");
        assert!(!layout.set_size(ViewLocation::Left, f32::NAN));
        assert!(!layout.set_size(ViewLocation::Dialog, 300.));
        assert_eq!(layout.left.size, SIDE_LIMITS.0);
    }

    #[test]
    fn limits_follow_the_window_but_never_cross() {
        assert_eq!(DockLayout::limits(ViewLocation::Left, 1000.), (140., 600.));
        assert_eq!(DockLayout::limits(ViewLocation::Left, 5000.), (140., 640.));
        assert_eq!(DockLayout::limits(ViewLocation::Bottom, 500.), (70., 300.));
        assert_eq!(DockLayout::limits(ViewLocation::Bottom, 10.), (70., 70.));
        // The panes of the left dock share its whole height.
        assert_eq!(
            DockLayout::limits(ViewLocation::LeftLower, 700.),
            (70., 630.)
        );
        assert_eq!(DockLayout::limits(ViewLocation::LeftLower, 10.), (70., 70.));
    }

    #[test]
    fn the_layout_reads_as_one_line() {
        let mut layout = DockLayout::default();
        layout.set_visible(ViewLocation::Bottom, false);
        assert_eq!(
            layout.to_string(),
            "left 300 shown, left-lower 240 shown, bottom 260 hidden, right 320 shown"
        );
    }

    #[test]
    fn docks_are_shown_and_hidden_one_by_one() {
        let mut layout = DockLayout::default();
        assert!(layout.set_visible(ViewLocation::Left, false));
        assert!(!layout.set_visible(ViewLocation::Left, false));
        assert!(!layout.left.visible && layout.bottom.visible);
        assert!(layout.set_visible(ViewLocation::Right, false));
        assert!(!layout.is_visible(ViewLocation::Right));
        assert!(!layout.set_visible(ViewLocation::Dialog, true));
        assert!(!layout.is_visible(ViewLocation::Dialog));
        assert_eq!(layout.size(ViewLocation::Dialog), None);
    }

    #[test]
    fn the_lower_left_pane_hides_alone_and_never_shows_without_its_dock() {
        let (dock, lower) = (ViewLocation::Left, ViewLocation::LeftLower);
        let mut layout = DockLayout::default();
        assert!(layout.set_visible(lower, false));
        assert!(layout.is_visible(dock) && !layout.is_visible(lower));
        // It stays hidden when its dock comes back.
        layout.set_visible(dock, false);
        layout.set_visible(dock, true);
        assert!(!layout.is_visible(lower));
        layout.set_visible(dock, false);
        assert!(layout.set_visible(lower, true));
        assert!(layout.is_visible(dock) && layout.is_visible(lower));
        layout.set_visible(dock, false);
        assert!(!layout.is_visible(lower));
    }

    #[test]
    fn a_saved_layout_comes_back_with_its_sizes() {
        let mut layout = DockLayout::default();
        layout.set_size(ViewLocation::Left, 321.);
        layout.set_visible(ViewLocation::Bottom, false);
        layout.set_size(ViewLocation::LeftLower, 150.);
        layout.set_visible(ViewLocation::LeftLower, false);
        layout.set_size(ViewLocation::Right, 345.);
        let saved = serde_json::to_value(&layout).unwrap();
        assert_eq!(DockLayout::restore(&saved), Ok(layout));
    }

    #[test]
    fn a_layout_saved_with_two_docks_keeps_their_sizes() {
        let saved = json!({
            "version": 1,
            "left": {"size": 301.0, "visible": false},
            "bottom": {"size": 123.0, "visible": true},
        });
        let layout = DockLayout::restore(&saved).unwrap();
        assert_eq!(
            layout.to_string(),
            "left 301 hidden, left-lower 240 shown, bottom 123 shown, right 320 shown"
        );
    }

    #[test]
    fn a_saved_layout_that_cannot_be_used_says_why() {
        let dock = json!({"size": 200.0, "visible": true});
        let bad = |value: Value| DockLayout::restore(&value).unwrap_err();
        assert!(bad(json!("text")).contains("no layout version"));
        assert!(bad(json!({"version": 0})).contains("layout version 0"));
        assert!(bad(json!({"version": 1, "left": dock})).contains("not a dock layout"));
        let flat = json!({"version": 1, "left": {"size": 0.0, "visible": true}, "bottom": dock});
        assert!(bad(flat).contains("left dock size"));
        let huge = json!({"version": 1, "left": dock, "bottom": {"size": 1e30, "visible": false}});
        let restored = DockLayout::restore(&huge).unwrap();
        assert_eq!(restored.bottom.size, BOTTOM_LIMITS.1);
        assert!(!restored.bottom.visible);
    }
}
