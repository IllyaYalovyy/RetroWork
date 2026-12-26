//! What a review has for a merge that could not decide everything: how much is
//! left to do, and the choices for a file and for each conflict in it.

use gpui::{
    assets::IconName,
    component::{Disableable as _, Icon, button::Button, menu::DropdownMenu as _},
};
use retrowork_platform::{
    changes::{Staged, Version, settle},
    counted,
    review::{FileChange, ReviewMerge, left_to_merge},
};

use super::{
    super::{menus::ChoiceRow, render::probed_tooltip},
    file::Undecided,
    *,
};

/// Height of the row that tells how far the merge is.
const MERGE_BAR: f32 = 30.;
/// The most of the name of a side on a button.
const MAX_NAME: f32 = 150.;
/// The room below which the buttons beside a conflict do not name the sides.
const NARROW: f32 = 480.;

/// What the user can choose for a conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Take(Version),
    /// What both sides changed, in the same lines.
    Combine,
}

/// The versions of a conflict in the order of their controls, each with the name
/// that its control has.
const VERSIONS: [(&str, Version); 3] = [
    ("ours", Version::Ours),
    ("theirs", Version::Theirs),
    ("both", Version::Both),
];

/// Which version a button stands for: the names of both sides are on theirs.
fn title(merge: &ReviewMerge, version: Version) -> String {
    match version {
        Version::Ours => format!("Take {}", merge.sides[0]),
        Version::Theirs => format!("Take {}", merge.sides[1]),
        Version::Both => "Take Both".to_owned(),
    }
}

impl Workbench {
    /// A small button with a `label`, behind a square in a `color` if it has one.
    /// The keyboard stays where it is.
    fn text_button(
        &self,
        id: String,
        (label, tip): (String, String),
        color: Option<gpui::Hsla>,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let square = color.map(|color| div().flex_none().size(px(8.)).rounded(px(2.)).bg(color));
        div()
            .id(eid(id.clone()))
            .relative()
            .flex_none()
            .h(px(18.))
            .px_1p5()
            .flex()
            .items_center()
            .gap_1()
            .rounded(px(3.))
            .border_1()
            .border_color(border())
            .bg(surface())
            .text_color(text())
            .text_size(px(12.))
            .hover(|style| style.bg(hover()))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.activated(&id);
                    act(this, window, cx);
                    cx.notify();
                }
            }))
            .tooltip(probed_tooltip(tip, format!("{id}.tooltip"), &self.frame))
            .children(square)
            .child(div().max_w(px(MAX_NAME)).truncate().child(label.clone()))
            .child(Probe::new(id, Role::Button, label).element(&self.frame))
    }

    /// The row that tells which merge waits for the user, what is left to do for
    /// it, and how to go on.
    pub(super) fn merge_bar(
        &self,
        drawn: &Drawn,
        review: &ReviewView,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let merge = drawn.model.merge.as_ref()?;
        let (mut files, mut conflicts) = (0, 0);
        for file in drawn
            .model
            .files
            .iter()
            .filter(|file| file.merged.is_some())
        {
            let state = &review.files[&file.id];
            files += usize::from(state.state != Staged::Yes);
            conflicts += state.undecided.len();
        }
        let left = left_to_merge(files, conflicts);
        let color = if files == 0 {
            Tone::Success
        } else {
            Tone::Warning
        };
        let id = format!("{}.merge", drawn.prefix);
        let probe = Probe::new(id.clone(), Role::Text, merge.title.clone()).value(left.clone());
        let button = |name: &str, label: &'static str, command: &CommandId| {
            let disabled = self.platform.command_disabled_reason(command, None);
            let control = format!("{id}.{name}");
            let probe =
                Probe::new(control.clone(), Role::Button, label).disabled_reason(disabled.clone());
            let run = cx.listener({
                let (control, command) = (control.clone(), command.clone());
                move |this, _: &ClickEvent, window, cx| {
                    this.activated(&control);
                    this.run_or_explain(&command, None, window, cx);
                }
            });
            div()
                .relative()
                .flex_none()
                .child(
                    Button::new(eid(control))
                        .label(label)
                        .xsmall()
                        .outline()
                        .tooltip(
                            disabled
                                .clone()
                                .unwrap_or_else(|| self.command_tip(command)),
                        )
                        .disabled(disabled.is_some())
                        .on_click(run),
                )
                .child(probe.element(&self.frame))
        };
        let next = (files > 0).then(|| button("next", "Next Conflict", &merge.next));
        let proceed = (merge.proceed.iter()).map(|command| button("continue", "Continue", command));
        let abort = (merge.abort.iter()).map(|command| button("abort", "Abort…", command));
        Some(
            div()
                .relative()
                .flex_none()
                .h(px(MERGE_BAR))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .bg(signal(Tone::Warning, cx).opacity(0.12))
                .border_b_1()
                .border_color(border())
                .child(Icon::new(IconName::GitMerge).size(px(14.)))
                .child(div().min_w_0().truncate().child(merge.title.clone()))
                .child(div().flex_none().text_color(tone(color)).child(left))
                .child(div().flex_1())
                .children(next)
                .children(proceed)
                .children(abort)
                .child(probe.element(&self.frame))
                .into_any_element(),
        )
    }

    /// What the header of the file at `index` has if a merge could not decide it:
    /// how much is left, and the choices for all of it.
    pub(super) fn merged_controls(
        &self,
        drawn: &Drawn,
        index: usize,
        state: &FileView,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let file = &drawn.model.files[index];
        let (merge, merged) = (drawn.model.merge.as_ref()?, file.merged.as_ref()?);
        let id = format!("{}.{}.merged", drawn.prefix, file.path);
        let [ours, theirs] = merged.has_file;
        // Without markers Git took all of the file from the side that is checked out.
        let is_as_ours = || file.change == FileChange::Conflicted && *state.text == *state.base;
        let is_whole = ours != theirs || !ours || file.problem.is_some() || is_as_ours();
        let (left, color) = match state.undecided.len() {
            _ if state.state == Staged::Yes => ("Resolved".to_owned(), Tone::Success),
            _ if is_whole => {
                let [ours_name, theirs_name] = &merge.sides;
                let what = match (ours, theirs) {
                    (true, true) => format!("As on {ours_name}"),
                    (true, false) => format!("{theirs_name} has no such file"),
                    (false, true) => format!("{ours_name} has no such file"),
                    (false, false) => "Neither side has such a file".to_owned(),
                };
                (what, Tone::Error)
            }
            0 => ("No conflicts left".to_owned(), Tone::Success),
            count => (counted(count, "conflict"), Tone::Error),
        };
        let controls = if state.state == Staged::Yes {
            Vec::new()
        } else if is_whole {
            self.whole_choices(drawn, (&file.id, &id), merged.has_file, merge, cx)
        } else if state.undecided.len() > 1 {
            vec![self.every_choice(drawn, (&file.id, &id), state.undecided.len(), merge, cx)]
        } else {
            Vec::new()
        };
        let probe = Probe::new(id, Role::Text, left.clone());
        let left = div()
            .relative()
            .flex_none()
            .text_color(tone(color))
            .child(left)
            .child(probe.element(&self.frame));
        let row = div().flex().flex_none().items_center().gap_1p5();
        Some(row.child(left).children(controls))
    }

    /// The buttons for a file of which a side is taken as a whole, because the
    /// other one has no such file or because it cannot be shown as text.
    fn whole_choices(
        &self,
        drawn: &Drawn,
        (file, id): (&str, &str),
        has_file: [bool; 2],
        merge: &ReviewMerge,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let [ours, theirs] = &merge.sides;
        let take = |side: &String| {
            let tip = format!("Take the file that {side} has");
            (format!("Take {side}"), tip)
        };
        let keep = |side: &String| {
            let tip = format!("Keep the file, which only {side} has");
            ("Keep the File".to_owned(), tip)
        };
        let delete = || {
            let tip = "Delete the file, also from the next commit".to_owned();
            ("Delete the File".to_owned(), tip)
        };
        let choices = match has_file {
            [true, true] => vec![("ours", take(ours), false), ("theirs", take(theirs), true)],
            [true, false] => vec![("keep", keep(ours), false), ("delete", delete(), true)],
            [false, true] => vec![("keep", keep(theirs), true), ("delete", delete(), false)],
            [false, false] => vec![("delete", delete(), false)],
        };
        let target = ViewTarget::Document(drawn.key.1);
        (choices.into_iter())
            .map(|(name, text, theirs)| {
                let file = file.to_owned();
                let event = ReviewEvent::Settle { file, theirs };
                let target = target.clone();
                let act = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.view_event(&target, event.clone().into(), window, cx);
                };
                let button = self.text_button(format!("{id}.{name}"), text, None, cx, act);
                button.into_any_element()
            })
            .collect()
    }

    /// The menu that decides all conflicts of a file at once.
    fn every_choice(
        &self,
        drawn: &Drawn,
        (file, id): (&str, &str),
        count: usize,
        merge: &ReviewMerge,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("{id}.all");
        let label = format!("Decide All {count}");
        let rows = VERSIONS
            .map(|(name, version)| (format!("{id}.{name}"), title(merge, version), version));
        let (owner, frame, key) = (cx.weak_entity(), Rc::clone(&self.frame), drawn.key);
        let file = file.to_owned();
        let button = Button::new(eid(id.clone()))
            .label(label.clone())
            .xsmall()
            .outline()
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                rows.iter().fold(menu, |menu, (id, title, version)| {
                    let (owner, file) = (owner.clone(), file.clone());
                    let (control, version) = (id.clone(), *version);
                    let row = ChoiceRow::new(id.clone(), title.clone(), false);
                    let item = row.item(Rc::clone(&frame));
                    menu.item(item.on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.activated(&control);
                            this.decide(key, &file, None, Choice::Take(version), window, cx);
                        });
                    }))
                })
            });
        div()
            .relative()
            .flex_none()
            // A press in the header would collapse the file.
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(button)
            .child(Probe::new(id, Role::Button, label).element(&self.frame))
            .into_any_element()
    }

    /// What stands in the rows of the conflicts in view: a title above what both
    /// sides started from, and the choices beside the first marker. These stay in
    /// view while any of the conflict is.
    pub(super) fn conflict_rows(
        &self,
        drawn: &Drawn,
        index: usize,
        state: &FileView,
        area: &Panels,
        slice: Slice,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (Some(merge), Some(new)) = (&drawn.model.merge, &area.new) else {
            return Vec::new();
        };
        let file = &drawn.model.files[index];
        let row = f64::from(f32::from(drawn.row_height));
        let band = |across: &Range<f32>, top: f64| {
            div()
                .absolute()
                .left(px(across.start))
                .w(px(across.end - across.start))
                .top(px(top as f32))
                .h(drawn.row_height)
                .flex()
                .items_center()
        };
        let mut rows = Vec::new();
        for (nth, undecided) in state.undecided.iter().enumerate() {
            let Some(placed) = state.layout.change_rows(undecided.change) else {
                continue;
            };
            let first = placed.start as f64 * row - slice.above;
            let bottom = placed.end as f64 * row - slice.above;
            if bottom <= 0. || first >= slice.height {
                continue;
            }
            let id = format!("{}.{}.conflict.{}", drawn.prefix, file.path, nth + 1);
            if first + row > 0. {
                // In one column, the old lines are above the new ones.
                let old = area.old.as_ref().unwrap_or(new);
                let is_empty = state.layout.changes[undecided.change].old.len() < 2;
                let title = if is_empty {
                    "Common ancestor: nothing here"
                } else {
                    "Common ancestor"
                };
                let probe = Probe::new(format!("{id}.ancestor"), Role::Text, title);
                rows.push(
                    band(old, first)
                        .px_2()
                        .bg(chrome())
                        .text_color(text_muted())
                        .text_size(px(12.))
                        .child(title)
                        .child(probe.element(&self.frame))
                        .into_any_element(),
                );
            }
            let marker = state.layout.row_of_new(undecided.conflict.lines.start).0;
            let marker = marker as f64 * row - slice.above;
            let at = marker.max(0.).min(bottom - row);
            if at < slice.height {
                let is_narrow = new.end - new.start < NARROW;
                let place = (file.id.as_str(), nth);
                let choices =
                    self.choices(drawn.key, place, &id, undecided, (merge, is_narrow), cx);
                rows.push(
                    band(new, at)
                        .justify_end()
                        .gap_1()
                        .pr_2()
                        .children(choices)
                        .into_any_element(),
                );
            }
        }
        rows
    }

    /// The buttons that decide conflict `nth` of `file`. If this `is_narrow`,
    /// they do not name the sides.
    fn choices(
        &self,
        key: ReviewKey,
        (file, nth): (&str, usize),
        id: &str,
        undecided: &Undecided,
        (merge, is_narrow): (&ReviewMerge, bool),
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let colors = Colors::of(cx).conflict.map(|side| side.word.opacity(1.));
        let button = |name: &str, text, color, choice| {
            let file = file.to_owned();
            self.text_button(
                format!("{id}.{name}"),
                text,
                color,
                cx,
                move |this, window, cx| {
                    this.decide(key, &file, Some(nth), choice, window, cx);
                },
            )
        };
        let [ours, theirs] = &merge.sides;
        let versions = VERSIONS.iter().zip(&merge.settle).enumerate();
        let mut buttons: Vec<_> = versions
            .map(|(at, ((name, version), command))| {
                let (label, tip) = match version {
                    Version::Ours => ("Ours", format!("Take what {ours} has here")),
                    Version::Theirs => ("Theirs", format!("Take what {theirs} has here")),
                    Version::Both => (
                        "Both",
                        format!("Take what {ours} has here, and below it what {theirs} has"),
                    ),
                };
                let label = if is_narrow {
                    label.to_owned()
                } else {
                    title(merge, *version)
                };
                let text = (label, self.with_chord(&tip, command));
                button(name, text, colors.get(at).copied(), Choice::Take(*version))
            })
            .collect();
        if undecided.combined.is_some() {
            let tip = "Keep what both sides changed in these lines".to_owned();
            let text = ("Combine".to_owned(), tip);
            buttons.push(button("combine", text, None, Choice::Combine));
        }
        buttons
    }

    /// Decides conflict `nth` of the file `id`, or all of them without one, with
    /// one edit that the user can take back.
    fn decide(
        &mut self,
        key: ReviewKey,
        id: &str,
        nth: Option<usize>,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_file(key, id, window, cx, |file| {
            let chosen = match nth {
                Some(nth) => file.undecided.get(nth..nth + 1)?,
                None => &file.undecided[..],
            };
            let conflicts: Vec<_> = (chosen.iter())
                .map(|undecided| undecided.conflict.clone())
                .collect();
            match choice {
                Choice::Take(version) => settle(&file.text, &conflicts, version),
                Choice::Combine => {
                    let (place, _) = settle(&file.text, &conflicts, Version::Ours)?;
                    Some((place, chosen.first()?.combined.clone()?))
                }
            }
        });
    }
}
