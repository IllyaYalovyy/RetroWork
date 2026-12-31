//! Editing sources: typing, undo, saving, reloading, indentation, settings
//! that change open editors, find and replace, and line commands.

use super::*;

/// Adds a button beside the first line and the last, which the next edit
/// removes until the plugin has looked at the text again.
struct LineAction;

impl Module for LineAction {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.line-action",
            "Line Action",
            semver::Version::new(0, 1, 0),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.on_gutter_click(|_, _| Ok(()))?;
        let command = CommandId::literal("test.line-action.show");
        cx.command(command.clone(), "Show Line Action", |cx| {
            let document = cx.shell.active_document().expect("an open source");
            let revision = document.provider.session().expect("a source").revision();
            let marks = [1, 200].map(|line| {
                let mark = GutterMark {
                    line,
                    kind: "test-line-action".into(),
                    description: "Line action".into(),
                    shape: GutterShape::Icon("play"),
                };
                (mark, Tone::Info)
            });
            cx.set_gutter_snapshot(document.id, "marks", revision, marks.into())
        })?;
        cx.context_menu_item(
            MenuContext::Gutter("test-line-action".into()),
            "run",
            "Run",
            command.clone(),
            None,
            10,
        )?;
        cx.key_binding("ctrl-alt-shift-y", command, None)
    }
}

#[gpui::test]
fn typing_moves_no_text_while_gutter_buttons_are_refreshed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    fs::write(&path, "note\n".repeat(200)).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(LineAction)
        .build();
    retrowork_editor::open_source_file(platform.shell_mut(), &path);
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("ctrl-alt-shift-y").unwrap();
    ui.visible("doc.gutter-action.1").unwrap();
    let before = ui.visible("doc.caret").unwrap().bounds.x;
    ui.type_text("x").unwrap();
    ui.expect_absent("doc.gutter-action.1").unwrap();
    let typed = ui.visible("doc.caret").unwrap().bounds.x;
    assert!(
        (before..before + 15.).contains(&typed),
        "{before} then {typed}"
    );

    ui.press("ctrl-alt-shift-y").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.visible("doc.gutter-action.200").unwrap();
    ui.expect_absent("doc.gutter-action.1").unwrap();
}

/// Counts the clicks beside the lines, as the debugger does, and tells the ranges
/// of a language server.
struct BesideLines(Rc<std::cell::Cell<usize>>, Vec<std::ops::Range<usize>>);

impl Module for BesideLines {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.beside-lines",
            "Beside Lines",
            semver::Version::new(0, 1, 0),
        )
        .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let rust = SourceLanguage {
            name: "rust",
            extensions: &["rs"],
            line_comment: Some("//"),
            ..SourceLanguage::default()
        };
        cx.require_service::<SourceLanguages>()?
            .register(cx, rust)?;
        let clicks = self.0.clone();
        cx.on_gutter_click(move |_, _| {
            clicks.set(clicks.get() + 1);
            Ok(())
        })?;
        let command = CommandId::literal("test.beside-lines.serve");
        let ranges = self.1.clone();
        cx.command(command.clone(), "Serve Ranges", move |cx| {
            let document = cx.shell.active_document().expect("an open source");
            let session = document.provider.session().expect("a source");
            session.set_folding_ranges(session.revision(), ranges.clone());
            Ok(())
        })?;
        cx.key_binding("ctrl-alt-shift-y", command, None)
    }
}

#[gpui::test]
fn arrows_fold_uses_comments_and_functions_until_they_are_clicked_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("main.rs");
    let uses: String = (0..5).map(|n| format!("use a{n};\n")).collect();
    // The uses are lines 1 to 5, the comment is 7 to 9 and the function 11 to 13.
    let comment = "/// About it.\n".repeat(3);
    let code = "#[test]\nfn item() {\n    work();\n}\n// Alone.\n";
    let text = format!("{uses}\n{comment}{code}");
    fs::write(&path, &text).unwrap();
    let body = text.find("{\n    work").unwrap()..text.find("}\n//").unwrap() + 1;
    let about = uses.len() + 1..uses.len() + comment.len();
    let ranges = vec![0..uses.len() - 1, about, body];
    let clicks = Rc::new(std::cell::Cell::new(0));
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(BesideLines(clicks.clone(), ranges))
        .build();
    retrowork_editor::open_source_file(platform.shell_mut(), &path);
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    // The lines with an arrow, and whether they are folded.
    let expect_arrows = |ui: &mut Ui<'_>, expected: &[(usize, bool)]| {
        ui.wait_for(&format!("the arrows {expected:?}"), |snapshot| {
            let arrows = snapshot.with_prefix("doc.fold.");
            arrows.len() == expected.len()
                && expected.iter().all(|(line, folded)| {
                    (arrows.iter()).any(|arrow| {
                        arrow.id == format!("doc.fold.{line}") && arrow.selected == *folded
                    })
                })
        })
        .unwrap();
    };

    // The grammar knows no run of uses.
    ui.visible("doc.fold.11").unwrap();
    expect_arrows(&mut ui, &[(7, false), (11, false)]);
    ui.click("doc.fold.7").unwrap();
    ui.expect_absent("doc.gutter.8").unwrap();
    ui.expect_present("doc.gutter.10").unwrap();

    // The server knows it, and what is folded stays so.
    ui.click("doc.source").unwrap();
    ui.press("ctrl-alt-shift-y").unwrap();
    ui.visible("doc.fold.1").unwrap();
    ui.click("doc.fold.1").unwrap();
    ui.click("doc.fold.11").unwrap();
    ui.expect_absent("doc.gutter.2").unwrap();
    ui.expect_absent("doc.gutter.12").unwrap();
    let folded = [(1, true), (7, true), (11, true)];
    expect_arrows(&mut ui, &folded);
    assert_eq!(clicks.get(), 0, "an arrow is no place for a mark");

    // Typing right below what is folded opens nothing, and neither does an answer.
    ui.press("ctrl-end").unwrap();
    ui.type_text("x").unwrap();
    expect_arrows(&mut ui, &folded);
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    ui.type_text("// y").unwrap();
    ui.press("down").unwrap();
    ui.press("down").unwrap();
    ui.press("home").unwrap();
    ui.press("enter").unwrap();
    let moved = [(1, true), (7, true), (12, true)];
    expect_arrows(&mut ui, &moved);

    for line in [1, 7, 12] {
        ui.click(&format!("doc.fold.{line}")).unwrap();
        ui.expect_present(&format!("doc.gutter.{}", line + 1))
            .unwrap();
    }
    assert_eq!(clicks.get(), 0);
    ui.click("doc.gutter.12").unwrap();
    assert_eq!(clicks.get(), 1);
}

#[gpui::test]
fn the_fold_keys_act_on_the_block_around_the_caret(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("main.rs");
    let uses = "use a::{\n    b::{\n        C,\n    },\n};\nuse d;\n";
    let code = "// One.\n// Two.\nfn item() {\n    // Three.\n    // Four.\n    work();\n}\n";
    fs::write(&path, format!("{uses}\n{code}")).unwrap();
    let nested = 7..uses.find(";\nuse d").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(BesideLines(Rc::default(), vec![nested]))
        .build();
    retrowork_editor::open_source_file(platform.shell_mut(), &path);
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.visible("doc.fold.10").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();

    // Right below the comment in the function, the function folds.
    ui.press_repeatedly("down", 12).unwrap();
    ui.expect_text("doc.source", "    work();").unwrap();
    ui.press("ctrl--").unwrap();
    ui.expect_text("doc.source", "fn item() {").unwrap();
    ui.expect_selected("doc.fold.10", true).unwrap();
    ui.expect_absent("doc.gutter.11").unwrap();
    // The comment above it is folded too, and stays so when the function opens.
    ui.press("ctrl-_").unwrap();
    ui.expect_selected("doc.fold.8", true).unwrap();
    ui.press("ctrl-=").unwrap();
    ui.expect_selected("doc.fold.10", false).unwrap();
    ui.expect_selected("doc.fold.8", true).unwrap();

    // Of a list in a list, only the last line of the outer one stays.
    ui.press("ctrl-+").unwrap();
    ui.press("ctrl-alt-shift-y").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("ctrl--").unwrap();
    ui.expect_absent("doc.gutter.4").unwrap();
    ui.expect_present("doc.gutter.5").unwrap();
}

#[gpui::test]
fn source_gutter_toggles_with_pointer_input_and_tracks_undo(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("sample.txt");
    fs::write(&source, "original\n").unwrap();
    let packages = sample_packages();
    let mut platform = demo_platform(packages.path(), None);
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        source.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();

    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "original").unwrap();
    scenarios::prepare_gutter_marks(&mut ui).unwrap();
    scenarios::exercise_gutter_marks(&mut ui).unwrap();
}

#[gpui::test]
fn editing_preserves_undo_blocks_dirty_close_and_keeps_edits_through_disk_conflicts(
    cx: &mut TestAppContext,
) {
    use retrowork_platform::{
        DocumentFactory, DocumentKind, OpenedDocument, SourceModel, ViewEvent,
        document_file::{Disk, DocumentFile},
        document_session::{DocumentSession, SourceEvent},
    };
    #[derive(Clone)]
    struct Source(SourceModel);
    impl ViewProvider for Source {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(self.0.clone())
        }
        fn can_close(&self) -> Result<(), retrowork_platform::CloseError> {
            self.0.editing.as_ref().unwrap().can_close()
        }
        fn handle(
            &self,
            event: ViewEvent,
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<(), retrowork_platform::CommandError> {
            if let ViewEvent::Native(event) = event
                && let Some(SourceEvent::Edited(text)) = event.get::<SourceEvent>()
            {
                self.0.editing.as_ref().unwrap().edit(text.clone());
            }
            Ok(())
        }
    }
    impl DocumentFactory for Source {
        fn open(
            &self,
            _: &retrowork_platform::OpenRequest<'_>,
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<OpenedDocument, retrowork_platform::CommandError> {
            Ok(OpenedDocument {
                title: "Source".into(),
                provider: Rc::new(self.clone()),
            })
        }
    }
    struct Plugin(Source);
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.editing", "Editing", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(
                DocumentKind::literal("test.source"),
                Rc::new(self.0.clone()),
            )?;
            cx.command(CommandId::literal("test.open-source"), "Source", |cx| {
                cx.shell
                    .open_document(DocumentKind::literal("test.source"), "source");
                Ok(())
            })?;
            cx.key_binding("ctrl-o", CommandId::literal("test.open-source"), None)?;
            cx.command(
                CommandId::literal("test.open-other"),
                "Other source",
                |cx| {
                    cx.shell
                        .open_document(DocumentKind::literal("test.source"), "other");
                    Ok(())
                },
            )?;
            cx.key_binding("ctrl-p", CommandId::literal("test.open-other"), None)
        }
    }
    for original in ["original", ""] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source.txt");
        std::fs::write(&path, original).unwrap();
        let file = DocumentFile::open(retrowork_platform::here().files(), &path, 128).unwrap();
        let model = SourceModel {
            text: file.text(),
            editing: Some(DocumentSession::new(file)),
            reveal: Some(retrowork_platform::Reveal {
                point: retrowork_platform::TextPoint::new(1, 1),
                serial: 1,
            }),
            message: String::new(),
            actions: Vec::new(),
            language: None,
            style: Default::default(),
        };
        let mut driver = Headless::launch(
            cx,
            Platform::builder().module(Plugin(Source(model))).build(),
        );
        let mut ui = Ui::new(&mut driver);
        ui.press("ctrl-o").unwrap();
        ui.click("doc.source").unwrap();
        ui.press("ctrl-a").unwrap();
        ui.type_text("x").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.expect_text("doc.save-state", "Modified").unwrap();
        ui.press("ctrl-w").unwrap();
        ui.expect_present("doc.source").unwrap();
        ui.expect_text_contains("status.message", "Unsaved changes")
            .unwrap();
        ui.expect_present("dialog.discard.cancel").unwrap();
        ui.click("doc.source").unwrap();
        ui.type_text("blocked").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.press("escape").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        // This document cannot save itself, so Enter keeps it.
        ui.press("ctrl-w").unwrap();
        ui.expect_focused("dialog.discard.cancel").unwrap();
        ui.press("enter").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.press("ctrl-q").unwrap();
        ui.expect_present("doc.source").unwrap();
        ui.click("dialog.discard.cancel").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        ui.click("doc.source").unwrap();
        ui.press("ctrl-z").unwrap();
        ui.expect_text("doc.source", original).unwrap();
        ui.expect_text("doc.save-state", "Saved").unwrap();
        ui.press("ctrl-y").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.press("ctrl-z").unwrap();
        ui.press("ctrl-w").unwrap();
        ui.expect_absent("doc.source").unwrap();
        ui.press("ctrl-o").unwrap();
        ui.click("doc.source").unwrap();
        ui.type_text("discard").unwrap();
        ui.press("ctrl-w").unwrap();
        ui.click("dialog.discard.confirm").unwrap();
        ui.expect_absent("doc.source").unwrap();
        ui.press("ctrl-o").unwrap();
        ui.press("ctrl-p").unwrap();
        ui.press("ctrl-q").unwrap();
        ui.click("dialog.discard.confirm").unwrap();
        ui.expect_absent("doc.tab.test.source:source").unwrap();
        ui.expect_present("doc.tab.test.source:other").unwrap();
        ui.click("dialog.discard.cancel").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        ui.expect_present("doc.tab.test.source:other").unwrap();
        assert_eq!(
            std::fs::read_to_string(directory.path().join("source.txt")).unwrap(),
            original
        );
    }

    // Another program changes the file while the buffer holds unsaved edits.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    std::fs::write(&path, "original").unwrap();
    let here = retrowork_platform::here();
    let file = DocumentFile::open(here.files(), &path, 128).unwrap();
    let session = DocumentSession::new(file);
    let model = SourceModel {
        text: "original".into(),
        editing: Some(session.clone()),
        reveal: Some(retrowork_platform::Reveal {
            point: retrowork_platform::TextPoint::new(1, 1),
            serial: 1,
        }),
        message: String::new(),
        actions: Vec::new(),
        language: None,
        style: Default::default(),
    };
    let mut driver = Headless::launch(
        cx,
        Platform::builder().module(Plugin(Source(model))).build(),
    );
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-o").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("mine").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    std::fs::write(&path, "theirs").unwrap();
    let observe = || {
        let found = Disk::read(here.files(), &path, 128, None);
        session.observe(found, session.baseline());
    };
    observe();
    ui.expect_text("doc.save-state", "Conflict: file changed on disk")
        .unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.expect_present("dialog.discard.cancel").unwrap();
    ui.press("escape").unwrap();
    std::fs::remove_file(&path).unwrap();
    observe();
    ui.expect_text("doc.save-state", "Conflict: file deleted on disk")
        .unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.checkpoint("conflict-keeps-edits").unwrap();
}

#[gpui::test]
fn save_picker_cancellation_and_response_keep_the_original_document_identity(
    cx: &mut TestAppContext,
) {
    use retrowork_platform::{
        DocumentFactory, DocumentKind, OpenedDocument, SavePathRequest, TextModel,
    };
    struct Provider;
    impl ViewProvider for Provider {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Text(TextModel::default())
        }
    }
    impl DocumentFactory for Provider {
        fn open(
            &self,
            request: &retrowork_platform::OpenRequest<'_>,
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<OpenedDocument, retrowork_platform::CommandError> {
            Ok(OpenedDocument {
                title: request.resource.into(),
                provider: Rc::new(Provider),
            })
        }
    }
    struct Plugin;
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.picker", "Picker", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(DocumentKind::literal("test.file"), Rc::new(Provider))?;
            cx.command(CommandId::literal("test.open"), "Open", |cx| {
                cx.shell
                    .open_document(DocumentKind::literal("test.file"), "original");
                Ok(())
            })?;
            cx.key_binding("ctrl-o", CommandId::literal("test.open"), None)?;
            cx.command(CommandId::literal("test.save-as"), "Save As", |cx| {
                if let Some(args) = cx.args {
                    let id = serde_json::from_value(args["document"].clone()).unwrap();
                    let resource = cx.shell.document(id).unwrap().resource.clone();
                    cx.shell.set_status(format!(
                        "Chosen for {resource}: {}",
                        args["path"].as_str().unwrap()
                    ));
                } else {
                    cx.shell.choose_save_path(SavePathRequest {
                        document: cx.shell.active_document().unwrap().id,
                        directory: "/tmp".into(),
                        name: "copy.rs".into(),
                        command: CommandId::literal("test.save-as"),
                    });
                }
                Ok(())
            })?;
            cx.key_binding("ctrl-shift-s", CommandId::literal("test.save-as"), None)
        }
    }
    let platform = Platform::builder().module(Plugin).build();
    let inbox = platform.services().inbox().clone();
    let mut driver = Headless::launch(cx, platform);
    Ui::new(&mut driver).press("ctrl-o").unwrap();
    Ui::new(&mut driver).press("ctrl-shift-s").unwrap();
    assert!(driver.cx.did_prompt_for_new_path());
    driver.cx.simulate_new_path_selection(|_| None);
    driver.frame();
    assert!(
        !driver
            .snapshot()
            .unwrap()
            .text("status.message")
            .unwrap_or_default()
            .starts_with("Chosen")
    );
    Ui::new(&mut driver).press("ctrl-shift-s").unwrap();
    inbox
        .try_post(Box::new(|cx| {
            cx.shell
                .open_document(DocumentKind::literal("test.file"), "other")
        }))
        .unwrap();
    driver.frame();
    driver.cx.simulate_new_path_selection(|directory| {
        assert_eq!(directory, Path::new("/tmp"));
        Some(directory.join("copy.rs"))
    });
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("status.message", "Chosen for original: copy.rs")
        .unwrap();
    ui.expect_tooltip("status.message", "Chosen for original: /tmp/copy.rs")
        .unwrap();
}

#[gpui::test]
fn rust_sources_highlight_while_typing_incomplete_code_and_unicode(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let notes = directory.path().join("notes.txt");
    let main = directory.path().join("main.rs");
    // Larger than the editor parses on the UI thread, so every change leaves
    // a background parse pending. GPUI's test clock never lets that parse
    // finish here: typed text appearing proves input does not wait for it.
    let large = "fn item() -> u32 { 1 }\n".repeat(12_000);
    fs::write(&notes, "fn main() {}\n").unwrap();
    fs::write(&main, &large).unwrap();
    let mut platform = build_platform(&Options::default());
    for path in [&notes, &main] {
        platform.shell_mut().open_document(
            retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
    }
    let notes_tab = format!("doc.tab.projects.source:{}", notes.display());
    let main_tab = format!("doc.tab.projects.source:{}", main.display());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "fn item() -> u32 { 1 }")
        .unwrap();
    ui.expect_text("doc.language", "rust").unwrap();
    ui.expect_text_contains("doc.position", "· rust").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.type_text("fn é日本 { let s = 1").unwrap();
    ui.expect_text_contains("doc.source", "fn é日本 { let s = 1")
        .unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    ui.expect_text_contains("doc.position", "Ln 12001,")
        .unwrap();
    ui.press("ctrl-home").unwrap();
    ui.type_text("// ü ").unwrap();
    ui.expect_text("doc.source", "// ü fn item() -> u32 { 1 }")
        .unwrap();
    ui.expect_text("doc.language", "rust").unwrap();

    ui.click(&notes_tab).unwrap();
    ui.expect_text("doc.source", "fn main() {}").unwrap();
    ui.expect_text("doc.language", "").unwrap();
    ui.wait_for("plain text without a language", |snapshot| {
        snapshot
            .text("doc.position")
            .is_some_and(|status| !status.contains("rust"))
    })
    .unwrap();
    ui.click(&main_tab).unwrap();
    ui.expect_text("doc.language", "rust").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.click("dialog.discard.confirm").unwrap();
    ui.expect_absent(&main_tab).unwrap();
    ui.expect_text("doc.language", "").unwrap();
    assert_eq!(fs::read_to_string(&main).unwrap(), large);
}

#[gpui::test]
fn save_all_operates_background_source_tabs_without_switching_them(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.rs");
    let second = directory.path().join("second.rs");
    fs::write(&first, "first").unwrap();
    fs::write(&second, "second").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    for path in [&first, &second] {
        platform.shell_mut().open_document(
            retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
    }
    let first_tab = format!("doc.tab.projects.source:{}", first.display());
    let second_tab = format!("doc.tab.projects.source:{}", second.display());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "second").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("second edited").unwrap();
    ui.click(&first_tab).unwrap();
    ui.expect_text("doc.source", "first").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("first edited").unwrap();
    ui.press("ctrl-alt-s").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    ui.expect_selected(&first_tab, true).unwrap();
    ui.click(&second_tab).unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_eq!(fs::read_to_string(&first).unwrap(), "first edited");
    assert_eq!(fs::read_to_string(&second).unwrap(), "second edited");
    ui.click("doc.source").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.save-all").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_ne!(fs::read_to_string(&second).unwrap(), "second edited");

    // Enter saves a tab that is closed with unsaved edits, unless another
    // button has the keyboard.
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("at last").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.expect_focused("dialog.discard.save").unwrap();
    ui.press("tab").unwrap();
    ui.expect_focused("dialog.discard.cancel").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent("dialog.discard.save").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.expect_focused("dialog.discard.save").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent(&second_tab).unwrap();
    assert_eq!(fs::read_to_string(&second).unwrap(), "at last");
}

#[gpui::test]
fn save_as_asks_before_replacing_and_only_its_button_agrees(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let (original, target) = (root.join("source.rs"), root.join("target.rs"));
    fs::write(&original, "original").unwrap();
    fs::write(&target, "theirs").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        original.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    scenarios::replace_source_text(&mut Ui::new(&mut driver), "mine").unwrap();
    let ask = |driver: &mut Headless| {
        Ui::new(driver).press("ctrl-shift-s").unwrap();
        driver.frame();
        assert!(driver.cx.did_prompt_for_new_path());
        driver
            .cx
            .simulate_new_path_selection(|_| Some(target.clone()));
        Ui::new(driver)
            .expect_text_contains("dialog.overwrite.message", "Replace target.rs?")
            .unwrap();
    };
    let unchanged = || {
        assert_eq!(fs::read_to_string(&original).unwrap(), "original");
        assert_eq!(fs::read_to_string(&target).unwrap(), "theirs");
    };

    for refusal in ["escape", "enter", "dialog.overwrite.cancel"] {
        ask(&mut driver);
        let mut ui = Ui::new(&mut driver);
        let mark = ui.trace_mark().unwrap();
        match refusal {
            "escape" | "enter" => ui.press(refusal).unwrap(),
            button => ui.click(button).unwrap(),
        }
        ui.expect_absent("dialog.overwrite.confirm").unwrap();
        ui.expect_trace(mark, &[("dialog.closed", "overwrite.cancel")])
            .unwrap();
        ui.expect_text("status.message", "Replace cancelled")
            .unwrap();
        ui.expect_text("doc.save-state", "Modified").unwrap();
        unchanged();
    }

    ask(&mut driver);
    let mut ui = Ui::new(&mut driver);
    ui.click("dialog.overwrite.confirm").unwrap();
    ui.expect_absent("dialog.overwrite.confirm").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    ui.expect_present(&format!("doc.tab.projects.source:{}", target.display()))
        .unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
}

#[gpui::test]
fn a_text_from_disk_replaces_the_shown_one_in_its_place(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.rs");
    fs::write(&path, "original").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let tab = format!("doc.tab.projects.source:{}", path.display());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "original").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("mine").unwrap();
    fs::write(&path, "external").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.click("dialog.discard.cancel").unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.click("dialog.discard.confirm").unwrap();
    ui.expect_text("doc.source", "external").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    ui.expect_text_contains("status.message", "Reloaded")
        .unwrap();
    ui.expect_selected(&tab, true).unwrap();
    // What was discarded by mistake comes back.
    ui.click("doc.source").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    ui.press("ctrl-y").unwrap();
    ui.expect_text("doc.source", "external").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    fs::remove_file(&path).unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.expect_text_contains("doc.save-state", "Cannot reload")
        .unwrap();
    ui.expect_text("doc.source", "external").unwrap();

    // The caret and the lines on the screen stay where they are in the text when
    // a tool writes the file.
    let lines = |first: usize| -> String {
        let lines = (first..200).map(|line| format!("line {line}\n"));
        lines.collect()
    };
    fs::write(&path, lines(20)).unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.expect_text("doc.source", "line 20").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.press_repeatedly("up", 50).unwrap();
    ui.expect_text("doc.source", "line 150").unwrap();
    ui.expect_text("status.position", "Ln 131, Col 1").unwrap();
    fs::write(&path, lines(0)).unwrap();
    ui.expect_text("status.position", "Ln 151, Col 1").unwrap();
    ui.expect_text("doc.source", "line 150").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
}

#[gpui::test]
fn commands_act_on_the_cursor_the_editor_shows(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.rs");
    fs::write(&path, "fn main() {}\nlet value = 1;\n").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "fn main() {}").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    for _ in 0..4 {
        ui.press("right").unwrap();
    }
    ui.expect_text_contains("doc.position", "Ln 2, Col 5")
        .unwrap();
    let session = driver.cx.read(|cx| {
        let platform = driver.workbench.read(cx).platform();
        let document = platform.shell().active_document().unwrap();
        document.provider.session().unwrap()
    });
    // A cursor update the session missed, as a reveal can leave it.
    session.set_cursor(retrowork_platform::TextPoint::new(1, 1));
    driver.frame();
    assert_eq!(session.cursor(), retrowork_platform::TextPoint::new(2, 5));
}

/// Waits until the settings file holds `text`. It is written in the background.
fn expect_setting(ui: &mut Ui<'_>, text: &str) {
    ui.expect_file_with("settings.toml", &format!("with {text:?}"), |settings| {
        settings.contains(text)
    })
    .unwrap();
}

/// Opens each of `files` as a source document in a platform that has the
/// editor and the workbench's settings, reading user settings from `settings`.
fn editing_platform(settings: &Path, files: &[&Path]) -> Platform {
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_workbench::views::WorkbenchModule)
        .user_settings(settings)
        .build();
    for path in files {
        platform.shell_mut().open_document(
            retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
    }
    platform
}

#[gpui::test]
fn tab_and_enter_insert_the_indentation_in_effect(cx: &mut TestAppContext) {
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
    let platform = editing_platform(&settings, &files.each_ref().map(|file| file.as_path()));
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
}

/// Waits for `condition`, which depends on a settings file being read in the
/// background.
fn wait_until(driver: &mut Headless, what: &str, condition: impl Fn(&mut Headless) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !condition(driver) {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
        driver.frame();
    }
}

fn theme_is_dark(driver: &mut Headless) -> bool {
    driver.cx.read(|cx| {
        use gpui::component::ActiveTheme as _;
        cx.theme().is_dark()
    })
}

#[gpui::test]
fn the_theme_font_and_tab_width_settings_apply_to_open_editors_without_restart(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    let file = directory.path().join("main.rs");
    fs::write(&file, "fn main() {}\n").unwrap();
    let platform = editing_platform(&settings, &[&file]);
    let mut driver = Headless::launch(cx, platform);
    Ui::new(&mut driver)
        .expect_text("doc.indentation", "Spaces: 4 (settings)")
        .unwrap();
    assert!(!theme_is_dark(&mut driver), "the default theme is light");
    let rows = |driver: &mut Headless| {
        let snapshot = driver.snapshot().unwrap();
        snapshot.text("doc.font").unwrap().to_owned()
    };
    let default_rows = rows(&mut driver);
    assert!(default_rows.contains("13px, rows 20px"), "{default_rows}");
    let light_chrome = driver.cx.read(|cx| {
        use gpui::component::ActiveTheme as _;
        cx.theme().tab_bar
    });

    fs::write(
        &settings,
        "[workbench]\ntheme = \"dark\"\n\n[editor]\nfont-size = 20\nfont-family = \"Noto Sans Mono\"\ntab-width = 8\ninsert-spaces = false\n",
    )
    .unwrap();
    wait_until(&mut driver, "the dark theme applies", theme_is_dark);
    wait_until(&mut driver, "the editor settings apply", |driver| {
        rows(driver).contains("Noto Sans Mono 20px, rows 30px")
    });
    Ui::new(&mut driver)
        .expect_text("doc.indentation", "Tabs: 8 (settings)")
        .unwrap();
    let dark_chrome = driver.cx.read(|cx| {
        use gpui::component::ActiveTheme as _;
        cx.theme().tab_bar
    });
    assert_ne!(light_chrome, dark_chrome);

    // A theme that is missing leaves everything as it was until its file comes.
    fs::write(&settings, "[workbench]\ntheme = \"Purple\"\n").unwrap();
    Ui::new(&mut driver)
        .expect_output_contains("There is no theme with the name “Purple”.")
        .unwrap();
    assert!(theme_is_dark(&mut driver));
    let themes = directory.path().join("themes");
    fs::create_dir(&themes).unwrap();
    let theme = r##"{ "themes": [{
        "name": "Purple", "mode": "light", "colors": { "background": "#e8dcff" }
    }] }"##;
    fs::write(themes.join("mine.json"), theme).unwrap();
    wait_until(&mut driver, "the theme of the file applies", |driver| {
        !theme_is_dark(driver)
    });
    fs::write(&settings, "[workbench]\ntheme = \"High Contrast Dark\"\n").unwrap();
    wait_until(&mut driver, "a dark theme applies", theme_is_dark);

    // Following the system, which the test window reports as light.
    fs::write(&settings, "[workbench]\ntheme = \"system\"\n").unwrap();
    wait_until(&mut driver, "the theme follows the system", |driver| {
        !theme_is_dark(driver)
    });
    fs::write(&settings, "[workbench]\ntheme = \"dark\"\n").unwrap();
    wait_until(&mut driver, "the dark theme applies again", theme_is_dark);
    fs::write(&settings, "[workbench]\ntheme = \"light\"\n").unwrap();
    wait_until(&mut driver, "the light theme applies", |driver| {
        !theme_is_dark(driver)
    });
}

#[gpui::test]
fn desktop_themes_apply_from_view_and_keep_the_open_editor(cx: &mut TestAppContext) {
    use gpui::component::ActiveTheme as _;

    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    let file = directory.path().join("main.rs");
    fs::write(&file, "fn main() {}").unwrap();
    let mut driver = Headless::launch(cx, editing_platform(&settings, &[&file]));
    driver.files = Some(directory.path().to_owned());
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.type_text(" // draft").unwrap();
    let initial = cx.read(|cx| cx.theme().clone());

    let mark = ui.trace_mark().unwrap();
    ui.click("menu.view").unwrap();
    ui.click("menu.view.theme").unwrap();
    ui.expect_selected("menu.view.theme.light", true).unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent("menu.view.theme.cosmic-auto").unwrap();
    ui.expect_no_trace(mark, "command.executed").unwrap();
    assert!(!settings.exists());

    for name in [
        "COSMIC Auto",
        "COSMIC Dark",
        "COSMIC Light",
        "COSMIC Ember Dark",
        "COSMIC Ember Light",
        "GNOME Adwaita Dark",
        "GNOME Adwaita Light",
        "KDE Breeze Dark",
        "KDE Breeze Light",
    ] {
        let id = name.to_lowercase().replace(' ', "-");
        scenarios::choose_theme(&mut ui, &id).unwrap();
        expect_setting(&mut ui, &format!("theme = \"{name}\""));
        ui.expect_text("doc.source", "fn main() {} // draft")
            .unwrap();
        cx.read(|cx| {
            let theme = cx.theme();
            let applied = if name == "COSMIC Auto" {
                "COSMIC Light"
            } else {
                name
            };
            assert_eq!(theme.theme_name().as_str(), applied);
            assert_eq!(theme.is_dark(), name.ends_with("Dark"));
            assert_eq!(theme.highlight_theme.name, applied);
            assert_eq!(theme.mono_font_size, initial.mono_font_size);
        });
    }
    let field = "doc.field.workbench.theme";
    ui.press("ctrl-alt-p").unwrap();
    ui.type_text("colours").unwrap();
    ui.expect_text(field, "KDE Breeze Light").unwrap();
    ui.click(field).unwrap();
    ui.click(&format!("{field}.1")).unwrap();
    ui.expect_text(field, "Dark").unwrap();
    scenarios::choose_theme(&mut ui, "cosmic-auto").unwrap();
    ui.expect_text(field, "COSMIC Auto").unwrap();
    scenarios::choose_theme(&mut ui, "cosmic-ember-dark").unwrap();
    ui.expect_text(field, "COSMIC Ember Dark").unwrap();
    ui.click(&format!("{field}.reset")).unwrap();
    ui.expect_text(field, "Light").unwrap();
    cx.read(|cx| {
        assert_eq!(cx.theme().colors, initial.colors);
        assert_eq!(cx.theme().highlight_theme, initial.highlight_theme);
        assert_eq!(cx.theme().radius, initial.radius);
    });
    assert_eq!(fs::read_to_string(file).unwrap(), "fn main() {}");
}

#[gpui::test]
fn the_window_is_zoomed_as_a_whole(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    let file = directory.path().join("main.rs");
    fs::write(&file, "fn main() {}\n").unwrap();
    let mut driver = Headless::launch(cx, editing_platform(&settings, &[&file]));
    driver.files = Some(directory.path().to_owned());
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    let heights = |ui: &mut Ui<'_>| {
        ["menu.file", "doc.crumbs", "status.position"]
            .map(|id| ui.visible(id).unwrap().bounds.height)
    };
    let normal = heights(&mut ui);

    ui.press_repeatedly("ctrl-alt-+", 5).unwrap();
    ui.expect_text("status.message", "Window zoom 150%")
        .unwrap();
    ui.expect_text_contains("doc.font", "13px, rows 30px")
        .unwrap();
    let zoomed = heights(&mut ui);
    for (normal, zoomed) in normal.into_iter().zip(zoomed) {
        assert!(
            (zoomed - normal * 1.5).abs() < 1.5,
            "{normal} became {zoomed}"
        );
    }
    expect_setting(&mut ui, "scale = 150");

    ui.click("menu.view").unwrap();
    ui.click("menu.view.zoom").unwrap();
    ui.click("menu.view.zoom.reset").unwrap();
    ui.expect_text("status.message", "Window zoom 100%")
        .unwrap();
    ui.expect_text_contains("doc.font", "13px, rows 20px")
        .unwrap();
    assert_eq!(heights(&mut ui), normal);
}

/// A platform whose only source document is `path`.
fn platform_with_source(path: &Path) -> Platform {
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(LogsModule)
        .build();
    open_test_source(platform, path)
}

#[gpui::test]
fn find_and_replace_search_the_source_by_keyboard_and_pointer(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    fs::write(&path, "one two\nTwo two three\nthree_two two\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "one two").unwrap();
    scenarios::find_and_replace_in_active_source(&mut ui).unwrap();
}

/// The bar starts with the selected text. The search goes on without the bar, also
/// in another file.
#[gpui::test]
fn the_last_search_goes_on_without_the_bar_and_in_other_files(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    let [first, second] = ["first.txt", "second.txt"].map(|name| directory.path().join(name));
    fs::write(&first, "red green\nredo red\n").unwrap();
    fs::write(&second, "green\ngreen red\n").unwrap();
    let platform = editing_platform(&settings, &[&second, &first]);
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let is_at = |ui: &mut Ui<'_>, place: &str| {
        let place = format!("{place} (3 selected)");
        ui.expect_text("status.position", &place).unwrap();
        ui.expect_text("doc.selection", "red").unwrap();
    };
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press_repeatedly("shift-right", 3).unwrap();
    ui.press("ctrl-f").unwrap();
    ui.expect_text("doc.find.query", "red").unwrap();
    ui.expect_text("doc.find.count", "1/3").unwrap();
    ui.click("doc.find.word").unwrap();
    ui.expect_text("doc.find.count", "1/2").unwrap();
    ui.press("escape").unwrap();

    ui.press("f3").unwrap();
    is_at(&mut ui, "Ln 2, Col 9");
    ui.expect_text("status.message", "Match 2 of 2 for red")
        .unwrap();
    ui.press("f3").unwrap();
    is_at(&mut ui, "Ln 1, Col 4");
    ui.press("shift-f3").unwrap();
    is_at(&mut ui, "Ln 2, Col 9");
    ui.expect_absent("doc.find.query").unwrap();

    let tab = format!("doc.tab.projects.source:{}", second.display());
    ui.click(&tab).unwrap();
    ui.press("f3").unwrap();
    is_at(&mut ui, "Ln 2, Col 10");
    ui.press("ctrl-f").unwrap();
    ui.expect_text("doc.find.query", "red").unwrap();
    ui.expect_selected("doc.find.word", true).unwrap();
    ui.type_text("green").unwrap();
    ui.expect_text("doc.find.count", "1/2").unwrap();
    ui.press("up").unwrap();
    ui.expect_text("doc.find.query", "red").unwrap();
    ui.expect_text("doc.find.count", "1/1").unwrap();
    ui.press("down").unwrap();
    ui.expect_text("doc.find.query", "green").unwrap();
}

/// Replace begins with the lines that are selected, and the bar goes on with all of the
/// text when they are left.
#[gpui::test]
fn the_selected_lines_are_searched_and_replaced_alone(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    fs::write(&path, "red\nred green\nblue red\nred\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    ui.press_repeatedly("shift-down", 2).unwrap();
    ui.press("ctrl-h").unwrap();
    ui.expect_selected("doc.find.selection", true).unwrap();
    ui.type_text("^red").unwrap();
    ui.expect_text("doc.find.count", "No matches").unwrap();
    ui.click("doc.find.regex").unwrap();
    ui.expect_text("doc.find.count", "1/1").unwrap();
    ui.click("doc.find.regex").unwrap();
    ui.click("doc.find.query").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("red").unwrap();
    ui.expect_text("doc.find.count", "1/2").unwrap();
    ui.press("tab").unwrap();
    ui.type_text("x").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("doc.find.count", "1/1").unwrap();
    ui.press_repeatedly("tab", 2).unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("doc.find.message", "Replaced 1 match")
        .unwrap();
    ui.expect_text("doc.find.count", "No matches").unwrap();
    ui.click("doc.find.selection").unwrap();
    ui.expect_selected("doc.find.selection", false).unwrap();
    ui.expect_text_contains("doc.find.count", "/2").unwrap();
    ui.press("escape").unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "red\nx green\nblue x\nred\n"
    );
}

#[gpui::test]
fn line_commands_and_bracket_matching_work_by_keyboard_and_pointer(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.rs");
    fs::write(&path, "fn main() {}\n").unwrap();
    let platform = open_test_source(build_platform(&Options::default()), &path);
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    scenarios::edit_lines(&mut ui).unwrap();
    scenarios::type_rust_and_match_brackets(&mut ui).unwrap();
}

#[gpui::test]
fn sample_language_pairs_and_comments_through_editor_input(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(scenarios::SAMPLE_SOURCE);
    fs::write(&path, "start").unwrap();
    let platform = open_test_source(
        build_platform(&Options {
            samples: true,
            ..Options::default()
        }),
        &path,
    );
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    scenarios::type_sample_language(&mut ui).unwrap();
    scenarios::comment_sample_language(&mut ui).unwrap();
    ui.press("ctrl-shift-c").unwrap();
    ui.expect_text("doc.source", "<item>").unwrap();
}

/// Selects the first of three Rust lines, which reads `text`, with Shift+Down
/// from its start, or with Shift+Up from the start of the second line. The
/// selection then ends at the start of a line, and the caret is at its end or,
/// when `reversed`, at its start.
fn select_first_line(ui: &mut Ui<'_>, reversed: bool, text: &str) {
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    if reversed {
        ui.press("down").unwrap();
        ui.press("shift-up").unwrap();
    } else {
        ui.press("shift-down").unwrap();
    }
    ui.expect_text("doc.selection", text).unwrap();
}

/// Indent and Outdent leave a line alone that the selection only ends before,
/// keep the selection on the same text and its direction, and are one undo each.
#[gpui::test]
fn indent_and_outdent_skip_the_line_a_selection_ends_before(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.rs");
    fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "alpha").unwrap();
    let document = |ui: &mut Ui<'_>, text: &str| {
        ui.press("ctrl-a").unwrap();
        ui.expect_text("doc.selection", text).unwrap();
    };
    for reversed in [false, true] {
        select_first_line(&mut ui, reversed, "alpha\n");
        ui.press("alt-shift-right").unwrap();
        // The selection keeps its text, and so its end at the start of line 2.
        ui.expect_text("doc.selection", "alpha\n").unwrap();
        document(&mut ui, "    alpha\nbeta\ngamma\n");
        select_first_line(&mut ui, reversed, "    alpha\n");
        ui.press("alt-shift-left").unwrap();
        ui.expect_text("doc.selection", "alpha\n").unwrap();
        // Shift+Down moves the caret: from the end of the selection it adds
        // the next line, from the start it shrinks the selection to nothing.
        ui.press("shift-down").unwrap();
        let moved = if reversed { "" } else { "alpha\nbeta\n" };
        ui.expect_text("doc.selection", moved).unwrap();
        document(&mut ui, "alpha\nbeta\ngamma\n");
        // One undo reverts the Outdent and one more the Indent.
        ui.press("ctrl-z").unwrap();
        document(&mut ui, "    alpha\nbeta\ngamma\n");
        ui.press("ctrl-z").unwrap();
        document(&mut ui, "alpha\nbeta\ngamma\n");
        ui.expect_text("doc.save-state", "Saved").unwrap();
    }
}

/// After the undo of a line command, typing goes on where the caret was.
#[gpui::test]
fn undoing_a_line_command_puts_the_caret_back(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.rs");
    fs::write(&path, "alpha\nbeta\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "alpha").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("right").unwrap();
    ui.press("alt-shift-down").unwrap();
    ui.expect_text_contains("doc.position", "Ln 2").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.selection", "").unwrap();
    ui.type_text("x").unwrap();
    ui.expect_text("doc.source", "axlpha").unwrap();
}

/// The size of the letters, folding, wrapping and several carets, all by key.
#[gpui::test]
fn text_is_zoomed_folded_and_typed_in_several_places(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    let path = directory.path().join("main.sh");
    let text = "count\nmain() {\n    all=\"$count $count\"\n    discount\n}\n";
    fs::write(&path, format!("{text}# {}\n# end\n", "long ".repeat(100))).unwrap();
    let mut driver = Headless::launch(cx, editing_platform(&settings, &[&path]));
    driver.files = Some(directory.path().to_owned());
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();

    ui.press("ctrl-alt-=").unwrap();
    ui.expect_text_contains("doc.font", "14px").unwrap();
    ui.press("ctrl-alt-0").unwrap();
    ui.expect_text_contains("doc.font", "13px").unwrap();

    // The word at the caret, then its two other places. Undo takes back what
    // was typed at all three.
    ui.press_repeatedly("ctrl-d", 3).unwrap();
    ui.expect_text_contains("status.position", "3 carets")
        .unwrap();
    ui.press("ctrl-d").unwrap();
    ui.expect_text_contains("status.message", "Every place")
        .unwrap();
    ui.type_text("sum").unwrap();
    ui.expect_text("doc.source", "sum").unwrap();
    ui.press("escape").unwrap();
    ui.press_repeatedly("down", 2).unwrap();
    ui.expect_text("doc.source", "    all=\"$sum $sum\"")
        .unwrap();
    ui.press_repeatedly("ctrl-z", 2).unwrap();
    ui.press("ctrl-home").unwrap();
    ui.expect_text("doc.source", "count").unwrap();

    // Folding hides the body from the arrow keys too.
    ui.press_repeatedly("down", 2).unwrap();
    ui.press("ctrl--").unwrap();
    ui.expect_text("doc.source", "main() {").unwrap();
    ui.press("down").unwrap();
    ui.expect_text("doc.source", "}").unwrap();
    ui.press("ctrl-=").unwrap();
    ui.press("up").unwrap();
    ui.expect_text("doc.source", "    discount").unwrap();

    // The next row of a wrapped line is the same line.
    ui.press_repeatedly("down", 2).unwrap();
    ui.press("alt-z").unwrap();
    ui.press("down").unwrap();
    ui.expect_text_contains("doc.position", "Ln 6,").unwrap();
    ui.press("alt-z").unwrap();
    ui.press("down").unwrap();
    ui.expect_text("doc.source", "# end").unwrap();
    expect_setting(&mut ui, "soft-wrap = false");
}

/// Offers names at the caret of the active document.
struct Offers;

impl Offers {
    const VIEW: &'static str = "test.offers";
    const COMMAND: &'static str = "test.offer";
}

impl Module for Offers {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.offers", "Offers", semver::Version::new(0, 1, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let view = ViewId::literal(Self::VIEW);
        cx.view(
            view.clone(),
            "Offers",
            ViewLocation::Bottom,
            1,
            Rc::new(Self),
        )?;
        let command = CommandId::literal(Self::COMMAND);
        cx.command(command.clone(), "Offer Names", move |cx| {
            let document = cx.shell.active_document().expect("a document").id;
            let session = (cx.shell.active_document())
                .and_then(|document| document.provider.analysis_session())
                .expect("a source");
            let rows = (0..40).map(|index| SourceChoice {
                label: format!("name{index}"),
                letters: vec![0, 1],
                detail: format!("Type{index}"),
                kind: Some(NameKind::Function),
                ..SourceChoice::default()
            });
            cx.shell.set_source_choices(Some(SourceChoices {
                title: "Names",
                owner: view.clone(),
                document,
                revision: session.revision(),
                point: session.cursor(),
                selection: None,
                start: Some(0),
                presentation: 1,
                rows: rows.collect(),
                empty_hint: String::new(),
                selected: Some(0),
                description: "About `name0`".into(),
                applying: false,
            }));
            Ok(())
        })?;
        cx.key_binding("ctrl-space", command, None)
    }
}

impl ViewProvider for Offers {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(retrowork_platform::TextModel::default())
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let ViewEvent::Native(value) = event else {
            return Ok(());
        };
        let mut shown = cx.shell.take_source_choices().expect("an open list");
        match value.get::<SourceChoiceEvent>() {
            Some(SourceChoiceEvent::Move(rows)) => {
                let row = shown.selected.unwrap().saturating_add_signed(*rows).min(39);
                shown.selected = Some(row);
                shown.description = format!("About `name{row}`").into();
                cx.shell.set_source_choices(Some(shown));
            }
            Some(SourceChoiceEvent::Accept { row, .. }) => {
                cx.shell
                    .set_status(format!("Took {}", shown.rows[*row].label));
            }
            _ => {}
        }
        Ok(())
    }
}

#[gpui::test]
fn names_at_the_caret_are_chosen_with_keys_or_the_mouse(cx: &mut TestAppContext) {
    const LIST: &str = "source.choices";
    const ABOUT: &str = "source.choices.text";
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("note.txt");
    fs::write(&path, "na\n").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(Offers)
        .build();
    retrowork_editor::open_source_file(platform.shell_mut(), &path);
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-end").unwrap();

    ui.press("ctrl-space").unwrap();
    ui.expect_text(ABOUT, "About `name0`").unwrap();
    ui.expect_selected("source.choices.row.0", true).unwrap();
    ui.expect_focused("doc.source").unwrap();
    // The text stands beside the list, and rows below the last are not drawn.
    let list = ui.visible(LIST).unwrap().bounds;
    let about = ui.visible(ABOUT).unwrap().bounds;
    assert!(about.x >= list.x + list.width, "{about:?} covers {list:?}");
    ui.expect_absent("source.choices.row.30").unwrap();

    for key in ["pagedown", "pagedown", "pagedown", "up"] {
        ui.press(key).unwrap();
    }
    ui.expect_selected("source.choices.row.32", true).unwrap();
    ui.expect_text(ABOUT, "About `name32`").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("status.message", "Took name32").unwrap();
    ui.expect_absent(LIST).unwrap();
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")
        .unwrap();

    ui.press("ctrl-space").unwrap();
    ui.click("source.choices.row.2").unwrap();
    ui.expect_text("status.message", "Took name2").unwrap();
    ui.press("ctrl-space").unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent(LIST).unwrap();
}

/// The keys go by the names and lines of code, and comments and pairs grow with
/// what is typed.
#[gpui::test]
fn keys_follow_the_words_lines_and_comments_of_code(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("run.sh");
    fs::write(&path, "# one two\nfind() {\n    self.lines.iter()\n}\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "# one two").unwrap();
    ui.click("doc.source").unwrap();
    let mut press = |keys: &str, line: &str, place: &str| {
        for key in keys.split(' ') {
            ui.press(key).unwrap();
        }
        ui.expect_text("doc.source", line).unwrap();
        ui.expect_text("status.position", place).unwrap();
    };

    // Enter splits the comment.
    press(
        "ctrl-home ctrl-right ctrl-right",
        "# one two",
        "Ln 1, Col 6",
    );
    press("enter", "# two", "Ln 2, Col 3");
    // From name to name, and the name between brackets.
    let code = "    self.lines.iter()";
    press(
        "down down end ctrl-left ctrl-left ctrl-left",
        code,
        "Ln 4, Col 10",
    );
    press("ctrl-shift-right", code, "Ln 4, Col 15 (5 selected)");
    press("(", "    self.(lines).iter()", "Ln 4, Col 16 (5 selected)");
    press("right ctrl-backspace", "    self.().iter()", "Ln 4, Col 11");
    press("ctrl-delete", "    self.(iter()", "Ln 4, Col 11");
    // The first letter comes before the start of the line.
    press("home", "    self.(iter()", "Ln 4, Col 5");
    press("home", "    self.(iter()", "Ln 4, Col 1");
    // Nothing is selected, so the whole line moves. The caret stays in its line.
    press("ctrl-x", "}", "Ln 4, Col 1");
    press("ctrl-home ctrl-right ctrl-v", "# one", "Ln 2, Col 2");
    press("up", "    self.(iter()", "Ln 1, Col 2");
}

/// The middle button inserts what the mouse selected last. The keys that scroll
/// leave the caret in its line.
#[gpui::test]
fn the_middle_button_inserts_and_scrolling_leaves_the_caret(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    fs::write(&path, format!("alpha beta{}", "\n".repeat(200))).unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "alpha beta").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("end").unwrap();
    let (x, y) = ui.visible("doc.caret").unwrap().bounds.center();
    ui.press("ctrl-home").unwrap();
    ui.double_click("doc.caret").unwrap();
    ui.expect_text("doc.selection", "alpha").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.press("ctrl-home").unwrap();
    VisualTestContext::from_window(driver.window, &driver.cx).simulate_mouse_down(
        point(px(x), px(y)),
        MouseButton::Middle,
        Modifiers::default(),
    );
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "alpha betaalpha").unwrap();
    ui.expect_text("status.position", "Ln 1, Col 16").unwrap();

    ui.press_repeatedly("down", 5).unwrap();
    let before = ui.visible("doc.caret").unwrap().bounds.y;
    ui.press_repeatedly("ctrl-down", 3).unwrap();
    ui.press("ctrl-up").unwrap();
    ui.expect_text("status.position", "Ln 6, Col 1").unwrap();
    let after = ui.visible("doc.caret").unwrap().bounds.y;
    assert_eq!(before - after, 40., "two rows of 20 pixels");
}
