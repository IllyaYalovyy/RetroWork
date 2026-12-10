//! Source module queries against a snapshot of rust-analyzer's Cargo model.

use std::{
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
    task::{Cancellation, Process, ProcessSpec},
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
    /// Source destination in UTF-16 coordinates, when resolved.
    pub definition: Option<Location>,
}

/// The source of an inactive external declaration and its direct declarations.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InactiveModuleSource {
    /// The inactive declaration and its resolved source, if any.
    pub declaration: ModuleDeclaration,
    /// Direct declarations in the resolved file, all inactive through the parent.
    pub children: Vec<ModuleDeclaration>,
}

const MESSAGE_LIMIT: usize = 16 * 1024 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Serialize, Deserialize)]
struct Query {
    unit: String,
    target: String,
    source: PathBuf,
    declarations: Vec<Location>,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Children(Query),
    InactiveSource(Query),
}

impl Query {
    fn new(target: &SourceTreeTarget, path: &[Location]) -> Self {
        Self {
            unit: target.unit.clone(),
            target: target.target.clone(),
            source: target.source.clone(),
            declarations: path.to_vec(),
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
    /// Starts the installed `retrowork-module-analysis` worker at `worker`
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
    ) -> Result<Self, String> {
        let root = root
            .canonicalize()
            .map_err(|error| format!("Cannot open {}: {error}", root.display()))?;
        let worker = worker
            .canonicalize()
            .map_err(|error| format!("Cannot open {}: {error}", worker.display()))?;
        let program = worker
            .to_str()
            .ok_or("Module analysis executable path is not UTF-8")?;
        let settings = configuration
            .map(CargoSettings::of)
            .transpose()?
            .unwrap_or_default();
        let toolchain = Toolchain::probe(&root, &Cancellation::default());
        let cargo = toolchain.analysis_command(ProcessSpec::new("cargo", &root))?;
        let mut spec = ProcessSpec::new(program, root);
        spec.env_remove = cargo.env_remove;
        // The loader reads CARGO and RUSTC from its own process environment.
        spec.env = cargo.env;
        let (process, mut input, output) = Process::start(&spec)?;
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
                        .and_then(|data| {
                            data.ok_or_else(|| "Module analysis worker closed its output".into())
                        });
                    let failed = response.is_err();
                    if reply.send(response).is_err() || failed {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Cannot start module analysis I/O: {error}"))?;
        let snapshot = Self {
            process,
            exchanges: Some(exchanges),
        };
        snapshot.exchange::<()>(&settings)?;
        Ok(snapshot)
    }

    /// Lists a library or binary module's direct declarations in source order.
    /// An empty path queries the crate root. Each location is a declaration
    /// from the previous level in the same snapshot, in UTF-16 coordinates.
    ///
    /// Returns an error for an unsupported or unknown target, an unresolved
    /// parent declaration, or a failed worker. Reload after edits or settings changes.
    pub fn children(
        &mut self,
        target: &SourceTreeTarget,
        path: &[Location],
    ) -> Result<Vec<ModuleDeclaration>, String> {
        self.exchange(&Request::Children(Query::new(target, path)))
    }

    /// Resolves the source of an inactive external declaration using the
    /// selected target's path attributes. The cfg gate can be on the
    /// declaration, in the implementation file, or on the crate root.
    /// The final path location identifies the declaration. Earlier locations
    /// identify its owning module as in [`Self::children`]. An unresolved
    /// declaration has no source or children.
    /// Returns an error if the path does not identify an inactive external
    /// declaration in the selected target or if the worker fails.
    pub fn inactive_source(
        &mut self,
        target: &SourceTreeTarget,
        path: &[Location],
    ) -> Result<InactiveModuleSource, String> {
        self.exchange(&Request::InactiveSource(Query::new(target, path)))
    }

    fn exchange<T: DeserializeOwned>(&self, request: &impl Serialize) -> Result<T, String> {
        let mut bytes = Vec::new();
        framing::write_with_limit(&mut bytes, request, MESSAGE_LIMIT)
            .map_err(|error| error.to_string())?;
        let (reply, response) = mpsc::channel();
        let result = self
            .exchanges
            .as_ref()
            .expect("the snapshot is still open")
            .try_send(Exchange {
                request: bytes,
                reply,
            })
            .map_err(|_| "Module analysis worker is unavailable".to_owned())
            .and_then(|()| {
                response
                    .recv_timeout(REPLY_TIMEOUT)
                    .map_err(|error| error.to_string())
            })
            .and_then(|result| result)
            .and_then(|data| {
                serde_json::from_slice::<Result<T, String>>(&data)
                    .map_err(|error| error.to_string())
            });
        match result {
            Ok(result) => result,
            Err(error) => {
                self.process.kill();
                Err(format!("Module analysis worker failed: {error}"))
            }
        }
    }
}

fn respond(output: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    match framing::write_with_limit(output, value, MESSAGE_LIMIT) {
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
            framing::write_with_limit(output, &Err::<(), _>(error.to_string()), MESSAGE_LIMIT)
        }
        result => result,
    }
}

/// Serves one saved workspace snapshot on standard input and output.
/// Returns on closed input or a protocol error.
#[doc(hidden)]
pub fn run_module_analysis() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let Some(settings) = framing::read_with_limit(&mut input, MESSAGE_LIMIT)? else {
        return Ok(());
    };
    let snapshot = match Snapshot::load(settings) {
        Ok(snapshot) => snapshot,
        Err(error) => return respond(&mut output, &Err::<(), _>(error)),
    };
    respond(&mut output, &Ok::<_, String>(()))?;
    while let Some(request) = framing::read_with_limit(&mut input, MESSAGE_LIMIT)? {
        match request {
            Request::Children(query) => respond(&mut output, &snapshot.children(query))?,
            Request::InactiveSource(query) => {
                respond(&mut output, &snapshot.inactive_source(query))?;
            }
        }
    }
    Ok(())
}
