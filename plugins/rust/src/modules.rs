//! Lists the modules of each crate in the Projects tree, and tells which
//! crates a source belongs to.
//!
//! A worker reads the declarations from the sources, with the text of open
//! files as it is in their editors. It is asked again when what it read may
//! have changed.

pub(crate) mod reader;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::Duration,
};

use retrowork_cargo::CargoSettings;
use retrowork_language_server::{LanguageServers, WorkspaceAnalysis};
use retrowork_platform::{
    ActivationContext, ActivationError, DocumentObserver, Inbox, ModuleResource, RowKind, Shell,
    TreeNode,
};
use retrowork_projects::{
    BuildConfiguration, Project, ProjectWorkspace, SourceLink, SourceTreeTarget, SourceTrees,
    TargetSourceTree, Unit, module_id,
};

use reader::{Body, Build, Module, OpenTexts, Reader, Revision};

const SERVER: &str = "rust-analyzer";
/// How long the text stays as it is before its modules are read again.
const REST: Duration = Duration::from_millis(400);

/// A target of the project at a root.
type Key = (PathBuf, SourceTreeTarget);
type Modules = Result<Vec<Module>, String>;

/// What the worker is to find out, and all that its answer depends on.
#[derive(Clone, Default, PartialEq)]
struct Question {
    /// Targets whose modules are on screen.
    shown: BTreeSet<Key>,
    /// Files of each project whose targets are wanted.
    files: BTreeMap<PathBuf, Vec<PathBuf>>,
    /// Every target of the open projects.
    targets: BTreeMap<Key, Build>,
    /// Counts how often files were added, removed or renamed.
    refreshes: u64,
    texts: Texts,
}

/// The versions of the texts that editors and language servers know.
#[derive(Clone, Default, PartialEq)]
struct Texts {
    open: BTreeMap<PathBuf, Revision>,
    analyzed: BTreeMap<PathBuf, WorkspaceAnalysis>,
}

struct Answer {
    modules: BTreeMap<Key, Modules>,
    owned: BTreeMap<Key, Vec<PathBuf>>,
}

/// The newest question and the newest answer.
#[derive(Default)]
struct Exchange {
    question: Option<(Question, OpenTexts)>,
    answer: Option<Answer>,
}

struct Shown {
    modules: Modules,
    tree: Rc<TargetSourceTree>,
}

pub(super) struct CrateModules {
    projects: Rc<ProjectWorkspace>,
    servers: Rc<LanguageServers>,
    inbox: Inbox,
    refreshes: Cell<u64>,
    asked: RefCell<Question>,
    exchange: Arc<Mutex<Exchange>>,
    /// Wakes the worker, which starts with the first question.
    worker: RefCell<Option<SyncSender<()>>>,
    shown: RefCell<BTreeMap<Key, Shown>>,
    owned: RefCell<BTreeMap<Key, Rc<[PathBuf]>>>,
}

/// Adds the modules to the Projects tree.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    projects: &Rc<ProjectWorkspace>,
    servers: &Rc<LanguageServers>,
) -> Result<Rc<CrateModules>, ActivationError> {
    let modules = Rc::new(CrateModules {
        projects: projects.clone(),
        servers: servers.clone(),
        inbox: cx.inbox(),
        refreshes: Cell::default(),
        asked: RefCell::default(),
        exchange: Arc::default(),
        worker: RefCell::default(),
        shown: RefCell::default(),
        owned: RefCell::default(),
    });
    let (trees, owners) = (Rc::downgrade(&modules), Rc::downgrade(&modules));
    projects.register_source_trees(
        cx,
        "cargo",
        SourceTrees {
            tree: Rc::new(move |root, target| {
                (trees.upgrade())
                    .and_then(|modules| {
                        let shown = modules.shown.borrow();
                        let shown = shown.get(&(root.to_owned(), target.clone()))?;
                        Some(shown.tree.clone())
                    })
                    .unwrap_or_else(|| Rc::new(message("Reading modules…".into())))
            }),
            diagnostic_paths: Rc::new(move |root, target| {
                (owners.upgrade())
                    .and_then(|modules| {
                        let owned = modules.owned.borrow();
                        owned.get(&(root.to_owned(), target.clone())).cloned()
                    })
                    .unwrap_or_default()
            }),
        },
    )?;
    cx.manage(modules.clone());
    cx.observe_documents(modules.clone());
    Ok(modules)
}

impl CrateModules {
    /// Files of a project were added, removed or renamed.
    pub(super) fn files_changed(&self) {
        self.refreshes.set(self.refreshes.get() + 1);
    }

    fn question(&self, shell: &Shell, open: &OpenTexts) -> Question {
        let mut targets = BTreeMap::new();
        let mut roots = BTreeSet::new();
        self.projects
            .visit_source_targets("cargo", |project, unit, target| {
                if !roots.contains(&project.root) {
                    roots.insert(project.root.clone());
                }
                targets.insert(
                    (project.root.clone(), target),
                    (
                        project.root.clone(),
                        known_features(project, unit),
                        unit.clone(),
                    ),
                );
            });
        let configurations: BTreeMap<_, _> = (roots.iter())
            .map(|root| (root, self.projects.build_configuration_for_root(root)))
            .collect();
        let mut files = self.projects.source_diagnostic_paths("cargo", shell);
        files.retain(|_, files| {
            files.retain(|file| is_rust(file));
            !files.is_empty()
        });
        Question {
            shown: self.projects.expanded_source_trees("cargo"),
            files,
            targets: targets
                .into_iter()
                .map(|(key, (root, features, unit))| {
                    let build = build(configurations[&root].as_ref(), &unit, features);
                    (key, build)
                })
                .collect(),
            refreshes: self.refreshes.get(),
            texts: Texts {
                open: (open.iter())
                    .map(|(file, (revision, _))| (file.clone(), *revision))
                    .collect(),
                analyzed: (roots.iter())
                    .filter_map(|root| {
                        let analysis = self.servers.running_workspace_analysis(SERVER, root);
                        Some((root.clone(), analysis.ok()?))
                    })
                    .collect(),
            },
        }
    }

    fn take_answer(&self) {
        let Some(answer) = lock(&self.exchange).answer.take() else {
            return;
        };
        let asked = self.asked.borrow();
        let mut shown = self.shown.borrow_mut();
        for (key, modules) in answer.modules {
            let known = shown
                .get(&key)
                .is_some_and(|known| known.modules == modules);
            if !known && asked.shown.contains(&key) {
                let tree = Rc::new(tree(&key.1, &modules));
                shown.insert(key, Shown { modules, tree });
            }
        }
        *self.owned.borrow_mut() = (answer.owned.into_iter())
            .map(|(key, files)| (key, files.into()))
            .collect();
    }

    /// Lets the worker answer the newest question.
    fn wake(&self) -> io::Result<()> {
        let mut worker = self.worker.borrow_mut();
        if worker.is_none() {
            let (send, receive) = mpsc::sync_channel(1);
            let (exchange, inbox) = (self.exchange.clone(), self.inbox.clone());
            thread::Builder::new()
                .name("rust-modules".into())
                .spawn(move || work(&exchange, &receive, &inbox))?;
            *worker = Some(send);
        }
        // A queued wake already covers the newest question.
        let _ = (worker.as_ref()).map(|worker| worker.try_send(()));
        Ok(())
    }
}

impl ModuleResource for CrateModules {
    fn shutdown(&self) {
        self.worker.take();
    }
}

impl DocumentObserver for CrateModules {
    fn documents_changed(&self, shell: &Shell) {
        self.take_answer();
        // The target of the active file opens, and then its modules are read.
        self.projects.source_trees_changed(shell);
        let open = open_texts(shell);
        let question = self.question(shell, &open);
        if *self.asked.borrow() == question {
            return;
        }
        (self.shown.borrow_mut()).retain(|key, _| question.shown.contains(key));
        *self.asked.borrow_mut() = question.clone();
        lock(&self.exchange).question = Some((question, open));
        if let Err(error) = self.wake() {
            shell.output().append(
                format!("The modules of Rust crates cannot be read: {error}"),
                retrowork_platform::Tone::Error,
            );
        }
    }
}

fn lock(exchange: &Mutex<Exchange>) -> MutexGuard<'_, Exchange> {
    exchange.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_rust(file: &Path) -> bool {
    file.extension().is_some_and(|extension| extension == "rs")
}

fn open_texts(shell: &Shell) -> OpenTexts {
    (shell.documents().iter())
        .filter_map(|document| {
            let file = document.backing_file().filter(|file| is_rust(file))?;
            let session = document.provider.analysis_session()?;
            let revision = (document.id, session.revision());
            Some((file.to_owned(), (revision, session.text())))
        })
        .collect()
}

/// The features of a package that are on, if the dependencies are resolved.
fn known_features(project: &Project, unit: &Unit) -> Option<BTreeSet<String>> {
    (project.workspace.as_ref())?
        .enabled_features
        .get(&unit.id)
        .cloned()
}

/// What a build configuration says about a package that has `enabled` on
/// without it.
fn build(
    configuration: Option<&BuildConfiguration>,
    unit: &Unit,
    enabled: Option<BTreeSet<String>>,
) -> Build {
    let settings = configuration
        .and_then(|configuration| CargoSettings::of(configuration).ok())
        .unwrap_or_default();
    let mut features = BTreeSet::new();
    let mut only_these = settings.all_features;
    if settings.all_features {
        features.extend(unit.features.iter().cloned());
    } else {
        // A chosen feature can turn on others.
        only_these = enabled.is_some() && settings.features.is_empty();
        only_these &= !settings.no_default_features;
        if !settings.no_default_features {
            features.extend(enabled.into_iter().flatten());
        }
        features.extend(settings.features.iter().map(|feature| {
            let own = feature
                .split_once('/')
                .filter(|(name, _)| *name == unit.name);
            own.map_or(feature.as_str(), |(_, feature)| feature)
                .to_owned()
        }));
    }
    Build {
        features,
        only_these,
        native: settings.target.is_none(),
    }
}

/// Answers the newest question after each wake.
fn work(exchange: &Mutex<Exchange>, wake: &Receiver<()>, inbox: &Inbox) {
    let mut reader = Reader::new(retrowork_platform::here().files());
    let mut answered = Question::default();
    while wake.recv().is_ok() {
        // Nobody waits for the modules while the text is edited.
        let edited = |exchange: &Mutex<Exchange>| {
            (lock(exchange).question.as_ref()).is_some_and(|(question, _)| {
                let texts = answered.texts.clone();
                Question {
                    texts,
                    ..question.clone()
                } == answered
            })
        };
        while edited(exchange) && wake.recv_timeout(REST).is_ok() {}
        let Some((question, open)) = lock(exchange).question.take() else {
            continue;
        };
        let answer = question.answer(&mut reader, &open);
        lock(exchange).answer = Some(answer);
        answered = question;
        if inbox.post_blocking(Box::new(|_| {})).is_err() {
            return;
        }
    }
}

impl Question {
    fn answer(&self, reader: &mut Reader, open: &OpenTexts) -> Answer {
        let mut read = BTreeMap::new();
        let mut modules = |key: &Key, build: &Build| -> Rc<Modules> {
            (read.entry(key.clone()))
                .or_insert_with(|| Rc::new(reader.modules(&key.1.source, build, open)))
                .clone()
        };
        let mut owned = BTreeMap::<Key, Vec<PathBuf>>::new();
        for (root, files) in &self.files {
            for file in files {
                // The files of a crate are nearly always below the folder of
                // its root. All crates are read only if that finds nothing.
                let (near, far): (Vec<_>, Vec<_>) = (self.targets.iter())
                    .filter(|((project, _), _)| project == root)
                    .partition(|((_, target), _)| {
                        (target.source.parent()).is_some_and(|folder| file.starts_with(folder))
                    });
                for group in [near, far] {
                    let owners: Vec<_> = (group.into_iter())
                        .filter(|(key, build)| {
                            key.1.source == *file
                                || (modules(key, build).as_ref())
                                    .as_ref()
                                    .is_ok_and(|modules| contain(modules, file))
                        })
                        .collect();
                    if !owners.is_empty() {
                        for (key, _) in owners {
                            owned.entry(key.clone()).or_default().push(file.clone());
                        }
                        break;
                    }
                }
            }
        }
        let shown = (self.shown.iter())
            .filter_map(|key| {
                let modules = modules(key, self.targets.get(key)?);
                Some((key.clone(), (*modules).clone()))
            })
            .collect();
        Answer {
            modules: shown,
            owned,
        }
    }
}

fn contain(modules: &[Module], file: &Path) -> bool {
    modules.iter().any(|module| {
        matches!(&module.body, Body::File(body) if body == file) || contain(&module.modules, file)
    })
}

fn message(text: String) -> TargetSourceTree {
    TargetSourceTree {
        rows: vec![TreeNode {
            kind: Some(RowKind::Message),
            ..TreeNode::leaf("status", text)
        }],
        ..TargetSourceTree::default()
    }
}

fn tree(target: &SourceTreeTarget, modules: &Modules) -> TargetSourceTree {
    match modules {
        Ok(modules) if modules.is_empty() => message("No modules".into()),
        Ok(modules) => {
            let mut tree = TargetSourceTree::default();
            tree.rows = rows(modules, "mod", &mut tree);
            tree
        }
        Err(reason) => message(format!("Cannot read {}: {reason}", target.source.display())),
    }
}

/// The rows of `modules`, whose ids start with `above`, with what they lead to
/// added to `tree`. Modules for tests come last.
fn rows(modules: &[Module], above: &str, tree: &mut TargetSourceTree) -> Vec<TreeNode> {
    let mut names = BTreeMap::new();
    let (tests, others): (Vec<_>, Vec<_>) =
        (modules.iter()).partition(|module| module.is_for_tests());
    let others = others.into_iter().map(|module| (module, RowKind::Module));
    let tests = tests
        .into_iter()
        .map(|module| (module, RowKind::TestModule));
    others
        .chain(tests)
        .map(|(module, kind)| {
            // Conditions can choose between modules of the same name.
            let count = names.entry(&module.name).or_insert(0);
            *count += 1;
            let id = module_id(above, &module.name, &count.to_string());
            let (file, point) = module.declared.clone();
            let declaration: SourceLink = Rc::new({
                let file = file.clone();
                move |shell| retrowork_editor::open_source(shell, &file, point)
            });
            let link = if let Body::File(body) = &module.body {
                tree.files.insert(id.clone(), vec![body.clone()]);
                if let Some(path) = named_after(&module.name, body) {
                    tree.names.insert(id.clone(), path.to_owned());
                }
                let body = body.clone();
                Rc::new(move |shell: &mut Shell| retrowork_editor::open_source_file(shell, &body))
            } else {
                declaration.clone()
            };
            let source = match &module.body {
                Body::File(body) => body.clone(),
                Body::Braces | Body::Missing => file,
            };
            tree.sources.insert(id.clone(), source);
            tree.links.insert(id.clone(), link);
            tree.declarations.insert(id.clone(), declaration);
            let children = rows(&module.modules, &id, tree);
            TreeNode {
                kind: Some(kind),
                is_folder: !children.is_empty(),
                children,
                detail: remark(module),
                ..TreeNode::leaf(id, &*module.name)
            }
        })
        .collect()
}

/// The source of the module `name` at `body`, or the folder with its `mod.rs`, if
/// that has the name of the module. A `path` attribute can lead to another one.
fn named_after<'a>(name: &str, body: &'a Path) -> Option<&'a Path> {
    let is_in_folder = body.file_name()? == "mod.rs";
    let path = if is_in_folder { body.parent()? } else { body };
    (path.file_stem()? == name).then_some(path)
}

/// What is special about a module: that it is left out, on what that depends,
/// or that its file is missing.
fn remark(module: &Module) -> Option<String> {
    let state = match module.body {
        _ if module.inactive => Some("inactive".to_owned()),
        Body::Missing => Some("file not found".to_owned()),
        _ => None,
    };
    let conditions = (module.conditions.iter())
        .filter(|condition| *condition != "test")
        .map(|condition| format!("cfg({condition})"));
    let remarks: Vec<_> = state.into_iter().chain(conditions).collect();
    (!remarks.is_empty()).then(|| remarks.join(", "))
}
