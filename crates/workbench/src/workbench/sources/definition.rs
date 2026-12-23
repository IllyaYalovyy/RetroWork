//! Connects the source editor's hit testing to the definition command.

use super::*;
use gpui::{
    Bounds, EntityInputHandler as _, Modifiers, MouseMoveEvent, Point, UnderlineStyle, point,
};

/// The shortcut shown beside the source position.
pub(super) fn hint(cx: &App) -> &'static str {
    if cx.platform_info().is_mac() {
        "Cmd+Click for definition"
    } else {
        "Ctrl+Click for definition"
    }
}

/// Reserves the unaccompanied modifier for navigation, leaving selection chords to the editor.
fn definition_modifier(modifiers: Modifiers, cx: &App) -> bool {
    modifiers == Modifiers::secondary_key(cx)
}

/// Looks up an actual glyph through the editor's input handler, which reports UTF-16.
fn text_offset(
    editor: &mut EditorState,
    at: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> Option<usize> {
    let viewport = editor.input_bounds();
    let text_left =
        viewport.left().max(editor.text_bounds()?.left()) + editor.text_origin_offset()?;
    if at.x < text_left || !viewport.contains(&at) {
        return None;
    }
    let utf16 = editor.character_index_for_point(at, window, cx)?;
    Some(editor.text().offset_utf16_to_offset(utf16))
}

/// Underlines the word under the modifier and pointer using the editor's rendered bounds.
pub(super) fn affordance(
    editor: &Entity<EditorState>,
    frame: &SharedFrame,
    prefix: &str,
) -> impl IntoElement + use<> {
    let id = format!("{prefix}.definition-link");
    let editor = editor.clone();
    let frame = frame.clone();
    canvas(
        move |_, window, cx| {
            let at = window.mouse_position();
            if !definition_modifier(window.modifiers(), cx) {
                return None;
            }
            editor.update(cx, |editor, cx| {
                let offset = text_offset(editor, at, window, cx)?;
                let word = editor.text().word_range(offset)?;
                let bounds = editor
                    .range_to_bounds(&word)?
                    .intersect(&editor.input_bounds());
                bounds.contains(&at).then_some(bounds)
            })
        },
        move |_, word: Option<Bounds<Pixels>>, window, cx| {
            if let Some(bounds) = word {
                let style = UnderlineStyle {
                    color: Some(cx.theme().primary),
                    thickness: px(1.),
                    wavy: false,
                };
                window.paint_underline(
                    point(bounds.left(), bounds.bottom() - px(2.)),
                    bounds.size.width,
                    &style,
                );
                Probe::new(&id, Role::Text, "Definition link").record(
                    &frame,
                    bounds,
                    window.content_mask().bounds,
                );
            }
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && (word.is_some() || definition_modifier(event.modifiers, cx))
                {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .size_0()
}

impl Workbench {
    /// Follows a pointer position in `input`, a view of document `id`,
    /// without moving the caret that history will record.
    pub(super) fn follow_definition(
        &mut self,
        id: DocumentId,
        input: &Entity<EditorState>,
        command: &CommandId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left
            || !definition_modifier(event.modifiers, cx)
            || self.open_menu.is_some()
            || self.context_menu.is_some()
            || self.dialog_open
            || self.path_prompt.is_some()
            || self.shutdown.is_some()
            || self.platform.shell().active_document().map(|doc| doc.id) != Some(id)
        {
            return;
        }
        let point = input.update(cx, |editor, cx| {
            let offset = text_offset(editor, event.position, window, cx)?;
            Some(text_point_at(editor.text(), offset))
        });
        let Some(point) = point else {
            return;
        };
        cx.stop_propagation();
        let args = serde_json::json!(point);
        self.activated("doc.definition-click");
        if let Some(reason) = self.platform.command_disabled_reason(command, Some(&args)) {
            self.platform.shell_mut().set_status(reason);
            cx.notify();
        } else {
            self.execute(command, Some(&args), window, cx);
        }
    }
}
