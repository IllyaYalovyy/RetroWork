//! The dialog for build and run configurations: the configurations of the
//! active project in a tree, and beside it a form with the values of the
//! selected one. A value applies as soon as the user is done with its field.

use super::*;
use configurations::{
    Kind, Local, Set, SettingField, SettingKind, environment_text, parse_environment, words_text,
};
use retrowork_platform::{
    FieldInput, FieldValue, FormField, FormModel, FormSection, InputAction, RowMark,
};
use serde_json::Value;

/// The rows above the configurations of each kind.
const BUILDS: &str = "builds";
const RUNS: &str = "runs";
/// The row that stands for no run configuration.
const TARGET: &str = "selected-target";
/// The field with the name of a configuration.
const NAME: &str = "name";
/// How variables are typed.
const VARIABLES: &str = "NAME=value OTHER='two words'";
/// What a configuration in use is. The word stands beside its name, too.
const ACTIVE: RowMark = RowMark {
    meaning: "active",
    sign: "",
    tone: Tone::Normal,
};

/// What a run configuration is whose target the project does not have now.
const MISSING: RowMark = RowMark {
    meaning: "target missing",
    sign: "",
    tone: Tone::Warning,
};
/// The one in use, if its target is missing.
const ACTIVE_MISSING: RowMark = RowMark {
    meaning: "active, target missing",
    ..MISSING
};

/// The row `row`, which says whether what it stands for is in use.
fn in_use(row: TreeNode, active: bool) -> TreeNode {
    if !active {
        return row;
    }
    TreeNode {
        mark: Some(ACTIVE),
        ..row.with_detail(ACTIVE.meaning)
    }
}

/// The row of configuration `name`. The rest of the id is its name.
fn row(kind: Kind, name: &str) -> String {
    match kind {
        Kind::Build => format!("b/{name}"),
        Kind::Run => format!("r/{name}"),
    }
}

/// The configuration of a row, or `None` for the other rows.
fn configuration(row: &str) -> Option<(Kind, &str)> {
    match row.split_once('/')? {
        ("b", name) => Some((Kind::Build, name)),
        ("r", name) => Some((Kind::Run, name)),
        _ => None,
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    (value.and_then(Value::as_array).into_iter().flatten())
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// The control for a setting of the provider.
fn setting_value(field: &SettingField, value: Option<&Value>) -> FieldValue {
    let text = value.and_then(Value::as_str);
    match &field.kind {
        SettingKind::Flag => FieldValue::Switch(value == Some(&Value::Bool(true))),
        SettingKind::Text => FieldValue::text(text.unwrap_or_default(), &field.hint),
        SettingKind::Words => FieldValue::text(words_text(&strings(value)), &field.hint),
        SettingKind::OneOf(options) => FieldValue::OneOf {
            chosen: options
                .iter()
                .position(|option| Some(option.as_str()) == text),
            options: options.clone(),
            otherwise: text.unwrap_or(&field.hint).to_owned(),
        },
        SettingKind::AnyOf(options) => {
            let chosen = strings(value);
            let options = options.iter();
            FieldValue::AnyOf(
                options
                    .map(|option| (option.clone(), chosen.contains(option)))
                    .collect(),
            )
        }
    }
}

/// A name based on `base` that no configuration in `names` has yet.
fn unique_name<'a>(base: &str, names: impl Iterator<Item = &'a str> + Clone) -> String {
    (1..)
        .map(|number| match number {
            1 => base.to_owned(),
            _ => format!("{base} {number}"),
        })
        .find(|name| names.clone().all(|taken| taken != name))
        .expect("an unused name exists")
}

/// What the dialog shows: one project's configurations and its fields.
struct Snapshot {
    project: Arc<Project>,
    fields: Vec<SettingField>,
    set: Set,
    local: Local,
    active_build: Option<String>,
    active_run: Option<String>,
    problem: Option<String>,
}

impl Snapshot {
    fn has(&self, kind: Kind, name: &str) -> bool {
        match kind {
            Kind::Build => self.set.build(name).is_some(),
            Kind::Run => self.set.run(name).is_some(),
        }
    }

    fn is_active(&self, kind: Kind, name: &str) -> bool {
        let active = match kind {
            Kind::Build => &self.active_build,
            Kind::Run => &self.active_run,
        };
        active.as_deref() == Some(name)
    }
}

/// Shows and changes the configurations of the active project.
pub(crate) struct ConfigurationsView {
    workspace: Rc<ProjectWorkspace>,
    /// The row that the user selected last.
    selected: RefCell<Option<String>>,
    /// The groups that the user closed.
    closed: RefCell<BTreeSet<String>>,
    /// Why the last change was refused, if the file lost what it was for. The
    /// field or button that the user used is gone then and cannot show it.
    lost: RefCell<Option<String>>,
}

impl ConfigurationsView {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>) -> Self {
        Self {
            workspace,
            selected: RefCell::default(),
            closed: RefCell::default(),
            lost: RefCell::default(),
        }
    }

    fn snapshot(&self) -> Option<Snapshot> {
        let state = self.workspace.state.borrow();
        let session = &state.active;
        let ProjectSession { project, provider } = session.current.as_ref()?;
        let configured = &session.configured;
        let provider = provider.as_ref()?;
        Some(Snapshot {
            project: Arc::clone(project),
            fields: provider.build_settings(project, &configured.facts),
            set: configured.set.clone(),
            local: configured.local.clone(),
            active_build: configured.active_build().map(|build| build.name.clone()),
            active_run: configured.local.active_run.clone(),
            problem: (configured.error.as_ref()).map(|error| error.message.clone()),
        })
    }

    /// Selects what Run starts now.
    pub(crate) fn select_active(&self) {
        *self.selected.borrow_mut() = None;
        *self.lost.borrow_mut() = None;
    }

    /// The row that the form is about: the one the user selected, or else what
    /// Run starts now. The file may have lost its configuration; the form does
    /// not turn to another one, which would get what the user types.
    fn selected(&self, snapshot: &Snapshot) -> String {
        let selected = self.selected.borrow().clone();
        selected.unwrap_or_else(|| {
            let run = snapshot.active_run.as_deref();
            run.map_or_else(|| TARGET.into(), |name| row(Kind::Run, name))
        })
    }

    fn tree(&self, snapshot: &Snapshot) -> TreeModel {
        let leaf = |kind: Kind, name: &str| {
            let leaf = TreeNode::leaf(row(kind, name), name);
            in_use(leaf, snapshot.is_active(kind, name))
        };
        let builds = snapshot.set.builds.iter();
        let builds = builds.map(|build| leaf(Kind::Build, &build.name)).collect();
        let target = TreeNode::leaf(TARGET, "Selected Target");
        let target = in_use(target, snapshot.active_run.is_none());
        let runs = snapshot.set.runs.iter();
        let runs = runs.map(|run| {
            if run.missing_target(&snapshot.project).is_none() {
                return leaf(Kind::Run, &run.name);
            }
            let mark = match snapshot.is_active(Kind::Run, &run.name) {
                true => ACTIVE_MISSING,
                false => MISSING,
            };
            TreeNode {
                mark: Some(mark),
                ..TreeNode::leaf(row(Kind::Run, &run.name), &run.name).with_detail(mark.meaning)
            }
        });
        let group = |id: &str, label: &str, rows| {
            TreeNode::folder(id, label, !self.closed.borrow().contains(id), rows)
        };
        TreeModel {
            roots: vec![
                group(BUILDS, "Build Configurations", builds),
                group(
                    RUNS,
                    "Run Configurations",
                    std::iter::once(target).chain(runs).collect(),
                ),
            ],
            selected: Some(self.selected(snapshot)).filter(|row| {
                configuration(row).is_none_or(|(kind, name)| snapshot.has(kind, name))
            }),
            actions: vec![
                action("new-run", "New Run Configuration", true),
                action("new-build", "New Build Configuration", true),
            ],
            ..TreeModel::default()
        }
    }

    fn form(&self, snapshot: &Snapshot) -> FormModel {
        let selected = self.selected(snapshot);
        let form = match configuration(&selected) {
            Some((kind, name)) if !snapshot.has(kind, name) => FormModel {
                title: name.to_owned(),
                problem: Some(format!(
                    "{} has no configuration {name} now.",
                    config::CONFIG_PATH
                )),
                ..FormModel::default()
            },
            Some((Kind::Build, name)) => build_form(snapshot, name),
            Some((Kind::Run, name)) => run_form(snapshot, name),
            None => group_form(snapshot, &selected),
        };
        FormModel {
            problem: (snapshot.problem.clone())
                .or_else(|| self.lost.borrow().clone())
                .or(form.problem),
            ..form
        }
    }
}

fn action(id: &'static str, label: &str, enabled: bool) -> InputAction {
    InputAction {
        id,
        label: label.to_owned(),
        enabled,
    }
}

/// The form for a row that has no values.
fn group_form(snapshot: &Snapshot, selected: &str) -> FormModel {
    let (title, detail) = match selected {
        TARGET => (
            "Selected Target",
            "Run, Test and Debug start what is selected in Projects. To give a program \
             arguments, an environment or a terminal, make a run configuration for it.",
        ),
        RUNS => (
            "Run Configurations",
            "A run configuration starts one program or test, with its own arguments, \
             working directory and environment.",
        ),
        _ => (
            "Build Configurations",
            "A build configuration says how the project is built. The active one counts for \
             Build, Run, Test and Debug.",
        ),
    };
    let use_target = action("use", "Use", snapshot.active_run.is_some());
    FormModel {
        title: title.into(),
        detail: Some(detail.into()),
        actions: (selected == TARGET)
            .then_some(use_target)
            .into_iter()
            .collect(),
        ..FormModel::default()
    }
}

/// The form of a configuration: its shared values, and those that stay on this
/// computer.
fn configuration_form(
    snapshot: &Snapshot,
    (kind, name): (Kind, &str),
    shared: Vec<FormField>,
    local: Vec<FormField>,
) -> FormModel {
    let mut fields = vec![FormField::new(NAME, "Name", FieldValue::text(name, ""))];
    fields.extend(shared);
    let problem = (snapshot.set.run(name))
        .filter(|run| kind == Kind::Run && run.missing_target(&snapshot.project).is_some())
        .map(|run| {
            format!(
                "The project has no target {} in {} now. It may be on another branch. This \
                 configuration is kept, and can run again when the target is back.",
                run.target, run.unit
            )
        });
    let deletable = kind == Kind::Run || snapshot.set.builds.len() > 1;
    FormModel {
        title: name.to_owned(),
        detail: Some(format!(
            "Kept in {}, for everyone who works on the project.",
            config::CONFIG_PATH
        )),
        sections: vec![
            FormSection {
                title: None,
                fields,
            },
            FormSection {
                title: Some("Only on This Computer".into()),
                fields: local,
            },
        ],
        actions: vec![
            action(
                "use",
                "Use",
                problem.is_none() && !snapshot.is_active(kind, name),
            ),
            action("duplicate", "Duplicate", true),
            action("delete", "Delete", deletable),
        ],
        problem,
    }
}

fn environment_field(environment: &BTreeMap<String, String>) -> FormField {
    let value = FieldValue::text(environment_text(environment), VARIABLES);
    FormField::new("environment", "Environment", value)
}

/// The variables of this computer, which may be secrets.
fn local_environment_field(environment: Option<&BTreeMap<String, String>>) -> FormField {
    let value = FieldValue::Text {
        text: environment.map(environment_text).unwrap_or_default(),
        hint: VARIABLES.into(),
        secret: true,
    };
    FormField::new("local-environment", "Environment", value)
        .with_detail("For passwords and other values that nobody else should get.")
}

fn build_form(snapshot: &Snapshot, name: &str) -> FormModel {
    let build = snapshot.set.build(name).expect("the row exists");
    let mut shared: Vec<_> = (snapshot.fields.iter())
        .map(|field| {
            let value = setting_value(field, build.settings.get(&field.key));
            FormField::new(format!("set/{}", field.key), &field.label, value)
        })
        .collect();
    shared.push(environment_field(&build.environment));
    let local = local_environment_field(snapshot.local.build_environment.get(name));
    configuration_form(snapshot, (Kind::Build, name), shared, vec![local])
}

fn run_form(snapshot: &Snapshot, name: &str) -> FormModel {
    let run = snapshot.set.run(name).expect("the row exists");
    let targets = launchable_targets(&snapshot.project);
    let chosen =
        (targets.iter()).position(|(unit, target)| unit.id == run.unit && target.id == run.target);
    let target = FieldValue::OneOf {
        options: (targets.iter())
            .map(|(unit, target)| target_label(unit, target))
            .collect(),
        chosen,
        otherwise: format!("{} {} (missing)", run.unit, run.target),
    };
    let builds = snapshot.set.builds.iter().map(|build| build.name.clone());
    let build = FieldValue::OneOf {
        options: std::iter::once("The active one".to_owned())
            .chain(builds)
            .collect(),
        chosen: match &run.build {
            None => Some(0),
            Some(name) => (snapshot.set.builds.iter())
                .position(|build| build.name == *name)
                .map(|index| index + 1),
        },
        otherwise: run.build.clone().unwrap_or_default(),
    };
    let path = |path: Option<&PathBuf>| path.map(|path| path.display().to_string());
    let directory = path(run.working_directory.as_ref()).unwrap_or_default();
    let local_directory = path(snapshot.local.run_directory.get(name)).unwrap_or_default();
    let mut shared = vec![
        FormField::new("target", "Target", target),
        FormField::new(
            "arguments",
            "Arguments",
            FieldValue::text(words_text(&run.arguments), "--verbose 'two words'"),
        ),
        FormField::new(
            "directory",
            "Working directory",
            FieldValue::text(directory, "The folder of the project"),
        ),
        environment_field(&run.environment),
        FormField::new("build", "Build configuration", build),
    ];
    let is_test = chosen.is_some_and(|index| targets[index].1.kind == TargetKind::Test);
    if !is_test {
        let terminal = FormField::new(
            "terminal",
            "Run in the terminal",
            FieldValue::Switch(run.terminal),
        );
        shared.insert(2, terminal.with_detail("To type into the program."));
    }
    let local = vec![
        FormField::new(
            "local-directory",
            "Working directory",
            FieldValue::text(local_directory, "The one above"),
        ),
        local_environment_field(snapshot.local.run_environment.get(name)),
    ];
    configuration_form(snapshot, (Kind::Run, name), shared, local)
}

/// Changes to the configurations.
impl ConfigurationsView {
    /// Applies what the user made of `field` to the selected configuration.
    fn change(
        &self,
        field: &str,
        input: FieldInput,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (snapshot, kind, name) = self.edited()?;
        let workspace = &self.workspace;
        let input = match input {
            FieldInput::Text(text) => FieldInput::Text(text.trim().to_owned()),
            other => other,
        };
        match (kind, field, input) {
            (_, NAME, FieldInput::Text(new)) => {
                rename(workspace, kind, name, new.clone(), cx)?;
                *self.selected.borrow_mut() = Some(row(kind, &new));
                Ok(())
            }
            (_, "environment" | "local-environment", FieldInput::Text(text)) => {
                let environment = parse_environment(&text).map_err(CommandError::Failed)?;
                let shared = field == "environment";
                set_environment(workspace, (kind, name), shared, environment, cx)
            }
            (Kind::Build, field, input) => {
                let key = field.strip_prefix("set/").unwrap_or_default();
                let field = (snapshot.fields.iter())
                    .find(|field| field.key == key)
                    .ok_or_else(|| CommandError::failed("the setting no longer exists"))?;
                set_setting(workspace, name, field, input, cx)
            }
            (Kind::Run, "arguments", FieldInput::Text(text)) => {
                let arguments = words(&text)?;
                edit_run(workspace, name, "arguments", cx, |run| {
                    run.arguments = arguments
                })
            }
            (Kind::Run, "directory", FieldInput::Text(text)) => {
                let directory = (!text.is_empty()).then(|| PathBuf::from(text));
                edit_run(workspace, name, "working directory", cx, |run| {
                    run.working_directory = directory;
                })
            }
            (Kind::Run, "local-directory", FieldInput::Text(text)) => {
                set_local_directory(workspace, name, PathBuf::from(text), cx)
            }
            (Kind::Run, "terminal", FieldInput::Switch(on)) => {
                edit_run(workspace, name, "terminal setting", cx, |run| {
                    run.terminal = on
                })
            }
            (Kind::Run, "target", FieldInput::Option(index)) => {
                let targets = launchable_targets(&snapshot.project);
                let (unit, target) = (targets.get(index))
                    .map(|(unit, target)| (unit.id.clone(), target.id.clone()))
                    .ok_or_else(|| CommandError::failed("the target no longer exists"))?;
                edit_run(workspace, name, "target", cx, |run| {
                    (run.unit, run.target) = (unit, target);
                })
            }
            (Kind::Run, "build", FieldInput::Option(index)) => {
                // The first option stands for the active one.
                let build = match index.checked_sub(1) {
                    None => None,
                    Some(index) => {
                        let build = snapshot.set.builds.get(index).ok_or_else(|| {
                            CommandError::failed("the build configuration no longer exists")
                        })?;
                        Some(build.name.clone())
                    }
                };
                edit_run(workspace, name, "build configuration", cx, |run| {
                    run.build = build
                })
            }
            _ => Err(CommandError::failed("this value cannot be changed so")),
        }
    }

    /// Runs `change`, which the user made in the form. If it is refused and the
    /// configuration of the form is gone since, the reason is kept.
    fn attempt(
        &self,
        cx: &mut CommandContext<'_>,
        change: impl FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        let edited = self.edited().ok();
        let result = change(cx);
        if result.is_ok() {
            *self.lost.borrow_mut() = None;
        } else if let Some((_, kind, name)) = edited
            && self.snapshot().is_some_and(|now| !now.has(kind, &name))
        {
            *self.lost.borrow_mut() = Some(format!(
                "{} changed on disk and no longer has {name}. Nothing was saved.",
                config::CONFIG_PATH
            ));
        }
        result
    }

    /// The configuration that the form shows.
    fn edited(&self) -> Result<(Snapshot, Kind, String), CommandError> {
        let snapshot =
            (self.snapshot()).ok_or_else(|| CommandError::failed("no project is open"))?;
        let selected = self.selected(&snapshot);
        let (kind, name) = configuration(&selected)
            .ok_or_else(|| CommandError::failed("select a configuration first"))?;
        if !snapshot.has(kind, name) {
            return Err(CommandError::failed(GONE));
        }
        let name = name.to_owned();
        Ok((snapshot, kind, name))
    }

    /// Runs the button `action`.
    fn act(&self, action: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let made = match action {
            "new-build" => self.create(Kind::Build, cx)?,
            "new-run" => self.create(Kind::Run, cx)?,
            "duplicate" => {
                let (snapshot, kind, name) = self.edited()?;
                self.duplicate(kind, &name, &snapshot, cx)?
            }
            "delete" => {
                let (_, kind, name) = self.edited()?;
                delete(&self.workspace, kind, name, cx)?;
                *self.selected.borrow_mut() = None;
                return Ok(());
            }
            _ => {
                let chosen = self.edited();
                let (kind, name) =
                    chosen.map_or((Kind::Run, None), |(_, kind, name)| (kind, Some(name)));
                return self.workspace.choose(kind, name, cx);
            }
        };
        // The next thing to do is to name the new configuration.
        *self.selected.borrow_mut() = Some(made);
        (cx.shell).request_field(ViewId::literal(VIEW_CONFIGURATIONS), NAME);
        Ok(())
    }

    /// Creates a configuration and returns its row. A build configuration starts
    /// with the settings of the provider's first default; a run configuration
    /// launches the target selected in Projects, or the first launchable one.
    fn create(&self, kind: Kind, cx: &mut CommandContext<'_>) -> Result<String, CommandError> {
        let snapshot =
            (self.snapshot()).ok_or_else(|| CommandError::failed("no project is open"))?;
        let template = {
            let state = self.workspace.state.borrow();
            let current = state.active.current.as_ref();
            (current.and_then(|current| current.provider.as_ref())).and_then(|provider| {
                let defaults = provider.default_build_configurations(&snapshot.project);
                defaults.into_iter().next()
            })
        };
        let selected = self.workspace.scope();
        let targets = launchable_targets(&snapshot.project);
        let target = (targets.iter())
            .find(|(unit, target)| {
                selected
                    == Scope::Target {
                        unit: unit.id.clone(),
                        target: target.id.clone(),
                    }
            })
            .or_else(|| targets.first())
            .map(|(unit, target)| (unit.id.clone(), target.id.clone(), target.name.clone()));
        let mut created = String::new();
        self.workspace.change(
            cx,
            None,
            Box::new(|set, _, _| {
                created = match kind {
                    Kind::Build => {
                        let names = set.builds.iter().map(|build| build.name.as_str());
                        let name = unique_name("New configuration", names);
                        let mut build = template.ok_or("this project has no build settings")?;
                        build.name.clone_from(&name);
                        build.environment.clear();
                        set.builds.push(build);
                        name
                    }
                    Kind::Run => {
                        let (unit, target, target_name) =
                            target.ok_or("the project has nothing to launch")?;
                        let names = set.runs.iter().map(|run| run.name.as_str());
                        let name = unique_name(&target_name, names);
                        set.runs.push(RunConfiguration {
                            name: name.clone(),
                            unit,
                            target,
                            arguments: Vec::new(),
                            working_directory: None,
                            environment: BTreeMap::new(),
                            build: None,
                            terminal: false,
                        });
                        name
                    }
                };
                Ok(format!("Created configuration {created}"))
            }),
        )?;
        Ok(row(kind, &created))
    }

    /// Adds a copy of configuration `name`, with this machine's values, as
    /// "<name> copy", and returns its row.
    fn duplicate(
        &self,
        kind: Kind,
        name: &str,
        snapshot: &Snapshot,
        cx: &mut CommandContext<'_>,
    ) -> Result<String, CommandError> {
        let base = format!("{name} copy");
        let copy = match kind {
            Kind::Build => {
                let builds = snapshot.set.builds.iter();
                unique_name(&base, builds.map(|build| build.name.as_str()))
            }
            Kind::Run => {
                let runs = snapshot.set.runs.iter();
                unique_name(&base, runs.map(|run| run.name.as_str()))
            }
        };
        self.workspace.change(
            cx,
            None,
            Box::new(|set, local, _| {
                let copied = |map: &mut BTreeMap<String, BTreeMap<String, String>>| {
                    if let Some(environment) = map.get(name).cloned() {
                        map.insert(copy.clone(), environment);
                    }
                };
                match kind {
                    Kind::Build => {
                        let build = set.build(name).ok_or(GONE)?.clone();
                        set.builds.push(BuildConfiguration {
                            name: copy.clone(),
                            ..build
                        });
                        copied(&mut local.build_environment);
                    }
                    Kind::Run => {
                        let run = set.run(name).ok_or(GONE)?.clone();
                        set.runs.push(RunConfiguration {
                            name: copy.clone(),
                            ..run
                        });
                        copied(&mut local.run_environment);
                        if let Some(directory) = local.run_directory.get(name).cloned() {
                            local.run_directory.insert(copy.clone(), directory);
                        }
                    }
                }
                Ok(format!("Duplicated {name} as {copy}"))
            }),
        )?;
        Ok(row(kind, &copy))
    }
}

/// Why a change to a configuration that another program removed fails.
const GONE: &str = "the configuration no longer exists";

/// Text as a shell would split it.
fn words(text: &str) -> Result<Vec<String>, CommandError> {
    shlex::split(text).ok_or_else(|| CommandError::failed("the text has an unclosed quote"))
}

/// The targets a run configuration can launch, in project order.
fn launchable_targets(project: &Project) -> Vec<(&Unit, &Target)> {
    (project.units.iter())
        .flat_map(|unit| (unit.targets.iter()).map(move |target| (unit, target)))
        .filter(|(unit, target)| configured::launchable(project, &unit.id, target))
        .collect()
}

fn target_label(unit: &Unit, target: &Target) -> String {
    format!("{}: {} {}", unit.name, target.kind.label(), target.name)
}

/// Sets the variables of a configuration, those for everybody or those of this
/// computer.
fn set_environment(
    workspace: &ProjectWorkspace,
    (kind, name): (Kind, String),
    shared: bool,
    environment: BTreeMap<String, String>,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    workspace.change(
        cx,
        None,
        Box::new(move |set, local, _| {
            let place = if shared { "shared" } else { "this machine's" };
            let changed = format!("{name}: {place} environment changed");
            if shared {
                *(match kind {
                    Kind::Build => &mut set.build_mut(&name).ok_or(GONE)?.environment,
                    Kind::Run => &mut set.run_mut(&name).ok_or(GONE)?.environment,
                }) = environment;
                return Ok(changed);
            }
            let map = match kind {
                Kind::Build => &mut local.build_environment,
                Kind::Run => &mut local.run_environment,
            };
            if environment.is_empty() {
                map.remove(&name);
            } else {
                map.insert(name, environment);
            }
            Ok(changed)
        }),
    )
}

/// Sets the working directory that a run configuration has on this computer. An
/// empty one leaves the shared one in effect.
fn set_local_directory(
    workspace: &ProjectWorkspace,
    name: String,
    directory: PathBuf,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let is_empty = directory.as_os_str().is_empty();
    if !is_empty && !directory.is_absolute() {
        return Err(CommandError::failed("this has to be an absolute path"));
    }
    workspace.change(
        cx,
        None,
        Box::new(move |_, local, _| {
            let changed = format!("{name}: this machine's working directory changed");
            if is_empty {
                local.run_directory.remove(&name);
            } else {
                local.run_directory.insert(name, directory);
            }
            Ok(changed)
        }),
    )
}

/// Changes the provider's setting `field` of build configuration `name`. A
/// setting without a value is left out of the file.
fn set_setting(
    workspace: &ProjectWorkspace,
    name: String,
    field: &SettingField,
    input: FieldInput,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let option = |options: &[String], index: usize| {
        let option = options.get(index).cloned();
        option.ok_or_else(|| CommandError::failed("the choice no longer exists"))
    };
    let mut switched = None;
    let value = match (&field.kind, input) {
        (SettingKind::Text, FieldInput::Text(text)) => {
            (!text.is_empty()).then(|| Value::from(text))
        }
        (SettingKind::Words, FieldInput::Text(text)) => {
            let words = words(&text)?;
            (!words.is_empty()).then(|| Value::from(words))
        }
        (SettingKind::Flag, FieldInput::Switch(on)) => on.then_some(Value::Bool(true)),
        (SettingKind::OneOf(options), FieldInput::Option(index)) => {
            Some(Value::from(option(options, index)?))
        }
        (SettingKind::AnyOf(options), FieldInput::Option(index)) => {
            switched = Some(option(options, index)?);
            None
        }
        _ => return Err(CommandError::failed("this value cannot be changed so")),
    };
    let key = field.key.clone();
    workspace.change(
        cx,
        None,
        Box::new(move |set, _, _| {
            let build = set.build_mut(&name).ok_or(GONE)?;
            let value = match switched {
                None => value,
                Some(option) => {
                    let mut chosen = strings(build.settings.get(&key));
                    match chosen.iter().position(|item| *item == option) {
                        Some(index) => drop(chosen.remove(index)),
                        None => chosen.push(option),
                    }
                    chosen.sort();
                    (!chosen.is_empty()).then(|| Value::from(chosen))
                }
            };
            let changed = format!("{name}: {key} changed");
            match value {
                Some(value) => build.settings.insert(key, value),
                None => build.settings.remove(&key),
            };
            Ok(changed)
        }),
    )
}

/// Changes `what` of run configuration `name` with `edit`.
fn edit_run(
    workspace: &ProjectWorkspace,
    name: String,
    what: &str,
    cx: &mut CommandContext<'_>,
    edit: impl FnOnce(&mut RunConfiguration),
) -> Result<(), CommandError> {
    workspace.change(
        cx,
        None,
        Box::new(move |set, _, _| {
            edit(set.run_mut(&name).ok_or(GONE)?);
            Ok(format!("{name}: {what} changed"))
        }),
    )
}

/// Renames configuration `old` of `kind` to `new`, with its local values
/// and the run configurations that use it.
fn rename(
    workspace: &ProjectWorkspace,
    kind: Kind,
    old: String,
    new: String,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    if old == new {
        return Ok(());
    }
    configurations::check_name(&new).map_err(CommandError::Failed)?;
    let (from, to) = (old.clone(), new.clone());
    workspace.change(
        cx,
        Some((kind, &from, &to)),
        Box::new(move |set, local, _| {
            match kind {
                Kind::Build => {
                    if set.build(&new).is_some() {
                        return Err(format!("a build configuration is already named {new}"));
                    }
                    set.build_mut(&old).ok_or(GONE)?.name.clone_from(&new);
                    for run in &mut set.runs {
                        if run.build.as_deref() == Some(old.as_str()) {
                            run.build = Some(new.clone());
                        }
                    }
                }
                Kind::Run => {
                    if set.run(&new).is_some() {
                        return Err(format!("a run configuration is already named {new}"));
                    }
                    set.run_mut(&old).ok_or(GONE)?.name.clone_from(&new);
                }
            }
            local.rename(kind, &old, &new);
            Ok(format!("Renamed {old} to {new}"))
        }),
    )
}

/// Deletes configuration `name` of `kind` with its local values. The last
/// build configuration stays, and so does one that a run configuration uses.
fn delete(
    workspace: &ProjectWorkspace,
    kind: Kind,
    name: String,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    workspace.change(
        cx,
        None,
        Box::new(move |set, local, _| {
            match kind {
                Kind::Build => {
                    if set.builds.len() == 1 {
                        return Err("the last build configuration cannot be deleted".into());
                    }
                    if let Some(run) = set
                        .runs
                        .iter()
                        .find(|run| run.build.as_deref() == Some(name.as_str()))
                    {
                        return Err(format!("run configuration {} uses {name}", run.name));
                    }
                    set.builds.retain(|build| build.name != name);
                }
                Kind::Run => set.runs.retain(|run| run.name != name),
            }
            local.forget(kind, &name);
            Ok(format!("Deleted configuration {name}"))
        }),
    )
}

impl ViewProvider for ConfigurationsView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        match self.snapshot() {
            Some(snapshot) => ViewContent::TreeForm(self.tree(&snapshot), self.form(&snapshot)),
            None => ViewContent::Tree(TreeModel {
                empty_hint: "Open a project with build configurations.".into(),
                ..TreeModel::default()
            }),
        }
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::TreeSelect(row) | ViewEvent::TreeActivate(row) => {
                *self.selected.borrow_mut() = Some(row);
            }
            ViewEvent::TreeToggle(row) => {
                let mut closed = self.closed.borrow_mut();
                if !closed.remove(&row) {
                    closed.insert(row.clone());
                }
                *self.selected.borrow_mut() = Some(row);
            }
            ViewEvent::FieldChanged(field, input) => {
                self.attempt(cx, |cx| self.change(&field, input, cx))?;
            }
            ViewEvent::InputAction { action, .. } => {
                self.attempt(cx, |cx| self.act(&action, cx))?;
            }
            _ => {}
        }
        Ok(())
    }
}
