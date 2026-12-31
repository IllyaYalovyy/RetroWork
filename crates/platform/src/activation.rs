//! The API a module contributes through.
//!
//! Registrations are staged and committed only when the module's `activate`
//! returns `Ok` and the staged set is consistent, so a failing module leaves
//! no partial contributions behind.

use std::{
    any::{Any, TypeId},
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    command::{CommandContext, CommandError, CommandSpec},
    contribution::{
        ContextMenuItem, Contributions, DocumentFactory, DocumentObserver, KeyBinding, KeyChord,
        MenuContext, MenuItem, MenuPlace, MenuSpec, SessionState, StatusAction, StatusItem,
        StatusLabel, ToolbarGroup, ToolbarItem, ViewAction, ViewLocation, ViewSpec,
    },
    core::CORE_MODULE_ID,
    guard::{Guarded, GuardedSession, ModuleGuard},
    host::Host,
    id::{CommandId, DocumentKind, MenuId, ModuleId, ViewId},
    model::ViewProvider,
    module::{ActivationError, ModuleManifest},
    profiles::ProfileSpec,
    services::{Inbox, ModuleResource, Services},
    settings::{Setting, SettingDefinition, Settings},
};

/// Removes a committed setting when its module stops.
struct SettingRegistration {
    settings: Rc<Settings>,
    key: String,
}

impl ModuleResource for SettingRegistration {
    fn shutdown(&self) {
        self.settings.remove(&self.key);
    }
}

/// An extension contributed to a point, with its contributor.
pub struct ContributedExtension<'a> {
    /// The module that contributed the extension.
    pub owner: &'a ModuleId,
    /// The folder of the contributing package, for resolving relative paths; `None` for built-in contributions.
    pub base_dir: Option<&'a Path>,
    /// The contribution's data, as written by the contributor.
    pub data: &'a Value,
}

/// Applies an accepted extension. Runs only if the contributing module's
/// whole activation succeeds.
pub type ExtensionCommit = Box<dyn FnOnce()>;

/// Validates one extension and returns the action that applies it.
///
/// Validation and application are separate so that a package is loaded
/// completely or not at all: the platform first asks every point to accept
/// every extension of a module, and commits only when all were accepted.
pub type ExtensionPointHandler =
    Rc<dyn Fn(&ContributedExtension<'_>) -> Result<ExtensionCommit, ActivationError>>;

/// What a module registers its contributions through while it activates.
///
/// Everything registered is staged. It becomes visible only if the module's
/// `activate` succeeds and every reference it made can be resolved; a
/// failing module leaves nothing behind.
pub struct ActivationContext<'a> {
    manifest: &'a ModuleManifest,
    existing: &'a Contributions,
    services: &'a Services,
    pub(crate) staged: Contributions,
    pub(crate) staged_services: Vec<(TypeId, Rc<dyn Any>)>,
    pub(crate) staged_registrations: Vec<Box<dyn FnOnce() -> Rc<dyn ModuleResource>>>,
    pub(crate) staged_resources: Vec<Rc<dyn ModuleResource>>,
    pub(crate) read_only_source_roots: BTreeSet<PathBuf>,
    registration_keys: BTreeSet<(ModuleId, String)>,
    /// The menu and id of each staged item whose menu may be missing.
    optional_items: BTreeSet<(MenuId, String)>,
}

impl<'a> ActivationContext<'a> {
    pub(crate) fn new(
        manifest: &'a ModuleManifest,
        existing: &'a Contributions,
        services: &'a Services,
    ) -> Self {
        Self {
            manifest,
            existing,
            services,
            staged: Contributions::default(),
            staged_services: Vec::new(),
            staged_registrations: Vec::new(),
            staged_resources: Vec::new(),
            read_only_source_roots: BTreeSet::new(),
            registration_keys: BTreeSet::new(),
            optional_items: BTreeSet::new(),
        }
    }

    /// Id of the module being activated.
    pub fn module(&self) -> &ModuleId {
        &self.manifest.id
    }

    /// A service registered by an already active module.
    pub fn service<T: 'static>(&self) -> Result<Option<Rc<T>>, ActivationError> {
        if let Some(owner) = self.services.owner::<T>() {
            self.check_owner(owner)?;
        }
        Ok(self.services.get::<T>())
    }

    /// A service this module cannot work without.
    pub fn require_service<T: 'static>(&self) -> Result<Rc<T>, ActivationError> {
        self.service::<T>()?.ok_or_else(|| {
            ActivationError::new(format!(
                "required service `{}` is not registered",
                std::any::type_name::<T>()
            ))
        })
    }

    /// Reaches the files and programs of the project.
    pub fn host(&self) -> Host {
        self.services.access(Some(&self.manifest.id)).host()
    }

    /// Reaches files that belong to the user of the window, such as settings, and
    /// programs on their computer.
    pub fn own_host(&self) -> Host {
        self.services.access(Some(&self.manifest.id)).own_host()
    }

    /// Offers `service` to modules activated later.
    pub fn provide<T: 'static>(&mut self, service: Rc<T>) -> Result<(), ActivationError> {
        let type_id = TypeId::of::<T>();
        if self.services.contains(type_id)
            || self
                .staged_services
                .iter()
                .any(|(staged, _)| *staged == type_id)
        {
            return Err(ActivationError::new(format!(
                "service `{}` is already registered",
                std::any::type_name::<T>()
            )));
        }
        self.staged_services.push((type_id, service));
        Ok(())
    }

    /// Owns a resource and stops it if activation fails or the platform shuts down.
    pub fn manage(&mut self, resource: Rc<dyn ModuleResource>) {
        self.staged_resources.push(resource);
    }

    /// Protects canonical source directories once this module activates successfully.
    /// The protection is in place before any documents are restored.
    pub fn protect_source_roots(&mut self, roots: impl IntoIterator<Item = PathBuf>) {
        self.read_only_source_roots.extend(roots);
    }

    fn check_owner(&self, owner: &ModuleId) -> Result<(), ActivationError> {
        if owner != &self.manifest.id
            && owner.as_str() != CORE_MODULE_ID
            && !self
                .manifest
                .dependencies
                .iter()
                .any(|dependency| &dependency.id == owner)
        {
            return Err(ActivationError::new(format!(
                "service owner `{owner}` is not a declared dependency"
            )));
        }
        Ok(())
    }

    /// Stages a registry mutation and its matching disposal resource.
    pub(crate) fn stage_registration(
        &mut self,
        owner: ModuleId,
        keys: &[String],
        apply: impl FnOnce() -> Rc<dyn ModuleResource> + 'static,
    ) -> Result<(), ActivationError> {
        self.check_owner(&owner)?;
        let mut staged = BTreeSet::new();
        for key in keys {
            let registration = (owner.clone(), key.clone());
            if key.is_empty()
                || self.registration_keys.contains(&registration)
                || !staged.insert(registration)
            {
                return Err(ActivationError::new(format!(
                    "duplicate or empty registration key `{key}`"
                )));
            }
        }
        self.registration_keys.append(&mut staged);
        self.staged_registrations.push(Box::new(apply));
        Ok(())
    }

    /// The queue background threads post UI-thread work to.
    pub fn inbox(&self) -> Inbox {
        self.services.access(Some(&self.manifest.id)).inbox()
    }

    /// Defines extension point `name`. Modules that declare a dependency on
    /// this one can contribute data to it from their manifest; `handler`
    /// validates each contribution and returns the action that applies it.
    pub fn extension_point(
        &mut self,
        name: &str,
        handler: impl Fn(&ContributedExtension<'_>) -> Result<ExtensionCommit, ActivationError>
        + 'static,
    ) -> Result<(), ActivationError> {
        if self.existing.extension_points.contains_key(name)
            || self.staged.extension_points.contains_key(name)
        {
            return Err(ActivationError::new(format!(
                "extension point `{name}` is already defined"
            )));
        }
        self.staged.extension_points.insert(
            name.to_owned(),
            (self.manifest.id.clone(), Rc::new(handler)),
        );
        Ok(())
    }

    /// Adds words that people look for a command of this module by, such as
    /// `diff` for reviewing changes. The command palette finds it by them
    /// besides its name and place.
    pub fn command_keywords(
        &mut self,
        command: &CommandId,
        keywords: &'static [&'static str],
    ) -> Result<(), ActivationError> {
        let registered = (self.staged.commands.get_mut(command)).ok_or_else(|| {
            ActivationError::new(format!("command `{command}` is not registered"))
        })?;
        registered.keywords = keywords;
        Ok(())
    }

    /// Registers an always-available command. Fails if its id is taken.
    pub fn command(
        &mut self,
        id: CommandId,
        title: &str,
        handler: impl Fn(&mut CommandContext<'_>) -> Result<(), CommandError> + 'static,
    ) -> Result<(), ActivationError> {
        self.register_command(crate::command::CommandDefinition::new(id, title, handler))
    }

    /// Stages command metadata, availability and execution as one contribution.
    pub fn register_command(
        &mut self,
        definition: crate::command::CommandDefinition,
    ) -> Result<(), ActivationError> {
        let id = definition.id;
        if let Some(owner) = self
            .existing
            .command(&id)
            .or_else(|| self.staged.command(&id))
            .map(|spec| &spec.owner)
        {
            return Err(ActivationError::new(format!(
                "command `{id}` is already registered by `{owner}`"
            )));
        }
        let spec = CommandSpec {
            id: id.clone(),
            title: definition.title,
            owner: self.manifest.id.clone(),
        };
        self.staged.commands.insert(
            id,
            crate::command::RegisteredCommand {
                spec,
                handler: definition.handler,
                availability: definition.availability,
                choices: definition.choices,
                description: definition.description,
                checked: definition.checked,
                requires_arguments: definition.requires_arguments,
                choice_changers: definition.choice_changers,
                hide_when_unavailable: definition.hide_when_unavailable,
                fit: definition.fit,
                relevance: definition.relevance,
                keywords: &[],
            },
        );
        Ok(())
    }

    /// Adds a top-level menu. Menus are shown by ascending `order`, then id.
    pub fn menu(&mut self, id: MenuId, title: &str, order: i32) -> Result<(), ActivationError> {
        self.add_menu(id, title, MenuPlace::Bar, order)
    }

    /// Adds a menu that is not in the menu bar, for [`Self::status_menu`] to
    /// open or for the place where documents go.
    pub fn popup_menu(&mut self, id: MenuId, title: &str) -> Result<(), ActivationError> {
        self.add_menu(id, title, MenuPlace::Label, i32::MAX)
    }

    /// Adds a menu that opens beside a row of `parent`, which must be registered.
    /// The row stands at `order` among the items there, and is left out while
    /// the new menu has nothing to show.
    pub fn submenu(
        &mut self,
        id: MenuId,
        title: &str,
        parent: MenuId,
        order: i32,
    ) -> Result<(), ActivationError> {
        if !self.menu_exists(&parent) {
            return Err(ActivationError::new(format!("unknown menu `{parent}`")));
        }
        self.add_menu(id, title, MenuPlace::Menu(parent), order)
    }

    fn add_menu(
        &mut self,
        id: MenuId,
        title: &str,
        place: MenuPlace,
        order: i32,
    ) -> Result<(), ActivationError> {
        if self.menu_exists(&id) {
            return Err(ActivationError::new(format!(
                "menu `{id}` is already registered"
            )));
        }
        self.staged.menus.push(MenuSpec {
            id,
            title: title.to_owned(),
            order,
            place,
            owner: self.manifest.id.clone(),
        });
        Ok(())
    }

    fn menu_exists(&self, id: &MenuId) -> bool {
        self.existing
            .menus
            .iter()
            .chain(&self.staged.menus)
            .any(|menu| &menu.id == id)
    }

    /// Adds an item that runs `command` with `args` to `menu`.
    ///
    /// `id` must be unique within the menu. The menu and the command may belong
    /// to this module, the core, or a declared dependency; that is checked when
    /// activation finishes.
    pub fn menu_item(
        &mut self,
        menu: MenuId,
        id: &str,
        title: &str,
        command: CommandId,
        args: Option<Value>,
        order: i32,
    ) -> Result<(), ActivationError> {
        validate_item_id(id)?;
        if self
            .existing
            .menu_items
            .iter()
            .chain(&self.staged.menu_items)
            .any(|item| item.menu == menu && item.id == id)
        {
            return Err(ActivationError::new(format!(
                "menu `{menu}` already has an item `{id}`"
            )));
        }
        self.staged.menu_items.push(MenuItem {
            menu,
            id: id.to_owned(),
            title: title.to_owned(),
            command,
            args,
            order,
            key: None,
            owner: self.manifest.id.clone(),
        });
        Ok(())
    }

    /// Adds an item that runs `command` without arguments to a menu of a module that
    /// this one does not depend on. The item shows while that module is active, in
    /// whatever order the two are activated, and nowhere without it. Apart from that it
    /// is an item like those of [`menu_item`](Self::menu_item).
    pub fn optional_menu_item(
        &mut self,
        menu: MenuId,
        id: &str,
        title: &str,
        command: CommandId,
        order: i32,
    ) -> Result<(), ActivationError> {
        self.menu_item(menu.clone(), id, title, command, None, order)?;
        self.optional_items.insert((menu, id.to_owned()));
        Ok(())
    }

    /// Shows `key` beside the item `id` of `menu`, which this module added: a
    /// key that the text editor handles itself, such as `ctrl-z`.
    pub fn menu_key(&mut self, menu: &MenuId, id: &str, key: &str) -> Result<(), ActivationError> {
        let key = KeyChord::parse(key).map_err(|e| ActivationError::new(e.to_string()))?;
        let item = (self.staged.menu_items.iter_mut())
            .find(|item| &item.menu == menu && item.id == id)
            .ok_or_else(|| ActivationError::new(format!("menu `{menu}` has no item `{id}`")))?;
        item.key = Some(key);
        Ok(())
    }

    /// Adds an item that runs `command` with `args` to the context menu of
    /// `context`. Items are shown by ascending `order`, then id; the
    /// command's availability rule decides whether the item is enabled.
    ///
    /// `id` must be unique within the context. The command, and the view a
    /// tree or list context names, may belong to this module, the core, or a
    /// declared dependency; that is checked when activation finishes.
    pub fn context_menu_item(
        &mut self,
        context: MenuContext,
        id: &str,
        title: &str,
        command: CommandId,
        args: Option<Value>,
        order: i32,
    ) -> Result<(), ActivationError> {
        validate_item_id(id)?;
        if (self.existing.context_menu_items.iter())
            .chain(&self.staged.context_menu_items)
            .any(|item| item.context == context && item.id == id)
        {
            return Err(ActivationError::new(format!(
                "context menu `{}` already has an item `{id}`",
                context.name()
            )));
        }
        self.staged.context_menu_items.push(ContextMenuItem {
            context,
            id: id.to_owned(),
            title: title.to_owned(),
            command,
            args,
            order,
            key: None,
            owner: self.manifest.id.clone(),
        });
        Ok(())
    }

    /// Lets `key` run the item `id`, which this module added to the menu of
    /// the rows of a tree, while that tree has the keyboard. Plain keys such
    /// as `delete` are allowed, since nothing is typed in a tree. In the menu of
    /// a text it only names the key that the text editor handles itself.
    pub fn context_menu_key(
        &mut self,
        context: &MenuContext,
        id: &str,
        key: &str,
    ) -> Result<(), ActivationError> {
        let key = KeyChord::outside_text(key).map_err(|e| ActivationError::new(e.to_string()))?;
        let item = (self.staged.context_menu_items.iter_mut())
            .find(|item| &item.context == context && item.id == id)
            .ok_or_else(|| {
                ActivationError::new(format!(
                    "context menu `{}` has no item `{id}`",
                    context.name()
                ))
            })?;
        item.key = Some(key);
        Ok(())
    }

    /// Adds a toolbar button that runs `command` with `args`. Buttons are shown
    /// by ascending `order`, then id. `icon` names an icon of the front end's
    /// catalog; see [`ToolbarItem::icon`].
    pub fn toolbar_item(
        &mut self,
        id: &str,
        title: &str,
        icon: Option<&str>,
        command: CommandId,
        args: Option<Value>,
        order: i32,
    ) -> Result<(), ActivationError> {
        validate_item_id(id)?;
        if self
            .existing
            .toolbar
            .iter()
            .chain(&self.staged.toolbar)
            .any(|item| item.id == id)
        {
            return Err(ActivationError::new(format!(
                "toolbar already has an item `{id}`"
            )));
        }
        self.staged.toolbar.push(ToolbarItem {
            id: id.to_owned(),
            title: title.to_owned(),
            icon: icon.map(str::to_owned),
            command,
            args,
            order,
            group: None,
            owner: self.manifest.id.clone(),
        });
        Ok(())
    }

    /// Adds a named group of toolbar buttons, which the user can show and hide as
    /// a whole. Groups are drawn by ascending `order`, then id. One that is not
    /// `shown` appears in the profiles that name it, and when the user asks for
    /// it.
    pub fn toolbar_group(
        &mut self,
        id: &str,
        title: &str,
        order: i32,
        shown: bool,
    ) -> Result<(), ActivationError> {
        validate_item_id(id)?;
        if self.toolbar_groups().any(|group| group.id == id) {
            return Err(ActivationError::new(format!(
                "the toolbar already has a group `{id}`"
            )));
        }
        self.staged.toolbar_groups.push(ToolbarGroup {
            id: id.to_owned(),
            title: title.to_owned(),
            order,
            shown,
            own: false,
        });
        Ok(())
    }

    fn toolbar_groups(&self) -> impl Iterator<Item = &ToolbarGroup> {
        (self.existing.toolbar_groups.iter()).chain(&self.staged.toolbar_groups)
    }

    /// Puts the toolbar button `id`, which this module added, into `group`. A
    /// button without a group is always shown, before the groups.
    pub fn toolbar_item_in(&mut self, id: &str, group: &str) -> Result<(), ActivationError> {
        if !self.toolbar_groups().any(|known| known.id == group) {
            return Err(ActivationError::new(format!(
                "the toolbar has no group `{group}`"
            )));
        }
        let item = (self.staged.toolbar.iter_mut())
            .find(|item| item.id == id)
            .ok_or_else(|| ActivationError::new(format!("the toolbar has no item `{id}`")))?;
        item.group = Some(group.to_owned());
        Ok(())
    }

    /// Adds `buttons`, each a command with a title and an icon, to `group` from
    /// `order` on. A button has the id of its command.
    pub fn toolbar_buttons(
        &mut self,
        group: &str,
        order: i32,
        buttons: &[(&'static str, &str, &str)],
    ) -> Result<(), ActivationError> {
        for (order, (id, title, icon)) in (order..).zip(buttons) {
            let command = CommandId::literal(id);
            self.toolbar_item(id, title, Some(icon), command, None, order)?;
            self.toolbar_item_in(id, group)?;
        }
        Ok(())
    }

    /// Offers a profile, an arrangement of the workbench for one kind of work.
    pub fn profile(&mut self, profile: ProfileSpec) -> Result<(), ActivationError> {
        validate_item_id(&profile.id)?;
        if (self.existing.profiles.iter().chain(&self.staged.profiles))
            .any(|known| known.id == profile.id)
        {
            return Err(ActivationError::new(format!(
                "there is a profile `{}` already",
                profile.id
            )));
        }
        self.staged.profiles.push(profile);
        Ok(())
    }

    /// Adds a button beside the tabs of the dock that shows `view`. Buttons
    /// are shown by ascending `order`, then command. `icon` names an icon of
    /// the front end's catalog; see [`ViewAction::icon`].
    pub fn view_action(
        &mut self,
        view: ViewId,
        icon: &str,
        command: CommandId,
        args: Option<Value>,
        order: i32,
    ) -> Result<(), ActivationError> {
        if (self.existing.view_actions.iter())
            .chain(&self.staged.view_actions)
            .any(|action| action.view == view && action.command == command)
        {
            return Err(ActivationError::new(format!(
                "view `{view}` already has a button for `{command}`"
            )));
        }
        self.staged.view_actions.push(ViewAction {
            view,
            icon: icon.to_owned(),
            in_words: false,
            command,
            args,
            order,
            owner: self.manifest.id.clone(),
        });
        Ok(())
    }

    /// Makes the button for `command`, which this module added beside the tabs of
    /// `view`, show words instead of its icon, below the tabs; see
    /// [`ViewAction::in_words`].
    pub fn view_action_in_words(
        &mut self,
        view: &ViewId,
        command: &CommandId,
    ) -> Result<(), ActivationError> {
        let action = (self.staged.view_actions.iter_mut())
            .find(|action| action.view == *view && action.command == *command)
            .ok_or_else(|| {
                ActivationError::new(format!("view `{view}` has no button for `{command}`"))
            })?;
        action.in_words = true;
        Ok(())
    }

    /// Binds `chord` to `command`. Commands that are never available at the
    /// same time can share a chord; the one that is available when the key is
    /// pressed runs. Binding the same command and arguments to a chord twice
    /// fails.
    pub fn key_binding(
        &mut self,
        chord: &str,
        command: CommandId,
        args: Option<Value>,
    ) -> Result<(), ActivationError> {
        let chord = KeyChord::parse(chord)
            .map_err(|error| ActivationError::new(format!("key binding `{chord}`: {error}")))?;
        if let Some(taken) = self
            .existing
            .key_bindings
            .iter()
            .chain(&self.staged.key_bindings)
            .find(|binding| {
                binding.chord == chord && binding.command == command && binding.args == args
            })
        {
            return Err(ActivationError::new(format!(
                "key `{chord}` is already bound to `{}` by `{}`",
                taken.command, taken.owner
            )));
        }
        self.staged.key_bindings.push(KeyBinding {
            chord,
            command,
            args,
            owner: self.manifest.id.clone(),
        });
        Ok(())
    }

    /// Docks a view at `location`; `provider` supplies its content and handles
    /// its events. Fails if the id is taken, or for the right dock, whose view
    /// the user chooses.
    pub fn view(
        &mut self,
        id: ViewId,
        title: &str,
        location: ViewLocation,
        order: i32,
        provider: Rc<dyn ViewProvider>,
    ) -> Result<(), ActivationError> {
        if self.existing.view(&id).is_some() || self.staged.view(&id).is_some() {
            return Err(ActivationError::new(format!(
                "view `{id}` is already registered"
            )));
        }
        self.staged.views.push((
            ViewSpec {
                id,
                title: title.to_owned(),
                location,
                on_demand: false,
                order,
                owner: self.manifest.id.clone(),
            },
            Rc::new(self.guarded(provider)),
        ));
        Ok(())
    }

    /// Gives the view `id`, which this module added, a tab only once something
    /// shows it. For views that are empty until the user asks for what they
    /// show.
    pub fn view_on_demand(&mut self, id: &ViewId) -> Result<(), ActivationError> {
        let (view, _) = (self.staged.views.iter_mut())
            .find(|(view, _)| &view.id == id)
            .ok_or_else(|| ActivationError::new(format!("this module has no view `{id}`")))?;
        view.on_demand = true;
        Ok(())
    }

    /// Makes this module the one that opens documents of `kind`. Fails if
    /// another module already does.
    pub fn document_factory(
        &mut self,
        kind: DocumentKind,
        factory: Rc<dyn DocumentFactory>,
    ) -> Result<(), ActivationError> {
        if self.existing.document_factories.contains_key(&kind)
            || self.staged.document_factories.contains_key(&kind)
        {
            return Err(ActivationError::new(format!(
                "document kind `{kind}` is already registered"
            )));
        }
        self.staged.document_factories.insert(
            kind,
            (self.manifest.id.clone(), Rc::new(self.guarded(factory))),
        );
        Ok(())
    }

    /// Adds text after the other status labels. Return `None` to hide it.
    pub fn status_item(&mut self, text: impl Fn(&crate::Shell) -> Option<String> + 'static) {
        self.add_status_item(None, i32::MAX, None, move |shell| {
            text(shell).map(StatusLabel::new)
        });
    }

    /// Adds a status indicator that opens an already registered menu.
    /// Indicators are shown by ascending `order`. Return `None` from `label`
    /// to hide the indicator.
    pub fn status_menu(
        &mut self,
        id: &'static str,
        order: i32,
        menu: MenuId,
        label: impl Fn(&crate::Shell) -> Option<StatusLabel> + 'static,
    ) -> Result<(), ActivationError> {
        if !self.menu_exists(&menu) {
            return Err(ActivationError::new(format!("unknown menu `{menu}`")));
        }
        self.status_indicator(id, order, Some(StatusAction::Menu(menu)), label);
        Ok(())
    }

    /// Adds a status indicator with a stable control id. Indicators are shown
    /// by ascending `order`. Return `None` to hide it.
    pub fn status_indicator(
        &mut self,
        id: &'static str,
        order: i32,
        action: Option<StatusAction>,
        label: impl Fn(&crate::Shell) -> Option<StatusLabel> + 'static,
    ) {
        self.add_status_item(Some(id), order, action, label);
    }

    /// The label of a module that failed is hidden.
    fn add_status_item(
        &mut self,
        id: Option<&'static str>,
        order: i32,
        action: Option<StatusAction>,
        label: impl Fn(&crate::Shell) -> Option<StatusLabel> + 'static,
    ) {
        let label = self.guarded(Rc::new(label));
        self.staged.status_items.push(StatusItem {
            id,
            order,
            label: Rc::new(move |shell| label.call(|label| label(shell)).ok().flatten()),
            action,
        });
    }

    /// Has code that this module registers called under guard.
    fn guarded<T: ?Sized>(&self, inner: Rc<T>) -> Guarded<T> {
        Guarded::new(self.guard(), inner)
    }

    /// Calls code of this module. For callbacks that nothing else guards.
    pub fn guard(&self) -> ModuleGuard {
        self.services.guard().of(&self.manifest.id)
    }

    /// Calls `observer` after every turn of the platform, so it can follow
    /// documents as they open, change and close.
    pub fn observe_documents(&mut self, observer: Rc<dyn DocumentObserver>) {
        self.staged
            .document_observers
            .push((self.manifest.id.clone(), Rc::new(self.guarded(observer))));
    }

    /// Receives primary clicks in the source gutter, including on unmarked
    /// lines. Each module may register one handler. Handlers run in module ID
    /// order with their own command context.
    pub fn on_gutter_click(
        &mut self,
        handler: impl Fn(
            crate::GutterClick,
            &mut crate::CommandContext<'_>,
        ) -> Result<(), crate::CommandError>
        + 'static,
    ) -> Result<(), ActivationError> {
        if self.staged.gutter_handlers.contains_key(&self.manifest.id) {
            return Err(ActivationError::new(
                "the module already handles gutter clicks",
            ));
        }
        self.staged
            .gutter_handlers
            .insert(self.manifest.id.clone(), Rc::new(handler));
        Ok(())
    }

    /// Saves `state` with the session and hands it back at the next start.
    /// Fails if this module already registered one.
    pub fn session_state(&mut self, state: Rc<dyn SessionState>) -> Result<(), ActivationError> {
        if self.staged.session_states.contains_key(&self.manifest.id) {
            return Err(ActivationError::new(
                "the module already keeps a session state",
            ));
        }
        self.staged.session_states.insert(
            self.manifest.id.clone(),
            Rc::new(GuardedSession::new(self.guarded(state))),
        );
        Ok(())
    }

    /// Registers a typed setting and returns the handle that reads its value
    /// in effect. Fails for a malformed or taken key, an empty description,
    /// or a default that is not a TOML value or that its own check refuses.
    pub fn setting<T>(
        &mut self,
        definition: SettingDefinition<T>,
    ) -> Result<Setting<T>, ActivationError>
    where
        T: Clone + Serialize + DeserializeOwned + 'static,
    {
        let settings = self
            .services
            .get::<Settings>()
            .expect("the platform registers the settings service");
        let (key, commit, handle) = settings
            .prepare(&self.manifest.id, definition.guarded(&self.guard()))
            .map_err(ActivationError::new)?;
        self.stage_registration(
            ModuleId::literal(CORE_MODULE_ID),
            &[format!("setting:{key}")],
            move || {
                commit();
                Rc::new(SettingRegistration { settings, key })
            },
        )?;
        Ok(handle)
    }

    /// Checks references between staged and existing contributions.
    ///
    /// A menu item, context menu item, toolbar item or key binding may only
    /// refer to a command owned by this module, by the core, or by a module
    /// this one declares a dependency on, and a context menu item only to a
    /// view owned by one of them. That keeps manifests honest: if the reference works,
    /// removing the other module is guaranteed to reject this one instead of
    /// leaving a dead menu entry.
    ///
    /// Also offers this module's manifest extensions to their extension
    /// points. Returns the actions that apply them, for the modules with the points; the
    /// caller runs those only when everything was accepted.
    pub(crate) fn validate(&self) -> Result<Vec<(ModuleGuard, ExtensionCommit)>, ActivationError> {
        let allowed_owners: BTreeSet<&ModuleId> = self
            .manifest
            .dependencies
            .iter()
            .map(|dependency| &dependency.id)
            .chain([&self.manifest.id])
            .collect();
        let allowed =
            |owner: &ModuleId| allowed_owners.contains(owner) || owner.as_str() == CORE_MODULE_ID;
        let check_command = |what: &str, command: &CommandId| {
            let spec = self
                .staged
                .command(command)
                .or_else(|| self.existing.command(command))
                .ok_or_else(|| {
                    ActivationError::new(format!("{what} refers to unknown command `{command}`"))
                })?;
            if allowed(&spec.owner) {
                Ok(())
            } else {
                Err(ActivationError::new(format!(
                    "{what} refers to command `{command}` of `{}`, which is not a declared dependency",
                    spec.owner
                )))
            }
        };
        for item in &self.staged.menu_items {
            let optional = (self.optional_items).contains(&(item.menu.clone(), item.id.clone()));
            if !optional && !self.menu_exists(&item.menu) {
                return Err(ActivationError::new(format!(
                    "menu item `{}` refers to unknown menu `{}`",
                    item.id, item.menu
                )));
            }
            check_command(&format!("menu item `{}`", item.id), &item.command)?;
        }
        for item in &self.staged.context_menu_items {
            let what = format!("context menu item `{}`", item.id);
            if let Some(view) = item.context.view() {
                let spec = (self.staged.view(view))
                    .or_else(|| self.existing.view(view))
                    .ok_or_else(|| {
                        ActivationError::new(format!("{what} refers to unknown view `{view}`"))
                    })?;
                if !allowed(&spec.owner) {
                    return Err(ActivationError::new(format!(
                        "{what} refers to view `{view}` of `{}`, which is not a declared dependency",
                        spec.owner
                    )));
                }
            }
            check_command(&what, &item.command)?;
        }
        for item in &self.staged.toolbar {
            check_command(&format!("toolbar item `{}`", item.id), &item.command)?;
        }
        for profile in &self.staged.profiles {
            if let Some(command) = &profile.during {
                check_command(&format!("profile `{}`", profile.id), command)?;
            }
        }
        for action in &self.staged.view_actions {
            check_command(&format!("a button of `{}`", action.view), &action.command)?;
        }
        for binding in &self.staged.key_bindings {
            check_command(&format!("key `{}`", binding.chord), &binding.command)?;
        }

        let mut commits = Vec::new();
        for extension in &self.manifest.extensions {
            let point = &extension.point;
            let (owner, handler) = self
                .staged
                .extension_points
                .get(point)
                .or_else(|| self.existing.extension_points.get(point))
                .ok_or_else(|| {
                    ActivationError::new(format!("unknown extension point `{point}`"))
                })?;
            if !allowed_owners.contains(owner) && owner.as_str() != CORE_MODULE_ID {
                return Err(ActivationError::new(format!(
                    "extension point `{point}` belongs to `{owner}`, which is not a declared dependency"
                )));
            }
            let contributed = ContributedExtension {
                owner: &self.manifest.id,
                base_dir: extension.base_dir.as_deref(),
                data: &extension.data,
            };
            let owner = self.services.guard().of(owner);
            let commit = (owner.call(|| handler(&contributed)))
                .unwrap_or_else(|failure| Err(ActivationError::new(failure.to_string())))
                .map_err(|error| {
                    ActivationError::new(format!("extension to `{point}`: {error}"))
                })?;
            commits.push((owner, commit));
        }
        Ok(commits)
    }
}

/// Item ids become part of automation selectors, so they follow the same
/// character rules as one identifier segment.
fn validate_item_id(id: &str) -> Result<(), ActivationError> {
    let valid = !id.is_empty()
        && id.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '.'
        });
    if valid {
        Ok(())
    } else {
        Err(ActivationError::new(format!(
            "item id `{id}` must be non-empty and use only a-z, 0-9, `-`, `_`, `.`"
        )))
    }
}
