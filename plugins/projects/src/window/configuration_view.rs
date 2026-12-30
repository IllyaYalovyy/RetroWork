//! The dialog for build, run and test configurations: the configurations of the
//! active project in a tree, and beside it a form with the values of the
//! selected one. A value applies as soon as the user is done with its field.

use super::*;
use configuration_set::{Set, environment_text, parse_environment, words_text};
use configurations::{Kind, Launched, LaunchedMut, Local, SettingField, SettingKind};
use retrowork_platform::{
    FieldInput, FieldValue, FormField, FormModel, FormSection, InputAction, RowMark,
};
use serde_json::Value;

use crate::{
    ActionId, BuildConfiguration, Project, ProjectProvider, RunConfiguration, Scope, Target,
    TargetKind, TestConfiguration, Unit,
};

/// The rows above the configurations of each kind.
const BUILDS: &str = "builds";
const RUNS: &str = "runs";
/// The row that stands for no run configuration.
const TARGET: &str = "selected-target";
/// The rows for tests, and the one that stands for no test configuration.
const TESTS: &str = "tests";
const SELECTED_TESTS: &str = "selected-tests";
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

/// What a test configuration is that names what the project does not have now, or more
/// than one run can have.
const NOT_NOW: RowMark = RowMark {
    meaning: "cannot run now",
    ..MISSING
};
const ACTIVE_NOT_NOW: RowMark = RowMark {
    meaning: "active, cannot run now",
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
        Kind::Test => format!("t/{name}"),
    }
}

/// The configuration of a row, or `None` for the other rows.
fn configuration(row: &str) -> Option<(Kind, &str)> {
    match row.split_once('/')? {
        ("b", name) => Some((Kind::Build, name)),
        ("r", name) => Some((Kind::Run, name)),
        ("t", name) => Some((Kind::Test, name)),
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
pub(super) fn unique_name<'a>(base: &str, names: impl Iterator<Item = &'a str> + Clone) -> String {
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
    /// Whether the build tool of the project runs tests.
    has_tests: bool,
    /// The targets with tests, in project order.
    testable: Vec<(String, Target)>,
    problem: Option<String>,
}

impl Snapshot {
    fn is_active(&self, kind: Kind, name: &str) -> bool {
        let active = match kind {
            Kind::Build => self.active_build.as_deref(),
            _ => self.local.active(kind),
        };
        active == Some(name)
    }

    /// Why the test configuration `name` cannot run now.
    fn test_problem(&self, name: &str) -> Option<String> {
        self.set.test(name)?.obstacle(&self.project)
    }
}

/// The targets of `project` whose tests `provider` can run, with their units.
fn testable_targets(project: &Project, provider: &dyn ProjectProvider) -> Vec<(String, Target)> {
    let targets = (project.units.iter())
        .flat_map(|unit| (unit.targets.iter()).map(|target| (unit.id.clone(), target.clone())));
    targets
        .filter(|(unit, target)| {
            let (unit, target) = (unit.clone(), target.id.clone());
            let scope = Scope::Target { unit, target };
            (provider.availability(project, &ActionId::TEST, &scope)).is_ok()
        })
        .collect()
}

/// Shows and changes the configurations of the active project.
pub(crate) struct ConfigurationsView {
    workspace: Rc<ProjectWorkspace>,
    /// The row that the user selected last.
    selected: RefCell<Option<String>>,
    /// The groups that the user closed.
    closed: RefCell<BTreeSet<String>>,
}

impl ConfigurationsView {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>) -> Self {
        Self {
            workspace,
            selected: RefCell::default(),
            closed: RefCell::default(),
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
            has_tests: (provider.availability(project, &ActionId::TEST, &Scope::Project)).is_ok(),
            testable: testable_targets(project, provider.as_ref()),
            problem: (configured.error.as_ref()).map(|error| error.message.clone()),
        })
    }

    /// Selects what Run starts now, for a user who opens the dialog.
    pub(crate) fn open(&self) {
        *self.selected.borrow_mut() = None;
        self.workspace.shared.look();
    }

    /// The row that the form is about: the one the user selected, or else what
    /// Run starts now. The file may have lost its configuration; the form does
    /// not turn to another one, which would get what the user types.
    fn selected(&self, snapshot: &Snapshot) -> String {
        let selected = self.selected.borrow().clone();
        selected.unwrap_or_else(|| {
            let run = snapshot.local.active(Kind::Run);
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
        let target = in_use(target, snapshot.local.active(Kind::Run).is_none());
        let runs = snapshot.set.runs.iter();
        // A configuration that cannot run now says so in place of being active alone.
        let marked = |kind: Kind, name: &str, [mark, active]: [RowMark; 2]| {
            let mark = match snapshot.is_active(kind, name) {
                true => active,
                false => mark,
            };
            TreeNode {
                mark: Some(mark),
                ..TreeNode::leaf(row(kind, name), name).with_detail(mark.meaning)
            }
        };
        let runs = runs.map(|run| match run.missing_target(&snapshot.project) {
            None => leaf(Kind::Run, &run.name),
            Some(_) => marked(Kind::Run, &run.name, [MISSING, ACTIVE_MISSING]),
        });
        let selection = TreeNode::leaf(SELECTED_TESTS, "Selected Tests");
        let selection = in_use(selection, snapshot.local.active(Kind::Test).is_none());
        let tests = snapshot.set.tests.iter();
        let tests = tests.map(|test| match test.obstacle(&snapshot.project) {
            None => leaf(Kind::Test, &test.name),
            Some(_) => marked(Kind::Test, &test.name, [NOT_NOW, ACTIVE_NOT_NOW]),
        });
        let group = |id: &str, label: &str, rows| {
            TreeNode::folder(id, label, !self.closed.borrow().contains(id), rows)
        };
        let runs = std::iter::once(target).chain(runs).collect();
        let mut roots = vec![
            group(BUILDS, "Build Configurations", builds),
            group(RUNS, "Run Configurations", runs),
        ];
        let mut actions = vec![
            action("new-run", "New Run Configuration", true),
            action("new-build", "New Build Configuration", true),
        ];
        if snapshot.has_tests || !snapshot.set.tests.is_empty() {
            let tests = std::iter::once(selection).chain(tests).collect();
            roots.push(group(TESTS, "Test Configurations", tests));
            let new = action("new-test", "New Test Configuration", snapshot.has_tests);
            actions.insert(1, new);
        }
        TreeModel {
            roots,
            selected: Some(self.selected(snapshot)).filter(|row| {
                configuration(row).is_none_or(|(kind, name)| snapshot.set.has(kind, name))
            }),
            actions,
            ..TreeModel::default()
        }
    }

    fn form(&self, snapshot: &Snapshot) -> FormModel {
        let selected = self.selected(snapshot);
        let form = match configuration(&selected) {
            Some((kind, name)) if !snapshot.set.has(kind, name) => FormModel {
                title: name.to_owned(),
                problem: Some(format!(
                    "{} has no configuration {name} now.",
                    config::CONFIG_PATH
                )),
                ..FormModel::default()
            },
            Some((Kind::Build, name)) => build_form(snapshot, name),
            Some((Kind::Run, name)) => run_form(snapshot, name),
            Some((Kind::Test, name)) => test_form(snapshot, name),
            None => group_form(snapshot, &selected),
        };
        FormModel {
            problem: snapshot.problem.clone().or(form.problem),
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
            "Run and Debug start what is selected in Projects. To give a program \
             arguments, an environment or a terminal, make a run configuration for it.",
        ),
        RUNS => (
            "Run Configurations",
            "A run configuration starts one program or test, with its own arguments, \
             working directory and environment.",
        ),
        SELECTED_TESTS => (
            "Selected Tests",
            "Test and Test with Coverage run the tests of what is selected in Projects. To \
             run the same tests again and again, make a test configuration for them, or save \
             a run in Test Results as one.",
        ),
        TESTS => (
            "Test Configurations",
            "A test configuration runs the tests of the project, of some packages, of one \
             target or of one module, or single tests, with their own arguments, working \
             directory and environment.",
        ),
        _ => (
            "Build Configurations",
            "A build configuration says how the project is built. The active one counts for \
             Build, Run, Test and Debug.",
        ),
    };
    let kind = match selected {
        TARGET => Some(Kind::Run),
        SELECTED_TESTS => Some(Kind::Test),
        _ => None,
    };
    let actions = kind.map(|kind| action("use", "Use", snapshot.local.active(kind).is_some()));
    FormModel {
        title: title.into(),
        detail: Some(detail.into()),
        actions: actions.into_iter().collect(),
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
    let problem = match kind {
        Kind::Build => None,
        Kind::Run => (snapshot.set.run(name))
            .filter(|run| run.missing_target(&snapshot.project).is_some())
            .map(|run| {
                format!(
                    "The project has no target {} in {} now. It may be on another branch. This \
                     configuration is kept, and can run again when the target is back.",
                    run.target, run.unit
                )
            }),
        Kind::Test => (snapshot.test_problem(name))
            .map(|reason| format!("This cannot run now: {reason}. The configuration is kept.")),
    };
    let deletable = kind != Kind::Build || snapshot.set.builds.len() > 1;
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
    let (mut shared, local) = launched_fields(snapshot, run.launched(), "--verbose 'two words'");
    shared.insert(0, FormField::new("target", "Target", target));
    let is_test = chosen.is_some_and(|index| targets[index].1.kind == TargetKind::Test);
    if !is_test {
        let terminal = FormField::new(
            "terminal",
            "Run in the terminal",
            FieldValue::Switch(run.terminal),
        );
        shared.insert(2, terminal.with_detail("To type into the program."));
    }
    configuration_form(snapshot, (Kind::Run, name), shared, local)
}

fn test_form(snapshot: &Snapshot, name: &str) -> FormModel {
    let test = snapshot.set.test(name).expect("the row exists");
    let mut fields = Vec::new();
    let units = unit_choices(&snapshot.project, test);
    if units.len() > 1 || !test.units.is_empty() {
        let options = units.into_iter().map(|(id, label)| {
            let is_chosen = test.units.contains(&id);
            (label, is_chosen)
        });
        let units = FormField::new("units", "Packages", FieldValue::AnyOf(options.collect()));
        fields.push(units.with_detail("Without any, the tests of the whole project run."));
    }
    let chosen = match &test.target {
        None => Some(0),
        Some(target) => (snapshot.testable.iter())
            .position(|(unit, found)| test.units == [unit.as_str()] && found.id == *target)
            .map(|index| index + 1),
    };
    let label = |(id, target): &(String, Target)| match snapshot.project.unit(id) {
        Some(unit) => target_label(unit, target),
        None => target.name.clone(),
    };
    let target = FieldValue::OneOf {
        options: std::iter::once("All of them".to_owned())
            .chain(snapshot.testable.iter().map(label))
            .collect(),
        chosen,
        otherwise: format!(
            "{} {} (missing)",
            test.units.join(" "),
            test.target.as_deref().unwrap_or_default()
        ),
    };
    fields.push(FormField::new("target", "Target", target));
    if test.target.is_some() || test.module.is_some() {
        let module = FieldValue::text(test.module.as_deref().unwrap_or_default(), "All of them");
        fields.push(FormField::new("module", "Module", module));
    }
    let names = FieldValue::text(words_text(&test.tests), "All of them");
    fields.push(
        FormField::new("tests", "Tests", names)
            .with_detail("Single tests by their names in Test Results, with spaces between them."),
    );
    if !test.features.is_empty() {
        let features = FieldValue::text(words_text(&test.features), "");
        fields.push(
            FormField::new("features", "Features", features)
                .with_detail("What the tests need besides the build configuration."),
        );
    }
    let (shared, local) = launched_fields(snapshot, test.launched(), "For the test program");
    fields.extend(shared);
    configuration_form(snapshot, (Kind::Test, name), fields, local)
}

/// The ids and labels of the units that `test` can have: those of the project, and after
/// them what it names and the project does not have.
fn unit_choices(project: &Project, test: &TestConfiguration) -> Vec<(String, String)> {
    let present = project.units.iter();
    let present = present.map(|unit| (unit.id.clone(), unit.name.clone()));
    let missing = (test.units.iter()).filter(|unit| project.unit(unit).is_none());
    let missing = missing.map(|unit| (unit.clone(), format!("{unit} (missing)")));
    present.chain(missing).collect()
}

/// The fields for what run and test configurations have in common: the shared ones, and
/// those that stay on this computer. `hint` is an example of arguments.
fn launched_fields(
    snapshot: &Snapshot,
    launched: Launched<'_>,
    hint: &str,
) -> (Vec<FormField>, Vec<FormField>) {
    let builds = snapshot.set.builds.iter().map(|build| build.name.clone());
    let build = FieldValue::OneOf {
        options: std::iter::once("The active one".to_owned())
            .chain(builds)
            .collect(),
        chosen: match launched.build {
            None => Some(0),
            Some(name) => (snapshot.set.builds.iter())
                .position(|build| build.name == name)
                .map(|index| index + 1),
        },
        otherwise: launched.build.unwrap_or_default().to_owned(),
    };
    let path = |path: Option<&Path>| path.map(|path| path.display().to_string());
    let directory = path(launched.working_directory).unwrap_or_default();
    let local = &snapshot.local;
    let local_directory = local.directory(launched.kind, launched.name);
    let local_directory = path(local_directory.map(PathBuf::as_path)).unwrap_or_default();
    let shared = vec![
        FormField::new(
            "arguments",
            "Arguments",
            FieldValue::text(words_text(launched.arguments), hint),
        ),
        FormField::new(
            "directory",
            "Working directory",
            FieldValue::text(
                directory,
                match launched.kind {
                    Kind::Test => "The usual one of the tests",
                    _ => "The folder of the project",
                },
            ),
        ),
        environment_field(launched.environment),
        FormField::new("build", "Build configuration", build),
    ];
    let local = vec![
        FormField::new(
            "local-directory",
            "Working directory",
            FieldValue::text(local_directory, "The one above"),
        ),
        local_environment_field(local.environments(launched.kind).get(launched.name)),
    ];
    (shared, local)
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
            (_, "arguments", FieldInput::Text(text)) => {
                let arguments = words(&text)?;
                edit_launched(workspace, (kind, name), "arguments", cx, |launched| {
                    *launched.arguments = arguments;
                })
            }
            (_, "directory", FieldInput::Text(text)) => {
                let directory = (!text.is_empty()).then(|| PathBuf::from(text));
                edit_launched(
                    workspace,
                    (kind, name),
                    "working directory",
                    cx,
                    |launched| {
                        *launched.working_directory = directory;
                    },
                )
            }
            (_, "local-directory", FieldInput::Text(text)) => {
                set_local_directory(workspace, (kind, name), PathBuf::from(text), cx)
            }
            (_, "build", FieldInput::Option(index)) => {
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
                edit_launched(
                    workspace,
                    (kind, name),
                    "build configuration",
                    cx,
                    |launched| {
                        *launched.build = build;
                    },
                )
            }
            (Kind::Run, field, input) => change_run(workspace, &snapshot, name, field, input, cx),
            (Kind::Test, field, input) => change_test(workspace, &snapshot, name, field, input, cx),
        }
    }

    /// The configuration that the form shows.
    fn edited(&self) -> Result<(Snapshot, Kind, String), CommandError> {
        let snapshot =
            (self.snapshot()).ok_or_else(|| CommandError::failed("no project is open"))?;
        let selected = self.selected(&snapshot);
        let (kind, name) = configuration(&selected)
            .ok_or_else(|| CommandError::failed("select a configuration first"))?;
        if !snapshot.set.has(kind, name) {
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
            "new-test" => self.create(Kind::Test, cx)?,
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
                let is_selected = |row: &str| self.selected.borrow().as_deref() == Some(row);
                let (kind, name) = match self.edited() {
                    Ok((_, kind, name)) => (kind, Some(name)),
                    Err(_) if is_selected(SELECTED_TESTS) => (Kind::Test, None),
                    Err(_) => (Kind::Run, None),
                };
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
    /// launches the target selected in Projects, or the first launchable one; a test
    /// configuration has the tests of what is selected there.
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
            Box::new(|set, _, project| {
                created = match kind {
                    Kind::Build => {
                        let name = unique_name("New configuration", set.names(kind).into_iter());
                        let mut build = template.ok_or("this project has no build settings")?;
                        build.name.clone_from(&name);
                        build.environment.clear();
                        set.builds.push(build);
                        name
                    }
                    Kind::Run => {
                        let (unit, target, target_name) =
                            target.ok_or("the project has nothing to launch")?;
                        let name = unique_name(&target_name, set.names(kind).into_iter());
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
                    Kind::Test => {
                        let base = ProjectWorkspace::short_name(project, &selected);
                        let name = unique_name(&base, set.names(kind).into_iter());
                        set.tests
                            .push(TestConfiguration::of(name.clone(), &selected));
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
        let names = snapshot.set.names(kind);
        let copy = unique_name(&format!("{name} copy"), names.into_iter());
        self.workspace.change(
            cx,
            None,
            Box::new(|set, local, _| {
                let copied = copy.clone();
                match kind {
                    Kind::Build => {
                        let build = set.build(name).ok_or(GONE)?.clone();
                        set.builds.push(BuildConfiguration {
                            name: copied,
                            ..build
                        });
                    }
                    Kind::Run => {
                        let run = set.run(name).ok_or(GONE)?.clone();
                        set.runs.push(RunConfiguration {
                            name: copied,
                            ..run
                        });
                    }
                    Kind::Test => {
                        let test = set.test(name).ok_or(GONE)?.clone();
                        set.tests.push(TestConfiguration {
                            name: copied,
                            ..test
                        });
                    }
                }
                local.copy(kind, name, &copy);
                Ok(format!("Duplicated {name} as {copy}"))
            }),
        )?;
        Ok(row(kind, &copy))
    }
}

/// Why an answer that does not fit its field changes nothing.
const NOT_SO: &str = "this value cannot be changed so";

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
        .filter(|(unit, target)| super::configuration_set::launchable(project, &unit.id, target))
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
                    _ => set.launched_mut(kind, &name).ok_or(GONE)?.environment,
                }) = environment;
                return Ok(changed);
            }
            let map = local.environments_mut(kind);
            if environment.is_empty() {
                map.remove(&name);
            } else {
                map.insert(name, environment);
            }
            Ok(changed)
        }),
    )
}

/// Sets the working directory that a configuration has on this computer. An
/// empty one leaves the shared one in effect.
fn set_local_directory(
    workspace: &ProjectWorkspace,
    (kind, name): (Kind, String),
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
            local.set_directory(kind, &name, (!is_empty).then_some(directory));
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

/// Applies what the user made of a `field` that only run configurations have.
fn change_run(
    workspace: &ProjectWorkspace,
    snapshot: &Snapshot,
    name: String,
    field: &str,
    input: FieldInput,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    match (field, input) {
        ("terminal", FieldInput::Switch(on)) => {
            edit(workspace, name, "terminal setting", cx, |set, name| {
                set.run_mut(name)?.terminal = on;
                Some(())
            })
        }
        ("target", FieldInput::Option(index)) => {
            let targets = launchable_targets(&snapshot.project);
            let (unit, target) = (targets.get(index))
                .map(|(unit, target)| (unit.id.clone(), target.id.clone()))
                .ok_or_else(|| CommandError::failed("the target no longer exists"))?;
            edit(workspace, name, "target", cx, |set, name| {
                let run = set.run_mut(name)?;
                (run.unit, run.target) = (unit, target);
                Some(())
            })
        }
        _ => Err(CommandError::failed(NOT_SO)),
    }
}

/// Applies what the user made of a `field` that only test configurations have. A choice
/// takes back a narrower one that it does not agree with.
fn change_test(
    workspace: &ProjectWorkspace,
    snapshot: &Snapshot,
    name: String,
    field: &str,
    input: FieldInput,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let mut test = (snapshot.set.test(&name))
        .cloned()
        .ok_or_else(|| CommandError::failed(GONE))?;
    let what = match (field, input) {
        ("units", FieldInput::Option(index)) => {
            let units = unit_choices(&snapshot.project, &test);
            let (unit, _) = (units.into_iter().nth(index))
                .ok_or_else(|| CommandError::failed("the package no longer exists"))?;
            match test.units.iter().position(|chosen| *chosen == unit) {
                Some(index) => drop(test.units.remove(index)),
                None => test.units.push(unit),
            }
            (test.target, test.module) = (None, None);
            "packages"
        }
        ("target", FieldInput::Option(0)) => {
            (test.target, test.module) = (None, None);
            "target"
        }
        ("target", FieldInput::Option(index)) => {
            let (unit, target) = (snapshot.testable.get(index - 1))
                .ok_or_else(|| CommandError::failed("the target no longer exists"))?;
            if (&test.units[..], test.target.as_ref())
                != (std::slice::from_ref(unit), Some(&target.id))
            {
                test.module = None;
            }
            (test.units, test.target) = (vec![unit.clone()], Some(target.id.clone()));
            "target"
        }
        ("module", FieldInput::Text(text)) => {
            test.module = (!text.is_empty()).then_some(text);
            "module"
        }
        ("tests", FieldInput::Text(text)) => {
            test.tests = words(&text)?;
            "tests"
        }
        ("features", FieldInput::Text(text)) => {
            test.features = words(&text)?;
            "features"
        }
        _ => return Err(CommandError::failed(NOT_SO)),
    };
    edit(workspace, name, what, cx, |set, name| {
        *set.test_mut(name)? = test;
        Some(())
    })
}

/// Changes `what` of the run or test configuration `name` with `change`.
fn edit_launched(
    workspace: &ProjectWorkspace,
    (kind, name): (Kind, String),
    what: &str,
    cx: &mut CommandContext<'_>,
    change: impl FnOnce(LaunchedMut<'_>),
) -> Result<(), CommandError> {
    edit(workspace, name, what, cx, |set, name| {
        change(set.launched_mut(kind, name)?);
        Some(())
    })
}

/// Changes `what` of the configuration `name` with `change`, which finds it if it still
/// exists.
fn edit(
    workspace: &ProjectWorkspace,
    name: String,
    what: &str,
    cx: &mut CommandContext<'_>,
    change: impl FnOnce(&mut Set, &str) -> Option<()>,
) -> Result<(), CommandError> {
    workspace.change(
        cx,
        None,
        Box::new(move |set, _, _| {
            change(set, &name).ok_or(GONE)?;
            Ok(format!("{name}: {what} changed"))
        }),
    )
}

/// Renames configuration `old` of `kind` to `new`, with its local values
/// and the run and test configurations that use it.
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
    configuration_set::check_name(&new).map_err(CommandError::Failed)?;
    let (from, to) = (old.clone(), new.clone());
    workspace.change(
        cx,
        Some((kind, &from, &to)),
        Box::new(move |set, local, _| {
            if set.has(kind, &new) {
                let kind = kind.key();
                return Err(format!("a {kind} configuration is already named {new}"));
            }
            match kind {
                Kind::Build => {
                    set.build_mut(&old).ok_or(GONE)?.name.clone_from(&new);
                    let runs = set.runs.iter_mut().map(|run| &mut run.build);
                    let tests = set.tests.iter_mut().map(|test| &mut test.build);
                    for build in runs.chain(tests) {
                        if build.as_deref() == Some(old.as_str()) {
                            *build = Some(new.clone());
                        }
                    }
                }
                Kind::Run => (set.run_mut(&old).ok_or(GONE)?.name).clone_from(&new),
                Kind::Test => (set.test_mut(&old).ok_or(GONE)?.name).clone_from(&new),
            }
            local.rename(kind, &old, &new);
            Ok(format!("Renamed {old} to {new}"))
        }),
    )
}

/// Deletes configuration `name` of `kind` with its local values. The last
/// build configuration stays, and so does one that a run or test configuration uses.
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
                    if let Some(user) = set.users(&name).next() {
                        let kind = user.kind.key();
                        return Err(format!("{kind} configuration {} uses {name}", user.name));
                    }
                    set.builds.retain(|build| build.name != name);
                }
                Kind::Run => set.runs.retain(|run| run.name != name),
                Kind::Test => set.tests.retain(|test| test.name != name),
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
            ViewEvent::FieldChanged(field, input) => self.change(&field, input, cx)?,
            ViewEvent::InputAction { action, .. } => self.act(&action, cx)?,
            _ => {}
        }
        Ok(())
    }
}
