//! Module identity, manifests and the activation contract.
//!
//! Three kinds of module share one manifest and one dependency model but have
//! deliberately different trust and capability levels:
//!
//! | Kind | Code | Runs | Distribution today |
//! |---|---|---|---|
//! | [`ModuleKind::Bundled`] | trusted Rust, compiled into the application | in-process | built with the application; third parties need a custom build |
//! | [`ModuleKind::Declarative`] | none, a `package.toml` with data | host interprets it | a directory dropped into a packages folder |
//! | [`ModuleKind::Process`] | any executable | separate OS process, JSON lines over stdio | a directory plus an executable; protocol is experimental |
//!
//! Bundled crates are *not* installable community plugins and this crate does
//! not pretend otherwise.

use std::{
    cell::{Cell, RefCell},
    fmt,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use retrowork_host::work::Works;
use semver::{Version, VersionReq};
use serde::Serialize;
use serde_json::Value;

use crate::{activation::ActivationContext, guard::Guard, id::ModuleId};

/// Version of the contract in this crate that packages declare compatibility with.
///
/// Pre-1.0: a minor bump may break packages, so manifests should require `^0.1`.
pub const PLATFORM_API_VERSION: Version = Version::new(0, 1, 0);

/// How a module is delivered and how far it is trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModuleKind {
    /// Trusted Rust code linked into the application.
    Bundled,
    /// A data-only package. Contains no executable code.
    Declarative,
    /// Code in a separate process speaking the plugin protocol.
    Process,
}

impl fmt::Display for ModuleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ModuleKind::Bundled => "bundled",
            ModuleKind::Declarative => "declarative",
            ModuleKind::Process => "process",
        })
    }
}

/// A module this one needs, and which of its versions are acceptable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    /// The module needed.
    pub id: ModuleId,
    /// Versions of it that are acceptable.
    pub version: VersionReq,
}

impl Dependency {
    /// A dependency written in source code.
    ///
    /// # Panics
    /// Panics on an invalid id or version requirement literal.
    #[track_caller]
    pub fn literal(id: &'static str, version: &'static str) -> Self {
        Self {
            id: ModuleId::literal(id),
            version: VersionReq::parse(version)
                .unwrap_or_else(|error| panic!("invalid version requirement `{version}`: {error}")),
        }
    }
}

/// Data contributed to an extension point defined by another module.
///
/// Extensions are declared in the manifest, so the host collects them from all
/// accepted modules *before* any module is activated. The module that owns the
/// point reads them during activation and is responsible for validating `data`.
#[derive(Clone, Debug, PartialEq)]
pub struct Extension {
    /// Name of the extension point, e.g. `logs.sources`.
    pub point: String,
    /// Directory relative paths in `data` are resolved against, when the
    /// contributor is a package on disk.
    pub base_dir: Option<PathBuf>,
    /// The contribution, in the form the owning module expects.
    pub data: Value,
}

/// Everything the platform needs to know about a module before activating it.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleManifest {
    /// Unique id of the module.
    pub id: ModuleId,
    /// Name shown to users.
    pub name: String,
    /// Version of what the module offers to the modules and packages that
    /// depend on it. It changes with that, and not with the application's own
    /// version: a new minor version before 1.0 turns installed packages away.
    pub version: Version,
    /// Whether the module is built in or a separate process.
    pub kind: ModuleKind,
    /// Requirement on [`PLATFORM_API_VERSION`].
    pub requires_api: VersionReq,
    /// Modules that must be active first.
    pub dependencies: Vec<Dependency>,
    /// Contributions to extension points of other modules.
    pub extensions: Vec<Extension>,
}

impl ModuleManifest {
    /// Manifest of a bundled module built together with this platform version.
    ///
    /// # Panics
    /// Panics on an invalid id literal.
    #[track_caller]
    pub fn bundled(id: &'static str, name: &str, version: Version) -> Self {
        Self {
            id: ModuleId::literal(id),
            name: name.to_owned(),
            version,
            kind: ModuleKind::Bundled,
            requires_api: VersionReq::parse(&format!("={PLATFORM_API_VERSION}"))
                .expect("exact requirement on a valid version parses"),
            dependencies: Vec::new(),
            extensions: Vec::new(),
        }
    }

    /// Adds `dependency` to the manifest.
    pub fn depends_on(mut self, dependency: Dependency) -> Self {
        self.dependencies.push(dependency);
        self
    }
}

/// A unit of functionality that contributes through [`ActivationContext`].
pub trait Module {
    /// Identity, version, dependencies and extensions. Called once, before
    /// any module is activated, and must not depend on other modules.
    fn manifest(&self) -> ModuleManifest;

    /// Adds the works that this module starts, and what they share. Called once,
    /// before any module is activated.
    fn works(&self, works: &mut Works) {
        let _ = works;
    }

    /// Registers this module's contributions.
    ///
    /// Activation is transactional: when this returns an error nothing the
    /// module registered becomes visible, and modules depending on it are
    /// rejected.
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError>;
}

/// A module's own reason for failing to activate.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ActivationError(pub String);

impl ActivationError {
    /// An activation failure described by `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Why a module is not part of the running application.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RejectReason {
    #[error("another module with id `{0}` was registered first")]
    /// Another module registered the same id first; carries the id.
    DuplicateId(ModuleId),
    #[error("requires platform API {required}, this is {actual}")]
    /// The module needs a different platform API version than this one.
    IncompatibleApi {
        /// The version range the module asked for.
        required: VersionReq,
        /// The version the platform has.
        actual: Version,
    },
    #[error("depends on `{0}`, which is not present")]
    /// A required module is not registered; carries its id.
    MissingDependency(ModuleId),
    #[error("depends on `{id}` {required}, but version {found} is present")]
    /// A required module is registered at an unacceptable version.
    DependencyVersionMismatch {
        /// The required module.
        id: ModuleId,
        /// The version range required.
        required: VersionReq,
        /// The version found.
        found: Version,
    },
    #[error("depends on `{0}`, which was rejected or failed")]
    /// A required module was rejected or failed; carries its id.
    DependencyUnavailable(ModuleId),
    #[error("dependency cycle: {}", format_cycle(.0))]
    /// The modules form a dependency loop; carries the ids along the loop.
    DependencyCycle(Vec<ModuleId>),
    #[error("activation failed: {0}")]
    /// The module's activation returned an error; carries its message.
    ActivationFailed(String),
}

fn format_cycle(cycle: &[ModuleId]) -> String {
    cycle
        .iter()
        .map(ModuleId::as_str)
        .collect::<Vec<_>>()
        .join(" -> ")
}

/// Whether a module is running, and if not, why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleState {
    /// The module activated and runs.
    Active,
    /// The module does not run, for this reason.
    Rejected(RejectReason),
    /// The module panicked while it ran, with this message. Nothing new is asked of it.
    Failed(String),
}

/// What happened to one registered module. Rejected modules stay listed so the
/// user can see why a feature is missing.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleReport {
    /// What the module declared.
    pub manifest: ModuleManifest,
    /// Whether it runs.
    pub state: ModuleState,
}

impl ModuleReport {
    /// Whether the module activated successfully and has not failed since.
    pub fn is_active(&self) -> bool {
        self.state == ModuleState::Active
    }
}

/// Service listing every registered module and what became of it.
pub struct ModuleDirectory {
    reports: RefCell<Rc<Vec<ModuleReport>>>,
    guard: Arc<Guard>,
    /// How many failed modules the reports have.
    failed: Cell<usize>,
}

impl ModuleDirectory {
    /// Lists `reports`, and as failed the ones that fail under `guard`.
    pub(crate) fn new(guard: Arc<Guard>) -> Self {
        Self {
            reports: RefCell::default(),
            guard,
            failed: Cell::default(),
        }
    }

    /// All modules in registration order, rejected ones included.
    pub fn reports(&self) -> Rc<Vec<ModuleReport>> {
        let mut reports = self.reports.borrow_mut();
        let failed = self.guard.failed();
        if self.failed.replace(failed.len()) != failed.len() {
            for report in Rc::make_mut(&mut reports) {
                if let Some(failure) = failed.get(&report.manifest.id)
                    && report.is_active()
                {
                    report.state = ModuleState::Failed(failure.reason.clone());
                }
            }
        }
        Rc::clone(&reports)
    }

    pub(crate) fn set(&self, reports: Vec<ModuleReport>) {
        self.reports.replace(Rc::new(reports));
        self.failed.set(0);
    }
}
