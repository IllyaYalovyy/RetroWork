//! Language servers and Rust: a server that cannot start, project trees,
//! completion and workspace edits.

use std::time::Instant;

use retrowork_host::work::Works;
use retrowork_language_server::{ServerRoots, share_roots};
use retrowork_platform::test_support::write_script;

use super::*;

const MISSING: &str = "missing-server";
/// It analyses files with their own folder.
const OWN_FOLDER: ServerRoots = ServerRoots {
    folder: |_, file| file.parent().map(Path::to_path_buf),
    workspace: None,
};

/// Registers this program as the language server for `.fake` files.
struct FakeServer(PathBuf);

impl Module for FakeServer {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.missing-server",
            "Missing",
            semver::Version::new(1, 0, 0),
        )
        .depends_on(Dependency::literal(
            retrowork_language_server::MODULE_ID,
            "^0.1",
        ))
        .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        share_roots(works, MISSING, OWN_FOLDER);
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let fake = SourceLanguage {
            name: "fake",
            extensions: &["fake"],
            ..SourceLanguage::default()
        };
        (cx.require_service::<SourceLanguages>()?).register(cx, fake)?;
        let servers: Rc<retrowork_language_server::LanguageServers> = cx.require_service()?;
        servers.register(
            cx,
            retrowork_language_server::ServerSpec {
                process: None,
                workspace_command: None,
                reload_request: None,
                name: MISSING.into(),
                language_title: "Fake".into(),
                languages: vec!["fake".into()],
                program: self.0.display().to_string(),
                args: Vec::new(),
                initialization_options: std::rc::Rc::new(|_, _| serde_json::Value::Null),
                roots: OWN_FOLDER,
                start_timeout: Duration::from_secs(5),
                first_answer_timeout: Duration::from_secs(5),
                install_hint: "Install it first.".into(),
                experimental_capabilities: serde_json::Value::Null,
                status: None,
                formatting_hint: None,
                go_to_command: None,
                documented_item: None,
            },
        )
    }
}

/// A window with `source.fake` open, whose language server is `program`.
fn fake_server_window(cx: &mut TestAppContext, folder: &Path, program: &str) -> Headless {
    let path = folder.join("source.fake");
    fs::write(&path, "text").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_language_server::LanguageServerModule)
        .module(FakeServer(program.into()))
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    Headless::launch(cx, platform)
}

/// Shows the failed server in the Language Servers view, then restarts it
/// through the Tools menu with the pointer.
fn restart_failed_server(ui: &mut Ui<'_>, folder: &Path) -> Outcome {
    const TAB: &str = "dock.bottom.tab.language-server.servers";
    const ROW: &str = "view.language-server.servers.row.0";
    const RESTART: &str = "menu.tools.restart-language-servers";
    let failed = "Failed: cannot be started: cannot start `/nonexistent/retrowork-language-server`: \
                  No such file or directory (os error 2). Install it first.";
    let row = |restarts: &str| {
        [
            "missing-server",
            &folder.display().to_string(),
            failed,
            "0",
            restarts,
        ]
        .join("\t")
    };
    ui.click("status.analysis")?;
    ui.expect_selected(TAB, true)?;
    // The file is read on a worker thread before its server is started.
    ui.allowing(Duration::from_secs(10), |ui| ui.expect_text(ROW, &row("0")))?;
    ui.checkpoint("server-failed")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.tools")?;
    ui.click(RESTART)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.mouse_down", ""),
            (
                "command.executed",
                retrowork_language_server::COMMAND_RESTART,
            ),
        ],
    )?;
    ui.expect_text(ROW, &row("1"))?;
    ui.expect_text_contains("status.errors", "in Output")?;
    ui.click("status.errors")?;
    ui.expect_output_contains("Use Tools > Restart Language Servers to start it again.")?;
    ui.expect_absent("status.errors")?;
    ui.checkpoint("server-restarted")
}

#[gpui::test]
fn a_language_server_that_cannot_start_is_listed_and_restarted_from_the_tools_menu(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let mut driver = fake_server_window(cx, &folder, "/nonexistent/retrowork-language-server");
    restart_failed_server(&mut Ui::new(&mut driver), &folder).unwrap();
}

/// Offers an action whose change it computes on demand, a command that asks for a change,
/// and an action that it does not allow.
const ACTIONS_SERVER: &str = r#"
import json, sys

def send(**message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()

def edit(text):
    start, end = {"line": 0, "character": 0}, {"line": 0, "character": 4}
    return {"changes": {uri: [{"range": {"start": start, "end": end}, "newText": text}]}}

command = {"title": "Run", "command": "fake.run"}
running = None
while line := sys.stdin.buffer.readline():
    size = int(line.split(b":")[1])
    sys.stdin.buffer.readline()
    message = json.loads(sys.stdin.buffer.read(size))
    method, id = message.get("method"), message.get("id")
    if method == "initialize":
        send(id=id, result={"capabilities": {
            "textDocumentSync": 1,
            "codeActionProvider": {"resolveProvider": True},
            "executeCommandProvider": {"commands": ["fake.run"]},
        }})
    elif method == "textDocument/didOpen":
        uri = message["params"]["textDocument"]["uri"]
    elif method == "textDocument/codeAction":
        send(id=id, result=[
            {"title": "Not here", "disabled": {"reason": "Select an expression first"}},
            {"title": "Compute", "data": 1},
            {"title": "Run a command", "command": command},
        ])
    elif method == "codeAction/resolve":
        action = message["params"]
        change = {} if "command" in action else {"edit": edit("computed")}
        send(id=id, result={**action, **change})
    elif method == "workspace/executeCommand":
        running = id
        send(id="edit", method="workspace/applyEdit", params={"edit": edit("commanded")})
    elif id == "edit":
        send(id=running, result=None)
    elif method == "shutdown":
        send(id=id, result=None)
    elif method == "exit":
        break
"#;

#[gpui::test]
fn an_action_is_computed_or_run_when_it_is_chosen_and_undone(cx: &mut TestAppContext) {
    const ROW: &str = "source.choices.row.";
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let program = folder.join("server");
    fs::write(folder.join("server.py"), ACTIONS_SERVER).unwrap();
    write_script(&program, r#"exec python3 "$0.py""#);
    let mut driver = fake_server_window(cx, &folder, program.to_str().unwrap());
    let mut ui = Ui::new(&mut driver);
    ui.allowing(Duration::from_secs(20), |ui| {
        ui.expect_output_contains("is ready")
    })
    .unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();

    // What cannot be done here stands last, with the reason.
    ui.press("alt-enter").unwrap();
    ui.expect_text(&format!("{ROW}2"), "Select an expression first")
        .unwrap();
    ui.click(&format!("{ROW}2")).unwrap();
    ui.expect_text("status.message", "`Not here`: Select an expression first")
        .unwrap();
    ui.expect_selected(&format!("{ROW}0"), true).unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("doc.source", "computed").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.source", "text").unwrap();

    ui.press("alt-enter").unwrap();
    ui.click(&format!("{ROW}1")).unwrap();
    ui.expect_text("doc.source", "commanded").unwrap();
    ui.expect_text("status.message", "Applied `Run a command` in 1 file")
        .unwrap();
    ui.click("menu.code").unwrap();
    ui.click("menu.code.undo-edit").unwrap();
    ui.expect_text("doc.source", "text").unwrap();
}

/// The workspace fixture copied into `folder`, with `app/src/main.rs` open
/// in a window with the editor, Projects, Cargo and rust-analyzer. Returns the
/// window and the resource of the open document.
fn rust_window(cx: &mut TestAppContext, folder: &Path) -> (Headless, String) {
    let (platform, main) = rust_platform(folder);
    (Headless::launch(cx, platform), main)
}

fn rust_platform(folder: &Path) -> (Platform, String) {
    let workspace = copy_rust_workspace(folder);
    open_rust_main(&workspace, rust_modules())
}

fn copy_rust_workspace(folder: &Path) -> PathBuf {
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/projects/workspace"
    ));
    let workspace = folder.join("workspace");
    copy_dir(fixture, &workspace);
    workspace
}

fn open_rust_main(workspace: &Path, builder: PlatformBuilder) -> (Platform, String) {
    let main = workspace.join("app/src/main.rs").display().to_string();
    let mut platform = builder.build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        &main,
    );
    platform.flush_requests().unwrap();
    (platform, main)
}

/// Waits until Cargo has read the project. Before that a file belongs to none, so
/// it takes no breakpoint and none of its tests can run.
fn wait_for_project(ui: &mut Ui<'_>) {
    ui.allowing(Duration::from_secs(60), |ui| {
        ui.wait_for("the project", |window| {
            (window.find("toolbar.projects.test"))
                .is_some_and(|test| test.disabled_reason.is_none())
        })
    })
    .unwrap();
}

fn rust_modules() -> PlatformBuilder {
    Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_git::GitModule)
        .module(retrowork_cargo::CargoModule)
        .module(retrowork_language_server::LanguageServerModule)
        .module(retrowork_rust::RustModule)
}

/// A shell script without an extension.
const SCRIPT: &str = "#!/bin/bash\n# don't } {\nrun() {\n    echo \"a } b\" 'c }' ${#list}\n}\n";

#[gpui::test]
fn indentation_and_brackets_follow_the_language_of_each_file(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    fs::write(&settings, "[editor]\ntab-width = 2\n").unwrap();
    let project = directory.path().join("project");
    let hard = project.join("hard");
    let wide = project.join("wide");
    fs::create_dir_all(&hard).unwrap();
    fs::create_dir_all(&wide).unwrap();
    fs::write(hard.join("rustfmt.toml"), "hard_tabs = true\n").unwrap();
    fs::write(wide.join(".editorconfig"), "[*.rs]\nindent_size = 3\n").unwrap();
    let files = [
        project.join("plain.rs"),
        hard.join("hard.rs"),
        wide.join("wide.rs"),
    ];
    for file in &files {
        fs::write(file, "").unwrap();
    }
    let script = project.join("deploy");
    fs::write(&script, SCRIPT).unwrap();
    let lock = project.join("Cargo.lock");
    fs::write(&lock, "version = 4\n").unwrap();
    let mut platform = rust_modules()
        .module(retrowork_workbench::views::WorkbenchModule)
        .user_settings(&settings)
        .build();
    for path in files.iter().chain([&script, &lock]) {
        platform.shell_mut().open_document(
            retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
    }
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let tab = |file: &Path| format!("doc.tab.projects.source:{}", file.display());

    // The settings: two spaces. Enter after a brace indents one level and
    // Tab adds another.
    ui.click(&tab(&files[0])).unwrap();
    ui.expect_text("doc.indentation", "Spaces: 2 (settings)")
        .unwrap();
    scenarios::indent_after_brace(&mut ui, "fn f() {", "  ", "    ").unwrap();
    ui.expect_text_contains("doc.position", "Spaces: 2")
        .unwrap();

    // A rustfmt.toml that asks for hard tabs overrides the spaces setting.
    ui.click(&tab(&files[1])).unwrap();
    ui.expect_text("doc.indentation", "Tabs: 2 (rustfmt.toml)")
        .unwrap();
    scenarios::indent_after_brace(&mut ui, "fn f() {", "\t", "\t\t").unwrap();

    // An .editorconfig width overrides the setting's width.
    ui.click(&tab(&files[2])).unwrap();
    ui.expect_text("doc.indentation", "Spaces: 3 (.editorconfig)")
        .unwrap();
    scenarios::indent_after_brace(&mut ui, "fn f() {", "   ", "      ").unwrap();

    // A script is known by its first line. Brackets in its strings and comments, and the
    // sign for a length, do not count.
    ui.click(&tab(&script)).unwrap();
    ui.expect_text("doc.language", "bash").unwrap();
    for (place, brackets) in [("3:8", "3:7 5:1"), ("4:14", ""), ("2:10", "")] {
        ui.press("ctrl-g").unwrap();
        ui.type_text(place).unwrap();
        ui.press("enter").unwrap();
        ui.expect_text("doc.brackets", brackets).unwrap();
    }

    // The Rust module says that this file is TOML, which the editor describes.
    ui.click(&tab(&lock)).unwrap();
    ui.expect_text("doc.language", "toml").unwrap();
    ui.press("ctrl-/").unwrap();
    ui.expect_text_contains("doc.source", "# version = 4")
        .unwrap();
}

#[gpui::test]
fn projects_disclosure_and_files_use_the_rows_under_the_pointer(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("module-tree");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/module-tree");
    retrowork_testkit::e2e::copy_dir(&fixture, &workspace).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .build();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN),
            Some(&serde_json::json!({ "directory": workspace })),
        )
        .unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let library = scenarios::project_node("target:module-tree:lib:module_tree");
    ui.expect_selected(scenarios::FILES_TAB, true).unwrap();
    ui.click(scenarios::PROJECTS_TAB).unwrap();
    ui.expect_text(&library, "collapsed").unwrap();
    scenarios::expand_module_tree(&mut ui).unwrap();
    ui.expect_present(&scenarios::project_node(
        "source-trees/target:module-tree:lib:module_tree/status",
    ))
    .unwrap();
    ui.click(&format!("{library}.disclosure")).unwrap();
    ui.expect_text(&library, "collapsed").unwrap();

    ui.click(scenarios::FILES_TAB).unwrap();
    ui.double_click(&scenarios::file_node("workspace-notes.txt"))
        .unwrap();
    ui.expect_text_contains("doc.source", "Notes for the module workspace.")
        .unwrap();
}

#[gpui::test]
fn complete_from_the_editor_context_menu_uses_the_caret_list(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let (mut driver, _) = rust_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    scenarios::prepare_rust_assistance(&mut ui).unwrap();
    scenarios::complete_by_context_menu(&mut ui).unwrap();
}

/// The mark of a breakpoint leads to what it does, and the list turns it off.
#[gpui::test]
fn a_breakpoint_is_changed_from_its_mark(cx: &mut TestAppContext) {
    const LIST: &str = "view.rust.debug.breakpoints";
    let folder = tempfile::tempdir().unwrap();
    let workspace = copy_rust_workspace(&folder.path().canonicalize().unwrap());
    let (mut platform, _) = open_rust_main(&workspace, rust_modules());
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let project = serde_json::json!({ "directory": workspace });
    platform.execute(&open, Some(&project)).unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    wait_for_project(&mut ui);
    let mark = "doc.gutter.2";
    ui.click(mark).unwrap();
    ui.expect_text_contains(mark, "Breakpoint").unwrap();
    ui.right_click(mark).unwrap();
    ui.click("context.gutter.breakpoint.edit").unwrap();
    ui.expect_focused(&format!("{LIST}.field.condition"))
        .unwrap();
    ui.type_text("count > 3").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains(mark, "Breakpoint if count > 3")
        .unwrap();
    let row = format!("{LIST}.node.1");
    ui.click(&format!("{row}.check")).unwrap();
    ui.expect_text_contains(mark, "Disabled breakpoint if count > 3")
        .unwrap();
    ui.click(&row).unwrap();
    ui.press("delete").unwrap();
    ui.expect_absent(&row).unwrap();
}

/// Claude writes tests for the function at the caret. Cargo runs them before
/// they are listed, and a double click puts one into the file.
#[gpui::test]
fn written_tests_have_run_before_they_are_listed(cx: &mut TestAppContext) {
    const LIST: &str = "view.test-writer.tests";
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name);
    let workspace = copy_rust_workspace(&folder.path().canonicalize().unwrap());
    let code = "/// Twice as much.\nfn double(count: u32) -> u32 {\n    count + 2\n}\n\n\
                fn main() {\n    println!(\"{}\", double(2));\n}\n";
    fs::write(workspace.join("app/src/main.rs"), code).unwrap();
    let test = |name: &str, checks: &str, line: &str| {
        let code = format!("#[test]\nfn {name}() {{\n    {line}\n}}");
        serde_json::json!({ "checks": checks, "code": code })
    };
    let answer = serde_json::json!({
        "type": "result",
        "structured_output": { "imports": [], "tests": [
            test("two_becomes_four", "Two becomes four", "assert_eq!(double(2), 4);"),
            test("three_becomes_six", "Three becomes six", "assert_eq!(double(3), 6);"),
            test("a_text", "A text is refused", "double(\"2\");"),
        ] },
    });
    answer_with(
        folder.path(),
        &format!("read -r question\necho '{answer}'\n"),
    );
    let modules = rust_modules()
        .user_settings(path("settings.toml"))
        .module(retrowork_assistant::AssistantModule)
        .module(retrowork_test_writer::TestWriterModule);
    let (mut platform, _) = open_rust_main(&workspace, modules);
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    (platform.execute(&open, Some(&serde_json::json!({ "directory": workspace })))).unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    wait_for_project(&mut ui);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press_repeatedly("down", 2).unwrap();
    ui.press("ctrl-alt-w").unwrap();
    ui.allowing(Duration::from_secs(120), |ui| {
        ui.expect_text_contains(&format!("{LIST}.row.0"), "passes")
    })
    .unwrap();
    ui.expect_text_contains(&format!("{LIST}.row.1"), "fails")
        .unwrap();
    ui.expect_text_contains(&format!("{LIST}.row.2"), "did not run")
        .unwrap();
    ui.click(&format!("{LIST}.row.1")).unwrap();
    ui.expect_text_contains(&format!("{LIST}.text"), "it has found a mistake in")
        .unwrap();
    ui.expect_text_contains(&format!("{LIST}.text"), "right: 6")
        .unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();

    // The user decides whether the file is saved with the test.
    ui.double_click(&format!("{LIST}.row.1")).unwrap();
    ui.expect_text_contains(&format!("{LIST}.row.1"), "inserted")
        .unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    let saved = || fs::read_to_string(workspace.join("app/src/main.rs")).unwrap();
    assert_eq!(saved(), code);
    ui.press("ctrl-s").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    let test =
        "    #[test]\n    fn three_becomes_six() {\n        assert_eq!(double(3), 6);\n    }\n";
    assert!(saved().starts_with(code) && saved().contains(test));
}

/// Cargo runs the tests one by one. After that, the pane follows the caret, a
/// double click opens a test, and a key runs those of the line.
#[gpui::test]
fn a_pane_lists_the_tests_that_run_the_line_at_the_caret(cx: &mut TestAppContext) {
    const LIST: &str = "view.line-tests.tests";
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let package = folder.join("app");
    fs::create_dir_all(package.join("src")).unwrap();
    let manifest = "[package]\nname = \"app\"\nedition = \"2024\"\n";
    fs::write(package.join("Cargo.toml"), manifest).unwrap();
    let code = "fn double(count: u32) -> u32 {\n    count * 2\n}\n\n\
                fn main() {\n    println!(\"{}\", double(2));\n}\n\n\
                #[test]\nfn two_becomes_four() {\n    assert_eq!(double(2), 4);\n}\n";
    fs::write(package.join("src/main.rs"), code).unwrap();
    let modules = rust_modules().module(retrowork_line_tests::LineTestsModule);
    let (mut platform, _) = open_rust_main(&folder, modules);
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    (platform.execute(&open, Some(&serde_json::json!({ "directory": package })))).unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    wait_for_project(&mut ui);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    ui.press("alt-shift-f5").unwrap();
    ui.allowing(Duration::from_secs(120), |ui| {
        ui.expect_text(&format!("{LIST}.summary"), "1 test runs line 2 of main.rs")
    })
    .unwrap();
    ui.expect_text_contains(&format!("{LIST}.row.0"), "two_becomes_four")
        .unwrap();
    // The keyboard stays in the text.
    ui.press_repeatedly("down", 4).unwrap();
    ui.expect_text(
        &format!("{LIST}.header"),
        "No test of app runs line 6 of main.rs",
    )
    .unwrap();
    ui.press_repeatedly("up", 4).unwrap();
    ui.double_click(&format!("{LIST}.row.0")).unwrap();
    ui.expect_text_contains("status.position", "Ln 10,")
        .unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.press("ctrl-alt-v").unwrap();
    ui.allowing(Duration::from_secs(120), |ui| {
        ui.wait_for("the result of the test", |window| {
            (window.find("view.projects.tests.node.run"))
                .is_some_and(|run| run.label == "Test bin app: 1 passed [passed]")
        })
    })
    .unwrap();
}

/// The pane lists what a value of a struct still lacks. A key adds one field
/// after the other, and the value of the new one is ready to be typed over.
#[gpui::test]
fn the_missing_fields_of_a_value_are_added_with_a_key(cx: &mut TestAppContext) {
    const FIRST: &str = "view.suggestions.list.row.0";
    let folder = tempfile::tempdir().unwrap();
    let workspace = copy_rust_workspace(&folder.path().canonicalize().unwrap());
    let code = "struct Order {\n    /// Who pays.\n    customer: String,\n    count: u32,\n}\n\n\
                fn main() {\n    let order = Order {};\n}\n";
    fs::write(workspace.join("app/src/main.rs"), code).unwrap();
    let modules = rust_modules()
        .module(retrowork_assistant::AssistantModule)
        .module(retrowork_comments::CommentsModule::default())
        .module(retrowork_suggestions::SuggestionsModule);
    let (platform, _) = open_rust_main(&workspace, modules);
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press_repeatedly("down", 7).unwrap();
    ui.press("end").unwrap();
    ui.press_repeatedly("left", 2).unwrap();
    ui.press("ctrl-alt-i").unwrap();
    // The language server can name the fields while it still reads the project. It
    // has their documentation only afterwards.
    ui.allowing(Duration::from_secs(120), |ui| {
        ui.expect_text_contains(FIRST, "customer")?;
        ui.expect_text_contains("view.suggestions.list.text", "Who pays.")
    })
    .unwrap();
    ui.expect_text_contains("doc.source", "Order {}").unwrap();

    ui.press("ctrl-alt-i").unwrap();
    ui.expect_text_contains("doc.source", "Order { customer: String::new() }")
        .unwrap();
    ui.type_text("name").unwrap();
    ui.expect_text_contains("doc.source", "Order { customer: name }")
        .unwrap();
    ui.expect_text_contains(FIRST, "count").unwrap();
    // A double click does the same, and the editor has the keyboard again.
    ui.double_click(FIRST).unwrap();
    ui.type_text("2").unwrap();
    ui.expect_text_contains("doc.source", "Order { customer: name, count: 2 }")
        .unwrap();
    ui.expect_text_contains(
        "view.suggestions.list.text",
        "Nothing is missing in `Order`.",
    )
    .unwrap();

    // The name at the caret is marked wherever the file mentions it.
    ui.press("ctrl-home").unwrap();
    ui.press_repeatedly("right", 8).unwrap();
    // The caret rests.
    (driver.cx.executor()).advance_clock(Duration::from_millis(500));
    (Ui::new(&mut driver).expect_text("doc.occurrences", "1:8 8:17")).unwrap();
}

/// While a function is begun, the pane lists one of the project that is much like
/// it, and a click leads there.
#[gpui::test]
fn a_function_like_the_new_one_is_a_click_away(cx: &mut TestAppContext) {
    const TEXT: &str = "view.suggestions.list.text";
    let folder = tempfile::tempdir().unwrap();
    let workspace = copy_rust_workspace(&folder.path().canonicalize().unwrap());
    let modules = rust_modules()
        .module(retrowork_assistant::AssistantModule)
        .module(retrowork_comments::CommentsModule::default())
        .module(retrowork_suggestions::SuggestionsModule);
    let (mut platform, _) = open_rust_main(&workspace, modules);
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    (platform.execute(&open, Some(&serde_json::json!({ "directory": workspace })))).unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-alt-i").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.type_text("fn polite_greeting(name: &str) -> String {")
        .unwrap();
    ui.allowing(Duration::from_secs(60), |ui| {
        ui.expect_text_contains(TEXT, "Similar in the project")
    })
    .unwrap();
    ui.expect_text_contains(TEXT, "greeting(name: &str) -> String")
        .unwrap();
    ui.expect_focused("doc.source").unwrap();

    // The function is in the paragraph below the heading.
    let text = ui.visible(TEXT).unwrap().bounds;
    ui.click_at(text.x + 30., text.y + 45.).unwrap();
    ui.expect_text_contains("doc.source", "pub fn greeting(name: &str)")
        .unwrap();
}

/// One call is changed by hand. The rule that comes from it changes all others,
/// once they were shown.
#[gpui::test]
fn a_change_made_by_hand_is_repeated_elsewhere(cx: &mut TestAppContext) {
    const FIELD: &str = "view.language-server.assist.input";
    let folder = tempfile::tempdir().unwrap();
    let workspace = copy_rust_workspace(&folder.path().canonicalize().unwrap());
    let base = [&["init"][..], &["add", "."], &["commit", "-m", "Base"]];
    git(&workspace, &base);
    let (platform, _) = open_rust_main(&workspace, rust_modules());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    scenarios::enlarge_edit_preview(&mut ui).unwrap();
    scenarios::prepare_rust_assistance(&mut ui).unwrap();
    ui.press("end").unwrap();
    ui.press_repeatedly("left", 3).unwrap();
    ui.type_text(".trim()").unwrap();
    let changed = "greeter::greeting(\"RetroWork\".trim())";
    ui.expect_text_contains("doc.source", changed).unwrap();

    ui.press("shift-f10").unwrap();
    ui.click("context.editor.repeat-change").unwrap();
    ui.expect_focused(FIELD).unwrap();
    let rule = "greeter::greeting($value) ==>> greeter::greeting($value.trim())";
    ui.expect_text(FIELD, rule).unwrap();
    ui.press("enter").unwrap();
    ui.allowing(Duration::from_secs(60), |ui| {
        ui.expect_text("status.message", "Review changes to 2 files")
    })
    .unwrap();
    let test = workspace.join("greeter/tests/greeting.rs");
    let original = fs::read_to_string(&test).unwrap();
    ui.click(scenarios::EDIT_APPLY).unwrap();
    ui.expect_text(
        "status.message",
        "Replaced `greeter::greeting($value)` in 2 files",
    )
    .unwrap();
    // The call that was the example has not changed once more.
    ui.expect_text_contains("doc.source", changed).unwrap();
    assert_eq!(
        fs::read_to_string(&test).unwrap(),
        original.replace("\"you\"", "\"you\".trim()")
    );
}

#[gpui::test]
fn a_preview_of_changes_has_the_keyboard(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let workspace = copy_rust_workspace(&folder);
    let guard = Guarded::disk();
    let (platform, _) = open_rust_main(&workspace, rust_modules().files(Arc::new(guard.clone())));
    let path = workspace.join("greeter/src/lib.rs");
    let original = fs::read_to_string(&path).unwrap();
    let target = path.clone();
    let paused = guard.pause(move |access, path| access == Access::Change && path == target);
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    scenarios::enlarge_edit_preview(&mut ui).unwrap();
    scenarios::prepare_workspace_rename(&mut ui, true).unwrap();
    ui.expect_text_contains("doc.source", "greeter::greeting")
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    // The name of a file stays in view while its lines go away under it.
    let place = |snapshot: &UiSnapshot, file: &str| {
        let id = format!("view.language-server.assist.preview.file.{file}");
        Some(snapshot.find(&id)?.visible?.y)
    };
    let (first, next) = ("app/src/main.rs", "greeter/src/lib.rs");
    let before = ui
        .wait_for("both files", |s| place(s, next).is_some())
        .unwrap();
    let top = place(&before, first).unwrap();
    ui.press_repeatedly("down", 3).unwrap();
    ui.wait_for("the lines to scroll under the name", |snapshot| {
        place(snapshot, next) < place(&before, next) && place(snapshot, first) == Some(top)
    })
    .unwrap();
    ui.press("enter").unwrap();
    paused.wait(Duration::from_secs(20));
    ui.expect_text("status.message", "Applying language edit…")
        .unwrap();
    ui.click("menu.window").unwrap();
    ui.expect_present("menu.window.toggle-left-dock").unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent("menu.window.toggle-left-dock").unwrap();
    drop(paused);
    ui.expect_text("status.message", "Renamed `greeting` in 3 files")
        .unwrap();
    ui.expect_text_contains("doc.source", "greeter::salutation")
        .unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original.replace("greeting", "salutation")
    );
}

/// The rows of Outline that are in view, each with its text and its place.
fn outline_rows(ui: &mut Ui<'_>) -> Vec<(String, String, f32)> {
    let snapshot = ui.wait_for("the window", |_| true).unwrap();
    let rows = snapshot.with_prefix("view.language-server.outline.node.");
    (rows.into_iter())
        .filter(|row| row.visible.is_some())
        .map(|row| (row.id.clone(), row.label.clone(), row.bounds.y))
        .collect()
}

/// Waits until Outline lists the function `name`.
fn wait_for_symbol(driver: &mut Headless, name: &str) {
    let view = ViewId::literal("language-server.outline");
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let content =
            (driver.cx).read(|cx| driver.workbench.read(cx).platform().view_content(&view));
        let Some(ViewContent::Tree(tree)) = content else {
            panic!("expected the tree");
        };
        if tree.roots.iter().any(|node| node.label == name) {
            return;
        }
        assert!(Instant::now() < deadline, "{name} is not in Outline");
        Ui::new(driver).wait_for("a frame", |_| true).unwrap();
    }
}

/// Opens a file that starts with `first` and has the functions `work_0` to `work_79`.
fn many_functions(cx: &mut TestAppContext, folder: &Path, first: &str) -> Headless {
    let workspace = copy_rust_workspace(&folder.canonicalize().unwrap());
    let functions = (0..80).map(|number| format!("fn work_{number}() {{\n    \n}}\n"));
    let functions = functions.collect::<Vec<_>>().join("\n");
    let code = format!("{first}{functions}\nfn main() {{}}\n");
    fs::write(workspace.join("app/src/main.rs"), code).unwrap();
    let (platform, _) = open_rust_main(&workspace, rust_modules());
    let mut driver = Headless::launch(cx, platform);
    wait_for_symbol(&mut driver, "work_79");
    driver
}

#[gpui::test]
fn outline_stands_still_while_the_user_types(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut driver = many_functions(cx, folder.path(), "");
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    ui.press("end").unwrap();
    let list = ui.visible("dock.left-lower").unwrap().bounds;
    ui.scroll_at(list.center(), -20).unwrap();
    ui.scroll_at(list.center(), 10).unwrap();
    let before = outline_rows(&mut ui);
    assert!(before.len() > 3, "{before:?}");
    assert!(before.iter().all(|(_, text, _)| !text.contains("work_0")));
    for key in [
        "l",
        "e",
        "t",
        "tab",
        "x",
        "enter",
        "backspace",
        "enter",
        "delete",
    ] {
        ui.press(key).unwrap();
        assert_eq!(outline_rows(&mut ui), before, "after {key}");
    }
    // The answer has another function above the rows in view.
    ui.press("ctrl-home").unwrap();
    ui.scroll_at(list.center(), 10).unwrap();
    let before = outline_rows(&mut ui);
    ui.type_text("fn new() {}").unwrap();
    ui.press("enter").unwrap();
    assert_eq!(outline_rows(&mut ui), before);
    wait_for_symbol(&mut driver, "new");
    let mut ui = Ui::new(&mut driver);
    assert_eq!(outline_rows(&mut ui), before);

    // A row leads to its function, and a moved caret brings the row into view.
    let (row, name, _) = before[1].clone();
    ui.double_click(&row).unwrap();
    ui.press("end").unwrap();
    ui.type_text(" // here").unwrap();
    let line = format!("fn {name}() {{ // here");
    ui.expect_text_contains("doc.source", &line).unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("right").unwrap();
    ui.wait_for("the row of the new function", |window| {
        (window
            .with_prefix("view.language-server.outline.node.")
            .iter())
        .any(|row| row.selected && row.visible.is_some())
    })
    .unwrap();
}

#[gpui::test]
fn outline_goes_where_the_user_moves_the_caret_but_not_where_typing_does(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let first = "fn callee_of_two(first: u32, second: u32) {}\n\n// Work.\n";
    let mut driver = many_functions(cx, folder.path(), first);
    // The modules hear of a caret that rests.
    let rests = |driver: &mut Headless| {
        (driver.cx.executor()).advance_clock(Duration::from_millis(500));
        outline_rows(&mut Ui::new(driver))
    };
    let source = |driver: &Headless| {
        driver.cx.read(|cx| {
            let shell = driver.workbench.read(cx).platform().shell();
            let session = shell.active_document().unwrap().provider.session().unwrap();
            (session.text().to_string(), session.cursor())
        })
    };
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press_repeatedly("down", 4).unwrap();
    ui.press("end").unwrap();
    rests(&mut driver);
    let mut ui = Ui::new(&mut driver);
    let list = ui.visible("dock.left-lower").unwrap().bounds;
    ui.scroll_at(list.center(), 10).unwrap();
    let before = rests(&mut driver);
    assert!(before.iter().all(|(_, name, _)| name != "work_0"));

    // The editor has put the closing bracket and quote there. Typing them moves only
    // the caret.
    for key in ["d", "r", "o", "p", "(", "\"", "x", "\"", ")", ";"] {
        Ui::new(&mut driver).type_text(key).unwrap();
        assert_eq!(rests(&mut driver), before, "after {key}");
    }
    assert!(source(&driver).0.contains("    drop(\"x\");\n"));

    // So does Tab, which goes to the next argument of a completed call.
    let mut ui = Ui::new(&mut driver);
    ui.type_text("callee_of").unwrap();
    ui.press("ctrl-space").unwrap();
    ui.allowing(Duration::from_secs(20), |ui| {
        ui.expect_text("status.message", "1 completion for `callee_of`")
    })
    .unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("doc.source", "callee_of_two(first, second)")
        .unwrap();
    assert_eq!(rests(&mut driver), before);
    let (text, caret) = source(&driver);
    Ui::new(&mut driver).press("tab").unwrap();
    assert_eq!(rests(&mut driver), before);
    let (same, next) = source(&driver);
    assert!(same == text && next != caret);

    // A tool changes the text below the caret, which stays. The next move counts.
    let mut ui = Ui::new(&mut driver);
    ui.press("end").unwrap();
    ui.type_text(";").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press_repeatedly("down", 2).unwrap();
    rests(&mut driver);
    let mut ui = Ui::new(&mut driver);
    ui.press("alt-shift-f").unwrap();
    ui.allowing(Duration::from_secs(20), |ui| {
        ui.expect_text("status.message", "Formatting complete")
    })
    .unwrap();
    assert!(source(&driver).0.contains("fn work_1() {}\n"));
    rests(&mut driver);
    let mut ui = Ui::new(&mut driver);
    ui.scroll_at(list.center(), 10).unwrap();
    assert!((rests(&mut driver).iter()).all(|(_, name, _)| name != "work_0"));
    Ui::new(&mut driver).press("down").unwrap();
    assert!((rests(&mut driver).iter()).any(|(_, name, _)| name == "work_0"));
}

/// The modules for Rust, which keep everything that outlives a restart in `state`.
fn rust_platform_with_state(state: &Path) -> Platform {
    let projects = retrowork_projects::ProjectsModule::with_local_state(Some(state.join("local")));
    Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(projects)
        .module(retrowork_cargo::CargoModule)
        .module(retrowork_language_server::LanguageServerModule)
        .module(retrowork_rust::RustModule)
        .state_file(state.join("state.json"))
        .build()
}

/// Waits until a check has found that the source uses a moved value.
fn expect_moved_value(ui: &mut Ui<'_>) {
    const MOVED: &str = "borrow of moved value";
    ui.allowing(Duration::from_secs(60), |ui| {
        ui.expect_text_contains("status.cargo", "Check source errors")
    })
    .unwrap();
    // Next Problem in the text goes to it, so it stands under the code.
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("ctrl-.").unwrap();
    ui.expect_text_contains("status.problem", MOVED).unwrap();
    ui.click(scenarios::PROBLEMS_TAB).unwrap();
    ui.expect_text_contains("view.projects.problems.row.0", MOVED)
        .unwrap();
}

#[gpui::test]
fn a_project_is_checked_after_one_answer_and_whenever_it_opens(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let root = folder.join("rust-policy");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/rust-policy");
    copy_dir(&fixture, &root);
    let source = root.join("src/lib.rs");
    let moved = "\npub fn twice(text: String) -> usize {\n    drop(text);\n    text.len()\n}\n";
    let text = fs::read_to_string(&source).unwrap() + moved;
    fs::write(&source, text).unwrap();
    let state = folder.join("state");
    let question = "view.projects.files.question";
    {
        let mut platform = rust_platform_with_state(&state);
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": root })),
            )
            .unwrap();
        let platform = open_test_source(platform, &source);
        let mut window = Headless::launch_sized(cx, platform, (1400, 900));
        let mut ui = Ui::new(&mut window);
        ui.allowing(Duration::from_secs(60), |ui| ui.expect_present(question))
            .unwrap();
        ui.expect_text("status.code", "Macros and checks are off")
            .unwrap();
        ui.click(scenarios::PROJECTS_TAB).unwrap();
        ui.expect_present("view.projects.tree.question").unwrap();
        ui.click("view.projects.tree.button.allow-code").unwrap();
        ui.expect_absent("view.projects.tree.question").unwrap();
        ui.expect_absent("status.code").unwrap();
        expect_moved_value(&mut ui);
        window.quit();
    }

    let mut window = Headless::launch_sized(cx, rust_platform_with_state(&state), (1400, 900));
    let mut ui = Ui::new(&mut window);
    expect_moved_value(&mut ui);
    ui.expect_absent("view.projects.tree.question").unwrap();

    // The status bar switches on again what the settings switched off.
    ui.click("menu.run").unwrap();
    ui.click("menu.run.rust-project-settings").unwrap();
    ui.double_click("view.rust.project-policy.node.check-off")
        .unwrap();
    ui.press("escape").unwrap();
    ui.expect_text("status.code", "Checks are off").unwrap();
    ui.click("status.code").unwrap();
    ui.click("menu.project-code.allow").unwrap();
    ui.expect_absent("status.code").unwrap();
    expect_moved_value(&mut ui);
}
