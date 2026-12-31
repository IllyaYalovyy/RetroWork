//! The status bar: what the modules report at the left, the last message in
//! the middle, and the place of the caret at the right.

use std::time::Duration;

use gpui::component::Sizable as _;
use retrowork_platform::{
    FocusTarget, LineBreak, MENU_LINE_BREAKS, MenuId, ModuleState, StatusAction, StatusLabel,
    StatusPart, StatusProgress, Tone,
    core::{COMMAND_LIST_MODULES, COMMAND_SHOW_PANEL},
};
use serde_json::json;

use super::{toolbar::icon_named, *};

/// How long a message stays. What failed stays until the next message.
const MESSAGE_TIME: Duration = Duration::from_secs(8);

/// How long a message stays that ends with `…`, because something is under way.
/// Its end usually brings the next message.
const PROGRESS_TIME: Duration = Duration::from_secs(60);

/// The largest share of the bar one label takes, so that a long one does not
/// push the others out of a narrow window.
const LABEL_SHARE: f32 = 0.4;

/// The message in the status bar.
#[derive(Default)]
pub(in crate::workbench) struct ShownMessage {
    /// Which message it is, as the shell counts them. Zero for none.
    revision: u64,
    visible: bool,
    /// Hides the message once it had its time.
    _timer: Option<Task<()>>,
}

impl Workbench {
    /// Gives a message that is new its time. Call it before drawing the bar.
    pub(super) fn follow_message(&mut self, cx: &mut Context<Self>) {
        let shell = self.platform.shell();
        let revision = shell.status_revision();
        if self.message.revision == revision {
            return;
        }
        let time = if shell.status().ends_with('…') {
            PROGRESS_TIME
        } else {
            MESSAGE_TIME
        };
        let timer = shell.failure_details().is_none().then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(time).await;
                let _ = this.update(cx, |this, cx| {
                    this.message.visible = false;
                    cx.notify();
                });
            })
        });
        self.message = ShownMessage {
            revision,
            visible: true,
            _timer: timer,
        };
    }

    /// Labels keep their width; a narrow window cuts the message short first.
    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = self.platform.shell();
        let labels: Vec<_> = (self
            .platform
            .contributions()
            .status_entries(shell)
            .enumerate())
        .map(|(index, (id, label, action))| {
            let id = id.map_or_else(|| format!("status.item.{index}"), str::to_owned);
            self.render_status_label(id, label, action, cx)
        })
        .collect();
        div()
            .h(px(STATUS_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .px_1()
            .border_t_1()
            .border_color(border())
            .children(labels)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .children(self.render_message(cx)),
            )
            .children(self.render_caret_status(cx))
            .children(self.render_missing_modules(cx))
    }

    /// A piece of the bar, with the tooltip `tip` if there is one.
    fn status_piece(&self, id: &str, tip: Option<String>) -> Stateful<Div> {
        div()
            .id(eid(id))
            .relative()
            .h_full()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .max_w(gpui::relative(LABEL_SHARE))
            .px_1p5()
            .when_some(tip, |piece, tip| {
                let id = format!("{id}.tooltip");
                piece.tooltip(probed_tooltip(tip, id, &self.frame))
            })
    }

    /// The first line of the message, until its time is over. A click on what failed
    /// opens the view that tells more.
    fn render_message(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let shell = self.platform.shell();
        let full = shell.status().to_owned();
        if !self.message.visible || full.is_empty() {
            return None;
        }
        let shown = compact_paths(full.lines().next()?).into_owned();
        let message = div()
            .id("status.message")
            .relative()
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .tooltip(probed_tooltip(full, "status.message.tooltip", &self.frame))
            .when_some(shell.failure_details(), |message, details| {
                let place = json!({ "view": details.as_str() });
                message
                    .cursor_pointer()
                    .text_color(theme::tone(Tone::Error))
                    .child(Icon::new(IconName::CircleX).size(px(14.)).flex_none())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let show = CommandId::literal(COMMAND_SHOW_PANEL);
                        this.execute(&show, Some(&place), window, cx);
                    }))
            })
            .child(div().min_w_0().truncate().child(shown.clone()))
            .child(Probe::new("status.message", Role::Text, shown).element(&self.frame));
        Some(message)
    }

    /// Where the caret is in the text the user works on, and how that text is
    /// written. A click on the place asks for the line to go to, and one on the line
    /// breaks of Windows for others.
    fn render_caret_status(&self, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let Some(caret) = self.caret_status(cx) else {
            return Vec::new();
        };
        let piece = |id: &str, shown: &str, tip: &str| {
            self.status_piece(id, Some(tip.to_owned()))
                .text_color(text_muted())
                .child(shown.to_owned())
                .child(Probe::new(id, Role::Text, shown).element(&self.frame))
        };
        let read_only = caret.read_only.then(|| {
            let id = "status.read-only";
            self.status_piece(id, Some("This text cannot be edited".to_owned()))
                .text_color(text_muted())
                .child(Icon::new(IconName::Lock).size(px(13.)))
                .child("Read-only")
                .child(Probe::new(id, Role::Text, "Read-only").element(&self.frame))
        });
        let place = piece("status.position", &caret.place, "Go to Line")
            .cursor_pointer()
            .hover(|style| style.bg(hover()))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                (this.platform.shell_mut()).request_focus(FocusTarget::DocumentGoToLine);
                this.after_change(window, cx);
            }));
        let language = piece("status.language", &caret.language, &caret.language_detail);
        let indentation = piece(
            "status.indentation",
            &caret.indentation,
            &caret.indentation_detail,
        );
        let line_break = (caret.line_break == LineBreak::Windows).then(|| {
            let id = "status.line-breaks";
            let tip = "The lines end with CRLF, as on Windows. Click to change that.";
            let menu = StatusAction::Menu(MenuId::literal(MENU_LINE_BREAKS));
            // The tooltip would cover the menu.
            let open = self.label_menu_open(id);
            let piece = self
                .status_piece(id, (!open).then(|| tip.to_owned()))
                .text_color(text_muted())
                .when(open, |piece| piece.bg(hover()))
                .child(caret.line_break.name());
            status_action(piece, id.to_owned(), menu, cx)
                .child(Probe::new(id, Role::Menu, caret.line_break.name()).element(&self.frame))
        });
        (read_only.into_iter())
            .chain([place, indentation])
            .chain(line_break)
            .chain([language])
            .collect()
    }

    /// How many modules failed or could not be loaded, if any. A click lists all of
    /// them in Output.
    fn render_missing_modules(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let modules = self.platform.modules();
        let count = |is_so: fn(&ModuleState) -> bool| {
            (modules.iter().filter(|module| is_so(&module.state))).count()
        };
        let missing = count(|state| matches!(state, ModuleState::Rejected(_)));
        let failed = count(|state| matches!(state, ModuleState::Failed(_)));
        let all = modules.len();
        let (texts, details): (Vec<_>, Vec<_>) = [
            (
                failed,
                "failed",
                "failed and are off until RetroWork restarts",
            ),
            (missing, "not loaded", "could not be loaded"),
        ]
        .into_iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, text, detail)| {
            (
                format!("{count} {text}"),
                format!("{count} of {all} modules {detail}."),
            )
        })
        .unzip();
        if texts.is_empty() {
            return None;
        }
        let mut label = StatusLabel::new(texts.join(", "));
        label.detail = Some(format!("{} Click to list them.", details.join(" ")));
        label.severity = Some(match failed {
            0 => Severity::Warning,
            _ => Severity::Error,
        });
        let list = StatusAction::Command(CommandId::literal(COMMAND_LIST_MODULES));
        Some(self.render_status_label("status.modules".to_owned(), label, Some(&list), cx))
    }

    /// One label with its severity icon, progress and click action. What it says
    /// in words is in the tooltip when the bar shows it shorter.
    fn render_status_label(
        &self,
        id: String,
        label: StatusLabel,
        action: Option<&StatusAction>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let StatusLabel {
            text,
            parts,
            detail,
            progress,
            severity,
        } = label;
        let tip = match detail {
            Some(detail) if parts.is_empty() => detail,
            Some(detail) => format!("{text}\n{detail}"),
            None => text.clone(),
        };
        let parts = if parts.is_empty() {
            vec![StatusPart::text(&text)]
        } else {
            parts
        };
        let severity = severity
            .and_then(|severity| severity_mark(severity, format!("{id}.severity"), &self.frame));
        // An icon that stands alone turns by itself while the work goes on.
        let turning = match parts.as_slice() {
            [part] if progress == Some(StatusProgress::Unknown) && part.text.is_empty() => {
                part.icon.and_then(icon_named)
            }
            _ => None,
        };
        let parts = if turning.is_some() { Vec::new() } else { parts };
        let progress = progress.map(|progress| self.render_progress(&id, progress, turning));
        let role = match action {
            Some(StatusAction::Menu(_)) => Role::Menu,
            Some(StatusAction::Command(_) | StatusAction::CommandOrMenu(..)) => Role::Button,
            None => Role::Text,
        };
        let probe = Probe::new(id.clone(), role, text);
        let open = self.label_menu_open(&id);
        // The tooltip would cover the menu, which opens above the label.
        self.status_piece(&id, (!open).then_some(tip))
            .when(open, |piece| piece.bg(hover()))
            .when_some(action.cloned(), |piece, action| {
                status_action(piece, id, action, cx)
            })
            .children(severity)
            .children(progress)
            .children(parts.into_iter().map(render_part))
            .child(probe.element(&self.frame))
    }

    /// How far the work that label `id` names has come. While that is not known, the
    /// icon `turning` turns, or else a wheel.
    fn render_progress(
        &self,
        id: &str,
        progress: StatusProgress,
        turning: Option<IconName>,
    ) -> Div {
        let shown = match progress {
            StatusProgress::Unknown => {
                let spinner = match turning {
                    Some(icon) => Spinner::new().icon(icon).with_size(px(14.)),
                    None => Spinner::new().with_size(Size::XSmall),
                };
                div().child(spinner).child(
                    Probe::new(format!("{id}.spinner"), Role::Text, "Working").element(&self.frame),
                )
            }
            StatusProgress::Known(done) => {
                let percent = (done.clamp(0., 1.) * 100.).round();
                div()
                    .w(px(48.))
                    .child(
                        Progress::new(eid(format!("{id}.progress")))
                            .value(percent)
                            .with_size(Size::XSmall),
                    )
                    .child(
                        Probe::new(format!("{id}.progress"), Role::Text, format!("{percent}%"))
                            .element(&self.frame),
                    )
            }
        };
        shown.relative().flex_none()
    }
}

/// Lets a click on the label `id` run its command or open its menu above it.
/// If it has both, the right button opens the menu.
fn status_action(
    piece: Stateful<Div>,
    id: String,
    action: StatusAction,
    cx: &mut Context<Workbench>,
) -> Stateful<Div> {
    let piece = (piece.cursor_pointer()).hover(|style| style.bg(hover()));
    let (command, menu) = match action {
        StatusAction::Menu(menu) => (None, Some((MouseButton::Left, menu))),
        StatusAction::Command(command) => (Some(command), None),
        StatusAction::CommandOrMenu(command, menu) => {
            (Some(command), Some((MouseButton::Right, menu)))
        }
    };
    let label = id.clone();
    piece
        .when_some(command, |piece, command| {
            piece.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activated(&id);
                this.execute(&command, None, window, cx);
            }))
        })
        .when_some(menu, |piece, (button, menu)| {
            let open = cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                // The workbench would take the keyboard from the menu.
                window.prevent_default();
                cx.stop_propagation();
                this.activated(&format!("status.menu.{menu}"));
                this.toggle_label_menu(&menu, &label, window, cx);
            });
            piece.on_mouse_down(button, open)
        })
}

/// An icon in its colour, with its text after it.
fn render_part(part: StatusPart) -> Div {
    let StatusPart { icon, text, tone } = part;
    let icon = icon.and_then(icon_named).map(|icon| {
        (Icon::new(icon).size(px(14.)).flex_none()).when(tone != Tone::Normal, |icon| {
            icon.text_color(theme::tone(tone))
        })
    });
    div()
        .flex()
        .items_center()
        .gap_1()
        .min_w_0()
        .when(tone == Tone::Muted, |part| part.text_color(text_muted()))
        .children(icon)
        .children((!text.is_empty()).then(|| div().min_w_0().truncate().child(text)))
}
