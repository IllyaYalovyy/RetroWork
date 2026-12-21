//! Builds crate source trees from rust-analyzer symbols, diagnostics and definitions.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{
    Diagnostic, DocumentSymbol, GotoDefinitionResponse, Location, NumberOrString, Position, Range,
    SymbolKind, Uri,
    request::{DocumentDiagnosticRequest, DocumentSymbolRequest, GotoDefinition, Request as _},
};
use retrowork_language_server::{
    Encoding, LanguageServers, Navigation, RequestError, RequestHandle, SourceLocation, SourceRead,
    SourceReader, SourceSnapshots, WorkspaceAnalysis, document_symbol_page, file_uri, path_of,
};
use retrowork_platform::{
    ActivationContext, ActivationError, DocumentObserver, ModuleResource, RowKind, Shell,
    ShutdownWorker, TreeNode,
};
use retrowork_projects::{
    BuildConfiguration, ProjectWorkspace, SourceLink, SourceTreeTarget, SourceTrees,
    TargetSourceTree,
};
use serde::Deserialize;
use serde_json::{Value, json};

mod queries;

use crate::{
    ModuleAnalysisError,
    module_analysis::{Declaration, Owners},
};
use queries::{Pending, Queries, Query, QueryKind};

const READING: &str = "Reading modules…";
const SERVER: &str = "rust-analyzer";
const CRATE_CONTEXT: &str = "rust-analyzer/analyzerStatus";
const MAX_MODULES: usize = 1024;
const MAX_DEPTH: usize = 6;
const MAX_BUSY_TARGETS: usize = 8;
const RETRY: Duration = Duration::from_millis(500);
/// How long the source must stay unchanged before its modules are read again.
const SETTLE: Duration = Duration::from_millis(500);

type Key = (PathBuf, SourceTreeTarget);
type Response = Rc<RefCell<Option<Result<Value, RequestError>>>>;

/// One tree revision and its local publication state.
struct Entry {
    analysis: Option<WorkspaceAnalysis>,
    job: Option<Job>,
    pending: Option<(RequestHandle, Response)>,
    scoped: Option<Pending<queries::Answer>>,
    configuration: Option<BuildConfiguration>,
    next: Option<Step>,
    read: Option<SourceRead>,
    page: Rc<RefCell<Option<Page>>>,
    current_page: Option<Page>,
    route: Vec<Page>,
    restoring: VecDeque<Page>,
    retries_left: u8,
    crate_uri: Option<Uri>,
    scoped_root: bool,
    retry: Option<Instant>,
    tree: Rc<TargetSourceTree>,
    /// Whether the tree holds modules that were read, not a message.
    read_modules: bool,
}

impl Entry {
    fn new(
        analysis: Result<WorkspaceAnalysis, RequestError>,
        target: &SourceTreeTarget,
        resume: VecDeque<Page>,
    ) -> Self {
        let tree = match &analysis {
            Ok(_) => status_tree(READING.into()),
            Err(RequestError::Loading(server)) => status_tree(format!("Waiting for {server}…")),
            Err(error) => Rc::new(TargetSourceTree {
                rows: Failure::from(error).rows("").into(),
                ..TargetSourceTree::default()
            }),
        };
        // The live binary traversal keeps paging through deep inline symbols
        // beyond the resolved crate graph. Shared sources still use the worker.
        let scoped_root = target.package_id.is_some() && !target.target.starts_with("bin:");
        let page = file_uri(&target.source).map(|uri| Page::crate_root(uri, scoped_root));
        let mut entry = Self {
            analysis: analysis.ok(),
            job: None,
            pending: None,
            scoped: None,
            configuration: None,
            next: None,
            read: None,
            page: Rc::default(),
            current_page: page.clone(),
            route: Vec::new(),
            restoring: resume,
            retries_left: 2,
            crate_uri: page.as_ref().map(|page| page.uri.clone()),
            scoped_root,
            retry: None,
            tree,
            read_modules: false,
        };
        if let Some(page) = entry
            .current_page
            .clone()
            .filter(|_| entry.analysis.is_some())
        {
            entry.start(page);
        }
        entry
    }

    /// Replaces this entry after its analysis changed, as it does with each
    /// edit. Modules that were read stay until typing pauses and they are read
    /// again, unless analysis failed.
    fn reread(
        &self,
        analysis: Result<WorkspaceAnalysis, RequestError>,
        target: &SourceTreeTarget,
        resume: VecDeque<Page>,
    ) -> Self {
        let keeps_modules =
            self.read_modules && matches!(analysis, Ok(_) | Err(RequestError::Loading(_)));
        let mut entry = Self::new(analysis, target, resume);
        if keeps_modules {
            entry.tree = Rc::clone(&self.tree);
            entry.page = Rc::clone(&self.page);
            entry.read_modules = true;
            if entry.job.take().is_some() {
                entry.next = None;
                entry.retry = Some(Instant::now() + SETTLE);
            }
        }
        entry
    }

    fn start(&mut self, page: Page) {
        self.current_page = Some(page.clone());
        self.next = Some(match page.scoped {
            Some(kind) => Step::Scoped(File { page, parent: None }, kind),
            None => Step::CrateContext(page),
        });
        self.job = Some(Job {
            encoding: self
                .analysis
                .map_or(Encoding::Utf16, |analysis| analysis.encoding),
            ..Job::default()
        });
        self.retry = None;
    }

    fn follow(&mut self, page: Page) {
        if page.is_continuation(self.crate_uri.as_ref().expect("page has a crate URI")) {
            // Retrying a page leaves it where it is in the route.
            if !(self.route.last()).is_some_and(|last| last.same_destination(&page)) {
                self.route.push(page.clone());
            }
        } else {
            self.route.clear();
        }
        self.start(page);
    }

    fn cancel(&mut self, servers: &LanguageServers) {
        self.read = None;
        self.scoped = None;
        if let Some((request, _)) = self.pending.take() {
            servers.cancel(&request);
        }
    }

    fn fail(&mut self, failure: Failure) {
        self.job = None;
        self.next = None;
        if failure.retry && self.retries_left > 0 {
            self.retries_left -= 1;
            self.retry = Some(Instant::now() + RETRY);
        } else {
            let mut tree = TargetSourceTree::default();
            tree.rows = match &self.current_page {
                Some(page) => retry_rows("", &failure, page, &self.page, &mut tree.links),
                None => failure.rows("").into(),
            };
            self.tree = Rc::new(tree);
            self.read_modules = false;
        }
    }

    fn advance(
        &mut self,
        modules: &Modules,
        shell: &Shell,
        root: &Path,
        target: &SourceTreeTarget,
        reading: bool,
    ) {
        let servers = &modules.servers;
        let (Some(job), Some(analysis)) = (&mut self.job, self.analysis) else {
            return;
        };
        let crate_uri = self.crate_uri.as_ref().expect("job has a crate URI");
        if let Some((_, response)) = &self.pending {
            let Some(result) = response.take() else {
                return;
            };
            self.pending = None;
            let step = self.next.take().expect("pending step");
            if let Err(error) = result
                .map_err(Failure::from)
                .and_then(|value| job.apply(step, value, crate_uri))
            {
                self.fail(error);
                return;
            }
        }
        if let Some(pending) = &self.scoped {
            let Some(result) = pending.lock().unwrap().take() else {
                return;
            };
            self.scoped = None;
            let Some(Step::Scoped(file, kind)) = self.next.take() else {
                unreachable!("pending Cargo module query");
            };
            if let Err(error) = job.apply_scoped(file, kind, result) {
                self.fail(error);
                return;
            }
        }
        if self.next.is_none() {
            self.next = job.steps.pop();
        }
        let Some(step) = self.next.as_ref() else {
            if let Some(wanted) = self.restoring.pop_front() {
                if let Some(page) = job
                    .more
                    .values()
                    .find(|page| page.same_destination(&wanted))
                    .cloned()
                {
                    self.follow(page);
                    self.advance(modules, shell, root, target, reading);
                    return;
                }
                self.restoring.clear();
                if !self.route.is_empty() {
                    let page = Page::crate_root(crate_uri.clone(), self.scoped_root);
                    self.follow(page);
                    self.advance(modules, shell, root, target, reading);
                    return;
                }
            }
            let page = self.current_page.as_ref().expect("a job has a page");
            let links = Links {
                root,
                encoding: analysis.encoding,
                sources: &job.sources,
                digests: &job.digests,
                navigation: &modules.navigation,
                requested: &self.page,
                current: page,
                crate_uri,
                scoped_root: self.scoped_root,
            };
            let continuation = page.is_continuation(crate_uri);
            if job.roots.is_empty() && continuation {
                let root_page = Page::crate_root(crate_uri.clone(), self.scoped_root);
                self.restoring.clear();
                self.follow(root_page);
                self.advance(modules, shell, root, target, reading);
            } else {
                self.tree = Rc::new(job.finish(links, continuation));
                self.read_modules = true;
                self.job = None;
            }
            return;
        };
        if let Step::Scoped(file, kind) = step {
            let query = Query {
                root: root.to_owned(),
                revision: analysis,
                configuration: self.configuration.clone(),
            };
            let (target, kind, path) = (target.clone(), *kind, file.page.path.clone());
            match modules
                .queries
                .borrow_mut()
                .submit(query, shell, move |analysis| {
                    queries::module_rows(analysis, &target, kind, path)
                }) {
                Ok(pending) => self.scoped = Some(pending),
                Err(error) => self.fail(Failure {
                    heading: "Module analysis unavailable",
                    reason: error,
                    retry: true,
                }),
            }
            return;
        }
        if let Step::Symbols(file) | Step::Context(file) = step
            && let Some(path) = path_of(&file.page.uri)
            && !job.sources.contains(&path)
        {
            if let Some(read) = &self.read {
                let Some(sources) = read.take() else { return };
                job.sources.extend(sources);
                self.read = None;
            } else {
                if !reading {
                    match modules.reader.read(shell, path, |id, revision| {
                        servers.workspace_has_text(analysis, id, revision)
                    }) {
                        Ok(read) => self.read = Some(read),
                        Err(error) => self.fail(Failure::permanent(error.to_string())),
                    }
                }
                return;
            }
        }
        let (method, params) = step.request(job, crate_uri);
        let response: Response = Rc::default();
        let destination = Rc::clone(&response);
        match servers.workspace_probe(analysis, shell, method, params, move |result, _| {
            destination.replace(Some(result));
        }) {
            Ok(handle) => self.pending = Some((handle, response)),
            Err(error) => self.fail(error.into()),
        }
    }
}

/// The targets that own source files of one workspace. After an edit the last
/// answer stays in use until typing pauses and the next one arrives.
struct DiagnosticOwners {
    query: Query,
    paths: Vec<PathBuf>,
    /// When to ask for the current revision and paths, unless that was done.
    due: Option<Instant>,
    /// Whether the last question had no answer.
    failed: bool,
    pending: Option<Pending<Owners>>,
    targets: BTreeMap<SourceTreeTarget, Rc<[PathBuf]>>,
}

/// Publishes module pages and Cargo ownership of diagnosed paths.
struct Modules {
    projects: Rc<ProjectWorkspace>,
    servers: Rc<LanguageServers>,
    entries: RefCell<BTreeMap<Key, Entry>>,
    owners: RefCell<BTreeMap<PathBuf, DiagnosticOwners>>,
    navigation: Rc<Navigation>,
    reader: SourceReader,
    queries: RefCell<Queries>,
}

impl Modules {
    fn update_diagnostic_owners(&self, shell: &Shell) {
        let mut paths = self.projects.source_diagnostic_paths("cargo", shell);
        paths.retain(|_, files| {
            files.retain(|file| file.extension().is_some_and(|extension| extension == "rs"));
            !files.is_empty()
        });
        let mut owners = self.owners.borrow_mut();
        owners.retain(|root, _| paths.contains_key(root));
        let now = Instant::now();
        for (root, paths) in paths {
            let Ok(revision) = self.servers.running_workspace_analysis(SERVER, &root) else {
                owners.remove(&root);
                continue;
            };
            let configuration = self.projects.build_configuration_for_root(&root);
            owners.retain(|known, entry| {
                *known != root || entry.query.configuration == configuration
            });
            let entry = owners
                .entry(root.clone())
                .or_insert_with(|| DiagnosticOwners {
                    query: Query {
                        root,
                        revision,
                        configuration,
                    },
                    paths: Vec::new(),
                    due: None,
                    failed: false,
                    pending: None,
                    targets: BTreeMap::new(),
                });
            // Dropping a stale reply makes the worker skip its queued query.
            if entry.query.revision != revision {
                entry.query.revision = revision;
                entry.paths = paths;
                entry.pending = None;
                entry.due = Some(now + SETTLE);
            } else if entry.paths != paths {
                entry.paths = paths;
                entry.pending = None;
                entry.due = entry.due.or(Some(now));
            }
            if let Some(result) = entry
                .pending
                .as_ref()
                .and_then(|reply| reply.lock().unwrap().take())
            {
                entry.pending = None;
                entry.failed = result.is_err();
                if let Ok(targets) = result {
                    entry.targets = targets
                        .into_iter()
                        .map(|(target, paths)| (target, paths.into()))
                        .collect();
                }
            }
            if entry.due.is_some_and(|due| due <= now) {
                let files = entry.paths.clone();
                let submitted =
                    self.queries
                        .borrow_mut()
                        .submit(entry.query.clone(), shell, move |analysis| {
                            analysis.owners(files)
                        });
                entry.due = submitted.is_err().then(|| now + RETRY);
                entry.pending = submitted.ok();
            }
            if let Some(due) = entry.due {
                self.servers.wake_workspace_at(revision, due);
            }
        }
    }

    /// Asks again who owns the diagnosed files of `root` if that failed. The
    /// tree asks for this when it is opened or retried.
    fn retry_owners(&self, root: &Path) {
        if let Some(entry) = self.owners.borrow_mut().get_mut(root)
            && std::mem::take(&mut entry.failed)
        {
            entry.due = Some(Instant::now());
        }
    }
}

impl ModuleResource for Modules {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<ShutdownWorker> {
        self.entries.borrow_mut().clear();
        self.owners.borrow_mut().clear();
        self.queries.borrow_mut().shutdown()
    }
}

impl DocumentObserver for Modules {
    fn documents_changed(&self, shell: &Shell) {
        self.update_diagnostic_owners(shell);
        // The owner of the active file decides which target opens below.
        self.projects.source_trees_changed(shell);
        let targets = self.projects.expanded_source_trees("cargo");
        let mut entries = self.entries.borrow_mut();
        entries.retain(|key, entry| {
            if targets.contains(key) {
                return true;
            }
            entry.cancel(&self.servers);
            false
        });
        let mut busy = entries
            .values()
            .filter(|entry| entry.pending.is_some() || entry.scoped.is_some())
            .count();
        let mut reads = entries
            .values()
            .filter(|entry| entry.read.is_some())
            .count();
        for (root, target) in targets {
            let analysis = self.servers.workspace_analysis(SERVER, &root, shell);
            let configuration = self.projects.build_configuration_for_root(&root);
            let entry = entries
                .entry((root.clone(), target.clone()))
                .or_insert_with(|| {
                    self.retry_owners(&root);
                    Entry::new(analysis.clone(), &target, VecDeque::new())
                });
            busy -= usize::from(entry.pending.is_some() || entry.scoped.is_some());
            reads -= usize::from(entry.read.is_some());
            if analysis.is_err()
                || entry.analysis != analysis.as_ref().ok().copied()
                || entry.configuration != configuration
            {
                entry.cancel(&self.servers);
                let resume = entry
                    .route
                    .iter()
                    .chain(&entry.restoring)
                    .cloned()
                    .collect();
                *entry = if entry.configuration == configuration {
                    entry.reread(analysis, &target, resume)
                } else {
                    Entry::new(analysis, &target, resume)
                };
                entry.configuration = configuration;
            } else {
                let selected = entry.page.take();
                if let Some(page) = selected {
                    entry.cancel(&self.servers);
                    entry.retries_left = 2;
                    if !entry.read_modules {
                        entry.tree = status_tree(READING.into());
                    }
                    self.retry_owners(&root);
                    entry.follow(page);
                } else if entry.retry.is_some_and(|when| when <= Instant::now())
                    && let Some(page) = entry.current_page.clone()
                {
                    entry.start(page);
                }
            }
            if entry.pending.is_some()
                || entry.scoped.is_some()
                || (entry.job.is_some() && busy < MAX_BUSY_TARGETS)
            {
                entry.advance(self, shell, &root, &target, reads > 0);
            }
            busy += usize::from(entry.pending.is_some() || entry.scoped.is_some());
            reads += usize::from(entry.read.is_some());
            if let (Some(analysis), Some(when)) = (entry.analysis, entry.retry) {
                self.servers.wake_workspace_at(analysis, when);
            }
        }
        drop(entries);
        self.projects.source_trees_changed(shell);
    }
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    projects: &Rc<ProjectWorkspace>,
    servers: &Rc<LanguageServers>,
    worker: PathBuf,
) -> Result<(), ActivationError> {
    let modules = Rc::new(Modules {
        projects: projects.clone(),
        servers: servers.clone(),
        entries: RefCell::default(),
        owners: RefCell::default(),
        navigation: cx.require_service()?,
        reader: SourceReader::new(cx.inbox()),
        queries: RefCell::new(
            Queries::new(cx.inbox(), worker)
                .map_err(|error| ActivationError::new(error.to_string()))?,
        ),
    });
    let cache = Rc::downgrade(&modules);
    projects.register_source_trees(
        cx,
        "cargo",
        SourceTrees {
            tree: Rc::new({
                let cache = cache.clone();
                move |root, target| {
                    cache
                        .upgrade()
                        .and_then(|modules| {
                            let entries = modules.entries.borrow();
                            Some(
                                entries
                                    .get(&(root.to_owned(), target.clone()))?
                                    .tree
                                    .clone(),
                            )
                        })
                        .unwrap_or_else(|| status_tree(READING.into()))
                }
            }),
            diagnostic_paths: Rc::new(move |root, target| {
                cache
                    .upgrade()
                    .and_then(|modules| {
                        let owners = modules.owners.borrow();
                        owners.get(root)?.targets.get(target).cloned()
                    })
                    .unwrap_or_default()
            }),
        },
    )?;
    cx.manage(modules.clone());
    cx.observe_documents(modules);
    Ok(())
}

fn status_tree(label: String) -> Rc<TargetSourceTree> {
    Rc::new(TargetSourceTree {
        rows: vec![status_row(label)],
        ..TargetSourceTree::default()
    })
}

/// Explains a failure with ids below `parent` and offers to read `page` again.
/// The offer precedes the reason, which can be long.
fn retry_rows(
    parent: &str,
    failure: &Failure,
    page: &Page,
    requested: &Rc<RefCell<Option<Page>>>,
    links: &mut BTreeMap<String, SourceLink>,
) -> Vec<TreeNode> {
    let mut retry = page_row(
        requested,
        page.clone(),
        &format!("{parent}retry"),
        "Retry module analysis",
        links,
    );
    retry.kind = Some(RowKind::Retry);
    let [heading, reason] = failure.rows(parent);
    vec![heading, retry, reason]
}

/// A row that shows another page of the target's modules.
fn page_row(
    requested: &Rc<RefCell<Option<Page>>>,
    page: Page,
    id: &str,
    label: &str,
    links: &mut BTreeMap<String, SourceLink>,
) -> TreeNode {
    let requested = Rc::clone(requested);
    links.insert(
        id.into(),
        Rc::new(move |_| {
            requested.replace(Some(page.clone()));
        }),
    );
    TreeNode {
        id: id.into(),
        ..status_row(label.into())
    }
}

fn status_row(label: String) -> TreeNode {
    TreeNode {
        status: None,
        kind: None,
        id: "status".into(),
        label,
        is_folder: false,
        expanded: false,
        children: Vec::new(),
    }
}

/// Heads failures of the project itself, not of a tool that reads it.
const CANNOT_READ: &str = "Cannot read modules";

/// Why modules are not shown.
#[derive(Debug)]
struct Failure {
    /// What failed and what to do: the worker, the language server or reading
    /// this project.
    heading: &'static str,
    reason: String,
    /// Whether trying again by itself can help.
    retry: bool,
}

impl Failure {
    fn permanent(reason: impl Into<String>) -> Self {
        Self {
            heading: CANNOT_READ,
            reason: reason.into(),
            retry: false,
        }
    }

    /// What failed, then why, with ids that start with `parent`.
    fn rows(&self, parent: &str) -> [TreeNode; 2] {
        [("status", self.heading), ("reason", &self.reason)].map(|(id, label)| TreeNode {
            id: format!("{parent}{id}"),
            kind: Some(RowKind::Message),
            ..status_row(label.into())
        })
    }
}

impl From<ModuleAnalysisError> for Failure {
    fn from(error: ModuleAnalysisError) -> Self {
        let (heading, reason) = match error {
            ModuleAnalysisError::NotStarted(reason) => (
                "Module analysis unavailable. Reinstall or rebuild RetroWork, then retry.",
                reason,
            ),
            ModuleAnalysisError::Stopped(reason) => {
                ("Module analysis unavailable. Its worker stopped.", reason)
            }
            ModuleAnalysisError::Workspace(reason) => (CANNOT_READ, reason),
        };
        Self {
            heading,
            reason,
            retry: true,
        }
    }
}

impl From<RequestError> for Failure {
    fn from(error: RequestError) -> Self {
        Self::from(&error)
    }
}

impl From<&RequestError> for Failure {
    fn from(error: &RequestError) -> Self {
        Self {
            heading: "Rust language server unavailable",
            reason: error.to_string(),
            retry: !matches!(
                error,
                RequestError::Unsupported { .. } | RequestError::Server { code: -32601, .. }
            ),
        }
    }
}

/// A file supplying declarations for the crate root or an external module.
struct File {
    page: Page,
    parent: Option<usize>,
}

/// The part of a file's symbols shown as a bounded page.
#[derive(Clone)]
struct Page {
    uri: Uri,
    anchor: Option<(Position, String)>,
    start: usize,
    inactive: bool,
    path: Vec<Declaration>,
    scoped: Option<QueryKind>,
}

impl Page {
    fn root(uri: Uri) -> Self {
        Self {
            uri,
            anchor: None,
            start: 0,
            inactive: false,
            path: Vec::new(),
            scoped: None,
        }
    }

    fn crate_root(uri: Uri, scoped: bool) -> Self {
        Self {
            scoped: scoped.then_some(QueryKind::Children),
            ..Self::root(uri)
        }
    }

    fn is_continuation(&self, crate_uri: &Uri) -> bool {
        &self.uri != crate_uri || !self.path.is_empty() || self.start > 0
    }

    fn same_destination(&self, other: &Self) -> bool {
        self.uri == other.uri
            && self.anchor == other.anchor
            && self.start == other.start
            && self.path == other.path
            && self.scoped == other.scoped
    }

    fn decode_symbols(&self, value: Value) -> Result<Vec<DocumentSymbol>, Failure> {
        // One extra level supplies the declarations used to build continuation rows.
        let anchor = self
            .anchor
            .as_ref()
            .map(|(position, name)| (*position, name.as_str()));
        document_symbol_page(value, anchor, MAX_DEPTH + 1)
            .map_err(|error| Failure::permanent(format!("invalid rust-analyzer response: {error}")))
    }
}

enum Step {
    CrateContext(Page),
    Context(File),
    Symbols(File),
    Diagnostics(File, Vec<DocumentSymbol>),
    Definition(usize),
    Scoped(File, QueryKind),
}

impl Step {
    fn request(&self, job: &Job, crate_uri: &Uri) -> (&'static str, Value) {
        match self {
            Self::CrateContext(_) => (CRATE_CONTEXT, json!({"textDocument": {"uri": crate_uri}})),
            Self::Context(file) => (
                CRATE_CONTEXT,
                json!({"textDocument": {"uri": file.page.uri}}),
            ),
            Self::Symbols(file) => (
                DocumentSymbolRequest::METHOD,
                json!({ "textDocument": { "uri": file.page.uri } }),
            ),
            Self::Diagnostics(file, _) => (
                DocumentDiagnosticRequest::METHOD,
                json!({ "textDocument": { "uri": file.page.uri } }),
            ),
            Self::Scoped(..) => unreachable!("Cargo module queries use the snapshot worker"),
            Self::Definition(index) => {
                let node = &job.nodes[*index];
                (
                    GotoDefinition::METHOD,
                    json!({
                        "textDocument": { "uri": node.declaration },
                        "position": node.position
                    }),
                )
            }
        }
    }
}

#[derive(Deserialize)]
struct Diagnostics {
    items: Vec<Diagnostic>,
}

struct Node {
    name: String,
    declaration: Uri,
    position: Position,
    path: Vec<Declaration>,
    parent: Option<usize>,
    inactive: bool,
    depth: usize,
    children: Vec<usize>,
    definition: Option<(Uri, Position)>,
    /// The file of an inactive module, which opens at its declaration.
    inactive_file: Option<PathBuf>,
    context_error: Option<Failure>,
    scoped: bool,
}

/// Collects a bounded traversal. A definition cannot revisit a file along
/// its declaration's ancestry.
#[derive(Default)]
struct Job {
    encoding: Encoding,
    crate_file: Option<u32>,
    sources: SourceSnapshots,
    digests: BTreeMap<PathBuf, String>,
    more: BTreeMap<Option<usize>, Page>,
    inactive_fallback: BTreeMap<usize, (Page, Vec<DocumentSymbol>)>,
    steps: Vec<Step>,
    nodes: Vec<Node>,
    roots: Vec<usize>,
}

impl Job {
    fn apply(&mut self, step: Step, value: Value, crate_uri: &Uri) -> Result<(), Failure> {
        match step {
            Step::CrateContext(page) => {
                let status: String = decode(value)?;
                let (file_id, root_id) = match reported_context(&status) {
                    Ok(context) => context,
                    Err(error) if error.reason == SHARED_CONTEXT => {
                        self.steps.push(Step::Scoped(
                            File { page, parent: None },
                            QueryKind::Children,
                        ));
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                };
                if file_id != root_id {
                    return Err(Failure::permanent(
                        "rust-analyzer did not identify this file as the crate root",
                    ));
                }
                self.crate_file = Some(root_id);
                let root_page = &page.uri == crate_uri;
                let file = File { page, parent: None };
                self.steps.push(if root_page {
                    Step::Symbols(file)
                } else {
                    Step::Context(file)
                });
            }
            Step::Context(file) => {
                let status: String = decode(value)?;
                let context = reported_context(&status).and_then(|(_, root_id)| {
                    if self.crate_file == Some(root_id) {
                        Ok(())
                    } else {
                        Err(Failure::permanent(
                            "rust-analyzer linked this module to a different crate",
                        ))
                    }
                });
                match (context, file.parent) {
                    (Ok(()), _) => self.steps.push(Step::Symbols(file)),
                    (Err(failure), _) if failure.reason == SHARED_CONTEXT => {
                        self.steps.push(Step::Scoped(file, QueryKind::Children));
                    }
                    (Err(failure), Some(parent)) => {
                        self.nodes[parent].context_error = Some(failure);
                    }
                    // A continuation can disappear after an edit. The empty job
                    // returns to the root page instead of publishing stale rows.
                    (Err(_), None) => {}
                }
            }
            Step::Symbols(file) => {
                let symbols = file.page.decode_symbols(value)?;
                self.steps.push(Step::Diagnostics(file, symbols));
            }
            Step::Diagnostics(mut file, symbols) => {
                let diagnostics: Diagnostics = decode(value)?;
                if diagnostics
                    .items
                    .iter()
                    .any(|diagnostic| code(diagnostic, "unlinked-file"))
                {
                    if file.parent.is_none() && file.page.is_continuation(crate_uri) {
                        return Ok(());
                    }
                    return Err(Failure {
                        heading: CANNOT_READ,
                        reason: "rust-analyzer has not linked this file to a crate".into(),
                        retry: true,
                    });
                }
                let inactive: Vec<_> = diagnostics
                    .items
                    .iter()
                    .filter(|diagnostic| code(diagnostic, "inactive_code"))
                    .map(|diagnostic| diagnostic.range)
                    .collect();
                file.page.inactive = file
                    .page
                    .anchor
                    .as_ref()
                    .is_some_and(|(position, _)| position_is_inactive(&inactive, *position));
                self.add(file.page, file.parent, symbols, &inactive);
            }
            Step::Definition(index) => self.define(index, decode(value)?),
            Step::Scoped(..) => unreachable!("Cargo module queries return typed answers"),
        }
        Ok(())
    }

    fn apply_scoped(
        &mut self,
        file: File,
        kind: QueryKind,
        answer: Result<queries::Answer, ModuleAnalysisError>,
    ) -> Result<(), Failure> {
        let File { mut page, parent } = file;
        if let (Some(parent), Ok(answer)) = (parent, &answer)
            && answer.inactive_file.is_some()
        {
            self.nodes[parent]
                .inactive_file
                .clone_from(&answer.inactive_file);
        }
        let fallback = parent.and_then(|parent| self.inactive_fallback.remove(&parent));
        if let Some((fallback_page, symbols)) = fallback
            && answer
                .as_ref()
                .map_or(true, |answer| answer.declarations.is_empty())
        {
            // The symbols lack descendants in other files, which the failed
            // query would have found.
            if let (Some(parent), Err(error)) = (parent, answer) {
                self.nodes[parent].context_error = Some(error.into());
            }
            self.add(fallback_page, parent, symbols, &[]);
            return Ok(());
        }
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                if let Some(parent) = parent {
                    self.nodes[parent].context_error = Some(error.into());
                    return Ok(());
                }
                return Err(error.into());
            }
        };
        page.scoped = Some(kind);
        self.digests.extend(answer.digests);
        let depth = parent.map_or(0, |index| self.nodes[index].depth + 1);
        for (offset, module) in answer.declarations.into_iter().skip(page.start).enumerate() {
            if depth >= MAX_DEPTH || self.nodes.len() >= MAX_MODULES {
                self.more.insert(
                    parent,
                    Page {
                        start: page.start + offset,
                        ..page
                    },
                );
                break;
            }
            let index = self.nodes.len();
            let mut path = page.path.clone();
            path.push(Declaration {
                location: module.declaration.clone(),
                utf32: false,
            });
            let destination = module
                .definition
                .as_ref()
                .filter(|location| location.uri != module.declaration.uri);
            let definition =
                destination.map(|location| (location.uri.clone(), location.range.start));
            let inactive = kind == QueryKind::Inactive || module.inactive;
            self.nodes.push(Node {
                name: module.name,
                declaration: module.declaration.uri.clone(),
                position: module.declaration.range.start,
                path: path.clone(),
                parent,
                inactive,
                depth,
                children: Vec::new(),
                inactive_file: destination
                    .filter(|_| inactive)
                    .and_then(|location| path_of(&location.uri)),
                definition: if inactive { None } else { definition },
                context_error: None,
                scoped: true,
            });
            match parent {
                Some(parent) => self.nodes[parent].children.push(index),
                None => self.roots.push(index),
            }
            if module.may_have_children && (inactive || module.definition.is_some()) {
                let next = if inactive {
                    QueryKind::Inactive
                } else {
                    QueryKind::Children
                };
                let uri =
                    destination.map_or(module.declaration.uri, |location| location.uri.clone());
                self.steps.push(Step::Scoped(
                    File {
                        page: Page {
                            path,
                            ..Page::root(uri)
                        },
                        parent: Some(index),
                    },
                    next,
                ));
            }
        }
        Ok(())
    }

    fn add(
        &mut self,
        page: Page,
        parent: Option<usize>,
        symbols: Vec<DocumentSymbol>,
        inactive: &[Range],
    ) {
        let depth = parent.map_or(0, |index| self.nodes[index].depth + 1);
        for (offset, symbol) in symbols
            .into_iter()
            .filter(|symbol| symbol.kind == SymbolKind::MODULE)
            .skip(page.start)
            .enumerate()
        {
            if depth >= MAX_DEPTH || self.nodes.len() >= MAX_MODULES {
                self.more.insert(
                    parent,
                    Page {
                        start: page.start + offset,
                        ..page
                    },
                );
                break;
            }
            let position = symbol.selection_range.start;
            let disabled = page.inactive || position_is_inactive(inactive, position);
            let index = self.nodes.len();
            let mut path = page.path.clone();
            path.push(Declaration {
                location: Location::new(page.uri.clone(), symbol.selection_range),
                utf32: self.encoding == Encoding::Utf32,
            });
            self.nodes.push(Node {
                name: symbol.name,
                declaration: page.uri.clone(),
                position,
                path: path.clone(),
                parent,
                inactive: disabled,
                depth,
                children: Vec::new(),
                definition: None,
                inactive_file: None,
                context_error: None,
                scoped: false,
            });
            match parent {
                Some(parent) => self.nodes[parent].children.push(index),
                None => self.roots.push(index),
            }
            let children = symbol.children.unwrap_or_default();
            let child_page = Page {
                uri: page.uri.clone(),
                anchor: Some((position, self.nodes[index].name.clone())),
                start: 0,
                inactive: disabled,
                path,
                scoped: None,
            };
            if disabled && !page.inactive {
                self.steps.push(Step::Scoped(
                    File {
                        page: child_page.clone(),
                        parent: Some(index),
                    },
                    QueryKind::Inactive,
                ));
                if !children.is_empty() {
                    self.inactive_fallback.insert(index, (child_page, children));
                }
            } else {
                if !disabled
                    && !children
                        .iter()
                        .any(|child| child.kind == SymbolKind::MODULE)
                {
                    self.steps.push(Step::Definition(index));
                }
                self.add(child_page, Some(index), children, inactive);
            }
        }
    }

    fn define(&mut self, index: usize, response: Option<GotoDefinitionResponse>) {
        let (uri, position) = match response {
            Some(GotoDefinitionResponse::Link(links)) => {
                let [link] = links.as_slice() else { return };
                (link.target_uri.clone(), link.target_selection_range.start)
            }
            Some(GotoDefinitionResponse::Scalar(location)) => (location.uri, location.range.start),
            Some(GotoDefinitionResponse::Array(locations)) => {
                let [location] = locations.as_slice() else {
                    return;
                };
                (location.uri.clone(), location.range.start)
            }
            None => return,
        };
        if path_of(&uri).is_none() {
            return;
        }
        let mut ancestor = Some(index);
        while let Some(current) = ancestor {
            let node = &self.nodes[current];
            if node.declaration == uri
                || node
                    .definition
                    .as_ref()
                    .is_some_and(|(file, _)| *file == uri)
            {
                return;
            }
            ancestor = node.parent;
        }
        self.nodes[index].definition = Some((uri.clone(), position));
        self.steps.push(Step::Context(File {
            page: Page {
                path: self.nodes[index].path.clone(),
                ..Page::root(uri)
            },
            parent: Some(index),
        }));
    }

    fn finish(&self, links: Links<'_>, continuation: bool) -> TargetSourceTree {
        let mut tree = TargetSourceTree::default();
        let mut rows = self.rows(None, "mod", &links, &mut tree);
        if rows.is_empty() {
            rows.push(status_row("No modules".into()));
        }
        if continuation {
            rows.insert(
                0,
                page_row(
                    links.requested,
                    Page::crate_root(links.crate_uri.clone(), links.scoped_root),
                    "back",
                    "Back to crate modules",
                    &mut tree.links,
                ),
            );
        }
        tree.rows = rows;
        tree
    }

    fn rows(
        &self,
        parent: Option<usize>,
        prefix: &str,
        links: &Links<'_>,
        tree: &mut TargetSourceTree,
    ) -> Vec<TreeNode> {
        let mut names = BTreeMap::new();
        let indices = parent.map_or(&self.roots, |index| &self.nodes[index].children);
        let mut rows: Vec<_> = indices
            .iter()
            .map(|&index| {
                let node = &self.nodes[index];
                let occurrence = names.entry(&node.name).or_insert(0);
                *occurrence += 1;
                let id = format!("{prefix}/{}:{}", node.name, occurrence);
                let paths: Vec<_> = std::iter::once(&node.declaration)
                    .chain(node.definition.iter().map(|(uri, _)| uri))
                    .filter_map(path_of)
                    .collect();
                if let Some(body) = node.inactive_file.as_ref().or(paths.last()) {
                    tree.sources.insert(id.clone(), body.clone());
                }
                tree.files.insert(id.clone(), paths);
                if let Some(declaration) = links.source(node, &node.declaration, node.position) {
                    let implementation = node
                        .definition
                        .as_ref()
                        .filter(|_| node.context_error.is_none())
                        .and_then(|(uri, position)| links.source(node, uri, *position));
                    tree.links.insert(
                        id.clone(),
                        implementation.unwrap_or_else(|| declaration.clone()),
                    );
                    tree.declarations.insert(id.clone(), declaration);
                }
                let mut children = self.rows(Some(index), &id, links, tree);
                if let Some(failure) = &node.context_error {
                    children.extend(retry_rows(
                        &format!("{id}/"),
                        failure,
                        links.current,
                        links.requested,
                        &mut tree.links,
                    ));
                }
                TreeNode {
                    status: None,
                    kind: Some(RowKind::Module),
                    is_folder: !children.is_empty(),
                    children,
                    id,
                    label: if node.inactive {
                        format!("{} (inactive)", node.name)
                    } else {
                        node.name.clone()
                    },
                    expanded: false,
                }
            })
            .collect();
        if let Some(page) = self.more.get(&parent) {
            rows.push(page_row(
                links.requested,
                page.clone(),
                &format!("{prefix}/more"),
                "More modules…",
                &mut tree.links,
            ));
        }
        rows
    }
}

/// Supplies navigation and page actions for one published tree.
struct Links<'a> {
    root: &'a Path,
    encoding: Encoding,
    sources: &'a SourceSnapshots,
    digests: &'a BTreeMap<PathBuf, String>,
    navigation: &'a Rc<Navigation>,
    /// Where a row puts the page to show next.
    requested: &'a Rc<RefCell<Option<Page>>>,
    /// The page these rows belong to.
    current: &'a Page,
    crate_uri: &'a Uri,
    scoped_root: bool,
}

impl Links<'_> {
    fn source(&self, node: &Node, uri: &Uri, position: Position) -> Option<SourceLink> {
        let file = path_of(uri)?;
        let root = self.root.to_owned();
        let navigation = Rc::clone(self.navigation);
        if node.scoped {
            let digest = self.digests.get(&file)?.clone();
            Some(Rc::new(move |shell| {
                if let Some(location) =
                    SourceLocation::from_digest(shell, file.clone(), position, digest.clone())
                {
                    navigation.open_location(&location, &root, shell);
                } else {
                    shell.set_status("The module source changed. Reopen the module tree.");
                }
            }))
        } else {
            let location = self.sources.location(&file, position, self.encoding)?;
            Some(Rc::new(move |shell| {
                navigation.open_location(&location, &root, shell)
            }))
        }
    }
}

const SHARED_CONTEXT: &str = "rust-analyzer cannot select a crate for this shared module";

/// Verifies that the file has exactly one crate context and returns the
/// server's file identifiers for the queried file and its crate root.
fn reported_context(status: &str) -> Result<(u32, u32), Failure> {
    let mut lines = status
        .lines()
        .skip_while(|line| !line.starts_with("Crates for file "));
    let file = lines
        .next()
        .and_then(|line| line.strip_prefix("Crates for file "))
        .and_then(|id| id.strip_suffix(':'))
        .and_then(|id| id.parse().ok());
    let mut crates = 0;
    let mut root = None;
    for line in lines.take_while(|line| !line.starts_with("Version:")) {
        if line.starts_with("Crate: ") {
            crates += 1;
        }
        if let Some(id) = line.trim().strip_prefix("Root module file id: ") {
            root = id.parse().ok();
        }
    }
    match (crates, file, root) {
        (1, Some(file), Some(root)) => Ok((file, root)),
        (2.., _, _) => Err(Failure::permanent(SHARED_CONTEXT)),
        _ => Err(Failure {
            heading: CANNOT_READ,
            reason: "rust-analyzer did not identify a crate for this module".into(),
            retry: true,
        }),
    }
}

fn position_is_inactive(ranges: &[Range], position: Position) -> bool {
    ranges
        .iter()
        .any(|range| range.start <= position && position < range.end)
}

fn code(diagnostic: &Diagnostic, expected: &str) -> bool {
    matches!(&diagnostic.code, Some(NumberOrString::String(code)) if code == expected)
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value)
        .map_err(|error| Failure::permanent(format!("invalid rust-analyzer response: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbol(index: usize, children: Vec<Value>) -> Value {
        json!({
            "name": format!("module_{index}"),
            "kind": 2,
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 100, "character": 0}},
            "selectionRange": {
                "start": {"line": index, "character": 4},
                "end": {"line": index, "character": 10}
            },
            "children": children
        })
    }

    fn test_page() -> Page {
        Page::root("file:///test/lib.rs".parse().unwrap())
    }

    #[test]
    fn the_row_limit_preserves_siblings_and_continues_at_the_first_omitted_symbol() {
        let symbols = || {
            (0..=MAX_MODULES)
                .map(|index| serde_json::from_value(symbol(index, vec![])).unwrap())
                .collect()
        };
        let mut job = Job::default();
        job.add(test_page(), None, symbols(), &[]);
        assert_eq!(job.roots.len(), MAX_MODULES);
        assert_eq!(job.nodes[0].name, "module_0");
        let next = job.more.remove(&None).unwrap();
        assert_eq!(next.start, MAX_MODULES);

        let mut next_job = Job::default();
        next_job.add(next, None, symbols(), &[]);
        assert_eq!(next_job.roots.len(), 1);
        assert_eq!(next_job.nodes[0].name, format!("module_{MAX_MODULES}"));
        assert!(next_job.more.is_empty());
    }

    #[test]
    fn the_depth_limit_continues_inside_an_inactive_inline_module() {
        const DEPTH: usize = 33;
        let symbols = || {
            let mut children = vec![];
            for index in (0..DEPTH).rev() {
                children = vec![symbol(index, children)];
            }
            Value::Array(children)
        };
        let mut page = test_page();
        page.inactive = true;
        for first in (0..DEPTH).step_by(MAX_DEPTH) {
            let children = page.decode_symbols(symbols()).unwrap();
            let mut job = Job::default();
            job.add(page, None, children, &[]);
            let count = MAX_DEPTH.min(DEPTH - first);
            assert_eq!(job.nodes.len(), count);
            assert_eq!(job.nodes[0].name, format!("module_{first}"));
            assert!(job.nodes.iter().all(|node| node.inactive));
            if first + count == DEPTH {
                assert!(job.more.is_empty());
                break;
            }
            page = job.more.remove(&Some(count - 1)).unwrap();
        }
    }

    #[test]
    fn repeated_unlinked_diagnostics_stop_retrying_until_the_entry_is_replaced() {
        let target = SourceTreeTarget {
            unit: "test".into(),
            package_id: None,
            target: "lib:test".into(),
            source: "/test/lib.rs".into(),
        };
        let mut entry = Entry::new(Err(RequestError::NotServed), &target, VecDeque::new());
        entry.start(test_page());
        for _ in 0..2 {
            entry.fail(Failure {
                heading: CANNOT_READ,
                reason: "unlinked".into(),
                retry: true,
            });
            assert!(entry.retry.is_some());
            let page = entry.current_page.clone().unwrap();
            entry.start(page);
        }
        entry.fail(Failure {
            heading: CANNOT_READ,
            reason: "unlinked".into(),
            retry: true,
        });
        assert!(entry.retry.is_none());
        let labels = entry.tree.rows.iter().map(|row| row.label.as_str());
        assert_eq!(
            labels.collect::<Vec<_>>(),
            ["Cannot read modules", "Retry module analysis", "unlinked"]
        );
        let reopened = Entry::new(Err(RequestError::NotServed), &target, VecDeque::new());
        assert_eq!(reopened.retries_left, 2);
    }
}
