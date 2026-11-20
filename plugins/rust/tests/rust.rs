//! The Rust module with the real rust-analyzer: start-up for a Cargo package,
//! analysis of unsaved text, restart and shutdown.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_language_server::{
    COMMAND_RESTART, LanguageServerModule, LanguageServers, RequestError, ServerState,
};
use retrowork_platform::{
    CommandId, DocumentId, DocumentKind, Platform, ViewTarget, core::COMMAND_CLEAR_OUTPUT,
    document_session::SourceEvent,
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
    let spec = rust_analyzer();
    assert_eq!(
        (
            spec.name.as_str(),
            spec.language_id.as_str(),
            spec.program.as_str()
        ),
        ("rust-analyzer", "rust", "rust-analyzer")
    );
    assert_eq!(spec.extensions, ["rs"]);
    let options = &spec.initialization_options;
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
