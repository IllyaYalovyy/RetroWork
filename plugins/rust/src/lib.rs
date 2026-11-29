//! Rust: a bundled module that runs rust-analyzer for the Rust sources of
//! Cargo projects, through the Language Servers module.
//!
//! Cargo resolves the nearest manifest to its workspace on a worker.
//! One rust-analyzer process serves all open Rust files in that workspace.
//!
//! Analysis follows the active build configuration at the workspace root:
//! its features, target triple and environment become
//! rust-analyzer's Cargo settings. Switching or editing that configuration
//! restarts the affected servers, which get the open documents again with
//! their unsaved text.
//!
//! Cargo build scripts and procedural macros run code from the project. This
//! module turns both off in rust-analyzer, as well as checking on save, so
//! opening a project never builds or runs its code. Analysis of code generated
//! by them is therefore incomplete.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use retrowork_cargo::{CargoSettings, workspace_root};
use retrowork_language_server::{LanguageServers, ServerSpec};
use retrowork_platform::{ActivationContext, ActivationError, Dependency, Module, ModuleManifest};
use retrowork_projects::{BuildConfiguration, ProjectWorkspace};
use semver::Version;
use serde_json::{Value, json};

/// Module id of the Rust module.
pub const MODULE_ID: &str = "retrowork.rust";

/// rust-analyzer's options for analysing with `configuration`: its Cargo
/// features, target triple and environment. Without a configuration, or
/// with unreadable Cargo settings, Cargo's defaults apply.
pub fn analysis_options(configuration: Option<&BuildConfiguration>) -> Value {
    let settings = configuration
        .and_then(|configuration| CargoSettings::of(configuration).ok())
        .unwrap_or_default();
    let features = if settings.all_features {
        json!("all")
    } else {
        json!(settings.features)
    };
    let environment = configuration.map(|configuration| configuration.environment.clone());
    json!({
        "cargo": {
            "buildScripts": { "enable": false },
            "features": features,
            "noDefaultFeatures": settings.no_default_features,
            "target": settings.target,
            "extraEnv": environment.unwrap_or_default(),
        },
        "procMacro": { "enable": false },
        "checkOnSave": false,
        "cachePriming": { "enable": false },
    })
}

/// How rust-analyzer is started and configured. `configuration_at` names
/// the build configuration in effect for a root folder.
pub fn rust_analyzer(
    configuration_at: impl Fn(&Path) -> Option<BuildConfiguration> + 'static,
) -> ServerSpec {
    ServerSpec {
        name: "rust-analyzer".into(),
        language_id: "rust".into(),
        extensions: vec!["rs".into()],
        program: "rust-analyzer".into(),
        args: Vec::new(),
        initialization_options: Rc::new(move |root| {
            analysis_options(configuration_at(root).as_ref())
        }),
        root: cargo_root,
        workspace_root: Some(workspace_root),
        start_timeout: Duration::from_secs(30),
        install_hint: "Install it with `rustup component add rust-analyzer`, \
                       then use Tools > Restart Language Servers."
            .into(),
    }
}

/// The nearest folder above `file` that has a `Cargo.toml`. Looks at file
/// metadata only.
pub fn cargo_root(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|folder| folder.join("Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

/// The Rust module. It needs the Language Servers and Projects modules.
#[derive(Default)]
pub struct RustModule;

impl Module for RustModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            MODULE_ID,
            "Rust",
            Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is semver"),
        )
        .depends_on(Dependency::literal(
            retrowork_language_server::MODULE_ID,
            "^0.1",
        ))
        .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let servers: Rc<LanguageServers> = cx.require_service()?;
        let workspace: Rc<ProjectWorkspace> = cx.require_service()?;
        let projects = Rc::downgrade(&workspace);
        servers.register(
            cx,
            rust_analyzer(move |root| projects.upgrade()?.build_configuration_for_root(root)),
        )?;
        let projects = Rc::downgrade(&workspace);
        servers.register_project_names(cx, move || {
            projects
                .upgrade()
                .map_or_else(Vec::new, |workspace| workspace.project_names())
        })?;
        let health = Rc::clone(&servers);
        workspace.register_health(cx, move |root| {
            health
                .servers()
                .into_iter()
                .filter_map(|server| {
                    if server.root != root {
                        return None;
                    }
                    let retrowork_language_server::ServerState::Failed(reason) = server.state
                    else {
                        return None;
                    };
                    Some(retrowork_projects::ProjectIssue {
                        component: format!("Language Server ({})", server.name),
                        reason,
                        action: "Restart Language Server".into(),
                        command: retrowork_platform::CommandId::literal(
                            retrowork_language_server::COMMAND_RESTART_SERVER,
                        ),
                        args: serde_json::json!({ "root": server.root, "name": server.name }),
                    })
                })
                .chain(health.workspace_failures(root).into_iter().map(|failure| {
                    let folder = failure.folder.strip_prefix(root).expect("lookup belongs to this project");
                    let label = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
                    retrowork_projects::ProjectIssue {
                        component: format!("Workspace Lookup ({}, {})", failure.name, label.display()),
                        reason: failure.reason,
                        action: "Retry Workspace Lookup".into(),
                        command: retrowork_platform::CommandId::literal(
                            retrowork_language_server::COMMAND_RESTART_SERVER,
                        ),
                        args: serde_json::json!({ "root": failure.folder, "name": failure.name, "workspaceLookup": true }),
                    }
                }))
                .collect()
        })?;
        let projects = Rc::downgrade(&workspace);
        workspace.observe_configurations(
            cx,
            Rc::new(move |cx| {
                if let Some(projects) = projects.upgrade() {
                    let roots = projects
                        .open_projects()
                        .into_iter()
                        .map(|project| project.root);
                    servers.set_workspace_projects(roots, cx);
                }
            }),
        )
    }
}
