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
    BuildConfiguration, ProjectWorkspace, SourceLink, SourceTreeTarget, TargetSourceTree,
};
use serde::Deserialize;
use serde_json::{Value, json};

mod queries;

use crate::module_analysis::Declaration;
use queries::{Queries, Query, QueryKind};

const SERVER: &str = "rust-analyzer";
const CRATE_CONTEXT: &str = "rust-analyzer/analyzerStatus";
const MAX_MODULES: usize = 1024;
const MAX_DEPTH: usize = 6;
const MAX_BUSY_TARGETS: usize = 8;
const RETRY: Duration = Duration::from_millis(500);

type Key = (PathBuf, SourceTreeTarget);
type Response = Rc<RefCell<Option<Result<Value, RequestError>>>>;

/// One tree revision and its local publication state.
struct Entry {
    analysis: Option<WorkspaceAnalysis>,
    job: Option<Job>,
    pending: Option<(RequestHandle, Response)>,
    scoped: Option<queries::Pending>,
    configuration: Option<BuildConfiguration>,
    next: Option<Step>,
    read: Option<SourceRead>,
    page: Rc<RefCell<Option<Page>>>,
    current_page: Option<Page>,
    route: Vec<Page>,
    restoring: VecDeque<Page>,
    retries_left: u8,
    crate_uri: Option<Uri>,
    retry: Option<Instant>,
    tree: Rc<TargetSourceTree>,
}

impl Entry {
    fn new(
        analysis: Result<WorkspaceAnalysis, RequestError>,
        source: &Path,
        resume: VecDeque<Page>,
    ) -> Self {
        let tree = match &analysis {
            Ok(_) => message("Reading modules…"),
            Err(error) => unavailable(&error.to_string()),
        };
        let page = file_uri(source).map(Page::root);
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
            retry: None,
            tree,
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
            self.route.push(page.clone());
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
        self.tree = unavailable(&failure.reason);
        if failure.retry && self.retries_left > 0 {
            self.retries_left -= 1;
            self.retry = Some(Instant::now() + RETRY);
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
                    let page = Page::root(crate_uri.clone());
                    self.follow(page);
                    self.advance(modules, shell, root, target, reading);
                    return;
                }
            }
            let links = Links {
                root,
                encoding: analysis.encoding,
                sources: &job.sources,
                digests: &job.digests,
                navigation: &modules.navigation,
                page: &self.page,
                crate_uri,
            };
            let continuation = self
                .current_page
                .as_ref()
                .is_some_and(|page| page.is_continuation(links.crate_uri));
            if job.roots.is_empty() && continuation {
                let root_page = Page::root(links.crate_uri.clone());
                self.restoring.clear();
                self.follow(root_page);
                self.advance(modules, shell, root, target, reading);
            } else {
                self.tree = Rc::new(job.finish(links, continuation));
                self.job = None;
            }
            return;
        };
        if let Step::Scoped(file, kind) = step {
            let query = Query {
                root: root.to_owned(),
                target: target.clone(),
                revision: analysis,
                configuration: self.configuration.clone(),
                kind: *kind,
                path: file.page.path.clone(),
            };
            match modules.queries.borrow_mut().submit(query, shell) {
                Ok(pending) => self.scoped = Some(pending),
                Err(error) => self.fail(Failure {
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

/// Keeps only expanded targets and publishes only complete trees from the current analysis.
struct Modules {
    projects: Rc<ProjectWorkspace>,
    servers: Rc<LanguageServers>,
    entries: RefCell<BTreeMap<Key, Entry>>,
    navigation: Rc<Navigation>,
    reader: SourceReader,
    queries: RefCell<Queries>,
}

impl ModuleResource for Modules {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<ShutdownWorker> {
        self.entries.borrow_mut().clear();
        self.queries.borrow_mut().shutdown()
    }
}

impl DocumentObserver for Modules {
    fn documents_changed(&self, shell: &Shell) {
        let selected = self.projects.expanded_source_trees("cargo");
        let mut entries = self.entries.borrow_mut();
        entries.retain(|key, entry| {
            let keep = selected.contains(key);
            if !keep {
                entry.cancel(&self.servers);
            }
            keep
        });
        let mut busy = entries
            .values()
            .filter(|entry| entry.pending.is_some() || entry.scoped.is_some())
            .count();
        let mut reads = entries
            .values()
            .filter(|entry| entry.read.is_some())
            .count();
        for (root, target) in selected {
            let analysis = self.servers.workspace_analysis(SERVER, &root, shell);
            let configuration = self.projects.build_configuration_for_root(&root);
            let entry = entries
                .entry((root.clone(), target.clone()))
                .or_insert_with(|| Entry::new(analysis.clone(), &target.source, VecDeque::new()));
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
                *entry = Entry::new(analysis, &target.source, resume);
                entry.configuration = configuration;
            } else {
                let selected = entry.page.take();
                if let Some(page) = selected {
                    entry.cancel(&self.servers);
                    entry.retries_left = 2;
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
    }
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    projects: &Rc<ProjectWorkspace>,
    servers: &Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let modules = Rc::new(Modules {
        projects: projects.clone(),
        servers: servers.clone(),
        entries: RefCell::default(),
        navigation: cx.require_service()?,
        reader: SourceReader::new(cx.inbox()),
        queries: RefCell::new(
            Queries::new(cx.inbox()).map_err(|error| ActivationError::new(error.to_string()))?,
        ),
    });
    let cache = Rc::downgrade(&modules);
    projects.register_source_trees(
        cx,
        "cargo",
        Rc::new(move |root, target| {
            cache
                .upgrade()
                .and_then(|modules| {
                    Some(
                        modules
                            .entries
                            .borrow()
                            .get(&(root.to_owned(), target.clone()))?
                            .tree
                            .clone(),
                    )
                })
                .unwrap_or_else(|| message("Reading modules…"))
        }),
    )?;
    cx.manage(modules.clone());
    cx.observe_documents(modules);
    Ok(())
}

fn message(label: &str) -> Rc<TargetSourceTree> {
    Rc::new(TargetSourceTree {
        rows: vec![TreeNode {
            status: None,
            kind: None,
            id: "status".into(),
            label: label.into(),
            is_folder: false,
            expanded: false,
            children: Vec::new(),
        }],
        ..TargetSourceTree::default()
    })
}

fn unavailable(reason: &str) -> Rc<TargetSourceTree> {
    message(&format!("Analysis unavailable: {reason}"))
}

#[derive(Debug)]
struct Failure {
    reason: String,
    retry: bool,
}

impl Failure {
    fn permanent(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            retry: false,
        }
    }
}

impl From<RequestError> for Failure {
    fn from(error: RequestError) -> Self {
        Self {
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
    context_error: Option<String>,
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
                        self.nodes[parent].context_error = Some(failure.reason);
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
        answer: Result<queries::Answer, String>,
    ) -> Result<(), Failure> {
        let File { mut page, parent } = file;
        let fallback = parent.and_then(|parent| self.inactive_fallback.remove(&parent));
        if let Some((fallback_page, symbols)) = fallback
            && answer
                .as_ref()
                .map_or(true, |answer| answer.declarations.is_empty())
        {
            self.add(fallback_page, parent, symbols, &[]);
            return Ok(());
        }
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                if let Some(parent) = parent {
                    self.nodes[parent].context_error = Some(error);
                    return Ok(());
                }
                return Err(Failure {
                    reason: error,
                    retry: true,
                });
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
        let mut targets = BTreeMap::new();
        let mut rows = self.rows(None, "mod", &links, &mut targets);
        if rows.is_empty() {
            rows = message("No modules").rows.clone();
        }
        if continuation {
            rows.insert(
                0,
                links.page_row(
                    Page::root(links.crate_uri.clone()),
                    "back",
                    "Back to crate modules",
                    &mut targets,
                ),
            );
        }
        TargetSourceTree {
            rows,
            links: targets,
        }
    }

    fn rows(
        &self,
        parent: Option<usize>,
        prefix: &str,
        links: &Links<'_>,
        targets: &mut BTreeMap<String, SourceLink>,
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
                let (uri, position) = node.destination();
                if let Some(file) = path_of(uri) {
                    let root = links.root.to_owned();
                    let navigation = Rc::clone(links.navigation);
                    if node.scoped {
                        if let Some(digest) = links.digests.get(&file).cloned() {
                            targets.insert(
                                id.clone(),
                                Rc::new(move |shell| {
                                    if let Some(location) = SourceLocation::from_digest(
                                        shell,
                                        file.clone(),
                                        position,
                                        digest.clone(),
                                    ) {
                                        navigation.open_location(&location, &root, shell);
                                    } else {
                                        shell.set_status(
                                            "The module source changed. Reopen the module tree.",
                                        );
                                    }
                                }),
                            );
                        }
                    } else if let Some(location) =
                        links.sources.location(&file, position, links.encoding)
                    {
                        targets.insert(
                            id.clone(),
                            Rc::new(move |shell| {
                                navigation.open_location(&location, &root, shell);
                            }),
                        );
                    }
                }
                let mut children = self.rows(Some(index), &id, links, targets);
                if let Some(reason) = &node.context_error {
                    children.push(TreeNode {
                        status: None,
                        kind: None,
                        id: format!("{id}/status"),
                        label: format!("Analysis unavailable: {reason}"),
                        is_folder: false,
                        expanded: false,
                        children: Vec::new(),
                    });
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
            rows.push(links.page_row(
                page.clone(),
                &format!("{prefix}/more"),
                "More modules…",
                targets,
            ));
        }
        rows
    }
}

impl Node {
    fn destination(&self) -> (&Uri, Position) {
        self.definition
            .as_ref()
            .filter(|_| self.context_error.is_none())
            .map_or((&self.declaration, self.position), |(uri, position)| {
                (uri, *position)
            })
    }
}

/// Supplies navigation and page actions for one published tree.
struct Links<'a> {
    root: &'a Path,
    encoding: Encoding,
    sources: &'a SourceSnapshots,
    digests: &'a BTreeMap<PathBuf, String>,
    navigation: &'a Rc<Navigation>,
    page: &'a Rc<RefCell<Option<Page>>>,
    crate_uri: &'a Uri,
}

impl Links<'_> {
    fn page_row(
        &self,
        page: Page,
        id: &str,
        label: &str,
        targets: &mut BTreeMap<String, SourceLink>,
    ) -> TreeNode {
        let requested = Rc::clone(self.page);
        targets.insert(
            id.into(),
            Rc::new(move |_| {
                requested.replace(Some(page.clone()));
            }),
        );
        TreeNode {
            status: None,
            kind: None,
            id: id.into(),
            label: label.into(),
            is_folder: false,
            expanded: false,
            children: Vec::new(),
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
        let source = Path::new("/test/lib.rs");
        let mut entry = Entry::new(Err(RequestError::NotServed), source, VecDeque::new());
        entry.start(test_page());
        for _ in 0..2 {
            entry.fail(Failure {
                reason: "unlinked".into(),
                retry: true,
            });
            assert!(entry.retry.is_some());
            let page = entry.current_page.clone().unwrap();
            entry.start(page);
        }
        entry.fail(Failure {
            reason: "unlinked".into(),
            retry: true,
        });
        assert!(entry.retry.is_none());
        assert_eq!(entry.tree.rows[0].label, "Analysis unavailable: unlinked");
        let reopened = Entry::new(Err(RequestError::NotServed), source, VecDeque::new());
        assert_eq!(reopened.retries_left, 2);
    }
}
