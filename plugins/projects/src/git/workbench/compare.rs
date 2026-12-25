//! The dialog that chooses what a review compares the files with.

use gix::{revision::walk::Sorting, traverse::commit::simple::CommitTimeOrder};
use retrowork_platform::{CommandDefinition, FocusTarget, InputAction, InputModel};

use super::{review::Base, *};
use crate::git::comparison::{Since, Title};

/// Names the entry among the texts to compare with that opens the dialog.
pub(super) const CHOOSE: &str = "choose";
const VIEW: &str = "git.compare";
const COMMAND: &str = "git.compare";
/// The commits that are listed, latest first.
const MAX_COMMITS: usize = 1_000;
const MAX_TAGS: usize = 10_000;
const MAX_MATCHES: usize = 100;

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
            let (root, file) = git.review_or_place(cx.shell).ok_or_else(no_worktree)?;
            if git.review_of(&root).is_none() {
                review::open_review(cx.shell, &root, file.as_deref(), None);
            }
            git.choose_base(&root)
        });
        cx.register_command(command.available_when(move |shell, _, _| {
            let place = available.review_or_place(shell);
            place.map(drop).ok_or_else(|| no_worktree().to_string())
        }))?;
        cx.command_keywords(&id, &["review", "diff", "branch", "tag", "since", "base"])?;
        let menu = MenuId::literal(retrowork_platform::core::MENU_VIEW);
        cx.menu_item(menu, "compare", title, id, None, 164)?;
        let view = Rc::new(CompareView(self.clone()));
        let id = ViewId::literal(VIEW);
        cx.view(id, "Compare With", ViewLocation::Dialog, 57, view)
    }

    /// The review in front, or else the place that Review Changes goes to.
    fn review_or_place(&self, shell: &Shell) -> Option<(PathBuf, Option<PathBuf>)> {
        let front = shell.front_document();
        match front.filter(|front| front.kind.as_str() == review::KIND) {
            Some(review) => Some((PathBuf::from(&review.resource), None)),
            None => self.place_to_review(shell, None),
        }
    }

    /// Asks what the review of the worktree at `root` is to compare with.
    pub(super) fn choose_base(&self, root: &Path) -> Result<(), CommandError> {
        let root = root.to_owned();
        let worktree = root.clone();
        self.work(
            move || read_rows(&worktree),
            move |git, rows, cx| {
                git.actions.busy.set(false);
                match rows {
                    Ok(rows) => git.show_choices(root, rows, cx),
                    Err(error) => cx.shell.set_status(error),
                }
            },
        )
    }

    /// Opens the dialog with what the review offers anyway, and then `others`.
    fn show_choices(&self, root: PathBuf, others: Vec<Row>, cx: &mut CommandContext<'_>) {
        let offered = self.review_of(&root).map(|review| review.offered());
        let mut rows: Vec<_> = (offered.into_iter().flatten())
            .filter_map(|offered| {
                let base = Base::from_id(&offered.id)?;
                Some(Row::new(&base, offered.label, offered.detail))
            })
            .collect();
        let known: BTreeSet<_> = rows.iter().map(|row| row.id.clone()).collect();
        rows.extend(others.into_iter().filter(|row| !known.contains(&row.id)));
        let revision = self.compare.form.borrow().revision + 1;
        *self.compare.form.borrow_mut() = Form {
            root,
            revision,
            rows,
            ..Form::default()
        };
        let view = ViewId::literal(VIEW);
        cx.shell.show_view(view.clone());
        cx.shell.request_focus(FocusTarget::ViewInput(view));
    }

    /// Takes the choice named `id` and closes the dialog.
    fn compare_with(&self, id: &str, cx: &mut CommandContext<'_>) {
        let review = self.review_of(&self.compare.form.borrow().root);
        if let (Some(review), Some(base)) = (review, Base::from_id(id)) {
            review.compare_with(base);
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

fn no_worktree() -> CommandError {
    CommandError::failed("Open a project inside a Git worktree")
}

impl ViewProvider for CompareView {
    fn content(&self, _: &Shell) -> ViewContent {
        let form = self.0.compare.form.borrow();
        let matches = form.matches();
        let more = (matches.len() > MAX_MATCHES).then(|| {
            format!("Showing the first {MAX_MATCHES} matches. Filter to narrow the list.")
        });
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
                actions: vec![InputAction {
                    id: "compare",
                    label: "Compare".into(),
                    enabled: true,
                }],
                caption: form.error.clone().or(more),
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
            ViewEvent::InputSubmitted(text) | ViewEvent::InputAction { text, .. } => {
                git.submit_choice(text, cx)
            }
            _ => Ok(()),
        }
    }
}
