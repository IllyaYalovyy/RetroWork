//! The running platform: resolved modules, their contributions and the shell.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, PoisonError},
    time::{Duration, Instant},
};

use retrowork_host::{
    Route,
    files::Files,
    place::Place,
    work::{Question, Works},
};
use serde_json::Value;

use crate::{
    activation::ActivationContext,
    command::{CommandContext, CommandError, CommandSpec, RegisteredCommand},
    computer::DescribeComputer,
    contribution::{Contributions, OpenRequest, ViewLocation},
    core::{CoreModule, VIEW_MESSAGES, VIEW_OUTPUT},
    document_file::{CreateFile, FindNewPath},
    groups::{EditorGroup, GroupId, SplitAxis},
    guard::{ModuleFailure, caught, core_id},
    host::{Routes, Started, Unheard},
    id::{CommandId, DocumentId, DocumentKind, ModuleId, ViewId},
    layout::DockLayout,
    model::{ViewContent, ViewEvent},
    module::{
        ActivationError, Module, ModuleDirectory, ModuleManifest, ModuleReport, ModuleState,
        PLATFORM_API_VERSION, RejectReason,
    },
    own_log::{Watched, complain},
    path_list::PathList,
    persistence::{Writer, wake},
    program_questions::ProgramQuestions,
    recovery::{
        self, AdoptDrafts, Adopted, Fate, FinishedEdit, MAX_RECOVERY_BYTES, Notice,
        RECOVERY_INTERVAL, RecoveredText, SessionFiles, SharedFiles, Snapshot, StoredDocument,
    },
    resolve::resolve,
    services::{ServiceAccess, Services},
    settings::{Setting, Settings},
    shell::{DETACHED_RESOURCE_PREFIX, Document, NameRequest, PathRequest, Shell, ShellRequest},
    state::{
        LoadOutcome, PersistedDocument, PersistedSplit, PersistedState, STATE_SCHEMA_VERSION,
        StateStore,
    },
    text::Tone,
    workspace_edit::{EditJournals, ForgetEdit, RecoveredEdits},
};

/// Most commands one user action may chain through `Shell::run_command`.
const MAX_CHAINED_REQUESTS: usize = 32;

/// What a view event is aimed at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewTarget {
    /// A docked view.
    View(ViewId),
    /// An open document, independent of its tab position.
    Document(DocumentId),
}

impl From<ViewId> for ViewTarget {
    fn from(view: ViewId) -> Self {
        Self::View(view)
    }
}

impl From<DocumentId> for ViewTarget {
    fn from(document: DocumentId) -> Self {
        Self::Document(document)
    }
}

/// Collects modules and the state store, then builds a [`Platform`].
#[derive(Default)]
pub struct PlatformBuilder {
    /// Each with a name for the time before its manifest is known.
    modules: Vec<(&'static str, Box<dyn Module>)>,
    state: Option<PathBuf>,
    recovery: Option<PathBuf>,
    user_settings: Option<PathBuf>,
    start_empty: bool,
    place: Option<Box<dyn FnOnce(Works) -> Place>>,
    project: Option<(String, Route)>,
}

/// The way to a project whose files are at the place of the user's own ones. Tests go
/// through a helper instead if `RETROWORK_TEST_HELPER` has the time that each way takes, in
/// milliseconds.
fn beside(place: &Place) -> Route {
    #[cfg(feature = "test-support")]
    if let Ok(delay) = std::env::var("RETROWORK_TEST_HELPER") {
        let delay = Duration::from_millis(delay.parse().expect("a number of milliseconds"));
        let helper = retrowork_host::Connection::loopback(place.clone(), delay);
        return Route::Helper(helper.expect("a helper starts"));
    }
    Route::Here(place.clone())
}

impl PlatformBuilder {
    /// A builder with no modules and no files.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a module. Order does not affect the result, except that the
    /// first of two modules with the same id wins.
    pub fn module<M: Module + 'static>(mut self, module: M) -> Self {
        let name = std::any::type_name::<M>();
        self.modules.push((name, Box::new(module)));
        self
    }

    /// Registers a module that is already boxed.
    pub fn boxed_module(mut self, module: Box<dyn Module>) -> Self {
        self.modules.push(("A module", module));
        self
    }

    /// Has `place` make the place of the user's own files, which are those of this
    /// computer otherwise. It is given the works of all modules.
    pub fn place(mut self, place: impl FnOnce(Works) -> Place + 'static) -> Self {
        self.place = Some(Box::new(place));
        self
    }

    /// Uses `files` in place of those of this computer, whose programs still run.
    pub fn files(self, files: Files) -> Self {
        self.place(move |works| Place::with_files(files, works))
    }

    /// Finds the files and programs of the project at the end of `route`, on a computer
    /// that the user calls `name`. Without one they are where the user's own files are.
    pub fn project(mut self, name: impl Into<String>, route: Route) -> Self {
        self.project = Some((name.into(), route));
        self
    }

    /// Restores the state of the last session from `file` after activation and
    /// saves it there after every change.
    pub fn state_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.state = Some(file.into());
        self
    }

    /// Starts without the documents and projects of the last session. The
    /// state is still read, so the layout and what modules keep across
    /// sessions, such as recently used projects, stay, and it is still saved.
    pub fn start_empty(mut self) -> Self {
        self.start_empty = true;
        self
    }

    /// Keeps the unsaved text of documents in a file of this session in
    /// `directory` while they are edited, and offers what interrupted
    /// sessions left there. Edits across files keep there what it takes to undo
    /// them after a crash. Several live sessions may share the directory.
    pub fn recovery_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.recovery = Some(directory.into());
        self
    }

    /// Reads the user's settings from `file` once every module is active
    /// and whenever it changes. The file need not exist.
    pub fn user_settings(mut self, file: impl Into<PathBuf>) -> Self {
        self.user_settings = Some(file.into());
        self
    }

    /// Resolves dependencies, activates accepted modules in order, reads
    /// the settings files and restores persisted state.
    pub fn build(self) -> Platform {
        let mut shell = Shell::default();
        let restore_documents = Rc::default();
        let core = CoreModule {
            output: Rc::clone(shell.output()),
            restore_documents: Rc::clone(&restore_documents),
        };
        let mut modules: Vec<(_, Box<dyn Module>)> = vec![("Core", Box::new(core))];
        modules.extend(self.modules);
        let mut works = Works::default();
        crate::works(&mut works);
        // A module that panics here is not started.
        let mut broken = BTreeMap::new();
        for (index, (_, module)) in modules.iter().enumerate() {
            if let Err(reason) = caught(|| module.works(&mut works)) {
                broken.insert(index, reason);
            }
        }
        let session_files = SharedFiles::default();
        if let Some(directory) = &self.recovery {
            works
                .share(EditJournals::in_folder(directory))
                .share(Arc::clone(&session_files));
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "all works get their place from here"
        )]
        let place = match self.place {
            Some(place) => place(works),
            None => Place::this_computer(works),
        };
        let files = Files::clone(place.files());
        let project = match self.project {
            Some((name, route)) => {
                shell.name_computer(name);
                route
            }
            None => beside(&place),
        };
        let own = Route::Here(place);

        let manifests: Vec<_> = (modules.iter().enumerate())
            .map(|(index, (name, module))| {
                caught(|| module.manifest()).unwrap_or_else(|reason| {
                    broken.insert(index, format!("{name}: {reason}"));
                    let version = semver::Version::new(0, 0, 0);
                    let mut unknown = ModuleManifest::bundled("unknown", name, version);
                    let id = format!("unknown.module-{index}");
                    unknown.id = ModuleId::new(&id).expect("a valid id");
                    unknown
                })
            })
            .collect();
        let resolution = resolve(&manifests, &PLATFORM_API_VERSION);
        let mut first_registration = BTreeMap::new();
        for (index, manifest) in manifests.iter().enumerate() {
            first_registration.entry(&manifest.id).or_insert(index);
        }
        let mut states: BTreeMap<usize, ModuleState> = resolution
            .rejected
            .into_iter()
            .map(|(index, reason)| (index, ModuleState::Rejected(reason)))
            .collect();
        states.extend(broken.into_iter().map(|(index, reason)| {
            let reason = RejectReason::ActivationFailed(reason);
            (index, ModuleState::Rejected(reason))
        }));

        let started = Started::new(Routes {
            project,
            own,
            unheard: Unheard::default(),
        });
        let mut services = Services::new(started);
        let names = (manifests.iter()).map(|it| (it.id.clone(), it.name.clone()));
        services.guard().name_modules(names.collect());
        let directory = Rc::new(ModuleDirectory::new(Arc::clone(services.guard())));
        services.insert_erased(
            core_id(),
            std::any::TypeId::of::<ModuleDirectory>(),
            Rc::clone(&directory) as Rc<dyn std::any::Any>,
        );
        let settings = Rc::new(Settings::new(self.user_settings));
        let core = core_id();
        services.insert_erased(
            core.clone(),
            std::any::TypeId::of::<Settings>(),
            Rc::clone(&settings) as Rc<dyn std::any::Any>,
        );
        services.manage(core.clone(), Rc::clone(&settings) as _);
        let mut contributions = Contributions::default();

        // The core module (index 0) defines the menus and views every other
        // module may refer to, so it goes first whatever its id sorts as. It
        // has no dependencies, so moving it keeps the order valid.
        let mut order = resolution.order;
        order.sort_by_key(|&index| index != 0);
        for index in order {
            if states.contains_key(&index) {
                continue;
            }
            let manifest = &manifests[index];
            // A dependency can still fail during its own activation.
            let failed_dependency = manifest.dependencies.iter().find(|dependency| {
                matches!(
                    states.get(&first_registration[&dependency.id]),
                    Some(ModuleState::Rejected(_))
                )
            });
            if let Some(dependency) = failed_dependency {
                states.insert(
                    index,
                    ModuleState::Rejected(RejectReason::DependencyUnavailable(
                        dependency.id.clone(),
                    )),
                );
                continue;
            }

            let mut cx = ActivationContext::new(manifest, &contributions, &services);
            let guard = cx.guard();
            let outcome = guard.run(|| modules[index].1.activate(&mut cx));
            let outcome = outcome.unwrap_or_else(|reason| Err(ActivationError(reason)));
            match outcome.and_then(|()| cx.validate()) {
                Ok(commits) => {
                    let ActivationContext {
                        staged,
                        staged_services,
                        staged_registrations,
                        staged_resources,
                        read_only_source_roots,
                        ..
                    } = cx;
                    services.register_module(manifest);
                    contributions.merge(staged);
                    shell.protect_source_roots(read_only_source_roots);
                    for (type_id, service) in staged_services {
                        services.insert_erased(manifest.id.clone(), type_id, service);
                    }
                    for resource in staged_resources {
                        services.manage(manifest.id.clone(), resource);
                    }
                    for commit in staged_registrations {
                        if let Ok(resource) = guard.call(commit) {
                            services.manage(manifest.id.clone(), resource);
                        }
                    }
                    for (point, commit) in commits {
                        let _ = point.call(commit);
                    }
                    states.insert(index, ModuleState::Active);
                }
                Err(error) => {
                    for resource in cx.staged_resources.drain(..).rev() {
                        let _ = caught(|| resource.shutdown());
                    }
                    states.insert(
                        index,
                        ModuleState::Rejected(RejectReason::ActivationFailed(error.0)),
                    );
                }
            }
        }

        let reports: Vec<ModuleReport> = manifests
            .into_iter()
            .enumerate()
            .map(|(index, manifest)| ModuleReport {
                manifest,
                state: states
                    .remove(&index)
                    .expect("every module is accepted or rejected"),
            })
            .collect();
        directory.set(reports);
        let access = services.access(Some(&core));
        settings.start(&files, &access.own_host(), access.host(), &mut shell);
        let restore_documents = restore_documents.take();

        let mut platform = Platform {
            modules: directory,
            contributions,
            services,
            shell,
            store: self.state.map(|path| StateStore::new(&files, path)),
            state_writer: None,
            last_save_error: None,
            recovery: Recovery::default(),
            shutting_down: Cell::new(false),
            restore_documents,
            retained_sessions: BTreeMap::new(),
            restoring: RestoredDocuments::default(),
        };
        platform.report_modules();
        let docked = (ViewLocation::DOCKS.into_iter())
            .flat_map(|location| platform.contributions.views(location))
            .cloned()
            .collect();
        platform.shell.dock_views(docked);
        let sources = platform.contributions.views(ViewLocation::Output);
        (platform.shell).set_output_sources(sources.into_iter().cloned().collect());
        let items = &platform.contributions.toolbar;
        let filled = (platform.contributions.toolbar_groups.iter()).filter(|group| {
            items
                .iter()
                .any(|item| item.group.as_ref() == Some(&group.id))
        });
        (platform.shell).offer_profiles(
            platform.contributions.profiles.clone(),
            filled.cloned().collect(),
        );
        platform.restore_state(!self.start_empty);
        if let Some(directory) = &self.recovery {
            platform.start_recovery(&files, directory, session_files);
        }
        if let Some(store) = platform.store.take()
            && !store.is_read_only()
        {
            match Writer::state(store, platform.services.inbox().clone()) {
                Ok(writer) => platform.state_writer = Some(writer),
                Err(error) => platform
                    .shell
                    .output()
                    .append(format!("Cannot start state writer: {error}"), Tone::Error),
            }
        }
        (platform.host())
            .ask(DescribeComputer, |computer, cx| {
                cx.shell.describe_computer(computer)
            })
            .detach();
        platform
    }
}

/// Unsaved text kept for crash recovery, and the user's choice about the text
/// an interrupted session left behind.
#[derive(Default)]
struct Recovery {
    writer: Option<Writer<Snapshot>>,
    /// The locked files, shared with the writer. Emptied once shutdown has
    /// flushed, so the locks are released before the platform is gone.
    files: SharedFiles,
    /// What ended sessions have left, until the platform takes it over.
    found: Rc<RefCell<Option<Adopted>>>,
    /// Every document of the adopted files, in file order.
    stored: Vec<Stored>,
    /// How many files were adopted.
    adopted: usize,
    /// The user has not yet chosen between restore and discard.
    undecided: bool,
    /// The offer was handed to the front end.
    offered: bool,
    /// The user has asked for a new window and knows that it restores the texts.
    is_agreed: bool,
    /// Draft copies that were written, or failed, and that nobody has looked at.
    exports: Rc<RefCell<Vec<Export>>>,
    /// Documents already reported as too large to protect.
    too_large: BTreeSet<DocumentId>,
    /// A snapshot was submitted, so later ones must be written even if empty.
    written: bool,
    last_error: Option<String>,
}

/// One document an interrupted session left, and what happened to it here.
struct Stored {
    /// The position of the adopted file that holds it.
    file: usize,
    document: Arc<StoredDocument>,
    progress: Progress,
}

/// How far one stored document has come in this session.
enum Progress {
    /// Offered, or the user has not answered yet.
    Offered,
    /// Sent to the open document with this identity, which has not accepted it.
    Sent(RecoveredText, DocumentId),
    /// Not restored, as its file cannot be opened or edited; holds why. The text stays
    /// stored and can be saved to a new file.
    Refused(String),
    /// Being written to a new file; failure returns it to `Refused`.
    Exporting(String),
    /// Installed in, or found already saved by, this open document.
    Accepted(DocumentId),
    /// Saved or discarded by the user; its copy can go.
    Resolved,
}

/// What came of writing a draft to a new file.
struct Export {
    draft: usize,
    path: PathBuf,
    result: Result<(), String>,
}

/// Documents whose unsaved text survived an interrupted session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryOffer {
    /// The resources of the documents, in the order they were open.
    pub documents: Vec<String>,
}

/// A recovered draft that restoring refused because its path can no longer
/// be opened as the document it was written for, for example because it now
/// opens as a different file. Its text is kept and can be saved to a new file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedDraft {
    /// Names the draft in [`Platform::save_draft_copy`].
    pub id: usize,
    /// The path the draft was written for.
    pub resource: String,
    /// Why the text cannot go to that path any more.
    pub reason: String,
}

/// A running application: active modules, their contributions and services,
/// and the shell state a front end draws.
pub struct Platform {
    modules: Rc<ModuleDirectory>,
    contributions: Contributions,
    services: Services,
    shell: Shell,
    store: Option<StateStore>,
    state_writer: Option<Writer<PersistedState>>,
    last_save_error: Option<String>,
    recovery: Recovery,
    shutting_down: Cell<bool>,
    /// The core setting that decides whether `restore_state` reopens documents.
    restore_documents: Option<Setting<bool>>,
    /// Saved sessions of modules that are not loaded, kept for a later start.
    retained_sessions: BTreeMap<String, Value>,
    /// The documents reopened from the last session.
    restoring: RestoredDocuments,
}

/// The documents reopened from the last session and how many came back.
#[derive(Default)]
struct RestoredDocuments {
    /// Reopened documents whose content is still loading.
    loading: Vec<DocumentId>,
    restored: usize,
    skipped: usize,
}

impl Platform {
    /// A builder with no modules. The core module is always added when it builds.
    pub fn builder() -> PlatformBuilder {
        PlatformBuilder::new()
    }

    /// Every registered module, rejected and failed ones included, core first.
    pub fn modules(&self) -> Rc<Vec<ModuleReport>> {
        self.modules.reports()
    }

    /// Calls code of the module `owner`.
    #[cfg(feature = "test-support")]
    pub fn guard(&self, owner: &ModuleId) -> crate::ModuleGuard {
        self.services.guard().of(owner)
    }

    /// What the active modules contributed.
    pub fn contributions(&self) -> &Contributions {
        &self.contributions
    }

    /// The services modules offer each other, and the inbox.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The registered settings and their values in effect.
    pub fn settings(&self) -> Rc<Settings> {
        self.services
            .get::<Settings>()
            .expect("the platform registers the settings service")
    }

    /// Documents, active views, status, output and trace.
    pub fn shell(&self) -> &Shell {
        &self.shell
    }

    /// For the front end: recording input in the trace, taking focus requests.
    pub fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    /// Carries out requests queued through the shell and schedules session persistence.
    /// Returns and reports the first failure, discarding the remaining requests.
    pub fn flush_requests(&mut self) -> Result<(), CommandError> {
        if self.shutting_down.get() {
            return Err(CommandError::failed("platform is shutting down"));
        }
        let result = self.drain_requests();
        if let Err(error) = &result {
            self.report_failure("Shell request failed", error);
        }
        self.save_if_changed();
        result
    }

    fn report_modules(&mut self) {
        for report in self.modules.reports().iter() {
            match &report.state {
                ModuleState::Active => self
                    .shell
                    .trace_mut()
                    .record("module.activated", report.manifest.id.as_str()),
                ModuleState::Rejected(reason) => {
                    self.shell.trace_mut().record(
                        "module.rejected",
                        format!("{}: {reason}", report.manifest.id),
                    );
                    self.shell.output().append(
                        format!("Module `{}` was not loaded: {reason}.", report.manifest.id),
                        Tone::Warning,
                    );
                }
                // It tells of that itself.
                ModuleState::Failed(_) => {}
            }
        }
    }

    /// Runs `command` with the handler its module registered.
    ///
    /// Failures are returned and also made visible: an error line in the
    /// Output and the status text, both with the title of the command, and a
    /// `command.failed` trace event with its id.
    pub fn execute(
        &mut self,
        command: &CommandId,
        args: Option<&Value>,
    ) -> Result<(), CommandError> {
        let result = self.run(command, args);
        if let Err(error) = &result {
            let title = (self.contributions.command(command))
                .map_or(command.as_str(), |spec| spec.title.trim_end_matches('…'))
                .to_owned();
            self.report_failure_of(&title, &format!("Command `{command}` failed"), error);
        }
        self.save_if_changed();
        result
    }

    /// Gives the answer `name` to the command that asked for it with `request`.
    /// When the command refuses it, the user is asked again and told why.
    pub fn answer_name(&mut self, request: NameRequest, name: String) {
        let mut args = request.args.clone();
        args.insert("name".into(), name.clone().into());
        if let Err(error) = self.run(&request.command, Some(&args.into())) {
            let problem = error.to_string();
            self.shell.requests.clear();
            (self.shell).ask_name_again(NameRequest { name, ..request }, problem);
        }
        self.save_if_changed();
    }

    /// Lets the user choose a path on the computer that has the projects, in a list over
    /// the window. The dialogs of the desktop do not know that computer.
    pub fn choose_path(&mut self, request: PathRequest) {
        if let Some(paths) = self.services.get::<PathList>() {
            let mut cx = CommandContext {
                shell: &mut self.shell,
                services: self.services.access(None),
                args: None,
            };
            paths.open(request, &mut cx);
        }
    }

    /// The question of a program that the user has to answer next. It stays the same until
    /// [`answer_name`](Self::answer_name) or [`refuse_name`](Self::refuse_name) gets it.
    pub fn program_question(&self) -> Option<NameRequest> {
        self.services.get::<ProgramQuestions>()?.first()
    }

    /// Tells the command that wants to know of it that the user gave no answer to `request`.
    pub fn refuse_name(&mut self, request: NameRequest) {
        if let Some(command) = request.cancel {
            // It reports itself when it fails.
            let _ = self.execute(&command, Some(&request.args.into()));
        }
    }

    /// Runs `command` and what its handler asks for.
    fn run(&mut self, command: &CommandId, args: Option<&Value>) -> Result<(), CommandError> {
        let _watched = Watched::start(command);
        self.run_handler(command, args)?;
        self.drain_requests()?;
        (self.shell.trace_mut()).record("command.executed", command.as_str());
        Ok(())
    }

    /// Returns why a command is unavailable, or `None` when it can run.
    /// Used by controls and checked again immediately before execution.
    pub fn command_disabled_reason(
        &self,
        command: &CommandId,
        args: Option<&Value>,
    ) -> Option<String> {
        if self.shutting_down.get() {
            return Some("platform is shutting down".into());
        }
        let Some(known) = self.contributions.commands.get(command) else {
            return Some(format!("unknown command `{command}`"));
        };
        let answer = self.ask_command(known, |services| match &known.availability {
            Some(check) => check(&self.shell, services, args),
            None => Ok(()),
        });
        answer
            .unwrap_or_else(|failure| Err(failure.to_string()))
            .err()
    }

    /// Calls code of `command` with the services of its module.
    fn ask_command<T>(
        &self,
        command: &RegisteredCommand,
        ask: impl FnOnce(&ServiceAccess<'_>) -> T,
    ) -> Result<T, ModuleFailure> {
        let services = self.services.access(Some(&command.spec.owner));
        services.guard().call(|| ask(&services))
    }

    /// Whether a menu should omit `command` now. `is_refused` says whether its
    /// availability check refuses it.
    pub fn command_hidden(&self, command: &CommandId, is_refused: bool) -> bool {
        let Some(command) = self.contributions.commands.get(command) else {
            return false;
        };
        let is_relevant = command.relevance.as_ref().is_none_or(|is_relevant| {
            self.ask_command(command, |services| is_relevant(&self.shell, services))
                .unwrap_or(true)
        });
        !is_relevant || is_refused && command.hide_when_unavailable
    }

    /// Whether a context menu should omit `command` with `args` now. `is_refused` says
    /// whether its availability check refuses it.
    pub fn command_hidden_in_context(
        &self,
        command: &CommandId,
        args: Option<&Value>,
        is_refused: bool,
    ) -> bool {
        let known = self.contributions.commands.get(command);
        let fits = known.is_none_or(|command| {
            (command.fit.as_ref()).is_none_or(|fits| {
                self.ask_command(command, |services| fits(&self.shell, services, args))
                    .unwrap_or(true)
            })
        });
        !fits || self.command_hidden(command, is_refused)
    }

    /// The commands that change what `command` chooses from, without those that
    /// are hidden now.
    pub fn choice_changers(&self, command: &CommandId) -> Vec<&CommandSpec> {
        let commands = &self.contributions.commands;
        let changers = commands
            .get(command)
            .map(|command| &command.choice_changers);
        (changers.into_iter().flatten())
            .filter_map(|changer| Some(&commands.get(changer)?.spec))
            .filter(|spec| {
                let is_refused = self.command_disabled_reason(&spec.id, None).is_some();
                !self.command_hidden(&spec.id, is_refused)
            })
            .collect()
    }

    /// What running `command` now would do, or `None` for a command that
    /// does not describe itself or whose module failed.
    pub fn command_description(&self, command: &CommandId) -> Option<String> {
        let command = self.contributions.commands.get(command)?;
        let describe = command.description.as_ref()?;
        self.ask_command(command, |services| describe(&self.shell, services))
            .ok()
    }

    /// Whether what `command` switches on and off is on, or `None` for a
    /// command that is not a switch or whose module failed.
    pub fn command_checked(&self, command: &CommandId) -> Option<bool> {
        let command = self.contributions.commands.get(command)?;
        let is_on = command.checked.as_ref()?;
        self.ask_command(command, |_| is_on(&self.shell)).ok()
    }

    /// The values a choosing command can run with now, or `None` for a
    /// command that is not a choice.
    pub fn command_choices(&self, command: &CommandId) -> Option<Vec<crate::command::Choice>> {
        let command = self.contributions.commands.get(command)?;
        let list = command.choices.as_ref()?;
        let choices = self.ask_command(command, |services| list(&self.shell, services));
        Some(choices.unwrap_or_default())
    }

    fn run_handler(
        &mut self,
        command: &CommandId,
        args: Option<&Value>,
    ) -> Result<(), CommandError> {
        let (owner, handler) = self
            .contributions
            .commands
            .get(command)
            .map(|command| (command.spec.owner.clone(), Rc::clone(&command.handler)))
            .ok_or_else(|| CommandError::UnknownCommand(command.clone()))?;
        if let Some(reason) = self.command_disabled_reason(command, args) {
            return Err(CommandError::failed(reason));
        }
        let mut cx = CommandContext {
            shell: &mut self.shell,
            services: self.services.access(Some(&owner)),
            args,
        };
        cx.services.guard().call(|| handler(&mut cx))?
    }

    fn report_failure(&mut self, what: &str, error: &CommandError) {
        self.report_failure_of(what, what, error);
    }

    /// Reports a failure of what the user knows as `title`. The trace has `what`.
    fn report_failure_of(&mut self, title: &str, what: &str, error: &CommandError) {
        // Requests queued by a failed handler must not leak into the next action.
        self.shell.requests.clear();
        let traced = format!("{what}: {error}");
        self.shell.trace_mut().record("command.failed", traced);
        self.shell.report_failure(format!("{title}: {error}"));
    }

    /// Carries out what handlers queued on the shell.
    fn drain_requests(&mut self) -> Result<(), CommandError> {
        let mut handled = 0;
        while let Some(request) = self.shell.requests.pop_front() {
            handled += 1;
            if handled > MAX_CHAINED_REQUESTS {
                return Err(CommandError::RunawayChain(MAX_CHAINED_REQUESTS));
            }
            match request {
                ShellRequest::FilesMoved(moves) => {
                    for (source, destination) in &moves {
                        for (owner, observer) in &self.contributions.document_observers {
                            observer.files_moved(
                                source,
                                destination,
                                &mut CommandContext {
                                    shell: &mut self.shell,
                                    services: self.services.access(Some(owner)),
                                    args: None,
                                },
                            );
                        }
                    }
                }
                ShellRequest::WorkspaceFilesEdited(paths) => {
                    for (owner, observer) in &self.contributions.document_observers {
                        observer.workspace_files_edited(
                            &paths,
                            &mut CommandContext {
                                shell: &mut self.shell,
                                services: self.services.access(Some(owner)),
                                args: None,
                            },
                        );
                    }
                }
                ShellRequest::FilesReplaced(files) => {
                    for (owner, observer) in &self.contributions.document_observers {
                        observer.files_replaced(
                            &files,
                            &mut CommandContext {
                                shell: &mut self.shell,
                                services: self.services.access(Some(owner)),
                                args: None,
                            },
                        );
                    }
                }
                ShellRequest::DocumentsReloaded(paths) => {
                    for path in &paths {
                        for (owner, observer) in &self.contributions.document_observers {
                            observer.document_reloaded(
                                path,
                                &mut CommandContext {
                                    shell: &mut self.shell,
                                    services: self.services.access(Some(owner)),
                                    args: None,
                                },
                            );
                        }
                    }
                }
                ShellRequest::DocumentSaveFinished {
                    path,
                    aliases,
                    succeeded,
                } => {
                    for (owner, observer) in &self.contributions.document_observers {
                        observer.document_save_finished(
                            &path,
                            &aliases,
                            succeeded,
                            &mut CommandContext {
                                shell: &mut self.shell,
                                services: self.services.access(Some(owner)),
                                args: None,
                            },
                        );
                    }
                }
                ShellRequest::ConfirmedAction(owner, action) => {
                    let mut cx = CommandContext {
                        shell: &mut self.shell,
                        services: self.services.access(owner.as_ref()),
                        args: None,
                    };
                    cx.services.guard().call(|| action(&mut cx))??;
                }
                ShellRequest::DocumentEvent { document, event } => {
                    let Some(doc) = self.shell.document(document) else {
                        continue;
                    };
                    let provider = doc.provider.clone();
                    let owner = doc.owner.clone();
                    provider.handle(
                        event,
                        &mut CommandContext {
                            shell: &mut self.shell,
                            services: self.services.access(Some(&owner)),
                            args: None,
                        },
                    )?;
                }
                ShellRequest::OpenDocument {
                    kind,
                    resource,
                    event,
                    is_exact,
                    showing,
                } => {
                    // A jump goes to a place of its own.
                    let as_left = !showing.is_in_place();
                    let index = self.load_document(&kind, &resource, as_left, is_exact)?;
                    let id = self.shell.documents()[index].id;
                    if !showing.is_look() {
                        self.shell.keep_document(id);
                    }
                    if !(showing.is_in_place() && self.shell.activate_in_front(id)) {
                        if showing.is_look() {
                            self.shell.show_preview(index);
                        } else {
                            self.shell.activate_document(index);
                        }
                    }
                    // A preview closes the one before it, which moves the others.
                    if let Some(event) = event
                        && let Some(document) = self.shell.document(id)
                    {
                        let provider = Rc::clone(&document.provider);
                        let owner = document.owner.clone();
                        provider.handle(
                            event,
                            &mut CommandContext {
                                shell: &mut self.shell,
                                services: self.services.access(Some(&owner)),
                                args: None,
                            },
                        )?;
                    }
                }
                ShellRequest::HoldDocument { host, kind, path } => {
                    let resource = path
                        .to_str()
                        .ok_or_else(|| CommandError::failed("This file path is not UTF-8"))?;
                    if self.shell.document(host).is_some() {
                        let index = self.load_document(&kind, resource, false, true)?;
                        self.shell.hold(host, self.shell.documents()[index].id);
                    }
                }
                ShellRequest::ShowView(view, context) => {
                    if !self.activate_view_with_context(&view, context) {
                        return Err(CommandError::Failed(format!("unknown view `{view}`")));
                    }
                }
                ShellRequest::RunCommand { command, args } => {
                    self.run_handler(&command, args.as_ref())?;
                    self.shell
                        .trace_mut()
                        .record("command.executed", command.as_str());
                }
            }
        }
        Ok(())
    }

    /// Opens `resource` as a document of `kind` when it is not open, and brings
    /// it to the front.
    fn open_document(
        &mut self,
        kind: &DocumentKind,
        resource: &str,
        as_left: bool,
        is_exact: bool,
    ) -> Result<usize, CommandError> {
        let index = self.load_document(kind, resource, as_left, is_exact)?;
        self.shell.activate_document(index);
        Ok(index)
    }

    /// Finds the open document for `resource`, or opens it without showing it. One that
    /// could not be loaded is opened again in its place. With `as_left` it is as it was
    /// when the user closed it. See [`OpenRequest::is_exact`] for the last one.
    fn load_document(
        &mut self,
        kind: &DocumentKind,
        resource: &str,
        as_left: bool,
        is_exact: bool,
    ) -> Result<usize, CommandError> {
        let (owner, factory) = self
            .contributions
            .document_factories
            .get(kind)
            .map(|(owner, factory)| (owner.clone(), Rc::clone(factory)))
            .ok_or_else(|| {
                CommandError::Failed(format!("no module can open documents of kind `{kind}`"))
            })?;
        let resource = factory.identify(resource)?;
        let known = self.shell.find_document(kind, &resource);
        if let Some(index) = known
            && !matches!(
                self.shell.documents()[index].provider.loaded(),
                Some(Err(_))
            )
        {
            return Ok(index);
        }
        let backing_file = factory.backing_file(&resource);
        if let Some(path) = &backing_file
            && let Some(reason) = self.shell.file_reservation_reason(path, None)
        {
            return Err(CommandError::failed(format!(
                "Cannot open {}: {reason}",
                path.display()
            )));
        }
        let id = match known {
            Some(index) => self.shell.documents()[index].id,
            None => self.shell.new_document_id(),
        };
        let request = OpenRequest {
            document: id,
            resource: &resource,
            is_exact,
        };
        let mut cx = CommandContext {
            shell: &mut self.shell,
            services: self.services.access(Some(&owner)),
            args: None,
        };
        let opened = factory.open(&request, &mut cx)?;
        let state = as_left.then(|| self.shell.closed.state(kind, &resource));
        if let Some(state) = state.flatten() {
            opened.provider.restore_state(state);
        }
        if let Some(index) = known {
            self.shell.replace_provider(index, opened.provider);
            return Ok(index);
        }
        Ok(self.shell.push_document(Document {
            id,
            resource_sequence: 0,
            kind: kind.clone(),
            resource,
            title: opened.title,
            provider: opened.provider,
            owner,
            backing_file,
            opened_paths: Default::default(),
        }))
    }

    /// Forwards a user interaction to the provider of a view or document.
    pub fn view_event(
        &mut self,
        target: &ViewTarget,
        event: ViewEvent,
    ) -> Result<(), CommandError> {
        self.dispatch_view_event(target, |provider, cx| provider.handle(event, cx))
    }

    /// Forwards an event of a form like [`Self::view_event`]. The front end shows
    /// at the form why the provider refused it, so Output says nothing.
    pub fn form_event(
        &mut self,
        target: &ViewTarget,
        event: ViewEvent,
    ) -> Result<(), CommandError> {
        let result = self.deliver(target, |provider, cx| provider.handle(event, cx));
        if let Err(error) = &result {
            (self.shell.trace_mut()).record("form.refused", error.to_string());
        }
        self.save_if_changed();
        result
    }

    /// Delivers a batch of native source edits to the identified document.
    pub fn source_edits(
        &mut self,
        document: DocumentId,
        edits: &[crate::document_session::SourceEdit],
    ) -> Result<(), CommandError> {
        self.dispatch_view_event(&ViewTarget::Document(document), |provider, cx| {
            provider.source_edits(edits, cx)
        })
    }

    fn dispatch_view_event(
        &mut self,
        target: &ViewTarget,
        deliver: impl FnOnce(
            &dyn crate::ViewProvider,
            &mut CommandContext<'_>,
        ) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        let result = self.deliver(target, deliver);
        if let Err(error) = &result {
            let title = match target {
                ViewTarget::View(view) => {
                    (self.contributions.view(view)).map(|spec| spec.title.clone())
                }
                ViewTarget::Document(id) => {
                    (self.shell.document(*id)).map(|document| document.title.clone())
                }
            };
            let what = "View event failed";
            self.report_failure_of(title.as_deref().unwrap_or(what), what, error);
        }
        self.save_if_changed();
        result
    }

    /// Hands an event to the provider of `target` and carries out what that
    /// asked for.
    fn deliver(
        &mut self,
        target: &ViewTarget,
        deliver: impl FnOnce(
            &dyn crate::ViewProvider,
            &mut CommandContext<'_>,
        ) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        if self.shutting_down.get() {
            return Err(CommandError::failed("platform is shutting down"));
        }
        let provider = match target {
            ViewTarget::View(view) => self.contributions.view(view).and_then(|spec| {
                self.contributions
                    .view_provider(view)
                    .map(|provider| (spec.owner.clone(), Rc::clone(provider)))
            }),
            ViewTarget::Document(id) => self
                .shell
                .document(*id)
                .map(|document| (document.owner.clone(), Rc::clone(&document.provider))),
        };
        match provider {
            Some((owner, provider)) => deliver(
                provider.as_ref(),
                &mut CommandContext {
                    shell: &mut self.shell,
                    services: self.services.access(Some(&owner)),
                    args: None,
                },
            )
            .and_then(|()| self.drain_requests()),
            None => Err(CommandError::Failed(format!(
                "no such view target: {target:?}"
            ))),
        }
    }

    /// Whether active plugins have requested clicks in the source gutter.
    pub fn has_gutter_handlers(&self) -> bool {
        !self.shutting_down.get() && !self.contributions.gutter_handlers.is_empty()
    }

    /// Delivers a primary click from the gutter to registered plugins. Stale
    /// clicks, closed or inactive documents, and out-of-range lines are ignored.
    pub fn gutter_click(&mut self, click: crate::GutterClick) {
        if !self.has_gutter_handlers()
            || !self
                .shell
                .active_document()
                .filter(|document| document.id == click.document)
                .and_then(|document| document.provider.session())
                .is_some_and(|session| session.accepts_gutter_line(click.revision, click.line))
        {
            return;
        }
        self.shell.trace_mut().record(
            "gutter.clicked",
            format!("line {} revision {}", click.line, click.revision),
        );
        let mut errors = Vec::new();
        for (owner, handler) in &self.contributions.gutter_handlers {
            let pending = self.shell.requests.len();
            let mut cx = CommandContext {
                shell: &mut self.shell,
                services: self.services.access(Some(owner)),
                args: None,
            };
            let called = cx.services.guard().call(|| handler(click, &mut cx));
            if let Err(error) = called.unwrap_or_else(|failure| Err(failure.into())) {
                self.shell.requests.truncate(pending);
                errors.push(error);
            }
        }
        if let Err(error) = self.drain_requests() {
            errors.push(error);
        }
        for error in errors {
            self.report_failure("Gutter click failed", &error);
        }
        self.save_if_changed();
    }

    /// Current content of a view.
    pub fn view_content(&self, view: &ViewId) -> Option<ViewContent> {
        self.contributions
            .view_provider(view)
            .map(|provider| provider.content(&self.shell))
    }

    /// Current content of the identified open document.
    pub fn document_content(&self, id: DocumentId) -> Option<ViewContent> {
        self.shell
            .document(id)
            .map(|document| document.provider.content(&self.shell))
    }

    /// Brings a docked view to the front of its dock, or shows a source of the Output
    /// pane. Returns `false` for an unknown view.
    pub fn activate_view(&mut self, view: &ViewId) -> bool {
        self.activate_view_with_context(view, None)
    }

    fn activate_view_with_context(
        &mut self,
        view: &ViewId,
        context: Option<crate::NativeValue>,
    ) -> bool {
        if self.shutting_down.get() {
            return false;
        }
        let Some(spec) = self.contributions.view(view) else {
            return false;
        };
        let location = self.shell.dock_of(view).unwrap_or(spec.location);
        self.shell.set_active_view(location, view.clone());
        if location == ViewLocation::Output {
            let pane = ViewId::literal(VIEW_OUTPUT);
            return self.activate_view_with_context(&pane, context);
        }
        self.shell.set_dock_visible(location, true);
        self.shell.use_dock(location);
        self.shell.set_view_context(location, context);
        self.save_if_changed();
        true
    }

    /// Takes the tab of `view` out of its dock, as
    /// [`Shell::close_view_tab`] describes.
    pub fn close_view(&mut self, view: &ViewId) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.close_view_tab(view);
        self.save_if_changed();
    }

    /// Puts `view` into the dock at `to`, as dropping its tab there does, and
    /// saves state. It takes the place of the tab `at`, or comes after the last
    /// one, and is in front then.
    pub fn move_view(&mut self, view: &ViewId, to: ViewLocation, at: Option<&ViewId>) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.move_view(view, to, at);
        self.save_if_changed();
    }

    /// Records the size a front end gave the dock at `location`, once the
    /// user has finished resizing it. The size is kept within the dock's
    /// limits and saved with the session.
    pub fn set_dock_size(&mut self, location: ViewLocation, size: f32) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.set_dock_size(location, size);
        self.save_if_changed();
    }

    /// Closes the dialog opened by showing a view of [`ViewLocation::Dialog`].
    pub fn close_dialog(&mut self) {
        self.shell.close_dialog();
    }

    /// Activates an open document. A closed identity has no effect.
    pub fn activate_document(&mut self, id: DocumentId) {
        if self.shutting_down.get() {
            return;
        }
        if let Some(index) = self.shell.document_index(id) {
            self.shell.activate_document(index);
        }
        self.save_if_changed();
    }

    /// Tells which part of the document `host` the user works in, such as a file
    /// of a review: commands act on it. `None` stands for `host` itself.
    pub fn focus_held_document(&mut self, host: DocumentId, document: Option<DocumentId>) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.focus_held_document(host, document);
        self.save_if_changed();
    }

    /// Lets the modules follow the caret of an editor once it rests after a
    /// move. Called by the front end, which has told the shell where it is.
    pub fn caret_rested(&mut self) {
        if !self.shutting_down.get() {
            self.save_if_changed();
        }
    }

    /// Lets the modules know whether the user works in the window or in another
    /// one. Called by the front end when that changes.
    pub fn window_activated(&mut self, is_active: bool) {
        self.shell.window_active = is_active;
        if !self.shutting_down.get() {
            self.save_if_changed();
        }
    }

    /// Gives `group` the focus and brings `id` to its front, as a click on the
    /// tab does, and saves state. Closed groups and documents have no effect.
    pub fn activate_tab(&mut self, group: GroupId, id: DocumentId) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.activate_tab(group, id);
        self.save_if_changed();
    }

    /// Moves the tab of `id` from one group to another or within its own, as
    /// dropping it there does, and saves state. It takes the place of the tab
    /// `at`, or comes after the last one, and is in front then.
    pub fn move_tab(&mut self, from: GroupId, id: DocumentId, to: GroupId, at: Option<DocumentId>) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.move_tab(from, id, to, at);
        self.save_if_changed();
    }

    /// Moves the tab of `id` into a second editor group in the direction of
    /// `axis`, as dropping it there does, and saves state. It does nothing with
    /// the only tab or when there are two groups.
    pub fn split_tab(&mut self, axis: SplitAxis, id: DocumentId) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.split_tab(axis, id);
        self.save_if_changed();
    }

    /// Gives `group` the focus, as a click in it does, and saves state.
    pub fn focus_group(&mut self, group: GroupId) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.focus_group(group);
        self.save_if_changed();
    }

    /// Closes the tab of `id` in `group`, as its close button does, and saves
    /// state. The document stays open while the other group shows it;
    /// otherwise unsaved edits are asked about first.
    pub fn close_tab(&mut self, group: GroupId, id: DocumentId) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.close_tab(group, id);
        self.save_if_changed();
    }

    /// Records the share of the document area that the first of two editor
    /// groups takes, once the user has finished dragging the divider between
    /// them, and saves state. The share keeps each group at least
    /// [`crate::groups::MIN_SHARE`].
    pub fn set_split_share(&mut self, share: f32) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.set_split_share(share);
        self.save_if_changed();
    }

    /// Closes the open document `id`, wherever it is shown, and saves state.
    pub fn close_document(&mut self, id: DocumentId) {
        if self.shutting_down.get() {
            return;
        }
        if let Some(index) = self.shell.document_index(id) {
            self.shell.close_document(index);
        }
        self.save_if_changed();
    }

    /// Answers a question once. Consent to discard never applies to newer edits
    /// or another tab.
    pub fn answer_confirmation(&mut self, confirmation: &crate::Confirmation, agreed: bool) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.answer_confirmation(confirmation, agreed);
        self.act_on_answer();
    }

    /// Answers the question about a document with unsaved edits by saving it.
    /// It closes once that is done, and stays open if the save fails.
    pub fn save_and_close(&mut self, confirmation: &crate::Confirmation) {
        if self.shutting_down.get() {
            return;
        }
        self.shell.save_and_close(confirmation);
        self.act_on_answer();
    }

    fn act_on_answer(&mut self) {
        if let Err(error) = self.drain_requests() {
            self.report_failure("Document action failed", &error);
        }
        self.save_if_changed();
    }

    /// The names of all works that a window can ask for.
    #[cfg(feature = "test-support")]
    pub fn names_of_works(&self) -> impl Iterator<Item = &'static str> {
        self.services.started().names_of_works().into_iter()
    }

    /// The computer that has the project, for questions of a front end.
    pub fn host(&self) -> crate::host::Host {
        self.services.access(None).host()
    }

    /// Runs completions posted to the inbox by background threads. Returns
    /// how many ran. Called by the front end when the inbox waker fires.
    pub fn pump(&mut self) -> usize {
        let started = Instant::now();
        let mut count = 0;
        while count < 32 && started.elapsed() < Duration::from_millis(4) {
            let Some(completion) = self.services.reader().pop() else {
                break;
            };
            count += 1;
            let owner = completion.owner.as_ref();
            let _watched = Watched::start(fmt::from_fn(|line| match owner {
                Some(owner) => write!(line, "A result for {owner}"),
                None => line.write_str("A result"),
            }));
            let mut cx = CommandContext {
                shell: &mut self.shell,
                services: self.services.access(owner),
                args: None,
            };
            cx.guarded(completion.apply);
            if let Err(error) = self.drain_requests() {
                self.report_failure("Background task failed", &error);
            }
        }
        if count > 0 {
            self.save_if_changed();
        }
        self.services.reader().wake_pending();
        count
    }

    /// The state that would be written by a save right now.
    pub fn persisted_state(&self) -> PersistedState {
        let mut positions = BTreeMap::new();
        let mut documents = Vec::new();
        let groups = self.shell.editor_groups();
        // One without a tab is opened again by the document that shows it.
        let tabs = groups.groups().iter().flat_map(EditorGroup::tabs);
        for document in tabs.filter_map(|id| self.shell.document(*id)) {
            if !document.provider.reopen_with_session() || positions.contains_key(&document.id) {
                continue;
            }
            positions.insert(document.id, documents.len());
            documents.push(PersistedDocument {
                kind: document.kind.to_string(),
                resource: document.resource.clone(),
                opened_paths: saved_open_paths(document),
                state: document.provider.persisted_state(),
            });
        }
        let saved = |id: Option<DocumentId>| id.and_then(|id| positions.get(&id).copied());
        let saved_tabs = |tabs: &[DocumentId]| -> Vec<usize> {
            (tabs.iter()).filter_map(|&id| saved(Some(id))).collect()
        };
        let split = groups.split().map(|(axis, share)| {
            let [first, second] = [0, 1].map(|index| &groups.groups()[index]);
            PersistedSplit {
                axis,
                share,
                tabs: [first, second].map(|group| saved_tabs(group.tabs())),
                active: [first, second].map(|group| saved(group.active())),
                second_focused: groups.focused().id() == second.id(),
            }
        });
        let (shown, profiles) = self.shell.kept_profiles();
        PersistedState {
            schema: STATE_SCHEMA_VERSION,
            documents,
            active_document: saved(groups.focused().active()),
            pinned: (groups.groups().iter())
                .map(|group| saved_tabs(group.pinned_tabs()))
                .collect(),
            split,
            active_views: (shown.front.iter())
                .chain(
                    (self.shell.active_view(ViewLocation::Output))
                        .map(|it| (&ViewLocation::Output, it)),
                )
                .map(|(location, view)| (location.as_str().to_owned(), view.to_string()))
                .collect(),
            window: self.shell.window_size(),
            begins_again: self.shell.restart_requested(),
            layout: serde_json::to_value(shown.layout).ok(),
            profiles: Some(profiles),
            modules: self
                .retained_sessions
                .clone()
                .into_iter()
                .chain(
                    (self.contributions.session_states.iter())
                        .map(|(owner, state)| (owner.to_string(), state.save())),
                )
                .collect(),
        }
    }

    /// Installs the front-end wake callback and signals already queued work.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        self.services.reader().set_waker(waker);
    }

    /// Waits for queued work in a front end without an event loop.
    pub fn wait(&self, timeout: Duration) -> bool {
        self.services.reader().wait(timeout)
    }

    /// Answers all questions about files and programs, and those that the answers
    /// lead to, for a test that has no window. Panics when `limit` passes before.
    #[cfg(feature = "test-support")]
    pub fn settle(&mut self, limit: Duration) {
        let end = Instant::now() + limit;
        loop {
            while self.pump() > 0 {}
            let questions = self.services.started().questions();
            if questions.is_empty() {
                return;
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "no answer to {questions:?}");
            self.wait(left);
        }
    }

    /// Carries out an edit across files that a test has made, and gives its end.
    ///
    /// # Panics
    ///
    /// When it has not ended within `limit`.
    #[cfg(feature = "test-support")]
    pub fn carry_out(
        &mut self,
        edit: crate::workspace_edit::WorkspaceEdit,
        how: crate::workspace_edit::How,
        limit: Duration,
    ) -> crate::workspace_edit::Finished {
        let end = Instant::now() + limit;
        let finished = Rc::new(RefCell::new(None));
        let set = Rc::clone(&finished);
        let mut cx = CommandContext {
            shell: &mut self.shell,
            services: self.services.access(None),
            args: None,
        };
        edit.carry_out(how, &mut cx, move |end, _| {
            set.replace(Some(end));
        });
        loop {
            while self.pump() > 0 {}
            if let Some(finished) = finished.take() {
                return finished;
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the edit has not ended");
            self.wait(left);
        }
    }

    /// A handle for explicit background flushes, including application shutdown.
    pub fn persistence(&self) -> Option<crate::Persistence> {
        (self.state_writer.is_some() || self.recovery.writer.is_some()).then(|| {
            crate::Persistence {
                state: self.state_writer.clone(),
                recovery: self.recovery.writer.clone(),
            }
        })
    }

    /// Stops modules and hands persistence and cleanup to the front end without waiting.
    /// The front end must stop accepting input before calling this.
    pub fn begin_shutdown(&self) -> Option<crate::Shutdown> {
        if !self.shutting_down.get() {
            // Cursor moves reach documents without a platform turn, and
            // modules forget their sessions when they stop.
            if let Some(writer) = &self.state_writer {
                writer.submit(self.persisted_state());
            }
        }
        let mut routes = None;
        let workers = if !self.shutting_down.replace(true) {
            self.services.reader().close();
            for document in self.shell.documents() {
                if let Some(session) = document.provider.session() {
                    session.clear_gutter();
                }
            }
            let workers = self.services.shutdown();
            routes = self.services.started().close();
            workers
        } else {
            Vec::new()
        };
        let persistence = self.persistence();
        (persistence.is_some() || !workers.is_empty() || routes.is_some()).then_some(
            crate::Shutdown {
                persistence,
                workers,
                routes,
            },
        )
    }

    /// Kills all programs that still run on this computer, for a front end that
    /// exits without waiting for the end of the shutdown. Returns false while one is
    /// just being started, as it can only be killed after that. Never waits.
    pub fn kill_programs(&self) -> bool {
        self.services.started().kill_programs()
    }

    /// Ends a turn: closes restored documents that failed to load, tells
    /// document observers, then saves state and recovery text that changed.
    fn save_if_changed(&mut self) {
        for problem in self.services.started().unheard().take() {
            self.shell.report_failure(problem);
        }
        if let Some(found) = self.recovery.found.take() {
            self.offer_recovered(found);
        }
        self.close_failed_restores();
        self.shell.finish_closing();
        self.shell.keep_edited_preview();
        if self.shell.is_view_shown(VIEW_MESSAGES) {
            self.shell.output().mark_seen();
        }
        if !self.shutting_down.get() {
            for (profile, command) in self.shell.work_profiles() {
                let goes_on = self.command_disabled_reason(&command, None).is_none();
                self.shell.work_goes_on(&profile, goes_on);
            }
            for (owner, observer) in &self.contributions.document_observers {
                let _watched =
                    Watched::start(fmt::from_fn(|line| write!(line, "A turn of {owner}")));
                observer.update_documents(&mut CommandContext {
                    shell: &mut self.shell,
                    services: self.services.access(Some(owner)),
                    args: None,
                });
            }
        }
        self.finish_exports();
        if self.shell.holds_saves() {
            return;
        }
        if let Some(writer) = &self.state_writer
            && !self.shutting_down.get()
        {
            writer.submit(self.persisted_state());
            let error = writer.error();
            report_write_error(
                &mut self.shell,
                &mut self.last_save_error,
                error,
                "state.save_failed",
                "Could not save state",
            );
        }
        self.submit_recovery();
    }

    /// Hands the writer the text to keep: unsaved edits of open documents
    /// within the limit for this session's file, and what each adopted file
    /// must still hold.
    fn submit_recovery(&mut self) {
        let Some(writer) = self.recovery.writer.clone() else {
            return;
        };
        let mut budget = MAX_RECOVERY_BYTES;
        let mut live = Vec::new();
        let mut omitted = BTreeSet::new();
        for document in self.shell.documents() {
            let Some(unsaved) =
                (document.provider.analysis_session()).and_then(|session| session.unsaved())
            else {
                continue;
            };
            let kind = document.kind.as_str();
            let opened_paths = saved_open_paths(document);
            let cost = recovery::live_cost(kind, &document.resource, unsaved.text.len())
                + recovery::aliases_cost(&opened_paths);
            if cost > budget {
                omitted.insert(document.id);
                if self.recovery.too_large.insert(document.id) {
                    self.shell.output().append(
                        format!(
                            "Unsaved changes to {} exceed the {} MiB crash-recovery limit and are not protected",
                            document.title,
                            MAX_RECOVERY_BYTES >> 20
                        ),
                        Tone::Warning,
                    );
                }
                continue;
            }
            budget -= cost;
            live.push(recovery::Live {
                document: document.id,
                resource_sequence: document.resource_sequence,
                kind: kind.to_owned(),
                resource: document.resource.clone(),
                opened_paths,
                unsaved,
                clean: false,
            });
        }
        let mut adopted = vec![Vec::new(); self.recovery.adopted];
        for stored in &mut self.recovery.stored {
            adopted[stored.file].push(advance(stored, &self.shell, &live));
        }
        self.shell.protected = live.iter().map(|live| live.document).collect();
        self.forget_covered_edits();
        let edits: Vec<_> = (self.shell.finished_edits.iter())
            .filter(|edit| edit.can_be_covered(&omitted))
            .cloned()
            .collect();
        let changed = !edits.is_empty()
            || !live.is_empty()
            || adopted.iter().flatten().any(|fate| *fate != Fate::Keep);
        if !changed && !self.recovery.written {
            return;
        }
        self.recovery.written = true;
        writer.submit(Snapshot {
            live,
            adopted,
            edits,
        });
        report_write_error(
            &mut self.shell,
            &mut self.recovery.last_error,
            writer.error(),
            "recovery.save_failed",
            "Could not keep unsaved changes for crash recovery",
        );
    }

    /// Deletes the journals whose unsaved texts this session's file has by now.
    fn forget_covered_edits(&mut self) {
        let host = self.host();
        for edit in &mut self.shell.finished_edits {
            if !edit.is_covered() || std::mem::replace(&mut edit.is_asked, true) {
                continue;
            }
            let journal = edit.journal.clone();
            let question = ForgetEdit(journal.clone());
            let forgotten = move |result, cx: &mut CommandContext<'_>| match result {
                Ok(()) => (cx.shell.finished_edits).retain(|edit| edit.journal != journal),
                // The next start deletes it.
                Err(error) => cx.shell.output().append(
                    format!("Cannot delete {journal}, which is needed no more: {error}"),
                    Tone::Warning,
                ),
            };
            host.ask(question, forgotten).detach();
        }
    }

    /// Takes over the recovery files of interrupted sessions in `directory`
    /// and starts writing this session's own file. A live session's file is never
    /// opened. What was left is offered once the interrupted edits are taken back.
    fn start_recovery(&mut self, files: &Files, directory: &Path, shared: SharedFiles) {
        let sessions = match recovery::open(files, directory) {
            Ok(sessions) => sessions,
            Err(error) => {
                self.shell.edit_recovery_error = Some(error.to_string());
                self.shell.output().append(
                    format!(
                        "Cannot keep unsaved changes for crash recovery in {}: {error}",
                        directory.display()
                    ),
                    Tone::Error,
                );
                return;
            }
        };
        self.shell.edit_recovery =
            (sessions.own.store.path().file_name()).map(|name| name.to_string_lossy().into_owned());
        for problem in sessions.problems {
            self.shell.output().append(problem, Tone::Warning);
        }
        let of_session = SessionFiles::new(sessions.own, sessions.abandoned);
        *shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(of_session);
        self.recovery.files = Arc::clone(&shared);
        let writer = Writer::start(
            "recovery-writer",
            RECOVERY_INTERVAL,
            move |snapshot| {
                let mut files = shared.lock().unwrap_or_else(PoisonError::into_inner);
                match files.as_mut() {
                    Some(files) => files.save(snapshot),
                    None => Err(std::io::Error::other("recovery files were released")),
                }
            },
            wake(self.services.inbox().clone()),
        );
        match writer {
            Ok(writer) => self.recovery.writer = Some(writer),
            Err(error) => self.shell.output().append(
                format!("Cannot start recovery writer: {error}"),
                Tone::Error,
            ),
        }
        let found = Rc::clone(&self.recovery.found);
        let host = self.host();
        let adopt = move |edits: <RecoveredEdits as Question>::Answer,
                          cx: &mut CommandContext<'_>| {
            show_notices(&edits.notices, cx.shell);
            let question = AdoptDrafts {
                handoffs: edits.handoffs,
            };
            let keep = move |adopted, _: &mut CommandContext<'_>| {
                found.replace(Some(adopted));
            };
            cx.services.own_host().ask(question, keep).detach();
        };
        host.ask(RecoveredEdits, adopt).detach();
    }

    /// Takes over the unsaved texts of earlier sessions, for the user to decide.
    fn offer_recovered(&mut self, found: Adopted) {
        show_notices(&found.notices, &mut self.shell);
        for journal in found.kept {
            let edit = FinishedEdit::new(journal, Vec::new());
            self.shell.finished_edits.push(edit);
        }
        self.recovery.adopted = found.files;
        self.recovery.stored = (found.documents.into_iter())
            .map(|(file, document)| Stored {
                file,
                document,
                progress: Progress::Offered,
            })
            .collect();
        self.recovery.undecided = !self.recovery.stored.is_empty();
        if self.recovery.undecided {
            self.shell.trace_mut().record(
                "recovery.found",
                crate::counted(self.recovery.stored.len(), "document"),
            );
            if self.recovery.is_agreed {
                self.answer_recovery(true);
            }
        }
    }

    /// The documents whose unsaved text an interrupted session left, once,
    /// while the user has not chosen what to do with it.
    pub fn take_recovery_offer(&mut self) -> Option<RecoveryOffer> {
        if !self.recovery.undecided || self.recovery.offered {
            return None;
        }
        self.recovery.offered = true;
        Some(RecoveryOffer {
            documents: (self.recovery.stored.iter())
                .map(|stored| stored.document.resource.clone())
                .collect(),
        })
    }

    /// Restores or discards the text an interrupted session left. Restoring
    /// opens each document and hands it the text; the text stays stored until
    /// the document's session accepts it, so a rejected or failed restore is
    /// offered again at the next start. Has no effect once answered.
    pub fn answer_recovery(&mut self, restore: bool) {
        if self.shutting_down.get() || !self.recovery.undecided {
            return;
        }
        self.recovery.undecided = false;
        let count = self.recovery.stored.len();
        let documents = crate::counted(count, "document");
        if restore {
            self.shell
                .trace_mut()
                .record("recovery.restored", &documents);
            for index in 0..count {
                let document = Arc::clone(&self.recovery.stored[index].document);
                let sent = document.recovered();
                self.recovery.stored[index].progress = self.restore_document(&document, sent);
            }
            self.shell
                .set_status(format!("Restoring unsaved changes to {documents}"));
        } else {
            for stored in &mut self.recovery.stored {
                stored.progress = Progress::Resolved;
            }
            self.shell
                .trace_mut()
                .record("recovery.discarded", &documents);
            self.shell
                .set_status(format!("Discarded unsaved changes to {documents}"));
        }
        self.save_if_changed();
    }

    /// Opens one document and hands it `text`, reporting a failure. The document
    /// refuses a path that leads to another file by now, so edits made to one file are
    /// never handed to another.
    fn restore_document(&mut self, stored: &StoredDocument, text: RecoveredText) -> Progress {
        let opened = DocumentKind::new(&stored.kind)
            .map_err(|error| CommandError::Failed(error.to_string()))
            .and_then(|kind| {
                check_saved_resource(&stored.resource)?;
                self.open_document(&kind, &stored.resource, true, true)
            });
        let delivered = opened.and_then(|index| {
            let document = self.shell.documents()[index].id;
            self.shell
                .restore_open_paths(index, &stored.opened_paths, &stored.resource);
            let event = crate::document_session::SourceEvent::Recover(text.clone()).into();
            self.shell
                .requests
                .push_back(ShellRequest::DocumentEvent { document, event });
            self.drain_requests().map(|()| document)
        });
        match delivered {
            Ok(document) => Progress::Sent(text, document),
            Err(error) => {
                self.shell.requests.clear();
                self.shell.output().append(
                    format!(
                        "Could not restore unsaved changes to {}: {error}. They are kept for the next start.",
                        stored.resource
                    ),
                    Tone::Warning,
                );
                Progress::Refused(error.to_string())
            }
        }
    }

    /// The drafts restoring refused, which can be saved to a new file.
    pub fn refused_drafts(&self) -> Vec<RefusedDraft> {
        let refused = self.recovery.stored.iter().enumerate();
        refused
            .filter_map(|(id, stored)| match &stored.progress {
                Progress::Refused(reason) => Some(RefusedDraft {
                    id,
                    resource: stored.document.resource.clone(),
                    reason: reason.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Writes refused draft `id` to a new file at `path`, never replacing an
    /// existing entry. The draft is retired only once the write succeeds; any
    /// failure keeps it available for another try.
    pub fn save_draft_copy(&mut self, id: usize, path: PathBuf) {
        let Some(stored) = self.recovery.stored.get_mut(id) else {
            return;
        };
        let Progress::Refused(reason) = &stored.progress else {
            return;
        };
        stored.progress = Progress::Exporting(reason.clone());
        let exports = Rc::clone(&self.recovery.exports);
        let text = stored.document.text.clone();
        let asked = path.clone();
        let finish = move |path, result| {
            let draft = id;
            exports.borrow_mut().push(Export {
                draft,
                path,
                result,
            });
        };
        let create = move |found: Result<PathBuf, String>, cx: &mut CommandContext<'_>| {
            let found = found.and_then(|found| match cx.shell.is_read_only_source(&found) {
                true => Err("Dependency source is read-only".into()),
                false => Ok(found),
            });
            let path = match found {
                Ok(path) => path,
                Err(reason) => return finish(path, Err(reason)),
            };
            let question = CreateFile {
                path: path.clone(),
                text,
            };
            let created = move |result, _: &mut CommandContext<'_>| finish(path, result);
            cx.services.host().ask(question, created).detach();
        };
        self.host().ask(FindNewPath(asked), create).detach();
    }

    /// Applies the results of draft copies: a written copy retires its draft.
    fn finish_exports(&mut self) {
        let done = self.recovery.exports.take();
        for export in done {
            let stored = &mut self.recovery.stored[export.draft];
            let Progress::Exporting(reason) = &stored.progress else {
                continue;
            };
            match export.result {
                Ok(()) => {
                    stored.progress = Progress::Resolved;
                    let message = format!(
                        "Saved the recovered changes to {} as {}",
                        stored.document.resource,
                        export.path.display()
                    );
                    self.shell.set_status(&message);
                    self.shell.output().append(message, Tone::Info);
                }
                Err(error) => {
                    stored.progress = Progress::Refused(reason.clone());
                    let message = format!(
                        "Could not save the recovered changes to {}: {error}. They are kept.",
                        export.path.display()
                    );
                    self.shell.report_failure(message);
                }
            }
        }
    }

    /// Reopens the documents of the last session unless `reopen` is false,
    /// and hands each module its saved session. Documents that can no
    /// longer be opened are skipped and named in the Output; one whose
    /// content later fails to load is closed the same way at the end of the
    /// turn that reports it.
    fn restore_state(&mut self, reopen: bool) {
        let Some(store) = &mut self.store else { return };
        let path = store.path().display().to_string();
        let mut state = match store.load() {
            Ok(LoadOutcome::Fresh) => return,
            Ok(LoadOutcome::Loaded(state)) => state,
            Ok(LoadOutcome::Quarantined { moved_to, reason }) => {
                self.shell.output().append(
                    format!(
                        "Saved state at {path} could not be read ({reason}). It was kept as {} and a fresh session was started.",
                        moved_to.display()
                    ),
                    Tone::Warning,
                );
                self.shell.trace_mut().record("state.quarantined", reason);
                return;
            }
            Ok(LoadOutcome::NewerSchema { found }) => {
                self.shell.output().append(
                    format!(
                        "Saved state at {path} was written by a newer version (schema {found}). It was left untouched and this session will not be saved."
                    ),
                    Tone::Warning,
                );
                self.shell
                    .trace_mut()
                    .record("state.newer_schema", found.to_string());
                return;
            }
            Err(error) => {
                self.shell.output().append(
                    format!("Could not read saved state at {path}: {error}"),
                    Tone::Error,
                );
                return;
            }
        };

        if let Some(size) = state.window {
            self.shell.set_window_size(size);
        }
        self.recovery.is_agreed = state.begins_again;
        let mut active = None;
        let mut reopened = Vec::new();
        let documents = if !reopen {
            self.shell
                .trace_mut()
                .record("state.documents_skipped", "empty start");
            &[]
        } else if self.restore_documents.as_ref().is_none_or(Setting::get) {
            &state.documents[..]
        } else {
            self.shell.trace_mut().record(
                "state.documents_skipped",
                crate::core::SETTING_RESTORE_DOCUMENTS,
            );
            &[]
        };
        for (position, document) in documents.iter().enumerate() {
            let opened = DocumentKind::new(&document.kind)
                .map_err(|error| CommandError::Failed(error.to_string()))
                .and_then(|kind| {
                    check_saved_resource(&document.resource)?;
                    self.open_document(&kind, &document.resource, false, false)
                });
            match opened {
                Ok(index) => {
                    self.shell.restore_open_paths(
                        index,
                        &document.opened_paths,
                        &document.resource,
                    );
                    let opened = &self.shell.documents()[index];
                    if let Some(saved) = &document.state {
                        opened.provider.restore_state(saved);
                    }
                    self.restoring.loading.push(opened.id);
                    reopened.push(Some(opened.id));
                    if state.active_document == Some(position) {
                        active = Some(index);
                    }
                    self.restoring.restored += 1;
                }
                Err(error) => {
                    reopened.push(None);
                    self.shell.requests.clear();
                    self.skip_document(&document.kind, &document.resource, &error.to_string());
                }
            }
        }
        if let Some(index) = active {
            self.shell.activate_document(index);
        }
        let reopened = |position: &usize| reopened.get(*position).copied().flatten();
        if let Some(split) = &state.split {
            self.shell.restore_split(
                split.axis,
                split.share,
                (split.tabs.each_ref()).map(|tabs| tabs.iter().filter_map(reopened).collect()),
                split
                    .active
                    .map(|active| active.as_ref().and_then(reopened)),
                split.second_focused,
            );
        }
        let groups: Vec<_> = (self.shell.editor_groups().groups().iter())
            .map(EditorGroup::id)
            .collect();
        for (group, pinned) in groups.into_iter().zip(&state.pinned) {
            for document in pinned.iter().filter_map(reopened) {
                self.shell.pin_tab(group, document, true);
            }
        }
        self.shell.forget_tab_use();
        self.shell.trace_mut().record(
            "state.restored",
            crate::counted(self.restoring.restored, "document"),
        );
        self.show_restore_status();
        if let Some(saved) = state.profiles.take() {
            self.shell.restore_profiles(saved);
        }
        if let Some(saved) = &state.layout {
            self.restore_layout(saved);
        }
        // After the layout, which says which view is in the right dock.
        for (location, view) in &state.active_views {
            let Ok(view) = ViewId::new(view) else {
                continue;
            };
            // Before the sources of Output shared a pane, one could be in front of a dock.
            self.shell.choose_output(&view);
            let pane = self.shell.pane_of(&view);
            if let Some(location) = ViewLocation::parse(location)
                && self.shell.dock_of(&pane) == Some(location)
            {
                self.shell.set_active_view(location, pane);
            }
        }
        let mut sessions = std::mem::take(&mut state.modules);
        for (owner, module) in self.contributions.session_states.clone() {
            if let Some(saved) = sessions.remove(owner.as_str()) {
                module.restore(
                    &saved,
                    reopen,
                    &mut CommandContext {
                        shell: &mut self.shell,
                        services: self.services.access(Some(&owner)),
                        args: None,
                    },
                );
            }
        }
        if let Err(error) = self.drain_requests() {
            self.report_failure("Restoring the session failed", &error);
        }
        self.retained_sessions = sessions;
    }

    /// Names a document of the last session that cannot come back, and counts it.
    fn skip_document(&mut self, kind: &str, resource: &str, reason: &str) {
        self.restoring.skipped += 1;
        self.shell
            .trace_mut()
            .record("state.document_skipped", resource);
        self.shell.output().append(
            format!("Could not reopen {kind} `{resource}`: {reason}"),
            Tone::Warning,
        );
    }

    /// Says in the status bar how many documents of the last session came back.
    fn show_restore_status(&mut self) {
        let RestoredDocuments {
            restored, skipped, ..
        } = self.restoring;
        let documents = crate::counted(restored, "document");
        if skipped > 0 {
            self.shell.set_status(format!(
                "Restored {documents}; {skipped} could not be reopened (see Output)"
            ));
        } else if restored > 0 {
            self.shell.set_status(format!("Restored {documents}"));
        }
    }

    /// Closes the documents of the last session whose first load failed,
    /// names each in Output and corrects the restore status. Documents that
    /// loaded or were closed are no longer followed.
    fn close_failed_restores(&mut self) {
        if self.restoring.loading.is_empty() {
            return;
        }
        let mut failed = Vec::new();
        self.restoring.loading.retain(|&id| {
            match self
                .shell
                .document(id)
                .map(|document| document.provider.loaded())
            {
                Some(None) => true,
                Some(Some(Err(reason))) => {
                    failed.push((id, reason));
                    false
                }
                Some(Some(Ok(()))) | None => false,
            }
        });
        if failed.is_empty() {
            return;
        }
        for (id, reason) in failed {
            let Some(index) = self.shell.document_index(id) else {
                continue;
            };
            let document = &self.shell.documents()[index];
            let (kind, resource) = (document.kind.to_string(), document.resource.clone());
            if self.shell.close_document(index) {
                self.restoring.restored -= 1;
                self.skip_document(&kind, &resource, &reason);
            }
        }
        self.show_restore_status();
    }

    /// Uses the saved dock layout, or keeps the default and says why.
    fn restore_layout(&mut self, saved: &Value) {
        match DockLayout::restore(saved) {
            Ok(layout) => self.shell.set_layout(layout),
            Err(reason) => {
                let message = format!(
                    "The saved dock layout was not used ({reason}); the default layout is shown."
                );
                self.shell.set_status(&message);
                self.shell.output().append(message, Tone::Warning);
                self.shell.trace_mut().record("layout.rejected", reason);
            }
        }
    }
}

fn saved_open_paths(document: &Document) -> Vec<String> {
    document
        .opened_paths()
        .filter_map(|path| path.to_str().map(str::to_owned))
        .collect()
}

/// Detached keys are kept for draft recovery and do not name restorable files.
fn check_saved_resource(resource: &str) -> Result<(), CommandError> {
    if let Some((id, path)) = resource
        .strip_prefix(DETACHED_RESOURCE_PREFIX)
        .and_then(|key| key.split_once(':'))
        && id.parse::<u64>().is_ok()
        && Path::new(path).is_absolute()
    {
        return Err(CommandError::failed("The draft has no backing file"));
    }
    Ok(())
}

/// Moves `stored` forward from what its document shows now and says what the
/// next snapshot should do with its adopted copy. A document leaves the shell
/// only once it is clean or the user confirmed discarding its edits, so an
/// accepted document that is gone, or clean, resolves its copy. A copy whose
/// edits this snapshot keeps is replaced; the writer drops it only once that
/// snapshot is written.
fn advance(stored: &mut Stored, shell: &Shell, live: &[recovery::Live]) -> Fate {
    if let Progress::Sent(sent, id) = &stored.progress {
        let provider = shell.document(*id).map(|document| &document.provider);
        if let Some(session) = provider.and_then(|provider| provider.analysis_session()) {
            if session.accepted(sent) {
                stored.progress = Progress::Accepted(*id);
            } else if session.is_read_only() {
                stored.progress = Progress::Refused("Dependency source is read-only".into());
            }
        } else if let Some(Err(reason)) = provider.and_then(|provider| provider.loaded()) {
            stored.progress = Progress::Refused(reason);
        }
    }
    let Progress::Accepted(id) = stored.progress else {
        return match stored.progress {
            Progress::Resolved => Fate::Resolved,
            _ => Fate::Keep,
        };
    };
    let Some(document) = shell.document(id) else {
        stored.progress = Progress::Resolved;
        return Fate::Resolved;
    };
    match document.provider.analysis_session() {
        Some(session) if session.unsaved().is_none() => {
            stored.progress = Progress::Resolved;
            Fate::Resolved
        }
        Some(_) if live.iter().any(|live| live.document == id) => Fate::Replaced,
        _ => Fate::Keep,
    }
}

/// Tells the user what became of the work of earlier sessions.
fn show_notices(notices: &[Notice], shell: &mut Shell) {
    for notice in notices {
        shell.trace_mut().record("recovery.notice", &notice.message);
        let tone = if notice.is_warning {
            Tone::Warning
        } else {
            Tone::Info
        };
        shell.output().append(&notice.message, tone);
    }
    let warning = notices.iter().rfind(|notice| notice.is_warning);
    if let Some(notice) = warning.or(notices.first()) {
        shell.set_status(&notice.message);
    }
}

/// Reports a writer's error once when it first appears or changes.
fn report_write_error(
    shell: &mut Shell,
    last: &mut Option<String>,
    error: Option<String>,
    kind: &str,
    what: &str,
) {
    if error != *last {
        if let Some(error) = &error {
            let message = format!("{what}: {error}");
            shell.trace_mut().record(kind, &message);
            shell.output().append(message, Tone::Error);
        }
        *last = error;
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        drop(self.begin_shutdown());
        if let Some(writer) = self.persistence()
            && let Err(error) = writer.shutdown(Duration::from_secs(2))
        {
            complain(format_args!("the state could not be saved: {error}"));
        }
        // A write that outlived the flush keeps its locks until it returns.
        if let Ok(mut files) = self.recovery.files.try_lock() {
            files.take();
        }
    }
}
