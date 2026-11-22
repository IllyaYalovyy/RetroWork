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
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().parse::<u32>().is_ok())
        .filter(|entry| fs::read_link(entry.path().join("cwd")).is_ok_and(|cwd| cwd == folder))
        .map(|entry| entry.path())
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

/// A workspace whose `app` package calls `greeter::greeting` and declares a
/// module without a file.
fn workspace() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = directory.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"greeter\"]\n",
    );
    let manifest = |name: &str, dependencies: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{dependencies}"
        )
    };
    write(
        "app/Cargo.toml",
        &manifest("app", "greeter = { path = \"../greeter\" }\n"),
    );
    write(
        "app/src/main.rs",
        "mod missing;\n\nfn main() {\n    println!(\"{}\", greeter::greeting(\"you\"));\n}\n",
    );
    write("greeter/Cargo.toml", &manifest("greeter", ""));
    write(
        "greeter/src/lib.rs",
        "pub fn greeting(name: &str) -> String {\n    format!(\"Hello, {name}!\")\n}\n",
    );
    directory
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

    // `greeting` in `greeter::greeting("you")` on line 4.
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
    settle(
        &mut platform,
        "the greeter package has its own server",
        |platform| {
            let servers = platform.services().get::<LanguageServers>().unwrap();
            (servers.servers().iter()).any(|server| server.root == root.join("greeter"))
        },
    );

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

    // `greeting` in `greeter::greeting("you")` on line 4.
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
        "println!(\"{}\", greeter::greeting(\"you\"));"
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
    ready(&mut platform);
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
    assert_eq!(text(&platform, lib).matches("salutation").count(), 1);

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
