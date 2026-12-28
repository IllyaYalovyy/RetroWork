//! The conflicts that a merge, a rebase or the like left to the user: where they are,
//! how to get from one to the next and to decide them, and the colours of both sides
//! in the editor.

use std::ops::Range;

use retrowork_platform::{
    BarModel, CommandDefinition, InputAction, LineCommand, LineEdit, MenuContext, Question,
    changes::{Conflict, Version, conflicts},
    counted,
    document_session::LineTint,
    review::{ReviewFile, ReviewMerge, left_to_merge},
};

use super::{
    changes::Change,
    review::{open_review, target},
    *,
};
use crate::{
    coverage::neighbor,
    git::{
        merge::{InProgress, Merge, Unmerged},
        mutation::{self, Found, Target},
    },
};

const NEXT: &str = "git.next-conflict";
const PREVIOUS: &str = "git.previous-conflict";
/// The menu of these commands, which opens from the Git menu.
const MENU: &str = "conflicts";

/// The commands that decide the conflicts at the caret, with their shortcuts.
const TAKE: [(&str, &str, &str, Version); 3] = [
    ("git.take-ours", "Take Ours", "ctrl-alt-1", Version::Ours),
    (
        "git.take-theirs",
        "Take Theirs",
        "ctrl-alt-2",
        Version::Theirs,
    ),
    ("git.take-both", "Take Both", "ctrl-alt-3", Version::Both),
];

const NO_MERGE: &str = "There are no files with conflicts";

/// The conflicts in an open file, as its editor shows them.
struct Shown {
    file: PathBuf,
    revision: u64,
    lines: Vec<Range<usize>>,
}

/// Where the user went last with a command that goes to a conflict. A file without
/// an editor cannot get the caret.
struct Visited {
    caret: Option<(DocumentId, usize)>,
    place: (PathBuf, usize),
}

#[derive(Default)]
pub(super) struct Conflicts {
    shown: RefCell<BTreeMap<DocumentId, Shown>>,
    visited: RefCell<Option<Visited>>,
}

/// The colours of both sides. The markers beside a side stand out more.
fn tints(conflict: &Conflict) -> [LineTint; 4] {
    let Conflict {
        lines,
        ours,
        theirs,
        ..
    } = conflict;
    let tint = |lines, tone, strong| LineTint {
        lines,
        tone,
        strong,
    };
    [
        tint(lines.start..ours.start, Tone::Info, true),
        tint(ours.clone(), Tone::Info, false),
        tint(theirs.clone(), Tone::Warning, false),
        tint(theirs.end..lines.end, Tone::Warning, true),
    ]
}

/// What the review shows of a merge.
pub(super) fn review_merge(merge: &Merge) -> ReviewMerge {
    let ends = |name| merge.operation.map(|_| CommandId::literal(name));
    ReviewMerge {
        title: merge.title.clone(),
        sides: merge.sides.clone(),
        settle: TAKE.map(|(command, ..)| CommandId::literal(command)),
        next: CommandId::literal(NEXT),
        proceed: ends(sync::CONTINUE),
        abort: ends(sync::ABORT),
    }
}

impl Git {
    pub(super) fn contribute_conflicts(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let menu = MenuId::literal(MENU);
        cx.submenu(menu.clone(), "Conflicts", MenuId::literal(MENU_GIT), 550)?;
        let walks = [
            (NEXT, "Next Conflict", "f7", true),
            (PREVIOUS, "Previous Conflict", "shift-f7", false),
        ];
        for (order, (id, title, chord, forward)) in (0..).zip(walks) {
            let command = CommandId::literal(id);
            let (git, available) = (self.clone(), self.clone());
            let definition = CommandDefinition::new(command.clone(), title, move |cx| {
                git.go_to_conflict(forward, cx)
            });
            cx.register_command(
                definition
                    .available_when(move |shell, _, _| {
                        let (_, merge) = available.merge_to_end(shell)?;
                        (merge.unresolved().next()).map_or_else(|| Err(NO_MERGE.into()), |_| Ok(()))
                    })
                    .hide_when_unavailable(),
            )?;
            cx.menu_item(menu.clone(), item(id), title, command.clone(), None, order)?;
            cx.key_binding(chord, command.clone(), None)?;
            cx.command_keywords(&command, &["merge", "resolve"])?;
        }
        for (order, (id, title, chord, version)) in (100..).zip(TAKE) {
            let command = CommandId::literal(id);
            let (available, relevant) = (self.clone(), self.clone());
            let definition = CommandDefinition::new(command.clone(), title, move |cx| {
                let settle = LineCommand::Edit(LineEdit::Settle(version));
                cx.shell.request_line_command(settle);
                Ok(())
            });
            cx.register_command(
                definition
                    .available_when(move |shell, _, _| available.at_conflict(shell))
                    .relevant_when(move |shell, _| {
                        let active = shell.active_document();
                        active.is_some_and(|document| relevant.has_conflicts(document.id))
                    }),
            )?;
            cx.menu_item(menu.clone(), item(id), title, command.clone(), None, order)?;
            let editor = MenuContext::Editor;
            cx.context_menu_item(editor, item(id), title, command.clone(), None, order + 200)?;
            cx.key_binding(chord, command.clone(), None)?;
            cx.command_keywords(&command, &["conflict", "merge", "resolve", "accept"])?;
        }
        Ok(())
    }

    /// What Git left to the user in the worktree at `root`, which may be known from
    /// its review only.
    pub(super) fn merge_in(&self, root: &Path) -> Result<Option<Arc<Merge>>, String> {
        if let Some(merge) = self.repositories.borrow().merges.get(root) {
            return merge.clone();
        }
        let read = self.review_of(root).and_then(|review| review.merge());
        read.ok_or_else(|| "Waiting for Git repository state".into())
    }

    /// The merge that a command is about: that in the review in front, in the active
    /// project, or in the worktree chosen in Changes.
    pub(super) fn merge_to_end(&self, shell: &Shell) -> Result<(PathBuf, Arc<Merge>), String> {
        let review = self.front_review(shell).map(|review| review.root.clone());
        let roots = [review, self.sync_root().ok(), self.commit_root()];
        (roots.into_iter().flatten())
            .find_map(|root| {
                let merge = self.merge_in(&root).ok()??;
                Some((root, merge))
            })
            .ok_or_else(|| NO_MERGE.into())
    }

    /// The part that a merge has in the file at `path`, unless that is resolved.
    fn unmerged<T>(&self, path: &Path, read: impl FnOnce(&Unmerged) -> T) -> Option<T> {
        let (root, file) = self.place_in_worktree(path)?;
        let merge = self.merge_in(&root).ok()??;
        let file = merge.files.get(&file)?;
        (file.resolved != Staged::Yes).then(|| read(file))
    }

    /// Finds the conflicts in the open files that Git could not merge, and colours
    /// both sides of them.
    pub(super) fn follow_conflicts(&self, cx: &mut CommandContext<'_>) {
        let mut shown = self.conflicts.shown.borrow_mut();
        let is_merging = |merge: &Result<Option<_>, _>| matches!(merge, Ok(Some(_)));
        if shown.is_empty()
            && !(self.repositories.borrow().merges.values()).any(is_merging)
            && (self.reviews.list().iter()).all(|review| !matches!(review.merge(), Some(Some(_))))
        {
            return;
        }
        let open: Vec<_> = (cx.shell.documents().iter())
            .filter_map(|document| {
                let (file, session) = (document.backing_file()?, document.provider.session()?);
                Some((document.id, file.to_owned(), session))
            })
            .collect();
        let mut before = std::mem::take(&mut *shown);
        for (document, file, session) in open {
            let (known, revision) = (before.remove(&document), session.revision());
            if self.unmerged(&file, |_| ()).is_none() {
                if known.is_some() {
                    let _ = cx.set_line_tints(document, revision, Vec::new());
                }
                continue;
            }
            let is_same = |known: &Shown| known.revision == revision && known.file == file;
            let known = known.filter(is_same).unwrap_or_else(|| {
                let found = conflicts(&session.text().to_string());
                let lines = found.iter().flat_map(tints).collect();
                let _ = cx.set_line_tints(document, revision, lines);
                Shown {
                    file,
                    revision,
                    lines: found.into_iter().map(|conflict| conflict.lines).collect(),
                }
            });
            shown.insert(document, known);
        }
    }

    fn has_conflicts(&self, document: DocumentId) -> bool {
        self.conflicts.shown.borrow().contains_key(&document)
    }

    /// Whether the caret or the selection touches a conflict of the active document.
    fn at_conflict(&self, shell: &Shell) -> Result<(), String> {
        let shown = self.conflicts.shown.borrow();
        let document = shell
            .active_document()
            .filter(|document| shown.contains_key(&document.id));
        let document = document.ok_or(NO_MERGE)?;
        let session = document.provider.session().ok_or(NO_MERGE)?;
        let caret = session.cursor().line - 1;
        let rows = session.selected_rows().unwrap_or(caret..caret + 1);
        (shown[&document.id].lines.iter())
            .any(|lines| lines.start < rows.end && rows.start < lines.end)
            .then_some(())
            .ok_or_else(|| "There is no conflict at the caret".into())
    }

    /// The lines of the conflicts in a file that Git could not merge, as its editor
    /// shows them if it is open.
    pub(super) fn conflicts_in(&self, path: &Path, file: &Unmerged) -> Vec<Range<usize>> {
        let shown = self.conflicts.shown.borrow();
        let open = shown.values().find(|shown| shown.file == path);
        open.map_or_else(|| file.conflicts.clone(), |open| open.lines.clone())
    }

    /// How many files and conflicts are left to decide in the worktree at `root`, once
    /// what the checkboxes in Changes ask for is done.
    pub(super) fn left(&self, root: &Path, merge: &Merge) -> (usize, usize) {
        let wishes = self.wishes.borrow();
        let left =
            (merge.files.iter()).filter(|(path, file)| !wishes.is_resolved(root, path, file));
        left.fold((0, 0), |(files, conflicts), (path, file)| {
            let lines = self.conflicts_in(&root.join(path), file);
            (files + 1, conflicts + lines.len())
        })
    }

    /// Says what the user has to decide before `change` can be staged, if anything. A
    /// file of which one side is to be taken is not decided along with other files.
    pub(super) fn undecided(&self, change: &Change, is_alone: bool) -> Option<String> {
        let file = change.merged.as_ref()?;
        let count = self.conflicts_in(&change.file(), file).len();
        let path = change.path.display();
        if file.is_whole && !is_alone {
            return Some(format!("Take one side of {path} first"));
        }
        conflicts_first(count, &path.to_string())
    }

    /// Goes to the conflict after the caret or to the one before it, also in another
    /// file. A file of which one side is taken as a whole counts as one.
    fn go_to_conflict(
        &self,
        forward: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (root, merge) = self.merge_to_end(cx.shell).map_err(CommandError::failed)?;
        let mut files: Vec<_> = merge.unresolved().collect();
        if let Some(review) = self.review_of(&root) {
            // They have the order there that the user reads them in.
            let model = review.model();
            files.sort_by_key(|(path, _)| {
                let id = navigation::file_id(path);
                model.files.iter().position(|file| file.id == id)
            });
        }
        let mut places = Vec::new();
        for (index, (path, file)) in files.iter().enumerate() {
            let lines = self.conflicts_in(&root.join(path), file);
            if lines.is_empty() {
                places.push(((index, 0), None));
            }
            places.extend(
                lines
                    .iter()
                    .map(|lines| ((index, lines.start), Some(lines.start))),
            );
        }
        let index_of = |path: &Path| files.iter().position(|(file, _)| *file == path);
        let active = cx.shell.active_document();
        let caret = active.and_then(|document| {
            let line = cx.shell.cursor(document.id)?.line.checked_sub(1)?;
            Some((document.id, line))
        });
        let visited = self.conflicts.visited.borrow_mut().take();
        let here = match visited.filter(|visited| visited.caret == caret) {
            Some(Visited { place, .. }) => index_of(&place.0).map(|index| (index, place.1)),
            None => active.and_then(|document| {
                let path = document.backing_file()?.strip_prefix(&root).ok()?;
                Some((index_of(path)?, caret?.1))
            }),
        };
        let side =
            |(_, (place, _)): &(usize, &((usize, usize), Option<usize>))| Some(*place).cmp(&here);
        let (at, ((index, start), line)) = neighbor(places.iter().enumerate(), side, forward)
            .ok_or_else(|| CommandError::failed(NO_MERGE))?;
        let path = files[*index].0;
        let file = root.join(path);
        let is_in_tab = active.is_some_and(|document| document.backing_file() == Some(&*file))
            && self.front_review(cx.shell).is_none();
        match line {
            Some(line) if is_in_tab => {
                let point = retrowork_platform::TextPoint {
                    line: line + 1,
                    column: 1,
                };
                retrowork_editor::open_source(cx.shell, &file, point);
            }
            _ => {
                if line.is_none() {
                    let place = (path.clone(), *start);
                    *self.conflicts.visited.borrow_mut() = Some(Visited { caret, place });
                }
                open_review(cx.shell, &root, Some(path), *line);
            }
        }
        cx.shell
            .set_status(format!("Conflict {} of {}", at + 1, places.len()));
        Ok(())
    }

    /// What is left of the merge in the worktree that Changes is about, and how to go
    /// on with it.
    pub(super) fn merge_bar(&self) -> Option<BarModel> {
        let root = self.commit_root()?;
        let merge = self.merge_in(&root).ok()??;
        merge.operation?;
        let left = self.left(&root, &merge);
        // The view is narrow, and its rows tell the rest.
        let summary = match left {
            (0, _) => "All resolved".to_owned(),
            (files, 0) => left_to_merge(files, 0),
            (_, conflicts) => format!("{} left", counted(conflicts, "conflict")),
        };
        let is_idle = self.idle().is_ok();
        let action = |id, label: &str, enabled| InputAction {
            id,
            label: label.into(),
            enabled,
        };
        Some(BarModel {
            actions: vec![
                action(sync::CONTINUE, "Continue", is_idle && left.0 == 0),
                action(sync::ABORT, "Abort…", is_idle),
            ],
            summary: Some(summary),
            ..BarModel::default()
        })
    }

    /// Makes a file that Git could not merge what one side has, which may be no file.
    /// A file that only one side has stays as it is now, with what the user changed.
    /// Work that is lost otherwise is asked about first. A file that is decided already
    /// is refused.
    pub(super) fn settle(
        &self,
        review: &review::Review,
        file: &ReviewFile,
        theirs: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let merged = (file.merged.as_ref())
            .ok_or_else(|| CommandError::failed("The file has no conflicts"))?;
        let [ours_has, theirs_has] = merged.has_file;
        let has_file = if theirs { theirs_has } else { ours_has };
        let is_open = file.state == Staged::No;
        if is_open && has_file && ours_has != theirs_has && file.file.symlink_metadata().is_ok() {
            return self.resolve(review, file, cx);
        }
        let mut target = target(review, file, false)?;
        target.kind = Kind::Conflicted;
        let request = target.clone();
        self.work(
            move || {
                let found = Found::read(&request)?;
                let has_file = found.side_has_file(theirs)?;
                Ok((mutation::is_as_merged(&request)?, has_file, found))
            },
            move |git, result, cx| {
                git.actions.busy.set(false);
                let done = match result {
                    Ok((true, _, found)) => git.write_side(target, theirs, found, cx),
                    Ok((false, has_file, found)) => {
                        ask_to_replace(target, theirs, has_file, found, cx)
                    }
                    Err(error) => Err(CommandError::failed(error)),
                };
                if let Err(error) = done {
                    cx.shell.report_failure(error.to_string());
                    git.refresh_after_write(cx);
                }
            },
        )
    }

    fn write_side(
        &self,
        target: Target,
        theirs: bool,
        found: Found,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let task = self.actions.write_task.clone();
        let write = {
            let target = target.clone();
            move || mutation::settle(&task, &target, theirs, &found).map(|()| "Resolved the file")
        };
        self.write_file(&target, write, cx)
    }
}

/// Asks whether to lose what the user changed in a file since Git could not merge it.
fn ask_to_replace(
    target: Target,
    theirs: bool,
    has_file: bool,
    found: Found,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let path = target.path.display();
    let (title, detail, agree) = if has_file {
        let detail = format!("Replace {path}? What you changed in it is lost.");
        ("Replace File", detail, "Replace")
    } else {
        let detail = format!("Delete {path}? What you changed in it is lost.");
        ("Delete File", detail, "Delete")
    };
    cx.confirm_action(
        Question {
            kind: "git-settle",
            title: title.into(),
            detail,
            agree,
            enter: retrowork_platform::Answer::Cancel,
        },
        move |cx| Git::service(cx)?.write_side(target, theirs, found, cx),
    )
    .map_err(CommandError::failed)
}

/// Asks for the conflicts that are left in the file `path`, if there are any.
pub(super) fn conflicts_first(count: usize, path: &str) -> Option<String> {
    (count > 0).then(|| format!("Decide the {} in {path} first", counted(count, "conflict")))
}

/// The name of a menu item for the command `id`.
fn item(id: &'static str) -> &'static str {
    id.trim_start_matches("git.")
}

/// Why an operation cannot start while files wait for the user.
pub(super) fn refusal(merge: &Merge) -> String {
    match merge.operation {
        Some(operation) => format!("Continue or abort the {} first", operation.name()),
        None => "Resolve the files with conflicts first".into(),
    }
}

/// Whether the message of a commit can be the one that Git prepared.
pub(super) fn prepared_message(merge: &Merge) -> Option<&str> {
    (merge.operation.filter(|operation| operation.has_message())).and(merge.message.as_deref())
}

/// Whether a commit ends the merge.
pub(super) fn is_ended_by_commit(merge: &Merge) -> bool {
    merge.operation == Some(InProgress::Merge)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_platform::{
        Platform, TextPoint, ViewTarget,
        document_session::DocumentSession,
        review::{ReviewEvent, ReviewModel},
    };

    use super::{
        super::tests::{await_git, changes_rows, platform, send},
        *,
    };
    use crate::git::repository::tests::{git, init, stopped_git};

    /// A repository in which both sides changed `one.txt` and `two.txt`.
    struct Fixture {
        platform: Platform,
        root: PathBuf,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        /// Has `topic` checked out. Its two commits change the lines that the last
        /// commit of `main` changed, too.
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            init(&root);
            for (key, value) in [
                ("user.name", "Fixture"),
                ("user.email", "fixture@example.invalid"),
                ("commit.gpgsign", "false"),
                ("core.hooksPath", ".git/hooks"),
            ] {
                git(&root, &["config", key, value]);
            }
            let commit = |subject: &str, one: &str, two: &str| {
                fs::write(root.join("one.txt"), format!("{one}\na\nb\nc\nd\n{one}\n")).unwrap();
                fs::write(root.join("two.txt"), format!("{two}\n")).unwrap();
                git(&root, &["add", "."]);
                git(&root, &["commit", "-m", subject]);
            };
            commit("Base", "base", "base");
            git(&root, &["switch", "-c", "topic"]);
            commit("First", "first", "base");
            commit("Second", "first", "second");
            git(&root, &["switch", "main"]);
            commit("Main", "main", "main");
            git(&root, &["switch", "topic"]);
            Self {
                platform: platform(),
                root,
                _directory: directory,
            }
        }

        /// Opens the folder as a project, and waits until Git was read.
        fn open_project(&mut self) {
            let folder = serde_json::json!({ "directory": self.root });
            let open = CommandId::literal(crate::COMMAND_OPEN);
            self.platform.execute(&open, Some(&folder)).unwrap();
            await_git(&mut self.platform, |platform| {
                let fetch = CommandId::literal("git.fetch");
                platform.command_disabled_reason(&fetch, None).is_none()
            });
        }

        fn execute(&mut self, command: &'static str) -> Result<(), CommandError> {
            let done = self.platform.execute(&CommandId::literal(command), None);
            self.platform.flush_requests().unwrap();
            done
        }

        fn refusal(&self, command: &'static str) -> Option<String> {
            (self.platform).command_disabled_reason(&CommandId::literal(command), None)
        }

        /// The review in front, once it shows what `ready` waits for.
        fn review(
            &mut self,
            ready: impl Fn(&ReviewModel) -> bool,
        ) -> (DocumentId, Rc<ReviewModel>) {
            let review = |platform: &Platform| {
                let front = platform.shell().front_document()?;
                match platform.document_content(front.id)? {
                    ViewContent::Review(model) => ready(&model).then_some((front.id, model)),
                    _ => None,
                }
            };
            await_git(&mut self.platform, |platform| review(platform).is_some());
            review(&self.platform).unwrap()
        }

        /// Waits until the review in front goes to the file `name`, and returns how
        /// often it went to a place.
        fn await_visit(&mut self, name: &str, after: u64) -> u64 {
            let file = navigation::file_id(Path::new(name));
            let visit = |model: &ReviewModel| {
                let place = model.reveal.as_ref()?;
                (place.number > after && place.file == file).then_some(place.number)
            };
            let (_, model) = self.review(|model| visit(model).is_some());
            visit(&model).unwrap()
        }

        /// Opens `name` in a tab of its own.
        fn open(&mut self, name: &str) -> DocumentSession {
            let file = self.root.join(name);
            retrowork_editor::open_source_file(self.platform.shell_mut(), &file);
            self.platform.flush_requests().unwrap();
            let session = |platform: &Platform| {
                let document = platform.shell().active_document()?;
                (document.backing_file() == Some(&*file)).then(|| document.provider.session())?
            };
            await_git(&mut self.platform, |platform| session(platform).is_some());
            session(&self.platform).unwrap()
        }
    }

    #[test]
    fn conflicts_are_found_one_after_another_in_tabs_and_in_the_review() {
        let mut fixture = Fixture::new();
        stopped_git(&fixture.root, &["merge", "main"]);
        fixture.open_project();
        let session = fixture.open("one.txt");
        await_git(&mut fixture.platform, |_| !session.line_tints().is_empty());
        let shown = session.line_tints();
        let tints: Vec<_> = (shown.iter().flat_map(|tints| tints.iter()))
            .map(|tint| (tint.lines.clone(), tint.tone))
            .collect();
        let both = |start: usize| {
            [
                (start..start + 1, Tone::Info),
                (start + 1..start + 2, Tone::Info),
                (start + 3..start + 4, Tone::Warning),
                (start + 4..start + 5, Tone::Warning),
            ]
        };
        assert_eq!(tints, [both(0), both(9)].concat());

        // The keys that decide a conflict work at one only.
        // The editor reports its caret.
        let caret_at = |fixture: &mut Fixture, line| {
            let caret = TextPoint { line, column: 1 };
            session.set_cursor(caret);
            let shell = fixture.platform.shell_mut();
            let document = shell.active_document().unwrap().id;
            shell.set_cursor(document, caret);
        };
        caret_at(&mut fixture, 7);
        let refusal = fixture.refusal("git.take-ours");
        assert_eq!(
            refusal.as_deref(),
            Some("There is no conflict at the caret")
        );
        fixture.execute(NEXT).unwrap();
        assert_eq!(fixture.platform.shell().status(), "Conflict 2 of 3");
        let active = fixture.platform.shell().active_document().unwrap().id;
        let Some(ViewContent::Source(model)) = fixture.platform.document_content(active) else {
            panic!("expected the source")
        };
        let place = model.reveal.map(|reveal| reveal.point.line);
        assert_eq!(place, Some(10));
        caret_at(&mut fixture, 10);
        assert_eq!(fixture.refusal("git.take-ours"), None);
        fixture.execute("git.take-both").unwrap();
        let asked = fixture.platform.shell_mut().take_line_command();
        assert_eq!(
            asked,
            Some(LineCommand::Edit(LineEdit::Settle(Version::Both)))
        );

        // Another file opens in the review, and the walk goes on there.
        fixture.execute(NEXT).unwrap();
        assert_eq!(fixture.platform.shell().status(), "Conflict 3 of 3");
        let (_, model) = fixture.review(|model| model.reveal.is_some());
        let reveal = model.reveal.as_ref().unwrap();
        let file = navigation::file_id(Path::new("two.txt"));
        assert_eq!((&reveal.file, reveal.line), (&file, Some(0)));

        // The colours go away with the merge.
        git(&fixture.root, &["merge", "--abort"]);
        await_git(&mut fixture.platform, |platform| {
            let refusal = platform.command_disabled_reason(&CommandId::literal(NEXT), None);
            refusal.as_deref() == Some(NO_MERGE) && session.line_tints().is_empty()
        });
    }

    #[test]
    fn a_branch_is_chosen_to_merge_it_or_to_go_onto_it() {
        let mut fixture = Fixture::new();
        fixture.open_project();
        let mut visits = 0;
        for (command, placeholder, ends) in [
            (
                "git.rebase",
                "Branch to put topic onto",
                "Git rebase main stopped at conflicts in 1 file",
            ),
            (
                "git.merge-branch",
                "Branch to merge into topic",
                "Git merge main stopped at conflicts in 2 files",
            ),
            (
                "git.rebase",
                "Branch to put topic onto",
                "Git rebase main failed (exit 1)",
            ),
        ] {
            let fails = ends.ends_with("(exit 1)");
            if fails {
                // Git does not move commits while it could lose a change.
                fs::write(fixture.root.join("one.txt"), "changed\n").unwrap();
            }
            fixture.execute(command).unwrap();
            let dialog = ViewId::literal(command);
            let list = |platform: &Platform| match platform.view_content(&dialog) {
                Some(ViewContent::Chooser(list)) if !list.busy => Some(list),
                _ => None,
            };
            await_git(&mut fixture.platform, |platform| list(platform).is_some());
            let shown = list(&fixture.platform).unwrap();
            let rows: Vec<_> = shown.rows.iter().map(|row| &*row.label).collect();
            assert_eq!(rows, ["main"], "nothing happens with topic itself");
            assert_eq!(shown.placeholder, placeholder);
            let target = ViewTarget::View(dialog.clone());
            let take = ViewEvent::RowActivate(0);
            fixture.platform.view_event(&target, take).unwrap();
            await_git(&mut fixture.platform, |platform| {
                platform.shell().status() == ends
            });
            let shell = fixture.platform.shell();
            assert_eq!(shell.is_view_shown("git.output"), fails);
            if fails {
                return;
            }

            // The user goes on at the first conflict. Other work with branches has to
            // wait.
            assert!(fixture.platform.shell().is_view_shown(VIEW));
            visits = fixture.await_visit("one.txt", visits);
            let switch = CommandId::literal("git.switch-branch");
            await_git(&mut fixture.platform, |platform| {
                let reason = platform.command_disabled_reason(&switch, None);
                reason.is_some_and(|reason| reason.starts_with("Continue or abort the "))
            });
            fixture.execute(sync::ABORT).unwrap();
            let question = fixture.platform.shell_mut().take_confirmation().unwrap();
            fixture.platform.answer_confirmation(&question, true);
            await_git(&mut fixture.platform, |platform| {
                platform.command_disabled_reason(&switch, None).is_none()
            });
        }
    }

    #[test]
    fn a_rebase_goes_on_from_one_stop_to_the_next() {
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        stopped_git(&root, &["rebase", "main"]);
        fixture.open_project();
        // Git has no branch checked out until the rebase ends.
        let contributions = fixture.platform.contributions();
        let mut labels = contributions.status_items(fixture.platform.shell());
        assert!(labels.any(|label| label == "Git: topic · Rebasing"));
        drop(labels);
        open_review(fixture.platform.shell_mut(), &root, None, None);
        fixture.platform.flush_requests().unwrap();
        for (title, name) in [
            ("commit 1 of 2: First", "one.txt"),
            ("commit 2 of 2: Second", "two.txt"),
        ] {
            let title = format!("Rebasing topic onto main, {title}");
            let is_there = |model: &ReviewModel| {
                (model.merge.as_ref()).is_some_and(|merge| merge.title == title)
            };
            let (review, model) = fixture.review(is_there);
            let file = model.files[0].clone();
            assert_eq!((&*file.path, file.state), (name, Staged::No));
            assert!(
                fixture
                    .refusal(sync::CONTINUE)
                    .unwrap()
                    .ends_with("1 file to resolve")
            );
            fs::write(&file.file, format!("{name} is decided\n")).unwrap();
            fixture.review(|model| {
                let mut working = model.files[0].working.iter();
                working.any(|text| text.ends_with("is decided\n"))
            });
            let (file, lines) = (file.id.clone(), None);
            let check = ReviewEvent::Check { file, lines };
            let target = ViewTarget::Document(review);
            fixture.platform.view_event(&target, check.into()).unwrap();
            await_git(&mut fixture.platform, |platform| {
                let next = CommandId::literal(sync::CONTINUE);
                platform.command_disabled_reason(&next, None).is_none()
            });
            // Amending would change the commit before.
            let input = changes_rows(&fixture.platform).input.unwrap();
            assert!(input.actions.iter().all(|action| !action.enabled));
            let by_hand = ViewEvent::InputSubmitted("By hand".into());
            let refused = send(&mut fixture.platform, by_hand).unwrap_err();
            assert_eq!(refused.to_string(), "Continue or abort the rebase first");
            if name == "two.txt" {
                fixture.open(name);
            }
            fixture.execute(sync::CONTINUE).unwrap();
            await_git(&mut fixture.platform, |platform| {
                let status = platform.shell().status();
                status.starts_with("Git rebase --continue") && !status.ends_with("running…")
            });
            let ends = if name == "one.txt" {
                "stopped at conflicts in 1 file"
            } else {
                "completed"
            };
            let status = fixture.platform.shell().status();
            assert!(status.ends_with(ends), "{status}");
            if name == "one.txt" {
                fixture.await_visit("two.txt", 0);
            }
        }
        // The review lets go of the file that the user is in.
        let git = fixture.platform.services().get::<Git>().unwrap();
        await_git(&mut fixture.platform, |_| {
            let model = git.review_of(&root).unwrap().model();
            model.merge.is_none() && model.files.iter().all(|file| &*file.path != "two.txt")
        });
        let status = repository::discover(&root).unwrap().unwrap();
        let status = repository::status(&status).unwrap();
        assert_eq!(status.branch, "topic");
        // The folder got a configuration when it was opened.
        let changed: Vec<_> = (status.files.keys())
            .filter(|path| !path.starts_with(".retrowork"))
            .collect();
        assert!(changed.is_empty(), "{changed:?}");
    }
}
