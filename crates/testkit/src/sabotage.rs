//! Deliberately broken input, for negative controls.
//!
//! A UI test suite is only worth something if it fails when input does not
//! reach the application. [`Sabotage`] wraps a working driver and breaks one
//! thing; the scenario run through it must then fail.

use std::time::Duration;

use retrowork_platform::TraceEvent;
use retrowork_workbench::semantics::UiSnapshot;

use crate::driver::{FileChange, Outcome, UiDriver};

/// The one thing a [`Sabotage`] driver breaks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fault {
    /// Pointer clicks and drags are not delivered at all.
    DropPointer,
    /// Pointer clicks and drags land this many pixels away from where they were aimed.
    MisaimPointer { dx: f32, dy: f32 },
    /// Key chords and typed text are not delivered.
    DropKeyboard,
    /// Typed text is not delivered; key chords and system dialogs still are.
    DropTypedText,
    /// The Control key is dropped, leaving the pointer action intact.
    DropControl,
}

/// A driver that delivers input like `inner`, except for one [`Fault`].
pub struct Sabotage<'a> {
    inner: &'a mut dyn UiDriver,
    fault: Fault,
    injected: bool,
    /// Negative controls are expected to time out; do not wait long for it.
    patience: Duration,
}

impl<'a> Sabotage<'a> {
    /// Wraps `inner`. `patience` caps how long scenarios wait for a condition,
    /// because a negative control is expected to time out.
    pub fn new(inner: &'a mut dyn UiDriver, fault: Fault, patience: Duration) -> Self {
        Self {
            inner,
            fault,
            injected: false,
            patience,
        }
    }

    /// Records that a fault actually changed an input event.
    fn inject(&mut self) -> Outcome {
        self.injected = true;
        Ok(())
    }
}

impl UiDriver for Sabotage<'_> {
    fn input_route(&self) -> &'static str {
        self.inner.input_route()
    }

    fn snapshot(&mut self) -> Outcome<UiSnapshot> {
        self.inner.snapshot()
    }

    fn trace_since(&mut self, after: u64) -> Outcome<Vec<TraceEvent>> {
        self.inner.trace_since(after)
    }

    fn pointer_move(&mut self, at: (f32, f32)) -> Outcome {
        self.inner.pointer_move(at)
    }

    fn control_key(&mut self, held: bool) -> Outcome {
        match self.fault {
            Fault::DropKeyboard | Fault::DropControl => self.inject(),
            _ => self.inner.control_key(held),
        }
    }

    fn hover(&mut self, (x, y): (f32, f32)) -> Outcome {
        match self.fault {
            Fault::DropPointer => self.inject(),
            Fault::MisaimPointer { dx, dy } => {
                self.injected = true;
                self.inner.hover((x + dx, y + dy))
            }
            _ => self.inner.hover((x, y)),
        }
    }

    fn pointer_click(&mut self, x: f32, y: f32, count: usize) -> Outcome {
        match self.fault {
            Fault::DropPointer => self.inject(),
            Fault::MisaimPointer { dx, dy } => {
                self.injected = true;
                self.inner.pointer_click(x + dx, y + dy, count)
            }
            _ => self.inner.pointer_click(x, y, count),
        }
    }

    fn pointer_right_click(&mut self, x: f32, y: f32) -> Outcome {
        match self.fault {
            Fault::DropPointer => self.inject(),
            Fault::MisaimPointer { dx, dy } => {
                self.injected = true;
                self.inner.pointer_right_click(x + dx, y + dy)
            }
            _ => self.inner.pointer_right_click(x, y),
        }
    }

    fn pointer_drag(&mut self, from: (f32, f32), to: (f32, f32)) -> Outcome {
        match self.fault {
            Fault::DropPointer => self.inject(),
            Fault::MisaimPointer { dx, dy } => {
                self.injected = true;
                self.inner
                    .pointer_drag((from.0 + dx, from.1 + dy), (to.0 + dx, to.1 + dy))
            }
            _ => self.inner.pointer_drag(from, to),
        }
    }

    fn pointer_scroll(&mut self, at: (f32, f32), notches: i32) -> Outcome {
        match self.fault {
            Fault::DropPointer => self.inject(),
            Fault::MisaimPointer { dx, dy } => {
                self.injected = true;
                self.inner.pointer_scroll((at.0 + dx, at.1 + dy), notches)
            }
            _ => self.inner.pointer_scroll(at, notches),
        }
    }

    fn key(&mut self, chord: &str) -> Outcome {
        match self.fault {
            Fault::DropKeyboard => self.inject(),
            _ => self.inner.key(chord),
        }
    }

    fn text(&mut self, text: &str) -> Outcome {
        match self.fault {
            Fault::DropKeyboard | Fault::DropTypedText => self.inject(),
            _ => self.inner.text(text),
        }
    }

    fn choose_folder(&mut self, path: Option<&str>) -> Outcome {
        match self.fault {
            Fault::DropKeyboard => self.inject(),
            _ => self.inner.choose_folder(path),
        }
    }

    fn choose_file(&mut self, path: Option<&str>) -> Outcome {
        match self.fault {
            Fault::DropKeyboard => self.inject(),
            _ => self.inner.choose_file(path),
        }
    }

    fn choose_save_path(&mut self, path: Option<&str>) -> Outcome {
        match self.fault {
            Fault::DropKeyboard => self.inject(),
            _ => self.inner.choose_save_path(path),
        }
    }

    fn change_file(&mut self, path: &str, change: FileChange<'_>) -> Outcome {
        self.inner.change_file(path, change)
    }

    fn read_file(&mut self, path: &str) -> Outcome<String> {
        self.inner.read_file(path)
    }

    fn pause(&mut self) {
        self.inner.pause();
    }

    fn patience(&self) -> Duration {
        self.patience.min(self.inner.patience())
    }

    fn extended_patience(&self, limit: Duration) -> Duration {
        if self.injected {
            self.patience.min(self.inner.extended_patience(limit))
        } else {
            self.inner.extended_patience(limit)
        }
    }

    fn checkpoint(&mut self, name: &str) -> Outcome {
        self.inner.checkpoint(name)
    }

    fn record(&mut self, name: &str, record: serde_json::Value) -> Outcome {
        self.inner.record(name, record)
    }

    fn painted(&mut self, id: &str) -> Outcome<Vec<[u8; 3]>> {
        self.inner.painted(id)
    }
}
