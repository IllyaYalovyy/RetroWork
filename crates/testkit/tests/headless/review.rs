//! The review of changed files: editing, staging and undoing in it.

use retrowork_host::{files::Files, work::Works};
use std::sync::Arc;

use super::*;
use retrowork_host::task::{Captured, OutputLine, ProcessSpec};
use retrowork_platform::{
    CommandDefinition, DocumentKind,
    review::{FileLine, ReviewEvent, ReviewUse, ReviewUses},
};
use retrowork_projects::{
    ActionDefinition, ActionId, BuildConfiguration, CoverageCounts, CoverageFile, CoverageRead,
    CoverageReport, Interpretation, Language, OutputReader, Project, ProjectProvider,
    ProjectRegistry, Request, Scope, TestEvent, TestOutcome, Unit,
    model::{PackageDependency, WorkspaceDetails},
    share_language, share_provider,
};
use retrowork_testkit::scenarios::git_fixture;

const FILE: &str = "doc.review.list.txt";

fn id(rest: &str) -> String {
    format!("{FILE}{rest}")
}

/// Commits files in `root`, changes them, and opens their review. With a
/// `branch` the changes are committed there.
fn review_window(cx: &mut TestAppContext, root: &Path, branch: Option<&str>) -> Headless {
    let lines: Vec<_> = (1..=60).map(|line| format!("line {line}\n")).collect();
    let list = lines.concat();
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("list.txt", &list);
    write("other.txt", "one\ntwo\n");
    git(
        root,
        &[
            &["init", "-b", "main"],
            &["add", "."],
            &["commit", "-m", "Base"],
        ],
    );
    // One line less, one other line, and a new file.
    write(
        "list.txt",
        &list
            .replace("line 5\n", "")
            .replace("line 40\n", "line forty\n"),
    );
    write("other.txt", "one\n2\n");
    write("added.txt", &lines.concat());
    if let Some(branch) = branch {
        git(
            root,
            &[
                &["switch", "-c", branch],
                &["add", "."],
                &["commit", "-m", "Topic"],
            ],
        );
    }
    open_review(cx, root)
}

/// The 60 lines of a file, with other texts in the lines 5, 20 and 40.
fn list_with(changed: [&str; 3]) -> String {
    let mut lines: Vec<_> = (1..=60).map(|line| format!("line {line}\n")).collect();
    for (line, text) in [5, 20, 40].into_iter().zip(changed) {
        lines[line - 1] = format!("{text}\n");
    }
    lines.concat()
}

/// Opens the review of a merge that Git cannot end: `main` and `topic` changed the
/// same three lines of `list.txt`, and `topic` has no `gone.txt` any more, which
/// `main` changed.
fn merge_window(cx: &mut TestAppContext, root: &Path) -> Headless {
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("list.txt", &list_with(["line 5", "line 20", "line 40"]));
    write("gone.txt", "one\ntwo\n");
    git(
        root,
        &[
            &["init", "-b", "main"],
            &["config", "user.name", "RetroWork"],
            &["config", "user.email", "test@example.invalid"],
            &["config", "commit.gpgsign", "false"],
            &["config", "core.hooksPath", ".git/hooks"],
            &["add", "."],
            &["commit", "-m", "Base"],
            &["switch", "-c", "topic"],
        ],
    );
    write(
        "list.txt",
        &list_with(["their 5", "their 20", "line 40, their way"]),
    );
    fs::remove_file(root.join("gone.txt")).unwrap();
    git(
        root,
        &[&["commit", "-a", "-m", "Theirs"], &["switch", "main"]],
    );
    write("list.txt", &list_with(["our 5", "our 20", "our line 40"]));
    write("gone.txt", "one\nII\n");
    git(root, &[&["commit", "-a", "-m", "Ours"]]);
    git_fixture(root, &["merge", "topic"]).unwrap_err();
    open_review(cx, root)
}

/// Stands in for a language server, which knows where the function in the
/// first line of `lib.txt` is called: in line 30 of `calls.txt`.
struct Callers(PathBuf);

impl Module for Callers {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.callers", "Callers", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let place = |file, line| FileLine {
            file: self.0.join(file),
            line,
        };
        let uses = ReviewUses {
            name: "changed".into(),
            asked: place("lib.txt", 1),
            definition: place("lib.txt", 0),
            uses: vec![ReviewUse {
                place: place("calls.txt", 29),
                within: Some(9),
            }],
        };
        let command = CommandId::literal("test.callers");
        cx.register_command(CommandDefinition::new(
            command.clone(),
            "Show Uses",
            move |cx| {
                let review = cx.shell.front_document().unwrap().id;
                let event = ReviewEvent::ShowUses(uses.clone());
                cx.shell.send_to_document(review, event.into());
                Ok(())
            },
        ))?;
        cx.key_binding("ctrl-f12", command, None)
    }
}

/// Stands in for a build tool whose tests run the lines that say `tested` but
/// not those that say `missed`. One of them fails without such a line. Its
/// project has the packages `app`, which is built with `core`, and `docs`.
struct Tests;

impl Module for Tests {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.tests", "Tests", semver::Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        share_provider(works, Arc::new(Tests));
        let language = Language {
            tested_code: str::to_owned,
            test_files: |_, _| Default::default(),
            rule: |_, _| None,
            test_place: |_, _, _, _| None,
            module_parts: |_, _, _| Vec::new(),
        };
        share_language(works, "txt", language);
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(Tests))
    }
}

impl ProjectProvider for Tests {
    fn id(&self) -> &'static str {
        "cargo"
    }

    fn name(&self) -> &'static str {
        "Tests"
    }

    fn actions(&self) -> &'static [ActionDefinition] {
        &[
            ActionDefinition {
                id: "test",
                title: "Test",
            },
            ActionDefinition {
                id: "cargo.coverage",
                title: "Test with Coverage",
            },
        ]
    }

    fn detect(&self, _: &Files, _: &Path) -> bool {
        true
    }

    fn discovery(&self, directory: &Path) -> ProcessSpec {
        ProcessSpec::new("true", directory)
    }

    fn parse_discovery(
        &self,
        _: &Files,
        directory: &Path,
        _: &Captured,
    ) -> Result<Project, String> {
        let names = ["app", "core", "docs"];
        let core = PackageDependency {
            name: "core".into(),
            version: String::new(),
            source: String::new(),
            features: Vec::new(),
            kind: "normal".into(),
            package: Some("core".into()),
            file: None,
        };
        Ok(Project {
            workspace: Some(WorkspaceDetails {
                package_ids: names.map(|name| (name.into(), name.into())).into(),
                members: [("app".into(), vec![core])].into(),
                ..WorkspaceDetails::default()
            }),
            provider: "cargo".into(),
            name: "demo".into(),
            root: directory.to_owned(),
            units: names
                .map(|name| Unit {
                    id: name.into(),
                    name: name.into(),
                    version: None,
                    manifest: directory.join(name).join("build"),
                    targets: Vec::new(),
                    features: Vec::new(),
                })
                .into(),
        })
    }

    fn discovery_inputs(&self, project: &Project) -> Vec<PathBuf> {
        vec![project.root.join("lock")]
    }

    fn availability(&self, _: &Project, _: &ActionId, _: &Scope) -> Result<(), String> {
        Ok(())
    }

    fn plan(&self, project: &Project, _: &Request<'_>) -> Result<ProcessSpec, String> {
        let tests = "grep -q tested core/lib.txt && echo passed || { echo failed; exit 1; }";
        Ok(ProcessSpec::new("sh", &project.root).args(["-c", tests]))
    }

    fn reads_sources(&self, _: &ActionId) -> bool {
        true
    }

    fn prepare_coverage(
        &self,
        _: &Files,
        project: &Project,
        _: Option<&BuildConfiguration>,
        _: &mut ProcessSpec,
    ) -> Result<CoverageRead, String> {
        let root = project.root.clone();
        Ok(Box::new(move |_| {
            let counts = CoverageCounts {
                count: 0,
                covered: 0,
            };
            let files = ["core/lib.txt", "core/other.txt"].map(|name| {
                let path = root.join(name);
                let text = fs::read_to_string(&path).unwrap();
                let lines = (1..).zip(text.lines()).filter_map(|(at, line)| {
                    let tested = line.contains("tested");
                    (tested || line.contains("missed")).then_some((at, tested))
                });
                let lines = lines.collect();
                CoverageFile {
                    path,
                    lines,
                    counts,
                }
            });
            Ok(CoverageReport {
                features: String::new(),
                files: files.into(),
                totals: counts,
            })
        }))
    }

    fn output_reader<'a>(&'a self, _: &'a Files, _: &'a Project) -> Box<dyn OutputReader + 'a> {
        Box::new(|line: &OutputLine| {
            let outcome = match line.text.as_str() {
                "passed" => TestOutcome::Passed,
                "failed" => TestOutcome::Failed,
                _ => return Vec::new(),
            };
            vec![Interpretation::Test(TestEvent::Finished {
                name: "runs_a_tested_line".into(),
                outcome,
                location: None,
            })]
        })
    }
}

/// Opens the review of the repository at `root`.
fn open_review(cx: &mut TestAppContext, root: &Path) -> Headless {
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_git::GitModule)
        .module(Callers(root.to_owned()))
        .module(Tests)
        .user_settings(root.join(".git/retrowork.toml"))
        .build();
    let review = DocumentKind::literal("git.review");
    (platform.shell_mut()).open_document(review, root.to_string_lossy());
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch_sized(cx, platform, (1600, 900));
    driver.files = Some(root.to_owned());
    driver
}

/// The top of the control `id`.
fn top(ui: &mut Ui<'_>, id: &str) -> f32 {
    ui.visible(id).unwrap().visible.unwrap().y
}

#[gpui::test]
fn changes_are_edited_staged_and_undone_in_the_review(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root, None);
    let mut ui = Ui::new(&mut driver);
    let staged = || git_fixture(&root, &["show", ":list.txt"]).unwrap();

    // It starts at its first file. The next one has the texts side by side.
    ui.expect_text("doc.review.summary", "3 files, +62 −3")
        .unwrap();
    ui.expect_text("doc.review.place", "1 of 4 changes")
        .unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_text("doc.review.place", "2 of 4 changes")
        .unwrap();
    ui.expect_focused(&id(".source")).unwrap();
    ui.visible(&id(".old")).unwrap();
    let first = top(&mut ui, &id(".change.1.stage"));

    // Typing changes the file at once. The caret is on the row of its line.
    ui.press("ctrl-alt-j").unwrap();
    ui.expect_text("doc.review.place", "3 of 4 changes")
        .unwrap();
    let row = top(&mut ui, &id(".change.2.stage"));
    let caret = top(&mut ui, &id(".caret"));
    assert!((row - caret).abs() < 10., "caret at {caret}, row at {row}");
    ui.press("end").unwrap();
    ui.type_text("!").unwrap();
    ui.expect_text(FILE, "Modified +1 −2 unsaved").unwrap();
    ui.press("enter").unwrap();
    ui.type_text("more").unwrap();
    ui.expect_text(FILE, "Modified +2 −2 unsaved").unwrap();
    let grown = top(&mut ui, &id(".change.1.stage"));
    assert_eq!(first, grown, "the rows above stay where they are");

    // A click stages one change of what is on the screen, and saves it. The
    // keyboard stays in the text.
    ui.click(&id(".change.2.stage")).unwrap();
    ui.expect_text(&id(".change.2.stage"), "staged").unwrap();
    ui.expect_text(&id(".stage"), "partly staged").unwrap();
    ui.wait_for("the saved file", |frame| {
        frame.text(FILE) == Some("Modified +2 −2")
    })
    .unwrap();
    let mut only_second = String::new();
    for _ in 0..200 {
        only_second = staged();
        if only_second.contains("more") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(only_second.contains("line 5\n") && only_second.contains("line forty!\nmore\n"));
    ui.type_text("?").unwrap();
    ui.expect_text(&id(".change.2.stage"), "partly staged")
        .unwrap();

    // An undone change is a step for the editor's own undo.
    ui.click(&id(".change.1.revert")).unwrap();
    ui.expect_text("doc.review.place", "3 changes").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.review.place", "2 of 4 changes")
        .unwrap();
}

#[gpui::test]
fn exit_goes_on_after_one_answer_about_a_file_in_the_review(cx: &mut TestAppContext) {
    for (answer, saves) in [("confirm", false), ("save", true)] {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let mut driver = review_window(cx, &root, None);
        let mut ui = Ui::new(&mut driver);
        ui.expect_text("doc.review.place", "1 of 4 changes")
            .unwrap();
        ui.press("ctrl-alt-pagedown").unwrap();
        ui.expect_text("doc.review.place", "2 of 4 changes")
            .unwrap();
        ui.expect_focused(&id(".source")).unwrap();
        ui.type_text("typed").unwrap();
        ui.expect_text_contains(FILE, "unsaved").unwrap();
        ui.press("ctrl-q").unwrap();
        ui.click(&format!("dialog.discard.{answer}")).unwrap();
        let has_quit = |driver: &Headless| {
            let workbench = driver.workbench.clone();
            (driver.cx).read(|cx| workbench.read(cx).platform().shell().quit_requested())
        };
        for _ in 0..200 {
            if has_quit(&driver) {
                break;
            }
            Ui::new(&mut driver).wait_for("a frame", |_| true).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(has_quit(&driver), "after {answer}");
        let text = fs::read_to_string(root.join("list.txt")).unwrap();
        assert_eq!(text.contains("typed"), saves);
    }
}

#[gpui::test]
fn a_merge_with_conflicts_is_finished_in_the_review(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = merge_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let merge = "doc.review.merge";
    ui.expect_text(merge, "3 conflicts left, 2 files to resolve")
        .unwrap();

    // The file that one side deleted goes. All of its old text stays in view.
    let height = |ui: &mut Ui<'_>, id: &str| ui.visible(id).unwrap().bounds.height;
    let gone = "doc.review.gone.txt";
    let before = height(&mut ui, &format!("{gone}.source"));
    ui.click(&format!("{gone}.merged.delete")).unwrap();
    ui.expect_text(merge, "3 conflicts left, 1 file to resolve")
        .unwrap();
    assert_eq!(height(&mut ui, &format!("{gone}.old")), before);
    // Should the file come back, it is there to be edited.
    fs::write(root.join("gone.txt"), "back\n").unwrap();
    ui.expect_text(&format!("{gone}.source"), "back").unwrap();
    ui.expect_text(merge, "3 conflicts left, 2 files to resolve")
        .unwrap();
    fs::remove_file(root.join("gone.txt")).unwrap();
    ui.expect_text(merge, "3 conflicts left, 1 file to resolve")
        .unwrap();
    assert_eq!(height(&mut ui, &format!("{gone}.old")), before);

    // Undo takes back what decided all conflicts, and shows the first one again.
    ui.press("f7").unwrap();
    ui.expect_text(&id(".source"), "<<<<<<< HEAD").unwrap();
    let place = ui.visible("status.position").unwrap().label;
    ui.click(&id(".merged.all")).unwrap();
    ui.click(&id(".merged.all.theirs")).unwrap();
    ui.expect_text(&id(".merged"), "No conflicts left").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text(&id(".merged"), "3 conflicts").unwrap();
    ui.expect_text("status.position", &place).unwrap();
    ui.visible(&id(".conflict.1.ancestor")).unwrap();

    // One side with the mouse, and the other one with a key, which undo takes back.
    ui.click(&id(".conflict.1.ours")).unwrap();
    ui.expect_text(merge, "2 conflicts left, 1 file to resolve")
        .unwrap();
    ui.press("f7").unwrap();
    ui.press("ctrl-alt-2").unwrap();
    ui.expect_text(merge, "1 conflict left, 1 file to resolve")
        .unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text(merge, "2 conflicts left, 1 file to resolve")
        .unwrap();
    ui.press("ctrl-y").unwrap();
    ui.expect_text(merge, "1 conflict left, 1 file to resolve")
        .unwrap();

    // The file can be resolved once nothing is left to decide in it.
    ui.click(&id(".stage")).unwrap();
    ui.expect_text("status.message", "Decide the 1 conflict in the file first")
        .unwrap();
    ui.click(&id(".conflict.1.combine")).unwrap();
    ui.expect_text(&id(".merged"), "No conflicts left").unwrap();
    ui.click(&id(".stage")).unwrap();
    ui.expect_text(&id(".merged"), "Resolved").unwrap();
    ui.expect_text(merge, "Everything is resolved").unwrap();
    // Git writes that first.
    let proceed = "doc.review.merge.continue";
    ui.wait_for("the merge to go on", |snapshot| {
        (snapshot.find(proceed)).is_some_and(|button| button.disabled_reason.is_none())
    })
    .unwrap();
    ui.click(proceed).unwrap();
    ui.expect_absent(merge).unwrap();
    let git = |args: &[&str]| git_fixture(&root, args).unwrap();
    assert_eq!(git(&["log", "-1", "--format=%s"]), "Merge branch 'topic'\n");
    assert_eq!(git(&["status", "--porcelain"]), "");
    assert_eq!(
        fs::read_to_string(root.join("list.txt")).unwrap(),
        list_with(["our 5", "their 20", "our line 40, their way"])
    );
}

#[gpui::test]
fn a_resolved_file_that_was_deleted_comes_back_as_it_was_staged(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = merge_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let gone = "doc.review.gone.txt";
    ui.visible(&format!("{gone}.merged.keep")).unwrap();
    fs::write(root.join("gone.txt"), "resolved\n").unwrap();
    git_fixture(&root, &["add", "gone.txt"]).unwrap();
    fs::remove_file(root.join("gone.txt")).unwrap();
    ui.expect_text(&format!("{gone}.merged"), "Changed after it was resolved")
        .unwrap();
    ui.expect_absent(&format!("{gone}.merged.keep")).unwrap();
    ui.click(&format!("{gone}.discard")).unwrap();
    ui.expect_text(&format!("{gone}.merged"), "Resolved")
        .unwrap();
    ui.expect_file("gone.txt", "resolved\n").unwrap();
}

#[gpui::test]
fn code_that_moved_leads_to_its_other_place(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let write = |file: &str, text: &str| fs::write(root.join(file), text).unwrap();
    let function = "\
/// Reads a number that may have spaces around it.
fn parse(text: &str) -> Option<u32> {
    let number = text.trim();
    number.parse().ok()
}
";
    let numbered = |lines: std::ops::RangeInclusive<u32>, what: &str| -> String {
        lines.map(|line| format!("// {what} {line}\n")).collect()
    };
    let lines = numbered(1..=80, "line");
    // More than a window shows.
    let notes = numbered(1..=95, "note number");
    write("a.txt", &format!("{lines}{function}{notes}"));
    git(
        &root,
        &[
            &["init", "-b", "main"],
            &["add", "."],
            &["commit", "-m", "Base"],
        ],
    );
    write("a.txt", &lines);
    let edited = function.replace("trim()", "trim_start()");
    write("b.txt", &format!("{lines}{edited}{notes}"));
    let mut driver = open_review(cx, &root);
    let mut ui = Ui::new(&mut driver);

    // What is only in another place now is told apart from what is new.
    ui.expect_text("doc.review.summary", "2 files, +180 −100, 100 moved")
        .unwrap();
    let gone = "doc.review.a.txt.gone.81";
    ui.expect_text(gone, "Moved to b.txt:81").unwrap();
    ui.click(gone).unwrap();
    ui.expect_focused("doc.review.b.txt.source").unwrap();
    ui.expect_text("status.position", "Ln 81, Col 1").unwrap();
    ui.expect_text("doc.review.b.txt.came.81", "Moved from a.txt:81")
        .unwrap();

    // The keyboard goes from a line to its other place and back. What is gone
    // is in view there, and the caret comes after it.
    ui.press_repeatedly("down", 2).unwrap();
    for is_split in [true, true, false] {
        ui.press("ctrl-alt-shift-m").unwrap();
        ui.expect_focused("doc.review.a.txt.source").unwrap();
        ui.expect_text("status.position", "Ln 81, Col 1").unwrap();
        ui.visible(gone).unwrap();
        if !is_split {
            ui.click("doc.review.sides").unwrap();
            ui.visible(gone).unwrap();
        }
        ui.press("ctrl-alt-shift-m").unwrap();
        ui.expect_focused("doc.review.b.txt.source").unwrap();
        ui.expect_text("status.position", "Ln 83, Col 5").unwrap();
    }

    // A line that the user edits is new.
    ui.type_text("// ").unwrap();
    ui.expect_text("doc.review.summary", "2 files, +180 −100, 99 moved")
        .unwrap();
    ui.press("ctrl-alt-pageup").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("ctrl-alt-shift-m").unwrap();
    ui.expect_text(
        "status.message",
        "The code at the caret is in no other place of the review",
    )
    .unwrap();

    // Lines that were typed above it and are not saved count as well.
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_focused("doc.review.b.txt.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press_repeatedly("enter", 3).unwrap();
    ui.press("ctrl-alt-pageup").unwrap();
    ui.expect_focused("doc.review.a.txt.source").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.press("ctrl-alt-shift-m").unwrap();
    ui.expect_focused("doc.review.b.txt.source").unwrap();
    ui.expect_text("status.position", "Ln 84, Col 1").unwrap();
}

#[gpui::test]
fn an_edit_in_many_places_is_shown_and_staged_once(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let calls = |name: &str| -> String {
        (1..=3)
            .map(|call| format!("let a{call} = {name}({call});\n{}", "\n".repeat(9)))
            .collect()
    };
    let write = |file: &str, text: &str| fs::write(root.join(file), text).unwrap();
    write("a.txt", &calls("first"));
    write("b.txt", &calls("first"));
    git(
        &root,
        &[
            &["init", "-b", "main"],
            &["add", "."],
            &["commit", "-m", "Base"],
        ],
    );
    write("a.txt", &calls("next"));
    write("b.txt", &format!("{}end\n", calls("next")));
    let mut driver = open_review(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let (a, b) = ("doc.review.a.txt", "doc.review.b.txt");

    // One of the six changes is shown, and what else is new.
    let (first, times) = (format!("{a}.change.1"), format!("{a}.change.1.times"));
    ui.expect_text(&times, "×6").unwrap();
    ui.expect_text("doc.review.place", "1 of 2 changes")
        .unwrap();
    let more = "first → next, 3 more times in 27 lines";
    ui.expect_text(&format!("{b}.hidden.1"), more).unwrap();

    // A click shows those that it stood for.
    ui.click(&format!("{a}.hidden.5")).unwrap();
    ui.expect_text(&times, "×4").unwrap();
    ui.expect_text("doc.review.place", "1 of 4 changes")
        .unwrap();

    // Staging the first one stages those that are still hidden.
    ui.click(&format!("{first}.stage")).unwrap();
    ui.expect_text(&format!("{first}.stage"), "staged").unwrap();
    ui.expect_text(&format!("{a}.change.2.stage"), "not staged")
        .unwrap();
    ui.scroll_at((800., 400.), 100).unwrap();
    ui.expect_text(&format!("{b}.stage"), "partly staged")
        .unwrap();
    let staged = || git_fixture(&root, &["show", ":b.txt"]).unwrap();
    ui.wait_for("the staged changes", |_| staged() == calls("next"))
        .unwrap();
}

#[gpui::test]
fn unchanged_callers_are_visited_and_edited_in_the_review(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let lines = |used: &str| -> String {
        (1..=60)
            .map(|line| match line {
                10 => "fn caller:\n".to_owned(),
                30 => format!("    {used}\n"),
                _ => format!("line {line}\n"),
            })
            .collect()
    };
    let write = |file: &str, text: &str| fs::write(root.join(file), text).unwrap();
    write("calls.txt", &lines("changed"));
    write("lib.txt", "fn changed\n1\n");
    write("other.txt", "1\n");
    git(
        &root,
        &[
            &["init", "-b", "main"],
            &["add", "."],
            &["commit", "-m", "Base"],
        ],
    );
    write("lib.txt", "fn changed\n2\n");
    write("other.txt", "2\n");
    let mut driver = open_review(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let (calls, lib) = ("doc.review.calls.txt", "doc.review.lib.txt");
    ui.expect_text("doc.review.summary", "2 files, +2 −2")
        .unwrap();
    ui.expect_absent(calls).unwrap();

    // The keyboard goes to the call in a file that did not change.
    ui.press("ctrl-f12").unwrap();
    ui.expect_text("doc.review.uses", "changed: 1 of 1 use")
        .unwrap();
    ui.expect_focused(&format!("{calls}.source")).unwrap();
    ui.expect_text(calls, "Unchanged +0 −0").unwrap();
    ui.expect_text(&format!("{calls}.uses"), "uses changed")
        .unwrap();
    ui.expect_absent(&format!("{calls}.stage")).unwrap();
    ui.expect_text("doc.review.summary", "2 files, +2 −2")
        .unwrap();
    let bar = format!("{calls}.use.30");
    let (line, caret) = (top(&mut ui, &bar), top(&mut ui, &format!("{calls}.caret")));
    assert!(
        (line - caret).abs() < 10.,
        "caret at {caret}, use at {line}"
    );

    // Between its lines and the line that names the caller nothing is shown. The row
    // that stands for the lines there names the caller, too.
    ui.visible(&format!("{calls}.hidden.1")).unwrap();
    let between = format!("{calls}.hidden.11");
    ui.expect_text(&between, "16 unchanged lines › fn caller")
        .unwrap();

    // It is one of the places that the keys for the changes go through.
    ui.press("ctrl-alt-k").unwrap();
    ui.expect_focused(&format!("{lib}.source")).unwrap();
    ui.expect_text("doc.review.uses", "changed: 1 use").unwrap();
    ui.press("ctrl-alt-j").unwrap();
    ui.expect_focused(&format!("{calls}.source")).unwrap();
    ui.press("ctrl-alt-j").unwrap();
    ui.expect_focused("doc.review.other.txt.source").unwrap();
    ui.press("ctrl-alt-k").unwrap();

    // What the user types there is a change like any other, and stays.
    ui.press("end").unwrap();
    ui.type_text("(2)").unwrap();
    ui.expect_text(calls, "Modified +1 −1 unsaved").unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_text("doc.review.summary", "3 files, +3 −3")
        .unwrap();
    ui.click("doc.review.hide-uses").unwrap();
    ui.expect_absent("doc.review.uses").unwrap();
    ui.expect_absent(&format!("{calls}.uses")).unwrap();
    ui.expect_text(calls, "Modified +1 −1").unwrap();
    assert_eq!(
        fs::read_to_string(root.join("calls.txt")).unwrap(),
        lines("changed(2)")
    );
}

#[gpui::test]
fn changes_that_no_test_runs_are_found_in_the_review(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let write = |file: &str, text: &str| fs::write(root.join(file), text).unwrap();
    for package in ["app", "core", "docs"] {
        fs::create_dir(root.join(package)).unwrap();
        write(&format!("{package}/build"), "");
    }
    write("lock", "1\n");
    // The folder gets a project file when it is opened.
    write(".gitignore", ".retrowork/\n");
    write("core/lib.txt", "start\nmissed before\nend\n");
    write("core/other.txt", "other\n");
    git(
        &root,
        &[
            &["init", "-b", "main"],
            &["add", "."],
            &["commit", "-m", "Base"],
        ],
    );
    write(
        "core/lib.txt",
        "start\ntested\nmissed 1\nmissed 2\nmissed before\nend\nmissed 3\n",
    );
    write("core/other.txt", "other\nmissed 4\n");
    let mut driver = open_review(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let lib = |rest: &str| format!("doc.review.core/lib.txt{rest}");
    let other = "doc.review.core/other.txt.source";
    ui.expect_text("doc.review.summary", "2 files, +5 −0")
        .unwrap();
    ui.expect_absent("doc.review.test").unwrap();
    ui.press("ctrl-o").unwrap();
    ui.choose_folder(root.to_str()).unwrap();

    // No test of `docs` can run what changed in `core`.
    ui.click("doc.review.test").unwrap();
    let done = |ui: &mut Ui<'_>, what: &str| {
        ui.expect_text_contains("status.message", &format!("{what}: succeeded"))
            .unwrap();
    };
    done(&mut ui, "Test app, core");

    // Before the tests were measured nothing is known. Lines that did not
    // change do not count.
    ui.expect_absent("doc.review.coverage").unwrap();
    ui.click("doc.review.measure").unwrap();
    ui.expect_text("doc.review.coverage", "1 of 5 lines covered")
        .unwrap();
    ui.expect_text(&lib(".coverage"), "3 uncovered").unwrap();
    ui.expect_text(&lib(".covered.2"), "1 line").unwrap();
    ui.expect_text(&lib(".uncovered.3"), "2 lines").unwrap();
    ui.visible(&lib(".uncovered.7")).unwrap();
    ui.expect_absent(&lib(".uncovered.5")).unwrap();

    // One key goes from one place without a test to the next one.
    let place = |ui: &mut Ui<'_>, place, file: &str, line| {
        ui.expect_text("status.message", &format!("Uncovered change {place} of 3"))
            .unwrap();
        ui.expect_focused(file).unwrap();
        ui.expect_text("status.position", &format!("Ln {line}, Col 1"))
            .unwrap();
    };
    ui.press("alt-shift-f8").unwrap();
    place(&mut ui, 1, &lib(".source"), 3);
    ui.press("alt-shift-f8").unwrap();
    place(&mut ui, 2, &lib(".source"), 7);
    ui.press("alt-shift-f8").unwrap();
    place(&mut ui, 3, other, 2);
    ui.press("alt-shift-f8").unwrap();
    place(&mut ui, 1, &lib(".source"), 3);
    ui.press("alt-shift-f7").unwrap();
    place(&mut ui, 3, other, 2);
    ui.click("doc.review.coverage").unwrap();
    place(&mut ui, 1, &lib(".source"), 3);

    // An edited line has to be measured again. The others keep their marks.
    ui.type_text("now ").unwrap();
    ui.expect_text("doc.review.coverage", "1 of 4 lines covered")
        .unwrap();
    ui.expect_text(&lib(".uncovered.4"), "1 line").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.review.coverage", "1 of 5 lines covered")
        .unwrap();
    ui.press("shift-end").unwrap();
    ui.type_text("tested").unwrap();
    ui.click("doc.review.measure").unwrap();
    ui.expect_text("doc.review.coverage", "2 of 5 lines covered")
        .unwrap();
    ui.expect_text(&lib(".covered.2"), "2 lines").unwrap();

    // No test fails without two of the changes.
    ui.expect_absent("doc.review.unnoticed").unwrap();
    ui.click("doc.review.try").unwrap();
    // The tests run four times, each time in a sandbox of its own.
    ui.allowing(Duration::from_secs(60), |ui| {
        ui.expect_text("doc.review.unnoticed", "2 unnoticed")
    })
    .unwrap();
    ui.expect_text("status.message", "No test notices 2 of 3 changes")
        .unwrap();
    ui.expect_text(
        &lib(".change.1.tried"),
        "runs_a_tested_line fails without this change",
    )
    .unwrap();
    ui.expect_text(&lib(".change.2.tried"), "No test fails without this change")
        .unwrap();
    ui.click("doc.review.unnoticed").unwrap();
    ui.expect_text("status.message", "Unnoticed change 1 of 2")
        .unwrap();
    ui.expect_text("status.position", "Ln 7, Col 1").unwrap();
    // The key goes to the lines that no test runs as well.
    ui.press("alt-shift-f8").unwrap();
    ui.expect_text("status.message", "Uncovered change 3 of 3")
        .unwrap();
    ui.expect_focused(other).unwrap();
    ui.type_text("now ").unwrap();
    ui.expect_text("doc.review.unnoticed", "1 unnoticed")
        .unwrap();
    ui.expect_absent("doc.review.core/other.txt.change.1.tried")
        .unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.review.unnoticed", "2 unnoticed")
        .unwrap();

    // Every package is built with what the lock file names.
    write("lock", "2\n");
    ui.expect_text("doc.review.summary", "3 files, +6 −1")
        .unwrap();
    ui.press("alt-shift-f6").unwrap();
    done(&mut ui, "Test app, core, docs");
}

#[gpui::test]
fn a_review_shows_and_hides_what_the_user_asks_for(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root, None);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.review.place", "1 of 4 changes")
        .unwrap();

    // The wheel scrolls through all files.
    let other = "doc.review.other.txt";
    ui.expect_absent(other).unwrap();
    ui.scroll_at((800., 400.), 100).unwrap();
    ui.visible(other).unwrap();

    ui.press("ctrl-alt-pagedown").unwrap();
    let hidden = id(".hidden.9");
    ui.expect_text_contains(FILE, "Modified").unwrap();
    ui.click(&hidden).unwrap();
    ui.expect_absent(&hidden).unwrap();
    ui.click("doc.review.unchanged").unwrap();
    ui.expect_absent(&id(".hidden.44")).unwrap();
    ui.click("doc.review.unchanged").unwrap();
    ui.visible(&hidden).unwrap();

    // A line that is only moved to the right is a change until those are left out.
    ui.press("ctrl-home").unwrap();
    ui.type_text("  ").unwrap();
    ui.expect_text_contains("doc.review.place", "of 5 changes")
        .unwrap();
    ui.click("doc.review.whitespace").unwrap();
    ui.expect_text_contains("doc.review.place", "4 changes")
        .unwrap();
    ui.press("ctrl-z").unwrap();
    ui.click("doc.review.whitespace").unwrap();

    // In one column the old lines have no editor of their own. The choice is for all
    // reviews. The menu of the review opens from the one of Git.
    ui.click("doc.review.sides").unwrap();
    ui.expect_absent(&id(".old")).unwrap();
    let settings = ui.read_file(".git/retrowork.toml").unwrap();
    assert!(settings.contains("side-by-side = \"never\""), "{settings}");
    ui.click("menu.git").unwrap();
    ui.point_at("menu.review").unwrap();
    ui.click("menu.review.toggle-sides").unwrap();
    ui.visible(&id(".old")).unwrap();

    // A collapsed file stays so while the user goes past it.
    ui.click(&id(".toggle")).unwrap();
    ui.expect_absent(&hidden).unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_focused("doc.review.other.txt.source").unwrap();
    ui.press("ctrl-alt-pageup").unwrap();
    ui.expect_selected(FILE, true).unwrap();
    ui.expect_absent(&hidden).unwrap();
    ui.press("ctrl-alt-x").unwrap();
    ui.visible(&hidden).unwrap();
    ui.expect_focused(&id(".source")).unwrap();
    ui.press("ctrl-alt-x").unwrap();
    ui.expect_absent(&hidden).unwrap();
    ui.click(&id(".toggle")).unwrap();
    ui.visible(&hidden).unwrap();

    // The file on its own, and back to where it was by closing its tab.
    ui.click(&id(".open")).unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.expect_focused(&id(".source")).unwrap();

    // The menu of another file is about that one, and so is the status bar.
    ui.press("ctrl-end").unwrap();
    ui.scroll_at((800., 400.), 100).unwrap();
    let text = ui.visible(&format!("{other}.source")).unwrap();
    let text = text.visible.unwrap();
    ui.right_click_at(text.x + 30., text.y + 8.).unwrap();
    ui.visible("context.editor.copy").unwrap();
    ui.expect_text_contains("status.position", "Ln 1,").unwrap();
}

#[gpui::test]
fn a_branch_is_reviewed_until_nothing_is_left(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root, Some("topic"));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.review.base", "main").unwrap();
    ui.expect_text("doc.review.summary", "0 of 3 files reviewed, +62 −3")
        .unwrap();
    ui.press("ctrl-alt-g").unwrap();
    let place = format!("file:{}", root.display());
    let listed = |file: &str| {
        let length = place.len();
        format!("view.git.changes.node.review/change:{length}:{place}:file:{file}.check")
    };
    ui.expect_text(&listed("list.txt"), "off").unwrap();

    // One change with a shortcut, which goes on to the next one, and that with
    // a click. The file is out of the way then.
    let added = "doc.review.added.txt";
    ui.click(&format!("{added}.toggle")).unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_focused(&id(".source")).unwrap();
    ui.expect_text(&id(".change.1.stage"), "not reviewed")
        .unwrap();
    ui.press("ctrl-alt-a").unwrap();
    ui.expect_text(&id(".change.1.stage"), "reviewed").unwrap();
    ui.expect_text(&id(".stage"), "partly reviewed").unwrap();
    ui.expect_text(&listed("list.txt"), "partly").unwrap();
    ui.expect_text("doc.review.place", "3 of 4 changes")
        .unwrap();
    ui.click(&id(".change.2.stage")).unwrap();
    ui.expect_text(&id(".stage"), "reviewed").unwrap();
    ui.expect_absent(&id(".old")).unwrap();
    ui.expect_text("doc.review.summary", "1 of 3 files reviewed, +62 −3")
        .unwrap();

    // What is left may be in a file that the user collapsed.
    ui.press("ctrl-alt-j").unwrap();
    let other = "doc.review.other.txt";
    ui.expect_focused(&format!("{other}.source")).unwrap();
    ui.press("ctrl-alt-a").unwrap();
    ui.expect_text("doc.review.summary", "2 of 3 files reviewed, +62 −3")
        .unwrap();
    ui.expect_focused(&format!("{added}.source")).unwrap();

    // A later edit is new, and shows alone when the reviewed changes are hidden.
    ui.press("ctrl-alt-pageup").unwrap();
    ui.click(&format!("{other}.toggle")).unwrap();
    ui.click(&format!("{other}.source")).unwrap();
    ui.type_text("new ").unwrap();
    ui.expect_text(&format!("{other}.stage"), "partly reviewed")
        .unwrap();
    ui.click("doc.review.reviewed").unwrap();
    ui.expect_absent(FILE).unwrap();
    ui.expect_text_contains(other, "Modified +1 −1").unwrap();
    ui.expect_text("doc.review.summary", "1 of 3 files reviewed, +61 −1")
        .unwrap();
    ui.press("ctrl-alt-a").unwrap();
    ui.expect_absent(other).unwrap();
    ui.expect_absent(&listed("other.txt")).unwrap();
    ui.click(&listed("added.txt")).unwrap();
    ui.expect_text("doc.review.summary", "3 of 3 files reviewed, +0 −0")
        .unwrap();
    ui.click("doc.review.reviewed").unwrap();
    ui.visible(FILE).unwrap();

    // Any other revision from the dialog, which closes once it was looked up.
    ui.click("doc.review.base").unwrap();
    ui.click("doc.review.base.choose").unwrap();
    ui.expect_focused("view.git.compare.input").unwrap();
    ui.type_text("HEAD").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent("view.git.compare.input").unwrap();
    ui.expect_text_contains("doc.review.base", " Topic")
        .unwrap();
    ui.expect_text("doc.review.summary", "0 of 1 file reviewed, +1 −1")
        .unwrap();
}

#[gpui::test]
fn a_branch_is_reviewed_commit_by_commit(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root, Some("topic"));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.review.summary", "0 of 3 files reviewed, +62 −3")
        .unwrap();
    // The second commit changes a line again that the first one changed.
    let list = root.join("list.txt");
    let text = fs::read_to_string(&list).unwrap();
    fs::write(&list, text.replace("line 10\n", "line ten\n")).unwrap();
    fs::write(root.join("other.txt"), "one\nII\n").unwrap();
    git(&root, &[&["commit", "-a", "-m", "Numbers"]]);
    ui.expect_text("doc.review.summary", "0 of 3 files reviewed, +63 −4")
        .unwrap();
    ui.expect_absent("doc.review.next-base").unwrap();

    ui.press("ctrl-alt-n").unwrap();
    ui.expect_text("doc.review.base", "Commit 1 of 2: Topic")
        .unwrap();
    ui.expect_text("doc.review.summary", "0 of 3 files reviewed, +61 −3")
        .unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_focused(&id(".source")).unwrap();
    // Another line stands in the place of the one that it took out there.
    ui.expect_text("doc.review.other.txt", "Modified +0 −1")
        .unwrap();
    ui.click(&id(".stage")).unwrap();
    ui.expect_text("doc.review.summary", "1 of 3 files reviewed, +61 −3")
        .unwrap();

    // The user goes on at the first change. The files are the present ones,
    // open for edits.
    ui.click("doc.review.next-base").unwrap();
    ui.expect_text("doc.review.base", "Commit 2 of 2: Numbers")
        .unwrap();
    ui.expect_text("doc.review.summary", "0 of 2 files reviewed, +2 −2")
        .unwrap();
    ui.expect_text(&id(".source"), "line ten").unwrap();
    ui.click(&id(".source")).unwrap();
    ui.type_text("new ").unwrap();
    ui.expect_text_contains(FILE, "unsaved").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text(FILE, "Modified +1 −1").unwrap();
    ui.click(&id(".stage")).unwrap();
    ui.expect_text("doc.review.summary", "1 of 2 files reviewed, +2 −2")
        .unwrap();

    // What was marked in the commits is marked in the whole branch.
    ui.click("doc.review.base").unwrap();
    ui.click("doc.review.base.branch:refs/heads/main").unwrap();
    ui.expect_text("doc.review.summary", "1 of 3 files reviewed, +63 −4")
        .unwrap();
}

#[gpui::test]
fn a_commit_from_the_history_is_reviewed(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root, Some("topic"));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.review.base", "main").unwrap();
    fs::write(root.join("other.txt"), "one\nII\n").unwrap();
    git(&root, &[&["commit", "-a", "-m", "Numbers"]]);

    // The list has the keyboard. Enter goes on in the review.
    ui.press("ctrl-alt-y").unwrap();
    let summary = "view.git.history.summary";
    ui.expect_text(summary, "3 commits").unwrap();
    let text = "view.git.history.text";
    ui.expect_text_contains(text, "1 file changed +1 −1")
        .unwrap();
    ui.press("down").unwrap();
    ui.expect_text_contains(text, "3 files changed +62 −3")
        .unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("doc.review.base", "Commit 1 of 2: Topic")
        .unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_focused(&id(".source")).unwrap();

    // A search starts from the list and goes back to it.
    ui.press("ctrl-alt-y").unwrap();
    ui.expect_text(summary, "3 commits").unwrap();
    ui.press("ctrl-f").unwrap();
    ui.expect_focused("view.git.history.field.query").unwrap();
    ui.type_text("numbers").unwrap();
    ui.expect_text(summary, "1 commit").unwrap();
    ui.press("enter").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("doc.review.base", "Commit 2 of 2: Numbers")
        .unwrap();

    // The lines of an editor have a history of their own.
    let other = "doc.review.other.txt.source";
    ui.click(other).unwrap();
    ui.press("ctrl-end").unwrap();
    ui.press("up").unwrap();
    ui.right_click(other).unwrap();
    ui.click("context.editor.line-history").unwrap();
    ui.expect_text("view.git.history.field.about", "Line 2 of other.txt")
        .unwrap();
    ui.expect_text(summary, "3 commits").unwrap();
    ui.expect_text_contains(text, "+II").unwrap();
}
