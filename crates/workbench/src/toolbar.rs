//! How toolbar buttons look: icons with tooltips, text below icons, or text
//! only. View > Toolbar chooses; the choice is kept with the session.

use std::{cell::Cell, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandDefinition, CommandError, CommandId, MenuId,
    core::MENU_VIEW,
};
use serde_json::{Value, json};

/// Chooses how toolbar buttons look (View > Toolbar). Argument: `style`, one
/// of `icons`, `text-below-icons` or `text`.
pub const COMMAND_TOOLBAR: &str = "workbench.toolbar";

/// How toolbar buttons look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolbarStyle {
    /// Icons, with the title in a tooltip. A button without an icon shows its
    /// title.
    #[default]
    Icons,
    /// Each icon above its title.
    TextBelowIcons,
    /// Titles without icons.
    Text,
}

impl ToolbarStyle {
    const ALL: [Self; 3] = [Self::Icons, Self::TextBelowIcons, Self::Text];

    /// The name the command takes and the session keeps.
    fn id(self) -> &'static str {
        match self {
            Self::Icons => "icons",
            Self::TextBelowIcons => "text-below-icons",
            Self::Text => "text",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Icons => "Icons",
            Self::TextBelowIcons => "Text Below Icons",
            Self::Text => "Text Only",
        }
    }

    fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|style| style.id() == id)
    }
}

/// The toolbar style in effect, shared by the command that changes it, the
/// session that keeps it and the workbench that draws it.
#[derive(Default)]
pub struct ToolbarChoice(Cell<ToolbarStyle>);

impl ToolbarChoice {
    /// The style the toolbar is drawn in now.
    pub fn get(&self) -> ToolbarStyle {
        self.0.get()
    }

    /// What the session keeps.
    pub(crate) fn save(&self) -> Value {
        self.get().id().into()
    }

    /// Takes over what [`Self::save`] returned. An unknown style keeps the
    /// default.
    pub(crate) fn restore(&self, saved: &Value) {
        if let Some(style) = saved.as_str().and_then(ToolbarStyle::parse) {
            self.0.set(style);
        }
    }
}

/// Registers View > Toolbar and provides its choice to the workbench as a
/// [`ToolbarChoice`] service.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
) -> Result<Rc<ToolbarChoice>, ActivationError> {
    let choice = Rc::new(ToolbarChoice::default());
    let command = CommandId::literal(COMMAND_TOOLBAR);
    let chosen = Rc::clone(&choice);
    let listed = Rc::clone(&choice);
    cx.register_command(
        CommandDefinition::new(command.clone(), "Toolbar", move |cx| {
            let name = cx.string_arg("style")?;
            let style = ToolbarStyle::parse(name).ok_or_else(|| {
                CommandError::InvalidArguments(format!("`{name}` is not a toolbar style"))
            })?;
            chosen.0.set(style);
            cx.shell.trace_mut().record("toolbar.style", style.id());
            cx.shell.set_status(format!("Toolbar: {}", style.label()));
            Ok(())
        })
        .requires_arguments()
        .choices(move |_, _| {
            (ToolbarStyle::ALL.into_iter())
                .map(|style| Choice {
                    id: style.id().to_owned(),
                    label: style.label().to_owned(),
                    args: json!({ "style": style.id() }),
                    selected: listed.get() == style,
                    unavailable: None,
                })
                .collect()
        })
        .choices_in_submenu(),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_VIEW),
        "toolbar",
        "Toolbar",
        command,
        None,
        116,
    )?;
    cx.provide(Rc::clone(&choice))?;
    Ok(choice)
}
