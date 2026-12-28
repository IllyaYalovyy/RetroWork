//! The File Finder module through the platform's public API, with real
//! projects, real files and real filesystem notifications.

mod text_search;

use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_file_finder::{COMMAND_FIND, FileFinderModule, VIEW_FILES};
use retrowork_host::files::{Access, Guarded};
use retrowork_platform::{
    ChooserModel, ChooserRow, CommandId, Platform, PlatformBuilder, TextPoint, ViewContent,
    ViewEvent, ViewId, ViewLocation, ViewTarget, here,
};
use retrowork_projects::{
    ProjectWorkspace, ProjectsModule, VIEW_TREE,
    config::{Group, LogicalRoot, ProjectConfig},
};

fn platform() -> Platform {
    start(Platform::builder())
}

fn start(builder: PlatformBuilder) -> Platform {
    let platform = builder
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
        .create(here().files(), directory.path())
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

/// Opens the list of files.
fn find(platform: &mut Platform) {
    command(platform, COMMAND_FIND).unwrap();
    assert!(is_open(platform));
}

fn is_open(platform: &Platform) -> bool {
    (platform.shell().active_view(ViewLocation::Dialog))
        .is_some_and(|view| view.as_str() == VIEW_FILES)
}

fn list(platform: &Platform) -> ChooserModel {
    match platform.view_content(&ViewId::literal(VIEW_FILES)) {
        Some(ViewContent::Chooser(list)) => list,
        other => panic!("not a list: {other:?}"),
    }
}

/// Each row as its path and what stands at its end.
fn rows(list: &ChooserModel) -> Vec<String> {
    let path = |row: &ChooserRow| Path::new(&row.note).join(&row.label);
    (list.rows.iter())
        .map(|row| format!("{} | {}", path(row).display(), row.detail))
        .collect()
}

/// Waits until the finished list satisfies `condition` and returns it.
fn until(platform: &mut Platform, condition: impl Fn(&ChooserModel) -> bool) -> ChooserModel {
    settle(platform, "the file list matches", |platform| {
        let list = list(platform);
        !list.busy && condition(&list)
    });
    list(platform)
}

fn send(platform: &mut Platform, event: ViewEvent) {
    platform
        .view_event(&ViewTarget::View(ViewId::literal(VIEW_FILES)), event)
        .unwrap();
}

fn query(platform: &mut Platform, text: &str) {
    send(platform, ViewEvent::FilterChanged(text.into()));
}

fn has_row(list: &ChooserModel, part: &str) -> bool {
    rows(list).iter().any(|row| row.contains(part))
}

/// Waits until the file at `path` is in front.
fn shows(platform: &mut Platform, path: &Path) {
    let path = path.canonicalize().unwrap();
    settle(platform, "the file opens", |platform| {
        (platform.shell().active_document())
            .is_some_and(|document| document.backing_file() == Some(&*path))
    });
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
    find(&mut platform);
    let table = until(&mut platform, |t| has_row(t, "main.rs"));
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
    find(&mut platform);
    until(&mut platform, |t| has_row(t, "library/lib.rs"));

    platform
        .shell_mut()
        .protect_source_roots([directory.join("cache/git/checkouts")]);
    let table = until(&mut platform, |t| {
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
    find(&mut platform);

    until(&mut platform, |t| t.summary == "3 of 3 files");

    query(&mut platform, "s/PW");
    let both = until(&mut platform, |t| t.rows.len() == 2);
    assert_ne!(rows(&both)[0], rows(&both)[1]);
    query(&mut platform, "PW beta");
    let one = until(&mut platform, |t| t.rows.len() == 1);
    assert_eq!(rows(&one), ["src/ProjectWorkspace.rs | beta"]);
    assert_eq!(one.rows[0].letters, [0, 7]);
    query(&mut platform, "café");
    until(&mut platform, |t| has_row(t, "café.md"));
    query(&mut platform, "CAFÉ");
    let none = until(&mut platform, |t| t.rows.is_empty());
    assert_eq!(none.empty_hint, "No file matches");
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
    find(&mut platform);
    let hidden = until(&mut platform, |t| t.summary.starts_with("2 of 2"));
    assert!(has_row(&hidden, "src/main.rs") && has_row(&hidden, ".gitignore"));
    assert!(!has_row(&hidden, "model.rs") && !has_row(&hidden, "link.rs"));

    let option = CommandId::literal("finder.generated");
    assert_eq!(platform.command_checked(&option), Some(false));
    platform.execute(&option, None).unwrap();
    assert_eq!(platform.command_checked(&option), Some(true));
    let shown = until(&mut platform, |t| t.rows.len() == 3);
    let model = (shown.rows.iter())
        .find(|row| row.label == "model.rs")
        .unwrap();
    assert_eq!(model.detail, "generated");
    assert_eq!(model.tone, retrowork_platform::Tone::Muted);
    platform.execute(&option, None).unwrap();
    until(&mut platform, |t| t.rows.len() == 2);
}

#[test]
fn file_changes_update_the_list_incrementally() {
    let root = project("alpha");
    write(root.path(), "first.rs");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    find(&mut platform);
    until(&mut platform, |t| t.rows.len() == 1);

    write(root.path(), "second.rs");
    write(root.path(), "new/deep/third.rs");
    until(&mut platform, |t| t.rows.len() == 3);
    fs::rename(
        root.path().join("second.rs"),
        root.path().join("renamed.rs"),
    )
    .unwrap();
    until(&mut platform, |t| {
        has_row(t, "renamed.rs") && !has_row(t, "second.rs")
    });
    fs::rename(root.path().join("new"), root.path().join("moved")).unwrap();
    until(&mut platform, |t| {
        has_row(t, "moved/deep/third.rs") && !has_row(t, "new/")
    });
    write(root.path(), "moved/deep/fourth.rs");
    until(&mut platform, |t| has_row(t, "fourth.rs"));
    fs::remove_file(root.path().join("first.rs")).unwrap();
    until(&mut platform, |t| {
        t.rows.len() == 3 && !has_row(t, "first.rs")
    });
    fs::write(root.path().join(".ignore"), "renamed.rs\n").unwrap();
    until(&mut platform, |t| {
        !has_row(t, "renamed.rs") && has_row(t, ".ignore")
    });
    write(root.path(), "target/artifact");
    write(root.path(), "marker.rs");
    let last = until(&mut platform, |t| has_row(t, "marker.rs"));
    assert!(!has_row(&last, "artifact"));
}

#[test]
fn refresh_recovers_files_the_notifications_missed() {
    let root = project("alpha");
    write(root.path(), "old.rs");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    find(&mut platform);
    until(&mut platform, |t| has_row(t, "old.rs"));
    command(&mut platform, "finder.refresh").unwrap();
    until(&mut platform, |t| has_row(t, "old.rs"));
}

#[test]
fn a_chosen_file_opens_in_its_tab_at_the_line_that_is_typed_with_it() {
    let (alpha, beta) = (project("alpha"), project("beta"));
    write(alpha.path(), "src/reader.rs");
    write(beta.path(), "src/reader.rs");
    fs::write(beta.path().join("src/reader.rs"), "one\ntwo\nthree\n").unwrap();
    let mut platform = platform();
    open_project(&mut platform, alpha.path());
    open_project(&mut platform, beta.path());
    find(&mut platform);
    query(&mut platform, "reader beta");
    until(&mut platform, |t| t.rows.len() == 1);
    send(&mut platform, ViewEvent::RowActivate(0));
    assert!(!is_open(&platform));
    let opened = beta.path().canonicalize().unwrap().join("src/reader.rs");
    shows(&mut platform, &opened);

    // A pasted location, with the path as a program prints it.
    find(&mut platform);
    query(&mut platform, &format!("--> {}:2:3", opened.display()));
    until(&mut platform, |t| t.rows.len() == 1);
    send(&mut platform, ViewEvent::RowActivate(0));
    settle(&mut platform, "the line is shown", |platform| {
        let document = platform.shell().active_document().unwrap();
        matches!(document.provider.content(platform.shell()), ViewContent::Source(source)
            if source.reveal.is_some_and(|reveal| reveal.point == TextPoint::new(2, 3)))
    });
    assert_eq!(platform.shell().documents().len(), 1);
}

#[test]
fn the_files_used_last_are_offered_until_something_is_typed() {
    let root = project("alpha");
    for name in ["a.rs", "b.rs", "c.rs"] {
        write(root.path(), name);
    }
    let mut platform = platform();
    open_project(&mut platform, root.path());
    for name in ["a.rs", "b.rs", "c.rs"] {
        find(&mut platform);
        query(&mut platform, name);
        until(&mut platform, |t| t.rows.len() == 1);
        send(&mut platform, ViewEvent::RowActivate(0));
        shows(&mut platform, &root.path().join(name));
    }
    // The file in front is left out, so Enter leads to the one before it.
    find(&mut platform);
    let used = until(&mut platform, |t| t.summary == "Files used last");
    assert_eq!(rows(&used), ["b.rs | ", "a.rs | "]);
    send(&mut platform, ViewEvent::RowActivate(0));
    shows(&mut platform, &root.path().join("b.rs"));
    find(&mut platform);
    let used = until(&mut platform, |t| t.summary == "Files used last");
    assert_eq!(rows(&used), ["c.rs | ", "a.rs | "]);
}

#[test]
fn closing_a_project_removes_its_files_and_stops_an_open_that_is_under_way() {
    let (alpha, beta) = (project("alpha"), project("beta"));
    write(alpha.path(), "src/reader.rs");
    write(beta.path(), "src/reader.rs");
    let mut platform = platform();
    open_project(&mut platform, alpha.path());
    open_project(&mut platform, beta.path());
    find(&mut platform);
    query(&mut platform, "reader");
    until(&mut platform, |t| t.rows.len() == 2);
    // Beta is the active project.
    command(&mut platform, "projects.close").unwrap();
    let left = until(&mut platform, |t| t.rows.len() == 1);
    assert_eq!(rows(&left), ["src/reader.rs | "]);

    send(&mut platform, ViewEvent::RowActivate(0));
    command(&mut platform, "projects.close").unwrap();
    settle(&mut platform, "the late answer is refused", |platform| {
        platform.shell().status().contains("was closed")
    });
    let find = CommandId::literal(COMMAND_FIND);
    let reason = platform.command_disabled_reason(&find, None);
    assert_eq!(reason.as_deref(), Some("No project is open"));
}

#[test]
fn a_file_that_vanished_is_reported() {
    let root = project("alpha");
    write(root.path(), "src/reader.rs");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    find(&mut platform);
    until(&mut platform, |t| t.rows.len() == 1);
    fs::remove_file(root.path().join("src/reader.rs")).unwrap();
    // The list does not know yet. The look at the disk tells.
    send(&mut platform, ViewEvent::RowActivate(0));
    settle(&mut platform, "the missing file is reported", |platform| {
        platform.shell().status().contains("reader.rs")
    });
    find(&mut platform);
    until(&mut platform, |t| t.rows.is_empty());
}

#[test]
fn enter_right_after_typing_opens_the_match_of_the_whole_text() {
    let root = project("alpha");
    write(root.path(), "src/reader.rs");
    write(root.path(), "src/red.rs");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    for text in ["re", "reader", "nothing like this"] {
        find(&mut platform);
        query(&mut platform, text);
        send(&mut platform, ViewEvent::InputSubmitted(text.into()));
        if text == "reader" {
            shows(&mut platform, &root.path().join("src/reader.rs"));
            assert!(!is_open(&platform));
        }
    }
    settle(&mut platform, "the finder says so", |platform| {
        platform.shell().status() == "No file matches"
    });
    assert!(is_open(&platform));
}

#[test]
fn editing_git_exclude_hides_files_without_a_refresh() {
    let root = project("alpha");
    write(root.path(), "keep.rs");
    write(root.path(), "hide.rs");
    write(root.path(), ".git/info/exclude");
    let mut platform = platform();
    open_project(&mut platform, root.path());
    find(&mut platform);
    until(&mut platform, |t| has_row(t, "hide.rs"));
    fs::write(root.path().join(".git/info/exclude"), "hide.rs\n").unwrap();
    let hidden = until(&mut platform, |t| !has_row(t, "hide.rs"));
    assert!(has_row(&hidden, "keep.rs"));
}

#[test]
fn nested_projects_both_follow_changes_and_survive_the_other_closing() {
    let outer = project("outer");
    write(outer.path(), "inner/base.rs");
    let inner = outer.path().join("inner");
    ProjectConfig::new("inner".into(), "projects.files".into(), vec![])
        .create(here().files(), &inner)
        .unwrap();
    let mut platform = platform();
    open_project(&mut platform, outer.path());
    open_project(&mut platform, &inner);
    find(&mut platform);
    query(&mut platform, "base");
    until(&mut platform, |t| t.rows.len() == 2);

    write(&inner, "extra.rs");
    query(&mut platform, "extra");
    let both = until(&mut platform, |t| t.rows.len() == 2);
    assert!(has_row(&both, "inner/extra.rs") && has_row(&both, "extra.rs | inner"));

    // The inner project is active; closing it leaves the outer one following changes.
    command(&mut platform, "projects.close").unwrap();
    until(&mut platform, |t| t.rows.len() == 1);
    write(&inner, "later.rs");
    query(&mut platform, "later");
    until(&mut platform, |t| has_row(t, "inner/later.rs"));
}

#[test]
fn the_result_limit_setting_lists_fewer_files_as_soon_as_it_changes() {
    let root = project("alpha");
    for name in ["a.rs", "b.rs", "c.rs"] {
        write(root.path(), name);
    }
    let mut platform = platform();
    open_project(&mut platform, root.path());
    find(&mut platform);
    let all = until(&mut platform, |t| t.rows.len() == 3);
    assert!(!all.summary.contains("shown"), "{}", all.summary);

    // The open project's settings file is watched by the platform.
    let settings = root.path().join(".retrowork/settings.toml");
    fs::write(&settings, "[file-finder]\nresult-limit = 2\n").unwrap();
    let limited = until(&mut platform, |t| t.rows.len() == 2);
    assert_eq!(limited.summary, "3 of 3 files · first 2 shown");

    // A refused value leaves the last valid one in effect.
    fs::write(&settings, "[file-finder]\nresult-limit = 201\n").unwrap();
    settle(&mut platform, "the value is refused", |platform| {
        !platform.settings().problems().is_empty()
    });
    assert_eq!(list(&platform).rows.len(), 2);
    assert!(
        platform.settings().problems()[0]
            .reason
            .contains("must be between 1 and 200")
    );
}
