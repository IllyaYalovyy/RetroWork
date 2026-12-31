//! The Editor module through the platform's public API, in an application
//! that has no Projects module: opening, editing, Save, Save As, Save All,
//! Reload from Disk, changes made by other programs and crash recovery.

use std::{
    fs,
    path::Path,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_host::{files::Guarded, work::Works};

use retrowork_editor::{
    COMMAND_COPY, COMMAND_CUT, COMMAND_DELETE_LINE, COMMAND_DUPLICATE_LINE, COMMAND_FIND,
    COMMAND_FIND_NEXT, COMMAND_FIND_PREVIOUS, COMMAND_GO_TO_LINE, COMMAND_INDENT,
    COMMAND_MOVE_LINE_DOWN, COMMAND_MOVE_LINE_UP, COMMAND_OUTDENT, COMMAND_PASTE, COMMAND_REPLACE,
    COMMAND_TOGGLE_COMMENT, DOCUMENT_SOURCE, EditorModule, FormatterIndentation, FormatterSettings,
    LineComment, MENU_EDIT, SourceLanguage, SourceLanguages, share_formatter_settings,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, CommandId, Dependency, DesktopRequest,
    DocumentId, DocumentKind, FocusTarget, Indentation, IndentationOrigin, LineCommand, LineEdit,
    MenuContext, MenuId, Module, ModuleManifest, Platform, SourceModel, TextPoint, ViewContent,
    ViewEvent, ViewTarget,
    document_session::{DocumentSession, SourceEvent},
};

/// An application with the editor as its only module besides the platform core.
fn platform() -> Platform {
    let platform = Platform::builder().module(EditorModule).build();
    let modules: Vec<_> = platform
        .modules()
        .iter()
        .map(|module| (module.manifest.id.as_str().to_owned(), module.is_active()))
        .collect();
    assert_eq!(
        modules,
        [
            (retrowork_platform::core::CORE_MODULE_ID.to_owned(), true),
            (retrowork_editor::MODULE_ID.to_owned(), true)
        ]
    );
    platform
}

/// Supplies the Rust file mapping and comment token in an Editor-only test, and a
/// formatter with settings of its own.
struct RustEditorRules;

impl Module for RustEditorRules {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.rust", "Rust", semver::Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        let settings = FormatterSettings {
            language: "rust",
            files: &["format.conf"],
            read: |text| match text {
                "spaces" => Ok(FormatterIndentation {
                    tabs: Some(false),
                    ..FormatterIndentation::default()
                }),
                _ => Err("it says nothing".to_owned()),
            },
        };
        share_formatter_settings(works, settings);
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let languages: Rc<SourceLanguages> = cx.require_service()?;
        languages.register(
            cx,
            SourceLanguage {
                name: "rust",
                extensions: &["rs"],
                line_comment: Some(LineComment::new("//")),
                ..SourceLanguage::default()
            },
        )
    }
}

fn platform_with_rust_rules() -> Platform {
    Platform::builder()
        .module(EditorModule)
        .module(RustEditorRules)
        .build()
}

/// A directory with two source files, `main.src` and `tool.src`.
fn sources() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("main.src"),
        "first\nsecond\nthird\nfourth\n",
    )
    .unwrap();
    fs::write(directory.path().join("tool.src"), "tool source\n").unwrap();
    directory
}

fn command(id: &str) -> CommandId {
    CommandId::new(id).unwrap()
}

/// Runs inbox completions until `condition` holds.
fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
}

fn execute(platform: &mut Platform, id: &str) -> Result<(), CommandError> {
    platform.execute(&command(id), None)
}

/// What the source `id` shows.
fn source_model(platform: &Platform, id: DocumentId) -> SourceModel {
    match platform.document_content(id) {
        Some(ViewContent::Source(model)) => model,
        _ => panic!("the document is no source"),
    }
}

#[test]
fn new_and_open_file_use_pickers_without_an_active_document() {
    use retrowork_editor::{COMMAND_NEW_FILE, COMMAND_OPEN_FILE};
    use retrowork_platform::PathRequest;

    let directory = sources();
    let mut platform = platform();
    execute(&mut platform, COMMAND_NEW_FILE).unwrap();
    let Some(PathRequest::New(prompt)) = platform.shell_mut().take_path_request() else {
        panic!("expected a new file picker");
    };
    assert_eq!(prompt.name, "untitled");
    assert!(platform.shell().documents().is_empty());

    let existing = directory.path().join("tool.src");
    platform
        .execute(
            &prompt.command,
            Some(&serde_json::json!({"path": existing})),
        )
        .unwrap();
    settle(&mut platform, "new file collision is reported", |p| {
        p.shell().status().contains("already exists")
    });
    assert_eq!(fs::read_to_string(&existing).unwrap(), "tool source\n");
    assert!(platform.shell().documents().is_empty());

    let created = directory.path().join("module.rs");
    platform
        .execute(&prompt.command, Some(&serde_json::json!({"path": created})))
        .unwrap();
    settle(&mut platform, "empty module opens", |p| {
        p.shell().active_document().is_some_and(|tab| {
            matches!(p.document_content(tab.id), Some(ViewContent::Source(model)) if model.editing.is_some())
        })
    });
    assert_eq!(fs::read_to_string(&created).unwrap(), "");
    assert_eq!(
        platform.shell().active_document().unwrap().title,
        "module.rs"
    );

    execute(&mut platform, COMMAND_OPEN_FILE).unwrap();
    let Some(PathRequest::File(command)) = platform.shell_mut().take_path_request() else {
        panic!("expected an open file picker");
    };
    platform
        .execute(&command, Some(&serde_json::json!({"path": existing})))
        .unwrap();
    settle(&mut platform, "existing source opens", |p| {
        p.shell().active_document().is_some_and(|tab| {
            matches!(p.document_content(tab.id), Some(ViewContent::Source(model)) if model.text.as_ref() == "tool source\n")
        })
    });
    assert_eq!(platform.shell().documents().len(), 2);
}

#[test]
fn new_file_preserves_the_dirty_tab_for_a_removed_source() {
    use retrowork_editor::COMMAND_NEW_FILE;
    use retrowork_platform::document_session::SourceEvent;

    let directory = sources();
    let path = directory.path().canonicalize().unwrap().join("tool.src");
    let alias = directory.path().join("alias");
    std::os::unix::fs::symlink(directory.path(), &alias).unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = platform
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    let text = "unsaved changes";
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(text.into()).into(),
        )
        .unwrap();
    fs::remove_file(&path).unwrap();

    platform
        .execute(
            &command(COMMAND_NEW_FILE),
            Some(&serde_json::json!({"path": alias.join("tool.src")})),
        )
        .unwrap();
    settle(&mut platform, "the open destination is refused", |p| {
        p.shell().output().lines().iter().any(|line| {
            line.text
                .contains("Cannot create tool.src: Destination is already in use")
        })
    });
    assert!(!path.exists());
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(platform.shell().documents().len(), 1);
    assert!(session.status().dirty);
    assert_eq!(session.text().to_string(), text);
}

#[test]
fn new_file_can_retry_after_a_pending_path_reservation_is_released() {
    use retrowork_editor::COMMAND_NEW_FILE;

    let directory = sources();
    let path = directory.path().canonicalize().unwrap().join("module.rs");
    let mut platform = platform();
    let lease = platform
        .shell_mut()
        .reserve_edit(vec![(path.clone(), None)])
        .unwrap();
    let args = serde_json::json!({"path": path});
    platform
        .execute(&command(COMMAND_NEW_FILE), Some(&args))
        .unwrap();
    settle(&mut platform, "the reserved destination is refused", |p| {
        p.shell().status().contains("Destination is already in use")
    });
    assert!(!path.exists());
    assert!(platform.shell().documents().is_empty());

    drop(lease);
    platform
        .execute(&command(COMMAND_NEW_FILE), Some(&args))
        .unwrap();
    settle(&mut platform, "the released destination opens", |p| {
        p.shell()
            .active_document()
            .is_some_and(|tab| tab.backing_file() == Some(&path))
    });
    assert_eq!(fs::read_to_string(&path).unwrap(), "");
}

#[test]
fn new_file_rejects_a_non_utf8_resolved_parent() {
    use retrowork_editor::COMMAND_NEW_FILE;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let directory = sources();
    let parent = directory.path().join(OsStr::from_bytes(b"invalid-\xff"));
    let alias = directory.path().join("alias");
    fs::create_dir(&parent).unwrap();
    std::os::unix::fs::symlink(&parent, &alias).unwrap();
    let mut platform = platform();
    platform
        .execute(
            &command(COMMAND_NEW_FILE),
            Some(&serde_json::json!({"path": alias.join("module.rs")})),
        )
        .unwrap();
    settle(&mut platform, "the resolved path is refused", |p| {
        p.shell()
            .status()
            .contains("its resolved path is not valid UTF-8")
    });
    assert!(!parent.join("module.rs").exists());
    assert!(platform.shell().documents().is_empty());
}

#[test]
fn edited_sources_block_close_until_they_are_saved() {
    use retrowork_platform::{
        core::{COMMAND_CLOSE_DOCUMENT, COMMAND_EXIT},
        document_session::SourceEvent,
    };
    let directory = sources();
    let mut platform = platform();
    let id = open_source(&mut platform, &directory.path().join("tool.src"));
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("source expected")
    };
    let session = model.editing.unwrap();
    let original = session.text();
    let mut edited = original.clone();
    edited.insert(0, "edited ");
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(edited.clone()).into(),
        )
        .unwrap();
    platform
        .execute(&command(COMMAND_CLOSE_DOCUMENT), None)
        .unwrap();
    assert!(platform.shell().document(id).is_some());
    platform.close_document(id);
    assert!(platform.shell().document(id).is_some());
    platform.execute(&command(COMMAND_EXIT), None).unwrap();
    assert!(!platform.shell().quit_requested());
    assert!(platform.shell().status().contains("Unsaved changes"));
    platform
        .execute(&command(retrowork_editor::COMMAND_SAVE), None)
        .unwrap();
    settle(&mut platform, "source saved", |_| !session.status().saving);
    assert_eq!(session.status().error, None);
    assert!(!session.status().dirty);
    assert_eq!(
        fs::read_to_string(directory.path().join("tool.src")).unwrap(),
        edited.to_string()
    );
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(original).into(),
        )
        .unwrap();
    assert!(session.status().dirty);
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(edited).into(),
        )
        .unwrap();
    platform.close_document(id);
    assert!(platform.shell().document(id).is_none());
}

/// Formats before a save, and panics there.
struct BadFormatter;

impl Module for BadFormatter {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.formatter", "Formatter", semver::Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<retrowork_editor::SaveFormatters>()?
            .register(cx, "bad", Rc::new(Self))
    }
}

impl retrowork_editor::SaveFormatter for BadFormatter {
    fn enabled(&self, _: &DocumentSession) -> bool {
        true
    }

    fn format(
        &self,
        _: DocumentId,
        _: retrowork_editor::FormatReply,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) {
        panic!("no format")
    }
}

#[test]
fn a_formatter_that_panics_fails_alone_and_the_text_is_saved() {
    let directory = sources();
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(BadFormatter)
        .build();
    let file = directory.path().join("tool.src");
    let id = open_source(&mut platform, &file);
    replace_text(&mut platform, id, "edited");
    execute(&mut platform, retrowork_editor::COMMAND_SAVE).unwrap();
    let session = session_of(&platform, id);
    settle(&mut platform, "saved", |_| !session.status().saving);
    assert_eq!(fs::read_to_string(&file).unwrap(), "edited");
    let failure = "The module Formatter (test.formatter) failed: no format";
    assert!(output_mentions(&platform, failure));
    let modules = platform.modules();
    let failed = modules.iter().filter(|module| !module.is_active());
    let failed: Vec<_> = failed.map(|module| &*module.manifest.name).collect();
    assert_eq!(failed, ["Formatter"]);
}

#[test]
fn save_as_retargets_the_same_document_and_keeps_failures_at_the_old_path() {
    use retrowork_editor::{COMMAND_SAVE, COMMAND_SAVE_AS};
    use retrowork_platform::document_session::SourceEvent;
    let directory = sources();
    let mut platform = platform();
    let id = open_source(&mut platform, &directory.path().join("tool.src"));
    let original_resource = platform.shell().document(id).unwrap().resource.clone();
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("source")
    };
    let initial_text = model.text.clone();
    let session = model.editing.unwrap();
    execute(&mut platform, COMMAND_SAVE_AS).unwrap();
    let retrowork_platform::PathRequest::Save(request) =
        platform.shell_mut().take_path_request().unwrap()
    else {
        panic!("save picker")
    };
    assert_eq!(request.document, id);
    assert_eq!(request.name, "tool.src");
    let destination = directory.path().join("copy.src");
    let args = serde_json::json!({"document": id, "path": destination});
    platform
        .execute(&command(COMMAND_SAVE_AS), Some(&args))
        .unwrap();
    platform.close_document(id);
    assert!(platform.shell().document(id).is_some());
    settle(&mut platform, "Save As", |p| {
        p.shell().document(id).unwrap().resource == destination.to_str().unwrap()
    });
    assert_eq!(session.path(), destination);
    assert_eq!(platform.shell().document(id).unwrap().title, "copy.src");
    let Some(ViewContent::Source(after)) = platform.document_content(id) else {
        panic!("source")
    };
    assert!(
        std::sync::Arc::ptr_eq(&initial_text, &after.text),
        "Save As must not reset the editor"
    );
    assert_eq!(
        platform.persisted_state().tabs.documents[0].resource,
        destination.to_str().unwrap()
    );
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited("later".into()).into(),
        )
        .unwrap();
    execute(&mut platform, COMMAND_SAVE).unwrap();
    settle(&mut platform, "save new path", |_| !session.status().saving);
    assert_eq!(fs::read_to_string(&destination).unwrap(), "later");
    assert_eq!(
        fs::read_to_string(&original_resource).unwrap(),
        &*initial_text
    );
    platform.close_document(id);
    assert!(
        platform
            .execute(&command(COMMAND_SAVE_AS), Some(&args))
            .is_err()
    );
}

/// Chooses `destination` in Save As for `id`, as the system picker does.
fn choose_destination(platform: &mut Platform, id: DocumentId, destination: &Path) {
    platform
        .execute(
            &command(retrowork_editor::COMMAND_SAVE_AS),
            Some(&serde_json::json!({"document": id, "path": destination})),
        )
        .unwrap();
}

/// Waits for the question that Save As asks about an existing file.
fn replace_question(platform: &mut Platform) -> retrowork_platform::Confirmation {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(confirmation) = platform.shell_mut().take_confirmation() {
            return confirmation;
        }
        assert!(
            Instant::now() < deadline,
            "no question; status: {}",
            platform.shell().status()
        );
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
}

#[test]
fn save_as_replaces_an_existing_file_only_after_agreement() {
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let (original, existing) = (root.join("tool.src"), root.join("existing.src"));
    fs::write(&existing, "other").unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &original);
    let session = session_of(&platform, id);
    replace_text(&mut platform, id, "mine");
    let unchanged = |platform: &Platform| {
        assert_eq!(fs::read_to_string(&existing).unwrap(), "other");
        assert_eq!(fs::read_to_string(&original).unwrap(), "tool source\n");
        assert_eq!(session.path(), original);
        assert!(session.status().dirty);
        assert_eq!(
            platform.shell().document(id).unwrap().resource,
            original.to_str().unwrap()
        );
    };

    choose_destination(&mut platform, id, &existing);
    let refused = replace_question(&mut platform);
    assert_eq!(refused.document(), Some(id));
    assert_eq!(refused.question().title, "Replace existing.src?");
    assert!(
        refused
            .question()
            .detail
            .contains(existing.to_str().unwrap())
    );
    assert_eq!(refused.question().agree, "Replace");
    unchanged(&platform);
    platform.answer_confirmation(&refused, false);
    assert_eq!(platform.shell().status(), "Replace cancelled");
    platform.answer_confirmation(&refused, true);
    platform.pump();
    unchanged(&platform);

    // The file changes while the question is open.
    choose_destination(&mut platform, id, &existing);
    let stale = replace_question(&mut platform);
    fs::write(&existing, "changed meanwhile").unwrap();
    platform.answer_confirmation(&stale, true);
    settle(&mut platform, "changed target reported", |p| {
        p.shell().status().contains("nothing was overwritten")
    });
    assert!(output_mentions(&platform, "Cannot save"));
    assert_eq!(fs::read_to_string(&existing).unwrap(), "changed meanwhile");
    assert_eq!(session.path(), original);
    assert!(session.status().dirty);
    fs::write(&existing, "other").unwrap();

    choose_destination(&mut platform, id, &existing);
    let agreed = replace_question(&mut platform);
    platform.answer_confirmation(&agreed, true);
    settle(&mut platform, "replaced", |p| {
        p.shell().document(id).unwrap().resource == existing.to_str().unwrap()
    });
    assert_eq!(fs::read_to_string(&existing).unwrap(), "mine");
    assert_eq!(fs::read_to_string(&original).unwrap(), "tool source\n");
    assert_eq!(session.path(), existing);
    assert!(!session.status().dirty);
    assert_eq!(platform.shell().document(id).unwrap().title, "existing.src");

    // The document's own file is replaced after the same question.
    fs::write(&existing, "outside edit").unwrap();
    replace_text(&mut platform, id, "keep mine");
    choose_destination(&mut platform, id, &existing);
    let own = replace_question(&mut platform);
    platform.answer_confirmation(&own, true);
    settle(&mut platform, "own file replaced", |_| {
        !session.status().saving && !session.status().dirty
    });
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep mine");
    assert_eq!(session.status().external, None);
}

#[cfg(unix)]
#[test]
fn save_as_refuses_destinations_it_must_not_replace_without_asking() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    fs::write(root.join("locked.src"), "locked").unwrap();
    fs::set_permissions(root.join("locked.src"), fs::Permissions::from_mode(0o444)).unwrap();
    fs::write(root.join("viewed.src"), "viewed").unwrap();
    fs::set_permissions(root.join("viewed.src"), fs::Permissions::from_mode(0o444)).unwrap();
    symlink("main.src", root.join("link.src")).unwrap();
    fs::create_dir(root.join("folder.src")).unwrap();
    fs::write(root.join("opened.src"), "opened").unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &root.join("tool.src"));
    let session = session_of(&platform, id);
    open_source(&mut platform, &root.join("opened.src"));
    open_source(&mut platform, &root.join("viewed.src"));

    for (name, reason) in [
        ("link.src", "it is a symbolic link"),
        ("folder.src", "it is a directory"),
        ("locked.src", "file is read-only"),
        ("opened.src", "it is open in another document"),
        ("viewed.src", "file is read-only"),
        ("missing/new.src", "No such file"),
    ] {
        let path = root.join(name);
        choose_destination(&mut platform, id, &path);
        let expected = format!("Cannot save as {}: {reason}", path.display());
        settle(&mut platform, &expected, |p| {
            p.shell().status().starts_with(&expected)
        });
        assert!(platform.shell_mut().take_confirmation().is_none(), "{name}");
        assert_eq!(session.path(), root.join("tool.src"), "{name}");
        assert!(output_mentions(&platform, &expected), "{name}");
    }
    for (name, text) in [
        ("main.src", "first\nsecond\nthird\nfourth\n"),
        ("locked.src", "locked"),
        ("opened.src", "opened"),
        ("viewed.src", "viewed"),
    ] {
        assert_eq!(fs::read_to_string(root.join(name)).unwrap(), text);
    }

    // A document that opens the target while the question waits keeps it.
    let late = root.join("main.src");
    choose_destination(&mut platform, id, &late);
    let question = replace_question(&mut platform);
    open_source(&mut platform, &late);
    platform.answer_confirmation(&question, true);
    let expected = format!(
        "Cannot save as {}: it is open in another document",
        late.display()
    );
    assert_eq!(
        platform.shell().status(),
        format!("Document action failed: {expected}")
    );
    assert_eq!(
        fs::read_to_string(&late).unwrap(),
        "first\nsecond\nthird\nfourth\n"
    );
    assert_eq!(session.path(), root.join("tool.src"));
}

#[test]
fn save_all_keeps_other_folders_saving_when_a_background_file_conflicts() {
    use retrowork_editor::{COMMAND_SAVE, COMMAND_SAVE_ALL};
    use retrowork_platform::document_session::SourceEvent;
    let first = sources();
    let second = sources();
    let mut platform = platform();
    assert!(
        platform
            .command_disabled_reason(&command(COMMAND_SAVE_ALL), None)
            .is_some()
    );
    let mut documents = Vec::new();
    for (number, directory) in [(1, &first), (2, &second)] {
        let id = open_source(&mut platform, &directory.path().join("tool.src"));
        let Some(ViewContent::Source(model)) = platform.document_content(id) else {
            panic!("source")
        };
        documents.push((id, model.editing.unwrap()));
        platform
            .view_event(
                &ViewTarget::Document(id),
                SourceEvent::Edited(format!("edited {number}").as_str().into()).into(),
            )
            .unwrap();
    }
    fs::write(first.path().join("tool.src"), "external changes").unwrap();
    let active = open_source(&mut platform, &second.path().join("main.src"));
    platform.execute(&command(COMMAND_SAVE_ALL), None).unwrap();
    assert!(
        platform
            .command_disabled_reason(&command(COMMAND_SAVE_ALL), None)
            .is_some()
    );
    settle(&mut platform, "all writes completed", |_| {
        documents
            .iter()
            .all(|(_, session)| !session.status().saving)
    });
    assert_eq!(platform.shell().active_document().unwrap().id, active);
    assert!(documents[0].1.status().dirty);
    assert!(
        documents[0]
            .1
            .status()
            .error
            .as_ref()
            .unwrap()
            .contains("changed on disk")
    );
    assert!(!documents[1].1.status().dirty);
    assert_eq!(
        fs::read_to_string(first.path().join("tool.src")).unwrap(),
        "external changes"
    );
    assert_eq!(
        fs::read_to_string(second.path().join("tool.src")).unwrap(),
        "edited 2"
    );
    assert!(
        platform
            .shell()
            .output()
            .lines()
            .iter()
            .any(|line| line.text.contains(first.path().to_str().unwrap())
                && line.text.contains("changed on disk"))
    );
    fs::write(first.path().join("tool.src"), "tool source\n").unwrap();
    platform.activate_document(documents[1].0);
    platform
        .execute(
            &command(COMMAND_SAVE),
            Some(&serde_json::json!({"document": documents[0].0})),
        )
        .unwrap();
    settle(&mut platform, "retry saved", |_| {
        !documents[0].1.status().saving
    });
    assert!(!documents[0].1.status().dirty);
    assert_eq!(
        platform.shell().active_document().unwrap().id,
        documents[1].0
    );
    assert!(
        platform
            .command_disabled_reason(&command(COMMAND_SAVE_ALL), None)
            .is_some()
    );
    assert!(platform.execute(&command(COMMAND_SAVE_ALL), None).is_err());
}

#[test]
fn save_all_reports_busy_destinations_and_still_admits_other_documents() {
    use retrowork_editor::{COMMAND_SAVE_ALL, COMMAND_SAVE_AS, DOCUMENT_SOURCE};
    use retrowork_platform::{DocumentKind, document_session::SourceEvent};
    let directory = sources();
    let mut platform = platform();
    let mut documents = Vec::new();
    for name in ["tool.src", "main.src"] {
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            directory.path().join(name).to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
        let id = platform.shell().active_document().unwrap().id;
        settle(
            &mut platform,
            "editable source",
            |p| matches!(p.document_content(id), Some(ViewContent::Source(ref model)) if model.editing.is_some()),
        );
        let Some(ViewContent::Source(model)) = platform.document_content(id) else {
            panic!("source")
        };
        documents.push((id, model.editing.unwrap()));
        platform
            .view_event(
                &ViewTarget::Document(id),
                SourceEvent::Edited("edited".into()).into(),
            )
            .unwrap();
    }
    let destination = directory.path().join("copy.src");
    platform
        .execute(
            &command(COMMAND_SAVE_AS),
            Some(&serde_json::json!({"document": documents[0].0, "path": destination})),
        )
        .unwrap();
    let error = execute(&mut platform, COMMAND_SAVE_ALL).unwrap_err();
    assert!(error.to_string().contains("Some saves could not start"));
    assert!(
        platform
            .shell()
            .output()
            .lines()
            .iter()
            .any(|line| line.text.contains("tool.src") && line.text.contains("Preparing Save As"))
    );
    assert!(documents[1].1.status().saving);
    settle(
        &mut platform,
        "Save As and admitted Save All completed",
        |_| documents[0].1.path() == destination && !documents[1].1.status().saving,
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("main.src")).unwrap(),
        "edited"
    );
    assert_eq!(fs::read_to_string(destination).unwrap(), "edited");
    assert_eq!(
        fs::read_to_string(directory.path().join("tool.src")).unwrap(),
        "tool source\n"
    );
}

#[test]
fn reload_requires_current_consent_and_keeps_edits_after_failed_or_stale_reads() {
    use retrowork_editor::{COMMAND_RELOAD, COMMAND_SAVE, DOCUMENT_SOURCE};
    use retrowork_platform::{DocumentKind, document_session::SourceEvent};
    let directory = sources();
    let path = directory.path().join("tool.src");
    let mut platform = platform();
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    settle(
        &mut platform,
        "editable source",
        |p| matches!(p.document_content(id), Some(ViewContent::Source(ref m)) if m.editing.is_some()),
    );
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("source")
    };
    let session = model.editing.unwrap();
    let edit = |platform: &mut Platform, text: &str| {
        platform
            .view_event(
                &ViewTarget::Document(id),
                SourceEvent::Edited(text.into()).into(),
            )
            .unwrap()
    };
    edit(&mut platform, "mine");
    fs::write(&path, "external").unwrap();
    execute(&mut platform, COMMAND_RELOAD).unwrap();
    let request = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&request, false);
    assert_eq!(session.text(), "mine");
    execute(&mut platform, COMMAND_RELOAD).unwrap();
    let request = platform.shell_mut().take_confirmation().unwrap();
    edit(&mut platform, "newer");
    platform.answer_confirmation(&request, true);
    assert_eq!(session.text(), "newer");
    assert!(platform.shell().status().contains("Document changed"));
    execute(&mut platform, COMMAND_RELOAD).unwrap();
    let request = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&request, true);
    assert!(
        platform
            .command_disabled_reason(&command(COMMAND_SAVE), None)
            .is_some()
    );
    edit(&mut platform, "during read");
    settle(
        &mut platform,
        "stale read rejected",
        |p| matches!(p.document_content(id), Some(ViewContent::Source(ref m)) if m.message.contains("changed while reloading")),
    );
    assert_eq!(session.text(), "during read");
    assert!(session.status().dirty);
    execute(&mut platform, COMMAND_RELOAD).unwrap();
    let request = platform.shell_mut().take_confirmation().unwrap();
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        directory.path().join("main.src").to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let other = platform.shell().active_document().unwrap().id;
    assert_ne!(other, id);
    platform.answer_confirmation(&request, true);
    settle(&mut platform, "background reload", |_| {
        session.text() == "external"
    });
    assert!(platform.shell().status().starts_with("Reloaded"));
    assert!(!session.status().dirty);
    assert_eq!(platform.shell().active_document().unwrap().id, other);
    platform.activate_document(id);
    fs::remove_file(&path).unwrap();
    execute(&mut platform, COMMAND_RELOAD).unwrap();
    assert!(platform.shell_mut().take_confirmation().is_none());
    settle(
        &mut platform,
        "missing file error",
        |p| matches!(p.document_content(id), Some(ViewContent::Source(ref m)) if m.message.contains("Cannot reload")),
    );
    assert_eq!(session.text(), "external");
    fs::write(&path, "restored").unwrap();
    execute(&mut platform, COMMAND_RELOAD).unwrap();
    settle(&mut platform, "clean reload", |p| {
        p.document_content(id);
        session.text() == "restored"
    });
    edit(&mut platform, "saved after reload");
    execute(&mut platform, COMMAND_SAVE).unwrap();
    settle(&mut platform, "saved after reload", |_| {
        !session.status().saving
    });
    assert_eq!(session.status().error, None);
    assert_eq!(fs::read_to_string(path).unwrap(), "saved after reload");
}

#[test]
fn rust_sources_name_their_language_and_follow_save_as() {
    use retrowork_editor::COMMAND_SAVE_AS;
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    let main = directory.path().join("main.rs");
    let library = directory.path().join("lib.rs");
    fs::write(&main, "fn main() {}\n").unwrap();
    fs::write(&library, "pub fn shared() {}\n").unwrap();
    fs::set_permissions(&library, fs::Permissions::from_mode(0o444)).unwrap();
    let mut platform = platform_with_rust_rules();
    let language = |platform: &Platform, id| match platform.document_content(id) {
        Some(ViewContent::Source(model)) => model.language,
        _ => panic!("source"),
    };
    let read_only = open_source(&mut platform, &library);
    assert_eq!(language(&platform, read_only), Some("rust"));
    let id = open_source(&mut platform, &main);
    assert_eq!(language(&platform, id), Some("rust"));

    execute(&mut platform, COMMAND_SAVE_AS).unwrap();
    platform.shell_mut().take_path_request().unwrap();
    let notes = directory.path().join("notes.txt");
    platform
        .execute(
            &command(COMMAND_SAVE_AS),
            Some(&serde_json::json!({"document": id, "path": notes})),
        )
        .unwrap();
    settle(&mut platform, "saved as plain text", |p| {
        language(p, id).is_none()
    });
    assert_eq!(session_of(&platform, id).path(), notes);
}

/// Opens `path` as a source document and waits until it has loaded. When a document
/// has its file already, that one is in front then.
fn open_source(platform: &mut Platform, path: &Path) -> DocumentId {
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    settle(platform, "source loaded", |platform| {
        let active = platform.shell().active_document().unwrap().id;
        source_model(platform, active).message != "Loading source…"
    });
    platform.shell().active_document().unwrap().id
}

fn session_of(platform: &Platform, id: DocumentId) -> DocumentSession {
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("source")
    };
    model.editing.expect("editable source")
}

fn output_mentions(platform: &Platform, text: &str) -> bool {
    platform
        .shell()
        .output()
        .lines()
        .iter()
        .any(|line| line.text.contains(text))
}

#[test]
fn clean_documents_follow_modification_and_atomic_replacement() {
    let directory = sources();
    let path = directory.path().join("tool.src");
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = session_of(&platform, id);
    platform.shell_mut().set_status("Discarded file changes");
    fs::write(&path, "changed in place").unwrap();
    settle(&mut platform, "modification shown", |_| {
        session.text() == "changed in place"
    });
    assert_eq!(platform.shell().status(), "Discarded file changes");
    assert!(output_mentions(&platform, "Reloaded"));
    let temporary = directory.path().join("tool.tmp");
    fs::write(&temporary, "replaced atomically").unwrap();
    fs::rename(&temporary, &path).unwrap();
    settle(&mut platform, "replacement shown", |_| {
        session.text() == "replaced atomically"
    });
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("source")
    };
    assert_eq!(&*model.text, "replaced atomically");
    let status = session.status();
    assert!(!status.dirty && status.external.is_none());
}

#[test]
fn dependency_tabs_refresh_clean_text_and_keep_protected_drafts() {
    use retrowork_editor::COMMAND_SAVE;
    use retrowork_platform::document_session::ExternalChange;

    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let path = root.join("tool.src");
    let protect = |platform: &mut Platform| {
        platform
            .shell_mut()
            .set_dependency_workspaces([(path.clone(), vec![root.clone()])].into());
    };
    let mut platform = platform();
    protect(&mut platform);
    let id = open_source(&mut platform, &path);
    let document = platform.shell().document(id).unwrap();
    let session = document.provider.analysis_session().unwrap();
    assert!(session.is_read_only());
    fs::write(&path, "changed externally").unwrap();
    settle(&mut platform, "dependency refreshes from disk", |_| {
        session.text() == "changed externally"
    });
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("source")
    };
    assert_eq!(&*model.text, "changed externally");
    assert!(model.editing.is_none());
    assert!(session.status().external.is_none());
    assert!(execute(&mut platform, COMMAND_SAVE).is_err());

    platform
        .shell_mut()
        .set_dependency_workspaces(Default::default());
    replace_text(&mut platform, id, "unsaved draft");
    protect(&mut platform);
    fs::write(&path, "changed again externally").unwrap();
    settle(
        &mut platform,
        "the protected draft conflicts with disk",
        |_| session.status().external == Some(ExternalChange::Modified),
    );
    assert_eq!(session.text(), "unsaved draft");
    assert!(execute(&mut platform, COMMAND_SAVE).is_err());
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "changed again externally"
    );
}

#[test]
fn edited_documents_keep_their_text_and_show_a_conflict_until_resolved() {
    use retrowork_editor::{COMMAND_RELOAD, COMMAND_SAVE};
    use retrowork_platform::document_session::{ExternalChange, SourceEvent};
    let directory = sources();
    let path = directory.path().join("tool.src");
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = session_of(&platform, id);
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited("mine".into()).into(),
        )
        .unwrap();
    fs::write(&path, "theirs").unwrap();
    settle(&mut platform, "conflict shown", |_| {
        session.status().external == Some(ExternalChange::Modified)
    });
    assert_eq!(session.text(), "mine");
    assert!(session.status().dirty);
    assert!(platform.shell().status().contains("Conflict"));
    assert!(output_mentions(&platform, "file changed on disk"));
    execute(&mut platform, COMMAND_SAVE).unwrap();
    settle(&mut platform, "save refused", |_| !session.status().saving);
    assert!(session.status().error.unwrap().contains("changed on disk"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "theirs");
    execute(&mut platform, COMMAND_RELOAD).unwrap();
    let request = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&request, true);
    settle(&mut platform, "conflict resolved by reload", |p| {
        p.document_content(id);
        session.text() == "theirs"
    });
    let status = session.status();
    assert!(status.external.is_none() && !status.dirty && status.error.is_none());
}

#[test]
fn deleted_files_are_flagged_and_a_returning_file_clears_the_flag() {
    use retrowork_platform::document_session::ExternalChange;
    let directory = sources();
    let path = directory.path().join("tool.src");
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = session_of(&platform, id);
    fs::remove_file(&path).unwrap();
    settle(&mut platform, "deletion flagged", |_| {
        session.status().external == Some(ExternalChange::Removed)
    });
    assert_eq!(session.text(), "tool source\n");
    assert!(!session.status().dirty);
    // Nothing is lost, so the status bar is left to the command that did this.
    assert!(output_mentions(&platform, "was deleted on disk"));
    assert!(!platform.shell().status().contains("on disk"));
    let detail = |platform: &Platform| {
        let shell = platform.shell();
        shell.tab_names(shell.editor_groups().focused())[0]
            .detail
            .clone()
    };
    assert_eq!(detail(&platform).as_deref(), Some("deleted"));
    fs::write(&path, "tool source\n").unwrap();
    // A writer that truncates first may be seen empty before it finishes.
    settle(&mut platform, "file restored", |_| {
        session.text() == "tool source\n" && session.status().external.is_none()
    });
    assert_eq!(detail(&platform), None);
}

#[test]
fn saving_does_not_report_a_change_and_a_closed_document_keeps_its_text() {
    use retrowork_editor::COMMAND_SAVE;
    use retrowork_platform::document_session::SourceEvent;
    let directory = sources();
    let path = directory.path().join("tool.src");
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = session_of(&platform, id);
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited("saved by me".into()).into(),
        )
        .unwrap();
    execute(&mut platform, COMMAND_SAVE).unwrap();
    settle(&mut platform, "saved", |_| {
        let status = session.status();
        !status.saving && !status.dirty
    });
    let quiet = Instant::now() + Duration::from_millis(500);
    while Instant::now() < quiet {
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
    assert_eq!(session.text(), "saved by me");
    assert!(session.status().external.is_none());
    assert!(!output_mentions(&platform, "Reloaded"));
    platform.close_document(id);
    fs::write(&path, "after close").unwrap();
    platform.wait(Duration::from_millis(100));
    platform.pump();
    assert_eq!(session.text(), "saved by me");
}

#[test]
fn read_only_documents_follow_the_file_too() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = sources();
    let path = directory.path().join("tool.src");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let text = |platform: &Platform| match platform.document_content(id) {
        Some(ViewContent::Source(model)) => (model.text.to_string(), model.message),
        _ => panic!("source"),
    };
    assert_eq!(
        text(&platform),
        ("tool source\n".into(), "Read-only file".into())
    );
    let temporary = directory.path().join("tool.tmp");
    fs::write(&temporary, "newer").unwrap();
    fs::rename(&temporary, &path).unwrap();
    settle(&mut platform, "read-only text refreshed", |p| {
        text(p).0 == "newer"
    });
    fs::remove_file(&path).unwrap();
    settle(&mut platform, "read-only deletion shown", |p| {
        text(p).1.starts_with("Deleted on disk")
    });
    assert_eq!(text(&platform).0, "newer");
    fs::write(&path, "back").unwrap();
    settle(&mut platform, "read-only file back", |p| {
        text(p) == ("back".into(), "Read-only file".into())
    });
}

#[test]
fn undoing_to_the_saved_text_adopts_the_disk_copy_that_was_ignored() {
    use retrowork_platform::document_session::{ExternalChange, SourceEvent};
    let directory = sources();
    let path = directory.path().join("tool.src");
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = session_of(&platform, id);
    let edit = |platform: &mut Platform, text: &str| {
        platform
            .view_event(
                &ViewTarget::Document(id),
                SourceEvent::Edited(text.into()).into(),
            )
            .unwrap()
    };
    edit(&mut platform, "B");
    fs::write(&path, "C").unwrap();
    settle(&mut platform, "conflict shown", |_| {
        session.status().external == Some(ExternalChange::Modified)
    });
    assert_eq!(session.text(), "B");
    // Undo returns the editor to the saved text without touching the disk again.
    edit(&mut platform, "tool source\n");
    settle(&mut platform, "disk copy adopted", |_| {
        session.text() == "C"
    });
    let status = session.status();
    assert!(!status.dirty && status.external.is_none());
}

#[test]
fn a_resolved_conflict_replaces_its_warning_in_the_status_bar() {
    use retrowork_platform::document_session::{ExternalChange, SourceEvent};
    let directory = sources();
    let path = directory.path().join("tool.src");
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = session_of(&platform, id);
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited("mine".into()).into(),
        )
        .unwrap();
    fs::remove_file(&path).unwrap();
    settle(&mut platform, "deletion shown", |p| {
        session.status().external == Some(ExternalChange::Removed)
            && p.shell().status().contains("Conflict")
    });
    fs::write(&path, "tool source\n").unwrap();
    settle(&mut platform, "conflict resolved", |_| {
        session.status().external.is_none()
    });
    assert_eq!(session.text(), "mine");
    assert!(platform.shell().status().contains("matches again"));
    assert!(!platform.shell().status().contains("Conflict"));
}

#[test]
fn a_recreated_directory_is_watched_again_while_its_document_stays_open() {
    let directory = sources();
    let folder = directory.path().join("nested");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("deep.src");
    fs::write(&path, "first").unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &path);
    let session = session_of(&platform, id);
    fs::remove_dir_all(&folder).unwrap();
    settle(&mut platform, "removal flagged", |_| {
        session.status().external.is_some()
    });
    fs::create_dir(&folder).unwrap();
    fs::write(&path, "restored").unwrap();
    settle(&mut platform, "restored file shown", |_| {
        session.text() == "restored" && session.status().external.is_none()
    });
    fs::write(&path, "edited afterwards").unwrap();
    settle(&mut platform, "later edit shown", |_| {
        session.text() == "edited afterwards"
    });
}

#[test]
fn a_batch_of_changed_files_reaches_each_open_document_with_its_own_contents() {
    let directory = sources();
    let names = ["tool.src", "main.src"];
    let mut platform = platform();
    let sessions: Vec<_> = names
        .iter()
        .map(|name| {
            let id = open_source(&mut platform, &directory.path().join(name));
            (name, session_of(&platform, id))
        })
        .collect();
    for (name, _) in &sessions {
        fs::write(directory.path().join(name), format!("new {name}")).unwrap();
    }
    settle(&mut platform, "every file shown", |_| {
        sessions
            .iter()
            .all(|(name, session)| session.text() == format!("new {name}"))
    });
}

/// A platform that keeps unsaved text in recovery files in `state`.
fn recovering_platform(state: &Path) -> Platform {
    let mut platform = Platform::builder()
        .module(EditorModule)
        .recovery_directory(state)
        .build();
    platform.settle(Duration::from_secs(20));
    platform
}

/// Ends a session whose unsaved text was flushed. Its recovery file is what a
/// killed process leaves; dropping releases the file's lock for the next
/// session in this test process.
fn end_session(platform: Platform) {
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    drop(platform);
}

/// Replaces the text of the open source document `id`.
fn replace_text(platform: &mut Platform, id: DocumentId, text: &str) {
    use retrowork_platform::document_session::SourceEvent;
    let mut edited = session_of(platform, id).text();
    edited.remove(0..edited.len());
    edited.insert(0, text);
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited(edited).into(),
        )
        .unwrap();
}

/// Asks every document for its content, as views do when they draw it, and
/// returns the editing sessions that exist.
fn shown_sessions(platform: &Platform) -> Vec<DocumentSession> {
    let documents = platform.shell().documents().iter();
    documents
        .filter_map(|document| match platform.document_content(document.id) {
            Some(ViewContent::Source(model)) => model.editing,
            _ => None,
        })
        .collect()
}

/// Edits each file in a recovering session and ends it.
fn interrupted_session(state: &Path, edits: &[(&Path, &str)]) {
    let mut platform = recovering_platform(state);
    for (path, text) in edits {
        let id = open_source(&mut platform, path);
        replace_text(&mut platform, id, text);
    }
    end_session(platform);
}

#[test]
fn a_dirty_source_that_becomes_a_dependency_can_be_recovered_as_a_copy() {
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let file = root.join("main.src");
    let state = root.join("state");
    let original = fs::read_to_string(&file).unwrap();
    let protect = |platform: &mut Platform| {
        platform
            .shell_mut()
            .set_dependency_workspaces([(file.clone(), vec![root.clone()])].into());
    };
    let mut platform = recovering_platform(&state);
    let id = open_source(&mut platform, &file);
    replace_text(&mut platform, id, "my unsaved draft");
    protect(&mut platform);
    assert!(execute(&mut platform, retrowork_editor::COMMAND_SAVE).is_err());
    platform
        .services()
        .inbox()
        .try_post(Box::new(|_| {}))
        .unwrap();
    platform.pump();
    end_session(platform);

    let mut platform = recovering_platform(&state);
    protect(&mut platform);
    assert!(platform.take_recovery_offer().is_some());
    platform.answer_recovery(true);
    settle(
        &mut platform,
        "the protected source has an exportable draft",
        |p| !p.refused_drafts().is_empty(),
    );
    let [draft] = platform.refused_drafts().try_into().unwrap();
    assert_eq!(draft.resource, file.to_str().unwrap());
    platform.save_draft_copy(draft.id, file.clone());
    settle(&mut platform, "the protected source is refused", |p| {
        output_mentions(p, "Could not save the recovered changes")
    });
    assert_eq!(platform.refused_drafts(), std::slice::from_ref(&draft));
    let copy = root.join("draft-copy.src");
    platform.save_draft_copy(draft.id, copy.clone());
    settle(&mut platform, "the draft is exported", |p| {
        output_mentions(p, "Saved the recovered changes")
    });
    assert_eq!(fs::read_to_string(copy).unwrap(), "my unsaved draft");
    assert_eq!(fs::read_to_string(file).unwrap(), original);
    end_session(platform);
}

#[test]
fn a_window_that_begins_again_restores_texts_without_a_question() {
    let directory = sources();
    let state = directory.path().join("state");
    let window = || {
        let mut platform = Platform::builder()
            .module(EditorModule)
            .state_file(state.join("state.json"))
            .recovery_directory(&state)
            .build();
        platform.settle(Duration::from_secs(20));
        platform
    };
    let mut first = window();
    let id = open_source(&mut first, &directory.path().join("main.src"));
    replace_text(&mut first, id, "not\nsaved\nfirst\nsecond");
    let caret = TextPoint::new(3, 2);
    session_of(&first, id).set_cursor(caret);
    first.shell_mut().request_restart();
    assert!(first.shell().restart_requested());
    let shutdown = first.begin_shutdown().unwrap();
    shutdown.shutdown(Duration::from_secs(5)).unwrap();
    drop(first);

    let mut second = window();
    assert!(second.take_recovery_offer().is_none());
    settle(&mut second, "the text is back", |platform| {
        let sessions = shown_sessions(platform);
        (sessions.iter()).any(|it| it.text().to_string().starts_with("not\nsaved"))
    });
    // The caret is where it was in that text, whichever text came first.
    let id = second.shell().active_document().unwrap().id;
    assert_eq!(session_of(&second, id).cursor(), caret);
    let revealed = source_model(&second, id).reveal.unwrap();
    assert_eq!(revealed.point, caret);
    assert!(session_of(&second, id).status().dirty);
    // It was not asked to begin again, so the next one cannot know what the user wants.
    end_session(second);
    assert!(window().take_recovery_offer().is_some());

    // The user is asked when nothing keeps the text.
    let mut platform = platform();
    let id = open_source(&mut platform, &directory.path().join("main.src"));
    replace_text(&mut platform, id, "not saved");
    platform.shell_mut().request_restart();
    assert!(platform.shell_mut().take_confirmation().is_some());
    assert!(!platform.shell().restart_requested());
}

#[test]
fn recovered_text_reaches_documents_before_and_after_they_load() {
    let directory = sources();
    let state = directory.path().join("state");
    let main = directory.path().join("main.src");
    let tool = directory.path().join("tool.src");
    interrupted_session(
        &state,
        &[(&main, "main recovered"), (&tool, "tool recovered")],
    );
    assert_eq!(
        fs::read_to_string(&main).unwrap(),
        "first\nsecond\nthird\nfourth\n"
    );

    let mut platform = recovering_platform(&state);
    let offer = platform.take_recovery_offer().unwrap();
    assert_eq!(offer.documents.len(), 2);
    let loaded = open_source(&mut platform, &tool);
    platform.answer_recovery(true);
    settle(&mut platform, "both documents restored", |p| {
        let sessions = shown_sessions(p);
        sessions.len() == 2 && sessions.iter().all(|session| session.status().dirty)
    });
    for (path, text) in [(&main, "main recovered"), (&tool, "tool recovered")] {
        let document = platform
            .shell()
            .documents()
            .iter()
            .find(|document| document.resource == path.to_str().unwrap())
            .unwrap();
        let Some(ViewContent::Source(model)) = platform.document_content(document.id) else {
            panic!("source")
        };
        assert_eq!(&*model.text, text, "editors see the recovered text");
        let session = model.editing.unwrap();
        assert_eq!(session.text(), text);
        assert_eq!(session.path(), path.canonicalize().unwrap());
        assert!(output_mentions(
            &platform,
            &format!("Restored unsaved changes to {}", session.path().display())
        ));
    }
    platform.activate_document(loaded);
    execute(&mut platform, retrowork_editor::COMMAND_SAVE).unwrap();
    settle(&mut platform, "saved", |p| {
        !session_of(p, loaded).status().dirty
    });
    assert_eq!(fs::read_to_string(&tool).unwrap(), "tool recovered");
    assert_eq!(
        fs::read_to_string(&main).unwrap(),
        "first\nsecond\nthird\nfourth\n"
    );
}

#[test]
fn changed_unwritable_or_missing_files_never_lose_recovered_text() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = sources();
    let state = directory.path().join("state");
    let main = directory.path().join("main.src");
    let tool = directory.path().join("tool.src");
    let gone = directory.path().join("gone.src");
    fs::write(&gone, "soon gone").unwrap();
    interrupted_session(
        &state,
        &[
            (&main, "main recovered"),
            (&tool, "tool recovered"),
            (&gone, "orphan"),
        ],
    );
    fs::write(&main, "changed meanwhile").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o444)).unwrap();
    fs::remove_file(&gone).unwrap();

    let mut platform = recovering_platform(&state);
    platform.answer_recovery(true);
    settle(&mut platform, "every restore reported", |p| {
        shown_sessions(p);
        p.shell()
            .output()
            .lines()
            .iter()
            .filter(|line| line.text.contains("unsaved changes"))
            .count()
            == 3
    });
    let stale = platform.shell().documents()[0].id;
    let session = session_of(&platform, stale);
    assert_eq!(session.text(), "main recovered");
    assert_eq!(
        session.status().external,
        Some(retrowork_platform::document_session::ExternalChange::Modified)
    );
    assert!(output_mentions(
        &platform,
        "changed on disk after they were made"
    ));
    assert!(output_mentions(
        &platform,
        "is read-only. They are kept for the next start."
    ));
    assert!(output_mentions(&platform, "Cannot open"));
    platform.activate_document(stale);
    let error = execute(&mut platform, retrowork_editor::COMMAND_SAVE).unwrap_err();
    assert!(error.to_string().contains("Save As or Reload"), "{error}");
    assert_eq!(fs::read_to_string(&main).unwrap(), "changed meanwhile");

    end_session(platform);
    let mut platform = recovering_platform(&state);
    let offer = platform.take_recovery_offer().unwrap();
    let kept: Vec<_> = offer
        .documents
        .iter()
        .map(|resource| Path::new(resource).file_name().unwrap().to_owned())
        .collect();
    assert_eq!(kept, ["tool.src", "gone.src", "main.src"]);
}

#[test]
fn text_a_source_with_newer_edits_rejects_stays_recoverable() {
    let directory = sources();
    let state = directory.path().join("state");
    let tool = directory.path().join("tool.src");
    interrupted_session(&state, &[(&tool, "older recovered text")]);

    let mut platform = recovering_platform(&state);
    assert!(platform.take_recovery_offer().is_some());
    let id = open_source(&mut platform, &tool);
    replace_text(&mut platform, id, "newer edits");
    platform.answer_recovery(true);
    settle(&mut platform, "the rejection reported", |p| {
        output_mentions(
            p,
            "already has unsaved edits. They are kept for the next start.",
        )
    });
    assert_eq!(session_of(&platform, id).text(), "newer edits");
    end_session(platform);

    let mut platform = recovering_platform(&state);
    assert_eq!(platform.take_recovery_offer().unwrap().documents.len(), 2);
    let stored = recovered_texts(&state);
    assert_eq!(stored, ["older recovered text", "newer edits"]);
    assert_eq!(fs::read_to_string(&tool).unwrap(), "tool source\n");
}

/// The texts in every recovery file in `state`, in file name order.
fn recovered_texts(state: &Path) -> Vec<String> {
    let mut files: Vec<_> = fs::read_dir(state)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            name.starts_with("recovery") && name.ends_with(".json")
        })
        .collect();
    files.sort();
    files
        .iter()
        .flat_map(|path| {
            let file: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            file["documents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|document| document["text"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn every_alias_of_a_file_opens_the_one_editing_session() {
    use retrowork_platform::document_session::SourceEvent;
    use std::os::unix::fs::symlink;
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    symlink(&root, root.join("link")).unwrap();
    symlink(root.join("tool.src"), root.join("tool-link.src")).unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &root.join("tool.src"));
    let session = session_of(&platform, id);
    platform
        .view_event(
            &ViewTarget::Document(id),
            SourceEvent::Edited("edited".into()).into(),
        )
        .unwrap();
    let other = open_source(&mut platform, &root.join("main.src"));
    for alias in [
        root.join("sub/../tool.src"),
        root.join("./tool.src"),
        root.join("link/tool.src"),
        root.join("tool-link.src"),
    ] {
        assert_eq!(open_source(&mut platform, &alias), id);
    }
    assert_eq!(platform.shell().documents().len(), 2);
    assert_ne!(other, id);
    assert_eq!(session_of(&platform, id), session);
    assert!(session.status().dirty);
    assert_eq!(
        platform.shell().document(id).unwrap().resource,
        root.join("tool.src").to_str().unwrap()
    );
    assert_eq!(
        platform.persisted_state().tabs.documents[0].resource,
        root.join("tool.src").to_str().unwrap()
    );
}

#[cfg(unix)]
#[test]
fn save_as_keeps_identity_by_destination_and_closed_documents_stay_closed() {
    use retrowork_editor::COMMAND_SAVE_AS;
    use std::os::unix::fs::symlink;
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    symlink(&root, root.join("link")).unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &root.join("tool.src"));
    let unrelated = open_source(&mut platform, &root.join("main.src"));
    let copy = root.join("link/copy.src");
    platform
        .execute(
            &command(COMMAND_SAVE_AS),
            Some(&serde_json::json!({"document": id, "path": copy})),
        )
        .unwrap();
    settle(&mut platform, "Save As", |p| {
        p.shell().document(id).unwrap().resource == root.join("copy.src").to_str().unwrap()
    });
    assert_eq!(
        open_source(&mut platform, &root.join("sub/../copy.src")),
        id
    );
    assert_eq!(
        platform.shell().document(unrelated).unwrap().resource,
        root.join("main.src").to_str().unwrap()
    );
    // The old path is no longer the saved document; it opens a new one.
    let reopened = open_source(&mut platform, &root.join("link/tool.src"));
    assert_ne!(reopened, id);
    assert_ne!(reopened, unrelated);
    platform.close_document(reopened);
    assert!(platform.shell().document(reopened).is_none());
    let again = open_source(&mut platform, &root.join("tool.src"));
    assert_ne!(again, reopened);
    assert_eq!(platform.shell().documents().len(), 3);
}

#[test]
fn an_alias_opened_at_a_place_shows_it_in_the_document_that_has_the_file() {
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let main = root.join("main.src");
    std::os::unix::fs::symlink(&main, root.join("link.src")).unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &main);
    open_source(&mut platform, &root.join("tool.src"));

    let place = TextPoint::new(3, 2);
    retrowork_editor::open_source(platform.shell_mut(), &root.join("link.src"), place);
    platform.flush_requests().unwrap();
    let opened = platform.shell().active_document().unwrap();
    assert_eq!(
        opened.title, "link.src",
        "the tab is there before its file is"
    );
    assert_ne!(opened.id, id);
    platform.settle(Duration::from_secs(20));
    platform.flush_requests().unwrap();
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(platform.shell().documents().len(), 2);
    assert_eq!(session_of(&platform, id).cursor(), place);
    let shown = source_model(&platform, id).reveal;
    assert_eq!(shown.map(|reveal| reveal.point), Some(place));
}

#[cfg(target_os = "linux")]
#[test]
fn a_link_to_a_file_with_an_unrepresentable_path_says_why_it_cannot_be_shown() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, os::unix::fs::symlink};
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let target = root.join(OsStr::from_bytes(b"odd-\xff.src"));
    fs::write(&target, "odd").unwrap();
    let mut platform = platform();
    for name in ["first.src", "second.src"] {
        symlink(&target, root.join(name)).unwrap();
        let id = open_source(&mut platform, &root.join(name));
        assert_eq!(platform.shell().document(id).unwrap().title, name);
        let model = source_model(&platform, id);
        assert!(
            model.message.contains("not valid UTF-8"),
            "{}",
            model.message
        );
        assert!(model.editing.is_none());
    }
    assert_eq!(platform.shell().documents().len(), 2);
}

#[cfg(unix)]
#[test]
fn a_draft_is_never_applied_to_the_file_its_path_now_points_to() {
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let state = root.join("state");
    let (draft, target) = (root.join("a.src"), root.join("b.src"));
    fs::write(&draft, "same\n").unwrap();
    fs::write(&target, "same\n").unwrap();
    interrupted_session(&state, &[(&draft, "edits to a")]);
    fs::remove_file(&draft).unwrap();
    std::os::unix::fs::symlink(&target, &draft).unwrap();

    let mut platform = recovering_platform(&state);
    assert!(platform.take_recovery_offer().is_some());
    platform.answer_recovery(true);
    settle(&mut platform, "the refusal reported", |p| {
        output_mentions(p, "it now resolves to")
    });
    let id = platform.shell().active_document().unwrap().id;
    let model = source_model(&platform, id);
    assert!(
        model.message.contains("it now resolves to"),
        "{}",
        model.message
    );
    assert!(model.editing.is_none());
    // The user can still ask for the file that is there now.
    let try_again = ViewEvent::InputAction {
        action: model.actions[0].id.into(),
        text: String::new(),
    };
    (platform.view_event(&ViewTarget::Document(id), try_again)).unwrap();
    settle(&mut platform, "the file loaded", |p| {
        !shown_sessions(p).is_empty()
    });
    assert_eq!(
        platform.shell().document(id).unwrap().resource,
        target.to_str().unwrap()
    );
    let session = session_of(&platform, id);
    assert!(!session.status().dirty);
    assert_eq!(session.text(), "same\n");
    // An occupied destination keeps the draft for another try.
    let occupied = root.join("occupied.src");
    fs::write(&occupied, "mine").unwrap();
    let [refused] = platform.refused_drafts().try_into().unwrap();
    assert_eq!(refused.resource, draft.to_str().unwrap());
    assert!(refused.reason.contains(target.to_str().unwrap()));
    platform.save_draft_copy(refused.id, occupied.clone());
    settle(&mut platform, "the occupied destination refused", |p| {
        output_mentions(p, "Could not save the recovered changes")
    });
    assert_eq!(fs::read_to_string(&occupied).unwrap(), "mine");
    assert_eq!(platform.refused_drafts(), std::slice::from_ref(&refused));
    end_session(platform);

    // The draft survives the restart; a fresh destination receives it exactly.
    let mut platform = recovering_platform(&state);
    assert_eq!(recovered_texts(&state), ["edits to a"]);
    platform.answer_recovery(true);
    settle(&mut platform, "the draft is refused again", |p| {
        !p.refused_drafts().is_empty()
    });
    let [refused] = platform.refused_drafts().try_into().unwrap();
    let copy = root.join("copy.src");
    platform.save_draft_copy(refused.id, copy.clone());
    settle(&mut platform, "the copy saved", |p| {
        output_mentions(p, "Saved the recovered changes")
    });
    assert!(platform.refused_drafts().is_empty());
    assert_eq!(fs::read_to_string(&copy).unwrap(), "edits to a");
    assert_eq!(fs::read_to_string(&target).unwrap(), "same\n");
    assert_eq!(fs::read_to_string(&occupied).unwrap(), "mine");
    end_session(platform);

    let mut platform = recovering_platform(&state);
    assert!(platform.take_recovery_offer().is_none());
    assert!(recovered_texts(&state).is_empty());
}

#[test]
fn a_deleted_draft_survives_restart_without_opening_the_recreated_file() {
    use retrowork_platform::workspace_edit::{Captured, How, Target, WorkspaceEdit};

    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let state = root.join("state");
    let former = root.join("main.src");
    let copy = root.join("draft-copy.src");
    let mut platform = recovering_platform(&state);
    let id = open_source(&mut platform, &former);
    replace_text(&mut platform, id, "unsaved draft");
    let here = retrowork_platform::here();
    let captured = Captured::read(here.files(), former.clone(), 1024);
    let removal = (Target::new(platform.shell(), captured).unwrap())
        .remove(None, "Delete".into())
        .unwrap();
    let edit = WorkspaceEdit::new(vec![removal]).unwrap();
    let finished = platform.carry_out(edit, How::default(), Duration::from_secs(20));
    assert_eq!(finished.result, Ok(1));
    platform.flush_requests().unwrap();
    end_session(platform);
    fs::write(&former, "recreated file").unwrap();

    let mut platform = recovering_platform(&state);
    assert!(platform.take_recovery_offer().is_some());
    platform.answer_recovery(true);
    assert!(platform.shell().documents().is_empty());
    let [draft] = platform.refused_drafts().try_into().unwrap();
    assert!(draft.resource.ends_with(former.to_str().unwrap()));
    platform.save_draft_copy(draft.id, former.clone());
    settle(&mut platform, "the recreated file is protected", |p| {
        output_mentions(p, "Could not save the recovered changes")
    });
    assert_eq!(platform.refused_drafts(), std::slice::from_ref(&draft));
    platform.save_draft_copy(draft.id, copy.clone());
    settle(&mut platform, "the detached draft copy is saved", |p| {
        output_mentions(p, "Saved the recovered changes")
    });
    assert!(platform.refused_drafts().is_empty());
    assert_eq!(fs::read_to_string(copy).unwrap(), "unsaved draft");
    assert_eq!(fs::read_to_string(former).unwrap(), "recreated file");
    end_session(platform);
}

#[cfg(unix)]
#[test]
fn a_path_replaced_by_a_symlink_keeps_its_open_document_apart_from_the_new_target() {
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let (replaced, target) = (root.join("tool.src"), root.join("main.src"));
    let mut platform = platform();
    let first = open_source(&mut platform, &replaced);
    fs::remove_file(&replaced).unwrap();
    std::os::unix::fs::symlink(&target, &replaced).unwrap();

    let second = open_source(&mut platform, &target);
    assert_ne!(second, first);
    assert_eq!(
        platform.shell().document(second).unwrap().resource,
        target.to_str().unwrap()
    );
    // The document that has the path stays there and tells that its file is gone.
    assert_eq!(open_source(&mut platform, &replaced), first);
    assert_eq!(
        platform.shell().document(first).unwrap().resource,
        replaced.to_str().unwrap()
    );
    let session = session_of(&platform, first);
    settle(&mut platform, "the replacement is told", |_| {
        session.status().external.is_some()
    });
    assert_eq!(session.text(), "tool source\n");
    assert_eq!(platform.shell().documents().len(), 2);

    platform.close_document(first);
    assert_eq!(open_source(&mut platform, &replaced), second);
    assert_eq!(platform.shell().documents().len(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn a_draft_whose_path_now_points_to_an_unrepresentable_file_is_still_saved_to_a_new_file() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let state = root.join("state");
    let draft = root.join("a.src");
    let target = root.join(OsStr::from_bytes(b"odd-\xff.src"));
    fs::write(&draft, "same\n").unwrap();
    fs::write(&target, "same\n").unwrap();
    interrupted_session(&state, &[(&draft, "edits to a")]);
    fs::remove_file(&draft).unwrap();
    std::os::unix::fs::symlink(&target, &draft).unwrap();

    let mut platform = recovering_platform(&state);
    assert!(platform.take_recovery_offer().is_some());
    platform.answer_recovery(true);
    settle(&mut platform, "the draft is refused", |p| {
        !p.refused_drafts().is_empty()
    });
    assert!(shown_sessions(&platform).is_empty());
    let [refused] = platform.refused_drafts().try_into().unwrap();
    assert_eq!(refused.resource, draft.to_str().unwrap());
    assert!(refused.reason.contains("not valid UTF-8"), "{refused:?}");

    let occupied = root.join("occupied.src");
    fs::write(&occupied, "mine").unwrap();
    platform.save_draft_copy(refused.id, occupied.clone());
    settle(&mut platform, "the occupied destination refused", |p| {
        output_mentions(p, "Could not save the recovered changes")
    });
    assert_eq!(platform.refused_drafts().len(), 1);
    let copy = root.join("copy.src");
    platform.save_draft_copy(refused.id, copy.clone());
    settle(&mut platform, "the copy saved", |p| {
        output_mentions(p, "Saved the recovered changes")
    });
    assert_eq!(fs::read_to_string(&copy).unwrap(), "edits to a");
    assert_eq!(fs::read_to_string(&occupied).unwrap(), "mine");
    assert_eq!(fs::read_to_string(&target).unwrap(), "same\n");
    assert!(platform.refused_drafts().is_empty());
    end_session(platform);

    let mut platform = recovering_platform(&state);
    assert!(platform.take_recovery_offer().is_none());
    assert!(recovered_texts(&state).is_empty());
}

/// An editor-only application that restores tabs from `state/state.json` and
/// keeps unsaved text in `state`, as the desktop application does.
fn restoring_platform(state: &Path) -> Platform {
    Platform::builder()
        .module(EditorModule)
        .state_file(state.join("state.json"))
        .recovery_directory(state)
        .build()
}

#[test]
fn tabs_drafts_and_commands_saved_by_the_earlier_projects_editor_still_work() {
    // The values an earlier build, which edited files inside Projects, stored
    // and named; spelled out so a change to the constants cannot hide here.
    const KIND: &str = "projects.source";
    const COMMANDS: [&str; 4] = [
        "projects.save",
        "projects.save-as",
        "projects.save-all",
        "projects.reload",
    ];
    let directory = sources();
    let state = directory.path().join("state");
    let tool = directory.path().join("tool.src").canonicalize().unwrap();

    let mut platform = restoring_platform(&state);
    platform
        .shell_mut()
        .open_document(DocumentKind::literal(KIND), tool.to_str().unwrap());
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    settle(
        &mut platform,
        "editable source",
        |p| matches!(p.document_content(id), Some(ViewContent::Source(ref m)) if m.editing.is_some()),
    );
    replace_text(&mut platform, id, "unsaved before the upgrade");
    end_session(platform);
    let saved = fs::read_to_string(state.join("state.json")).unwrap();
    assert!(saved.contains(&format!("\"kind\": \"{KIND}\"")), "{saved}");
    assert_eq!(recovered_texts(&state), ["unsaved before the upgrade"]);

    let mut platform = restoring_platform(&state);
    let tabs = |platform: &Platform| {
        platform
            .shell()
            .documents()
            .iter()
            .filter(|document| document.resource == tool.to_str().unwrap())
            .count()
    };
    assert_eq!(tabs(&platform), 1, "the saved tab reopens");
    platform.settle(Duration::from_secs(20));
    assert_eq!(platform.take_recovery_offer().unwrap().documents.len(), 1);
    platform.answer_recovery(true);
    let id = platform.shell().active_document().unwrap().id;
    settle(&mut platform, "draft restored", |p| {
        p.document_content(id);
        shown_sessions(p)
            .iter()
            .any(|session| session.text() == "unsaved before the upgrade")
    });
    assert_eq!(
        tabs(&platform),
        1,
        "restoring the draft opens no second tab"
    );
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("source")
    };
    assert_eq!(&*model.text, "unsaved before the upgrade");

    for command in COMMANDS {
        let reason = platform.command_disabled_reason(&CommandId::literal(command), None);
        assert!(
            reason
                .as_ref()
                .is_none_or(|reason| !reason.contains("unknown")),
            "{command}: {reason:?}"
        );
    }
    execute(&mut platform, COMMANDS[0]).unwrap();
    settle(&mut platform, "saved", |p| {
        !session_of(p, id).status().dirty
    });
    assert_eq!(
        fs::read_to_string(&tool).unwrap(),
        "unsaved before the upgrade"
    );
}

#[test]
fn cursors_come_back_and_files_that_cannot_be_read_are_skipped() {
    use retrowork_platform::TextPoint;
    use std::os::unix::fs::PermissionsExt as _;
    let directory = sources();
    let state = directory.path().join("state");
    let main = directory.path().join("main.src").canonicalize().unwrap();
    let tool = directory.path().join("tool.src").canonicalize().unwrap();
    let gone = directory.path().join("gone.src");
    let secret = directory.path().join("secret.src");
    fs::write(&gone, "soon deleted\n").unwrap();
    fs::write(&secret, "soon unreadable\n").unwrap();
    let id_of = |platform: &Platform, path: &Path| {
        platform
            .shell()
            .documents()
            .iter()
            .find(|document| document.resource == path.to_str().unwrap())
            .map(|document| document.id)
    };

    let mut platform = restoring_platform(&state);
    let main_id = open_source(&mut platform, &main);
    for path in [&tool, &gone, &secret] {
        open_source(&mut platform, path);
    }
    let tool_id = id_of(&platform, &tool).unwrap();
    platform.activate_document(main_id);
    // The editor reports cursor moves straight to the session, without a
    // platform turn; the snapshot taken at shutdown still has them.
    session_of(&platform, main_id).set_cursor(TextPoint::new(3, 2));
    session_of(&platform, tool_id).set_cursor(TextPoint::new(1, 5));
    drop(platform);
    fs::remove_file(&gone).unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    let readable_anyway = fs::File::open(&secret).is_ok();

    let mut platform = restoring_platform(&state);
    let mut expected = vec![main.clone(), tool.clone()];
    if readable_anyway {
        expected.push(secret.canonicalize().unwrap());
    }
    settle(
        &mut platform,
        "the tabs of the other files are closed",
        |p| p.shell().documents().len() == expected.len(),
    );
    let resources: Vec<_> = (platform.shell().documents().iter())
        .map(|document| Path::new(&document.resource).to_owned())
        .collect();
    assert_eq!(resources, expected, "the readable files reopen in order");
    assert_eq!(
        platform.shell().active_document().unwrap().id,
        id_of(&platform, &main).unwrap()
    );
    assert!(output_mentions(
        &platform,
        &format!(
            "Could not reopen projects.source `{0}`: Cannot open {0}: No such file",
            directory
                .path()
                .canonicalize()
                .unwrap()
                .join("gone.src")
                .display()
        )
    ));
    if !readable_anyway {
        assert!(output_mentions(&platform, "secret.src: Permission denied"));
    }
    let main_id = id_of(&platform, &main).unwrap();
    let tool_id = id_of(&platform, &tool).unwrap();
    let Some(ViewContent::Source(model)) = platform.document_content(main_id) else {
        panic!("source")
    };
    assert_eq!(
        model.reveal.map(|reveal| reveal.point),
        Some(TextPoint::new(3, 2))
    );
    settle(&mut platform, "both sources loaded", |p| {
        shown_sessions(p).len() >= 2
    });
    assert_eq!(
        session_of(&platform, main_id).cursor(),
        TextPoint::new(3, 2)
    );
    assert_eq!(
        session_of(&platform, tool_id).cursor(),
        TextPoint::new(1, 5)
    );
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    drop(platform);
    let saved = fs::read_to_string(state.join("state.json")).unwrap();
    assert!(
        saved.contains("\"line\": 3") && saved.contains("\"column\": 5"),
        "an unchanged cursor is saved again: {saved}"
    );
}

/// The resources of the open documents, in tab order.
fn tab_resources(platform: &Platform) -> Vec<String> {
    let documents = platform.shell().documents().iter();
    documents
        .map(|document| document.resource.clone())
        .collect()
}

/// The resources of the documents in the saved state file, in order.
fn saved_resources(state: &Path) -> Vec<String> {
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(state.join("state.json")).unwrap()).unwrap();
    (saved["documents"].as_array().unwrap().iter())
        .map(|document| document["resource"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_session_with_many_files_comes_back_whole() {
    use retrowork_platform::TextPoint;
    let directory = sources();
    let state = directory.path().join("state");
    // The first file takes longer to read than the others.
    let large = directory.path().join("large.src");
    fs::write(
        &large,
        "x".repeat(retrowork_editor::MAX_SOURCE_BYTES as usize - 1),
    )
    .unwrap();
    let mut paths = vec![large.canonicalize().unwrap()];
    for n in 0..40 {
        let path = directory.path().join(format!("file-{n:02}.src"));
        fs::write(&path, format!("line one\nline two of {n}\n")).unwrap();
        paths.push(path.canonicalize().unwrap());
    }
    let mut platform = restoring_platform(&state);
    for path in &paths {
        open_source(&mut platform, path);
    }
    let last = platform.shell().documents()[paths.len() - 1].id;
    session_of(&platform, last).set_cursor(TextPoint::new(2, 4));
    let active = platform.shell().documents()[30].id;
    platform.activate_document(active);
    drop(platform);
    let expected: Vec<String> = (paths.iter())
        .map(|path| path.to_str().unwrap().to_owned())
        .collect();
    assert_eq!(saved_resources(&state), expected);

    let mut platform = restoring_platform(&state);
    assert_eq!(
        tab_resources(&platform),
        expected,
        "every tab is back in order"
    );
    assert_eq!(
        platform.shell().active_document().unwrap().resource,
        expected[30]
    );
    assert_eq!(platform.shell().status(), "Restored 41 documents");
    assert!(
        !output_mentions(&platform, "Could not reopen"),
        "nothing is skipped"
    );
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    assert_eq!(
        saved_resources(&state),
        expected,
        "a state saved while the files load keeps every document"
    );
    settle(&mut platform, "every source loaded", |p| {
        shown_sessions(p).len() == expected.len()
    });
    let last = platform.shell().documents()[expected.len() - 1].id;
    assert_eq!(session_of(&platform, last).cursor(), TextPoint::new(2, 4));
    assert_eq!(tab_resources(&platform), expected);
}

#[test]
fn a_file_that_comes_late_holds_nothing_up() {
    let directory = sources();
    let state = directory.path().join("state");
    let main = directory.path().join("main.src").canonicalize().unwrap();
    let tool = directory.path().join("tool.src").canonicalize().unwrap();
    let files = Guarded::disk();
    let platform = || {
        let builder = Platform::builder().files(Arc::new(files.clone()));
        builder
            .module(EditorModule)
            .state_file(state.join("state.json"))
            .build()
    };
    let hold = || {
        let main = main.clone();
        files.pause(move |_, path| path == main)
    };
    let loads = |platform: &Platform, id| source_model(platform, id).message == "Loading source…";

    // Its tab is there at once, and another file is opened and saved meanwhile.
    let held = hold();
    let mut first = platform();
    (first.shell_mut()).open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        main.to_str().unwrap(),
    );
    first.flush_requests().unwrap();
    let late = first.shell().active_document().unwrap().id;
    let other = open_source(&mut first, &tool);
    replace_text(&mut first, other, "typed meanwhile\n");
    execute(&mut first, retrowork_editor::COMMAND_SAVE).unwrap();
    settle(&mut first, "the other file is saved", |_| {
        fs::read_to_string(&tool).unwrap() == "typed meanwhile\n"
    });
    held.wait(Duration::from_secs(20));
    assert!(loads(&first, late));
    drop(held);
    settle(&mut first, "the late file is there", |platform| {
        source_model(platform, late).editing.is_some()
    });
    end_session(first);

    // A session comes back with all its tabs while one file is awaited.
    let held = hold();
    let mut second = platform();
    let expected = [&main, &tool].map(|path| path.to_str().unwrap());
    assert_eq!(tab_resources(&second), expected);
    let [late, other] = [0, 1].map(|index| second.shell().documents()[index].id);
    settle(&mut second, "the other file is there", |platform| {
        source_model(platform, other).editing.is_some()
    });
    held.wait(Duration::from_secs(20));
    assert!(loads(&second, late));
    drop(held);
    settle(&mut second, "the late file is there, too", |platform| {
        source_model(platform, late).editing.is_some()
    });
}

#[test]
fn a_restored_source_that_fails_to_load_is_closed_and_named() {
    let directory = sources();
    let state = directory.path().join("state");
    let main = directory.path().join("main.src").canonicalize().unwrap();
    let tool = directory.path().join("tool.src").canonicalize().unwrap();
    let large = directory.path().join("large.src");
    fs::write(&large, "fits\n").unwrap();
    let large = large.canonicalize().unwrap();
    let mut platform = restoring_platform(&state);
    for path in [&main, &tool, &large] {
        open_source(&mut platform, path);
    }
    let tool_id = platform.shell().documents()[1].id;
    platform.activate_document(tool_id);
    drop(platform);
    fs::write(&tool, [0xff, 0, b'\n']).unwrap();
    let size = (64 << 20) + 1;
    fs::File::create(&large).unwrap().set_len(size).unwrap();

    let mut platform = restoring_platform(&state);
    settle(&mut platform, "the failed sources are closed", |p| {
        p.shell().documents().len() == 1
    });
    assert_eq!(tab_resources(&platform), [main.to_str().unwrap()]);
    assert_eq!(
        platform.shell().active_document().unwrap().resource,
        main.to_str().unwrap(),
        "a neighbour of the closed active tab is active"
    );
    for (path, reason) in [(&tool, "not text"), (&large, "larger than 64 MiB")] {
        let prefix = format!("Could not reopen projects.source `{}`: ", path.display());
        assert!(
            (platform.shell().output().lines().iter())
                .any(|line| line.text.starts_with(&prefix) && line.text.contains(reason)),
            "{path:?} {reason}"
        );
        assert!(platform.shell().trace().since(0).iter().any(|event| {
            event.kind == "state.document_skipped" && event.detail == path.to_str().unwrap()
        }));
    }
    assert_eq!(
        platform.shell().status(),
        "Restored 1 document; 2 could not be reopened (see Output)"
    );
    drop(platform);
    assert_eq!(saved_resources(&state), [main.to_str().unwrap()]);

    // A file opened by hand keeps its tab, shows why it cannot load, and offers
    // another program or, if it is gone, another try.
    let mut platform = restoring_platform(&state);
    let id = open_source(&mut platform, &tool);
    let mut press_button = |message: &str| {
        let model = source_model(&platform, id);
        assert!(model.message.contains(message), "{}", model.message);
        let pressed = ViewEvent::InputAction {
            action: model.actions[0].id.into(),
            text: String::new(),
        };
        let target = ViewTarget::Document(id);
        platform.view_event(&target, pressed).unwrap();
        platform.shell_mut().take_desktop_request()
    };
    let opened = press_button("not text");
    assert_eq!(opened, Some(DesktopRequest::Open(tool.clone())));
    assert_eq!(platform.shell().documents().len(), 2);

    fs::remove_file(&tool).unwrap();
    execute(&mut platform, retrowork_editor::COMMAND_RELOAD).unwrap();
    settle(&mut platform, "the file is missing", |p| {
        source_model(p, id).message.contains("No such file")
    });
    fs::write(&tool, "again").unwrap();
    let target = ViewTarget::Document(id);
    let pressed = ViewEvent::InputAction {
        action: source_model(&platform, id).actions[0].id.into(),
        text: String::new(),
    };
    platform.view_event(&target, pressed).unwrap();
    settle(&mut platform, "the file is there again", |p| {
        source_model(p, id).editing.is_some()
    });
    assert!(source_model(&platform, id).actions.is_empty());

    // Whoever opens such a file once more means what is there now.
    let id = open_source(&mut platform, &large);
    let refusal = source_model(&platform, id).message;
    assert!(refusal.contains("larger than 64 MiB"), "{refusal}");
    fs::write(&large, "less").unwrap();
    assert_eq!(open_source(&mut platform, &large), id);
    assert_eq!(session_of(&platform, id).text(), "less");
}

#[test]
fn a_missing_file_is_shown_as_soon_as_it_is_there() {
    let directory = sources();
    let root = directory.path().canonicalize().unwrap();
    let file = root.join("later/new.src");
    let mut platform = platform();
    let id = open_source(&mut platform, &file);
    let refusal = source_model(&platform, id).message;
    assert!(refusal.contains("No such file"), "{refusal}");
    let place = TextPoint::new(2, 1);
    (platform.view_event(&ViewTarget::Document(id), ViewEvent::Reveal(place))).unwrap();

    fs::create_dir(root.join("later")).unwrap();
    fs::write(&file, "one\ntwo\n").unwrap();
    settle(&mut platform, "the file is shown", |p| {
        source_model(p, id).editing.is_some()
    });
    let session = session_of(&platform, id);
    assert_eq!(session.text(), "one\ntwo\n");
    assert_eq!(session.cursor(), place);
    assert!(!output_mentions(&platform, "Cannot watch"));

    // From now on it is followed as any other.
    fs::write(&file, "three\n").unwrap();
    settle(&mut platform, "the new text is shown", |_| {
        session.text() == "three\n"
    });
}

/// A file that is not UTF-8 or too large to edit is shown, and read again only when
/// the user asks for it.
#[test]
fn a_file_that_cannot_be_edited_is_shown() {
    let directory = sources();
    let file = directory.path().join("notes.rs");
    fs::write(&file, b"caf\xe9\n").unwrap();
    let mut platform = platform_with_rust_rules();
    let id = open_source(&mut platform, &file);
    let model = source_model(&platform, id);
    assert_eq!((&*model.text, model.language), ("café\n", Some("rust")));
    assert!(model.editing.is_none() && model.actions.is_empty());
    assert!(model.message.contains("windows-1252"), "{}", model.message);

    let large = "x".repeat(retrowork_editor::MAX_SOURCE_BYTES as usize + 1);
    for (text, message) in [(&*large, "larger than 4 MiB"), ("fine", "")] {
        fs::write(&file, text).unwrap();
        execute(&mut platform, retrowork_editor::COMMAND_RELOAD).unwrap();
        settle(&mut platform, "the file is read again", |platform| {
            &*source_model(platform, id).text == text
        });
        let model = source_model(&platform, id);
        assert_eq!(model.editing.is_some(), text == "fine");
        assert_eq!(model.language.is_some(), text == "fine");
        assert!(model.message.contains(message), "{}", model.message);
    }
}

#[test]
fn opened_sources_have_their_session_before_they_are_drawn() {
    let directory = sources();
    let mut platform = platform();
    for name in ["main.src", "tool.src"] {
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            directory.path().join(name).to_str().unwrap(),
        );
    }
    platform.flush_requests().unwrap();
    // Only the platform's own turns run here; no document is drawn.
    settle(&mut platform, "both sessions exist", |platform| {
        platform
            .shell()
            .documents()
            .iter()
            .all(|document| document.provider.session().is_some())
    });
    let texts: Vec<String> = platform
        .shell()
        .documents()
        .iter()
        .map(|document| document.provider.session().unwrap().text().to_string())
        .collect();
    assert_eq!(texts, ["first\nsecond\nthird\nfourth\n", "tool source\n"]);
}

/// The style a source document asks the front end for.
fn style_of(platform: &Platform, id: DocumentId) -> retrowork_platform::SourceStyle {
    match platform.document_content(id) {
        Some(ViewContent::Source(model)) => model.style,
        _ => panic!("source"),
    }
}

fn indentation(width: usize, tabs: bool, origin: IndentationOrigin) -> Indentation {
    Indentation {
        width,
        tabs,
        origin,
    }
}

#[test]
fn font_and_indentation_follow_settings_and_indentation_files_as_they_change() {
    use retrowork_editor::COMMAND_SAVE;
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    let project = directory.path().join("project");
    fs::create_dir(&project).unwrap();
    let (main, notes) = (project.join("main.rs"), project.join("notes.txt"));
    fs::write(&main, "fn main() {}\n").unwrap();
    fs::write(&notes, "notes\n").unwrap();
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(RustEditorRules)
        .user_settings(&settings)
        .build();

    // Defaults: four spaces and the theme's monospace font.
    let main_id = open_source(&mut platform, &main);
    let style = style_of(&platform, main_id);
    assert_eq!(style, retrowork_platform::SourceStyle::default());

    // A saved settings file applies to the open document at once.
    fs::write(
        &settings,
        "[editor]\nfont-family = \"Fira Code\"\nfont-size = 16\ntab-width = 2\ninsert-spaces = false\n",
    )
    .unwrap();
    settle(&mut platform, "the settings apply", |p| {
        style_of(p, main_id).font_size == 16
    });
    let style = style_of(&platform, main_id);
    assert_eq!(style.font_family, "Fira Code");
    assert_eq!(
        style.indentation,
        indentation(2, true, IndentationOrigin::Settings)
    );

    // An out-of-range value rejects the file and the last valid values stay.
    fs::write(&settings, "[editor]\nfont-size = 3\ntab-width = 40\n").unwrap();
    settle(&mut platform, "the values are refused", |p| {
        p.settings().problems().len() == 2
    });
    let reasons: Vec<_> = platform
        .settings()
        .problems()
        .into_iter()
        .map(|problem| problem.reason)
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains("between 6 and 72")),
        "{reasons:?}"
    );
    assert!(
        reasons.iter().any(|r| r.contains("between 1 and 16")),
        "{reasons:?}"
    );
    assert_eq!(style_of(&platform, main_id).font_size, 16);

    // The formatter decides for Rust files, .editorconfig for all files, and
    // each part left open comes from the next source.
    fs::write(&settings, "[editor]\ntab-width = 3\n").unwrap();
    fs::write(project.join("format.conf"), "spaces").unwrap();
    fs::write(
        project.join(".editorconfig"),
        "root = true\n[*]\nindent_size = 8\n",
    )
    .unwrap();
    // Documents opened before the new settings are read would take the old ones.
    settle(&mut platform, "settings apply", |p| {
        style_of(p, main_id).indentation.width == 3
    });
    let notes_id = open_source(&mut platform, &notes);
    let other = project.join("other.rs");
    fs::write(&other, "").unwrap();
    let other_id = open_source(&mut platform, &other);
    assert_eq!(
        style_of(&platform, notes_id).indentation,
        indentation(8, false, IndentationOrigin::EditorConfig)
    );
    assert_eq!(
        style_of(&platform, other_id).indentation,
        indentation(8, false, IndentationOrigin::Formatter("format.conf"))
    );
    // The first document read its files before they existed, and keeps that
    // until an indentation file is saved or it loads again.
    assert_eq!(
        style_of(&platform, main_id).indentation.origin,
        IndentationOrigin::Settings
    );

    // Saving an indentation file in the editor makes every document read them again.
    let config_id = open_source(&mut platform, &project.join(".editorconfig"));
    replace_text(
        &mut platform,
        config_id,
        "root = true\n[*]\nindent_size = 5\n",
    );
    platform.activate_document(config_id);
    execute(&mut platform, COMMAND_SAVE).unwrap();
    settle(&mut platform, "the new width reaches every document", |p| {
        [main_id, notes_id, other_id]
            .iter()
            .all(|id| style_of(p, *id).indentation.width == 5)
    });
    assert_eq!(
        style_of(&platform, main_id).indentation.origin,
        IndentationOrigin::Formatter("format.conf")
    );

    // A file that cannot be read is reported once and the settings apply.
    fs::write(project.join("format.conf"), "wide").unwrap();
    let broken = project.join("broken.rs");
    fs::write(&broken, "").unwrap();
    let broken_id = open_source(&mut platform, &broken);
    assert!(output_mentions(&platform, "Ignoring"));
    assert_eq!(
        style_of(&platform, broken_id).indentation.origin,
        IndentationOrigin::EditorConfig
    );
    let _ = style_of(&platform, broken_id);
    let reported = platform
        .shell()
        .output()
        .lines()
        .iter()
        .filter(|line| line.text.contains("Ignoring"))
        .count();
    assert_eq!(reported, 1);
}

#[test]
fn a_saved_file_has_the_line_ends_that_its_project_asks_for() {
    use retrowork_editor::COMMAND_SAVE;
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("notes.txt");
    fs::write(
        folder.path().join(".editorconfig"),
        "root = true\n[*]\ntrim_trailing_whitespace = true\ninsert_final_newline = true\n",
    )
    .unwrap();
    fs::write(&file, "one  \ntwo\n").unwrap();
    let mut platform = platform();
    let id = open_source(&mut platform, &file);
    let source = session_of(&platform, id);
    replace_text(&mut platform, id, "one  \ntwo\n    ");
    source.set_cursor(TextPoint::new(3, 5));
    execute(&mut platform, COMMAND_SAVE).unwrap();
    settle(&mut platform, "the file is saved", |_| {
        !source.status().dirty && !source.status().saving
    });
    assert_eq!(fs::read_to_string(&file).unwrap(), "one\ntwo\n");
    assert_eq!(source.text(), "one\ntwo\n");
    assert_eq!(source.replacement_cursor(), Some(TextPoint::new(3, 1)));

    // A save before a launch or a commit writes what is in the editor.
    replace_text(&mut platform, id, "one \n");
    let launch = SourceEvent::SaveForLaunch {
        document: id,
        through: Vec::new(),
    };
    platform
        .view_event(&ViewTarget::Document(id), launch.into())
        .unwrap();
    settle(&mut platform, "the file is saved again", |_| {
        !source.status().dirty && !source.status().saving
    });
    assert_eq!(fs::read_to_string(&file).unwrap(), "one \n");
}

#[test]
fn a_file_is_saved_when_the_user_leaves_it_if_they_want_that() {
    let folder = tempfile::tempdir().unwrap();
    let [settings, one, two] = ["settings.toml", "one.txt", "two.txt"]
        .map(|name| folder.path().canonicalize().unwrap().join(name));
    fs::write(&settings, "[editor]\nauto-save = \"leaving\"\n").unwrap();
    fs::write(&one, "1\n").unwrap();
    fs::write(&two, "2\n").unwrap();
    let mut platform = Platform::builder()
        .module(EditorModule)
        .user_settings(&settings)
        .build();
    let first = open_source(&mut platform, &one);
    replace_text(&mut platform, first, "one\n");
    platform.flush_requests().unwrap();
    assert!(session_of(&platform, first).status().dirty);

    // Going to another file saves this one, and going to another window that one.
    let second = open_source(&mut platform, &two);
    settle(&mut platform, "the first file is saved", |platform| {
        !session_of(platform, first).status().dirty
    });
    assert_eq!(fs::read_to_string(&one).unwrap(), "one\n");
    replace_text(&mut platform, second, "two\n");
    platform.window_activated(false);
    settle(&mut platform, "the second file is saved", |platform| {
        !session_of(platform, second).status().dirty
    });
    assert_eq!(fs::read_to_string(&two).unwrap(), "two\n");
}

#[test]
fn the_edit_menu_starts_with_undo_and_the_clipboard() {
    let platform = platform();
    let contributions = platform.contributions();
    let items: Vec<_> = (contributions.menu_items(&MenuId::literal(MENU_EDIT)).iter())
        .map(|item| {
            let key = item.key.as_ref().map_or("", |key| key.as_str());
            (item.id.to_string(), key.to_owned())
        })
        .collect();
    let expected = [
        ("undo", "ctrl-z"),
        ("redo", "ctrl-y"),
        ("cut", "ctrl-x"),
        ("copy", "ctrl-c"),
        ("paste", "ctrl-v"),
        ("select-all", "ctrl-a"),
        ("expand-selection", ""),
        ("shrink-selection", ""),
        ("carets", ""),
        ("find", ""),
        ("replace", ""),
        ("find-next", ""),
        ("find-previous", ""),
        ("toggle-comment", ""),
    ];
    assert_eq!(
        items[..expected.len()],
        expected.map(|(item, key)| (item.to_owned(), key.to_owned()))
    );
    for (id, chord) in [
        (COMMAND_FIND, "ctrl-f"),
        (COMMAND_REPLACE, "ctrl-h"),
        (COMMAND_GO_TO_LINE, "ctrl-g"),
        (COMMAND_FIND_NEXT, "f3"),
        (COMMAND_FIND_PREVIOUS, "shift-f3"),
    ] {
        let bound = contributions.chord_for(&command(id), None);
        assert_eq!(bound.unwrap().as_str(), chord, "{id}");
    }
}

#[test]
fn search_commands_wait_for_a_source_and_ask_the_front_end_for_its_bar() {
    let directory = sources();
    let mut platform = platform();
    for id in [
        COMMAND_FIND,
        COMMAND_REPLACE,
        COMMAND_GO_TO_LINE,
        COMMAND_FIND_NEXT,
        COMMAND_FIND_PREVIOUS,
    ] {
        let reason = platform.command_disabled_reason(&command(id), None);
        assert_eq!(reason.as_deref(), Some("No document is open"), "{id}");
        assert!(execute(&mut platform, id).is_err());
    }
    assert_eq!(platform.shell_mut().take_focus_request(), None);
    open_source(&mut platform, &directory.path().join("main.src"));
    for (id, target) in [
        (COMMAND_FIND, FocusTarget::Find),
        (COMMAND_REPLACE, FocusTarget::DocumentReplace),
        (COMMAND_GO_TO_LINE, FocusTarget::DocumentGoToLine),
    ] {
        assert_eq!(platform.command_disabled_reason(&command(id), None), None);
        execute(&mut platform, id).unwrap();
        assert_eq!(platform.shell_mut().take_focus_request(), Some(target));
    }
    for (id, step) in [
        (COMMAND_FIND_NEXT, LineCommand::FindNext),
        (COMMAND_FIND_PREVIOUS, LineCommand::FindPrevious),
    ] {
        execute(&mut platform, id).unwrap();
        assert_eq!(platform.shell_mut().take_line_command(), Some(step));
    }
}

#[test]
fn a_read_only_source_can_be_searched_but_not_replaced() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = sources();
    let path = directory.path().join("tool.src");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let mut platform = platform();
    open_source(&mut platform, &path);
    assert_eq!(
        platform.command_disabled_reason(&command(COMMAND_FIND), None),
        None
    );
    assert_eq!(
        platform.command_disabled_reason(&command(COMMAND_GO_TO_LINE), None),
        None
    );
    assert_eq!(
        platform
            .command_disabled_reason(&command(COMMAND_REPLACE), None)
            .as_deref(),
        Some("This source is read-only; it can be searched but not changed")
    );
    assert!(execute(&mut platform, COMMAND_REPLACE).is_err());
    assert_eq!(platform.shell_mut().take_focus_request(), None);
    execute(&mut platform, COMMAND_FIND).unwrap();
    assert_eq!(
        platform.shell_mut().take_focus_request(),
        Some(FocusTarget::Find)
    );
}

#[test]
fn the_text_of_a_view_can_be_searched_and_copied_but_not_changed() {
    let mut platform = platform();
    let refused = |platform: &Platform, id| {
        (platform.command_disabled_reason(&command(id), None)).unwrap_or_default()
    };
    platform.shell_mut().set_text_focused(true);
    for id in [COMMAND_FIND, COMMAND_COPY, "editor.scroll-line-down"] {
        assert_eq!(refused(&platform, id), "", "{id}");
    }
    for id in [COMMAND_REPLACE, COMMAND_CUT, COMMAND_PASTE] {
        let reason = "The text of this pane cannot be changed";
        assert_eq!(refused(&platform, id), reason, "{id}");
    }
    execute(&mut platform, COMMAND_FIND).unwrap();
    assert_eq!(
        platform.shell_mut().take_focus_request(),
        Some(FocusTarget::Find)
    );
}

/// A document of another kind, whose content is plain text.
struct Notes;

impl retrowork_platform::ViewProvider for Notes {
    fn content(&self, _: &retrowork_platform::Shell) -> ViewContent {
        ViewContent::Text(retrowork_platform::TextModel::default())
    }
}

impl retrowork_platform::DocumentFactory for Notes {
    fn open(
        &self,
        request: &retrowork_platform::OpenRequest<'_>,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<retrowork_platform::OpenedDocument, CommandError> {
        Ok(retrowork_platform::OpenedDocument {
            title: request.resource.to_owned(),
            provider: std::rc::Rc::new(Notes),
        })
    }
}

struct NotesModule;

impl retrowork_platform::Module for NotesModule {
    fn manifest(&self) -> retrowork_platform::ModuleManifest {
        retrowork_platform::ModuleManifest::bundled(
            "test.notes",
            "Notes",
            semver::Version::new(1, 0, 0),
        )
    }
    fn activate(
        &self,
        cx: &mut retrowork_platform::ActivationContext<'_>,
    ) -> Result<(), retrowork_platform::ActivationError> {
        cx.document_factory(DocumentKind::literal("test.notes"), std::rc::Rc::new(Notes))
    }
}

#[test]
fn search_commands_refuse_a_document_that_is_not_a_source() {
    let mut platform = Platform::builder()
        .module(EditorModule)
        .module(NotesModule)
        .build();
    platform
        .shell_mut()
        .open_document(DocumentKind::literal("test.notes"), "notes");
    platform.flush_requests().unwrap();
    for id in [COMMAND_FIND, COMMAND_REPLACE, COMMAND_GO_TO_LINE] {
        let reason = platform.command_disabled_reason(&command(id), None);
        assert_eq!(
            reason.as_deref(),
            Some("The active document is not a source file"),
            "{id}"
        );
    }
}

#[test]
fn search_commands_wait_while_a_source_loads() {
    let directory = sources();
    let mut platform = platform();
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        directory.path().join("main.src").to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    // The file may have loaded already; while it has not, the reason says so.
    if let Some(reason) = platform.command_disabled_reason(&command(COMMAND_FIND), None) {
        assert_eq!(reason, "Source is not loaded");
    }
    settle(&mut platform, "find available", |p| {
        p.command_disabled_reason(&command(COMMAND_FIND), None)
            .is_none()
    });
}

const LINE_COMMANDS: [(&str, LineCommand, &str); 6] = [
    (COMMAND_INDENT, LineCommand::Indent, "alt-shift-right"),
    (COMMAND_OUTDENT, LineCommand::Outdent, "alt-shift-left"),
    (
        COMMAND_DUPLICATE_LINE,
        LineCommand::Edit(LineEdit::Duplicate),
        "ctrl-shift-down",
    ),
    (
        COMMAND_MOVE_LINE_UP,
        LineCommand::Edit(LineEdit::MoveUp),
        "alt-shift-up",
    ),
    (
        COMMAND_MOVE_LINE_DOWN,
        LineCommand::Edit(LineEdit::MoveDown),
        "alt-shift-down",
    ),
    (
        COMMAND_DELETE_LINE,
        LineCommand::Edit(LineEdit::Delete),
        "ctrl-e",
    ),
];

#[test]
fn line_commands_have_the_netbeans_shortcuts() {
    let platform = platform();
    let contributions = platform.contributions();
    let keys = |id: &str| -> Vec<_> {
        (contributions.key_bindings().iter())
            .filter(|binding| binding.command.as_str() == id)
            .map(|binding| binding.chord.as_str())
            .collect()
    };
    assert_eq!(keys(COMMAND_TOGGLE_COMMENT), ["ctrl-/", "ctrl-shift-c"]);
    for (id, _, key) in LINE_COMMANDS {
        assert_eq!(keys(id), [key], "{id}");
    }
}

#[test]
fn line_commands_wait_for_an_editable_source_and_ask_the_front_end_to_run() {
    let directory = sources();
    let mut platform = platform();
    let all = || {
        LINE_COMMANDS
            .iter()
            .map(|(id, _, _)| *id)
            .chain([COMMAND_TOGGLE_COMMENT])
    };
    for id in all() {
        let reason = platform.command_disabled_reason(&command(id), None);
        assert_eq!(reason.as_deref(), Some("No document is open"), "{id}");
        assert!(execute(&mut platform, id).is_err());
    }
    assert_eq!(platform.shell_mut().take_line_command(), None);
    open_source(&mut platform, &directory.path().join("main.src"));
    for (id, line_command, _) in LINE_COMMANDS {
        assert_eq!(platform.command_disabled_reason(&command(id), None), None);
        execute(&mut platform, id).unwrap();
        assert_eq!(platform.shell_mut().take_line_command(), Some(line_command));
        assert_eq!(platform.shell_mut().take_line_command(), None);
    }
}

#[test]
fn toggle_comment_uses_the_comment_token_of_the_language() {
    let directory = sources();
    let rust = directory.path().join("lib.rs");
    fs::write(&rust, "fn main() {}\n").unwrap();
    let mut platform = platform_with_rust_rules();
    open_source(&mut platform, &directory.path().join("main.src"));
    let reason = platform.command_disabled_reason(&command(COMMAND_TOGGLE_COMMENT), None);
    assert_eq!(
        reason.as_deref(),
        Some("This document's language has no known comments")
    );
    assert!(execute(&mut platform, COMMAND_TOGGLE_COMMENT).is_err());
    assert_eq!(platform.shell_mut().take_line_command(), None);
    open_source(&mut platform, &rust);
    assert_eq!(
        platform.command_disabled_reason(&command(COMMAND_TOGGLE_COMMENT), None),
        None
    );
    execute(&mut platform, COMMAND_TOGGLE_COMMENT).unwrap();
    assert_eq!(
        platform.shell_mut().take_line_command(),
        Some(LineCommand::Edit(LineEdit::ToggleComment("//", "")))
    );
}

#[test]
fn a_read_only_source_refuses_every_line_command() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = sources();
    let path = directory.path().join("tool.rs");
    fs::write(&path, "fn main() {}\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let mut platform = platform();
    open_source(&mut platform, &path);
    let all = LINE_COMMANDS
        .iter()
        .map(|(id, _, _)| *id)
        .chain([COMMAND_TOGGLE_COMMENT]);
    for id in all {
        let reason = platform.command_disabled_reason(&command(id), None);
        assert_eq!(
            reason.as_deref(),
            Some("This source is read-only; its text cannot be changed"),
            "{id}"
        );
        assert!(execute(&mut platform, id).is_err());
    }
    assert_eq!(platform.shell_mut().take_line_command(), None);
}

/// The clipboard commands, the line command each asks the front end for,
/// and whether a read-only source allows it.
const CLIPBOARD_COMMANDS: [(&str, LineCommand, bool); 3] = [
    (COMMAND_CUT, LineCommand::Cut, false),
    (COMMAND_COPY, LineCommand::Copy, true),
    (COMMAND_PASTE, LineCommand::Paste, false),
];

#[test]
fn the_editor_context_menu_offers_cut_copy_and_paste() {
    let platform = platform();
    let items: Vec<(&str, &str)> = (platform.contributions())
        .context_menu_items(&MenuContext::Editor)
        .into_iter()
        .map(|item| (item.id.as_str(), item.command.as_str()))
        .collect();
    assert_eq!(
        items,
        [
            ("cut", COMMAND_CUT),
            ("copy", COMMAND_COPY),
            ("paste", COMMAND_PASTE)
        ]
    );
}

#[test]
fn clipboard_commands_ask_the_front_end_and_copy_also_serves_read_only_sources() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = sources();
    let mut platform = platform();
    for (id, _, _) in CLIPBOARD_COMMANDS {
        let reason = platform.command_disabled_reason(&command(id), None);
        assert_eq!(reason.as_deref(), Some("No document is open"), "{id}");
        assert!(execute(&mut platform, id).is_err());
    }
    open_source(&mut platform, &directory.path().join("main.src"));
    for (id, line_command, _) in CLIPBOARD_COMMANDS {
        assert_eq!(platform.command_disabled_reason(&command(id), None), None);
        execute(&mut platform, id).unwrap();
        assert_eq!(platform.shell_mut().take_line_command(), Some(line_command));
    }

    let path = directory.path().join("tool.rs");
    fs::write(&path, "fn main() {}\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    open_source(&mut platform, &path);
    for (id, line_command, read_only) in CLIPBOARD_COMMANDS {
        let reason = platform.command_disabled_reason(&command(id), None);
        if read_only {
            assert_eq!(reason, None, "{id}");
            execute(&mut platform, id).unwrap();
            assert_eq!(platform.shell_mut().take_line_command(), Some(line_command));
        } else {
            assert_eq!(
                reason.as_deref(),
                Some("This source is read-only; its text cannot be changed"),
                "{id}"
            );
            assert!(execute(&mut platform, id).is_err());
            assert_eq!(platform.shell_mut().take_line_command(), None);
        }
    }
}
