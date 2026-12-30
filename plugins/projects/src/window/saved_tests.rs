//! Keeps the run that Test Results shows as a test configuration.

use super::*;
use config::CONFIG_PATH;
use configurations::Kind;
use retrowork_platform::{NamePart, NameRequest, counted};
use testing::TestRun;

use crate::{ProjectProvider, SourceRunnable, TestConfiguration};

const TITLE: &str = "Save as Configuration…";

/// A run as a configuration, with what of it stays on this computer.
struct Saved {
    test: TestConfiguration,
    environment: BTreeMap<String, String>,
    directory: Option<PathBuf>,
}

impl Saved {
    /// The configuration `name` that repeats `run` in the project at `root`. Values that
    /// come from this computer are kept out of what is shared.
    fn of(run: &TestRun, name: &str, root: &Path, provider: &dyn ProjectProvider) -> Self {
        let (launch, settings) = (&run.launch, &run.settings);
        let (module, tests) = match (&launch.selected_tests, &launch.source) {
            (Some(chosen), _) => (None, chosen.names.clone()),
            (None, Some(SourceRunnable::TestModule(module))) => (Some(module.clone()), Vec::new()),
            (None, Some(SourceRunnable::Item(name) | SourceRunnable::Test(name, _))) => {
                (None, vec![name.clone()])
            }
            (None, None) => (None, Vec::new()),
        };
        let launched = launch.launched();
        let shared = launched.map(|launched| launched.environment.clone());
        let shared = shared.unwrap_or_default();
        let environment = (settings.environment.iter())
            .filter(|(name, value)| shared.get(*name) != Some(*value))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let working_directory = launched
            .and_then(|launched| launched.working_directory)
            .map(Path::to_owned);
        let is_shared = (working_directory.as_ref()).map(|path| root.join(path));
        let directory =
            (settings.directory.clone()).filter(|path| Some(path) != is_shared.as_ref());
        Self {
            test: TestConfiguration {
                module,
                arguments: other_arguments(&launch.base, &launch.scope, &tests, provider),
                tests,
                features: launch.features().to_vec(),
                working_directory,
                environment: shared,
                build: settings.build.as_ref().map(|build| build.name.clone()),
                ..TestConfiguration::of(name.to_owned(), &launch.scope)
            },
            environment,
            directory,
        }
    }
}

/// `arguments` without the words that select `tests`, which the configuration names.
fn other_arguments(
    arguments: &[String],
    scope: &Scope,
    tests: &[String],
    provider: &dyn ProjectProvider,
) -> Vec<String> {
    // The words of one test show which they are. Many tests can be too many arguments.
    let one = &tests[..tests.len().min(1)];
    let select = |arguments: &[String]| provider.select_tests(arguments, scope, one);
    let (Some(_), Ok(mut others), Ok(selecting)) = (one.first(), select(arguments), select(&[]))
    else {
        return arguments.to_vec();
    };
    for word in selecting {
        if let Some(position) = others.iter().rposition(|other| *other == word) {
            others.remove(position);
        }
    }
    others
}

impl ProjectWorkspace {
    /// Asks for a name, and with an answer keeps the last test run as a configuration.
    fn save_tests(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if cx.args.is_none() {
            let request = self.save_request().map_err(CommandError::Failed)?;
            cx.shell.ask_name(request);
            return Ok(());
        }
        let name = cx.string_arg("name")?.trim().to_owned();
        configuration_set::check_name(&name).map_err(CommandError::Failed)?;
        let saved = {
            let state = self.state.borrow();
            let (run, current) = shown(&state.active).map_err(CommandError::Failed)?;
            let provider = (current.provider.as_ref())
                .ok_or_else(|| CommandError::failed("this project has no build-tool provider"))?;
            Saved::of(run, &name, &current.project.root, provider.as_ref())
        };
        self.change(
            cx,
            None,
            Box::new(move |set, local, _| {
                if set.has(Kind::Test, &name) {
                    return Err(format!("a test configuration is already named {name}"));
                }
                set.tests.push(saved.test);
                if !saved.environment.is_empty() {
                    (local.environments_mut(Kind::Test)).insert(name.clone(), saved.environment);
                }
                local.set_directory(Kind::Test, &name, saved.directory);
                Ok(format!(
                    "Saved test configuration {name}. Choose it beside Test."
                ))
            }),
        )
    }

    /// The question for the name, which says what is kept.
    fn save_request(&self) -> Result<NameRequest, String> {
        let state = self.state.borrow();
        let session = &state.active;
        let (run, current) = shown(session)?;
        let project = &current.project;
        let launch = &run.launch;
        let build = run.settings.build.as_ref().map(|build| build.name.as_str());
        let tests = match &launch.selected_tests {
            Some(chosen) => format!(", {}", counted(chosen.names.len(), "test")),
            None => String::new(),
        };
        let base = launch.launched().map_or_else(
            || Self::short_name(project, &launch.scope),
            |launched| launched.name.to_owned(),
        );
        let names = session.configured.set.names(Kind::Test);
        Ok(NameRequest {
            kind: "save-test-configuration",
            title: "Save as Test Configuration".into(),
            detail: format!(
                "{}{tests}. Kept in {CONFIG_PATH}, for everyone who works on the project.",
                launch.describe_with("Test", project, build, false)
            ),
            confirm: "Save",
            name: configuration_view::unique_name(&base, names.into_iter()),
            selected: NamePart::All,
            problem: None,
            is_secret: false,
            cancel: None,
            command: CommandId::literal(COMMAND_SAVE_TESTS),
            args: serde_json::Map::new(),
        })
    }

    /// The name of what `scope` stands for, without more about it.
    pub(super) fn short_name(project: &Project, scope: &Scope) -> String {
        let unit = |id: &String| project.unit(id);
        let name = match scope {
            Scope::Target { unit: id, target } => unit(id)
                .and_then(|unit| unit.targets.iter().find(|found| found.id == *target))
                .map(|target| &target.name),
            Scope::Unit(id) => unit(id).map(|unit| &unit.name),
            Scope::Project | Scope::Units(_) => None,
        };
        name.unwrap_or(&project.name).clone()
    }

    fn can_save_tests(&self) -> Result<(), String> {
        shown(&self.state.borrow().active).map(drop)
    }
}

/// The run in Test Results, with its project.
fn shown(session: &Session) -> Result<(&TestRun, &ProjectSession), String> {
    let run = session.tests.as_ref();
    run.zip(session.current.as_ref())
        .ok_or_else(|| "no tests have run in this project yet".into())
}

/// Adds the command and its button in Test Results.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let command = CommandId::literal(COMMAND_SAVE_TESTS);
    let saving = Rc::clone(workspace);
    cx.register_command(
        CommandDefinition::new(
            command.clone(),
            "Save Tests as Configuration…",
            move |cx| saving.save_tests(cx),
        )
        .available_when(|_, services, _| {
            let workspace = services.get::<ProjectWorkspace>();
            workspace
                .ok_or("project service unavailable")?
                .can_save_tests()
        })
        .described_by(|_, _| TITLE.to_owned()),
    )?;
    let menu = MenuId::literal(MENU_RUN);
    let title = "Save Tests as Configuration…";
    cx.menu_item(menu, "save-tests", title, command.clone(), None, 204)?;
    let results = ViewId::literal(VIEW_TESTS);
    cx.view_action(results.clone(), "save", command.clone(), None, 2)?;
    cx.view_action_in_words(&results, &command)
}
