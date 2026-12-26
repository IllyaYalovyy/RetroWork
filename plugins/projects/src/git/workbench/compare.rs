//! The dialog that chooses what a review compares the files with.

use gix::{revision::walk::Sorting, traverse::commit::simple::CommitTimeOrder};
use retrowork_platform::{CommandDefinition, FocusTarget, InputAction, InputModel};

use super::{review::Base, *};
use crate::git::comparison::{Since, Title};

/// Names the entry among the texts to compare with that opens the dialog.
pub(super) const CHOOSE: &str = "choose";
const VIEW: &str = "git.compare";
const COMMAND: &str = "git.compare";
/// Show what one commit of the branch changed.
pub(super) const NEXT_COMMIT: &str = "git.next-commit";
pub(super) const PREVIOUS_COMMIT: &str = "git.previous-commit";
const NO_REVIEW: &str = "Open the review of your changes first";
/// The commits that are listed, latest first.
const MAX_COMMITS: usize = 1_000;
const MAX_TAGS: usize = 10_000;
const MAX_MATCHES: usize = 100;
/// The button that shows only what the chosen commit changed.
pub(super) const ALONE: &str = "alone";

/// Something to compare with.
struct Row {
    /// The [`Base::id`] of it.
    id: String,
    /// The name of a branch or a tag, or the subject of a commit.
    name: String,
    detail: String,
    /// Both in lower case.
    search: String,
}

impl Row {
    fn new(base: &Base, name: String, detail: String) -> Self {
        Self {
            id: base.id(),
            search: format!("{name} {detail}").to_lowercase(),
            name,
            detail,
        }
    }
}

/// What the dialog shows.
#[derive(Default)]
struct Form {
    root: PathBuf,
    /// Grows whenever the dialog opens, which empties its field.
    revision: u64,
    rows: Vec<Row>,
    filter: String,
    selected: Option<String>,
    /// Whether more rows are on their way.
    reading: bool,
    error: Option<String>,
}

impl Form {
    /// The rows with the filter in them, those with exactly this name first.
    fn matches(&self) -> Vec<&Row> {
        let name = self.filter.trim();
        let filter = name.to_lowercase();
        let mut matches: Vec<_> = (self.rows.iter())
            .filter(|row| row.search.contains(&filter))
            .collect();
        matches.sort_by_key(|row| !row.name.eq_ignore_ascii_case(name));
        matches
    }

    /// The row that Enter takes.
    fn chosen(&self) -> Option<String> {
        let first = || Some(self.matches().first()?.id.clone());
        self.selected.clone().or_else(first)
    }
}

#[derive(Default)]
pub(super) struct Compare {
    form: RefCell<Form>,
}

struct CompareView(Rc<Git>);

/// Lists the commits, the branches and the tags of the repository at `root`.
fn read_rows(root: &Path) -> Result<Vec<Row>, String> {
    let commits = || -> gix::Result<_> {
        let repo = gix::open(root)?;
        let latest = Sorting::ByCommitTime(CommitTimeOrder::NewestFirst);
        let mut rows = Vec::new();
        for commit in repo
            .head_commit()?
            .ancestors()
            .sorting(latest)
            .all()?
            .take(MAX_COMMITS)
        {
            let commit = commit?.object()?;
            let title = Title::of(&commit)?;
            let since = Base::Since(Since::Commit(commit.id));
            let detail = format!("{} · {}", title.id, title.day);
            rows.push(Row::new(&since, title.subject, detail));
        }
        let mut tags = Vec::new();
        for tag in repo.references()?.tags()?.take(MAX_TAGS) {
            let Ok(mut tag) = tag else { continue };
            // A tag can name something else than a commit.
            if let Ok(commit) = tag.peel_to_commit() {
                let since = Base::Since(Since::Commit(commit.id));
                let title = Title::of(&commit)?;
                let detail = format!("Tag · {} · {}", title.id, title.day);
                tags.push(Row::new(&since, tag.name().shorten().to_string(), detail));
            }
        }
        Ok((rows, tags))
    };
    let (mut rows, tags) = commits().map_err(|error| error.to_string())?;
    for branch in sync::read_branches(root)? {
        let (name, kind) = branch
            .label
            .rsplit_once(" · ")
            .unwrap_or((&branch.label, ""));
        let since = Base::Since(Since::Branch(branch.reference.clone()));
        let detail = format!("{kind} branch");
        rows.push(Row::new(&since, name.to_owned(), detail));
    }
    rows.extend(tags);
    Ok(rows)
}

/// The choice that shows only what the commit changed that the choice `id`
/// starts from, if it names one.
fn alone(id: &str) -> Option<String> {
    match Since::from_id(id)? {
        Since::Commit(id) | Since::Only(id) => Some(Since::Only(id).id()),
        Since::Branch(_) => None,
    }
}

/// The commit that `revision` names, in any way that Git knows.
fn resolve(root: &Path, revision: &str) -> gix::Result<Since> {
    let repo = gix::open(root)?;
    let commit = repo
        .rev_parse_single(revision)?
        .object()?
        .peel_to_commit()?;
    Ok(Since::Commit(commit.id))
}

impl Git {
    pub(super) fn contribute_compare(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let title = "Compare With…";
        let id = CommandId::literal(COMMAND);
        let (git, available) = (self.clone(), self.clone());
        let command = CommandDefinition::new(id.clone(), title, move |cx| {
            let (root, file) = (git.review_or_place(cx.shell))
                .ok_or_else(|| CommandError::failed(git.no_worktree()))?;
            if git.review_of(&root).is_none() {
                review::open_review(cx.shell, &root, file.as_deref(), None);
            }
            git.choose_base(&root, cx)
        });
        cx.register_command(command.available_when(move |shell, _, _| {
            let place = available.review_or_place(shell);
            (place.map(drop)).ok_or_else(|| available.no_worktree().to_owned())
        }))?;
        cx.command_keywords(&id, &["review", "diff", "branch", "tag", "since", "base"])?;
        let menu = MenuId::literal(MENU_GIT);
        cx.menu_item(menu, "compare", title, id, None, 2)?;
        let menu = MenuId::literal(MENU_REVIEW);
        for (name, title, forward, keys, order) in [
            (NEXT_COMMIT, "Next Commit", true, "ctrl-alt-n", 50),
            (
                PREVIOUS_COMMIT,
                "Previous Commit",
                false,
                "ctrl-alt-shift-n",
                51,
            ),
        ] {
            let id = CommandId::literal(name);
            let (git, available, reviews) = (self.clone(), self.clone(), self.clone());
            let command = CommandDefinition::new(id.clone(), title, move |cx| {
                let review = git.front_review(cx.shell);
                let review = review.ok_or_else(|| CommandError::failed(NO_REVIEW))?;
                let since = review.step(forward).map_err(CommandError::failed)?;
                review.compare_with(Base::Since(since), &git.marks);
                // It may still tell that there was no other commit.
                cx.shell.set_status("");
                Ok(())
            });
            let command = command.available_when(move |shell, _, _| {
                let review = available.front_review(shell).ok_or(NO_REVIEW)?;
                review.step(forward).map(drop).map_err(str::to_owned)
            });
            cx.register_command(
                command.relevant_when(move |shell, _| reviews.front_review(shell).is_some()),
            )?;
            cx.command_keywords(&id, &["review", "history", "single"])?;
            let item = name.trim_start_matches("git.");
            cx.menu_item(menu.clone(), item, title, id.clone(), None, order)?;
            cx.key_binding(keys, id, None)?;
        }
        let view = Rc::new(CompareView(self.clone()));
        let id = ViewId::literal(VIEW);
        cx.view(id, "Compare With", ViewLocation::Dialog, 57, view)
    }

    /// The review in front, or else the place that Review Changes goes to.
    pub(super) fn review_or_place(&self, shell: &Shell) -> Option<(PathBuf, Option<PathBuf>)> {
        let front = shell.front_document();
        match front.filter(|front| front.kind.as_str() == review::KIND) {
            Some(review) => Some((PathBuf::from(&review.resource), None)),
            None => self.place_to_review(shell, None),
        }
    }

    /// Asks what the review of the worktree at `root` is to compare with. The
    /// dialog takes the keyboard at once, and lists commits, branches and tags
    /// as soon as they were read.
    pub(super) fn choose_base(
        &self,
        root: &Path,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let revision = self.compare.form.borrow().revision + 1;
        *self.compare.form.borrow_mut() = Form {
            root: root.to_owned(),
            revision,
            rows: self.offered_rows(root),
            reading: true,
            ..Form::default()
        };
        let view = ViewId::literal(VIEW);
        cx.shell.show_view(view.clone());
        cx.shell.request_focus(FocusTarget::ViewInput(view));
        let root = root.to_owned();
        self.in_background(
            move || read_rows(&root),
            move |git, others, _| {
                let mut form = git.compare.form.borrow_mut();
                // The dialog may be about something else by now.
                if form.revision != revision {
                    return;
                }
                form.reading = false;
                match others {
                    Ok(others) => {
                        let mut rows = git.offered_rows(&form.root);
                        let known: BTreeSet<_> = rows.iter().map(|row| row.id.clone()).collect();
                        rows.extend(others.into_iter().filter(|row| !known.contains(&row.id)));
                        form.rows = rows;
                    }
                    Err(error) => form.error = Some(error),
                }
            },
        )
        .map(drop)
    }

    /// What the review of the worktree at `root` offers anyway.
    fn offered_rows(&self, root: &Path) -> Vec<Row> {
        let offered = self.review_of(root).map(|review| review.offered());
        (offered.into_iter().flatten())
            .filter_map(|offered| {
                let base = Base::from_id(&offered.id)?;
                // The dialog has another way to show a commit alone.
                let is_alone = matches!(base, Base::Since(Since::Only(_)));
                (!is_alone).then(|| Row::new(&base, offered.label, offered.detail))
            })
            .collect()
    }

    /// Takes the choice named `id` and closes the dialog.
    fn compare_with(&self, id: &str, cx: &mut CommandContext<'_>) {
        let review = self.review_of(&self.compare.form.borrow().root);
        if let (Some(review), Some(base)) = (review, Base::from_id(id)) {
            review.compare_with(base, &self.marks);
        }
        cx.shell.close_dialog();
    }

    /// Takes the row that the user means, or the revision that they typed.
    fn submit_choice(&self, text: String, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (root, revision) = {
            let mut form = self.compare.form.borrow_mut();
            form.filter.clone_from(&text);
            if let Some(id) = form.chosen() {
                drop(form);
                self.compare_with(&id, cx);
                return Ok(());
            }
            (form.root.clone(), form.revision)
        };
        self.work(
            move || {
                let since = resolve(&root, text.trim());
                since.map_err(|_| format!("There is no commit {}", text.trim()))
            },
            move |git, since, cx| {
                git.actions.busy.set(false);
                // The dialog may be about something else by now.
                if git.compare.form.borrow().revision != revision {
                    return;
                }
                match since {
                    Ok(since) => git.compare_with(&since.id(), cx),
                    Err(error) => git.compare.form.borrow_mut().error = Some(error),
                }
            },
        )
    }
}

impl ViewProvider for CompareView {
    fn content(&self, _: &Shell) -> ViewContent {
        let form = self.0.compare.form.borrow();
        let matches = form.matches();
        let caption = if form.error.is_some() {
            form.error.clone()
        } else if form.reading {
            Some("Reading commits, branches and tags…".into())
        } else {
            (matches.len() > MAX_MATCHES).then(|| {
                format!("Showing the first {MAX_MATCHES} matches. Filter to narrow the list.")
            })
        };
        let roots = (matches.iter().take(MAX_MATCHES))
            .map(|row| TreeNode {
                detail: Some(row.detail.clone()),
                ..TreeNode::leaf(row.id.clone(), row.name.clone())
            })
            .collect();
        ViewContent::Tree(TreeModel {
            roots,
            selected: form.chosen(),
            empty_hint: "Press Enter to look for a commit of this name".into(),
            input: Some(InputModel {
                revision: form.revision,
                placeholder: "Filter branches, tags and commits, or enter a revision".into(),
                actions: vec![
                    InputAction {
                        id: "compare",
                        label: "Compare".into(),
                        enabled: true,
                    },
                    InputAction {
                        id: ALONE,
                        label: "Only This Commit".into(),
                        enabled: form.chosen().and_then(|id| alone(&id)).is_some(),
                    },
                ],
                caption,
                ..InputModel::default()
            }),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let git = &self.0;
        match event {
            ViewEvent::InputEdited(filter) => {
                let mut form = git.compare.form.borrow_mut();
                form.filter = filter;
                form.selected = None;
                form.error = None;
                Ok(())
            }
            ViewEvent::TreeSelect(id) => {
                git.compare.form.borrow_mut().selected = Some(id);
                Ok(())
            }
            ViewEvent::TreeActivate(id) => {
                git.compare_with(&id, cx);
                Ok(())
            }
            ViewEvent::InputAction { action, .. } if action == ALONE => {
                let chosen = git.compare.form.borrow().chosen();
                if let Some(id) = chosen.and_then(|id| alone(&id)) {
                    git.compare_with(&id, cx);
                }
                Ok(())
            }
            ViewEvent::InputSubmitted(text) | ViewEvent::InputAction { text, .. } => {
                git.submit_choice(text, cx)
            }
            _ => Ok(()),
        }
    }
}
