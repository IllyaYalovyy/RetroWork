//! Git with the projects of a build tool that runs shell scripts: what it does with their
//! tests, their languages and their configurations.

use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_git::GitModule;
use retrowork_platform::{
    DocumentKind, MenuContext, Platform, TextPoint, ViewContent, ViewEvent, ViewId,
    review::{ReviewFile, Without},
};
use retrowork_projects::{ProjectsModule, VIEW_FILES, VIEW_TREE, config::CONFIG_PATH};

#[path = "../../projects/tests/fake/mod.rs"]
mod fake;
use fake::*;

fn platform() -> Platform {
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(GitModule)
        .module(FakeModule)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform
}

#[test]
fn configurations_are_not_written_while_git_has_their_file() {
    let directory = project("echo ok\n");
    let root = directory.path().canonicalize().unwrap();
    let path = root.join(CONFIG_PATH);
    let mut platform = platform();
    open(&mut platform, &root);
    create(&mut platform, "new-run", "Named");
    let indexed = written(&mut platform, &root, |text| {
        text.contains("name = \"Named\"")
    });
    for args in [
        "init -q",
        &format!("add -- {CONFIG_PATH}"),
        "-c user.name=Fixture -c user.email=fixture@example.invalid commit -q --no-gpg-sign -m Base",
    ] {
        let result = std::process::Command::new("git")
            .args(args.split(' '))
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    fs::write(&path, format!("# Local edit\n{indexed}")).unwrap();

    let changes = view("git.changes");
    let unstaged = |platform: &Platform| {
        let ViewContent::Tree(tree) = platform
            .view_content(&ViewId::literal("git.changes"))
            .unwrap()
        else {
            panic!("Changes must be a tree");
        };
        tree.roots
            .into_iter()
            .flat_map(|repo| repo.children)
            .find(|file| file.display_label() == format!("{CONFIG_PATH} [Modified]"))
            .filter(|file| file.check == Some(retrowork_platform::changes::Staged::No))
            .map(|file| file.id)
    };
    settle(&mut platform, "the config appears in Git Changes", |p| {
        unstaged(p).is_some()
    });
    let row = unstaged(&platform).unwrap();
    platform
        .view_event(&changes, ViewEvent::TreeSelect(row))
        .unwrap();

    let ask_discard = |platform: &mut Platform| {
        execute(platform, "git.discard-file").unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(question) = platform.shell_mut().take_confirmation() {
                break question;
            }
            assert!(Instant::now() < deadline, "{}", platform.shell().status());
            platform.wait(Duration::from_millis(50));
            platform.pump();
        }
    };
    let question = ask_discard(&mut platform);
    platform.answer_confirmation(&question, true);
    let error = type_into(&mut platform, "r/Named/arguments", "during-discard").unwrap_err();
    assert!(error.contains("A workspace edit is in progress"), "{error}");
    settle(&mut platform, "Git discard finishes", |p| {
        p.shell().status() == "Discarded file changes"
    });
    assert_eq!(shared_file(&root), indexed);
}

#[test]
fn the_review_of_a_repository_closes_with_its_last_project_and_comes_back() {
    let folder = tempfile::tempdir().unwrap();
    let root = canonical(&folder);
    let result = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .status();
    assert!(result.unwrap().success());
    let projects = ["one", "two"].map(|name| root.join(name));
    for path in &projects {
        fs::rename(project("echo ok\n").keep(), path).unwrap();
    }
    let mut platform = platform();
    for path in &projects {
        open(&mut platform, path);
    }
    let kind = || DocumentKind::literal("git.review");
    (platform.shell_mut()).open_document(kind(), root.to_str().unwrap());
    platform.flush_requests().unwrap();
    let reviews = |platform: &Platform| {
        let documents = platform.shell().documents().iter();
        documents.filter(|it| it.kind == kind()).count()
    };
    assert_eq!(reviews(&platform), 1);
    execute(&mut platform, "projects.close").unwrap();
    assert_eq!(reviews(&platform), 1, "the other project is in it too");
    execute(&mut platform, "projects.close").unwrap();
    assert_eq!(reviews(&platform), 0);
    open(&mut platform, &projects[1]);
    assert_eq!(reviews(&platform), 0, "the project that was closed first");
    open(&mut platform, &projects[0]);
    assert_eq!(reviews(&platform), 1);
}

#[test]
fn the_rows_of_both_project_trees_offer_the_history_of_their_file() {
    let platform = platform();
    let contributions = platform.contributions();
    for view in [VIEW_TREE, VIEW_FILES] {
        let context = MenuContext::TreeNode(ViewId::literal(view));
        let items = contributions.context_menu_items(&context);
        let items: Vec<_> = (items.iter().map(|item| (&*item.id, item.command.as_str()))).collect();
        let at = items.iter().position(|item| item.0 == "file-history");
        let at = at.unwrap_or_else(|| panic!("{view}: {items:?}"));
        assert_eq!(
            items[at - 1..=at],
            [
                ("open-in-terminal", "projects.open-in-terminal"),
                ("file-history", "git.show-file-history"),
            ]
        );
    }
}

/// Tests that check the words `checked` and `use x`. The code builds only if
/// `let x` belongs to `use x`, and if it says `needed`. A program that the build
/// needs fails without `fed`, and the tests crash without `steady`.
const CHECKS: &str = r#"
if ! grep -q fed tool.src; then
    echo "the generator is ill" >&2
    exit 1
fi
use=$(grep -n "use x" main.src | cut -d: -f1)
if [ "$use" ] && ! grep -q "let x" tool.src; then
    echo "E main.src:$use there is no x"
    exit 1
fi
if ! grep -q needed tool.src; then
    echo "E tool.src:2 something is needed"
    exit 1
fi
result=0
check() {
    if [ "$2" ]; then
        echo "PASS $1"
    else
        echo "FAIL $1 main.src:1"
        result=1
    fi
}
check first "$(grep checked main.src)"
if ! grep -q steady tool.src; then
    kill -9 $$
fi
check uses_x "$use"
exit $result
"#;

/// The files that the review in front shows.
fn reviewed_files(platform: &Platform) -> Vec<Arc<ReviewFile>> {
    let document = platform.shell().front_document().unwrap().id;
    match platform.document_content(document) {
        Some(ViewContent::Review(model)) => model.files.to_vec(),
        other => panic!("not a review: {other:?}"),
    }
}

/// Makes a repository with all files of `root` in its first commit.
fn commit(root: &Path) {
    let author = ["user.name=Test", "user.email=test@example.invalid"];
    let author = author.map(|setting| ["-c", setting]).concat();
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &["commit", "-qm", "Base"],
    ] {
        let git = std::process::Command::new("git")
            .args(&author)
            .args(args)
            .current_dir(root)
            .status();
        assert!(git.unwrap().success());
    }
}

/// The rule is about the change at the caret alone, against the staged text in
/// an editor and against the chosen text in a review.
#[test]
fn a_change_at_the_caret_becomes_a_rule_for_other_code() {
    let directory = project("");
    let root = canonical(&directory);
    let main = root.join("main.src");
    fs::write(&main, "one\ntwo\nthree\nfour\nfive\n").unwrap();
    commit(&root);
    let mut platform = platform();
    open(&mut platform, &root);
    let session = editor_session(&mut platform, &main);
    session.edit("one\n2\nthree\n4\n5\n".into());
    let is_in_menu = |platform: &Platform, line| {
        session.set_cursor(TextPoint::new(line, 1));
        !platform.command_hidden_in_context(&command("git.repeat-change"), None, false)
    };
    settle(&mut platform, "the changed lines are marked", |platform| {
        !is_in_menu(platform, 3)
    });
    assert!(is_in_menu(&platform, 2));
    let repeat = |platform: &mut Platform, line| {
        session.set_cursor(TextPoint::new(line, 1));
        platform.shell_mut().set_status("");
        execute(platform, "git.repeat-change").unwrap();
        settle(platform, "the change is read", |platform| {
            !platform.shell().status().is_empty()
        });
        platform.shell().status().to_owned()
    };
    assert_eq!(repeat(&mut platform, 2), "asked for two -> 2");
    let nothing = repeat(&mut platform, 3);
    assert!(
        nothing.contains("Put the caret in changed lines"),
        "{nothing}"
    );
    let unclear = repeat(&mut platform, 4);
    assert!(unclear.contains("There is no rule"), "{unclear}");
}

#[test]
fn the_tests_run_without_each_change_of_a_review() {
    let directory = project("");
    let root = canonical(&directory);
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("tool.src", "tool source\nend\nlast\n");
    write("checks.src", "a check\n");
    write("test.sh", CHECKS);
    commit(&root);
    let saved = "first\nsecond\n# why\nthird\nmore\nfourth\nuse x\n";
    write("main.src", saved);
    write(
        "tool.src",
        "fed\ntool source\nlet x\nend\nneeded\nlast\nsteady\n",
    );
    write("checks.src", "a better check\n");

    let mut platform = platform();
    open(&mut platform, &root);
    // The first change is not on disk yet.
    let session = editor_session(&mut platform, &root.join("main.src"));
    session.edit(saved.replace("first", "first checked").into());
    let kind = DocumentKind::literal("git.review");
    (platform.shell_mut()).open_document(kind.clone(), root.to_string_lossy());
    platform.flush_requests().unwrap();
    settle(&mut platform, "the review is read", |platform| {
        reviewed_files(platform).len() == 3
    });
    execute(&mut platform, "git.try-changes").unwrap();
    let again = execute(&mut platform, "git.try-changes").unwrap_err();
    assert!(again.to_string().contains("run already"), "{again}");
    let is_done = |platform: &Platform| {
        platform
            .command_disabled_reason(&command("git.stop-trying-changes"), None)
            .is_some()
    };
    settle(&mut platform, "each change was tried", is_done);
    let status = |platform: &Platform| platform.shell().status().to_owned();
    assert_eq!(status(&platform), "No test notices 1 of 7 changes");

    let fails = |test: &str| Without::Fails([test.to_owned()].into());
    let mut said = Vec::new();
    for file in reviewed_files(&platform) {
        for tried in file.tried.iter().flat_map(|tried| &tried.changes) {
            let change = (file.path.clone(), tried.change.new.start);
            said.push((change, tried.others, tried.without.clone()));
        }
    }
    let at = |file: &str, line| (file.to_owned(), line);
    assert_eq!(
        said,
        [
            (at("main.src", 0), 0, fails("first")),
            (at("main.src", 4), 0, Without::Passes),
            (at("main.src", 6), 0, fails("uses_x")),
            (at("tool.src", 0), 0, Without::Breaks),
            // Without its definition the use has to go as well.
            (at("tool.src", 2), 1, fails("uses_x")),
            (at("tool.src", 4), 0, Without::Breaks),
            (at("tool.src", 6), 0, Without::Crashes),
        ]
    );
    assert_eq!(fs::read_to_string(root.join("main.src")).unwrap(), saved);
    execute(&mut platform, "projects.next-uncovered-line").unwrap();
    assert_eq!(status(&platform), "Unnoticed change 1 of 1");

    // Tests that fail anyway tell nothing.
    for (script, problem) in [
        (
            "echo 'FAIL old main.src:1'; exit 1",
            "old fails already with all changes",
        ),
        (
            "echo 'E main.src:1 no'; exit 1",
            "The code does not build: no",
        ),
        ("echo 'the tool is ill' >&2; exit 1", "the tool is ill"),
        ("echo no tests", "The changed packages have no tests"),
    ] {
        write("test.sh", script);
        execute(&mut platform, "git.try-changes").unwrap();
        settle(&mut platform, "that is told", is_done);
        assert_eq!(status(&platform), problem);
    }
    write("test.sh", "sleep 60");
    execute(&mut platform, "git.try-changes").unwrap();
    execute(&mut platform, "git.stop-trying-changes").unwrap();
    assert_eq!(status(&platform), "You stopped the tests");
    assert!(is_done(&platform));

    // Comments are nothing that a test can notice.
    session.edit("first\nsecond\n# why\nthird\nfourth\n".into());
    let tool = editor_session(&mut platform, &root.join("tool.src"));
    tool.edit("tool source\nend\nlast\n".into());
    (platform.shell_mut()).open_document(kind, root.to_string_lossy());
    platform.flush_requests().unwrap();
    execute(&mut platform, "git.try-changes").unwrap();
    settle(&mut platform, "that is told", is_done);
    assert_eq!(
        status(&platform),
        "There is no change that a test could notice"
    );
}

/// A repository can have more than the project. Its tests are not built with
/// the rest.
#[test]
fn files_of_no_package_are_not_tried() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical(&directory);
    fs::rename(project("").keep(), root.join("inner")).unwrap();
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("outside.src", "old\n");
    write(
        "inner/test.sh",
        "grep -q new main.src && echo 'PASS new' || exit 1",
    );
    commit(&root);
    let mut platform = platform();
    open(&mut platform, &root.join("inner"));
    let mut try_with = |main: &str| {
        write("outside.src", "new\n");
        write("inner/main.src", main);
        let kind = DocumentKind::literal("git.review");
        (platform.shell_mut()).open_document(kind, root.to_string_lossy());
        platform.flush_requests().unwrap();
        let count = 1 + usize::from(main.contains("new"));
        settle(&mut platform, "the review is read", |platform| {
            reviewed_files(platform).len() == count
        });
        platform.shell_mut().set_status("");
        execute(&mut platform, "git.try-changes").unwrap();
        settle(&mut platform, "that is told", |platform| {
            let command = command("git.stop-trying-changes");
            (platform.command_disabled_reason(&command, None)).is_some()
        });
        platform.shell().status().to_owned()
    };
    assert_eq!(
        try_with("first\nsecond\nthird\nfourth\nnew\n"),
        "The tests notice the change. One more file is in no package of the project."
    );
    assert_eq!(
        try_with("first\nsecond\nthird\nfourth\n"),
        "The changes are in no package of the project"
    );
}
