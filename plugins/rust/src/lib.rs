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
//! module leaves both off until enabled for an open Cargo project. Optional
//! checks on save use the Cargo module's compiler diagnostics.
//!
//! **Go to Test or Tested Code** (Ctrl+Shift+T) switches between the code at the
//! caret and a test in the same source that mentions it.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod debugger;
mod macro_expansion;
mod module_files;
mod modules;
mod policy;
mod rule;
mod runnables;
mod save_checks;
mod test_code;
mod tested_code;

pub use modules::reader::{is_test_code, module_file};
pub use test_code::is_test;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use modules::ReadModules;
use policy::Policy;
use retrowork_cargo::{CargoSettings, Toolchain, locate_workspace, workspace_root};
use retrowork_editor::{ClosingPair, SourceLanguage, SourceLanguages};
use retrowork_host::{
    files::Files,
    place::Place,
    task::ProcessSpec,
    work::{Cancellation, Works},
};
use retrowork_language_server::{
    LanguageServers, MAX_RESULTS, ResolvedWorkspace, ServerRoots, ServerSpec, share_roots,
};
use retrowork_platform::{
    ActivationContext, ActivationError, Dependency, Module, ModuleManifest, SettingDefinition,
};
use retrowork_projects::{BuildConfiguration, Language, ProjectWorkspace, share_language};
use save_checks::{CheckProject, SaveChecks};
use semver::Version;
use serde_json::{Value, json};

/// Module id of the Rust module.
pub const MODULE_ID: &str = "retrowork.rust";

const LANGUAGE: &str = "rust";
const ANALYZER: &str = "rust-analyzer";
const ANALYZER_ROOTS: ServerRoots = ServerRoots {
    folder: cargo_root,
    workspace: Some(resolve_analyzer),
};
const KNOWN: Language = Language {
    tested_code: tested_code::tested_code,
    test_files: modules::reader::test_files,
    rule: rule::from_example,
    test_place: test_code::test_place,
    module_parts: module_files::parts,
};
const EXTENSIONS: &[&str] = &["rs"];
const CLOSING_PAIRS: &[ClosingPair] = &[
    pair("(", ")"),
    pair("[", "]"),
    pair("{", "}"),
    pair("\"", "\""),
];

/// Rust pairs delimiters in code. A single quote can begin a lifetime or a label.
const fn pair(open: &'static str, close: &'static str) -> ClosingPair {
    ClosingPair {
        open,
        close,
        code_only: true,
    }
}

/// rust-analyzer's options for analysing with `configuration`: its Cargo
/// features, target triple and environment. Without a configuration, or
/// with unreadable Cargo settings, Cargo's defaults apply.
pub fn analysis_options(configuration: Option<&BuildConfiguration>) -> Value {
    options(configuration, Policy::default(), true, true)
}

fn options(
    configuration: Option<&BuildConfiguration>,
    policy: Policy,
    prime_caches: bool,
    fill_arguments: bool,
) -> Value {
    let settings = configuration
        .and_then(|configuration| CargoSettings::of(configuration).ok())
        .unwrap_or_default();
    let features = if settings.all_features {
        json!("all")
    } else {
        json!(settings.features)
    };
    let environment = configuration.map(|configuration| configuration.environment.clone());
    // Each use of a macro would tell again that macros are off.
    let unwanted_notes: &[&str] = if policy.proc_macros {
        &[]
    } else {
        &["proc-macro-disabled"]
    };
    json!({
        "cargo": {
            "buildScripts": { "enable": policy.build_scripts },
            "targetDir": policy.build_scripts.then_some(true),
            "features": features,
            "noDefaultFeatures": settings.no_default_features,
            "target": settings.target,
            "extraEnv": environment.unwrap_or_default(),
        },
        "procMacro": { "enable": policy.proc_macros },
        "diagnostics": { "disabled": unwanted_notes },
        "rustfmt": { "rangeFormatting": { "enable": true } },
        "files": { "watcher": "server" },
        // Go to Symbol finds functions, too.
        "workspace": { "symbol": { "search": { "kind": "all_symbols", "limit": MAX_RESULTS } } },
        "checkOnSave": false,
        // The fields that a struct lacks get usual values where there are any.
        "assist": { "expressionFillDefault": "default" },
        "completion": {
            "callable": {
                "snippets": if fill_arguments { "fill_arguments" } else { "add_parentheses" },
            },
            // It would be doubled by the one that is typed by habit.
            "addSemicolonToUnit": false,
        },
        // What the Types pane puts into the lines of a function.
        "inlayHints": {
            "maxLength": 150,
            "parameterHints": { "enable": false },
            "closingBraceHints": { "enable": false },
            "closureCaptureHints": { "enable": true },
            "closureReturnTypeHints": { "enable": "with_block" },
            "lifetimeElisionHints": { "enable": "skip_trivial", "useParameterNames": true },
        },
        "cachePriming": { "enable": prime_caches },
    })
}

/// How rust-analyzer is started and configured. `configuration_at` names
/// the build configuration in effect for a root folder.
pub fn rust_analyzer(
    configuration_at: impl Fn(&Path) -> Option<BuildConfiguration> + 'static,
) -> ServerSpec {
    server(move |root| analysis_options(configuration_at(root).as_ref()))
}

fn server(options_at: impl Fn(&Path) -> Value + 'static) -> ServerSpec {
    ServerSpec {
        name: ANALYZER.into(),
        language_id: LANGUAGE.into(),
        extensions: EXTENSIONS
            .iter()
            .map(|extension| (*extension).into())
            .collect(),
        program: ANALYZER.into(),
        args: Vec::new(),
        process: None,
        initialization_options: Rc::new(move |root, process| {
            let mut value = options_at(root);
            if let Some(process) = process {
                let cargo = &mut value["cargo"];
                // An explicit source path bypasses the installer even if the
                // directory disappears after the toolchain probe.
                if let Some(sources) = process.env.get("RUST_SRC_PATH") {
                    cargo["sysrootSrc"] = json!(sources);
                } else {
                    cargo["sysroot"] = Value::Null;
                }
                if let Some(environment) = cargo["extraEnv"].as_object_mut() {
                    environment.retain(|key, _| !workspace_tool_variable(key));
                    // Keep Cargo's real cache and config out of the analyzer's
                    // proxy lookup, but available to the commands it runs.
                    environment
                        .entry("CARGO_HOME")
                        .or_insert_with(|| json!(process.env.get("CARGO_HOME")));
                }
            }
            value
        }),
        roots: ANALYZER_ROOTS,
        workspace_command: None,
        reload_request: Some("rust-analyzer/reloadWorkspace"),
        start_timeout: Duration::from_secs(30),
        first_answer_timeout: Duration::from_secs(60),
        install_hint: "Install it with `rustup component add rust-analyzer`, \
                       then use Tools > Restart Language Servers."
            .into(),
    }
}

fn workspace_tool_variable(key: &str) -> bool {
    matches!(
        key,
        "PATH"
            | "RUSTUP_TOOLCHAIN"
            | "RUSTUP_TOOLCHAIN_SOURCE"
            | "RUSTUP_HOME"
            | "RUSTUP_AUTO_INSTALL"
            | "RUST_SRC_PATH"
            | "CARGO"
            | "RUSTC"
            | "RUSTFMT"
            | "RUSTDOC"
    )
}

fn resolve_analyzer(
    place: &Place,
    folder: &Path,
    command: Option<ProcessSpec>,
    cancellation: &Cancellation,
) -> Result<ResolvedWorkspace, String> {
    let root = match command {
        Some(command) => locate_workspace(place, command, cancellation)?,
        None => workspace_root(place, folder, cancellation)?,
    };
    let process = Toolchain::probe(place, &root, cancellation).analyzer(&root);
    Ok(ResolvedWorkspace {
        root,
        process: Some(process),
    })
}

/// The nearest folder above `file` that has a `Cargo.toml`. Looks at file
/// metadata only.
pub fn cargo_root(files: &Files, file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|folder| files.is_file(&folder.join("Cargo.toml")))
        .map(Path::to_path_buf)
}

/// The Rust module. It needs the Language Servers, Projects and Cargo modules.
pub struct RustModule;

impl Module for RustModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Rust", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(
                retrowork_language_server::MODULE_ID,
                "^0.1",
            ))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_cargo::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        for extension in EXTENSIONS {
            share_language(works, extension, KNOWN);
        }
        share_roots(works, ANALYZER, ANALYZER_ROOTS);
        works.add::<ReadModules>().add::<CheckProject>();
        debugger::add_to(works);
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<SourceLanguages>()?.register(
            cx,
            SourceLanguage {
                name: LANGUAGE,
                extensions: EXTENSIONS,
                line_comment: Some("//"),
                closing_pairs: CLOSING_PAIRS,
                match_brackets: true,
                ..SourceLanguage::default()
            },
        )?;
        let servers: Rc<LanguageServers> = cx.require_service()?;
        let workspace: Rc<ProjectWorkspace> = cx.require_service()?;
        policy::contribute(cx, &workspace)?;
        debugger::contribute(cx, &workspace)?;
        runnables::contribute(cx, &servers, &workspace)?;
        let checks = Rc::new(SaveChecks::new(Rc::clone(&workspace), cx.host()));
        cx.provide(Rc::clone(&checks))?;
        let projects = Rc::downgrade(&workspace);
        let prime_caches = cx.setting(
            SettingDefinition::new(
                "rust.prime-analysis-caches",
                true,
                "Index the project and its dependencies as soon as rust-analyzer starts, so that \
                 the first completion or search does not have to wait for that.",
            )
            .user_only(),
        )?;
        let fill_arguments = cx.setting(
            SettingDefinition::new(
                "rust.fill-arguments",
                true,
                "Put the names of the parameters into the call of a completed function, so that \
                 Tab goes from one to the next. Without them a call only gets its parentheses.",
            )
            .user_only(),
        )?;
        let mut analyzer = server(move |root| {
            let Some(projects) = projects.upgrade() else {
                return analysis_options(None);
            };
            options(
                projects.build_configuration_for_root(root).as_ref(),
                Policy::at(&projects, root),
                prime_caches.get(),
                fill_arguments.get(),
            )
        });
        let projects = Rc::downgrade(&workspace);
        analyzer.process = Some(Rc::new(move |root| {
            let projects = projects.upgrade()?;
            let toolchain = projects
                .with_project_facts(root, Toolchain::from_facts)
                .flatten()?;
            let launch = toolchain.analyzer(root).map(|mut spec| {
                if let Some(path) = projects
                    .build_configuration_for_root(root)
                    .and_then(|configuration| configuration.environment.get("PATH").cloned())
                {
                    spec.env.insert("PATH".into(), path);
                }
                spec
            });
            Some(launch.inspect(|spec| {
                projects.record_tool_command(root, ANALYZER, &toolchain.summary(), spec);
            }))
        }));
        let projects = Rc::downgrade(&workspace);
        analyzer.workspace_command = Some(Rc::new(move |folder| {
            let projects = projects.upgrade()?;
            let project = projects.project_for_package("cargo", folder)?;
            let toolchain = projects
                .with_project_facts(&project.root, Toolchain::from_facts)
                .flatten()?;
            Some(toolchain.pin(ProcessSpec::new("cargo", folder)))
        }));
        servers.register(cx, analyzer)?;
        let assist = cx.require_service()?;
        workspace.register_references(cx, Rc::new(module_files::ModuleFiles(assist)))?;
        macro_expansion::contribute(cx, &servers, &workspace)?;
        modules::contribute(cx, &workspace, &servers)?;
        test_code::contribute(cx)?;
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
                    let reason = match server.state {
                        retrowork_language_server::ServerState::Failed(reason) => reason,
                        _ => server.warning?,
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
        let saves = Rc::downgrade(&checks);
        workspace.observe_cargo_saves(
            cx,
            Rc::new(move |project, revision, cx| {
                if let Some(checks) = saves.upgrade() {
                    checks.saved_sources_resolved(project, revision, cx.shell);
                }
            }),
        )?;
        let checks = Rc::downgrade(&checks);
        let analysis = Rc::clone(&servers);
        workspace.observe_refresh(
            cx,
            Rc::new(move |root, members, _| analysis.refresh_workspace(root, members)),
        )?;
        workspace.observe_configurations(
            cx,
            Rc::new(move |cx| {
                if let Some(checks) = checks.upgrade() {
                    checks.configurations_changed(cx);
                }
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
