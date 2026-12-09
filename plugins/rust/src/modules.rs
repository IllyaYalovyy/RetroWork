//! Builds crate source trees from rust-analyzer symbols, diagnostics and definitions.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{
    Diagnostic, DocumentSymbol, GotoDefinitionResponse, NumberOrString, Position, Range,
    SymbolKind, Uri,
    request::{DocumentDiagnosticRequest, DocumentSymbolRequest, GotoDefinition, Request as _},
};
use retrowork_language_server::{
    Encoding, FlatDocumentSymbols, LanguageServers, Navigation, RequestError, RequestHandle,
    SourceRead, SourceReader, SourceSnapshots, WorkspaceAnalysis, file_uri, path_of,
};
use retrowork_platform::{ActivationContext, ActivationError, DocumentObserver, Shell, TreeNode};
use retrowork_projects::{ProjectWorkspace, SourceLink, SourceTreeTarget, TargetSourceTree};
use serde::Deserialize;
use serde_json::{Value, json};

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
        self.next = Some(Step::CrateContext(page));
        self.job = Some(Job::default());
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

    fn advance(&mut self, modules: &Modules, shell: &Shell, root: &Path, reading: bool) {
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
                    self.advance(modules, shell, root, reading);
                    return;
                }
                self.restoring.clear();
                if !self.route.is_empty() {
                    let page = Page::root(crate_uri.clone());
                    self.follow(page);
                    self.advance(modules, shell, root, reading);
                    return;
                }
            }
            let links = Links {
                root,
                encoding: analysis.encoding,
                sources: &job.sources,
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
                self.advance(modules, shell, root, reading);
            } else {
                self.tree = Rc::new(job.finish(links, continuation));
                self.job = None;
            }
            return;
        };
        if let Step::Symbols(file) = step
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
            .filter(|entry| entry.pending.is_some())
            .count();
        let mut reads = entries
            .values()
            .filter(|entry| entry.read.is_some())
            .count();
        for (root, target) in selected {
            let analysis = self.servers.workspace_analysis(SERVER, &root, shell);
            let entry = entries
                .entry((root.clone(), target.clone()))
                .or_insert_with(|| Entry::new(analysis.clone(), &target.source, VecDeque::new()));
            busy -= usize::from(entry.pending.is_some());
            reads -= usize::from(entry.read.is_some());
            if analysis.is_err() || entry.analysis != analysis.as_ref().ok().copied() {
                entry.cancel(&self.servers);
                let resume = entry
                    .route
                    .iter()
                    .chain(&entry.restoring)
                    .cloned()
                    .collect();
                *entry = Entry::new(analysis, &target.source, resume);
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
            if entry.pending.is_some() || (entry.job.is_some() && busy < MAX_BUSY_TARGETS) {
                entry.advance(self, shell, &root, reads > 0);
            }
            busy += usize::from(entry.pending.is_some());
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
    cx.observe_documents(modules);
    Ok(())
}

fn message(label: &str) -> Rc<TargetSourceTree> {
    Rc::new(TargetSourceTree {
        rows: vec![TreeNode {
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
    origin: Vec<(Uri, Position, String)>,
}

impl Page {
    fn root(uri: Uri) -> Self {
        Self {
            uri,
            anchor: None,
            start: 0,
            inactive: false,
            origin: Vec::new(),
        }
    }

    fn is_continuation(&self, crate_uri: &Uri) -> bool {
        &self.uri != crate_uri || self.anchor.is_some() || self.start > 0
    }

    fn same_destination(&self, other: &Self) -> bool {
        self.uri == other.uri
            && self.anchor == other.anchor
            && self.start == other.start
            && self.origin == other.origin
    }

    fn decode_symbols(&self, value: Value) -> Result<Vec<DocumentSymbol>, Failure> {
        if value.is_object() {
            return self.flat_symbols(decode(value)?);
        }
        let symbols = decode::<Option<Vec<DocumentSymbol>>>(value)?.unwrap_or_default();
        Ok(self.symbols(symbols))
    }

    fn flat_symbols(&self, flat: FlatDocumentSymbols) -> Result<Vec<DocumentSymbol>, Failure> {
        let symbols = flat.flat_document_symbols;
        let mut children = vec![Vec::new(); symbols.len()];
        let mut roots = Vec::new();
        let mut anchor = None;
        for (index, symbol) in symbols.iter().enumerate() {
            match symbol.parent {
                Some(parent) if parent < index => children[parent].push(index),
                Some(_) => return Err(Failure::permanent("invalid document symbol parent")),
                None => roots.push(index),
            }
            if self.anchor.as_ref().is_some_and(|(position, name)| {
                *position == symbol.selection_range.start && *name == symbol.name
            }) {
                anchor = Some(index);
            }
        }
        let indices = if self.anchor.is_some() {
            anchor
                .map(|index| children[index].as_slice())
                .unwrap_or_default()
        } else {
            roots.as_slice()
        };
        fn nested(
            symbols: &[retrowork_language_server::FlatDocumentSymbol],
            children: &[Vec<usize>],
            indices: &[usize],
            remaining: usize,
        ) -> Vec<DocumentSymbol> {
            if remaining == 0 {
                return Vec::new();
            }
            indices
                .iter()
                .map(|&index| {
                    let symbol = &symbols[index];
                    #[allow(deprecated)]
                    DocumentSymbol {
                        name: symbol.name.clone(),
                        detail: None,
                        kind: symbol.kind,
                        tags: None,
                        deprecated: None,
                        range: symbol.range,
                        selection_range: symbol.selection_range,
                        children: Some(nested(symbols, children, &children[index], remaining - 1)),
                    }
                })
                .collect()
        }
        // One extra level supplies the declarations used to build continuation rows.
        Ok(nested(&symbols, &children, indices, MAX_DEPTH + 1))
    }

    fn symbols(&self, symbols: Vec<DocumentSymbol>) -> Vec<DocumentSymbol> {
        if let Some((anchor, name)) = &self.anchor {
            let mut pending = symbols;
            while let Some(symbol) = pending.pop() {
                let children = symbol.children.unwrap_or_default();
                if symbol.selection_range.start == *anchor && symbol.name == *name {
                    return children;
                }
                if symbol.range.start <= *anchor && *anchor < symbol.range.end {
                    pending.extend(children);
                }
            }
            Vec::new()
        } else {
            symbols
        }
    }
}

enum Step {
    CrateContext(Page),
    Context(File),
    Symbols(File),
    Diagnostics(File, Vec<DocumentSymbol>),
    Definition(usize),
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
    parent: Option<usize>,
    inactive: bool,
    depth: usize,
    children: Vec<usize>,
    definition: Option<(Uri, Position)>,
    context_error: Option<String>,
}

/// Collects a bounded traversal. A definition cannot revisit a file along
/// its declaration's ancestry.
#[derive(Default)]
struct Job {
    crate_file: Option<u32>,
    sources: SourceSnapshots,
    more: BTreeMap<Option<usize>, Page>,
    steps: Vec<Step>,
    nodes: Vec<Node>,
    roots: Vec<usize>,
}

impl Job {
    fn apply(&mut self, step: Step, value: Value, crate_uri: &Uri) -> Result<(), Failure> {
        match step {
            Step::CrateContext(page) => {
                let status: String = decode(value)?;
                let (file_id, root_id) = reported_context(&status)?;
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
                        origin: self.declaration_path(parent),
                        ..page
                    },
                );
                break;
            }
            let position = symbol.selection_range.start;
            let disabled = page.inactive || position_is_inactive(inactive, position);
            let index = self.nodes.len();
            self.nodes.push(Node {
                name: symbol.name,
                declaration: page.uri.clone(),
                position,
                parent,
                inactive: disabled,
                depth,
                children: Vec::new(),
                definition: None,
                context_error: None,
            });
            match parent {
                Some(parent) => self.nodes[parent].children.push(index),
                None => self.roots.push(index),
            }
            let children = symbol.children.unwrap_or_default();
            if !disabled
                && !children
                    .iter()
                    .any(|child| child.kind == SymbolKind::MODULE)
            {
                self.steps.push(Step::Definition(index));
            }
            self.add(
                Page {
                    uri: page.uri.clone(),
                    anchor: Some((position, self.nodes[index].name.clone())),
                    start: 0,
                    inactive: disabled,
                    origin: Vec::new(),
                },
                Some(index),
                children,
                inactive,
            );
        }
    }

    fn declaration_path(&self, mut parent: Option<usize>) -> Vec<(Uri, Position, String)> {
        let mut path = Vec::new();
        while let Some(index) = parent {
            let node = &self.nodes[index];
            path.push((node.declaration.clone(), node.position, node.name.clone()));
            parent = node.parent;
        }
        path.reverse();
        path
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
            page: Page::root(uri),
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
                if let Some(location) = path_of(uri)
                    .and_then(|file| links.sources.location(&file, position, links.encoding))
                {
                    let root = links.root.to_owned();
                    let navigation = Rc::clone(links.navigation);
                    targets.insert(
                        id.clone(),
                        Rc::new(move |shell| {
                            navigation.open_location(&location, &root, shell);
                        }),
                    );
                }
                let mut children = self.rows(Some(index), &id, links, targets);
                if let Some(reason) = &node.context_error {
                    children.push(TreeNode {
                        id: format!("{id}/status"),
                        label: format!("Analysis unavailable: {reason}"),
                        is_folder: false,
                        expanded: false,
                        children: Vec::new(),
                    });
                }
                TreeNode {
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
            id: id.into(),
            label: label.into(),
            is_folder: false,
            expanded: false,
            children: Vec::new(),
        }
    }
}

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
        (2.., _, _) => Err(Failure::permanent(
            "rust-analyzer cannot select a crate for this shared module",
        )),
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
            serde_json::from_value(Value::Array(children)).unwrap()
        };
        let mut page = test_page();
        page.inactive = true;
        for first in (0..DEPTH).step_by(MAX_DEPTH) {
            let children = page.symbols(symbols());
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
