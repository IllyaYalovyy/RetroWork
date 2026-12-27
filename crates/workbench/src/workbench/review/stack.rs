//! Where the files of a review are in its one scroll.

use std::cell::Cell;

use gpui::{Bounds, Point, Size, component::scroll::ScrollbarHandle, point, size};

use super::*;

/// Height of the row that names a file.
pub(super) fn header_height() -> f64 {
    f64::from(scaled(30.).round())
}

/// Room between a file and the next one.
pub(super) fn gap() -> f64 {
    f64::from(scaled(12.).round())
}

/// The place of one file: its header, then its rows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Section {
    /// Top of the header, from the top of the review.
    pub(super) top: f64,
    /// Height of the rows.
    pub(super) body: f64,
}

impl Section {
    /// Top of the first row.
    pub(super) fn rows_top(&self) -> f64 {
        self.top + header_height()
    }

    /// Bottom of the last row.
    pub(super) fn rows_end(&self) -> f64 {
        self.rows_top() + self.body
    }
}

/// Stacks files whose rows have the heights `bodies`, and returns their
/// places and the height of them all.
pub(super) fn stack(bodies: impl IntoIterator<Item = f64>) -> (Vec<Section>, f64) {
    let mut top = 0.;
    let sections = (bodies.into_iter())
        .map(|body| {
            let section = Section { top, body };
            top = section.rows_end() + gap();
            section
        })
        .collect();
    (sections, top)
}

/// The part of a file's rows that is in view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Slice {
    /// Its top, from the top of the window.
    pub(super) top: f64,
    pub(super) height: f64,
    /// The height of the rows above it that are out of view.
    pub(super) above: f64,
}

/// Where a file is in a window of `height` whose top is at `top` in the
/// review: the top of its header, which stays at the top of the window while
/// rows of the file are in view, and the rows below the header.
pub(super) fn in_window(section: &Section, top: f64, height: f64) -> Option<(f64, Option<Slice>)> {
    let title = header_height();
    let (start, end) = (section.top - top, section.rows_end() - top);
    if start >= height || end.max(start + title) <= 0. {
        return None;
    }
    let header = if start < 0. {
        (end - title).clamp(start, 0.)
    } else {
        start
    };
    let rows = section.rows_top() - top;
    let first = rows.max(header + title);
    let slice = Slice {
        top: first,
        height: end.min(height) - first,
        above: first - rows,
    };
    Some((header, Some(slice).filter(|slice| slice.height > 0.)))
}

/// The scroll position of a review, shared with its scrollbar.
#[derive(Clone, Default)]
pub(super) struct StackScroll(Rc<ScrollState>);

#[derive(Default)]
struct ScrollState {
    top: Cell<f64>,
    content: Cell<f64>,
    view: Cell<Bounds<Pixels>>,
}

impl StackScroll {
    /// How far the top of the window is below the top of the review.
    pub(super) fn top(&self) -> f64 {
        self.0.top.get()
    }

    /// Scrolls to `top`, or as near as the content allows.
    pub(super) fn set_top(&self, top: f64) {
        let most = (self.0.content.get() - self.height()).max(0.);
        self.0.top.set(top.clamp(0., most));
    }

    /// The area that shows the files, as it was last laid out.
    pub(super) fn view(&self) -> Bounds<Pixels> {
        self.0.view.get()
    }

    /// Remembers the area that shows the files. Returns whether it changed.
    pub(super) fn set_view(&self, view: Bounds<Pixels>) -> bool {
        self.0.view.replace(view) != view
    }

    pub(super) fn height(&self) -> f64 {
        f64::from(f32::from(self.view().size.height))
    }

    pub(super) fn width(&self) -> f32 {
        self.view().size.width.into()
    }

    /// Sets the height of the files. The last one can be scrolled up to leave
    /// half of the window empty below it.
    pub(super) fn set_content(&self, files: f64) {
        self.0.content.set(files + self.height() / 2.);
        self.set_top(self.top());
    }

    /// Height of all that can be scrolled through.
    pub(super) fn content(&self) -> f64 {
        self.0.content.get()
    }

    /// Shows `rows` where they are if all of them are in view, and else with
    /// their top at a quarter of the window.
    pub(super) fn bring(&self, rows: std::ops::Range<f64>) {
        let title = header_height();
        let view = self.top() + title..self.top() + self.height();
        if rows.start < view.start || rows.end > view.end {
            self.set_top(rows.start - title - self.height() / 4.);
        }
    }

    /// Whether `rows` are more than the height of the window away from it.
    pub(super) fn is_far_from(&self, rows: &std::ops::Range<f64>) -> bool {
        let height = self.height();
        rows.end < self.top() - height || rows.start > self.top() + 2. * height
    }

    /// Scrolls for a key that is pressed while no text has the keyboard.
    /// Returns whether it is one that scrolls. `row` is the height of a row.
    pub(super) fn key(&self, key: &Keystroke, row: f32) -> bool {
        let row = f64::from(row);
        let page = (self.height() - header_height() - row).max(row);
        let top = match key.key.as_str() {
            _ if key.modifiers.modified() => return false,
            "up" => self.top() - row,
            "down" => self.top() + row,
            "pageup" => self.top() - page,
            "pagedown" | "space" => self.top() + page,
            "home" => 0.,
            "end" => f64::MAX,
            _ => return false,
        };
        self.set_top(top);
        true
    }

    /// Scrolls just far enough to show `rows`, from its top to its bottom, with
    /// `margin` around it and clear of the header at the top. Above, `file` is
    /// far enough, the top of the file with the rows.
    pub(super) fn show(&self, rows: std::ops::Range<f64>, margin: f64, file: f64) {
        let top = (rows.start - header_height() - margin).max(file);
        let bottom = rows.end + margin - self.height();
        if self.top() > top {
            self.set_top(top);
        } else if self.top() < bottom {
            self.set_top(bottom.min(top));
        }
    }
}

impl ScrollbarHandle for StackScroll {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.view()
    }

    fn offset(&self) -> Point<Pixels> {
        point(px(0.), gpui::px(-self.top() as f32))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.set_top(-f64::from(f32::from(offset.y)));
    }

    fn content_size(&self) -> Size<Pixels> {
        size(
            self.view().size.width,
            gpui::px(self.0.content.get() as f32),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: f64 = 30.;
    const GAP: f64 = 12.;

    fn scroll(content: f64, height: f32) -> StackScroll {
        let scroll = StackScroll::default();
        scroll.set_view(Bounds::new(Point::default(), size(px(100.), px(height))));
        scroll.set_content(content);
        scroll
    }

    #[test]
    fn files_follow_each_other_below_their_headers() {
        let (sections, height) = stack([40., 0., 100.]);
        assert_eq!(sections[0], Section { top: 0., body: 40. });
        assert_eq!(sections[1].top, HEADER + 40. + GAP);
        assert_eq!(sections[2].rows_top(), sections[2].top + HEADER);
        assert_eq!(height, sections[2].rows_end() + GAP);
    }

    #[test]
    fn a_header_stays_while_rows_of_its_file_are_in_view() {
        let section = Section {
            top: 100.,
            body: 400.,
        };
        let slice = |top, height, above| Some(Slice { top, height, above });
        // The window is 200 tall.
        assert_eq!(in_window(&section, 0., 100.), None);
        assert_eq!(
            in_window(&section, 0., 200.),
            Some((100., slice(100. + HEADER, 100. - HEADER, 0.)))
        );
        assert_eq!(
            in_window(&section, 150., 200.),
            Some((0., slice(HEADER, 200. - HEADER, 50.)))
        );
        // The end of the file pushes its header out.
        let end = section.rows_end();
        assert_eq!(
            in_window(&section, end - 20., 200.),
            Some((20. - HEADER, None))
        );
        assert_eq!(in_window(&section, end, 200.), None);
        let closed = Section { top: 0., body: 0. };
        assert_eq!(in_window(&closed, 10., 200.), Some((-10., None)));
    }

    #[test]
    fn showing_rows_scrolls_no_further_than_needed() {
        let scroll = scroll(1000., 200.);
        scroll.show(50.0..70., 20., 0.);
        assert_eq!(scroll.top(), 0., "the rows are in view");
        scroll.show(400.0..420., 20., 0.);
        assert_eq!(scroll.top(), 240.);
        scroll.show(300.0..320., 20., 0.);
        assert_eq!(scroll.top(), 240., "still in view");
        scroll.show(100.0..120., 20., 0.);
        assert_eq!(scroll.top(), 100. - HEADER - 20.);
        scroll.show(500.0..900., 0., 0.);
        assert_eq!(scroll.top(), 500. - HEADER, "a tall change shows its top");
        scroll.show(118.0..138., 20., 90.);
        assert_eq!(scroll.top(), 90., "nothing above the file is needed");
        scroll.set_top(5000.);
        assert_eq!(scroll.top(), 900.);
        scroll.set_top(-1.);
        assert_eq!(scroll.top(), 0.);
        scroll.bring(100.0..140.);
        assert_eq!(scroll.top(), 0., "all of it is in view");
        scroll.bring(180.0..220.);
        assert_eq!(scroll.top(), 180. - HEADER - 50.);
    }

    #[test]
    fn keys_scroll_by_rows_and_pages_and_to_the_ends() {
        let scroll = scroll(1000., 200.);
        let key = |name: &'static str| scroll.key(&Keystroke::parse(name).unwrap(), 20.);
        assert!(key("down"));
        assert_eq!(scroll.top(), 20.);
        assert!(key("pagedown"));
        assert_eq!(scroll.top(), 20. + 200. - HEADER - 20.);
        assert!(key("end"));
        assert_eq!(scroll.top(), 900.);
        assert!(key("up") && key("pageup") && key("home"));
        assert_eq!(scroll.top(), 0.);
        assert!(!key("a") && !key("ctrl-end"));
    }
}
