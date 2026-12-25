//! The list of the document tabs that appears while the user goes through them
//! in the order they were used. It is there for as long as Ctrl is held.

use super::*;
use gpui::{Modifiers, Task};
use std::path::Path;

/// How long going through the tabs takes before the list appears. A quick press
/// only switches to the last tab.
const SOON: Duration = Duration::from_millis(150);
/// How many tabs the list shows.
const MOST_ROWS: usize = 24;

/// The user goes through the tabs.
pub(super) struct Passing {
    /// Whether the list is on screen.
    shown: bool,
    _soon: Task<()>,
}

impl Workbench {
    /// Follows which `modifiers` are held. Alt shows the letters of the menus.
    pub(super) fn follow_modifiers(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let alt = modifiers == Modifiers::alt();
        if std::mem::replace(&mut self.alt_held, alt) != alt {
            cx.notify();
        }
        self.follow_passing(modifiers, cx);
    }

    /// Follows how the user goes through the tabs, which is over as soon as none
    /// of the `modifiers` is held.
    fn follow_passing(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let passes = self.platform.shell().editor_groups().focused().is_passing();
        if !modifiers.modified() {
            if passes {
                self.platform.shell_mut().settle_tabs();
            }
            if self.passing.take().is_some() {
                cx.notify();
            }
        } else if passes && self.passing.is_none() {
            let soon = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SOON).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(passing) = &mut this.passing {
                        passing.shown = true;
                        cx.notify();
                    }
                });
            });
            self.passing = Some(Passing {
                shown: false,
                _soon: soon,
            });
        }
    }

    /// Takes the modifiers for released when another window gets the keyboard,
    /// because their release goes there.
    pub(super) fn release_modifiers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            self.follow_modifiers(Modifiers::none(), cx);
        }
    }

    /// The tabs of the focused group over the window, the one used last first.
    pub(super) fn render_passing(&self) -> Option<AnyElement> {
        self.passing.as_ref().filter(|passing| passing.shown)?;
        let shell = self.platform.shell();
        let group = shell.editor_groups().focused();
        let documents: Vec<_> = (group.tabs_by_use().into_iter())
            .filter_map(|id| shell.document(id))
            .collect();
        let front = (documents.iter()).position(|document| Some(document.id) == group.active())?;
        // The one in front stays in sight.
        let first = (front + 1).saturating_sub(MOST_ROWS);
        let rows = (documents.into_iter().enumerate())
            .skip(first)
            .take(MOST_ROWS)
            .map(|(index, document)| {
                let title = document.title.clone();
                let folder = document
                    .backing_file()
                    .map(last_folders)
                    .unwrap_or_default();
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(px(24.))
                    .px_3()
                    .when(index == front, |row| row.bg(selection()))
                    .child(div().flex_none().child(title.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(px(12.))
                            .text_color(text_muted())
                            .child(folder),
                    )
                    .child(
                        Probe::new(format!("tabs.used.{index}"), Role::MenuItem, title)
                            .selected(index == front)
                            .element(&self.frame),
                    )
            });
        let list = div()
            .w(px(460.))
            .max_w_full()
            .py_1()
            .bg(surface())
            .border_1()
            .border_color(border())
            .rounded(px(6.))
            .shadow_lg()
            .children(rows);
        let place = div()
            .absolute()
            .inset_0()
            .pt(px(96.))
            .flex()
            .justify_center();
        Some(place.items_start().child(list).into_any_element())
    }
}

/// The last two folders of the file at `path`, which tell files of the same name
/// apart.
fn last_folders(path: &Path) -> String {
    let folders: Vec<_> = (path.parent().into_iter())
        .flat_map(Path::iter)
        .map(|folder| folder.to_string_lossy())
        .collect();
    folders[folders.len().saturating_sub(2)..].join("/")
}
