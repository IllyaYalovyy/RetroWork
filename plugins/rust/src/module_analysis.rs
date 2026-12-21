//! Source module queries against a snapshot of rust-analyzer's Cargo model.

use std::{
    collections::BTreeMap,
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use lsp_types::Location;
use retrowork_cargo::{CargoSettings, Toolchain};
use retrowork_platform::{
    framing,
    task::{Cancellation, Process, ProcessSpec, TaskOutcome},
};
use retrowork_projects::{BuildConfiguration, SourceTreeTarget};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

mod snapshot;

use snapshot::Snapshot;

/// A source declaration and its navigation destination in one Cargo target.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDeclaration {
    /// Name as written in the declaration.
    pub name: String,
    /// Range of the module name, in UTF-16 coordinates.
    pub declaration: Location,
    /// Whether the selected crate's configuration disables the declaration.
    pub inactive: bool,
    /// Whether this declaration can supply direct module declarations.
    pub may_have_children: bool,
    /// Source destination in UTF-16 coordinates, when resolved.
    pub definition: Option<Location>,
}

/// The source of an inactive declaration and its direct declarations.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InactiveModuleSource {
    /// The inactive declaration and its resolved source, if any.
    pub declaration: ModuleDeclaration,
    /// Direct declarations in the resolved file, all inactive through the parent.
    pub children: Vec<ModuleDeclaration>,
}

/// The argument that starts the application as a module analysis worker.
pub const MODULE_ANALYSIS_ARGUMENT: &str = "--module-analysis";

/// Why a module query has no answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModuleAnalysisError {
    /// The worker program could not be started.
    #[error("{0}")]
    NotStarted(String),
    /// The worker ended or stopped answering.
    #[error("{0}")]
    Stopped(String),
    /// The worker cannot read this workspace or find the requested module.
    #[error("{0}")]
    Workspace(String),
}

const MESSAGE_LIMIT: usize = 16 * 1024 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Serialize, Deserialize)]
struct Query {
    unit: String,
    package_id: Option<String>,
    target: String,
    source: PathBuf,
    declarations: Vec<Declaration>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Declaration {
    pub location: Location,
    pub utf32: bool,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Children(Query),
    InactiveSource(Query),
    OverlayChunk(PathBuf, String),
    OverlaysReady,
    Digests(Vec<PathBuf>),
    Owners(Vec<PathBuf>),
}

pub(super) type Owners = Vec<(SourceTreeTarget, Vec<PathBuf>)>;

impl Query {
    fn new(target: &SourceTreeTarget, path: Vec<Declaration>) -> Self {
        Self {
            unit: target.unit.clone(),
            package_id: target.package_id.clone(),
            target: target.target.clone(),
            source: target.source.clone(),
            declarations: path,
        }
    }
}

struct Exchange {
    request: Vec<u8>,
    reply: mpsc::Sender<Result<Vec<u8>, String>>,
}

/// A Cargo workspace's saved sources and crate graph held by a worker process.
pub struct ModuleAnalysis {
    process: Process,
    exchanges: Option<mpsc::SyncSender<Exchange>>,
}

impl Drop for ModuleAnalysis {
    fn drop(&mut self) {
        // Closing the queue closes the worker's input and lets it exit normally.
        self.exchanges.take();
        let _ = self.process.wait(EXIT_TIMEOUT);
    }
}

impl ModuleAnalysis {
    /// Starts the program at `worker` with [`MODULE_ANALYSIS_ARGUMENT`]
    /// and waits for it to load the workspace at `root`. The worker resolves
    /// metadata offline with the workspace toolchain and existing lockfile.
    /// The snapshot uses Cargo settings from the build configuration. Build
    /// environment variables, scripts and procedural macros are for project
    /// actions and are excluded from the snapshot.
    ///
    /// Call from a background thread. Returns an error when startup or
    /// workspace loading fails. Dropping the snapshot stops the worker.
    pub fn load(
        worker: &Path,
        root: &Path,
        configuration: Option<&BuildConfiguration>,
    ) -> Result<Self, ModuleAnalysisError> {
        Self::load_managed(
            worker,
            root,
            configuration,
            &Cancellation::default(),
            |_| {},
        )
    }

    pub(super) fn load_managed(
        worker: &Path,
        root: &Path,
        configuration: Option<&BuildConfiguration>,
        cancellation: &Cancellation,
        started: impl FnOnce(&Process),
    ) -> Result<Self, ModuleAnalysisError> {
        use ModuleAnalysisError::{NotStarted, Stopped, Workspace};

        let root = root
            .canonicalize()
            .map_err(|error| Workspace(format!("Cannot open {}: {error}", root.display())))?;
        let worker = worker
            .canonicalize()
            .map_err(|error| NotStarted(format!("Cannot open {}: {error}", worker.display())))?;
        let program = worker
            .to_str()
            .ok_or_else(|| NotStarted(format!("{} is not a UTF-8 path", worker.display())))?;
        let settings = configuration
            .map(CargoSettings::of)
            .transpose()
            .map_err(Workspace)?
            .unwrap_or_default();
        let toolchain = Toolchain::probe(&root, cancellation);
        if cancellation.is_cancelled() {
            return Err(Stopped("Module analysis was cancelled".into()));
        }
        let cargo = toolchain
            .analysis_command(ProcessSpec::new("cargo", &root))
            .map_err(Workspace)?;
        let mut spec = ProcessSpec::new(program, root).args([MODULE_ANALYSIS_ARGUMENT]);
        spec.env_remove = cargo.env_remove;
        // The loader reads CARGO and RUSTC from its own process environment.
        spec.env = cargo.env;
        let (process, mut input, output) = Process::start(&spec).map_err(NotStarted)?;
        started(&process);
        let (exchanges, requests) = mpsc::sync_channel::<Exchange>(1);
        thread::Builder::new()
            .name("module-analysis-io".into())
            .spawn(move || {
                let mut output = BufReader::new(output);
                while let Ok(Exchange { request, reply }) = requests.recv() {
                    let response = input
                        .write_all(&request)
                        .map_err(|error| error.to_string())
                        .and_then(|()| {
                            framing::read_body_with_limit(&mut output, MESSAGE_LIMIT)
                                .map_err(|error| error.to_string())
                        })
                        .and_then(|data| data.ok_or_else(|| "It closed its output".into()));
                    let failed = response.is_err();
                    if reply.send(response).is_err() || failed {
                        break;
                    }
                }
            })
            .map_err(|error| NotStarted(format!("Cannot start its I/O thread: {error}")))?;
        let snapshot = Self {
            process,
            exchanges: Some(exchanges),
        };
        snapshot.exchange::<()>(&settings)?;
        Ok(snapshot)
    }

    /// Lists a Cargo target module's direct declarations in source order.
    /// An empty path queries the crate root. Each location is a declaration
    /// from the previous level in the same snapshot, in UTF-16 coordinates.
    ///
    /// Returns an error for an unsupported or unknown target, an unresolved
    /// parent declaration, or a failed worker. Reload after edits or settings changes.
    pub fn children(
        &mut self,
        target: &SourceTreeTarget,
        path: &[Location],
    ) -> Result<Vec<ModuleDeclaration>, ModuleAnalysisError> {
        self.scoped_children(target, utf16_path(path))
    }

    /// Resolves the source of an inactive declaration using the
    /// selected target's path attributes. The cfg gate can be on the
    /// declaration, in the implementation file, or on the crate root.
    /// The final path location identifies the declaration. Earlier locations
    /// identify its owning module as in [`Self::children`]. An unresolved
    /// declaration has no source or children.
    /// Returns an error if the path does not identify an inactive
    /// declaration in the selected target or if the worker fails.
    pub fn inactive_source(
        &mut self,
        target: &SourceTreeTarget,
        path: &[Location],
    ) -> Result<InactiveModuleSource, ModuleAnalysisError> {
        self.scoped_inactive(target, utf16_path(path))
    }

    pub(super) fn scoped_children(
        &self,
        target: &SourceTreeTarget,
        path: Vec<Declaration>,
    ) -> Result<Vec<ModuleDeclaration>, ModuleAnalysisError> {
        self.exchange(&Request::Children(Query::new(target, path)))
    }

    pub(super) fn scoped_inactive(
        &self,
        target: &SourceTreeTarget,
        path: Vec<Declaration>,
    ) -> Result<InactiveModuleSource, ModuleAnalysisError> {
        self.exchange(&Request::InactiveSource(Query::new(target, path)))
    }

    pub(super) fn overlays(
        &mut self,
        text: &BTreeMap<PathBuf, String>,
    ) -> Result<(), ModuleAnalysisError> {
        // A JSON string can expand a source byte into six escaped bytes.
        const CHUNK_BYTES: usize = MESSAGE_LIMIT / 8;
        for (path, source) in text {
            let mut remaining = source.as_str();
            while remaining.len() > CHUNK_BYTES {
                let end = remaining.floor_char_boundary(CHUNK_BYTES);
                let (chunk, rest) = remaining.split_at(end);
                self.exchange::<()>(&Request::OverlayChunk(path.clone(), chunk.into()))?;
                remaining = rest;
            }
            self.exchange::<()>(&Request::OverlayChunk(path.clone(), remaining.into()))?;
        }
        self.exchange(&Request::OverlaysReady)
    }

    pub(super) fn digests(
        &self,
        files: Vec<PathBuf>,
    ) -> Result<BTreeMap<PathBuf, String>, ModuleAnalysisError> {
        self.exchange(&Request::Digests(files))
    }

    pub(super) fn owners(&self, files: Vec<PathBuf>) -> Result<Owners, ModuleAnalysisError> {
        self.exchange(&Request::Owners(files))
    }

    fn exchange<T: DeserializeOwned>(
        &self,
        request: &impl Serialize,
    ) -> Result<T, ModuleAnalysisError> {
        let mut bytes = Vec::new();
        framing::write_with_limit(&mut bytes, request, MESSAGE_LIMIT)
            .map_err(|error| ModuleAnalysisError::Workspace(error.to_string()))?;
        let (reply, response) = mpsc::channel();
        self.exchanges
            .as_ref()
            .expect("the snapshot is still open")
            .try_send(Exchange {
                request: bytes,
                reply,
            })
            .map_err(|_| "It is no longer running".to_owned())
            .and_then(|()| {
                response
                    .recv_timeout(REPLY_TIMEOUT)
                    .map_err(|_| format!("No answer in {} seconds", REPLY_TIMEOUT.as_secs()))
            })
            .and_then(|result| result)
            .and_then(|data| {
                serde_json::from_slice::<Result<T, String>>(&data)
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| ModuleAnalysisError::Stopped(self.stop(error)))?
            .map_err(ModuleAnalysisError::Workspace)
    }

    /// Ends a worker that failed to answer. Returns `reason` with how the
    /// worker ended and its last error output.
    fn stop(&self, mut reason: String) -> String {
        match self.process.wait(EXIT_TIMEOUT) {
            Some(TaskOutcome::Exited(code)) => reason += &format!(" (exit status {code})"),
            Some(TaskOutcome::Signalled(signal)) => reason += &format!(" (signal {signal})"),
            Some(TaskOutcome::Cancelled) | None => {}
        }
        self.process.kill();
        for line in self.process.stderr_tail(EXIT_TIMEOUT) {
            reason.push('\n');
            reason += &line;
        }
        reason
    }
}

fn utf16_path(path: &[Location]) -> Vec<Declaration> {
    path.iter()
        .cloned()
        .map(|location| Declaration {
            location,
            utf32: false,
        })
        .collect()
}

fn respond(output: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    match framing::write_with_limit(output, value, MESSAGE_LIMIT) {
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
            framing::write_with_limit(output, &Err::<(), _>(error.to_string()), MESSAGE_LIMIT)
        }
        result => result,
    }
}

/// Serves one saved workspace snapshot on standard input and output. An
/// application calls this when started with [`MODULE_ANALYSIS_ARGUMENT`].
/// Returns on closed input or a protocol error.
pub fn run_module_analysis() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let Some(settings) = framing::read_with_limit(&mut input, MESSAGE_LIMIT)? else {
        return Ok(());
    };
    let mut snapshot = match Snapshot::load(settings) {
        Ok(snapshot) => snapshot,
        Err(error) => return respond(&mut output, &Err::<(), _>(error)),
    };
    respond(&mut output, &Ok::<_, String>(()))?;
    let mut overlays = BTreeMap::<PathBuf, String>::new();
    while let Some(request) = framing::read_with_limit(&mut input, MESSAGE_LIMIT)? {
        match request {
            Request::OverlayChunk(path, text) => {
                overlays.entry(path).or_default().push_str(&text);
                respond(&mut output, &Ok::<_, String>(()))?;
            }
            Request::OverlaysReady => {
                snapshot.overlays(std::mem::take(&mut overlays));
                respond(&mut output, &Ok::<_, String>(()))?;
            }
            _ if !overlays.is_empty() => {
                respond(
                    &mut output,
                    &Err::<(), _>("Source revision upload is incomplete"),
                )?;
            }
            Request::Children(query) => respond(&mut output, &snapshot.children(query))?,
            Request::InactiveSource(query) => {
                respond(&mut output, &snapshot.inactive_source(query))?;
            }
            Request::Digests(files) => {
                respond(&mut output, &Ok::<_, String>(snapshot.digests(files)))?
            }
            Request::Owners(files) => {
                respond(&mut output, &Ok::<_, String>(snapshot.owners(files)))?
            }
        }
    }
    Ok(())
}
