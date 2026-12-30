//! What the mouse does in a terminal: it selects, scrolls and pastes, unless
//! the program there asked for it.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, ClipboardItem, DispatchPhase, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, Size, Window,
    component::scroll::ScrollbarHandle, point, px, size,
};
use retrowork_platform::ModuleGuard;
use retrowork_terminal::{Picture, Place, Screen, Scroll, Selecting, TermMode};

/// The numbers by which programs know the buttons.
const MIDDLE: u8 = 1;
const RIGHT: u8 = 2;
const WHEEL_UP: u8 = 64;
const WHEEL_DOWN: u8 = 65;
/// What is added to the number of a button while the mouse moves.
const MOVING: u8 = 32;

/// The mouse in the view, and where the cells were drawn last.
#[derive(Clone, Default)]
pub(crate) struct Pointer(Rc<Held>);

#[derive(Default)]
struct Held {
    drawn: Cell<Drawn>,
    /// Whether the user selects text.
    selects: Cell<bool>,
    /// The button that the program was told about, and where.
    told: Cell<Option<(u8, Place)>>,
    /// The part of a line that the wheel turned beyond the last whole one.
    turned: Cell<f32>,
}

/// Where cells are on the screen, and what is above and below them.
#[derive(Clone, Copy, Default)]
struct Drawn {
    bounds: Bounds<Pixels>,
    cell: Size<Pixels>,
    above: usize,
    rows: usize,
    below: usize,
    mode: Option<TermMode>,
}

impl Pointer {
    /// Remembers where `picture` is drawn.
    pub(crate) fn drawn(&self, picture: &Picture, bounds: Bounds<Pixels>, cell: Size<Pixels>) {
        self.0.drawn.set(Drawn {
            bounds,
            cell,
            above: picture.above,
            rows: picture.rows.len(),
            below: picture.below,
            mode: Some(picture.mode),
        });
    }

    /// The cell at `position`, and by how many rows it is above (more than 0) or
    /// below the screen.
    fn place(&self, position: Point<Pixels>) -> (Place, i32) {
        let Drawn {
            bounds, cell, rows, ..
        } = self.0.drawn.get();
        if cell.width <= px(0.) || cell.height <= px(0.) {
            return (
                Place {
                    row: 0,
                    column: 0,
                    right: false,
                },
                0,
            );
        }
        let column = ((position.x - bounds.left()) / cell.width).max(0.);
        let row = ((position.y - bounds.top()) / cell.height).floor() as i32;
        let last = i32::try_from(rows).unwrap_or(i32::MAX) - 1;
        let shown = row.clamp(0, last.max(0));
        let place = Place {
            row: shown as usize,
            column: column as usize,
            right: column.fract() >= 0.5,
        };
        (place, shown - row)
    }

    /// Whether the program wants the events that `mode` names. With Shift the
    /// user can select nevertheless.
    fn is_for_program(&self, mode: TermMode, modifiers: &Modifiers) -> bool {
        !modifiers.shift && (self.0.drawn.get().mode).is_some_and(|it| it.intersects(mode))
    }

    /// Tells the program what happened to a button at `place`.
    fn tell(&self, screen: &Screen, button: u8, held: &Modifiers, place: Place, is_down: bool) {
        let button = button + 8 * u8::from(held.alt) + 16 * u8::from(held.control);
        let (column, row) = (place.column + 1, place.row + 1);
        let mode = self.0.drawn.get().mode.unwrap_or_default();
        if mode.contains(TermMode::SGR_MOUSE) {
            let end = if is_down { 'M' } else { 'm' };
            screen.send(format!("\x1b[<{button};{column};{row}{end}"));
        } else if column < 224 && row < 224 {
            // The older form has no place for a release and for large screens.
            let button = if is_down { button } else { 3 };
            let mut bytes = b"\x1b[M".to_vec();
            bytes.extend([button, column as u8, row as u8].map(|number| number + 32));
            screen.send_bytes(bytes);
        }
    }

    pub(crate) fn pressed(
        &self,
        screen: &Screen,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut App,
    ) {
        let button = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => MIDDLE,
            MouseButton::Right => RIGHT,
            MouseButton::Navigate(_) => return,
        };
        let (place, _) = self.place(event.position);
        if self.is_for_program(TermMode::MOUSE_MODE, &event.modifiers) {
            self.0.told.set(Some((button, place)));
            self.tell(screen, button, &event.modifiers, place, true);
            // Not the menu of the workbench.
            cx.stop_propagation();
            return;
        }
        match event.button {
            MouseButton::Left if event.modifiers.shift => screen.select_to(place),
            MouseButton::Left => {
                let selecting = match event.click_count {
                    2 => Selecting::Semantic,
                    3 => Selecting::Lines,
                    _ => Selecting::Simple,
                };
                screen.select(selecting, place);
            }
            MouseButton::Middle => {
                if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
                    screen.paste(&text);
                }
                return;
            }
            _ => return,
        }
        self.0.selects.set(true);
        cx.stop_propagation();
        window.refresh();
    }

    /// Follows the mouse, also outside of the view while a button is held.
    pub(crate) fn follow(
        &self,
        screen: &Screen,
        bounds: Bounds<Pixels>,
        guard: &ModuleGuard,
        window: &mut Window,
    ) {
        let (pointer, moved, guarded) = (self.clone(), screen.clone(), guard.clone());
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase == DispatchPhase::Bubble {
                let _ = guarded.call(|| pointer.moved(&moved, event, bounds, window));
            }
        });
        let (pointer, screen, guard) = (self.clone(), screen.clone(), guard.clone());
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                let _ = guard.call(|| pointer.released(&screen, event, cx));
            }
        });
    }

    fn moved(
        &self,
        screen: &Screen,
        event: &MouseMoveEvent,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) {
        let (place, beyond) = self.place(event.position);
        if self.0.selects.get() {
            if beyond != 0 {
                screen.scroll(Scroll::Delta(beyond.signum()));
            }
            screen.select_to(place);
            window.refresh();
            return;
        }
        let told = self.0.told.get();
        let (mode, button) = match told {
            Some((button, _)) => (TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION, button),
            // No button is held.
            None => (TermMode::MOUSE_MOTION, 3),
        };
        let is_here = told.is_some() || bounds.contains(&event.position);
        if is_here && self.is_for_program(mode, &event.modifiers) {
            if told.is_none_or(|(_, last)| (last.row, last.column) != (place.row, place.column)) {
                self.tell(screen, button + MOVING, &event.modifiers, place, true);
            }
            self.0.told.set(told.map(|(button, _)| (button, place)));
        }
    }

    fn released(&self, screen: &Screen, event: &MouseUpEvent, cx: &mut App) {
        if let Some((button, _)) = self.0.told.take() {
            let (place, _) = self.place(event.position);
            self.tell(screen, button, &event.modifiers, place, false);
        }
        if self.0.selects.take()
            && let Some(text) = screen.selected_text()
        {
            // A click with the middle button inserts it.
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
    }

    pub(crate) fn turned(
        &self,
        screen: &Screen,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut App,
    ) {
        cx.stop_propagation();
        let height = self.0.drawn.get().cell.height.max(px(1.));
        let turned = self.0.turned.get() + event.delta.pixel_delta(height).y / height;
        self.0.turned.set(turned.fract());
        let lines = turned.trunc() as i32;
        if lines == 0 {
            return;
        }
        let (place, _) = self.place(event.position);
        let is_up = lines > 0;
        if self.is_for_program(TermMode::MOUSE_MODE, &event.modifiers) {
            let button = if is_up { WHEEL_UP } else { WHEEL_DOWN };
            for _ in 0..lines.abs() {
                self.tell(screen, button, &event.modifiers, place, true);
            }
            return;
        }
        let mode = self.0.drawn.get().mode.unwrap_or_default();
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // A program that fills the screen has no older lines here. It may
            // have its own, which the arrow keys show.
            let start = if mode.contains(TermMode::APP_CURSOR) {
                "\x1bO"
            } else {
                "\x1b["
            };
            let key = format!("{start}{}", if is_up { 'A' } else { 'B' });
            screen.send(key.repeat(lines.unsigned_abs() as usize));
        } else {
            screen.scroll(Scroll::Delta(lines));
        }
        window.refresh();
    }
}

/// Lets a scrollbar move through the lines of a terminal.
#[derive(Clone)]
pub(crate) struct Lines {
    pub(crate) pointer: Pointer,
    pub(crate) screen: Screen,
    pub(crate) guard: ModuleGuard,
}

impl Lines {
    /// Asks for something that the scrollbar has to know. If the module has failed, that
    /// is nothing.
    fn ask<T: Default>(&self, ask: impl FnOnce(&Drawn) -> T) -> T {
        let answer = self.guard.call(|| ask(&self.pointer.0.drawn.get()));
        answer.unwrap_or_default()
    }
}

impl ScrollbarHandle for Lines {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.ask(|drawn| drawn.bounds)
    }

    fn offset(&self) -> Point<Pixels> {
        self.ask(|drawn| point(px(0.), -drawn.cell.height * drawn.above as f32))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.ask(|drawn| {
            let height = drawn.cell.height.max(px(1.));
            let line = (-offset.y / height).round().max(0.) as usize;
            self.screen.scroll_to(line);
        });
    }

    fn content_size(&self) -> Size<Pixels> {
        self.ask(|drawn| {
            let lines = drawn.above + drawn.below;
            // The rows may not fill the last pixels of the view.
            let height = drawn.bounds.size.height + drawn.cell.height * lines as f32;
            size(drawn.bounds.size.width, height)
        })
    }
}
