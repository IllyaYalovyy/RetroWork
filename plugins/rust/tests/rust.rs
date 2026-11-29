//! The Rust module with the real rust-analyzer: start-up for a Cargo package,
//! analysis of unsaved text, diagnostics, navigation between packages,
//! restart and shutdown.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_language_server::{
    COMMAND_COMPLETE, COMMAND_DEFINITION, COMMAND_DOCUMENTATION, COMMAND_REFERENCES,
    COMMAND_RENAME, COMMAND_RESTART, COMMAND_SIGNATURE, COMMAND_SYMBOLS, COMMAND_UNDO_EDIT,
    LanguageServerModule, LanguageServers, RequestError, ServerState, VIEW_ASSIST, VIEW_LOCATIONS,
};
use retrowork_platform::{
    CommandId, DocumentId, DocumentKind, Platform, Severity, TextPoint, ViewContent, ViewEvent,
    ViewId, ViewTarget,
    core::COMMAND_CLEAR_OUTPUT,
    document_session::{DocumentSession, SourceEvent},
};
use retrowork_projects::{COMMAND_CLOSE, COMMAND_OPEN, ProjectWorkspace};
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
    let options = (spec.initialization_options)(Path::new("/work"));
    assert_eq!(options["cargo"]["buildScripts"]["enable"], false);
    assert_eq!(options["procMacro"]["enable"], false);
    assert_eq!(options["checkOnSave"], false);
    assert!(
        spec.install_hint
            .contains("rustup component add rust-analyzer")
    );
}

fn platform() -> Platform {
    Platform::builder()
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .module(LanguageServerModule)
        .module(RustModule)
        .build()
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

/// The names of the symbols rust-analyzer finds in the document now. Retries
/// while it answers that the content changed under it.
fn symbols(platform: &mut Platform, id: DocumentId) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let answer: Rc<RefCell<Option<Result<Value, RequestError>>>> = Rc::default();
        let slot = Rc::clone(&answer);
        let servers = platform.services().get::<LanguageServers>().unwrap();
        servers
            .request(
                platform.shell(),
                id,
                "textDocument/documentSymbol",
                |document| json!({ "textDocument": document }),
                move |result, _| *slot.borrow_mut() = Some(result),
            )
            .unwrap();
        settle(platform, "the symbols", |_| answer.borrow().is_some());
        let result = answer.borrow_mut().take().unwrap();
        match result {
            Ok(Value::Array(symbols)) => {
                return (symbols.iter())
                    .map(|symbol| symbol["name"].as_str().unwrap().to_owned())
                    .collect();
            }
            Err(RequestError::Outdated) if Instant::now() < deadline => {}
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

/// Linux's process-group field follows the state and parent PID in /proc.
fn in_process_group(process: &Path, group: &str) -> bool {
    fs::read_to_string(process.join("stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, fields)| fields.split_whitespace().nth(2) == Some(group))
    })
}

/// Counts server executables independently of the Language Servers view.
fn rust_analyzers_in(folder: &Path) -> Vec<PathBuf> {
    processes_in(folder)
        .into_iter()
        .filter(|process| {
            fs::read_link(process.join("exe")).is_ok_and(|exe| exe.ends_with("rust-analyzer"))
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
    platform
        .execute(&CommandId::new(COMMAND_CLEAR_OUTPUT).unwrap(), None)
        .unwrap();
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

fn open_project(platform: &mut Platform, root: &Path) {
    platform
        .execute(
            &CommandId::literal(COMMAND_OPEN),
            Some(&json!({ "directory": root })),
        )
        .unwrap();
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
        assert_eq!(rust_analyzers_in(root).len(), 1, "{}", root.display());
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

/// Runs `command` at `cursor` until `found` holds, since rust-analyzer
/// answers with nothing or refuses while it is still loading the workspace.
fn search(
    platform: &mut Platform,
    id: DocumentId,
    command: &str,
    cursor: TextPoint,
    found: impl Fn(&Platform) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !found(platform) {
        assert!(
            Instant::now() < deadline,
            "{command} found nothing: {} {:?}",
            platform.shell().status(),
            assistance(platform)
        );
        let session = platform.shell().document(id).unwrap().provider.session();
        session.unwrap().set_cursor(cursor);
        platform.activate_document(id);
        platform
            .execute(&CommandId::new(command).unwrap(), None)
            .unwrap();
        let asked = platform.shell().status().to_owned();
        settle(platform, "an answer", |platform| {
            platform.shell().status() != asked || found(platform)
        });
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
    platform
        .execute(&CommandId::new(COMMAND_CLEAR_OUTPUT).unwrap(), None)
        .unwrap();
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
        contents.replace(
            "resolver = \"2\"",
            "resolver = \"2\"\nexclude = [\"excluded\"]",
        ),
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

/// The lines of the Assistance view, indented by depth.
fn assistance(platform: &Platform) -> Vec<String> {
    match platform.view_content(&ViewId::literal(VIEW_ASSIST)) {
        Some(ViewContent::Tree(tree)) => (tree.visible().into_iter())
            .map(|(depth, node)| format!("{}{}", "  ".repeat(depth), node.label))
            .collect(),
        other => panic!("not a tree: {other:?}"),
    }
}

/// Opens `path` and waits until its editing session exists.
fn open(platform: &mut Platform, path: &Path) -> DocumentId {
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform
        .execute(&CommandId::new(COMMAND_CLEAR_OUTPUT).unwrap(), None)
        .unwrap();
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
    let id = open(&mut platform, &root.join("app/src/main.rs"));
    ready(&mut platform);

    // `greeting` in the call on line 4.
    search(
        &mut platform,
        id,
        COMMAND_DOCUMENTATION,
        TextPoint::new(4, 30),
        |platform| assistance(platform).len() > 1,
    );
    assert!(assistance(&platform)[0].starts_with("Documentation for `greeting`"));

    // Inside the parentheses of the call.
    search(
        &mut platform,
        id,
        COMMAND_SIGNATURE,
        TextPoint::new(4, 39),
        |platform| {
            let shown = assistance(platform);
            shown[0].starts_with("Signature help") && shown.len() > 1
        },
    );
    assert!(
        assistance(&platform)[1].trim_start().starts_with("▶ "),
        "{:?}",
        assistance(&platform)
    );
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
        TextPoint::new(2, 16),
        |platform| {
            let shown = assistance(platform);
            shown[0].contains(" for `gre`")
                && (shown.iter()).any(|line| line.trim_start().starts_with("greeting"))
        },
    );
    assert_eq!(text(&platform, id), typed);
    let row = (assistance(&platform).iter())
        .position(|line| line.trim_start().starts_with("greeting"))
        .unwrap();
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(VIEW_ASSIST)),
            ViewEvent::TreeActivate(format!("choice:{}", row - 1)),
        )
        .unwrap();
    assert!(
        text(&platform, id).contains("greeter::greeting"),
        "{}",
        text(&platform, id)
    );
}

#[test]
fn rust_analyzer_renames_across_open_packages_and_the_rename_is_undone_together() {
    let workspace = workspace();
    let root = fs::canonicalize(workspace.path()).unwrap();
    let mut platform = platform();
    let main = open(&mut platform, &root.join("app/src/main.rs"));
    let lib = open(&mut platform, &root.join("greeter/src/lib.rs"));
    ready_roots(&mut platform, &[(&root, 2)]);
    let original = (text(&platform, main), text(&platform, lib));
    let renamed = |platform: &Platform| {
        text(platform, main).contains("salutation") && text(platform, lib).contains("salutation")
    };

    // rust-analyzer refuses or finds nothing while it loads the workspace.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !renamed(&platform) {
        assert!(
            Instant::now() < deadline,
            "no rename: {}",
            platform.shell().status()
        );
        platform.activate_document(main);
        let session = platform
            .shell()
            .document(main)
            .unwrap()
            .provider
            .session()
            .unwrap();
        session.set_cursor(TextPoint::new(4, 30));
        platform
            .execute(&CommandId::new(COMMAND_RENAME).unwrap(), None)
            .unwrap();
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(VIEW_ASSIST)),
                ViewEvent::InputSubmitted("salutation".into()),
            )
            .unwrap();
        let asked = platform.shell().status().to_owned();
        settle(&mut platform, "an answer", |platform| {
            platform.shell().status() != asked || renamed(platform)
        });
    }
    assert_eq!(text(&platform, main).matches("salutation").count(), 1);
    assert_eq!(text(&platform, lib).matches("salutation").count(), 2);

    platform
        .execute(&CommandId::new(COMMAND_UNDO_EDIT).unwrap(), None)
        .unwrap();
    assert_eq!((text(&platform, main), text(&platform, lib)), original);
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
    let unreadable = configuration(json!({ "unknown": 1 }));
    assert_eq!(
        retrowork_rust::analysis_options(Some(&unreadable))["cargo"]["features"],
        json!([])
    );
    let spec = rust_analyzer(move |_| Some(listed.clone()));
    assert_eq!(
        (spec.initialization_options)(Path::new("/work"))["cargo"]["target"],
        "x86_64-unknown-linux-gnu"
    );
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
    let manifest = root.join("Cargo.toml");
    let original = fs::read(&manifest).unwrap();
    fs::write(&manifest, "[invalid").unwrap();
    open(&mut platform, &root.join("src/lib.rs"));
    let health = ViewId::literal(VIEW_HEALTH);
    let tree = |p: &Platform, id: &ViewId| {
        let Some(ViewContent::Tree(tree)) = p.view_content(id) else {
            panic!("expected a tree")
        };
        tree
    };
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
            .label
            .starts_with("⚠ ")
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
            .any(|s| s == "Workspace retry: Analysis unavailable · Project Health")
    );
    fs::write(manifest, original).unwrap();
    platform
        .view_event(
            &ViewTarget::View(health.clone()),
            ViewEvent::TreeActivate(action.id.clone()),
        )
        .unwrap();
    settle(&mut platform, "the repaired workspace has analysis", |p| {
        p.contributions()
            .status_items(p.shell())
            .any(|s| s == "Workspace retry: Analysis ready")
    });
    assert!(tree(&platform, &health).roots.is_empty());
    assert!(
        !tree(&platform, &ViewId::literal(VIEW_TREE)).roots[0]
            .label
            .starts_with("⚠ ")
    );
}
