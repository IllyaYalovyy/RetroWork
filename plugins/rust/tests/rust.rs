//! The Rust module with the real rust-analyzer: start-up for a Cargo package,
//! analysis of unsaved text, diagnostics, navigation between packages,
//! restart and shutdown.

use std::{
    cell::RefCell,
    fs,
    os::unix::{fs::PermissionsExt as _, process::CommandExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use lsp_types::{
    Position, Range,
    request::{Completion, Request as _},
};
use retrowork_cargo::{CargoModule, CargoProvider};
use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_language_server::{
    COMMAND_CODE_ACTIONS, COMMAND_COMPLETE, COMMAND_DEFINITION, COMMAND_DOCUMENTATION,
    COMMAND_REFERENCES, COMMAND_RENAME, COMMAND_RESTART, COMMAND_SIGNATURE, COMMAND_SYMBOLS,
    COMMAND_UNDO_EDIT, LanguageServerModule, LanguageServers, RequestError, ServerState,
    VIEW_ASSIST, VIEW_DOCUMENTATION, VIEW_LOCATIONS,
};
use retrowork_platform::workspace_edit::PreviewDecision;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, CommandId, DocumentId, DocumentKind, Module,
    ModuleManifest, Platform, Severity, SourceChoiceEvent, TextPoint, ViewContent, ViewEvent,
    ViewId, ViewTarget,
    document_session::{DocumentSession, SourceEvent},
    task::{Captured, OutputLine, Process, ProcessSpec},
};
use retrowork_projects::{
    ActionDefinition, ActionId, COMMAND_CLOSE, COMMAND_OPEN, Interpretation, Project,
    ProjectProvider, ProjectRegistry, ProjectWorkspace, Request, Scope, SourceTreeTarget,
};
use retrowork_rust::{
    InactiveModuleSource, ModuleAnalysis, ModuleAnalysisError, ModuleDeclaration, RustModule,
    cargo_root, rust_analyzer,
};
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
    let package = package();
    let root = package.path();
    fs::create_dir_all(root.join("member/src")).unwrap();
    fs::write(root.join("member/Cargo.toml"), "").unwrap();
    assert_eq!(
        cargo_root(&root.join("src/lib.rs")),
        Some(root.to_path_buf())
    );
    assert_eq!(
        cargo_root(&root.join("member/src/main.rs")),
        Some(root.join("member"))
    );
    let outside = tempfile::tempdir().unwrap();
    assert_eq!(cargo_root(&outside.path().join("main.rs")), None);
}

#[test]
fn rust_analyzer_never_runs_project_code() {
    let spec = rust_analyzer(|_| None);
    assert_eq!(
        (
            spec.name.as_str(),
            spec.language_id.as_str(),
            spec.program.as_str()
        ),
        ("rust-analyzer", "rust", "rust-analyzer")
    );
    assert_eq!(spec.extensions, ["rs"]);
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

fn platform_builder() -> retrowork_platform::PlatformBuilder {
    Platform::builder()
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .module(LanguageServerModule)
        .module(RustModule::new(module_analysis_worker()))
}

/// A platform whose crate modules are read by the program at `worker`.
fn platform_with_worker(worker: &Path) -> Platform {
    Platform::builder()
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .module(LanguageServerModule)
        .module(RustModule::new(worker))
        .build()
}

fn platform() -> Platform {
    platform_builder().build()
}

fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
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
        .create(&root)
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
fn analyzer_process_count_ignores_helpers_and_counts_duplicate_servers() {
    let fixture = package();
    let root = fixture.path().canonicalize().unwrap();
    let mut platform = platform();
    open(&mut platform, &root.join("src/lib.rs"));
    ready_roots(&mut platform, &[(&root, 1)]);
    let server = rust_analyzers_in(&root).pop().unwrap();
    let analyzer = fs::read_link(server.join("exe")).unwrap();
    let group = server.file_name().unwrap().to_str().unwrap();

    // Keep a same-executable helper in the server's group until it gets EOF.
    let mut helper = Command::new(&analyzer)
        .arg("parse")
        .current_dir(&root)
        .process_group(group.parse().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let helper_path = PathBuf::from(format!("/proc/{}", helper.id()));
    assert_eq!(fs::read_link(helper_path.join("cwd")).unwrap(), root);
    assert_eq!(fs::read_link(helper_path.join("exe")).unwrap(), analyzer);
    assert!(in_process_group(&helper_path, group));
    assert_eq!(
        rust_analyzers_in(&root).as_slice(),
        std::slice::from_ref(&server)
    );

    let (duplicate, _input, _output) =
        Process::start(&ProcessSpec::new(analyzer.to_str().unwrap(), &root)).unwrap();
    let duplicate_path = PathBuf::from(format!("/proc/{}", duplicate.pid()));
    let processes = rust_analyzers_in(&root);
    assert_eq!(processes.len(), 2, "{processes:?}");
    assert!(processes.contains(&server));
    assert!(processes.contains(&duplicate_path));

    duplicate.kill();
    assert!(helper.wait().unwrap().success());
    assert_eq!(rust_analyzers_in(&root), [server]);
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

/// Runs `command` at `cursor` until `found` holds, since rust-analyzer
/// answers with nothing or refuses while it is still loading the workspace.
fn search(
    platform: &mut Platform,
    id: DocumentId,
    command: &str,
    cursor: TextPoint,
    found: impl Fn(&Platform) -> bool,
) {
    let loading = RequestError::Loading("rust-analyzer".into()).to_string();
    let completion_loading = format!("Complete: {loading}");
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
        match platform.execute(&command, None) {
            Ok(()) => {
                let asked = platform.shell().status().to_owned();
                settle(platform, "an answer", |platform| {
                    platform.shell().status() != asked || found(platform)
                });
            }
            Err(CommandError::Failed(reason))
                if reason == loading || (completing && reason == completion_loading) =>
            {
                platform.wait(Duration::from_millis(20));
                platform.pump();
            }
            Err(error) => panic!("{command} was refused: {error}"),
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

fn locations(platform: &Platform) -> Vec<String> {
    match platform.view_content(&ViewId::literal(VIEW_LOCATIONS)) {
        Some(ViewContent::Table(table)) => {
            table.rows.iter().map(|row| row.cells.join(" | ")).collect()
        }
        other => panic!("not a table: {other:?}"),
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
    let (lib_place, call_place) = ("greeter/src/lib.rs:1:8", "app/src/main.rs:4:29");
    search(&mut platform, id, COMMAND_REFERENCES, call, |platform| {
        let rows = locations(platform);
        rows.iter().any(|row| row.ends_with(lib_place))
            && rows.iter().any(|row| row.ends_with(call_place))
    });
    assert!(
        locations(&platform)
            .iter()
            .all(|row| row.starts_with("greeting | reference | "))
    );

    search(
        &mut platform,
        id,
        COMMAND_SYMBOLS,
        TextPoint::default(),
        |platform| {
            locations(platform)
                .iter()
                .any(|row| row.starts_with("main | Function | "))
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
    let others = [(&nested_root as &Path, 1), (&standalone as &Path, 1)];
    let all = [(&root as &Path, 2), others[0], others[1]];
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
    ready_roots(&mut platform, &others);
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
    assert_eq!(platform.shell().documents().len(), 4);
    assert!(rust_analyzers_in(&root).is_empty());
    assert_eq!(text(&platform, lib), "pub fn unsaved() {}\n");

    open_project(&mut platform, &root);
    ready_roots(&mut platform, &all);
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
        .create(&root)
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
        .module(RustModule::new(module_analysis_worker()))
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
    assert_eq!(servers.servers()[0].restarts, u32::from(edit_config));
    assert_eq!(symbols(&mut platform, document), ["existing"]);
}

/// Lets tests coordinate with Cargo discovery after it has read the package boundaries.
#[derive(Clone)]
struct DiscoveryCargo(Arc<dyn Fn(&Project) + Send + Sync>);

impl Module for DiscoveryCargo {
    fn manifest(&self) -> ModuleManifest {
        CargoModule.manifest()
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

    fn detect(&self, directory: &Path) -> bool {
        CargoProvider.detect(directory)
    }

    fn discovery_inputs(&self, project: &Project) -> Vec<PathBuf> {
        CargoProvider.discovery_inputs(project)
    }

    fn configuration_facts(
        &self,
        project: &Project,
        query: &mut dyn FnMut(&ProcessSpec) -> Result<Captured, String>,
    ) -> Result<Value, String> {
        (self.0)(project);
        CargoProvider.configuration_facts(project, query)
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

    fn parse_discovery(&self, directory: &Path, output: &Captured) -> Result<Project, String> {
        CargoProvider.parse_discovery(directory, output)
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

    fn interpret(&self, project: &Project, line: &OutputLine) -> Vec<Interpretation> {
        CargoProvider.interpret(project, line)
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
    ready_roots(&mut platform, &[(&root, 1)]);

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

/// The lines of the Assistance view, indented by depth.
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
fn rust_analyzer_documents_signs_and_completes_only_on_request() {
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
    assert_eq!(
        text(&platform, id),
        typed.replace("greeter::gre", "greeter::greeting()"),
        "completion status: {}",
        platform.shell().status()
    );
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
    platform
        .execute(&CommandId::literal(COMMAND_COMPLETE), None)
        .unwrap();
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
    let mut platform = platform();
    let main = open(&mut platform, &main_path);
    ready_roots(&mut platform, &[(&root, 1)]);

    let files = preview_salutation(&mut platform, main);
    assert_eq!(files.len(), 3);
    assert!(files.iter().any(|file| file.path == lib_path
        && file.after.as_deref().unwrap().matches("salutation").count() == 2));
    assert_eq!(text(&platform, main), main_source);
    assert_eq!(fs::read_to_string(&lib_path).unwrap(), lib_source);
    let fail = std::sync::atomic::AtomicBool::new(true);
    let target = lib_path.clone();
    let earlier = usage_path.clone();
    platform.shell_mut().before_workspace_write(move |path| {
        if path == target && fail.swap(false, std::sync::atomic::Ordering::Relaxed) {
            assert!(fs::read_to_string(&earlier).unwrap().contains("salutation"));
            return Err(std::io::Error::other("injected write failure"));
        }
        Ok(())
    });
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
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
            .execute(&CommandId::literal(COMMAND_RENAME), None)
            .unwrap();
        assistance_event(platform, ViewEvent::InputSubmitted("salutation".into())).unwrap();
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

    let ask = |platform: &mut Platform| {
        platform
            .execute(&CommandId::literal(COMMAND_CODE_ACTIONS), None)
            .unwrap();
        settle(platform, "a code action answer", |platform| {
            let status = platform.shell().status();
            !status.contains("reading the workspace") && !status.contains("asking about")
        });
    };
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
        let point = TextPoint::new(line, line_start.len());
        session.set_cursor(point);
        let deadline = Instant::now() + Duration::from_secs(60);
        let pick = loop {
            ask(&mut platform);
            if let Some(list) = platform.shell().source_choices()
                && let Some(row) = list.rows.iter().position(|row| row.label == title)
            {
                break SourceChoiceEvent::Accept {
                    presentation: list.presentation,
                    row,
                };
            }
            assert!(
                Instant::now() < deadline,
                "missing {title}: {:?} ({})",
                platform.shell().source_choices(),
                platform.shell().status()
            );
            platform.wait(Duration::from_millis(20));
            platform.pump();
        };
        assistance_event(&mut platform, pick.into()).unwrap();
        let Some(ViewContent::EditPreview(files)) =
            platform.view_content(&ViewId::literal(VIEW_ASSIST))
        else {
            panic!("missing preview: {}", platform.shell().status());
        };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, main);
        assert_eq!(files[0].before.as_deref(), Some(before.as_str()));
        let after = files[0].after.as_deref().unwrap();
        assert!(after.contains(added), "{after}");
        assert_eq!(after.replacen(added, "", 1), before);
        assert_eq!(session.text(), before);
        assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
        assert_eq!(session.text(), after);
        platform
            .execute(&CommandId::literal(COMMAND_UNDO_EDIT), None)
            .unwrap();
        assert_eq!(session.text(), before);
        session.set_cursor(point);
        ask(&mut platform);
        let list = platform.shell().source_choices().unwrap();
        let row = list.rows.iter().position(|row| row.label == title).unwrap();
        let pick = SourceChoiceEvent::Accept {
            presentation: list.presentation,
            row,
        };
        assistance_event(&mut platform, pick.into()).unwrap();
        assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
        assert_eq!(session.text(), after);
        before = after.to_owned();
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
        platform
            .execute(&CommandId::literal(COMMAND_CODE_ACTIONS), None)
            .unwrap();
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
    let choice = code_action(&mut platform, "Extract module to file");
    assistance_event(&mut platform, choice.into()).unwrap();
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
    assert_eq!(defaults["cachePriming"]["enable"], false);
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
        .create(&root)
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
            tree(p, &health).roots == healthy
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
    let expand = |platform: &mut Platform| {
        platform
            .execute(&CommandId::literal("rust.expand-macro"), None)
            .unwrap();
    };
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
    assert_eq!(platform.persisted_state().documents.len(), 1);
    assert_eq!(platform.persisted_state().active_document, None);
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
    session.set_cursor(TextPoint::new(5, 5));
    expand(&mut platform);
    settle(&mut platform, "the non-macro explanation", |platform| {
        status(platform, "No macro expansion at the cursor")
    });
    session.set_cursor(TextPoint::new(4, 20));
    expand(&mut platform);
    settle(&mut platform, "the policy explanation", |platform| {
        status(platform, "Expansion had errors:")
            && status(platform, "Procedural macros are disabled by project policy")
    });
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
            .module(RustModule::new(module_analysis_worker()))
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
    fs::write(&local_state, "blocks creating the settings directory").unwrap();
    activate_policy(&mut platform, "proc-macros");
    let failed = platform.view_event(
        &ViewTarget::View(ViewId::literal(POLICY_VIEW)),
        ViewEvent::TreeActivate("enable".into()),
    );
    assert!(failed.unwrap_err().to_string().contains("cannot write"));
    assert!(policy_row(&platform, "generated").is_some());
    fs::remove_file(&local_state).unwrap();
    activate_policy(&mut platform, "proc-macros");
    activate_policy(&mut platform, "enable");
    assert!(policy_row(&platform, "generated").is_none());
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
    platform.begin_shutdown();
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
    let ViewContent::ComponentTable(table) = result else {
        panic!("expected retained diagnostics in Problems");
    };
    assert!(table.rows.iter().any(|row| row.cells[1] == "test error"));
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
    assert_eq!(
        platform
            .shell()
            .active_view(retrowork_platform::ViewLocation::Bottom),
        Some(&view)
    );
    platform.view_content(&view).unwrap()
}

#[test]
fn a_closed_workspace_edit_qualifies_the_last_success_after_commit_and_undo() {
    use retrowork_platform::workspace_edit::{FileImage, Target, WorkspaceEdit};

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
    let change = Target::capture(platform.shell(), source.clone(), 1024)
        .unwrap()
        .change(
            Some(FileImage::new("pub fn changed() {}\n".into())),
            None,
            None,
        )
        .unwrap();
    let mut edit = WorkspaceEdit::new(vec![change]).unwrap();
    edit.apply(platform.shell_mut()).unwrap();
    platform.flush_requests().unwrap();
    assert!(cargo_status(&platform, "saved sources changed"));
    assert_eq!(
        fs::read_to_string(&source).unwrap(),
        "pub fn changed() {}\n"
    );

    platform.execute(&check, None).unwrap();
    settle(&mut platform, "the new saved sources pass", |p| {
        cargo_status(p, "Cargo: Check passed") && !cargo_status(p, "saved sources changed")
    });
    edit.undo(platform.shell_mut()).unwrap();
    platform.flush_requests().unwrap();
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
    settle(&mut platform, "the launch asks to save", |p| {
        p.shell().status().starts_with("Save files before")
    });
    let question = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&question, true);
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
        panic!("expected live Build Output after opening its tab");
    };
    assert!(live.header.unwrap().text.contains("Build"));

    let completed = save.run();
    assert!(completed.succeeded());
    drop(completed);
    platform.shell_mut().document_save_finished(source, true);
    platform.flush_requests().unwrap();
    assert!(
        !platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| event.kind == "task.started")
    );

    platform.execute(&check, None).unwrap();
    settle(&mut platform, "the retry asks to save", |p| {
        p.shell().status().starts_with("Save files before")
    });
    let question = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&question, true);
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
        .module(RustModule::new(module_analysis_worker()))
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

fn problem_rows(platform: &Platform) -> Vec<Vec<String>> {
    let ViewContent::ComponentTable(table) = platform
        .view_content(&ViewId::literal(retrowork_projects::VIEW_PROBLEMS))
        .unwrap()
    else {
        panic!("missing Problems table");
    };
    table.rows.iter().map(|row| row.cells.clone()).collect()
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
            retrowork_platform::task::shell_word(marker.to_str().unwrap())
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

    let oversized = "x".repeat(retrowork_platform::task::MAX_STDOUT_RECORD_BYTES + 1);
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
fn completed_save_checks_reuse_artifacts_until_disabled_or_closed() {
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

    let mut platform = platform();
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
    activate_policy(&mut platform, "check-off");
    settle(
        &mut platform,
        "artifacts removed after disabling checks",
        |_| !output.exists(),
    );

    let mark = platform.shell().trace().last_seq();
    activate_policy(&mut platform, "check-cargo");
    activate_policy(&mut platform, "enable");
    settle(
        &mut platform,
        "re-enabled checks run on the saved sources",
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "rust.check.published")
        },
    );
    let all = runs();
    let new_output = Path::new(all.strip_prefix(&first).unwrap().trim());
    assert_ne!(new_output, output);
    assert!(new_output.join("generated.rs").is_file());
    platform
        .execute(&CommandId::literal(COMMAND_CLOSE), None)
        .unwrap();
    settle(
        &mut platform,
        "artifacts removed after closing the project",
        |_| !new_output.exists(),
    );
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
            "{}\n[[build]]\nname = \"Debug\"\ncargo-arguments = [\"--target-dir=target/retrowork-check\"]\n",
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
    assert!(root.join("target/retrowork-check/debug").is_dir());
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
    settle(
        &mut platform,
        "artifacts removed after disabling checks",
        |_| !directories[0].exists(),
    );
    assert!(!leader.exists());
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
        ViewContent::ComponentTable(_)
    ));
    let started = trace(&platform, "rust.check.started").len();
    // Deliver the save without pumping the inbox that will reap the cancelled check.
    session.edit(original.as_str().into());
    let completed = session.save().unwrap().run();
    assert!(completed.succeeded());
    drop(completed);
    platform
        .shell_mut()
        .document_save_finished(session.path(), true);
    platform.flush_requests().unwrap();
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
    let run = CommandId::literal("rust.run-at-cursor");
    let test = CommandId::literal("rust.test-at-cursor");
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
    let command = CommandId::literal("rust.test-at-cursor");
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
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_RERUN_LAST),
            None,
        )
        .unwrap();
    let confirmation = platform.shell_mut().take_confirmation().unwrap();
    assert!(
        confirmation
            .question()
            .detail
            .contains("lib sample · tests")
    );
    platform.answer_confirmation(&confirmation, true);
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
    let Some(ViewContent::Tree(results)) =
        platform.view_content(&ViewId::literal(retrowork_projects::VIEW_TESTS))
    else {
        panic!("missing Test Results")
    };
    let labels: Vec<_> = results
        .visible()
        .into_iter()
        .map(|(_, node)| node.label.as_str())
        .collect();
    assert!(
        labels
            .iter()
            .any(|label| label.contains("1 passed, 1 failed")),
        "{labels:?}"
    );
    assert!(labels.contains(&"passed  tests::passes"), "{labels:?}");
    assert!(
        labels
            .iter()
            .any(|label| label.starts_with("FAILED  tests::fails")),
        "{labels:?}"
    );
    assert!(
        labels
            .iter()
            .all(|label| !label.contains("other::tests::fails")),
        "{labels:?}"
    );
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
    let view = ViewId::literal(retrowork_projects::VIEW_TESTS);
    for (member, command, expected) in [
        ("alpha", "rust.run-at-cursor", "1 passed, 0 failed"),
        ("beta", "rust.test-at-cursor", "128 passed, 2 failed"),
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
        let Some(ViewContent::Tree(results)) = platform.view_content(&view) else {
            panic!("missing Test Results")
        };
        let labels: Vec<_> = results
            .visible()
            .into_iter()
            .map(|(_, node)| node.label.as_str())
            .collect();
        assert!(labels[0].contains(expected), "{:?}", labels[0]);
        assert!(
            labels
                .iter()
                .all(|label| !label.contains("other::tests::outside"))
        );
        if member == "alpha" {
            assert!(labels.contains(&"passed  tests::only_alpha"));
        } else {
            assert!(
                labels
                    .iter()
                    .any(|label| label.starts_with("FAILED  tests::beta_129"))
            );
            assert!(!labels.contains(&"passed  tests::only_alpha"));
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
    assert_test_counts(&platform, &view, "0 passed, 2 failed");

    let marker = root.join("beta/fail-all");
    fs::write(&marker, "").unwrap();
    run_module_action(&mut platform, &CommandId::literal("rust.test-at-cursor"));
    assert_test_counts(&platform, &view, "0 passed, 130 failed");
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
    assert_test_counts(&platform, &view, "128 passed, 2 failed");
}

fn run_module_action(platform: &mut Platform, command: &CommandId) -> u64 {
    let after = platform.shell().trace().since(0).last().unwrap().seq;
    assert_eq!(platform.command_disabled_reason(command, None), None);
    platform.execute(command, None).unwrap();
    wait_for_module_result(platform, after);
    after
}

fn assert_test_counts(platform: &Platform, view: &ViewId, expected: &str) {
    let Some(ViewContent::Tree(results)) = platform.view_content(view) else {
        panic!("missing Test Results");
    };
    let label = &results.roots[0].label;
    assert!(label.contains(expected), "{label}");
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
    settle(&mut platform, "the shared save prompt", |platform| {
        platform
            .shell()
            .status()
            .starts_with("Save files before Debug build")
    });
    let question = platform
        .shell_mut()
        .take_confirmation()
        .expect("shared save prompt");
    assert_eq!(question.question().agree, "Save and Continue");
    platform.answer_confirmation(&question, true);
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
    let mut platform = platform();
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

#[test]
fn debug_breakpoint_follows_edits_and_reopens_from_local_state() {
    let fixture = debug_fixture();
    let state = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let file = root.join("src/main.rs");
    let make_platform = || {
        platform_builder()
            .state_store(retrowork_platform::StateStore::new(
                state.path().join("state.json"),
            ))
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
    first.gutter_click(retrowork_platform::GutterClick {
        document: id,
        revision: source.revision(),
        line: 13,
    });
    source.edit(format!("// Insert a line\n{}", fs::read_to_string(&file).unwrap()).into());
    debug_command(&mut first, retrowork_editor::COMMAND_SAVE);
    settle(&mut first, "the source reaches disk", |_| {
        !source.status().dirty
    });
    assert!(
        source
            .gutter_marks()
            .iter()
            .any(|mark| mark.mark.kind == "breakpoint" && mark.mark.line == 14)
    );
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
    assert!(
        session
            .gutter_marks()
            .iter()
            .any(|mark| mark.mark.line == 14 && mark.mark.description == "Unverified breakpoint")
    );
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
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    for (program, reason) in [
        (root.join("missing-adapter"), "cannot start"),
        (script, "fixture rejected the launch"),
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
        let Some(ViewContent::Tree(tree)) = platform.view_content(&results) else {
            panic!("expected Test Results");
        };
        let suite = tree
            .roots
            .iter()
            .find(|suite| {
                suite
                    .children
                    .iter()
                    .any(|test| test.label == format!("passed  selected_{package}"))
            })
            .unwrap();
        let test = suite
            .children
            .iter()
            .find(|test| test.label == "passed  selected")
            .unwrap();
        let bounded = |line: &str| {
            line.starts_with("verbose: ")
                && line.ends_with(" …")
                && line.len() <= retrowork_platform::task::MAX_LINE_BYTES
                && !line.contains('�')
        };
        assert!(test.children.iter().any(|line| bounded(&line.label)));
        let output = ViewId::literal(retrowork_projects::VIEW_OUTPUT);
        let Some(ViewContent::Text(output)) = platform.view_content(&output) else {
            panic!("expected Build Output");
        };
        let verbose: Vec<_> = output
            .lines
            .iter()
            .filter(|line| line.text.starts_with("verbose: "))
            .collect();
        assert_eq!(verbose.len(), if target_scoped { 1 } else { 2 });
        assert!(verbose.iter().all(|line| bounded(&line.text)));
        platform
            .view_event(
                &ViewTarget::View(results.clone()),
                ViewEvent::TreeSelect(test.id.clone()),
            )
            .unwrap();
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
    platform
        .view_event(&target, ViewEvent::FilterChanged(pid.clone()))
        .unwrap();
    let ViewContent::Table(table) = platform
        .view_content(&ViewId::literal("rust.debug.processes"))
        .unwrap()
    else {
        panic!("expected a process table");
    };
    let row = table
        .rows
        .iter()
        .position(|row| row.cells[1] == pid)
        .unwrap();
    platform
        .view_event(&target, ViewEvent::RowSelect(row))
        .unwrap();
    platform
        .view_event(&target, ViewEvent::InputSubmitted(pid))
        .unwrap();
    debug_status(&mut platform, "debug.frame", "1", 0);
    assert!(!debug_trace(&platform, 0, "debug.source-unavailable", ""));
    let stack = ViewId::literal("rust.debug.stack");
    let summary = |platform: &Platform| {
        let Some(ViewContent::ComponentTable(table)) = platform.view_content(&stack) else {
            panic!("expected the stack table");
        };
        table.summary
    };
    assert_eq!(summary(&platform), "More frames omitted");
    let stack_target = ViewTarget::View(stack.clone());
    platform
        .view_event(&stack_target, ViewEvent::RowSelect(2))
        .unwrap();
    debug_status(
        &mut platform,
        "debug.source-unavailable",
        "rebuild with debug symbols",
        0,
    );
    assert!(summary(&platform).contains("restart the process, and reattach"));
    platform
        .view_event(&stack_target, ViewEvent::RowSelect(1))
        .unwrap();
    assert_eq!(summary(&platform), "More frames omitted");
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
        reply(request, dict(threads=[dict(id=1, name="main")]))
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
            held.append((request, dict(variables=[dict(name="stale child", value="old", variablesReference=0)])))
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
            held.append((request, dict(result="stale result", variablesReference=0)))
            if len(held) == 3:
                event("output", category="stdout", output="requests held\n")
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
    let rules = ViewId::literal("rust.debug.breakpoint-options");
    let send = |platform: &mut Platform, view: &ViewId, event| {
        platform
            .view_event(&ViewTarget::View(view.clone()), event)
            .unwrap();
    };
    let has_variable = |platform: &Platform, expected: &str| {
        matches!(platform.view_content(&variables), Some(ViewContent::ComponentTree(model))
            if model.visible().iter().any(|(_, node)| node.label.contains(expected)))
    };
    let has_console = |platform: &Platform, expected: &str| {
        matches!(platform.view_content(&console), Some(ViewContent::InputText(model, _))
            if model.lines.iter().any(|line| line.text == expected))
    };
    let has_watch = |platform: &Platform, expected: &str| {
        matches!(platform.view_content(&watches), Some(ViewContent::Tree(model))
            if model.roots.iter().any(|node| node.label.contains(expected)))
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
    let Some(ViewContent::ComponentTable(table)) = platform.view_content(&stack) else {
        panic!("missing stack");
    };
    assert_eq!(table.rows[2].cells, ["Frame", "external", "No source"]);
    assert_eq!(table.rows.len(), 3);
    assert_eq!(table.summary, "More frames omitted");
    send(&mut platform, &stack, ViewEvent::RowSelect(2));
    send(&mut platform, &stack, ViewEvent::RowSelect(1));
    settle(&mut platform, "the selected frame's source loads", |p| {
        active(p).1.is_some()
    });

    debug_command(&mut platform, "rust.breakpoint");
    debug_command(&mut platform, "rust.debug.breakpoint-options");
    assert!(
        matches!(platform.view_content(&rules), Some(ViewContent::Tree(model))
        if model.roots.len() == 1 && model.roots[0].id == "condition")
    );
    send(
        &mut platform,
        &rules,
        ViewEvent::TreeSelect("condition".into()),
    );
    send(
        &mut platform,
        &rules,
        ViewEvent::InputSubmitted("sample".into()),
    );
    settle(
        &mut platform,
        "the capability-gated rule reaches the adapter",
        |p| has_console(p, "condition delivered"),
    );

    let expand = |platform: &mut Platform| {
        let Some(ViewContent::ComponentTree(model)) = platform.view_content(&variables) else {
            panic!("missing variables tree");
        };
        let id = model
            .visible()
            .iter()
            .find(|(_, node)| node.label == "sample = Sample")
            .map(|(_, node)| node.id.clone())
            .unwrap();
        send(platform, &variables, ViewEvent::TreeToggle(id));
    };
    settle(&mut platform, "reselected main frame variables", |p| {
        has_variable(p, "sample = Sample")
    });
    expand(&mut platform);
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
    expand(&mut platform);
    settle(&mut platform, "new and delayed responses arrive", |p| {
        has_console(p, "delayed replies delivered")
    });
    assert!(has_variable(&platform, "current child = new"));
    assert!(!has_variable(&platform, "stale child"));
    assert!(has_watch(&platform, "sample = fresh watch"));
    assert!(!has_console(&platform, "stale result"));

    let mark = platform.shell().trace().last_seq();
    debug_command(&mut platform, "rust.debug.stop");
    debug_status(&mut platform, "debug.ended", "", mark);
    assert!(!has_watch(&platform, "sample"));
    assert!(!has_console(&platform, "requests held"));
    assert!(!has_variable(&platform, "current child"));
    assert!(matches!(
        platform.view_content(&stack),
        Some(ViewContent::ComponentTable(table)) if table.rows.is_empty()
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

    let document = open(&mut platform, &root.join("src/nested/deeper.rs"));
    assert_eq!(tree(&platform).selected, None);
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
    let preview = |platform: &mut Platform, (title, line)| {
        let source = platform.shell().document(parent).unwrap();
        let session = source.provider.session().unwrap();
        session.set_cursor(TextPoint::new(line, 12));
        let choice = code_action(platform, title);
        assistance_event(platform, choice.into()).unwrap();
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
    preview(&mut platform, ("Generate impl for", 3));
    assistance_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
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

fn open_module_source(platform: &mut Platform, path: &Path) -> DocumentId {
    platform.shell_mut().open_document(
        DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    settle(platform, "the source opens", |p| {
        (p.shell().active_document()).is_some_and(|document| document.provider.session().is_some())
    });
    platform.shell().active_document().unwrap().id
}

/// What the visible Projects row `id` shows.
fn project_row_label(platform: &Platform, id: &str) -> Option<String> {
    let view = ViewId::literal(retrowork_projects::VIEW_TREE);
    let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
        panic!("expected Projects tree");
    };
    let rows = tree.visible();
    let (_, row) = rows.iter().find(|(_, row)| row.id == id)?;
    Some(row.display_label())
}

#[test]
fn module_browsing_explains_an_unusable_worker_and_recovers_once_it_is_restored() {
    const TARGET: &str = "p1/target:module-tree:lib:module_tree";
    const LIB: &str = "p1/source-trees/target:module-tree:lib:module_tree";

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("project");
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let worker = directory.path().join("retrowork");
    let mut platform = platform_with_worker(&worker);
    open_project(&mut platform, &root);
    let view = ViewId::literal(retrowork_projects::VIEW_TREE);
    let send = |platform: &mut Platform, event: ViewEvent| {
        platform
            .view_event(&ViewTarget::View(view.clone()), event)
            .unwrap();
    };
    let explanation = format!("{LIB}/status");
    let retry = format!("{LIB}/retry");
    let reason = format!("{LIB}/reason");
    let nested = format!("{LIB}/mod/nested:1");

    send(&mut platform, ViewEvent::TreeToggle(TARGET.into()));
    settle(&mut platform, "the tree explains the missing worker", |p| {
        project_row_label(p, &retry).is_some()
    });
    assert_eq!(
        project_row_label(&platform, &explanation).unwrap(),
        "Module analysis unavailable. Reinstall or rebuild RetroWork, then retry."
    );
    let text = project_row_label(&platform, &reason).unwrap();
    assert!(
        text.starts_with(&format!("Cannot open {}: No such file", worker.display())),
        "{text}"
    );
    assert!(matches!(state(&platform), Some(ServerState::Ready)));

    // The crate's own error stays on its row beside the explanation.
    let source = root.join("src/lib.rs");
    let saved = fs::read_to_string(&source).unwrap();
    let document = open_module_source(&mut platform, &source);
    edit_policy_source(&mut platform, document, &format!("mod missing;\n{saved}"));
    settle(&mut platform, "the crate shows its source error", |p| {
        project_row_label(p, TARGET).is_some_and(|label| label.ends_with("[error]"))
            && project_row_label(p, &explanation)
                .is_some_and(|label| label.starts_with("Module analysis unavailable"))
    });
    edit_policy_source(&mut platform, document, &saved);

    // A worker that ends without an answer says why.
    fs::write(
        &worker,
        "#!/bin/sh\necho 'no display library' >&2\nexit 3\n",
    )
    .unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
    settle(&mut platform, "the source error clears", |p| {
        project_row_label(p, TARGET).is_some_and(|label| !label.ends_with("[error]"))
            && project_row_label(p, &retry).is_some()
    });
    send(&mut platform, ViewEvent::TreeActivate(retry.clone()));
    settle(&mut platform, "the tree explains the failed worker", |p| {
        project_row_label(p, &reason).is_some_and(|label| {
            label.contains("exit status 3") && label.ends_with("no display library")
        })
    });
    assert_eq!(
        project_row_label(&platform, &explanation).unwrap(),
        "Module analysis unavailable. Its worker stopped."
    );

    fs::remove_file(&worker).unwrap();
    std::os::unix::fs::symlink(module_analysis_worker(), &worker).unwrap();
    send(&mut platform, ViewEvent::TreeActivate(retry.clone()));
    settle(&mut platform, "retrying shows the modules", |p| {
        project_row_label(p, &nested).is_some()
    });
    assert_eq!(project_row_label(&platform, &explanation), None);
    assert_eq!(project_row_label(&platform, &retry), None);
}

#[test]
fn reopening_a_target_after_the_worker_returns_shows_modules_and_their_errors() {
    const TARGET: &str = "p1/target:module-tree:lib:module_tree";
    const LIB: &str = "p1/source-trees/target:module-tree:lib:module_tree";

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("project");
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let worker = directory.path().join("retrowork");
    let mut platform = platform_with_worker(&worker);
    open_project(&mut platform, &root);
    let view = ViewId::literal(retrowork_projects::VIEW_TREE);
    let toggle = |platform: &mut Platform| {
        platform
            .view_event(
                &ViewTarget::View(view.clone()),
                ViewEvent::TreeToggle(TARGET.into()),
            )
            .unwrap();
    };
    let source = root.join("src/nested/deeper.rs");
    let document = open_module_source(&mut platform, &source);
    let saved = fs::read_to_string(&source).unwrap();
    edit_policy_source(&mut platform, document, &format!("mod missing;\n{saved}"));
    toggle(&mut platform);
    let retry = format!("{LIB}/retry");
    settle(&mut platform, "the project keeps its error badge", |p| {
        project_row_label(p, &retry).is_some()
            && project_row_label(p, "p1/unit:module-tree")
                .is_some_and(|label| label.ends_with("[error]"))
    });

    std::os::unix::fs::symlink(module_analysis_worker(), &worker).unwrap();
    toggle(&mut platform);
    settle(&mut platform, "the target closes", |p| {
        project_row_label(p, &retry).is_none()
    });
    toggle(&mut platform);
    settle(&mut platform, "the reopened target has modules", |p| {
        project_row_label(p, &format!("{LIB}/mod/nested:1"))
            .is_some_and(|label| label.ends_with("[error]"))
            && project_row_label(p, TARGET).is_some_and(|label| label.ends_with("[error]"))
    });
}

#[test]
fn crate_module_trees_follow_rust_analyzer_and_unsaved_declarations() {
    const LIB: &str = "p1/source-trees/target:module-tree:lib:module_tree";
    const BIN: &str = "p1/source-trees/target:module-tree:bin:module-tree";

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let mut platform = platform();
    open_project(&mut platform, &root);
    let view = ViewId::literal(retrowork_projects::VIEW_TREE);
    let target = ViewTarget::View(view.clone());
    let toggle = |platform: &mut Platform, id: &str| {
        platform
            .view_event(&target, ViewEvent::TreeToggle(id.into()))
            .unwrap();
    };
    fn labels(platform: &Platform) -> Vec<(String, String)> {
        let Some(ViewContent::Tree(tree)) =
            platform.view_content(&ViewId::literal(retrowork_projects::VIEW_TREE))
        else {
            panic!("expected Projects tree");
        };
        fn add(rows: &[retrowork_platform::TreeNode], labels: &mut Vec<(String, String)>) {
            for node in rows {
                labels.push((node.id.clone(), detailed_label(node)));
                add(&node.children, labels);
            }
        }
        let mut labels = Vec::new();
        add(&tree.roots, &mut labels);
        labels
    }
    let has = |platform: &Platform, id: &str, label: &str| {
        labels(platform)
            .iter()
            .any(|(row, text)| row == id && text == label)
    };
    assert!(platform.shell().documents().is_empty());
    assert!(state(&platform).is_none());
    toggle(&mut platform, LIB.replace("/source-trees/", "/").as_str());
    toggle(&mut platform, BIN.replace("/source-trees/", "/").as_str());
    assert!(!has(&platform, "p1/file:src", "src"));
    assert!(
        labels(&platform)
            .iter()
            .any(|(_, label)| label == "Waiting for rust-analyzer…")
    );

    let renamed = format!("{LIB}/mod/renamed:1");
    let inside = format!("{renamed}/inside:1");
    let nested = format!("{LIB}/mod/nested:1");
    let optional = format!("{LIB}/mod/optional:1");
    let disabled = format!("{LIB}/mod/disabled_file:1");
    let hidden_child = format!("{disabled}/hidden_child:1");
    settle(
        &mut platform,
        "both unopened targets have module trees",
        |p| {
            has(p, &inside, "inside")
                && has(p, &format!("{nested}/deeper:1"), "deeper")
                && has(p, &format!("{BIN}/mod/executable:1"), "executable")
        },
    );
    assert!(platform.shell().documents().is_empty());
    let test_target = "p1/target:sibling:test:workspace";
    toggle(&mut platform, test_target);
    settle(
        &mut platform,
        "the test target resolves its own modules",
        |p| {
            has(
                p,
                "p1/source-trees/target:sibling:test:workspace/mod/suite:1",
                "suite",
            )
        },
    );
    toggle(&mut platform, test_target);
    assert!(has(
        &platform,
        &format!("{LIB}/mod/inline:1/child:1"),
        "child"
    ));
    assert!(has(
        &platform,
        &format!("{optional}/leaf:1"),
        "leaf (inactive)"
    ));
    assert!(has(&platform, &disabled, "disabled_file (inactive)"));
    settle(
        &mut platform,
        "the inactive file contributes its children",
        |p| has(p, &hidden_child, "hidden_child (inactive)"),
    );
    toggle(&mut platform, &disabled);
    platform
        .view_event(&target, ViewEvent::TreeActivate(hidden_child.clone()))
        .unwrap();
    settle(
        &mut platform,
        "the inactive child opens its own declaration",
        |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file()
                    .is_some_and(|path| path.ends_with("src/disabled_file.rs"))
                    && matches!(doc.provider.content(p.shell()), ViewContent::Source(source)
                    if source.reveal.is_some_and(|jump| jump.point == TextPoint::new(1, 9)))
            })
        },
    );
    fs::create_dir(root.join("src/disabled_file")).unwrap();
    fs::write(
        root.join("src/disabled_file/another.rs"),
        "pub mod grandchild {}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/disabled_file.rs"),
        "pub mod hidden_child {}\npub mod another;\n",
    )
    .unwrap();
    let grandchild = format!("{disabled}/another:1/grandchild:1");
    settle(
        &mut platform,
        "inactivity also reaches nested external files",
        |p| has(p, &grandchild, "grandchild (inactive)"),
    );
    assert!(has(
        &platform,
        &format!("{LIB}/mod/default_branch:1"),
        "default_branch"
    ));

    toggle(&mut platform, &renamed);
    let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
        panic!("expected Projects tree");
    };
    assert!(tree.visible().iter().any(|(_, node)| node.id == inside));
    platform
        .execute(&CommandId::literal("projects.open-declaration"), None)
        .unwrap();
    settle(
        &mut platform,
        "the path module opens its declaration",
        |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file()
                    .is_some_and(|path| path.ends_with("src/lib.rs"))
                    && matches!(doc.provider.content(p.shell()), ViewContent::Source(source)
                    if source.reveal.is_some_and(|jump| jump.point == TextPoint::new(8, 9)))
            })
        },
    );
    settle(
        &mut platform,
        "the module remains selectable after opening its declaration",
        |p| has(p, &renamed, "renamed"),
    );
    platform
        .view_event(&target, ViewEvent::TreeSelect(renamed.clone()))
        .unwrap();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN_ITEM),
            None,
        )
        .unwrap();
    settle(
        &mut platform,
        "the path module opens its implementation",
        |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file()
                    .is_some_and(|path| path.ends_with("src/alternate/implementation.rs"))
                    && matches!(doc.provider.content(p.shell()),
                        ViewContent::Source(source)
                            if source.reveal.is_some_and(|jump| jump.point == TextPoint::new(1, 1)))
            })
        },
    );

    // Opening the editor can refresh analysis after the source jump is ready.
    settle(
        &mut platform,
        "the module tree shows the implementation's child after opening it",
        |p| has(p, &inside, "inside"),
    );

    platform
        .view_event(&target, ViewEvent::TreeActivate(disabled.clone()))
        .unwrap();
    settle(
        &mut platform,
        "the inactive module opens its declaration",
        |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file().is_some_and(|path| path.ends_with("src/lib.rs"))
                    && matches!(doc.provider.content(p.shell()),
                        ViewContent::Source(source)
                            if source.reveal.is_some_and(|jump| jump.point == TextPoint::new(16, 9)))
            })
        },
    );
    let doc = platform.shell().active_document().unwrap();
    let ViewContent::Source(source) = doc.provider.content(platform.shell()) else {
        panic!()
    };
    assert_eq!(source.reveal.unwrap().point, TextPoint::new(16, 9));
    let id = doc.id;

    // An unsaved edit replaces the old declaration set before another can publish.
    edit_policy_source(&mut platform, id, "mod transient {}\n");
    let edited = "/* 🔧 */ mod updated { mod new_child {} }\n";
    edit_policy_source(&mut platform, id, edited);
    settle(
        &mut platform,
        "the latest revision is a complete tree",
        |p| has(p, &format!("{LIB}/mod/updated:1/new_child:1"), "new_child"),
    );
    assert!(
        !labels(&platform)
            .iter()
            .any(|(id, _)| id == &nested || id == &format!("{LIB}/mod/transient:1"))
    );

    platform
        .view_event(
            &target,
            ViewEvent::TreeActivate(format!("{LIB}/mod/updated:1/new_child:1")),
        )
        .unwrap();
    let doc = platform.shell().active_document().unwrap();
    let ViewContent::Source(source) = doc.provider.content(platform.shell()) else {
        panic!("expected source");
    };
    let column = edited[..edited.find("new_child").unwrap()].chars().count() + 1;
    assert_eq!(source.reveal.unwrap().point, TextPoint::new(1, column));

    platform.close_document(id);
    let confirmation = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&confirmation, true);
    settle(
        &mut platform,
        "closing the unsaved editor restores the disk tree",
        |p| has(p, &disabled, "disabled_file (inactive)"),
    );

    fs::write(root.join("src/nested/mod.rs"), "pub mod changed {}\n").unwrap();
    settle(
        &mut platform,
        "rust-analyzer refreshed a closed module file",
        |p| has(p, &format!("{nested}/changed:1"), "changed"),
    );

    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
            Some(&json!({"name":"Extra"})),
        )
        .unwrap();
    settle(&mut platform, "cfg changes after a server restart", |p| {
        has(p, &disabled, "disabled_file")
            && has(p, &hidden_child, "hidden_child")
            && has(
                p,
                &format!("{LIB}/mod/default_branch:1"),
                "default_branch (inactive)",
            )
    });
    platform
        .view_event(&target, ViewEvent::TreeActivate(disabled.clone()))
        .unwrap();
    settle(
        &mut platform,
        "the alternate cfg resolves its external module",
        |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file()
                    .is_some_and(|path| path.ends_with("src/disabled_file.rs"))
                    && matches!(doc.provider.content(p.shell()),
                    ViewContent::Source(source)
                        if source.reveal.is_some_and(|jump| jump.point == TextPoint::new(1, 1)))
            })
        },
    );

    toggle(&mut platform, LIB.replace("/source-trees/", "/").as_str());
    toggle(&mut platform, LIB.replace("/source-trees/", "/").as_str());
    settle(&mut platform, "the expanded branch can be retried", |p| {
        has(p, &format!("{optional}/leaf:1"), "leaf")
    });
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
            Some(&json!({"name":"Default"})),
        )
        .unwrap();
    settle(
        &mut platform,
        "the default cfg restores the inactive declaration",
        |p| has(p, &disabled, "disabled_file (inactive)"),
    );
    assert!(has(&platform, &hidden_child, "hidden_child (inactive)"));
    platform
        .view_event(&target, ViewEvent::TreeActivate(disabled.clone()))
        .unwrap();
    settle(
        &mut platform,
        "the default cfg opens the declaration again",
        |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file()
                    .is_some_and(|path| path.ends_with("src/lib.rs"))
                    && matches!(doc.provider.content(p.shell()),
                    ViewContent::Source(source)
                        if source.reveal.is_some_and(|jump| jump.point == TextPoint::new(16, 9)))
            })
        },
    );
    let mut large = String::from("pub mod resumed;\n#[cfg(any())] mod bulk {\n");
    for index in 0..1024 {
        use std::fmt::Write;
        writeln!(large, "mod part{index} {{}}").unwrap();
    }
    large.push('}');
    fs::write(root.join("src/nested/resumed.rs"), "pub mod beyond {}\n").unwrap();
    fs::write(root.join("src/nested/mod.rs"), large).unwrap();
    let more = format!("{nested}/resumed:1/more");
    settle(
        &mut platform,
        "the large crate keeps its loaded branches and offers a continuation",
        |p| has(p, &more, "More modules…") && has(p, &renamed, "renamed"),
    );
    platform
        .view_event(&target, ViewEvent::TreeActivate(more))
        .unwrap();
    settle(
        &mut platform,
        "the continuation shows the external file's modules",
        |p| has(p, &format!("{LIB}/mod/beyond:1"), "beyond"),
    );
    fs::write(
        root.join("src/main.rs"),
        "mod renamed_binary {}\nfn main() {}\n",
    )
    .unwrap();
    settle(
        &mut platform,
        "the binary refreshes while the library remains on its continuation",
        |p| {
            has(p, &format!("{BIN}/mod/renamed_binary:1"), "renamed_binary")
                && has(p, &format!("{LIB}/mod/beyond:1"), "beyond")
        },
    );
    platform
        .view_event(&target, ViewEvent::TreeActivate(format!("{LIB}/back")))
        .unwrap();
    settle(&mut platform, "back restores the first page", |p| {
        has(p, &format!("{nested}/resumed:1"), "resumed")
    });
    platform
        .view_event(
            &target,
            ViewEvent::TreeActivate(format!("{nested}/resumed:1/more")),
        )
        .unwrap();
    settle(
        &mut platform,
        "the external continuation is selected again",
        |p| has(p, &format!("{LIB}/mod/beyond:1"), "beyond"),
    );
    fs::write(root.join("src/nested/mod.rs"), "pub mod replacement {}\n").unwrap();
    fs::write(
        root.join("src/main.rs"),
        "#[path = \"nested/resumed.rs\"]\nmod moved;\nfn main() {}\n",
    )
    .unwrap();
    settle(
        &mut platform,
        "the old continuation falls back to the library root",
        |p| {
            has(p, &format!("{BIN}/mod/moved:1/beyond:1"), "beyond")
                && has(p, &format!("{nested}/replacement:1"), "replacement")
                && !has(p, &format!("{LIB}/mod/beyond:1"), "beyond")
        },
    );
    // Each inline module adds a JSON object and a children array on the wire.
    let depth = 132;
    let mut source = (0..depth)
        .map(|index| format!("mod level_{index} {{\n"))
        .collect::<String>();
    // The innermost branch is wide enough to exceed the old cumulative
    // budget when its payload is scanned again for every ancestor.
    let padding = "x".repeat(768);
    for index in 0..420 {
        source.push_str(&format!("fn wide_{index}_{padding}() {{}}\n"));
    }
    source.push_str(&"}\n".repeat(depth));
    source.push_str("mod ordinary {}\nfn main() {}\n");
    fs::write(root.join("src/main.rs"), source).unwrap();
    let servers = platform.services().get::<LanguageServers>().unwrap();
    let restarts = servers.servers()[0].restarts;
    for first in (0..depth).step_by(6) {
        let first_id = format!("{BIN}/mod/level_{first}:1");
        settle(&mut platform, "the next deep module page", |p| {
            has(p, &first_id, &format!("level_{first}"))
        });
        if first == 0 {
            assert!(has(&platform, &format!("{BIN}/mod/ordinary:1"), "ordinary"));
        }
        if first + 6 < depth {
            let more = (first + 1..first + 6)
                .fold(first_id, |id, index| format!("{id}/level_{index}:1"))
                + "/more";
            platform
                .view_event(&target, ViewEvent::TreeActivate(more))
                .unwrap();
        } else {
            let last =
                (first + 1..depth).fold(first_id, |id, index| format!("{id}/level_{index}:1"));
            assert!(has(&platform, &last, &format!("level_{}", depth - 1)));
        }
    }
    open(&mut platform, &root.join("src/main.rs"));
    let outline = ViewId::literal("language-server.outline");
    let deepest = format!("level_{}", depth - 1);
    settle(
        &mut platform,
        "Outline shows the recovered deep symbols",
        |p| {
            let Some(ViewContent::Tree(tree)) = p.view_content(&outline) else {
                return false;
            };
            let rows = tree.visible();
            rows.iter()
                .any(|(level, row)| *level == depth - 1 && row.label == deepest)
                && rows
                    .iter()
                    .any(|(level, row)| *level == 0 && row.label == "ordinary")
        },
    );
    assert_eq!(servers.servers()[0].restarts, restarts);
    assert_eq!(state(&platform), Some(ServerState::Ready));
    drop(platform);
    assert!(root.join("src/lib.rs").is_file());
}

fn shared_source_workspace(root: &Path, crate_root: impl Fn(&str) -> String) {
    for folder in ["enabled", "disabled", "src", ".retrowork"] {
        fs::create_dir(root.join(folder)).unwrap();
    }
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"enabled\", \"disabled\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"disabled\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"enabled\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    for package in ["enabled", "disabled"] {
        let source = crate_root(package);
        fs::write(root.join(package).join("Cargo.toml"), format!(
            "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\npath = \"../src/{source}\"\n[features]\nextra = []\n"
        )).unwrap();
    }
    fs::write(
        root.join(".retrowork/project.toml"),
        r#"version = 1
name = "shared-crates"
provider = "cargo"
[[build]]
name = "Extra"
features = ["enabled/extra"]
"#,
    )
    .unwrap();
}

#[derive(Clone, Copy)]
enum SharedSource {
    Root,
    Child,
    RootAndChild,
}

impl SharedSource {
    fn crate_file(self, package: &str) -> String {
        match self {
            Self::Root => "shared.rs".into(),
            Self::RootAndChild if package == "enabled" => "shared.rs".into(),
            _ => format!("{package}.rs"),
        }
    }
}

fn shared_module_fixture(root: &Path, topology: SharedSource) {
    shared_source_workspace(root, |package| topology.crate_file(package));
    for package in ["enabled", "disabled"] {
        let file = topology.crate_file(package);
        if file != "shared.rs" {
            fs::write(
                root.join("src").join(file),
                "#[path = \"shared.rs\"]\nmod shared;\n",
            )
            .unwrap();
        }
    }
    fs::write(
        root.join("src/shared.rs"),
        r#"#[cfg(feature = "extra")]
#[path = "with.rs"]
mod with_extra;
#[cfg(not(feature = "extra"))]
#[path = "without.rs"]
mod without_extra;
#[cfg_attr(feature = "extra", path = "with.rs")]
#[cfg_attr(not(feature = "extra"), path = "without.rs")]
mod chosen;
/* 🦀 */ mod local { mod inner {} }
mod missing;
#[path = "gated_file.rs"]
mod gated_file;
"#,
    )
    .unwrap();
    fs::write(root.join("src/with.rs"), "mod enabled_leaf {}\r\n").unwrap();
    fs::write(root.join("src/without.rs"), "\nmod disabled_leaf {}\n").unwrap();
    fs::write(
        root.join("src/gated_file.rs"),
        "#![cfg(feature = \"extra\")]\nmod gated_leaf {}\n",
    )
    .unwrap();
}

fn assert_module_position(location: &lsp_types::Location, file: &Path, line: u32, col: u32) {
    assert_eq!(
        location.uri,
        retrowork_language_server::file_uri(file).unwrap()
    );
    assert_eq!(location.range.start, lsp_types::Position::new(line, col));
}

fn selected_module_definitions(
    worker: &Path,
    root: &Path,
    topology: SharedSource,
    configuration: &retrowork_projects::BuildConfiguration,
) -> Value {
    let mut analysis = ModuleAnalysis::load(worker, root, Some(configuration)).unwrap();
    let shared = root.join("src/shared.rs");
    let mut recorded = serde_json::Map::new();
    for (package, extra, implementation, leaf, leaf_line) in [
        ("enabled", true, "with.rs", "enabled_leaf", 0),
        ("disabled", false, "without.rs", "disabled_leaf", 1),
    ] {
        let target = SourceTreeTarget {
            package_id: None,
            unit: package.into(),
            target: format!("lib:{package}"),
            source: root.join("src").join(topology.crate_file(package)),
        };
        let mut path = Vec::new();
        if target.source != shared {
            let parents = analysis.children(&target, &[]).unwrap();
            let [parent] = parents.as_slice() else {
                panic!("{parents:?}")
            };
            assert_eq!(parent.name, "shared");
            assert_module_position(&parent.declaration, &target.source, 1, 4);
            assert_module_position(parent.definition.as_ref().unwrap(), &shared, 0, 0);
            path.push(parent.declaration.clone());
        }
        let rows = analysis.children(&target, &path).unwrap();
        let [with, without, chosen, local, missing, gated] = rows.as_slice() else {
            panic!("{rows:?}")
        };
        for (row, name, active, line) in [
            (with, "with_extra", extra, 2),
            (without, "without_extra", !extra, 5),
        ] {
            assert_eq!(row.name, name);
            assert_eq!(row.inactive, !active);
            assert_module_position(&row.declaration, &shared, line, 4);
            assert_eq!(row.definition.is_some(), active);
            if let Some(definition) = &row.definition {
                assert_module_position(definition, &root.join("src").join(implementation), 0, 0);
            }
        }
        assert_eq!(chosen.name, "chosen");
        assert!(!chosen.inactive);
        assert_module_position(
            chosen.definition.as_ref().unwrap(),
            &root.join("src").join(implementation),
            0,
            0,
        );
        assert_eq!(local.name, "local");
        assert_module_position(local.definition.as_ref().unwrap(), &shared, 9, 13);
        assert_eq!(missing.name, "missing");
        assert!(!missing.inactive && missing.definition.is_none());
        assert_eq!(gated.name, "gated_file");
        assert_module_position(&gated.declaration, &shared, 12, 4);
        assert_eq!(gated.inactive, !extra);
        assert_eq!(gated.definition.is_some(), extra);
        let gated_file = root.join("src/gated_file.rs");
        if let Some(definition) = &gated.definition {
            assert_module_position(definition, &gated_file, 0, 0);
        } else {
            let original = fs::read(&gated_file).unwrap();
            let mut gated_path = path.clone();
            gated_path.push(gated.declaration.clone());
            let source = analysis.inactive_source(&target, &gated_path).unwrap();
            assert_eq!(source.declaration.declaration, gated.declaration);
            assert!(source.declaration.inactive);
            assert_module_position(
                source.declaration.definition.as_ref().unwrap(),
                &gated_file,
                0,
                0,
            );
            let [leaf] = source.children.as_slice() else {
                panic!("{source:?}");
            };
            assert_eq!(leaf.name, "gated_leaf");
            assert!(leaf.inactive);
            assert_module_position(&leaf.declaration, &gated_file, 1, 4);
            assert_eq!(analysis.children(&target, &path).unwrap(), rows);
            assert_eq!(
                analysis.inactive_source(&target, &gated_path).unwrap(),
                source
            );
            assert_eq!(fs::read(&gated_file).unwrap(), original);
        }
        for row in [if extra { without } else { with }, missing] {
            let mut unavailable = path.clone();
            unavailable.push(row.declaration.clone());
            assert!(analysis.children(&target, &unavailable).is_err());
        }
        let mut local_path = path.clone();
        local_path.push(local.declaration.clone());
        let inner = analysis.children(&target, &local_path).unwrap();
        let [inner] = inner.as_slice() else {
            panic!("{inner:?}")
        };
        assert_eq!(inner.name, "inner");
        assert_module_position(inner.definition.as_ref().unwrap(), &shared, 9, 25);
        path.push(chosen.declaration.clone());
        let leaves = analysis.children(&target, &path).unwrap();
        let [child] = leaves.as_slice() else {
            panic!("{leaves:?}")
        };
        assert_eq!(child.name, leaf);
        assert_module_position(
            child.definition.as_ref().unwrap(),
            &root.join("src").join(implementation),
            leaf_line,
            4,
        );
        recorded.insert(
            package.into(),
            json!({
                "target": &target.target,
                "root": &target.source,
                "declarations": rows.iter().map(recorded_module).collect::<Vec<_>>(),
                "chosen_child": recorded_module(child),
            }),
        );
    }
    Value::Object(recorded)
}

fn module_analysis_worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_retrowork-module-analysis"))
}

fn module_tree_library(root: &Path) -> SourceTreeTarget {
    SourceTreeTarget {
        package_id: None,
        unit: "module-tree".into(),
        target: "lib:module_tree".into(),
        source: root.join("src/lib.rs"),
    }
}

#[test]
fn inactive_external_module_source_repeats_in_a_fresh_worker() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let mut platform = platform();
    open_project(&mut platform, &root);
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    let configuration = projects.build_configuration_for_root(&root).unwrap();
    assert_eq!(configuration.name, "Default");
    let target = module_tree_library(&root);
    let before = fs::read(&target.source).unwrap();

    let probe = || -> InactiveModuleSource {
        let mut analysis =
            ModuleAnalysis::load(module_analysis_worker(), &root, Some(&configuration)).unwrap();
        let declarations = analysis.children(&target, &[]).unwrap();
        let row = declarations
            .iter()
            .find(|row| row.name == "disabled_file")
            .unwrap();
        assert!(row.inactive && row.definition.is_none());
        let query = std::slice::from_ref(&row.declaration);
        let result = analysis.inactive_source(&target, query).unwrap();
        assert_eq!(analysis.children(&target, &[]).unwrap(), declarations);
        assert_eq!(analysis.inactive_source(&target, query).unwrap(), result);
        result
    };
    let first = probe();
    let fresh = probe();
    assert_eq!(first, fresh);
    assert_eq!(fs::read(&target.source).unwrap(), before);
    assert_eq!(first.declaration.name, "disabled_file");
    assert!(first.declaration.inactive);
    assert_module_position(&first.declaration.declaration, &target.source, 15, 8);
    assert_eq!(
        first.declaration.declaration.range.end,
        Position::new(15, 21)
    );
    let source = first.declaration.definition.as_ref().unwrap();
    let file = root.join("src/disabled_file.rs");
    assert_module_position(source, &file, 0, 0);
    assert_eq!(source.range, Range::default());
    let [child] = first.children.as_slice() else {
        panic!("{:?}", first.children);
    };
    assert_eq!(child.name, "hidden_child");
    assert!(child.inactive);
    assert_module_position(&child.declaration, &file, 0, 8);
    assert_eq!(child.declaration.range.end, Position::new(0, 20));

    if let Some(directory) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        let version = include_str!("../Cargo.toml")
            .lines()
            .find_map(|line| line.strip_prefix("ra_ap_hir_def = \"=")?.strip_suffix('"'))
            .unwrap();
        fs::write(
            PathBuf::from(directory).join("inactive-module-source.json"),
            serde_json::to_vec_pretty(&json!({
                "resolver": {
                    "crate": "ra_ap_hir_def",
                    "version": version,
                    "integration": "module collector",
                },
                "selected_configuration": {
                    "name": configuration.name,
                    "settings": configuration.settings,
                },
                "target": target.target,
                "fixture": "fixtures/projects/module-tree",
                "coordinates": "zero-based UTF-16",
                "declaration": first.declaration.declaration,
                "initial_session": first,
                "fresh_session": fresh,
            }))
            .unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn inactive_external_module_source_uses_the_owning_modules_selected_paths() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let target = module_tree_library(&root);
    fs::write(&target.source, "mod branch;\n").unwrap();
    fs::write(
        root.join("src/branch.rs"),
        r#"#[path = "choices"]
mod owner {
    #[cfg_attr(all(), cfg(any()), cfg_attr(feature = "extra", path = "extra.rs"))]
    #[cfg_attr(not(feature = "extra"), path = "default.rs")]
    mod pick;
    #[path = "other.rs"]
    mod pick;
    #[cfg(any())]
    #[path = "absent.rs"]
    mod missing;
}
"#,
    )
    .unwrap();
    let choices = root.join("src/choices");
    fs::create_dir(&choices).unwrap();
    for name in ["default", "extra", "other", "missing"] {
        let gate = if name == "extra" {
            "#![cfg(any())]\n"
        } else {
            ""
        };
        fs::write(
            choices.join(format!("{name}.rs")),
            format!("{gate}mod {name}_leaf {{}}\n"),
        )
        .unwrap();
    }
    let mut platform = platform();
    open_project(&mut platform, &root);
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    for (configuration, expected) in [("Default", "default"), ("Extra", "extra")] {
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
                Some(&json!({ "name": configuration })),
            )
            .unwrap();
        let selected = projects.build_configuration_for_root(&root).unwrap();
        assert_eq!(selected.name, configuration);
        let mut analysis =
            ModuleAnalysis::load(module_analysis_worker(), &root, Some(&selected)).unwrap();
        let [branch]: [ModuleDeclaration; 1] =
            analysis.children(&target, &[]).unwrap().try_into().unwrap();
        let [owner]: [ModuleDeclaration; 1] = analysis
            .children(&target, std::slice::from_ref(&branch.declaration))
            .unwrap()
            .try_into()
            .unwrap();
        let mut path = vec![branch.declaration, owner.declaration];
        let rows = analysis.children(&target, &path).unwrap();
        let [inactive, active, missing] = rows.as_slice() else {
            panic!("{rows:?}");
        };
        assert_eq!(inactive.name, "pick");
        assert_eq!(active.name, "pick");
        assert!(inactive.inactive && inactive.definition.is_none() && !active.inactive);
        assert_module_position(
            active.definition.as_ref().unwrap(),
            &choices.join("other.rs"),
            0,
            0,
        );
        path.push(inactive.declaration.clone());
        let result = analysis.inactive_source(&target, &path).unwrap();
        assert!(result.declaration.inactive);
        let file = choices.join(format!("{expected}.rs"));
        assert_module_position(result.declaration.definition.as_ref().unwrap(), &file, 0, 0);
        let [leaf] = result.children.as_slice() else {
            panic!("{result:?}");
        };
        assert_eq!(leaf.name, format!("{expected}_leaf"));
        assert!(leaf.inactive);
        assert_module_position(&leaf.declaration, &file, u32::from(expected == "extra"), 4);

        *path.last_mut().unwrap() = missing.declaration.clone();
        let result = analysis.inactive_source(&target, &path).unwrap();
        assert_eq!(result.declaration, *missing);
        assert!(missing.inactive && missing.definition.is_none() && result.children.is_empty());
        *path.last_mut().unwrap() = active.declaration.clone();
        assert!(analysis.inactive_source(&target, &path).is_err());
        path.pop();
        assert_eq!(analysis.children(&target, &path).unwrap(), rows);
    }
}

#[test]
fn inactive_external_module_source_ignores_a_same_named_macro_expansion() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let target = module_tree_library(&root);
    fs::write(
        &target.source,
        r#"#[cfg(any())]
mod pick;
macro_rules! generate { () => { mod pick {} } }
generate!();
"#,
    )
    .unwrap();
    let file = root.join("src/pick.rs");
    fs::write(&file, "pub mod picked_leaf {}\n").unwrap();
    let mut analysis = ModuleAnalysis::load(module_analysis_worker(), &root, None).unwrap();
    let rows = analysis.children(&target, &[]).unwrap();
    let [pick] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    assert!(pick.inactive && pick.definition.is_none());
    let path = std::slice::from_ref(&pick.declaration);
    let source = analysis.inactive_source(&target, path).unwrap();
    assert_eq!(source.declaration.declaration, pick.declaration);
    assert!(source.declaration.inactive);
    assert_module_position(source.declaration.definition.as_ref().unwrap(), &file, 0, 0);
    let [leaf] = source.children.as_slice() else {
        panic!("{source:?}");
    };
    assert_eq!(leaf.name, "picked_leaf");
    assert!(leaf.inactive);
    assert_module_position(&leaf.declaration, &file, 0, 8);
    assert_eq!(analysis.children(&target, &[]).unwrap(), rows);
}

#[test]
fn inactive_external_module_source_resolves_below_a_cfg_disabled_crate_root() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    copy_module_tree_fixture(&root);
    let target = module_tree_library(&root);
    fs::write(
        &target.source,
        "#![cfg(feature = \"extra\")]\npub mod engine;\n",
    )
    .unwrap();
    let engine = root.join("src/engine.rs");
    fs::write(&engine, "pub mod piston;\n").unwrap();
    let piston = root.join("src/engine/piston.rs");
    fs::create_dir(piston.parent().unwrap()).unwrap();
    fs::write(&piston, "").unwrap();
    let mut platform = platform();
    open_project(&mut platform, &root);
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    let configuration = projects.build_configuration_for_root(&root).unwrap();
    assert_eq!(configuration.name, "Default");
    let mut analysis =
        ModuleAnalysis::load(module_analysis_worker(), &root, Some(&configuration)).unwrap();

    let rows = analysis.children(&target, &[]).unwrap();
    let [declaration] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    assert_eq!(declaration.name, "engine");
    assert_module_position(&declaration.declaration, &target.source, 1, 8);
    assert!(declaration.inactive && declaration.definition.is_none());
    let path = std::slice::from_ref(&declaration.declaration);
    let source = analysis.inactive_source(&target, path).unwrap();
    assert_eq!(source.declaration.declaration, declaration.declaration);
    assert!(source.declaration.inactive);
    assert_module_position(
        source.declaration.definition.as_ref().unwrap(),
        &engine,
        0,
        0,
    );
    let [child] = source.children.as_slice() else {
        panic!("{source:?}");
    };
    assert_eq!(child.name, "piston");
    assert!(child.inactive);
    assert_module_position(&child.declaration, &engine, 0, 8);
    assert_module_position(child.definition.as_ref().unwrap(), &piston, 0, 0);
    assert_eq!(analysis.children(&target, &[]).unwrap(), rows);
    assert_eq!(analysis.inactive_source(&target, path).unwrap(), source);
}

fn recorded_module(row: &ModuleDeclaration) -> Value {
    json!({
        "name": row.name,
        "inactive": row.inactive,
        "declaration": row.declaration,
        "definition": row.definition,
    })
}

fn workspace_probe(
    platform: &mut Platform,
    root: &Path,
    method: &str,
    params: Value,
) -> Result<Value, RequestError> {
    let servers = platform.services().get::<LanguageServers>().unwrap();
    let analysis = servers.workspace_analysis("rust-analyzer", root, platform.shell())?;
    let answer = Rc::new(RefCell::new(None));
    let response = answer.clone();
    servers.workspace_probe(
        analysis,
        platform.shell(),
        method,
        params,
        move |result, _| {
            response.replace(Some(result));
        },
    )?;
    settle(platform, method, |_| answer.borrow().is_some());
    answer.take().unwrap()
}

fn extra_configuration() -> retrowork_projects::BuildConfiguration {
    retrowork_projects::BuildConfiguration {
        name: "Extra".into(),
        settings: serde_json::from_value(json!({"features": ["enabled/extra"]})).unwrap(),
        environment: Default::default(),
    }
}

#[test]
fn target_module_query_distinguishes_shared_roots_and_records_the_uri_result() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    shared_module_fixture(&root, SharedSource::Root);
    let mut platform = platform();
    open_project(&mut platform, &root);
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
            Some(&json!({"name": "Extra"})),
        )
        .unwrap();
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    let configuration = projects.build_configuration_for_root(&root).unwrap();
    let selected = selected_module_definitions(
        module_analysis_worker(),
        &root,
        SharedSource::Root,
        &configuration,
    );

    assert!(platform.shell().documents().is_empty());
    let shared = retrowork_language_server::file_uri(&root.join("src/shared.rs")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = workspace_probe(
            &mut platform,
            &root,
            "rust-analyzer/analyzerStatus",
            json!({"textDocument": {"uri": shared}}),
        );
        if status
            .as_ref()
            .ok()
            .and_then(Value::as_str)
            .is_some_and(|status| {
                status
                    .lines()
                    .skip_while(|line| !line.starts_with("Crates for file "))
                    .take_while(|line| !line.starts_with("Version:"))
                    .filter(|line| line.starts_with("Crate: "))
                    .count()
                    == 2
            })
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the shared URI never reported both crates"
        );
        platform.wait(Duration::from_millis(100));
        platform.pump();
    }
    let params = json!({"textDocument": {"uri": shared}, "position": {"line": 8, "character": 4}});
    let response = workspace_probe(
        &mut platform,
        &root,
        "textDocument/definition",
        params.clone(),
    )
    .unwrap();
    let definitions: Vec<lsp_types::LocationLink> =
        serde_json::from_value(response.clone()).unwrap();
    let [definition] = definitions.as_slice() else {
        panic!("{definitions:?}")
    };
    assert_eq!(
        definition.target_selection_range.start,
        lsp_types::Position::new(0, 0)
    );
    let chosen_uri = |package: &str| &selected[package]["declarations"][2]["definition"]["uri"];
    assert_ne!(chosen_uri("enabled"), chosen_uri("disabled"));
    assert!(
        ["enabled", "disabled"]
            .into_iter()
            .any(|package| chosen_uri(package) == definition.target_uri.as_str())
    );
    let diagnostics = workspace_probe(
        &mut platform,
        &root,
        "textDocument/diagnostic",
        json!({"textDocument": {"uri": shared}}),
    )
    .unwrap();
    let inactive: Vec<_> = diagnostics["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["code"] == "inactive_code")
        .map(|item| &item["range"])
        .collect();
    let branch_inactive: Vec<_> = inactive
        .iter()
        .filter(|range| range["start"]["line"] == 0 || range["start"]["line"] == 3)
        .collect();
    assert_eq!(branch_inactive.len(), 1, "{inactive:?}");
    if let Some(directory) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        fs::write(
            PathBuf::from(directory).join("cargo-target-module-regression.json"),
            serde_json::to_vec_pretty(&json!({
                "build_configuration": configuration.settings,
                "target_queries": selected,
                "crates_for_shared_file": 2,
                "uri_query": {"method": "textDocument/definition", "params": params, "result": response},
                "uri_inactive_ranges": inactive,
            })).unwrap(),
        ).unwrap();
    }
}

#[test]
fn target_module_query_distinguishes_shared_children() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    shared_module_fixture(&root, SharedSource::Child);
    selected_module_definitions(
        module_analysis_worker(),
        &root,
        SharedSource::Child,
        &extra_configuration(),
    );
}

#[test]
fn target_module_query_distinguishes_a_root_used_as_a_child() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    shared_module_fixture(&root, SharedSource::RootAndChild);
    selected_module_definitions(
        module_analysis_worker(),
        &root,
        SharedSource::RootAndChild,
        &extra_configuration(),
    );
}

#[test]
fn target_module_query_can_continue_after_an_oversized_reply() {
    use std::fmt::Write as _;

    let directory = tempfile::tempdir().unwrap();
    let mut root = directory.path().canonicalize().unwrap();
    // Each declaration has two URIs. A long workspace path keeps the fixture
    // source small while its real JSON reply exceeds the transport limit.
    for _ in 0..7 {
        root.push("s".repeat(220));
    }
    fs::create_dir_all(&root).unwrap();
    shared_module_fixture(&root, SharedSource::Child);
    let target = |package: &str| SourceTreeTarget {
        package_id: None,
        unit: package.into(),
        target: format!("lib:{package}"),
        source: root.join("src").join(format!("{package}.rs")),
    };
    let large = target("enabled");
    let small = target("disabled");
    let mut source = String::new();
    for index in 0..5500 {
        writeln!(source, "mod item_{index} {{}}").unwrap();
    }
    fs::write(&large.source, source).unwrap();
    let mut analysis = ModuleAnalysis::load(module_analysis_worker(), &root, None).unwrap();

    let error = analysis.children(&large, &[]).unwrap_err();
    assert_eq!(
        error,
        ModuleAnalysisError::Workspace("JSON frame exceeds the limit of 16777216 bytes".into())
    );
    let declarations = analysis.children(&small, &[]).unwrap();
    let [shared] = declarations.as_slice() else {
        panic!("{declarations:?}")
    };
    assert_eq!(shared.name, "shared");
    assert_module_position(
        shared.definition.as_ref().unwrap(),
        &root.join("src/shared.rs"),
        0,
        0,
    );
}

#[test]
fn target_module_query_uses_the_workspace_toolchain_and_preserves_the_lockfile() {
    const CHILD: &str = "RETROWORK_TEST_MODULE_CARGO";
    const PRELOAD: &str = "RETROWORK_TEST_PROJECT_PRELOAD";
    if std::env::var_os(CHILD).is_none() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let tools = root.join("bin");
        fs::create_dir(&tools).unwrap();
        let selected = retrowork_cargo::Toolchain::probe(
            &root,
            &retrowork_platform::task::Cancellation::default(),
        )
        .analysis_command(ProcessSpec::new("cargo", &root))
        .unwrap();
        let guard = "#!/bin/sh\n\
            if [ \"${LD_PRELOAD-}\" = \"$RETROWORK_TEST_PROJECT_PRELOAD\" ]; then exit 77; fi\n";
        let cargo = tools.join("cargo");
        fs::write(
            &cargo,
            format!("{guard}\
             if [ \"${{RUSTUP_TOOLCHAIN-}}\" = retrowork-test-unavailable-toolchain ]; then exit 76; fi\n\
             printf '%s\\n' \"$*\" >> \"$RETROWORK_TEST_CARGO_LOG\"\n\
             exec \"$RETROWORK_TEST_REAL_CARGO\" \"$@\"\n"),
        )
        .unwrap();
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
        let worker = tools.join("module-analysis");
        fs::write(
            &worker,
            format!("{guard}exec \"$RETROWORK_TEST_REAL_MODULE_WORKER\"\n"),
        )
        .unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&selected.env["RUSTC"], tools.join("rustc")).unwrap();
        let log = root.join("cargo-invocations");
        let mut child = ProcessSpec::new(std::env::current_exe().unwrap().to_str().unwrap(), &root)
            .args([
                "--exact",
                "target_module_query_uses_the_workspace_toolchain_and_preserves_the_lockfile",
            ]);
        for (name, value) in [
            (CHILD, "1".to_owned()),
            ("PATH", tools.to_str().unwrap().to_owned()),
            (
                "CARGO",
                root.join("unavailable-cargo").to_str().unwrap().to_owned(),
            ),
            ("RETROWORK_TEST_REAL_CARGO", selected.env["CARGO"].clone()),
            ("RETROWORK_TEST_CARGO_LOG", log.to_str().unwrap().to_owned()),
            (
                "RETROWORK_TEST_REAL_MODULE_WORKER",
                module_analysis_worker().to_str().unwrap().to_owned(),
            ),
            (
                PRELOAD,
                root.join("project-preload.so").to_str().unwrap().to_owned(),
            ),
        ] {
            child.env.insert(name.into(), value);
        }
        let result =
            retrowork_platform::task::capture(&child, 64 * 1024, Duration::from_secs(60)).unwrap();
        assert!(
            result.outcome.succeeded(),
            "{}\n{}",
            result.stdout,
            result.stderr
        );
        let invocations = fs::read_to_string(log).unwrap();
        assert!(
            invocations.lines().any(|line| line.starts_with("metadata ")
                && line.contains("--locked")
                && line.contains("--offline")),
            "{invocations}"
        );
        if let Some(directory) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            fs::write(
                PathBuf::from(directory).join("cargo-snapshot-selected-executable.txt"),
                invocations,
            )
            .unwrap();
        }
        return;
    }

    let worker = std::env::current_dir().unwrap().join("bin/module-analysis");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    shared_module_fixture(&root, SharedSource::Root);
    let lockfile = root.join("Cargo.lock");
    let saved = fs::read(&lockfile).unwrap();
    fs::remove_file(&lockfile).unwrap();
    let mut configuration = extra_configuration();
    configuration.environment.insert(
        "RUSTUP_TOOLCHAIN".into(),
        "retrowork-test-unavailable-toolchain".into(),
    );
    configuration
        .environment
        .insert("LD_PRELOAD".into(), std::env::var(PRELOAD).unwrap());
    let error = ModuleAnalysis::load(&worker, &root, Some(&configuration))
        .err()
        .unwrap();
    let error = error.to_string();
    assert!(
        error.contains("--locked") && error.contains("Cargo.lock"),
        "{error}"
    );
    assert!(!lockfile.exists());

    fs::write(&lockfile, &saved).unwrap();
    selected_module_definitions(&worker, &root, SharedSource::Root, &configuration);
    assert_eq!(fs::read(lockfile).unwrap(), saved);
}

#[test]
fn projects_resolves_distinct_shared_crate_roots() {
    projects_shared_modules(SharedSource::Root);
}

#[test]
fn projects_resolves_distinct_shared_children() {
    projects_shared_modules(SharedSource::Child);
}

#[test]
fn projects_resolves_a_shared_root_and_child() {
    projects_shared_modules(SharedSource::RootAndChild);
}

fn projects_shared_modules(topology: SharedSource) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    shared_module_fixture(&root, topology);
    let mut platform = platform();
    open_project(&mut platform, &root);
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
            Some(&json!({"name":"Extra"})),
        )
        .unwrap();
    let id = ViewId::literal(retrowork_projects::VIEW_TREE);
    let view = ViewTarget::View(id.clone());
    let toggle = |p: &mut Platform, row: &str| {
        p.view_event(&view, ViewEvent::TreeToggle(row.to_owned()))
            .unwrap();
    };
    let open = |p: &mut Platform, row: &str| {
        p.view_event(&view, ViewEvent::TreeActivate(row.to_owned()))
            .unwrap();
    };
    let row = |p: &Platform, name: &str, label: &str| {
        let Some(ViewContent::Tree(tree)) = p.view_content(&id) else {
            panic!("expected Projects tree");
        };
        tree.visible()
            .iter()
            .any(|(_, node)| node.id == name && detailed_label(node) == label)
    };
    let opens_at = |p: &Platform, file: &str, point| {
        p.shell().active_document().is_some_and(|doc| {
            doc.backing_file().is_some_and(|path| path.ends_with(file))
                && matches!(doc.provider.content(p.shell()), ViewContent::Source(source)
                    if source.reveal.is_some_and(|jump| jump.point == point))
        })
    };
    let mut parents = Vec::new();
    for (package, extra, implementation) in [
        ("enabled", true, "src/with.rs"),
        ("disabled", false, "src/without.rs"),
    ] {
        let branch = format!("p1/source-trees/target:{package}:lib:{package}");
        toggle(&mut platform, &branch.replace("/source-trees/", "/"));
        let mut parent = format!("{branch}/mod");
        if topology.crate_file(package) != "shared.rs" {
            parent.push_str("/shared:1");
            settle(&mut platform, "the shared child is available", |p| {
                row(p, &parent, "shared")
            });
            open(&mut platform, &parent);
            settle(
                &mut platform,
                "the shared parent opens its implementation",
                |p| opens_at(p, "src/shared.rs", TextPoint::new(1, 1)),
            );
            toggle(&mut platform, &parent);
        }
        settle(&mut platform, "the rows use their target's features", |p| {
            row(
                p,
                &format!("{parent}/with_extra:1"),
                if extra {
                    "with_extra"
                } else {
                    "with_extra (inactive)"
                },
            ) && row(
                p,
                &format!("{parent}/without_extra:1"),
                if extra {
                    "without_extra (inactive)"
                } else {
                    "without_extra"
                },
            ) && row(p, &format!("{parent}/chosen:1"), "chosen")
        });
        open(&mut platform, &format!("{parent}/chosen:1"));
        settle(
            &mut platform,
            "chosen opens the target's implementation",
            |p| opens_at(p, implementation, TextPoint::new(1, 1)),
        );
        parents.push((parent, implementation));
    }

    let shared = root.join("src/shared.rs");
    open(&mut platform, &format!("{}/missing:1", parents[0].0));
    settle(&mut platform, "the shared declaration opens", |p| {
        opens_at(p, "src/shared.rs", TextPoint::new(11, 5))
    });
    let doc = platform.shell().active_document().unwrap().id;
    let saved = fs::read_to_string(&shared).unwrap();
    edit_policy_source(&mut platform, doc, "mod transient {}");
    edit_policy_source(
        &mut platform,
        doc,
        &format!("/* 🦀 */ mod unsaved {{}}\n{saved}"),
    );
    for (parent, implementation) in &parents {
        let unsaved = format!("{parent}/unsaved:1");
        settle(
            &mut platform,
            "both targets see the unsaved shared file",
            |p| row(p, &unsaved, "unsaved"),
        );
        assert!(!row(
            &platform,
            &format!("{parent}/transient:1"),
            "transient"
        ));
        open(&mut platform, &unsaved);
        settle(
            &mut platform,
            "the unsaved module uses the editor's revision",
            |p| opens_at(p, "src/shared.rs", TextPoint::new(1, 13)),
        );
        open(&mut platform, &format!("{parent}/chosen:1"));
        settle(
            &mut platform,
            "the edited shared file keeps its target context",
            |p| opens_at(p, implementation, TextPoint::new(1, 1)),
        );
    }
    if matches!(topology, SharedSource::Root) {
        const BRANCH: &str = "p1/source-trees/target:enabled:lib:enabled";
        let mut source = saved.clone();
        for level in 0..8 {
            source.push_str(&format!("mod level_{level} {{\n"));
        }
        source.push_str(&"}\n".repeat(8));
        edit_policy_source(&mut platform, doc, &source);
        let mut owner = format!("{BRANCH}/mod");
        for level in 0..6 {
            let name = format!("level_{level}");
            owner.push_str(&format!("/{name}:1"));
            settle(&mut platform, "the shared module page is available", |p| {
                row(p, &owner, &name)
            });
            toggle(&mut platform, &owner);
        }
        open(&mut platform, &format!("{owner}/more"));
        let first = format!("{BRANCH}/mod/level_6:1");
        settle(
            &mut platform,
            "the shared target continues below its declaration path",
            |p| row(p, &first, "level_6"),
        );
        source = source.replace("mod level_6 {", "mod refreshed {}\nmod level_6 {");
        source.push_str("mod after_page_edit {}\n");
        edit_policy_source(&mut platform, doc, &source);
        settle(
            &mut platform,
            "the shared continuation is replayed after editing",
            |p| row(p, &format!("{BRANCH}/mod/refreshed:1"), "refreshed"),
        );
        open(&mut platform, &format!("{BRANCH}/back"));
        settle(
            &mut platform,
            "returning to the shared root shows the edit",
            |p| {
                row(
                    p,
                    &format!("{BRANCH}/mod/after_page_edit:1"),
                    "after_page_edit",
                )
            },
        );
    }
    assert_eq!(fs::read_to_string(&shared).unwrap(), saved);
    let files = ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_FILES));
    settle(&mut platform, "Files lists the workspace manifest", |p| {
        matches!(p.view_content(&ViewId::literal(retrowork_projects::VIEW_FILES)),
            Some(ViewContent::Tree(tree)) if tree.visible().iter().any(|(_, row)| row.id == "p1/files/file:Cargo.toml"))
    });
    platform
        .view_event(
            &files,
            ViewEvent::TreeActivate("p1/files/file:Cargo.toml".into()),
        )
        .unwrap();
    assert_eq!(
        platform
            .shell()
            .active_document()
            .and_then(|doc| doc.backing_file()),
        Some(root.join("Cargo.toml").as_path())
    );
    edit_policy_source(&mut platform, doc, "mod shutting_down {}");
    platform
        .begin_shutdown()
        .unwrap()
        .shutdown(Duration::from_secs(5))
        .unwrap();
}

#[test]
fn projects_refreshes_scoped_modules_after_a_multi_frame_unsaved_revision() {
    const BRANCH: &str = "p1/source-trees/target:enabled:lib:enabled";
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    shared_module_fixture(&root, SharedSource::Root);
    let mut platform = platform();
    let files = ["a.rs", "b.rs", "c.rs", "shared.rs", "with.rs"];
    for file in &files[..3] {
        fs::write(root.join("src").join(file), "").unwrap();
    }
    open_project(&mut platform, &root);
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
            Some(&json!({"name":"Extra"})),
        )
        .unwrap();

    let mut docs = Vec::new();
    for file in files {
        let path = root.join("src").join(file);
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
        settle(&mut platform, "the overlay editor loads", |p| {
            p.shell().active_document().is_some_and(|doc| {
                doc.backing_file() == Some(path.as_path()) && doc.provider.session().is_some()
            })
        });
        docs.push((platform.shell().active_document().unwrap().id, path));
    }

    let padding = " ".repeat(3 * 1024 * 1024 + 512 * 1024);
    for (doc, path) in docs {
        let saved = fs::read_to_string(&path).unwrap();
        edit_policy_source(
            &mut platform,
            doc,
            &format!("{saved}\n/*{padding}*/\nmod unsaved_marker {{}}\n"),
        );
    }
    let id = ViewId::literal(retrowork_projects::VIEW_TREE);
    let view = ViewTarget::View(id.clone());
    let target_id = BRANCH.replace("/source-trees/", "/");
    platform
        .view_event(&view, ViewEvent::TreeToggle(target_id.clone()))
        .unwrap();
    settle(
        &mut platform,
        "both ends of the dirty revision appear in the scoped hierarchy",
        |p| {
            let Some(ViewContent::Tree(tree)) = p.view_content(&id) else {
                return false;
            };
            let Some(target) = tree
                .visible()
                .into_iter()
                .find_map(|(_, row)| (row.id == target_id).then_some(row))
            else {
                return false;
            };
            target
                .children
                .iter()
                .any(|row| row.id == format!("{BRANCH}/mod/unsaved_marker:1"))
                && target.children.iter().any(|row| {
                    row.id == format!("{BRANCH}/mod/chosen:1")
                        && row
                            .children
                            .iter()
                            .any(|child| child.label == "unsaved_marker")
                })
        },
    );
}

#[test]
fn projects_reuses_scoped_workers_across_two_expanded_workspaces() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let roots = [
        first.path().canonicalize().unwrap(),
        second.path().canonicalize().unwrap(),
    ];
    let mut platform = platform();
    let id = ViewId::literal(retrowork_projects::VIEW_TREE);
    let view = ViewTarget::View(id.clone());
    let toggle = |p: &mut Platform, node: String| {
        p.view_event(&view, ViewEvent::TreeToggle(node)).unwrap();
    };
    let wait_for_target = |p: &mut Platform, branch: &str| {
        let chosen = format!("{branch}/mod/chosen:1");
        settle(p, "the scoped target shows its chosen module", |p| {
            matches!(p.view_content(&id), Some(ViewContent::Tree(tree))
                if tree.visible().iter().any(|(_, row)| row.id == chosen))
        });
    };
    let worker = |root: &Path| {
        processes_in(root).into_iter().find(|process| {
            fs::read_link(process.join("exe"))
                .ok()
                .and_then(|exe| {
                    exe.file_name()
                        .map(|name| name == "retrowork-module-analysis")
                })
                .unwrap_or(false)
        })
    };
    for root in &roots {
        shared_module_fixture(root, SharedSource::Root);
        open_project(&mut platform, root);
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_SELECT_BUILD),
                Some(&json!({"name":"Extra"})),
            )
            .unwrap();
    }
    let servers = platform.services().get::<LanguageServers>().unwrap();
    settle(&mut platform, "both workspace servers have loaded", |p| {
        roots.iter().all(|root| {
            servers
                .workspace_analysis("rust-analyzer", root, p.shell())
                .is_ok()
        })
    });
    let mut workers = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        let branch = format!("p{}/source-trees/target:enabled:lib:enabled", index + 1);
        toggle(&mut platform, branch.replace("/source-trees/", "/"));
        wait_for_target(&mut platform, &branch);
        workers.push(worker(root).unwrap());
    }
    let other = "p1/source-trees/target:disabled:lib:disabled";
    toggle(&mut platform, other.replace("/source-trees/", "/"));
    wait_for_target(&mut platform, other);
    for (root, process) in roots.iter().zip(&workers) {
        assert_eq!(worker(root).as_ref(), Some(process));
    }
    platform
        .begin_shutdown()
        .unwrap()
        .shutdown(Duration::from_secs(5))
        .unwrap();
    assert!(workers.iter().all(|process| !process.exists()));
}
