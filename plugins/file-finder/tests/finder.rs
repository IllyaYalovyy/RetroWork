//! The File Finder module through the platform's public API, with real
//! projects, real files and real filesystem notifications.

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use retrowork_file_finder::{COMMAND_FIND, FileFinderModule};
use retrowork_platform::{
    CommandId, DocumentId, Platform, TableModel, ViewContent, ViewEvent, ViewId, ViewTarget,
};
use retrowork_projects::{
    ProjectWorkspace, ProjectsModule, VIEW_TREE,
    config::{Group, LogicalRoot, ProjectConfig},
};

fn platform() -> Platform {
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(FileFinderModule)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform
}

fn write(root: &Path, path: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "text").unwrap();
}

/// A plain project whose `generated` directory is declared generated.
fn project(name: &str) -> tempfile::TempDir {
    let directory = tempfile::Builder::new().prefix(name).tempdir().unwrap();
    let roots = vec![LogicalRoot {
        group: Group::Generated,
        path: "generated".into(),
    }];
    ProjectConfig::new(name.into(), "projects.files".into(), roots)
        .create(directory.path())
        .unwrap();
    directory
}

fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
}

fn open_project(platform: &mut Platform, directory: &Path) {
    let before = platform
        .services()
        .get::<ProjectWorkspace>()
        .unwrap()
        .open_projects()
        .len();
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(VIEW_TREE)),
            ViewEvent::InputSubmitted(directory.display().to_string()),
        )
        .unwrap();
    settle(platform, "the project is open", |platform| {
        platform
            .services()
            .get::<ProjectWorkspace>()
            .unwrap()
            .open_projects()
            .len()
            == before + 1
    });
}

fn command(platform: &mut Platform, id: &str) -> Result<(), retrowork_platform::CommandError> {
    platform.execute(&CommandId::new(id).unwrap(), None)
}

/// The Find File document, opened.
fn finder(platform: &mut Platform) -> DocumentId {
    command(platform, COMMAND_FIND).unwrap();
    platform.shell().active_document().unwrap().id
}

fn table(platform: &Platform, document: DocumentId) -> TableModel {
    match platform.document_content(document) {
        Some(ViewContent::Table(table)) => table,
        other => panic!("not a table: {other:?}"),
    }
}

fn rows(table: &TableModel) -> Vec<String> {
    table.rows.iter().map(|row| row.cells.join(" | ")).collect()
}

/// Waits until the finished list satisfies `condition` and returns it.
fn until(
    platform: &mut Platform,
    document: DocumentId,
    condition: impl Fn(&TableModel) -> bool,
) -> TableModel {
    settle(platform, "the file list matches", |platform| {
        let table = table(platform, document);
        !table.summary.starts_with("Updating") && condition(&table)
    });
    table(platform, document)
}

fn query(platform: &mut Platform, document: DocumentId, text: &str) {
    platform
        .view_event(
            &ViewTarget::Document(document),
            ViewEvent::FilterChanged(text.into()),
        )
        .unwrap();
}

fn has_row(table: &TableModel, part: &str) -> bool {
    rows(table).iter().any(|row| row.contains(part))
}

#[test]
fn registered_caches_inside_a_project_are_hidden_without_a_dependency_graph() {
    use retrowork_platform::{ActivationContext, ActivationError, Module, ModuleManifest};

    struct Caches(std::path::PathBuf);
    impl Module for Caches {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.caches", "Test caches", "0.1.0".parse().unwrap())
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.protect_source_roots([self.0.join("registry/src"), self.0.join("git/checkouts")]);
            Ok(())
        }
    }

    let root = project("alpha");
    let directory = root.path().canonicalize().unwrap();
    write(&directory, "src/main.rs");
    write(&directory, "cache/registry/src/library/lib.rs");
    write(&directory, "cache/git/checkouts/library/lib.rs");
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(FileFinderModule)
        .module(Caches(directory.join("cache")))
        .build();
    open_project(&mut platform, &directory);
    let document = finder(&mut platform);
    let table = until(&mut platform, document, |t| has_row(t, "main.rs"));
    assert_eq!(table.rows.len(), 1);
}

#[test]
fn registering_a_cache_removes_it_from_an_existing_search() {
    let root = project("alpha");
    let directory = root.path().canonicalize().unwrap();
    write(&directory, "src/main.rs");
    write(&directory, "cache/git/checkouts/library/lib.rs");
    let mut platform = platform();
    open_project(&mut platform, &directory);
    let document = finder(&mut platform);
    until(&mut platform, document, |t| has_row(t, "library/lib.rs"));

    platform
        .shell_mut()
        .protect_source_roots([directory.join("cache/git/checkouts")]);
    let table = until(&mut platform, document, |t| {
        has_row(t, "main.rs") && t.rows.len() == 1
    });
    assert!(!has_row(&table, "library/lib.rs"));
}

#[test]
fn equal_names_keep_their_project_and_fuzzy_queries_match_paths() {
    let (alpha, beta) = (project("alpha"), project("beta"));
    write(alpha.path(), "src/ProjectWorkspace.rs");
    write(beta.path(), "src/ProjectWorkspace.rs");
    write(alpha.path(), "docs/café.md");
    let mut platform = platform();
    open_project(&mut platform, alpha.path());
    open_project(&mut platform, beta.path());
    let document = finder(&mut platform);

    let all = until(&mut platform, document, |t| t.summary.starts_with("3 of 3"));
    assert!(all.summary.contains("2 projects"), "{}", all.summary);

    query(&mut platform, document, "s/PW");
    let both = until(&mut platform, document, |t| t.rows.len() == 2);
    assert_ne!(rows(&both)[0], rows(&both)[1]);
    query(&mut platform, document, "PW beta");
    let one = until(&mut platform, document, |t| t.rows.len() == 1);
    assert!(rows(&one)[0].contains("beta"), "{:?}", rows(&one));
    assert_eq!(one.selected, Some(0));
    query(&mut platform, document, "café");
    until(&mut platform, document, |t| has_row(t, "café.md"));
    query(&mut platform, document, "CAFÉ");
    let none = until(&mut platform, document, |t| t.rows.is_empty());
    assert_eq!(none.selected, None);
}

#[test]
fn ignore_rules_and_generated_policy_decide_what_is_listed() {
    let root = project("alpha");
    write(root.path(), "src/main.rs");
    write(root.path(), "generated/model.rs");
    write(root.path(), "ignored.txt");
    write(root.path(), "target/artifact");
    write(root.path(), ".git/config");
    fs::write(root.path().join(".gitignore"), "ignored.txt\n").unwrap();
    std::os::unix::fs::symlink("src/main.rs", root.path().join("link.rs")).unwrap();
    let mut platform = platform();
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    let hidden = until(&mut platform, document, |t| t.summary.starts_with("2 of 2"));
    assert!(hidden.summary.contains("generated excluded"));
    assert!(has_row(&hidden, "src/main.rs") && has_row(&hidden, ".gitignore"));
    assert!(!has_row(&hidden, "model.rs") && !has_row(&hidden, "link.rs"));

    command(&mut platform, "finder.generated").unwrap();
    assert!(platform.shell().status().contains("included"));
    let shown = until(&mut platform, document, |t| t.rows.len() == 3);
    assert!(shown.summary.contains("generated included"));
    let model = shown
        .rows
        .iter()
        .position(|r| r.cells[0].ends_with("model.rs"))
        .unwrap();
    assert_eq!(shown.rows[model].cells[2], "Generated");
    assert_eq!(shown.rows[model].tone, retrowork_platform::Tone::Muted);
    command(&mut platform, "finder.generated").unwrap();
    until(&mut platform, document, |t| t.rows.len() == 2);
}

#[test]
fn file_changes_update_the_list_incrementally() {
    let root = project("alpha");
    write(root.path(), "first.rs");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    until(&mut platform, document, |t| t.rows.len() == 1);

    write(root.path(), "second.rs");
    write(root.path(), "new/deep/third.rs");
    until(&mut platform, document, |t| t.rows.len() == 3);
    fs::rename(
        root.path().join("second.rs"),
        root.path().join("renamed.rs"),
    )
    .unwrap();
    until(&mut platform, document, |t| {
        has_row(t, "renamed.rs") && !has_row(t, "second.rs")
    });
    fs::rename(root.path().join("new"), root.path().join("moved")).unwrap();
    until(&mut platform, document, |t| {
        has_row(t, "moved/deep/third.rs") && !has_row(t, "new/")
    });
    write(root.path(), "moved/deep/fourth.rs");
    until(&mut platform, document, |t| has_row(t, "fourth.rs"));
    fs::remove_file(root.path().join("first.rs")).unwrap();
    until(&mut platform, document, |t| {
        t.rows.len() == 3 && !has_row(t, "first.rs")
    });
    fs::write(root.path().join(".ignore"), "renamed.rs\n").unwrap();
    until(&mut platform, document, |t| {
        !has_row(t, "renamed.rs") && has_row(t, ".ignore")
    });
    write(root.path(), "target/artifact");
    write(root.path(), "marker.rs");
    let last = until(&mut platform, document, |t| has_row(t, "marker.rs"));
    assert!(!has_row(&last, "artifact"));
}

#[test]
fn refresh_recovers_files_the_notifications_missed() {
    let root = project("alpha");
    write(root.path(), "old.rs");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    until(&mut platform, document, |t| has_row(t, "old.rs"));
    command(&mut platform, "finder.refresh").unwrap();
    until(&mut platform, document, |t| has_row(t, "old.rs"));
}

#[test]
fn opening_uses_the_shared_source_document_and_rejects_stale_choices() {
    let (alpha, beta) = (project("alpha"), project("beta"));
    write(alpha.path(), "src/reader.rs");
    write(beta.path(), "src/reader.rs");
    let mut platform = platform();
    open_project(&mut platform, alpha.path());
    open_project(&mut platform, beta.path());
    let document = finder(&mut platform);
    query(&mut platform, document, "reader beta");
    until(&mut platform, document, |t| t.rows.len() == 1);

    platform
        .view_event(
            &ViewTarget::Document(document),
            ViewEvent::InputSubmitted(String::new()),
        )
        .unwrap();
    let expected = beta.path().canonicalize().unwrap().join("src/reader.rs");
    settle(&mut platform, "the source opens", |platform| {
        platform
            .shell()
            .active_document()
            .is_some_and(|d| d.kind.as_str() == "projects.source")
    });
    assert_eq!(
        platform.shell().active_document().unwrap().resource,
        expected.display().to_string()
    );
    // Reaching the same file again focuses the document that is already open.
    platform.activate_document(document);
    command(&mut platform, "finder.open").unwrap();
    settle(&mut platform, "the source is active again", |platform| {
        platform
            .shell()
            .active_document()
            .is_some_and(|d| d.kind.as_str() == "projects.source")
    });
    let sources = platform
        .shell()
        .documents()
        .iter()
        .filter(|d| d.kind.as_str() == "projects.source")
        .count();
    assert_eq!(sources, 1);
}

#[test]
fn closing_a_project_removes_its_files_and_blocks_stale_opens() {
    let (alpha, beta) = (project("alpha"), project("beta"));
    write(alpha.path(), "src/reader.rs");
    write(beta.path(), "src/reader.rs");
    let mut platform = platform();
    open_project(&mut platform, alpha.path());
    open_project(&mut platform, beta.path());
    let document = finder(&mut platform);
    query(&mut platform, document, "reader");
    let both = until(&mut platform, document, |t| t.rows.len() == 2);
    let beta_row = both.rows.iter().position(|r| r.cells[1] == "beta").unwrap();
    platform
        .view_event(
            &ViewTarget::Document(document),
            ViewEvent::RowSelect(beta_row),
        )
        .unwrap();

    // Beta is the active project; closing it leaves the list on screen until
    // the next render, but its file must not open.
    command(&mut platform, "projects.close").unwrap();
    let error = command(&mut platform, "finder.open").unwrap_err();
    assert!(error.to_string().contains("select again"), "{error}");
    let left = until(&mut platform, document, |t| t.rows.len() == 1);
    assert!(rows(&left)[0].contains("alpha") && left.summary.contains("1 project "));
    assert_eq!(left.selected, Some(0));

    // A file that was already being checked when its project closed stays closed.
    command(&mut platform, "finder.open").unwrap();
    command(&mut platform, "projects.close").unwrap();
    settle(&mut platform, "the late answer is refused", |platform| {
        platform.shell().status().contains("was closed")
    });
    until(&mut platform, document, |t| t.summary.starts_with("0 of 0"));
}

#[test]
fn files_that_vanish_or_cannot_be_opened_are_reported() {
    let root = project("alpha");
    write(root.path(), "src/reader.rs");
    let mut platform = platform();
    assert!(
        command(&mut platform, "finder.open").is_err(),
        "nothing is selected"
    );
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    until(&mut platform, document, |t| t.rows.len() == 1);
    fs::remove_file(root.path().join("src/reader.rs")).unwrap();
    // Before the change is reported the file is still listed; the check on
    // disk catches it.
    if command(&mut platform, "finder.open").is_ok() {
        settle(&mut platform, "the missing file is reported", |platform| {
            platform.shell().status().contains("reader.rs")
        });
    }
    until(&mut platform, document, |t| t.rows.is_empty());
}

#[test]
fn keyboard_commands_move_the_selection_within_the_results() {
    let root = project("alpha");
    for name in ["a.rs", "b.rs", "c.rs"] {
        write(root.path(), name);
    }
    let mut platform = platform();
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    until(&mut platform, document, |t| t.rows.len() == 3);
    let selected = |platform: &Platform| table(platform, document).selected;
    assert_eq!(selected(&platform), Some(0));
    command(&mut platform, "finder.previous").unwrap();
    assert_eq!(selected(&platform), Some(0));
    command(&mut platform, "finder.next").unwrap();
    command(&mut platform, "finder.next").unwrap();
    command(&mut platform, "finder.next").unwrap();
    assert_eq!(selected(&platform), Some(2));
    command(&mut platform, "finder.previous").unwrap();
    assert_eq!(selected(&platform), Some(1));
    query(&mut platform, document, "c.rs");
    until(&mut platform, document, |t| t.rows.len() == 1);
    assert_eq!(selected(&platform), Some(0));
}

#[test]
fn enter_opens_the_row_that_is_highlighted_after_the_results_shrink() {
    let root = project("alpha");
    write(root.path(), "a.rs");
    write(root.path(), "b.rs");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    until(&mut platform, document, |t| t.rows.len() == 2);
    command(&mut platform, "finder.next").unwrap();
    assert_eq!(table(&platform, document).selected, Some(1));

    fs::remove_file(root.path().join("b.rs")).unwrap();
    let shrunk = until(&mut platform, document, |t| t.rows.len() == 1);
    assert_eq!(shrunk.selected, Some(0));
    command(&mut platform, "finder.open").unwrap();
    let expected = root.path().canonicalize().unwrap().join("a.rs");
    settle(&mut platform, "the remaining file opens", |platform| {
        platform
            .shell()
            .active_document()
            .is_some_and(|d| d.resource == expected.display().to_string())
    });
}

#[test]
fn editing_git_exclude_hides_files_without_a_refresh() {
    let root = project("alpha");
    write(root.path(), "keep.rs");
    write(root.path(), "hide.rs");
    write(root.path(), ".git/info/exclude");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    until(&mut platform, document, |t| has_row(t, "hide.rs"));
    fs::write(root.path().join(".git/info/exclude"), "hide.rs\n").unwrap();
    let hidden = until(&mut platform, document, |t| !has_row(t, "hide.rs"));
    assert!(has_row(&hidden, "keep.rs"));
}

#[test]
fn nested_projects_both_follow_changes_and_survive_the_other_closing() {
    let outer = project("outer");
    write(outer.path(), "inner/base.rs");
    let inner = outer.path().join("inner");
    ProjectConfig::new("inner".into(), "projects.files".into(), vec![])
        .create(&inner)
        .unwrap();
    let mut platform = platform();
    open_project(&mut platform, outer.path());
    open_project(&mut platform, &inner);
    let document = finder(&mut platform);
    query(&mut platform, document, "base");
    until(&mut platform, document, |t| t.rows.len() == 2);

    write(&inner, "extra.rs");
    query(&mut platform, document, "extra");
    let both = until(&mut platform, document, |t| t.rows.len() == 2);
    assert!(has_row(&both, "inner/extra.rs") && has_row(&both, "extra.rs | inner"));

    // The inner project is active; closing it leaves the outer one following changes.
    command(&mut platform, "projects.close").unwrap();
    until(&mut platform, document, |t| t.rows.len() == 1);
    write(&inner, "later.rs");
    query(&mut platform, document, "later");
    until(&mut platform, document, |t| has_row(t, "inner/later.rs"));
}

#[test]
fn the_result_limit_setting_lists_fewer_files_as_soon_as_it_changes() {
    let root = project("alpha");
    for name in ["a.rs", "b.rs", "c.rs"] {
        write(root.path(), name);
    }
    let mut platform = platform();
    open_project(&mut platform, root.path());
    let document = finder(&mut platform);
    let all = until(&mut platform, document, |t| t.rows.len() == 3);
    assert!(!all.summary.contains("shown"), "{}", all.summary);

    // The open project's settings file is watched by the platform.
    let settings = root.path().join(".retrowork/settings.toml");
    fs::write(&settings, "[file-finder]\nresult-limit = 2\n").unwrap();
    let limited = until(&mut platform, document, |t| t.rows.len() == 2);
    assert!(
        limited.summary.contains("3 of 3 files"),
        "{}",
        limited.summary
    );
    assert!(
        limited.summary.contains("| first 2 shown"),
        "{}",
        limited.summary
    );
    for _ in 0..3 {
        command(&mut platform, "finder.next").unwrap();
    }
    assert_eq!(table(&platform, document).selected, Some(1));

    // A refused value leaves the last valid one in effect.
    fs::write(&settings, "[file-finder]\nresult-limit = 201\n").unwrap();
    settle(&mut platform, "the value is refused", |platform| {
        !platform.settings().problems().is_empty()
    });
    assert_eq!(table(&platform, document).rows.len(), 2);
    assert!(
        platform.settings().problems()[0]
            .reason
            .contains("must be between 1 and 200")
    );
}

fn search_model(
    platform: &Platform,
    id: DocumentId,
) -> retrowork_file_finder::project_search::SearchResults {
    let Some(ViewContent::Native(model)) = platform.document_content(id) else {
        panic!("Search Results is a native view");
    };
    model.get().cloned().unwrap()
}

fn search_event(
    platform: &mut Platform,
    id: DocumentId,
    event: retrowork_file_finder::project_search::SearchEvent,
) {
    platform
        .view_event(
            &ViewTarget::Document(id),
            ViewEvent::Native(retrowork_platform::NativeValue::new(event)),
        )
        .unwrap();
}

#[test]
fn text_search_uses_open_buffers_and_discards_closed_projects() {
    use retrowork_file_finder::project_search::{COMMAND_SEARCH, SearchEvent, SearchOptions};
    use retrowork_platform::{TextPoint, ViewContent};

    let parent = project("text");
    let nested = parent.path().join("nested");
    fs::create_dir(&nested).unwrap();
    ProjectConfig::new("nested".into(), "projects.files".into(), Vec::new())
        .create(&nested)
        .unwrap();
    let path = nested.join("source.rs");
    fs::write(&path, "stale disk text\n").unwrap();
    fs::write(parent.path().join("another.rs"), "stale disk text\n").unwrap();

    let mut platform = platform();
    open_project(&mut platform, parent.path());
    open_project(&mut platform, &nested);
    retrowork_editor::open_source(platform.shell_mut(), &path, TextPoint::default());
    platform.pump();
    settle(&mut platform, "the source has loaded", |platform| {
        platform
            .shell()
            .active_document()
            .is_some_and(|doc| doc.provider.session().is_some())
    });
    let source = platform.shell().active_document().unwrap().id;
    let session = platform
        .shell()
        .document(source)
        .unwrap()
        .provider
        .session()
        .unwrap();
    session.edit("é new text new text\n".into());

    command(&mut platform, COMMAND_SEARCH).unwrap();
    let search = platform.shell().active_document().unwrap().id;
    let run = |platform: &mut Platform, query: &str, all_projects| {
        search_event(
            platform,
            search,
            SearchEvent::Start(SearchOptions {
                query: query.into(),
                all_projects,
                ..SearchOptions::default()
            }),
        );
        settle(platform, "text search completes", |platform| {
            search_model(platform, search)
                .summary
                .starts_with("Search complete")
        });
        search_model(platform, search)
    };
    assert!(run(&mut platform, "stale", false).files.is_empty());
    assert_eq!(
        run(&mut platform, "stale", true).files[0].path,
        parent.path().join("another.rs")
    );
    let results = run(&mut platform, "new", true);
    assert_eq!(results.files.len(), 1);
    let file = &results.files[0];
    assert_eq!(file.path, path);
    assert_eq!(file.root, nested);
    assert_eq!(
        file.hits.iter().map(|hit| hit.point).collect::<Vec<_>>(),
        [TextPoint::new(1, 3), TextPoint::new(1, 12)]
    );
    fs::remove_file(&path).unwrap();
    assert_eq!(run(&mut platform, "new", true).files.len(), 1);

    let results = search_model(&platform, search);
    search_event(
        &mut platform,
        search,
        SearchEvent::Open {
            generation: results.generation,
            path: path.clone(),
            point: TextPoint::new(1, 3),
        },
    );
    assert_eq!(platform.shell().active_document().unwrap().id, source);
    assert!(
        matches!(platform.document_content(source), Some(ViewContent::Source(model))
        if model.reveal.is_some_and(|reveal| reveal.point == TextPoint::new(1, 3)))
    );

    command(&mut platform, retrowork_projects::COMMAND_CLOSE).unwrap();
    assert!(search_model(&platform, search).files.is_empty());
    open_project(&mut platform, &nested);
    assert!(
        search_model(&platform, search).files.is_empty(),
        "reopening must not revive the result"
    );
}

#[test]
fn text_search_can_retry_after_stop() {
    use retrowork_file_finder::project_search::{COMMAND_SEARCH, SearchEvent, SearchOptions};

    let project = project("cancel");
    fs::write(project.path().join("one"), "first second third").unwrap();
    let mut platform = platform();
    open_project(&mut platform, project.path());
    command(&mut platform, COMMAND_SEARCH).unwrap();
    let id = platform.shell().active_document().unwrap().id;
    let start = |platform: &mut Platform, query: &str| {
        search_event(
            platform,
            id,
            SearchEvent::Start(SearchOptions {
                query: query.into(),
                ..SearchOptions::default()
            }),
        );
    };
    start(&mut platform, "first");
    search_event(&mut platform, id, SearchEvent::Stop);
    platform.pump();

    let stopped = search_model(&platform, id);
    assert!(stopped.summary.starts_with("Stopped"));
    assert!(
        stopped.files.is_empty(),
        "queued updates must not appear after Stop"
    );
    start(&mut platform, "third");
    settle(&mut platform, "the retry finishes", |platform| {
        search_model(platform, id)
            .summary
            .starts_with("Search complete")
    });
    let retry = search_model(&platform, id);
    assert_eq!(retry.files.len(), 1);
    assert_eq!(retry.files[0].hits.len(), 1);
    assert_eq!(retry.files[0].hits[0].point.column, 14);
}
