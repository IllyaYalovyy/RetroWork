//! Renders the shared workspace edit preview using the component diff viewer.

use super::*;
use gpui::component::{
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffEvent, DiffFile, DiffMode, DiffParseError, DiffState},
};
use retrowork_platform::workspace_edit::{PreviewDecision, PreviewFile};
use similar::TextDiff;
use std::{collections::HashSet, fmt::Write as _, path::Path, sync::Arc, time::Instant};

pub(super) struct EditPreview {
    files: Vec<PreviewFile>,
    state: Entity<DiffState>,
    _events: Subscription,
}

impl Workbench {
    /// The diff of `files`, which is made anew for others than before.
    fn edit_diff(
        &mut self,
        files: Vec<PreviewFile>,
        cx: &mut Context<Self>,
    ) -> Result<Entity<DiffState>, DiffParseError> {
        if let Some(shown) = &self.edit_preview
            && shown.files == files
        {
            return Ok(shown.state.clone());
        }
        let state = workspace_diff(&files, cx)?;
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
            state: state.clone(),
            _events: events,
        });
        Ok(state)
    }

    /// Gives the keyboard to the changes to `files`, also when they are about to be
    /// drawn for the first time.
    pub(super) fn enter_edit_preview(
        &mut self,
        files: Vec<PreviewFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Ok(state) = self.edit_diff(files, cx) {
            state.focus_handle(cx).focus(window, cx);
        }
    }

    fn decide_edit(
        &mut self,
        target: &ViewTarget,
        decision: PreviewDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view_event(target, decision.into(), window, cx) {
            self.edit_preview = None;
        }
    }

    pub(super) fn render_edit_preview(
        &mut self,
        prefix: &str,
        target: ViewTarget,
        files: Vec<PreviewFile>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = match self.edit_diff(files, cx) {
            Ok(state) => state,
            Err(error) => {
                return self.hint(prefix, &format!("Cannot display the changes: {error}"));
            }
        };
        let keyboard = state.focus_handle(cx);
        let frame = Rc::clone(&self.frame);
        let file_prefix = format!("{prefix}.preview.file");
        // The diff cannot be read while it draws the header that stays in view.
        let shown = state.read(cx);
        let collapsed: HashSet<_> = (shown.files().iter())
            .map(|file| file.path().clone())
            .filter(|path| shown.is_file_collapsed(path))
            .collect();
        let diff = Diff::new(&state)
            .syntax_highlight(false)
            .render_header_suffix(move |file, _, _| {
                Probe::new(
                    format!("{file_prefix}.{}", file.path()),
                    Role::Text,
                    file.path().to_string(),
                )
                .selected(collapsed.contains(file.path()))
                .value(format!("+{} -{}", file.additions(), file.deletions()))
                .covering()
                .element(&frame)
            });
        let mut buttons = div().flex().gap_2();
        for (id, label, event) in [
            ("cancel", "Cancel", PreviewDecision::Cancel),
            ("apply", "Apply", PreviewDecision::Apply),
        ] {
            let control = format!("{prefix}.preview.{id}");
            let button = Button::new(eid(control.clone()))
                .label(label)
                .small()
                .when(id == "apply", |button| button.primary())
                .on_click(cx.listener({
                    let (control, target) = (control.clone(), target.clone());
                    move |this, _: &ClickEvent, window, cx| {
                        this.activated(&control);
                        this.decide_edit(&target, event, window, cx);
                    }
                }));
            let probe = Probe::new(control, Role::Button, label).element(&self.frame);
            buttons = buttons.child(div().relative().child(button).child(probe));
        }
        let title = match keyboard.is_focused(window) {
            true => "Review changes: Enter applies them, Escape discards them",
            false => "Review changes",
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let decision = match event.keystroke.key.as_str() {
                    "enter" => PreviewDecision::Apply,
                    "escape" => PreviewDecision::Cancel,
                    _ => return,
                };
                if keyboard.is_focused(window) && !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    this.decide_edit(&target, decision, window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .child(buttons),
            )
            .child(div().flex_1().min_h_0().child(diff.size_full()))
            .into_any_element()
    }
}

/// Builds the component diff for a set of checked text changes.
pub fn workspace_diff(
    files: &[PreviewFile],
    app: &mut App,
) -> Result<Entity<DiffState>, DiffParseError> {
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
    let paths = (files.iter()).flat_map(|file| [Some(&file.path), file.moved_from.as_ref()]);
    let paths: Vec<_> = paths.flatten().collect();
    (first.path.ancestors().skip(1))
        .find(|parent| paths.iter().all(|path| path.starts_with(parent)))
        .unwrap_or_else(|| Path::new(""))
}

fn diff_file(
    file: &PreviewFile,
    base: &Path,
    deadline: Instant,
) -> Result<DiffFile, DiffParseError> {
    let side = |prefix, path: &Path, text: &Option<Arc<str>>| {
        if text.is_none() {
            return "/dev/null".to_owned();
        }
        let mut name = format!(
            "{prefix}/{}",
            path.strip_prefix(base).unwrap_or(path).display()
        );
        if let Some(label) = &file.label {
            let _ = write!(name, " ({label})");
        }
        let mut escaped = String::with_capacity(name.len());
        for character in name.chars() {
            if character.is_control() || character == '\\' {
                escaped.extend(character.escape_default());
            } else {
                escaped.push(character);
            }
        }
        escaped
    };
    let before = file.moved_from.as_ref().unwrap_or(&file.path);
    let old = side('a', before, &file.before);
    let new = side('b', &file.path, &file.after);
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
            moved_from: None,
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
        // A file that moves is one file with two names, also if its text stays.
        file.moved_from = Some("/work/app/src/old name.rs".into());
        file.before = file.after.clone();
        let diffs = [file];
        let base = common_parent(&diffs);
        let diff = diff_file(&diffs[0], base, Instant::now() + Duration::from_secs(1)).unwrap();
        assert_eq!(diff.original_path().unwrap().as_ref(), "old name.rs");
        assert_eq!(diff.path().as_ref(), "test.rs");
        assert_eq!((diff.additions(), diff.deletions()), (0, 0));
    }
}
