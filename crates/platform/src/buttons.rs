//! The groups of toolbar buttons: which of them the profile in use shows, and
//! those that the user makes.

use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, FocusTarget, MenuContext, MenuId, ModuleId, NamePart, NameRequest, Platform,
    Setting, SettingDefinition, Settings, Shell, ToolbarGroup, ToolbarItem,
    core::{CORE_MODULE_ID, MENU_VIEW},
    profiles::free_name,
};

/// Shows or hides a group of toolbar buttons in the profile in use (View >
/// Toolbar Buttons and the menu of the toolbar). Argument: `group`, its id.
pub const COMMAND_BUTTONS: &str = "view.toolbar-buttons";
/// Makes a group of buttons, shows it in the profile in use and lets the user
/// choose its first button (View > Toolbar Buttons > New Button Group…). Asks for
/// a name without the argument `name`.
pub const COMMAND_NEW_GROUP: &str = "view.new-button-group";
/// Renames a group of the user. Arguments: `group` and `name`, which the user is
/// asked for without it.
pub const COMMAND_RENAME_GROUP: &str = "view.rename-button-group";
/// Deletes a group of the user with its buttons. Argument: `group`.
pub const COMMAND_DELETE_GROUP: &str = "view.delete-button-group";
/// Adds a button to a group of the user. Arguments: `command`, `args` and
/// `title` of the button, which the user chooses in the command palette without
/// them, and `group`. Without that it goes into the last one on the toolbar, or
/// into one for the profile in use.
pub const COMMAND_ADD_BUTTON: &str = "view.add-button";
/// Takes a button out of a group of the user. Its arguments are a
/// [`ButtonPlace`].
pub const COMMAND_REMOVE_BUTTON: &str = "view.remove-button";

/// The setting that holds the groups that the user made.
const GROUPS_SETTING: &str = "workbench.toolbar-groups";
/// What the ids of these groups start with, which no contributed one has.
const OWN: &str = "own.";

/// A button that the user put on the toolbar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct OwnButton {
    command: CommandId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    args: Option<Value>,
    title: String,
    /// The name of an icon, as in [`ToolbarItem::icon`]. Without one the button
    /// has that of another button for the same command, if there is any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
}

/// A group that the user made, as the settings file keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct OwnGroup {
    /// Names the group in profiles, also after it is renamed.
    id: String,
    /// What the user called it.
    name: String,
    #[serde(default)]
    buttons: Vec<OwnButton>,
}

impl OwnGroup {
    /// The group as the toolbar shows it.
    fn shown(&self) -> ToolbarGroup {
        ToolbarGroup {
            id: self.id.clone(),
            title: self.name.clone(),
            order: i32::MAX,
            shown: false,
            own: true,
        }
    }
}

/// The place of a button in a group of the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonPlace {
    /// The id of the group.
    pub group: String,
    /// The position in the group. Any number after the last one is its end.
    pub button: usize,
}

/// The groups that the user made, kept in the settings file.
struct OwnButtons {
    setting: Setting<Vec<OwnGroup>>,
    settings: Rc<Settings>,
}

impl OwnButtons {
    /// Every group: the contributed ones, then those of the user in the order in
    /// which they were made.
    fn all(&self, shell: &Shell) -> Vec<ToolbarGroup> {
        let own = self.setting.get();
        (shell.button_groups().iter().cloned())
            .chain(own.iter().map(OwnGroup::shown))
            .collect()
    }

    /// The group of the user that `args` name.
    fn named(&self, args: Option<&Value>) -> Result<OwnGroup, String> {
        let id = args.and_then(|args| args["group"].as_str());
        (self.setting.get().into_iter())
            .find(|own| Some(own.id.as_str()) == id)
            .ok_or_else(|| "This is not a group of your own".to_owned())
    }

    /// The button of the user at the place that `args` name, with its group.
    fn button(&self, args: Option<&Value>) -> Result<(OwnGroup, usize), String> {
        let group = self.named(args)?;
        (args.and_then(|args| args["button"].as_u64()))
            .and_then(|button| usize::try_from(button).ok())
            .filter(|button| *button < group.buttons.len())
            .map(|button| (group, button))
            .ok_or_else(|| "This is not a button of your own".to_owned())
    }

    /// Changes the groups in the settings file with `change`.
    fn change(
        &self,
        shell: &mut Shell,
        change: impl FnOnce(&mut Vec<OwnGroup>),
    ) -> Result<(), CommandError> {
        let mut groups = self.setting.get();
        change(&mut groups);
        (self.settings.set_user(GROUPS_SETTING, &groups, shell)).map_err(CommandError::failed)
    }

    /// Changes the group `id` in the settings file with `change`.
    fn change_group(
        &self,
        id: &str,
        shell: &mut Shell,
        change: impl FnOnce(&mut OwnGroup),
    ) -> Result<(), CommandError> {
        self.change(shell, |groups| {
            if let Some(group) = groups.iter_mut().find(|own| own.id == id) {
                change(group);
            }
        })
    }

    /// The trimmed `name`, unless another group than `renamed` has it.
    fn free_name(
        &self,
        name: &str,
        renamed: Option<&str>,
        shell: &Shell,
    ) -> Result<String, CommandError> {
        let others = (self.all(shell).into_iter())
            .filter(|group| Some(group.id.as_str()) != renamed)
            .map(|group| group.title);
        free_name("group of buttons", name, others)
    }

    /// Adds an empty group and shows it in the profile in use.
    fn add_group(&self, name: String, shell: &mut Shell) -> Result<OwnGroup, CommandError> {
        let groups = self.setting.get();
        let group = OwnGroup {
            id: (1..=groups.len() + 1)
                .map(|number| format!("{OWN}{number}"))
                .find(|id| groups.iter().all(|own| own.id != *id))
                .expect("one number more than groups"),
            name,
            buttons: Vec::new(),
        };
        self.change(shell, |groups| groups.push(group.clone()))?;
        shell.show_buttons(&group.shown(), true);
        Ok(group)
    }

    /// The group that takes a button for which none was named: the last one on
    /// the toolbar, or else one called after the profile in use.
    fn default_group(&self, shell: &mut Shell) -> Result<OwnGroup, CommandError> {
        let mut groups = self.setting.get();
        if let Some(last) = (groups.iter()).rposition(|own| shell.shows_buttons(&own.shown())) {
            return Ok(groups.swap_remove(last));
        }
        let name = format!("{} Buttons", shell.profile_title());
        match groups.into_iter().find(|own| own.name == name) {
            Some(hidden) => {
                shell.show_buttons(&hidden.shown(), true);
                Ok(hidden)
            }
            None => self.add_group(name, shell),
        }
    }

    fn toggle(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let name = cx.string_arg("group")?;
        let group = (self.all(cx.shell).into_iter())
            .find(|group| group.id == name)
            .ok_or_else(|| CommandError::InvalidArguments(format!("no buttons `{name}`")))?;
        let shown = !cx.shell.shows_buttons(&group);
        cx.shell.show_buttons(&group, shown);
        Ok(())
    }

    fn create(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if cx.args.is_none_or(|args| args["name"].is_null()) {
            ask(cx.shell, COMMAND_NEW_GROUP, "New Button Group", None);
            return Ok(());
        }
        let name = self.free_name(cx.string_arg("name")?, None, cx.shell)?;
        let group = self.add_group(name, cx.shell)?;
        choose_button(cx.shell, json!({ "group": group.id }));
        Ok(())
    }

    fn rename(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let group = self.named(cx.args).map_err(CommandError::failed)?;
        if cx.args.is_some_and(|args| args["name"].is_null()) {
            let title = "Rename Button Group";
            ask(cx.shell, COMMAND_RENAME_GROUP, title, Some(&group));
            return Ok(());
        }
        let name = self.free_name(cx.string_arg("name")?, Some(&group.id), cx.shell)?;
        self.change_group(&group.id, cx.shell, |group| group.name = name)
    }

    fn delete(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let group = self.named(cx.args).map_err(CommandError::failed)?;
        self.change(cx.shell, |groups| groups.retain(|own| own.id != group.id))?;
        cx.shell.forget_buttons(&group.id);
        let status = format!("Deleted the group of buttons {}", group.name);
        cx.shell.set_status(status);
        Ok(())
    }

    fn add(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let args = cx.args.cloned().unwrap_or_else(|| json!({}));
        if args["command"].is_null() {
            choose_button(cx.shell, args);
            return Ok(());
        }
        let group = match self.named(Some(&args)) {
            Ok(group) => group,
            Err(_) => self.default_group(cx.shell)?,
        };
        let button = OwnButton::deserialize(args)
            .map_err(|error| CommandError::InvalidArguments(error.to_string()))?;
        let (title, name) = (button.title.clone(), &group.name);
        let same = |own: &OwnButton| own.command == button.command && own.args == button.args;
        if group.buttons.iter().any(same) {
            let reason = format!("{name} has a button {title} already");
            return Err(CommandError::failed(reason));
        }
        self.change_group(&group.id, cx.shell, |group| group.buttons.push(button))?;
        cx.shell.set_status(format!("Added {title} to {name}"));
        Ok(())
    }

    fn remove(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (group, button) = self.button(cx.args).map_err(CommandError::failed)?;
        self.change_group(&group.id, cx.shell, |group| {
            group.buttons.remove(button);
        })
    }

    /// Puts the button at `from` into the place `to`.
    fn relocate(
        &self,
        from: &ButtonPlace,
        to: &ButtonPlace,
        shell: &mut Shell,
    ) -> Result<(), CommandError> {
        self.change(shell, |groups| {
            let position = |id: &str| groups.iter().position(|own| own.id == id);
            let (Some(source), Some(target)) = (position(&from.group), position(&to.group)) else {
                return;
            };
            if from.button < groups[source].buttons.len() {
                let button = groups[source].buttons.remove(from.button);
                let buttons = &mut groups[target].buttons;
                buttons.insert(to.button.min(buttons.len()), button);
            }
        })
    }

    /// A choice for each group of the user.
    fn choices(&self) -> Vec<Choice> {
        let choice = |own: OwnGroup| Choice {
            args: json!({ "group": own.id }),
            id: own.id,
            label: own.name,
            selected: false,
            unavailable: None,
        };
        self.setting.get().into_iter().map(choice).collect()
    }

    /// A choice for each button of the user.
    fn button_choices(&self) -> Vec<Choice> {
        let choices = |own: OwnGroup| {
            let choice = move |(button, it): (usize, OwnButton)| Choice {
                id: format!("{}.{button}", own.id),
                label: format!("{} in {}", it.title, own.name),
                args: json!({ "group": own.id, "button": button }),
                selected: false,
                unavailable: None,
            };
            own.buttons.into_iter().enumerate().map(choice)
        };
        self.setting.get().into_iter().flat_map(choices).collect()
    }
}

impl Platform {
    /// The toolbar of the profile in use: the buttons that belong to no group,
    /// then every group that it shows with its buttons. The user's buttons for
    /// commands that no module offers now are left out. The `order` of the others
    /// is their position in the group.
    pub fn toolbar(&self) -> Vec<(Option<ToolbarGroup>, Vec<ToolbarItem>)> {
        let items = self.contributions().toolbar();
        let contributed = |group: Option<&str>| -> Vec<ToolbarItem> {
            (items.iter().filter(|item| item.group.as_deref() == group))
                .map(|item| (*item).clone())
                .collect()
        };
        let own = self.own_buttons();
        let groups = (own.all(self.shell()).into_iter())
            .filter(|group| self.shell().shows_buttons(group))
            .map(|group| {
                let items = if group.own {
                    self.own_items(own.setting.get(), &group.id)
                } else {
                    contributed(Some(&group.id))
                };
                (Some(group), items)
            });
        std::iter::once((None, contributed(None)))
            .chain(groups)
            .collect()
    }

    /// Puts the button of the user at `from` into the place `to`, before the one
    /// that is there.
    pub fn move_button(&mut self, from: &ButtonPlace, to: &ButtonPlace) {
        let own = self.own_buttons();
        if let Err(error) = own.relocate(from, to, self.shell_mut()) {
            self.shell_mut().report_failure(error.to_string());
        }
    }

    fn own_buttons(&self) -> Rc<OwnButtons> {
        (self.services().get::<OwnButtons>()).expect("the core module provides it")
    }

    /// The buttons of the group `id` whose commands are registered.
    fn own_items(&self, groups: Vec<OwnGroup>, id: &str) -> Vec<ToolbarItem> {
        let buttons = (groups.into_iter())
            .find(|own| own.id == id)
            .map_or_else(Vec::new, |own| own.buttons);
        (buttons.into_iter().zip(0..))
            .filter(|(button, _)| self.contributions().command(&button.command).is_some())
            .map(|(button, order)| ToolbarItem {
                id: format!("{id}.{order}"),
                icon: button.icon.clone().or_else(|| self.known_icon(&button)),
                title: button.title,
                command: button.command,
                args: button.args,
                order,
                group: Some(id.to_owned()),
                owner: ModuleId::literal(CORE_MODULE_ID),
            })
            .collect()
    }

    /// The icon that a contributed button has for what `button` does.
    fn known_icon(&self, button: &OwnButton) -> Option<String> {
        let does = |command: &CommandId, args: &Option<Value>| {
            *command == button.command && *args == button.args
        };
        let contributions = self.contributions();
        (contributions.toolbar().into_iter())
            .find(|item| does(&item.command, &item.args))
            .and_then(|item| item.icon.clone())
            .or_else(|| {
                (contributions.all_view_actions())
                    .find(|action| does(&action.command, &action.args))
                    .map(|action| action.icon.clone())
            })
    }
}

/// Lets the user choose the command of a new button. It comes back to the
/// command that adds one, together with `args`.
fn choose_button(shell: &mut Shell, args: Value) {
    let add = CommandId::literal(COMMAND_ADD_BUTTON);
    shell.request_focus(FocusTarget::CommandFor(add, args));
}

/// Asks for the name of a new group, or of `renamed`, that `command` takes.
fn ask(shell: &mut Shell, command: &'static str, title: &str, renamed: Option<&OwnGroup>) {
    let mut args = Map::new();
    if let Some(group) = renamed {
        args.insert("group".to_owned(), group.id.clone().into());
    }
    shell.ask_name(NameRequest {
        kind: "button-group",
        title: title.to_owned(),
        detail: "The profile in use shows the group. You can show it in others, too.".to_owned(),
        confirm: if renamed.is_some() {
            "Rename"
        } else {
            "Create"
        },
        name: renamed.map(|group| group.name.clone()).unwrap_or_default(),
        selected: NamePart::All,
        problem: None,
        is_secret: false,
        cancel: None,
        command: CommandId::literal(command),
        args,
    });
}

/// Refuses groups that cannot be told apart.
fn check(groups: &[OwnGroup]) -> Result<(), String> {
    for (index, group) in groups.iter().enumerate() {
        let id = &group.id;
        if !id.starts_with(OWN) {
            return Err(format!("the id `{id}` does not start with `{OWN}`"));
        }
        if groups[..index].iter().any(|before| before.id == *id) {
            return Err(format!("two groups have the id `{id}`"));
        }
    }
    Ok(())
}

/// Registers the setting that holds the user's groups, and the commands that
/// change them and choose which ones are shown.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let setting = cx.setting(
        SettingDefinition::new(
            GROUPS_SETTING,
            Vec::new(),
            "Your own groups of toolbar buttons, which New Button Group makes.",
        )
        .user_only()
        .check(|groups| check(groups)),
    )?;
    let own = Rc::new(OwnButtons {
        setting,
        settings: cx.require_service::<Settings>()?,
    });
    cx.provide(Rc::clone(&own))?;

    let toggle = CommandId::literal(COMMAND_BUTTONS);
    let (shown, listed) = (Rc::clone(&own), Rc::clone(&own));
    cx.register_command(
        CommandDefinition::new(toggle.clone(), "Toolbar Buttons", move |cx| {
            shown.toggle(cx)
        })
        .requires_arguments()
        .choices(move |shell, _| {
            (listed.all(shell).into_iter())
                .map(|group| Choice {
                    args: json!({ "group": group.id }),
                    selected: shell.shows_buttons(&group),
                    id: group.id,
                    label: group.title,
                    unavailable: None,
                })
                .collect()
        })
        .choices_changed_by(CommandId::literal(COMMAND_NEW_GROUP))
        .choices_changed_by(CommandId::literal(COMMAND_ADD_BUTTON)),
    )?;
    cx.command_keywords(&toggle, &["palette", "icons", "show", "hide"])?;

    let new = CommandId::literal(COMMAND_NEW_GROUP);
    let made = Rc::clone(&own);
    cx.command(new.clone(), "New Button Group…", move |cx| {
        made.create(cx)
    })?;
    let add = CommandId::literal(COMMAND_ADD_BUTTON);
    let grown = Rc::clone(&own);
    cx.command(add.clone(), "Add Toolbar Button…", move |cx| {
        grown.add(cx)
    })?;
    for command in [&new, &add] {
        cx.command_keywords(command, &["toolbar", "palette", "icons", "custom"])?;
    }

    let rename = CommandId::literal(COMMAND_RENAME_GROUP);
    let (renamed, asked, listed) = (Rc::clone(&own), Rc::clone(&own), Rc::clone(&own));
    cx.register_command(
        CommandDefinition::new(rename.clone(), "Rename Button Group", move |cx| {
            renamed.rename(cx)
        })
        .requires_arguments()
        .choices(move |_, _| listed.choices())
        .available_when(move |_, _, args| asked.named(args).map(drop))
        .hide_when_unavailable(),
    )?;
    let delete = CommandId::literal(COMMAND_DELETE_GROUP);
    let (deleted, asked, listed) = (Rc::clone(&own), Rc::clone(&own), Rc::clone(&own));
    cx.register_command(
        CommandDefinition::new(delete.clone(), "Delete Button Group", move |cx| {
            deleted.delete(cx)
        })
        .requires_arguments()
        .choices(move |_, _| listed.choices())
        .available_when(move |_, _, args| asked.named(args).map(drop))
        .hide_when_unavailable(),
    )?;
    let remove = CommandId::literal(COMMAND_REMOVE_BUTTON);
    let (removed, asked, listed) = (Rc::clone(&own), Rc::clone(&own), own);
    cx.register_command(
        CommandDefinition::new(remove.clone(), "Remove Toolbar Button", move |cx| {
            removed.remove(cx)
        })
        .requires_arguments()
        .choices(move |_, _| listed.button_choices())
        .available_when(move |_, _, args| asked.button(args).map(drop))
        .hide_when_unavailable(),
    )?;

    let menu = MenuId::literal(MENU_VIEW);
    let title = "Toolbar Buttons";
    cx.menu_item(menu, "toolbar-buttons", title, toggle.clone(), None, 202)?;

    // The front end adds the group or the button that was pointed at, which the
    // empty arguments leave open.
    let toolbar = || MenuContext::Toolbar;
    let pointed = || Some(json!({}));
    cx.context_menu_item(toolbar(), "buttons", "Buttons", toggle, None, 0)?;
    cx.context_menu_item(toolbar(), "add", "Add Button…", add, pointed(), 100)?;
    cx.context_menu_item(toolbar(), "remove", "Remove Button", remove, pointed(), 101)?;
    let title = "New Button Group…";
    cx.context_menu_item(toolbar(), "new-group", title, new, None, 200)?;
    let title = "Rename Button Group…";
    cx.context_menu_item(toolbar(), "rename-group", title, rename, pointed(), 201)?;
    let title = "Delete Button Group";
    cx.context_menu_item(toolbar(), "delete-group", title, delete, pointed(), 202)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_that_cannot_be_told_apart_are_refused() {
        let group = |id: &str| OwnGroup {
            id: id.to_owned(),
            name: "Mine".to_owned(),
            buttons: Vec::new(),
        };
        assert_eq!(check(&[group("own.1"), group("own.2")]), Ok(()));
        assert!(check(&[group("own.1"), group("own.1")]).is_err());
        assert!(check(&[group("git")]).is_err());
    }
}
