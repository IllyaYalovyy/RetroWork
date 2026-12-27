//! What a review draws around the texts: its toolbar, the headers of the
//! files, the controls of each change, the rows that stand for hidden lines,
//! and the marks beside the scrollbar.

use gpui::{
    assets::IconName,
    component::{
        Disableable as _, Icon,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    fill, linear_color_stop, linear_gradient, size,
};
use retrowork_platform::{
    FileCount,
    changes::{Block, Edit, Staged, Whitespace},
    counted,
    review::{
        BaseKind, Boxes, FileChange, ReviewBase, ReviewCommand, ReviewTests, ShownUses, TriedChange,
    },
};

use super::{
    super::{
        menus::fitted,
        render::{DISABLED, icon_named, probed_tooltip},
    },
    file::{OPEN_AT_ONCE, OPEN_STEP},
    *,
};

/// Height of the toolbar.
const TOOLBAR: f32 = 30.;
/// The room below which the toolbar has the short forms of its texts, and
/// leaves out what the files show as well.
const NARROW: f32 = 760.;
/// The room below which it does not count the files.
const TINY: f32 = 450.;
/// Width of the marks beside the scrollbar.
const MARK: f32 = 4.;
/// Width of the bar beside a line that uses something or that was measured.
const BAR: f32 = 3.;
/// Width of the part of the strip that explains the bar of measured lines.
const BAR_TIP: f32 = 7.;
/// The most of the name or of the description of a compared text.
const MAX_BASE: f32 = 340.;
/// The most of a repeated piece of text in the row for the hidden changes.
const MAX_WORDS: f32 = 260.;

/// The letter and the colour that stand for what happened to a file.
fn badge(change: FileChange) -> (&'static str, Tone) {
    match change {
        FileChange::Added => ("A", Tone::Success),
        FileChange::Modified => ("M", Tone::Info),
        FileChange::Deleted => ("D", Tone::Error),
        FileChange::Renamed => ("R", Tone::Info),
        FileChange::Conflicted => ("!", Tone::Error),
        FileChange::Unchanged => ("", Tone::Muted),
    }
}

/// How much of `what` is checked, in words, and what a click on its box does.
fn about_check(boxes: Boxes, state: Staged, what: &str) -> (&'static str, String) {
    match (boxes, state) {
        (Boxes::Review, Staged::No) => ("not reviewed", format!("Mark {what} as reviewed")),
        (Boxes::Review, Staged::Partly) => (
            "partly reviewed",
            format!("Mark the rest of {what} as reviewed"),
        ),
        (Boxes::Review, Staged::Yes) => ("reviewed", format!("Mark {what} as not reviewed")),
        (_, Staged::No) => ("not staged", format!("Stage {what}")),
        (_, Staged::Partly) => ("partly staged", format!("Stage the rest of {what}")),
        (_, Staged::Yes) => ("staged", format!("Unstage {what}")),
    }
}

/// What the row for hidden changes says, as text and as it is drawn: how often
/// they repeat `edit`, or else only how many there are, and among how many
/// `lines`.
fn repeats_hint(edit: Option<&Edit>, count: usize, lines: usize, cx: &App) -> (String, AnyElement) {
    let lines = counted(lines, "line");
    let Some(edit) = edit else {
        let label = format!("{} in {lines}", counted(count, "repeated edit"));
        return (label.clone(), label.into_any_element());
    };
    let times = match count {
        1 => format!("once more in {lines}"),
        _ => format!("{count} more times in {lines}"),
    };
    let Colors { removed, added, .. } = Colors::of(cx);
    let words = |words: &str, side: SideColors| {
        (!words.is_empty()).then(|| {
            div()
                .max_w(px(MAX_WORDS))
                .truncate()
                .px_1()
                .rounded_sm()
                .bg(side.word)
                .text_color(text())
                .font_family(cx.theme().mono_font_family.clone())
                .child(words.to_owned())
        })
    };
    let hint = div()
        .flex()
        .min_w_0()
        .items_center()
        .gap_2()
        .children(edit.replacements().map(|(old, new)| {
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap_1()
                .children(words(&old, removed))
                .children((!old.is_empty() && !new.is_empty()).then_some("→"))
                .children(words(&new, added))
        }))
        .child(times.clone());
    let pieces = (edit.replacements()).map(|(old, new)| match (&*old, &*new) {
        ("", new) => format!("+{new}"),
        (old, "") => format!("−{old}"),
        (old, new) => format!("{old} → {new}"),
    });
    let label = pieces.chain([times]).collect::<Vec<_>>().join(", ");
    (label, hint.into_any_element())
}

/// Names the code that a change is in. The innermost part is the last to be cut.
fn place(heads: &[SharedString], cx: &App) -> Option<Div> {
    let (last, outer) = heads.split_last()?;
    let outer: String = outer.iter().map(|head| format!("{head} › ")).collect();
    let mut outer = div().min_w_0().truncate().child(outer);
    outer.style().flex_shrink = Some(1000.);
    let last = div()
        .min_w_0()
        .truncate()
        .text_color(text())
        .child(last.clone());
    let place = div()
        .flex()
        .min_w_0()
        .font_family(cx.theme().mono_font_family.clone())
        .child(outer)
        .child(last);
    Some(place)
}

/// Lines added and removed, in their colours.
fn counts((added, removed): (usize, usize)) -> Div {
    div()
        .flex()
        .flex_none()
        .gap_1p5()
        .child(
            div()
                .text_color(tone(Tone::Success))
                .child(format!("+{added}")),
        )
        .child(
            div()
                .text_color(tone(Tone::Error))
                .child(format!("−{removed}")),
        )
}

impl Workbench {
    /// A button of the toolbar that runs a command of the review.
    fn review_command(
        &self,
        drawn: &Drawn,
        name: &str,
        icon: IconName,
        command: ReviewCommand,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tip = self.with_chord(command.title(), &CommandId::literal(command.id()));
        let key = drawn.key;
        let control = format!("{}.{name}", drawn.prefix);
        self.icon_button(control, icon, tip, cx, move |this, window, cx| {
            this.review_command_in(key, command, window, cx);
        })
    }

    /// `title` with the keys that run `command`, if there are any.
    pub(super) fn with_chord(&self, title: &str, command: &CommandId) -> String {
        match self.keymap.chord(Scope::Workbench, command, None) {
            Some(chord) => format!("{title} ({})", chord.display()),
            None => title.to_owned(),
        }
    }

    /// What a click on a control for `command` does: its title and its keys.
    pub(super) fn command_tip(&self, command: &CommandId) -> String {
        let command = self.platform.contributions().command(command);
        command.map_or_else(String::new, |command| {
            self.with_chord(&command.title, &command.id)
        })
    }

    /// The button `name` of the toolbar that runs `command`, or tells why it
    /// cannot run now.
    fn command_button(
        &self,
        drawn: &Drawn,
        (name, icon): (&str, IconName),
        command: CommandId,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let disabled = self.platform.command_disabled_reason(&command, None);
        let tip = self.command_tip(&command);
        let id = format!("{}.{name}", drawn.prefix);
        self.icon_button(id, icon, tip, cx, move |this, window, cx| {
            this.run_or_explain(&command, None, window, cx);
        })
        .when(disabled.is_some(), |button| button.opacity(DISABLED))
    }

    /// The button `id` with a `label` that runs `command`. It is disabled while the
    /// command cannot run, and tells why.
    pub(super) fn labelled_command(
        &self,
        id: String,
        label: &'static str,
        command: &CommandId,
        cx: &Context<Self>,
    ) -> Div {
        let disabled = self.platform.command_disabled_reason(command, None);
        let probe = Probe::new(id.clone(), Role::Button, label).disabled_reason(disabled.clone());
        let (control, run) = (id.clone(), command.clone());
        let button = Button::new(eid(id))
            .label(label)
            .xsmall()
            .outline()
            .disabled(disabled.is_some())
            .tooltip(disabled.unwrap_or_else(|| self.command_tip(command)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activated(&control);
                this.run_or_explain(&run, None, window, cx);
            }));
        div()
            .relative()
            .flex_none()
            .child(button)
            .child(probe.element(&self.frame))
    }

    /// An empty control in `color` that runs `command` with `args`. `words` say what
    /// it shows, and `tip` what else there is to know.
    fn link(
        &self,
        id: String,
        (words, color, tip): (&str, Tone, String),
        (command, args): (CommandId, serde_json::Value),
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let probe = Probe::new(id.clone(), Role::Button, words.to_owned());
        let tip = probed_tooltip(tip, format!("{id}.tooltip"), &self.frame);
        div()
            .id(eid(id.clone()))
            .relative()
            .flex_none()
            .text_color(tone(color))
            .cursor_pointer()
            .hover(|style| style.text_color(text()))
            .tooltip(tip)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.activated(&id);
                this.run_or_explain(&command, Some(&args), window, cx);
            }))
            .child(probe.element(&self.frame))
    }

    /// What modules count in the file at `path`, such as open comments. A click on a
    /// number shows them.
    fn file_counts(&self, prefix: &str, path: &Path, cx: &Context<Self>) -> Vec<Stateful<Div>> {
        let shown = |counted: &FileCount| {
            let words = counted.words();
            let icon = icon_named(counted.icon).map(|icon| Icon::new(icon).size(px(13.)));
            let args = serde_json::json!({ "file": path.to_string_lossy() });
            self.link(
                format!("{prefix}.{}s", counted.what),
                (&words, counted.tone, words.clone()),
                (counted.command.clone(), args),
                cx,
            )
            .flex()
            .items_center()
            .gap_1()
            .children(icon)
            .child(counted.count.to_string())
        };
        let counts = self.platform.shell().file_counts(path);
        counts.map(shown).collect()
    }

    /// Tells on the toolbar what the tests check. With a `gap`, a kind of
    /// place that they leave out, a click goes to the next one of these, as
    /// the text with it says.
    fn found(
        &self,
        drawn: &Drawn,
        next: &CommandId,
        (name, label): (&str, String),
        gap: Option<(&str, &str)>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = format!("{}.{name}", drawn.prefix);
        if let Some((gap, tip)) = gap {
            let about = (label.as_str(), Tone::Error, self.with_chord(tip, next));
            let next = (next.clone(), serde_json::json!({ "gap": gap }));
            return self.link(id, about, next, cx).child(label);
        }
        let probe = Probe::new(id.clone(), Role::Button, label.clone());
        div()
            .id(eid(id))
            .relative()
            .text_color(tone(Tone::Success))
            .child(label)
            .child(probe.element(&self.frame))
    }

    /// The buttons that test what changed, and what is known of that: how many
    /// of the changed lines the tests ran, and how many changes could be taken
    /// back without a test that fails.
    fn tests(
        &self,
        drawn: &Drawn,
        review: &ReviewView,
        commands: &ReviewTests,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let button = |name, icon, command: &CommandId, cx: &mut Context<Self>| {
            self.command_button(drawn, (name, icon), command.clone(), cx)
        };
        let run = button("test", IconName::FlaskConical, &commands.run, cx);
        let measure = (commands.measure.as_ref())
            .map(|measure| button("measure", IconName::ShieldCheck, measure, cx));
        let covered = self.covered(drawn, review, &commands.next, narrow, cx);
        let try_changes = match commands.trying {
            Some(_) => button("stop", IconName::CircleStop, &commands.stop, cx),
            None => button("try", IconName::FlaskConicalOff, &commands.try_changes, cx),
        };
        let noticed = self.noticed(drawn, review, commands, cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(run)
            .children(measure)
            .children(covered)
            .child(try_changes)
            .children(noticed)
    }

    /// How many of the changed lines the tests ran, once that was measured.
    fn covered(
        &self,
        drawn: &Drawn,
        review: &ReviewView,
        next: &CommandId,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (measured, ran) = (drawn.model.files.iter())
            .map(|file| review.files[&file.id].coverage())
            .fold((0, 0), |sum, file| (sum.0 + file.0, sum.1 + file.1));
        let label = if narrow {
            format!("{ran}/{measured} covered")
        } else {
            format!("{ran} of {} covered", counted(measured, "line"))
        };
        let gap = (ran < measured).then_some(("uncovered", "Next Uncovered Line"));
        (measured > 0).then(|| self.found(drawn, next, ("coverage", label), gap, cx))
    }

    /// How many changes no test notices, or how far the runs are that find that
    /// out.
    fn noticed(
        &self,
        drawn: &Drawn,
        review: &ReviewView,
        commands: &ReviewTests,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if let Some((done, count)) = commands.trying {
            let label = match count {
                0 => "running the tests".to_owned(),
                _ => format!("{done} of {} tried", counted(count, "change")),
            };
            let id = format!("{}.trying", drawn.prefix);
            let probe = Probe::new(id.clone(), Role::Text, label.clone());
            let progress = div().id(eid(id)).relative().text_color(text_muted());
            return Some(progress.child(label).child(probe.element(&self.frame)));
        }
        let files = || (drawn.model.files.iter()).map(|file| &review.files[&file.id]);
        let tried = files().flat_map(|file| file.tried.iter().flatten()).count();
        let unnoticed: usize = files().map(FileView::unnoticed).sum();
        let (label, gap) = match unnoticed {
            // There can be others that were not tried.
            0 => (format!("{tried} noticed"), None),
            count => (
                format!("{count} unnoticed"),
                Some(("unnoticed", "Next Change That No Test Notices")),
            ),
        };
        (tried > 0).then(|| self.found(drawn, &commands.next, ("unnoticed", label), gap, cx))
    }

    /// Tells beside a change what the tests say without it.
    fn tried(&self, id: String, tried: &TriedChange) -> Stateful<Div> {
        let (icon, color) = if tried.is_unnoticed() {
            (IconName::FlaskConicalOff, Tone::Error)
        } else {
            (IconName::FlaskConical, Tone::Success)
        };
        let about = tried.description();
        let probe = Probe::new(id.clone(), Role::Text, about.clone());
        let tip = probed_tooltip(about, format!("{id}.tooltip"), &self.frame);
        div()
            .id(eid(id))
            .relative()
            .tooltip(tip)
            .child(Icon::new(icon).size(px(13.)).text_color(tone(color)))
            .child(probe.element(&self.frame))
    }

    /// The width of the toolbar without the texts that are not always there.
    fn room(drawn: &Drawn, review: &ReviewView) -> f32 {
        let model = drawn.model;
        let files = || (model.files.iter()).map(|file| &review.files[&file.id]);
        let is_trying = (model.tests.as_ref()).is_some_and(|tests| tests.trying.is_some());
        let texts = [
            (80., files().any(|file| !file.moved_now.came.is_empty())),
            (150., files().any(|file| file.coverage().0 > 0)),
            (
                90.,
                is_trying || files().any(|file| file.tried.iter().any(Option::is_some)),
            ),
            (200., model.uses.is_some()),
        ];
        let shown = texts.iter().filter(|(_, is_shown)| *is_shown);
        drawn.width - shown.map(|(width, _)| width).sum::<f32>()
    }

    /// The row above the files: what they are compared with, how much changed,
    /// and the ways to move and to look.
    pub(super) fn review_toolbar(
        &self,
        drawn: &Drawn,
        review: &ReviewView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = drawn.model;
        let total = (model.files.iter()).fold((0, 0), |total, file| {
            let (added, removed) = review.files[&file.id].counts();
            (total.0 + added, total.1 + removed)
        });
        let split = review.sides() == Sides::Split;
        let any_open = review.files.values().any(|file| !file.collapsed);
        let key = drawn.key;
        let changed = (model.files.iter())
            .filter(|file| review.files[&file.id].change() != FileChange::Unchanged);
        let count = model.progress.map_or(changed.count(), |(_, count)| count);
        let files = match model.progress {
            _ if model.is_reading => "Reading the changes…".to_owned(),
            Some((done, _)) => format!("{done} of {} reviewed", counted(count, "file")),
            None => counted(count, "file"),
        };
        let room = Self::room(drawn, review);
        let narrow = room < scaled(NARROW);
        let shown = match model.progress {
            Some((done, _)) if narrow && !model.is_reading => format!("{done}/{count} reviewed"),
            _ => files.clone(),
        };
        let parts = review.files.values().flat_map(|file| &file.moved_now.came);
        let moved = match parts.map(|part| part.lines.len()).sum::<usize>() {
            0 => None,
            lines => Some(format!("{lines} moved")),
        };
        let mut summary = format!("{files}, +{} −{}", total.0, total.1);
        if let Some(moved) = &moved {
            summary = format!("{summary}, {moved}");
        }
        let place = review.place();
        let position = place.map(|(change, count)| match change {
            Some(change) if narrow => format!("{change}/{count}"),
            None if narrow => count.to_string(),
            Some(change) => format!("{change} of {}", counted(count, "change")),
            None => counted(count, "change"),
        });
        div()
            .relative()
            .flex_none()
            .h(px(TOOLBAR))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(chrome())
            .border_b_1()
            .border_color(border())
            // The buttons stay under the pointer, however long a name is.
            .children(self.review_steps(drawn, cx))
            .children(self.review_bases(drawn, narrow, cx))
            .children(model.restore.as_ref().map(|command| {
                self.labelled_command(format!("{}.restore", drawn.prefix), "Restore", command, cx)
            }))
            // A single file has these numbers beside its name.
            .children(
                (count > 0 && model.base_kind != BaseKind::Version).then(|| {
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .gap_2()
                        .children((room >= scaled(TINY) || model.is_reading).then_some(shown))
                        .children((!narrow).then(|| counts(total)))
                        .children(moved.filter(|_| !narrow))
                        .child(
                            Probe::new(format!("{}.summary", drawn.prefix), Role::Text, summary)
                                .element(&self.frame),
                        )
                }),
            )
            .children(
                (model.tests.as_ref())
                    .filter(|_| count > 0)
                    .map(|commands| self.tests(drawn, review, commands, narrow, cx)),
            )
            .children(model.note.clone().map(|note| {
                div()
                    .relative()
                    .min_w_0()
                    .truncate()
                    .text_color(tone(Tone::Warning))
                    .child(note.clone())
                    .child(
                        Probe::new(format!("{}.note", drawn.prefix), Role::Text, note)
                            .element(&self.frame),
                    )
            }))
            .children(self.shown_uses(drawn, review, cx))
            .child(div().flex_1())
            .children(position.map(|position| {
                div()
                    .relative()
                    .flex_none()
                    .text_color(text_muted())
                    .child(position.clone())
                    .child(
                        Probe::new(format!("{}.place", drawn.prefix), Role::Text, position)
                            .element(&self.frame),
                    )
            }))
            .child(self.review_command(
                drawn,
                "previous",
                IconName::ArrowUp,
                ReviewCommand::PreviousChange,
                cx,
            ))
            .child(self.review_command(
                drawn,
                "next",
                IconName::ArrowDown,
                ReviewCommand::NextChange,
                cx,
            ))
            .child(div().flex_none().w(gpui::px(1.)).h(px(16.)).bg(border()))
            .children((model.boxes == Boxes::Review).then(|| {
                let (icon, tip) = if model.hides_reviewed {
                    (IconName::Eye, "Show what you reviewed")
                } else {
                    (IconName::EyeOff, "Hide what you reviewed")
                };
                let id = format!("{}.reviewed", drawn.prefix);
                self.icon_button(id, icon, tip, cx, move |this, window, cx| {
                    this.review_command_in(key, ReviewCommand::ToggleReviewed, window, cx);
                })
            }))
            .child(self.review_command(
                drawn,
                "sides",
                if split {
                    IconName::Rows2
                } else {
                    IconName::Columns2
                },
                ReviewCommand::ToggleSides,
                cx,
            ))
            .child(self.review_command(
                drawn,
                "unchanged",
                if review.unchanged {
                    IconName::FoldVertical
                } else {
                    IconName::UnfoldVertical
                },
                ReviewCommand::ToggleUnchanged,
                cx,
            ))
            .child({
                let (icon, command) = (IconName::Pilcrow, ReviewCommand::ToggleWhitespace);
                self.review_command(drawn, "whitespace", icon, command, cx)
                    .when(model.whitespace == Whitespace::Ignored, |button| {
                        button.bg(selection()).text_color(text())
                    })
            })
            .child(self.icon_button(
                format!("{}.collapse", drawn.prefix),
                if any_open {
                    IconName::ListChevronsDownUp
                } else {
                    IconName::ListChevronsUpDown
                },
                if any_open {
                    "Collapse all files"
                } else {
                    "Expand all files"
                },
                cx,
                move |this, _, _| {
                    if let Some(review) = this.reviews.get_mut(&key) {
                        for file in review.files.values_mut() {
                            file.collapsed = any_open;
                        }
                    }
                },
            ))
            .into_any_element()
    }

    /// Tells how often something is used, while the files show that beside
    /// their changes, with a button that hides it.
    fn shown_uses(
        &self,
        drawn: &Drawn,
        review: &ReviewView,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ShownUses {
            name,
            count,
            missing,
        } = drawn.model.uses.clone()?;
        let mut label = counted(count, "use");
        if let Some(place) = review.use_place() {
            label = format!("{place} of {label}");
        }
        if missing > 0 {
            label = format!("{label}, {missing} elsewhere");
        }
        let probe = Probe::new(
            format!("{}.uses", drawn.prefix),
            Role::Text,
            format!("{name}: {label}"),
        );
        let hide =
            self.review_command(drawn, "hide-uses", IconName::X, ReviewCommand::HideUses, cx);
        Some(
            div()
                .relative()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .pl_2()
                .rounded_sm()
                .bg(gpui::Hsla::from(accent()).opacity(0.16))
                .child(div().max_w(px(MAX_WORDS)).truncate().child(name))
                .child(div().flex_none().text_color(text_muted()).child(label))
                .child(hide)
                .child(probe.element(&self.frame))
                .into_any_element(),
        )
    }

    /// The buttons that go from one commit or version to the next.
    fn review_steps(&self, drawn: &Drawn, cx: &mut Context<Self>) -> Option<Div> {
        let [previous, next] = drawn.model.steps.clone()?;
        let (left, right) = (IconName::ChevronLeft, IconName::ChevronRight);
        let previous = self.command_button(drawn, ("previous-base", left), previous, cx);
        let next = self.command_button(drawn, ("next-base", right), next, cx);
        Some(div().flex().flex_none().child(previous).child(next))
    }

    /// The choice of what the files are compared with.
    fn review_bases(
        &self,
        drawn: &Drawn,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bases = &drawn.model.bases;
        let ReviewBase { label, detail, .. } = bases.get(drawn.model.base)?.clone();
        let chosen = label;
        let id = format!("{}.base", drawn.prefix);
        let kind = drawn.model.base_kind;
        let shows = match kind {
            BaseKind::State => "Shows staged, saved and unsaved changes since then",
            BaseKind::Commit => "Shows what is left of its changes, and what is not committed yet",
            BaseKind::Version => "Shows what changed in the file since then",
        };
        // The button may have no room for all of the name.
        let tip = format!("{chosen}\n{detail}\n{shows}");
        let target = ViewTarget::Document(drawn.key.1);
        let (owner, frame) = (cx.weak_entity(), Rc::clone(&self.frame));
        let (bases, base, control) = (bases.clone(), drawn.model.base, id.clone());
        let label = if kind == BaseKind::Commit || narrow {
            chosen.clone()
        } else {
            format!("Compared with: {chosen}")
        };
        let button = Button::new(eid(id.clone()))
            .xsmall()
            .ghost()
            .child(div().max_w(px(MAX_BASE)).truncate().child(label))
            .tooltip(tip)
            .dropdown_caret(true)
            .disabled(bases.len() < 2)
            .dropdown_menu(move |menu, window, _| {
                // A name, a description and the space around them.
                let menu = fitted(menu.max_w(px(2. * MAX_BASE + 60.)), window);
                (bases.iter().enumerate()).fold(menu, |menu, (index, choice)| {
                    let item = format!("{control}.{}", choice.id);
                    let (label, frame) = (choice.label.clone(), Rc::clone(&frame));
                    let detail = choice.detail.clone();
                    let (owner, target) = (owner.clone(), target.clone());
                    let (id, control) = (choice.id.clone(), control.clone());
                    menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .relative()
                                .flex()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_none()
                                        .max_w(px(MAX_BASE))
                                        .truncate()
                                        .child(label.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .max_w(px(MAX_BASE))
                                        .truncate()
                                        .text_color(text_muted())
                                        .child(detail.clone()),
                                )
                                .child(
                                    Probe::new(item.clone(), Role::MenuItem, label.clone())
                                        .value(detail.clone())
                                        .selected(index == base)
                                        .element(&frame),
                                )
                        })
                        .checked(index == base)
                        .on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.activated(&control);
                                let event = ReviewEvent::Compare(id.clone()).into();
                                this.view_event(&target, event, window, cx);
                            });
                        }),
                    )
                })
            });
        Some(
            div()
                .relative()
                .min_w_0()
                .child(button)
                .child(
                    Probe::new(id, Role::Button, "Compared with")
                        .value(chosen)
                        .element(&self.frame),
                )
                .into_any_element(),
        )
    }

    /// The row that names the file at `index` and has the actions for all of it.
    pub(super) fn review_header(
        &self,
        drawn: &Drawn,
        index: usize,
        state: &FileView,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let file = &drawn.model.files[index];
        let key = drawn.key;
        let prefix = format!("{}.{}", drawn.prefix, file.path);
        let change = state.change();
        let is_changed = change != FileChange::Unchanged;
        // A file that was decided like the side that is checked out is shown as
        // long as that can be taken back.
        let has_box = is_changed || file.merged.is_some();
        let (letter, color) = badge(change);
        let (added, removed) = state.counts();
        // The lines of a conflict are not counted before it is decided.
        let has_counts = is_changed && (added + removed > 0 || state.undecided.is_empty());
        let (measured, ran) = state.coverage();
        let uncovered = measured - ran;
        let dirty = (drawn.documents[index].session()).is_some_and(|session| {
            let status = session.status();
            status.dirty && !status.saving
        });
        let (folder, name) = match file.path.rsplit_once('/') {
            Some((folder, name)) => (format!("{folder}/"), name.to_owned()),
            None => (String::new(), file.path.clone()),
        };
        let value = format!(
            "{} +{added} −{removed}{}",
            change.label(),
            if dirty { " unsaved" } else { "" }
        );
        let toggle = {
            let id = file.id.clone();
            move |this: &mut Self| {
                let review = this.reviews.get_mut(&key);
                if let Some(file) = review.and_then(|review| review.files.get_mut(&id)) {
                    file.collapsed = !file.collapsed;
                }
            }
        };
        let (icon, tip) = if state.collapsed {
            (IconName::ChevronRight, "Expand")
        } else {
            (IconName::ChevronDown, "Collapse")
        };
        let command = CommandId::literal(ReviewCommand::ToggleFile.id());
        let tip = self.with_chord(tip, &command);
        let event = |event: ReviewEvent| {
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.view_event(
                    &ViewTarget::Document(key.1),
                    event.clone().into(),
                    window,
                    cx,
                );
            }
        };
        let open = event(ReviewEvent::OpenTab(file.id.clone()));
        let exists = file.working.is_some() || drawn.documents[index].open().is_some();
        // The text of an older commit comes back as an edit of the open file.
        let discards = file.discards
            && is_changed
            && (drawn.model.boxes != Boxes::Review || drawn.documents[index].open().is_some());
        let uses = (state.uses.as_ref()).map(|uses| match uses.lines.len() {
            0 => format!("defines {}", uses.name),
            1 => format!("uses {}", uses.name),
            count => format!("uses {} {count} times", uses.name),
        });
        let discard = match change {
            FileChange::Deleted => "Restore the file",
            FileChange::Added => "Delete the file",
            _ => "Discard all changes in the file",
        };
        div()
            .id(eid(prefix.clone()))
            .px_1p5()
            .flex()
            .items_center()
            .gap_1p5()
            .bg(chrome_dark())
            .border_t_1()
            .border_b_1()
            .border_color(border())
            .relative()
            .when(active, |header| {
                let bar = div().absolute().left_0().top_0().bottom_0().w(px(3.));
                header.child(bar.bg(accent()))
            })
            .on_click(cx.listener({
                let toggle = toggle.clone();
                move |this, _: &ClickEvent, _, cx| {
                    toggle(this);
                    cx.notify();
                }
            }))
            .child(
                self.icon_button(format!("{prefix}.toggle"), icon, tip, cx, {
                    move |this, _, _| toggle(this)
                }),
            )
            .children((drawn.model.boxes != Boxes::None && has_box).then(|| {
                let id = file.id.clone();
                let about = if file.merged.is_some() {
                    match state.state {
                        Staged::Yes => ("resolved", "Mark the file as not resolved".to_owned()),
                        _ => ("not resolved", "Mark the file as resolved".to_owned()),
                    }
                } else {
                    about_check(drawn.model.boxes, state.state, "the file")
                };
                let act = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.check_file(key, &id, window, cx);
                };
                self.check_box(format!("{prefix}.stage"), state.state, about, cx, act)
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(14.))
                    .text_center()
                    .text_color(tone(color))
                    .child(letter),
            )
            .child(
                div()
                    .id(eid(format!("{prefix}.open")))
                    .relative()
                    .min_w_0()
                    .flex()
                    .when(exists, |path| {
                        path.cursor_pointer()
                            .hover(|style| style.text_color(accent()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                open(this, window, cx);
                            }))
                            .tooltip(probed_tooltip(
                                "Open in a tab".to_owned(),
                                format!("{prefix}.open.tooltip"),
                                &self.frame,
                            ))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(text_muted())
                            .child(folder),
                    )
                    .child(div().flex_none().child(name))
                    .child(
                        Probe::new(format!("{prefix}.open"), Role::Button, file.path.clone())
                            .element(&self.frame),
                    ),
            )
            .children(file.old_path.clone().map(|old| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(text_muted())
                    .child(format!("← {old}"))
            }))
            .children(uses.map(|uses| {
                let probe = Probe::new(format!("{prefix}.uses"), Role::Text, uses.clone());
                div()
                    .relative()
                    .min_w_0()
                    .truncate()
                    .text_color(accent())
                    .child(uses)
                    .child(probe.element(&self.frame))
            }))
            .children(dirty.then(|| {
                div()
                    .flex_none()
                    .size(px(7.))
                    .rounded_full()
                    .bg(tone(Tone::Warning))
            }))
            .child(div().flex_1())
            .children((uncovered > 0).then(|| {
                let label = format!("{uncovered} uncovered");
                let probe = Probe::new(format!("{prefix}.coverage"), Role::Text, label.clone());
                div()
                    .relative()
                    .flex_none()
                    .text_color(tone(Tone::Error))
                    .child(label)
                    .child(probe.element(&self.frame))
            }))
            .children(self.merged_controls(drawn, index, state, cx))
            .children(self.file_counts(&prefix, &file.file, cx))
            .when(file.problem.is_none() && has_counts, |row| {
                if state.has_only_whitespace() {
                    let label = "only white space";
                    let probe = Probe::new(format!("{prefix}.whitespace"), Role::Text, label);
                    let label = div()
                        .relative()
                        .flex_none()
                        .text_color(text_muted())
                        .child(label);
                    row.child(label.child(probe.element(&self.frame)))
                } else {
                    row.child(counts((added, removed)))
                }
            })
            .children(discards.then(|| {
                self.icon_button(
                    format!("{prefix}.discard"),
                    IconName::Undo2,
                    discard,
                    cx,
                    event(ReviewEvent::Discard(file.id.clone())),
                )
            }))
            .child(
                Probe::new(prefix, Role::Row, file.path.clone())
                    .value(value)
                    .selected(active)
                    .element(&self.frame),
            )
    }

    /// A box that is checked as `state` says. A click runs `act`, and the text
    /// tells what that does.
    fn check_box(
        &self,
        id: String,
        state: Staged,
        (value, tip): (&'static str, String),
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Div {
        div()
            .relative()
            .flex_none()
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Checkbox::new(eid(id.clone()))
                    .xsmall()
                    .checked(state == Staged::Yes)
                    .indeterminate(state == Staged::Partly)
                    .tooltip(tip.clone())
                    .on_change(cx.listener({
                        let id = id.clone();
                        move |this, _: &bool, window, cx| {
                            cx.stop_propagation();
                            this.activated(&id);
                            act(this, window, cx);
                        }
                    })),
            )
            .child(
                Probe::new(id, Role::Button, tip)
                    .value(value)
                    .element(&self.frame),
            )
    }

    /// The strip beside the working text: the colour of each change and, in
    /// its first row in view, the controls to check and to undo it.
    pub(super) fn review_strip(
        &self,
        drawn: &Drawn,
        index: usize,
        state: &FileView,
        left: f32,
        slice: Slice,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let file = &drawn.model.files[index];
        let row = f64::from(f32::from(drawn.row_height));
        let colors = Colors::of(cx);
        let key = drawn.key;
        let mut children = Vec::new();
        for placed in &state.layout.blocks {
            let Block::Change(number) = placed.block else {
                continue;
            };
            let top = placed.row as f64 * row - slice.above;
            let bottom = top + placed.rows as f64 * row;
            if bottom <= 0. || top >= slice.height {
                continue;
            }
            let band = |top: f64, bottom: f64| {
                div()
                    .absolute()
                    .left_0()
                    .w_full()
                    .top(gpui::px(top as f32))
                    .h(gpui::px((bottom - top) as f32))
            };
            let is_split = state.panes == Panes::Both;
            let mut end = top;
            for (side, runs) in (state.side_runs(number, &colors).into_iter()).enumerate() {
                let mut runs: Vec<_> = (runs.into_iter())
                    .map(|(lines, color)| (lines.len() as f64 * row, color))
                    .collect();
                if is_split {
                    // Both sides start at the same row.
                    end = top;
                    let tall: f64 = runs.iter().map(|(tall, _)| tall).sum();
                    runs.push((bottom - top - tall, colors.blank));
                }
                for (tall, color) in runs {
                    let start = end;
                    end += tall;
                    if tall <= 0. || end <= 0. || start >= slice.height {
                        continue;
                    }
                    // Beside each other, one side fades into the other.
                    let (left, right) = match (is_split, side) {
                        (false, _) => (color, color),
                        (true, 0) => (color, color.opacity(0.)),
                        (true, _) => (color.opacity(0.), color),
                    };
                    let color = linear_gradient(
                        90.,
                        linear_color_stop(left, 0.),
                        linear_color_stop(right, 1.),
                    );
                    children.push(band(start, end).bg(color).into_any_element());
                }
            }
            // Only a change to an existing text can be handled by itself, and a
            // conflict has controls of its own.
            if file.base.is_none() || file.working.is_none() || state.undecided(number).is_some() {
                continue;
            }
            let at = top.max(0.).min(bottom - row);
            let id = format!("{}.{}.change.{}", drawn.prefix, file.path, number + 1);
            let stage = state.checks.get(number).map(|check| {
                let file = file.id.clone();
                let what = match state.stands_for.get(&number) {
                    Some(hidden) => format!("this change and {} like it", hidden.len()),
                    None => "this change".to_owned(),
                };
                let about = about_check(drawn.model.boxes, *check, &what);
                let act = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.check_change(key, &file, number, window, cx);
                };
                self.check_box(format!("{id}.stage"), *check, about, cx, act)
            });
            let revert = self.icon_button(
                format!("{id}.revert"),
                IconName::Undo2,
                "Undo this change",
                cx,
                {
                    let file = file.id.clone();
                    move |this, window, cx| this.revert_change(key, &file, number, window, cx)
                },
            );
            children.push(
                div()
                    .absolute()
                    .left_0()
                    .w(gpui::px(drawn.strip - drawn.moved))
                    .top(gpui::px(at as f32))
                    .h(drawn.row_height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .children(stage)
                    .child(revert)
                    .when(drawn.tried > 0., |controls| {
                        let tried = state.tried.get(number).and_then(Option::as_ref);
                        let tried = tried.map(|tried| self.tried(format!("{id}.tried"), tried));
                        let column = div().w(px(TRIED - 4.)).flex().justify_center();
                        controls.child(column.children(tried))
                    })
                    .when(
                        drawn.strip > scaled(STRIP) + drawn.tried + drawn.moved,
                        |controls| {
                            // The controls of all changes stay in one column.
                            let hidden = state.stands_for.get(&number);
                            controls.child(
                                div()
                                    .relative()
                                    .w(px(REPEATS - 4.))
                                    .text_size(px(11.))
                                    .text_color(text_muted())
                                    .children(hidden.map(|hidden| {
                                        let times = format!("×{}", hidden.len() + 1);
                                        let probe =
                                            Probe::new(format!("{id}.times"), Role::Text, &times);
                                        div().child(times).child(probe.element(&self.frame))
                                    })),
                            )
                        },
                    )
                    .into_any_element(),
            );
        }
        for (part, rows, came) in state.moved_parts() {
            let top = rows.start as f64 * row - slice.above;
            let bottom = rows.end as f64 * row - slice.above;
            if bottom <= 0. || top >= slice.height {
                continue;
            }
            let (name, way, icon) = if came {
                ("came", "from", IconName::ArrowDownLeft)
            } else {
                ("gone", "to", IconName::ArrowUpRight)
            };
            // The button stays in view, and leads to the line beside it.
            let top = top.max(0.).min(bottom - row);
            let beside = ((top + slice.above) / row).round() as usize;
            let is_beside = |moved| {
                state
                    .moved_row(moved, came)
                    .is_some_and(|row| row >= beside)
            };
            let nth = part.lines.iter().position(is_beside).unwrap_or_default();
            let other = part.lines[nth].other + 1;
            let tip = match &part.file {
                Some(_) if part.path == file.path => format!("Moved {way} line {other}"),
                Some(_) => format!("Moved {way} {}:{other}", part.path),
                None => format!("Moved {way} {}, which you reviewed", part.path),
            };
            let first = part.lines[0].line + 1;
            let id = format!("{}.{}.{name}.{first}", drawn.prefix, file.path);
            let to = part.clone();
            let button = self.icon_button(id, icon, tip, cx, move |this, _, _| {
                this.go_to_other_place(key, &to, nth, came);
            });
            // In one column, the two sides are never on the same row.
            let left = if came { scaled(MOVED) } else { drawn.moved };
            children.push(
                div()
                    .absolute()
                    .left(gpui::px(drawn.strip - left))
                    .top(gpui::px(top as f32))
                    .h(drawn.row_height)
                    .flex()
                    .items_center()
                    .child(button)
                    .into_any_element(),
            );
        }
        for (lines, ran) in &state.measured {
            let (at, hidden) = state.layout.row_of_new(lines.start);
            let top = at as f64 * row - slice.above;
            let bottom = (top + lines.len() as f64 * row).min(slice.height);
            let top = top.max(0.);
            if hidden || bottom <= top {
                continue;
            }
            let (name, about, color) = if *ran {
                ("covered", "The tests run this", Tone::Success)
            } else {
                ("uncovered", "No test runs this", Tone::Error)
            };
            let id = format!("{}.{}.{name}.{}", drawn.prefix, file.path, lines.start + 1);
            let probe =
                Probe::new(id.clone(), Role::Text, about).value(counted(lines.len(), "line"));
            let tip = probed_tooltip(about.to_owned(), format!("{id}.tooltip"), &self.frame);
            let bar = div()
                .absolute()
                .right_0()
                .w(px(BAR))
                .h_full()
                .bg(tone(color));
            children.push(
                div()
                    .id(eid(id))
                    .absolute()
                    .right_0()
                    .w(px(BAR_TIP))
                    .top(gpui::px(top as f32))
                    .h(gpui::px((bottom - top) as f32))
                    .tooltip(tip)
                    .child(bar)
                    .child(probe.element(&self.frame))
                    .into_any_element(),
            );
        }
        for line in state.uses.iter().flat_map(|uses| &uses.lines) {
            let (at, hidden) = state.layout.row_of_new(*line);
            let top = at as f64 * row - slice.above;
            if hidden || top + row <= 0. || top >= slice.height {
                continue;
            }
            let id = format!("{}.{}.use.{}", drawn.prefix, file.path, line + 1);
            children.push(
                div()
                    .absolute()
                    .right_0()
                    .w(px(BAR))
                    .top(gpui::px(top as f32))
                    .h(drawn.row_height)
                    .bg(accent())
                    .child(Probe::new(id, Role::Text, "Use").element(&self.frame))
                    .into_any_element(),
            );
        }
        div()
            .absolute()
            .left(gpui::px(left))
            .w(gpui::px(drawn.strip))
            .h_full()
            .overflow_hidden()
            .border_r_1()
            .border_color(border_light())
            .when(state.panes == Panes::Both, |strip| strip.border_l_1())
            .children(children)
            .into_any_element()
    }

    /// The rows that stand for hidden lines. A click shows the lines.
    pub(super) fn hidden_rows(
        &self,
        drawn: &Drawn,
        index: usize,
        state: &FileView,
        slice: Slice,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let file = &drawn.model.files[index];
        let row = f64::from(f32::from(drawn.row_height));
        let key = drawn.key;
        let last = state.layout.rows();
        let mut rows = Vec::new();
        for placed in &state.layout.blocks {
            let Block::Hidden { old, new, changes } = &placed.block else {
                continue;
            };
            let (old, lines) = (old.start, old.len());
            let top = placed.row as f64 * row - slice.above;
            if top + row <= 0. || top >= slice.height {
                continue;
            }
            let show = |lines: Range<usize>| {
                let id = file.id.clone();
                move |this: &mut Self| {
                    let review = this.reviews.get_mut(&key);
                    if let Some(file) = review.and_then(|review| review.files.get_mut(&id)) {
                        file.show_old_lines(lines.clone());
                    }
                }
            };
            let id = format!("{}.{}.hidden.{}", drawn.prefix, file.path, old + 1);
            let long = lines > OPEN_AT_ONCE;
            let more = |name: &str, icon, tip: &str, lines| {
                let show = show(lines);
                self.icon_button(format!("{id}.{name}"), icon, tip, cx, move |this, _, _| {
                    show(this)
                })
                .into_any_element()
            };
            // The lines at the start and at the end of a file have a change on
            // one side only.
            let above = (long && placed.row > 0).then(|| {
                more(
                    "above",
                    IconName::ChevronDown,
                    "Show more lines after the ones above",
                    old..old + OPEN_STEP,
                )
            });
            let below = (long && placed.row + 1 < last).then(|| {
                more(
                    "below",
                    IconName::ChevronUp,
                    "Show more lines before the ones below",
                    old + lines - OPEN_STEP..old + lines,
                )
            });
            let (label, words) = if changes.is_empty() {
                let label = counted(lines, "unchanged line");
                (label.clone(), label.into_any_element())
            } else {
                repeats_hint(state.common_edit(changes), changes.len(), new.len(), cx)
            };
            let heads = state.heads_after(old + lines, new.end);
            let label = (heads.iter()).fold(label, |label, head| format!("{label} › {head}"));
            let all = show(old..old + lines);
            rows.push(
                div()
                    .id(eid(id.clone()))
                    .absolute()
                    .top(gpui::px(top as f32))
                    .left_0()
                    .w_full()
                    .h(drawn.row_height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .bg(chrome())
                    .text_color(text_muted())
                    .text_size(px(12.))
                    .cursor_pointer()
                    .hover(|style| style.bg(hover()).text_color(text()))
                    .block_mouse_except_scroll()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener({
                        let id = id.clone();
                        move |this, _: &ClickEvent, _, cx| {
                            this.activated(&id);
                            all(this);
                            cx.notify();
                        }
                    }))
                    .children(above)
                    .child(Icon::new(IconName::UnfoldVertical).size(px(12.)))
                    .child(words)
                    .children(place(&heads, cx))
                    .children(below)
                    .child(Probe::new(id.clone(), Role::Button, label).element(&self.frame))
                    .into_any_element(),
            );
        }
        rows
    }

    /// The scrollbar of the review, with a mark for each change beside it.
    pub(super) fn review_marks(
        &self,
        drawn: &Drawn,
        review: &ReviewView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Colors { removed, added, .. } = Colors::of(cx);
        let undecided = signal(Tone::Error, cx);
        let content = review.scroll.content().max(1.);
        let height = review.scroll.height();
        let mut marks: Vec<(f32, f32, gpui::Hsla)> = Vec::new();
        for (file, section) in drawn.model.files.iter().zip(&review.sections) {
            let state = &review.files[&file.id];
            if state.collapsed {
                continue;
            }
            for placed in &state.layout.blocks {
                let Block::Change(number) = placed.block else {
                    continue;
                };
                let top = section.rows_top() + placed.row as f64 * review.row_height;
                let tall = placed.rows as f64 * review.row_height;
                let top = (top / content * height) as f32;
                let tall = ((tall / content * height) as f32).max(2.);
                // Marks that fall on each other are drawn once.
                if marks.last().is_some_and(|(last, _, _)| top - last < 1.) {
                    continue;
                }
                let color = match state.side_lines(number) {
                    _ if state.undecided(number).is_some() => undecided,
                    (_, 0) => removed.word,
                    _ => added.word,
                };
                marks.push((top, tall, color.opacity(0.9)));
            }
            for line in state.uses.iter().flat_map(|uses| &uses.lines) {
                let row = state.layout.row_of_new(*line).0 as f64;
                let top = (section.rows_top() + row * review.row_height) / content * height;
                marks.push((top as f32, 2., accent().into()));
            }
        }
        div()
            .absolute()
            .top_0()
            .right_0()
            .w(px(SCROLLBAR))
            .h_full()
            .border_l_1()
            .border_color(border_light())
            .bg(surface())
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        for (top, tall, color) in marks {
                            let at = bounds.origin + point(px(0.), gpui::px(top));
                            let mark = gpui::Bounds::new(at, size(px(MARK), gpui::px(tall)));
                            window.paint_quad(fill(mark, color));
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                Scrollbar::vertical(&review.scroll).id(eid(format!("{}.scrollbar", drawn.prefix))),
            )
            .into_any_element()
    }
}
