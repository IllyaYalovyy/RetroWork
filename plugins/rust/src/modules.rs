//! Lists the modules of each crate in the Projects tree, and tells which
//! crates a source belongs to.
//!
//! The declarations are read beside the sources, with the text that editors have not saved
//! yet. That happens again whenever something of it may have changed.

mod ask;
pub(crate) mod reader;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

use retrowork_cargo::CargoSettings;
use retrowork_host::work::Told;
use retrowork_language_server::{LanguageServers, WorkspaceAnalysis};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, DocumentObserver, EditorText, RowKind,
    Shell, Tone, TreeNode,
    host::{Host, Rest, Running},
};
use retrowork_projects::{
    BuildConfiguration, Project, ProjectWorkspace, SourceLink, SourceTreeTarget, SourceTrees,
    TargetSourceTree, Unit, module_id,
};

pub(crate) use ask::ReadModules;
use ask::{Ask, Found, Key, Modules, Question};
use reader::{Body, Build, Module, Revision, UnsavedTexts};

const SERVER: &str = "rust-analyzer";
/// How long the text stays as it is before its modules are read again.
const REST: Duration = Duration::from_millis(400);

/// A question, and what else its answer depends on.
#[derive(Default, PartialEq)]
struct Wanted {
    question: Question,
    files: FileChanges,
    texts: Texts,
}

/// Counts how often files were added, removed or renamed, and how often an editor has
/// taken over what another program wrote.
#[derive(Clone, Copy, Default, PartialEq)]
struct FileChanges {
    projects: u64,
    reloads: u64,
}

/// The versions of the texts that are not saved and of those that language servers know.
#[derive(Default, PartialEq)]
struct Texts {
    unsaved: BTreeMap<PathBuf, Revision>,
    analyzed: BTreeMap<PathBuf, WorkspaceAnalysis>,
}

pub(super) struct CrateModules {
    me: Weak<Self>,
    projects: Rc<ProjectWorkspace>,
    servers: Rc<LanguageServers>,
    /// Where the sources are.
    host: Host,
    own_host: Host,
    reloads: Cell<u64>,
    wanted: RefCell<Rc<Wanted>>,
    /// What was asked last. Only while the text is edited it is not what is wanted.
    asked: RefCell<Rc<Wanted>>,
    /// Starts with the first question.
    reading: RefCell<Option<Running<Ask>>>,
    /// Asks once the text stays as it is.
    resting: RefCell<Option<Running>>,
    /// What was told and is not shown yet.
    found: RefCell<Option<Found>>,
    shown: RefCell<BTreeMap<Key, Rc<TargetSourceTree>>>,
    owned: RefCell<BTreeMap<Key, Rc<[PathBuf]>>>,
}

/// Adds the modules to the Projects tree.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    projects: &Rc<ProjectWorkspace>,
    servers: &Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let modules = Rc::new_cyclic(|me| CrateModules {
        me: me.clone(),
        projects: projects.clone(),
        servers: servers.clone(),
        host: cx.host(),
        own_host: cx.own_host(),
        reloads: Cell::default(),
        wanted: RefCell::default(),
        asked: RefCell::default(),
        reading: RefCell::default(),
        resting: RefCell::default(),
        found: RefCell::default(),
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
                        shown.get(&(root.to_owned(), target.clone())).cloned()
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
    cx.observe_documents(modules);
    Ok(())
}

impl CrateModules {
    fn wanted(&self, shell: &Shell, unsaved: &UnsavedTexts) -> Wanted {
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
        let files = self.projects.source_diagnostic_paths("cargo", shell);
        let files = files.into_iter().filter_map(|(root, files)| {
            let files = files.into_iter().filter(|file| is_rust(file));
            let files: Vec<_> = files.map(Into::into).collect();
            (!files.is_empty()).then_some((root, files))
        });
        let question = Question {
            shown: self.projects.expanded_source_trees("cargo"),
            files: files.collect(),
            targets: targets
                .into_iter()
                .map(|(key, (root, features, unit))| {
                    let build = build(configurations[&root].as_ref(), &unit, features);
                    (key, build)
                })
                .collect(),
        };
        let texts = Texts {
            unsaved: (unsaved.iter())
                .map(|(file, (revision, _))| (file.clone(), *revision))
                .collect(),
            analyzed: (roots.iter())
                .filter_map(|root| {
                    let analysis = self.servers.running_workspace_analysis(SERVER, root);
                    Some((root.clone(), analysis.ok()?))
                })
                .collect(),
        };
        Wanted {
            question,
            files: FileChanges {
                projects: self.projects.files_revision(),
                reloads: self.reloads.get(),
            },
            texts,
        }
    }

    /// Asks for `wanted`, with the texts that were not sent yet.
    fn ask(&self, wanted: Rc<Wanted>, unsaved: UnsavedTexts) {
        self.resting.take();
        self.wanted.replace(Rc::clone(&wanted));
        let asked = self.asked.replace(Rc::clone(&wanted));
        let mut reading = self.reading.borrow_mut();
        let is_first = reading.is_none();
        let reading = reading.get_or_insert_with(|| self.start());
        let unsaved = unsaved.into_iter().map(|(file, (revision, text))| {
            let is_known = !is_first && asked.texts.unsaved.get(&file) == Some(&revision);
            let text = (!is_known).then_some(EditorText(text));
            (file.into(), (revision, text))
        });
        let is_other = is_first || asked.question != wanted.question;
        // The end of the work is told if it cannot answer.
        let _ = reading.send(Ask {
            question: is_other.then(|| wanted.question.clone()),
            unsaved: unsaved.collect(),
        });
    }

    fn start(&self) -> Running<Ask> {
        let me = self.me.clone();
        self.host.start(ReadModules, move |told, cx| {
            let Some(me) = me.upgrade() else {
                return;
            };
            match told {
                Told::Event(found) => {
                    let mut untold = me.found.borrow_mut();
                    untold.get_or_insert_default().add(found);
                }
                Told::Ended(ended) => {
                    me.reading.take();
                    if let Err(reason) = ended {
                        let text = format!("The modules of Rust crates cannot be read: {reason}");
                        cx.shell.output().append(text, Tone::Error);
                    }
                }
            }
        })
    }

    /// Shows what was told. While an operation holds the file of a row, the rows stay as
    /// they are: when it has moved the file, Projects finds the row by its old path.
    fn show(&self, shell: &Shell) {
        let mut shown = self.shown.borrow_mut();
        let found = self.found.borrow_mut().take_if(|_| {
            let mut files = shown.values().flat_map(|tree| tree.sources.values());
            !files.any(|file| shell.path_reserved(file))
        });
        let Some(found) = found else {
            return;
        };
        let wanted = self.wanted.borrow();
        for (key, modules) in found.modules {
            if wanted.question.shown.contains(&key) {
                let tree = Rc::new(tree(&key.1, &modules));
                shown.insert(key, tree);
            }
        }
        let owned = found.owned.into_iter();
        *self.owned.borrow_mut() = owned
            .map(|(key, files)| (key, files.into_iter().map(PathBuf::from).collect()))
            .collect();
    }
}

impl DocumentObserver for CrateModules {
    fn documents_changed(&self, shell: &Shell) {
        self.show(shell);
        // The target of the active file opens, and then its modules are read.
        self.projects.source_trees_changed(shell);
        let unsaved = unsaved_texts(shell);
        let wanted = Rc::new(self.wanted(shell, &unsaved));
        if self.wanted.replace(Rc::clone(&wanted)) == wanted {
            return;
        }
        let asked = Rc::clone(&self.asked.borrow());
        if (&asked.question, asked.files) != (&wanted.question, wanted.files) {
            (self.shown.borrow_mut()).retain(|key, _| wanted.question.shown.contains(key));
            return self.ask(wanted, unsaved);
        }
        // Nobody waits for the modules while the text is edited.
        let me = self.me.clone();
        let rested = move |(), cx: &mut CommandContext<'_>| {
            if let Some(me) = me.upgrade() {
                let unsaved = unsaved_texts(cx.shell);
                me.ask(Rc::new(me.wanted(cx.shell, &unsaved)), unsaved);
            }
        };
        *self.resting.borrow_mut() = Some(self.own_host.ask(Rest(REST), rested));
    }

    fn document_reloaded(&self, path: &Path, _cx: &mut CommandContext<'_>) {
        self.reloads
            .set(self.reloads.get() + u64::from(is_rust(path)));
    }
}

fn is_rust(file: &Path) -> bool {
    file.extension().is_some_and(|extension| extension == "rs")
}

fn unsaved_texts(shell: &Shell) -> UnsavedTexts {
    (shell.documents().iter())
        .filter_map(|document| {
            let file = document.backing_file().filter(|file| is_rust(file))?;
            let session = document.provider.analysis_session()?;
            let revision = (document.id, session.revision());
            (session.status().dirty).then(|| (file.to_owned(), (revision, session.text())))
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
            let (file, point) = (module.declared.0.to_path_buf(), module.declared.1);
            let declaration: SourceLink = Rc::new({
                let file = file.clone();
                move |shell| retrowork_editor::open_source(shell, &file, point)
            });
            let link = if let Body::File(body) = &module.body {
                let body = body.to_path_buf();
                tree.files.insert(id.clone(), vec![body.clone()]);
                if let Some(path) = named_after(&module.name, &body) {
                    tree.names.insert(id.clone(), path.to_owned());
                }
                Rc::new(move |shell: &mut Shell| retrowork_editor::open_source_file(shell, &body))
            } else {
                declaration.clone()
            };
            let source = match &module.body {
                Body::File(body) => body.to_path_buf(),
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
