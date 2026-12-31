//! Tells Projects which tests and programs a Rust source has, as rust-analyzer knows them.

use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{LocationLink, Position, Uri};
use retrowork_language_server::{LanguageServers, RequestError, RequestHandle};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, DocumentId, DocumentObserver, Shell,
    TextPoint,
};
use retrowork_projects::{
    ProjectWorkspace, Scope, SourceItem, SourceRunnable, SourceTest, SourceTests, TargetKind,
};
use serde::Deserialize;
use serde_json::{Value, json};

const NO_POSITION: &str = "rust-analyzer has no position for this document";
const METHOD: &str = "experimental/runnables";

/// The open document and server analysis that produced the cached ranges.
#[derive(Clone, PartialEq, Eq)]
struct Revision {
    document: DocumentId,
    path: PathBuf,
    text: u64,
    analysis: (u64, u64),
}

enum Probe {
    Waiting(RequestHandle),
    Found(Vec<Runnable>),
    Unavailable(String, Instant),
    Unsupported(String),
}

struct Runnables {
    servers: Rc<LanguageServers>,
    projects: Rc<ProjectWorkspace>,
    probe: Rc<RefCell<Option<(Revision, Probe)>>>,
    /// How many answers rust-analyzer has given.
    answers: Rc<Cell<u64>>,
}

impl Runnables {
    fn revision_of(&self, shell: &Shell, document: DocumentId) -> Result<Revision, String> {
        let document = shell.document(document).ok_or("open a Rust source file")?;
        let path = document
            .backing_file()
            .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
            .ok_or("open a saved Rust source file")?;
        let session = document
            .provider
            .session()
            .ok_or("open a Rust source file")?;
        let analysis = self
            .servers
            .analysis_epoch(document.id, METHOD)
            .map_err(|error| error.to_string())?;
        Ok(Revision {
            document: document.id,
            path: path.to_owned(),
            text: session.revision(),
            analysis,
        })
    }

    fn with_runnables<T>(
        &self,
        revision: &Revision,
        use_runnables: impl FnOnce(&[Runnable]) -> Result<T, String>,
    ) -> Result<T, String> {
        let probe = self.probe.borrow();
        match probe.as_ref().filter(|(key, _)| key == revision) {
            Some((_, Probe::Found(runnables))) => use_runnables(runnables),
            Some((_, Probe::Unavailable(reason, _) | Probe::Unsupported(reason))) => {
                Err(reason.clone())
            }
            _ => Err("waiting for rust-analyzer runnables".into()),
        }
    }

    /// The open project and the target that `runnable` belongs to.
    fn target_of(&self, runnable: &Runnable) -> Result<(PathBuf, Scope), String> {
        let project = self
            .projects
            .project_for_package("cargo", &runnable.root)
            .filter(|project| project.root == runnable.root)
            .ok_or("open the Cargo project of this source first")?;
        let unit = project
            .unit(&runnable.package)
            .ok_or("the Cargo package of this source is unavailable")?;
        let mut targets = unit.targets.iter().filter(|target| {
            target.kind == runnable.kind
                && runnable
                    .target
                    .as_ref()
                    .is_none_or(|name| target.name == *name)
        });
        let target = targets
            .next()
            .filter(|_| targets.next().is_none())
            .ok_or("the Cargo target of this source is unavailable or ambiguous")?;
        let scope = Scope::Target {
            unit: unit.id.clone(),
            target: target.id.clone(),
        };
        Ok((project.root.clone(), scope))
    }

    fn item_of(&self, runnable: &Runnable) -> Result<SourceItem, String> {
        let (root, scope) = self.target_of(runnable)?;
        Ok(SourceItem {
            runnable: runnable.item.clone(),
            root,
            scope,
            arguments: runnable.arguments.clone(),
        })
    }
}

impl SourceTests for Runnables {
    fn revision(&self, shell: &Shell, document: DocumentId) -> Result<u64, String> {
        let revision = self.revision_of(shell, document)?;
        self.with_runnables(&revision, |_| Ok(self.answers.get()))
    }

    fn in_file(&self, shell: &Shell, document: DocumentId) -> Result<Vec<SourceTest>, String> {
        let revision = self.revision_of(shell, document)?;
        let (uri, _) = (self.servers.document_position(shell, document)).ok_or(NO_POSITION)?;
        self.with_runnables(&revision, |runnables| {
            let tests = runnables.iter().filter_map(|test| {
                Some(SourceTest {
                    line: test.declaration_line(&uri)?,
                    item: self.item_of(test),
                })
            });
            Ok(tests.collect())
        })
    }

    fn at(
        &self,
        shell: &Shell,
        document: DocumentId,
        place: TextPoint,
    ) -> Result<SourceItem, String> {
        let revision = self.revision_of(shell, document)?;
        let position = self.servers.position_of(shell, document, place);
        let (uri, position) = position.ok_or(NO_POSITION)?;
        self.with_runnables(&revision, |runnables| {
            let runnable = containing(runnables, &uri, position)
                .ok_or("no runnable test or main function contains the cursor")?;
            self.item_of(runnable)
        })
    }
}

impl DocumentObserver for Runnables {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let document = cx.shell.active_document().map(|document| document.id);
        let current = document.and_then(|document| self.revision_of(cx.shell, document).ok());
        self.refresh(cx.shell, current.as_ref());
    }
}

impl Runnables {
    fn refresh(&self, shell: &Shell, current: Option<&Revision>) {
        let mut cache = self.probe.borrow_mut();
        if cache.as_ref().is_some_and(|(key, _)| Some(key) != current) {
            let stale = cache.take();
            if let Some((_, Probe::Waiting(request))) = stale {
                self.servers.cancel(&request);
            }
        }
        let Some(revision) = current.cloned() else {
            return;
        };
        if let Some((_, result)) = &*cache {
            let Probe::Unavailable(_, retry) = result else {
                return;
            };
            if *retry > Instant::now() {
                self.servers.wake_observers_at(revision.document, *retry);
                return;
            }
        }
        let reply_key = revision.clone();
        let reply_cache = Rc::downgrade(&self.probe);
        let answers = Rc::clone(&self.answers);
        let request = self.servers.probe(
            shell,
            revision.document,
            METHOD,
            |identifier| json!({ "textDocument": identifier }),
            move |result, _| {
                let Some(cache) = reply_cache.upgrade() else {
                    return;
                };
                let mut cache = cache.borrow_mut();
                if let Some((key, probe)) = cache.as_mut()
                    && *key == reply_key
                {
                    answers.set(answers.get() + 1);
                    *probe = match result {
                        Ok(value) => serde_json::from_value::<Vec<ServerRunnable>>(value)
                            .map(|items| {
                                Probe::Found(
                                    items
                                        .into_iter()
                                        .filter_map(Runnable::from_server)
                                        .collect(),
                                )
                            })
                            .unwrap_or_else(|error| {
                                Probe::Unsupported(format!(
                                    "invalid rust-analyzer runnables: {error}"
                                ))
                            }),
                        Err(error) => probe_error(error),
                    };
                }
            },
        );
        let result = request.map_or_else(probe_error, Probe::Waiting);
        if let Probe::Unavailable(_, retry) = &result {
            self.servers.wake_observers_at(revision.document, *retry);
        }
        *cache = Some((revision, result));
    }
}

fn probe_error(error: RequestError) -> Probe {
    let reason = error.to_string();
    match error {
        RequestError::Unsupported { .. } | RequestError::Server { code: -32601, .. } => {
            Probe::Unsupported(reason)
        }
        _ => Probe::Unavailable(reason, Instant::now() + Duration::from_secs(1)),
    }
}

/// A runnable as reported by the language server, including its containing range.
#[derive(Deserialize)]
struct ServerRunnable {
    kind: String,
    location: Option<LocationLink>,
    args: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CargoArguments {
    workspace_root: PathBuf,
    cargo_args: Vec<String>,
    executable_args: Vec<String>,
    override_cargo: Option<String>,
}

/// Cargo identity and harness selection extracted from the structured reply.
struct Runnable {
    location: LocationLink,
    root: PathBuf,
    package: String,
    target: Option<String>,
    kind: TargetKind,
    item: SourceRunnable,
    /// The arguments of the program, or the name of a single test with its options.
    arguments: Vec<String>,
}

impl Runnable {
    fn declaration_line(&self, uri: &Uri) -> Option<usize> {
        (matches!(self.item, SourceRunnable::Test(..)) && self.location.target_uri == *uri)
            .then(|| self.location.target_selection_range.start.line as usize + 1)
    }

    fn from_server(server: ServerRunnable) -> Option<Self> {
        let location = server.location?;
        if server.kind != "cargo" {
            return None;
        }
        let args: CargoArguments = serde_json::from_value(server.args).ok()?;
        if args.override_cargo.is_some() || !args.workspace_root.is_absolute() {
            return None;
        }
        let [command, package_flag, package, target_flag, rest @ ..] = args.cargo_args.as_slice()
        else {
            return None;
        };
        if !matches!(package_flag.as_str(), "--package" | "-p") {
            return None;
        }
        let (kind, target, options) = match target_flag.as_str() {
            "--lib" => (TargetKind::Library, None, rest),
            flag => {
                let (name, options) = rest.split_first()?;
                let kind = match flag {
                    "--bin" => TargetKind::Binary,
                    "--example" => TargetKind::Example,
                    "--test" => TargetKind::Test,
                    _ => return None,
                };
                (kind, Some(name.clone()), options)
            }
        };
        let mut features = Vec::new();
        let mut options = options.iter();
        while let Some(option) = options.next() {
            let value = match option.as_str() {
                "--features" | "-F" => options.next()?.as_str(),
                _ => match option.strip_prefix("--features=") {
                    Some(value) => value,
                    None => continue,
                },
            };
            features.extend(
                value
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|feature| !feature.is_empty())
                    .map(str::to_owned),
            );
        }
        let mut arguments = args.executable_args;
        let item = match command.as_str() {
            "run" if arguments.is_empty() => SourceRunnable::Item("main".to_owned()),
            "test" => {
                let (name, options) = arguments.split_first()?;
                if name.is_empty()
                    || name.starts_with('-')
                    || !options.iter().all(|option| {
                        matches!(
                            option.as_str(),
                            "--exact" | "--include-ignored" | "--show-output" | "--nocapture"
                        )
                    })
                {
                    return None;
                }
                let name = name.clone();
                let is_test =
                    |option: &String| option == "--exact" || option == "--include-ignored";
                let item = if options.iter().any(is_test) {
                    if !options.iter().any(|option| option == "--exact") {
                        arguments.push("--exact".into());
                    }
                    SourceRunnable::Test(name, features)
                } else {
                    arguments.remove(0);
                    SourceRunnable::TestModule(name)
                };
                // Keep parallel test output from splitting the harness result lines.
                arguments.retain(|argument| argument != "--nocapture");
                item
            }
            _ => return None,
        };
        Some(Self {
            location,
            root: args.workspace_root,
            package: package.clone(),
            target,
            kind,
            item,
            arguments,
        })
    }
}

fn containing<'a>(
    runnables: &'a [Runnable],
    uri: &Uri,
    position: Position,
) -> Option<&'a Runnable> {
    runnables
        .iter()
        .filter(|runnable| {
            let range = runnable.location.target_range;
            runnable.location.target_uri == *uri && range.start <= position && position < range.end
        })
        .max_by_key(|runnable| {
            let range = runnable.location.target_range;
            (range.start, Reverse(range.end))
        })
}

/// Asks rust-analyzer about the file in front, and lets Projects know what it has.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: &Rc<LanguageServers>,
    projects: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let runnables = Rc::new(Runnables {
        servers: servers.clone(),
        projects: projects.clone(),
        probe: Rc::default(),
        answers: Rc::default(),
    });
    cx.observe_documents(runnables.clone());
    projects.register_source_tests(cx, "rs", runnables)
}
