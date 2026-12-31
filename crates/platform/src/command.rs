//! Commands: named, module-owned actions that menus, toolbars and key
//! bindings refer to by id.

use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

use serde_json::Value;

use crate::{
    id::{CommandId, ModuleId},
    services::ServiceAccess,
    shell::{Question, Shell},
    state::SavedTabs,
};

/// A registered command, without its handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// Unique id other code uses to run the command.
    pub id: CommandId,
    /// The name shown in menus and the command palette.
    pub title: String,
    /// The module that registered the command.
    pub owner: ModuleId,
}

/// What a command handler or view event handler can reach.
pub struct CommandContext<'a> {
    /// The application state the handler may read and change.
    pub shell: &'a mut Shell,
    /// Services published by other modules.
    pub services: ServiceAccess<'a>,
    /// Arguments supplied by the menu item, key binding or caller.
    pub args: Option<&'a Value>,
}

impl CommandContext<'_> {
    /// Adds or updates this plugin's mark of the same kind on this line.
    /// Rejects stale revisions, invalid marks and additions beyond the document limit.
    pub fn set_gutter_mark(
        &mut self,
        document: crate::DocumentId,
        revision: u64,
        mark: crate::GutterMark,
    ) -> Result<(), CommandError> {
        self.set_gutter_mark_with_tone(document, revision, mark, crate::Tone::Normal)
    }

    /// Adds or updates a gutter mark with semantic visual emphasis.
    pub fn set_gutter_mark_with_tone(
        &mut self,
        document: crate::DocumentId,
        revision: u64,
        mark: crate::GutterMark,
        tone: crate::Tone,
    ) -> Result<(), CommandError> {
        let (owner, session) = self.gutter_session(document)?;
        session.set_gutter_mark(
            owner,
            revision,
            mark.line,
            &mark.kind,
            Some((&mark.description, mark.shape, tone)),
        )
    }

    /// Removes this plugin's marks of this kind on the line at the given revision.
    /// Returns success if this plugin had no such mark.
    pub fn remove_gutter_mark(
        &mut self,
        document: crate::DocumentId,
        revision: u64,
        line: usize,
        kind: &str,
    ) -> Result<(), CommandError> {
        let (owner, session) = self.gutter_session(document)?;
        session.set_gutter_mark(owner, revision, line, kind, None)
    }

    /// Removes this plugin's edit-tracking marks in the document, including hidden marks.
    pub fn clear_gutter_marks(&mut self, document: crate::DocumentId) -> Result<(), CommandError> {
        let (owner, session) = self.gutter_session(document)?;
        session.clear_gutter_owner(owner);
        Ok(())
    }

    /// Replaces the revision-bound marks that this plugin keeps under `name` in one
    /// operation. Supply at most one mark per line, in ascending order. Text changes
    /// discard the snapshot, independently of marks that track edits.
    pub fn set_gutter_snapshot(
        &mut self,
        document: crate::DocumentId,
        name: &'static str,
        revision: u64,
        marks: Vec<(crate::GutterMark, crate::Tone)>,
    ) -> Result<(), CommandError> {
        let (owner, session) = self.gutter_session(document)?;
        session.set_gutter_snapshot(owner, name, revision, marks)
    }

    /// Replaces the lines that this plugin tints in an open source, which may
    /// be read-only. They belong to `revision`: once the text changes, nothing
    /// is tinted until the plugin says where its lines are now.
    pub fn set_line_tints(
        &mut self,
        document: crate::DocumentId,
        revision: u64,
        lines: Vec<crate::document_session::LineTint>,
    ) -> Result<(), CommandError> {
        let owner = (self.services.owner())
            .ok_or_else(|| CommandError::failed("Tinted lines require a plugin owner"))?;
        let session = (self.shell.document(document))
            .and_then(|document| document.provider.analysis_session())
            .ok_or_else(|| CommandError::failed("Tinted lines require an open source"))?;
        session.set_line_tints(owner, revision, lines)
    }

    /// Replaces all that this plugin counts in files.
    pub fn set_file_counts(
        &mut self,
        files: BTreeMap<PathBuf, crate::FileCount>,
    ) -> Result<(), CommandError> {
        let owner = (self.services.owner())
            .ok_or_else(|| CommandError::failed("Counts in files require a plugin owner"))?;
        self.shell.file_counts.insert(owner.clone(), files);
        Ok(())
    }

    fn gutter_session(
        &self,
        document: crate::DocumentId,
    ) -> Result<(&ModuleId, crate::document_session::DocumentSession), CommandError> {
        let owner = self
            .services
            .owner()
            .ok_or_else(|| CommandError::failed("Gutter marks require a plugin owner"))?;
        let session = self
            .shell
            .document(document)
            .and_then(|document| document.provider.session())
            .ok_or_else(|| {
                CommandError::failed("Gutter marks require an open source editing session")
            })?;
        Ok((owner, session))
    }

    /// Runs an action after explicit consent with this command's service access.
    pub fn confirm_action(
        &mut self,
        question: Question,
        action: impl FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError> + 'static,
    ) -> Result<(), String> {
        self.shell
            .confirm_action(self.services.owner().cloned(), question, action)
    }

    /// Closes documents together, after one question about all that have unsaved edits,
    /// which `question` words for these. Then runs `then` with their tabs for
    /// [`Shell::reopen_tabs`]. Nothing happens if the user cancels or a save fails. A
    /// document that is also a part of another one stays open there. Fails while one of
    /// them is busy.
    pub fn close_documents(
        &mut self,
        documents: Vec<crate::DocumentId>,
        question: impl FnOnce(&[&crate::Document]) -> Question,
        then: impl FnOnce(SavedTabs, &mut CommandContext<'_>) -> Result<(), CommandError> + 'static,
    ) -> Result<(), CommandError> {
        let owner = self.services.owner().cloned();
        (self.shell).close_together(documents, question, owner, Box::new(then))
    }

    /// Reads a required string argument.
    pub fn string_arg(&self, name: &str) -> Result<&str, CommandError> {
        self.args
            .and_then(|args| args.get(name))
            .and_then(Value::as_str)
            .ok_or_else(|| CommandError::InvalidArguments(format!("missing string `{name}`")))
    }
}

/// The code that runs when a command is executed.
pub type CommandHandler = Rc<dyn Fn(&mut CommandContext<'_>) -> Result<(), CommandError>>;

/// The command a source editor can invoke to follow a definition.
/// With arguments, it looks up the supplied `TextPoint` in the active source.
pub struct SourceDefinition(pub CommandId);

/// The command that opens web pages when the projects are on another computer, which
/// addresses such as `localhost` can mean. Its argument is the `address`. It asks the
/// desktop for one that is right here.
pub struct AddressCommand(pub CommandId);

/// Why a command, view event or document could not do what was asked.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    #[error("unknown command `{0}`")]
    /// No command is registered under the id.
    UnknownCommand(CommandId),
    #[error("invalid arguments: {0}")]
    /// The arguments do not fit what the command expects; the text says why.
    InvalidArguments(String),
    #[error("{0}")]
    /// The handler ran and failed; the text is shown to the user.
    Failed(String),
    #[error("commands kept scheduling further commands; stopped after {0}")]
    /// Commands scheduled one another without end; holds the number run before stopping.
    RunawayChain(usize),
}

impl CommandError {
    /// A failure described by `message`, shown to the user as is.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

/// Checks whether an action is available without changing application state.
/// Return a user-facing reason when it cannot run. Called while rendering controls.
pub type CommandAvailability =
    Rc<dyn Fn(&Shell, &ServiceAccess<'_>, Option<&Value>) -> Result<(), String>>;

/// One value a command can run with, offered by a selector control.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// The stable, preferred id of the choice. Controls disambiguate duplicates.
    pub id: String,
    /// The label shown for this choice.
    pub label: String,
    /// The arguments the command runs with when this is chosen.
    pub args: Value,
    /// Whether this is the value in effect.
    pub selected: bool,
    /// Why what this choice configures cannot run now, such as a target
    /// that cannot be launched. The choice can still be picked.
    pub unavailable: Option<String>,
}

/// Lists the values a command can currently run with. Called while rendering
/// controls, so it must be cheap and must not change application state.
pub type CommandChoices = Rc<dyn Fn(&Shell, &ServiceAccess<'_>) -> Vec<Choice>>;

/// Says what running a command now would do, such as which target it builds.
/// Called while rendering controls, so it must be cheap and must not change
/// application state.
pub type CommandDescription = Rc<dyn Fn(&Shell, &ServiceAccess<'_>) -> String>;

/// Whether what a command switches on and off is on. Called while rendering
/// controls, so it must be cheap.
pub type CommandChecked = Rc<dyn Fn(&Shell) -> bool>;

/// Whether a command is about something that is open. Called while rendering
/// menus, so it must be cheap.
pub type CommandRelevance = Rc<dyn Fn(&Shell, &ServiceAccess<'_>) -> bool>;

/// Whether a command with these arguments has something to do with the place that a
/// context menu is about. Called while rendering menus, so it must be cheap.
pub type CommandFit = Rc<dyn Fn(&Shell, &ServiceAccess<'_>, Option<&Value>) -> bool>;

/// One command registration, including its execution and availability policy.
pub struct CommandDefinition {
    pub(crate) id: CommandId,
    pub(crate) title: String,
    pub(crate) handler: CommandHandler,
    pub(crate) availability: Option<CommandAvailability>,
    pub(crate) choices: Option<CommandChoices>,
    pub(crate) description: Option<CommandDescription>,
    pub(crate) checked: Option<CommandChecked>,
    pub(crate) choice_changers: Vec<CommandId>,
    pub(crate) requires_arguments: bool,
    pub(crate) hide_when_unavailable: bool,
    pub(crate) fit: Option<CommandFit>,
    pub(crate) relevance: Option<CommandRelevance>,
}
impl CommandDefinition {
    /// Defines a command that is available unless a predicate is added.
    pub fn new(
        id: CommandId,
        title: impl Into<String>,
        handler: impl Fn(&mut CommandContext<'_>) -> Result<(), CommandError> + 'static,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            handler: Rc::new(handler),
            availability: None,
            choices: None,
            description: None,
            checked: None,
            choice_changers: Vec::new(),
            requires_arguments: false,
            hide_when_unavailable: false,
            fit: None,
            relevance: None,
        }
    }
    /// Says that the command fails without arguments, so a control that
    /// runs commands by name alone must not offer to run it bare.
    pub fn requires_arguments(mut self) -> Self {
        self.requires_arguments = true;
        self
    }
    /// Adds a cheap, side-effect-free availability check.
    pub fn available_when(
        mut self,
        check: impl Fn(&Shell, &ServiceAccess<'_>, Option<&Value>) -> Result<(), String> + 'static,
    ) -> Self {
        self.availability = Some(Rc::new(check));
        self
    }
    /// Omits this command's menu item when its availability check refuses it.
    pub fn hide_when_unavailable(mut self) -> Self {
        self.hide_when_unavailable = true;
        self
    }
    /// Omits this command from context menus unless `fits` says that it has something
    /// to do with the place there. The menu bar shows it, with the reason if it
    /// cannot run.
    pub fn in_context_when(
        mut self,
        fits: impl Fn(&Shell, &ServiceAccess<'_>, Option<&Value>) -> bool + 'static,
    ) -> Self {
        self.fit = Some(Rc::new(fits));
        self
    }
    /// Omits this command from context menus while the availability check given before
    /// refuses it. For a check that refuses only what will never work there.
    pub fn in_context_when_available(mut self) -> Self {
        self.fit = (self.availability.clone()).map(|check| -> CommandFit {
            Rc::new(move |shell, services, args| check(shell, services, args).is_ok())
        });
        self
    }
    /// Omits this command's menu items while `is_relevant` says that it is about
    /// something that is not open, such as another kind of project.
    pub fn relevant_when(
        mut self,
        is_relevant: impl Fn(&Shell, &ServiceAccess<'_>) -> bool + 'static,
    ) -> Self {
        self.relevance = Some(Rc::new(is_relevant));
        self
    }
    /// Makes the command a choice among values: toolbar buttons and menu
    /// items that run it show the values `list` returns, mark the selected
    /// one, and run the command with the arguments of the one picked.
    pub fn choices(
        mut self,
        list: impl Fn(&Shell, &ServiceAccess<'_>) -> Vec<Choice> + 'static,
    ) -> Self {
        self.choices = Some(Rc::new(list));
        self
    }
    /// Names a command that changes what can be chosen, such as one that edits
    /// the choices. A selector on the toolbar lists it after them.
    pub fn choices_changed_by(mut self, command: CommandId) -> Self {
        self.choice_changers.push(command);
        self
    }
    /// Lets controls say what the command would do now, such as
    /// `Build bin app (app, workspace) with Debug`, instead of only its title.
    pub fn described_by(
        mut self,
        describe: impl Fn(&Shell, &ServiceAccess<'_>) -> String + 'static,
    ) -> Self {
        self.description = Some(Rc::new(describe));
        self
    }
    /// Makes the command a switch: menus and buttons show whether what it
    /// switches is on.
    pub fn checked_when(mut self, is_on: impl Fn(&Shell) -> bool + 'static) -> Self {
        self.checked = Some(Rc::new(is_on));
        self
    }
}

/// A command and all policies committed with it during activation.
pub(crate) struct RegisteredCommand {
    pub(crate) checked: Option<CommandChecked>,
    pub(crate) spec: CommandSpec,
    pub(crate) keywords: &'static [&'static str],
    pub(crate) handler: CommandHandler,
    pub(crate) availability: Option<CommandAvailability>,
    pub(crate) choices: Option<CommandChoices>,
    pub(crate) description: Option<CommandDescription>,
    pub(crate) choice_changers: Vec<CommandId>,
    pub(crate) requires_arguments: bool,
    pub(crate) hide_when_unavailable: bool,
    pub(crate) fit: Option<CommandFit>,
    pub(crate) relevance: Option<CommandRelevance>,
}
