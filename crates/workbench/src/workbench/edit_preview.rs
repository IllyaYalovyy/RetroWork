//! Renders the shared workspace edit preview using the component diff viewer.

use super::*;
use gpui::component::{
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffEvent, DiffFile, DiffMode, DiffState},
};
use retrowork_platform::workspace_edit::{PreviewDecision, PreviewFile};
use similar::TextDiff;
use std::{fmt::Write as _, path::Path, time::Instant};

pub(super) struct EditPreview {
    files: Vec<PreviewFile>,
    state: Entity<DiffState>,
    _events: Subscription,
}

impl Workbench {
    pub(super) fn render_edit_preview(
        &mut self,
        prefix: &str,
        target: ViewTarget,
        files: Vec<PreviewFile>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self
            .edit_preview
            .as_ref()
            .is_some_and(|shown| shown.files == files)
        {
            let state = match workspace_diff(&files, cx) {
                Ok(state) => state,
                Err(error) => {
                    return self.hint(prefix, &format!("Cannot display the changes: {error}"));
                }
            };
            let events = cx.subscribe(&state, |this, _, event, cx| {
                let (kind, file) = match event {
                    DiffEvent::FileCollapsed(file) => ("diff.file-collapsed", file),
                    DiffEvent::FileExpanded(file) => ("diff.file-expanded", file),
                    _ => return,
                };
                this.platform
                    .shell_mut()
                    .trace_mut()
                    .record(kind, file.as_ref());
                cx.notify();
            });
            self.edit_preview = Some(EditPreview {
                files,
                state,
                _events: events,
            });
        }
        let state = &self
            .edit_preview
            .as_ref()
            .expect("a preview was built")
            .state;
        let frame = Rc::clone(&self.frame);
        let file_prefix = format!("{prefix}.preview.file");
        let header_state = state.clone();
        let diff = Diff::new(state)
            .syntax_highlight(false)
            .render_header_suffix(move |file, _, cx| {
                Probe::new(
                    format!("{file_prefix}.{}", file.path()),
                    Role::Text,
                    file.path().to_string(),
                )
                .selected(header_state.read(cx).is_file_collapsed(file.path()))
                .value(format!("+{} -{}", file.additions(), file.deletions()))
                .element(&frame)
            });
        let buttons = [
            ("cancel", "Cancel", PreviewDecision::Cancel),
            ("apply", "Apply", PreviewDecision::Apply),
        ]
        .into_iter()
        .map(|(id, label, event)| {
            let control = format!("{prefix}.preview.{id}");
            let target = target.clone();
            let button = Button::new(eid(control.clone()))
                .label(label)
                .small()
                .when(id == "apply", |button| button.primary());
            div()
                .relative()
                .child(button.on_click(cx.listener({
                    let control = control.clone();
                    move |this, _: &ClickEvent, window, cx| {
                        this.activated(&control);
                        if this.view_event(&target, event.into(), window, cx) {
                            this.edit_preview = None;
                        }
                    }
                })))
                .child(Probe::new(control, Role::Button, label).element(&self.frame))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .child("Review changes")
                    .child(div().flex().gap_2().children(buttons)),
            )
            .child(div().flex_1().min_h_0().child(diff.size_full()))
            .into_any_element()
    }
}

/// Builds the component diff for a set of checked text changes.
pub fn workspace_diff(
    files: &[PreviewFile],
    app: &mut App,
) -> Result<Entity<DiffState>, gpui::component::diff::DiffParseError> {
    let deadline = Instant::now() + Duration::from_millis(100);
    let base = common_parent(files);
    let diffs = files
        .iter()
        .map(|file| diff_file(file, base, deadline))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(app.new(|cx| DiffState::new(diffs, cx).with_mode(DiffMode::Unified)))
}

/// The common directory keeps long absolute prefixes out of each file header.
fn common_parent(files: &[PreviewFile]) -> &Path {
    let Some(first) = files.first() else {
        return Path::new("");
    };
    first
        .path
        .ancestors()
        .skip(1)
        .find(|parent| files.iter().all(|file| file.path.starts_with(parent)))
        .unwrap_or_else(|| Path::new(""))
}

fn diff_file(
    file: &PreviewFile,
    base: &Path,
    deadline: Instant,
) -> Result<DiffFile, gpui::component::diff::DiffParseError> {
    let mut display = file
        .path
        .strip_prefix(base)
        .unwrap_or(&file.path)
        .display()
        .to_string();
    if let Some(label) = &file.label {
        let _ = write!(display, " ({label})");
    }
    let mut escaped = String::with_capacity(display.len());
    for character in display.chars() {
        if character.is_control() || character == '\\' {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    let side = |prefix, present| {
        if present {
            format!("{prefix}/{escaped}")
        } else {
            "/dev/null".into()
        }
    };
    let old = side('a', file.before.is_some());
    let new = side('b', file.after.is_some());
    let mut patch = format!("--- {old}\n+++ {new}\n");
    let diff = TextDiff::configure().deadline(deadline).diff_lines(
        file.before.as_deref().unwrap_or(""),
        file.after.as_deref().unwrap_or(""),
    );
    for hunk in diff.unified_diff().context_radius(2).iter_hunks() {
        let _ = writeln!(patch, "{}", hunk.header());
        for change in hunk.iter_changes() {
            let text = change.value();
            let line = text.strip_suffix('\n').unwrap_or(text);
            // The parser treats CRLF as a patch delimiter. Keep CR visible so
            // changes between LF, CRLF and CR can be reviewed.
            let _ = writeln!(patch, "{}{}", change.tag(), line.replace('\r', "␍"));
            if !text.ends_with(['\n', '\r']) {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
    }
    Ok(DiffFile::parse(&patch)?.remove(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::component::diff::DiffFileStatus;

    #[test]
    fn the_diff_shows_empty_file_operations_and_line_ending_changes() {
        let mut file = PreviewFile {
            path: "/work/app/src/test.rs".into(),
            label: None,
            before: None,
            after: Some("".into()),
        };
        let diff = diff_file(
            &file,
            Path::new("/work"),
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(diff.path().as_ref(), "app/src/test.rs");
        assert_eq!(diff.status(), DiffFileStatus::Added);
        file.before = Some("one\rtwo\r".into());
        file.after = Some("one\ntwo\r".into());
        let diff = diff_file(
            &file,
            Path::new("/work"),
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!((diff.additions(), diff.deletions()), (1, 1));
    }
}
