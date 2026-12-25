//! Profiles: arrangements of the workbench for one kind of work, such as
//! editing or debugging.
//!
//! A profile decides which views have a tab and where, which of them are in
//! front, the size of the docks, and which groups of toolbar buttons are shown.
//! What the user changes while a profile is in use stays with it. Modules
//! contribute profiles, and the user makes more of them from what is on screen.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, DockLayout, MenuContext, MenuId, NameRequest, Setting, SettingDefinition, Settings,
    Shell, ToolbarGroup, ViewId, ViewLocation, core::MENU_VIEW,
};

/// Puts a profile into use (View > Profile). Argument: `profile`, its name.
pub const COMMAND_PROFILE: &str = "view.profile";
/// Makes a profile from what is on screen and puts it into use (View > New
/// Profile…). Asks for a name without the argument `name`.
pub const COMMAND_NEW_PROFILE: &str = "view.new-profile";
/// Gives the user's profile in use another name. Asks for it without the
/// argument `name`.
pub const COMMAND_RENAME_PROFILE: &str = "view.rename-profile";
/// Deletes the user's profile in use.
pub const COMMAND_DELETE_PROFILE: &str = "view.delete-profile";
/// Shows or hides a group of toolbar buttons in the profile in use (View >
/// Toolbar Buttons and the menu of the toolbar). Argument: `group`, its id.
pub const COMMAND_BUTTONS: &str = "view.toolbar-buttons";

/// The setting that holds the profiles that the user made.
const PROFILES_SETTING: &str = "workbench.profiles";
/// The profile of a fresh launch.
pub const EDITING: &str = "editing";
/// How many characters the name of a profile can have.
const LONGEST_NAME: usize = 40;

/// A profile that a module contributes. It shows what the profile Editing
/// shows, and beside that what is named here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileSpec {
    /// Its name in commands and saved files: lowercase letters, digits and
    /// hyphens.
    pub id: String,
    /// What the user reads.
    pub title: String,
    /// Position among the profiles, lowest first.
    pub order: i32,
    /// The views that get a tab, and the dock of each. The first one named for
    /// a dock is in front of it.
    pub views: Vec<(ViewId, ViewLocation)>,
    /// The docks that are hidden.
    pub hidden: Vec<ViewLocation>,
    /// The groups of toolbar buttons that are shown.
    pub toolbar: Vec<String>,
    /// The profile comes into use when this command becomes possible, and the
    /// one before returns when it no longer is.
    pub during: Option<CommandId>,
    /// The views that keep their tab in the profile that returns.
    pub kept: Vec<ViewId>,
}

impl ProfileSpec {
    /// A profile that shows what Editing shows.
    pub fn new(id: &str, title: &str, order: i32) -> Self {
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            order,
            views: Vec::new(),
            hidden: Vec::new(),
            toolbar: Vec::new(),
            during: None,
            kept: Vec::new(),
        }
    }

    /// Adds `view` to those that get a tab, in `dock`.
    pub fn view(mut self, view: ViewId, dock: ViewLocation) -> Self {
        self.views.push((view, dock));
        self
    }

    /// Hides `dock`, which leaves the documents more room.
    pub fn hide(mut self, dock: ViewLocation) -> Self {
        self.hidden.push(dock);
        self
    }

    /// Shows the group of toolbar buttons with this id.
    pub fn buttons(mut self, group: &str) -> Self {
        self.toolbar.push(group.to_owned());
        self
    }

    /// Puts the profile into use while `command` is possible.
    pub fn during(mut self, command: CommandId) -> Self {
        self.during = Some(command);
        self
    }

    /// Leaves the tab of `view` in the profile that returns.
    pub fn keep(mut self, view: ViewId) -> Self {
        self.kept.push(view);
        self
    }
}

/// What a profile decides.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Arrangement {
    /// The docks with their views.
    pub layout: DockLayout,
    /// The view in front of each dock.
    pub front: BTreeMap<ViewLocation, ViewId>,
    /// The groups of toolbar buttons that are shown or hidden against their
    /// default, by id.
    pub toolbar: BTreeMap<String, bool>,
}

impl Arrangement {
    /// Reads what an arrangement was serialized as. The error says why it cannot
    /// be used.
    pub fn restore(saved: &Value) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Saved {
            layout: Value,
            #[serde(default)]
            front: BTreeMap<ViewLocation, ViewId>,
            #[serde(default)]
            toolbar: BTreeMap<String, bool>,
        }
        let saved = Saved::deserialize(saved).map_err(|error| error.to_string())?;
        Ok(Self {
            layout: DockLayout::restore(&saved.layout)?,
            front: saved.front,
            toolbar: saved.toolbar,
        })
    }
}

/// A profile that the user made, as the settings file keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct OwnProfile {
    /// What the user called it, which also identifies it.
    name: String,
    /// What Reset Layout goes back to: an [`Arrangement`].
    arrangement: Value,
}

/// The profiles of a session: the one in use and how the others were left.
#[derive(Debug)]
pub(crate) struct Profiles {
    /// The contributed ones, in display order.
    specs: Vec<ProfileSpec>,
    /// The groups of toolbar buttons that modules contributed, in display order.
    groups: Vec<ToolbarGroup>,
    /// The name of the one in use.
    current: String,
    /// The toolbar of the one in use, as in [`Arrangement::toolbar`].
    toolbar: BTreeMap<String, bool>,
    /// The one that returns when the work ends that the current one is for.
    returning: Option<String>,
    /// How the profiles that are not in use were left.
    left: BTreeMap<String, Arrangement>,
    /// The contributed ones whose work goes on.
    running: BTreeSet<String>,
}

impl Default for Profiles {
    fn default() -> Self {
        Self {
            specs: Vec::new(),
            groups: Vec::new(),
            current: EDITING.to_owned(),
            toolbar: BTreeMap::new(),
            returning: None,
            left: BTreeMap::new(),
            running: BTreeSet::new(),
        }
    }
}

/// How a session keeps its profiles. What the one in use has on screen is kept
/// as the layout and the front views of the session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedProfiles {
    /// The name of the one in use.
    pub current: String,
    /// The toolbar of the one in use, as in [`Arrangement::toolbar`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub toolbar: BTreeMap<String, bool>,
    /// An [`Arrangement`] for each of the others that was in use before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub left: BTreeMap<String, Value>,
}

impl Shell {
    /// The name of the profile in use: the id of a contributed one, or what the
    /// user called it.
    pub fn profile(&self) -> &str {
        &self.profiles.current
    }

    /// Takes the profiles and the groups of toolbar buttons that modules
    /// contributed.
    pub(crate) fn offer_profiles(
        &mut self,
        mut specs: Vec<ProfileSpec>,
        mut groups: Vec<ToolbarGroup>,
    ) {
        specs.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
        groups.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
        self.profiles.specs = specs;
        self.profiles.groups = groups;
    }

    /// The groups of toolbar buttons that the profile in use shows, in display
    /// order.
    pub fn shown_buttons(&self) -> impl Iterator<Item = &ToolbarGroup> {
        (self.profiles.groups.iter()).filter(|group| self.shows_buttons(group))
    }

    /// The contributed profiles that are in use while a command is possible, by
    /// id, with that command.
    pub(crate) fn work_profiles(&self) -> Vec<(String, CommandId)> {
        (self.profiles.specs.iter())
            .filter_map(|spec| Some((spec.id.clone(), spec.during.clone()?)))
            .collect()
    }

    /// Whether the profile in use shows the toolbar buttons of `group`.
    fn shows_buttons(&self, group: &ToolbarGroup) -> bool {
        (self.profiles.toolbar.get(&group.id).copied()).unwrap_or(group.shown)
    }

    /// Shows or hides the toolbar buttons of `group` in the profile in use.
    fn show_buttons(&mut self, group: &ToolbarGroup, shown: bool) {
        if shown == group.shown {
            self.profiles.toolbar.remove(&group.id);
        } else {
            self.profiles.toolbar.insert(group.id.clone(), shown);
        }
    }

    /// What is on screen now.
    pub(crate) fn arrangement(&self) -> Arrangement {
        let front = ViewLocation::DOCKS.into_iter();
        Arrangement {
            layout: self.layout().clone(),
            front: front
                .filter_map(|dock| Some((dock, self.active_view(dock)?.clone())))
                .collect(),
            toolbar: self.profiles.toolbar.clone(),
        }
    }

    /// Puts `arrangement` on screen. A dock whose front view is gone has its
    /// first tab in front.
    pub(crate) fn arrange(&mut self, arrangement: Arrangement) {
        self.set_layout(arrangement.layout);
        self.profiles.toolbar = arrangement.toolbar;
        for dock in ViewLocation::DOCKS {
            let tabs = self.docked_views(dock);
            let front = arrangement.front.get(&dock);
            let front = (tabs.iter().find(|view| Some(&view.id) == front)).or(tabs.first());
            if let Some(view) = front.map(|view| view.id.clone()) {
                self.set_active_view(dock, view);
            }
        }
    }

    /// What the contributed profile `name` makes of `arrangement`.
    fn contributed(&self, name: &str, mut arrangement: Arrangement) -> Option<Arrangement> {
        let spec = self.profiles.specs.iter().find(|spec| spec.id == name)?;
        let buttons = spec.toolbar.iter().map(|group| (group.clone(), true));
        arrangement.toolbar.extend(buttons);
        for dock in &spec.hidden {
            arrangement.layout.set_visible(*dock, false);
        }
        let mut front = BTreeMap::new();
        for (view, dock) in &spec.views {
            // The module of the view may not be loaded.
            if let Some(view) = self.dockable_view(view) {
                arrangement.layout.open(view, *dock);
                front.entry(*dock).or_insert_with(|| view.id.clone());
            }
        }
        arrangement.front.extend(front);
        Some(arrangement)
    }

    /// Puts the profile `name` into use as it was left, or else as `first`
    /// makes it. Records `profile.used`.
    fn use_profile(&mut self, name: &str, first: impl FnOnce(&Self) -> Arrangement) {
        if self.profile() == name {
            return;
        }
        let now = self.arrangement();
        let next = (self.profiles.left.remove(name)).unwrap_or_else(|| first(self));
        let before = std::mem::replace(&mut self.profiles.current, name.to_owned());
        self.profiles.left.insert(before, now);
        self.trace_mut().record("profile.used", name);
        self.arrange(next);
    }

    /// Puts the contributed profile `name` into use. At first it is what the
    /// user made of Editing, with what the profile adds to that.
    fn use_contributed(&mut self, name: &str) {
        self.use_profile(name, |shell| {
            let editing = if shell.profile() == EDITING {
                shell.arrangement()
            } else {
                (shell.profiles.left.get(EDITING).cloned()).unwrap_or_default()
            };
            shell.contributed(name, editing).unwrap_or_default()
        });
    }

    /// Tells whether the work that the contributed profile `name` is for goes
    /// on. It comes into use when the work begins, and gives way to the one
    /// before when it ends, unless the user chose another one meanwhile.
    pub(crate) fn work_goes_on(&mut self, name: &str, goes_on: bool) {
        if goes_on == self.profiles.running.contains(name) {
            return;
        }
        if goes_on {
            self.profiles.running.insert(name.to_owned());
            let before = self.profile().to_owned();
            if before != name {
                self.use_contributed(name);
                self.profiles.returning = Some(before);
            }
            return;
        }
        self.profiles.running.remove(name);
        if self.profile() != name {
            return;
        }
        if let Some(before) = self.profiles.returning.take() {
            let kept = (self.profiles.specs.iter())
                .find(|spec| spec.id == name)
                .map_or_else(Vec::new, |spec| spec.kept.clone());
            let kept: Vec<_> = (kept.into_iter())
                .filter(|view| self.has_view_tab(view))
                .collect();
            self.use_profile(&before, |_| Arrangement::default());
            for view in kept {
                self.open_view_tab(&view);
            }
        }
    }

    /// What the session keeps: what is on screen, and the profiles. A profile
    /// that is in use only for some work, which ends with the application, gives
    /// way to the one before.
    pub(crate) fn kept_profiles(&self) -> (Arrangement, SavedProfiles) {
        let mut left = self.profiles.left.clone();
        let (mut current, mut shown) = (self.profile().to_owned(), self.arrangement());
        if let Some(before) = &self.profiles.returning
            && let Some(arrangement) = left.remove(before)
        {
            left.insert(current, std::mem::replace(&mut shown, arrangement));
            current = before.clone();
        }
        let saved = SavedProfiles {
            current,
            toolbar: shown.toolbar.clone(),
            left: (left.into_iter())
                .filter_map(|(name, left)| Some((name, serde_json::to_value(left).ok()?)))
                .collect(),
        };
        (shown, saved)
    }

    /// Takes over the profiles that [`Self::kept_profiles`] returned. What
    /// cannot be read is left out.
    pub(crate) fn restore_profiles(&mut self, saved: SavedProfiles) {
        self.profiles.current = saved.current;
        self.profiles.toolbar = saved.toolbar;
        self.profiles.left = (saved.left.into_iter())
            .filter_map(|(name, left)| Some((name, Arrangement::restore(&left).ok()?)))
            .collect();
    }
}

/// The user's profiles, kept in the settings file.
struct OwnProfiles {
    setting: Setting<Vec<OwnProfile>>,
    settings: Rc<Settings>,
}

impl OwnProfiles {
    fn find(&self, name: &str) -> Option<Arrangement> {
        (self.setting.get().iter())
            .find(|own| own.name == name)
            .and_then(|own| Arrangement::restore(&own.arrangement).ok())
    }

    /// Changes the list in the settings file with `change`.
    fn change(
        &self,
        shell: &mut Shell,
        change: impl FnOnce(&mut Vec<OwnProfile>),
    ) -> Result<(), CommandError> {
        let mut profiles = self.setting.get();
        change(&mut profiles);
        (self.settings.set_user(PROFILES_SETTING, &profiles, shell)).map_err(CommandError::failed)
    }

    /// The profile in use, when it is the user's own.
    fn current(&self, shell: &Shell) -> Result<String, String> {
        let current = shell.profile();
        if self.setting.get().iter().any(|own| own.name == current) {
            return Ok(current.to_owned());
        }
        let title = (shell.profiles.specs.iter())
            .find(|spec| spec.id == current)
            .map_or(current, |spec| &spec.title);
        Err(format!("{title} is a built-in profile"))
    }

    /// The trimmed `name`, unless a profile other than `renamed` has it or it
    /// cannot be a name.
    fn free_name(
        &self,
        name: &str,
        renamed: Option<&str>,
        shell: &Shell,
    ) -> Result<String, CommandError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > LONGEST_NAME {
            return Err(CommandError::failed(format!(
                "Enter a name of at most {LONGEST_NAME} characters"
            )));
        }
        let same = |other: &str| other.to_lowercase() == name.to_lowercase();
        let taken = (shell.profiles.specs.iter()).any(|spec| same(&spec.id) || same(&spec.title))
            || (self.setting.get().iter())
                .any(|own| same(&own.name) && Some(own.name.as_str()) != renamed);
        if taken {
            return Err(CommandError::failed(format!(
                "There is a profile {name} already"
            )));
        }
        Ok(name.to_owned())
    }

    /// Every profile, with the one in use selected.
    fn choices(&self, shell: &Shell) -> Vec<Choice> {
        let contributed =
            (shell.profiles.specs.iter()).map(|spec| (spec.id.clone(), spec.title.clone()));
        let own = (self.setting.get().into_iter()).map(|own| (own.name.clone(), own.name));
        contributed
            .chain(own)
            .map(|(name, title)| Choice {
                args: json!({ "profile": name }),
                selected: name == shell.profile(),
                id: name,
                label: title,
                unavailable: None,
            })
            .collect()
    }

    fn switch(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let name = cx.string_arg("profile")?.to_owned();
        let title = (self.choices(cx.shell).into_iter())
            .find(|choice| choice.id == name)
            .map(|choice| choice.label)
            .ok_or_else(|| CommandError::InvalidArguments(format!("no profile `{name}`")))?;
        // The user's choice stays when the work that brought a profile ends.
        cx.shell.profiles.returning = None;
        match self.find(&name) {
            Some(own) => cx.shell.use_profile(&name, |_| own),
            None => cx.shell.use_contributed(&name),
        }
        cx.shell.set_status(format!("Profile: {title}"));
        Ok(())
    }

    fn create(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if cx.args.is_none() {
            ask(cx.shell, COMMAND_NEW_PROFILE, "New Profile", "Create", "");
            return Ok(());
        }
        let name = self.free_name(cx.string_arg("name")?, None, cx.shell)?;
        let now = cx.shell.arrangement();
        let arrangement =
            serde_json::to_value(&now).map_err(|error| CommandError::failed(error.to_string()))?;
        self.change(cx.shell, |profiles| {
            profiles.push(OwnProfile {
                name: name.clone(),
                arrangement,
            });
        })?;
        cx.shell.profiles.returning = None;
        cx.shell.use_profile(&name, |_| now);
        cx.shell.set_status(format!("Profile: {name}"));
        Ok(())
    }

    fn rename(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let current = self.current(cx.shell).map_err(CommandError::failed)?;
        if cx.args.is_none() {
            ask(
                cx.shell,
                COMMAND_RENAME_PROFILE,
                "Rename Profile",
                "Rename",
                &current,
            );
            return Ok(());
        }
        let name = self.free_name(cx.string_arg("name")?, Some(&current), cx.shell)?;
        self.change(cx.shell, |profiles| {
            for own in profiles.iter_mut().filter(|own| own.name == current) {
                own.name.clone_from(&name);
            }
        })?;
        cx.shell.set_status(format!("Profile: {name}"));
        cx.shell.profiles.current = name;
        Ok(())
    }

    fn delete(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let current = self.current(cx.shell).map_err(CommandError::failed)?;
        self.change(cx.shell, |profiles| {
            profiles.retain(|own| own.name != current)
        })?;
        cx.shell.profiles.returning = None;
        cx.shell.use_contributed(EDITING);
        cx.shell.profiles.left.remove(&current);
        cx.shell
            .set_status(format!("Deleted the profile {current}"));
        Ok(())
    }

    /// What Reset Layout goes back to in the profile in use.
    fn definition(&self, shell: &Shell) -> Arrangement {
        (self.find(shell.profile()))
            .or_else(|| shell.contributed(shell.profile(), Arrangement::default()))
            .unwrap_or_default()
    }
}

/// Asks for the name of a profile that `command` takes.
fn ask(
    shell: &mut Shell,
    command: &'static str,
    title: &'static str,
    confirm: &'static str,
    name: &str,
) {
    shell.ask_name(NameRequest {
        kind: "profile",
        title: title.to_owned(),
        detail: "A profile keeps the places of the panels and the buttons of the toolbar."
            .to_owned(),
        confirm,
        name: name.to_owned(),
        keeps_extension: false,
        command: CommandId::literal(command),
        args: serde_json::Map::new(),
    });
}

/// Registers the profile of a fresh launch, the setting that holds the user's
/// own ones and the commands that change and choose profiles. The result is what
/// Reset Layout goes back to.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
) -> Result<impl Fn(&Shell) -> Arrangement + use<>, ActivationError> {
    cx.profile(ProfileSpec::new(EDITING, "Editing", 0))?;
    let setting = cx.setting(
        SettingDefinition::new(
            PROFILES_SETTING,
            Vec::new(),
            "Your own profiles, which View > New Profile makes from what is on screen.",
        )
        .user_only()
        .check(|profiles: &Vec<OwnProfile>| {
            for own in profiles {
                Arrangement::restore(&own.arrangement)
                    .map_err(|error| format!("profile {}: {error}", own.name))?;
            }
            Ok(())
        }),
    )?;
    let own = Rc::new(OwnProfiles {
        setting,
        settings: cx.require_service::<Settings>()?,
    });
    contribute_buttons(cx)?;
    let menu = MenuId::literal(MENU_VIEW);

    let command = CommandId::literal(COMMAND_PROFILE);
    let (chosen, listed) = (Rc::clone(&own), Rc::clone(&own));
    cx.register_command(
        CommandDefinition::new(command.clone(), "Profile", move |cx| chosen.switch(cx))
            .requires_arguments()
            .choices(move |shell, _| listed.choices(shell))
            .choices_in_submenu()
            .choices_changed_by(CommandId::literal(COMMAND_NEW_PROFILE))
            .choices_changed_by(CommandId::literal(COMMAND_RENAME_PROFILE))
            .choices_changed_by(CommandId::literal(COMMAND_DELETE_PROFILE)),
    )?;
    cx.command_keywords(&command, &["perspective", "layout", "context", "mode"])?;
    cx.menu_item(menu.clone(), "profile", "Profile", command, None, 90)?;

    let command = CommandId::literal(COMMAND_NEW_PROFILE);
    let created = Rc::clone(&own);
    cx.command(command.clone(), "New Profile…", move |cx| {
        created.create(cx)
    })?;
    cx.menu_item(
        menu.clone(),
        "new-profile",
        "New Profile…",
        command,
        None,
        91,
    )?;

    type Act = fn(&OwnProfiles, &mut CommandContext<'_>) -> Result<(), CommandError>;
    let acts: [(&str, &str, &str, Act); 2] = [
        (
            COMMAND_RENAME_PROFILE,
            "rename-profile",
            "Rename Profile…",
            OwnProfiles::rename,
        ),
        (
            COMMAND_DELETE_PROFILE,
            "delete-profile",
            "Delete Profile",
            OwnProfiles::delete,
        ),
    ];
    for (order, (command, item, title, act)) in (92..).zip(acts) {
        let command = CommandId::new(command).expect("a literal id");
        let (acting, asked) = (Rc::clone(&own), Rc::clone(&own));
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| act(&acting, cx))
                .available_when(move |shell, _, _| asked.current(shell).map(drop))
                .hide_when_unavailable(),
        )?;
        cx.menu_item(menu.clone(), item, title, command, None, order)?;
    }
    Ok(move |shell: &Shell| own.definition(shell))
}

/// Registers the command that shows and hides groups of toolbar buttons.
fn contribute_buttons(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let command = CommandId::literal(COMMAND_BUTTONS);
    cx.register_command(
        CommandDefinition::new(command.clone(), "Toolbar Buttons", |cx| {
            let name = cx.string_arg("group")?;
            let group = (cx.shell.profiles.groups.iter())
                .find(|group| group.id == name)
                .cloned()
                .ok_or_else(|| CommandError::InvalidArguments(format!("no buttons `{name}`")))?;
            let shown = !cx.shell.shows_buttons(&group);
            cx.shell.show_buttons(&group, shown);
            Ok(())
        })
        .requires_arguments()
        .choices(|shell, _| {
            (shell.profiles.groups.iter())
                .map(|group| Choice {
                    id: group.id.clone(),
                    label: group.title.clone(),
                    args: json!({ "group": group.id }),
                    selected: shell.shows_buttons(group),
                    unavailable: None,
                })
                .collect()
        })
        .choices_in_submenu(),
    )?;
    cx.command_keywords(&command, &["palette", "icons", "show", "hide"])?;
    let menu = MenuId::literal(MENU_VIEW);
    cx.menu_item(
        menu,
        "toolbar-buttons",
        "Toolbar Buttons",
        command.clone(),
        None,
        117,
    )?;
    cx.context_menu_item(MenuContext::Toolbar, "buttons", "Buttons", command, None, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arrangement_that_cannot_be_used_is_refused_with_the_reason() {
        let arrangement = Arrangement {
            toolbar: [("git".to_owned(), true)].into(),
            ..Arrangement::default()
        };
        let mut saved = serde_json::to_value(&arrangement).unwrap();
        assert_eq!(Arrangement::restore(&saved), Ok(arrangement));
        saved["layout"]["left"]["size"] = json!(-1);
        assert!(Arrangement::restore(&saved).is_err());
        assert!(Arrangement::restore(&json!({})).is_err());
    }
}
