//! Size and visibility of the left and bottom docks.
//!
//! The layout is shell state: commands show and hide docks, the front end
//! reports a resize once a drag ends, and the platform saves the layout with
//! the rest of the session. Sizes are logical pixels.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contribution::ViewLocation;

/// Version of the saved layout. A saved layout of another version is not
/// used.
pub const LAYOUT_VERSION: u32 = 1;

/// The least and most a dock may measure, in logical pixels. The most is
/// also limited to part of the window; see [`DockLayout::limits`].
const LEFT_LIMITS: (f32, f32) = (140., 640.);
const BOTTOM_LIMITS: (f32, f32) = (70., 480.);

/// The largest share of the window a dock may take.
const MAX_SHARE: f32 = 0.6;

/// One dock: how large it is and whether it is shown.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockState {
    /// Width of the left dock or height of the bottom dock.
    pub size: f32,
    pub visible: bool,
}

/// The layout of both docks.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockLayout {
    version: u32,
    pub left: DockState,
    pub bottom: DockState,
}

impl Default for DockLayout {
    fn default() -> Self {
        Self {
            version: LAYOUT_VERSION,
            left: DockState {
                size: 230.,
                visible: true,
            },
            bottom: DockState {
                size: 190.,
                visible: true,
            },
        }
    }
}

impl std::fmt::Display for DockLayout {
    /// The sizes and visibility in one line, e.g. `left 230 shown, bottom 190 hidden`.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let word = |dock: &DockState| if dock.visible { "shown" } else { "hidden" };
        write!(
            formatter,
            "left {} {}, bottom {} {}",
            self.left.size,
            word(&self.left),
            self.bottom.size,
            word(&self.bottom)
        )
    }
}

impl DockLayout {
    /// The state of the dock at `location`; `None` for a location that is
    /// not a dock.
    pub fn dock(&self, location: ViewLocation) -> Option<&DockState> {
        match location {
            ViewLocation::Left => Some(&self.left),
            ViewLocation::Bottom => Some(&self.bottom),
            ViewLocation::Dialog => None,
        }
    }

    fn dock_mut(&mut self, location: ViewLocation) -> Option<&mut DockState> {
        match location {
            ViewLocation::Left => Some(&mut self.left),
            ViewLocation::Bottom => Some(&mut self.bottom),
            ViewLocation::Dialog => None,
        }
    }

    /// The smallest and largest size of the dock at `location` in a window
    /// whose docks share `available` pixels along the dock's own axis.
    /// The largest is never below the smallest.
    pub fn limits(location: ViewLocation, available: f32) -> (f32, f32) {
        let (least, most) = match location {
            ViewLocation::Bottom => BOTTOM_LIMITS,
            _ => LEFT_LIMITS,
        };
        (least, most.min(available * MAX_SHARE).max(least))
    }

    /// Sets the size of a dock, kept between its limits regardless of the
    /// window. A size that is not a finite number is ignored. Returns
    /// whether the layout changed.
    pub fn set_size(&mut self, location: ViewLocation, size: f32) -> bool {
        let (least, most) = Self::limits(location, f32::MAX);
        let Some(dock) = self.dock_mut(location).filter(|_| size.is_finite()) else {
            return false;
        };
        let size = size.clamp(least, most);
        let changed = dock.size != size;
        dock.size = size;
        changed
    }

    /// Shows or hides a dock. Returns whether the layout changed.
    pub fn set_visible(&mut self, location: ViewLocation, visible: bool) -> bool {
        let Some(dock) = self.dock_mut(location) else {
            return false;
        };
        let changed = dock.visible != visible;
        dock.visible = visible;
        changed
    }

    /// The layout saved as `saved`, or why it cannot be used. Sizes outside
    /// the limits are brought inside them.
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
        for location in [ViewLocation::Left, ViewLocation::Bottom] {
            let size = layout.dock(location).map_or(f32::NAN, |dock| dock.size);
            if !size.is_finite() || size <= 0. {
                return Err(format!(
                    "the {} dock size {size} is not usable",
                    location.as_str()
                ));
            }
            layout.set_size(location, size);
        }
        Ok(layout)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sizes_stay_between_the_limits() {
        let mut layout = DockLayout::default();
        assert!(layout.set_size(ViewLocation::Left, 10.));
        assert_eq!(layout.left.size, LEFT_LIMITS.0);
        assert!(layout.set_size(ViewLocation::Bottom, 9999.));
        assert_eq!(layout.bottom.size, BOTTOM_LIMITS.1);
        assert!(!layout.set_size(ViewLocation::Bottom, 9999.), "no change");
        assert!(!layout.set_size(ViewLocation::Left, f32::NAN));
        assert!(!layout.set_size(ViewLocation::Dialog, 300.));
        assert_eq!(layout.left.size, LEFT_LIMITS.0);
    }

    #[test]
    fn limits_follow_the_window_but_never_cross() {
        assert_eq!(DockLayout::limits(ViewLocation::Left, 1000.), (140., 600.));
        assert_eq!(DockLayout::limits(ViewLocation::Left, 5000.), (140., 640.));
        assert_eq!(DockLayout::limits(ViewLocation::Bottom, 500.), (70., 300.));
        assert_eq!(DockLayout::limits(ViewLocation::Bottom, 10.), (70., 70.));
    }

    #[test]
    fn the_layout_reads_as_one_line() {
        let mut layout = DockLayout::default();
        layout.set_visible(ViewLocation::Bottom, false);
        assert_eq!(layout.to_string(), "left 230 shown, bottom 190 hidden");
    }

    #[test]
    fn docks_are_shown_and_hidden_one_by_one() {
        let mut layout = DockLayout::default();
        assert!(layout.set_visible(ViewLocation::Left, false));
        assert!(!layout.set_visible(ViewLocation::Left, false));
        assert!(!layout.left.visible && layout.bottom.visible);
        assert!(!layout.set_visible(ViewLocation::Dialog, false));
        assert_eq!(layout.dock(ViewLocation::Dialog), None);
    }

    #[test]
    fn a_saved_layout_comes_back_with_its_sizes() {
        let mut layout = DockLayout::default();
        layout.set_size(ViewLocation::Left, 321.);
        layout.set_visible(ViewLocation::Bottom, false);
        let saved = serde_json::to_value(layout).unwrap();
        assert_eq!(DockLayout::restore(&saved), Ok(layout));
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
