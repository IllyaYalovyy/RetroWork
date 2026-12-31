//! The Language Servers module through the platform's public API, with the
//! Editor module providing documents and a scripted fake server: start-up,
//! document versions, requests, cancellation, stale answers, crashes,
//! restarts, stuck servers and shutdown.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_editor::{DOCUMENT_SOURCE, EditorModule, SourceLanguage, SourceLanguages};
use retrowork_host::{
    files::{Access, Files, Guarded, Paused},
    place::Place,
    task::ProcessSpec,
    work::{Cancellation, Works},
};
use retrowork_language_server::{
    AnalysisHealth, AnalysisStatus, Assist, COMMAND_CALL_HIERARCHY, COMMAND_CODE_ACTIONS,
    COMMAND_COMPLETE, COMMAND_DECLARATION, COMMAND_DEFINITION, COMMAND_DOCUMENTATION,
    COMMAND_IMPLEMENTATIONS, COMMAND_PIN_DOCUMENTATION, COMMAND_REFERENCES, COMMAND_RENAME,
    COMMAND_REPLACE, COMMAND_RESTART, COMMAND_RESTART_SERVER, COMMAND_REVIEW_USES,
    COMMAND_SIGNATURE, COMMAND_SYMBOLS, COMMAND_TYPE_DEFINITION, COMMAND_TYPES, COMMAND_UNDO_EDIT,
    COMMAND_WORKSPACE_SYMBOLS, DocumentedItem, FormattingHint, LanguageServerModule,
    LanguageServers, MAX_DIAGNOSTICS, MAX_PENDING_REQUESTS, MAX_RESULTS, RequestError,
    RequestHandle, ResolvedWorkspace, ServerRoots, ServerSpec, ServerState, StatusNotification,
    Unformatted, VIEW_ASSIST, VIEW_DOCUMENTATION, VIEW_LOCATIONS, VIEW_SERVERS, VIEW_SYMBOLS,
    VIEW_TYPES, WorkspaceRoot, share_roots,
};
use retrowork_platform::{
    ActivationContext, ActivationError, ChooserModel, CommandContext, CommandError, CommandId,
    Dependency, DesktopRequest, DiagnosticDetails, DocumentFactory, DocumentId, DocumentKind, Fix,
    FixPart, FocusTarget, MenuId, Module, ModuleManifest, NameKind, OpenRequest, OpenedDocument,
    PathRequest, Platform, RelatedInformation, RowKind, Severity, Shell, SourceChoiceEvent,
    StatusProgress, TableModel, TextPoint, TreeModel, TreeNode, ViewContent, ViewEvent, ViewId,
    ViewLocation, ViewProvider, ViewTarget,
    brackets::matching_bracket,
    counted,
    document_session::{Diagnostic, DocumentSession, SourceEdit, SourceEvent},
    here,
    review::{FileLine, ReviewEvent, ReviewUse, ReviewUses},
    workspace_edit::PreviewDecision,
};
use semver::Version;
use serde_json::{Value, json};

const FAKE: &str = env!("CARGO_BIN_EXE_retrowork-fake-language-server");
/// How long a test waits for something that comes at once.
const SOON: Duration = Duration::from_secs(20);

/// The folder above `file` that has a `project.fake`.
fn fake_root(files: &Files, file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|folder| files.is_file(&folder.join("project.fake")))
        .map(Path::to_path_buf)
}

/// An adapter that registers a language with the fake server for it, which serves shell
/// scripts, too.
struct FakeAdapter {
    name: &'static str,
    language: &'static str,
    program: String,
    args: Vec<String>,
    start_timeout: Duration,
    workspace_root: Option<WorkspaceRoot>,
    reload_request: Option<&'static str>,
    formatting_hint: Option<FormattingHint>,
}

/// Reads the state of its analysis that the fake server tells.
fn fake_status(params: Value) -> Option<AnalysisStatus> {
    Some(AnalysisStatus {
        health: match params["health"].as_str()? {
            "warning" => AnalysisHealth::Warning,
            "error" => AnalysisHealth::Error,
            _ => AnalysisHealth::Ok,
        },
        is_at_rest: params["quiescent"].as_bool()?,
        message: params["message"].as_str().map(str::to_owned),
    })
}

/// The item of a page such as `https://docs.fake/Greeting#greet`.
fn fake_item(address: &str) -> Option<DocumentedItem> {
    let page = address.strip_prefix("https://docs.fake/")?;
    let (name, container) = match page.split_once('#') {
        Some((container, member)) => (member, Some(container.to_owned())),
        None => (page, None),
    };
    Some(DocumentedItem {
        search: json!({ "query": format!("fake {name}") }),
        name: name.into(),
        container,
    })
}

impl FakeAdapter {
    fn roots(&self) -> ServerRoots {
        ServerRoots {
            folder: fake_root,
            workspace: self.workspace_root,
        }
    }
}

impl Module for FakeAdapter {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.fake", "Fake", Version::new(1, 0, 0))
            .depends_on(Dependency::literal(
                retrowork_language_server::MODULE_ID,
                "^0.1",
            ))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        share_roots(works, self.name, self.roots());
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let language = SourceLanguage {
            name: self.language,
            extensions: &["fake"],
            file_names: &["Fakefile"],
            ..SourceLanguage::default()
        };
        (cx.require_service::<SourceLanguages>()?).register(cx, language)?;
        let servers: Rc<LanguageServers> = cx.require_service()?;
        servers.register(
            cx,
            ServerSpec {
                process: None,
                workspace_command: None,
                reload_request: self.reload_request,
                name: self.name.into(),
                language_title: "Fake".into(),
                languages: vec![self.language.into(), "bash".into()],
                program: self.program.clone(),
                args: self.args.clone(),
                // The mode is what `project.fake` says, `test` when empty.
                initialization_options: Rc::new(|root, _| {
                    let mode = fs::read_to_string(root.join("project.fake")).unwrap_or_default();
                    let mode = if mode.is_empty() { "test" } else { mode.trim() };
                    json!({ "mode": mode })
                }),
                roots: self.roots(),
                start_timeout: self.start_timeout,
                first_answer_timeout: retrowork_language_server::REQUEST_TIMEOUT,
                install_hint: "Install the fake.".into(),
                experimental_capabilities: json!({ "tellsStatus": true }),
                status: Some(StatusNotification {
                    method: "fake/status",
                    read: Rc::new(fake_status),
                }),
                formatting_hint: self.formatting_hint.clone(),
                go_to_command: Some("fake.goTo"),
                documented_item: Some(Rc::new(|address| fake_item(address.as_str()))),
            },
        )?;
        if self.workspace_root.is_some() {
            let servers = Rc::clone(&servers);
            cx.command(CommandId::literal(SET_PROJECT), "Set project", move |cx| {
                let root = cx
                    .args
                    .and_then(|args| args["root"].as_str())
                    .map(PathBuf::from);
                servers.set_workspace_projects(root, cx);
                Ok(())
            })?;
        }
        let assist: Rc<Assist> = cx.require_service()?;
        cx.command(
            CommandId::literal(RENAME_FILES),
            "Rename files",
            move |cx| {
                let path = |name| Ok::<_, CommandError>(PathBuf::from(cx.string_arg(name)?));
                let moves = vec![(path("from")?, path("to")?)];
                (assist.can_rename_file(&moves[0].0)).map_err(CommandError::failed)?;
                let alone = |cx: &mut CommandContext<'_>| {
                    cx.shell.set_status("Renamed without the code");
                    Ok(())
                };
                assist.rename_files(moves, alone, cx)
            },
        )?;
        let refreshed = Rc::clone(&servers);
        cx.command(CommandId::literal(REFRESH), "Refresh", move |cx| {
            let root = PathBuf::from(cx.string_arg("root")?);
            refreshed.refresh_workspace(&root, &BTreeSet::new());
            Ok(())
        })?;
        cx.command(CommandId::literal(RECONFIGURE), "Reconfigure", move |cx| {
            servers.reconfigure(cx);
            Ok(())
        })
    }
}

/// Restarts the fake servers whose options changed.
const RECONFIGURE: &str = "test.reconfigure";
/// Says that the workspace in a folder changed.
const REFRESH: &str = "test.refresh";
/// Renames a file or folder with the code that refers to it.
const RENAME_FILES: &str = "test.rename-files";
const SET_PROJECT: &str = "test.set-project";

fn fake_workspace_root(
    _: &Place,
    folder: &Path,
    _: Option<ProcessSpec>,
    _: &Cancellation,
) -> Result<ResolvedWorkspace, String> {
    folder
        .canonicalize()
        .map(Into::into)
        .map_err(|error| error.to_string())
}

/// A project folder with a fake source, a text file and the server's log.
struct Project {
    directory: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("project.fake"), "").unwrap();
        fs::write(root.join("main.fake"), "one").unwrap();
        fs::write(root.join("notes.txt"), "plain").unwrap();
        Self { directory }
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join("project")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root().join(name)
    }

    fn log(&self) -> PathBuf {
        self.directory.path().join("server.log")
    }

    fn platform(&self, flags: &[&str]) -> Platform {
        self.platform_with(FAKE, flags, Duration::from_secs(20))
    }

    fn platform_with(&self, program: &str, flags: &[&str], start_timeout: Duration) -> Platform {
        Platform::builder()
            .module(EditorModule)
            .module(LanguageServerModule)
            .module(self.adapter(program, flags, start_timeout))
            .build()
    }

    fn adapter(&self, program: &str, flags: &[&str], start_timeout: Duration) -> FakeAdapter {
        let mut args = vec!["--log".to_owned(), self.log().display().to_string()];
        args.extend(flags.iter().map(|flag| (*flag).to_owned()));
        FakeAdapter {
            name: "fake",
            language: "fake",
            program: program.into(),
            args,
            start_timeout,
            workspace_root: None,
            reload_request: None,
            formatting_hint: None,
        }
    }

    /// Returns complete messages in order. A write may stop inside a UTF-8
    /// character, so only decode bytes through the last newline.
    fn received(&self) -> Vec<Value> {
        let bytes = fs::read(self.log()).unwrap_or_default();
        let end = bytes
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |index| index + 1);
        std::str::from_utf8(&bytes[..end])
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The received messages with `method`.
    fn received_of(&self, method: &str) -> Vec<Value> {
        (self.received().into_iter())
            .filter(|message| message["method"] == method)
            .collect()
    }

    fn uri(&self, name: &str) -> String {
        format!("file://{}", self.file(name).display())
    }
}

#[test]
fn received_waits_for_the_newline_of_a_partly_written_message() {
    let project = Project::new();
    let path = project.log();
    let mut log = fs::File::options()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    let first = json!({ "text": "one" });
    let second = json!({ "text": "é" });
    let line = second.to_string();
    let split = line.find('é').unwrap() + 1;
    let (prefix, suffix) = line.as_bytes().split_at(split);

    writeln!(log, "{first}").unwrap();
    log.write_all(prefix).unwrap();
    assert_eq!(project.received(), std::slice::from_ref(&first));

    log.write_all(suffix).unwrap();
    assert_eq!(project.received(), std::slice::from_ref(&first));

    writeln!(log).unwrap();
    assert_eq!(project.received(), [first, second]);
}

/// What each line of the log records: a message's method, or the fake's note
/// that it answered `shutdown`, or that `exit` came before that answer.
fn steps(log: &[Value]) -> Vec<String> {
    log.iter()
        .map(|entry| {
            if entry.get("answered").is_some() {
                "answered shutdown".to_owned()
            } else if entry.get("early").is_some() {
                "early exit".to_owned()
            } else {
                entry["method"].as_str().unwrap_or("response").to_owned()
            }
        })
        .collect()
}

/// The log split by the process that wrote it, in the order the processes
/// first wrote.
fn processes(log: &[Value]) -> Vec<Vec<Value>> {
    let mut processes: Vec<(Value, Vec<Value>)> = Vec::new();
    for entry in log {
        match processes.iter_mut().find(|(pid, _)| *pid == entry["pid"]) {
            Some((_, entries)) => entries.push(entry.clone()),
            None => processes.push((entry["pid"].clone(), vec![entry.clone()])),
        }
    }
    processes.into_iter().map(|(_, entries)| entries).collect()
}

/// An orderly stop: `exit` follows the answer to `shutdown`.
const STOP: [&str; 3] = ["shutdown", "answered shutdown", "exit"];

/// Runs inbox completions until the client has the answer to the last request of `method`.
fn settle_answer(platform: &mut Platform, project: &Project, method: &str) {
    let log = ViewId::literal(retrowork_language_server::VIEW_LOG);
    settle(platform, "the server answers", |platform| {
        let requests = project.received_of(method);
        let Some((request, ViewContent::Text(log))) =
            requests.last().zip(platform.view_content(&log))
        else {
            return false;
        };
        let received = format!("trace: Received response ({})", request["id"]);
        log.lines.iter().any(|line| line.text == received)
    });
}

/// Runs inbox completions until `condition` holds.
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

/// Waits until the fake has received what `condition` looks for.
fn settle_log(
    platform: &mut Platform,
    project: &Project,
    what: &str,
    condition: impl Fn(&[Value]) -> bool,
) {
    settle(platform, what, |_| condition(&project.received()));
}

fn servers(platform: &Platform) -> Rc<LanguageServers> {
    platform.services().get::<LanguageServers>().unwrap()
}

fn state(platform: &Platform) -> Option<ServerState> {
    servers(platform)
        .servers()
        .first()
        .map(|server| server.state.clone())
}

fn output(platform: &Platform) -> String {
    let lines = platform.shell().output().lines();
    lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Opens `path` and waits until its editing session exists.
fn open(platform: &mut Platform, path: &Path) -> DocumentId {
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    settle(platform, "the document loaded", |platform| {
        session(platform, id).is_some()
    });
    id
}

/// Opens the project's `main.fake` and waits until its server is ready.
fn open_ready(platform: &mut Platform, project: &Project) -> DocumentId {
    let id = open(platform, &project.file("main.fake"));
    settle(platform, "the server is ready", |platform| {
        state(platform) == Some(ServerState::Ready)
    });
    id
}

fn session(platform: &Platform, id: DocumentId) -> Option<DocumentSession> {
    platform.shell().document(id)?.provider.session()
}

fn execute(platform: &mut Platform, command: &str) {
    platform
        .execute(&CommandId::new(command).unwrap(), None)
        .unwrap();
}

fn edit(platform: &mut Platform, id: DocumentId, text: &str) {
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(text.into()).into(),
        )
        .unwrap();
}

#[test]
fn formatting_uses_utf16_and_replaces_the_buffer_once() {
    use retrowork_language_server::{
        COMMAND_FORMAT_DOCUMENT, COMMAND_FORMAT_SELECTION, COMMAND_ORGANIZE_IMPORTS,
    };

    let project = Project::new();
    let file = project.file("main.fake");
    let source = "🚀  let value=1;\nnext()";
    fs::write(&file, source).unwrap();
    let uri = project.uri("main.fake");
    let uri = uri.as_str();
    let insert = |at, new_text| json!({ "range": columns(at, at), "newText": new_text });
    let answers = json!({
        "organizeImports": true,
        "textDocument/formatting": [
            insert(13, " "),
            insert(14, " ")
        ],
        "textDocument/rangeFormatting": [
            { "range": columns(2, 4), "newText": " " }
        ],
        "textDocument/codeAction": [
            { "title": "A different action", "kind": "quickfix",
                "edit": { "changes": { uri: [insert(0, "wrong")] } } },
            { "title": "Organize imports", "kind": "source.organizeImports",
                "edit": { "changes": { uri: [insert(0, "imports\n")] } } }
        ]
    });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    session.set_cursor(TextPoint::new(1, 9));
    run_until(
        &mut platform,
        COMMAND_FORMAT_DOCUMENT,
        "Formatting complete",
    );
    assert_eq!(session.text(), "🚀  let value = 1;\nnext()");
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(1, 9)));
    assert_eq!(session.replacements(), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), source);

    session.set_selection(TextPoint::new(1, 4), 4..6);
    run_until(
        &mut platform,
        COMMAND_FORMAT_SELECTION,
        "Formatting complete",
    );
    assert_eq!(session.text(), "🚀 let value = 1;\nnext()");
    assert_eq!(session.replacements(), 2);
    let requests = project.received();
    let range_request = requests
        .iter()
        .find(|request| request["method"] == "textDocument/rangeFormatting")
        .unwrap();
    assert_eq!(range_request["params"]["range"], columns(2, 4));

    run_until(
        &mut platform,
        COMMAND_ORGANIZE_IMPORTS,
        "Applied `Organize imports`",
    );
    assert_eq!(session.text(), "imports\n🚀 let value = 1;\nnext()");
    let requests = project.received();
    let organize = requests
        .iter()
        .find(|request| request["method"] == "textDocument/codeAction")
        .unwrap();
    assert_eq!(
        organize["params"]["context"]["only"],
        json!(["source.organizeImports"])
    );
    assert_eq!(
        organize["params"]["range"]["end"],
        json!({ "line": 1, "character": 6 })
    );
}

fn columns(start: u32, end: u32) -> Value {
    json!({
        "start": { "line": 0, "character": start },
        "end": { "line": 0, "character": end },
    })
}

#[test]
fn format_on_save_preserves_the_write_across_failure_timeout_and_retry() {
    use retrowork_editor::COMMAND_SAVE;

    let project = Project::new();
    let file = project.file("main.fake");
    let answers = project.file("answers.json");
    let settings = project.file("settings.toml");
    let format = "textDocument/formatting";
    let edits = json!([{ "range": columns(0, 3), "newText": "formatted" }]);
    let reply = |value| fs::write(&answers, json!({ format: value }).to_string()).unwrap();
    reply(edits.clone());
    let mut platform = Platform::builder()
        .user_settings(&settings)
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(project.adapter(
            FAKE,
            &["--answers", answers.to_str().unwrap()],
            Duration::from_secs(8),
        ))
        .build();
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    let saved = |platform: &mut Platform, expected| {
        settle(platform, expected, |_| !session.status().saving);
        assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    };
    edit(&mut platform, id, "off");
    execute(&mut platform, COMMAND_SAVE);
    saved(&mut platform, "off");
    assert!(
        !project
            .received()
            .iter()
            .any(|entry| entry["method"] == format)
    );

    fs::write(settings, "[editor]\nformat-on-save = true\n").unwrap();
    settle(&mut platform, "format on save enabled", |platform| {
        platform
            .settings()
            .entries()
            .iter()
            .any(|row| row.key == "editor.format-on-save" && row.value.as_bool() == Some(true))
    });
    reply(json!({ "error": "rustfmt could not parse the file" }));
    edit(&mut platform, id, "bad");
    execute(&mut platform, COMMAND_SAVE);
    saved(&mut platform, "bad");
    assert!(output(&platform).contains("without formatting"));
    assert!(output(&platform).contains("could not parse"));

    reply(json!({ "hold": true, "late": edits }));
    edit(&mut platform, id, "old");
    execute(&mut platform, COMMAND_SAVE);
    assert!(session.status().saving);
    assert!(run(&mut platform, COMMAND_SAVE).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "bad");
    saved(&mut platform, "old");
    assert!(output(&platform).contains("did not answer textDocument/formatting"));
    settle_log(
        &mut platform,
        &project,
        "late formatting answer",
        |entries| entries.iter().any(|entry| entry.get("lateReply").is_some()),
    );
    assert_eq!(session.text(), "old");

    edit(&mut platform, id, "raw");
    execute(&mut platform, COMMAND_SAVE);
    settle_log(
        &mut platform,
        &project,
        "format requested for raw",
        |entries| {
            entries
                .iter()
                .filter(|entry| entry["method"] == format)
                .count()
                == 3
        },
    );
    edit(&mut platform, id, "new");
    saved(&mut platform, "raw");
    assert_eq!(session.text(), "new");
    assert!(session.status().dirty);
    assert!(output(&platform).contains("the document changed before the language server answered"));

    reply(edits);
    execute(&mut platform, COMMAND_SAVE);
    saved(&mut platform, "formatted");
    assert_eq!(session.text(), "formatted");
    assert_eq!(session.replacements(), 1);
    assert!(!session.status().dirty);

    edit(&mut platform, id, "run");
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::SaveForLaunch {
                document: id,
                through: Vec::new(),
            }
            .into(),
        )
        .unwrap();
    saved(&mut platform, "run");
    assert_eq!(session.replacements(), 1);
}

#[test]
fn files_are_saved_and_the_window_closes_after_this_module_has_failed() {
    use retrowork_editor::COMMAND_SAVE;

    let project = Project::new();
    let file = project.file("main.fake");
    let settings = project.file("settings.toml");
    fs::write(&settings, "[editor]\nformat-on-save = true\n").unwrap();
    let format = "textDocument/formatting";
    let flags = answering(&project, &json!({ format: { "hold": true } }));
    let flags: Vec<_> = flags.iter().map(String::as_str).collect();
    let mut platform = Platform::builder()
        .user_settings(settings)
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(project.adapter(FAKE, &flags, Duration::from_secs(8)))
        .build();
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    edit(&mut platform, id, "waits");
    execute(&mut platform, COMMAND_SAVE);
    assert!(session.status().saving);
    let module = retrowork_platform::ModuleId::literal(retrowork_language_server::MODULE_ID);
    let failed = platform.guard(&module).call::<()>(|| panic!("a fault"));
    assert_eq!(failed.unwrap_err().reason, "a fault");

    // The server never answers. The time limit still ends the wait.
    settle(&mut platform, "saved", |_| !session.status().saving);
    assert_eq!(fs::read_to_string(&file).unwrap(), "waits");
    assert_eq!(project.received_of(format).len(), 1);
    // A failed module is not asked to format.
    edit(&mut platform, id, "new");
    execute(&mut platform, COMMAND_SAVE);
    settle(&mut platform, "saved again", |_| !session.status().saving);
    assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    assert_eq!(project.received_of(format).len(), 1);
    execute(&mut platform, retrowork_platform::core::COMMAND_EXIT);
    assert!(platform.shell().quit_requested());
}

/// Runs a scripted control request and pumps through its acknowledgement.
fn server_control(platform: &mut Platform, id: DocumentId, method: &'static str, params: Value) {
    let done = Rc::new(std::cell::Cell::new(false));
    let acknowledged = Rc::clone(&done);
    servers(platform)
        .request(
            platform.shell(),
            id,
            method,
            |_| params,
            move |result, _| {
                // The released edit can change the document before the acknowledgement.
                assert!(
                    result.is_ok()
                        || (method == "fake/reply" && result == Err(RequestError::Outdated)),
                    "{result:?}"
                );
                acknowledged.set(true);
            },
        )
        .unwrap();
    settle(platform, "control acknowledged", |_| done.get());
}

#[test]
fn explained_null_replies_keep_concurrent_snapshots_and_late_stderr_separate() {
    use retrowork_editor::COMMAND_SAVE_ALL;
    use retrowork_language_server::{COMMAND_FORMAT_DOCUMENT, COMMAND_FORMAT_SELECTION, VIEW_LOG};

    let project = Project::new();
    let second_file = project.file("second.fake");
    fs::write(&second_file, "two").unwrap();
    let settings = project.file("settings.toml");
    fs::write(&settings, "[editor]\nformat-on-save = true\n").unwrap();
    let format = "textDocument/formatting";
    let selection = "textDocument/rangeFormatting";
    let flags = answering(
        &project,
        &json!({ format: { "hold": true }, selection: null }),
    );
    let flags: Vec<_> = flags.iter().map(String::as_str).collect();
    let adapter = FakeAdapter {
        formatting_hint: Some(Rc::new(|answer| match answer {
            Unformatted::Failed(reason) => Some(format!("{reason}. Install fakefmt.")),
            Unformatted::Null {
                selection,
                problems,
            } => Some(match problems.first() {
                Some(problem) => format!("fakefmt cannot read {}", problem.message),
                None if selection => "fakefmt cannot format a selection".into(),
                None => "fakefmt gave no edits".into(),
            }),
        })),
        ..project.adapter(FAKE, &flags, Duration::from_secs(8))
    };
    let mut platform = Platform::builder()
        .user_settings(settings)
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(adapter)
        .build();
    let main = open_ready(&mut platform, &project);
    let second = open(&mut platform, &second_file);
    settle(&mut platform, "the second file has a server", |platform| {
        (servers(platform).document_position(platform.shell(), second)).is_some()
    });
    edit(&mut platform, main, "first original");
    edit(&mut platform, second, "second original");
    execute(&mut platform, COMMAND_SAVE_ALL);
    settle_log(
        &mut platform,
        &project,
        "both saves asked for formatting",
        |entries| {
            entries
                .iter()
                .filter(|entry| entry["method"] == format)
                .count()
                == 2
        },
    );
    let pending = project.received_of(format);
    let release = |platform: &mut Platform, request: &Value| {
        server_control(
            platform,
            main,
            "fake/reply",
            json!({ "id": request["id"], "result": null }),
        );
    };

    release(&mut platform, &pending[0]);
    let status = platform.shell().status().to_owned();
    assert!(status.contains("fakefmt gave no edits"), "{status}");
    // The other save remains pending while an error arrives on shared stderr.
    let late = format!(
        "ERROR fakefmt failed command=cd {:?} captured_stderr=late formatter diagnostic",
        project.root()
    );
    server_control(&mut platform, main, "fake/stderr", json!({ "text": late }));
    let view = ViewId::literal(VIEW_LOG);
    settle(&mut platform, "late stderr in the server log", |platform| {
        matches!(platform.view_content(&view), Some(ViewContent::Text(log))
            if log.lines.iter().any(|line| line.text == format!("stderr: {late}")))
    });
    release(&mut platform, &pending[1]);
    settle(&mut platform, "both snapshots written", |platform| {
        [main, second]
            .iter()
            .all(|id| !session(platform, *id).unwrap().status().saving)
    });
    for (name, expected) in [
        ("main.fake", "first original"),
        ("second.fake", "second original"),
    ] {
        assert_eq!(fs::read_to_string(project.file(name)).unwrap(), expected);
        let report = output(&platform);
        assert!(
            report.lines().any(|line| line.contains(name)
                && line.contains("without formatting: fakefmt gave no edits")),
            "{report}"
        );
    }
    assert!(!output(&platform).contains("late formatter diagnostic"));
    assert!(
        !platform
            .shell()
            .status()
            .contains("late formatter diagnostic")
    );

    session(&platform, second)
        .unwrap()
        .set_selection(TextPoint::new(1, 4), 0..3);
    run_until(
        &mut platform,
        COMMAND_FORMAT_SELECTION,
        "Format Selection: fakefmt cannot format a selection",
    );
    // The adapter knows what the analysis found.
    let error = Diagnostic {
        start: TextPoint::new(1, 7),
        end: TextPoint::new(1, 7),
        severity: Severity::Error,
        message: "line 1".into(),
        source: "fake".into(),
        details: Default::default(),
    };
    (session(&platform, second).unwrap()).set_diagnostics(vec![error]);
    run_until(
        &mut platform,
        COMMAND_FORMAT_SELECTION,
        "Format Selection: fakefmt cannot read line 1",
    );

    fs::write(
        project.directory.path().join("answers.json"),
        json!({format: []}).to_string(),
    )
    .unwrap();
    run_until(
        &mut platform,
        COMMAND_FORMAT_DOCUMENT,
        "No formatting changes",
    );
    assert_eq!(session(&platform, second).unwrap().replacements(), 0);
}

#[test]
fn organize_imports_discovers_both_generic_capabilities_and_refreshes_stale_results() {
    use retrowork_language_server::COMMAND_ORGANIZE_IMPORTS;

    const METHOD: &str = "textDocument/codeAction";
    for capability in [json!(true), json!({ "resolveProvider": false })] {
        let project = Project::new();
        let uri = project.uri("main.fake");
        let offered = json!([{
            "title": "Organize imports", "kind": "source.organizeImports",
            "edit": { "changes": { uri: [{ "range": columns(0, 0), "newText": "imports " }] } }
        }]);
        let mut flags = answering(
            &project,
            &json!({ "codeActionProvider": capability, METHOD: offered }),
        );
        flags.push("--defer-answers".into());
        let mut platform = platform_with_flags(&project, &flags);
        let id = open_ready(&mut platform, &project);
        let available = |platform: &Platform| {
            platform
                .command_disabled_reason(&CommandId::literal(COMMAND_ORGANIZE_IMPORTS), None)
                .is_none()
        };
        let wait_for_request = |platform: &mut Platform, count: usize| {
            settle_log(platform, &project, "organize-imports probe", |entries| {
                entries
                    .iter()
                    .filter(|entry| entry["method"] == METHOD)
                    .count()
                    == count
            });
            project.received_of(METHOD)[count - 1]["id"].clone()
        };

        wait_for_request(&mut platform, 1);
        for _ in 0..3 {
            platform.activate_document(id);
            assert!(!available(&platform));
        }
        server_control(&mut platform, id, "fake/echo", Value::Null);
        assert_eq!(project.received_of(METHOD).len(), 1);
        let first = &project.received_of(METHOD)[0];
        assert_eq!(
            first["params"]["context"]["only"],
            json!(["source.organizeImports"])
        );
        assert_eq!(first["params"]["range"], columns(0, 3));

        // didChange releases the first, actionable reply after its revision is stale.
        edit(&mut platform, id, "changed");
        let probe = wait_for_request(&mut platform, 2);
        server_control(&mut platform, id, "fake/echo", Value::Null);
        assert!(!available(&platform));
        server_control(
            &mut platform,
            id,
            "fake/progress",
            json!({ "kind": "begin", "title": "Indexing" }),
        );
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": probe, "result": [] }),
        );
        assert!(!available(&platform));
        assert_eq!(project.received_of(METHOD).len(), 2);
        server_control(&mut platform, id, "fake/progress", json!({ "kind": "end" }));
        let probe = wait_for_request(&mut platform, 3);
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": probe, "result": [] }),
        );
        platform.activate_document(id);
        server_control(&mut platform, id, "fake/echo", Value::Null);
        assert!(!available(&platform));
        assert_eq!(project.received_of(METHOD).len(), 3);

        let revision = session(&platform, id).unwrap().revision();
        server_control(
            &mut platform,
            id,
            "fake/progress",
            json!({ "kind": "begin", "title": "Indexing again" }),
        );
        assert!(!available(&platform));
        server_control(&mut platform, id, "fake/echo", Value::Null);
        assert_eq!(project.received_of(METHOD).len(), 3);
        server_control(&mut platform, id, "fake/progress", json!({ "kind": "end" }));
        let probe = wait_for_request(&mut platform, 4);
        let discovery = &project.received_of(METHOD)[3]["params"];
        assert_eq!(
            discovery["context"]["only"],
            json!(["source.organizeImports"])
        );
        assert_eq!(discovery["range"], columns(0, 7));
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": probe, "result": offered }),
        );
        assert!(available(&platform));
        assert_eq!(platform.shell().active_document().unwrap().id, id);
        assert_eq!(session(&platform, id).unwrap().revision(), revision);
        server_control(&mut platform, id, "fake/echo", Value::Null);
        assert_eq!(project.received_of(METHOD).len(), 4);

        edit(&mut platform, id, "retry");
        let probe = wait_for_request(&mut platform, 5);
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": probe, "error": "analysis busy" }),
        );
        assert!(!available(&platform));
        settle(&mut platform, "retry backoff elapsed", {
            let started = Instant::now();
            move |_| started.elapsed() >= Duration::from_secs(1)
        });
        platform.activate_document(id);
        let probe = wait_for_request(&mut platform, 6);
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": probe, "result": offered }),
        );
        assert!(available(&platform));
        assert_eq!(session(&platform, id).unwrap().text(), "retry");

        execute(&mut platform, COMMAND_ORGANIZE_IMPORTS);
        let invoked = wait_for_request(&mut platform, 7);
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": invoked, "result": offered }),
        );
        assert_eq!(session(&platform, id).unwrap().text(), "imports retry");

        let probe = wait_for_request(&mut platform, 8);
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": probe, "result": offered }),
        );
        assert!(available(&platform));
        execute(&mut platform, COMMAND_RESTART);
        let probe = wait_for_request(&mut platform, 9);
        assert!(!available(&platform));
        server_control(
            &mut platform,
            id,
            "fake/reply",
            json!({ "id": probe, "result": [] }),
        );
        assert!(!available(&platform));
    }
}

type Replies = Rc<RefCell<Vec<(String, Result<Value, RequestError>)>>>;

/// Sends `method` for `id`; its reply is recorded in `replies` under `name`.
fn request(
    platform: &Platform,
    id: DocumentId,
    method: &str,
    name: &str,
    replies: &Replies,
) -> Result<RequestHandle, RequestError> {
    let replies = Rc::clone(replies);
    let name = name.to_owned();
    servers(platform).request(
        platform.shell(),
        id,
        method,
        |document| json!({ "textDocument": document }),
        move |result, _| replies.borrow_mut().push((name, result)),
    )
}

#[test]
fn documents_open_change_move_and_close_with_growing_versions() {
    let project = Project::new();
    let mut platform = project.platform(&[]);
    assert_eq!(
        platform.command_disabled_reason(&CommandId::new(COMMAND_RESTART).unwrap(), None),
        Some("No language server has started; open a file that one handles".into())
    );
    let notes = open(&mut platform, &project.file("notes.txt"));
    let id = open(&mut platform, &project.file("main.fake"));
    platform.shell_mut().set_status("Opened main.fake");
    settle(&mut platform, "the server is ready", |platform| {
        state(platform) == Some(ServerState::Ready)
    });
    assert_eq!(
        platform.shell().status(),
        "Opened main.fake",
        "a server becoming ready leaves the status bar to the user's actions"
    );
    settle_log(&mut platform, &project, "didOpen", |log| {
        log.iter()
            .any(|message| message["method"] == "textDocument/didOpen")
    });

    let received = project.received();
    let methods: Vec<&str> = (received.iter())
        .map(|message| message["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods,
        ["initialize", "initialized", "textDocument/didOpen"]
    );
    let params = &received[0]["params"];
    assert_eq!(params["initializationOptions"], json!({ "mode": "test" }));
    assert_eq!(
        params["workspaceFolders"],
        json!([{ "uri": format!("file://{}", project.root().display()), "name": "project" }])
    );
    assert_eq!(params["processId"], std::process::id());
    assert_eq!(
        params["capabilities"]["textDocument"]["synchronization"]["didSave"],
        false
    );
    assert_eq!(
        received[2]["params"]["textDocument"],
        json!({ "uri": project.uri("main.fake"), "languageId": "fake", "version": 1, "text": "one" })
    );

    edit(&mut platform, id, "two");
    edit(&mut platform, id, "three");
    edit(&mut platform, notes, "plain text stays local");
    settle_log(&mut platform, &project, "both changes", |log| {
        log.iter()
            .filter(|message| message["method"] == "textDocument/didChange")
            .count()
            == 2
    });
    let changes = project.received_of("textDocument/didChange");
    assert_eq!(changes[0]["params"]["textDocument"]["version"], 2);
    assert_eq!(changes[0]["params"]["contentChanges"][0]["text"], "two");
    assert_eq!(
        changes[1]["params"],
        json!({
            "textDocument": { "uri": project.uri("main.fake"), "version": 3 },
            "contentChanges": [{ "text": "three" }],
        })
    );

    platform
        .execute(
            &CommandId::new(retrowork_editor::COMMAND_SAVE_AS).unwrap(),
            Some(&json!({ "path": project.file("moved.fake") })),
        )
        .unwrap();
    settle_log(&mut platform, &project, "the moved document", |log| {
        log.iter().any(|message| {
            message["method"] == "textDocument/didOpen"
                && message["params"]["textDocument"]["version"] == 4
        })
    });
    let closed = project.received_of("textDocument/didClose");
    assert_eq!(
        closed[0]["params"]["textDocument"]["uri"],
        project.uri("main.fake")
    );
    let opened = project.received_of("textDocument/didOpen");
    assert_eq!(
        opened[1]["params"]["textDocument"],
        json!({ "uri": project.uri("moved.fake"), "languageId": "fake", "version": 4, "text": "three" })
    );

    let Some(ViewContent::Table(table)) = platform.view_content(&ViewId::literal(VIEW_SERVERS))
    else {
        panic!("the servers view is a table")
    };
    assert_eq!(table.summary, "1 server");
    assert_eq!(
        table.rows[0].cells,
        [
            "fake",
            &project.root().display().to_string(),
            "Ready",
            "1",
            "0"
        ]
    );

    platform.close_document(id);
    settle_log(&mut platform, &project, "didClose", |log| {
        log.iter()
            .filter(|message| message["method"] == "textDocument/didClose")
            .count()
            == 2
    });
    assert_eq!(servers(&platform).servers()[0].documents, 0);
    assert!(
        project
            .received()
            .iter()
            .all(|message| !message.to_string().contains("notes.txt")),
        "no server handles text files"
    );

    platform.begin_shutdown();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let steps = steps(&project.received());
        if steps.ends_with(&STOP.map(String::from)) {
            break;
        }
        assert!(Instant::now() < deadline, "no orderly stop: {steps:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn reconfiguring_restarts_only_servers_whose_options_changed() {
    let project = Project::new();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    edit(&mut platform, id, "unsaved");
    // Unchanged options leave the process alone.
    execute(&mut platform, RECONFIGURE);
    assert_eq!(state(&platform), Some(ServerState::Ready));
    assert_eq!(servers(&platform).servers()[0].restarts, 0);

    fs::write(project.file("project.fake"), "release").unwrap();
    execute(&mut platform, RECONFIGURE);
    assert_eq!(servers(&platform).servers()[0].restarts, 1);
    settle(&mut platform, "the new process is ready", |platform| {
        state(platform) == Some(ServerState::Ready)
    });
    settle_log(&mut platform, &project, "the document is reopened", |log| {
        let processes = processes(log);
        processes.len() == 2 && steps(&processes[1]).contains(&"textDocument/didOpen".to_owned())
    });
    let processes = processes(&project.received());
    assert_eq!(
        processes[1][0]["params"]["initializationOptions"],
        json!({ "mode": "release" })
    );
    let reopened = (processes[1].iter())
        .find(|message| message["method"] == "textDocument/didOpen")
        .unwrap();
    assert_eq!(reopened["params"]["textDocument"]["text"], "unsaved");
    let output = platform.shell().output().lines();
    assert!(
        output
            .iter()
            .any(|line| line.text.contains("its settings changed")),
        "{output:?}"
    );
}

#[test]
fn restarting_ends_waiting_requests_and_reopens_documents_in_a_new_process() {
    let project = Project::new();
    // The old process answers shutdown late. The replacement must wait.
    let mut platform = project.platform(&["--slow-shutdown", "300"]);
    let id = open_ready(&mut platform, &project);
    let replies = Replies::default();
    request(&platform, id, "fake/held", "held", &replies).unwrap();
    edit(&mut platform, id, "changed");
    settle(
        &mut platform,
        "the change answered the held request",
        |_| replies.borrow().len() == 1,
    );
    let held = request(&platform, id, "fake/held", "restarted", &replies).unwrap();
    let old_pid = project.received()[0]["pid"].as_u64().unwrap();
    execute(&mut platform, COMMAND_RESTART);
    assert_eq!(
        replies.borrow()[1],
        (
            "restarted".to_owned(),
            Err(RequestError::Stopped(format!(
                "fake for {} was restarted",
                project.root().display()
            )))
        )
    );
    assert_eq!(state(&platform), Some(ServerState::Starting));
    settle(&mut platform, "the new process is ready", |platform| {
        state(platform) == Some(ServerState::Ready)
    });
    settle_log(&mut platform, &project, "the old process stopped", |log| {
        let processes = processes(log);
        processes.len() == 2
            && steps(&processes[0]).ends_with(&STOP.map(String::from))
            && steps(&processes[1]).contains(&"textDocument/didOpen".to_owned())
    });
    let log = project.received();
    let processes = processes(&log);
    assert!(
        !Path::new(&format!("/proc/{old_pid}")).exists(),
        "the old server was not reaped"
    );
    let old_exit = log
        .iter()
        .position(|entry| entry["method"] == "exit")
        .unwrap();
    let new_initialize = log
        .iter()
        .position(|entry| entry["pid"] != old_pid)
        .unwrap();
    assert!(
        old_exit < new_initialize,
        "the replacement started before the old server exited"
    );
    let old = steps(&processes[0]);
    assert_eq!(
        old[..3],
        ["initialize", "initialized", "textDocument/didOpen"]
    );
    assert!(!old.contains(&"early exit".to_owned()), "{old:?}");
    assert_eq!(
        steps(&processes[1])[..3],
        ["initialize", "initialized", "textDocument/didOpen"]
    );
    let reopened = &processes[1][2];
    assert_eq!(reopened["params"]["textDocument"]["version"], 2);
    assert_eq!(reopened["params"]["textDocument"]["text"], "changed");
    assert_eq!(servers(&platform).servers()[0].restarts, 1);

    // The withdrawn process's request can no longer be cancelled or answered.
    servers(&platform).cancel(&held);
    edit(&mut platform, id, "again");
    settle_log(&mut platform, &project, "the next change", |log| {
        log.iter()
            .any(|message| message["params"]["textDocument"]["version"] == 3)
    });
    assert_eq!(replies.borrow().len(), 2);
    assert!(project.received_of("$/cancelRequest").is_empty());
}

#[test]
fn a_fresh_open_during_project_shutdown_starts_one_replacement_after_reaping() {
    let project = Project::new();
    let pid_file = project.directory.path().join("server.pid");
    let flags = [
        "--slow-shutdown",
        "1200",
        "--pid-file",
        pid_file.to_str().unwrap(),
    ];
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(FakeAdapter {
            workspace_root: Some(fake_workspace_root),
            ..project.adapter(FAKE, &flags, Duration::from_secs(20))
        })
        .build();
    platform
        .execute(
            &CommandId::literal(SET_PROJECT),
            Some(&json!({"root": project.root()})),
        )
        .unwrap();
    let retained = open_ready(&mut platform, &project);
    let old_pid = fs::read_to_string(&pid_file).unwrap();
    let old_process = PathBuf::from(format!("/proc/{old_pid}"));

    execute(&mut platform, SET_PROJECT);
    assert!(servers(&platform).servers().is_empty());
    assert!(platform.shell().document(retained).is_some());
    platform.close_document(retained);

    let fresh = project.file("fresh.fake");
    fs::write(&fresh, "fresh text").unwrap();
    open(&mut platform, &fresh);
    assert!(
        old_process.exists(),
        "opened the file too late to exercise shutdown"
    );
    assert_eq!(project.received_of("initialize").len(), 1);

    settle_log(
        &mut platform,
        &project,
        "the replacement receives the new document",
        |log| {
            let processes = processes(log);
            processes.len() == 2
                && steps(&processes[0]).ends_with(&STOP.map(String::from))
                && processes[1].iter().any(|entry| {
                    entry["method"] == "textDocument/didOpen"
                        && entry["params"]["textDocument"]["text"] == "fresh text"
                })
        },
    );
    assert!(!old_process.exists());
    assert_ne!(fs::read_to_string(pid_file).unwrap(), old_pid);
    assert_eq!(project.received_of("initialize").len(), 2);
    let live = servers(&platform).servers();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].root, project.root());
    assert_eq!(live[0].documents, 1);
}

#[test]
fn cancelled_and_outdated_answers_are_never_applied() {
    let project = Project::new();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let replies = Replies::default();

    request(&platform, id, "fake/echo", "echo", &replies).unwrap();
    settle(&mut platform, "the echo", |_| !replies.borrow().is_empty());
    assert_eq!(
        replies.borrow()[0],
        (
            "echo".to_owned(),
            Ok(json!({ "textDocument": { "uri": project.uri("main.fake") } }))
        )
    );

    let cancelled = request(&platform, id, "fake/held", "cancelled", &replies).unwrap();
    request(&platform, id, "fake/held", "outdated", &replies).unwrap();
    servers(&platform).cancel(&cancelled);
    servers(&platform).cancel(&cancelled);
    settle_log(&mut platform, &project, "the cancellation", |log| {
        log.iter()
            .any(|message| message["method"] == "$/cancelRequest")
    });
    let cancel = &project.received_of("$/cancelRequest")[0];
    let held = project.received_of("fake/held");
    assert_eq!(cancel["params"]["id"], held[0]["id"]);
    assert_eq!(project.received_of("$/cancelRequest").len(), 1);

    // The change makes the fake answer both held requests.
    edit(&mut platform, id, "edited");
    settle(&mut platform, "the outdated answer", |_| {
        replies.borrow().len() == 2
    });
    assert_eq!(
        replies.borrow()[1],
        ("outdated".to_owned(), Err(RequestError::Outdated))
    );
    platform.wait(Duration::from_millis(100));
    platform.pump();
    assert_eq!(
        replies.borrow().len(),
        2,
        "the cancelled answer was dropped"
    );
}

#[test]
fn outline_rows_say_what_they_are_and_can_be_sorted() {
    let project = Project::new();
    let symbol = |name: &str, kind: u32, column: u32, detail: &str| {
        json!({
            "name": name, "kind": kind, "detail": detail,
            "range": range(0, column), "selectionRange": range(0, column),
        })
    };
    let answers = json!({ "textDocument/documentSymbol": [
        symbol("alpha", 12, 0, "fn(u32)"), symbol("Zone", 23, 1, ""), symbol("MAX", 14, 2, "u8"),
    ]});
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(project.adapter(
            FAKE,
            &[
                "--answers",
                &answering(&project, &answers)[1],
                "--capabilities",
                r#"{"documentSymbolProvider":true}"#,
            ],
            Duration::from_secs(20),
        ))
        .user_settings(project.directory.path().join("settings.toml"))
        .build();
    open_ready(&mut platform, &project);
    let rows = |platform: &Platform| {
        let view = ViewId::literal("language-server.outline");
        let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
            panic!("expected the Outline tree");
        };
        (tree.roots.into_iter())
            .map(|node| (node.label, node.kind, node.detail.unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    let name = |kind| Some(RowKind::Name(kind));
    let alpha = (
        "alpha".to_owned(),
        name(NameKind::Function),
        "fn(u32)".to_owned(),
    );
    let zone = ("Zone".to_owned(), name(NameKind::Struct), String::new());
    let max = ("MAX".to_owned(), name(NameKind::Constant), "u8".to_owned());
    let source = [alpha.clone(), zone.clone(), max.clone()];
    settle(&mut platform, "the symbols arrive", |platform| {
        rows(platform) == source
    });

    for (order, expected) in [
        ("name", [alpha.clone(), max.clone(), zone.clone()]),
        ("kind", [zone.clone(), max.clone(), alpha.clone()]),
        ("source", source),
    ] {
        let command = CommandId::literal("language-server.outline-order");
        (platform.execute(&command, Some(&json!({ "order": order })))).unwrap();
        assert_eq!(rows(&platform), expected, "{order}");
    }
}

#[test]
fn outline_keeps_its_rows_until_the_answer_for_the_newest_text() {
    use retrowork_platform::document_session::SourceEdit;

    const METHOD: &str = "textDocument/documentSymbol";
    let project = Project::new();
    fs::write(project.file("main.fake"), "mod first { fn child() {} }").unwrap();
    let mut platform = project.platform(&[
        "--defer-answers",
        "--capabilities",
        r#"{"documentSymbolProvider":true}"#,
    ]);
    let document = open_ready(&mut platform, &project);
    let view = ViewId::literal("language-server.outline");
    let target = ViewTarget::View(view.clone());
    let outline = |platform: &Platform| match platform.view_content(&view) {
        Some(ViewContent::Tree(tree)) => tree,
        other => panic!("expected the Outline tree, got {other:?}"),
    };
    let wait_request = |platform: &mut Platform, count: usize| {
        settle_log(platform, &project, "outline request", |log| {
            log.iter().filter(|entry| entry["method"] == METHOD).count() == count
        });
        project.received_of(METHOD)[count - 1]["id"].clone()
    };
    let symbols = |parent: &str| {
        json!([{
            "name": parent, "kind": 2,
            "range": {"start": {"line":0,"character":0}, "end": {"line":0,"character":27}},
            "selectionRange": range(0, 4),
            "children": [{
                "name": "child", "kind": 12,
                "range": {"start": {"line":0,"character":12}, "end": {"line":0,"character":25}},
                "selectionRange": range(0, 15),
            }],
        }])
    };
    let reply = |platform: &mut Platform, request: &Value, result| {
        server_control(
            platform,
            document,
            "fake/reply",
            json!({"id": request, "result": result}),
        );
    };
    assert!(project.received_of(METHOD).is_empty());
    let first = wait_request(&mut platform, 1);
    edit(&mut platform, document, "mod newer { fn child() {} }");
    reply(&mut platform, &first, symbols("first"));
    let tree = outline(&platform);
    assert!(tree.roots.is_empty(), "an answer for an older text");
    assert_eq!(tree.empty_hint, "Updating document symbols…");
    assert_eq!(
        project.received_of("$/cancelRequest")[0]["params"]["id"],
        first
    );

    let interrupted = wait_request(&mut platform, 2);
    server_control(
        &mut platform,
        document,
        "fake/reply",
        json!({
            "id": interrupted, "errorCode": -32801, "error": "Content modified",
        }),
    );
    // Only the server's own work got in the way: the same request goes out again.
    let current = wait_request(&mut platform, 3);
    assert_eq!(current, interrupted);
    reply(&mut platform, &current, symbols("newer"));

    let tree = outline(&platform);
    let rows = tree.visible();
    assert_eq!(
        rows.iter()
            .map(|(depth, node)| (*depth, node.label.as_str()))
            .collect::<Vec<_>>(),
        [(0, "newer"), (1, "child")]
    );
    let parent = rows[0].1.id.clone();
    let child = rows[1].1.id.clone();
    let session = session(&platform, document).unwrap();
    session.set_cursor(TextPoint::new(1, 20));
    assert_eq!(outline(&platform).selected.as_deref(), Some(child.as_str()));
    session.set_cursor(TextPoint::new(1, 26));
    assert_eq!(
        outline(&platform).selected.as_deref(),
        Some(parent.as_str())
    );
    assert!(platform.shell_mut().take_focus_request().is_none());

    platform
        .view_event(&target, ViewEvent::TreeSelect(child.clone()))
        .unwrap();
    assert_eq!(revealed(&platform, document), Some(TextPoint::new(1, 16)));

    // The rows stay while the text is newer, and lead to where their symbols are now.
    edit(&mut platform, document, "mod later { fn child() {} }");
    let above = SourceEdit {
        old_range: 0..0,
        new_end: 8,
        text: "// one\n\nmod later { fn child() {} }".into(),
    };
    platform.source_edits(document, &[above]).unwrap();
    assert_eq!(outline(&platform).roots, tree.roots);
    (platform.view_event(&target, ViewEvent::TreeSelect(child.clone()))).unwrap();
    assert_eq!(revealed(&platform, document), Some(TextPoint::new(3, 16)));
    session.set_cursor(TextPoint::new(3, 20));
    assert_eq!(outline(&platform).selected.as_deref(), Some(child.as_str()));
    edit(&mut platform, document, "mod later { fn child() {} }");
    session.set_cursor(TextPoint::new(1, 20));

    let switched_away = wait_request(&mut platform, 4);
    open(&mut platform, &project.file("notes.txt"));
    reply(&mut platform, &switched_away, symbols("later"));
    let tree = outline(&platform);
    assert!(tree.roots.is_empty());
    assert_eq!(tree.empty_hint, "No language server");
    (platform.view_event(&target, ViewEvent::TreeSelect(parent.clone()))).unwrap();
    assert_eq!(revealed(&platform, document), Some(TextPoint::new(3, 16)));

    platform.activate_document(document);
    assert_eq!(outline(&platform).roots[0].label, "newer");
    wait_request(&mut platform, 5);

    // They stay while the server is at work, too.
    let work = json!({ "kind": "begin", "title": "Checking" });
    server_control(&mut platform, document, "fake/progress", work);
    assert!(servers(&platform).analysis_epoch(document, METHOD).is_err());
    assert_eq!(outline(&platform).roots[0].label, "newer");
    let done = json!({ "kind": "end" });
    server_control(&mut platform, document, "fake/progress", done);
    assert_eq!(outline(&platform).roots[0].label, "newer");
    let last = wait_request(&mut platform, 6);

    // Another name and another function leave the rows of the others as they are.
    let mut answer = symbols("later");
    let children = answer[0]["children"].as_array_mut().unwrap();
    let mut first = children[0].clone();
    first["name"] = "first".into();
    children.insert(0, first);
    reply(&mut platform, &last, answer);
    let tree = outline(&platform);
    let rows = tree.visible();
    let labels: Vec<_> = rows.iter().map(|(_, node)| node.label.as_str()).collect();
    assert_eq!(labels, ["later", "first", "child"]);
    assert_eq!((&rows[0].1.id, &rows[2].1.id), (&parent, &child));
    assert!(![&parent, &child].contains(&&rows[1].1.id));
    platform
        .view_event(&target, ViewEvent::TreeSelect(parent))
        .unwrap();
    assert_eq!(revealed(&platform, document), Some(TextPoint::new(1, 5)));
    assert!(platform.shell_mut().take_focus_request().is_none());

    // Its command hides it, which stops the requests, and shows it again.
    execute(&mut platform, "language-server.show-outline");
    assert!(!platform.shell().is_view_shown(view.as_str()));
    edit(&mut platform, document, "mod hidden { fn child() {} }");
    let deadline = Instant::now() + Duration::from_millis(220);
    settle(&mut platform, "the debounce to elapse", |_| {
        Instant::now() >= deadline
    });
    server_control(&mut platform, document, "fake/echo", Value::Null);
    assert_eq!(project.received_of(METHOD).len(), 6);
    execute(&mut platform, "language-server.show-outline");
    assert!(platform.shell().is_view_shown(view.as_str()));
    wait_request(&mut platform, 7);
}

#[test]
fn semantic_colors_debounce_cancel_and_follow_only_the_active_revision() {
    use retrowork_platform::document_session::{SemanticColor, SemanticHighlighting, SemanticKind};

    const METHOD: &str = "textDocument/semanticTokens/full";
    let project = Project::new();
    let source = project.file("main.fake");
    let settings = project.file("settings.toml");
    fs::write(&source, "Type").unwrap();
    let mut platform = Platform::builder()
        .user_settings(&settings)
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(project.adapter(
            FAKE,
            &[
                "--defer-answers",
                "--capabilities",
                r#"{"semanticTokensProvider":{"legend":{"tokenTypes":["struct"],"tokenModifiers":[]},"full":true}}"#,
            ],
            Duration::from_secs(8),
        ))
        .build();
    let id = open(&mut platform, &source);
    let document = session(&platform, id).unwrap();
    let wait_request = |platform: &mut Platform, count: usize| {
        settle_log(platform, &project, "semantic request", |log| {
            log.iter().filter(|entry| entry["method"] == METHOD).count() == count
        });
        project.received_of(METHOD)[count - 1]["id"].clone()
    };
    let expect_no_request = |platform: &mut Platform, id, count| {
        let deadline = Instant::now() + Duration::from_millis(220);
        settle(platform, "the debounce to elapse", |_| {
            Instant::now() >= deadline
        });
        server_control(platform, id, "fake/echo", Value::Null);
        assert_eq!(project.received_of(METHOD).len(), count);
    };
    let reply = |platform: &mut Platform, id, request: &Value, data: Value| {
        server_control(
            platform,
            id,
            "fake/reply",
            json!({
                "id": request, "result": { "data": data },
            }),
        );
    };
    let first = wait_request(&mut platform, 1);
    edit(&mut platform, id, "intermediate");
    edit(&mut platform, id, "/*😀*/ Type");
    reply(&mut platform, id, &first, json!([0, 0, 4, 0, 0]));
    assert!(document.semantic_highlighting().is_none());
    assert_eq!(
        project.received_of("$/cancelRequest")[0]["params"]["id"],
        first
    );
    let latest = wait_request(&mut platform, 2);
    reply(&mut platform, id, &latest, json!([0, 7, 4, 0, 0]));
    let Some(SemanticHighlighting::Colors(colors)) = document.semantic_highlighting() else {
        panic!("the current reply did not color the document");
    };
    assert_eq!(
        &*colors,
        &[SemanticColor {
            range: 9..13,
            kind: SemanticKind::Type
        }]
    );

    edit(&mut platform, id, &" ".repeat(256 * 1024 + 1));
    assert!(matches!(
        document.semantic_highlighting(),
        Some(SemanticHighlighting::Reduced)
    ));
    expect_no_request(&mut platform, id, 2);
    edit(&mut platform, id, "Type");
    let closing = wait_request(&mut platform, 3);
    platform.close_document(id);
    settle_log(&mut platform, &project, "cancel after closing", |log| {
        log.iter()
            .any(|entry| entry["method"] == "$/cancelRequest" && entry["params"]["id"] == closing)
    });
    assert!(document.semantic_highlighting().is_none());

    let reopened = open(&mut platform, &source);
    let current = wait_request(&mut platform, 4);
    let reopened_session = session(&platform, reopened).unwrap();
    reply(&mut platform, reopened, &closing, json!([0, 0, 4, 0, 0]));
    assert!(reopened_session.semantic_highlighting().is_none());
    reply(&mut platform, reopened, &current, json!([0, 0, 4, 0, 0]));
    assert!(matches!(
        reopened_session.semantic_highlighting(),
        Some(SemanticHighlighting::Colors(_))
    ));

    fs::write(&settings, "[editor]\nsemantic-highlighting = false\n").unwrap();
    settle(&mut platform, "the colors are gone", |_| {
        reopened_session.semantic_highlighting().is_none()
    });
    edit(&mut platform, reopened, "More");
    let analysis_epoch = servers(&platform)
        .analysis_epoch(reopened, "fake/echo")
        .unwrap();
    server_control(
        &mut platform,
        reopened,
        "fake/semantic-refresh",
        Value::Null,
    );
    assert_eq!(
        servers(&platform)
            .analysis_epoch(reopened, "fake/echo")
            .unwrap(),
        analysis_epoch
    );
    expect_no_request(&mut platform, reopened, 4);

    fs::write(&settings, "[editor]\nsemantic-highlighting = true\n").unwrap();
    let enabled = wait_request(&mut platform, 5);
    reply(&mut platform, reopened, &enabled, json!([0, 0, 4, 0, 0]));
    assert!(matches!(
        reopened_session.semantic_highlighting(),
        Some(SemanticHighlighting::Colors(_))
    ));

    server_control(
        &mut platform,
        reopened,
        "fake/semantic-refresh",
        Value::Null,
    );
    assert!(reopened_session.semantic_highlighting().is_some());
    let stale = wait_request(&mut platform, 6);
    server_control(
        &mut platform,
        reopened,
        "fake/semantic-refresh",
        Value::Null,
    );
    let fresh = wait_request(&mut platform, 7);
    let colors = |session: &DocumentSession| match session.semantic_highlighting() {
        Some(SemanticHighlighting::Colors(colors)) => colors.len(),
        other => panic!("no colors: {other:?}"),
    };
    reply(&mut platform, reopened, &stale, json!([]));
    assert_eq!(colors(&reopened_session), 1);
    reply(&mut platform, reopened, &fresh, json!([]));
    assert_eq!(colors(&reopened_session), 0);
    assert_eq!(
        servers(&platform)
            .analysis_epoch(reopened, "fake/echo")
            .unwrap(),
        analysis_epoch
    );
}

#[test]
fn the_name_at_the_caret_is_marked_where_the_file_mentions_it() {
    const METHOD: &str = "textDocument/documentHighlight";
    let project = Project::new();
    fs::write(project.file("main.fake"), "😀 one two one").unwrap();
    let nothing = json!({ METHOD: null });
    let place = |start: u32, kind: u32| {
        let at = |character: u32| json!({ "line": 0, "character": character });
        json!({ "range": { "start": at(start), "end": at(start + 3) }, "kind": kind })
    };
    let answers = json!({ METHOD: [place(11, 2), place(3, 3)] });
    let mut platform = project.platform(&[
        "--answers",
        &answering(&project, &nothing)[1],
        "--capabilities",
        r#"{"documentHighlightProvider":true}"#,
    ]);
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    let marked = || {
        let places = session.occurrences();
        let places = places.iter().flat_map(|places| places.iter());
        let places = places.map(|place| (place.range.clone(), place.writes));
        places.collect::<Vec<_>>()
    };
    let move_to = |platform: &mut Platform, column| {
        session.set_cursor(TextPoint::new(1, column));
        platform.flush_requests().unwrap();
    };
    let wait_for_questions = |platform: &mut Platform, count: usize| {
        settle_log(platform, &project, "a name is asked about", |log| {
            log.iter().filter(|entry| entry["method"] == METHOD).count() == count
        });
        // The server answers in order, so the answer about the name is there too.
        server_control(platform, id, "fake/echo", Value::Null);
    };
    wait_for_questions(&mut platform, 1);
    assert_eq!(marked(), []);

    answering(&project, &answers);
    move_to(&mut platform, 4);
    wait_for_questions(&mut platform, 2);
    let both = [(5..8, true), (13..16, false)];
    assert_eq!(marked(), both);
    let question = &project.received_of(METHOD)[1]["params"];
    assert_eq!(question["position"], json!({ "line": 0, "character": 4 }));

    // They are right for the other place too, so nothing is asked about it.
    move_to(&mut platform, 14);
    assert_eq!(marked(), both);
    answering(&project, &nothing);
    move_to(&mut platform, 8);
    assert_eq!(marked(), []);
    wait_for_questions(&mut platform, 3);

    answering(&project, &answers);
    move_to(&mut platform, 12);
    wait_for_questions(&mut platform, 4);
    assert_eq!(marked(), both);
    edit(&mut platform, id, "😀 one two one!");
    assert_eq!(marked(), [], "the marks belong to the text before the edit");
}

#[test]
fn the_lines_that_fold_are_asked_for_after_each_edit() {
    const METHOD: &str = "textDocument/foldingRange";
    let project = Project::new();
    fs::write(project.file("main.fake"), "one\ntwo\nthree").unwrap();
    let answers = json!({ METHOD: [
        { "startLine": 0, "endLine": 2 },
        { "startLine": 0, "startCharacter": 1, "endLine": 1, "endCharacter": 2 },
    ] });
    let mut platform = project.platform(&[
        "--answers",
        &answering(&project, &answers)[1],
        "--capabilities",
        r#"{"foldingRangeProvider":true}"#,
    ]);
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    settle(&mut platform, "the ranges arrive", |_| {
        session.folding_ranges().is_some()
    });
    assert_eq!(*session.folding_ranges().unwrap(), [0..13, 1..6]);

    // One that knows none leaves the file with those of its grammar.
    answering(&project, &json!({ METHOD: null }));
    edit(&mut platform, id, "one\ntwo");
    assert_eq!(session.folding_ranges(), None);
    settle_log(&mut platform, &project, "the lines are asked for", |log| {
        log.iter().filter(|entry| entry["method"] == METHOD).count() == 2
    });
    server_control(&mut platform, id, "fake/echo", Value::Null);
    assert_eq!(session.folding_ranges(), None);
}

#[test]
fn requests_are_refused_with_a_reason() {
    let project = Project::new();
    let replies = Replies::default();

    let mut platform = project.platform(&["--silent"]);
    let notes = open(&mut platform, &project.file("notes.txt"));
    assert_eq!(
        request(&platform, notes, "fake/echo", "plain", &replies),
        Err(RequestError::NotServed)
    );
    let id = open(&mut platform, &project.file("main.fake"));
    let refused = request(&platform, id, "fake/echo", "early", &replies).unwrap_err();
    assert_eq!(refused, RequestError::Loading("fake".into()));
    assert!(refused.to_string().contains("results may be incomplete"));

    let mut platform = project.platform(&["--no-sync"]);
    let id = open_ready(&mut platform, &project);
    assert_eq!(
        request(&platform, id, "fake/echo", "unsynced", &replies),
        Err(RequestError::NotServed)
    );
    assert_eq!(servers(&platform).servers()[0].documents, 0);

    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    for count in 1..=MAX_PENDING_REQUESTS {
        request(&platform, id, "fake/held", "held", &replies).unwrap();
        // Waiting keeps the writer's queue from filling, which also refuses.
        settle_log(&mut platform, &project, "the held request", |log| {
            log.iter()
                .filter(|message| message["method"] == "fake/held")
                .count()
                == count
        });
    }
    assert_eq!(
        request(&platform, id, "fake/held", "too many", &replies),
        Err(RequestError::Busy("fake".into()))
    );
    request(&platform, id, "fake/unknown", "unknown", &replies).unwrap_err();
    assert!(replies.borrow().is_empty());
    assert!(
        project
            .received_of("textDocument/didOpen")
            .iter()
            .all(|message| message["params"]["textDocument"]["uri"] == project.uri("main.fake"))
    );
}

#[test]
fn server_errors_reach_the_reply_and_unsupported_server_requests_are_refused() {
    let project = Project::new();
    let mut platform = project.platform(&["--talk"]);
    let id = open_ready(&mut platform, &project);
    let replies = Replies::default();
    request(&platform, id, "fake/unknown", "unknown", &replies).unwrap();
    settle(&mut platform, "the error", |_| !replies.borrow().is_empty());
    assert_eq!(
        replies.borrow()[0].1,
        Err(RequestError::Server {
            code: -32601,
            message: "unknown".into()
        })
    );
    // While it reads the project, it may refuse what it can do later.
    let work = |kind: &str| json!({ "kind": kind, "title": "Indexing" });
    server_control(&mut platform, id, "fake/progress", work("begin"));
    request(&platform, id, "fake/unknown", "too early", &replies).unwrap();
    settle(&mut platform, "the answer to try again", |_| {
        replies.borrow().len() == 2
    });
    let answer = replies.borrow()[1].1.clone();
    assert_eq!(answer, Err(RequestError::Loading("fake".into())));
    server_control(&mut platform, id, "fake/progress", work("end"));
    settle(&mut platform, "the server's message", |platform| {
        output(platform).contains("fake: fake trouble")
    });
    settle_log(&mut platform, &project, "the refusal", |log| {
        log.iter()
            .any(|message| message["id"] == "probe" && message["error"]["code"] == -32601)
    });
}

#[test]
fn servers_that_fail_to_start_say_why_and_how_to_recover() {
    let project = Project::new();
    let failure = |program: &str, flags: &[&str], timeout: Duration| {
        let mut platform = project.platform_with(program, flags, timeout);
        open(&mut platform, &project.file("main.fake"));
        settle(&mut platform, "the failure", |platform| {
            matches!(state(platform), Some(ServerState::Failed(_)))
        });
        let Some(ServerState::Failed(reason)) = state(&platform) else {
            unreachable!()
        };
        assert!(
            output(&platform).contains(&format!(
                "fake for {} {reason}. Use Tools > Restart Language Servers to start it again.",
                project.root().display()
            )),
            "{}",
            output(&platform)
        );
        reason
    };
    let missing = failure("/nonexistent/fake", &[], Duration::from_secs(20));
    assert!(
        missing.starts_with("cannot be started: cannot start `/nonexistent/fake`: ")
            && missing.ends_with(". Install the fake."),
        "{missing}"
    );
    assert_eq!(
        failure(FAKE, &["--refuse"], Duration::from_secs(20)),
        "refused to start: no workspace here"
    );
    assert_eq!(
        failure(FAKE, &["--silent"], Duration::from_millis(300)),
        "did not finish starting within 300ms"
    );
    let garbage = failure(FAKE, &["--garbage"], Duration::from_secs(20));
    assert!(
        garbage.starts_with("stopped unexpectedly: sent an invalid message (malformed header"),
        "{garbage}"
    );
}

#[test]
fn a_crashed_server_ends_its_requests_and_starts_again_a_few_times() {
    let project = Project::new();
    let mut platform = project.platform(&["--crash-on-change"]);
    let id = open_ready(&mut platform, &project);
    let replies = Replies::default();
    request(&platform, id, "fake/held", "held", &replies).unwrap();
    let reason = "stopped unexpectedly: exited with status 3; its last error output was: \
                  fake server failure: crashed on change"
        .to_owned();
    let label = format!("fake for {}", project.root().display());
    // Each process reads the text that the one before did not survive.
    for crash in 1..=3 {
        let text = format!("crash {crash}");
        edit(&mut platform, id, &text);
        platform.shell_mut().set_status("Editing main.fake");
        settle(&mut platform, "the next process", |platform| {
            let server = &servers(platform).servers()[0];
            server.restarts == crash && server.documents == 1
        });
        assert_eq!(
            platform.shell().status(),
            "Editing main.fake",
            "a background failure leaves the status bar to the user's actions"
        );
        let message = format!("{label} {reason}. It starts again.");
        let shown = output(&platform).matches(&message).count();
        assert_eq!(shown, crash as usize);
        settle_log(&mut platform, &project, "the text", |log| {
            log.iter().any(|message| {
                message["method"] == "textDocument/didOpen"
                    && message["params"]["textDocument"]["text"] == *text
            })
        });
    }
    let stopped = RequestError::Stopped(format!("fake {reason}. It starts again."));
    assert_eq!(*replies.borrow(), [("held".to_owned(), Err(stopped))]);

    // It would go on like that, so the user decides.
    edit(&mut platform, id, "crash 4");
    settle(&mut platform, "the last crash", |platform| {
        matches!(state(platform), Some(ServerState::Failed(_)))
    });
    assert_eq!(state(&platform), Some(ServerState::Failed(reason.clone())));
    let advice = format!("{reason}. Use Tools > Restart Language Servers to start it again.");
    assert!(output(&platform).contains(&format!("{label} {advice}")));
    let refused = request(&platform, id, "fake/echo", "after", &replies).unwrap_err();
    let refused = refused.to_string();
    assert_eq!(refused, format!("fake is not ready: Failed: {advice}"));
    execute(&mut platform, COMMAND_RESTART);
    settle(
        &mut platform,
        "the process that was asked for",
        |platform| state(platform) == Some(ServerState::Ready),
    );
    assert_eq!(servers(&platform).servers()[0].restarts, 4);
}

#[test]
fn a_server_that_stops_reading_delays_changes_without_losing_the_latest_text() {
    let project = Project::new();
    // The server reads nothing until the file exists, so it cannot catch up
    // between the edits, however busy the machine is, and repeat the warning.
    let resume = project.directory.path().join("resume");
    let mut platform = project.platform(&["--pause-reading", &resume.display().to_string()]);
    let id = open_ready(&mut platform, &project);
    let large = "x".repeat(256 * 1024);
    let edits = 100;
    // A send that waited for the server would never be refused or coalesced.
    for edit_number in 1..=edits {
        edit(&mut platform, id, &format!("{edit_number}{large}"));
    }
    let warning = "is not reading its input; document changes are sent when it catches up.";
    assert_eq!(output(&platform).matches(warning).count(), 1);
    fs::write(&resume, "").unwrap();

    let last = format!("{edits}{large}");
    settle_log(&mut platform, &project, "the latest text", |log| {
        log.iter().any(|message| {
            message["method"] == "textDocument/didChange"
                && message["params"]["contentChanges"][0]["text"] == last.as_str()
        })
    });
    let versions: Vec<i64> = (project.received_of("textDocument/didChange").iter())
        .map(|change| {
            change["params"]["textDocument"]["version"]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert!(versions.len() < edits, "some changes were coalesced");
    assert!(
        versions.windows(2).all(|pair| pair[0] + 1 == pair[1]),
        "{versions:?}"
    );
}

#[test]
fn a_file_is_served_by_its_name_or_first_line_as_in_the_editor() {
    const SCRIPT: &str = "#!/bin/bash\nrun() { echo \")\" ')' # )\n}\n";
    let project = Project::new();
    for (name, text) in [
        ("deploy", SCRIPT),
        ("Fakefile", "two"),
        ("LICENSE", "three"),
    ] {
        fs::write(project.file(name), text).unwrap();
    }
    let mut platform = project.platform(&[]);
    for name in ["LICENSE", "Fakefile", "deploy"] {
        open(&mut platform, &project.file(name));
    }
    settle_log(&mut platform, &project, "both files are opened", |log| {
        let opened = log
            .iter()
            .filter(|it| it["method"] == "textDocument/didOpen");
        opened.count() == 2
    });
    let mut opened: Vec<_> = (project.received_of("textDocument/didOpen").iter())
        .map(|message| {
            let document = &message["params"]["textDocument"];
            (document["uri"].clone(), document["languageId"].clone())
        })
        .collect();
    opened.sort_by_key(|(uri, _)| uri.to_string());
    assert_eq!(
        opened,
        [
            (json!(project.uri("Fakefile")), json!("fake")),
            (json!(project.uri("deploy")), json!("bash")),
        ]
    );

    let languages = platform.services().get::<SourceLanguages>().unwrap();
    let script = languages.for_file(&project.file("deploy"), SCRIPT).unwrap();
    let open = SCRIPT.find('{').unwrap();
    assert_eq!(
        matching_bracket(&script, SCRIPT, open),
        Some((open, SCRIPT.rfind('}').unwrap()))
    );
}

/// Registers the fake server a second time under the same name.
struct DuplicateAdapter;

impl Module for DuplicateAdapter {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.duplicate", "Duplicate", Version::new(1, 0, 0)).depends_on(
            Dependency::literal(retrowork_language_server::MODULE_ID, "^0.1"),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let servers: Rc<LanguageServers> = cx.require_service()?;
        servers.register(
            cx,
            ServerSpec {
                process: None,
                workspace_command: None,
                reload_request: None,
                name: "fake".into(),
                language_title: "Fake".into(),
                languages: vec!["fake".into()],
                program: FAKE.into(),
                args: Vec::new(),
                initialization_options: Rc::new(|_, _| Value::Null),
                roots: ServerRoots {
                    folder: fake_root,
                    workspace: None,
                },
                start_timeout: Duration::from_secs(1),
                first_answer_timeout: Duration::from_secs(1),
                install_hint: String::new(),
                experimental_capabilities: Value::Null,
                status: None,
                formatting_hint: None,
                go_to_command: None,
                documented_item: None,
            },
        )
    }
}

#[test]
fn server_names_are_unique() {
    let platform = Platform::builder()
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(FakeAdapter {
            name: "fake",
            language: "fake",
            program: FAKE.into(),
            args: Vec::new(),
            start_timeout: Duration::from_secs(1),
            workspace_root: None,
            reload_request: None,
            formatting_hint: None,
        })
        .module(DuplicateAdapter)
        .build();
    let active: Vec<bool> = (platform.modules().iter())
        .filter(|module| module.manifest.id.as_str().starts_with("test."))
        .map(|module| module.is_active())
        .collect();
    assert_eq!(active.len(), 2);
    assert_eq!(active.iter().filter(|active| **active).count(), 1);
    let Some(ViewContent::Table(table)) = platform.view_content(&ViewId::literal(VIEW_SERVERS))
    else {
        panic!("the servers view is a table")
    };
    assert_eq!(
        table.summary,
        "No language server is running. Open a source file to start one."
    );
}

#[test]
fn exit_follows_the_answer_to_shutdown_and_a_server_that_never_answers_is_killed() {
    let project = Project::new();
    let mut platform = project.platform(&["--slow-shutdown", "400"]);
    open_ready(&mut platform, &project);
    platform.begin_shutdown();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !steps(&project.received()).ends_with(&STOP.map(String::from)) {
        assert!(
            Instant::now() < deadline,
            "no orderly stop: {:?}",
            steps(&project.received())
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!steps(&project.received()).contains(&"early exit".to_owned()));

    let project = Project::new();
    let pid_file = project.directory.path().join("server.pid");
    let pid_flag = pid_file.display().to_string();
    let mut platform = project.platform(&["--ignore-shutdown", "--pid-file", &pid_flag]);
    open_ready(&mut platform, &project);
    let pid = fs::read_to_string(&pid_file).unwrap();
    let process = PathBuf::from(format!("/proc/{pid}"));
    assert!(process.exists());
    let stopped = Instant::now();
    platform.begin_shutdown();
    // Gone from /proc: killed after the grace period and reaped by this process.
    while process.exists() {
        assert!(
            stopped.elapsed() < Duration::from_secs(10),
            "the silent server still runs"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        stopped.elapsed() >= Duration::from_secs(1),
        "it had its grace period"
    );
    let steps = steps(&project.received());
    assert_eq!(
        steps.last().map(String::as_str),
        Some("shutdown"),
        "{steps:?}"
    );
}

#[test]
fn answers_for_a_document_that_moved_are_outdated() {
    let project = Project::new();
    let other = project.directory.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("project.fake"), "").unwrap();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let replies = Replies::default();
    let save_as = |platform: &mut Platform, path: PathBuf| {
        platform
            .execute(
                &CommandId::new(retrowork_editor::COMMAND_SAVE_AS).unwrap(),
                Some(&json!({ "path": path })),
            )
            .unwrap();
    };

    // The text stays the same, so only the path tells the answers apart.
    request(&platform, id, "fake/held", "same project", &replies).unwrap();
    save_as(&mut platform, project.file("moved.fake"));
    settle(&mut platform, "the first answer", |_| {
        replies.borrow().len() == 1
    });
    settle(&mut platform, "the server has the moved file", |platform| {
        (servers(platform).document_position(platform.shell(), id)).is_some()
    });
    request(&platform, id, "fake/held", "other project", &replies).unwrap();
    save_as(&mut platform, other.join("elsewhere.fake"));
    settle(&mut platform, "the second answer", |_| {
        replies.borrow().len() == 2
    });
    assert_eq!(
        *replies.borrow(),
        [
            ("same project".to_owned(), Err(RequestError::Outdated)),
            ("other project".to_owned(), Err(RequestError::Outdated)),
        ]
    );
    settle(
        &mut platform,
        "the other project has a server",
        |platform| {
            let started = servers(platform).servers().into_iter();
            started
                .map(|server| server.root)
                .eq([project.root(), other.clone()])
        },
    );
}

#[test]
fn nested_projects_get_their_own_server_in_either_order() {
    let project = Project::new();
    let inner = project.root().join("inner");
    fs::create_dir(&inner).unwrap();
    fs::write(inner.join("project.fake"), "").unwrap();
    fs::write(inner.join("nested.fake"), "nested").unwrap();
    let outer_file = project.file("main.fake");
    let inner_file = inner.join("nested.fake");
    for files in [[&outer_file, &inner_file], [&inner_file, &outer_file]] {
        let mut platform = project.platform(&[]);
        for file in files {
            open(&mut platform, file);
        }
        settle(&mut platform, "both servers serve their file", |platform| {
            let servers = servers(platform).servers();
            servers.len() == 2
                && servers
                    .iter()
                    .all(|server| server.state == ServerState::Ready && server.documents == 1)
        });
        let mut roots: Vec<PathBuf> = (servers(&platform).servers().into_iter())
            .map(|server| server.root)
            .collect();
        roots.sort();
        assert_eq!(roots, [project.root(), inner.clone()], "opened {files:?}");
    }
}

#[test]
fn a_server_request_that_cannot_be_answered_ends_the_connection() {
    let project = Project::new();
    let trigger = project.directory.path().join("ask");
    let trigger_flag = trigger.display().to_string();
    let mut platform = project.platform(&["--jam", &trigger_flag]);
    let id = open_ready(&mut platform, &project);
    let replies = Replies::default();
    request(&platform, id, "fake/held", "held", &replies).unwrap();

    // The fake no longer reads, so large edits fill the queue to it, and answers a second
    // one.
    let large = "x".repeat(256 * 1024);
    let warning = "is not reading its input";
    for edit_number in 0.. {
        assert!(edit_number < 500, "the queue never filled");
        edit(&mut platform, id, &format!("{edit_number}{large}"));
        if output(&platform).contains(warning) {
            break;
        }
    }
    fs::write(&trigger, "").unwrap();
    settle(&mut platform, "the connection ended", |platform| {
        servers(platform).servers()[0].restarts == 1
    });
    let news = "stopped unexpectedly: sent a `workspace/configuration` request whose answer \
                did not fit in the full queue to it and was stopped. It starts again.";
    let message = format!("fake for {} {news}", project.root().display());
    assert!(
        output(&platform).contains(&message),
        "{}",
        output(&platform)
    );
    assert_eq!(
        *replies.borrow(),
        [(
            "held".to_owned(),
            Err(RequestError::Stopped(format!("fake {news}")))
        )]
    );
}

#[test]
fn a_server_without_change_support_is_told_only_about_opening_and_closing() {
    let project = Project::new();
    let mut platform = project.platform(&["--open-close-only"]);
    let id = open_ready(&mut platform, &project);
    settle_log(&mut platform, &project, "didOpen", |log| {
        log.iter()
            .any(|message| message["method"] == "textDocument/didOpen")
    });
    let replies = Replies::default();
    request(&platform, id, "fake/echo", "opened text", &replies).unwrap();
    settle(&mut platform, "the echo", |_| replies.borrow().len() == 1);
    assert!(replies.borrow()[0].1.is_ok());

    edit(&mut platform, id, "edited");
    assert_eq!(
        request(&platform, id, "fake/echo", "edited text", &replies),
        Err(RequestError::Outdated),
        "the server only knows the text the document was opened with"
    );
    assert_eq!(servers(&platform).servers()[0].documents, 1);
    // Back to the saved text, so the document may close.
    edit(&mut platform, id, "one");
    platform.close_document(id);
    settle_log(&mut platform, &project, "didClose", |log| {
        log.iter()
            .any(|message| message["method"] == "textDocument/didClose")
    });
    assert!(project.received_of("textDocument/didChange").is_empty());
}

#[test]
fn a_server_that_closes_its_input_is_stopped_and_ends_its_requests_once() {
    let project = Project::new();
    let pid_file = project.directory.path().join("server.pid");
    let pid_flag = pid_file.display().to_string();
    let mut platform = project.platform(&["--close-input-on-held", "--pid-file", &pid_flag]);
    let id = open_ready(&mut platform, &project);
    let process = PathBuf::from(format!("/proc/{}", fs::read_to_string(&pid_file).unwrap()));
    let replies = Replies::default();
    request(&platform, id, "fake/held", "held", &replies).unwrap();
    // The server keeps running with its output open after closing its input.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read(process.join("cmdline"))
        .is_ok_and(|line| String::from_utf8_lossy(&line).contains("--input-closed"))
    {
        assert!(Instant::now() < deadline, "the input never closed");
        std::thread::sleep(Duration::from_millis(10));
    }

    edit(&mut platform, id, "written to a closed input");
    settle(&mut platform, "the connection ended", |platform| {
        servers(platform).servers()[0].restarts == 1
    });
    let news = "stopped unexpectedly: closed its input (Broken pipe (os error 32)) and was \
                stopped. It starts again.";
    let message = format!("fake for {} {news}", project.root().display());
    assert!(
        output(&platform).contains(&message),
        "{}",
        output(&platform)
    );
    assert!(!output(&platform).contains("is not reading its input"));
    assert!(!process.exists(), "the server was killed and reaped");
    platform.wait(Duration::from_millis(100));
    platform.pump();
    assert_eq!(
        *replies.borrow(),
        [(
            "held".to_owned(),
            Err(RequestError::Stopped(format!("fake {news}")))
        )],
        "the waiting request ended exactly once"
    );
}

/// The diagnostics of a document, one line each: severity, range, message
/// and source.
fn shown(platform: &Platform, id: DocumentId) -> Vec<String> {
    (session(platform, id).unwrap().diagnostics().iter())
        .map(|diagnostic| {
            format!(
                "{} {}-{} {} ({})",
                diagnostic.severity.label(),
                diagnostic.start,
                diagnostic.end,
                diagnostic.message,
                diagnostic.source
            )
        })
        .collect()
}

/// Has the fake publish `params` as diagnostics, and waits until the
/// publication has been handled.
fn publish(platform: &mut Platform, id: DocumentId, params: Value) {
    let replies = Replies::default();
    let answered = Rc::clone(&replies);
    servers(platform)
        .request(
            platform.shell(),
            id,
            "fake/publish",
            |_| params,
            move |result, _| answered.borrow_mut().push((String::new(), result)),
        )
        .unwrap();
    settle(platform, "the publication", |_| {
        !replies.borrow().is_empty()
    });
}

#[test]
fn diagnostics_follow_the_text_and_count_utf16_columns() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "one bad\nmeh 🚀 bad").unwrap();
    let mut platform = project.platform(&["--diagnose"]);
    let id = open_ready(&mut platform, &project);
    settle(&mut platform, "diagnostics", |platform| {
        !shown(platform, id).is_empty()
    });
    assert_eq!(
        shown(&platform, id),
        [
            "error 1:5-1:8 `bad` found (fake-check)",
            "warning 2:1-2:4 `meh` found (fake-check)",
            // The rocket is two UTF-16 units but one character.
            "error 2:7-2:10 `bad` found (fake-check)",
        ]
    );
    let before = session(&platform, id).unwrap().diagnostics();
    edit(&mut platform, id, "all fine");
    settle(
        &mut platform,
        "the diagnostics of the new text",
        |platform| shown(platform, id).is_empty(),
    );
    assert!(!Rc::ptr_eq(
        &before,
        &session(&platform, id).unwrap().diagnostics()
    ));
}

#[test]
fn stale_or_foreign_diagnostics_are_dropped() {
    let project = Project::new();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    edit(&mut platform, id, "two");
    let uri = project.uri("main.fake");
    let diagnostic = |message: &str| {
        json!({
            "range": { "start": { "line": 0, "character": 1 }, "end": { "line": 0, "character": 2 } },
            "message": message,
        })
    };
    let params = |version: Value, message: &str| json!({ "uri": uri, "version": version, "diagnostics": [diagnostic(message)] });
    publish(&mut platform, id, params(json!(2), "current"));
    assert_eq!(shown(&platform, id), ["error 1:2-1:3 current (fake)"]);
    // Older than the shown ones, and newer than the text that was sent.
    publish(&mut platform, id, params(json!(1), "older"));
    publish(&mut platform, id, params(json!(3), "unsent"));
    // For a document the server was not sent.
    let foreign = json!({
        "uri": project.uri("notes.txt"),
        "version": 2,
        "diagnostics": [diagnostic("foreign")],
    });
    publish(&mut platform, id, foreign);
    assert_eq!(shown(&platform, id), ["error 1:2-1:3 current (fake)"]);
    // Without a version, diagnostics describe the current text.
    publish(&mut platform, id, params(Value::Null, "unversioned"));
    assert_eq!(shown(&platform, id), ["error 1:2-1:3 unversioned (fake)"]);

    let many = json!({
        "uri": uri,
        "version": 2,
        "diagnostics": vec![diagnostic("many"); MAX_DIAGNOSTICS + 5],
    });
    publish(&mut platform, id, many);
    assert_eq!(shown(&platform, id).len(), MAX_DIAGNOSTICS);

    // A restarted server's earlier diagnostics go with its process.
    execute(&mut platform, COMMAND_RESTART);
    assert!(shown(&platform, id).is_empty());
    settle(&mut platform, "the new process is ready", |platform| {
        state(platform) == Some(ServerState::Ready)
    });
    publish(&mut platform, id, params(json!(2), "after restart"));
    assert_eq!(shown(&platform, id), ["error 1:2-1:3 after restart (fake)"]);

    // Saved under a new name, the document drops the diagnostics of its old
    // name and ignores new ones for it.
    platform
        .execute(
            &CommandId::new(retrowork_editor::COMMAND_SAVE_AS).unwrap(),
            Some(&json!({ "path": project.file("moved.fake") })),
        )
        .unwrap();
    settle(&mut platform, "the move", |platform| {
        session(platform, id).unwrap().path() == project.file("moved.fake")
    });
    settle_log(&mut platform, &project, "the reopening", |log| {
        log.iter()
            .any(|message| message["params"]["textDocument"]["uri"] == project.uri("moved.fake"))
    });
    assert!(shown(&platform, id).is_empty());
    publish(&mut platform, id, params(json!(5), "old name"));
    assert!(shown(&platform, id).is_empty());
}

/// A second project folder beside the first, with `lib.fake`.
fn other_project(project: &Project) -> PathBuf {
    let other = project.directory.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("project.fake"), "").unwrap();
    fs::write(other.join("lib.fake"), "first\nsecond\n  third").unwrap();
    other
}

/// Writes the fake's answers to navigation requests and returns its flags.
fn answering(project: &Project, answers: &Value) -> Vec<String> {
    let path = project.directory.path().join("answers.json");
    fs::write(&path, answers.to_string()).unwrap();
    vec!["--answers".into(), path.display().to_string()]
}

fn uri_of(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn range(line: u32, character: u32) -> Value {
    json!({
        "start": { "line": line, "character": character },
        "end": { "line": line, "character": character + 1 },
    })
}

/// Where a document was last asked to move its cursor.
fn revealed(platform: &Platform, id: DocumentId) -> Option<TextPoint> {
    match platform.document_content(id) {
        Some(ViewContent::Source(source)) => source.reveal.map(|reveal| reveal.point),
        other => panic!("not a source: {other:?}"),
    }
}

/// The rows of the References view.
fn locations(platform: &Platform) -> TreeModel {
    match platform.view_content(&ViewId::literal(VIEW_LOCATIONS)) {
        Some(ViewContent::Tree(tree)) => tree,
        other => panic!("not a tree: {other:?}"),
    }
}

/// What the References view says above its rows.
fn summary(platform: &Platform) -> String {
    let bar = locations(platform).bar.unwrap_or_default();
    bar.summary.unwrap_or_default()
}

/// The lines that the References view lists, each after the rows above it.
fn found(platform: &Platform) -> Vec<String> {
    let mut above = Vec::new();
    let mut lines = Vec::new();
    for (depth, row) in locations(platform).into_visible() {
        above.truncate(depth);
        if row.code.is_some() {
            lines.push(format!("{}:{}", above.join(": "), row.display_label()));
        }
        above.push(row.display_label());
    }
    lines
}

fn select_location(platform: &mut Platform, row: &str) {
    let view = ViewTarget::View(ViewId::literal(VIEW_LOCATIONS));
    let selected = platform.view_event(&view, ViewEvent::TreeSelect(row.into()));
    selected.unwrap();
    platform.flush_requests().unwrap();
}

fn platform_with_flags(project: &Project, flags: &[String]) -> Platform {
    let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
    project.platform(&flags)
}

/// What happens in the list of symbols.
fn symbol_event(platform: &mut Platform, event: ViewEvent) {
    platform
        .view_event(&ViewTarget::View(ViewId::literal(VIEW_SYMBOLS)), event)
        .unwrap();
}

fn symbol_list(platform: &Platform) -> ChooserModel {
    match platform.view_content(&ViewId::literal(VIEW_SYMBOLS)) {
        Some(ViewContent::Chooser(list)) => list,
        other => panic!("not a list: {other:?}"),
    }
}

#[test]
fn declaration_type_and_implementation_reuse_navigation_jumps() {
    let project = Project::new();
    let uri = project.uri("main.fake");
    let answers = json!({
        "textDocument/declaration": { "uri": uri, "range": range(0, 1) },
        "textDocument/typeDefinition": [{
            "targetUri": uri, "targetRange": range(0, 0), "targetSelectionRange": range(0, 2)
        }],
        "textDocument/implementation": [
            { "uri": uri, "range": range(0, 0) },
            { "uri": uri, "range": range(1, 1) }
        ],
    });
    fs::write(project.file("main.fake"), "one\ntwo\n").unwrap();
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let id = open_ready(&mut platform, &project);
    for (command, method, point) in [
        (
            COMMAND_DECLARATION,
            "textDocument/declaration",
            TextPoint::new(1, 2),
        ),
        (
            COMMAND_TYPE_DEFINITION,
            "textDocument/typeDefinition",
            TextPoint::new(1, 3),
        ),
    ] {
        platform
            .execute(&CommandId::literal(command), None)
            .unwrap();
        settle(&mut platform, method, |platform| {
            revealed(platform, id) == Some(point)
        });
        assert_eq!(
            project.received_of(method)[0]["params"]["textDocument"]["uri"],
            uri
        );
    }
    platform
        .execute(&CommandId::literal(COMMAND_IMPLEMENTATIONS), None)
        .unwrap();
    settle(
        &mut platform,
        "both implementations are listed",
        |platform| found(platform) == ["main.fake:1: one", "main.fake:2: two"],
    );
    assert_eq!(project.received_of("textDocument/implementation").len(), 1);
    assert_eq!(summary(&platform), "2 implementations of `one`");
    select_location(&mut platform, "main.fake:2");
    assert_eq!(revealed(&platform, id), Some(TextPoint::new(2, 2)));
}

fn call_item(project: &Project, name: &str, character: u32) -> Value {
    json!({
        "name": name, "kind": 12, "uri": project.uri("main.fake"),
        "range": range(0, 0), "selectionRange": range(0, character),
        "data": {"opaque": name},
    })
}

#[test]
fn call_hierarchy_discards_an_interrupted_chain_and_retries_both_directions() {
    let project = Project::new();
    let relay = project.file("relay.fake");
    fs::write(&relay, "relay").unwrap();
    let item = |name, character| call_item(&project, name, character);
    let prepared = item("one", 0);
    let answers = json!({
        "textDocument/prepareCallHierarchy": [prepared],
        "callHierarchy/incomingCalls": [{ "from": item("caller", 1), "fromRanges": [range(0, 0)] }],
        "callHierarchy/outgoingCalls": [{ "to": item("callee", 2), "fromRanges": [range(0, 0)] }],
    });
    let mut flags = answering(&project, &answers);
    flags.push("--defer-answers".into());
    let mut platform = platform_with_flags(&project, &flags);
    let origin = open_ready(&mut platform, &project);
    open(&mut platform, &relay);
    settle(&mut platform, "the relay loads", |platform| {
        platform
            .shell()
            .active_document()
            .and_then(|doc| doc.provider.session())
            .is_some_and(|session| session.path() == relay)
    });
    let relay = platform.shell().active_document().unwrap().id;
    platform.activate_document(origin);
    let command = CommandId::literal(COMMAND_CALL_HIERARCHY);
    let incoming = "callHierarchy/incomingCalls";
    let outgoing = "callHierarchy/outgoingCalls";
    let prepare = "textDocument/prepareCallHierarchy";
    let wait_for = |platform: &mut Platform, method, count| {
        settle_log(platform, &project, method, |log| {
            log.iter().filter(|item| item["method"] == method).count() >= count
        });
    };
    platform.execute(&command, None).unwrap();
    wait_for(&mut platform, prepare, 1);
    edit(&mut platform, relay, "release prepare");
    wait_for(&mut platform, incoming, 1);
    edit(&mut platform, origin, "changed");
    settle(
        &mut platform,
        "the interrupted hierarchy is rejected",
        |platform| {
            platform
                .shell()
                .status()
                .contains("document changed before")
        },
    );
    assert!(project.received_of(outgoing).is_empty());
    assert!(locations(&platform).roots.is_empty());

    platform.execute(&command, None).unwrap();
    wait_for(&mut platform, prepare, 2);
    edit(&mut platform, relay, "release retry prepare");
    wait_for(&mut platform, incoming, 2);
    edit(&mut platform, relay, "release incoming");
    wait_for(&mut platform, outgoing, 1);
    assert!(locations(&platform).roots.is_empty());
    edit(&mut platform, relay, "release outgoing");
    settle(&mut platform, "both directions are listed", |platform| {
        !locations(platform).roots.is_empty()
    });
    for request in [
        &project.received_of(incoming)[1],
        &project.received_of(outgoing)[0],
    ] {
        assert_eq!(request["params"]["item"], prepared);
    }
    assert_eq!(
        found(&platform),
        [
            "Called from: main.fake:1: changed",
            "Calls to: main.fake:1: changed",
        ]
    );
    let rows = locations(&platform).into_visible();
    assert_eq!(rows[2].1.detail.as_deref(), Some("in caller"));
    select_location(&mut platform, "Calls to/main.fake:1");
    assert_eq!(revealed(&platform, origin), Some(TextPoint::new(1, 3)));
}

/// A review that shows any file and notes what it is asked for.
#[derive(Clone, Default)]
struct FakeReview(Rc<RefCell<Vec<ReviewEvent>>>);

impl Module for FakeReview {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.review", "Review", Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let kind = DocumentKind::literal("test.review");
        cx.document_factory(kind, Rc::new(self.clone()))
    }
}

impl DocumentFactory for FakeReview {
    fn open(
        &self,
        _: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        Ok(OpenedDocument {
            title: "Review".into(),
            provider: Rc::new(self.clone()),
        })
    }
}

impl ViewProvider for FakeReview {
    fn is_review(&self) -> bool {
        true
    }

    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Review(Rc::default())
    }

    fn handle(&self, event: ViewEvent, _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::Native(event) = event {
            self.0
                .borrow_mut()
                .extend(event.get::<ReviewEvent>().cloned());
        }
        Ok(())
    }
}

#[test]
fn a_review_shows_who_uses_what_is_at_the_caret() {
    let project = Project::new();
    let main = project.file("main.fake");
    fs::write(&main, "struct One {\n    two: u8,\n    fn three() {}\n}\n").unwrap();
    let lines = |start: u32, end: u32| {
        json!({
            "start": { "line": start, "character": 0 },
            "end": { "line": end, "character": 1 },
        })
    };
    let symbols = json!([{
        "name": "One", "kind": 23, "range": lines(0, 3), "selectionRange": range(0, 7),
        "children": [
            { "name": "two", "kind": 8, "range": lines(1, 1), "selectionRange": range(1, 4) },
            { "name": "three", "kind": 6, "range": lines(2, 2), "selectionRange": range(2, 7) },
        ],
    }]);
    let mut three = call_item(&project, "three", 7);
    three["selectionRange"] = range(2, 7);
    let mut caller = call_item(&project, "caller", 3);
    caller["uri"] = project.uri("other.fake").into();
    caller["selectionRange"] = range(5, 3);
    let calls = json!({
        "textDocument/documentSymbol": symbols,
        "textDocument/prepareCallHierarchy": [three],
        "callHierarchy/incomingCalls": [
            { "from": caller, "fromRanges": [range(6, 4), range(8, 4)] },
        ],
    });
    let review = FakeReview::default();
    let flags = answering(&project, &calls);
    let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(project.adapter(FAKE, &flags, Duration::from_secs(20)))
        .module(review.clone())
        .build();
    let document = open_ready(&mut platform, &project);
    let command = CommandId::literal(COMMAND_REVIEW_USES);
    let refusal = platform.execute(&command, None).unwrap_err();
    assert!(refusal.to_string().contains("Open a review"));

    let shell = platform.shell_mut();
    shell.open_document(DocumentKind::literal("test.review"), "review");
    platform.flush_requests().unwrap();
    let front = platform.shell().front_document().unwrap().id;
    let source = DocumentKind::literal(DOCUMENT_SOURCE);
    (platform.shell_mut()).hold_document(front, source, main.clone());
    platform.flush_requests().unwrap();
    platform.focus_held_document(front, Some(document));
    let session = session(&platform, document).unwrap();
    let mut ask = |line| {
        session.set_cursor(TextPoint::new(line, 5));
        platform.shell_mut().set_status("");
        platform.execute(&command, None).unwrap();
        settle(&mut platform, "the uses", |platform| {
            !review.0.borrow().is_empty() || platform.shell().status().starts_with("Nothing ")
        });
        match review.0.borrow_mut().pop() {
            Some(ReviewEvent::ShowUses(uses)) => Ok(uses),
            Some(other) => panic!("another event: {other:?}"),
            None => Err(platform.shell().status().to_owned()),
        }
    };
    let place = |file: &str, line| FileLine {
        file: project.file(file),
        line,
    };

    // The calls of the function around the caret, with the caller of each.
    let call = |line| ReviewUse {
        place: place("other.fake", line),
        within: Some(5),
    };
    let expected = ReviewUses {
        name: "three".into(),
        asked: place("main.fake", 2),
        definition: place("main.fake", 2),
        uses: vec![call(6), call(8)],
    };
    assert_eq!(ask(3), Ok(expected));

    // Calls can also go through what declares the function, and what implements
    // it has to follow its changes.
    let mut answers = calls.clone();
    let at = |file: &str, line| json!({ "uri": project.uri(file), "range": range(line, 7) });
    answers["textDocument/declaration"] = at("trait.fake", 1);
    answering(&project, &answers);
    let direct_and_declared = vec![call(6), call(8), call(6), call(8)];
    assert_eq!(ask(3).unwrap().uses, direct_and_declared);
    let asked = project.received_of("textDocument/prepareCallHierarchy");
    let asked = &asked.last().unwrap()["params"];
    assert_eq!(asked["textDocument"]["uri"], project.uri("trait.fake"));
    assert_eq!(asked["position"], json!({ "line": 1, "character": 7 }));

    answers["textDocument/declaration"] = at("main.fake", 2);
    answers["textDocument/implementation"] = json!([at("main.fake", 2), at("other.fake", 1)]);
    answering(&project, &answers);
    let implementation = ReviewUse {
        place: place("other.fake", 1),
        within: None,
    };
    assert_eq!(ask(3).unwrap().uses, [implementation, call(6), call(8)]);

    // What another project declares may be called where nobody can look.
    answers["textDocument/declaration"] =
        json!({ "uri": "file:///elsewhere/trait.fake", "range": range(1, 7) });
    answers["callHierarchy/incomingCalls"] = json!([]);
    answering(&project, &answers);
    let hint = "Nothing calls `three` directly. It implements a function from outside this project";
    assert_eq!(ask(3), Err(hint.to_owned()));

    // Nothing calls a field, but the server knows where it is mentioned.
    answering(
        &project,
        &json!({
            "textDocument/documentSymbol": symbols,
            "textDocument/prepareCallHierarchy": null,
            "textDocument/references": [
                { "uri": project.uri("other.fake"), "range": range(7, 0) },
            ],
        }),
    );
    let expected = ReviewUses {
        name: "two".into(),
        asked: place("main.fake", 1),
        definition: place("main.fake", 1),
        uses: vec![ReviewUse {
            place: place("other.fake", 7),
            within: None,
        }],
    };
    assert_eq!(ask(2), Ok(expected));
    let asked = &project.received_of("textDocument/references")[0]["params"];
    assert_eq!(asked["position"], json!({ "line": 1, "character": 4 }));
    assert_eq!(asked["context"]["includeDeclaration"], false);

    // The review stays as it is when there is nothing to show.
    answering(&project, &json!({ "textDocument/documentSymbol": symbols }));
    assert_eq!(ask(1), Err("Nothing uses `One`".to_owned()));
}

#[test]
fn call_hierarchy_refuses_an_empty_direction_during_indexing_and_retries_when_ready() {
    for incoming_empty in [true, false] {
        let project = Project::new();
        let incoming =
            json!([{ "from": call_item(&project, "caller", 1), "fromRanges": [range(0, 0)] }]);
        let outgoing =
            json!([{ "to": call_item(&project, "callee", 2), "fromRanges": [range(0, 0)] }]);
        let answers = json!({
            "textDocument/prepareCallHierarchy": [call_item(&project, "one", 0)],
            "callHierarchy/incomingCalls": if incoming_empty { json!([]) } else { incoming },
            "callHierarchy/outgoingCalls": if incoming_empty { outgoing } else { json!([]) },
        });
        let mut flags = answering(&project, &answers);
        flags.extend(["--progress-until".into(), "loaded".into()]);
        let mut platform = platform_with_flags(&project, &flags);
        let id = open_ready(&mut platform, &project);
        let status_is = |platform: &Platform, expected| {
            platform
                .contributions()
                .status_items(platform.shell())
                .any(|status| status == expected)
        };
        settle(&mut platform, "the fake is indexing", |platform| {
            status_is(platform, "project: Indexing 42%")
        });

        execute(&mut platform, COMMAND_CALL_HIERARCHY);
        let warning = format!(
            "Show Call Hierarchy: {}",
            RequestError::Loading("fake".into())
        );
        settle(
            &mut platform,
            "the incomplete hierarchy warning",
            |platform| platform.shell().status() == warning,
        );
        assert!(output(&platform).contains(&warning));
        assert!(locations(&platform).roots.is_empty());
        let outgoing_sent = usize::from(!incoming_empty);
        assert_eq!(
            project.received_of("callHierarchy/outgoingCalls").len(),
            outgoing_sent
        );

        fs::write(project.file("loaded"), "").unwrap();
        // Wake the server so it ends progress before the retry is queued.
        edit(&mut platform, id, "two");
        settle(
            &mut platform,
            "the fake has finished indexing",
            |platform| status_is(platform, "project: Analysis ready"),
        );
        execute(&mut platform, COMMAND_CALL_HIERARCHY);
        settle(
            &mut platform,
            "the available direction is listed",
            |platform| !locations(platform).roots.is_empty(),
        );
        let expected = if incoming_empty {
            "Calls to: main.fake:1: two"
        } else {
            "Called from: main.fake:1: two"
        };
        assert_eq!(found(&platform), [expected]);
        assert_eq!(
            project.received_of("callHierarchy/outgoingCalls").len(),
            outgoing_sent + 1
        );
    }
}

#[test]
fn call_hierarchy_does_not_treat_a_full_direction_as_an_empty_reply() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "call\n".repeat(MAX_RESULTS)).unwrap();
    let incoming: Vec<_> = (0..MAX_RESULTS as u32)
        .map(|line| json!({ "from": call_item(&project, "caller", 1), "fromRanges": [range(line, 0)] }))
        .collect();
    let answers = json!({
        "textDocument/prepareCallHierarchy": [call_item(&project, "one", 0), call_item(&project, "two", 1)],
        "callHierarchy/incomingCalls": incoming,
        "callHierarchy/outgoingCalls": [{ "to": call_item(&project, "callee", 2), "fromRanges": [range(0, 0)] }],
    });
    let mut flags = answering(&project, &answers);
    flags.extend(["--progress-until".into(), "loaded".into()]);
    let mut platform = platform_with_flags(&project, &flags);
    open_ready(&mut platform, &project);
    settle(&mut platform, "the fake is indexing", |platform| {
        platform
            .contributions()
            .status_items(platform.shell())
            .any(|status| status == "project: Indexing 42%")
    });

    execute(&mut platform, COMMAND_CALL_HIERARCHY);
    settle(
        &mut platform,
        "the bounded hierarchy or an incomplete warning",
        |platform| {
            let status = platform.shell().status();
            !locations(platform).roots.is_empty() || status.contains("results may be incomplete")
        },
    );
    let found = found(&platform);
    let status = platform.shell().status();
    assert_eq!(found.len(), MAX_RESULTS / 2 + 1, "{status}");
    let last = format!("Called from: main.fake:{}: call", MAX_RESULTS / 2);
    assert_eq!(
        found[MAX_RESULTS / 2 - 1..],
        [last, "Calls to: main.fake:1: call".to_owned()]
    );
    assert_eq!(project.received_of("callHierarchy/incomingCalls").len(), 2);
    assert_eq!(project.received_of("callHierarchy/outgoingCalls").len(), 2);
}

#[test]
fn a_symbol_is_found_by_the_newest_text_and_opens_from_the_list() {
    let project = Project::new();
    let relay = project.file("relay.fake");
    fs::write(&relay, "relay").unwrap();
    let main = project.uri("main.fake");
    let answers = json!({"workspace/symbol": [
        { "name": "unresolved", "kind": 12, "location": { "uri": main } },
        { "name": "my_symbol", "kind": 23, "location": { "uri": main, "range": range(0, 1) } },
        {
            "name": "symbol", "kind": 12, "containerName": "shapes",
            "location": { "uri": main, "range": range(0, 2) }
        },
        { "name": "symbol", "kind": 12, "location": { "uri": main, "range": range(0, 2) } },
    ]});
    let mut flags = answering(&project, &answers);
    flags.push("--defer-answers".into());
    let mut platform = platform_with_flags(&project, &flags);
    let id = open_ready(&mut platform, &project);
    execute(&mut platform, COMMAND_WORKSPACE_SYMBOLS);
    let dialog = |platform: &Platform| {
        (platform.shell().active_view(ViewLocation::Dialog)).map(|view| view.to_string())
    };
    assert_eq!(dialog(&platform).as_deref(), Some(VIEW_SYMBOLS));
    for text in ["sym", "symbol"] {
        symbol_event(&mut platform, ViewEvent::FilterChanged(text.into()));
    }
    assert!(symbol_list(&platform).busy);
    settle_log(&mut platform, &project, "both workspace requests", |log| {
        log.iter()
            .filter(|item| item["method"] == "workspace/symbol")
            .count()
            == 2
    });
    let requests = project.received_of("workspace/symbol");
    assert_eq!(requests[0]["params"], json!({"query": "sym"}));
    assert_eq!(requests[1]["params"], json!({"query": "symbol"}));
    assert_eq!(
        project.received_of("$/cancelRequest")[0]["params"]["id"],
        requests[0]["id"]
    );
    // Opening a second source flushes both fake replies, including the cancelled one.
    open(&mut platform, &relay);
    settle(&mut platform, "the newest text is answered", |platform| {
        !symbol_list(platform).busy
    });
    let list = symbol_list(&platform);
    assert_eq!(list.summary, "2 symbols matching `symbol`");
    let rows: Vec<_> = (list.rows.iter())
        .map(|row| (&*row.label, &*row.note, &*row.detail, row.letters.len()))
        .collect();
    assert_eq!(
        rows,
        [
            ("symbol", "shapes", "main.fake:1", 6),
            ("my_symbol", "", "main.fake:1", 6)
        ]
    );
    symbol_event(&mut platform, ViewEvent::RowActivate(0));
    assert_eq!(dialog(&platform), None);
    settle(&mut platform, "the symbol is shown", |platform| {
        revealed(platform, id) == Some(TextPoint::new(1, 3))
    });
    assert_eq!(platform.shell().active_document().unwrap().id, id);

    // Without a name nothing is asked.
    execute(&mut platform, COMMAND_WORKSPACE_SYMBOLS);
    symbol_event(&mut platform, ViewEvent::FilterChanged(" ".into()));
    assert!(symbol_list(&platform).rows.is_empty());
    assert_eq!(project.received_of("workspace/symbol").len(), 2);
}

/// A caller whose source starts closed and whose name is on the second line.
fn closed_caller(project: &Project) -> Value {
    fs::write(project.file("lib.fake"), "first\nsecond\n").unwrap();
    let mut caller = call_item(project, "symbol", 0);
    caller["uri"] = json!(project.uri("lib.fake"));
    caller["range"] = range(1, 0);
    caller["selectionRange"] = range(1, 2);
    caller
}

#[test]
fn a_retained_caller_can_open_after_a_single_definition_jump() {
    let project = Project::new();
    let answers = json!({
        "textDocument/prepareCallHierarchy": [call_item(&project, "one", 0)],
        "callHierarchy/incomingCalls": [{ "from": closed_caller(&project), "fromRanges": [range(1, 2)] }],
        "callHierarchy/outgoingCalls": [],
        "textDocument/definition": { "uri": project.uri("main.fake"), "range": range(0, 1) }
    });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let origin = open_ready(&mut platform, &project);
    execute(&mut platform, COMMAND_CALL_HIERARCHY);
    let caller = ["Called from: lib.fake:2: second"];
    settle(&mut platform, "the caller is listed", |platform| {
        found(platform) == caller
    });

    execute(&mut platform, COMMAND_DEFINITION);
    settle(&mut platform, "the definition opens directly", |platform| {
        revealed(platform, origin) == Some(TextPoint::new(1, 2))
    });
    assert_eq!(found(&platform), caller);
    assert_eq!(platform.shell().documents().len(), 1);

    select_location(&mut platform, "Called from/lib.fake:2");
    let target = platform.shell().active_document().unwrap();
    assert_eq!(target.resource, project.file("lib.fake").to_str().unwrap());
    let target = target.id;
    settle(
        &mut platform,
        "the retained caller moves the cursor",
        |platform| revealed(platform, target) == Some(TextPoint::new(2, 3)),
    );
}

#[test]
fn menu_and_palette_commands_follow_static_capabilities_including_false_and_options() {
    let project = Project::new();
    let capabilities = json!({
        "definitionProvider": true,
        "declarationProvider": {},
        "typeDefinitionProvider": false,
        "workspaceSymbolProvider": {},
        "referencesProvider": false,
        "completionProvider": {},
        "hoverProvider": false,
        "renameProvider": {"prepareProvider": false},
    })
    .to_string();
    let mut platform = project.platform(&["--capabilities", &capabilities]);
    open_ready(&mut platform, &project);
    let palette = platform.palette_commands();
    for (menu, command, method, enabled) in [
        ("go", COMMAND_DEFINITION, "textDocument/definition", true),
        ("go", COMMAND_DECLARATION, "textDocument/declaration", true),
        (
            "go",
            COMMAND_TYPE_DEFINITION,
            "textDocument/typeDefinition",
            false,
        ),
        (
            "go",
            COMMAND_IMPLEMENTATIONS,
            "textDocument/implementation",
            false,
        ),
        (
            "go",
            COMMAND_CALL_HIERARCHY,
            "textDocument/prepareCallHierarchy",
            false,
        ),
        ("go", COMMAND_WORKSPACE_SYMBOLS, "workspace/symbol", true),
        ("go", COMMAND_REFERENCES, "textDocument/references", false),
        ("go", COMMAND_SYMBOLS, "textDocument/documentSymbol", false),
        ("code", COMMAND_COMPLETE, "textDocument/completion", true),
        ("code", COMMAND_RENAME, "textDocument/rename", true),
        (
            "code",
            COMMAND_CODE_ACTIONS,
            "textDocument/codeAction",
            false,
        ),
    ] {
        let id = CommandId::literal(command);
        let reason = (!enabled).then(|| format!("fake does not advertise support for {method}"));
        let item = platform
            .contributions()
            .menu_items(&MenuId::literal(menu))
            .into_iter()
            .find(|item| item.command == id)
            .unwrap();
        assert_eq!(
            platform.command_disabled_reason(&item.command, item.args.as_ref()),
            reason
        );
        let entry = palette.iter().find(|entry| entry.command == id).unwrap();
        assert_eq!(entry.disabled, reason);
        if !enabled {
            assert!(platform.execute(&id, None).is_err());
            assert!(project.received_of(method).is_empty());
        }
    }
}

#[test]
fn go_to_definition_opens_the_place_in_another_project() {
    let project = Project::new();
    let other = other_project(&project);
    let lib = other.join("lib.fake");
    fs::write(project.file("main.fake"), "use 🚀 lib::greet;").unwrap();
    let answers = json!({
        "textDocument/definition": [{
            "targetUri": uri_of(&lib),
            "targetRange": range(0, 0),
            "targetSelectionRange": range(2, 2),
        }],
    });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let id = open_ready(&mut platform, &project);
    let definition = CommandId::new(COMMAND_DEFINITION).unwrap();
    session(&platform, id)
        .unwrap()
        .set_cursor(TextPoint::new(1, 14));
    platform.execute(&definition, None).unwrap();
    assert_eq!(
        platform.shell().status(),
        "Go to Definition: asking about `greet`…"
    );
    settle(&mut platform, "the definition opens", |platform| {
        platform.shell().documents().len() == 2
    });
    let request = &project.received_of("textDocument/definition")[0];
    assert_eq!(
        request["params"],
        json!({
            "textDocument": { "uri": project.uri("main.fake") },
            // The rocket counts twice.
            "position": { "line": 0, "character": 14 },
        })
    );
    let target = platform.shell().active_document().unwrap().id;
    assert_ne!(target, id);
    assert_eq!(
        platform.shell().document(target).unwrap().resource,
        lib.display().to_string()
    );
    // The file was closed; its cursor moves once its text has loaded.
    settle(&mut platform, "the definition is revealed", |platform| {
        revealed(platform, target) == Some(TextPoint::new(3, 3))
    });
    settle(
        &mut platform,
        "the other project's server serves it",
        |platform| session(platform, target).is_some() && servers(platform).servers().len() == 2,
    );
    assert_eq!(servers(&platform).servers()[1].root, other);

    // An explicit position asks about the pointer while leaving the cursor alone.
    // Duplicate places still name a single definition.
    let local = json!({ "uri": project.uri("main.fake"), "range": range(0, 1) });
    let answers = json!({
        "textDocument/definition": [local, local],
    });
    answering(&project, &answers);
    open(&mut platform, &project.file("main.fake"));
    platform
        .execute(&definition, Some(&json!({ "line": 1, "column": 8 })))
        .unwrap();
    assert_eq!(
        session(&platform, id).unwrap().cursor(),
        TextPoint::new(1, 14)
    );
    settle(&mut platform, "the origin is revealed", |platform| {
        revealed(platform, id) == Some(TextPoint::new(1, 2))
    });
    assert_eq!(
        project.received_of("textDocument/definition")[1]["params"]["position"],
        json!({ "line": 0, "character": 8 })
    );
    assert_eq!(platform.shell().documents().len(), 2);
    assert_eq!(platform.shell().active_document().unwrap().id, id);

    // Several definitions are listed; none opens nothing.
    let greet = TextPoint::new(1, 14);
    session(&platform, id).unwrap().set_cursor(greet);
    let answers = json!({
        "textDocument/definition": [
            { "uri": project.uri("main.fake"), "range": range(0, 0) },
            { "uri": uri_of(&lib), "range": range(1, 0) },
        ],
    });
    answering(&project, &answers);
    platform.execute(&definition, None).unwrap();
    settle(&mut platform, "the definitions are listed", |platform| {
        found(platform).len() == 2
    });
    assert_eq!(summary(&platform), "2 definitions of `greet` in 2 files");
    assert_eq!(platform.shell().status(), "2 definitions of `greet`");
    assert_eq!(
        platform
            .shell()
            .active_view(retrowork_platform::ViewLocation::Bottom),
        Some(&ViewId::literal(VIEW_LOCATIONS)),
    );
    select_location(&mut platform, "other/lib.fake:2");
    assert_eq!(platform.shell().active_document().unwrap().id, target);
    assert_eq!(revealed(&platform, target), Some(TextPoint::new(2, 1)));

    open(&mut platform, &project.file("main.fake"));
    answering(&project, &json!({}));
    platform.execute(&definition, None).unwrap();
    settle(&mut platform, "nothing is found", |platform| {
        platform.shell().status() == "No definitions of `greet` found"
    });
    let output = platform.shell().output().lines();
    assert!(
        !output
            .iter()
            .any(|line| line.text.contains("No definitions"))
    );
    assert!(locations(&platform).roots.is_empty());
}

#[test]
fn a_definition_in_a_shared_checkout_module_uses_the_owning_server() {
    let project = Project::new();
    let checkout = project.directory.path().join("git/checkouts/vendor/commit");
    let package = checkout.join("package/lib.fake");
    let shared = checkout.join("shared/detail.fake");
    for file in [&package, &shared] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "greet\n").unwrap();
    }
    let flags = answering(&project, &json!({}));
    let mut platform = platform_with_flags(&project, &flags);
    platform
        .shell_mut()
        .set_dependency_workspaces([(checkout, vec![project.root()])].into());
    open_ready(&mut platform, &project);
    for path in [&package, &shared] {
        answering(
            &project,
            &json!({ "textDocument/definition": { "uri": uri_of(path), "range": range(0, 0) } }),
        );
        execute(&mut platform, COMMAND_DEFINITION);
        settle(
            &mut platform,
            "the read-only definition opens on the owning server",
            |p| {
                let document = p.shell().active_document().unwrap();
                document.backing_file() == Some(path.as_path())
                    && document
                        .provider
                        .analysis_session()
                        .is_some_and(|session| session.is_read_only())
                    && servers(p).servers().iter().any(|server| {
                        server.root == project.root()
                            && server.documents == p.shell().documents().len()
                    })
            },
        );
    }
    answering(
        &project,
        &json!({
            "textDocument/hover": { "contents": "Documentation for the shared module" },
            "textDocument/references": [{ "uri": project.uri("main.fake"), "range": range(0, 0) }],
        }),
    );
    execute(&mut platform, COMMAND_DOCUMENTATION);
    settle(&mut platform, "the owning server explains it", |platform| {
        documentation(platform) == "Documentation for the shared module"
    });
    run_until(&mut platform, COMMAND_REFERENCES, "1 reference");
    for method in ["textDocument/hover", "textDocument/references"] {
        assert_eq!(
            project.received_of(method)[0]["params"]["textDocument"]["uri"],
            uri_of(&shared)
        );
    }
}

#[test]
fn references_and_symbols_are_listed_and_followed_through_edits() {
    let project = Project::new();
    let other = other_project(&project);
    let lib = other.join("lib.fake");
    fs::write(
        project.file("main.fake"),
        "fn main() {\n    let inner = greet();\n}",
    )
    .unwrap();
    let mut answers = json!({
        "textDocument/references": [
            { "uri": uri_of(&lib), "range": range(2, 2) },
            { "uri": project.uri("main.fake"), "range": range(1, 16) },
        ],
        "textDocument/documentSymbol": [{
            "name": "main",
            "kind": 12,
            "range": range(0, 0),
            "selectionRange": range(0, 3),
            "children": [{
                "name": "inner",
                "kind": 13,
                "range": range(1, 4),
                "selectionRange": range(1, 8),
            }],
        }],
    });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let id = open_ready(&mut platform, &project);
    let hint = "Find References lists the uses of the name at the caret here";
    assert_eq!(locations(&platform).empty_hint, hint);
    session(&platform, id)
        .unwrap()
        .set_cursor(TextPoint::new(2, 18));
    execute(&mut platform, COMMAND_REFERENCES);
    // The file of the search comes first. Paths start at the folder that the two
    // files share.
    let listed = [
        "project/main.fake:2: let inner = greet();",
        "other/lib.fake:3: third",
    ];
    settle(&mut platform, "the references are listed", |platform| {
        found(platform) == listed
    });
    assert_eq!(summary(&platform), "2 references to `greet` in 2 files");
    assert_eq!(
        locations(&platform).selected.as_deref(),
        Some("project/main.fake:2")
    );
    assert_eq!(
        platform
            .shell()
            .active_view(retrowork_platform::ViewLocation::Bottom),
        Some(&ViewId::literal(VIEW_LOCATIONS))
    );
    let list = FocusTarget::ViewTree(ViewId::literal(VIEW_LOCATIONS));
    assert_eq!(platform.shell_mut().take_focus_request(), Some(list));
    select_location(&mut platform, "other/lib.fake:3");
    settle(&mut platform, "the reference opens", |platform| {
        platform.shell().documents().len() == 2
    });
    let target = platform.shell().active_document().unwrap().id;
    settle(&mut platform, "the reference is revealed", |platform| {
        session(platform, target).is_some()
            && revealed(platform, target) == Some(TextPoint::new(3, 3))
    });

    // A line above moves the reference down, and it still opens.
    edit(&mut platform, target, "first\nsecond\nnew\n  third");
    assert_eq!(found(&platform)[1], "other/lib.fake:4: third");
    select_location(&mut platform, "project/main.fake:2");
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(revealed(&platform, id), Some(TextPoint::new(2, 17)));
    select_location(&mut platform, "other/lib.fake:3");
    assert_eq!(platform.shell().active_document().unwrap().id, target);

    platform.activate_document(id);
    execute(&mut platform, COMMAND_SYMBOLS);
    settle(&mut platform, "the symbols are listed", |platform| {
        summary(platform) == "2 symbols in `main.fake`"
    });
    // Symbols of one document are listed relative to its server's folder.
    assert_eq!(
        found(&platform),
        [
            "main.fake:1: fn main() {",
            "main.fake:2: let inner = greet();"
        ]
    );
    select_location(&mut platform, "main.fake:1");
    assert_eq!(revealed(&platform, id), Some(TextPoint::new(1, 4)));
    // Asking for the same place again moves the cursor back there.
    let serial = |platform: &Platform| match platform.document_content(id) {
        Some(ViewContent::Source(source)) => source.reveal.unwrap().serial,
        _ => unreachable!(),
    };
    let first = serial(&platform);
    select_location(&mut platform, "main.fake:1");
    assert!(serial(&platform) > first);

    // Flat symbol lists name their own files. This server was never sent the
    // unsaved text of `lib.fake`, which the other project's server serves, so
    // the place it names is the one in the file on disk.
    answers["textDocument/documentSymbol"] = json!([{
        "name": "third",
        "kind": 12,
        "location": { "uri": uri_of(&lib), "range": range(2, 2) },
    }]);
    answering(&project, &answers);
    execute(&mut platform, COMMAND_SYMBOLS);
    settle(&mut platform, "the flat symbols are listed", |platform| {
        summary(platform) == "1 symbol in `main.fake`"
    });
    assert_eq!(found(&platform), ["other/lib.fake:4: third"]);
}

#[test]
fn a_new_search_withdraws_the_waiting_one_and_outdated_answers_open_nothing() {
    let project = Project::new();
    let answers = json!({
        "textDocument/definition": { "uri": project.uri("main.fake"), "range": range(0, 0) },
        "textDocument/references": [{ "uri": project.uri("main.fake"), "range": range(0, 0) }],
    });
    let mut flags = answering(&project, &answers);
    flags.push("--defer-answers".into());
    let mut platform = platform_with_flags(&project, &flags);
    let id = open_ready(&mut platform, &project);
    platform
        .execute(&CommandId::new(COMMAND_DEFINITION).unwrap(), None)
        .unwrap();
    platform
        .execute(&CommandId::new(COMMAND_REFERENCES).unwrap(), None)
        .unwrap();
    settle_log(&mut platform, &project, "the withdrawal", |log| {
        log.iter()
            .any(|message| message["method"] == "$/cancelRequest")
    });
    let cancel = &project.received_of("$/cancelRequest")[0];
    assert_eq!(
        cancel["params"]["id"],
        project.received_of("textDocument/definition")[0]["id"]
    );
    // The edit makes the fake answer both; the text they describe is gone.
    edit(&mut platform, id, "changed");
    settle(&mut platform, "the outdated answer", |platform| {
        platform.shell().status().contains("changed")
    });
    assert_eq!(
        platform.shell().status(),
        "Find References: the document changed before the language server answered"
    );
    assert!(output(&platform).contains("Find References: the document changed"));
    assert!(locations(&platform).roots.is_empty());
    assert_eq!(revealed(&platform, id), None);
}

#[test]
fn searches_need_a_ready_server_and_report_invalid_answers() {
    let project = Project::new();
    let answers = json!({ "textDocument/definition": "nonsense" });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let definition = CommandId::new(COMMAND_DEFINITION).unwrap();
    assert_eq!(
        platform.command_disabled_reason(&definition, None),
        Some("Open a source file first".into())
    );
    open(&mut platform, &project.file("notes.txt"));
    assert_eq!(
        platform.command_disabled_reason(&definition, None),
        Some("no language server handles this document".into())
    );
    open_ready(&mut platform, &project);
    assert_eq!(platform.command_disabled_reason(&definition, None), None);
    platform.execute(&definition, None).unwrap();
    settle(&mut platform, "the invalid answer", |platform| {
        platform.shell().status().contains("invalid answer")
    });
    assert!(
        platform
            .shell()
            .status()
            .starts_with("Go to Definition: the server sent an invalid answer ("),
        "{}",
        platform.shell().status()
    );

    let starting = Project::new();
    let mut platform = starting.platform(&["--silent"]);
    open(&mut platform, &starting.file("main.fake"));
    assert_eq!(
        platform.command_disabled_reason(&definition, None),
        Some(RequestError::Loading("fake".into()).to_string())
    );
}

#[test]
fn a_closed_rust_file_in_another_project_opens_at_its_utf16_column_also_after_a_change() {
    let project = Project::new();
    let other = other_project(&project);
    let lib = other.join("lib.rs");
    let line = "pub const ROCKET: &str = \"🚀\"; pub fn greet() {}";
    fs::write(&lib, format!("{line}\n")).unwrap();
    let before = &line[..line.find("greet").unwrap()];
    let units = before.encode_utf16().count() as u32;
    let column = before.chars().count() + 1;
    assert_ne!(
        column,
        units as usize + 1,
        "the rocket counts twice in UTF-16"
    );
    let answers = json!({
        "textDocument/definition": { "uri": uri_of(&lib), "range": range(0, units) },
        "textDocument/references": [{ "uri": uri_of(&lib), "range": range(0, units) }],
    });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let id = open_ready(&mut platform, &project);

    platform
        .execute(&CommandId::new(COMMAND_DEFINITION).unwrap(), None)
        .unwrap();
    settle(&mut platform, "the definition opens", |platform| {
        platform.shell().documents().len() == 2
    });
    let target = platform.shell().active_document().unwrap().id;
    assert_eq!(
        platform.shell().document(target).unwrap().resource,
        lib.display().to_string()
    );
    settle(&mut platform, "the cursor is placed", |platform| {
        revealed(platform, target).is_some()
    });
    assert_eq!(revealed(&platform, target), Some(TextPoint::new(1, column)));

    // A listed result in the closed file opens at the same place.
    platform.close_document(target);
    platform.activate_document(id);
    let references = CommandId::new(COMMAND_REFERENCES).unwrap();
    platform.execute(&references, None).unwrap();
    settle(&mut platform, "the reference is listed", |platform| {
        summary(platform) == "1 reference to `one`"
    });
    let listed = |platform: &Platform, line: &str, number: usize| {
        assert_eq!(found(platform), [format!("other/lib.rs:{number}: {line}")]);
    };
    listed(&platform, line, 1);
    select_location(&mut platform, "other/lib.rs:1");
    settle(&mut platform, "the reference is revealed", |platform| {
        let active = platform.shell().active_document().unwrap();
        active.resource == lib.display().to_string()
            && revealed(platform, active.id) == Some(TextPoint::new(1, column))
    });

    // Rewritten on disk while closed, the file has the line at another place.
    let reopened = platform.shell().active_document().unwrap().id;
    platform.close_document(reopened);
    platform.activate_document(id);
    platform.execute(&references, None).unwrap();
    settle(&mut platform, "the reference is listed again", |platform| {
        platform.shell().status() == "1 reference to `one`"
    });
    fs::write(&lib, format!("// New.\n\n{line}\n")).unwrap();
    select_location(&mut platform, "other/lib.rs:1");
    settle(&mut platform, "the line is found", |platform| {
        let active = platform.shell().active_document().unwrap();
        active.resource == lib.display().to_string()
            && revealed(platform, active.id) == Some(TextPoint::new(3, column))
    });
    listed(&platform, line, 3);
}

/// A platform with Projects too, whose Problems view lists the diagnostics of
/// open documents next to the editor's.
fn platform_with_problems(project: &Project, flags: &[&str]) -> Platform {
    Platform::builder()
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(LanguageServerModule)
        .module(project.adapter(FAKE, flags, Duration::from_secs(20)))
        .build()
}

/// The messages in the Problems view.
fn problems(platform: &Platform) -> Vec<String> {
    match platform.view_content(&ViewId::literal(retrowork_projects::VIEW_PROBLEMS)) {
        Some(ViewContent::TableText(table, _)) => (table.rows.iter())
            .map(|row| row.cells[0].clone())
            .collect(),
        other => panic!("not a table: {other:?}"),
    }
}

fn diagnostic_params(project: &Project, version: i32, message: &str) -> Value {
    json!({
        "uri": project.uri("main.fake"),
        "version": version,
        "diagnostics": [{
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } },
            "message": message,
        }],
    })
}

#[test]
fn diagnostics_of_an_older_version_never_reach_the_editor_or_problems() {
    let project = Project::new();
    let mut platform = platform_with_problems(&project, &[]);
    assert!(platform.modules().iter().all(|module| module.is_active()));
    let id = open_ready(&mut platform, &project);
    edit(&mut platform, id, "two");
    settle_log(&mut platform, &project, "version 2", |log| {
        log.iter()
            .any(|message| message["params"]["textDocument"]["version"] == 2)
    });
    // Version 1 arrives after the edit to version 2 was sent.
    publish(
        &mut platform,
        id,
        diagnostic_params(&project, 1, "about version 1"),
    );
    assert!(shown(&platform, id).is_empty());
    assert!(problems(&platform).is_empty());
    publish(
        &mut platform,
        id,
        diagnostic_params(&project, 2, "about version 2"),
    );
    assert_eq!(
        shown(&platform, id),
        ["error 1:1-1:2 about version 2 (fake)"]
    );
    assert_eq!(problems(&platform), ["about version 2"]);
    // An older version cannot replace the current one either.
    publish(
        &mut platform,
        id,
        diagnostic_params(&project, 1, "about version 1"),
    );
    assert_eq!(problems(&platform), ["about version 2"]);
}

#[test]
fn diagnostics_keep_their_code_explanation_and_related_places() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "🚀 bad").unwrap();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let related = |name: &str, message: &str| json!({ "location": { "uri": project.uri(name), "range": range(0, 3) }, "message": message });
    publish(
        &mut platform,
        id,
        json!({
            "uri": project.uri("main.fake"),
            "diagnostics": [{
                "range": range(0, 3),
                "message": "`bad` found",
                "code": 42,
                "codeDescription": { "href": "https://example.invalid/42" },
                "relatedInformation": [related("main.fake", "here"), related("notes.txt", "there")],
            }, {
                "range": range(0, 0),
                "message": "plain",
                "code": "named",
            }],
        }),
    );
    let diagnostics = session(&platform, id).unwrap().diagnostics();
    let details: Vec<_> = (diagnostics.iter())
        .map(|diagnostic| (diagnostic.message.as_str(), (*diagnostic.details).clone()))
        .collect();
    let remark = |name: &str, message: &str, column| RelatedInformation {
        kind: String::new(),
        message: message.into(),
        place: Some((project.file(name).into(), TextPoint::new(1, column))),
    };
    assert_eq!(
        details,
        [
            (
                "plain",
                DiagnosticDetails {
                    code: Some("named".into()),
                    ..DiagnosticDetails::default()
                }
            ),
            (
                "`bad` found",
                DiagnosticDetails {
                    code: Some("42".into()),
                    link: Some("https://example.invalid/42".into()),
                    // The rocket takes two UTF-16 units of the document's text;
                    // the text of another file is not read.
                    related: vec![
                        remark("main.fake", "here", 3),
                        remark("notes.txt", "there", 4)
                    ],
                    ..DiagnosticDetails::default()
                }
            ),
        ]
    );
}

#[test]
fn a_server_that_offers_pulls_is_asked_for_current_diagnostics_after_older_ones() {
    let project = Project::new();
    let mut platform = platform_with_problems(&project, &["--pull", "--progress-until", "loaded"]);
    let id = open_ready(&mut platform, &project);
    edit(&mut platform, id, "a bad line");
    settle_log(&mut platform, &project, "version 2", |log| {
        log.iter()
            .any(|message| message["params"]["textDocument"]["version"] == 2)
    });
    // The server may publish nothing more if its diagnostics did not change,
    // so the client asks for those of the current text.
    publish(
        &mut platform,
        id,
        diagnostic_params(&project, 1, "about version 1"),
    );
    settle(&mut platform, "the pulled diagnostics", |platform| {
        !shown(platform, id).is_empty()
    });
    assert_eq!(
        shown(&platform, id),
        ["error 1:3-1:6 `bad` found (fake-check)"]
    );
    assert_eq!(problems(&platform), ["`bad` found"]);
    let pulls = project.received_of("textDocument/diagnostic");
    assert_eq!(pulls.len(), 1);
    assert_eq!(
        pulls[0]["params"]["textDocument"]["uri"],
        project.uri("main.fake")
    );
    settle(&mut platform, "indexing is visible", |platform| {
        platform
            .contributions()
            .status_items(platform.shell())
            .any(|status| status.contains("Indexing"))
    });
    // What was found in a word stays while the word is typed over.
    (session(&platform, id).unwrap()).edit_ranges(&[SourceEdit {
        old_range: 2..5,
        new_end: 7,
        text: "a clean line".into(),
    }]);
    platform.flush_requests().unwrap();
    assert_eq!(problems(&platform), ["`bad` found"]);
    publish(
        &mut platform,
        id,
        diagnostic_params(&project, 2, "about version 2"),
    );
    settle(
        &mut platform,
        "the empty full report clears diagnostics",
        |platform| shown(platform, id).is_empty() && problems(platform).is_empty(),
    );
    assert_eq!(project.received_of("textDocument/diagnostic").len(), 2);
}

#[test]
fn an_empty_answer_replaces_the_listed_results() {
    let project = Project::new();
    let answers = json!({
        "textDocument/references": [{ "uri": project.uri("main.fake"), "range": range(0, 0) }],
    });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    open_ready(&mut platform, &project);
    let references = CommandId::new(COMMAND_REFERENCES).unwrap();
    platform.execute(&references, None).unwrap();
    settle(&mut platform, "the reference is listed", |platform| {
        !locations(platform).roots.is_empty()
    });
    select_location(&mut platform, "main.fake:1");
    let selected = locations(&platform).selected;
    assert_eq!(selected.as_deref(), Some("main.fake:1"));

    answering(&project, &json!({ "textDocument/references": [] }));
    platform.execute(&references, None).unwrap();
    settle(&mut platform, "nothing is found", |platform| {
        platform.shell().status() == "No references to `one` found"
    });
    let tree = locations(&platform);
    assert_eq!(tree.empty_hint, "No references to `one` found");
    assert!(tree.roots.is_empty());
    assert_eq!(tree.selected, None);
}

#[test]
fn a_definition_reached_through_a_link_opens_the_linked_file_at_its_place() {
    let project = Project::new();
    let other = other_project(&project);
    let lib = fs::canonicalize(&other).unwrap().join("lib.rs");
    let line = "pub const ROCKET: &str = \"🚀\"; pub fn greet() {}";
    fs::write(&lib, format!("{line}\n")).unwrap();
    let link = other.join("link.rs");
    std::os::unix::fs::symlink(&lib, &link).unwrap();
    let before = &line[..line.find("greet").unwrap()];
    let units = before.encode_utf16().count() as u32;
    let place = TextPoint::new(1, before.chars().count() + 1);
    let answers = json!({
        "textDocument/definition": { "uri": uri_of(&link), "range": range(0, units) },
    });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let id = open_ready(&mut platform, &project);
    let definition = CommandId::new(COMMAND_DEFINITION).unwrap();
    let lib_document = |platform: &Platform| {
        (platform.shell().documents().iter())
            .find(|document| document.resource == lib.display().to_string())
            .map(|document| document.id)
    };

    // The linked file is closed: it opens under its own name.
    platform.execute(&definition, None).unwrap();
    settle(&mut platform, "the linked file is revealed", |platform| {
        lib_document(platform).is_some_and(|target| revealed(platform, target) == Some(place))
    });
    let target = lib_document(&platform).unwrap();
    assert_eq!(platform.shell().documents().len(), 2);
    assert_eq!(platform.shell().active_document().unwrap().id, target);

    // Already open, the same document is revealed again.
    let serial = |platform: &Platform| match platform.document_content(target) {
        Some(ViewContent::Source(source)) => source.reveal.map(|reveal| reveal.serial),
        _ => None,
    };
    let first = serial(&platform);
    platform.activate_document(id);
    platform.execute(&definition, None).unwrap();
    settle(
        &mut platform,
        "the open document is revealed again",
        |platform| serial(platform) > first,
    );
    assert_eq!(platform.shell().documents().len(), 2, "no second document");
    assert_eq!(platform.shell().active_document().unwrap().id, target);
    assert_eq!(revealed(&platform, target), Some(place));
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

fn assist_event(platform: &mut Platform, event: ViewEvent) -> Result<(), String> {
    platform
        .view_event(&ViewTarget::View(ViewId::literal(VIEW_ASSIST)), event)
        .map_err(|error| error.to_string())
}

fn pick_code_action(platform: &mut Platform, row: usize) -> Result<(), String> {
    let presentation = platform.shell().source_choices().unwrap().presentation;
    assist_event(
        platform,
        SourceChoiceEvent::Accept { presentation, row }.into(),
    )
}

fn run(platform: &mut Platform, command: &str) -> Result<(), String> {
    platform
        .execute(&CommandId::new(command).unwrap(), None)
        .map_err(|error| error.to_string())
}

/// Runs `command` and waits until the status starts with `status`.
fn run_until(platform: &mut Platform, command: &str, status: &str) {
    run(platform, command).unwrap();
    settle(platform, status, |platform| {
        platform.shell().status().starts_with(status)
    });
}

const ASSISTANCE_METHODS: [&str; 5] = [
    "textDocument/completion",
    "textDocument/hover",
    "textDocument/signatureHelp",
    "textDocument/rename",
    "textDocument/codeAction",
];

fn assistance_requests(project: &Project) -> usize {
    (ASSISTANCE_METHODS.iter())
        .map(|method| project.received_of(method).len())
        .sum()
}

/// What the Documentation pane says: the line above its text and the text, or
/// why it is empty.
fn documentation(platform: &Platform) -> String {
    let view = ViewId::literal(VIEW_DOCUMENTATION);
    let Some(ViewContent::Markdown(shown)) = platform.view_content(&view) else {
        panic!("expected formatted text");
    };
    match shown.header {
        _ if shown.text.is_empty() => shown.empty_hint,
        Some(header) => format!("{}\n{}", header.text, shown.text),
        None => shown.text.to_string(),
    }
}

/// Answers a hover with a text about `word`, which starts at column `start` of
/// the first line.
fn explain(project: &Project, word: &str, start: u32) -> Vec<String> {
    let hover = json!({
        "contents": { "kind": "markdown", "value": format!("About **{word}**.") },
        "range": range_in_line(start, start + word.len() as u32),
    });
    answering(project, &json!({ "textDocument/hover": hover }))
}

#[test]
fn documentation_follows_the_caret_while_its_pane_is_open_and_not_pinned() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "fn main() { greet(name) }").unwrap();
    let mut platform = platform_with_flags(&project, &explain(&project, "greet", 12));
    let id = open_ready(&mut platform, &project);
    let go = |platform: &mut Platform, column| {
        let session = session(platform, id).unwrap();
        session.set_cursor(TextPoint::new(1, column));
        platform.caret_rested();
    };
    let asked = || project.received_of("textDocument/hover").len();

    // Nothing is asked before the pane is open.
    go(&mut platform, 14);
    edit(&mut platform, id, "fn main() { greet(name); }");
    settle_log(&mut platform, &project, "the text arrives", |log| {
        log.iter()
            .any(|message| message["method"] == "textDocument/didChange")
    });
    assert_eq!(assistance_requests(&project), 0);

    execute(&mut platform, COMMAND_DOCUMENTATION);
    settle(&mut platform, "the word is explained", |platform| {
        documentation(platform) == "About **greet**."
    });
    assert_eq!(
        platform
            .shell()
            .dock_of(&ViewId::literal(VIEW_DOCUMENTATION)),
        Some(ViewLocation::Right)
    );

    // The answer holds for the whole word. Another word is asked about.
    go(&mut platform, 17);
    assert_eq!(documentation(&platform), "About **greet**.");
    assert_eq!(asked(), 1);
    explain(&project, "name", 18);
    go(&mut platform, 20);
    settle(&mut platform, "the pane follows the caret", |platform| {
        documentation(platform) == "About **name**."
    });

    // A pinned pane stays, until it is asked about another place.
    execute(&mut platform, COMMAND_PIN_DOCUMENTATION);
    explain(&project, "greet", 12);
    go(&mut platform, 14);
    assert_eq!(documentation(&platform), "Pinned\nAbout **name**.");
    execute(&mut platform, COMMAND_DOCUMENTATION);
    settle(
        &mut platform,
        "the pinned pane shows the caret's word",
        |platform| documentation(platform) == "Pinned\nAbout **greet**.",
    );
    execute(&mut platform, COMMAND_PIN_DOCUMENTATION);

    // Nothing is known about the start of the line.
    answering(&project, &json!({}));
    go(&mut platform, 1);
    settle(&mut platform, "the old answer is gone", |platform| {
        documentation(platform) == "Nothing to explain at the caret"
    });

    let before = asked();
    platform.close_view(&ViewId::literal(VIEW_DOCUMENTATION));
    go(&mut platform, 14);
    platform.wait(Duration::from_millis(200));
    platform.pump();
    assert_eq!(asked(), before);
    assert_eq!(
        session(&platform, id).unwrap().text(),
        "fn main() { greet(name); }"
    );
}

#[test]
fn links_in_the_documentation_lead_to_source_or_to_the_web() {
    let project = Project::new();
    let other = other_project(&project);
    let lib = other.join("lib.fake");
    let mut flags = explain(&project, "main", 3);
    let answers = json!({
        "textDocument/hover": {
            "contents": "```fake\napp\n```\n\n```fake\nmain\n```\n\nAbout main.",
            "actions": [{ "commands": [
                { "title": "Greeting", "command": "fake.goTo", "arguments": [
                    { "uri": uri_of(&lib), "range": range(0, 3) },
                ] },
                { "title": "Run", "command": "fake.run" },
            ] }],
        },
        "workspace/symbol": [
            { "name": "Greeting", "kind": 23, "containerName": "Other<T>",
              "location": { "uri": project.uri("main.fake"), "range": range(0, 0) } },
            { "name": "Greeting", "kind": 23,
              "location": { "uri": uri_of(&lib), "range": range(2, 4) } },
            { "name": "greet", "kind": 6, "containerName": "Greeting<T>",
              "location": { "uri": uri_of(&lib), "range": range(1, 0) } },
        ],
    });
    flags.extend(answering(&project, &answers));
    let mut platform = platform_with_flags(&project, &flags);
    open_ready(&mut platform, &project);
    execute(&mut platform, COMMAND_DOCUMENTATION);
    // The place above the declaration and the offer to go to a type are recognized.
    let place = format!("{}#0:3", uri_of(&lib));
    let text = format!("app\n```fake\nmain\n```\n\nGo to [`Greeting`](<{place}>)\n\nAbout main.");
    settle(&mut platform, "the text", |platform| {
        documentation(platform) == text
    });
    let follow = |platform: &mut Platform, link: &str| {
        let view = ViewTarget::View(ViewId::literal(VIEW_DOCUMENTATION));
        platform.view_event(&view, ViewEvent::OpenLink(link.to_owned()))
    };
    let at = |platform: &Platform| {
        let document = platform.shell().active_document()?;
        Some((
            document.backing_file()?.to_owned(),
            revealed(platform, document.id)?,
        ))
    };

    follow(&mut platform, &place).unwrap();
    assert_eq!(at(&platform), Some((lib.clone(), TextPoint::new(1, 4))));

    // Pages that the adapter knows lead to the items they describe.
    let explained = |platform: &mut Platform| {
        open(platform, &project.file("main.fake"));
        settle(platform, "the text", |platform| {
            documentation(platform) == text
        });
    };
    for (page, query, point) in [
        ("Greeting#greet", "fake greet", TextPoint::new(2, 1)),
        ("Greeting", "fake Greeting", TextPoint::new(1, 1)),
    ] {
        explained(&mut platform);
        follow(&mut platform, &format!("https://docs.fake/{page}")).unwrap();
        settle(&mut platform, "the item opens", |platform| {
            at(platform).is_some_and(|(_, at)| at == point)
        });
        let asked = project.received_of("workspace/symbol");
        assert_eq!(asked.last().unwrap()["params"], json!({ "query": query }));
    }
    let web = "https://docs.fake/Unknown";
    explained(&mut platform);
    follow(&mut platform, web).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let asked = loop {
        if let Some(request) = platform.shell_mut().take_desktop_request() {
            break request;
        }
        assert!(Instant::now() < deadline, "the browser was not asked");
        platform.wait(Duration::from_millis(20));
        platform.pump();
    };
    assert_eq!(asked, DesktopRequest::Browse(web.to_owned()));
    assert!(follow(&mut platform, "javascript:alert(1)").is_err());
}

/// The names or changes offered at the caret.
fn offered(platform: &Platform) -> Vec<&str> {
    (platform.shell().source_choices().into_iter())
        .flat_map(|shown| shown.rows.iter().map(|row| row.label.as_str()))
        .collect()
}

fn pick_completion(platform: &mut Platform, row: usize) -> Result<(), String> {
    let presentation = platform.shell().source_choices().unwrap().presentation;
    completion_event(platform, SourceChoiceEvent::Accept { presentation, row })
}

fn completion_event(platform: &mut Platform, event: SourceChoiceEvent) -> Result<(), String> {
    assist_event(platform, event.into())
}

#[test]
fn completion_filters_before_the_cap_and_refetches_when_the_prefix_widens() {
    const COMPLETE: &str = "textDocument/completion";
    const SOURCE: &str = "fn main() { gre }";
    let project = Project::new();
    fs::write(project.file("main.fake"), SOURCE).unwrap();
    let mut items: Vec<_> = (0..1_050)
        .map(|index| json!({ "label": format!("noise{index}"), "sortText": "0" }))
        .collect();
    items.extend([
        json!({ "label": "unrelated label", "filterText": "grey", "sortText": "2",
                "preselect": true, "textEdit": { "range": range_in_line(12, 15), "newText": "grey" },
                "additionalTextEdits": [{ "range": range_in_line(0, 0), "newText": "use grey;\n" },
                                        { "range": range_in_line(17, 17), "newText": " // after" }] }),
        json!({ "label": "greeting", "sortText": "1" }),
    ]);
    let mut platform = platform_with_flags(
        &project,
        &answering(
            &project,
            &json!({
                (COMPLETE): { "isIncomplete": false, "items": items },
            }),
        ),
    );
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    let point = |column| session.set_cursor(TextPoint::new(1, column));
    point(16);
    run_until(&mut platform, COMMAND_COMPLETE, "2 completions for `gre`");
    assert_eq!(offered(&platform), ["greeting", "unrelated label"]);
    let shown = platform.shell().source_choices().unwrap();
    assert_eq!((shown.selected, shown.start), (Some(1), Some(12)));
    assert_eq!(shown.rows[0].letters, [0, 1, 2]);
    assert_eq!(session.text(), SOURCE);

    edit(&mut platform, id, "fn main() { grey }");
    point(17);
    completion_event(&mut platform, SourceChoiceEvent::Refresh).unwrap();
    assert_eq!(offered(&platform), ["unrelated label"]);
    assert_eq!(project.received_of(COMPLETE).len(), 1);
    pick_completion(&mut platform, 0).unwrap();
    assert_eq!(session.text(), "use grey;\nfn main() { grey } // after");
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(2, 17)));
    run(&mut platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(session.text(), "fn main() { grey }");

    // A response for the narrower prefix can omit other matching names.
    answering(&project, &json!({ (COMPLETE): [{ "label": "grey" }] }));
    point(17);
    run_until(&mut platform, COMMAND_COMPLETE, "1 completion for `grey`");
    answering(
        &project,
        &json!({ (COMPLETE): [
        { "label": "greeting", "sortText": "0" }, { "label": "grey", "sortText": "1" }
    ] }),
    );
    edit(&mut platform, id, SOURCE);
    point(16);
    completion_event(&mut platform, SourceChoiceEvent::Refresh).unwrap();
    settle(
        &mut platform,
        "a name recovered after Backspace",
        |platform| offered(platform) == ["greeting", "grey"],
    );
    assert_eq!(project.received_of(COMPLETE).len(), 3);
    let messages = project.received();
    let request = messages
        .iter()
        .rposition(|message| message["method"] == COMPLETE)
        .unwrap();
    let change = messages[..request]
        .iter()
        .rfind(|message| message["method"] == "textDocument/didChange")
        .unwrap();
    assert_eq!(change["params"]["contentChanges"][0]["text"], SOURCE);

    point(9);
    completion_event(&mut platform, SourceChoiceEvent::Refresh).unwrap();
    assert!(platform.shell().source_choices().is_none());
    assert_eq!(session.text(), SOURCE);

    point(16);
    run_until(&mut platform, COMMAND_COMPLETE, "2 completions for `gre`");
    edit(&mut platform, id, "fn main() { gre } // outside");
    point(16);
    completion_event(&mut platform, SourceChoiceEvent::Refresh).unwrap();
    assert!(platform.shell().source_choices().is_none());
}

#[test]
fn completion_uses_insert_text_at_the_caret_and_null_offers_no_choices() {
    const COMPLETE: &str = "textDocument/completion";
    const SOURCE: &str = "fn main() { gre }";
    let project = Project::new();
    fs::write(project.file("main.fake"), SOURCE).unwrap();
    let mut platform = platform_with_flags(
        &project,
        &answering(
            &project,
            &json!({
                (COMPLETE): [{ "label": "greet", "insertText": "greet()" }],
            }),
        ),
    );
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    let caret = TextPoint::new(1, 16);
    session.set_selection(caret, 13..15);
    run_until(&mut platform, COMMAND_COMPLETE, "1 completion for `gre`");
    assert_eq!(
        project.received_of(COMPLETE)[0]["params"]["position"],
        json!({ "line": 0, "character": 15 })
    );
    assert_eq!(offered(&platform), ["greet"]);
    assert_eq!(session.selection(), Some(13..15));

    // A changed selection invalidates the offer even at the same caret and revision.
    session.set_selection(caret, 12..15);
    pick_completion(&mut platform, 0).unwrap();
    assert_eq!(session.text(), SOURCE);
    completion_event(&mut platform, SourceChoiceEvent::Refresh).unwrap();
    assert!(platform.shell().source_choices().is_none());

    session.set_selection(caret, 13..15);
    run_until(&mut platform, COMMAND_COMPLETE, "1 completion for `gre`");
    pick_completion(&mut platform, 0).unwrap();
    assert_eq!(session.text(), "fn main() { greet() }");
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(1, 20)));
    run(&mut platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(session.text(), SOURCE);

    answering(&project, &json!({ (COMPLETE): null }));
    session.set_selection(caret, 13..15);
    run_until(&mut platform, COMMAND_COMPLETE, "No completions for `gre`");
    let shown = platform.shell().source_choices().unwrap();
    assert!(shown.rows.is_empty());
    assert_eq!(shown.empty_hint, "No completions for `gre`");
    assert_eq!(shown.selected, None);
    assert_eq!(session.text(), SOURCE);
}

#[test]
fn completion_uses_the_negotiated_replacement_after_the_caret() {
    let project = Project::new();
    let source = "let _ = grey_suffix;";
    fs::write(project.file("main.fake"), source).unwrap();
    let mut platform = platform_with_flags(
        &project,
        &answering(
            &project,
            &json!({
                "textDocument/completion": [{
                    "label": "green", "textEdit": {
                        "insert": range_in_line(8, 11), "replace": range_in_line(8, 19),
                        "newText": "green"
                    }
                }]
            }),
        ),
    );
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    session.set_cursor(TextPoint::new(1, 12));
    run_until(&mut platform, COMMAND_COMPLETE, "1 completion for `gre`");
    assert_eq!(
        project.received_of("initialize")[0]["params"]["capabilities"]["textDocument"]["completion"]
            ["completionItem"]["insertReplaceSupport"],
        true
    );
    pick_completion(&mut platform, 0).unwrap();
    assert_eq!(session.text(), "let _ = green;");
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(1, 14)));
    run(&mut platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(session.text(), source);
}

#[test]
fn incomplete_completion_retriggers_at_the_live_caret() {
    const COMPLETE: &str = "textDocument/completion";
    let project = Project::new();
    fs::write(project.file("main.fake"), "fn main() { gre }").unwrap();
    let mut platform = platform_with_flags(
        &project,
        &answering(
            &project,
            &json!({
                (COMPLETE): { "isIncomplete": true, "items": [{ "label": "grey" }] }
            }),
        ),
    );
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    session.set_cursor(TextPoint::new(1, 16));
    run_until(&mut platform, COMMAND_COMPLETE, "1 completion for `gre`");
    answering(&project, &json!({ (COMPLETE): [{ "label": "green" }] }));
    // Send two edits without pumping the first reply.
    for fragment in ["gree", "green"] {
        edit(&mut platform, id, &format!("fn main() {{ {fragment} }}"));
        session.set_cursor(TextPoint::new(1, 13 + fragment.len()));
        completion_event(&mut platform, SourceChoiceEvent::Refresh).unwrap();
    }
    settle(
        &mut platform,
        "the latest incomplete-list request",
        |platform| platform.shell().status() == "1 completion for `green`",
    );
    let requests = project.received_of(COMPLETE);
    let latest = &requests.last().unwrap()["params"];
    assert_eq!(latest["context"]["triggerKind"], 3);
    assert_eq!(latest["position"]["character"], 17);
}

#[test]
fn the_highlighted_completion_is_described_and_accepted_with_its_import() {
    const SOURCE: &str = "fn main() { gre }";
    const RESOLVE: &str = "completionItem/resolve";
    let project = Project::new();
    fs::write(project.file("main.fake"), SOURCE).unwrap();
    let greet = json!({
        "label": "greet", "sortText": "0", "insertText": "greet",
        "detail": "fn(&str)",
        "data": { "import": ["module", "greet"], "token": 123 },
        "serverExtension": "preserve this too"
    });
    let mut answers = json!({
        "textDocument/completion": [
            { "label": "grey", "sortText": "1", "additionalTextEdits": [] },
            greet.clone()
        ],
        (RESOLVE): {
            "label": "greet",
            "detail": "fn(&str)",
            "documentation": { "kind": "markdown", "value": "Says *hello*." },
            "additionalTextEdits": [{
                "range": range_in_line(0, 0), "newText": "use module::greet;\n"
            }]
        }
    });
    let mut flags = answering(&project, &answers);
    let hold = project.file("hold-resolve");
    flags.extend([
        "--capabilities".to_owned(),
        json!({ "completionProvider": { "resolveProvider": true }}).to_string(),
        "--hold-completion-resolve".to_owned(),
        hold.display().to_string(),
    ]);
    let mut platform = platform_with_flags(&project, &flags);
    let id = open_ready(&mut platform, &project);
    let text = |platform: &Platform| session(platform, id).unwrap().text().to_string();
    let complete = |platform: &mut Platform| {
        let session = session(platform, id).unwrap();
        session.set_cursor(TextPoint::new(1, 16));
        run_until(platform, COMMAND_COMPLETE, "2 completions for `gre`");
    };
    let description = |platform: &Platform| {
        let shown = platform.shell().source_choices().unwrap();
        shown.description.to_string()
    };
    assert_eq!(
        project.received_of("initialize")[0]["params"]["capabilities"]["textDocument"]["completion"]
            ["completionItem"]["resolveSupport"]["properties"],
        json!(["additionalTextEdits", "documentation"])
    );

    // The server is asked for the rest of the highlighted name, and gets back
    // exactly what it sent.
    complete(&mut platform);
    settle(&mut platform, "documentation of `greet`", |platform| {
        description(platform) == "```fake\nfn(&str)\n```\n\nSays *hello*."
    });
    assert_eq!(project.received_of(RESOLVE)[0]["params"], greet);

    // It says nothing about the other one, which is not `greet`.
    completion_event(&mut platform, SourceChoiceEvent::Move(1)).unwrap();
    settle(&mut platform, "no documentation of `grey`", |platform| {
        description(platform).is_empty()
    });
    completion_event(&mut platform, SourceChoiceEvent::Move(-5)).unwrap();
    assert!(description(&platform).ends_with("Says *hello*."));

    // What is known by now is not asked for again.
    let asked = project.received_of(RESOLVE).len();
    pick_completion(&mut platform, 0).unwrap();
    assert_eq!(text(&platform), "use module::greet;\nfn main() { greet }");
    assert_eq!(project.received_of(RESOLVE).len(), asked);
    run(&mut platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(text(&platform), SOURCE);

    // A name accepted earlier waits for the rest of it. Typing drops it.
    fs::write(&hold, "").unwrap();
    complete(&mut platform);
    pick_completion(&mut platform, 0).unwrap();
    assert!(platform.shell().source_choices().unwrap().applying);
    assert_eq!(text(&platform), SOURCE);
    edit(&mut platform, id, "fn main() { gre } // changed");
    completion_event(&mut platform, SourceChoiceEvent::Refresh).unwrap();
    assert!(platform.shell().source_choices().is_none());
    assert_eq!(text(&platform), "fn main() { gre } // changed");
    assert!(run(&mut platform, COMMAND_UNDO_EDIT).is_err());

    // An answer about something else changes nothing.
    fs::remove_file(hold).unwrap();
    answers[RESOLVE] = Value::Null;
    answering(&project, &answers);
    edit(&mut platform, id, SOURCE);
    complete(&mut platform);
    pick_completion(&mut platform, 0).unwrap();
    settle(&mut platform, "failed completion resolution", |platform| {
        platform
            .shell()
            .status()
            .contains("did not return the selected completion")
    });
    assert_eq!(text(&platform), SOURCE);
}

#[test]
fn completions_say_what_they_are_and_what_to_fill_in() {
    use retrowork_platform::NameKind;

    let project = Project::new();
    fs::write(project.file("main.fake"), "    pu").unwrap();
    let mut platform = platform_with_flags(
        &project,
        &answering(
            &project,
            &json!({ "textDocument/completion": [
                {
                    "label": "push(…)", "filterText": "push", "sortText": "0", "kind": 2,
                    "detail": "fn(&mut self, T)", "tags": [1],
                    "labelDetails": { "detail": " (as Stack)", "description": "fn(T)" },
                    "insertText": "push(${1:value})$0", "insertTextFormat": 2
                },
                {
                    "label": "pull", "sortText": "1", "kind": 15,
                    "insertText": "pull {\n    $0\n}", "insertTextFormat": 2
                },
            ]}),
        ),
    );
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    let complete = |platform: &mut Platform| {
        session.set_cursor(TextPoint::new(1, 7));
        run_until(platform, COMMAND_COMPLETE, "2 completions for `pu`");
    };
    complete(&mut platform);
    let rows = &platform.shell().source_choices().unwrap().rows;
    assert_eq!(rows[0].label, "push(…)");
    assert_eq!(
        (rows[0].note.as_str(), rows[0].detail.as_str()),
        ("(as Stack)", "fn(T)")
    );
    assert_eq!(
        (rows[0].kind, rows[0].deprecated),
        (Some(NameKind::Method), true)
    );
    assert_eq!(
        (rows[1].kind, rows[1].deprecated),
        (Some(NameKind::Snippet), false)
    );

    pick_completion(&mut platform, 0).unwrap();
    assert_eq!(session.text(), "    push(value)");
    assert_eq!(session.replacement_blanks().concat(), [9..14, 15..15]);
    run(&mut platform, COMMAND_UNDO_EDIT).unwrap();

    // Further lines are indented like the one the snippet is inserted into.
    complete(&mut platform);
    pick_completion(&mut platform, 1).unwrap();
    assert_eq!(session.text(), "    pull {\n        \n    }");
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(2, 9)));
}

/// A range of the first line from `start` to `end`.
fn range_in_line(start: u32, end: u32) -> Value {
    json!({
        "start": { "line": 0, "character": start },
        "end": { "line": 0, "character": end },
    })
}

/// A project whose `main.fake` and `lib.fake` are both open, `main.fake`
/// active, and a closed `closed.fake`.
struct Pair {
    project: Project,
    platform: Platform,
    /// Decides about each use of a file.
    guard: Guarded,
    main: DocumentId,
    lib: DocumentId,
}

impl Pair {
    fn new(flags: &[&str]) -> Self {
        Self::start(flags, &json!({}))
    }

    /// The server advertises what it has `answers` for when it starts.
    fn with_answers(answers: &Value) -> Self {
        Self::start(&[], answers)
    }

    fn start(flags: &[&str], answers: &Value) -> Self {
        let project = Project::new();
        fs::write(project.file("main.fake"), "greet(); greet();").unwrap();
        fs::write(project.file("lib.fake"), "fn greet() {}").unwrap();
        fs::write(project.file("closed.fake"), "greet").unwrap();
        fs::create_dir(project.file("other-package")).unwrap();
        fs::write(project.file("other-package/project.fake"), "").unwrap();
        fs::write(project.file("other-package/closed.fake"), "greet").unwrap();
        let path = project.directory.path().join("answers.json");
        fs::write(&path, answers.to_string()).unwrap();
        let mut all = vec!["--answers", path.to_str().unwrap()];
        all.extend_from_slice(flags);
        let guard = Guarded::disk();
        let mut platform = Platform::builder()
            .files(Arc::new(guard.clone()))
            .module(EditorModule)
            .module(LanguageServerModule)
            .module(project.adapter(FAKE, &all, Duration::from_secs(20)))
            .build();
        let main = open_ready(&mut platform, &project);
        let lib = open(&mut platform, &project.file("lib.fake"));
        settle_log(&mut platform, &project, "both are open", |log| {
            log.iter()
                .filter(|m| m["method"] == "textDocument/didOpen")
                .count()
                == 2
        });
        platform.activate_document(main);
        session(&platform, main)
            .unwrap()
            .set_cursor(TextPoint::new(1, 2));
        Self {
            project,
            platform,
            guard,
            main,
            lib,
        }
    }

    /// Holds the first change of a file from now on.
    fn pause_change(&self, path: &Path) -> Paused {
        let held = path.to_owned();
        (self.guard).pause(move |access, path| access == Access::Change && path == held)
    }

    fn text(&self, id: DocumentId) -> String {
        session(&self.platform, id).unwrap().text().to_string()
    }

    /// Both texts, as the user would see them.
    fn texts(&self) -> [String; 2] {
        [self.text(self.main), self.text(self.lib)]
    }

    /// The answer the fake gives to the next rename.
    fn answer_rename(&self, edit: Value) {
        answering(&self.project, &json!({ "textDocument/rename": edit }));
    }

    /// Renames the symbol at the caret.
    fn rename(&mut self, name: &str) -> Result<(), String> {
        rename(&mut self.platform, name)
    }

    /// Renames `main.fake` or another file of the project with its references.
    fn rename_file(&mut self, from: &str, to: &str) {
        let [from, to] = [from, to].map(|name| self.project.file(name));
        let args = json!({ "from": from, "to": to });
        (self.platform)
            .execute(&CommandId::literal(RENAME_FILES), Some(&args))
            .unwrap();
    }

    /// Waits until the status starts with `status`.
    fn wait_for_status(&mut self, status: &str) {
        settle(&mut self.platform, status, |platform| {
            platform.shell().status().starts_with(status)
        });
    }

    fn file_edit(&self, name: &str, version: Value, edits: Value) -> Value {
        json!({
            "textDocument": { "uri": self.project.uri(name), "version": version },
            "edits": edits,
        })
    }
}

/// Runs Rename Symbol the way its dialog does, with the new name.
fn rename(platform: &mut Platform, name: &str) -> Result<(), String> {
    let args = json!({ "name": name });
    platform
        .execute(&CommandId::literal(COMMAND_RENAME), Some(&args))
        .map_err(|error| error.to_string())
}

fn replace_at(start: u32, end: u32, text: &str) -> Value {
    json!({ "range": range_in_line(start, end), "newText": text })
}

#[test]
fn a_rename_asks_for_a_name_then_changes_every_file_and_is_undone_together() {
    let mut pair = Pair::new(&[]);
    run(&mut pair.platform, COMMAND_RENAME).unwrap();
    let asked = |pair: &mut Pair| match pair.platform.shell_mut().take_path_request() {
        Some(PathRequest::Name(request)) => request,
        other => panic!("expected the question for a name, got {other:?}"),
    };
    let mut request = asked(&mut pair);
    assert_eq!((&*request.title, &*request.name), ("Rename greet", "greet"));
    // A blank or spaced name comes back before the server is asked.
    for name in ["", "two words"] {
        pair.platform.answer_name(request, name.into());
        request = asked(&mut pair);
        assert!(request.problem.as_ref().unwrap().contains("one word"));
    }
    assert_eq!(project_requests(&pair.project, "textDocument/rename"), 0);

    pair.answer_rename(json!({ "documentChanges": [
        pair.file_edit("lib.fake", json!(1), json!([replace_at(3, 8, "hello")])),
        pair.file_edit("main.fake", json!(1),
            json!([replace_at(0, 5, "hello"), replace_at(9, 14, "hello")])),
    ]}));
    pair.platform.answer_name(request, "hello".into());
    pair.wait_for_status("Review changes to ");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    assert_eq!(pair.texts(), ["hello(); hello();", "fn hello() {}"]);
    assert_eq!(
        pair.project.received_of("textDocument/rename")[0]["params"],
        json!({
            "textDocument": { "uri": pair.project.uri("main.fake") },
            "position": { "line": 0, "character": 1 },
            "newName": "hello",
        })
    );
    for id in [pair.main, pair.lib] {
        let session = session(&pair.platform, id).unwrap();
        assert_eq!(session.replacements(), 1);
        assert!(session.status().dirty);
    }

    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(pair.texts(), ["greet(); greet();", "fn greet() {}"]);
    assert!(run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err());
    assert!(!session(&pair.platform, pair.main).unwrap().status().dirty);
}

/// The server tells its name for the symbol, or that there is none, while the dialog is
/// open.
#[test]
fn the_question_for_a_new_name_follows_the_server() {
    let capabilities = json!({ "renameProvider": { "prepareProvider": true } }).to_string();
    let mut pair = Pair::new(&["--capabilities", &capabilities]);
    for (answer, name, problem) in [
        (range_in_line(0, 3), "gre", None),
        (
            json!({ "range": range_in_line(0, 5), "placeholder": "r#greet" }),
            "r#greet",
            None,
        ),
        (Value::Null, "greet", Some("`greet` cannot be renamed")),
    ] {
        answering(
            &pair.project,
            &json!({ "textDocument/prepareRename": answer }),
        );
        run(&mut pair.platform, COMMAND_RENAME).unwrap();
        let asked = pair.platform.shell_mut().take_path_request();
        assert!(matches!(asked, Some(PathRequest::Name(request)) if request.name == "greet"));
        let deadline = Instant::now() + Duration::from_secs(20);
        let change = loop {
            if let Some(change) = pair.platform.shell_mut().take_name_change() {
                break change;
            }
            assert!(Instant::now() < deadline, "no answer for {name}");
            pair.platform.wait(Duration::from_millis(20));
            pair.platform.pump();
        };
        assert_eq!((&*change.name, change.problem.as_deref()), (name, problem));
    }
}

/// The code and the files change in one step, which one Undo takes back. The
/// server only knows about the code.
#[test]
fn files_are_renamed_together_with_the_code_that_refers_to_them() {
    let mut pair = Pair::new(&[]);
    let closed = "greet";
    fs::create_dir(pair.project.file("greet")).unwrap();
    fs::write(pair.project.file("greet/deep.fake"), closed).unwrap();
    // Without a reference there is nothing to ask the user.
    pair.rename_file("closed.fake", "open.fake");
    pair.wait_for_status("Renamed without the code");
    assert_eq!(
        pair.project.received_of("workspace/willRenameFiles")[0]["params"],
        json!({ "files": [{
            "oldUri": pair.project.uri("closed.fake"),
            "newUri": pair.project.uri("open.fake"),
        }] })
    );

    // The edit names the files as they are called before the renames.
    let edit = json!({ "changes": {
        pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
        pair.project.uri("greet/deep.fake"): [replace_at(0, 5, "hello")],
    }});
    answering(&pair.project, &json!({ "workspace/willRenameFiles": edit }));
    pair.rename_file("greet", "hello/far");
    pair.wait_for_status("Review changes to ");
    let shown = edit_preview(&pair.platform);
    assert!(
        shown
            .iter()
            .any(|file| file.path == pair.project.file("main.fake"))
    );
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Renamed `greet` and changed what refers to it in 2 files");
    let [old, new] = ["greet", "hello"].map(|name| pair.project.file(name));
    assert_eq!(pair.text(pair.main), "hello(); greet();");
    assert_eq!(
        fs::read_to_string(new.join("far/deep.fake")).unwrap(),
        "hello"
    );
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Undid the language edit");
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assert_eq!(fs::read_to_string(old.join("deep.fake")).unwrap(), closed);

    // If the code cannot change, the user decides about the file.
    let wrong =
        json!({ "changes": { pair.project.uri("main.fake"): [replace_at(9, 5, "hello")] } });
    answering(
        &pair.project,
        &json!({ "workspace/willRenameFiles": wrong }),
    );
    pair.rename_file("closed.fake", "open.fake");
    pair.wait_for_status("Rename File: the edit of main.fake is invalid");
    let question = pair.platform.shell_mut().take_confirmation().unwrap();
    assert_eq!(question.question().title, "Rename without changing code?");
    pair.platform.answer_confirmation(&question, true);
    assert_eq!(pair.platform.shell().status(), "Renamed without the code");
}

fn project_requests(project: &Project, method: &str) -> usize {
    project.received_of(method).len()
}

/// Asserts that a rename answered with `edit` changed nothing and said why.
fn assert_refused(pair: &mut Pair, edit: Value, reason: &str) {
    pair.answer_rename(edit);
    pair.rename("hello").unwrap();
    let message = format!("Rename Symbol: {reason}");
    settle(&mut pair.platform, &message, |platform| {
        platform.shell().status().starts_with(&message)
    });
    assert_eq!(
        pair.texts(),
        ["greet(); greet();", "fn greet() {}"],
        "{reason}"
    );
    assert!(output(&pair.platform).contains(&message));
    assert!(
        run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err(),
        "{reason}"
    );
}

fn edit_preview(platform: &Platform) -> Vec<retrowork_platform::workspace_edit::PreviewFile> {
    let Some(ViewContent::EditPreview(files)) =
        platform.view_content(&ViewId::literal(VIEW_ASSIST))
    else {
        panic!("expected preview, got {}", platform.shell().status());
    };
    files
}

#[test]
fn closed_rename_preview_can_cancel_or_apply_and_undo_across_packages() {
    let mut pair = Pair::new(&[]);
    let path = pair.project.file("other-package/closed.fake");
    pair.answer_rename(json!({ "changes": {
        pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
        uri_of(&path): [replace_at(0, 5, "hello")],
    }}));
    pair.rename("hello").unwrap();
    pair.wait_for_status("Review changes to 2 files");
    let files = edit_preview(&pair.platform);
    assert_eq!(files.len(), 2);
    assert_eq!(files[1].path, path);
    assert_eq!(files[1].before.as_deref(), Some("greet"));
    assert_eq!(files[1].after.as_deref(), Some("hello"));
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assert_eq!(fs::read_to_string(&path).unwrap(), "greet");
    assist_event(&mut pair.platform, PreviewDecision::Cancel.into()).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "greet");
    assert!(run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err());

    pair.rename("hello").unwrap();
    pair.wait_for_status("Review changes to 2 files");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Renamed");
    assert_eq!(pair.text(pair.main), "hello(); greet();");
    assert_eq!(fs::read_to_string(&path).unwrap(), "hello");
    // The user can save the open file to try the edit, and still undo it.
    let main = session(&pair.platform, pair.main).unwrap();
    execute(&mut pair.platform, retrowork_editor::COMMAND_SAVE);
    settle(&mut pair.platform, "the open file is saved", |_| {
        !main.status().saving
    });
    assert!(!main.status().dirty);
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Undid the language edit");
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assert!(main.status().dirty);
    assert_eq!(fs::read_to_string(path).unwrap(), "greet");
}

/// A rule can find more code than the user thinks of, so all of it is shown
/// before it changes. Code that has the new form already stays as it is.
#[test]
fn code_of_one_form_is_replaced_after_a_preview() {
    const RULE: &str = "greet() ==>> greet()?";
    let mut pair = Pair::new(&["--capabilities", r#"{"experimental":{"ssr":true}}"#]);
    let main = pair.project.uri("main.fake");
    let closed = pair.project.file("other-package/closed.fake");
    let replace = |pair: &mut Pair, given: Option<Value>, rule: &str| {
        let command = CommandId::literal(COMMAND_REPLACE);
        pair.platform.execute(&command, given.as_ref()).unwrap();
        let view = ViewId::literal(VIEW_ASSIST);
        let Some(ViewContent::Tree(tree)) = pair.platform.view_content(&view) else {
            panic!("no field: {}", pair.platform.shell().status());
        };
        let started_with = tree.input.unwrap().initial_text;
        let submitted = ViewEvent::InputSubmitted(rule.into());
        assist_event(&mut pair.platform, submitted).map(|()| started_with)
    };
    let incomplete = replace(&mut pair, None, "greet()").unwrap_err();
    assert!(incomplete.contains("==>>"), "{incomplete}");
    // No answer is scripted yet.
    assert_eq!(replace(&mut pair, None, RULE).unwrap(), "");
    pair.wait_for_status("Replace Structurally: no other code has this form");

    let places = |places: Value| {
        let elsewhere = [replace_at(0, 5, "greet()?")];
        json!({ "changes": { main.clone(): places, uri_of(&closed): elsewhere } })
    };
    answering(
        &pair.project,
        &json!({ "experimental/ssr": {
            "greet()? ==>> greet()?": { "changes": { main.clone(): [replace_at(9, 17, "greet()?")] } },
            RULE: places(json!([replace_at(0, 7, "greet()?"), replace_at(9, 16, "greet()?")])),
        }}),
    );
    assert_eq!(replace(&mut pair, None, RULE).unwrap(), RULE);
    pair.wait_for_status("Review changes to 2 files");
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Replaced `greet()` in 2 files");
    assert_eq!(pair.text(pair.main), "greet()?; greet();");
    assert_eq!(fs::read_to_string(&closed).unwrap(), "greet()?");
    assert_eq!(
        pair.project.received_of("experimental/ssr").last().unwrap()["params"],
        json!({
            "query": RULE,
            "parseOnly": false,
            "textDocument": { "uri": main },
            "position": { "line": 0, "character": 1 },
            "selections": [],
        })
    );

    // Another command can bring the rule. An edit of the file in front is shown
    // first as well.
    let given = "greet() ==>> wave()";
    answering(
        &pair.project,
        &json!({ "experimental/ssr": {
            given: { "changes": { main.clone(): [replace_at(10, 17, "wave()")] } },
        }}),
    );
    let args = json!({ "rule": given });
    assert_eq!(replace(&mut pair, Some(args), given).unwrap(), given);
    pair.wait_for_status("Review changes to 1 file");
    assist_event(&mut pair.platform, PreviewDecision::Cancel.into()).unwrap();
    assert_eq!(pair.text(pair.main), "greet()?; greet();");
}

#[test]
fn a_closed_file_changed_in_flight_invalidates_the_server_answer() {
    let mut pair = Pair::new(&["--defer-answers"]);
    let path = pair.project.file("other-package/closed.fake");
    pair.answer_rename(json!({ "changes": {
        pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
        uri_of(&path): [replace_at(0, 5, "hello")],
    }}));
    pair.rename("hello").unwrap();
    settle_log(
        &mut pair.platform,
        &pair.project,
        "the rename was sent",
        |log| {
            log.iter()
                .any(|message| message["method"] == "textDocument/rename")
        },
    );
    fs::write(&path, "other").unwrap();
    let lib = pair.lib;
    edit(&mut pair.platform, lib, "releases the pending response");
    pair.wait_for_status(&format!("Rename Symbol: {} changed", path.display()));
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assert_eq!(fs::read_to_string(path).unwrap(), "other");
}

#[test]
fn rename_retries_ranges_stale_before_the_request_using_the_synced_text() {
    let mut pair = Pair::new(&["--defer-answers"]);
    let path = pair.project.file("other-package/closed.fake");
    let uri = uri_of(&path);
    fs::write(&path, "safe greet").unwrap();
    pair.answer_rename(json!({ "changes": { uri.clone(): [replace_at(0, 5, "hello")] }}));
    pair.rename("hello").unwrap();
    settle_log(
        &mut pair.platform,
        &pair.project,
        "the discovery request",
        |log| {
            log.iter()
                .any(|message| message["method"] == "textDocument/rename")
        },
    );
    let lib = pair.lib;
    edit(&mut pair.platform, lib, "release discovery");
    settle_log(
        &mut pair.platform,
        &pair.project,
        "the synchronized request",
        |log| {
            log.iter()
                .filter(|message| message["method"] == "textDocument/rename")
                .count()
                == 2
        },
    );
    assert!(!matches!(
        pair.platform.view_content(&ViewId::literal(VIEW_ASSIST)),
        Some(ViewContent::EditPreview(_))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "safe greet");
    assert!(
        pair.project
            .received_of("textDocument/didOpen")
            .iter()
            .any(|message| {
                let file = &message["params"]["textDocument"];
                file["uri"] == uri && file["text"] == "safe greet"
            })
    );
    pair.answer_rename(json!({ "changes": { uri: [replace_at(5, 10, "hello")] }}));
    edit(&mut pair.platform, lib, "release retry");
    pair.wait_for_status("Review changes to 1 file");
    assert_eq!(
        edit_preview(&pair.platform)[0].after.as_deref(),
        Some("safe hello")
    );
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Renamed");
    assert_eq!(fs::read_to_string(&path).unwrap(), "safe hello");
}

#[test]
fn a_paused_disk_edit_keeps_input_live_and_rolls_back_after_a_late_buffer_edit() {
    for forward in [true, false] {
        let mut pair = Pair::new(&[]);
        let first = pair.project.file("closed.fake");
        let second = pair.project.file("other-package/closed.fake");
        pair.answer_rename(json!({ "changes": {
            pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
            uri_of(&first): [replace_at(0, 5, "hello")],
            uri_of(&second): [replace_at(0, 5, "hello")],
        }}));
        pair.rename("hello").unwrap();
        pair.wait_for_status("Review changes to 3 files");
        if !forward {
            assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
            pair.wait_for_status("Renamed");
        }

        let paused = pair.pause_change(&second);
        if forward {
            assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        } else {
            run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        }
        paused.wait(SOON);
        assert!(pair.platform.shell().file_reserved(&second, None));
        pair.platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            second.to_str().unwrap(),
        );
        let blocked = pair.platform.flush_requests().unwrap_err();
        assert!(
            blocked
                .to_string()
                .contains("A workspace edit is in progress"),
            "{blocked}"
        );
        assert!(run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err());
        assert_eq!(
            fs::read_to_string(&first).unwrap(),
            if forward { "hello" } else { "greet" }
        );
        // Both events run before the disk worker is released.
        let unrelated = pair.lib;
        let main = pair.main;
        edit(&mut pair.platform, unrelated, "unrelated keyboard input");
        edit(&mut pair.platform, main, "newer buffer contents");
        assert_eq!(pair.text(unrelated), "unrelated keyboard input");
        assert_eq!(pair.text(main), "newer buffer contents");
        drop(paused);
        pair.wait_for_status(if forward {
            "Cannot apply"
        } else {
            "Cannot undo"
        });
        assert!(pair.platform.shell().status().contains("main.fake"));
        assert_eq!(pair.text(main), "newer buffer contents");
        for file in [&first, &second] {
            assert_eq!(
                fs::read_to_string(file).unwrap(),
                if forward { "greet" } else { "hello" }
            );
            assert!(!pair.platform.shell().file_reserved(file, None));
        }
        let reopened = open(&mut pair.platform, &second);
        assert_eq!(pair.text(reopened), if forward { "greet" } else { "hello" });
    }
}

#[test]
fn listed_actions_cannot_interrupt_disk_undo_and_a_failed_undo_can_retry() {
    for fail_undo in [false, true] {
        let mut pair = Pair::new(&[]);
        let closed = pair.project.file("other-package/closed.fake");
        let main = pair.project.uri("main.fake");
        answering(
            &pair.project,
            &json!({
                "textDocument/rename": { "changes": {
                    main.clone(): [replace_at(0, 5, "hello")],
                    uri_of(&closed): [replace_at(0, 5, "hello")],
                } },
                "textDocument/codeAction": [{ "title": "Change open buffer", "edit": { "changes": {
                    main: [replace_at(0, 5, "later")]
                } } }],
            }),
        );
        pair.rename("hello").unwrap();
        pair.wait_for_status("Review changes to 2 files");
        assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        pair.wait_for_status("Renamed");
        let applied = pair.text(pair.main);
        run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "1 code action");

        let paused = pair.pause_change(&closed);
        run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        paused.wait(SOON);
        for result in [
            pick_code_action(&mut pair.platform, 0),
            pair.rename("later"),
        ] {
            let error = result.unwrap_err();
            assert!(
                error.contains("A language edit is still running"),
                "{error}"
            );
        }
        assert_eq!(pair.text(pair.main), applied);
        assert_eq!(fs::read_to_string(&closed).unwrap(), "hello");

        if fail_undo {
            paused.fail(std::io::Error::other("injected Undo write failure"));
            pair.wait_for_status("Cannot undo the language edit");
            let error = pair.platform.shell().status();
            assert!(error.contains("injected Undo write failure"), "{error}");
            assert_eq!(pair.text(pair.main), applied);
            assert_eq!(fs::read_to_string(&closed).unwrap(), "hello");
            run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        } else {
            drop(paused);
        }
        pair.wait_for_status("Undid the language edit in 2 files");
        assert_eq!(pair.text(pair.main), "greet(); greet();");
        assert_eq!(fs::read_to_string(&closed).unwrap(), "greet");
        assert!(run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err());
    }
}

#[test]
fn retry_cannot_substitute_an_unselected_action_with_the_same_title_and_kind() {
    let mut pair = Pair::new(&[]);
    let closed = pair.project.file("other-package/closed.fake");
    let main = pair.project.uri("main.fake");
    let selected = json!({ "title": "Fix greeting", "kind": "quickfix", "edit": { "changes": {
        uri_of(&closed): [replace_at(0, 5, "hello")]
    } } });
    let other = json!({ "title": "Fix greeting", "kind": "quickfix", "edit": { "changes": {
        main: [replace_at(0, 5, "wrong")]
    } } });
    answering(
        &pair.project,
        &json!({ "textDocument/codeAction": [selected, other.clone()] }),
    );
    run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "2 code actions");
    // The discovery action disappears. A retry must never use this survivor.
    answering(
        &pair.project,
        &json!({ "textDocument/codeAction": [other] }),
    );
    pick_code_action(&mut pair.platform, 0).unwrap();
    pair.wait_for_status("Code Actions: The server offered more than one `Fix greeting` action");
    assert_eq!(
        project_requests(&pair.project, "textDocument/codeAction"),
        1
    );
    assert!(!matches!(
        pair.platform.view_content(&ViewId::literal(VIEW_ASSIST)),
        Some(ViewContent::EditPreview(_))
    ));
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assert_eq!(fs::read_to_string(closed).unwrap(), "greet");
    assert!(run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err());
}

#[test]
fn an_action_creates_moves_and_deletes_closed_files_and_undo_restores_them() {
    let mut pair = Pair::new(&[]);
    let source = pair.project.file("other-package/closed.fake");
    let moved = pair.project.file("moved.fake");
    let created = pair.project.file("new.fake");
    let deleted = pair.project.file("closed.fake");
    answering(
        &pair.project,
        &json!({ "textDocument/codeAction": [
            { "title": "Reorganize", "edit": { "documentChanges": [
                { "kind": "create", "uri": uri_of(&created) },
                pair.file_edit("new.fake", json!(null), json!([replace_at(0, 0, "new text")])),
                { "kind": "rename", "oldUri": uri_of(&source), "newUri": uri_of(&moved) },
                { "kind": "delete", "uri": uri_of(&deleted) },
            ] } },
        ]}),
    );
    let last = TextPoint::new(1, 9);
    let main = session(&pair.platform, pair.main).unwrap();
    main.set_selection(last, 0..8);
    run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "1 code action");
    pick_code_action(&mut pair.platform, 0).unwrap();
    main.set_cursor(last);
    pair.wait_for_status("Review changes to 3 files");
    let actions = pair.project.received_of("textDocument/codeAction");
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0]["params"]["range"], range_in_line(0, 8));
    assert_eq!(actions[1]["params"]["range"], actions[0]["params"]["range"]);
    let files = edit_preview(&pair.platform);
    assert_eq!(files.len(), 3);
    assert!(
        files
            .iter()
            .any(|file| file.label.as_deref() == Some("Delete"))
    );
    assert!(
        (files.iter())
            .any(|file| file.path == moved && file.moved_from.as_deref() == Some(&*source))
    );
    assert!(
        files
            .iter()
            .any(|file| file.label.as_deref() == Some("Create")
                && file.after.as_deref() == Some("new text"))
    );
    assert!(!created.exists() && !moved.exists() && deleted.exists() && source.exists());
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Applied");
    assert_eq!(fs::read_to_string(&created).unwrap(), "new text");
    assert_eq!(fs::read_to_string(&moved).unwrap(), "greet");
    assert!(!deleted.exists() && !source.exists());
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Undid the language edit");
    assert!(!created.exists() && !moved.exists());
    assert_eq!(fs::read_to_string(deleted).unwrap(), "greet");
    assert_eq!(fs::read_to_string(source).unwrap(), "greet");
}

#[test]
fn a_code_action_opens_the_only_source_it_creates_and_undo_closes_it() {
    let mut pair = Pair::new(&[]);
    let created = pair.project.file("new.fake");
    let create = |name: &str| json!({ "kind": "create", "uri": pair.project.uri(name) });
    let text = pair.file_edit(
        "new.fake",
        json!(null),
        json!([replace_at(0, 0, "new text")]),
    );
    answering(
        &pair.project,
        &json!({ "textDocument/codeAction": [
            { "title": "One", "edit": { "documentChanges": [create("new.fake"), text] } },
            { "title": "Two", "edit": { "documentChanges": [
                create("new.fake"), create("other.fake"),
            ] } },
            { "title": "Note", "edit": { "documentChanges": [create("new.txt")] } },
        ]}),
    );
    let main = pair.main;
    let active = |pair: &Pair| pair.platform.shell().active_document().unwrap().id;
    let preview = |pair: &mut Pair, choice| {
        run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "3 code actions");
        pick_code_action(&mut pair.platform, choice).unwrap();
        pair.wait_for_status("Review changes");
    };

    // Whatever comes of the action, the navigation views follow the editor
    // again, which the count of activations tells them.
    let activations = |pair: &Pair| pair.platform.shell().document_activations();
    let expect_followed = |pair: &Pair, before| {
        assert_eq!(active(pair), main);
        assert!(activations(pair) > before);
    };

    // Cancelled, or without one source to show, the action leaves the editor.
    preview(&mut pair, 0);
    let before = activations(&pair);
    assist_event(&mut pair.platform, PreviewDecision::Cancel.into()).unwrap();
    assert!(!created.exists());
    expect_followed(&pair, before);
    for choice in [1, 2] {
        preview(&mut pair, choice);
        assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        let before = activations(&pair);
        pair.wait_for_status("Applied");
        expect_followed(&pair, before);
        run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        pair.wait_for_status("Undid the language edit");
    }
    // A file that appeared meanwhile makes the action fail.
    preview(&mut pair, 0);
    fs::write(&created, "taken").unwrap();
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    let before = activations(&pair);
    pair.wait_for_status("Cannot apply the language edit");
    expect_followed(&pair, before);
    fs::remove_file(&created).unwrap();

    let apply = |pair: &mut Pair| {
        preview(pair, 0);
        assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        settle(&mut pair.platform, "the created source opens", |platform| {
            session(platform, platform.shell().active_document().unwrap().id)
                .is_some_and(|session| session.text() == "new text")
        });
        active(pair)
    };
    let opened = apply(&mut pair);
    assert_ne!(opened, main);
    assert!(pair.platform.shell().status().starts_with("Applied"));
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Undid the language edit");
    assert!(!created.exists() && pair.platform.shell().document(opened).is_none());
    assert_eq!(active(&pair), main);

    // An undo that fails keeps the tab, however late the conflict shows.
    let opened = apply(&mut pair);
    let paused = pair.pause_change(&created);
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    paused.wait(SOON);
    fs::write(&created, "changed").unwrap();
    drop(paused);
    pair.wait_for_status("Cannot undo the language edit");
    assert_eq!(active(&pair), opened);
    assert_eq!(fs::read_to_string(&created).unwrap(), "changed");
    run(
        &mut pair.platform,
        retrowork_platform::core::COMMAND_CLOSE_DOCUMENT,
    )
    .unwrap();
    fs::remove_file(&created).unwrap();

    // Text typed into the created source is never lost to undo, even when the
    // file is already being deleted.
    let opened = apply(&mut pair);
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    edit(&mut pair.platform, opened, "new text, typed");
    pair.wait_for_status("Cannot undo the language edit");
    assert_eq!(active(&pair), opened);
    assert_eq!(fs::read_to_string(&created).unwrap(), "new text");
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    let status = pair.platform.shell().status();
    assert!(status.contains("the document changed"), "{status}");
    assert_eq!(active(&pair), opened);
    assert_eq!(pair.text(opened), "new text, typed");
}

#[test]
fn open_resource_operations_keep_dirty_text_and_undo_the_session_moves() {
    for dirty in [false, true] {
        let mut pair = Pair::new(&[]);
        let source = pair.project.file("lib.fake");
        let moved = pair.project.file("moved.fake");
        let deleted = pair.project.file("main.fake");
        let original = "fn greet() {}";
        let main_uri = uri_of(&deleted);
        let moved_uri = uri_of(&moved);
        let main_original = "greet(); greet();";
        let live = if dirty { "fn unsaved() {}" } else { original };
        let main_live = if dirty { "unsaved();" } else { main_original };
        if dirty {
            edit(&mut pair.platform, pair.lib, live);
            edit(&mut pair.platform, pair.main, main_live);
        }

        answering(
            &pair.project,
            &json!({ "textDocument/codeAction": [
            { "title": "Reorganize open sources", "edit": { "documentChanges": [
                { "kind": "rename", "oldUri": uri_of(&source), "newUri": uri_of(&moved) },
                { "kind": "delete", "uri": uri_of(&deleted) }
            ] } }
        ] }),
        );
        let offer = |pair: &mut Pair| {
            run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "1 code action");
            pick_code_action(&mut pair.platform, 0)
        };

        fs::write(&moved, "occupied").unwrap();
        offer(&mut pair).unwrap();
        settle(
            &mut pair.platform,
            "an occupied destination is refused",
            |platform| {
                platform
                    .shell()
                    .status()
                    .contains("destination already exists")
            },
        );
        assert_eq!(fs::read_to_string(&moved).unwrap(), "occupied");
        assert_eq!(pair.text(pair.lib), live);
        fs::remove_file(&moved).unwrap();

        offer(&mut pair).unwrap();
        pair.wait_for_status("Review changes to 2 files");
        let files = edit_preview(&pair.platform);
        assert!(
            files
                .iter()
                .any(|file| file.path == moved && file.after.as_deref() == Some(live))
        );
        assert!(
            files
                .iter()
                .any(|file| file.path == deleted && file.before.as_deref() == Some(main_live))
        );
        assist_event(&mut pair.platform, PreviewDecision::Cancel.into()).unwrap();
        assert!(!moved.exists());
        assert_eq!(fs::read_to_string(&source).unwrap(), original);
        assert_eq!(fs::read_to_string(&deleted).unwrap(), main_original);

        offer(&mut pair).unwrap();
        pair.wait_for_status("Review changes to 2 files");
        assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        pair.wait_for_status("Applied");
        let shell = pair.platform.shell();
        let lib = shell.document(pair.lib).unwrap();
        assert_eq!(lib.backing_file(), Some(moved.as_path()));
        assert_eq!(lib.title, "moved.fake");
        assert!(shell.document(pair.main).unwrap().backing_file().is_none());
        assert!(
            session(&pair.platform, pair.main)
                .unwrap()
                .removed_by_edit()
        );
        assert_eq!(session(&pair.platform, pair.lib).unwrap().path(), moved);
        assert_eq!(pair.text(pair.lib), live);
        assert_eq!(pair.text(pair.main), main_live);
        assert_eq!(
            session(&pair.platform, pair.lib).unwrap().status().dirty,
            dirty
        );
        assert_eq!(fs::read_to_string(&moved).unwrap(), original);
        assert!(!source.exists() && !deleted.exists());
        settle_log(
            &mut pair.platform,
            &pair.project,
            "the deleted and moved paths close on the server",
            |log| {
                let closed = |uri: &str| {
                    log.iter().any(|message| {
                        message["method"] == "textDocument/didClose"
                            && message["params"]["textDocument"]["uri"] == uri
                    })
                };
                closed(&main_uri)
                    && closed(&uri_of(&source))
                    && log.iter().any(|message| {
                        message["method"] == "textDocument/didOpen"
                            && message["params"]["textDocument"]["uri"] == moved_uri
                            && message["params"]["textDocument"]["text"] == live
                    })
            },
        );
        run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        pair.wait_for_status("Undid the language edit");
        assert!(!moved.exists());
        assert_eq!(fs::read_to_string(&source).unwrap(), original);
        assert_eq!(fs::read_to_string(&deleted).unwrap(), main_original);
        assert_eq!(session(&pair.platform, pair.lib).unwrap().path(), source);
        assert!(
            !session(&pair.platform, pair.main)
                .unwrap()
                .removed_by_edit()
        );
        assert_eq!(
            pair.platform
                .shell()
                .document(pair.main)
                .unwrap()
                .backing_file(),
            Some(deleted.as_path())
        );
        assert_eq!(pair.text(pair.lib), live);
        assert_eq!(pair.text(pair.main), main_live);

        offer(&mut pair).unwrap();
        pair.wait_for_status("Review changes to 2 files");
        assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        pair.wait_for_status("Applied");
        edit(&mut pair.platform, pair.lib, "newer text");
        run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        pair.wait_for_status("Cannot undo the language edit");
        let status = pair.platform.shell().status();
        assert!(status.contains("moved.fake"), "{status}");
        assert_eq!(pair.text(pair.lib), "newer text");
        assert_eq!(fs::read_to_string(&moved).unwrap(), original);
        assert!(!deleted.exists() && !source.exists());
    }
}

#[test]
fn closed_resource_preview_describes_the_final_disposition() {
    for delete in [true, false] {
        let mut pair = Pair::new(&[]);
        let source = pair.project.file("closed.fake");
        let middle = pair.project.file("intermediate.fake");
        let destination = pair.project.file("destination.fake");
        let original = "greet\nsecond line\n";
        fs::write(&source, original).unwrap();
        let last = if delete {
            json!({ "kind": "delete", "uri": uri_of(&middle) })
        } else {
            json!({ "kind": "rename", "oldUri": uri_of(&middle), "newUri": uri_of(&destination) })
        };
        answering(
            &pair.project,
            &json!({ "textDocument/codeAction": [
                { "title": "Reorganize", "edit": { "documentChanges": [
                    { "kind": "rename", "oldUri": uri_of(&source), "newUri": uri_of(&middle) },
                    last
                ] } }
            ] }),
        );
        let confirm = |pair: &mut Pair, decision: PreviewDecision| {
            run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "1 code action");
            pick_code_action(&mut pair.platform, 0).unwrap();
            pair.wait_for_status("Review changes to 1 file");
            let preview = edit_preview(&pair.platform);
            let [file] = &preview[..] else {
                panic!("{preview:?}")
            };
            assert_eq!(file.before.as_deref(), Some(original));
            if delete {
                assert_eq!((&file.path, &file.moved_from), (&source, &None));
                assert_eq!(file.label.as_deref(), Some("Delete"));
                assert_eq!(file.after, None);
            } else {
                let moved = (&file.path, &file.moved_from);
                assert_eq!(moved, (&destination, &Some(source.clone())));
                assert_eq!(file.label, None);
                assert_eq!(file.after.as_deref(), Some(original));
            }
            assert_eq!(fs::read_to_string(&source).unwrap(), original);
            assert!(!middle.exists() && !destination.exists());
            assist_event(&mut pair.platform, decision.into()).unwrap();
        };

        confirm(&mut pair, PreviewDecision::Cancel);
        assert_eq!(fs::read_to_string(&source).unwrap(), original);
        assert!(!middle.exists() && !destination.exists());

        confirm(&mut pair, PreviewDecision::Apply);
        pair.wait_for_status("Applied");
        assert!(!source.exists() && !middle.exists());
        if delete {
            assert!(!destination.exists());
        } else {
            assert_eq!(fs::read_to_string(&destination).unwrap(), original);
        }
        run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        pair.wait_for_status("Undid the language edit");
        assert_eq!(fs::read_to_string(&source).unwrap(), original);
        assert!(!middle.exists() && !destination.exists());
    }
}

#[test]
fn chained_moves_keep_the_open_session_at_the_final_destination() {
    for recreate_middle in [false, true] {
        let mut pair = Pair::new(&[]);
        let source = pair.project.file("lib.fake");
        let middle = pair.project.file("intermediate.fake");
        let destination = pair.project.file("destination.fake");
        let saved = "fn greet() {}";
        let draft = "fn unsaved() {}";
        let new_middle = "an unrelated file";
        edit(&mut pair.platform, pair.lib, draft);
        let original_session = session(&pair.platform, pair.lib).unwrap();
        let mut operations = vec![
            json!({ "kind": "rename", "oldUri": uri_of(&source), "newUri": uri_of(&middle) }),
            json!({ "kind": "rename", "oldUri": uri_of(&middle), "newUri": uri_of(&destination) }),
        ];
        if recreate_middle {
            operations.extend([
                json!({ "kind": "create", "uri": uri_of(&middle) }),
                pair.file_edit(
                    "intermediate.fake",
                    json!(null),
                    json!([replace_at(0, 0, new_middle)]),
                ),
            ]);
        }
        answering(
            &pair.project,
            &json!({ "textDocument/codeAction": [
            { "title": "Move twice", "edit": { "documentChanges": operations } }
        ] }),
        );
        run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "1 code action");
        pick_code_action(&mut pair.platform, 0).unwrap();
        let count = 1 + usize::from(recreate_middle);
        pair.wait_for_status(&format!("Review changes to {}", counted(count, "file")));
        let files = edit_preview(&pair.platform);
        assert_eq!(files.len(), count);
        assert!(files.iter().any(|file| file.path == destination
            && file.moved_from.as_deref() == Some(&*source)
            && file.after.as_deref() == Some(draft)));
        assert_eq!(fs::read_to_string(&source).unwrap(), saved);
        assert!(!middle.exists() && !destination.exists());

        assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        pair.wait_for_status("Applied");
        assert!(!source.exists());
        assert_eq!(fs::read_to_string(&destination).unwrap(), saved);
        assert_eq!(original_session.path(), destination);
        assert_eq!(pair.text(pair.lib), draft);
        assert!(original_session.status().dirty);
        assert_eq!(session(&pair.platform, pair.lib).unwrap(), original_session);
        if recreate_middle {
            assert_eq!(fs::read_to_string(&middle).unwrap(), new_middle);
            let reopened = open(&mut pair.platform, &middle);
            assert_ne!(reopened, pair.lib);
            assert_eq!(pair.text(reopened), new_middle);
            pair.platform.close_document(reopened);
        } else {
            assert!(!middle.exists());
        }
        run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        pair.wait_for_status("Undid the language edit");
        assert!(!middle.exists() && !destination.exists());
        assert_eq!(fs::read_to_string(&source).unwrap(), saved);
        assert_eq!(original_session.path(), source);
        assert_eq!(pair.text(pair.lib), draft);
        assert!(original_session.status().dirty);
    }
}

#[test]
fn a_recreated_path_opens_apart_from_the_deleted_draft() {
    let mut pair = Pair::new(&[]);
    let former = pair.project.file("lib.fake");
    let copy = pair.project.file("draft.fake");
    let draft = "unsaved edits";
    let replacement = "independently recreated";
    edit(&mut pair.platform, pair.lib, draft);
    answering(
        &pair.project,
        &json!({ "textDocument/codeAction": [
        { "title": "Delete source", "edit": { "documentChanges": [
            { "kind": "delete", "uri": uri_of(&former) }
        ] } }
    ] }),
    );
    run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "1 code action");
    pick_code_action(&mut pair.platform, 0).unwrap();
    pair.wait_for_status("Review changes to 1 file");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Applied");
    assert!(!former.exists());
    let detached = session(&pair.platform, pair.lib).unwrap();
    assert_eq!(detached.path(), former);
    assert!(detached.backing_path().is_none());
    assert_ne!(
        pair.platform.shell().document(pair.lib).unwrap().resource,
        former.to_str().unwrap()
    );

    fs::write(&former, replacement).unwrap();
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Cannot undo the language edit");
    assert!(
        pair.platform
            .shell()
            .status()
            .contains(former.to_str().unwrap())
    );
    assert_eq!(pair.text(pair.lib), draft);
    assert_eq!(fs::read_to_string(&former).unwrap(), replacement);
    let reopened = open(&mut pair.platform, &former);
    assert_ne!(reopened, pair.lib);
    assert_eq!(pair.text(reopened), replacement);
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Cannot undo the language edit");
    let status = pair.platform.shell().status();
    assert!(status.contains(former.to_str().unwrap()), "{status}");
    assert_eq!(pair.text(pair.lib), draft);
    assert_eq!(pair.text(reopened), replacement);
    assert_eq!(fs::read_to_string(&former).unwrap(), replacement);

    pair.platform.activate_document(pair.lib);
    pair.platform
        .execute(
            &CommandId::literal(retrowork_editor::COMMAND_SAVE_AS),
            Some(&json!({ "path": copy })),
        )
        .unwrap();
    settle(
        &mut pair.platform,
        "the detached draft is saved under its new name",
        |_| detached.backing_path().as_deref() == Some(copy.as_path()),
    );
    assert_eq!(fs::read_to_string(&copy).unwrap(), draft);
    assert_eq!(fs::read_to_string(&former).unwrap(), replacement);
    assert_eq!(pair.text(reopened), replacement);
}

#[test]
fn late_disk_conflicts_preserve_external_work_and_skip_apply_and_undo_buffer_commits() {
    for forward in [true, false] {
        let mut pair = Pair::new(&[]);
        let first = pair.project.file("closed.fake");
        let middle = pair.project.file("middle.fake");
        let last = pair.project.file("other-package/closed.fake");
        fs::write(&middle, "greet").unwrap();
        pair.answer_rename(json!({ "changes": {
            pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
            uri_of(&first): [replace_at(0, 5, "hello")],
            uri_of(&middle): [replace_at(0, 5, "hello")],
            uri_of(&last): [replace_at(0, 5, "hello")],
        }}));
        pair.rename("hello").unwrap();
        pair.wait_for_status("Review changes to 4 files");
        if !forward {
            assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
            pair.wait_for_status("Renamed");
        }
        let (before, published) = if forward {
            ("greet", "hello")
        } else {
            ("hello", "greet")
        };
        let buffer = pair.text(pair.main);
        let paused = pair.pause_change(&last);
        if forward {
            assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
        } else {
            run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        }
        paused.wait(SOON);
        assert_eq!(fs::read_to_string(&first).unwrap(), published);
        let external = "other";
        if forward {
            fs::write(&first, external).unwrap();
        } else {
            let replaced = pair.project.file("external.fake");
            fs::write(&replaced, external).unwrap();
            fs::rename(&replaced, &first).unwrap();
        }
        drop(paused);
        pair.wait_for_status(if forward {
            "Cannot apply the language edit"
        } else {
            "Cannot undo the language edit"
        });
        assert!(
            pair.platform
                .shell()
                .status()
                .contains(first.to_str().unwrap())
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), external);
        assert_eq!(fs::read_to_string(&middle).unwrap(), before);
        assert_eq!(fs::read_to_string(&last).unwrap(), before);
        assert_eq!(pair.text(pair.main), buffer);
    }
}

#[test]
fn a_fake_server_edit_rolls_back_written_files_and_retries_after_a_write_failure() {
    let mut pair = Pair::new(&[]);
    let first = pair.project.file("closed.fake");
    let second = pair.project.file("other-package/closed.fake");
    pair.answer_rename(json!({ "changes": {
        pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
        uri_of(&first): [replace_at(0, 5, "hello")],
        uri_of(&second): [replace_at(0, 5, "hello")],
    }}));
    pair.rename("hello").unwrap();
    pair.wait_for_status("Review changes to 3 files");
    let paused = pair.pause_change(&second);
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    paused.wait(SOON);
    assert_eq!(fs::read_to_string(&first).unwrap(), "hello");
    paused.fail(std::io::Error::other("injected write failure"));
    pair.wait_for_status("Cannot apply the language edit");
    assert!(
        pair.platform
            .shell()
            .status()
            .contains("other-package/closed.fake")
    );
    assert_eq!(pair.text(pair.main), "greet(); greet();");
    assert_eq!(fs::read_to_string(&first).unwrap(), "greet");
    assert_eq!(fs::read_to_string(&second).unwrap(), "greet");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Renamed");
    assert_eq!(pair.text(pair.main), "hello(); greet();");
    assert_eq!(fs::read_to_string(&first).unwrap(), "hello");
    assert_eq!(fs::read_to_string(&second).unwrap(), "hello");
}

#[test]
fn an_invalid_rename_changes_no_file() {
    let mut pair = Pair::new(&[]);
    let good_main =
        |pair: &Pair| pair.file_edit("main.fake", json!(1), json!([replace_at(0, 5, "hello")]));

    // The second file's version is not the one the server had.
    let main = good_main(&pair);
    let lib = pair.file_edit("lib.fake", json!(7), json!([replace_at(3, 8, "hello")]));
    assert_refused(
        &mut pair,
        json!({ "documentChanges": [main, lib] }),
        "the edit is for version 7 of lib.fake, which is not the version the server had",
    );

    // A range outside the text, two overlapping changes, a file the user has
    // missing and edits to files that are not text.
    let main = good_main(&pair);
    let lib = pair.file_edit(
        "lib.fake",
        json!(1),
        json!([{
        "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 4, "character": 1 } },
        "newText": "x" }]),
    );
    assert_refused(
        &mut pair,
        json!({ "documentChanges": [main, lib] }),
        "the edit of lib.fake is invalid: a range is past the end of the text",
    );
    let main = good_main(&pair);
    let lib = pair.file_edit(
        "lib.fake",
        json!(1),
        json!([replace_at(3, 8, "a"), replace_at(5, 9, "b")]),
    );
    assert_refused(
        &mut pair,
        json!({ "documentChanges": [main, lib] }),
        "the edit of lib.fake is invalid: two changes overlap",
    );
    let main = good_main(&pair);
    let lib = pair.file_edit(
        "lib.fake",
        json!(1),
        json!([{ "range": { "start": { "line": 0, "character": 5 },
                            "end": { "line": 0, "character": 3 } }, "newText": "a" }]),
    );
    assert_refused(
        &mut pair,
        json!({ "documentChanges": [main, lib] }),
        "the edit of lib.fake is invalid: a range ends before it starts",
    );
    let main = good_main(&pair);
    let closed = pair.file_edit(
        "missing.fake",
        json!(null),
        json!([replace_at(0, 5, "hello")]),
    );
    assert_refused(
        &mut pair,
        json!({ "documentChanges": [main, closed] }),
        "the edit of missing.fake is invalid: the file does not exist",
    );
    let main = good_main(&pair);
    let twice = good_main(&pair);
    assert_refused(
        &mut pair,
        json!({ "documentChanges": [main, twice] }),
        "the edit of main.fake is invalid: it names the file twice",
    );
    let main = good_main(&pair);
    let create = json!({ "kind": "create", "uri": pair.project.uri("closed.fake"), "options": {"overwrite": true} });
    let closed = pair.project.file("closed.fake");
    assert_refused(
        &mut pair,
        json!({ "documentChanges": [main, create] }),
        &format!(
            "the edit of {} is invalid: destination already exists",
            closed.display()
        ),
    );
    assert_refused(
        &mut pair,
        json!({ "changes": { "https://example.com/x": [replace_at(0, 1, "x")] } }),
        "the edit changes something that is not a file, which is not supported",
    );
    assert_refused(&mut pair, json!(null), "there is nothing to rename here");
    assert_refused(
        &mut pair,
        json!("nonsense"),
        "the server sent an invalid answer",
    );
}

#[test]
fn a_rename_is_refused_when_any_file_changed_after_the_server_was_asked() {
    // The fake answers when the next change arrives.
    let mut pair = Pair::new(&["--defer-answers"]);
    pair.answer_rename(json!({ "changes": {
        pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
        pair.project.uri("lib.fake"): [replace_at(3, 8, "hello")],
    }}));
    pair.rename("hello").unwrap();
    settle_log(
        &mut pair.platform,
        &pair.project,
        "the first rename was sent",
        |log| {
            log.iter()
                .any(|message| message["method"] == "textDocument/rename")
        },
    );
    // The other file is edited while the answer is on its way.
    let lib = pair.lib;
    edit(&mut pair.platform, lib, "fn greet() {} // edited");
    pair.wait_for_status("Rename Symbol: lib.fake changed after the language server was asked");
    assert_eq!(
        pair.texts(),
        ["greet(); greet();", "fn greet() {} // edited"]
    );

    // The document asked about was edited: the answer is outdated.
    pair.rename("hello").unwrap();
    settle_log(
        &mut pair.platform,
        &pair.project,
        "the second rename was sent",
        |log| {
            log.iter()
                .filter(|message| message["method"] == "textDocument/rename")
                .count()
                == 2
        },
    );
    let main = pair.main;
    edit(&mut pair.platform, main, "greet(); greet(); // edited");
    pair.wait_for_status("Rename Symbol: the document changed before the language server answered");
    assert_eq!(
        pair.texts(),
        ["greet(); greet(); // edited", "fn greet() {} // edited"]
    );
}

#[test]
fn a_language_edit_is_not_undone_after_one_of_its_files_changed() {
    let mut pair = Pair::new(&[]);
    pair.answer_rename(json!({ "changes": {
        pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
        pair.project.uri("lib.fake"): [replace_at(3, 8, "hello")],
    }}));
    pair.rename("hello").unwrap();
    pair.wait_for_status("Review changes to ");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();

    // The user types in one file; undoing the rename elsewhere would leave
    // a mix, so nothing is undone.
    let lib = pair.lib;
    let refuse_undo = |pair: &mut Pair| {
        run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
        let status = pair.platform.shell().status();
        assert!(
            status.contains("lib.fake: the document changed"),
            "{status}"
        );
    };
    edit(&mut pair.platform, lib, "fn hello() {} // typed");
    refuse_undo(&mut pair);
    assert_eq!(
        pair.texts(),
        ["hello(); greet();", "fn hello() {} // typed"]
    );

    // Typing the text back does not help: the document has changed since.
    edit(&mut pair.platform, lib, "fn hello() {}");
    refuse_undo(&mut pair);
}

#[test]
fn code_actions_list_what_the_server_can_do_and_apply_when_picked() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "one bad").unwrap();
    let uri = project.uri("main.fake");
    let answers = json!({ "textDocument/codeAction": [
        { "title": "Fix bad", "kind": "quickfix",
          "edit": { "changes": { uri.clone(): [replace_at(4, 7, "good")] } } },
        { "title": "Run a server command", "command": { "title": "x", "command": "y" } },
        { "title": "Disabled", "disabled": { "reason": "no" },
          "edit": { "changes": { uri: [replace_at(0, 3, "two")] } } },
        { "title": "Move the file", "edit": { "documentChanges": [
            { "kind": "create", "uri": project.uri("new.fake") }] } },
    ]});
    let mut flags = answering(&project, &answers);
    flags.push("--diagnose".into());
    let mut platform = platform_with_flags(&project, &flags);
    let id = open_ready(&mut platform, &project);
    settle(&mut platform, "diagnostics", |platform| {
        !shown(platform, id).is_empty()
    });
    session(&platform, id)
        .unwrap()
        .set_cursor(TextPoint::new(1, 6));

    run_until(
        &mut platform,
        COMMAND_CODE_ACTIONS,
        "2 code actions at `bad` (1 not available here) (1 more",
    );
    assert_eq!(offered(&platform), ["Fix bad", "Move the file", "Disabled"]);
    // One that the server does not allow says why, and leaves the list open.
    let rows = &platform.shell().source_choices().unwrap().rows;
    assert!(rows[2].unavailable && !rows[1].unavailable);
    assert_eq!(rows[2].detail, "no");
    pick_code_action(&mut platform, 2).unwrap();
    assert_eq!(platform.shell().status(), "`Disabled`: no");
    assert!(platform.shell().source_choices().is_some());
    let sent = &project.received_of("textDocument/codeAction")[0]["params"];
    assert_eq!(
        sent["range"],
        json!({
        "start": { "line": 0, "character": 5 }, "end": { "line": 0, "character": 5 } })
    );
    assert_eq!(sent["context"]["diagnostics"].as_array().unwrap().len(), 1);
    assert_eq!(sent["context"]["diagnostics"][0]["message"], "`bad` found");
    assert_eq!(sent["context"]["diagnostics"][0]["severity"], 1);
    assert_eq!(session(&platform, id).unwrap().text(), "one bad");

    let presentation = platform.shell().source_choices().unwrap().presentation;
    assist_event(&mut platform, SourceChoiceEvent::Dismiss.into()).unwrap();
    assert!(platform.shell().source_choices().is_none());
    run_until(&mut platform, COMMAND_CODE_ACTIONS, "2 code actions");
    assist_event(
        &mut platform,
        SourceChoiceEvent::Accept {
            presentation,
            row: 0,
        }
        .into(),
    )
    .unwrap();
    assert!(platform.shell().source_choices().is_some());
    pick_code_action(&mut platform, 0).unwrap();
    assert_eq!(session(&platform, id).unwrap().text(), "one good");
    assert_eq!(platform.shell().status(), "Applied `Fix bad` in 1 file");
    // Activating a heading or something that is not listed does nothing.
    assist_event(&mut platform, ViewEvent::TreeActivate("summary".into())).unwrap();
    assist_event(&mut platform, ViewEvent::TreeActivate("choice:9".into())).unwrap();
    assist_event(&mut platform, ViewEvent::RowSelect(0)).unwrap();
}

#[test]
fn the_change_of_an_action_is_computed_when_it_is_chosen() {
    const RESOLVE: &str = "codeAction/resolve";
    let mut pair = Pair::with_answers(&json!({ RESOLVE: {} }));
    let closed = pair.project.file("closed.fake");
    let action = |title: &str| json!({ "title": title, "kind": "refactor", "data": title });
    let changed = |title: &str, uri: String| {
        let mut action = action(title);
        action["edit"] = json!({ "changes": { uri: [replace_at(0, 5, "hello")] } });
        action
    };
    answering(
        &pair.project,
        &json!({
            // The same title and kind do not matter: each action has its own data.
            "textDocument/codeAction": [
                action("Here"), action("Elsewhere"), action("Elsewhere"), action("Nothing"),
            ],
            RESOLVE: {
                "Here": changed("Here", pair.project.uri("main.fake")),
                "Elsewhere": changed("Elsewhere", uri_of(&closed)),
                "Nothing": action("Nothing"),
            },
        }),
    );
    let capabilities = &pair.project.received_of("initialize")[0]["params"]["capabilities"];
    let support = &capabilities["textDocument"]["codeAction"];
    assert_eq!(support["resolveSupport"]["properties"], json!(["edit"]));
    assert_eq!(support["dataSupport"], true);

    let choose = |pair: &mut Pair, row| {
        run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "4 code actions");
        pick_code_action(&mut pair.platform, row).unwrap();
    };
    run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "4 code actions");
    assert!(pair.project.received_of(RESOLVE).is_empty());
    choose(&mut pair, 0);
    pair.wait_for_status("Applied `Here` in 1 file");
    assert_eq!(
        pair.project.received_of(RESOLVE)[0]["params"],
        action("Here")
    );
    assert_eq!(pair.text(pair.main), "hello(); greet();");
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(pair.text(pair.main), "greet(); greet();");

    // The server computes the change of a closed file with its text.
    choose(&mut pair, 2);
    pair.wait_for_status("Review changes to 1 file");
    assert_eq!(pair.project.received_of(RESOLVE).len(), 3);
    assert!(
        (pair.project.received_of("textDocument/didOpen").iter())
            .any(|open| open["params"]["textDocument"]["uri"] == uri_of(&closed))
    );
    assert_eq!(fs::read_to_string(&closed).unwrap(), "greet");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Applied `Elsewhere` in 1 file");
    assert_eq!(fs::read_to_string(&closed).unwrap(), "hello");
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Undid");
    assert_eq!(fs::read_to_string(&closed).unwrap(), "greet");

    choose(&mut pair, 3);
    pair.wait_for_status("Code Actions: `Nothing` was not applied: the server did not say");
}

/// The answers of the client to the changes that the server asked for.
fn edit_answers(project: &Project, id: &str) -> Vec<Value> {
    (project.received().into_iter())
        .filter(|message| message["id"] == id)
        .map(|message| message["result"].clone())
        .collect()
}

#[test]
fn a_command_changes_files_like_any_action() {
    const EXECUTE: &str = "workspace/executeCommand";
    let commands = json!({ EXECUTE: {
        "fake.here": [], "fake.twice": [], "fake.files": [], "fake.nothing": [],
        "fake.stale": [],
    } });
    let mut pair = Pair::with_answers(&commands);
    let closed = pair.project.file("closed.fake");
    let created = pair.project.file("new.fake");
    let changes = |uri: String, edit| json!({ "changes": { uri: [edit] } });
    let main = pair.project.uri("main.fake");
    let command = |name: &str| json!({ "title": name, "command": name, "arguments": [7] });
    // As gopls does, some name an empty edit beside the command.
    let action = |name: &str| json!({ "title": name, "edit": {}, "command": command(name) });
    let mut both = action("fake.here");
    both["title"] = json!("Both");
    both["edit"] = changes(main.clone(), replace_at(9, 14, "later"));
    answering(
        &pair.project,
        &json!({
            "textDocument/codeAction": [
                command("fake.here"), action("fake.twice"), action("fake.files"),
                action("fake.nothing"), action("fake.stale"), both,
            ],
            EXECUTE: {
                "fake.here": [changes(main.clone(), replace_at(0, 5, "hello"))],
                "fake.twice": [
                    changes(main.clone(), replace_at(0, 5, "one")),
                    changes(main.clone(), replace_at(0, 3, "two")),
                ],
                "fake.files": [{ "documentChanges": [
                    pair.file_edit("closed.fake", json!(0), json!([replace_at(0, 5, "hello")])),
                    { "kind": "create", "uri": uri_of(&created) },
                    pair.file_edit("new.fake", json!(0), json!([replace_at(0, 0, "new")])),
                ] }],
                "fake.nothing": [],
                "fake.stale": [changes(main.clone(), json!({ "range": range(9, 0), "newText": "x" }))],
            },
        }),
    );
    let choose = |pair: &mut Pair, row| {
        run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "6 code actions");
        pick_code_action(&mut pair.platform, row).unwrap();
    };
    let applied = |pair: &mut Pair, count: usize| {
        settle(&mut pair.platform, "the server heard of it", |_| {
            edit_answers(&pair.project, "edit").len() == count
        });
        edit_answers(&pair.project, "edit")[count - 1].clone()
    };
    let original = "greet(); greet();";

    // A change of the file in front is made at once, and one undo takes it back.
    choose(&mut pair, 0);
    pair.wait_for_status("Applied `fake.here` in 1 file");
    let sent = &pair.project.received_of(EXECUTE)[0]["params"];
    assert_eq!(
        (&sent["command"], &sent["arguments"]),
        (&json!("fake.here"), &json!([7]))
    );
    assert_eq!(pair.text(pair.main), "hello(); greet();");
    assert_eq!(applied(&mut pair, 1), json!({ "applied": true }));
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(pair.text(pair.main), original);

    // The second change counts on the first.
    choose(&mut pair, 1);
    assert_eq!(applied(&mut pair, 3), json!({ "applied": true }));
    assert_eq!(pair.text(pair.main), "two(); greet();");
    edit(&mut pair.platform, pair.main, original);

    // The user decides about closed files, and the server waits for that.
    choose(&mut pair, 2);
    pair.wait_for_status("Review changes to 2 files");
    assert_eq!(edit_answers(&pair.project, "edit").len(), 3);
    assist_event(&mut pair.platform, PreviewDecision::Cancel.into()).unwrap();
    assert_eq!(pair.platform.shell().status(), "Language edit cancelled");
    assert_eq!(applied(&mut pair, 4)["applied"], false);
    choose(&mut pair, 2);
    assert_eq!(
        pair.platform.shell().status(),
        "`fake.files`: reading the workspace…"
    );
    pair.wait_for_status("Review changes to 2 files");
    assert_eq!(fs::read_to_string(&closed).unwrap(), "greet");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    pair.wait_for_status("Applied `fake.files` in 2 files");
    assert_eq!(applied(&mut pair, 5), json!({ "applied": true }));
    assert_eq!(fs::read_to_string(&closed).unwrap(), "hello");
    assert_eq!(fs::read_to_string(&created).unwrap(), "new");
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    pair.wait_for_status("Undid the language edit in 2 files");
    assert_eq!(fs::read_to_string(&closed).unwrap(), "greet");
    assert!(!created.exists());

    // A command need not change anything, and may ask for what cannot be done.
    choose(&mut pair, 3);
    pair.wait_for_status("Ran `fake.nothing`");
    choose(&mut pair, 4);
    pair.wait_for_status("Code Actions: `fake.stale` was not applied: ");
    assert_eq!(applied(&mut pair, 6)["applied"], false);
    assert_eq!(pair.text(pair.main), original);

    // The command of an action comes after its own change.
    choose(&mut pair, 5);
    pair.wait_for_status("Applied `Both` in 1 file");
    assert_eq!(applied(&mut pair, 7), json!({ "applied": true }));
    assert_eq!(pair.text(pair.main), "hello(); later();");

    // Nothing is changed that the user has not asked for.
    let unasked = json!({ "edit": changes(main.clone(), replace_at(0, 5, "sneaky")) });
    server_control(&mut pair.platform, pair.main, "fake/edit", unasked);
    settle(&mut pair.platform, "the refusal", |_| {
        !edit_answers(&pair.project, "unasked").is_empty()
    });
    assert_eq!(edit_answers(&pair.project, "unasked")[0]["applied"], false);
    assert_eq!(pair.text(pair.main), "hello(); later();");
}

#[test]
fn what_the_compiler_suggests_for_the_line_is_the_first_code_action() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "one bad\nlast").unwrap();
    let action = json!({ "title": "Fix bad", "kind": "quickfix", "edit": { "changes": {
        project.uri("main.fake"): [replace_at(4, 7, "good")]
    } } });
    let answers = json!({ "textDocument/codeAction": [action] });
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let id = open_ready(&mut platform, &project);
    let source = session(&platform, id).unwrap();
    let fix = Fix {
        title: "count on: `two`".into(),
        parts: vec![FixPart {
            start: TextPoint::new(1, 1),
            end: TextPoint::new(1, 4),
            lines: vec!["one bad".into()],
            text: "two".into(),
        }],
    };
    source.set_saved_diagnostics(vec![Diagnostic {
        start: TextPoint::new(1, 1),
        end: TextPoint::new(1, 4),
        severity: Severity::Error,
        message: "wrong number".into(),
        source: "compiler".into(),
        details: Arc::new(DiagnosticDetails {
            fixes: vec![fix],
            ..DiagnosticDetails::default()
        }),
    }]);

    source.set_cursor(TextPoint::new(2, 1));
    run_until(&mut platform, COMMAND_CODE_ACTIONS, "1 code action");
    source.set_cursor(TextPoint::new(1, 6));
    run_until(&mut platform, COMMAND_CODE_ACTIONS, "2 code actions");
    assert_eq!(offered(&platform), ["count on: `two`", "Fix bad"]);
    pick_code_action(&mut platform, 0).unwrap();
    assert_eq!(source.text(), "two bad\nlast");
    run(&mut platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(source.text(), "one bad\nlast");
}

#[test]
fn code_actions_include_only_diagnostics_in_the_selected_range() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "abcdefghijkl").unwrap();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let diagnostics = [
        (0, 4, "ends at selection start"),
        (8, 10, "starts at selection end"),
        (3, 6, "overlaps selection"),
        (4, 4, "point at selection start"),
        (6, 6, "point in selection"),
        (8, 8, "point at selection end"),
    ]
    .map(|(start, end, message)| {
        json!({
            "range": range_in_line(start, end),
            "message": message,
        })
    });
    publish(
        &mut platform,
        id,
        json!({ "uri": project.uri("main.fake"), "diagnostics": diagnostics }),
    );
    assert_eq!(shown(&platform, id).len(), diagnostics.len());
    session(&platform, id)
        .unwrap()
        .set_selection(TextPoint::new(1, 5), 4..8);

    run_until(&mut platform, COMMAND_CODE_ACTIONS, "No code actions");
    let requests = project.received_of("textDocument/codeAction");
    let context = &requests[0]["params"]["context"];
    let messages: Vec<_> = context["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| diagnostic["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        messages,
        [
            "overlaps selection",
            "point at selection start",
            "point in selection",
        ]
    );
}

#[test]
fn code_actions_send_selection_and_caret_after_a_lone_carriage_return() {
    let project = Project::new();
    let prefix = "fn main() {\r    ";
    let statements = "let x = 1; println!(\"{x}\");";
    let source = format!("{prefix}{statements}\n}}\n");
    fs::write(project.file("main.fake"), &source).unwrap();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    let start = prefix.len();
    let end = start + statements.len();
    let cursor = TextPoint::new(1, start + 1);
    publish(
        &mut platform,
        id,
        json!({
            "uri": project.uri("main.fake"),
            "diagnostics": [{
                "range": {
                    "start": { "line": 1, "character": 4 },
                    "end": { "line": 1, "character": 7 }
                },
                "message": "on the selected line"
            }]
        }),
    );

    for (index, (bytes, end_column)) in [(start..end, 4 + statements.len()), (start..start, 4)]
        .into_iter()
        .enumerate()
    {
        session.set_selection(cursor, bytes);
        run_until(
            &mut platform,
            COMMAND_CODE_ACTIONS,
            "No code actions at `let`",
        );
        let requests = project.received_of("textDocument/codeAction");
        let params = &requests[index]["params"];
        assert_eq!(
            params["range"],
            json!({
                "start": { "line": 1, "character": 4 },
                "end": { "line": 1, "character": end_column }
            })
        );
        assert_eq!(
            params["context"]["diagnostics"][0]["message"],
            "on the selected line"
        );
    }
}

#[test]
fn code_actions_encode_the_selected_range_and_discard_a_delayed_answer_after_editing() {
    for (encoding, start, end) in [("", 3, 8), ("--utf32", 2, 6)] {
        let project = Project::new();
        let source = "🦀 bad🦀";
        let edited = "🦀 bad🦀!";
        fs::write(project.file("main.fake"), source).unwrap();
        let uri = project.uri("main.fake");
        let mut flags = answering(
            &project,
            &json!({ "textDocument/codeAction": [
                { "title": "Fix selection",
                  "edit": { "changes": { uri.clone(): [replace_at(start, end, "good")] } } }
            ]}),
        );
        flags.push("--defer-answers".into());
        if !encoding.is_empty() {
            flags.push(encoding.into());
        }
        let mut platform = platform_with_flags(&project, &flags);
        let id = open_ready(&mut platform, &project);
        let session = session(&platform, id).unwrap();
        let first = TextPoint::new(1, 3);
        session.set_selection(first, "🦀 ".len()..source.len());
        assert_eq!(assistance_requests(&project), 0);

        execute(&mut platform, COMMAND_CODE_ACTIONS);
        settle_log(&mut platform, &project, "the code action was sent", |log| {
            log.iter()
                .any(|message| message["method"] == "textDocument/codeAction")
        });
        let sent = &project.received_of("textDocument/codeAction")[0]["params"];
        assert_eq!(sent["textDocument"]["uri"], uri);
        assert_eq!(
            sent["range"],
            json!({
                "start": { "line": 0, "character": start },
                "end": { "line": 0, "character": end },
            })
        );
        assert_eq!(sent["context"]["triggerKind"], 1);

        // The server sends its held edit in response to this change.
        edit(&mut platform, id, edited);
        settle(
            &mut platform,
            "the stale code action is refused",
            |platform| {
                platform.shell().status()
                    == "Code Actions: the document changed before the language server answered"
            },
        );
        assert!(assistance(&platform).is_empty());
        assert!(platform.shell().source_choices().is_none());
        assert_eq!(session.text(), edited);
        assert_eq!(session.selection(), None);
        assert_eq!(assistance_requests(&project), 1);
    }
}

#[test]
fn a_code_action_applies_after_the_same_text_was_opened_again() {
    const METHOD: &str = "textDocument/codeAction";
    const OPEN: &str = "textDocument/didOpen";
    let project = Project::new();
    fs::write(project.file("main.fake"), "one bad").unwrap();
    let mut platform = project.platform(&["--keep-answers"]);
    let id = open_ready(&mut platform, &project);
    let session = session(&platform, id).unwrap();
    let wait_for = |platform: &mut Platform, method: &str, count: usize| {
        settle(platform, method, |_| {
            project.received_of(method).len() == count
        });
        project.received_of(method)[count - 1].clone()
    };
    session.set_cursor(TextPoint::new(1, 6));
    execute(&mut platform, COMMAND_CODE_ACTIONS);
    let asked = wait_for(&mut platform, METHOD, 1)["id"].clone();

    // At the end of its work the server gets its documents once more, and gives
    // up on what it was asked before.
    let at_rest = json!({ "health": "ok", "quiescent": true, "message": null });
    server_control(&mut platform, id, "fake/server-status", at_rest);
    let opened = wait_for(&mut platform, OPEN, 2)["params"]["textDocument"].clone();
    assert_eq!(opened["text"], "one bad");
    let interrupted = json!({ "id": asked, "errorCode": -32801, "error": "content modified" });
    server_control(&mut platform, id, "fake/reply", interrupted);
    assert_eq!(wait_for(&mut platform, METHOD, 2)["id"], asked);
    let edit = json!({
        "textDocument": { "uri": opened["uri"], "version": opened["version"] },
        "edits": [replace_at(4, 7, "good")],
    });
    let action = json!({ "title": "Fix bad", "edit": { "documentChanges": [edit] } });
    let answer = json!({ "id": asked, "result": [action] });
    server_control(&mut platform, id, "fake/reply", answer);
    assert_eq!(offered(&platform), ["Fix bad"]);
    pick_code_action(&mut platform, 0).unwrap();
    assert_eq!(session.text(), "one good");
}

#[test]
fn files_of_another_server_change_only_while_they_have_no_unsaved_edits() {
    let project = Project::new();
    let lib = other_project(&project).join("lib.fake");
    fs::write(project.file("main.fake"), "greet();").unwrap();
    let uri = (project.uri("main.fake"), uri_of(&lib));
    let answers = json!({ "textDocument/rename": { "changes": {
        uri.0: [replace_at(0, 5, "hello")],
        uri.1: [replace_at(0, 5, "1st")],
    }}});
    let mut platform = platform_with_flags(&project, &answering(&project, &answers));
    let main = open_ready(&mut platform, &project);
    let other = open(&mut platform, &lib);
    platform.activate_document(main);
    session(&platform, main)
        .unwrap()
        .set_cursor(TextPoint::new(1, 2));
    let text = |platform: &Platform, id| session(platform, id).unwrap().text().to_string();

    // The other server reads its files from disk, which a clean document
    // still matches: the rename reaches it.
    rename(&mut platform, "hello").unwrap();
    settle(&mut platform, "the rename", |platform| {
        platform.shell().status().starts_with("Review changes to ")
    });
    assist_event(&mut platform, PreviewDecision::Apply.into()).unwrap();
    assert_eq!(text(&platform, main), "hello();");
    assert_eq!(text(&platform, other), "1st\nsecond\n  third");
    run(&mut platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(text(&platform, other), "first\nsecond\n  third");

    // With edits it has not been sent, the server's answer cannot fit.
    edit(&mut platform, other, "typed");
    platform.activate_document(main);
    rename(&mut platform, "hello").unwrap();
    settle(&mut platform, "the refusal", |platform| {
        platform
            .shell()
            .status()
            .ends_with("lib.fake has unsaved changes that the language server does not have")
    });
    assert_eq!(text(&platform, main), "greet();");
    assert_eq!(text(&platform, other), "typed");
}

#[test]
fn a_range_that_splits_a_character_changes_no_file() {
    let mut pair = Pair::new(&[]);
    // The rocket takes two UTF-16 units; the range ends between them.
    let lib = pair.lib;
    edit(&mut pair.platform, lib, "🚀x");
    let revisions = |pair: &Pair| {
        [pair.main, pair.lib].map(|id| session(&pair.platform, id).unwrap().revision())
    };
    let before = (pair.texts(), revisions(&pair));
    pair.answer_rename(json!({ "changes": {
        pair.project.uri("main.fake"): [replace_at(0, 5, "hello")],
        pair.project.uri("lib.fake"): [replace_at(0, 1, "")],
    }}));
    pair.rename("hello").unwrap();
    pair.wait_for_status(
        "Rename Symbol: the edit of lib.fake is invalid: a range splits a character",
    );
    assert_eq!((pair.texts(), revisions(&pair)), before);
    assert!(run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err());
}

#[test]
fn an_action_that_changes_nothing_keeps_the_undo_of_the_edit_before_it() {
    let mut pair = Pair::new(&[]);
    let (main, lib) = (pair.project.uri("main.fake"), pair.project.uri("lib.fake"));
    answering(
        &pair.project,
        &json!({
            "textDocument/rename": { "changes": {
                main.clone(): [replace_at(0, 5, "hello")],
                lib: [replace_at(3, 8, "hello")],
            }},
            "textDocument/codeAction": [
                { "title": "Nothing", "edit": { "changes": {} } },
                { "title": "Same", "edit": { "changes": { main: [replace_at(0, 5, "hello")] } } },
            ],
        }),
    );
    pair.rename("hello").unwrap();
    pair.wait_for_status("Review changes to ");
    assist_event(&mut pair.platform, PreviewDecision::Apply.into()).unwrap();
    let renamed = pair.texts();
    assert_eq!(renamed, ["hello(); greet();", "fn hello() {}"]);

    let revisions = |pair: &Pair| {
        [pair.main, pair.lib].map(|id| session(&pair.platform, id).unwrap().revision())
    };
    let before = revisions(&pair);
    for (index, title) in ["Nothing", "Same"].into_iter().enumerate() {
        run_until(&mut pair.platform, COMMAND_CODE_ACTIONS, "2 code actions");
        pick_code_action(&mut pair.platform, index).unwrap();
        assert_eq!(
            pair.platform.shell().status(),
            format!("`{title}` changed nothing")
        );
        assert_eq!((pair.texts(), revisions(&pair)), (renamed.clone(), before));
    }

    // One undo still takes the rename back in both files.
    run(&mut pair.platform, COMMAND_UNDO_EDIT).unwrap();
    assert_eq!(pair.texts(), ["greet(); greet();", "fn greet() {}"]);
}

#[test]
fn a_listed_choice_applies_only_in_the_document_it_was_offered_for() {
    let mut pair = Pair::new(&[]);
    answering(
        &pair.project,
        &json!({ "textDocument/completion": [{ "label": "hello", "filterText": "greet" }] }),
    );
    // The cursor is after the word, so the completion replaces all of it.
    let main = pair.main;
    session(&pair.platform, main)
        .unwrap()
        .set_cursor(TextPoint::new(1, 6));
    run_until(
        &mut pair.platform,
        COMMAND_COMPLETE,
        "1 completion for `greet`",
    );

    // Another document is active now: nothing changes and focus stays put.
    let lib = pair.lib;
    pair.platform.shell_mut().take_focus_request();
    pair.platform.activate_document(lib);
    let revisions = |pair: &Pair| {
        [pair.main, pair.lib].map(|id| session(&pair.platform, id).unwrap().revision())
    };
    let before = (pair.texts(), revisions(&pair));
    pick_completion(&mut pair.platform, 0).unwrap();
    assert_eq!((pair.texts(), revisions(&pair)), before);
    assert_eq!(pair.platform.shell_mut().take_focus_request(), None);
    assert!(run(&mut pair.platform, COMMAND_UNDO_EDIT).is_err());

    completion_event(&mut pair.platform, SourceChoiceEvent::Refresh).unwrap();
    assert!(pair.platform.shell().source_choices().is_none());
    pair.platform.activate_document(main);
    run_until(
        &mut pair.platform,
        COMMAND_COMPLETE,
        "1 completion for `greet`",
    );
    pick_completion(&mut pair.platform, 0).unwrap();
    assert_eq!(pair.text(main), "hello(); greet();");
    assert_eq!(
        pair.platform.shell_mut().take_focus_request(),
        Some(FocusTarget::DocumentEditor)
    );
}

#[test]
fn the_go_and_code_commands_follow_the_clipboard_in_the_editor_context_menu() {
    use retrowork_platform::MenuContext;
    let platform = Platform::builder()
        .module(EditorModule)
        .module(LanguageServerModule)
        .build();
    let contributions = platform.contributions();
    let commands = |context: &MenuContext| -> Vec<String> {
        (contributions.context_menu_items(context).into_iter())
            .map(|item| item.command.to_string())
            .collect()
    };
    let editor = commands(&MenuContext::Editor);
    let expected = [
        retrowork_editor::COMMAND_CUT,
        retrowork_editor::COMMAND_COPY,
        retrowork_editor::COMMAND_PASTE,
        COMMAND_DEFINITION,
        COMMAND_REFERENCES,
        COMMAND_SYMBOLS,
        COMMAND_REVIEW_USES,
        COMMAND_COMPLETE,
        COMMAND_SIGNATURE,
        COMMAND_DOCUMENTATION,
        COMMAND_TYPES,
        COMMAND_RENAME,
        COMMAND_CODE_ACTIONS,
        COMMAND_UNDO_EDIT,
    ];
    assert_eq!(editor, expected);
    let rows = MenuContext::ListRow(ViewId::literal(VIEW_SERVERS));
    assert_eq!(commands(&rows), [COMMAND_RESTART_SERVER]);
}

#[test]
fn a_server_row_restarts_only_its_server_and_follows_it_in_the_list() {
    let project = Project::new();
    let other = other_project(&project);
    let mut platform = project.platform(&[]);
    let restart = CommandId::new(COMMAND_RESTART_SERVER).unwrap();
    assert_eq!(
        platform.command_disabled_reason(&restart, None).as_deref(),
        Some("Select a server in Language Servers")
    );
    let main = open(&mut platform, &project.file("main.fake"));
    open(&mut platform, &other.join("lib.fake"));
    settle(&mut platform, "both servers are ready", |platform| {
        let servers = servers(platform).servers();
        servers.len() == 2
            && servers
                .iter()
                .all(|server| server.state == ServerState::Ready)
    });
    fn table(platform: &Platform) -> TableModel {
        match platform.view_content(&ViewId::literal(VIEW_SERVERS)) {
            Some(ViewContent::Table(table)) => table,
            other => panic!("not a table: {other:?}"),
        }
    }
    assert_eq!(table(&platform).selected, None);
    let row = (servers(&platform).servers().iter())
        .position(|server| server.root == other)
        .unwrap();
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(VIEW_SERVERS)),
            ViewEvent::RowSelect(row),
        )
        .unwrap();
    assert_eq!(table(&platform).selected, Some(row));
    assert_eq!(platform.command_disabled_reason(&restart, None), None);

    let replies = Replies::default();
    request(&platform, main, "fake/held", "held", &replies).unwrap();
    platform.execute(&restart, None).unwrap();
    assert_eq!(
        platform.shell().status(),
        format!("Restarting fake for {}", other.display())
    );
    let restarts: Vec<(PathBuf, u32)> = (servers(&platform).servers().into_iter())
        .map(|server| (server.root, server.restarts))
        .collect();
    assert!(restarts.contains(&(other.clone(), 1)), "{restarts:?}");
    assert!(restarts.contains(&(project.root(), 0)), "{restarts:?}");
    // The other project's request is still waiting, not stopped. Its server
    // answers it on the next change, which makes the answer outdated.
    assert!(replies.borrow().is_empty(), "{:?}", replies.borrow());
    edit(&mut platform, main, "changed");
    settle(&mut platform, "the held request is answered", |_| {
        replies.borrow().len() == 1
    });
    assert_eq!(replies.borrow()[0].1, Err(RequestError::Outdated));
    // The selection stays on its server.
    assert_eq!(table(&platform).selected, Some(row));
}

#[test]
fn progress_names_the_project_and_empty_answers_during_work_are_incomplete() {
    let project = Project::new();
    let mut flags = answering(
        &project,
        &json!({
            "textDocument/hover": { "contents": { "kind": "markdown", "value": "" } },
        }),
    );
    flags.extend(["--progress-until".into(), "loaded".into()]);
    let mut platform = platform_with_flags(&project, &flags);
    let id = open_ready(&mut platform, &project);
    let status = |platform: &Platform| {
        platform
            .contributions()
            .status_items(platform.shell())
            .next()
    };
    settle(&mut platform, "the progress report", |platform| {
        status(platform).as_deref() == Some("project: Indexing 42%")
    });
    let (_, label, _) = platform
        .contributions()
        .status_entries(platform.shell())
        .find(|(id, _, _)| *id == Some("status.analysis"))
        .unwrap();
    assert_eq!(label.progress, Some(StatusProgress::Known(0.42)));
    assert_eq!(label.detail.as_deref(), Some("workspace crates"));
    execute(&mut platform, COMMAND_DEFINITION);
    settle(&mut platform, "the incomplete answer", |platform| {
        platform
            .shell()
            .status()
            .contains("results may be incomplete")
    });
    assert_eq!(revealed(&platform, id), None);
    execute(&mut platform, COMMAND_DOCUMENTATION);
    assert_eq!(documentation(&platform), "Waiting for language analysis…");

    execute(&mut platform, retrowork_language_server::COMMAND_SHOW_LOG);
    let log = ViewId::literal(retrowork_language_server::VIEW_LOG);
    let Some(ViewContent::Text(log)) = platform.view_content(&log) else {
        panic!("expected the language server's log");
    };
    for expected in [
        "stderr: fake server stderr for analysis",
        "trace: fake server trace for analysis",
        "trace: Progress began: Indexing",
    ] {
        assert!(
            log.lines.iter().any(|line| line.text == expected),
            "{expected}"
        );
    }

    fs::write(project.file("loaded"), "").unwrap();
    execute(&mut platform, COMMAND_DEFINITION);
    settle(
        &mut platform,
        "the server reported completion",
        |platform| status(platform).as_deref() == Some("project: Analysis ready"),
    );
    let trace = platform.shell().trace().since(0);
    let transitions: Vec<_> = trace
        .iter()
        .filter(|event| event.kind == "language-server.progress")
        .map(|event| event.detail.rsplit_once(": Progress ").unwrap().1)
        .collect();
    assert_eq!(transitions, ["began: Indexing", "ended: Indexing"]);
    execute(&mut platform, COMMAND_DEFINITION);
    settle(&mut platform, "a complete empty answer", |platform| {
        platform.shell().status().starts_with("No definition")
    });
    settle(
        &mut platform,
        "empty Markdown after indexing explains nothing",
        |platform| documentation(platform) == "Nothing to explain at the caret",
    );
}

#[test]
fn an_empty_rename_reports_incomplete_only_during_indexing() {
    let mut pair = Pair::new(&["--progress-until", "loaded"]);
    let original = pair.texts();
    let status = |platform: &Platform, expected| {
        platform
            .contributions()
            .status_items(platform.shell())
            .any(|text| text == expected)
    };
    settle(&mut pair.platform, "indexing starts", |p| {
        status(p, "project: Indexing 42%")
    });
    pair.answer_rename(json!({ "changes": {} }));
    pair.rename("hello").unwrap();
    settle(
        &mut pair.platform,
        "rename warns that results may be incomplete",
        |p| p.shell().status().contains("results may be incomplete"),
    );
    assert_eq!(pair.texts(), original);

    fs::write(pair.project.file("loaded"), "").unwrap();
    execute(&mut pair.platform, COMMAND_DEFINITION);
    settle(&mut pair.platform, "indexing ends", |p| {
        status(p, "project: Analysis ready")
    });
    pair.rename("hello").unwrap();
    pair.wait_for_status("Renaming `greet` changed nothing");
    assert_eq!(pair.texts(), original);
    assert_eq!(project_requests(&pair.project, "textDocument/rename"), 2);
}

/// Connects the fake adapter to the Projects selection and recovery views.
struct FakeProjectHealth;

impl Module for FakeProjectHealth {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.fake-health", "Fake Health", Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(
                retrowork_language_server::MODULE_ID,
                "^0.1",
            ))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let projects: Rc<retrowork_projects::ProjectWorkspace> = cx.require_service()?;
        let servers: Rc<LanguageServers> = cx.require_service()?;
        let workspace = Rc::downgrade(&projects);
        servers.register_project_names(cx, move || {
            workspace
                .upgrade()
                .map_or_else(Vec::new, |p| p.project_names())
        })?;
        let health = Rc::clone(&servers);
        projects.register_health(cx, move |root| {
            health.workspace_failures(root).into_iter().map(|failure| retrowork_projects::ProjectIssue {
                component: "Workspace Lookup".into(),
                reason: failure.reason,
                action: "Retry Workspace Lookup".into(),
                command: CommandId::literal(COMMAND_RESTART_SERVER),
                args: json!({ "root": failure.folder, "name": failure.name, "workspaceLookup": true }),
            }).collect()
        })?;
        let workspace = Rc::downgrade(&projects);
        projects.observe_configurations(
            cx,
            Rc::new(move |cx| {
                if let Some(p) = workspace.upgrade() {
                    servers.set_workspace_projects(
                        p.open_projects().into_iter().map(|project| project.root),
                        cx,
                    );
                }
            }),
        )
    }
}

/// A platform with projects whose sources the fake of `adapter` analyses.
fn platform_with_projects(adapter: FakeAdapter) -> Platform {
    Platform::builder()
        .module(EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(LanguageServerModule)
        .module(adapter)
        .module(FakeProjectHealth)
        .build()
}

fn open_project(platform: &mut Platform, project: &Project) {
    let projects = platform
        .services()
        .get::<retrowork_projects::ProjectWorkspace>()
        .unwrap();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN),
            Some(&json!({ "directory": project.root() })),
        )
        .unwrap();
    settle(platform, "the project opens", |_| {
        projects.project().is_some_and(|p| p.root == project.root())
    });
}

/// The list starts the server of the project. It shows what that finds while it reads the
/// project, and asks once more afterwards.
#[test]
fn symbols_of_a_project_are_found_without_an_open_file() {
    let project = Project::new();
    fs::write(project.file("main.fake"), "greet").unwrap();
    let found = |names: &[&str]| {
        let place = json!({ "uri": project.uri("main.fake"), "range": range(0, 1) });
        let symbol = |name| json!({ "name": name, "kind": 12, "location": place });
        json!({ "workspace/symbol": names.iter().map(symbol).collect::<Vec<_>>() })
    };
    let mut flags = answering(&project, &found(&[]));
    flags.extend(["--progress-until".into(), "loaded".into()]);
    let flags: Vec<_> = flags.iter().map(String::as_str).collect();
    let mut adapter = project.adapter(FAKE, &flags, Duration::from_secs(20));
    adapter.workspace_root = Some(fake_workspace_root);
    let mut platform = platform_with_projects(adapter);
    let command = CommandId::literal(COMMAND_WORKSPACE_SYMBOLS);
    assert_eq!(
        platform.command_disabled_reason(&command, None).as_deref(),
        Some("No open project or file has a language server")
    );
    open_project(&mut platform, &project);
    settle(&mut platform, "the project has a server", |platform| {
        platform.command_disabled_reason(&command, None).is_none()
    });
    assert!(servers(&platform).servers().is_empty());
    assert!(
        (platform.contributions().status_items(platform.shell()))
            .any(|text| text == "Fake analysis idle")
    );

    execute(&mut platform, COMMAND_WORKSPACE_SYMBOLS);
    symbol_event(&mut platform, ViewEvent::FilterChanged("gr".into()));
    // Enter waits for the first result.
    symbol_event(&mut platform, ViewEvent::InputSubmitted("gr".into()));
    settle_answer(&mut platform, &project, "workspace/symbol");
    // A server can answer before it tells that it reads.
    settle(&mut platform, "the answer says nothing yet", |platform| {
        symbol_list(platform).empty_hint == "fake is still reading the project"
    });
    assert!(symbol_list(&platform).busy);

    // The fake tells that it is done once it gets the next request.
    answering(&project, &found(&["greet"]));
    fs::write(project.file("loaded"), "").unwrap();
    symbol_event(&mut platform, ViewEvent::FilterChanged("gre".into()));
    settle(&mut platform, "the whole project is searched", |platform| {
        symbol_list(platform).summary == "1 symbol matching `gre`"
    });
    assert_eq!(project.received_of("workspace/symbol").len(), 3);
    assert!(platform.shell().documents().is_empty());

    symbol_event(&mut platform, ViewEvent::InputSubmitted("gre".into()));
    settle(&mut platform, "the symbol is shown", |platform| {
        let shown = platform.shell().active_document();
        shown.is_some_and(|document| {
            document.resource == project.file("main.fake").display().to_string()
                && revealed(platform, document.id) == Some(TextPoint::new(1, 2))
        })
    });
}

#[test]
fn the_search_for_a_workspace_names_the_language() {
    let project = Project::new();
    fs::write(project.file("hold"), "").unwrap();
    let mut adapter = project.adapter(FAKE, &[], Duration::from_secs(20));
    adapter.workspace_root = Some(|place, folder, command, cancellation| {
        while place.files().exists(&folder.join("hold")) && !cancellation.is_cancelled() {
            std::thread::sleep(Duration::from_millis(5));
        }
        fake_workspace_root(place, folder, command, cancellation)
    });
    let mut platform = platform_with_projects(adapter);
    open(&mut platform, &project.file("main.fake"));
    settle(&mut platform, "the search is shown", |platform| {
        (platform.contributions().status_items(platform.shell()))
            .any(|text| text == "project: Discovering Fake workspace")
    });
    fs::remove_file(project.file("hold")).unwrap();
    settle(&mut platform, "the server runs", |platform| {
        state(platform) == Some(ServerState::Ready)
    });
}

#[test]
fn other_project_progress_is_visible_while_the_selected_lookup_has_failed() {
    use retrowork_projects::{ProjectWorkspace, VIEW_HEALTH, config::ProjectConfig};

    let indexing = Project::new();
    let broken = Project::new();
    let ready = Project::new();
    fs::write(ready.file("loaded"), "").unwrap();
    fs::write(broken.file("broken-lookup"), "").unwrap();
    for (project, name) in [
        (&indexing, "Indexing project"),
        (&broken, "Broken project"),
        (&ready, "Ready project"),
    ] {
        ProjectConfig::new(name.into(), "projects.files".into(), vec![])
            .create(here().files(), &project.root())
            .unwrap();
    }
    let mut adapter = indexing.adapter(
        FAKE,
        &["--progress-until", "loaded"],
        Duration::from_secs(20),
    );
    adapter.workspace_root = Some(|place, folder, command, cancellation| {
        if place.files().exists(&folder.join("broken-lookup")) {
            return Err("workspace manifest is invalid".into());
        }
        fake_workspace_root(place, folder, command, cancellation)
    });
    let mut platform = platform_with_projects(adapter);
    let projects = platform.services().get::<ProjectWorkspace>().unwrap();
    let status = |p: &Platform, expected| {
        p.contributions()
            .status_items(p.shell())
            .any(|text| text == expected)
    };
    open_project(&mut platform, &indexing);
    let document = open_ready(&mut platform, &indexing);
    settle(&mut platform, "the first project indexes", |p| {
        status(p, "Indexing 42%")
    });
    open_project(&mut platform, &ready);
    open(&mut platform, &ready.file("main.fake"));
    settle(
        &mut platform,
        "the active project stays visible during another project's work",
        |p| status(p, "Analysis ready | Indexing project: Indexing 42%"),
    );
    open_project(&mut platform, &broken);
    let broken_document = open(&mut platform, &broken.file("main.fake"));
    let assert_recovery = |p: &Platform| {
        assert_eq!(projects.project().unwrap().root, broken.root());
        let Some(ViewContent::Tree(health)) = p.view_content(&ViewId::literal(VIEW_HEALTH)) else {
            panic!("expected Project Health")
        };
        assert!(health.roots.iter().any(|row| row.label.contains(
            "Workspace Lookup: Cannot locate the workspace: workspace manifest is invalid"
        )));
        assert!(
            health
                .roots
                .iter()
                .any(|row| row.label == "↻ Retry Workspace Lookup")
        );
    };
    settle(
        &mut platform,
        "indexing and the lookup failure are both visible",
        |p| status(p, "Analysis unavailable | Indexing project: Indexing 42%"),
    );
    assert_recovery(&platform);

    fs::write(indexing.file("loaded"), "").unwrap();
    // The fake sends progress end when it next receives input.
    servers(&platform)
        .request(
            platform.shell(),
            document,
            "textDocument/documentSymbol",
            |document| json!({ "textDocument": document }),
            |result, _| {
                assert!(result.is_ok());
            },
        )
        .unwrap();
    settle(
        &mut platform,
        "the lookup failure remains after indexing ends",
        |p| status(p, "Analysis unavailable"),
    );
    assert_eq!(
        platform.shell().active_document().unwrap().id,
        broken_document
    );
    assert_eq!(state(&platform), Some(ServerState::Ready));
    assert_recovery(&platform);
}

#[test]
fn background_probe_timeout_wakes_a_retry_without_input() {
    let project = Project::new();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let service = servers(&platform);
    let expired = Rc::new(std::cell::Cell::new(false));
    let timed_out = expired.clone();
    service
        .probe(
            platform.shell(),
            id,
            "fake/held",
            |_| Value::Null,
            move |result, _| {
                assert!(matches!(result, Err(RequestError::TimedOut(_))));
                timed_out.set(true);
            },
        )
        .unwrap();
    settle(&mut platform, "the background probe times out", |_| {
        expired.get()
    });
    assert_eq!(state(&platform), Some(ServerState::Ready));

    let deadline = Instant::now() + Duration::from_millis(100);
    service.wake_observers_at(id, deadline);
    loop {
        assert!(
            platform.wait(Duration::from_secs(5)),
            "the retry did not wake the platform"
        );
        assert!(platform.pump() > 0);
        if Instant::now() >= deadline {
            break;
        }
    }

    let answered = Rc::new(RefCell::new(None));
    let result = answered.clone();
    service
        .probe(
            platform.shell(),
            id,
            "fake/echo",
            |_| json!("retried"),
            move |reply, _| *result.borrow_mut() = Some(reply),
        )
        .unwrap();
    settle(&mut platform, "the idle retry answers", |_| {
        answered.borrow().is_some()
    });
    assert_eq!(answered.borrow_mut().take().unwrap(), Ok(json!("retried")));
}

#[test]
fn interactive_timeout_cancels_and_restart_accepts_only_the_new_process_answer() {
    use retrowork_language_server::REQUEST_TIMEOUT;

    let project = Project::new();
    fs::write(project.file("stale.fake"), "stale").unwrap();
    fs::write(project.file("fresh.fake"), "fresh").unwrap();
    fs::write(project.file("hold"), "").unwrap();
    let answer = |file| {
        json!({
            "textDocument/definition": { "uri": project.uri(file), "range": range(0, 0) },
        })
    };
    let with = answering(&project, &answer("stale.fake"));
    let mut flags = with;
    flags.extend([
        "--hold-definitions".into(),
        "hold".into(),
        "--pid-file".into(),
        "pid".into(),
    ]);
    let mut platform = platform_with_flags(&project, &flags);
    let id = open_ready(&mut platform, &project);

    // A second search withdraws the first. The fake replies to the explicit
    // cancellation, with a location that would open a different document.
    platform
        .execute(
            &CommandId::literal(COMMAND_DEFINITION),
            Some(&json!({"line": 1, "column": 4})),
        )
        .unwrap();
    settle_log(&mut platform, &project, "the first held request", |log| {
        log.iter()
            .any(|message| message["method"] == "textDocument/definition")
    });
    let began = Instant::now();
    execute(&mut platform, COMMAND_DEFINITION);
    settle_log(
        &mut platform,
        &project,
        "the cancelled request's late reply",
        |log| log.iter().any(|message| message.get("lateReply").is_some()),
    );
    platform.pump();
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(platform.shell().documents().len(), 1);
    assert!(platform.shell().status().contains("asking about"));

    settle(
        &mut platform,
        "the deadline",
        |platform| matches!(state(platform), Some(ServerState::Failed(reason)) if reason.contains("did not answer textDocument/definition")),
    );
    assert!(began.elapsed() < REQUEST_TIMEOUT + Duration::from_secs(5));
    assert!(
        platform
            .shell()
            .status()
            .contains("Restart Language Servers")
    );
    let mut labels = platform.contributions().status_items(platform.shell());
    assert!(labels.any(|label| label.ends_with("Analysis not responding")));
    drop(labels);
    settle_log(
        &mut platform,
        &project,
        "the deadline cancellation and late reply",
        |log| {
            log.iter()
                .filter(|message| message.get("lateReply").is_some())
                .count()
                == 2
        },
    );
    let definitions = project.received_of("textDocument/definition");
    assert_eq!(
        definitions[0]["params"]["position"],
        json!({"line": 0, "character": 3})
    );
    assert_eq!(
        definitions[1]["params"]["position"],
        json!({"line": 0, "character": 0})
    );
    let cancelled = project.received_of("$/cancelRequest");
    assert_eq!(cancelled[0]["params"]["id"], definitions[0]["id"]);
    assert_eq!(cancelled[1]["params"]["id"], definitions[1]["id"]);
    // The expired request's reply reaches the client.
    settle_answer(&mut platform, &project, "textDocument/definition");
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(platform.shell().documents().len(), 1);
    assert!(matches!(state(&platform), Some(ServerState::Failed(_))));

    // A new request can recover without discarding the server's analysis.
    fs::remove_file(project.file("hold")).unwrap();
    answering(&project, &answer("main.fake"));
    execute(&mut platform, COMMAND_DEFINITION);
    settle(
        &mut platform,
        "the same server answers the retry",
        |platform| state(platform) == Some(ServerState::Ready),
    );
    assert_eq!(processes(&project.received()).len(), 1);
    assert_eq!(platform.shell().active_document().unwrap().id, id);

    answering(&project, &answer("fresh.fake"));
    let restart = CommandId::literal(COMMAND_RESTART_SERVER);
    platform
        .execute(
            &restart,
            Some(&json!({"name": "fake", "root": project.root()})),
        )
        .unwrap();
    settle(&mut platform, "the replacement server", |platform| {
        state(platform) == Some(ServerState::Ready)
    });
    execute(&mut platform, COMMAND_DEFINITION);
    settle(&mut platform, "the fresh answer navigates", |platform| {
        platform
            .shell()
            .active_document()
            .is_some_and(|tab| tab.backing_file() == Some(project.file("fresh.fake").as_path()))
    });
    assert!(
        platform
            .shell()
            .documents()
            .iter()
            .all(|tab| { tab.backing_file() != Some(project.file("stale.fake").as_path()) })
    );
    assert_eq!(processes(&project.received()).len(), 2);
}

#[test]
fn analyzer_health_and_quiescence_are_persistent_and_recover() {
    let project = Project::new();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let report = |platform: &Platform, health, quiescent, message| {
        servers(platform)
            .request(
                platform.shell(),
                id,
                "fake/server-status",
                |_| json!({ "health": health, "quiescent": quiescent, "message": message }),
                |_, _| {},
            )
            .unwrap();
    };
    let status_is = |platform: &Platform, text: &str, reason: Option<&str>, working: bool| {
        platform
            .contributions()
            .status_entries(platform.shell())
            .any(|(id, label, _)| {
                id == Some("status.analysis")
                    && label.text.contains(text)
                    && label.detail.as_deref() == reason
                    && label.progress.is_some() == working
            })
    };
    assert!(project.received().iter().any(|message| {
        message["method"] == "initialize"
            && message["params"]["capabilities"]["experimental"] == json!({ "tellsStatus": true })
    }));
    report(&platform, "warning", false, Some("a dependency is missing"));
    settle(&mut platform, "partial analysis with work remaining", |p| {
        status_is(
            p,
            "Partial analysis · Indexing Fake",
            Some("a dependency is missing\nClick to open Language Servers."),
            true,
        )
    });
    report(&platform, "warning", true, None);
    settle(&mut platform, "a warning without a reason", |p| {
        status_is(
            p,
            "Partial analysis",
            Some("Fake analysis is partially available\nClick to open Language Servers."),
            false,
        )
    });
    report(&platform, "error", true, Some("invalid manifest"));
    settle(&mut platform, "failed analysis with no pending work", |p| {
        status_is(
            p,
            "Analysis unavailable",
            Some("invalid manifest\nClick to open Language Servers."),
            false,
        )
    });
    report(&platform, "ok", true, None);
    settle(&mut platform, "healthy and idle analysis", |p| {
        status_is(p, "Analysis ready", None, false)
    });
}

#[test]
fn a_changed_workspace_is_read_again_once_the_server_is_at_rest() {
    let project = Project::new();
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(LanguageServerModule)
        .module(FakeAdapter {
            reload_request: Some("fake/reload"),
            ..project.adapter(FAKE, &[], Duration::from_secs(20))
        })
        .build();
    let id = open_ready(&mut platform, &project);
    let report = |platform: &mut Platform, quiescent: bool| {
        let told = Rc::new(Cell::new(false));
        let reply = Rc::clone(&told);
        servers(platform)
            .request(
                platform.shell(),
                id,
                "fake/server-status",
                |_| json!({ "health": "ok", "quiescent": quiescent, "message": null }),
                move |_, _| reply.set(true),
            )
            .unwrap();
        settle(platform, "the server has told its status", |_| told.get());
    };
    let refresh = |platform: &mut Platform| {
        let root = json!({ "root": project.root() });
        platform
            .execute(&CommandId::literal(REFRESH), Some(&root))
            .unwrap();
    };
    let reloads = || project.received_of("fake/reload").len();
    refresh(&mut platform);
    report(&mut platform, false);
    refresh(&mut platform);
    report(&mut platform, false);
    assert_eq!(reloads(), 0, "it is still reading");
    report(&mut platform, true);
    settle(&mut platform, "one reload for both changes", |_| {
        reloads() == 1
    });
    refresh(&mut platform);
    settle(&mut platform, "a reload at once", |_| reloads() == 2);
    assert_eq!(processes(&project.received()).len(), 1);
}

#[test]
fn work_reported_after_a_request_keeps_it_alive_past_the_idle_deadline() {
    use retrowork_language_server::REQUEST_TIMEOUT;

    let project = Project::new();
    fs::write(project.file("second.fake"), "second").unwrap();
    let mut platform = project.platform(&[]);
    let id = open_ready(&mut platform, &project);
    let replies = Replies::default();
    let queued = Instant::now();
    request(&platform, id, "fake/held", "waiting", &replies).unwrap();
    let progress = |platform: &Platform, value: Value| {
        servers(platform)
            .request(platform.shell(), id, "fake/progress", |_| value, |_, _| {})
            .unwrap();
    };
    let status = |platform: &Platform| {
        platform
            .contributions()
            .status_items(platform.shell())
            .next()
    };
    progress(&platform, json!({ "kind": "begin", "title": "Indexing" }));
    settle(&mut platform, "work reported after queuing", |platform| {
        status(platform).as_deref() == Some("project: Indexing")
    });
    progress(&platform, json!({ "kind": "end" }));
    settle(&mut platform, "work finished", |platform| {
        status(platform).as_deref() == Some("project: Analysis ready")
    });
    while queued.elapsed() < REQUEST_TIMEOUT + Duration::from_millis(100) {
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    assert_eq!(state(&platform), Some(ServerState::Ready));
    assert!(replies.borrow().is_empty());

    // Opening another file releases the response without changing its origin.
    open(&mut platform, &project.file("second.fake"));
    settle(&mut platform, "the original response", |_| {
        !replies.borrow().is_empty()
    });
    assert!(replies.borrow()[0].1.is_ok());
    assert!(project.received_of("$/cancelRequest").is_empty());
}

/// The rows of the Types pane, with what was put into a line in brackets, or why
/// there are none.
fn types(platform: &Platform) -> Vec<String> {
    let view = ViewId::literal(VIEW_TYPES);
    let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
        panic!("expected a list");
    };
    if tree.roots.is_empty() {
        return vec![tree.empty_hint];
    }
    let row = |(_, node): (usize, &TreeNode)| {
        let mut text = node.label.clone();
        let Some(line) = &node.code else { return text };
        for mark in line.marks.iter().rev() {
            text.insert(mark.range.end, ']');
            text.insert(mark.range.start, '[');
        }
        format!("{} {text}", line.number)
    };
    tree.visible().into_iter().map(row).collect()
}

#[test]
fn types_are_listed_for_the_function_at_the_caret_while_their_pane_is_open() {
    let project = Project::new();
    let text = "fn one() {\n    let sum = add(1);\n}\nfn two() { let all = list(); }\n";
    fs::write(project.file("main.fake"), text).unwrap();
    let function = |name: &str, first: u32, last: u32, end: u32| {
        json!({
            "name": name, "kind": 12, "selectionRange": range(first, 3),
            "range": {
                "start": { "line": first, "character": 0 },
                "end": { "line": last, "character": end },
            },
        })
    };
    let hint = |line: u32, character: u32, kind: u32, label: &str| {
        json!({
            "position": { "line": line, "character": character }, "kind": kind, "label": label,
        })
    };
    let know = |hints: Value| {
        let functions = [function("one", 0, 2, 1), function("two", 3, 3, 30)];
        let answers = json!({
            "textDocument/documentSymbol": functions, "textDocument/inlayHint": hints,
        });
        answering(&project, &answers)
    };
    let mut flags = know(json!([hint(1, 18, 2, "to:"), hint(1, 11, 1, ": i32")]));
    let served = r#"{"documentSymbolProvider":true,"inlayHintProvider":true}"#;
    flags.extend(["--capabilities".into(), served.into()]);
    let mut platform = platform_with_flags(&project, &flags);
    let id = open_ready(&mut platform, &project);
    let go = |platform: &mut Platform, line, column| {
        let session = session(platform, id).unwrap();
        session.set_cursor(TextPoint::new(line, column));
        platform.caret_rested();
    };
    let asked = || project.received_of("textDocument/inlayHint");
    go(&mut platform, 2, 9);
    assert!(asked().is_empty());

    execute(&mut platform, COMMAND_TYPES);
    settle(
        &mut platform,
        "the types of the first function",
        |platform| types(platform) == ["one", "2 let sum[: i32] = add(1);"],
    );
    let lines = |request: &Value| {
        let range = &request["params"]["range"];
        [&range["start"]["line"], &range["end"]["line"]].map(|line| line.as_u64().unwrap())
    };
    assert_eq!(asked().iter().map(lines).collect::<Vec<_>>(), [[0, 2]]);

    // Another line of the same function is known already.
    go(&mut platform, 1, 2);
    know(json!([hint(3, 18, 1, ": Vec<u8>")]));
    go(&mut platform, 4, 15);
    let second = ["two", "4 fn two() { let all[: Vec<u8>] = list(); }"];
    settle(
        &mut platform,
        "the types of the other function",
        |platform| types(platform) == second,
    );
    assert_eq!(
        asked().iter().map(lines).collect::<Vec<_>>(),
        [[0, 2], [3, 3]]
    );

    let pane = ViewTarget::View(ViewId::literal(VIEW_TYPES));
    platform
        .view_event(&pane, ViewEvent::TreeSelect("4".into()))
        .unwrap();
    assert_eq!(revealed(&platform, id), Some(TextPoint::new(4, 19)));

    go(&mut platform, 5, 1);
    settle(&mut platform, "a place outside of functions", |platform| {
        types(platform) == ["Put the caret into a function to see its types"]
    });

    platform.close_view(&ViewId::literal(VIEW_TYPES));
    go(&mut platform, 2, 9);
    platform.wait(Duration::from_millis(300));
    platform.pump();
    assert_eq!(asked().len(), 2);
}
