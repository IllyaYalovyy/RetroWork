//! Keeps the size of the window for the next start.

use super::*;
use gpui::WindowBounds;
use retrowork_platform::WindowSize;

/// How long the window keeps its size before that counts. A window on its way
/// to being maximized can fill the screen before it says so.
const REST: Duration = Duration::from_millis(500);

impl Workbench {
    /// Tells the platform how large the window is once that has settled.
    pub(super) fn follow_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_rest = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let _ = this.update_in(cx, |this, window, _| {
                let shell = this.platform.shell_mut();
                let size = size_of(window.window_bounds(), shell.window_size());
                shell.set_window_size(size);
            });
        }));
    }
}

/// The size of a window with `bounds`. One that fills the screen keeps the
/// size that it had `before`.
fn size_of(bounds: WindowBounds, before: Option<WindowSize>) -> WindowSize {
    let maximized = !matches!(bounds, WindowBounds::Windowed(_));
    if let Some(before) = before.filter(|_| maximized) {
        return WindowSize {
            maximized,
            ..before
        };
    }
    let size = bounds.get_bounds().size;
    WindowSize {
        width: size.width.into(),
        height: size.height.into(),
        maximized,
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, TestAppContext, point, size};

    use super::*;

    #[gpui::test]
    fn the_size_of_the_window_counts_once_it_has_settled(cx: &mut TestAppContext) {
        let (window, workbench) = open_test_workbench(Platform::builder().build(), cx);
        let known = |cx: &TestAppContext| {
            workbench.read_with(cx, |workbench, _| workbench.platform.shell().window_size())
        };
        cx.simulate_window_resize(window, size(px(1500.), px(900.)));
        cx.simulate_window_resize(window, size(px(1400.), px(800.)));
        cx.run_until_parked();
        assert_eq!(known(cx), None);
        cx.executor().advance_clock(REST);
        cx.run_until_parked();
        let settled = WindowSize {
            width: 1400.,
            height: 800.,
            maximized: false,
        };
        assert_eq!(known(cx), Some(settled));
    }

    #[test]
    fn a_maximized_window_keeps_the_size_to_return_to() {
        let screen = Bounds::new(point(px(0.), px(0.)), size(px(2560.), px(1440.)));
        let before = WindowSize {
            width: 1400.,
            height: 800.,
            maximized: false,
        };
        let maximized = size_of(WindowBounds::Maximized(screen), Some(before));
        assert_eq!((maximized.width, maximized.height), (1400., 800.));
        assert!(maximized.maximized);
        let first = size_of(WindowBounds::Maximized(screen), None);
        assert_eq!((first.width, first.height), (2560., 1440.));
    }
}
