//! Restarts, exits that wait for cleanup, and recovered drafts.

use super::*;

#[gpui::test]
fn session_is_restored_into_the_window_after_a_restart(cx: &mut TestAppContext) {
    // This test includes real filesystem I/O and its worker-thread wakeups.
    cx.background_executor.allow_parking();
    let packages = sample_packages();
    let state = tempfile::tempdir().unwrap();
    {
        let mut first = Headless::launch(cx, demo_platform(packages.path(), Some(state.path())));
        let mut ui = Ui::new(&mut first);
        ui.click(SOURCE_AUTH).unwrap();
        ui.click(scenarios::SOURCE_API).unwrap();
        ui.click(TAB_AUTH).unwrap();
        ui.press("ctrl-f").unwrap();
        ui.type_text("level:warn").unwrap();
        ui.expect_text("doc.summary", "2 of 12 records").unwrap();
        ui.click(scenarios::BOTTOM_STATISTICS).unwrap();
        ui.expect_selected(scenarios::BOTTOM_STATISTICS, true)
            .unwrap();
        scenarios::arrange_docks(&mut ui).unwrap();
        scenarios::arrange_groups(&mut ui).unwrap();
        let persistence = first.cx.read(|cx| {
            first
                .workbench
                .read(cx)
                .platform()
                .begin_shutdown()
                .unwrap()
        });
        persistence.shutdown(Duration::from_secs(2)).unwrap();
        first
            .cx
            .update_window(first.window, |_, window, _| window.remove_window())
            .unwrap();
    }

    // A second application instance over the same state directory.
    let mut second = Headless::launch(cx, demo_platform(packages.path(), Some(state.path())));
    let mut ui = Ui::new(&mut second);
    ui.expect_selected(TAB_AUTH, true).unwrap();
    ui.expect_selected(TAB_API, false).unwrap();
    ui.expect_text("doc.filter", "level:warn").unwrap();
    ui.expect_text("doc.summary", "2 of 12 records").unwrap();
    ui.expect_count("doc.row.", 2).unwrap();
    ui.expect_selected(scenarios::BOTTOM_STATISTICS, true)
        .unwrap();
    ui.expect_text("status.message", "Restored 2 documents")
        .unwrap();
    scenarios::expect_arranged_docks(&mut ui).unwrap();
    scenarios::expect_arranged_groups(&mut ui).unwrap();
    // The other document kept its own, empty filter.
    ui.click(TAB_API).unwrap();
    ui.expect_text("doc.filter", "").unwrap();
    ui.expect_text("doc.summary", "15 records").unwrap();
}

#[gpui::test]
fn exit_shortcut_requests_quit(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let quit_requested = |driver: &Headless| {
        let workbench = driver.workbench.clone();
        driver
            .cx
            .read(|cx| workbench.read(cx).platform().shell().quit_requested())
    };
    assert!(!quit_requested(&driver));
    driver.key("ctrl-q").unwrap();
    assert!(quit_requested(&driver));
}

/// The status while a quit waits for persistence or cleanup.
const SHUTTING_DOWN: &str = "Finishing shutdown; quit again to exit without waiting";

#[derive(Clone)]
struct HeldCleanup(Rc<std::cell::RefCell<Option<retrowork_platform::ShutdownWorker>>>);

impl retrowork_platform::ModuleResource for HeldCleanup {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<retrowork_platform::ShutdownWorker> {
        self.0.take()
    }
}

impl Module for HeldCleanup {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.cleanup",
            "Cleanup fixture",
            semver::Version::new(0, 1, 0),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.manage(Rc::new(self.clone()));
        Ok(())
    }
}

#[gpui::test]
fn normal_exit_waits_for_module_cleanup_with_or_without_persistence(cx: &mut TestAppContext) {
    use std::{cell::RefCell, sync::mpsc, thread};

    cx.background_executor.allow_parking();
    for persist in [true, false] {
        let folder = tempfile::tempdir().unwrap();
        let state = folder.path().join("state.json");
        let directory = tempfile::tempdir_in(folder.path()).unwrap();
        let artifact = directory.path().join("cargo-output");
        fs::write(&artifact, "cached output").unwrap();
        let (release, wait) = mpsc::channel();
        let worker = thread::spawn(move || {
            let _ = wait.recv();
            directory.close().unwrap();
        });
        let cleanup = HeldCleanup(Rc::new(RefCell::new(Some(worker.into()))));
        let mut builder = Platform::builder().module(cleanup.clone());
        if persist {
            builder = builder.state_store(StateStore::new(&state));
        }
        let mut window = Headless::launch(cx, builder.build());
        let persistence = window
            .cx
            .read(|cx| window.workbench.read(cx).platform().persistence());
        let mut ui = Ui::new(&mut window);
        ui.press("ctrl-b").unwrap();
        let mark = ui.trace_mark().unwrap();
        ui.click("menu.file").unwrap();
        ui.click("menu.file.exit").unwrap();
        ui.expect_text("status.message", SHUTTING_DOWN).unwrap();
        assert!(
            cleanup.0.borrow().is_none(),
            "Exit took ownership of cleanup"
        );
        if let Some(writer) = persistence {
            writer.flush(Duration::from_secs(2)).unwrap();
            let LoadOutcome::Loaded(state) = StateStore::new(&state).load().unwrap() else {
                panic!("no session was saved");
            };
            assert_eq!(state.layout.unwrap()["left"]["visible"], false);
        }
        ui.expect_no_trace(mark, "workbench.quit").unwrap();
        assert!(artifact.is_file());
        release.send(()).unwrap();
        ui.expect_trace(mark, &[("workbench.quit", "finished")])
            .unwrap();
        assert!(!artifact.exists());
    }
}

/// An editor platform without Projects that keeps unsaved text in recovery files in `state`.
fn recovering_platform(state: &Path) -> Platform {
    Platform::builder()
        .module(retrowork_editor::EditorModule)
        .recovery_directory(state)
        .build()
}

/// Leaves unsaved `text` for `path` in `state`, as a session that was
/// terminated would, without running any shutdown code.
fn interrupted_session(path: &Path, state: &Path, text: &str) {
    use retrowork_platform::document_session::SourceEvent;
    let mut platform = recovering_platform(state);
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    let session = loop {
        if let Some(ViewContent::Source(model)) = platform.document_content(id)
            && let Some(session) = model.editing
        {
            break session;
        }
        platform.wait(Duration::from_millis(50));
        platform.pump();
    };
    let mut edited = session.text();
    edited.remove(0..edited.len());
    edited.insert(0, text);
    platform
        .view_event(
            &retrowork_platform::ViewTarget::Document(id),
            SourceEvent::Edited(edited).into(),
        )
        .unwrap();
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    // Its recovery file is now what a killed process leaves; dropping it
    // releases the file's lock for the next session in this test process.
    drop(platform);
}

/// A source file with unsaved text from an interrupted session.
struct Interrupted {
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
    state: std::path::PathBuf,
}

impl Interrupted {
    fn new(text: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("source.rs");
        fs::write(&path, "original").unwrap();
        let state = directory.path().join("state");
        interrupted_session(&path, &state, text);
        Self {
            _directory: directory,
            path,
            state,
        }
    }

    fn resource(&self) -> &str {
        self.path.to_str().unwrap()
    }

    /// The texts the recovery files hold now.
    fn stored(&self, driver: &Headless) -> Vec<String> {
        let workbench = driver.workbench.clone();
        let persistence = driver
            .cx
            .read(|cx| workbench.read(cx).platform().persistence().unwrap());
        persistence.flush(Duration::from_secs(5)).unwrap();
        retrowork_testkit::e2e::recovered_texts(&self.state).unwrap()
    }
}

#[gpui::test]
fn restore_button_reopens_the_file_with_its_unsaved_text(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let interrupted = Interrupted::new("recovered text");
    let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
    let mut ui = Ui::new(&mut driver);
    ui.expect_present(scenarios::RECOVERY_DISCARD).unwrap();
    // The modal owns input: shortcuts behind it do nothing.
    let mark = ui.trace_mark().unwrap();
    ui.press("ctrl-q").unwrap();
    ui.expect_no_trace(mark, "command.executed").unwrap();
    scenarios::restore_recovered_source(
        &mut ui,
        interrupted.resource(),
        scenarios::RECOVERY_RESTORE,
        "recovered text",
        "Modified",
    )
    .unwrap();
    ui.expect_count("dialog.recovery.", 0).unwrap();
    assert_eq!(fs::read_to_string(&interrupted.path).unwrap(), "original");
    assert_eq!(interrupted.stored(&driver), ["recovered text"]);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_eq!(
        fs::read_to_string(&interrupted.path).unwrap(),
        "recovered text"
    );
    assert!(interrupted.stored(&driver).is_empty());
}

#[gpui::test]
fn escape_restores_and_discard_deletes_only_the_recovered_text(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let interrupted = Interrupted::new("kept by escape");
    let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
    scenarios::restore_recovered_source(
        &mut Ui::new(&mut driver),
        interrupted.resource(),
        "escape",
        "kept by escape",
        "Modified",
    )
    .unwrap();

    let discarded = Interrupted::new("unwanted");
    let mut driver = Headless::launch(cx, recovering_platform(&discarded.state));
    scenarios::discard_recovered_source(&mut Ui::new(&mut driver), discarded.resource()).unwrap();
    Ui::new(&mut driver).expect_absent("doc.source").unwrap();
    assert!(discarded.stored(&driver).is_empty());
    assert_eq!(fs::read_to_string(&discarded.path).unwrap(), "original");
}
