//! The blanks that a tool leaves in a text, such as the arguments of a completed
//! call. Tab goes from one to the next and Shift+Tab back, until the last one is
//! reached, the caret leaves them or Escape is pressed.

use super::*;
use gpui::component::input::{Escape, IndentInline, OutdentInline};
use retrowork_platform::{changes::shared_ends, document_session::Blank};

/// What is left to fill in in an editor.
pub(super) struct Blanks {
    input: Entity<EditorState>,
    left: Option<Left>,
    /// The frames around the blanks, once there were any.
    frames: Option<RangeDecorationCollection>,
    _subscriptions: [Subscription; 2],
}

/// Several blanks of a text.
struct Left {
    text: Rope,
    /// Those before the current one, and those after it. The nearest ones are at
    /// the ends.
    before: Vec<Blank>,
    /// The one that the caret is in.
    current: Blank,
    after: Vec<Blank>,
}

impl Blanks {
    pub(super) fn new(input: &Entity<EditorState>, cx: &mut Context<Self>) -> Self {
        Self {
            input: input.clone(),
            left: None,
            frames: None,
            _subscriptions: [
                cx.subscribe(input, |this, _, event: &InputEditsEvent, cx| {
                    this.follow(event, cx);
                }),
                cx.observe(input, |this, _, cx| this.follow_caret(cx)),
            ],
        }
    }

    /// Lets the user fill in `blanks` of the text, of which the first is
    /// selected, and then those that were left before.
    pub(super) fn start(&mut self, blanks: Vec<Blank>, cx: &mut Context<Self>) {
        let mut left = self.left.take().filter(|_| !blanks.is_empty());
        let text = self.input.read(cx).text().clone();
        if let Some(left) = &mut left {
            let (head, tail) = shared_ends(left.text.slice(..), text.slice(..));
            left.follow(&(head..left.text.len() - tail), text.len() - tail - head);
        }
        let (before, mut after) =
            left.map_or_else(Default::default, |left| (left.before, left.after));
        after.extend(blanks.into_iter().rev());
        self.left = after.pop().map(|current| Left {
            text,
            before,
            current,
            after,
        });
        if (self.left.as_ref()).is_some_and(|left| left.current.len() > 1) {
            self.select(cx);
        }
        self.settle(cx);
    }

    /// Goes to the next blank when `forward`, and otherwise to the one before.
    /// Returns whether there are any.
    fn go(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(left) = &mut self.left else {
            return false;
        };
        if left.go(forward) {
            self.select(cx);
        }
        self.settle(cx);
        true
    }

    /// Leaves the text as it is. Returns whether there were any blanks.
    fn end(&mut self, cx: &mut Context<Self>) -> bool {
        let ended = self.left.take().is_some();
        self.settle(cx);
        ended
    }

    fn select(&self, cx: &mut Context<Self>) {
        if let Some(left) = &self.left {
            let places = left.current.iter().map(|place| (place.clone(), false));
            let places = places.collect();
            (self.input).update(cx, |input, cx| input.set_selections(places, cx));
        }
    }

    fn follow(&mut self, event: &InputEditsEvent, cx: &mut Context<Self>) {
        let (Some(left), Some((_, text))) = (&mut self.left, event.edits().last()) else {
            return;
        };
        // The edit that brought the blanks is reported, too.
        if left.text == *text {
            return;
        }
        left.text = text.clone();
        let stays = event.edits().iter().all(|(edit, _)| {
            let old = edit.start_byte..edit.old_end_byte;
            left.follow(&old, edit.new_end_byte - edit.start_byte)
        });
        self.left.take_if(|_| !stays);
        self.settle(cx);
    }

    fn follow_caret(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        // The caret can be known before the edit that moved it.
        if let Some(left) = &mut self.left
            && left.text == *input.text()
        {
            let selected: Vec<_> = (input.selections().into_iter())
                .map(|(selected, _)| selected)
                .collect();
            if !left.holds(&selected) {
                let stays = left.enter(&selected);
                self.left.take_if(|_| !stays);
                self.settle(cx);
            }
        }
    }

    /// Ends at the last blank, and frames those that are left.
    fn settle(&mut self, cx: &mut Context<Self>) {
        self.left.take_if(|left| left.after.is_empty());
        if self.left.is_none() && self.frames.is_none() {
            return;
        }
        let color = cx.theme().primary.opacity(0.5);
        let left = self.left.iter();
        let blanks = left.flat_map(|left| {
            (left.before.iter())
                .chain([&left.current])
                .chain(&left.after)
        });
        let frames = (blanks.flatten())
            .filter(|place| !place.is_empty())
            .map(|place| RangeDecoration::new(place.clone()).with_color(color))
            .collect();
        let shown = self.frames.get_or_insert_with(|| {
            (self.input).update(cx, |input, cx| {
                input.create_range_decorations_collection(Vec::new(), cx)
            })
        });
        shown.set(frames, cx);
    }
}

impl Left {
    fn go(&mut self, forward: bool) -> bool {
        let (from, to) = if forward {
            (&mut self.after, &mut self.before)
        } else {
            (&mut self.before, &mut self.after)
        };
        let next = from.pop();
        let found = next.is_some();
        to.extend(next.map(|next| std::mem::replace(&mut self.current, next)));
        found
    }

    /// Whether all of `selected` are in the current blank.
    fn holds(&self, selected: &[Range<usize>]) -> bool {
        holds(&self.current, selected)
    }

    /// Makes the blank with all of `selected` the current one, if there is one.
    fn enter(&mut self, selected: &[Range<usize>]) -> bool {
        let forward = self.after.iter().any(|blank| holds(blank, selected));
        if !forward && !self.before.iter().any(|blank| holds(blank, selected)) {
            return false;
        }
        while !self.holds(selected) {
            self.go(forward);
        }
        true
    }

    /// Moves the blanks along when `new` bytes take the place of `old`. Returns
    /// whether that is an edit of the current one, or beside it.
    fn follow(&mut self, old: &Range<usize>, new: usize) -> bool {
        let shift = |place: &mut Range<usize>| {
            let behind = old.end <= place.start;
            if behind {
                *place = place.start - old.len() + new..place.end - old.len() + new;
            }
            behind || place.end <= old.start
        };
        (self.before).retain_mut(|blank| {
            (blank.iter_mut()).all(|place| place.end <= old.start || shift(place))
        });
        self.after.retain_mut(|blank| blank.iter_mut().all(shift));
        self.current.iter_mut().all(|place| {
            let inside = place.start <= old.start && old.end <= place.end;
            if inside {
                place.end = place.end - old.len() + new;
            }
            inside || shift(place)
        })
    }
}

fn holds(blank: &Blank, selected: &[Range<usize>]) -> bool {
    let within = |selected: &Range<usize>| {
        (blank.iter()).any(|place| place.start <= selected.start && selected.end <= place.end)
    };
    selected.iter().all(within)
}

/// Lets Tab, Shift+Tab and Escape in `area`, which holds the text of `blanks`, go
/// through them while there are any.
pub(super) fn blank_keys(area: Div, blanks: &Entity<Blanks>) -> Div {
    let key = |run: fn(&mut Blanks, &mut Context<Blanks>) -> bool| {
        let blanks = blanks.clone();
        move |cx: &mut App| {
            if blanks.update(cx, run) {
                cx.stop_propagation();
            }
        }
    };
    let next = key(|blanks, cx| blanks.go(true, cx));
    let previous = key(|blanks, cx| blanks.go(false, cx));
    let end = key(Blanks::end);
    area.capture_action(move |_: &IndentInline, _, cx| next(cx))
        .capture_action(move |_: &OutdentInline, _, cx| previous(cx))
        .capture_action(move |_: &Escape, _, cx| end(cx))
}
