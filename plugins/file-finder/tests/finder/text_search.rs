//! Finding a text in the open projects, and replacing it.

use super::*;
use retrowork_file_finder::project_search::{
    COMMAND_REPLACE, COMMAND_SEARCH, COMMAND_SEARCH_FOLDER, COMMAND_UNDO_REPLACE, VIEW_SEARCH,
};
use retrowork_platform::{
    BarModel, DocumentId, FieldInput, FieldValue, StateStore, TreeModel, TreeNode,
};
use std::{ops::Range, path::PathBuf};

/// The list and the bar above it.
fn search(platform: &Platform) -> (TreeModel, BarModel) {
    let Some(ViewContent::Tree(mut model)) = platform.view_content(&ViewId::literal(VIEW_SEARCH))
    else {
        panic!("the search is a list");
    };
    let bar = model.bar.take().expect("the list has a bar");
    (model, bar)
}

fn tell(platform: &mut Platform, event: ViewEvent) {
    let view = ViewTarget::View(ViewId::literal(VIEW_SEARCH));
    platform.view_event(&view, event).unwrap();
}

/// Changes a field and waits for what is found.
fn change(platform: &mut Platform, field: &str, input: FieldInput) {
    tell(platform, ViewEvent::FieldChanged(field.into(), input));
    ends(platform);
}

fn type_in(platform: &mut Platform, field: &str, text: &str) {
    change(platform, field, FieldInput::Text(text.into()));
}

fn ends(platform: &mut Platform) {
    settle(platform, "the search ends", |platform| {
        !search(platform).0.busy
    });
}

fn press(platform: &mut Platform, button: &str) {
    let pressed = ViewEvent::InputAction {
        action: button.into(),
        text: String::new(),
    };
    tell(platform, pressed);
}

/// The line of a row with what is marked in brackets, and what replaces it.
fn marked(node: &TreeNode) -> String {
    let (mut text, mut copied) = (String::new(), 0);
    let code = node.code.as_ref().unwrap();
    for mark in &code.marks {
        text.push_str(&node.label[copied..mark.range.start]);
        text.push_str(&format!("[{}", &node.label[mark.range.clone()]));
        if let Some(new) = &mark.replacement {
            text.push_str(&format!(" -> {new}"));
        }
        text.push(']');
        copied = mark.range.end;
    }
    format!("{}: {text}{}", node.id, &node.label[copied..])
}

/// Every line in the list.
fn lines(platform: &Platform) -> Vec<String> {
    let (list, _) = search(platform);
    let rows = list.into_visible().into_iter();
    rows.filter(|(_, node)| node.code.is_some())
        .map(|(_, node)| marked(&node))
        .collect()
}

fn summary(platform: &Platform) -> String {
    let (list, bar) = search(platform);
    let shown = [bar.summary.unwrap_or_default(), list.empty_hint];
    let shown = shown.into_iter().find(|text| !text.is_empty());
    shown.unwrap_or_default()
}

fn text_of(platform: &Platform, field: &str) -> String {
    let (_, bar) = search(platform);
    let field = bar.fields.into_iter().find(|it| it.id == field);
    match field.map(|field| field.value) {
        Some(FieldValue::Text { text, .. }) => text,
        _ => panic!("a field with a text"),
    }
}

fn status(platform: &mut Platform, part: &str) {
    settle(platform, part, |platform| {
        platform.shell().status().contains(part)
    });
}

/// Opens a file and gives its document, once it can be edited.
fn open(platform: &mut Platform, path: &Path) -> DocumentId {
    retrowork_editor::open_source_file(platform.shell_mut(), path);
    settle(platform, "the source has loaded", |platform| {
        (platform.shell().active_document())
            .is_some_and(|document| document.provider.session().is_some())
    });
    platform.shell().active_document().unwrap().id
}

fn edit(platform: &Platform, document: DocumentId, text: &str) {
    let document = platform.shell().document(document).unwrap();
    document.provider.session().unwrap().edit(text.into());
}

fn text(platform: &Platform, document: DocumentId) -> String {
    let document = platform.shell().document(document).unwrap();
    document.provider.session().unwrap().text().to_string()
}

/// A project with these files, and its folder.
fn files(name: &str, files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let folder = project(name);
    let root = folder.path().canonicalize().unwrap();
    for (name, text) in files {
        write(&root, name);
        fs::write(root.join(name), text).unwrap();
    }
    (folder, root)
}

#[test]
fn a_text_is_found_while_it_is_typed_and_in_documents_as_they_are() {
    let (_folder, root) = files(
        "texts",
        &[("one.rs", "stale\n"), ("two.rs", "stale\nnew\n")],
    );
    let mut platform = platform();
    open_project(&mut platform, &root);
    let one = open(&mut platform, &root.join("one.rs"));
    edit(&platform, one, "\u{e9} new text, new\n");

    command(&mut platform, COMMAND_SEARCH).unwrap();
    assert_eq!(summary(&platform), "Type a text to find it in the project");
    type_in(&mut platform, "query", "n");
    assert_eq!(summary(&platform), "3 matches in 2 files");
    type_in(&mut platform, "query", "stale");
    assert_eq!(lines(&platform), ["two.rs:1: [stale]"]);
    // A document is searched even after its file is gone.
    fs::remove_file(root.join("one.rs")).unwrap();
    type_in(&mut platform, "query", "NEW");
    assert_eq!(
        lines(&platform),
        ["one.rs:1: \u{e9} [new] text, [new]", "two.rs:2: [new]"]
    );
    change(&mut platform, "case", FieldInput::Switch(true));
    assert_eq!(summary(&platform), "No matches");
    change(&mut platform, "case", FieldInput::Switch(false));
    change(&mut platform, "scope", FieldInput::Option(1));
    assert_eq!(summary(&platform), "2 matches in 1 file");

    // The lines follow the document, and lead to their places.
    edit(&platform, one, "// One\n\u{e9} new text, new\n");
    platform.pump();
    tell(&mut platform, ViewEvent::TreeSelect("one.rs:1".into()));
    let Some(ViewContent::Source(source)) = platform.document_content(one) else {
        panic!("a source is shown");
    };
    assert_eq!(source.reveal.unwrap().point, TextPoint::new(2, 3));

    // Without a text there is nothing to list.
    type_in(&mut platform, "query", "");
    assert!(lines(&platform).is_empty());
}

#[test]
fn the_folder_that_is_highlighted_is_searched() {
    let (_folder, root) = files(
        "folders",
        &[("a, b/one.rs", "text\n"), ("two.rs", "text\n")],
    );
    let mut platform = platform();
    open_project(&mut platform, &root);
    let tree = ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_FILES));
    let highlight = |platform: &mut Platform, row: &str| {
        let row = format!("p1/files/file:{row}");
        platform
            .view_event(&tree, ViewEvent::TreeSelect(row))
            .unwrap();
    };
    highlight(&mut platform, "a, b");
    command(&mut platform, COMMAND_SEARCH_FOLDER).unwrap();
    type_in(&mut platform, "query", "text");
    assert_eq!(text_of(&platform, "files"), "/a? b");
    assert_eq!(lines(&platform), ["a, b/one.rs:1: [text]"]);

    highlight(&mut platform, "two.rs");
    let folder = CommandId::literal(COMMAND_SEARCH_FOLDER);
    let reason = platform.command_disabled_reason(&folder, None);
    assert_eq!(
        reason.as_deref(),
        Some("highlight a folder of a project first")
    );
}

#[test]
fn a_wrong_pattern_is_named_and_the_lines_before_it_stay() {
    let (_folder, root) = files("pattern", &[("one.rs", "fn main() {}\n")]);
    let mut platform = platform();
    open_project(&mut platform, &root);
    command(&mut platform, COMMAND_SEARCH).unwrap();
    change(&mut platform, "regex", FieldInput::Switch(true));
    type_in(&mut platform, "query", r"m\w+");
    type_in(&mut platform, "query", r"m\w+(");
    let (_, bar) = search(&platform);
    assert_eq!(
        bar.problem.as_deref(),
        Some("Regular expression: unclosed group")
    );
    assert_eq!(lines(&platform), ["one.rs:1: fn [main]() {}"]);
    type_in(&mut platform, "query", r"m\w+\(");
    assert_eq!(search(&platform).1.problem, None);
    assert_eq!(lines(&platform), ["one.rs:1: fn [main(]) {}"]);

    // Stop leaves the list as it is until something is changed.
    let typed = FieldInput::Text("fn".into());
    tell(
        &mut platform,
        ViewEvent::FieldChanged("query".into(), typed),
    );
    press(&mut platform, "stop");
    platform.pump();
    assert_eq!(lines(&platform), ["one.rs:1: fn [main(]) {}"]);
    type_in(&mut platform, "files", "*.rs");
    assert_eq!(lines(&platform), ["one.rs:1: [fn] main() {}"]);
}

#[test]
fn the_list_is_about_the_projects_that_are_open() {
    let (_outer, outer) = files("outer", &[("one.rs", "text\n")]);
    let inner = outer.join("inner");
    write(&inner, "two.rs");
    ProjectConfig::new("inner".into(), "projects.files".into(), Vec::new())
        .create(&inner)
        .unwrap();
    let mut platform = platform();
    open_project(&mut platform, &outer);
    command(&mut platform, COMMAND_SEARCH).unwrap();
    type_in(&mut platform, "query", "text");
    let of_both = ["inner/two.rs:1: [text]", "one.rs:1: [text]"];
    assert_eq!(lines(&platform), of_both);

    // Opening a project makes it the current one.
    open_project(&mut platform, &inner);
    ends(&mut platform);
    assert_eq!(lines(&platform), ["two.rs:1: [text]"]);
    change(&mut platform, "scope", FieldInput::Option(2));
    assert_eq!(
        lines(&platform),
        ["inner/two.rs:1: [text]", "outer/one.rs:1: [text]"]
    );
    command(&mut platform, retrowork_projects::COMMAND_CLOSE).unwrap();
    platform.pump();
    ends(&mut platform);
    assert_eq!(lines(&platform), of_both);
    command(&mut platform, retrowork_projects::COMMAND_CLOSE).unwrap();
    platform.pump();
    assert_eq!(summary(&platform), "Open a project to search in it");
}

#[test]
fn a_selected_text_is_searched_and_the_options_outlive_a_restart() {
    let (_folder, root) = files("selected", &[("one.rs", "one (two) three\n(two)\n")]);
    let state = tempfile::tempdir().unwrap();
    let start = || {
        let store = StateStore::new(state.path().join("state.json"));
        start(Platform::builder().state_store(store))
    };
    let mut platform = start();
    open_project(&mut platform, &root);
    let one = open(&mut platform, &root.join("one.rs"));
    command(&mut platform, COMMAND_SEARCH).unwrap();
    change(&mut platform, "regex", FieldInput::Switch(true));
    let select = |platform: &Platform, range: Range<usize>| {
        let document = platform.shell().document(one).unwrap();
        let session = document.provider.session().unwrap();
        session.set_selection(TextPoint::default(), range);
    };
    select(&platform, 4..9);
    command(&mut platform, COMMAND_SEARCH).unwrap();
    ends(&mut platform);
    assert_eq!(text_of(&platform, "query"), "(two)");
    assert_eq!(summary(&platform), "2 matches in 1 file");
    // Several lines are no text to look for.
    select(&platform, 4..18);
    command(&mut platform, COMMAND_REPLACE).unwrap();
    ends(&mut platform);
    assert_eq!(text_of(&platform, "query"), "(two)");
    assert_eq!(text_of(&platform, "replacement"), "");

    drop(platform);

    let mut platform = start();
    settle(&mut platform, "the project is open again", |platform| {
        lines(platform).len() == 2
    });
    assert_eq!(text_of(&platform, "query"), "(two)");
}

/// Asks to replace what is found in the text files.
fn find_numbers(platform: &mut Platform) {
    command(platform, COMMAND_REPLACE).unwrap();
    change(platform, "regex", FieldInput::Switch(true));
    type_in(platform, "files", "*.txt");
    type_in(platform, "query", "(?<key>old)([0-9]+)");
    type_in(platform, "replacement", "$2-${key}");
}

#[test]
fn a_replacement_leaves_out_what_it_cannot_change_and_is_taken_back_as_a_whole() {
    let source = "old10 old20\r\nold30\r\n";
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    let (_folder, root) = files("replacement", &names.map(|name| (name, source)));
    let [closed, stale, readonly, opened, other] = names.map(|name| root.join(name));
    let mut permissions = fs::metadata(&readonly).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&readonly, permissions).unwrap();
    let mut platform = platform();
    let undo = CommandId::literal(COMMAND_UNDO_REPLACE);
    assert_eq!(
        platform.command_disabled_reason(&undo, None).as_deref(),
        Some("There is no project replacement to undo")
    );
    open_project(&mut platform, &root);
    let document = open(&mut platform, &opened);
    edit(&platform, document, "draft old30\r\n");
    find_numbers(&mut platform);
    assert_eq!(summary(&platform), "13 matches in 5 files");
    assert_eq!(
        lines(&platform)[..2],
        [
            "a.txt:1: [old10 -> 10-old] [old20 -> 20-old]",
            "a.txt:2: [old30 -> 30-old]"
        ]
    );
    // Another new text leaves the check boxes as they are.
    tell(&mut platform, ViewEvent::TreeCheck("a.txt:2".into()));
    type_in(&mut platform, "replacement", "${key}-$2");
    // Even a file with the same text is not the one that was searched.
    let incoming = root.join("incoming");
    fs::write(&incoming, source).unwrap();
    fs::rename(incoming, &stale).unwrap();
    press(&mut platform, "replace");
    status(
        &mut platform,
        "Replaced 6 matches in 3 files, 2 files left out",
    );
    assert_eq!(
        lines(&platform),
        [
            "a.txt:1: [old-10] [old-20]",
            "d.txt:1: draft [old-30]",
            "e.txt:1: [old-10] [old-20]",
            "e.txt:2: [old-30]"
        ]
    );
    let log = platform.shell().output().lines();
    let is_named = |parts: [&str; 2]| {
        (log.iter()).any(|line| parts.iter().all(|part| line.text.contains(part)))
    };
    assert!(is_named(["Not replaced", "b.txt"]) && is_named(["c.txt", "read-only"]));
    let read = |path: &PathBuf| fs::read_to_string(path).unwrap();
    assert_eq!(read(&closed), "old-10 old-20\r\nold30\r\n");
    assert_eq!(read(&other), "old-10 old-20\r\nold-30\r\n");
    // An open document is changed, not its file.
    assert_eq!(text(&platform, document), "draft old-30\r\n");
    assert!(
        [&opened, &stale, &readonly]
            .iter()
            .all(|path| read(path) == source)
    );

    fs::write(&other, "external").unwrap();
    press(&mut platform, "undo");
    assert_eq!(
        platform.command_disabled_reason(&undo, None).as_deref(),
        Some("A project replacement is in progress")
    );
    status(&mut platform, "Cannot take the replacement back");
    assert!(platform.shell().status().contains("e.txt"));
    assert_eq!(read(&closed), "old-10 old-20\r\nold30\r\n");
    assert_eq!(text(&platform, document), "draft old-30\r\n");
    fs::write(&other, "old-10 old-20\r\nold-30\r\n").unwrap();
    command(&mut platform, COMMAND_UNDO_REPLACE).unwrap();
    status(&mut platform, "Took the replacement back in 3 files");
    assert!([&closed, &other].iter().all(|path| read(path) == source));
    assert_eq!(text(&platform, document), "draft old30\r\n");
    // What is found is again what was.
    platform.pump();
    ends(&mut platform);
    assert_eq!(summary(&platform), "13 matches in 5 files");
}

#[test]
fn a_document_whose_file_changes_during_the_check_is_left_out() {
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::SystemTime,
    };

    let (_folder, root) = files("replacement-check", &[("open.txt", "old10")]);
    let path = root.join("open.txt");
    let mut platform = platform();
    open_project(&mut platform, &root);
    let document = open(&mut platform, &path);
    edit(&platform, document, "draft old20");
    find_numbers(&mut platform);
    let (entered, checking) = mpsc::sync_channel(1);
    let (resume, wait) = mpsc::sync_channel(1);
    let once = AtomicBool::new(true);
    let wait = Mutex::new(wait);
    let ui = std::thread::current().id();
    platform.shell_mut().before_workspace_check(move |_| {
        assert_ne!(std::thread::current().id(), ui);
        if once.swap(false, Ordering::Relaxed) {
            entered.send(()).map_err(std::io::Error::other)?;
            wait.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    });

    press(&mut platform, "replace");
    checking.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(summary(&platform), "Replacing\u{2026}");
    assert_eq!(text(&platform, document), "draft old20");
    let old = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "old10").unwrap();
    let earlier = old.checked_sub(Duration::from_secs(2));
    fs::File::open(&path)
        .unwrap()
        .set_modified(earlier.unwrap_or(SystemTime::UNIX_EPOCH))
        .unwrap();
    resume.send(()).unwrap();
    status(&mut platform, "Nothing was replaced: ");
    assert!(platform.shell().status().contains("open.txt"));
    assert_eq!(text(&platform, document), "draft old20");
    assert_eq!(fs::read_to_string(&path).unwrap(), "old10");
    assert!(command(&mut platform, COMMAND_UNDO_REPLACE).is_err());

    // The list is about the file as it is now.
    platform.pump();
    ends(&mut platform);
    press(&mut platform, "replace");
    status(&mut platform, "Replaced 1 match in 1 file");
    assert_eq!(text(&platform, document), "draft 20-old");
    assert_eq!(fs::read_to_string(&path).unwrap(), "old10");
}

#[test]
fn a_write_that_fails_leaves_every_file_as_it_was() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let texts = [("a.txt", "old10"), ("b.txt", "old20")];
    let (_folder, root) = files("replacement-retry", &texts);
    let [first, second] = texts.map(|(name, _)| root.join(name));
    let mut platform = platform();
    open_project(&mut platform, &root);
    let fail = Arc::new(AtomicBool::new(true));
    platform.shell_mut().before_workspace_write({
        let (first, second, fail) = (first.clone(), second.clone(), fail.clone());
        move |path| {
            if path == second && fail.load(Ordering::Relaxed) {
                assert_eq!(fs::read_to_string(&first)?, "10-old");
                return Err(std::io::Error::other("second write refused"));
            }
            Ok(())
        }
    });
    find_numbers(&mut platform);
    press(&mut platform, "replace");
    status(&mut platform, "second write refused");
    assert_eq!(fs::read_to_string(&first).unwrap(), "old10");
    assert_eq!(fs::read_to_string(&second).unwrap(), "old20");
    assert!(command(&mut platform, COMMAND_UNDO_REPLACE).is_err());

    fail.store(false, Ordering::Relaxed);
    platform.pump();
    ends(&mut platform);
    press(&mut platform, "replace");
    status(&mut platform, "Replaced 2 matches in 2 files");
    assert_eq!(fs::read_to_string(&first).unwrap(), "10-old");
    assert_eq!(fs::read_to_string(&second).unwrap(), "20-old");
}
