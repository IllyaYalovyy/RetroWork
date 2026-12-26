//! The build and run configurations dialog: a tree of the active project's
//! configurations, each value marked with where it is stored.
//!
//! Activating an item (double-click or Enter) runs it: a choice is picked,
//! a switch flips, Use, Duplicate and Delete do what they say, and New
//! creates a configuration. Text values are typed into the field above the
//! tree after selecting their item, and apply on Enter.

use super::*;
use configurations::{
    Kind, Local, Set, SettingField, SettingKind, environment_text, parse_environment, words_text,
};
use serde_json::Value;

/// Marks values stored in the shared project file.
const SHARED: &str = "[shared]";
/// Marks values stored only on this machine.
const LOCAL: &str = "[this machine]";

/// Escapes a configuration name so it cannot contain the `/` that separates
/// the parts of an item id.
fn key(name: &str) -> String {
    name.replace('%', "%25").replace('/', "%2F")
}

fn mark(on: bool, radio: bool) -> &'static str {
    match (on, radio) {
        (true, true) => "(x)",
        (false, true) => "( )",
        (true, false) => "[x]",
        (false, false) => "[ ]",
    }
}

/// The options of a choice field and the values chosen now.
fn options(field: &SettingField, value: Option<&Value>) -> Vec<(String, bool)> {
    match &field.kind {
        SettingKind::OneOf(options) => (options.iter())
            .map(|option| {
                (
                    option.clone(),
                    value.and_then(Value::as_str) == Some(option),
                )
            })
            .collect(),
        SettingKind::AnyOf(options) => {
            let chosen = strings(value);
            (options.iter())
                .map(|option| (option.clone(), chosen.contains(option)))
                .collect()
        }
        _ => Vec::new(),
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    (value.and_then(Value::as_array).into_iter().flatten())
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// How a setting's value reads in the dialog.
fn value_text(field: &SettingField, value: Option<&Value>) -> String {
    match (&field.kind, value) {
        (SettingKind::Words, value) => words_text(&strings(value)),
        (SettingKind::AnyOf(_), value) if !strings(value).is_empty() => strings(value).join(", "),
        (_, Some(Value::String(text))) if !text.is_empty() => text.clone(),
        (SettingKind::Flag, Some(Value::Bool(true))) => "on".into(),
        (SettingKind::Flag, _) => "off".into(),
        _ => "(none)".into(),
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
    error: Option<String>,
    save_status: Option<String>,
}

/// Shows and changes the configurations of the active project.
pub(crate) struct ConfigurationsView {
    workspace: Rc<ProjectWorkspace>,
    /// The selected item, which typed text applies to.
    selected: RefCell<Option<String>>,
    /// Folders whose expansion the user changed.
    toggled: RefCell<BTreeSet<String>>,
}

impl ConfigurationsView {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>) -> Self {
        Self {
            workspace,
            selected: RefCell::default(),
            toggled: RefCell::default(),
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
            error: (configured.error.as_ref()).map(|error| error.message.clone()),
            save_status: session.argument_saves.error(),
        })
    }

    /// A folder, collapsed unless `open` or the user changed it.
    fn folder(&self, id: String, label: String, open: bool, children: Vec<TreeNode>) -> TreeNode {
        let expanded = open != self.toggled.borrow().contains(&id);
        TreeNode::folder(id, label, expanded, children)
    }

    fn build_items(&self, snapshot: &Snapshot) -> Vec<TreeNode> {
        let mut items = Vec::new();
        for build in &snapshot.set.builds {
            let id = format!("b/{}", key(&build.name));
            let mut children = vec![TreeNode::leaf(
                format!("{id}/name"),
                format!("Name: {}  {SHARED}", build.name),
            )];
            for field in &snapshot.fields {
                let field_id = format!("{id}/set/{}", field.key);
                let value = build.settings.get(&field.key);
                let label = format!("{}: {}  {SHARED}", field.label, value_text(field, value));
                children.push(match &field.kind {
                    SettingKind::Flag => TreeNode::leaf(
                        field_id,
                        format!(
                            "{} {}  {SHARED}",
                            mark(value == Some(&Value::Bool(true)), false),
                            field.label
                        ),
                    ),
                    SettingKind::OneOf(_) | SettingKind::AnyOf(_) => {
                        let radio = matches!(field.kind, SettingKind::OneOf(_));
                        let choices = (options(field, value).into_iter().enumerate())
                            .map(|(index, (option, on))| {
                                TreeNode::leaf(
                                    format!("{field_id}/{index}"),
                                    format!("{} {option}", mark(on, radio)),
                                )
                            })
                            .collect();
                        self.folder(field_id, label, false, choices)
                    }
                    SettingKind::Text | SettingKind::Words => TreeNode::leaf(field_id, label),
                });
            }
            let local = snapshot.local.build_environment.get(&build.name);
            children.extend([
                TreeNode::leaf(
                    format!("{id}/env"),
                    format!(
                        "Environment: {}  {SHARED}",
                        environment_text(&build.environment)
                    ),
                ),
                TreeNode::leaf(
                    format!("{id}/local-env"),
                    format!("Environment on this machine: {}  {LOCAL}", hidden(local)),
                ),
                TreeNode::leaf(format!("{id}/use"), "Use this configuration"),
                TreeNode::leaf(format!("{id}/duplicate"), "Duplicate"),
                TreeNode::leaf(format!("{id}/delete"), "Delete"),
            ]);
            let active = snapshot.active_build.as_deref() == Some(build.name.as_str());
            let label = format!("{}{}", build.name, if active { " (active)" } else { "" });
            items.push(self.folder(id, label, false, children));
        }
        items.push(TreeNode::leaf(
            "b-new",
            "New build configuration (activate, or type a name)",
        ));
        items
    }

    fn run_items(&self, snapshot: &Snapshot) -> Vec<TreeNode> {
        let targets = launchable_targets(&snapshot.project);
        let mut items = vec![TreeNode::leaf(
            "r-default",
            format!(
                "{} Selected target in Projects (default)",
                mark(snapshot.active_run.is_none(), true)
            ),
        )];
        for run in &snapshot.set.runs {
            let id = format!("r/{}", key(&run.name));
            let launched = (targets.iter())
                .find(|(unit, target)| unit.id == run.unit && target.id == run.target);
            let current = launched.map_or_else(
                || format!("{} {} (missing)", run.unit, run.target),
                |(unit, target)| target_label(unit, target),
            );
            let target_choices = (targets.iter().enumerate())
                .map(|(index, (unit, target))| {
                    let on = unit.id == run.unit && target.id == run.target;
                    TreeNode::leaf(
                        format!("{id}/target/{index}"),
                        format!("{} {}", mark(on, true), target_label(unit, target)),
                    )
                })
                .collect();
            let mut build_choices = vec![TreeNode::leaf(
                format!("{id}/build/active"),
                format!(
                    "{} The active build configuration",
                    mark(run.build.is_none(), true)
                ),
            )];
            build_choices.extend(
                snapshot
                    .set
                    .builds
                    .iter()
                    .enumerate()
                    .map(|(index, build)| {
                        let on = run.build.as_deref() == Some(build.name.as_str());
                        TreeNode::leaf(
                            format!("{id}/build/{index}"),
                            format!("{} {}", mark(on, true), build.name),
                        )
                    }),
            );
            let directory = (run.working_directory.as_ref()).map_or_else(
                || "(project root)".into(),
                |path| path.display().to_string(),
            );
            let local_directory = (snapshot.local.run_directory.get(&run.name))
                .map_or_else(|| "(none)".into(), |path| path.display().to_string());
            let mut children = vec![
                TreeNode::leaf(
                    format!("{id}/name"),
                    format!("Name: {}  {SHARED}", run.name),
                ),
                self.folder(
                    format!("{id}/target"),
                    format!("Target: {current}  {SHARED}"),
                    false,
                    target_choices,
                ),
                TreeNode::leaf(
                    format!("{id}/arguments"),
                    format!("Arguments: {}  {SHARED}", words_text(&run.arguments)),
                ),
                TreeNode::leaf(
                    format!("{id}/directory"),
                    format!("Working directory: {directory}  {SHARED}"),
                ),
                TreeNode::leaf(
                    format!("{id}/local-directory"),
                    format!("Working directory on this machine: {local_directory}  {LOCAL}"),
                ),
                TreeNode::leaf(
                    format!("{id}/env"),
                    format!(
                        "Environment: {}  {SHARED}",
                        environment_text(&run.environment)
                    ),
                ),
                TreeNode::leaf(
                    format!("{id}/local-env"),
                    format!(
                        "Environment on this machine: {}  {LOCAL}",
                        hidden(snapshot.local.run_environment.get(&run.name))
                    ),
                ),
                self.folder(
                    format!("{id}/build"),
                    format!(
                        "Build configuration: {}  {SHARED}",
                        run.build.as_deref().unwrap_or("the active one")
                    ),
                    false,
                    build_choices,
                ),
                TreeNode::leaf(format!("{id}/use"), "Use this configuration"),
                TreeNode::leaf(format!("{id}/duplicate"), "Duplicate"),
                TreeNode::leaf(format!("{id}/delete"), "Delete"),
            ];
            if launched.is_none_or(|(_, target)| target.kind != TargetKind::Test) {
                let check = mark(run.terminal, false);
                let label =
                    format!("{check} Run in the terminal, to type into the program  {SHARED}");
                children.insert(3, TreeNode::leaf(format!("{id}/terminal"), label));
            }
            let active = snapshot.active_run.as_deref() == Some(run.name.as_str());
            let label = format!("{}{}", run.name, if active { " (active)" } else { "" });
            items.push(self.folder(id, label, false, children));
        }
        items.push(TreeNode::leaf(
            "r-new",
            "New run configuration for the selected target (activate, or type a name)",
        ));
        items
    }

    fn items(&self, snapshot: &Snapshot) -> Vec<TreeNode> {
        let mut items = Vec::new();
        if let Some(error) = &snapshot.error {
            items.push(TreeNode::leaf("error", error.clone()));
        }
        if let Some(status) = &snapshot.save_status {
            items.push(TreeNode::leaf("save-status", status.clone()));
        }
        items.push(TreeNode::leaf(
            "storage",
            format!(
                "{SHARED} values are stored in {}; {LOCAL} values and the active choices only on this computer.",
                config::CONFIG_PATH
            ),
        ));
        items.push(self.folder(
            "builds".into(),
            "Build configurations".into(),
            true,
            self.build_items(snapshot),
        ));
        items.push(self.folder(
            "runs".into(),
            "Run configurations".into(),
            true,
            self.run_items(snapshot),
        ));
        items
    }

    /// Runs the item `node`. Returns `false` for items that do nothing.
    fn activate(&self, node: &str, cx: &mut CommandContext<'_>) -> Result<bool, CommandError> {
        let snapshot = self
            .snapshot()
            .ok_or_else(|| CommandError::failed("no project is open"))?;
        let parts: Vec<&str> = node.split('/').collect();
        let workspace = &self.workspace;
        match parts.as_slice() {
            ["b-new"] => self.create(Kind::Build, None, &snapshot, cx)?,
            ["r-new"] => self.create(Kind::Run, None, &snapshot, cx)?,
            ["r-default"] => workspace.choose(Kind::Run, None, cx)?,
            [kind @ ("b" | "r"), name, action] => {
                let kind = if *kind == "b" { Kind::Build } else { Kind::Run };
                let name = configuration_name(&snapshot, kind, name)?;
                match *action {
                    "use" => workspace.choose(kind, Some(name), cx)?,
                    "duplicate" => self.duplicate(kind, &name, &snapshot, cx)?,
                    "delete" => delete(workspace, kind, name, cx)?,
                    "terminal" => edit_run(workspace, name, cx, |run, _| {
                        run.terminal = !run.terminal;
                        Ok("terminal setting".into())
                    })?,
                    "set" | "name" | "env" | "local-env" | "arguments" | "directory"
                    | "local-directory" => {
                        return Err(CommandError::failed(
                            "type the new value in the field above and press Enter",
                        ));
                    }
                    _ => return Ok(false),
                }
            }
            ["b", name, "set", field] => {
                let name = configuration_name(&snapshot, Kind::Build, name)?;
                let field = find_field(&snapshot, field)?;
                if field.kind != SettingKind::Flag {
                    return Ok(false);
                }
                edit_setting(
                    workspace,
                    name,
                    field.key.clone(),
                    cx,
                    |value| match value {
                        Some(Value::Bool(true)) => None,
                        _ => Some(Value::Bool(true)),
                    },
                )?;
            }
            ["b", name, "set", field, option] => {
                let name = configuration_name(&snapshot, Kind::Build, name)?;
                let field = find_field(&snapshot, field)?;
                let option = (option.parse::<usize>().ok())
                    .and_then(|index| match &field.kind {
                        SettingKind::OneOf(options) | SettingKind::AnyOf(options) => {
                            options.get(index).cloned()
                        }
                        _ => None,
                    })
                    .ok_or_else(|| CommandError::failed("the choice no longer exists"))?;
                let any = matches!(field.kind, SettingKind::AnyOf(_));
                edit_setting(workspace, name, field.key.clone(), cx, move |value| {
                    if !any {
                        return Some(Value::String(option));
                    }
                    let mut chosen = strings(value);
                    match chosen.iter().position(|item| *item == option) {
                        Some(index) => {
                            chosen.remove(index);
                        }
                        None => chosen.push(option),
                    }
                    chosen.sort();
                    (!chosen.is_empty()).then(|| Value::from(chosen))
                })?;
            }
            ["r", name, "target", index] => {
                let name = configuration_name(&snapshot, Kind::Run, name)?;
                let (unit, target) = index
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| {
                        launchable_targets(&snapshot.project)
                            .get(index)
                            .map(|(unit, target)| (unit.id.clone(), target.id.clone()))
                    })
                    .ok_or_else(|| CommandError::failed("the target no longer exists"))?;
                edit_run(workspace, name, cx, move |run, _| {
                    (run.unit, run.target) = (unit, target);
                    Ok("target".into())
                })?;
            }
            ["r", name, "build", choice] => {
                let name = configuration_name(&snapshot, Kind::Run, name)?;
                let build = match *choice {
                    "active" => None,
                    index => Some(
                        (index.parse::<usize>().ok())
                            .and_then(|index| snapshot.set.builds.get(index))
                            .map(|build| build.name.clone())
                            .ok_or_else(|| {
                                CommandError::failed("the build configuration no longer exists")
                            })?,
                    ),
                };
                edit_run(workspace, name, cx, move |run, _| {
                    run.build = build;
                    Ok("build configuration".into())
                })?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Applies typed `text` to the selected item.
    fn type_in(&self, text: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let snapshot = self
            .snapshot()
            .ok_or_else(|| CommandError::failed("no project is open"))?;
        let selected = self.selected.borrow().clone().unwrap_or_default();
        let parts: Vec<&str> = selected.split('/').collect();
        let workspace = &self.workspace;
        let text = text.trim();
        let words = || {
            shlex::split(text).ok_or_else(|| CommandError::failed("the text has an unclosed quote"))
        };
        match parts.as_slice() {
            ["b-new"] => self.create(Kind::Build, Some(text), &snapshot, cx),
            ["r-new"] => self.create(Kind::Run, Some(text), &snapshot, cx),
            [kind @ ("b" | "r"), name, "name"] => {
                let kind = if *kind == "b" { Kind::Build } else { Kind::Run };
                let name = configuration_name(&snapshot, kind, name)?;
                rename(workspace, kind, name, text.to_owned(), cx)?;
                *self.selected.borrow_mut() = None;
                Ok(())
            }
            [kind @ ("b" | "r"), name, scope @ ("env" | "local-env")] => {
                let kind = if *kind == "b" { Kind::Build } else { Kind::Run };
                let name = configuration_name(&snapshot, kind, name)?;
                let environment = parse_environment(text).map_err(CommandError::Failed)?;
                let shared = *scope == "env";
                workspace.change(
                    cx,
                    None,
                    Box::new(move |set, local, _| {
                        let place = if shared { "shared" } else { "this machine's" };
                        match (kind, shared) {
                            (Kind::Build, true) => {
                                set.builds
                                    .iter_mut()
                                    .find(|build| build.name == name)
                                    .ok_or("the configuration no longer exists")?
                                    .environment = environment;
                            }
                            (Kind::Run, true) => {
                                set.runs
                                    .iter_mut()
                                    .find(|run| run.name == name)
                                    .ok_or("the configuration no longer exists")?
                                    .environment = environment;
                            }
                            (Kind::Build, false) => {
                                store(&mut local.build_environment, &name, environment)
                            }
                            (Kind::Run, false) => {
                                store(&mut local.run_environment, &name, environment)
                            }
                        }
                        Ok(format!("{name}: {place} environment changed"))
                    }),
                )
            }
            ["b", name, "set", field] => {
                let name = configuration_name(&snapshot, Kind::Build, name)?;
                let field = find_field(&snapshot, field)?;
                let value = match field.kind {
                    SettingKind::Text => (!text.is_empty()).then(|| Value::from(text)),
                    SettingKind::Words => {
                        let words = words()?;
                        (!words.is_empty()).then(|| Value::from(words))
                    }
                    _ => return Err(CommandError::failed("activate the item to change it")),
                };
                edit_setting(workspace, name, field.key.clone(), cx, move |_| value)
            }
            ["r", name, "arguments"] => {
                let name = configuration_name(&snapshot, Kind::Run, name)?;
                workspace.save_run_arguments(name, words()?, cx)
            }
            ["r", name, "directory"] => {
                let name = configuration_name(&snapshot, Kind::Run, name)?;
                let directory = (!text.is_empty()).then(|| PathBuf::from(text));
                edit_run(workspace, name, cx, move |run, _| {
                    run.working_directory = directory;
                    Ok("working directory".into())
                })
            }
            ["r", name, "local-directory"] => {
                let name = configuration_name(&snapshot, Kind::Run, name)?;
                let directory = PathBuf::from(text);
                if !text.is_empty() && !directory.is_absolute() {
                    return Err(CommandError::failed(
                        "a working directory on this machine must be an absolute path",
                    ));
                }
                workspace.change(
                    cx,
                    None,
                    Box::new(move |_, local, _| {
                        if text.is_empty() {
                            local.run_directory.remove(&name);
                        } else {
                            local.run_directory.insert(name.clone(), directory);
                        }
                        Ok(format!("{name}: this machine's working directory changed"))
                    }),
                )
            }
            _ => Err(CommandError::failed(
                "select a name, text value or New item, then type",
            )),
        }
    }

    /// Creates a configuration of `kind`, named `name` or a new name. A
    /// build configuration starts with the settings of the provider's first
    /// default; a run configuration launches the target selected in
    /// Projects, or the first launchable one.
    fn create(
        &self,
        kind: Kind,
        name: Option<&str>,
        snapshot: &Snapshot,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let name = name.filter(|name| !name.is_empty()).map(str::to_owned);
        let template = {
            let state = self.workspace.state.borrow();
            let session = &state.active;
            (session
                .current
                .as_ref()
                .and_then(|current| current.provider.as_ref()))
            .and_then(|provider| {
                provider
                    .default_build_configurations(&snapshot.project)
                    .into_iter()
                    .next()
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
        self.workspace.change(
            cx,
            None,
            Box::new(move |set, _, _| {
                let created = match kind {
                    Kind::Build => {
                        let names = set.builds.iter().map(|build| build.name.as_str());
                        let name = name.unwrap_or_else(|| unique_name("New configuration", names));
                        let mut build = template.ok_or("this project has no build settings")?;
                        build.name = name.clone();
                        build.environment.clear();
                        set.builds.push(build);
                        name
                    }
                    Kind::Run => {
                        let (unit, target, target_name) =
                            target.ok_or("the project has nothing to launch")?;
                        let names = set.runs.iter().map(|run| run.name.as_str());
                        let name = name.unwrap_or_else(|| unique_name(&target_name, names));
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
        )
    }

    /// Adds a copy of configuration `name`, with this machine's values, as
    /// "<name> copy".
    fn duplicate(
        &self,
        kind: Kind,
        name: &str,
        snapshot: &Snapshot,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let name = name.to_owned();
        let copy = match kind {
            Kind::Build => unique_name(
                &format!("{name} copy"),
                snapshot.set.builds.iter().map(|build| build.name.as_str()),
            ),
            Kind::Run => unique_name(
                &format!("{name} copy"),
                snapshot.set.runs.iter().map(|run| run.name.as_str()),
            ),
        };
        self.workspace.change(
            cx,
            None,
            Box::new(move |set, local, _| {
                match kind {
                    Kind::Build => {
                        let mut build = set
                            .build(&name)
                            .ok_or("the configuration no longer exists")?
                            .clone();
                        build.name = copy.clone();
                        set.builds.push(build);
                        if let Some(environment) = local.build_environment.get(&name).cloned() {
                            local.build_environment.insert(copy.clone(), environment);
                        }
                    }
                    Kind::Run => {
                        let mut run = set
                            .run(&name)
                            .ok_or("the configuration no longer exists")?
                            .clone();
                        run.name = copy.clone();
                        set.runs.push(run);
                        if let Some(environment) = local.run_environment.get(&name).cloned() {
                            local.run_environment.insert(copy.clone(), environment);
                        }
                        if let Some(directory) = local.run_directory.get(&name).cloned() {
                            local.run_directory.insert(copy.clone(), directory);
                        }
                    }
                }
                Ok(format!("Duplicated {name} as {copy}"))
            }),
        )
    }
}

/// Names of the variables in `environment`, without their values.
fn hidden(environment: Option<&BTreeMap<String, String>>) -> String {
    match environment.filter(|environment| !environment.is_empty()) {
        Some(environment) => {
            let names: Vec<&str> = environment.keys().map(String::as_str).collect();
            format!("{} (values hidden)", names.join(" "))
        }
        None => "(none)".into(),
    }
}

/// Puts `environment` under `name`, or removes the entry when it is empty.
fn store(
    map: &mut BTreeMap<String, BTreeMap<String, String>>,
    name: &str,
    environment: BTreeMap<String, String>,
) {
    if environment.is_empty() {
        map.remove(name);
    } else {
        map.insert(name.to_owned(), environment);
    }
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

/// The configuration of `kind` whose escaped name is `escaped`.
fn configuration_name(
    snapshot: &Snapshot,
    kind: Kind,
    escaped: &str,
) -> Result<String, CommandError> {
    let names: Vec<&str> = match kind {
        Kind::Build => snapshot
            .set
            .builds
            .iter()
            .map(|build| build.name.as_str())
            .collect(),
        Kind::Run => snapshot
            .set
            .runs
            .iter()
            .map(|run| run.name.as_str())
            .collect(),
    };
    (names.into_iter())
        .find(|name| key(name) == escaped)
        .map(str::to_owned)
        .ok_or_else(|| CommandError::failed("the configuration no longer exists"))
}

fn find_field<'a>(snapshot: &'a Snapshot, key: &str) -> Result<&'a SettingField, CommandError> {
    (snapshot.fields.iter())
        .find(|field| field.key == key)
        .ok_or_else(|| CommandError::failed("the setting no longer exists"))
}

/// Replaces setting `key` of build configuration `name` with what `edit`
/// makes of its value; `None` removes it.
fn edit_setting(
    workspace: &ProjectWorkspace,
    name: String,
    key: String,
    cx: &mut CommandContext<'_>,
    edit: impl FnOnce(Option<&Value>) -> Option<Value> + 'static,
) -> Result<(), CommandError> {
    workspace.change(
        cx,
        None,
        Box::new(move |set, _, _| {
            let build = (set.builds.iter_mut())
                .find(|build| build.name == name)
                .ok_or("the configuration no longer exists")?;
            match edit(build.settings.get(&key)) {
                Some(value) => build.settings.insert(key.clone(), value),
                None => build.settings.remove(&key),
            };
            Ok(format!("{name}: {key} changed"))
        }),
    )
}

/// Changes run configuration `name` with `edit`, which names what changed.
fn edit_run(
    workspace: &ProjectWorkspace,
    name: String,
    cx: &mut CommandContext<'_>,
    edit: impl FnOnce(&mut RunConfiguration, &Project) -> Result<String, String> + 'static,
) -> Result<(), CommandError> {
    workspace.change(
        cx,
        None,
        Box::new(move |set, _, project| {
            let run = (set.runs.iter_mut())
                .find(|run| run.name == name)
                .ok_or("the configuration no longer exists")?;
            let what = edit(run, project)?;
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
                    set.builds
                        .iter_mut()
                        .find(|build| build.name == old)
                        .ok_or("the configuration no longer exists")?
                        .name = new.clone();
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
                    set.runs
                        .iter_mut()
                        .find(|run| run.name == old)
                        .ok_or("the configuration no longer exists")?
                        .name = new.clone();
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
        ViewContent::Tree(TreeModel {
            roots: self
                .snapshot()
                .map(|snapshot| self.items(&snapshot))
                .unwrap_or_default(),
            selected: self.selected.borrow().clone(),
            empty_hint: "Open a project with build configurations.".into(),
            input: Some(retrowork_platform::InputModel {
                placeholder: "Select a name, value or New item, type, press Enter".into(),
                // Values of this machine may be secrets.
                clear_on_submit: true,
                ..Default::default()
            }),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::TreeSelect(node) => *self.selected.borrow_mut() = Some(node),
            ViewEvent::TreeToggle(node) => {
                let mut toggled = self.toggled.borrow_mut();
                if !toggled.remove(&node) {
                    toggled.insert(node.clone());
                }
                *self.selected.borrow_mut() = Some(node);
            }
            ViewEvent::TreeActivate(node) => {
                *self.selected.borrow_mut() = Some(node.clone());
                self.activate(&node, cx)?;
            }
            ViewEvent::InputSubmitted(text) => self.type_in(&text, cx)?,
            _ => {}
        }
        Ok(())
    }
}
