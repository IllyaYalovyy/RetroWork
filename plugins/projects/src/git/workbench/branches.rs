//! The list that asks for a branch, and the question for the name of a new one.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    iter,
};

use gix::{ObjectId, bstr::ByteSlice as _};
use retrowork_platform::{
    ChooserCommand, ChooserModel, ChooserRow, NamePart, NameRequest, ago, matching_names,
};

use super::{
    blame::now,
    sync::{Operation, SHORT_ID},
    *,
};

pub(super) const SWITCH: &str = "git.switch-branch";
pub(super) const NEW: &str = "git.new-branch";
pub(super) const MERGE: &str = "git.merge-branch";
pub(super) const REBASE: &str = "git.rebase";
const MAX_BRANCHES: usize = 100_000;
/// The most branches that are listed at once.
const MAX_ROWS: usize = 100;

/// A branch here, or what is known here about one of a remote repository.
pub(super) struct Branch {
    /// Its full name.
    pub(super) reference: String,
    pub(super) name: String,
    /// The name that a branch here has if it follows this remote one.
    here: Option<String>,
    is_checked_out: bool,
    /// Whether a tag has the same name.
    is_tag: bool,
    /// The subject of its last commit, and when that was made.
    last: Option<(String, i64)>,
}

impl Branch {
    pub(super) fn is_remote(&self) -> bool {
        self.reference.starts_with("refs/remotes/")
    }

    /// How the list shows it, with the `letters` of its name that match, `now`.
    fn row(&self, letters: Vec<usize>, now: i64) -> ChooserRow {
        let (subject, time) = self.last.clone().unzip();
        ChooserRow {
            label: self.name.clone(),
            letters,
            note: subject.unwrap_or_default(),
            detail: match time {
                _ if self.is_checked_out => "checked out".to_owned(),
                Some(time) => ago(now - time),
                None => String::new(),
            },
            kind: Some(RowKind::Branch {
                remote: self.is_remote(),
            }),
            tone: if self.is_checked_out {
                Tone::Muted
            } else {
                Tone::Normal
            },
            ..ChooserRow::default()
        }
    }
}

/// Lists the branches of the repository at `root`: first those that were checked out
/// before, the last one of them first, then the others here and the remote ones, each
/// with the latest work first. The one that is checked out comes last. Performs
/// repository I/O.
pub(super) fn read_branches(root: &Path) -> Result<Vec<Branch>, String> {
    let read = || -> gix::Result<Vec<Branch>> {
        let repo = gix::open(root)?;
        let head = repo.head_name()?;
        let left = (repo.head()?.prior_checked_out_branches()?).unwrap_or_default();
        let left: HashMap<_, _> = (left.into_iter().enumerate())
            .map(|(number, (name, _))| (name, number))
            .collect();
        let remotes = repo.remote_names();
        let refs = repo.references()?;
        let mut branches = Vec::new();
        let all = refs.local_branches()?.chain(refs.remote_branches()?);
        for reference in all.take(MAX_BRANCHES + 1) {
            let Ok(reference) = reference else { continue };
            // Every remote names its main branch twice.
            if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_)) {
                continue;
            }
            let full_name = reference.name();
            let (Ok(whole), Ok(name)) = (
                std::str::from_utf8(full_name.as_bstr()),
                std::str::from_utf8(full_name.shorten()),
            ) else {
                continue;
            };
            let tag = repo.try_find_reference(&format!("refs/tags/{name}"));
            let commit =
                (reference.try_id()).and_then(|id| id.object().ok()?.try_into_commit().ok());
            let last = commit.and_then(|commit| {
                let subject = commit.message().ok()?.summary().to_string();
                Some((subject, commit.time().ok()?.seconds))
            });
            let mut branch = Branch {
                reference: whole.to_owned(),
                name: name.to_owned(),
                here: None,
                is_checked_out: head.as_ref().is_some_and(|head| head.as_ref() == full_name),
                is_tag: matches!(tag, Ok(Some(_))),
                last,
            };
            if branch.is_remote() {
                branch.here = (remotes.iter()).find_map(|remote| {
                    let here = name.strip_prefix(remote.to_str().ok()?)?;
                    here.strip_prefix('/').map(str::to_owned)
                });
            }
            branches.push(branch);
        }
        branches.sort_by_cached_key(|branch| {
            let left = left.get(branch.name.as_bytes().as_bstr());
            let time = branch.last.as_ref().map(|(_, time)| *time);
            (
                branch.is_checked_out,
                Reverse(left.filter(|_| !branch.is_remote()).copied()),
                branch.is_remote(),
                Reverse(time),
            )
        });
        Ok(branches)
    };
    let branches = read().map_err(|error| format!("Cannot read Git branches: {error}"))?;
    if branches.len() > MAX_BRANCHES {
        return Err("Too many Git branches to list".into());
    }
    Ok(branches)
}

/// The list of branches while an operation asks for one.
pub(super) struct Choice {
    /// Tells it from lists that were opened before.
    number: u64,
    operation: Operation,
    root: PathBuf,
    /// The branch that is checked out.
    current: String,
    /// All branches, once they were read.
    branches: Option<Result<Vec<Branch>, String>>,
    typed: String,
    /// The branches in the rows of the list, by their places among all.
    listed: Vec<usize>,
    rows: Rc<Vec<ChooserRow>>,
    /// How many match what was typed.
    count: usize,
    /// Whether the user pressed Enter before the branches were read.
    is_submitted: bool,
}

impl Choice {
    /// Lists the branches that match what was typed.
    fn update(&mut self) {
        let Some(Ok(branches)) = &self.branches else {
            return;
        };
        let names = branches.iter().map(|branch| &*branch.name);
        let mut found = matching_names(names, &self.typed);
        if self.operation == Operation::Switch {
            // A remote branch leads to the one that follows it here.
            let here: HashSet<_> = (found.iter().map(|found| &branches[found.index]))
                .filter(|branch| !branch.is_remote())
                .map(|branch| &*branch.name)
                .collect();
            found.retain(|found| {
                let follower = branches[found.index].here.as_deref();
                follower.is_none_or(|follower| !here.contains(follower))
            });
        } else {
            // Nothing would happen with the branch that is checked out.
            found.retain(|found| !branches[found.index].is_checked_out);
        }
        self.count = found.len();
        found.truncate(MAX_ROWS);
        self.listed = found.iter().map(|found| found.index).collect();
        let now = now();
        let rows = (found.into_iter()).map(|found| branches[found.index].row(found.letters, now));
        self.rows = Rc::new(rows.collect());
    }

    /// Whether nothing matches, so that Enter goes on to a new branch.
    fn is_new(&self) -> bool {
        let is_read = matches!(self.branches, Some(Ok(_)));
        is_read && self.operation == Operation::Switch && self.listed.is_empty()
    }

    /// What to call the branch in the row `index` when Git is asked for it.
    fn name(&self, index: usize) -> Option<String> {
        let branches = self.branches.as_ref()?.as_ref().ok()?;
        let branch = &branches[*self.listed.get(index)?];
        let is_here = |name: &&String| {
            (branches.iter()).any(|branch| !branch.is_remote() && branch.name == **name)
        };
        Some(match self.operation {
            Operation::Switch => match branch.here.as_ref().filter(is_here) {
                Some(here) => format!("refs/heads/{here}"),
                None => branch.reference.clone(),
            },
            // The message of the merge has it.
            Operation::Merge if !branch.is_tag => branch.name.clone(),
            _ => branch.reference.clone(),
        })
    }

    fn model(&self) -> ChooserModel {
        let current = &self.current;
        let (placeholder, purpose, action) = match self.operation {
            Operation::Merge => (
                format!("Branch to merge into {current}"),
                format!("Merges into {current}"),
                "Merge",
            ),
            Operation::Rebase => (
                format!("Branch to put {current} onto"),
                format!("Puts {current} onto the branch"),
                "Rebase",
            ),
            _ => (
                "Branch to switch to".to_owned(),
                format!("Now on {current}"),
                "Switch",
            ),
        };
        let mut summary = purpose;
        if self.count > self.rows.len() {
            let (count, rows) = (number(self.count), self.rows.len());
            summary.push_str(&format!(" · first {rows} of {count} branches"));
        }
        let new = ChooserCommand {
            label: "New Branch…".into(),
            command: CommandId::literal(NEW),
        };
        ChooserModel {
            placeholder,
            rows: self.rows.clone(),
            busy: self.branches.is_none(),
            empty_hint: match &self.branches {
                None => "Reading branches…".to_owned(),
                Some(Err(error)) => error.clone(),
                Some(Ok(_)) if self.is_new() => {
                    "No branch matches. Enter makes a new one".to_owned()
                }
                Some(Ok(_)) => "No branch matches".to_owned(),
            },
            summary,
            commands: match self.operation {
                Operation::Switch => vec![new],
                _ => Vec::new(),
            },
            action: Some(if self.is_new() { "Create…" } else { action }),
        }
    }
}

/// Lets the user choose a branch.
struct Branches(Rc<Git>);

impl ViewProvider for Branches {
    fn content(&self, _: &Shell) -> ViewContent {
        let choice = self.0.sync.choice.borrow();
        ViewContent::Chooser(choice.as_ref().map(Choice::model).unwrap_or_default())
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(typed) => {
                if let Some(choice) = self.0.sync.choice.borrow_mut().as_mut() {
                    choice.typed = typed;
                    choice.is_submitted = false;
                    choice.update();
                }
                Ok(())
            }
            ViewEvent::RowActivate(index) => self.0.take_branch(index, cx),
            // There was no row yet, or no branch matches.
            ViewEvent::InputSubmitted(_) => self.0.submit_branch(cx),
            _ => Ok(()),
        }
    }
}

/// The name for a new branch that the user means with `text`. Git allows no spaces in it.
fn new_name(text: &str) -> Result<String, String> {
    let name = text.split_whitespace().collect::<Vec<_>>().join("-");
    if name.is_empty() {
        return Err("Enter a name".into());
    }
    if name.starts_with('-') {
        return Err("The name of a branch cannot start with a dash".into());
    }
    let reference = format!("refs/heads/{name}");
    match gix::validate::reference::branch_name(reference.as_str().into()) {
        Ok(_) => Ok(name),
        Err(error) => Err(error.to_string()),
    }
}

impl Git {
    pub(super) fn contribute_branches(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        for (id, title) in [
            (SWITCH, "Switch Branch"),
            (MERGE, "Merge Branch"),
            (REBASE, "Rebase Onto"),
        ] {
            let view = Rc::new(Branches(self.clone()));
            cx.view(ViewId::literal(id), title, ViewLocation::Dialog, 56, view)?;
        }
        cx.key_binding("ctrl-alt-b", CommandId::literal(SWITCH), None)?;
        cx.key_binding("ctrl-alt-shift-b", CommandId::literal(NEW), None)
    }

    /// Opens the list `view`, which asks for the branch that `operation` is about. The
    /// list has the keyboard at once, and the branches follow when they were read.
    pub(super) fn choose_branch(
        &self,
        operation: Operation,
        view: &'static str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let root = self.sync_root()?;
        let number = (self.sync.choice.borrow().as_ref()).map_or(0, |choice| choice.number + 1);
        self.sync.choice.replace(Some(Choice {
            number,
            operation,
            current: self.checked_out_branch(&root),
            root: root.clone(),
            branches: None,
            typed: String::new(),
            listed: Vec::new(),
            rows: Rc::default(),
            count: 0,
            is_submitted: false,
        }));
        cx.shell.show_view(ViewId::literal(view));
        self.in_background(
            move || read_branches(&root),
            move |git, branches, cx| {
                let is_submitted = {
                    let mut choice = git.sync.choice.borrow_mut();
                    let choice = choice.as_mut().filter(|choice| choice.number == number);
                    let Some(choice) = choice else { return };
                    choice.branches = Some(branches);
                    choice.update();
                    std::mem::take(&mut choice.is_submitted)
                };
                let is_open = (cx.shell.active_view(ViewLocation::Dialog))
                    .is_some_and(|open| open.as_str() == view);
                if is_submitted
                    && is_open
                    && let Err(error) = git.submit_branch(cx)
                {
                    cx.shell.report_failure(error.to_string());
                }
            },
        )
        .map(drop)
    }

    /// The name of the branch that is checked out in the worktree at `root`, for the user.
    fn checked_out_branch(&self, root: &Path) -> String {
        match self.repositories.borrow().worktrees.get(root) {
            Some(Ok(status)) => status.branch.clone(),
            _ => "HEAD".to_owned(),
        }
    }

    /// Goes on with the first branch that matches. If there is none, it asks for the
    /// name of a new one to switch to.
    fn submit_branch(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut choice = self.sync.choice.borrow_mut();
        let Some(open) = choice.as_mut() else {
            return Ok(());
        };
        open.is_submitted = open.branches.is_none();
        let is_new = open.is_new();
        drop(choice);
        if is_new {
            return self.new_branch(cx);
        }
        self.take_branch(0, cx)
    }

    /// Closes the list and has Git work with the branch in the row `index`.
    fn take_branch(&self, index: usize, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let taken = (self.sync.choice.borrow().as_ref())
            .and_then(|choice| Some((choice.operation, choice.root.clone(), choice.name(index)?)));
        let Some((operation, root, name)) = taken else {
            return Ok(());
        };
        cx.shell.close_dialog();
        self.start_sync(operation, &root, &[&name], cx)
    }

    /// Makes the branch whose name is in the arguments, or asks for a name. The text in
    /// the list of branches is a start for it.
    pub(super) fn new_branch(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let given = |name: &str| cx.args.and_then(|args| args[name].as_str());
        let root = given("root").map(PathBuf::from);
        let root = root.map_or_else(|| self.sync_root(), Ok)?;
        let Some(name) = given("name") else {
            let is_listed = (cx.shell.active_view(ViewLocation::Dialog))
                .is_some_and(|view| view.as_str() == SWITCH);
            let choice = self.sync.choice.borrow();
            let typed = (choice.as_ref().filter(|_| is_listed))
                .map_or_else(String::new, |choice| choice.typed.trim().to_owned());
            cx.shell.close_dialog();
            return self.ask_for_branch(&root, typed, None, cx.shell);
        };
        let name = new_name(name).map_err(CommandError::failed)?;
        let reference = format!("refs/heads/{name}");
        let known =
            gix::open(&root).and_then(|repo| Ok(repo.try_find_reference(&reference)?.is_some()));
        if known.unwrap_or(false) {
            return Err(CommandError::failed(format!(
                "There is a branch {name} already"
            )));
        }
        let names: Vec<_> = iter::once(&*name).chain(given("start")).collect();
        self.start_sync(Operation::New, &root, &names, cx)
    }

    /// Asks for the name of a branch in the worktree at `root`, with `name` in the field.
    /// It begins at the commit `start`, which comes with its subject, or else at the one
    /// that is checked out.
    pub(super) fn ask_for_branch(
        &self,
        root: &Path,
        name: String,
        start: Option<(ObjectId, String)>,
        shell: &mut Shell,
    ) -> Result<(), CommandError> {
        let folder = (root.to_str())
            .ok_or_else(|| CommandError::failed("The path of the worktree is not UTF-8"))?;
        let mut args = serde_json::Map::from_iter([("root".to_owned(), folder.into())]);
        let place = match start {
            Some((id, subject)) => {
                args.insert("start".to_owned(), id.to_string().into());
                format!("{} “{subject}”", id.to_hex_with_len(SHORT_ID))
            }
            None => format!("the last commit of {}", self.checked_out_branch(root)),
        };
        shell.ask_name(NameRequest {
            kind: "new-branch",
            title: "New Branch".into(),
            detail: format!("It starts at {place} and is checked out at once."),
            confirm: "Create",
            name,
            selected: NamePart::All,
            problem: None,
            command: CommandId::literal(NEW),
            args,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::tests::{await_git, open_session, platform},
        *,
    };
    use crate::git::repository::tests::{git, init};
    use retrowork_platform::{PathRequest, Platform, ViewTarget};
    use std::fs;

    #[test]
    fn branches_are_read_from_packed_refs_in_a_linked_worktree() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        init(&root);
        git(&root, &["commit", "--allow-empty", "-m", "Base"]);
        let (main, head) = ("refs/remotes/origin/main", "refs/remotes/origin/HEAD");
        git(&root, &["update-ref", main, "HEAD"]);
        git(&root, &["symbolic-ref", head, main]);
        git(&root, &["pack-refs", "--all"]);
        let linked = root.join("linked");
        let folder = linked.to_str().unwrap();
        git(&root, &["worktree", "add", folder, "-b", "linked"]);

        let branches = read_branches(&linked).unwrap();
        let names: Vec<_> = branches.iter().map(|branch| &*branch.reference).collect();
        assert_eq!(names, ["refs/heads/main", main, "refs/heads/linked"]);
    }

    /// Opens the list of branches to switch to and types this into it.
    fn type_into_list(platform: &mut Platform, text: &str) {
        let switch = CommandId::literal(SWITCH);
        await_git(platform, |platform| {
            platform.command_disabled_reason(&switch, None).is_none()
        });
        platform.execute(&switch, None).unwrap();
        send(platform, ViewEvent::FilterChanged(text.into()));
    }

    fn send(platform: &mut Platform, event: ViewEvent) {
        let list = ViewTarget::View(ViewId::literal(SWITCH));
        platform.view_event(&list, event).unwrap();
    }

    /// The names in the list once the branches were read.
    fn listed(platform: &mut Platform) -> Vec<String> {
        let mut rows = Rc::default();
        await_git(platform, |platform| {
            let Some(ViewContent::Chooser(list)) = platform.view_content(&ViewId::literal(SWITCH))
            else {
                panic!("the branches are a list to choose from");
            };
            rows = list.rows;
            !list.busy
        });
        rows.iter().map(|row| row.label.clone()).collect()
    }

    #[test]
    fn a_branch_is_found_by_a_part_of_its_name_and_a_new_name_makes_one() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        init(&root);
        fs::write(root.join(".git/info/exclude"), ".retrowork\n").unwrap();
        let note = root.join("note.txt");
        fs::write(&note, "before\n").unwrap();
        git(&root, &["add", "note.txt"]);
        git(&root, &["commit", "-m", "Begin"]);
        git(&root, &["branch", "older"]);
        for branch in ["docs", "fix/crash", "topic"] {
            git(&root, &["switch", "-c", branch]);
            git(&root, &["commit", "--allow-empty", "-m", branch]);
        }
        git(&root, &["remote", "add", "origin", "."]);
        for branch in ["main", "topic", "feature/crate"] {
            let reference = format!("refs/remotes/origin/{branch}");
            git(&root, &["update-ref", &reference, "HEAD"]);
        }
        git(&root, &["switch", "main"]);
        let head = root.join(".git/HEAD");
        let await_branch = |platform: &mut Platform, name: &str| {
            let head = || fs::read_to_string(&head).unwrap();
            await_git(platform, |_| head() == format!("ref: refs/heads/{name}\n"));
        };
        let mut platform = platform();
        let project = serde_json::json!({ "directory": root });
        let open = CommandId::literal(crate::COMMAND_OPEN);
        platform.execute(&open, Some(&project)).unwrap();

        // Those come first that the user left last. What is here is listed once.
        type_into_list(&mut platform, "");
        let others = ["docs", "older", "origin/feature/crate", "main"];
        let all = [&["topic", "fix/crash"], &others[..]].concat();
        assert_eq!(listed(&mut platform), all);
        platform.close_dialog();

        // Enter does not wait for the list, and takes the first match. What the user
        // wrote is saved before.
        let (_, session) = open_session(&mut platform, &note);
        session.edit(ropey::Rope::from_str("after\n"));
        type_into_list(&mut platform, "cra");
        send(&mut platform, ViewEvent::InputSubmitted("cra".into()));
        await_branch(&mut platform, "fix/crash");
        assert_eq!(fs::read_to_string(&note).unwrap(), "after\n");

        // A remote branch leads to the one that follows it.
        type_into_list(&mut platform, "origin/topic");
        assert_eq!(listed(&mut platform), ["origin/topic"]);
        send(&mut platform, ViewEvent::RowActivate(0));
        await_branch(&mut platform, "topic");

        type_into_list(&mut platform, "mian");
        assert!(listed(&mut platform).is_empty());
        send(&mut platform, ViewEvent::InputSubmitted("mian".into()));
        for (name, refusal) in [
            ("mian", None),
            ("docs", Some("There is a branch docs already")),
            (
                "no..dots",
                Some("Reference name cannot contain repeated dots"),
            ),
        ] {
            let Some(PathRequest::Name(request)) = platform.shell_mut().take_path_request() else {
                panic!("the name of a new branch is asked for");
            };
            assert_eq!(request.problem.as_deref(), refusal, "{name}");
            let next = match name {
                "mian" => "docs",
                "docs" => "no..dots",
                _ => " new  idea ",
            };
            platform.answer_name(request, next.into());
        }
        await_branch(&mut platform, "new-idea");
    }
}
