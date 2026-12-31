//! The Rust module with the real rust-analyzer: start-up for a Cargo package,
//! analysis of unsaved text, diagnostics, navigation between packages,
//! restart and shutdown.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use lsp_types::request::{Completion, Request as _};
use retrowork_cargo::{CargoModule, CargoProvider};
use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_host::{
    errands::Errands,
    files::{Access, Files, Guarded, Memory},
    task::{Captured, ProcessSpec},
    work::Works,
};
use retrowork_language_server::{
    COMMAND_CODE_ACTIONS, COMMAND_COMPLETE, COMMAND_DEFINITION, COMMAND_DOCUMENTATION,
    COMMAND_REFERENCES, COMMAND_RENAME, COMMAND_RESTART, COMMAND_SIGNATURE, COMMAND_SYMBOLS,
    COMMAND_TYPES, COMMAND_UNDO_EDIT, LanguageServerModule, LanguageServers, RequestError,
    ServerState, VIEW_ASSIST, VIEW_DOCUMENTATION, VIEW_LOCATIONS, VIEW_TYPES,
};
use retrowork_platform::workspace_edit::PreviewDecision;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, CommandId, DocumentId, DocumentKind,
    FieldInput, GutterShape, Module, ModuleManifest, PathRequest, Platform, RowKind, Severity,
    SourceChoiceEvent, TextPoint, Tone, ViewContent, ViewEvent, ViewId, ViewTarget,
    document_session::{DocumentSession, PendingSave, SourceEvent},
    here, nodes_to,
};
use retrowork_projects::{
    ActionDefinition, ActionId, COMMAND_CLOSE, COMMAND_OPEN, OutputReader, Project,
    ProjectProvider, ProjectRegistry, ProjectWorkspace, Request, Scope, TEST_MARK, Tools,
    share_provider,
};
use retrowork_rust::{RustModule, cargo_root, rust_analyzer};
use serde_json::{Value, json};

/// A Cargo package with one library source.
fn package() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("Cargo.toml"),
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir(directory.path().join("src")).unwrap();
    fs::write(
        directory.path().join("src/lib.rs"),
        "pub fn existing() {}\n",
    )
    .unwrap();
    directory
}

#[test]
fn rust_files_are_analysed_with_their_nearest_cargo_package() {
    let files: Files = Arc::new(Memory::new());
    for folder in ["/app", "/app/member"].map(Path::new) {
        files.create_dir_all(folder).unwrap();
        files.write(&folder.join("Cargo.toml"), b"").unwrap();
    }
    let package = |file| cargo_root(&files, Path::new(file));
    assert_eq!(package("/app/src/lib.rs"), Some("/app".into()));
    let member = "/app/member/src/main.rs";
    assert_eq!(package(member), Some("/app/member".into()));
    assert_eq!(package("/other/main.rs"), None);
}

#[test]
fn rust_analyzer_never_runs_project_code() {
    let spec = rust_analyzer(|_| None);
    assert_eq!(
        (
            spec.name.as_str(),
            spec.languages.as_slice(),
            spec.program.as_str()
        ),
        ("rust-analyzer", &["rust".to_owned()][..], "rust-analyzer")
    );
    let options = (spec.initialization_options)(Path::new("/work"), None);
    assert_eq!(options["cargo"]["buildScripts"]["enable"], false);
    assert_eq!(options["procMacro"]["enable"], false);
    assert_eq!(
        options["diagnostics"]["disabled"],
        json!(["proc-macro-disabled"])
    );
    assert_eq!(options["checkOnSave"], false);
    assert!(
        spec.install_hint
            .contains("rustup component add rust-analyzer")
    );
}

/// Shares the program that ends all that a debugger has started, as the application does.
struct ErrandsModule;

impl Module for ErrandsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.errands", "Errands", semver::Version::new(1, 0, 0))
    }

    fn works(&self, works: &mut Works) {
        let program = env!("CARGO_BIN_EXE_retrowork-rust-errands");
        works.share(Errands(program.into()));
    }

    fn activate(&self, _: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        Ok(())
    }
}

fn platform_builder() -> retrowork_platform::PlatformBuilder {
    Platform::builder()
        .module(ErrandsModule)
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .module(LanguageServerModule)
        .module(RustModule)
}

fn platform() -> Platform {
    platform_builder().build()
}

/// Starts with what is in the folder `state` from the last time.
fn platform_with_state(state: &Path) -> Platform {
    let projects =
        retrowork_projects::ProjectsModule::with_local_state(Some(state.join("projects")));
    Platform::builder()
        .module(EditorModule)
        .module(projects)
        .module(CargoModule)
        .module(LanguageServerModule)
        .module(RustModule)
        .state_file(state.join("state.json"))
        .build()
}

fn quit(platform: Platform) {
    let ending = platform.begin_shutdown().unwrap();
    ending.shutdown(Duration::from_secs(20)).unwrap();
}

/// Writes a save, as its work does, and tells the window.
fn finish_save(platform: &mut Platform, save: PendingSave, path: PathBuf) {
    let saved = save.request().write(here().files());
    let succeeded = saved.is_ok();
    save.finish(saved);
    (platform.shell_mut()).document_save_finished(path, succeeded);
    platform.flush_requests().unwrap();
}

fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition(platform) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting until {what}; the status is `{}`",
            platform.shell().status()
        );
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
}

fn state(platform: &Platform) -> Option<ServerState> {
    let servers = platform.services().get::<LanguageServers>().unwrap();
    servers.servers().first().map(|server| server.state.clone())
}

/// Waits until rust-analyzer is ready; fails at once with its reason if it
/// cannot start.
fn ready(platform: &mut Platform) {
    settle(platform, "rust-analyzer is ready", |platform| {
        match state(platform) {
            Some(ServerState::Failed(reason)) => panic!("rust-analyzer failed: {reason}"),
            state => state == Some(ServerState::Ready),
        }
    });
}

/// The names of the symbols rust-analyzer finds in the current document.
fn symbols(platform: &mut Platform, id: DocumentId) -> Vec<String> {
    symbols_during_workspace_reload(platform, id, &[])
}

/// Resends a request interrupted by a workspace refresh after the expected
/// servers reopen their documents. Cargo can rewrite the lockfile after a
/// manifest edit, causing a second refresh after the first server is ready.
fn symbols_during_workspace_reload(
    platform: &mut Platform,
    id: DocumentId,
    roots: &[(&Path, usize)],
) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let answer: Rc<RefCell<Option<Result<Value, RequestError>>>> = Rc::default();
        let slot = Rc::clone(&answer);
        let servers = platform.services().get::<LanguageServers>().unwrap();
        let sent = servers.request(
            platform.shell(),
            id,
            "textDocument/documentSymbol",
            |document| json!({ "textDocument": document }),
            move |result, _| *slot.borrow_mut() = Some(result),
        );
        match sent {
            Ok(_) => settle(platform, "the symbols", |_| answer.borrow().is_some()),
            Err(RequestError::Loading(_)) if Instant::now() < deadline => {
                platform.wait(Duration::from_millis(20));
                platform.pump();
                continue;
            }
            Err(refused) => panic!("request refused: {refused:?}"),
        }
        let result = answer.borrow_mut().take().unwrap();
        match result {
            Ok(Value::Array(symbols)) => {
                return (symbols.iter())
                    .map(|symbol| symbol["name"].as_str().unwrap().to_owned())
                    .collect();
            }
            Ok(Value::Null) | Err(RequestError::Outdated) if Instant::now() < deadline => {
                platform.wait(Duration::from_millis(20));
                platform.pump();
            }
            Err(RequestError::Stopped(reason))
                if Instant::now() < deadline
                    && roots.iter().any(|(root, _)| {
                        reason == format!("rust-analyzer for {} workspace changed", root.display())
                    }) =>
            {
                ready_roots(platform, roots);
            }
            other => panic!("unexpected answer: {other:?}"),
        }
    }
}

/// Processes whose working directory is `folder`.
fn processes_in(folder: &Path) -> Vec<PathBuf> {
    processes()
        .filter(|process| fs::read_link(process.join("cwd")).is_ok_and(|cwd| cwd == folder))
        .collect()
}

fn processes() -> impl Iterator<Item = PathBuf> {
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().parse::<u32>().is_ok())
        .map(|entry| entry.path())
}

#[test]
fn discovery_reports_missing_tools_and_restart_rechecks_standalone_analyzer() {
    const TEST: &str = "discovery_reports_missing_tools_and_restart_rechecks_standalone_analyzer";
    if std::env::var_os("RUSTUP_TOOLCHAIN").is_some() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env_remove("RUSTUP_TOOLCHAIN")
            .env_remove("RUSTUP_TOOLCHAIN_SOURCE")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    let fixture = package();
    let root = fixture.path().canonicalize().unwrap();
    let toolchain = root.join("toolchain");
    let bin = toolchain.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let output = std::process::Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    let sysroot = Path::new(output.trim());
    std::os::unix::fs::symlink(sysroot.join("bin/rustc"), bin.join("rustc")).unwrap();
    std::os::unix::fs::symlink(sysroot.join("lib"), toolchain.join("lib")).unwrap();
    fs::write(
        root.join("rust-toolchain.toml"),
        format!("[toolchain]\npath = {}\n", json!(toolchain)),
    )
    .unwrap();

    retrowork_projects::config::ProjectConfig::new("Missing tools".into(), "cargo".into(), vec![])
        .create(here().files(), &root)
        .unwrap();
    let mut platform = platform();
    let health = ViewId::literal(retrowork_projects::VIEW_HEALTH);
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({"directory": root})),
        )
        .unwrap();
    settle(
        &mut platform,
        "all missing tools on the failed project",
        |platform| {
            let Some(ViewContent::Tree(tree)) = platform.view_content(&health) else {
                return false;
            };
            [
                "Rust toolchain:",
                "rustc ",
                "cargo is missing",
                "rust-analyzer is missing",
                "rustfmt is missing",
                "clippy is missing",
                "Retry Discovery",
            ]
            .into_iter()
            .all(|text| tree.roots.iter().any(|row| row.label.contains(text)))
        },
    );

    std::os::unix::fs::symlink(sysroot.join("bin/cargo"), bin.join("cargo")).unwrap();
    let manifest = root.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, "[invalid").unwrap();
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({"directory": root})),
        )
        .unwrap();
    settle(
        &mut platform,
        "manifest error alongside missing tools",
        |platform| {
            let Some(ViewContent::Tree(tree)) = platform.view_content(&health) else {
                return false;
            };
            [
                "unclosed table",
                "Rust toolchain:",
                "rust-analyzer is missing",
                "Retry Discovery",
            ]
            .into_iter()
            .all(|text| tree.roots.iter().any(|row| row.label.contains(text)))
        },
    );
    fs::write(&manifest, original).unwrap();
    let id = open(&mut platform, &root.join("src/lib.rs"));
    settle(
        &mut platform,
        "standalone analyzer is missing",
        |platform| matches!(state(platform), Some(ServerState::Failed(reason)) if reason.contains("rust-analyzer is missing")),
    );
    std::os::unix::fs::symlink(sysroot.join("bin/rust-analyzer"), bin.join("rust-analyzer"))
        .unwrap();
    platform
        .execute(&CommandId::literal(COMMAND_RESTART), None)
        .unwrap();
    ready(&mut platform);
    assert_eq!(symbols(&mut platform, id), ["existing"]);
    assert_eq!(platform.shell().active_document().unwrap().id, id);
}

/// Linux's process-group field follows the state and parent PID in /proc.
fn in_process_group(process: &Path, group: &str) -> bool {
    fs::read_to_string(process.join("stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, fields)| fields.split_whitespace().nth(2) == Some(group))
    })
}

/// Finds server process-group leaders independently of the Language Servers view.
fn rust_analyzers_in(folder: &Path) -> Vec<PathBuf> {
    processes_in(folder)
        .into_iter()
        .filter(|process| {
            // A child can still expose the analyzer's executable before it execs Cargo or rustc.
            // Each server launch starts its own group, which those children inherit.
            process
                .file_name()
                .and_then(|pid| pid.to_str())
                .is_some_and(|pid| in_process_group(process, pid))
                && fs::read_link(process.join("exe"))
                    .is_ok_and(|exe| exe.ends_with("rust-analyzer"))
        })
        .collect()
}

#[test]
fn rust_analyzer_follows_unsaved_edits_across_a_restart_and_exits_at_shutdown() {
    let package = package();
    let root = fs::canonicalize(package.path()).unwrap();
    let mut platform = platform();
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        root.join("src/lib.rs").to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    ready(&mut platform);
    assert_eq!(symbols(&mut platform, id), ["existing"]);

    let edited = "pub fn existing() {}\npub fn added_by_edit() {}\n";
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(edited.into()).into(),
        )
        .unwrap();
    assert_eq!(symbols(&mut platform, id), ["existing", "added_by_edit"]);

    platform
        .execute(&CommandId::new(COMMAND_RESTART).unwrap(), None)
        .unwrap();
    ready(&mut platform);
    assert_eq!(
        symbols(&mut platform, id),
        ["existing", "added_by_edit"],
        "the new process received the unsaved text"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        "pub fn existing() {}\n",
        "nothing was saved"
    );

    let running = processes_in(&root);
    assert!(
        !running.is_empty(),
        "rust-analyzer runs in the package folder"
    );
    platform.begin_shutdown();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !running.iter().all(|process| ended(process)) {
        assert!(
            Instant::now() < deadline,
            "rust-analyzer was not stopped: {running:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether a process has ended and this test process does not have to reap
/// it: it is gone, or it is a zombie that its own parent will reap. Processes
/// rust-analyzer started are reaped by whoever adopts them once it is killed.
fn ended(process: &Path) -> bool {
    let Ok(stat) = fs::read_to_string(process.join("stat")) else {
        return true;
    };
    let fields: Vec<&str> = stat
        .rsplit_once(") ")
        .map_or(Vec::new(), |(_, rest)| rest.split(' ').collect());
    let own = std::process::id().to_string();
    fields.first() == Some(&"Z") && fields.get(1) != Some(&own.as_str())
}

/// The workbench fixture with an unresolved module added to the app.
fn workspace() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/workspace");
    for file in [
        ".retrowork/project.toml",
        "Cargo.toml",
        "app/Cargo.toml",
        "app/src/main.rs",
        "checks/Cargo.toml",
        "checks/src/lib.rs",
        "greeter/Cargo.toml",
        "greeter/src/lib.rs",
        "greeting-macros/Cargo.toml",
        "greeting-macros/src/lib.rs",
        "slow/Cargo.toml",
        "slow/src/main.rs",
    ] {
        let path = directory.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(fixture.join(file), path).unwrap();
    }
    let main = directory.path().join("app/src/main.rs");
    let text = fs::read_to_string(&main).unwrap();
    fs::write(main, format!("mod missing;\n\n{text}")).unwrap();
    directory
}

/// The name in a row with the detail after it in brackets.
fn detailed_label(row: &retrowork_platform::TreeNode) -> String {
    match &row.detail {
        Some(detail) => format!("{} ({detail})", row.label),
        None => row.label.clone(),
    }
}

/// Opens a project and shows it in the Projects view.
fn open_project(platform: &mut Platform, root: &Path) {
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({ "directory": root })),
        )
        .unwrap();
    let projects = ViewId::literal(retrowork_projects::VIEW_TREE);
    platform.shell_mut().show_view(projects);
    platform.flush_requests().unwrap();
    settle(platform, "the project opens", |platform| {
        platform
            .services()
            .get::<ProjectWorkspace>()
            .unwrap()
            .project()
            .is_some_and(|project| project.root == root)
    });
}

/// Waits until each root has one ready process and its expected documents.
fn ready_roots(platform: &mut Platform, roots: &[(&Path, usize)]) {
    settle(platform, "the workspace servers are ready", |platform| {
        let servers = platform
            .services()
            .get::<LanguageServers>()
            .unwrap()
            .servers();
        assert!(
            servers
                .iter()
                .all(|server| !matches!(server.state, ServerState::Failed(_))),
            "{servers:?}"
        );
        servers.len() == roots.len()
            && roots.iter().all(|(root, documents)| {
                servers.iter().any(|server| {
                    server.root == *root
                        && server.state == ServerState::Ready
                        && server.documents == *documents
                })
            })
    });
    for (root, _) in roots {
        let processes = rust_analyzers_in(root);
        assert_eq!(processes.len(), 1, "{}: {processes:?}", root.display());
    }
}

#[test]
fn reopening_a_file_retries_failed_workspace_discovery() {
    let package = package();
    let root = package.path().canonicalize().unwrap();
    let manifest = root.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, "[broken").unwrap();
    let mut platform = platform();
    let source = root.join("src/lib.rs");
    let id = open(&mut platform, &source);
    settle(
        &mut platform,
        "Cargo's lookup failure is reported",
        |platform| {
            platform
                .shell()
                .output()
                .lines()
                .iter()
                .any(|line| line.text.contains("Cannot locate the workspace"))
        },
    );
    assert!(rust_analyzers_in(&root).is_empty());
    assert!(state(&platform).is_none());

    platform.close_document(id);
    fs::write(manifest, original).unwrap();
    open(&mut platform, &source);
    ready_roots(&mut platform, &[(&root, 1)]);
}

fn active(platform: &Platform) -> (DocumentId, Option<DocumentSession>) {
    let document = platform.shell().active_document().unwrap();
    (document.id, document.provider.session())
}

/// Runs `command` and tells whether it was accepted. rust-analyzer refuses while
/// it is loading the workspace or has too much to do. That can begin again at any
/// time, so the command is due again after this has waited a moment.
fn try_command(platform: &mut Platform, command: &CommandId) -> bool {
    let later = [RequestError::Loading, RequestError::Busy]
        .map(|error| error("rust-analyzer".into()).to_string());
    match platform.execute(command, None) {
        Ok(()) => true,
        Err(CommandError::Failed(reason)) if later.iter().any(|later| reason.ends_with(later)) => {
            platform.wait(Duration::from_millis(20));
            platform.pump();
            false
        }
        Err(error) => panic!("{command} was refused: {error}"),
    }
}

/// Runs `command` once rust-analyzer accepts it.
fn run_when_ready(platform: &mut Platform, command: &'static str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !try_command(platform, &CommandId::literal(command)) {
        assert!(Instant::now() < deadline, "rust-analyzer stays busy");
    }
}

/// Runs `command` at `cursor` until `found` holds, since rust-analyzer can also
/// answer with nothing while it is loading the workspace.
fn search(
    platform: &mut Platform,
    id: DocumentId,
    command: &str,
    cursor: TextPoint,
    found: impl Fn(&Platform) -> bool,
) {
    let completing = command == COMMAND_COMPLETE;
    let command = CommandId::new(command).unwrap();
    let servers = platform.services().get::<LanguageServers>().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !found(platform) {
        assert!(
            Instant::now() < deadline,
            "{command} did not find the expected result: {} {:?} {:?}",
            platform.shell().status(),
            assistance(platform),
            platform.shell().source_choices().map(|list| &list.rows)
        );
        let session = platform.shell().document(id).unwrap().provider.session();
        session.unwrap().set_cursor(cursor);
        platform.activate_document(id);
        if try_command(platform, &command) {
            let asked = platform.shell().status().to_owned();
            settle(platform, "an answer", |platform| {
                platform.shell().status() != asked || found(platform)
            });
        }
        if completing && !found(platform) {
            settle(platform, "completion analysis is ready", |_| match servers
                .analysis_epoch(id, Completion::METHOD)
            {
                Ok(_) => true,
                Err(RequestError::Loading(_)) => false,
                Err(error) => panic!("completion analysis is unavailable: {error}"),
            });
        }
    }
}

/// The ids of the listed rows: files, and their lines as `<file>:<line>`.
fn locations(platform: &Platform) -> Vec<String> {
    match platform.view_content(&ViewId::literal(VIEW_LOCATIONS)) {
        Some(ViewContent::Tree(tree)) => (tree.into_visible().into_iter())
            .map(|(_, row)| row.id)
            .collect(),
        other => panic!("not a tree: {other:?}"),
    }
}

#[test]
fn rust_analyzer_diagnostics_and_navigation_cross_packages() {
    let workspace = workspace();
    let root = fs::canonicalize(workspace.path()).unwrap();
    let (main, lib) = (
        root.join("app/src/main.rs"),
        root.join("greeter/src/lib.rs"),
    );
    let source = fs::read_to_string(&main).unwrap();
    let body = source.strip_suffix("}\n").unwrap();
    fs::write(
        &main,
        format!("{body}    let _ = greeter::greeting(\"RetroWork\");\n}}\n"),
    )
    .unwrap();
    let mut platform = platform();
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        main.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let (id, _) = active(&platform);
    ready(&mut platform);

    settle(
        &mut platform,
        "the unresolved module is reported",
        |platform| {
            let (_, session) = active(platform);
            session.is_some_and(|session| {
                session.diagnostics().iter().any(|diagnostic| {
                    diagnostic.severity == Severity::Error
                        && diagnostic.message.contains("unresolved module")
                        && diagnostic.start == TextPoint::new(1, 1)
                        && diagnostic.source == "rust-analyzer"
                })
            })
        },
    );

    // `greeting` in the call on line 4.
    let call = TextPoint::new(4, 30);
    search(&mut platform, id, COMMAND_DEFINITION, call, |platform| {
        platform.shell().documents().len() == 2
    });
    let (target, _) = active(&platform);
    let document = platform.shell().document(target).unwrap();
    assert_eq!(PathBuf::from(&document.resource), lib);
    // The library was closed; its cursor moves once its text has loaded.
    settle(
        &mut platform,
        "the definition is revealed",
        |platform| match platform.document_content(target) {
            Some(ViewContent::Source(source)) => {
                source.reveal.map(|reveal| reveal.point) == Some(TextPoint::new(1, 8))
            }
            _ => false,
        },
    );
    ready_roots(&mut platform, &[(&root, 2)]);
    assert!(rust_analyzers_in(&root.join("app")).is_empty());
    assert!(rust_analyzers_in(&root.join("greeter")).is_empty());

    // Listed paths start at the workspace, which holds both packages.
    search(&mut platform, id, COMMAND_REFERENCES, call, |platform| {
        let rows = locations(platform);
        let has = |place: &str| rows.iter().any(|row| row == place);
        has("greeter/src/lib.rs:1") && has("app/src/main.rs:4")
    });

    search(
        &mut platform,
        id,
        COMMAND_SYMBOLS,
        TextPoint::default(),
        |platform| {
            locations(platform)
                .iter()
                .any(|row| row == "app/src/main.rs:3")
        },
    );

    let app = platform
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    let app_revision = app.revision();
    let library = text(&platform, target);
    let leader = rust_analyzers_in(&root);
    let argument_mismatch = || {
        app.diagnostics()
            .iter()
            .find(|diagnostic| {
                diagnostic.severity == Severity::Error
                    && diagnostic.source == "rust-analyzer"
                    && diagnostic.message.contains("expected u32")
                    && diagnostic.start.line == 5
            })
            .cloned()
    };
    assert!(argument_mismatch().is_none());
    let edit_library = |platform: &mut Platform, text: String| {
        platform
            .view_event(
                &ViewTarget::Document(target),
                SourceEvent::Edited(text.into()).into(),
            )
            .unwrap();
    };
    edit_library(
        &mut platform,
        library.replacen(
            "pub fn greeting(name: &str)",
            "pub fn greeting(name: u32)",
            1,
        ),
    );
    settle(
        &mut platform,
        "the caller reports the changed argument type",
        |_| argument_mismatch().is_some(),
    );
    let diagnostic = argument_mismatch().unwrap();
    assert_eq!(
        (diagnostic.start, diagnostic.end),
        (TextPoint::new(5, 31), TextPoint::new(5, 42)),
        "{}",
        diagnostic.message
    );
    edit_library(&mut platform, library.clone());
    settle(&mut platform, "the caller's diagnostic clears", |_| {
        argument_mismatch().is_none()
    });
    assert_eq!(app.revision(), app_revision);
    assert_eq!(fs::read_to_string(lib).unwrap(), library);
    ready_roots(&mut platform, &[(&root, 2)]);
    assert_eq!(rust_analyzers_in(&root), leader);
}

#[test]
fn closing_a_workspace_reaps_its_server_and_reopening_restores_only_one() {
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let manifest = root.join("Cargo.toml");
    let contents = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        // The fixture already excludes its macro crate.
        contents.replace("exclude = [", "exclude = [\"excluded\", "),
    )
    .unwrap();
    let standalone = root.join("excluded");
    let nested_root = root.join("nested");
    let nested = nested_root.join("member");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested_root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (folder, name) in [(&standalone, "excluded"), (&nested, "nested-member")] {
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::write(
            folder.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        fs::write(folder.join("src/lib.rs"), "pub fn independent() {}\n").unwrap();
    }

    let mut platform = platform();
    open_project(&mut platform, &root);
    open(&mut platform, &nested.join("src/lib.rs"));
    open(&mut platform, &standalone.join("src/lib.rs"));
    open(&mut platform, &root.join("app/src/main.rs"));
    let lib = open(&mut platform, &root.join("greeter/src/lib.rs"));
    let all = [(&root as &Path, 2), (&nested_root, 1), (&standalone, 1)];
    ready_roots(&mut platform, &all);
    assert!(rust_analyzers_in(&nested).is_empty());
    let leader = rust_analyzers_in(&root).pop().unwrap();
    let group = leader.file_name().unwrap().to_str().unwrap();
    let other_leaders = [
        rust_analyzers_in(&nested_root),
        rust_analyzers_in(&standalone),
    ];
    platform
        .view_event(
            &ViewTarget::Document(lib),
            SourceEvent::Edited("pub fn unsaved() {}\n".into()).into(),
        )
        .unwrap();
    platform
        .execute(&CommandId::literal(COMMAND_CLOSE), None)
        .unwrap();
    let question = platform.shell_mut().take_confirmation().unwrap();
    platform.save_and_close(&question);
    settle(
        &mut platform,
        "the old workspace group stops and its leader is reaped",
        |_| {
            !leader.exists()
                && processes()
                    .filter(|process| in_process_group(process, group))
                    .all(|process| ended(&process))
        },
    );
    assert!(platform.shell().documents().is_empty());
    assert!(rust_analyzers_in(&root).is_empty());

    open_project(&mut platform, &root);
    ready_roots(&mut platform, &all);
    let lib = platform.shell().active_document().unwrap().id;
    assert_eq!(text(&platform, lib), "pub fn unsaved() {}\n");
    assert_eq!(symbols(&mut platform, lib), ["unsaved"]);
    assert_eq!(
        other_leaders,
        [
            rust_analyzers_in(&nested_root),
            rust_analyzers_in(&standalone)
        ]
    );
}

#[test]
fn open_member_moves_to_its_standalone_server_and_keeps_syncing() {
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let member = root.join("checks");
    let mut platform = platform();
    open_project(&mut platform, &root);
    let other = open(&mut platform, &root.join("app/src/main.rs"));
    let document = open(&mut platform, &member.join("src/lib.rs"));
    let joined = [(&root as &Path, 2)];
    ready_roots(&mut platform, &joined);
    platform
        .view_event(
            &ViewTarget::Document(document),
            SourceEvent::Edited("pub fn before_move() {}\n".into()).into(),
        )
        .unwrap();
    assert_eq!(
        symbols_during_workspace_reload(&mut platform, document, &joined),
        ["before_move"]
    );

    let manifest = root.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        original
            .replace(", \"checks\"", "")
            .replace("exclude = [", "exclude = [\"checks\", "),
    )
    .unwrap();
    let split = [(&root as &Path, 1), (&member as &Path, 1)];
    ready_roots(&mut platform, &split);
    assert!(platform.shell().document(other).is_some());
    assert_eq!(
        symbols_during_workspace_reload(&mut platform, document, &split),
        ["before_move"]
    );
    platform
        .view_event(
            &ViewTarget::Document(document),
            SourceEvent::Edited("pub fn after_move() {}\n".into()).into(),
        )
        .unwrap();
    assert_eq!(
        symbols_during_workspace_reload(&mut platform, document, &split),
        ["after_move"]
    );
    let standalone = rust_analyzers_in(&member).pop().unwrap();
    fs::write(manifest, original).unwrap();
    ready_roots(&mut platform, &joined);
    assert_eq!(
        symbols_during_workspace_reload(&mut platform, document, &joined),
        ["after_move"]
    );
    settle(&mut platform, "the standalone analyzer is reaped", |_| {
        !standalone.exists()
    });
}

#[test]
fn opening_a_project_catches_up_analysis_after_a_pre_watch_config_edit() {
    open_project_with_running_analysis(true);
}

#[test]
fn opening_an_unchanged_project_keeps_running_analysis() {
    open_project_with_running_analysis(false);
}

fn open_project_with_running_analysis(edit_config: bool) {
    let package = package();
    let root = package.path().canonicalize().unwrap();
    let cargo = root.join(".cargo");
    fs::create_dir(&cargo).unwrap();
    let config = cargo.join("config.toml");
    fs::write(&config, "[build]\nincremental = true\n").unwrap();
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"sample\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    retrowork_projects::config::ProjectConfig::new("sample".into(), "cargo".into(), vec![])
        .create(here().files(), &root)
        .unwrap();

    let initial = Arc::new(OnceLock::new());
    let observed = Arc::clone(&initial);
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(DiscoveryCargo(Arc::new(move |project| {
            observed.get_or_init(|| {
                if edit_config {
                    fs::write(
                        project.root.join(".cargo/config.toml"),
                        "[build]\nincremental = false\n",
                    )
                    .unwrap();
                }
                project.clone()
            });
        })))
        .module(LanguageServerModule)
        .module(RustModule)
        .build();
    let document = open(&mut platform, &root.join("src/lib.rs"));
    ready_roots(&mut platform, &[(&root, 1)]);
    let mark = platform.shell().trace().last_seq();

    open_project(&mut platform, &root);
    settle(
        &mut platform,
        "initial project reconciliation",
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "project.refreshed")
        },
    );
    if edit_config {
        wait_for_workspace_refresh(&mut platform, mark);
    }
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    assert_eq!(projects.project().unwrap().as_ref(), initial.get().unwrap());
    assert_eq!(
        fs::read_to_string(config).unwrap(),
        format!("[build]\nincremental = {}\n", !edit_config)
    );
    ready_roots(&mut platform, &[(&root, 1)]);
    let servers = platform.services().get::<LanguageServers>().unwrap();
    assert_eq!(servers.servers()[0].restarts, 0, "asked to reload instead");
    assert_eq!(symbols(&mut platform, document), ["existing"]);
}

/// Lets tests coordinate with Cargo discovery after it has read the package boundaries.
#[derive(Clone)]
struct DiscoveryCargo(Arc<dyn Fn(&Project) + Send + Sync>);

impl Module for DiscoveryCargo {
    fn manifest(&self) -> ModuleManifest {
        CargoModule.manifest()
    }

    fn works(&self, works: &mut Works) {
        share_provider(works, Arc::new(self.clone()));
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(self.clone()))
    }
}

impl ProjectProvider for DiscoveryCargo {
    fn id(&self) -> &'static str {
        CargoProvider.id()
    }

    fn name(&self) -> &'static str {
        CargoProvider.name()
    }

    fn actions(&self) -> &'static [ActionDefinition] {
        CargoProvider.actions()
    }

    fn detect(&self, files: &Files, directory: &Path) -> bool {
        CargoProvider.detect(files, directory)
    }

    fn discovery_inputs(&self, project: &Project) -> Vec<PathBuf> {
        CargoProvider.discovery_inputs(project)
    }

    fn configuration_facts(
        &self,
        project: &Project,
        tools: &mut Tools<'_>,
    ) -> Result<Value, String> {
        (self.0)(project);
        CargoProvider.configuration_facts(project, tools)
    }

    fn workspace_manifest(&self, root: &Path) -> Option<PathBuf> {
        CargoProvider.workspace_manifest(root)
    }

    fn affects_discovery(&self, path: &Path) -> bool {
        CargoProvider.affects_discovery(path)
    }

    fn discovery(&self, directory: &Path) -> ProcessSpec {
        CargoProvider.discovery(directory)
    }

    fn parse_discovery(
        &self,
        files: &Files,
        directory: &Path,
        output: &Captured,
    ) -> Result<Project, String> {
        CargoProvider.parse_discovery(files, directory, output)
    }

    fn availability(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        CargoProvider.availability(project, action, scope)
    }

    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        CargoProvider.plan(project, request)
    }

    fn output_reader<'a>(
        &'a self,
        files: &'a Files,
        project: &'a Project,
    ) -> Box<dyn OutputReader + 'a> {
        CargoProvider.output_reader(files, project)
    }
}

#[test]
fn replacing_cargo_config_directory_refreshes_analysis_and_watches_the_replacement() {
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let cargo = root.join(".cargo");
    let replacement = root.join("replacement");
    fs::create_dir(&cargo).unwrap();
    fs::create_dir(&replacement).unwrap();
    fs::write(cargo.join("config.toml"), "[build]\nincremental = true\n").unwrap();
    fs::write(
        replacement.join("config.toml"),
        "[build]\nincremental = false\n",
    )
    .unwrap();
    let lock =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/workspace/Cargo.lock");
    fs::copy(lock, root.join("Cargo.lock")).unwrap();

    let mut platform = platform();
    open_project(&mut platform, &root);
    open(&mut platform, &root.join("app/src/main.rs"));
    ready_roots(&mut platform, &[(&root, 1)]);
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    let model = projects.project().unwrap();

    let mark = platform.shell().trace().last_seq();
    fs::rename(&cargo, root.join("retired")).unwrap();
    fs::rename(&replacement, &cargo).unwrap();
    wait_for_workspace_refresh(&mut platform, mark);
    assert_eq!(*projects.project().unwrap(), *model);

    let mark = platform.shell().trace().last_seq();
    fs::write(cargo.join("config.toml"), "[build]\nincremental = true\n").unwrap();
    wait_for_workspace_refresh(&mut platform, mark);
    assert_eq!(*projects.project().unwrap(), *model);
}

#[test]
fn linked_cargo_config_follows_its_new_backing_after_failed_discovery() {
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let external = tempfile::tempdir().unwrap();
    let first = external.path().join("first/config.toml");
    let second = external.path().join("second/config.toml");
    fs::create_dir(first.parent().unwrap()).unwrap();
    fs::create_dir(second.parent().unwrap()).unwrap();
    fs::write(&first, "[build]\nincremental = true\n").unwrap();
    fs::write(&second, "[invalid").unwrap();
    let cargo = root.join(".cargo");
    fs::create_dir(&cargo).unwrap();
    let config = cargo.join("config.toml");
    std::os::unix::fs::symlink(&first, &config).unwrap();
    let lock =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/workspace/Cargo.lock");
    fs::copy(lock, root.join("Cargo.lock")).unwrap();

    let mut platform = platform();
    open_project(&mut platform, &root);
    open(&mut platform, &root.join("app/src/main.rs"));
    ready_roots(&mut platform, &[(&root, 1)]);
    settle(&mut platform, "the watcher has attached", |platform| {
        platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "project.refreshed")
    });

    let mark = platform.shell().trace().last_seq();
    fs::write(&first, "[build]\nincremental = false\n").unwrap();
    wait_for_workspace_refresh(&mut platform, mark);

    let mark = platform.shell().trace().last_seq();
    let replacement = cargo.join("new-config");
    std::os::unix::fs::symlink(&second, &replacement).unwrap();
    fs::rename(replacement, config).unwrap();
    settle(&mut platform, "the linked config is invalid", |platform| {
        platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| event.kind == "project.refresh_failed")
    });

    let mark = platform.shell().trace().last_seq();
    fs::write(&second, "[build]\nincremental = true\n").unwrap();
    wait_for_workspace_refresh(&mut platform, mark);
    // The server may still report the error that it is about to forget.
    settle(&mut platform, "the server has recovered", |platform| {
        state(platform) == Some(ServerState::Ready)
    });

    let mark = platform.shell().trace().last_seq();
    fs::write(&first, "[build]\nincremental = true\n").unwrap();
    // Give a mistakenly retained watch time to deliver a debounced refresh.
    let until = Instant::now() + Duration::from_millis(800);
    while Instant::now() < until {
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    assert!(
        !platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| matches!(
                event.kind.as_str(),
                "project.refreshed" | "language-server.workspace-refreshed"
            ))
    );

    let mark = platform.shell().trace().last_seq();
    fs::write(&second, "[build]\nincremental = false\n").unwrap();
    wait_for_workspace_refresh(&mut platform, mark);
}

#[test]
fn linked_cargo_config_tracks_an_external_intermediate_link() {
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let external = tempfile::tempdir().unwrap();
    let current = external.path().join("current");
    let replacement = external.path().join("next");
    for (name, incremental) in [("first", true), ("second", false)] {
        let version = external.path().join(name);
        fs::create_dir(&version).unwrap();
        fs::write(
            version.join("config.toml"),
            format!("[build]\nincremental = {incremental}\n"),
        )
        .unwrap();
    }
    std::os::unix::fs::symlink("first", &current).unwrap();
    let cargo = root.join(".cargo");
    fs::create_dir(&cargo).unwrap();
    let config = cargo.join("config.toml");
    let target = current.join("config.toml");
    std::os::unix::fs::symlink(&target, &config).unwrap();
    let lock =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/workspace/Cargo.lock");
    fs::copy(lock, root.join("Cargo.lock")).unwrap();

    let mut platform = platform();
    open_project(&mut platform, &root);
    open(&mut platform, &root.join("app/src/main.rs"));
    ready_roots(&mut platform, &[(&root, 1)]);
    settle(&mut platform, "the watcher has attached", |p| {
        p.shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "project.refreshed")
    });

    let mark = platform.shell().trace().last_seq();
    std::os::unix::fs::symlink("second", &replacement).unwrap();
    fs::rename(replacement, &current).unwrap();
    wait_for_workspace_refresh(&mut platform, mark);
    assert_eq!(fs::read_link(config).unwrap(), target);

    let mark = platform.shell().trace().last_seq();
    fs::write(
        external.path().join("second/config.toml"),
        "[build]\nincremental = true\n",
    )
    .unwrap();
    wait_for_workspace_refresh(&mut platform, mark);
}

fn wait_for_workspace_refresh(platform: &mut Platform, mark: u64) {
    settle(platform, "analysis is refreshed", |platform| {
        platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| event.kind == "language-server.workspace-refreshed")
    });
}

/// The lines of the Refactoring view, indented by depth.
fn assistance(platform: &Platform) -> Vec<String> {
    match platform.view_content(&ViewId::literal(VIEW_ASSIST)) {
        Some(ViewContent::Tree(tree)) => (tree.visible().into_iter())
            .map(|(depth, node)| format!("{}{}", "  ".repeat(depth), node.label))
            .collect(),
        other => panic!("not a tree: {other:?}"),
    }
}

/// What the Documentation pane says.
fn documentation(platform: &Platform) -> String {
    match platform.view_content(&ViewId::literal(VIEW_DOCUMENTATION)) {
        Some(ViewContent::Markdown(shown)) => shown.text.to_string(),
        other => panic!("not formatted text: {other:?}"),
    }
}

/// Opens `path` and waits until its editing session exists.
fn open(platform: &mut Platform, path: &Path) -> DocumentId {
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let (id, _) = active(platform);
    settle(platform, "the document loads", |platform| {
        active(platform).1.is_some()
    });
    id
}

fn text(platform: &Platform, id: DocumentId) -> String {
    let session = platform.shell().document(id).unwrap().provider.session();
    session.unwrap().text().to_string()
}

#[test]
fn rust_analyzer_documents_signs_completes_and_names_types_only_on_request() {
    let workspace = workspace();
    let root = fs::canonicalize(workspace.path()).unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let id = open(&mut platform, &root.join("app/src/main.rs"));
    ready(&mut platform);
    let session = active(&platform).1.unwrap();
    let servers = platform.services().get::<LanguageServers>().unwrap();
    settle(
        &mut platform,
        "rust-analyzer has analyzed the workspace source",
        |_| {
            session.analysis_diagnostics().iter().any(|diagnostic| {
                diagnostic.source == "rust-analyzer"
                    && diagnostic.message.contains("unresolved module")
            }) && servers.analysis_epoch(id, "textDocument/hover").is_ok()
        },
    );

    // `greeting` in the call on line 4, and then inside its parentheses.
    for (command, column, part) in [
        (COMMAND_DOCUMENTATION, 30, "pub fn greeting("),
        (COMMAND_SIGNATURE, 39, "· 1 of 1"),
    ] {
        session.set_cursor(TextPoint::new(4, column));
        let command = CommandId::new(command).unwrap();
        platform.execute(&command, None).unwrap();
        settle(
            &mut platform,
            "the Documentation pane explains it",
            |platform| documentation(platform).contains(part),
        );
    }
    assert_eq!(
        text(&platform, id).lines().nth(3).unwrap().trim(),
        "println!(\"{}\", greeter::greeting(\"RetroWork\"));"
    );

    // A half-typed name is completed only when the user picks it.
    let typed = "fn main() {\n    greeter::gre\n}\n";
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(typed.into()).into(),
        )
        .unwrap();
    search(
        &mut platform,
        id,
        COMMAND_COMPLETE,
        TextPoint::new(2, 17),
        |platform| completion_labels(platform).any(|label| label.starts_with("greeting")),
    );
    assert_eq!(text(&platform, id), typed);
    let list = platform.shell().source_choices().unwrap();
    let row = list
        .rows
        .iter()
        .position(|row| row.label.starts_with("greeting"))
        .unwrap();
    let presentation = list.presentation;
    assistance_event(
        &mut platform,
        SourceChoiceEvent::Accept { presentation, row }.into(),
    )
    .unwrap();
    settle(
        &mut platform,
        "completion resolution finishes",
        |platform| !platform.shell().status().starts_with("Complete: resolving"),
    );
    let completed = typed.replace("greeter::gre", "greeter::greeting(name)");
    assert_eq!(
        text(&platform, id),
        completed,
        "completion status: {}",
        platform.shell().status()
    );
    // The argument is to be typed over. The caret ends up behind the call.
    let start = completed.find("name").unwrap();
    let end = start + "name)".len();
    let blanks = session.replacement_blanks().concat();
    assert_eq!(blanks, [start..start + 4, end..end]);

    // The type of a variable stands in the pane and not in the source.
    let untyped = "fn main() {\n    let said = greeter::greeting(\"you\");\n}\n";
    let edited = SourceEvent::Edited(untyped.into());
    platform
        .view_event(&ViewTarget::Document(id), edited.into())
        .unwrap();
    session.set_cursor(TextPoint::new(2, 9));
    platform
        .execute(&CommandId::literal(COMMAND_TYPES), None)
        .unwrap();
    settle(&mut platform, "the Types pane names the type", |platform| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(VIEW_TYPES))
        else {
            panic!("not a list");
        };
        (tree.visible().into_iter())
            .any(|(_, row)| row.label == "let said: String = greeter::greeting(\"you\");")
    });
    assert_eq!(text(&platform, id), untyped);
}

fn completion_labels(platform: &Platform) -> impl Iterator<Item = &str> {
    platform
        .shell()
        .source_choices()
        .into_iter()
        .flat_map(|list| list.rows.iter().map(|row| row.label.as_str()))
}

#[test]
fn rust_completion_uses_unsaved_cross_crate_types_and_expected_argument_order() {
    const LIB: &str = "pub struct Chain<T>(pub T);
impl<T> Chain<T> { pub fn unwrap(self) -> T { self.0 } }
pub struct Left;
pub struct Right;
impl Left { pub fn probe_left(self) {} }
impl Right { pub fn probe_right(self) {} }
pub fn receiver() -> Chain<Left> { Chain(Left) }
pub fn take(_: u8) {}
";
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let main_path = root.join("app/src/main.rs");
    let lib_path = root.join("greeter/src/lib.rs");
    let receiver = "    greeter::receiver().unwrap().probe_";
    let argument = "    greeter::take(pick_";
    let app = format!(
        "fn receiver() {{\n{receiver};\n}}\nfn arguments() {{\n    let pick_aa = 1u8;\n    let pick_bb = true;\n{argument});\n}}\nfn main() {{}}\n"
    );
    fs::write(&lib_path, LIB).unwrap();
    fs::write(&main_path, &app).unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let lib = open(&mut platform, &lib_path);
    let main = open(&mut platform, &main_path);
    ready_roots(&mut platform, &[(&root, 2)]);
    let request = |platform: &mut Platform, point, first: &str| {
        assistance_event(platform, SourceChoiceEvent::Dismiss.into()).unwrap();
        search(platform, main, COMMAND_COMPLETE, point, |platform| {
            completion_labels(platform)
                .next()
                .is_some_and(|label| label.starts_with(first))
        });
    };
    let method = TextPoint::new(2, receiver.len() + 1);
    let arg = TextPoint::new(7, argument.len() + 1);
    request(&mut platform, method, "probe_left");
    run_when_ready(&mut platform, COMMAND_COMPLETE);
    // Restart before the platform can deliver the pending completion reply.
    platform
        .execute(&CommandId::literal(COMMAND_RESTART), None)
        .unwrap();
    assert_eq!(
        platform.shell().status(),
        format!(
            "Complete: rust-analyzer for {} was restarted",
            root.display()
        )
    );
    let mark = platform.shell().trace().last_seq();
    request(&mut platform, method, "probe_left");
    let loading = RequestError::Loading("rust-analyzer".into()).to_string();
    assert!(
        platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| { event.kind == "command.failed" && event.detail.ends_with(&loading) })
    );
    assert!(!completion_labels(&platform).any(|label| label.starts_with("probe_right")));
    request(&mut platform, arg, "pick_aa");
    assert!(completion_labels(&platform).any(|label| label.starts_with("pick_bb")));
    let changed = LIB
        .replace("Chain<Left> { Chain(Left)", "Chain<Right> { Chain(Right)")
        .replace("take(_: u8)", "take(_: bool)");
    platform
        .view_event(
            &ViewTarget::Document(lib),
            SourceEvent::Edited(changed.into()).into(),
        )
        .unwrap();
    request(&mut platform, method, "probe_right");
    assert!(!completion_labels(&platform).any(|label| label.starts_with("probe_left")));
    request(&mut platform, arg, "pick_bb");
    assert!(completion_labels(&platform).any(|label| label.starts_with("pick_aa")));
    assert_eq!(fs::read_to_string(lib_path).unwrap(), LIB);
    assert_eq!(text(&platform, main), app);
}

fn assistance_event(
    platform: &mut Platform,
    event: ViewEvent,
) -> Result<(), retrowork_platform::CommandError> {
    platform.view_event(&ViewTarget::View(ViewId::literal(VIEW_ASSIST)), event)
}

#[test]
fn rust_analyzer_renames_open_and_closed_sources_with_rollback_and_undo() {
    let workspace = workspace();
    let root = fs::canonicalize(workspace.path()).unwrap();
    let main_path = root.join("app/src/main.rs");
    let lib_path = root.join("greeter/src/lib.rs");
    let usage_path = root.join("app/src/usage.rs");
    let main_source = format!("{}\nmod usage;\n", fs::read_to_string(&main_path).unwrap());
    let usage_source = "pub fn other() { greeter::greeting(\"there\"); }\n";
    fs::write(&main_path, &main_source).unwrap();
    fs::write(&usage_path, usage_source).unwrap();
    let lib_source = fs::read_to_string(&lib_path).unwrap();
    let guard = Guarded::disk();
    let mut platform = platform_builder().files(Arc::new(guard.clone())).build();
    let main = open(&mut platform, &main_path);
    ready_roots(&mut platform, &[(&root, 1)]);

    let files = preview_salutation(&mut platform, main);
    assert_eq!(files.len(), 3);
    assert!(files.iter().any(|file| file.path == lib_path
        && file.after.as_deref().unwrap().matches("salutation").count() == 2));
    assert_eq!(text(&platform, main), main_source);
    assert_eq!(fs::read_to_string(&lib_path).unwrap(), lib_source);
    let target = lib_path.clone();
    let paused = guard.pause(move |access, path| access == Access::Change && path == target);
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
    paused.wait(Duration::from_secs(20));
    let written = fs::read_to_string(&usage_path).unwrap();
    assert!(written.contains("salutation"), "{written}");
    paused.fail(std::io::Error::other("injected write failure"));
    settle(&mut platform, "the failed rename rolls back", |platform| {
        platform.shell().status().starts_with("Cannot apply")
    });
    assert!(platform.shell().status().contains("greeter/src/lib.rs"));
    assert_eq!(text(&platform, main), main_source);
    assert_eq!(fs::read_to_string(&usage_path).unwrap(), usage_source);
    assert_eq!(fs::read_to_string(&lib_path).unwrap(), lib_source);
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
    settle(&mut platform, "the rename applies", |platform| {
        platform.shell().status().starts_with("Renamed")
    });
    assert!(text(&platform, main).contains("salutation"));
    assert!(
        fs::read_to_string(&usage_path)
            .unwrap()
            .contains("salutation")
    );
    assert_eq!(
        fs::read_to_string(&lib_path)
            .unwrap()
            .matches("salutation")
            .count(),
        2
    );
    platform
        .execute(&CommandId::literal(COMMAND_UNDO_EDIT), None)
        .unwrap();
    settle(&mut platform, "undo completes", |platform| {
        platform.shell().status().starts_with("Undid")
    });
    assert_eq!(text(&platform, main), main_source);
    assert_eq!(fs::read_to_string(usage_path).unwrap(), usage_source);
    assert_eq!(fs::read_to_string(lib_path).unwrap(), lib_source);
}

fn preview_salutation(
    platform: &mut Platform,
    main: DocumentId,
) -> Vec<retrowork_platform::workspace_edit::PreviewFile> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(
            Instant::now() < deadline,
            "no rename: {}",
            platform.shell().status()
        );
        platform
            .shell()
            .document(main)
            .unwrap()
            .provider
            .session()
            .unwrap()
            .set_cursor(TextPoint::new(4, 30));
        platform
            .execute(
                &CommandId::literal(COMMAND_RENAME),
                Some(&json!({ "name": "salutation" })),
            )
            .unwrap();
        settle(platform, "a rename answer", |platform| {
            let status = platform.shell().status();
            !status.contains("reading the workspace") && !status.contains("asking about")
        });
        if let Some(ViewContent::EditPreview(files)) =
            platform.view_content(&ViewId::literal(VIEW_ASSIST))
        {
            return files;
        }
    }
}

/// The row of a module renames its file with the folder of its child modules and
/// the code that names it. One Undo takes all of that back.
/// The files of a package with a module that has a child.
const NESTED_MODULES: [(&str, &str); 4] = [
    (
        "Cargo.toml",
        "[package]\nname = \"sample\"\nedition = \"2024\"\n",
    ),
    ("src/lib.rs", "mod parser;\n\npub use parser::tree::Node;\n"),
    ("src/parser.rs", "pub mod tree;\n"),
    (
        "src/parser/tree.rs",
        "pub struct Node;\npub type Same = crate::parser::tree::Node;\n",
    ),
];

/// The ids of the highlighted row and of all rows in Projects.
fn project_rows(platform: &Platform) -> (Option<String>, Vec<String>) {
    let view = ViewId::literal(retrowork_projects::VIEW_TREE);
    let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
        panic!("expected Projects tree");
    };
    let rows = tree.visible().into_iter().map(|(_, row)| row.id.clone());
    (tree.selected.clone(), rows.collect())
}

fn module_row(name: &str) -> String {
    format!("p1/source-trees/target:sample:lib:sample/mod/{name}:1")
}

fn module_is_highlighted(platform: &mut Platform, name: &str) {
    settle(platform, "the module's row is highlighted", |platform| {
        project_rows(platform).0 == Some(module_row(name))
    });
}

/// Opens the package, with the module `parser` as the active document, and gives the
/// module another name as `ask` does it. Returns the crate root and the module.
fn rename_module(
    root: &Path,
    name: &str,
    ask: impl Fn(&mut Platform, DocumentId),
) -> (Platform, [DocumentId; 2]) {
    let files = Guarded::disk();
    let builder = platform_builder().files(Arc::new(files.clone()));
    let mut app = builder.build();
    let platform = &mut app;
    fs::create_dir_all(root.join("src/parser")).unwrap();
    for (path, text) in NESTED_MODULES {
        fs::write(root.join(path), text).unwrap();
    }
    retrowork_projects::config::ProjectConfig::new("Sample".into(), "cargo".into(), vec![])
        .create(here().files(), root)
        .unwrap();
    open_project(platform, root);
    let main = open(platform, &root.join("src/lib.rs"));
    let module = open(platform, &root.join("src/parser.rs"));
    ready(platform);
    assert_eq!(symbols(platform, main), ["parser"]);
    module_is_highlighted(platform, "parser");

    let is_shown = |platform: &Platform| {
        let content = platform.view_content(&ViewId::literal(VIEW_ASSIST));
        matches!(content, Some(ViewContent::EditPreview(_)))
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !is_shown(platform) {
        assert!(Instant::now() < deadline, "rust-analyzer stays busy");
        ask(platform, main);
        // rust-analyzer cannot tell while it loads the project.
        settle(platform, "the changes are shown", |platform| {
            is_shown(platform) || platform.shell().status().contains("is loading")
        });
        if let Some(question) = platform.shell_mut().take_confirmation() {
            platform.answer_confirmation(&question, false);
        }
    }
    // The modules are read once more after the files moved and before the edit is made.
    let looks = Arc::new(AtomicUsize::new(0));
    let (looked, moved) = (Arc::clone(&looks), root.join(format!("src/{name}.rs")));
    let held = files.pause(move |access, path| {
        if path.ends_with("parser/mod.rs") {
            looked.fetch_add(1, Ordering::Relaxed);
        }
        access == Access::Read && path == moved && path.exists()
    });
    assistance_event(platform, PreviewDecision::Apply.into()).unwrap();
    settle(platform, "the files have moved", |_| held.has_come());
    let before = looks.load(Ordering::Relaxed);
    settle(platform, "the modules are read", |_| {
        looks.load(Ordering::Relaxed) > before
    });
    for _ in 0..10 {
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    drop(held);
    settle(platform, "the module has its new name", |platform| {
        platform.shell().status().starts_with("Renamed `parser.rs`")
    });
    let [_, code, _, child] = NESTED_MODULES.map(|(_, text)| text.replace("parser", name));
    assert_eq!(text(platform, main), code);
    let moved = root.join(format!("src/{name}/tree.rs"));
    assert_eq!(fs::read_to_string(moved).unwrap(), child);
    assert!(root.join(format!("src/{name}.rs")).exists());
    assert!(!root.join("src/parser.rs").exists());
    (app, [main, module])
}

#[test]
fn a_module_is_renamed_in_projects_with_its_children_and_the_code() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let child = |module: &str| format!("{}/tree:1", module_row(module));
    let is_open = |platform: &Platform, module| project_rows(platform).1.contains(&child(module));
    let (mut platform, [main, module]) = rename_module(&root, "syntax", |platform, main| {
        platform.activate_document(main);
        settle(platform, "the target's row is highlighted", |platform| {
            project_rows(platform).0.as_deref() == Some("p1/target:sample:lib:sample")
        });
        let row = module_row("parser");
        let pick = match is_open(platform, "parser") {
            true => ViewEvent::TreeSelect(row),
            false => ViewEvent::TreeToggle(row),
        };
        let tree = ViewId::literal(retrowork_projects::VIEW_TREE);
        platform.view_event(&tree.into(), pick).unwrap();
        let command = CommandId::literal(retrowork_projects::COMMAND_RENAME_FILE);
        platform.execute(&command, None).unwrap();
        // The question says what becomes of the code once that is known.
        platform.settle(Duration::from_secs(20));
        let Some(PathRequest::Name(request)) = platform.shell_mut().take_path_request() else {
            panic!("expected the question for a name");
        };
        assert_eq!(request.name, "parser.rs");
        if request.detail.contains("changes, too") {
            platform.answer_name(request, "syntax.rs".into());
        } else {
            platform.shell_mut().set_status(request.detail);
        }
    });
    let tab = platform.shell().document(module).unwrap();
    assert_eq!(tab.backing_file(), Some(&*root.join("src/syntax.rs")));
    module_is_highlighted(&mut platform, "syntax");
    settle(&mut platform, "the module's row stays open", |platform| {
        is_open(platform, "syntax")
    });

    platform
        .execute(&CommandId::literal(COMMAND_UNDO_EDIT), None)
        .unwrap();
    settle(&mut platform, "the module has its old name", |platform| {
        platform.shell().status().starts_with("Undid")
    });
    module_is_highlighted(&mut platform, "parser");
    assert_eq!(text(&platform, main), NESTED_MODULES[1].1);
    let is_there = |name: &str| root.join("src").join(name).exists();
    assert!(is_there("parser.rs") && is_there("parser/tree.rs"));
    assert!(!is_there("syntax.rs"));
}

#[test]
fn a_new_name_for_a_module_in_the_code_moves_its_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    rename_module(&root, "reader", |platform, main| {
        platform.activate_document(main);
        let session = platform.shell().document(main).unwrap().provider.session();
        session.unwrap().set_cursor(TextPoint::new(1, 6));
        let name = json!({ "name": "reader" });
        platform
            .execute(&CommandId::literal(COMMAND_RENAME), Some(&name))
            .unwrap();
    });
}

#[test]
fn rust_analyzer_renames_two_open_sessions_together_after_confirmation() {
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let main_path = root.join("app/src/main.rs");
    let lib_path = root.join("greeter/src/lib.rs");
    let main_source = fs::read_to_string(&main_path).unwrap();
    let lib_source = fs::read_to_string(&lib_path).unwrap();
    let mut platform = platform();
    let lib = open(&mut platform, &lib_path);
    let main = open(&mut platform, &main_path);
    ready_roots(&mut platform, &[(&root, 2)]);

    let files = preview_salutation(&mut platform, main);
    assert_eq!(files.len(), 2);
    assert!(files.iter().any(|file| file.path == main_path));
    assert!(files.iter().any(|file| file.path == lib_path));
    assert_eq!(text(&platform, main), main_source);
    assert_eq!(text(&platform, lib), lib_source);
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
    assert_eq!(
        text(&platform, main),
        main_source.replace("greeting", "salutation")
    );
    assert_eq!(
        text(&platform, lib),
        lib_source.replace("greeting", "salutation")
    );
    assert_eq!(fs::read_to_string(&main_path).unwrap(), main_source);
    assert_eq!(fs::read_to_string(&lib_path).unwrap(), lib_source);
    platform
        .execute(&CommandId::literal(COMMAND_UNDO_EDIT), None)
        .unwrap();
    assert_eq!(text(&platform, main), main_source);
    assert_eq!(text(&platform, lib), lib_source);
}

#[test]
fn rust_analyzer_fills_missing_trait_members_and_match_arms() {
    let workspace = workspace();
    let root = workspace.path().canonicalize().unwrap();
    let main = root.join("app/src/main.rs");
    let source = include_str!("../../../fixtures/rust-assists/missing.rs");
    fs::write(&main, source).unwrap();
    fs::write(
        root.join("greeter/src/lib.rs"),
        include_str!("../../../fixtures/rust-assists/trait.rs"),
    )
    .unwrap();
    let mut platform = platform();
    let doc = open(&mut platform, &main);
    ready_roots(&mut platform, &[(&root, 1)]);

    let session = platform
        .shell()
        .document(doc)
        .unwrap()
        .provider
        .session()
        .unwrap();
    let mut before = source.to_owned();
    for (line_start, title, added) in [
        (
            "impl Convert",
            "Implement missing members",
            "\n\n    fn convert(&self, value: u32) -> u32 {\n        todo!()\n    }",
        ),
        (
            "    match ",
            "Add 2 missing match arms",
            "\n        Mode::Write => todo!(),\n        Mode::Append => todo!(),",
        ),
    ] {
        let line = before
            .lines()
            .position(|line| line.starts_with(line_start))
            .unwrap()
            + 1;
        for round in 0..2 {
            session.set_cursor(TextPoint::new(line, line_start.len()));
            choose_code_action(&mut platform, title, is_applied);
            let after = session.text().to_string();
            assert!(after.contains(added), "{after}");
            // What is missing in each arm is to be typed over.
            let blanks = session.replacement_blanks().concat();
            let open = (blanks.iter()).filter(|blank| after[(*blank).clone()] == *"todo!()");
            assert_eq!(open.count(), added.matches("todo!()").count(), "{blanks:?}");
            assert_eq!(after.replacen(added, "", 1), before);
            if round == 0 {
                (platform.execute(&CommandId::literal(COMMAND_UNDO_EDIT), None)).unwrap();
                assert_eq!(session.text(), before);
            } else {
                before = after;
            }
        }
    }
    fs::write(main, session.text().to_string()).unwrap();
    let check = std::process::Command::new("cargo")
        .args(["check", "--offline", "-p", "app"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

/// What an action takes out of the code gets its name from the user. A name that
/// it cannot have comes back with the reason.
#[test]
fn an_extracted_function_is_named() {
    let workspace = package();
    let root = workspace.path().canonicalize().unwrap();
    let path = root.join("src/lib.rs");
    let source = "pub fn area(side: u32) -> u32 {\n    side * side + 1\n}\n";
    fs::write(&path, source).unwrap();
    let mut platform = platform();
    let doc = open(&mut platform, &path);
    ready_roots(&mut platform, &[(&root, 1)]);
    let session = platform.shell().document(doc).unwrap().provider.session();
    let session = session.unwrap();
    let start = source.find("side * side").unwrap();
    session.set_selection(TextPoint::new(2, 5), start..start + "side * side".len());
    choose_code_action(&mut platform, "Extract into function", is_applied);
    let question = |platform: &mut Platform| match platform.shell_mut().take_path_request() {
        Some(PathRequest::Name(request)) => Some(request),
        _ => None,
    };
    let mut request = question(&mut platform).unwrap();
    assert_eq!(request.name, "fun_name");
    session.set_cursor(session.replacement_cursor().unwrap());
    let mut answer = |platform: &mut Platform, name: &str| {
        platform.answer_name(request.clone(), name.into());
        settle(platform, "an answer to the name", |platform| {
            let status = platform.shell().status();
            !status.contains("reading the workspace") && !status.contains("asking about")
        });
        question(platform).map(|again| {
            request = again;
            request.problem.clone().unwrap()
        })
    };
    let problem = answer(&mut platform, "2nd").unwrap();
    assert!(
        problem.contains("2nd") || problem.contains("loading"),
        "{problem}"
    );
    // The server refuses while it reads the workspace again.
    while let Some(problem) = answer(&mut platform, "square") {
        assert!(problem.contains("loading"), "{problem}");
    }
    let named = "    square(side) + 1\n}\n\nfn square(side: u32) -> u32 {\n    side * side\n}\n";
    assert!(text(&platform, doc).ends_with(named));
}

/// Whether changes wait for a decision.
fn has_preview(platform: &Platform) -> bool {
    let content = platform.view_content(&ViewId::literal(VIEW_ASSIST));
    matches!(content, Some(ViewContent::EditPreview(_)))
}

/// Asks for code actions at the cursor until one titled `title`, or starting
/// with it, is offered, and accepts it.
fn code_action(platform: &mut Platform, title: &str) -> SourceChoiceEvent {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(
            Instant::now() < deadline,
            "no `{title}` action: {:?}",
            platform.shell().source_choices().map(|list| &list.rows)
        );
        // The server refuses while it reads the workspace again.
        if (platform.execute(&CommandId::literal(COMMAND_CODE_ACTIONS), None)).is_err() {
            platform.wait(Duration::from_millis(20));
            platform.pump();
            continue;
        }
        settle(platform, "a code action answer", |platform| {
            let status = platform.shell().status();
            !status.contains("reading the workspace") && !status.contains("asking about")
        });
        if let Some(list) = platform.shell().source_choices()
            && let Some(row) = (list.rows.iter()).position(|row| row.label.starts_with(title))
        {
            return SourceChoiceEvent::Accept {
                presentation: list.presentation,
                row,
            };
        }
    }
}

/// Chooses the action titled `title`, or starting with it, until the server has computed
/// its change and `is_done`.
fn choose_code_action(platform: &mut Platform, title: &str, is_done: impl Fn(&Platform) -> bool) {
    loop {
        let choice = code_action(platform, title);
        assistance_event(platform, choice.into()).unwrap();
        settle(platform, "the end of the action", |platform| {
            is_done(platform) || platform.shell().status().contains("was not applied")
        });
        if is_done(platform) {
            return;
        }
        // The server computes nothing while it reads the workspace again.
        let status = platform.shell().status();
        assert!(status.contains("loading"), "{status}");
    }
}

fn is_applied(platform: &Platform) -> bool {
    platform.shell().status().starts_with("Applied")
}

#[test]
fn rust_analyzer_extracts_an_inline_module_after_confirmation() {
    let workspace = package();
    let root = workspace.path().canonicalize().unwrap();
    let path = root.join("src/lib.rs");
    let source = "mod inline {\n    pub fn hello() {}\n}\n";
    fs::write(&path, source).unwrap();
    let mut platform = platform();
    let doc = open(&mut platform, &path);
    ready_roots(&mut platform, &[(&root, 1)]);
    platform
        .shell()
        .document(doc)
        .unwrap()
        .provider
        .session()
        .unwrap()
        .set_cursor(TextPoint::new(1, 6));
    choose_code_action(&mut platform, "Extract module to file", has_preview);
    let Some(ViewContent::EditPreview(files)) =
        platform.view_content(&ViewId::literal(VIEW_ASSIST))
    else {
        panic!(
            "missing extract-module preview: {}",
            platform.shell().status()
        );
    };
    let created = root.join("src/inline.rs");
    assert!(
        files
            .iter()
            .any(|file| file.path == created && file.before.is_none())
    );
    assert_eq!(text(&platform, doc), source);
    assert!(!created.exists());
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
    settle(&mut platform, "the extraction applies", |platform| {
        platform.shell().status().starts_with("Applied")
    });
    assert!(text(&platform, doc).contains("mod inline;"));
    assert!(
        fs::read_to_string(&created)
            .unwrap()
            .contains("pub fn hello()")
    );
    platform
        .execute(&CommandId::literal(COMMAND_UNDO_EDIT), None)
        .unwrap();
    settle(&mut platform, "undo completes", |platform| {
        platform.shell().status().starts_with("Undid")
    });
    assert_eq!(text(&platform, doc), source);
    assert!(!created.exists());
}

#[test]
fn analysis_takes_features_target_and_environment_from_the_build_configuration() {
    let configuration = |settings: Value| retrowork_projects::BuildConfiguration {
        name: "Release".into(),
        environment: [("RUST_LOG".to_owned(), "info".to_owned())].into(),
        settings: settings.as_object().unwrap().clone(),
    };
    let listed = configuration(json!({
        "profile": "release",
        "features": ["checks/fixed"],
        "no-default-features": true,
        "target": "x86_64-unknown-linux-gnu",
    }));
    let options = retrowork_rust::analysis_options(Some(&listed));
    assert_eq!(options["cargo"]["features"], json!(["checks/fixed"]));
    assert_eq!(options["cargo"]["noDefaultFeatures"], true);
    assert_eq!(options["cargo"]["target"], "x86_64-unknown-linux-gnu");
    assert_eq!(options["cargo"]["extraEnv"], json!({ "RUST_LOG": "info" }));
    assert_eq!(options["cargo"]["buildScripts"]["enable"], false);
    let all = configuration(json!({ "all-features": true }));
    assert_eq!(
        retrowork_rust::analysis_options(Some(&all))["cargo"]["features"],
        "all"
    );
    // Without a configuration, or with unreadable settings, Cargo's defaults apply.
    let defaults = retrowork_rust::analysis_options(None);
    assert_eq!(defaults["cargo"]["features"], json!([]));
    assert_eq!(defaults["cargo"]["target"], Value::Null);
    assert_eq!(defaults["cachePriming"]["enable"], true);
    let unreadable = configuration(json!({ "unknown": 1 }));
    assert_eq!(
        retrowork_rust::analysis_options(Some(&unreadable))["cargo"]["features"],
        json!([])
    );
    let spec = rust_analyzer(move |_| Some(listed.clone()));
    assert_eq!(
        (spec.initialization_options)(Path::new("/work"), None)["cargo"]["target"],
        "x86_64-unknown-linux-gnu"
    );
}

#[test]
fn build_diagnostics_on_a_closed_crate_do_not_start_rust_analysis() {
    let fixture = cursor_package("compile_error!(\"broken Rust source\");\n");
    let root = fixture.path().canonicalize().unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let source = root.join("src/lib.rs");
    let build = CommandId::literal(retrowork_projects::COMMAND_BUILD);
    platform.execute(&build, None).unwrap();
    settle(
        &mut platform,
        "the build finishes with an error in the unopened source",
        |p| {
            p.shell()
                .trace()
                .since(0)
                .iter()
                .any(|event| event.kind == "task.finished" && event.detail.contains("failed"))
                && problem_rows(p)
                    .iter()
                    .any(|row| row[1].contains("broken Rust source"))
        },
    );
    assert_eq!(state(&platform), None);
    let Some(ViewContent::Tree(tree)) =
        platform.view_content(&ViewId::literal(retrowork_projects::VIEW_TREE))
    else {
        panic!("expected the Projects tree");
    };
    assert_eq!(
        tree.visible()
            .into_iter()
            .find(|(_, row)| row.id == "p1/target:sample:lib:sample")
            .map(|(_, row)| row.state()),
        Some("[error]".into())
    );
    fs::write(&source, "pub fn recovered() {}\n").unwrap();
    platform.execute(&build, None).unwrap();
    settle(&mut platform, "the build retry succeeds", |p| {
        cargo_status(p, "Build passed")
    });
    assert_eq!(state(&platform), None);
}

#[test]
fn project_health_retries_workspace_lookup_after_a_manifest_repair() {
    use retrowork_projects::{VIEW_HEALTH, VIEW_TREE, config::ProjectConfig};

    let fixture = package();
    let root = fixture.path().canonicalize().unwrap();
    ProjectConfig::new("Workspace retry".into(), "cargo".into(), vec![])
        .create(here().files(), &root)
        .unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let health = ViewId::literal(VIEW_HEALTH);
    let tree = |p: &Platform, id: &ViewId| {
        let Some(ViewContent::Tree(tree)) = p.view_content(id) else {
            panic!("expected a tree")
        };
        tree
    };
    let healthy = tree(&platform, &health).roots;
    assert!(
        healthy
            .iter()
            .any(|row| row.label.starts_with("Workspace retry · Rust toolchain:"))
    );

    let manifest = root.join("Cargo.toml");
    let original = fs::read(&manifest).unwrap();
    fs::write(&manifest, "[invalid").unwrap();
    open(&mut platform, &root.join("src/lib.rs"));
    settle(
        &mut platform,
        "the lookup failure appears in Project Health",
        |p| {
            tree(p, &health)
                .roots
                .iter()
                .any(|row| row.label.contains("Cannot locate the workspace"))
        },
    );
    let failed = tree(&platform, &health);
    assert!(
        failed
            .roots
            .iter()
            .any(|row| row.label.contains("expected `]`"))
    );
    assert!(
        tree(&platform, &ViewId::literal(VIEW_TREE)).roots[0]
            .severity
            .is_some()
    );
    let action = failed
        .roots
        .iter()
        .find(|row| row.label.contains("Retry Workspace Lookup"))
        .unwrap();
    assert!(
        platform
            .contributions()
            .status_items(platform.shell())
            .any(|s| s == "Analysis unavailable")
    );
    let mark = platform.shell().trace().last_seq();
    platform
        .view_event(
            &ViewTarget::View(health.clone()),
            ViewEvent::TreeActivate(action.id.clone()),
        )
        .unwrap();
    settle(
        &mut platform,
        "the manual retry reports the invalid manifest again",
        |p| {
            p.shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "language-server.workspace-lookup-failed")
        },
    );
    fs::write(manifest, original).unwrap();
    settle(
        &mut platform,
        "analysis and Project Health recover after the manifest repair",
        |p| {
            // The command that started the analysis is listed since then.
            let rows = tree(p, &health).roots;
            rows.starts_with(&healthy)
                && rows.len() == healthy.len() + 1
                && p.contributions()
                    .status_items(p.shell())
                    .any(|s| s == "Analysis ready")
        },
    );
    assert!(
        !tree(&platform, &ViewId::literal(VIEW_TREE)).roots[0]
            .label
            .starts_with("⚠ ")
    );
}

const POLICY_VIEW: &str = "rust.project-policy";
const FIXTURE: &str = "../../fixtures/projects/rust-policy";
const CARGO_CHECK: &str = "projects.action.cargo.check";

fn policy_fixture() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for path in [
        "Cargo.toml",
        "build.rs",
        "src/lib.rs",
        ".retrowork/project.toml",
        "generated-macro/Cargo.toml",
        "generated-macro/src/lib.rs",
    ] {
        let target = folder.path().join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(FIXTURE)
                .join(path),
            target,
        )
        .unwrap();
    }
    folder
}

fn open_policy(platform: &mut Platform) {
    platform
        .execute(&CommandId::literal(POLICY_VIEW), None)
        .unwrap();
}

fn policy_row(platform: &Platform, id: &str) -> Option<String> {
    let ViewContent::Tree(tree) = platform
        .view_content(&ViewId::literal(POLICY_VIEW))
        .unwrap()
    else {
        panic!("missing project policy tree");
    };
    tree.roots
        .into_iter()
        .find(|node| node.id == id)
        .map(|node| node.label)
}

fn activate_policy(platform: &mut Platform, id: &str) {
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(POLICY_VIEW)),
            ViewEvent::TreeActivate(id.into()),
        )
        .unwrap();
}

fn open_policy_source(platform: &mut Platform, root: &Path) -> (DocumentId, DocumentSession) {
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        root.join("src/lib.rs").to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    settle(platform, "the source is loaded", |platform| {
        platform
            .shell()
            .active_document()
            .unwrap()
            .provider
            .session()
            .is_some()
    });
    let doc = platform.shell().active_document().unwrap();
    (doc.id, doc.provider.session().unwrap())
}

fn edit_policy_source(platform: &mut Platform, document: DocumentId, text: &str) {
    platform
        .view_event(
            &ViewTarget::Document(document),
            SourceEvent::Edited(text.into()).into(),
        )
        .unwrap();
}

#[test]
fn macro_expansion_retries_after_edits_and_keeps_snapshots_out_of_session_state() {
    const TEXT: &str = "macro_rules! inner { () => { pub const EXPANDED: u8 = 42; } }\n\
                        macro_rules! outer { () => { inner!(); } }\n\
                        outer!();\n\
                        generated_macro::generate!();\n\
                        fn ordinary() -> u32 { from_macro() }\n\
                        const ANALYSIS_PROBE: u8 = \"wrong\";\n\
                        macro_rules! strict { (EXPECTED) => {} }\n\
                        macro_rules! partial { () => { pub const RETAINED: u8 = 1; strict!(); } }\n\
                        partial!();\n\
                        generated_macro::panic_report!();\n";
    let fixture = policy_fixture();
    let macros = fixture.path().join("generated-macro/src/lib.rs");
    fs::write(
        &macros,
        fs::read_to_string(&macros).unwrap()
            + r#"
#[proc_macro]
pub fn panic_report(_: TokenStream) -> TokenStream {
    panic!(
        "invalid input\n\nconst EXAMPLE: u8 = 7;{}\nend of panic report",
        "\nreport detail".repeat(10_001),
    );
}
"#,
    )
    .unwrap();
    let mut platform = platform();
    let expand_macro = CommandId::literal("rust.expand-macro");
    assert_eq!(
        platform
            .command_disabled_reason(&expand_macro, None)
            .as_deref(),
        Some("Open a Rust source file to expand a macro")
    );
    open_project(&mut platform, fixture.path());
    let (document, session) = open_policy_source(&mut platform, fixture.path());
    edit_policy_source(&mut platform, document, TEXT);
    let servers = platform.services().get::<LanguageServers>().unwrap();
    let await_analysis = |platform: &mut Platform, line| {
        settle(
            platform,
            "rust-analyzer diagnostics for the edited source",
            |_| {
                session
                    .analysis_diagnostics()
                    .iter()
                    .any(|diag| diag.start.line == line)
                    && servers
                        .analysis_epoch(document, "rust-analyzer/expandMacro")
                        .is_ok()
            },
        );
    };
    await_analysis(&mut platform, 6);
    assert_eq!(platform.command_disabled_reason(&expand_macro, None), None);
    let expand = |platform: &mut Platform| run_when_ready(platform, "rust.expand-macro");
    let status = |platform: &Platform, text: &str| platform.shell().status().contains(text);

    session.set_cursor(TextPoint::new(3, 2));
    expand(&mut platform);
    // Move the type error so its new diagnostic proves the server saw this edit.
    let changed = TEXT
        .replace("42", "43")
        .replace("const ANALYSIS_PROBE", "\nconst ANALYSIS_PROBE");
    edit_policy_source(&mut platform, document, &changed);
    settle(
        &mut platform,
        "the interrupted request is discarded",
        |platform| status(platform, "Source or project policy changed"),
    );
    assert_eq!(platform.shell().documents().len(), 1);

    await_analysis(&mut platform, 7);
    let expand_at = |platform: &mut Platform, point| {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            session.set_cursor(point);
            expand(platform);
            settle(platform, "the expansion finishes", |platform| {
                !status(platform, "Expanding macro with rust-analyzer")
            });
            if !status(platform, "did not answer rust-analyzer/expandMacro within") {
                break;
            }
            // The server can run rustfmt for this request. Retry only when the
            // client reports its deadline expired, as the action asks users to do.
            assert!(Instant::now() < deadline, "{}", platform.shell().status());
        }
    };
    session.set_cursor(TextPoint::new(5, 5));
    expand(&mut platform);
    expand_at(&mut platform, TextPoint::new(3, 2));
    assert_eq!(
        platform.shell().documents().len(),
        2,
        "{}",
        platform.shell().status()
    );
    let expansion = platform.shell().active_document().unwrap();
    let snapshot = expansion.id;
    assert!(expansion.title.contains("outer!"));
    assert!(expansion.title.ends_with("src/lib.rs:3"));
    assert!(expansion.backing_file().is_none());
    assert!(expansion.provider.analysis_session().is_none());
    let content = |platform: &Platform| {
        let shell = platform.shell();
        let ViewContent::Source(model) = shell.document(snapshot).unwrap().provider.content(shell)
        else {
            panic!("expected highlighted source");
        };
        model
    };
    let model = content(&platform);
    assert!(model.text.contains("pub const EXPANDED"));
    assert!(model.text.contains("43"));
    assert!(!model.text.contains("inner!"));
    assert!(model.editing.is_none());
    assert_eq!(model.language, Some("rust"));
    assert_eq!(model.message, "Macro expansion · Read-only");
    assert_eq!(platform.persisted_state().tabs.documents.len(), 1);
    assert_eq!(platform.persisted_state().tabs.active_document, Some(0));
    assert!(
        platform
            .command_disabled_reason(&CommandId::literal(retrowork_editor::COMMAND_SAVE_AS), None)
            .is_some()
    );

    platform.activate_document(document);
    edit_policy_source(&mut platform, document, TEXT);
    assert_eq!(
        content(&platform).message,
        "Stale macro expansion · Read-only"
    );
    assert_eq!(content(&platform).text, model.text);
    await_analysis(&mut platform, 6);
    edit_policy_source(&mut platform, document, &changed);
    assert_eq!(
        content(&platform).message,
        "Stale macro expansion · Read-only"
    );

    await_analysis(&mut platform, 7);
    let says = |platform: &Platform, text: &str| {
        assert!(status(platform, text), "{}", platform.shell().status());
    };
    expand_at(&mut platform, TextPoint::new(5, 5));
    says(&platform, "No macro expansion at the cursor");
    expand_at(&mut platform, TextPoint::new(4, 20));
    says(&platform, "Expansion had errors:");
    says(
        &platform,
        "Procedural macros are disabled by project policy",
    );
    assert_eq!(platform.shell().documents().len(), 3);

    let expand_with_report = |platform: &mut Platform, point: TextPoint, name| {
        platform.activate_document(document);
        let before = platform.shell().documents().len();
        expand_at(platform, point);
        let shell = platform.shell();
        assert_eq!(shell.documents().len(), before + 1, "{}", shell.status());
        let tab = shell.active_document().unwrap();
        assert!(
            tab.title
                .starts_with(&format!("rust-analyzer macro report for {name} · ")),
            "{}",
            tab.title
        );
        assert!(
            tab.title.ends_with(&format!("src/lib.rs:{}", point.line)),
            "{}",
            tab.title
        );
        let ViewContent::Source(model) = tab.provider.content(shell) else {
            panic!("expected a plain-text macro report");
        };
        assert!(model.editing.is_none());
        assert_eq!(model.language, None);
        assert_eq!(
            model.message,
            "Macro report · Read-only · May contain diagnostics and generated Rust"
        );
        model.text
    };
    let report = expand_with_report(&mut platform, TextPoint::new(10, 2), "partial!");
    assert!(
        report.contains("expected ident") && report.contains("EXPECTED"),
        "{report}"
    );
    assert!(report.contains("pub const RETAINED"), "{report}");

    open_policy(&mut platform);
    activate_policy(&mut platform, "proc-macros");
    activate_policy(&mut platform, "enable");
    assert_eq!(
        policy_row(&platform, "proc-macros").as_deref(),
        Some("Procedural macros · On")
    );
    let deadline = Instant::now() + Duration::from_secs(45);
    while !hover(&mut platform, document, 24)
        .is_some_and(|value| value.to_string().contains("fn from_macro"))
    {
        assert!(
            Instant::now() < deadline,
            "procedural macro did not resolve"
        );
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
    settle(
        &mut platform,
        "rust-analyzer is ready for expansion",
        |_| {
            servers
                .analysis_epoch(document, "rust-analyzer/expandMacro")
                .is_ok()
        },
    );
    let report = expand_with_report(&mut platform, TextPoint::new(11, 19), "panic_report!");
    assert!(report.starts_with("Expansion had errors:"));
    assert!(report.contains("invalid input\n\nconst EXAMPLE: u8 = 7;"));
    assert_eq!(report.matches("\nreport detail").count(), 10_001);
    assert!(report.trim_end().ends_with("end of panic report"));
}

fn save_policy_source(
    platform: &mut Platform,
    document: DocumentId,
    session: &DocumentSession,
    text: &str,
) {
    edit_policy_source(platform, document, text);
    platform
        .view_event(&ViewTarget::Document(document), SourceEvent::Save.into())
        .unwrap();
    settle(platform, "the saved source baseline", |_| {
        !session.status().dirty
    });
}

/// Hovering an identifier in an expression tests resolution, including when
/// the definition is generated and has no normal source location.
fn hover(platform: &mut Platform, document: DocumentId, character: u32) -> Option<Value> {
    let captured = Rc::new(RefCell::new(None));
    let response = captured.clone();
    platform.services().get::<LanguageServers>().unwrap().request(
        platform.shell(), document, "textDocument/hover",
        |document| json!({ "textDocument": document, "position": { "line": 4, "character": character } }),
        move |result, _| *response.borrow_mut() = Some(result),
    ).ok()?;
    settle(platform, "hover response", |_| captured.borrow().is_some());
    captured.borrow_mut().take().unwrap().ok()
}

#[test]
fn policy_consent_is_local_and_generated_rust_resolves_after_restart() {
    let fixture = policy_fixture();
    let root = fixture.path().canonicalize().unwrap();
    let local = tempfile::tempdir().unwrap();
    let local_state = local.path().join("projects");
    let launch = || {
        Platform::builder()
            .module(EditorModule)
            .module(retrowork_projects::ProjectsModule::with_local_state(Some(
                local_state.clone(),
            )))
            .module(retrowork_cargo::CargoModule)
            .module(LanguageServerModule)
            .module(RustModule)
            .build()
    };
    let mut platform = launch();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    assert_eq!(
        policy_row(&platform, "build-scripts").as_deref(),
        Some("Build scripts · Off")
    );
    assert_eq!(
        policy_row(&platform, "proc-macros").as_deref(),
        Some("Procedural macros · Off")
    );
    assert!(
        policy_row(&platform, "generated")
            .unwrap()
            .contains("incomplete")
    );
    activate_policy(&mut platform, "proc-macros");
    assert!(
        policy_row(&platform, "warning")
            .unwrap()
            .contains("run project code")
    );
    activate_policy(&mut platform, "cancel");
    assert!(!local_state.exists());

    let (document, session) = open_policy_source(&mut platform, &root);
    ready(&mut platform);
    assert!(!root.join("target").exists());
    let original = session.text().to_string();
    let edited = format!("{original}\npub fn unsaved_only() {{}}\n");
    edit_policy_source(&mut platform, document, &edited);
    // The consent counts for now when it cannot be kept, and a later change keeps it.
    fs::write(&local_state, "blocks creating the settings directory").unwrap();
    activate_policy(&mut platform, "proc-macros");
    activate_policy(&mut platform, "enable");
    assert!(policy_row(&platform, "generated").is_none());
    settle(&mut platform, "the consent cannot be kept", |platform| {
        (platform.shell().status()).starts_with("The choices for this computer count only until")
    });
    fs::remove_file(&local_state).unwrap();
    ready(&mut platform);
    let deadline = Instant::now() + Duration::from_secs(45);
    for (character, name) in [(8, "from_script"), (23, "from_macro")] {
        while !hover(&mut platform, document, character)
            .is_some_and(|value| value.to_string().contains(&format!("fn {name}")))
        {
            assert!(Instant::now() < deadline, "{name} did not resolve");
            platform.wait(Duration::from_millis(50));
            platform.pump();
        }
    }
    assert!(
        !session
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message.contains("unresolved"))
    );
    assert_eq!(session.text().to_string(), edited);
    let servers = platform.services().get::<LanguageServers>().unwrap();
    let analysis_restarts = servers.servers()[0].restarts;
    for (offset, mode) in [(1, "check-cargo"), (2, "check-clippy"), (3, "check-off")] {
        activate_policy(&mut platform, mode);
        if mode != "check-off" {
            activate_policy(&mut platform, "enable");
        }
        assert_eq!(servers.servers()[0].restarts, analysis_restarts + offset);
        ready(&mut platform);
        assert!(symbols(&mut platform, document).contains(&"unsaved_only".into()));
        assert_eq!(session.text().to_string(), edited);
    }
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).unwrap(),
        original
    );
    let ending = platform.begin_shutdown().unwrap();
    ending.shutdown(Duration::from_secs(20)).unwrap();
    drop(platform);

    let mut reopened = launch();
    open_project(&mut reopened, &root);
    open_policy(&mut reopened);
    assert_eq!(
        policy_row(&reopened, "build-scripts").as_deref(),
        Some("Build scripts · On")
    );
    assert_eq!(
        policy_row(&reopened, "proc-macros").as_deref(),
        Some("Procedural macros · On")
    );
    let other = policy_fixture();
    open_project(&mut reopened, other.path());
    open_policy(&mut reopened);
    assert!(policy_row(&reopened, "generated").is_some());
}

/// What the question above the rows of Projects says, and its answers.
fn code_question(platform: &Platform) -> Option<(String, Vec<String>)> {
    let projects = platform.view_content(&ViewId::literal(retrowork_projects::VIEW_TREE))?;
    let question = projects.into_tree()?.question?;
    let answers = question.answers.into_iter().map(|answer| answer.label);
    Some((question.text, answers.collect()))
}

fn answer_code_question(platform: &mut Platform, answer: &str) {
    assert!(code_question(platform).is_some());
    let answer = ViewEvent::InputAction {
        action: answer.into(),
        text: String::new(),
    };
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_TREE)),
            answer,
        )
        .unwrap();
}

fn code_status(platform: &Platform) -> Option<String> {
    let mut entries = (platform.contributions()).status_entries(platform.shell());
    entries.find_map(|(id, label, _)| (id == Some("status.code")).then_some(label.text))
}

#[test]
fn projects_are_asked_about_once_and_checked_when_they_open() {
    let folder = tempfile::tempdir().unwrap();
    let state = folder.path().join("state");
    let parent = folder.path().canonicalize().unwrap().join("code");
    let order = parent.join("order");
    let roots = ["first", "second", "third"].map(|name| {
        let root = parent.join(name);
        fs::create_dir_all(root.join("src")).unwrap();
        let manifest = format!("[package]\nname = \"{name}\"\nedition = \"2024\"\n");
        fs::write(root.join("Cargo.toml"), manifest).unwrap();
        // Tells which project is checked, and when. It runs in each check, because the file
        // that it waits for is never there. rust-analyzer runs it as well, in another folder.
        let script = format!(
            "use std::io::Write as _;\nfn main() {{\n    \
             println!(\"cargo:rerun-if-changed=missing\");\n    \
             if !std::env::var(\"OUT_DIR\").unwrap().contains(\"retrowork-check\") {{ return; }}\n    \
             let mut order = std::fs::OpenOptions::new().create(true).append(true).open({order:?}).unwrap();\n    \
             writeln!(order, \"{name}\").unwrap();\n}}\n"
        );
        fs::write(root.join("build.rs"), script).unwrap();
        let moved = "pub fn twice(text: String) -> usize {\n    drop(text);\n    text.len()\n}\n";
        fs::write(root.join("src/lib.rs"), moved).unwrap();
        root
    });
    let [first, second, third] = &roots;
    const MOVED: &str = "borrow of moved value";

    let mut platform = platform_with_state(&state);
    open_project(&mut platform, third);
    let (question, answers) = code_question(&platform).unwrap();
    assert_eq!(
        question,
        "May RetroWork run the code of third to analyse it: build scripts, macros and checks?"
    );
    assert_eq!(answers, ["Allow", "Allow for All in code", "Not Now"]);
    answer_code_question(&mut platform, "refuse-code");
    assert_eq!(code_question(&platform), None);
    assert_eq!(
        code_status(&platform).as_deref(),
        Some("Macros and checks are off")
    );

    // An answer for all counts for the project that is asked about and for later ones, but
    // not for one with an answer of its own.
    open_project(&mut platform, second);
    answer_code_question(&mut platform, "allow-code-in-folder");
    checked(&mut platform, "cargo check", MOVED);
    open_project(&mut platform, first);
    assert_eq!(code_question(&platform), None);
    assert_eq!(code_status(&platform), None);
    checked(&mut platform, "cargo check", MOVED);
    open_policy(&mut platform);
    for (row, shown) in [
        ("build-scripts", "Build scripts · On"),
        ("proc-macros", "Procedural macros · On"),
        ("check-cargo", "(x) Check on open and save · cargo check"),
    ] {
        assert_eq!(policy_row(&platform, row).as_deref(), Some(shown));
    }
    open(&mut platform, &second.join("src/lib.rs"));
    quit(platform);

    // The file in front is of the second project, while the first one is active.
    fs::remove_file(&order).unwrap();
    let mut platform = platform_with_state(&state);
    settle(&mut platform, "both projects are checked again", |_| {
        fs::read_to_string(&order).is_ok_and(|order| order.lines().count() == 2)
    });
    assert_eq!(fs::read_to_string(&order).unwrap(), "second\nfirst\n");
    checked(&mut platform, "cargo check", MOVED);
    assert_eq!(code_question(&platform), None);

    // What the user turned off stays off, and the status bar switches it on again.
    activate_policy(&mut platform, "proc-macros");
    activate_policy(&mut platform, "check-clippy");
    activate_policy(&mut platform, "enable");
    assert_eq!(code_status(&platform).as_deref(), Some("Macros are off"));
    let allow = CommandId::literal("projects.allow-code");
    platform.execute(&allow, None).unwrap();
    assert_eq!(code_status(&platform), None);
    assert_eq!(
        policy_row(&platform, "check-clippy").as_deref(),
        Some("(x) Check on open and save · cargo clippy")
    );
    checked(&mut platform, "cargo clippy", MOVED);
}

#[test]
fn check_reports_when_the_diagnostic_limit_omits_records() {
    let fixture = policy_fixture();
    let root = fixture.path().canonicalize().unwrap();
    let dependency = root.join("warning-dependency");
    fs::create_dir_all(dependency.join("src")).unwrap();
    fs::write(
        dependency.join("Cargo.toml"),
        "[package]\nname = \"warning-dependency\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let warnings = (0..1_001)
        .map(|i| format!("let unused_{i} = 0;\n"))
        .collect::<String>();
    fs::write(
        dependency.join("src/lib.rs"),
        format!("pub fn warnings() {{\n{warnings}}}\n"),
    )
    .unwrap();
    let manifest = root.join("Cargo.toml");
    let config = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!("{config}\nwarning-dependency = {{ path = \"warning-dependency\" }}\n"),
    )
    .unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    let (document, session) = open_policy_source(&mut platform, &root);
    save_policy_source(
        &mut platform,
        document,
        &session,
        "compile_error!(\"test error\");\n",
    );
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    checked(&mut platform, "cargo check", "more than 1000 diagnostics");
    assert!(
        problem_rows(&platform)
            .iter()
            .any(|row| row[1] == "test error" && row[3] == "cargo check")
    );
    assert!(cargo_status(&platform, "Check source errors"));
    let result = cargo_result(&mut platform, retrowork_projects::VIEW_PROBLEMS);
    let ViewContent::TableText(table, _) = result else {
        panic!("expected retained diagnostics in Problems");
    };
    assert!(table.rows.iter().any(|row| row.cells[0] == "test error"));
}

/// Whether the Cargo status shows `text` or names it in its detail.
fn cargo_status(platform: &Platform, text: &str) -> bool {
    platform
        .contributions()
        .status_entries(platform.shell())
        .any(|(id, label, _)| {
            id == Some("status.cargo")
                && (label.text.contains(text)
                    || label.detail.is_some_and(|detail| detail.contains(text)))
        })
}

fn cargo_result(platform: &mut Platform, view: &'static str) -> ViewContent {
    let view = ViewId::literal(view);
    platform
        .execute(&CommandId::literal("projects.show-cargo-status"), None)
        .unwrap();
    assert!(platform.shell().is_view_shown(view.as_str()));
    platform.view_content(&view).unwrap()
}

#[test]
fn a_closed_workspace_edit_qualifies_the_last_success_after_commit_and_undo() {
    use retrowork_platform::workspace_edit::{Captured, FileImage, How, Target, WorkspaceEdit};

    const SOON: Duration = Duration::from_secs(20);

    let folder = cursor_package("pub fn original() {}\n");
    let root = folder.path().canonicalize().unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let check = CommandId::literal(CARGO_CHECK);
    platform.execute(&check, None).unwrap();
    settle(&mut platform, "the original saved sources pass", |p| {
        cargo_status(p, "Check passed")
    });
    let source = root.join("src/lib.rs");
    let captured = Captured::read(here().files(), source.clone(), 1024);
    let target = Target::new(platform.shell(), captured).unwrap();
    let image = FileImage::new("pub fn changed() {}\n".into());
    let change = target.change(Some(image), Vec::new(), None).unwrap();
    let edit = WorkspaceEdit::new(vec![change]).unwrap();
    let changed = platform.carry_out(edit, How::default(), SOON);
    assert_eq!(changed.result, Ok(1));
    assert!(cargo_status(&platform, "saved sources changed"));
    assert_eq!(
        fs::read_to_string(&source).unwrap(),
        "pub fn changed() {}\n"
    );

    platform.execute(&check, None).unwrap();
    settle(&mut platform, "the new saved sources pass", |p| {
        cargo_status(p, "Cargo: Check passed") && !cargo_status(p, "saved sources changed")
    });
    let undo = How {
        undo: true,
        ..How::default()
    };
    let undone = platform.carry_out(changed.edit, undo, SOON);
    assert_eq!(undone.result, Ok(1));
    assert!(cargo_status(&platform, "saved sources changed"));
}

#[test]
fn saving_an_included_file_qualifies_the_preceding_check_and_refreshes_automatic_checks() {
    let folder =
        cursor_package("pub const DATA: &[u8; 3] = include_bytes!(\"payload file.txt\");\n");
    let root = folder.path().canonicalize().unwrap();
    let payload = root.join("src/payload file.txt");
    fs::write(&payload, "abc").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    platform
        .execute(&CommandId::literal(CARGO_CHECK), None)
        .unwrap();
    settle(
        &mut platform,
        "the checked target includes the three-byte payload",
        |p| cargo_status(p, "Check passed"),
    );
    let document = open(&mut platform, &payload);
    let session = platform
        .shell()
        .document(document)
        .unwrap()
        .provider
        .session()
        .unwrap();
    edit_policy_source(&mut platform, document, "abcd");
    assert!(cargo_status(&platform, "unsaved changes"));
    save_policy_source(&mut platform, document, &session, "abcd");
    assert!(cargo_status(&platform, "saved sources changed"));

    save_policy_source(&mut platform, document, &session, "abc");
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(
        &mut platform,
        "the automatic check records its inputs",
        |p| {
            cargo_status(p, "Check passed")
                && cargo_status(p, "all targets")
                && !cargo_status(p, "saved sources changed")
        },
    );
    save_policy_source(&mut platform, document, &session, "abcd");
    checked(&mut platform, "cargo check", "mismatched types");
    assert!(cargo_status(&platform, "Check source errors"));
    save_policy_source(&mut platform, document, &session, "abc");
    settle(
        &mut platform,
        "the corrected included file is checked",
        |p| cargo_status(p, "Cargo: Check passed") && !cargo_status(p, "saved sources changed"),
    );
}

#[test]
fn saving_only_an_included_file_recovers_from_the_first_failed_check() {
    let folder = cursor_package("pub const DATA: &[u8; 3] = include_bytes!(\"payload.txt\");\n");
    let root = folder.path().canonicalize().unwrap();
    let payload = root.join("src/payload.txt");
    fs::write(&payload, "abcd").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    checked(&mut platform, "cargo check", "mismatched types");
    assert!(cargo_status(&platform, "Cargo: Check source errors"));

    let document = open(&mut platform, &payload);
    let session = active(&platform).1.unwrap();
    save_policy_source(&mut platform, document, &session, "abc");
    settle(
        &mut platform,
        "the correction alone triggers a passing check",
        |p| cargo_status(p, "Cargo: Check passed"),
    );
}

#[test]
fn saving_a_diagnosed_external_module_retries_after_an_independent_target_passes() {
    let folder = tempfile::tempdir().unwrap();
    let parent = folder.path().canonicalize().unwrap();
    let root = parent.join("app");
    fs::create_dir_all(root.join(".retrowork")).unwrap();
    fs::write(
        root.join(".retrowork/project.toml"),
        "version = 1\nname = \"app\"\nprovider = \"cargo\"\n",
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
         [[bin]]\nname = \"app\"\npath = \"../shared.rs\"\n\
         [[bin]]\nname = \"independent\"\npath = \"independent.rs\"\n",
    )
    .unwrap();
    fs::write(parent.join("shared.rs"), "mod helper;\nfn main() {}\n").unwrap();
    fs::write(root.join("independent.rs"), "fn main() {}\n").unwrap();
    let helper = parent.join("helper.rs");
    fs::write(&helper, "const _: u8 = \"wrong\";\n").unwrap();

    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    checked(&mut platform, "cargo check", "mismatched types");
    assert!(
        problem_rows(&platform)
            .iter()
            .any(|row| row[2].contains("helper.rs"))
    );
    assert!(cargo_status(&platform, "Cargo: Check source errors"));

    let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
    workspace
        .set_scope(Scope::Target {
            unit: "app".into(),
            target: "bin:independent".into(),
        })
        .unwrap();
    platform
        .execute(&CommandId::literal(CARGO_CHECK), None)
        .unwrap();
    settle(&mut platform, "the independent binary passes", |p| {
        cargo_status(p, "Check passed · app · bin independent")
    });
    assert!(!cargo_status(&platform, "Check source errors"));

    let document = open(&mut platform, &helper);
    let session = active(&platform).1.unwrap();
    save_policy_source(&mut platform, document, &session, "const _: u8 = 42;\n");
    settle(
        &mut platform,
        "the external module correction is checked",
        |p| {
            cargo_status(p, "Check passed · app workspace, all targets")
                && !cargo_status(p, "saved sources changed")
        },
    );
}

#[test]
fn saves_beyond_the_discovery_limit_resolve_the_nested_package_before_checking() {
    let folder = cursor_package("");
    let root = folder.path().canonicalize().unwrap();
    let manifest = root.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!("{original}\n[workspace]\nexclude = [\"deep/excluded\"]\n"),
    )
    .unwrap();
    // The bounded breadth-first walk cannot enqueue grandchildren when this layer fills its queue.
    for index in 0..1_024 {
        fs::create_dir(root.join(format!("sibling-{index}"))).unwrap();
    }
    let excluded = root.join("deep/excluded");
    fs::create_dir_all(excluded.join("src")).unwrap();
    fs::write(
        excluded.join("Cargo.toml"),
        "[package]\nname = \"excluded\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let foreign = excluded.join("src/lib.rs");
    fs::write(&foreign, "").unwrap();
    let unlisted = root.join("deep/outer/unlisted.rs");
    fs::create_dir_all(unlisted.parent().unwrap()).unwrap();
    fs::write(&unlisted, "").unwrap();

    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(&mut platform, "the outer package is checked", |p| {
        cargo_status(p, "Cargo: Check passed")
    });

    let document = open(&mut platform, &foreign);
    let session = active(&platform).1.unwrap();
    edit_policy_source(&mut platform, document, "const _: u8 = \"wrong\";\n");
    assert!(!cargo_status(&platform, "unsaved changes"));
    let mark = platform.shell().trace().last_seq();
    save_policy_source(
        &mut platform,
        document,
        &session,
        "const _: u8 = \"wrong\";\n",
    );
    settle(
        &mut platform,
        "the save is resolved against the excluded package",
        |p| {
            p.shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "project.cargo_save_resolved")
        },
    );
    assert!(cargo_status(&platform, "Cargo: Check passed"));
    assert!(!cargo_status(&platform, "saved sources changed"));
    assert!(
        !platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| event.kind == "rust.check.started")
    );

    let document = open(&mut platform, &unlisted);
    let session = active(&platform).1.unwrap();
    edit_policy_source(&mut platform, document, "// within the outer package\n");
    settle(
        &mut platform,
        "the unscanned outer input qualifies the result",
        |p| cargo_status(p, "unsaved changes"),
    );
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_RELOAD),
            None,
        )
        .unwrap();
    settle(
        &mut platform,
        "an unchanged discovery reloads the workspace",
        |p| {
            assert!(
                cargo_status(p, "unsaved changes"),
                "dirty qualification disappeared during reload"
            );
            p.shell().status().starts_with("Reloaded ")
        },
    );
    save_policy_source(
        &mut platform,
        document,
        &session,
        "// within the outer package\n",
    );
    settle(&mut platform, "the outer save triggers a recheck", |p| {
        let events = p.shell().trace().since(mark);
        events
            .iter()
            .any(|event| event.kind == "rust.check.published")
            && cargo_status(p, "Cargo: Check passed")
            && !cargo_status(p, "saved sources changed")
    });
    assert_eq!(
        platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .filter(|event| event.kind == "rust.check.started")
            .count(),
        1
    );
}

fn package_with_capped_inputs(module_attribute: &str) -> tempfile::TempDir {
    use std::fmt::Write as _;

    let folder = cursor_package("");
    let root = folder.path().canonicalize().unwrap();
    let sources = root.join("src");
    let mut rust = format!("{module_attribute}\nmod assets {{\n");
    for index in 0..8_200 {
        let name = format!("p{index:04}.txt");
        fs::write(sources.join(&name), "a").unwrap();
        writeln!(rust, "const _: &[u8; 1] = include_bytes!(\"{name}\");").unwrap();
    }
    rust.push_str("}\n");
    fs::write(sources.join("lib.rs"), rust).unwrap();
    folder
}

fn cargo_inputs_incomplete(platform: &Platform) -> bool {
    platform
        .contributions()
        .status_entries(platform.shell())
        .any(|(id, label, _)| {
            id == Some("status.cargo")
                && label
                    .detail
                    .is_some_and(|detail| detail.contains("input list is incomplete"))
        })
}

#[test]
fn an_included_file_beyond_the_input_limit_still_qualifies_and_refreshes_a_check() {
    let folder = package_with_capped_inputs("");
    let root = folder.path().canonicalize().unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(
        &mut platform,
        "Cargo checks the target with a capped input list",
        |p| cargo_status(p, "Cargo: Check passed"),
    );
    assert!(cargo_inputs_incomplete(&platform));

    let document = open(&mut platform, &root.join("src/p8199.txt"));
    let session = active(&platform).1.unwrap();
    edit_policy_source(&mut platform, document, "ab");
    assert!(cargo_status(&platform, "unsaved changes"));
    save_policy_source(&mut platform, document, &session, "ab");
    assert!(cargo_status(&platform, "saved sources changed"));
    checked(&mut platform, "cargo check", "mismatched types");
}

#[test]
fn a_complete_automatic_check_cannot_hide_omitted_foreground_inputs() {
    let folder = package_with_capped_inputs("#[cfg(not(debug_assertions))]");
    let root = folder.path().canonicalize().unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(&mut platform, "the automatic Debug check passes", |p| {
        cargo_status(p, "Check passed") && cargo_status(p, "all targets · Debug")
    });
    assert!(!cargo_inputs_incomplete(&platform));
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
            Some(&json!({"name": "Release"})),
        )
        .unwrap();
    platform
        .execute(&CommandId::literal(CARGO_CHECK), None)
        .unwrap();
    settle(&mut platform, "the foreground Release check passes", |p| {
        cargo_status(p, "Cargo: Check passed") && cargo_status(p, "workspace · Release")
    });
    assert!(cargo_inputs_incomplete(&platform));
    let document = open(&mut platform, &root.join("src/p8199.txt"));
    let session = active(&platform).1.unwrap();
    edit_policy_source(&mut platform, document, "ab");
    assert!(cargo_status(&platform, "unsaved changes"));
    save_policy_source(&mut platform, document, &session, "ab");
    assert!(cargo_status(&platform, "saved sources changed"));
    checked(&mut platform, "cargo check", "mismatched types");
}

#[test]
fn changing_profiles_checks_saves_of_newly_enabled_inputs() {
    let folder = cursor_package(
        "#[cfg(not(debug_assertions))]\nconst _: &[u8; 1] = include_bytes!(\"payload.txt\");\n",
    );
    let root = folder.path().canonicalize().unwrap();
    let asset = root.join("src/payload.txt");
    fs::write(&asset, "a").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(&mut platform, "the automatic Debug check passes", |p| {
        cargo_status(p, "Cargo: Check passed")
    });
    assert!(!cargo_inputs_incomplete(&platform));
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
            Some(&json!({"name": "Release"})),
        )
        .unwrap();
    let document = open(&mut platform, &asset);
    let session = active(&platform).1.unwrap();
    save_policy_source(&mut platform, document, &session, "ab");
    checked(&mut platform, "cargo check", "mismatched types");
    assert!(cargo_status(&platform, "Cargo: Check source errors"));
}

#[test]
fn a_cancelled_check_preparation_explains_the_launch_that_never_started() {
    let folder = cursor_package("pub fn original() {}\n");
    let root = folder.path().canonicalize().unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    platform
        .execute(&CommandId::literal(retrowork_projects::COMMAND_BUILD), None)
        .unwrap();
    settle(&mut platform, "the build passes", |p| {
        cargo_status(p, "Build passed")
    });

    let source = root.join("src/lib.rs");
    let document = open(&mut platform, &source);
    let session = platform
        .shell()
        .document(document)
        .unwrap()
        .provider
        .session()
        .unwrap();
    session.edit("pub fn saved_first() {}\n".into());
    let save = session.save().unwrap();
    session.edit("pub fn saved_on_retry() {}\n".into());
    let check = CommandId::literal(CARGO_CHECK);
    platform.execute(&check, None).unwrap();
    settle(&mut platform, "the launch is waiting for saves", |p| {
        p.shell().status().starts_with("Waiting for files")
    });
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(retrowork_projects::COMMAND_STOP), None)
        .unwrap();
    assert!(cargo_status(&platform, "Check cancelled"));
    let ViewContent::Text(result) = cargo_result(&mut platform, retrowork_projects::VIEW_OUTPUT)
    else {
        panic!("expected cancelled preparation output");
    };
    assert!(
        result
            .header
            .unwrap()
            .text
            .starts_with("Check cancelled · sample")
    );
    assert!(result.lines.iter().any(|line| line.text == "Launch stopped while waiting for saves. Cargo never started."));
    let view = ViewId::literal(retrowork_projects::VIEW_OUTPUT);
    assert!(platform.activate_view(&view));
    let Some(ViewContent::Text(live)) = platform.view_content(&view) else {
        panic!("expected live build output after choosing it");
    };
    assert!(live.header.unwrap().text.contains("Build"));

    finish_save(&mut platform, save, source);
    assert!(
        !platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| event.kind == "task.started")
    );

    platform.execute(&check, None).unwrap();
    settle(&mut platform, "the retry passes", |p| {
        cargo_status(p, "Check passed")
    });
    assert!(!cargo_status(&platform, "Check cancelled"));
}

#[test]
fn an_unresolved_save_releases_cargo_for_another_workspace() {
    use std::sync::{Mutex, mpsc};

    let first = cursor_package("");
    let second = cursor_package("");
    let (entered, started) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let resume = Mutex::new(resume);
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(DiscoveryCargo(Arc::new(move |project| {
            if fs::remove_file(project.root.join(".retrowork/hold-refresh")).is_ok() {
                entered.send(()).unwrap();
                let _ = resume.lock().unwrap().recv_timeout(Duration::from_secs(90));
            }
        })))
        .module(LanguageServerModule)
        .module(RustModule)
        .build();
    open_project(&mut platform, second.path());
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(&mut platform, "the second workspace passes", |p| {
        cargo_status(p, "Cargo: Check passed")
    });

    open_project(&mut platform, first.path());
    fs::write(first.path().join(".retrowork/hold-refresh"), "").unwrap();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_RELOAD),
            None,
        )
        .unwrap();
    settle(
        &mut platform,
        "the first workspace holds its discovery worker",
        |_| started.try_recv().is_ok(),
    );
    let nested = first.path().join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(
        nested.join("Cargo.toml"),
        "[package]\nname='nested'\nversion='0.1.0'\n",
    )
    .unwrap();
    let source = nested.join("lib.rs");
    fs::write(&source, "").unwrap();
    open_policy(&mut platform);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    fs::write(&source, "// saved during the check\n").unwrap();
    platform.shell_mut().document_save_finished(source, true);
    platform.flush_requests().unwrap();
    settle(
        &mut platform,
        "the first check exits with an unresolved save",
        |p| cargo_status(p, "awaiting source ownership"),
    );
    assert!(!cargo_status(&platform, "Check passed"));

    open_project(&mut platform, second.path());
    let (doc, session) = open_policy_source(&mut platform, second.path());
    save_policy_source(
        &mut platform,
        doc,
        &session,
        "compile_error!(\"second workspace\");",
    );
    checked(&mut platform, "cargo check", "second workspace");
    assert!(cargo_status(&platform, "Cargo: Check source errors"));
    save_policy_source(&mut platform, doc, &session, "pub fn corrected() {}\n");
    settle(
        &mut platform,
        "the second workspace passes its recheck",
        |p| cargo_status(p, "Cargo: Check passed") && !cargo_status(p, "saved sources changed"),
    );

    open_project(&mut platform, first.path());
    assert!(cargo_status(&platform, "awaiting source ownership"));
    assert!(!cargo_status(&platform, "Check passed"));
    let mark = platform.shell().trace().last_seq();
    release.send(()).unwrap();
    settle(
        &mut platform,
        "the nested package save releases the original verdict",
        |p| cargo_status(p, "Cargo: Check passed"),
    );
    let events = platform.shell().trace().since(mark);
    assert!(
        events
            .iter()
            .any(|event| event.kind == "rust.check.published")
    );
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "rust.check.started")
    );
}

#[test]
fn saving_a_shared_target_checks_both_projects_but_an_excluded_package_checks_neither() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().canonicalize().unwrap();
    let first = parent.join("first");
    let second = parent.join("second");
    for (root, name) in [(&first, "first"), (&second, "second")] {
        fs::create_dir_all(root.join(".retrowork")).unwrap();
        fs::write(
            root.join(".retrowork/project.toml"),
            format!("version = 1\nname = \"{name}\"\nprovider = \"cargo\"\n"),
        )
        .unwrap();
        fs::write(root.join("Cargo.toml"), format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[[bin]]\nname = \"{name}\"\npath = \"../shared.rs\"\n[workspace]\nexclude = [\"excluded\"]\n"
        )).unwrap();
    }
    let excluded = first.join("excluded");
    fs::create_dir_all(excluded.join("src")).unwrap();
    fs::write(
        excluded.join("Cargo.toml"),
        "[package]\nname = \"excluded\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let foreign = excluded.join("src/lib.rs");
    fs::write(&foreign, "pub fn excluded() {}\n").unwrap();
    let shared = parent.join("shared.rs");
    fs::write(&shared, "fn main() {}\n").unwrap();
    let mut platform = platform();
    let publications = |p: &Platform| {
        p.shell()
            .trace()
            .since(0)
            .iter()
            .filter(|event| event.kind == "rust.check.published")
            .count()
    };
    for (index, root) in [&first, &second].into_iter().enumerate() {
        open_project(&mut platform, root);
        open_policy(&mut platform);
        activate_policy(&mut platform, "check-cargo");
        activate_policy(&mut platform, "enable");
        settle(
            &mut platform,
            "the initial saved sources are checked",
            |p| publications(p) == index + 1,
        );
    }
    let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
    assert!(
        workspace
            .cargo_projects_for_source(&foreign, &[])
            .is_empty()
    );
    assert_eq!(workspace.cargo_projects_for_source(&shared, &[]).len(), 2);
    let save = |platform: &mut Platform, file: &Path, text: &str| {
        let document = open(platform, file);
        let session = platform
            .shell()
            .document(document)
            .unwrap()
            .provider
            .session()
            .unwrap();
        save_policy_source(platform, document, &session, text);
    };
    let mark = platform.shell().trace().last_seq();
    open_project(&mut platform, &first);
    let document = open(&mut platform, &foreign);
    let session = platform
        .shell()
        .document(document)
        .unwrap()
        .provider
        .session()
        .unwrap();
    edit_policy_source(&mut platform, document, "pub fn excluded() {} // edited\n");
    assert!(cargo_status(&platform, "Cargo: Check passed"));
    // Rendering uses the published discovery state before the next watcher update.
    let manifest = excluded.join("Cargo.toml");
    let original = fs::read(&manifest).unwrap();
    fs::remove_file(&manifest).unwrap();
    assert!(!cargo_status(&platform, "unsaved changes"));
    fs::write(&manifest, original).unwrap();
    save_policy_source(
        &mut platform,
        document,
        &session,
        "pub fn excluded() {} // edited\n",
    );
    assert!(!cargo_status(&platform, "saved sources changed"));
    assert!(
        !platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| event.kind == "rust.check.started")
    );
    save(
        &mut platform,
        &shared,
        "fn main() { let _x: u8 = \"wrong\"; }\n",
    );
    settle(
        &mut platform,
        "both projects finish checking the shared target",
        |p| publications(p) == 4,
    );
    assert_eq!(
        platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .filter(|event| event.kind == "rust.check.started")
            .count(),
        2
    );
    assert!(cargo_status(&platform, "Check source errors"));
}

/// The severity, message, place and tool of each row in Problems.
fn problem_rows(platform: &Platform) -> Vec<Vec<String>> {
    let Some(ViewContent::TableText(table, _)) =
        platform.view_content(&ViewId::literal(retrowork_projects::VIEW_PROBLEMS))
    else {
        panic!("missing Problems table");
    };
    (table.rows.iter())
        .map(|row| match row.kind {
            Some(RowKind::Problem(severity)) => std::iter::once(severity.label().to_owned())
                .chain(row.cells.clone())
                .collect(),
            _ => panic!("not a problem: {row:?}"),
        })
        .collect()
}

fn checked(platform: &mut Platform, tool: &str, message: &str) {
    settle(platform, message, |platform| {
        problem_rows(platform)
            .iter()
            .any(|row| row[1].contains(message) && row[3] == tool)
    });
}

#[test]
fn check_on_save_replaces_results_and_respects_the_selected_tool() {
    let fixture = policy_fixture();
    let root = fixture.path().canonicalize().unwrap();
    let cargo_home = root.join("competing-cargo");
    fs::create_dir_all(cargo_home.join("bin")).unwrap();
    let competitor = cargo_home.join("bin/cargo-clippy");
    let marker = root.join("selected-wrong-clippy");
    fs::write(
        &competitor,
        format!(
            "#!/bin/sh\n: > {}\nexit 1\n",
            retrowork_host::task::shell_word(marker.to_str().unwrap())
        ),
    )
    .unwrap();
    fs::set_permissions(&competitor, fs::Permissions::from_mode(0o700)).unwrap();
    let config = root.join(".retrowork/project.toml");
    fs::write(
        &config,
        format!(
            "{}\n[[build]]\nname = \"Debug\"\n[build.environment]\nCARGO_HOME = {}\n",
            fs::read_to_string(&config).unwrap(),
            json!(cargo_home),
        ),
    )
    .unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    let (document, session) = open_policy_source(&mut platform, &root);
    let original = session.text().to_string();
    let broken = format!("{original}\npub const BAD: u8 = \"wrong\";\n");
    save_policy_source(&mut platform, document, &session, &broken);
    let starts = |platform: &Platform| {
        platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .filter(|event| event.kind == "rust.check.started")
            .count()
    };
    assert_eq!(starts(&platform), 0);

    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    checked(&mut platform, "cargo check", "mismatched types");
    assert_eq!(starts(&platform), 1);
    assert_eq!(
        problem_rows(&platform)
            .iter()
            .filter(|row| row[3] == "cargo check" && row[1] == "mismatched types")
            .count(),
        1
    );
    assert!(
        session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo check" && mark.end > mark.start)
    );
    assert!(
        !problem_rows(&platform)
            .iter()
            .any(|row| row[1].contains("len()"))
    );

    save_policy_source(&mut platform, document, &session, &original);
    settle(
        &mut platform,
        "the clean check replacing the compiler error",
        |platform| {
            !problem_rows(platform)
                .iter()
                .any(|row| row[3] == "cargo check")
        },
    );
    assert!(
        !session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo check")
    );

    activate_policy(&mut platform, "check-clippy");
    activate_policy(&mut platform, "enable");
    let warning = "pub fn nonempty(items: &[u8]) -> bool { items.len() > 0 }";
    let long_line = format!("{warning} // {}\n", "x".repeat(20 * 1024));
    save_policy_source(&mut platform, document, &session, &long_line);
    checked(&mut platform, "cargo clippy", "length comparison to zero");
    assert!(!marker.exists());
    assert!(
        session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo clippy")
    );
    assert!(
        !problem_rows(&platform)
            .iter()
            .any(|row| row[3] == "cargo check")
    );

    let oversized = "x".repeat(retrowork_host::task::MAX_STDOUT_RECORD_BYTES + 1);
    let source = format!(
        "pub fn oversized(items: &[u8]) -> bool {{ items.len() > 0 }} // {oversized}\n{warning}\n"
    );
    save_policy_source(&mut platform, document, &session, &source);
    checked(
        &mut platform,
        "cargo clippy",
        "Cargo diagnostics are incomplete",
    );
    assert!(
        session
            .diagnostics()
            .iter()
            .any(|mark| { mark.source == "cargo clippy" && mark.start.line == 2 })
    );
    activate_policy(&mut platform, "check-off");
    assert!(
        !problem_rows(&platform)
            .iter()
            .any(|row| row[3] == "cargo clippy")
    );
    assert!(
        !session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo clippy")
    );
}

#[test]
fn saving_a_sibling_workspace_member_marks_its_editor_until_checks_are_disabled() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap().join("workspace");
    let member = root.with_file_name("member");
    fs::create_dir_all(root.join(".retrowork")).unwrap();
    fs::create_dir_all(member.join("src")).unwrap();
    fs::write(
        root.join(".retrowork/project.toml"),
        "version = 1\nname = \"siblings\"\nprovider = \"cargo\"\n",
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"../member\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"sibling\"\nversion = \"0.1.0\"\nedition = \"2024\"\nworkspace = \"../workspace\"\n\n[[bin]]\nname = \"external\"\npath = \"../external.rs\"\n",
    ).unwrap();
    let file = member.join("src/lib.rs");
    fs::write(&file, "pub const VALUE: u8 = 42;\n").unwrap();

    fs::write(root.with_file_name("external.rs"), "fn main() {}\n").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
    assert_eq!(
        workspace.project().unwrap().units[0].manifest,
        member.join("Cargo.toml")
    );
    open_policy(&mut platform);
    let (document, session) = open_policy_source(&mut platform, &member);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    save_policy_source(
        &mut platform,
        document,
        &session,
        "pub const VALUE: u8 = \"wrong\";\n",
    );

    checked(&mut platform, "cargo check", "mismatched types");
    assert!(
        problem_rows(&platform)
            .iter()
            .any(|row| { row[3] == "cargo check" && row[2].starts_with(file.to_str().unwrap()) })
    );
    assert!(
        session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo check")
    );
    activate_policy(&mut platform, "check-off");
    assert!(
        !session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo check")
    );
    assert!(
        !problem_rows(&platform)
            .iter()
            .any(|row| row[3] == "cargo check")
    );

    // Cargo must compile the library before it reaches the external binary.
    save_policy_source(
        &mut platform,
        document,
        &session,
        "pub const VALUE: u8 = 42;\n",
    );
    let external = root.with_file_name("external.rs");
    let external_source = "fn main() { let _value: u8 = \"external check\"; }\n";
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        external.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    settle(&mut platform, "the external target is open", |p| {
        p.shell()
            .active_document()
            .is_some_and(|tab| tab.provider.session().is_some())
    });
    let tab = platform.shell().active_document().unwrap();
    let id = tab.id;
    let external_session = tab.provider.session().unwrap();
    assert_eq!(
        workspace
            .cargo_projects_for_source(&external, &[])
            .iter()
            .map(|project| &project.root)
            .collect::<Vec<_>>(),
        [&root]
    );
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    save_policy_source(&mut platform, id, &external_session, external_source);
    settle(
        &mut platform,
        "the saved external target is checked by its workspace",
        |p| {
            problem_rows(p).iter().any(|row| {
                row[1].contains("mismatched types")
                    && row[2].contains("external.rs")
                    && row[3] == "cargo check"
            })
        },
    );
    assert!(
        external_session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo check")
    );
    activate_policy(&mut platform, "check-off");
    assert!(
        !external_session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo check")
    );
    assert!(
        !problem_rows(&platform)
            .iter()
            .any(|row| row[3] == "cargo check")
    );
}

#[test]
fn checks_reuse_what_they_built_also_after_a_restart() {
    let fixture = policy_fixture();
    let root = fixture.path().canonicalize().unwrap();
    let script = root.join("build.rs");
    let source = fs::read_to_string(&script).unwrap();
    fs::write(
        script,
        source.replace(
            "fn main() {",
            r#"fn main() {
    use std::io::Write;
    println!("cargo:rerun-if-changed=build.rs");
    let mut runs = fs::OpenOptions::new().create(true).append(true).open("build-script-runs").unwrap();
    writeln!(runs, "{}", env::var("OUT_DIR").unwrap()).unwrap();
"#,
        ),
    )
    .unwrap();

    let state = tempfile::tempdir().unwrap();
    let mut platform = platform_with_state(state.path());
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    let (document, session) = open_policy_source(&mut platform, &root);
    let original = session.text().to_string();
    let check = |platform: &mut Platform, comment: &str| {
        let mark = platform.shell().trace().last_seq();
        save_policy_source(
            platform,
            document,
            &session,
            &format!("{original}\n// {comment}\n"),
        );
        settle(platform, "the check publishes its result", |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "rust.check.published")
        });
        assert!(
            !problem_rows(platform)
                .iter()
                .any(|row| row[3] == "cargo check" && row[0] == "error")
        );
    };
    let runs = || fs::read_to_string(root.join("build-script-runs")).unwrap();
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(&mut platform, "the initial check publishes", |platform| {
        platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "rust.check.published")
    });
    let first = runs();
    let output = Path::new(first.trim());
    assert!(output.join("generated.rs").is_file());

    check(&mut platform, "first save");
    check(&mut platform, "second save");
    assert_eq!(runs(), first, "the unchanged build script ran again");
    assert!(output.join("generated.rs").is_file());

    let mark = platform.shell().trace().last_seq();
    activate_policy(&mut platform, "check-off");
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    let published = |platform: &Platform| {
        let events = platform.shell().trace().since(mark);
        (events.iter()).any(|event| event.kind == "rust.check.published")
    };
    settle(&mut platform, "checks that are on again", published);
    quit(platform);

    let mut platform = platform_with_state(state.path());
    settle(&mut platform, "the check after a restart", |platform| {
        cargo_status(platform, "Cargo: Check passed")
    });
    assert_eq!(runs(), first, "a later check built everything again");
}

#[test]
fn a_new_save_cancels_the_running_check_and_replaces_the_pending_check() {
    if std::env::var_os("RUSTUP_TOOLCHAIN").is_some() {
        // Cargo can pass its own override to test binaries. The fixture
        // exercises selection from a toolchain file in a separate process.
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_new_save_cancels_the_running_check_and_replaces_the_pending_check",
            ])
            .env_remove("RUSTUP_TOOLCHAIN")
            .env_remove("RUSTUP_TOOLCHAIN_SOURCE")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let fixture = policy_fixture();
    let root = fixture.path().canonicalize().unwrap();
    let toolchain = root.join("tools");
    let tools = toolchain.join("bin");
    let output = std::process::Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let sysroot = String::from_utf8(output.stdout).unwrap();
    let sysroot = Path::new(sysroot.trim());
    fs::create_dir_all(&tools).unwrap();
    for entry in fs::read_dir(sysroot.join("bin")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "cargo" {
            std::os::unix::fs::symlink(entry.path(), tools.join(entry.file_name())).unwrap();
        }
    }
    std::os::unix::fs::symlink(sysroot.join("lib"), toolchain.join("lib")).unwrap();
    fs::write(
        root.join("rust-toolchain.toml"),
        format!(
            "[toolchain]\npath = {}\n",
            serde_json::to_string(&toolchain).unwrap()
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink(sysroot.join("bin/cargo"), tools.join("real-cargo")).unwrap();
    let wrapper = tools.join("cargo");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
REAL_CARGO="${0%/*}/real-cargo"
if [ "$1" = check ]; then
    for arg do
        case "$arg" in --target-dir=*) printf '%s\n' "${arg#*=}" >> check-artifacts ;; esac
    done
fi
if [ "$1" = check ] && [ -e hold-check ]; then
    trap '' TERM
    printf '%s\n' "$$" > held-check-pid
    RETROWORK_HELD_CHECK=1 "$REAL_CARGO" "$@" &
    child=$!
    while [ -e hold-check ]; do sleep 0.03; done
    wait "$child"
    exit $?
fi
if [ "$1" = check ] && [ -e hold-after-error ]; then
    trap '' TERM
    "$REAL_CARGO" "$@"
    result=$?
    while [ -e hold-after-error ]; do sleep 0.03; done
    exit "$result"
fi
exec "$REAL_CARGO" "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let configuration = root.join(".retrowork/project.toml");
    fs::write(
        &configuration,
        format!(
            "{}\n[[build]]\nname = \"Debug\"\ncargo-arguments = [\"--target-dir=target/own\"]\n",
            fs::read_to_string(&configuration).unwrap(),
        ),
    )
    .unwrap();
    let build_script = root.join("build.rs");
    let source = fs::read_to_string(&build_script).unwrap();
    fs::write(
        &build_script,
        source.replace(
            "    fs::write(",
            r#"    if std::env::var_os("RETROWORK_HELD_CHECK").is_some() {
        println!("cargo:rerun-if-changed=hold-check");
        if PathBuf::from("hold-check").exists() {
            assert!(std::process::Command::new("sh")
                .args(["-c", "touch checking; while [ -e hold-check ]; do sleep 0.03; done"])
                .status().unwrap().success());
        }
    }
    fs::write("#,
        ),
    )
    .unwrap();
    fs::write(root.join("hold-check"), "").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    open_policy(&mut platform);
    let (document, session) = open_policy_source(&mut platform, &root);
    let original = session.text().to_string();
    let trace = |platform: &Platform, kind: &str| {
        platform
            .shell()
            .trace()
            .since(0)
            .into_iter()
            .filter(|event| event.kind == kind)
            .map(|event| event.detail)
            .collect::<Vec<_>>()
    };

    save_policy_source(
        &mut platform,
        document,
        &session,
        &format!("{original}\n// first check\n"),
    );
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(
        &mut platform,
        "the check holding its build directory lock",
        |_| root.join("checking").exists(),
    );
    let directories = || {
        fs::read_to_string(root.join("check-artifacts"))
            .unwrap()
            .lines()
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    };
    assert!(directories()[0].is_dir());

    platform
        .execute(&CommandId::literal(retrowork_projects::COMMAND_BUILD), None)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while trace(&platform, "task.finished").is_empty() {
        assert!(
            Instant::now() < deadline,
            "Build waited on the automatic check"
        );
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    assert!(trace(&platform, "task.finished")[0].contains("succeeded"));
    assert!(root.join("target/own/debug").is_dir());
    assert!(directories()[0].is_dir());
    assert!(trace(&platform, "rust.check.published").is_empty());

    for message in ["first pending", "second pending", "latest check"] {
        let text = format!("{original}\ncompile_error!(\"{message}\");\n");
        save_policy_source(&mut platform, document, &session, &text);
    }
    assert_eq!(trace(&platform, "rust.check.started").len(), 1);
    fs::remove_file(root.join("hold-check")).unwrap();
    checked(&mut platform, "cargo check", "latest check");
    assert_eq!(trace(&platform, "rust.check.cancelled").len(), 1);
    assert_eq!(trace(&platform, "rust.check.started").len(), 2);
    assert_eq!(trace(&platform, "rust.check.published").len(), 1);
    let directories = directories();
    assert_eq!(directories.len(), 2);
    assert_eq!(directories[0], directories[1]);
    assert!(directories[0].is_dir());
    assert!(
        session
            .diagnostics()
            .iter()
            .any(|mark| mark.source == "cargo check")
    );

    fs::remove_file(root.join("checking")).unwrap();
    fs::write(root.join("hold-check"), "").unwrap();
    save_policy_source(
        &mut platform,
        document,
        &session,
        &format!("{original}\n// hold during disable\n"),
    );
    settle(&mut platform, "the next check is held", |_| {
        root.join("checking").exists()
    });
    let pid = fs::read_to_string(root.join("held-check-pid")).unwrap();
    let leader = Path::new("/proc").join(pid.trim());
    activate_policy(&mut platform, "check-off");
    let cancelled = |p: &Platform| {
        p.contributions().status_items(p.shell()).any(|label| {
            label.starts_with("Cargo: Check cancelled") && label.contains("Last Build passed")
        })
    };
    assert!(cancelled(&platform));
    assert!(leader.is_dir());
    assert!(directories[0].is_dir());
    fs::remove_file(root.join("hold-check")).unwrap();
    settle(&mut platform, "the stopped check ends", |_| {
        !leader.exists()
    });
    assert!(cancelled(&platform));
    assert_eq!(trace(&platform, "rust.check.published").len(), 1);

    save_policy_source(&mut platform, document, &session, &original);
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(&mut platform, "the corrected saved sources pass", |p| {
        cargo_status(p, "Cargo: Check passed")
    });
    let gate = root.join("hold-after-error");
    fs::write(&gate, "").unwrap();
    save_policy_source(
        &mut platform,
        document,
        &session,
        &format!("{original}\ncompile_error!(\"obsolete check\");\n"),
    );
    settle(
        &mut platform,
        "the still-running check reports its error",
        |p| cargo_status(p, "Check source errors · Checking"),
    );
    assert!(matches!(
        cargo_result(&mut platform, retrowork_projects::VIEW_PROBLEMS),
        ViewContent::TableText(..)
    ));
    let started = trace(&platform, "rust.check.started").len();
    // Deliver the save without pumping the inbox that will reap the cancelled check.
    session.edit(original.as_str().into());
    let save = session.save().unwrap();
    finish_save(&mut platform, save, session.path());
    assert_eq!(trace(&platform, "rust.check.started").len(), started);
    assert!(!cargo_status(&platform, "Check source errors"));
    let _ = cargo_result(&mut platform, retrowork_projects::VIEW_OUTPUT);
    fs::remove_file(gate).unwrap();
    settle(
        &mut platform,
        "the queued correction passes after cleanup",
        |p| {
            trace(p, "rust.check.started").len() == started + 1
                && cargo_status(p, "Cargo: Check passed")
                && !cargo_status(p, "saved sources changed")
        },
    );
}

/// A standalone Cargo project for cursor actions.
fn cursor_package(source: &str) -> tempfile::TempDir {
    let package = package();
    let config = package.path().join(".retrowork");
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("project.toml"),
        "version = 1\nname = \"sample\"\nprovider = \"cargo\"\n",
    )
    .unwrap();
    fs::write(package.path().join("src/lib.rs"), source).unwrap();
    package
}

#[test]
fn cursor_actions_follow_the_runnable_revision_and_server_lifecycle() {
    let package = cursor_package("fn helper() {}\n\n#[test]\nfn chosen() {}\n");
    let path = package.path().join("src/lib.rs");

    let mut platform = platform();
    open_project(&mut platform, package.path());
    let id = open(&mut platform, &path);
    let session = active(&platform).1.unwrap();
    let run = CommandId::literal("projects.run-at-cursor");
    let test = CommandId::literal("projects.test-at-cursor");
    let enabled = |platform: &Platform| {
        platform.command_disabled_reason(&run, None).is_none()
            && platform.command_disabled_reason(&test, None).is_none()
    };
    session.set_cursor(TextPoint::new(4, 6));
    settle(&mut platform, "the test runnable", enabled);

    session.set_cursor(TextPoint::new(1, 5));
    for command in [&run, &test] {
        let reason = platform.command_disabled_reason(command, None).unwrap();
        assert!(reason.contains("no runnable"), "{reason}");
    }

    session.set_cursor(TextPoint::new(4, 6));
    platform
        .execute(&CommandId::literal(COMMAND_RESTART), None)
        .unwrap();
    assert!(!enabled(&platform));
    settle(&mut platform, "the restarted server's runnable", enabled);

    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited("fn helper() {}\n\n\nfn chosen() {}\n".into()).into(),
        )
        .unwrap();
    assert!(!enabled(&platform));
    settle(&mut platform, "the non-test revision", |platform| {
        platform
            .command_disabled_reason(&test, None)
            .is_some_and(|reason| reason.contains("no runnable"))
    });
    assert!(platform.execute(&run, None).is_err());
}

#[test]
fn cursor_module_runs_exact_descendants_after_stopping_the_listing() {
    let package = cursor_package(
        r#"fn helper() {}

#[cfg(test)]
mod tests {
    #[test]
    fn passes() { println!("passing output"); }

    #[test]
    fn fails() { panic!("inside the selected module"); }
}

#[cfg(test)]
mod other {
    mod tests {
        #[test]
        fn fails() { panic!("outside the selected module"); }
    }
}
"#,
    );
    let mut platform = platform();
    open_project(&mut platform, package.path());
    open(&mut platform, &package.path().join("src/lib.rs"));
    let session = active(&platform).1.unwrap();
    let command = CommandId::literal("projects.test-at-cursor");
    let module = TextPoint::new(4, 5);
    session.set_cursor(module);
    settle(&mut platform, "the module runnable", |platform| {
        platform.command_disabled_reason(&command, None).is_none()
    });

    platform.execute(&command, None).unwrap();
    settle(&mut platform, "the test listing starts", |platform| {
        platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "task.listing-tests")
    });
    platform
        .execute(&CommandId::literal(retrowork_projects::COMMAND_STOP), None)
        .unwrap();
    settle(&mut platform, "the stopped listing finishes", |platform| {
        platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "task.finished")
    });
    assert!(
        platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .all(|event| event.kind != "task.started")
    );

    let after_stop = platform.shell().trace().since(0).last().unwrap().seq;
    session.set_cursor(TextPoint::new(1, 5));
    let last = CommandId::literal(retrowork_projects::COMMAND_RERUN_LAST);
    let described = platform.command_description(&last).unwrap();
    assert!(described.contains(" · tests with Debug"), "{described}");
    platform.execute(&last, None).unwrap();
    wait_for_module_result(&mut platform, after_stop);
    let events = platform.shell().trace().since(after_stop);
    let launch = events
        .iter()
        .find(|event| event.kind == "task.started")
        .unwrap();
    let (_, harness_args) = launch.detail.split_once(" -- ").unwrap();
    assert_eq!(
        harness_args.split_whitespace().collect::<Vec<_>>(),
        ["tests::fails", "tests::passes", "--exact"]
    );
    // `other::tests::fails` did not run.
    let results = test_results(&platform);
    assert!(
        results[0].ends_with(": 1 failed, 1 passed [failed]"),
        "{results:?}"
    );
    assert_eq!(
        results[2..],
        ["tests::fails [failed]", "tests::passes [passed]"]
    );
    // Beside each test in the source is how it ended.
    let marks = || -> Vec<(usize, GutterShape)> {
        let marks = session.gutter_marks();
        let tests = marks.iter().filter(|mark| mark.mark.kind == TEST_MARK);
        tests
            .map(|test| (test.mark.line, test.mark.shape))
            .collect()
    };
    let expected = [(6, "circle-check"), (9, "circle-x"), (16, "play")];
    let expected = expected.map(|(line, icon)| (line, GutterShape::Icon(icon)));
    settle(&mut platform, "the marks tell how it ended", |_| {
        marks() == expected
    });
}

/// The rows of Test Results that can be seen, each with its state.
fn test_results(platform: &Platform) -> Vec<String> {
    let results = ViewId::literal(retrowork_projects::VIEW_TESTS);
    let tree = platform.view_content(&results).unwrap().into_tree();
    let tree = tree.expect("a tree");
    let rows = tree.visible().into_iter();
    rows.map(|(_, node)| node.display_label()).collect()
}

fn wait_for_module_result(platform: &mut Platform, after: u64) {
    settle(platform, "the module's tests finish", |platform| {
        platform
            .shell()
            .trace()
            .since(after)
            .iter()
            .any(|event| event.kind == "task.finished")
    });
}

#[test]
fn cursor_modules_use_the_resolved_package_and_run_all_exact_batches() {
    use std::fmt::Write as _;

    let workspace = cursor_package("");
    let root = workspace.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for member in ["alpha", "beta"] {
        let package = root.join(member);
        fs::create_dir_all(package.join("tests")).unwrap();
        fs::write(
            package.join("Cargo.toml"),
            format!("[package]\nname = \"{member}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        let mut source = "mod tests {\n".to_owned();
        if member == "alpha" {
            source.push_str("#[test] fn only_alpha() {}\n");
        } else {
            // Keep the harness outcome but suppress fixture panic output.
            source.push_str(
                r#"
                fn fail() {
                    static HOOK: std::sync::Once = std::sync::Once::new();
                    HOOK.call_once(|| std::panic::set_hook(Box::new(|_| {})));
                    panic!("inside");
                }
                #[test] fn beta_000() { fail(); }
            "#,
            );
            for index in 1..129 {
                writeln!(
                    source,
                    r#"#[test] fn beta_{index:03}() {{
                        if std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/fail-all")).exists() {{
                            fail();
                        }}
                    }}"#
                ).unwrap();
            }
            source.push_str("#[test] fn beta_129() { fail(); }\n");
        }
        source.push_str(
            "}\nmod other { mod tests { #[test] fn outside() { panic!(\"outside\"); } } }\n",
        );
        fs::write(package.join("tests/checks.rs"), source).unwrap();
    }

    let mut platform = platform();
    open_project(&mut platform, root);
    for (member, command, expected) in [
        ("alpha", "projects.run-at-cursor", "1 passed"),
        ("beta", "projects.test-at-cursor", "2 failed, 128 passed"),
    ] {
        open(&mut platform, &root.join(member).join("tests/checks.rs"));
        active(&platform)
            .1
            .unwrap()
            .set_cursor(TextPoint::new(1, 5));
        let command = CommandId::literal(command);
        settle(
            &mut platform,
            "the integration target's module runnable",
            |platform| platform.command_disabled_reason(&command, None).is_none(),
        );
        let after = platform.shell().trace().since(0).last().unwrap().seq;
        platform.execute(&command, None).unwrap();
        wait_for_module_result(&mut platform, after);
        let events = platform.shell().trace().since(after);
        let target = format!("-p {member} --test checks");
        assert!(
            events
                .iter()
                .any(|event| event.kind == "task.listing-tests" && event.detail.contains(&target))
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "task.test-batch")
                .count(),
            usize::from(member == "beta")
        );
        assert_test_counts(&platform, expected);
        let results = test_results(&platform);
        if member == "alpha" {
            assert_eq!(results[2..], ["tests::only_alpha [passed]"]);
            // A test that passed opens in its source.
            let results = ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_TESTS));
            platform
                .view_event(&results, ViewEvent::TreeActivate("test:0:0".into()))
                .unwrap();
            settle(
                &mut platform,
                "the test is shown in its source",
                |platform| {
                    let content = platform.document_content(active(platform).0);
                    matches!(content, Some(ViewContent::Source(source))
                    if source.reveal.as_ref().map(|it| it.point) == Some(TextPoint::new(2, 12)))
                },
            );
        } else {
            assert_eq!(
                results[2..5],
                [
                    "tests::beta_000 [failed]",
                    "tests::beta_129 [failed]",
                    "tests::beta_001 [passed]"
                ]
            );
        }
    }

    let failed = CommandId::literal(retrowork_projects::COMMAND_RERUN_FAILED);
    let after = run_module_action(&mut platform, &failed);
    let events = platform.shell().trace().since(after);
    let command = &events
        .iter()
        .find(|event| event.kind == "task.started")
        .unwrap()
        .detail;
    assert!(command.contains("-p beta --test checks"), "{command}");
    let (_, arguments) = command.split_once(" -- ").unwrap();
    assert_eq!(
        arguments
            .split_whitespace()
            .filter(|arg| !arg.starts_with('-'))
            .collect::<Vec<_>>(),
        ["tests::beta_000", "tests::beta_129"]
    );
    assert!(arguments.split_whitespace().any(|arg| arg == "--exact"));
    assert!(!events.iter().any(|event| matches!(
        event.kind.as_str(),
        "task.listing-tests" | "task.test-batch"
    )));
    assert_test_counts(&platform, "2 failed");

    let marker = root.join("beta/fail-all");
    fs::write(&marker, "").unwrap();
    run_module_action(
        &mut platform,
        &CommandId::literal("projects.test-at-cursor"),
    );
    assert_test_counts(&platform, "130 failed");
    fs::remove_file(marker).unwrap();

    let after = run_module_action(&mut platform, &failed);
    let events = platform.shell().trace().since(after);
    let batches: Vec<_> = events
        .iter()
        .filter(|event| matches!(event.kind.as_str(), "task.started" | "task.test-batch"))
        .map(|event| {
            assert!(
                event.detail.contains("-p beta --test checks"),
                "{}",
                event.detail
            );
            let (_, arguments) = event.detail.split_once(" -- ").unwrap();
            let arguments: Vec<_> = arguments.split_whitespace().collect();
            assert!(arguments.len() <= 128);
            assert!(arguments.contains(&"--exact"));
            arguments
        })
        .collect();
    assert_eq!(batches.len(), 2);
    let mut names: Vec<_> = batches
        .into_iter()
        .flatten()
        .filter(|arg| !arg.starts_with('-'))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        (0..130)
            .map(|index| format!("tests::beta_{index:03}"))
            .collect::<Vec<_>>()
    );
    assert_test_counts(&platform, "2 failed, 128 passed");
}

fn run_module_action(platform: &mut Platform, command: &CommandId) -> u64 {
    let after = platform.shell().trace().since(0).last().unwrap().seq;
    assert_eq!(platform.command_disabled_reason(command, None), None);
    platform.execute(command, None).unwrap();
    wait_for_module_result(platform, after);
    after
}

fn assert_test_counts(platform: &Platform, expected: &str) {
    let run = &test_results(platform)[0];
    assert!(run.contains(&format!(": {expected} [")), "{run}");
}

fn debug_fixture() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/debug-rust");
    for name in ["src", ".retrowork", "run-here"] {
        fs::create_dir(directory.path().join(name)).unwrap();
    }
    for file in ["Cargo.toml", "src/main.rs", ".retrowork/project.toml"] {
        fs::copy(template.join(file), directory.path().join(file)).unwrap();
    }
    directory
}

fn debug_command(platform: &mut Platform, id: &'static str) {
    platform.execute(&CommandId::literal(id), None).unwrap();
}

fn debug_trace(platform: &Platform, mark: u64, kind: &str, detail: &str) -> bool {
    platform
        .shell()
        .trace()
        .since(mark)
        .iter()
        .any(|event| event.kind == kind && event.detail.contains(detail))
}

fn debug_status(platform: &mut Platform, kind: &str, detail: &str, mark: u64) {
    settle(platform, detail, |platform| {
        let status = platform.shell().status();
        assert!(!debug_trace(platform, mark, "debug.failed", ""), "{status}");
        debug_trace(platform, mark, kind, detail)
    });
}

#[test]
fn gdb_debugs_the_saved_binary_steps_and_stops() {
    let fixture = debug_fixture();
    let mut platform = platform();
    let root = fixture.path();
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({ "directory": root })),
        )
        .unwrap();
    settle(&mut platform, "the debug project opens", |platform| {
        platform
            .services()
            .get::<ProjectWorkspace>()
            .unwrap()
            .project()
            .is_some()
    });
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_RUN),
            Some(&json!({ "name": "Debug fixture" })),
        )
        .unwrap();
    let file = root.join("src/main.rs");
    let id = open(&mut platform, &file);
    let session = platform
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    platform.gutter_click(retrowork_platform::GutterClick {
        document: id,
        line: 13,
        revision: session.revision(),
    });
    session.edit(
        fs::read_to_string(&file)
            .unwrap()
            .replace("original", "approved")
            .into(),
    );
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.location", "main.rs:13", 0);
    assert!(
        session
            .gutter_marks()
            .iter()
            .any(|mark| mark.mark.line == 13 && mark.mark.description == "Verified breakpoint")
    );
    assert_eq!(
        fs::read_to_string(root.join("run-here/debug-result")).unwrap(),
        "approved:two words:from configuration"
    );
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.into");
    debug_status(&mut platform, "debug.location", "main.rs:3", mark);
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.over");
    debug_status(&mut platform, "debug.location", "main.rs:4", mark);

    // A restart builds what the editor has now. Until the program runs again,
    // Stop is there to take it back.
    let mark = platform.shell().trace().last_seq();
    session.edit(
        session
            .text()
            .to_string()
            .replace("approved", "edited")
            .into(),
    );
    debug_command(&mut platform, "rust.debug.restart");
    let stop = CommandId::literal("rust.debug.stop");
    settle(&mut platform, "the program starts again", |platform| {
        assert_eq!(platform.command_disabled_reason(&stop, None), None);
        debug_trace(platform, mark, "debug.location", "main.rs:13")
    });
    assert_eq!(
        fs::read_to_string(root.join("run-here/debug-result")).unwrap(),
        "edited:two words:from configuration"
    );
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.restart");
    debug_status(&mut platform, "task.started", "Debug", mark);
    debug_command(&mut platform, "rust.debug.stop");
    let restart = CommandId::literal("rust.debug.restart");
    settle(&mut platform, "the restart is taken back", |platform| {
        platform.command_disabled_reason(&stop, None).is_some()
            && platform.command_disabled_reason(&restart, None).is_none()
    });
    assert!(!debug_trace(&platform, mark, "debug.starting", ""));

    // What was debugged last starts without a session, too.
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.restart");
    debug_status(&mut platform, "debug.location", "main.rs:13", mark);
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.stop");
    debug_status(&mut platform, "debug.ended", "Debugging stopped", mark);
    for kind in ["debug.starting", "debug.process"] {
        let pid = platform
            .shell()
            .trace()
            .since(0)
            .into_iter()
            .find(|event| event.kind == kind)
            .expect("trace records the process")
            .detail;
        assert!(
            !Path::new("/proc").join(&pid).exists(),
            "{kind} {pid} survived Stop"
        );
    }
}

#[test]
fn debug_launch_waits_after_an_unresolved_save_conflict_and_can_retry() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    let settings = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/settings/ask-before-saving.toml"
    );
    let mut platform = platform_builder().user_settings(settings).build();
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({ "directory": root })),
        )
        .unwrap();
    settle(&mut platform, "the debug project opens", |platform| {
        platform
            .services()
            .get::<ProjectWorkspace>()
            .unwrap()
            .project()
            .is_some()
    });
    let id = open(&mut platform, &file);
    let source = platform
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    source.edit("fn main() { std::process::exit(7); }\n".into());
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug");
    settle(&mut platform, "the save prompt", |platform| {
        platform
            .shell()
            .status()
            .starts_with("Save files before Debug build")
    });
    let question = platform.shell_mut().take_confirmation().unwrap();
    fs::write(&file, "fn main() { std::process::exit(2); }\n").unwrap();
    platform.answer_confirmation(&question, true);
    settle(&mut platform, "save conflict", |platform| {
        platform.shell().status().contains("changed on disk")
    });
    assert!(source.status().dirty);
    assert!(!debug_trace(&platform, mark, "task.started", ""));
    assert!(!debug_trace(&platform, mark, "debug.starting", ""));
    assert!(
        platform
            .command_disabled_reason(&CommandId::literal("rust.debug.stop"), None)
            .is_some()
    );

    // Reopen the current disk version, then retry with that known revision.
    platform.close_document(id);
    if let Some(question) = platform.shell_mut().take_confirmation() {
        platform.answer_confirmation(&question, true);
    }
    let _ = open(&mut platform, &file);
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.ended", "exited with status 2", mark);
}

/// The change of a field in a form.
fn field(name: &str, text: &str) -> ViewEvent {
    ViewEvent::FieldChanged(name.into(), FieldInput::Text(text.into()))
}

/// Sets what the breakpoint on `line` does, and puts one there first if there is
/// none.
fn set_breakpoint(platform: &mut Platform, id: DocumentId, line: usize, rules: &[(&str, &str)]) {
    let source = platform.shell().document(id).unwrap().provider.session();
    let click = retrowork_platform::GutterClick {
        document: id,
        line,
        revision: source.unwrap().revision(),
    };
    let edit = CommandId::literal("rust.debug.edit-breakpoint");
    platform.execute(&edit, Some(&json!(click))).unwrap();
    let pane = ViewTarget::View(ViewId::literal("rust.debug.breakpoints"));
    for (name, text) in rules {
        platform.view_event(&pane, field(name, text)).unwrap();
    }
}

#[test]
fn debug_breakpoint_follows_edits_and_reopens_from_local_state() {
    let fixture = debug_fixture();
    let state = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    let make_platform = || {
        platform_builder()
            .state_file(state.path().join("state.json"))
            .start_empty()
            .build()
    };
    let open_project = |platform: &mut Platform| {
        platform
            .execute(
                &CommandId::literal(COMMAND_OPEN),
                Some(&json!({ "directory": root })),
            )
            .unwrap();
        settle(platform, "the debug project opens", |platform| {
            platform
                .services()
                .get::<ProjectWorkspace>()
                .unwrap()
                .project()
                .is_some()
        });
    };
    let mut first = make_platform();
    open_project(&mut first);
    let id = open(&mut first, &file);
    let source = first
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    set_breakpoint(&mut first, id, 13, &[("condition", "total > 5")]);
    source.edit(format!("// Insert a line\n{}", fs::read_to_string(&file).unwrap()).into());
    debug_command(&mut first, retrowork_editor::COMMAND_SAVE);
    settle(&mut first, "the source reaches disk", |_| {
        !source.status().dirty
    });
    let marked = |source: &DocumentSession, line| {
        let marks = source.gutter_marks();
        let mut marks = marks.iter().filter(|mark| mark.mark.kind == "breakpoint");
        let found = marks.find(|mark| mark.mark.line == line);
        found.map(|mark| mark.mark.description.clone())
    };
    let expected = Some("Breakpoint if total > 5".to_owned());
    assert_eq!(marked(&source, 14), expected);
    // One that was removed by mistake comes back as it was.
    for kept in [None, expected.clone()] {
        first.gutter_click(retrowork_platform::GutterClick {
            document: id,
            revision: source.revision(),
            line: 14,
        });
        assert_eq!(marked(&source, 14), kept);
    }
    first
        .begin_shutdown()
        .unwrap()
        .shutdown(Duration::from_secs(3))
        .unwrap();
    drop(first);

    let mut second = make_platform();
    open_project(&mut second);
    let id = open(&mut second, &file);
    let session = second
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    assert_eq!(marked(&session, 14), expected);
}

#[test]
fn debug_reports_missing_adapter_and_launch_refusal() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let script = root.join("reject-launch");
    let settings = root.join("settings.toml");
    fs::write(&script, r#"#!/usr/bin/env python3
import json, sys
def receive():
    size = int(sys.stdin.buffer.readline().split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(size))
def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
init = receive()
send(dict(seq=1, type="response", command="initialize", request_seq=init["seq"], success=True, body={}))
launch = receive()
assert launch["command"] == "launch"
send(dict(seq=2, type="response", command="launch", request_seq=launch["seq"], success=False, message="fixture rejected the launch"))
"#).unwrap();
    // How the wrapper of the toolchain ends without GDB, and how a GDB before version 14 does.
    let without = root.join("without-gdb");
    fs::write(&without, "#!/bin/sh\nexec no-such-gdb \"$@\"\n").unwrap();
    let old = root.join("old-gdb");
    let says = "#!/bin/sh\necho \"Interpreter \\`dap' unrecognized\" >&2\nexit 1\n";
    fs::write(&old, says).unwrap();
    for script in [&script, &without, &old] {
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for (program, reason) in [
        (root.join("missing-adapter"), "cannot start"),
        (script, "fixture rejected the launch"),
        (without, "Cannot debug: GDB is not installed"),
        (old, "Cannot debug: GDB has to be version 15 or a later one"),
    ] {
        fs::write(
            &settings,
            format!("[rust]\ndebug-executable = {}\n", json!(program)),
        )
        .unwrap();
        let mut platform = platform_builder().user_settings(settings.clone()).build();
        platform
            .execute(
                &CommandId::literal(COMMAND_OPEN),
                Some(&json!({ "directory": root })),
            )
            .unwrap();
        settle(&mut platform, "the debug project opens", |platform| {
            platform
                .services()
                .get::<ProjectWorkspace>()
                .unwrap()
                .project()
                .is_some()
        });
        debug_command(&mut platform, "rust.debug");
        settle(&mut platform, reason, |platform| {
            debug_trace(platform, 0, "debug.failed", reason)
        });
        assert!(
            platform
                .command_disabled_reason(&CommandId::literal("rust.debug.stop"), None)
                .is_some()
        );
    }
}

#[test]
fn debug_launches_the_selected_example() {
    let fixture = debug_fixture();
    let root = fixture.path();
    fs::create_dir(root.join("examples")).unwrap();
    fs::write(
        root.join("examples/selected.rs"),
        "fn main() { std::process::exit(9); }\n",
    )
    .unwrap();
    let mut platform = platform();
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({ "directory": root })),
        )
        .unwrap();
    let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
    settle(&mut platform, "the debug project opens", |_| {
        workspace.project().is_some()
    });
    workspace
        .set_scope(Scope::Target {
            unit: "debug-rust".into(),
            target: "example:selected".into(),
        })
        .unwrap();
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.ended", "exited with status 9", 0);
}

fn open_debug_project(platform: &mut Platform, root: &Path) {
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({ "directory": root })),
        )
        .unwrap();
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    settle(platform, "the debug project opens", |_| {
        projects.project().is_some()
    });
}

/// Replaces the `phase` file in one step, so that a program polling it reads
/// either the previous text or `text`, never the empty file between a
/// truncation and the write that follows it.
fn set_phase(root: &Path, text: &str) {
    let next = root.join("phase.next");
    fs::write(&next, text).unwrap();
    fs::rename(next, root.join("phase")).unwrap();
}

#[test]
fn gdb_debug_updates_breakpoints_while_running() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    fs::write(
        &file,
        r#"fn main() {
    let mut last = String::new();
    loop {
        if let Ok(phase) = std::fs::read_to_string("phase") && phase != last {
            last = phase;
            std::fs::write("observed", &last).unwrap();
            std::hint::black_box(&last);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
"#,
    )
    .unwrap();
    let mut platform = platform();
    open_debug_project(&mut platform, root);
    let id = open(&mut platform, &file);
    let source = platform
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    let click = |platform: &mut Platform, line| {
        platform.gutter_click(retrowork_platform::GutterClick {
            document: id,
            line,
            revision: source.revision(),
        })
    };
    let verified = |line| {
        source
            .gutter_marks()
            .iter()
            .any(|mark| mark.mark.line == line && mark.mark.description == "Verified breakpoint")
    };

    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.running", "", 0);
    click(&mut platform, 6);
    settle(&mut platform, "the live breakpoint is verified", |_| {
        verified(6)
    });
    set_phase(root, "first");
    debug_status(&mut platform, "debug.location", "main.rs:6", 0);

    debug_command(&mut platform, "rust.debug.continue");
    settle(&mut platform, "continued past the first breakpoint", |_| {
        fs::read_to_string(root.join("observed")).is_ok_and(|text| text == "first")
    });
    let mark = platform.shell().trace().last_seq();
    click(&mut platform, 6);
    click(&mut platform, 7);
    settle(
        &mut platform,
        "the replacement breakpoint is verified",
        |_| verified(7),
    );
    set_phase(root, "second");
    debug_status(&mut platform, "debug.location", "main.rs:7", mark);
    assert!(!debug_trace(&platform, mark, "debug.location", "main.rs:6"));
    assert_eq!(fs::read_to_string(root.join("observed")).unwrap(), "second");
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.stop");
    debug_status(&mut platform, "debug.ended", "Debugging stopped", mark);
}

#[test]
fn gdb_runs_to_the_cursor_changes_a_value_and_stops_at_the_panic_that_follows() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    fs::write(
        &file,
        r#"struct Sample {
    total: usize,
}

fn main() {
    let mut sample = Sample { total: 0 };
    let values = [7, 8, 9];
    sample.total += 1;
    let at = sample.total;
    println!("{}", values[at]);
}
"#,
    )
    .unwrap();
    let mut platform = platform();
    open_debug_project(&mut platform, root);
    let id = open(&mut platform, &file);
    let source = platform.shell().document(id).unwrap().provider.session();
    let source = source.unwrap();
    platform.gutter_click(retrowork_platform::GutterClick {
        document: id,
        line: 7,
        revision: source.revision(),
    });
    let variables = ViewId::literal("rust.debug.variables");
    // The value of a row, and whether it is another one than at the last stop.
    let value = |platform: &Platform, row: &str| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&variables) else {
            return None;
        };
        let rows = tree.visible();
        let (_, row) = rows.into_iter().find(|(_, node)| node.id == row)?;
        Some((row.detail.clone()?, row.mark.is_some()))
    };
    let send = |platform: &mut Platform, event| {
        platform
            .view_event(&ViewTarget::View(variables.clone()), event)
            .unwrap();
    };
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.location", "main.rs:7", 0);
    settle(&mut platform, "the locals", |platform| {
        value(platform, "Locals/sample").is_some()
    });
    send(&mut platform, ViewEvent::TreeToggle("Locals/sample".into()));
    let total = "Locals/sample/total";
    settle(&mut platform, "the parts of the value", |platform| {
        value(platform, total) == Some(("0".into(), false))
    });

    source.set_cursor(TextPoint::new(9, 5));
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.to-cursor");
    debug_status(&mut platform, "debug.location", "main.rs:9", mark);
    settle(
        &mut platform,
        "the new value where the old one was",
        |platform| value(platform, total) == Some(("1".into(), true)),
    );

    send(&mut platform, ViewEvent::TreeSelect(total.into()));
    platform
        .execute(
            &CommandId::literal("rust.debug.set-value"),
            Some(&json!({ "name": "3" })),
        )
        .unwrap();
    settle(&mut platform, "the value that was set", |platform| {
        value(platform, total) == Some(("3".into(), true))
    });

    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.continue");
    debug_status(&mut platform, "debug.stopped", "Panic", mark);
    debug_status(&mut platform, "debug.location", "main.rs:10", mark);
    settle(
        &mut platform,
        "the values in the frame of the panic",
        |platform| value(platform, total).is_some(),
    );
    debug_command(&mut platform, "rust.debug.continue");
    debug_status(&mut platform, "debug.ended", "exited with status 101", mark);
}

#[test]
fn gdb_steps_from_line_to_line_of_the_project() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    fs::write(
        &file,
        r#"fn double(number: i32) -> i32 {
    number * 2
}

fn main() {
    let mut sum = 0;
    for number in [1, 2] {
        println!("{number}");
        sum += double(number);
    }
    let more = [sum, 4].into_iter().map(|number| {
        number + 1
    });
    let all = more.sum::<i32>();
    println!("{all}");
}
"#,
    )
    .unwrap();
    let mut platform = platform();
    open_debug_project(&mut platform, root);
    let id = open(&mut platform, &file);
    let source = platform.shell().document(id).unwrap().provider.session();
    platform.gutter_click(retrowork_platform::GutterClick {
        document: id,
        line: 8,
        revision: source.unwrap().revision(),
    });
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.location", "main.rs:8", 0);
    let (over, into, out) = ("rust.debug.over", "rust.debug.into", "rust.debug.out");
    for (command, line) in [
        // The second round of the loop, not the second half of the line.
        ("rust.debug.continue", 8),
        (over, 9),
        (into, 2),
        (out, 9),
        (over, 7),
        (over, 10),
        (over, 11),
        (over, 14),
        // The standard library calls the closure twice.
        (into, 12),
        (over, 13),
        (over, 12),
        (over, 13),
        (over, 14),
        (over, 15),
        (over, 16),
    ] {
        let mark = platform.shell().trace().last_seq();
        debug_command(&mut platform, command);
        let place = format!("main.rs:{line}");
        debug_status(&mut platform, "debug.location", &place, mark);
    }
    debug_command(&mut platform, over);
    debug_status(&mut platform, "debug.ended", "exited with status 0", 0);
}

#[test]
fn gdb_breakpoints_check_conditions_count_and_write_messages() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    fs::write(
        &file,
        r#"fn main() {
    let items = [("ant", 1), ("bee", 2), ("cat", 3), ("dog", 4)];
    let mut sum = Some(0);
    for (_, price) in items {
        sum = sum.map(|total| total + price);
    }
    let words: Vec<String> = items.iter().map(|item| item.0.to_uppercase()).collect();
    for word in &words {
        println!("{word}");
    }
    println!("{sum:?}");
}
"#,
    )
    .unwrap();
    let mut platform = platform();
    open_debug_project(&mut platform, root);
    let id = open(&mut platform, &file);
    for (line, rules) in [
        (5, &[("message", "{price} on {sum:?}")][..]),
        // The line has another place, where there is no such variable.
        (7, &[("condition", "item.1 == 3")]),
        (9, &[("condition", "word != \"BEE\""), ("skip", "1")]),
        (11, &[("condition", "count > 1")]),
    ] {
        set_breakpoint(&mut platform, id, line, rules);
    }
    let mut mark = 0;
    for (command, line) in [
        ("rust.debug", 7),
        // The first word was skipped and the second one does not count.
        ("rust.debug.continue", 9),
        ("rust.debug.continue", 9),
        // There is no such variable, which the user has to know.
        ("rust.debug.continue", 11),
    ] {
        debug_command(&mut platform, command);
        let place = format!("main.rs:{line}");
        debug_status(&mut platform, "debug.location", &place, mark);
        mark = platform.shell().trace().last_seq();
    }
    let view = |platform: &Platform, name| {
        let content = platform.view_content(&ViewId::literal(name));
        content.expect("a view of the debugger")
    };
    let ViewContent::InputText(console, _) = view(&platform, "rust.debug.console") else {
        panic!("the console has text");
    };
    let written: Vec<_> = (console.lines.iter())
        .filter(|line| line.tone != Tone::Normal)
        .map(|line| (&*line.text, line.tone))
        .collect();
    let reason = "No symbol 'count' in current context";
    let refused = format!("The condition count > 1 cannot be checked: {reason}");
    assert_eq!(
        written,
        [
            ("1 on Some(0)", Tone::Info),
            ("2 on Some(1)", Tone::Info),
            ("3 on Some(3)", Tone::Info),
            ("4 on Some(6)", Tone::Info),
            (&refused, Tone::Warning),
        ]
    );
    let ViewContent::TreeForm(list, form) = view(&platform, "rust.debug.breakpoints") else {
        panic!("the breakpoints have a list and a form");
    };
    let rows: Vec<_> = list
        .roots
        .iter()
        .map(|row| (&*row.label, row.detail.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            ("src/main.rs:5", Some("writes “{price} on {sum:?}”")),
            ("src/main.rs:7", Some("if item.1 == 3")),
            ("src/main.rs:9", Some("if word != \"BEE\", skips the first")),
            ("src/main.rs:11", Some("if count > 1")),
        ]
    );
    let problem = format!("The debugger cannot use it: {reason}");
    assert_eq!(form.problem, Some(problem));

    // Without its condition the last one stops the program each time.
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal("rust.debug.breakpoints")),
            field("condition", ""),
        )
        .unwrap();
    debug_command(&mut platform, "rust.debug.continue");
    debug_status(&mut platform, "debug.ended", "exited with status 0", mark);

    // A program that never stops names the breakpoints that it has no code for.
    let other = root.join("src/other.rs");
    fs::write(&other, "fn unused() {}\n").unwrap();
    debug_command(&mut platform, "rust.debug.remove-breakpoints");
    let other = open(&mut platform, &other);
    for (document, rules) in [(id, &[("message", "{sum:?}")][..]), (other, &[])] {
        let line = if document == id { 5 } else { 1 };
        set_breakpoint(&mut platform, document, line, rules);
    }
    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.ended", "exited with status 0", mark);
    let ViewContent::InputText(console, _) = view(&platform, "rust.debug.console") else {
        panic!("the console has text");
    };
    let written: Vec<_> = (console.lines.iter())
        .filter(|line| line.tone != Tone::Normal)
        .map(|line| &*line.text)
        .collect();
    let missing = "The program did not stop. It has no code for the breakpoints at src/other.rs:1";
    assert_eq!(
        written,
        ["Some(0)", "Some(1)", "Some(3)", "Some(6)", missing]
    );
}

#[test]
fn gdb_shows_values_as_the_source_has_them_and_finds_items_of_collections() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    fs::write(
        &file,
        r#"use std::collections::HashMap;

enum Kind {
    Word,
    Sign { symbol: char },
}

struct Token {
    text: String,
    kind: Kind,
}

trait Named {
    fn name(&self) -> &str;
}

impl Named for Token {
    fn name(&self) -> &str {
        &self.text
    }
}

fn main() {
    let bytes = vec![7u8; 1_000_000];
    let token = |text: &str, kind| Token { text: text.to_owned(), kind };
    let tokens = [token("fox", Kind::Word), token("--", Kind::Sign { symbol: '-' })];
    let counts = HashMap::from([("fox".to_owned(), 2)]);
    let last = &tokens[1];
    let named: Box<dyn Named> = Box::new(token("dog", Kind::Word));
    let first = bytes.first();
    let sum = 5;
    println!("{} {} {} {first:?} {sum}", counts["fox"], last.name(), named.name());
}
"#,
    )
    .unwrap();
    let mut platform = platform();
    open_debug_project(&mut platform, root);
    let id = open(&mut platform, &file);
    let source = platform.shell().document(id).unwrap().provider.session();
    platform.gutter_click(retrowork_platform::GutterClick {
        document: id,
        line: 32,
        revision: source.unwrap().revision(),
    });
    let (variables, watches) = ("rust.debug.variables", "rust.debug.watches");
    let rows = |platform: &Platform, view: &'static str| -> BTreeMap<String, String> {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(view)) else {
            return BTreeMap::new();
        };
        let rows = tree.visible().into_iter();
        rows.map(|(_, node)| (node.id.clone(), node.detail.clone().unwrap_or_default()))
            .collect()
    };
    let send = |platform: &mut Platform, view: &'static str, event| {
        platform
            .view_event(&ViewTarget::View(ViewId::literal(view)), event)
            .unwrap();
    };
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.location", "main.rs:32", 0);
    for opened in ["Locals/counts", "Locals/last", "Locals/last/kind"] {
        settle(&mut platform, opened, |platform| {
            rows(platform, variables).contains_key(opened)
        });
        send(
            &mut platform,
            variables,
            ViewEvent::TreeToggle(opened.into()),
        );
    }
    let symbol = "Locals/last/kind/symbol";
    settle(&mut platform, symbol, |platform| {
        rows(platform, variables).contains_key(symbol)
    });
    let shown = rows(&platform, variables);
    for (row, value) in [
        ("bytes", "Vec(size=1000000) = {7, 7, 7, 7, 7, 7, 7, 7...}"),
        (
            "tokens",
            r#"[Token {text: "fox", kind: Word}, Token {text: "--", kind: Sign{symbol: '-'}}]"#,
        ),
        ("counts", r#"HashMap(size=1) = {["fox"] = 2}"#),
        (r#"counts/["fox"]"#, "2"),
        ("last", r#"Token {text: "--", kind: Sign{symbol: '-'}}"#),
        ("last/text", r#""--""#),
        ("last/kind/symbol", "'-'"),
        ("named", r#"Token {text: "dog", kind: Word}"#),
        ("first", "Some(7)"),
        ("sum", "5"),
    ] {
        assert_eq!(
            shown.get(&format!("Locals/{row}")).map(String::as_str),
            Some(value),
            "{row}"
        );
    }

    let entry = r#"Locals/counts/["fox"]"#;
    send(
        &mut platform,
        variables,
        ViewEvent::TreeSelect(entry.into()),
    );
    let pane = json!({ "pane": "variables" });
    platform
        .execute(&CommandId::literal("rust.debug.watch"), Some(&pane))
        .unwrap();
    for text in [
        "bytes[999999]",
        "tokens[1].kind",
        "bytes[1000000]",
        "last.kind == Kind::Word",
        "first.is_some() && *first.0 == 7",
        "tokens.len() + last.text.len()",
    ] {
        send(
            &mut platform,
            watches,
            ViewEvent::InputSubmitted(text.into()),
        );
    }
    let mut expected = vec!["2", "7", "Sign{symbol: '-'}", "bytes has no item 1000000"];
    expected.extend(["false", "true", "4"]);
    let watched =
        |platform: &Platform| -> Vec<_> { rows(platform, watches).into_values().collect() };
    settle(&mut platform, "the watches", |platform| {
        watched(platform) == expected
    });

    // An item and a variable can be changed, which the panes show at once.
    for assignment in ["bytes[999999] = 9", "sum = 8"] {
        let assignment = ViewEvent::InputSubmitted(assignment.into());
        send(&mut platform, "rust.debug.console", assignment);
    }
    expected[1] = "9";
    settle(&mut platform, "the new values", |platform| {
        let sum = rows(platform, variables).remove("Locals/sum");
        watched(platform) == expected && sum.as_deref() == Some("8")
    });
    debug_command(&mut platform, "rust.debug.stop");
    debug_status(&mut platform, "debug.ended", "Debugging stopped", 0);
}

#[test]
fn gdb_debug_reaps_a_child_after_its_group_leader_exits() {
    let fixture = debug_fixture();
    let root = fixture.path();
    fs::write(
        root.join("src/main.rs"),
        r#"fn main() {
    let child = std::process::Command::new("sleep").arg("30")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn().unwrap();
    std::fs::write("child-pid", child.id().to_string()).unwrap();
}
"#,
    )
    .unwrap();
    let mut platform = platform();
    open_debug_project(&mut platform, root);
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.ended", "exited with status 0", 0);
    let child = fs::read_to_string(root.join("child-pid")).unwrap();
    assert!(
        !Path::new("/proc").join(&child).exists(),
        "child {child} was not reaped"
    );
}

#[test]
fn debug_launch_accepts_continued_before_or_after_the_launch_response() {
    let fixture = debug_fixture();
    let root = fixture.path();
    let mut platform = continued_adapter_platform(root);
    for event_first in [false, true] {
        if event_first {
            fs::write(root.join("event-first"), "").unwrap();
        }
        let mark = platform.shell().trace().last_seq();
        debug_command(&mut platform, "rust.debug");
        debug_status(&mut platform, "debug.running", "", mark);
        debug_command(&mut platform, "rust.debug.pause");
        debug_status(&mut platform, "debug.stopped", "Pause", mark);
        debug_command(&mut platform, "rust.debug.stop");
        debug_status(&mut platform, "debug.ended", "Debugging stopped", mark);
    }
}

#[test]
fn debug_reports_a_closed_adapter_input_during_pause_or_stop() {
    let fixture = debug_fixture();
    let root = fixture.path();
    fs::write(root.join("half-closed"), "").unwrap();
    let mut platform = continued_adapter_platform(root);
    for pause_first in [true, false] {
        let mark = platform.shell().trace().last_seq();
        debug_command(&mut platform, "rust.debug");
        debug_status(&mut platform, "debug.running", "", mark);
        let pid = platform
            .shell()
            .trace()
            .since(mark)
            .into_iter()
            .find(|event| event.kind == "debug.starting")
            .unwrap()
            .detail;
        let supervisor = Path::new("/proc").join(pid);
        if pause_first {
            debug_command(&mut platform, "rust.debug.pause");
            // Leave the close update in the inbox as Stop runs with a closed queue.
            let deadline = Instant::now() + Duration::from_secs(5);
            while supervisor.exists() {
                assert!(Instant::now() < deadline, "debugger was not reaped");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        debug_command(&mut platform, "rust.debug.stop");
        settle(&mut platform, "debugger write error", |platform| {
            debug_trace(
                platform,
                mark,
                "debug.failed",
                "cannot write debugger request",
            )
        });
        assert!(!supervisor.exists());
        assert!(
            platform
                .command_disabled_reason(&CommandId::literal("rust.debug.stop"), None)
                .is_some()
        );
    }
}

#[test]
fn debug_ends_when_the_running_adapter_closes_output() {
    let fixture = debug_fixture();
    let root = fixture.path();
    fs::write(root.join("close-output"), "").unwrap();
    let mut platform = continued_adapter_platform(root);
    debug_command(&mut platform, "rust.debug");
    debug_status(&mut platform, "debug.running", "", 0);
    debug_command(&mut platform, "rust.debug.pause");
    settle(&mut platform, "adapter output closure", |platform| {
        debug_trace(
            platform,
            0,
            "debug.failed",
            "adapter closed its output stream",
        )
    });
    assert!(
        platform
            .command_disabled_reason(&CommandId::literal("rust.debug.stop"), None)
            .is_some()
    );
}

fn continued_adapter_platform(root: &Path) -> Platform {
    scripted_debug_platform(
        root,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
def receive():
    size = int(sys.stdin.buffer.readline().split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(size))
def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
def reply(seq, request, **fields):
    return dict(seq=seq, type="response", command=request["command"],
                request_seq=request["seq"], success=True, **fields)

init = receive()
assert init["command"] == "initialize"
send(reply(1, init, body={}))
send(dict(seq=2, type="event", event="initialized"))
launch = receive()
assert launch["command"] == "launch"
half_closed = pathlib.Path("half-closed").exists()
if half_closed:
    os.close(0)
continued = dict(type="event", event="continued", body=dict(threadId=42, allThreadsContinued=True))
if pathlib.Path("event-first").exists():
    send(dict(seq=3, **continued))
    send(reply(4, launch))
else:
    send(reply(3, launch))
    send(dict(seq=4, **continued))
if half_closed:
    time.sleep(30)
    sys.exit(0)
pause = receive()
assert pause["command"] == "pause" and pause["arguments"]["threadId"] == 42
if pathlib.Path("close-output").exists():
    os.close(1)
    time.sleep(30)
    sys.exit(0)
send(reply(5, pause))
send(dict(seq=6, type="event", event="stopped", body=dict(reason="pause", threadId=42)))
threads = receive()
assert threads["command"] == "threads"
send(reply(7, threads, body=dict(threads=[dict(id=42, name="main")])))
stack = receive()
assert stack["command"] == "stackTrace" and stack["arguments"]["threadId"] == 42
send(reply(8, stack, body=dict(stackFrames=[])))
stop = receive()
assert stop["command"] == "disconnect"
send(reply(9, stop))
"#,
    )
}

fn scripted_debug_platform(root: &Path, source: &str) -> Platform {
    let script = root.join("scripted-adapter");
    let settings = root.join("settings.toml");
    fs::write(&script, source).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        &settings,
        format!("[rust]\ndebug-executable = {}\n", json!(script)),
    )
    .unwrap();
    let mut platform = platform_builder().user_settings(settings).build();
    open_debug_project(&mut platform, root);
    platform
}

#[test]
fn debug_test_results_distinguish_same_named_harnesses() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir(root.join(".retrowork")).unwrap();
    fs::write(
        root.join(".retrowork/project.toml"),
        "version = 1\nname = \"duplicate-tests\"\nprovider = \"cargo\"\n",
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"alpha\", \"beta\"]\n",
    )
    .unwrap();
    fs::create_dir(root.join(".cargo")).unwrap();
    fs::write(
        root.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"custom artifacts\"\n",
    )
    .unwrap();
    // Enabled feature names make Cargo's executable records exceed the
    // ordinary output limit without injecting any synthetic records.
    let features = (0..150)
        .map(|index| format!("feature_{index}_{}", "x".repeat(64)))
        .collect::<Vec<_>>();
    let default_features = format!("\n[features]\ndefault = {features:?}\n");
    let definitions = features
        .iter()
        .map(|feature| format!("{feature} = []\n"))
        .collect::<String>();
    for package in ["alpha", "beta"] {
        let dir = root.join(package);
        fs::create_dir_all(dir.join("tests")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{default_features}{definitions}"),
        )
        .unwrap();
        fs::write(
            dir.join("tests/smoke.rs"),
            format!(
                r#"
#[test]
fn selected() {{
    println!("verbose: {{}}", "€".repeat(4_000));
    std::fs::write("selected-ran", "{package}").unwrap();
}}
#[test]
fn selected_{package}() {{
    std::fs::write("sibling-ran", "{package}").unwrap();
}}
"#
            ),
        )
        .unwrap();
    }

    let mut platform = platform();
    open_debug_project(&mut platform, root);
    let results = ViewId::literal(retrowork_projects::VIEW_TESTS);
    for (package, target_scoped) in [("beta", false), ("alpha", true)] {
        if target_scoped {
            platform
                .view_event(
                    &ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_TREE)),
                    ViewEvent::TreeSelect(format!("p1/target:{package}:test:smoke")),
                )
                .unwrap();
        }
        let mark = platform.shell().trace().since(0).last().unwrap().seq;
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_TEST),
                Some(&json!({ "arguments": ["--show-output"] })),
            )
            .unwrap();
        wait_for_module_result(&mut platform, mark);
        let shown = |platform: &Platform| match platform.view_content(&results) {
            Some(ViewContent::TreeText(tree, text)) => (tree, text),
            other => panic!("expected Test Results: {other:?}"),
        };
        // Suites that passed are closed when there are several.
        let target = ViewTarget::View(results.clone());
        let suite = |platform: &Platform| {
            let name = format!("smoke: {package}");
            let mut rows = shown(platform).0.roots.into_iter();
            rows.find(|row| row.display_label().starts_with(&name))
        };
        let row = suite(&platform).expect("the suite of the package");
        if !row.expanded {
            platform
                .view_event(&target, ViewEvent::TreeToggle(row.id))
                .unwrap();
        }
        let test = suite(&platform).unwrap().children.remove(0);
        assert_eq!(test.label, "selected");
        platform
            .view_event(&target, ViewEvent::TreeSelect(test.id))
            .unwrap();
        let bounded = |line: &str| {
            line.starts_with("verbose: ")
                && line.ends_with(" …")
                && line.len() <= retrowork_host::task::MAX_LINE_BYTES
                && !line.contains('�')
        };
        let (_, printed) = shown(&platform);
        assert!(printed.lines.iter().any(|line| bounded(&line.text)));
        let output = ViewId::literal(retrowork_projects::VIEW_OUTPUT);
        let Some(ViewContent::Text(output)) = platform.view_content(&output) else {
            panic!("expected the build output");
        };
        let verbose: Vec<_> = output
            .lines
            .iter()
            .filter(|line| line.text.starts_with("verbose: "))
            .collect();
        assert_eq!(verbose.len(), if target_scoped { 1 } else { 2 });
        assert!(verbose.iter().all(|line| bounded(&line.text)));
        for member in ["alpha", "beta"] {
            for file in ["selected-ran", "sibling-ran"] {
                let path = root.join(member).join(file);
                if path.exists() {
                    fs::remove_file(path).unwrap();
                }
            }
        }

        let mark = platform.shell().trace().since(0).last().unwrap().seq;
        debug_command(&mut platform, "rust.debug-test");
        debug_status(&mut platform, "debug.ended", "exited with status 0", mark);
        assert!(debug_trace(
            &platform,
            mark,
            "task.started",
            &format!("-p {package} --test smoke")
        ));
        for member in ["alpha", "beta"] {
            let dir = root.join(member);
            assert!(!dir.join("sibling-ran").exists());
            if member == package {
                assert_eq!(
                    fs::read_to_string(dir.join("selected-ran")).unwrap(),
                    package
                );
            } else {
                assert!(!dir.join("selected-ran").exists());
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn attach_explains_missing_source_and_requests_nonterminating_disconnect() {
    let fixture = debug_fixture();
    // The scripted adapter checks the request but does not trace this process.
    let pid = rustix::process::getppid()
        .unwrap()
        .as_raw_nonzero()
        .to_string();
    fs::write(fixture.path().join("attach-pid"), &pid).unwrap();
    let mut platform = scripted_debug_platform(
        fixture.path(),
        r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path

def send(message):
    data = json.dumps(message).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
    sys.stdout.buffer.flush()

seq = 0
while True:
    size = int(sys.stdin.buffer.readline().split(b":")[1])
    assert sys.stdin.buffer.readline() == b"\r\n"
    request = json.loads(sys.stdin.buffer.read(size))
    command = request["command"]
    body = {
        "initialize": {},
        "threads": {"threads": [{"id": 1, "name": "main"}]},
        "stackTrace": {"totalFrames": 257, "stackFrames": [
            {"id": 1, "name": "symbolized library", "line": 3, "column": 1,
             "source": {"path": str(Path("src/main.rs").resolve())}},
            {"id": 2, "name": "stripped application", "line": 0, "column": 0},
        ]},
        "scopes": {"scopes": []},
    }.get(command)
    if command == "attach":
        assert request["arguments"]["pid"] == int(Path("attach-pid").read_text())
    if command == "disconnect":
        assert request["arguments"]["terminateDebuggee"] is False
    seq += 1
    reply = dict(type="response", seq=seq, request_seq=request["seq"], command=command, success=True)
    if body is not None:
        reply["body"] = body
    send(reply)
    if command == "attach":
        seq += 1
        send(dict(type="event", event="stopped", seq=seq, body=dict(reason="pause", threadId=1)))
    if command == "disconnect":
        break
"#,
    );
    let target = ViewTarget::View(ViewId::literal("rust.debug.processes"));
    debug_command(&mut platform, "rust.debug.attach");
    // The filter also counts for processes that are still being looked for.
    platform
        .view_event(&target, ViewEvent::FilterChanged(pid.clone()))
        .unwrap();
    let row_of_program = |platform: &Platform| {
        let content = platform.view_content(&ViewId::literal("rust.debug.processes"));
        let Some(ViewContent::Table(table)) = content else {
            panic!("expected a process table");
        };
        table.rows.iter().position(|row| row.cells[1] == pid)
    };
    settle(&mut platform, "the program is offered", |platform| {
        row_of_program(platform).is_some()
    });
    let row = row_of_program(&platform).unwrap();
    platform
        .view_event(&target, ViewEvent::RowSelect(row))
        .unwrap();
    platform
        .view_event(&target, ViewEvent::InputSubmitted(pid))
        .unwrap();
    debug_status(&mut platform, "debug.frame", "1", 0);
    assert!(!debug_trace(&platform, 0, "debug.source-unavailable", ""));
    let stack = ViewId::literal("rust.debug.stack");
    let says = |platform: &Platform, text: &str| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&stack) else {
            panic!("expected the call stack");
        };
        (tree.visible().iter()).any(|(_, row)| row.label.contains(text))
    };
    assert!(says(&platform, "More frames omitted"));
    let stack_target = ViewTarget::View(stack.clone());
    platform
        .view_event(&stack_target, ViewEvent::TreeSelect("frame-2".into()))
        .unwrap();
    debug_status(
        &mut platform,
        "debug.source-unavailable",
        "rebuild with debug symbols",
        0,
    );
    assert!(says(&platform, "restart the process, and reattach"));
    platform
        .view_event(&stack_target, ViewEvent::TreeSelect("frame-1".into()))
        .unwrap();
    assert!(!says(&platform, "restart the process, and reattach"));
    debug_command(&mut platform, "rust.debug.detach");
    debug_status(&mut platform, "debug.ended", "Debugger detached", 0);
}

#[test]
fn debug_inspection_discards_delayed_replies_after_resuming() {
    let fixture = debug_fixture();
    let mut platform = scripted_debug_platform(
        fixture.path(),
        r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path

def receive():
    size = int(sys.stdin.buffer.readline().split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(size))

seq = 0
def send(**message):
    global seq
    seq += 1
    body = json.dumps(dict(seq=seq, **message)).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()

def event(name, **body):
    fields = dict(body=body) if body else {}
    send(type="event", event=name, **fields)

def reply(request, body=None, success=True, **fields):
    if body is not None:
        fields["body"] = body
    send(type="response", command=request["command"], request_seq=request["seq"],
         success=success, **fields)

def stop():
    event("stopped", reason="breakpoint", threadId=1)

first = True
held = []
def hold(request, body):
    held.append((request, body))
    if len(held) == 3:
        event("output", category="stdout", output="requests held\n")

while True:
    request = receive()
    command = request["command"]
    args = request.get("arguments", {})
    if command == "initialize":
        reply(request, dict(supportsConditionalBreakpoints=True))
        event("initialized")
    elif command == "launch":
        reply(request)
        event("output", category="stdout", output="value = ")
        event("output", category="stderr", output="warning: ")
        event("output", category="console", output="adapter ready\n")
        event("stopped", reason="breakpoint")
    elif command == "threads":
        if first:
            event("thread", reason="started", threadId=1)
        # Older versions of GDB name the newest first.
        reply(request, dict(threads=[dict(id=2, name="worker"), dict(id=1, name="main")]))
    elif command == "stackTrace":
        assert args["threadId"] == 1
        reply(request, dict(totalFrames=257, stackFrames=[
            dict(id=7, name="main", line=13, column=1, source=dict(path=str(Path("src/main.rs").resolve()))),
            dict(id=8, name="external", line=0, column=0),
        ]))
    elif command == "scopes":
        assert args["frameId"] in [7, 8]
        reply(request, dict(scopes=[
            dict(name="Locals", variablesReference=1, expensive=False),
            dict(name="Arguments", variablesReference=2, expensive=False),
        ]))
    elif command == "variables":
        ref = args["variablesReference"]
        if ref == 1:
            reply(request, dict(variables=[
                dict(name="sample", value="Sample", variablesReference=3),
                dict(name="optimized", value="<optimized out>", variablesReference=0),
                dict(name="missing", value="", variablesReference=0),
            ]))
        elif ref == 2:
            reply(request, dict(variables=[dict(name="arg", value="8", variablesReference=0)]))
        elif first:
            hold(request, dict(variables=[dict(name="stale child", value="old", variablesReference=0)]))
        else:
            reply(request, dict(variables=[dict(name="current child", value="new", variablesReference=0)]))
            for old, response in held:
                reply(old, response)
            event("output", category="console", output="delayed replies delivered\n")
    elif command == "evaluate":
        assert args["frameId"] == 7
        if args["expression"] == "inspect-output":
            assert args["context"] == "variables"
            reply(request, dict(result="evaluation result", variablesReference=0))
            event("output", category="stdout", output="42\ncomplete line\n")
            event("output", category="stderr", output="details\r\n")
            event("output", category="stdout", output="x" * 2048)
            event("output", category="stdout", output="overflow\n")
        elif first:
            hold(request, dict(result="late result", variablesReference=0))
        else:
            assert args["context"] == "watch" and args["expression"] == "sample"
            reply(request, dict(result="fresh watch", variablesReference=0))
    elif command == "continue":
        assert len(held) == 3
        first = False
        reply(request, dict(allThreadsContinued=True))
        event("continued", threadId=1, allThreadsContinued=True)
        stop()
    elif command == "setBreakpoints":
        for breakpoint in args["breakpoints"]:
            assert "hitCondition" not in breakpoint
            if "condition" in breakpoint:
                assert breakpoint["condition"] == "sample"
                event("output", category="console", output="condition delivered\n")
        reply(request, dict(breakpoints=[dict(verified=True) for _ in args["breakpoints"]]))
    elif command == "disconnect":
        reply(request)
        break
    else:
        raise RuntimeError(command)
"#,
    );

    let stack = ViewId::literal("rust.debug.stack");
    let variables = ViewId::literal("rust.debug.variables");
    let watches = ViewId::literal("rust.debug.watches");
    let console = ViewId::literal("rust.debug.console");
    let breakpoints = ViewId::literal("rust.debug.breakpoints");
    let send = |platform: &mut Platform, view: &ViewId, event| {
        platform
            .view_event(&ViewTarget::View(view.clone()), event)
            .unwrap();
    };
    let has_variable = |platform: &Platform, expected: &str| {
        matches!(platform.view_content(&variables), Some(ViewContent::Tree(model))
            if model.visible().iter().any(|(_, node)| node.display_label().contains(expected)))
    };
    let has_console = |platform: &Platform, expected: &str| {
        matches!(platform.view_content(&console), Some(ViewContent::InputText(model, _))
            if model.lines.iter().chain(&model.unfinished).any(|line| line.text == expected))
    };
    let has_watch = |platform: &Platform, expected: &str| {
        matches!(platform.view_content(&watches), Some(ViewContent::Tree(model))
            if model.roots.iter().any(|node| node.display_label().contains(expected)))
    };

    debug_command(&mut platform, "rust.debug");
    settle(&mut platform, "arguments and locals", |p| {
        has_variable(p, "arg = 8") && has_variable(p, "sample = Sample")
    });
    assert!(has_variable(&platform, "optimized = <optimized out>"));
    assert!(has_variable(&platform, "missing = <unavailable>"));
    assert!(has_console(&platform, "value = "));
    assert!(has_console(&platform, "warning: "));
    assert!(has_console(&platform, "adapter ready"));
    send(
        &mut platform,
        &console,
        ViewEvent::InputSubmitted("inspect-output".into()),
    );
    let truncated = format!("{}…", "x".repeat(2048));
    settle(
        &mut platform,
        "output streams are joined and bounded",
        |p| {
            has_console(p, "evaluation result")
                && has_console(p, "value = 42")
                && has_console(p, "warning: details")
                && has_console(p, "complete line")
                && has_console(p, &truncated)
        },
    );
    assert!(!has_console(&platform, "value = "));
    assert!(!has_console(&platform, "42"));
    assert!(!has_console(&platform, "warning: "));
    let Some(ViewContent::Tree(tree)) = platform.view_content(&stack) else {
        panic!("missing stack");
    };
    let rows: Vec<_> = (tree.visible().iter())
        .map(|(depth, row)| (*depth, row.label.clone(), row.detail.clone(), row.state()))
        .collect();
    let row = |depth, label: &str, detail: Option<&str>, state: &str| {
        (
            depth,
            label.to_owned(),
            detail.map(str::to_owned),
            state.to_owned(),
        )
    };
    assert_eq!(
        rows,
        [
            row(0, "main", Some("Thread 1"), ""),
            row(1, "main", Some("main.rs:13"), ""),
            row(1, "external", None, "[No source]"),
            row(1, "More frames omitted", None, ""),
            row(0, "worker", Some("Thread 2"), ""),
        ]
    );
    send(
        &mut platform,
        &stack,
        ViewEvent::TreeSelect("frame-8".into()),
    );
    send(
        &mut platform,
        &stack,
        ViewEvent::TreeSelect("frame-7".into()),
    );
    settle(&mut platform, "the selected frame's source loads", |p| {
        active(p).1.is_some()
    });

    debug_command(&mut platform, "rust.breakpoint");
    send(&mut platform, &breakpoints, field("condition", "sample"));
    settle(&mut platform, "the condition reaches the adapter", |p| {
        has_console(p, "condition delivered")
    });
    // The adapter is not asked for what it cannot do.
    send(&mut platform, &breakpoints, field("skip", "2"));
    let problem = "This debugger cannot count how often a breakpoint is passed.";
    assert!(
        matches!(platform.view_content(&breakpoints), Some(ViewContent::TreeForm(_, form))
            if form.problem.as_deref() == Some(problem))
    );

    settle(&mut platform, "reselected main frame variables", |p| {
        has_variable(p, "sample = Sample")
    });
    send(
        &mut platform,
        &variables,
        ViewEvent::TreeToggle("Locals/sample".into()),
    );
    send(
        &mut platform,
        &watches,
        ViewEvent::InputSubmitted("sample".into()),
    );
    send(
        &mut platform,
        &console,
        ViewEvent::InputSubmitted("held-console".into()),
    );
    settle(
        &mut platform,
        "adapter holds the first stop's inspection replies",
        |p| has_console(p, "requests held"),
    );

    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.continue");
    debug_status(&mut platform, "debug.stopped", "", mark);
    settle(
        &mut platform,
        "the next stop evaluates the same watch",
        |p| has_watch(p, "sample = fresh watch") && has_variable(p, "sample = Sample"),
    );
    // What was open at the first stop is open again.
    settle(&mut platform, "new and delayed responses arrive", |p| {
        has_variable(p, "current child = new") && has_console(p, "delayed replies delivered")
    });
    assert!(!has_variable(&platform, "stale child"));
    assert!(has_watch(&platform, "sample = fresh watch"));
    // The console answers what the user typed, also when the program went on.
    assert!(has_console(&platform, "late result"));

    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.stop");
    debug_status(&mut platform, "debug.ended", "", mark);
    // The expression stays for the next session, without its value.
    assert!(has_watch(&platform, "sample"));
    assert!(!has_watch(&platform, "fresh watch"));
    assert!(has_console(&platform, "requests held"));
    assert!(!has_variable(&platform, "current child"));
    assert!(matches!(
        platform.view_content(&stack),
        Some(ViewContent::Tree(tree)) if tree.roots.is_empty()
    ));
}

fn copy_module_tree_fixture(root: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/module-tree");
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        ".retrowork/project.toml",
        "src/lib.rs",
        "src/main.rs",
        "src/nested/mod.rs",
        "src/nested/deeper.rs",
        "src/alternate/implementation.rs",
        "src/disabled_file.rs",
        "sibling/Cargo.toml",
        "sibling/src/lib.rs",
        "sibling/src/main.rs",
        "sibling/tests/workspace.rs",
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(fixture.join(file), path).unwrap();
    }
}

#[test]
fn target_badges_follow_module_ownership_through_collapse() {
    const LIBRARY: &str = "p1/target:module-tree:lib:module_tree";
    const BINARY: &str = "p1/target:module-tree:bin:module-tree";
    const MODULES: &str = "p1/source-trees/target:module-tree:lib:module_tree/mod";
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let declaration = root.join("src/lib.rs");
    let outside = root.join("outside.rs");
    let mut source = fs::read_to_string(&declaration).unwrap();
    source.push_str("\n#[path = \"../outside.rs\"] mod outside;\n");
    fs::write(&declaration, source).unwrap();
    fs::write(&outside, "pub fn value() {}\n").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    let view = ViewId::literal(retrowork_projects::VIEW_TREE);
    let toggle = |platform: &mut Platform, id: &str| {
        platform
            .view_event(
                &ViewTarget::View(view.clone()),
                ViewEvent::TreeToggle(id.into()),
            )
            .unwrap();
    };
    let row = |platform: &Platform, id: &str| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
            panic!("expected Projects tree");
        };
        tree.visible()
            .into_iter()
            .find_map(|(_, row)| (row.id == id).then(|| row.clone()))
    };
    let problem = |file: &Path, severity| retrowork_projects::Diagnostic {
        severity,
        message: "test diagnostic".into(),
        location: Some(retrowork_projects::Location {
            file: file.to_owned(),
            line: 1,
            column: 1,
        }),
        end: None,
        details: Default::default(),
    };
    let files = ViewId::literal(retrowork_projects::VIEW_FILES);
    let files_target = ViewTarget::View(files.clone());
    platform.shell_mut().show_view(files.clone());
    platform.flush_requests().unwrap();
    let implementation = "p1/files/file:src/alternate/implementation.rs";
    for (directory, child) in [
        ("src", "p1/files/file:src/alternate"),
        ("src/alternate", implementation),
    ] {
        platform
            .view_event(
                &files_target,
                ViewEvent::TreeToggle(format!("p1/files/file:{directory}")),
            )
            .unwrap();
        settle(&mut platform, "the Files directory opens", |p| {
            matches!(p.view_content(&files), Some(ViewContent::Tree(tree))
                if tree.visible().iter().any(|(_, row)| row.id == child))
        });
    }
    platform
        .view_event(
            &files_target,
            ViewEvent::TreeActivate(implementation.into()),
        )
        .unwrap();
    settle(&mut platform, "the Files document opens", |p| {
        p.shell()
            .active_document()
            .is_some_and(|document| document.provider.session().is_some())
    });
    let document = platform.shell().active_document().unwrap();
    assert_eq!(
        document.backing_file().unwrap(),
        root.join("src/alternate/implementation.rs")
    );
    let id = document.id;
    let edited = "mod missing;\npub mod inside {}\n";
    edit_policy_source(&mut platform, id, edited);
    settle(
        &mut platform,
        "a Files edit marks its undisclosed crate",
        |p| row(p, LIBRARY).is_some_and(|row| !row.expanded && row.state() == "[error]"),
    );
    let Some(ViewContent::Tree(tree)) = platform.view_content(&files) else {
        panic!("expected Files tree");
    };
    assert!(
        tree.visible()
            .iter()
            .any(|(_, row)| { row.id == implementation && row.state() == "[error]" })
    );
    assert!(
        platform
            .shell()
            .document(id)
            .unwrap()
            .provider
            .session()
            .is_some_and(|source| {
                source.text() == edited
                    && source
                        .diagnostics()
                        .iter()
                        .any(|diagnostic| diagnostic.severity == Severity::Error)
            })
    );
    assert_eq!(row(&platform, BINARY).unwrap().state(), "");
    edit_policy_source(&mut platform, id, "pub mod inside {}\n");
    settle(
        &mut platform,
        "the crate badge clears after fixing the edit",
        |p| row(p, LIBRARY).unwrap().state().is_empty(),
    );

    toggle(&mut platform, LIBRARY);
    toggle(&mut platform, BINARY);
    settle(&mut platform, "both crate trees are available", |p| {
        row(p, &format!("{MODULES}/outside:1")).is_some()
            && row(
                p,
                "p1/source-trees/target:module-tree:bin:module-tree/mod/executable:1",
            )
            .is_some()
    });

    for (name, implementation) in [
        ("renamed", root.join("src/alternate/implementation.rs")),
        ("outside", outside),
    ] {
        let module = format!("{MODULES}/{name}:1");
        projects.set_background_problems(
            &root,
            "test",
            vec![
                problem(&declaration, Severity::Warning),
                problem(&implementation, Severity::Error),
            ],
        );
        assert_eq!(row(&platform, &module).unwrap().state(), "[error]");
        platform
            .view_event(
                &ViewTarget::View(view.clone()),
                ViewEvent::TreeSelect(LIBRARY.into()),
            )
            .unwrap();
        settle(
            &mut platform,
            "the owning crate aggregates errors before warnings",
            |p| row(p, LIBRARY).unwrap().state() == "[error]",
        );
        assert_eq!(row(&platform, BINARY).unwrap().state(), "");
        toggle(&mut platform, LIBRARY);
        assert!(row(&platform, &module).is_none());
        assert_eq!(row(&platform, LIBRARY).unwrap().state(), "[error]");
        toggle(&mut platform, LIBRARY);
        settle(&mut platform, "reopening resolves the module again", |p| {
            row(p, &module).is_some_and(|row| row.state() == "[error]")
        });
    }
}

#[test]
fn projects_follow_the_active_file_into_closed_modules_and_to_a_created_one() {
    const LIBRARY: &str = "p1/target:module-tree:lib:module_tree";
    const MODULES: &str = "p1/source-trees/target:module-tree:lib:module_tree/mod";
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    fs::create_dir(root.join("src/disabled_file")).unwrap();
    fs::write(root.join("src/disabled_file/below.rs"), "").unwrap();
    fs::write(root.join("src/disabled_file.rs"), "pub mod below;\n").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let toggle_library = |platform: &mut Platform| {
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_TREE)),
                ViewEvent::TreeToggle(LIBRARY.into()),
            )
            .unwrap();
    };
    let tree = |platform: &Platform| {
        let view = ViewId::literal(retrowork_projects::VIEW_TREE);
        match platform.view_content(&view) {
            Some(ViewContent::Tree(tree)) => tree,
            _ => panic!("expected Projects tree"),
        }
    };
    let shows = |platform: &Platform, row: &str| {
        let tree = tree(platform);
        tree.selected.as_deref() == Some(row)
            && tree.visible().iter().any(|(_, node)| node.id == row)
    };
    let nested = format!("{MODULES}/nested:1");
    let deeper = format!("{nested}/deeper:1");

    // Who looks for a module finds it in closed targets, too.
    let search = |platform: &mut Platform, typed: &str| {
        let view = ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_TREE));
        let event = ViewEvent::TreeSearch(typed.into());
        platform.view_event(&view, event).unwrap();
    };
    let is_offered = |p: &Platform| !nodes_to(&tree(p).roots, &deeper).is_empty();
    assert!(!is_offered(&platform));
    search(&mut platform, "deeper");
    settle(&mut platform, "the module is offered", is_offered);
    search(&mut platform, "");
    assert!(!is_offered(&platform));

    let document = open(&mut platform, &root.join("src/nested/deeper.rs"));
    settle(&mut platform, "the module's row is revealed", |p| {
        shows(p, &deeper)
    });

    // Reading the modules again after an edit does not move the highlight.
    edit_policy_source(&mut platform, document, "pub mod typed {}\n");
    settle(&mut platform, "the edited module shows its child", |p| {
        assert!(shows(p, &deeper));
        (tree(p).visible().iter()).any(|(_, node)| node.id == deeper && node.is_folder)
    });

    // The build configuration turns the disabled module and the one below it off.
    let disabled = format!("{MODULES}/disabled_file:1");
    for (path, row) in [
        ("src/main.rs", "p1/target:module-tree:bin:module-tree"),
        ("src/disabled_file.rs", &disabled),
        ("src/disabled_file/below.rs", &format!("{disabled}/below:1")),
        ("src/lib.rs", LIBRARY),
        ("src/nested/deeper.rs", &deeper),
    ] {
        if (tree(&platform).visible().iter()).any(|(_, node)| node.id == LIBRARY && node.expanded) {
            toggle_library(&mut platform);
        }
        open(&mut platform, &root.join(path));
        settle(&mut platform, "the open file's row is highlighted", |p| {
            shows(p, row)
        });
    }
    open(&mut platform, &root.join("Cargo.toml"));
    assert_eq!(tree(&platform).selected, None);

    let parent = open(&mut platform, &root.join("src/nested/mod.rs"));
    settle(&mut platform, "the parent module is highlighted", |p| {
        shows(p, &nested)
    });
    edit_policy_source(
        &mut platform,
        parent,
        "pub mod deeper;\npub mod fresh;\npub struct Plain;\n",
    );
    let created = root.join("src/nested/fresh.rs");
    let pick = |platform: &mut Platform, (title, line), is_done: fn(&Platform) -> bool| {
        let source = platform.shell().document(parent).unwrap();
        let session = source.provider.session().unwrap();
        session.set_cursor(TextPoint::new(line, 12));
        choose_code_action(platform, title, is_done);
    };
    let preview = |platform: &mut Platform, action| {
        pick(platform, action, has_preview);
        // The user looks around in the tree before deciding.
        toggle_library(platform);
        assert!(!shows(platform, &nested));
    };
    let create = ("Create module at", 2);

    // Without a created file to go to, the tree returns to the editor's file.
    preview(&mut platform, create);
    assistance_event(&mut platform, PreviewDecision::Cancel.into()).unwrap();
    settle(&mut platform, "the tree follows after Cancel", |p| {
        shows(p, &nested)
    });
    toggle_library(&mut platform);
    pick(&mut platform, ("Generate impl for", 3), is_applied);
    settle(&mut platform, "the impl is there", |platform| {
        text(platform, parent).contains("impl Plain")
    });
    settle(&mut platform, "the tree follows after an edit", |p| {
        shows(p, &nested)
    });
    preview(&mut platform, create);
    fs::write(&created, "").unwrap();
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
    settle(&mut platform, "the tree follows after a failure", |p| {
        p.shell().status().starts_with("Cannot apply") && shows(p, &nested)
    });
    assert_eq!(platform.shell().active_document().unwrap().id, parent);
    fs::remove_file(&created).unwrap();

    // The quick fix opens the module it creates, under a closed target.
    preview(&mut platform, create);
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
    settle(&mut platform, "the created module is current", |p| {
        let active = p.shell().active_document().unwrap();
        active.backing_file() == Some(created.as_path()) && active.provider.session().is_some()
    });
    settle(&mut platform, "the created module is revealed", |p| {
        shows(p, &format!("{nested}/fresh:1"))
    });
    assert_eq!(
        platform
            .services()
            .get::<ProjectWorkspace>()
            .unwrap()
            .scope(),
        Scope::Target {
            unit: "module-tree".into(),
            target: "lib:module_tree".into()
        },
        "only the click on the target changed what Build applies to"
    );

    platform
        .execute(&CommandId::literal(COMMAND_UNDO_EDIT), None)
        .unwrap();
    settle(&mut platform, "undo removes the module and its tab", |p| {
        !created.exists() && p.shell().active_document().unwrap().id == parent
    });
    settle(&mut platform, "the parent is highlighted again", |p| {
        shows(p, &nested)
    });
}

#[test]
fn crate_module_trees_follow_unsaved_declarations_and_the_build_configuration() {
    const LIB: &str = "p1/source-trees/target:module-tree:lib:module_tree";
    const BIN: &str = "p1/source-trees/target:module-tree:bin:module-tree";
    const EXTRA: &str = "cfg(feature = \"extra\")";

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let files = Guarded::disk();
    let mut platform = platform_builder().files(Arc::new(files.clone())).build();
    open_project(&mut platform, &root);
    // No server starts for a source while it is not known which package that belongs to.
    let analyzer = files.pause(|_, path| path.ends_with("src/alternate/Cargo.toml"));
    let view = ViewId::literal(retrowork_projects::VIEW_TREE);
    let send = |platform: &mut Platform, event: ViewEvent| {
        platform
            .view_event(&ViewTarget::View(view.clone()), event)
            .unwrap();
    };
    fn label(platform: &Platform, id: &str) -> Option<String> {
        fn find(rows: &[retrowork_platform::TreeNode], id: &str) -> Option<String> {
            rows.iter().find_map(|row| {
                (row.id == id)
                    .then(|| detailed_label(row))
                    .or_else(|| find(&row.children, id))
            })
        }
        match platform.view_content(&ViewId::literal(retrowork_projects::VIEW_TREE)) {
            Some(ViewContent::Tree(tree)) => find(&tree.roots, id),
            _ => panic!("expected Projects tree"),
        }
    }
    let comes = |platform: &mut Platform, id: &str, text: &str| {
        settle(platform, &format!("{id} reads {text}"), |p| {
            label(p, id).as_deref() == Some(text)
        });
    };
    let shows = |platform: &mut Platform, file: &str, point: TextPoint| {
        settle(platform, &format!("{file} shows {point}"), |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file().is_some_and(|path| path.ends_with(file))
                    && doc.provider.session().is_some()
                    && matches!(doc.provider.content(p.shell()), ViewContent::Source(source)
                        if source.reveal.is_some_and(|jump| jump.point == point))
            })
        });
    };
    let nested = format!("{LIB}/mod/nested:1");
    let renamed = format!("{LIB}/mod/renamed:1");
    let disabled = format!("{LIB}/mod/disabled_file:1");
    let default_branch = format!("{LIB}/mod/default_branch:1");

    // The modules of both targets are read without a language server, also in
    // the parts that the build leaves out.
    for target in [LIB, BIN] {
        let target = target.replace("/source-trees/", "/");
        send(&mut platform, ViewEvent::TreeToggle(target));
    }
    comes(&mut platform, &format!("{nested}/deeper:1"), "deeper");
    comes(
        &mut platform,
        &format!("{BIN}/mod/executable:1"),
        "executable",
    );
    for (id, text) in [
        (format!("{LIB}/mod/inline:1/child:1"), "child".to_owned()),
        (format!("{renamed}/inside:1"), "inside".to_owned()),
        (
            format!("{LIB}/mod/optional:1"),
            format!("optional (inactive, {EXTRA})"),
        ),
        (
            disabled.clone(),
            format!("disabled_file (inactive, {EXTRA})"),
        ),
        (format!("{disabled}/hidden_child:1"), "hidden_child".into()),
        (
            default_branch.clone(),
            "default_branch (cfg(not(feature = \"extra\")))".to_owned(),
        ),
    ] {
        assert_eq!(label(&platform, &id), Some(text), "{id}");
    }

    // A row leads to the file of its module, and a command to its declaration.
    send(&mut platform, ViewEvent::TreeActivate(renamed.clone()));
    settle(&mut platform, "the module's file opens", |p| {
        p.shell().active_document().is_some_and(|doc| {
            (doc.backing_file()).is_some_and(|path| path.ends_with("alternate/implementation.rs"))
        })
    });
    send(&mut platform, ViewEvent::TreeSelect(renamed.clone()));
    platform
        .execute(&CommandId::literal("projects.open-declaration"), None)
        .unwrap();
    shows(&mut platform, "src/lib.rs", TextPoint::new(8, 9));

    // The rows follow the text as it is typed, and the disk again after it.
    let id = platform.shell().active_document().unwrap().id;
    let edited = "/* 🔧 */ mod updated { mod new_child {} }\nmod gone;\n";
    edit_policy_source(&mut platform, id, edited);
    let child = format!("{LIB}/mod/updated:1/new_child:1");
    comes(&mut platform, &child, "new_child");
    comes(
        &mut platform,
        &format!("{LIB}/mod/gone:1"),
        "gone (file not found)",
    );
    assert_eq!(label(&platform, &nested), None);
    send(&mut platform, ViewEvent::TreeActivate(child));
    let column = edited[..edited.find("new_child").unwrap()].chars().count() + 1;
    shows(&mut platform, "src/lib.rs", TextPoint::new(1, column));
    platform.close_document(id);
    let confirmation = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&confirmation, true);
    comes(&mut platform, &nested, "nested");

    // A build configuration decides what is left out.
    for (name, off, on) in [
        ("Extra", &default_branch, &disabled),
        ("Default", &disabled, &default_branch),
    ] {
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
                Some(&json!({ "name": name })),
            )
            .unwrap();
        settle(&mut platform, "the configuration applies", |p| {
            label(p, off).is_some_and(|text| text.contains("(inactive, "))
                && label(p, on).is_some_and(|text| !text.contains("inactive"))
        });
    }

    // They follow other programs that remove, add and change files.
    let deeper = root.join("src/nested/deeper.rs");
    fs::remove_file(&deeper).unwrap();
    let row = format!("{nested}/deeper:1");
    comes(&mut platform, &row, "deeper (file not found)");
    fs::write(&deeper, "").unwrap();
    comes(&mut platform, &row, "deeper");
    let open_one = root.join("src/alternate/implementation.rs");
    fs::write(open_one, "pub mod reloaded {}\n").unwrap();
    comes(&mut platform, &format!("{renamed}/reloaded:1"), "reloaded");

    // rust-analyzer notices also what they write into files that are closed.
    assert!(state(&platform).is_none() && analyzer.has_come());
    drop(analyzer);
    open(&mut platform, &root.join("src/main.rs"));
    ready(&mut platform);
    fs::write(root.join("src/nested/mod.rs"), "pub mod changed {}\n").unwrap();
    comes(&mut platform, &format!("{nested}/changed:1"), "changed");
}

#[test]
fn one_shortcut_goes_to_the_test_of_the_code_and_back() {
    let package = package();
    let file = package.path().canonicalize().unwrap().join("src/lib.rs");
    fs::write(
        &file,
        "pub fn one() -> u8 { 1 }\npub fn two() -> u8 { 2 }\n\
         #[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn first() { one(); }\n    \
         #[test]\n    fn second() { two(); }\n}\n",
    )
    .unwrap();
    let mut platform = platform();
    let id = open(&mut platform, &file);
    let go = |platform: &mut Platform, from: Option<TextPoint>, to: TextPoint| {
        if let Some(from) = from {
            platform.shell_mut().set_cursor(id, from);
            active(platform).1.unwrap().set_cursor(from);
        }
        platform
            .execute(&CommandId::literal("rust.switch-test-code"), None)
            .unwrap();
        settle(platform, &format!("the caret goes to {to}"), |p| {
            let document = p.shell().active_document().unwrap();
            matches!(document.provider.content(p.shell()), ViewContent::Source(source)
                if source.reveal.is_some_and(|jump| jump.point == to))
        });
    };
    let code = TextPoint::new(2, 23);
    let test = TextPoint::new(9, 8);
    go(&mut platform, Some(code), test);
    // Both places are kept, also where the caret went on from them.
    let further = TextPoint::new(9, 20);
    go(&mut platform, Some(further), code);
    go(&mut platform, Some(code), further);
}
