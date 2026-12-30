//! How source text looks and where typing goes: the size of the letters, long
//! lines, marks for spaces and indentation, folded code, several carets, and
//! scrolling by a line.
//!
//! The size, the wrapping and the marks are settings, so they hold for every
//! file and after a restart. The front end folds code and adds carets in the
//! editor of the active source.

use std::rc::Rc;

use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, FoldCommand, LineCommand, MenuId, NewCaret, Settings, core::MENU_VIEW,
};
use serde_json::{Value, json};

use crate::{
    MENU_EDIT,
    window::{
        commands,
        settings::{EditorSettings, FONT_SIZE, FONT_SIZES},
    },
};

/// Changes how source text looks. Its argument `change` is the id of one of its
/// choices.
pub const COMMAND_TEXT: &str = "editor.text";
/// Folds code in the active source, or shows it again. Its argument `change` is
/// the id of one of its choices.
pub const COMMAND_FOLDS: &str = "editor.folds";
/// Adds carets in the active source. Its argument `change` is the id of one of
/// its choices.
pub const COMMAND_CARETS: &str = "editor.carets";
/// Scrolls the active source, or the text that has the keyboard, up by a line.
pub const COMMAND_SCROLL_UP: &str = "editor.scroll-line-up";
/// Scrolls the active source, or the text that has the keyboard, down by a line.
pub const COMMAND_SCROLL_DOWN: &str = "editor.scroll-line-down";

/// An item of a list that a command offers: its id, title and shortcut, and what
/// it stands for.
type Item<T> = (&'static str, &'static str, &'static str, T);

/// What can be changed about the look of source text.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// Makes the letters larger by so many pixels.
    Size(i32),
    NormalSize,
    SoftWrap,
    Whitespace,
    IndentGuides,
    Breadcrumbs,
}

const LOOKS: [Item<Look>; 7] = [
    ("zoom-in", "Zoom In", "ctrl-alt-=", Look::Size(1)),
    ("zoom-out", "Zoom Out", "ctrl-alt--", Look::Size(-1)),
    ("reset-zoom", "Reset Zoom", "ctrl-alt-0", Look::NormalSize),
    ("soft-wrap", "Soft Wrap", "alt-z", Look::SoftWrap),
    ("whitespace", "Whitespace", "", Look::Whitespace),
    ("indent-guides", "Indent Guides", "", Look::IndentGuides),
    ("breadcrumbs", "Breadcrumbs", "", Look::Breadcrumbs),
];

// The last two are Ctrl+Shift with the keys of the first two.
const FOLDS: [Item<FoldCommand>; 4] = [
    ("fold", "Fold", "ctrl--", FoldCommand::Fold),
    ("unfold", "Unfold", "ctrl-=", FoldCommand::Unfold),
    ("fold-all", "Fold All", "ctrl-_", FoldCommand::FoldAll),
    ("unfold-all", "Unfold All", "ctrl-+", FoldCommand::UnfoldAll),
];

// The first two are Alt+Shift with the keys for brackets.
const CARETS: [Item<NewCaret>; 4] = [
    ("above", "Above", "alt-{", NewCaret::Above),
    ("below", "Below", "alt-}", NewCaret::Below),
    ("next", "Next Occurrence", "ctrl-d", NewCaret::NextMatch),
    (
        "all",
        "All Occurrences",
        "ctrl-shift-l",
        NewCaret::AllMatches,
    ),
];

fn arguments(id: &str) -> Value {
    json!({ "change": id })
}

/// The item of `items` that the arguments of a command name.
fn chosen<T: Copy>(items: &[Item<T>], cx: &CommandContext<'_>) -> Result<T, CommandError> {
    let id = (cx.args.and_then(|args| args.get("change"))).and_then(Value::as_str);
    (items.iter())
        .find(|item| Some(item.0) == id)
        .map(|item| item.3)
        .ok_or_else(|| CommandError::InvalidArguments("unknown change".into()))
}

fn choices<T: Copy>(items: &[Item<T>], is_on: impl Fn(T) -> bool) -> Vec<Choice> {
    (items.iter())
        .map(|(id, title, _, item)| Choice {
            id: (*id).into(),
            label: (*title).into(),
            args: arguments(id),
            selected: is_on(*item),
            unavailable: None,
        })
        .collect()
}

/// Registers `definition` as `command` with the shortcuts of `items`, and adds it
/// to `menu`.
fn register<T>(
    cx: &mut ActivationContext<'_>,
    definition: CommandDefinition,
    command: &'static str,
    items: &[Item<T>],
    (menu, title, order): (&'static str, &str, i32),
    words: &'static [&'static str],
) -> Result<(), ActivationError> {
    let command = CommandId::literal(command);
    cx.register_command(definition.requires_arguments())?;
    cx.command_keywords(&command, words)?;
    let id = command.as_str().trim_start_matches("editor.");
    cx.menu_item(
        MenuId::literal(menu),
        id,
        title,
        command.clone(),
        None,
        order,
    )?;
    for (id, _, key, _) in items.iter().filter(|item| !item.2.is_empty()) {
        cx.key_binding(key, command.clone(), Some(arguments(id)))?;
    }
    Ok(())
}

/// Registers the commands of this module and adds them to the View and Edit
/// menus.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    settings: &Rc<EditorSettings>,
) -> Result<(), ActivationError> {
    let files = cx.require_service::<Settings>()?;
    let (changed, shown) = (Rc::clone(settings), Rc::clone(settings));
    let look = CommandDefinition::new(CommandId::literal(COMMAND_TEXT), "Source Text", move |cx| {
        change_look(chosen(&LOOKS, cx)?, &changed, &files, cx)
    })
    .choices(move |_, _| {
        choices(&LOOKS, |look| match look {
            Look::Size(_) | Look::NormalSize => false,
            Look::SoftWrap => shown.soft_wrap.get(),
            Look::Whitespace => shown.whitespace.get(),
            Look::IndentGuides => shown.indent_guides.get(),
            Look::Breadcrumbs => shown.breadcrumbs.get(),
        })
    });
    let words = &["font", "larger", "smaller", "wrap", "invisible", "path"];
    register(
        cx,
        look,
        COMMAND_TEXT,
        &LOOKS,
        (MENU_VIEW, "Source Text", 300),
        words,
    )?;

    let folds = CommandDefinition::new(CommandId::literal(COMMAND_FOLDS), "Code Folds", |cx| {
        let command = LineCommand::Fold(chosen(&FOLDS, cx)?);
        commands::run_line_command(cx, |shell| commands::in_source(shell).map(|()| command))
    })
    .available_when(|shell, _, _| commands::in_source(shell))
    .choices(|_, _| choices(&FOLDS, |_| false));
    let words = &["collapse", "expand"];
    let item = (MENU_VIEW, "Code Folds", 301);
    register(cx, folds, COMMAND_FOLDS, &FOLDS, item, words)?;

    let carets = CommandDefinition::new(CommandId::literal(COMMAND_CARETS), "Add Caret", |cx| {
        let command = LineCommand::AddCaret(chosen(&CARETS, cx)?);
        commands::run_line_command(cx, |shell| commands::in_source(shell).map(|()| command))
    })
    .available_when(|shell, _, _| commands::in_source(shell))
    .choices(|_, _| choices(&CARETS, |_| false));
    let words = &["cursor", "multiple", "select", "match"];
    let item = (MENU_EDIT, "Add Caret", 106);
    register(cx, carets, COMMAND_CARETS, &CARETS, item, words)?;

    for (id, title, key, lines) in [
        (COMMAND_SCROLL_UP, "Scroll Line Up", "ctrl-up", -1),
        (COMMAND_SCROLL_DOWN, "Scroll Line Down", "ctrl-down", 1),
    ] {
        let command = CommandId::literal(id);
        let scroll =
            move |shell: &_| commands::can_read(shell).map(|()| LineCommand::Scroll(lines));
        let definition = CommandDefinition::new(command.clone(), title, move |cx| {
            commands::run_line_command(cx, scroll)
        });
        cx.register_command(definition.available_when(|shell, _, _| commands::can_read(shell)))?;
        cx.key_binding(key, command, None)?;
    }
    Ok(())
}

/// Writes the setting that `look` stands for into the user's settings.
fn change_look(
    look: Look,
    settings: &EditorSettings,
    files: &Settings,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let switched = match look {
        Look::Size(_) | Look::NormalSize => {
            let size = match look {
                Look::Size(step) => settings.font_size.get().saturating_add_signed(step),
                _ => FONT_SIZE,
            };
            let size = size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
            (files.set_user(settings.font_size.key(), &size, cx.shell))
                .map_err(CommandError::failed)?;
            // The settings of a project can say something else.
            let size = settings.font_size.get();
            cx.shell.set_status(format!("Text size {size}"));
            return Ok(());
        }
        Look::SoftWrap => &settings.soft_wrap,
        Look::Whitespace => &settings.whitespace,
        Look::IndentGuides => &settings.indent_guides,
        Look::Breadcrumbs => &settings.breadcrumbs,
    };
    (files.set_user(switched.key(), &!switched.get(), cx.shell)).map_err(CommandError::failed)
}
