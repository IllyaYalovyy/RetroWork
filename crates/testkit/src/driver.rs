//! What a UI test can do, independent of how input reaches the application.
//!
//! A [`UiDriver`] delivers raw input (a pointer click at a position, a key
//! chord, typed text) and reads back what the window shows. It has no way to
//! call a command, a handler or a model: a scenario can only succeed if the
//! input really travels through hit testing, focus and key dispatch.
//!
//! [`Ui`] adds the vocabulary scenarios are written in: find an element by its
//! semantic id, click it where it is actually drawn, wait for an observable
//! condition.

use std::time::{Duration, Instant};

use retrowork_platform::TraceEvent;
use retrowork_workbench::semantics::{Rect, UiNode, UiSnapshot};

/// Success, or a message that says what was expected and what was seen.
pub type Outcome<T = ()> = Result<T, String>;

/// Delivers raw input to an application and observes its window.
pub trait UiDriver {
    /// How input is delivered, for reports: e.g. `xtest` or `gpui-test-platform`.
    fn input_route(&self) -> &'static str;

    /// The elements of the most recent frame.
    fn snapshot(&mut self) -> Outcome<UiSnapshot>;

    /// Trace events newer than sequence number `after`.
    fn trace_since(&mut self, after: u64) -> Outcome<Vec<TraceEvent>>;

    /// Moves the pointer without pressing a button.
    fn pointer_move(&mut self, at: (f32, f32)) -> Outcome;

    /// Moves the pointer to `at` and rests it there as long as a person
    /// waits for a tooltip.
    fn hover(&mut self, at: (f32, f32)) -> Outcome {
        self.pointer_move(at)
    }

    /// Presses or releases the Control modifier.
    fn control_key(&mut self, held: bool) -> Outcome;

    /// Presses and releases the left button `count` times at a position in
    /// window-relative logical pixels.
    fn pointer_click(&mut self, x: f32, y: f32, count: usize) -> Outcome;

    /// Presses and releases the right button once at a position in
    /// window-relative logical pixels.
    fn pointer_right_click(&mut self, x: f32, y: f32) -> Outcome;

    /// Presses the left button at `from`, moves to `to` and releases it, as
    /// a person drags. Positions are window-relative logical pixels.
    fn pointer_drag(&mut self, from: (f32, f32), to: (f32, f32)) -> Outcome;

    /// Turns the mouse wheel `notches` steps with the pointer at `at`, in
    /// window-relative logical pixels. Positive steps scroll forward (wheel
    /// down); negative steps scroll back.
    fn pointer_scroll(&mut self, at: (f32, f32), notches: i32) -> Outcome;

    /// Presses a chord such as `ctrl-shift-s`, `f5` or `escape`.
    fn key(&mut self, chord: &str) -> Outcome;

    /// Sends separate presses and releases of the same chord.
    fn repeat_key(&mut self, chord: &str, count: usize) -> Outcome {
        for _ in 0..count {
            self.key(chord)?;
        }
        Ok(())
    }

    /// Types printable ASCII text into whatever has keyboard focus.
    fn text(&mut self, text: &str) -> Outcome;

    /// Selects or cancels a system folder dialog through the driver's native input route.
    fn choose_folder(&mut self, path: Option<&str>) -> Outcome {
        let _ = path;
        Err("system folder input is unavailable in this driver".into())
    }

    /// Selects or cancels the system Open File dialog through native input.
    fn choose_file(&mut self, path: Option<&str>) -> Outcome {
        let _ = path;
        Err("system file input is unavailable in this driver".into())
    }

    /// Selects or cancels the system Save As dialog through native input.
    fn choose_save_path(&mut self, path: Option<&str>) -> Outcome {
        let _ = path;
        Err("system save input is unavailable in this driver".into())
    }

    /// Changes a file inside the application's private working directory without
    /// involving the application, as another program would.
    fn change_file(&mut self, path: &str, change: FileChange<'_>) -> Outcome {
        let _ = (path, change);
        Err("external file changes are unavailable in this driver".into())
    }

    /// Reads a file inside the application's private working directory, to
    /// check what the application wrote or left alone.
    fn read_file(&mut self, path: &str) -> Outcome<String> {
        let _ = path;
        Err("files of the application are unavailable in this driver".into())
    }

    /// Lets the application make progress before the next observation.
    fn pause(&mut self);

    /// How long [`Ui::wait_for`] keeps observing before it gives up.
    fn patience(&self) -> Duration;

    /// Resolves a longer wait requested for work such as compiling.
    fn extended_patience(&self, limit: Duration) -> Duration {
        self.patience().max(limit)
    }

    /// Records evidence of the current state under `name`, if the driver can.
    fn checkpoint(&mut self, name: &str) -> Outcome {
        let _ = name;
        Ok(())
    }

    /// Keeps `record`, such as a sequence of frames, as JSON evidence under
    /// `name`, if the driver can.
    fn record(&mut self, name: &str, record: serde_json::Value) -> Outcome {
        let _ = (name, record);
        Ok(())
    }

    /// The RGB colours painted inside the visible part of element `id`, read
    /// from a captured frame that matches the semantic snapshot.
    fn painted(&mut self, id: &str) -> Outcome<Vec<[u8; 3]>> {
        let _ = id;
        Err("painted pixels are unavailable in this driver".into())
    }
}

/// How another program changes a file that the application has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange<'a> {
    /// Overwrites the contents in place.
    Write(&'a str),
    /// Writes a temporary file and renames it over the original, as many editors save.
    Replace(&'a str),
    /// Deletes the file.
    Remove,
    /// Moves the file to another path in the working directory.
    Rename(&'a str),
}

/// Fewest matching pixels that count as a colour being painted: enough to
/// ignore a stray blended pixel, few enough for one short glyph.
pub const PAINTED_MINIMUM: usize = 4;

/// Scenario vocabulary over a [`UiDriver`].
pub struct Ui<'a> {
    driver: &'a mut dyn UiDriver,
    /// Replaces the driver's patience inside [`Self::allowing`].
    patience: Option<Duration>,
}

impl<'a> Ui<'a> {
    /// Scenario operations over `driver`.
    pub fn new(driver: &'a mut dyn UiDriver) -> Self {
        Self {
            driver,
            patience: None,
        }
    }

    /// Completes the system folder dialog without calling an application command.
    pub fn choose_folder(&mut self, path: Option<&str>) -> Outcome {
        self.driver.choose_folder(path)
    }

    /// Completes the system Open File dialog with native input.
    pub fn choose_file(&mut self, path: Option<&str>) -> Outcome {
        self.driver.choose_file(path)
    }

    /// Completes the system Save As dialog without calling an application command.
    pub fn choose_save_path(&mut self, path: Option<&str>) -> Outcome {
        self.driver.choose_save_path(path)
    }

    /// Changes a file as another program would, bypassing the application.
    pub fn change_file(&mut self, path: &str, change: FileChange<'_>) -> Outcome {
        self.driver.change_file(path, change)
    }

    /// Runs `steps` with waits that may last up to `limit`, for work that
    /// takes real time such as compiling. Never shortens the driver's own
    /// patience.
    pub fn allowing<T>(
        &mut self,
        limit: Duration,
        steps: impl FnOnce(&mut Self) -> Outcome<T>,
    ) -> Outcome<T> {
        let previous = self.patience.replace(limit);
        let result = steps(self);
        self.patience = previous;
        result
    }

    fn patience(&self) -> Duration {
        self.patience.map_or_else(
            || self.driver.patience(),
            |limit| self.driver.extended_patience(limit),
        )
    }

    /// Observes until `condition` holds and returns that snapshot.
    ///
    /// This is the only way scenarios wait: on something the window shows,
    /// never for a fixed time.
    pub fn wait_for(
        &mut self,
        what: &str,
        condition: impl Fn(&UiSnapshot) -> bool,
    ) -> Outcome<UiSnapshot> {
        self.wait_for_up_to(self.patience(), what, condition)
    }

    /// Waits for a UI change with a deadline specific to the interaction.
    pub(crate) fn wait_for_up_to(
        &mut self,
        limit: Duration,
        what: &str,
        condition: impl Fn(&UiSnapshot) -> bool,
    ) -> Outcome<UiSnapshot> {
        let deadline = Instant::now() + limit;
        loop {
            let snapshot = self.driver.snapshot()?;
            if condition(&snapshot) {
                return Ok(snapshot);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for {what}\n  status: {:?}\n  elements: {}",
                    snapshot.text("status.message").unwrap_or("<none>"),
                    describe(&snapshot)
                ));
            }
            self.driver.pause();
        }
    }

    /// Waits until `id` is drawn and not clipped, and returns it.
    pub fn visible(&mut self, id: &str) -> Outcome<UiNode> {
        let snapshot = self.wait_for(&format!("`{id}` to be visible"), |snapshot| {
            snapshot.find(id).is_some_and(|node| node.visible.is_some())
        })?;
        Ok(snapshot.find(id).expect("condition checked it").clone())
    }

    /// The centre of the visible part of element `id` once layout has
    /// settled: two consecutive observations must agree.
    fn aim(&mut self, id: &str) -> Outcome<(f32, f32)> {
        let mut target = self.visible(id)?;
        loop {
            self.driver.pause();
            let again = self.visible(id)?;
            if again.visible == target.visible {
                break;
            }
            target = again;
        }
        Ok(target.visible.expect("`visible` returned it").center())
    }

    fn click_times(&mut self, id: &str, count: usize) -> Outcome {
        let (x, y) = self.aim(id)?;
        self.driver.pointer_click(x, y, count)
    }

    /// Right-clicks the centre of the visible part of element `id`.
    pub fn right_click(&mut self, id: &str) -> Outcome {
        let (x, y) = self.aim(id)?;
        self.driver.pointer_right_click(x, y)
    }

    /// Right-clicks a window position directly, such as a place in a text.
    pub fn right_click_at(&mut self, x: f32, y: f32) -> Outcome {
        self.driver.pointer_right_click(x, y)
    }

    /// Clicks the centre of the visible part of element `id`.
    pub fn click(&mut self, id: &str) -> Outcome {
        self.click_times(id, 1)
    }

    /// Double-clicks the centre of the visible part of element `id`.
    pub fn double_click(&mut self, id: &str) -> Outcome {
        self.click_times(id, 2)
    }

    /// Clicks a window position directly, for negative controls.
    pub fn click_at(&mut self, x: f32, y: f32) -> Outcome {
        self.driver.pointer_click(x, y, 1)
    }

    /// Moves the pointer with Control held for an interaction, then releases it.
    pub fn with_control(
        &mut self,
        at: (f32, f32),
        interact: impl FnOnce(&mut Self) -> Outcome,
    ) -> Outcome {
        self.driver.control_key(true)?;
        let result = self.driver.pointer_move(at).and_then(|()| interact(self));
        let release = self.driver.control_key(false);
        result.and(release)
    }

    /// Drags from one window position to another, for edges that are not
    /// elements, such as the divider of a dock.
    pub fn drag(&mut self, from: (f32, f32), to: (f32, f32)) -> Outcome {
        self.driver.pointer_drag(from, to)
    }

    /// Turns the mouse wheel `notches` steps with the pointer at a window
    /// position, for areas that are not elements, such as a row of tabs.
    pub fn scroll_at(&mut self, at: (f32, f32), notches: i32) -> Outcome {
        self.driver.pointer_scroll(at, notches)
    }

    /// Presses a key chord such as `ctrl-f`.
    pub fn press(&mut self, chord: &str) -> Outcome {
        self.driver.key(chord)
    }

    /// Presses and releases a chord `count` times.
    pub fn press_repeatedly(&mut self, chord: &str, count: usize) -> Outcome {
        self.driver.repeat_key(chord, count)
    }

    /// Types text into the element with keyboard focus.
    pub fn type_text(&mut self, text: &str) -> Outcome {
        self.driver.text(text)
    }

    /// Waits until element `id` shows exactly `expected`.
    pub fn expect_text(&mut self, id: &str, expected: &str) -> Outcome {
        self.wait_for(&format!("`{id}` to read {expected:?}"), |snapshot| {
            snapshot.text(id) == Some(expected)
        })
        .map(drop)
    }

    /// Waits until element `id` shows text containing `part`.
    pub fn expect_text_contains(&mut self, id: &str, part: &str) -> Outcome {
        self.wait_for(&format!("`{id}` to contain {part:?}"), |snapshot| {
            snapshot.text(id).is_some_and(|text| text.contains(part))
        })
        .map(drop)
    }

    /// Points at element `id` and waits until its tooltip, element
    /// `<id>.tooltip`, is drawn whole and contains `part`.
    pub fn expect_tooltip(&mut self, id: &str, part: &str) -> Outcome {
        let tooltip = format!("{id}.tooltip");
        let deadline = Instant::now() + self.patience();
        let mut aimed = None;
        loop {
            let snapshot = self.driver.snapshot()?;
            let shown = snapshot
                .find(&tooltip)
                .filter(|node| node.visible == Some(node.bounds));
            if shown.is_some_and(|node| node.label.contains(part)) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for the tooltip of `{id}` to contain {part:?}\n  \
                     tooltip: {:?}\n  elements: {}",
                    snapshot.find(&tooltip).map(|node| &node.label),
                    describe(&snapshot)
                ));
            }
            let target = snapshot.find(id).and_then(|node| node.visible);
            // An open tooltip keeps the text it had when it appeared, and a
            // status item can move when its neighbours change, so point at
            // the element again as a person rereading it would.
            match target {
                Some(target) if shown.is_some() || aimed != Some(target.center()) => {
                    if snapshot.find(&tooltip).is_some() {
                        self.driver
                            .pointer_move((target.center().0, target.y - target.height))?;
                        self.wait_for(&format!("the tooltip of `{id}` to close"), |snapshot| {
                            snapshot.find(&tooltip).is_none()
                        })?;
                    }
                    aimed = Some(target.center());
                    self.driver.hover(target.center())?;
                }
                _ => self.driver.pause(),
            }
        }
    }

    /// Waits until element `id` is drawn with the given selection state.
    pub fn expect_selected(&mut self, id: &str, selected: bool) -> Outcome {
        self.wait_for(&format!("`{id}` selected = {selected}"), |snapshot| {
            snapshot
                .find(id)
                .is_some_and(|node| node.selected == selected)
        })
        .map(drop)
    }

    /// Waits until element `id` has keyboard focus.
    pub fn expect_focused(&mut self, id: &str) -> Outcome {
        self.wait_for(&format!("`{id}` to have keyboard focus"), |snapshot| {
            snapshot.find(id).is_some_and(|node| node.focused)
        })
        .map(drop)
    }

    /// Waits until element `id` is laid out `expected` logical pixels wide
    /// (or high, if `high`), give or take a pixel and a half, and returns
    /// its bounds then.
    pub fn expect_extent(&mut self, id: &str, high: bool, expected: f32) -> Outcome<Rect> {
        let extent = |node: &UiNode| {
            if high {
                node.bounds.height
            } else {
                node.bounds.width
            }
        };
        let what = if high { "high" } else { "wide" };
        let snapshot = self.wait_for(&format!("`{id}` to be {expected} {what}"), |snapshot| {
            snapshot
                .find(id)
                .is_some_and(|node| (extent(node) - expected).abs() <= 1.5)
        })?;
        Ok(snapshot.find(id).expect("condition checked it").bounds)
    }

    /// The size of the window in logical pixels.
    pub fn window_size(&mut self) -> Outcome<(f32, f32)> {
        let snapshot = self.driver.snapshot()?;
        Ok((snapshot.width, snapshot.height))
    }

    /// Waits until element `id` is drawn.
    pub fn expect_present(&mut self, id: &str) -> Outcome {
        self.wait_for(&format!("`{id}` to be present"), |snapshot| {
            snapshot.find(id).is_some()
        })
        .map(drop)
    }

    /// Waits until element `id` is no longer drawn.
    pub fn expect_absent(&mut self, id: &str) -> Outcome {
        self.wait_for(&format!("`{id}` to be absent"), |snapshot| {
            snapshot.find(id).is_none()
        })
        .map(drop)
    }

    /// Waits until exactly `count` elements have an id starting with `prefix`.
    pub fn expect_count(&mut self, prefix: &str, count: usize) -> Outcome<UiSnapshot> {
        self.wait_for(&format!("{count} elements `{prefix}*`"), |snapshot| {
            snapshot.with_prefix(prefix).len() == count
        })
    }

    /// Waits until some line of the Output view contains `part`.
    pub fn expect_output_contains(&mut self, part: &str) -> Outcome {
        self.wait_for(&format!("an Output line containing {part:?}"), |snapshot| {
            snapshot
                .with_prefix("view.output.line.")
                .iter()
                .any(|line| line.label.contains(part))
        })
        .map(drop)
    }

    /// Reads a file in the application's working directory.
    pub fn read_file(&mut self, path: &str) -> Outcome<String> {
        self.driver.read_file(path)
    }

    /// Waits until the file at `path` holds exactly `expected`.
    pub fn expect_file(&mut self, path: &str, expected: &str) -> Outcome {
        let deadline = Instant::now() + self.patience();
        loop {
            let found = self.driver.read_file(path)?;
            if found == expected {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for the file `{path}` to hold {expected:?}; it holds {found:?}"
                ));
            }
            self.driver.pause();
        }
    }

    /// Sequence number of the newest trace event, to pass to
    /// [`Self::expect_trace`] later.
    pub fn trace_mark(&mut self) -> Outcome<u64> {
        Ok(self.driver.snapshot()?.trace_seq)
    }

    /// Returns the visible failure of a command dispatched by a control.
    pub(crate) fn command_failure(&mut self, mark: u64, command: &str) -> Outcome<Option<String>> {
        let prefix = format!("Command `{command}` failed:");
        Ok(self
            .driver
            .trace_since(mark)?
            .into_iter()
            .find(|event| event.kind == "command.failed" && event.detail.starts_with(&prefix))
            .map(|event| event.detail))
    }

    /// Checks that the trace after `mark` contains events matching `expected`
    /// in this order (other events may lie between). Each expectation is
    /// `(kind, detail-substring)`.
    pub fn expect_trace(&mut self, mark: u64, expected: &[(&str, &str)]) -> Outcome {
        let deadline = Instant::now() + self.patience();
        loop {
            let events = self.driver.trace_since(mark)?;
            match missing_trace_event(&events, expected) {
                None => return Ok(()),
                Some(missing) if Instant::now() >= deadline => {
                    let seen: Vec<String> = events
                        .iter()
                        .map(|event| format!("{} {}", event.kind, event.detail))
                        .collect();
                    return Err(format!(
                        "trace has no `{} {}` in the expected order {expected:?}; trace: {seen:?}",
                        missing.0, missing.1
                    ));
                }
                Some(_) => self.driver.pause(),
            }
        }
    }

    /// Checks that nothing of kind `kind` was traced after `mark`.
    pub fn expect_no_trace(&mut self, mark: u64, kind: &str) -> Outcome {
        // Give a wrongly triggered event the chance to show up.
        self.driver.pause();
        self.driver.pause();
        match self
            .driver
            .trace_since(mark)?
            .into_iter()
            .find(|event| event.kind == kind)
        {
            Some(event) => Err(format!(
                "unexpected trace event `{} {}`",
                event.kind, event.detail
            )),
            None => Ok(()),
        }
    }

    /// Requires that exactly `count` trace events since `mark` have `kind` and
    /// a detail containing `detail`, after giving late events the chance to show up.
    pub fn expect_trace_count(
        &mut self,
        mark: u64,
        kind: &str,
        detail: &str,
        count: usize,
    ) -> Outcome {
        self.driver.pause();
        self.driver.pause();
        let found = self
            .driver
            .trace_since(mark)?
            .iter()
            .filter(|event| event.kind == kind && event.detail.contains(detail))
            .count();
        if found == count {
            Ok(())
        } else {
            Err(format!(
                "expected {count} `{kind} {detail}` trace events, found {found}"
            ))
        }
    }

    /// Waits until element `id` paints at least `PAINTED_MINIMUM` pixels
    /// accepted by `colour` (`present`), or none at all (`!present`).
    /// `what` names the colour in the failure message.
    pub fn expect_painted(
        &mut self,
        id: &str,
        what: &str,
        present: bool,
        colour: impl Fn([u8; 3]) -> bool,
    ) -> Outcome {
        let deadline = Instant::now() + self.patience();
        loop {
            let count = self
                .driver
                .painted(id)?
                .into_iter()
                .filter(|pixel| colour(*pixel))
                .count();
            let done = if present {
                count >= PAINTED_MINIMUM
            } else {
                count == 0
            };
            if done {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for `{id}` to {} {what}: {count} pixels have it",
                    if present { "paint" } else { "stop painting" }
                ));
            }
            self.driver.pause();
        }
    }

    /// Asks the driver to keep evidence, such as a screenshot, under `name`.
    pub fn checkpoint(&mut self, name: &str) -> Outcome {
        self.driver.checkpoint(name)
    }

    /// Asks the driver to keep what a scenario observed, under `name`.
    pub(crate) fn record(&mut self, name: &str, record: &impl serde::Serialize) -> Outcome {
        let record = serde_json::to_value(record).map_err(|error| error.to_string())?;
        self.driver.record(name, record)
    }
}

/// A compact listing of what a snapshot contains, for failure messages.
pub fn describe(snapshot: &UiSnapshot) -> String {
    snapshot
        .nodes
        .iter()
        .map(|node| {
            let mut text = node.id.clone();
            if node.selected {
                text.push_str("[selected]");
            }
            if node.focused {
                text.push_str("[focused]");
            }
            if let Some(value) = &node.value {
                text.push_str(&format!("={value:?}"));
            }
            text
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn missing_trace_event<'a>(
    events: &[TraceEvent],
    expected: &'a [(&str, &str)],
) -> Option<&'a (&'a str, &'a str)> {
    let mut events = events.iter();
    expected.iter().find(|(kind, detail)| {
        !events
            .by_ref()
            .any(|event| event.kind == *kind && event.detail.contains(detail))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_without_a_fresh_workspace_lookup_cannot_satisfy_retry() {
        let dispatch = TraceEvent {
            seq: 1,
            kind: "command.executed".into(),
            detail: "language-server.restart-server".into(),
        };
        assert_eq!(
            missing_trace_event(&[dispatch], &crate::scenarios::WORKSPACE_RETRY_TRACE),
            Some(&crate::scenarios::WORKSPACE_RETRY_TRACE[1])
        );
    }
}
