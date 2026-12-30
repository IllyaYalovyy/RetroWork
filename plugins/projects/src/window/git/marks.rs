//! Keeps what the user reviewed on their own computer.

use std::{cell::RefCell, sync::Arc};

use retrowork_host::work::Told;
use retrowork_platform::review::ReviewFile;

use super::*;
use crate::git::{
    marks::{BASE, Branch, FindBranches, InFiles, Keep, KeepMarks, Kept, Mark, unkept},
    review::Text,
};

impl Git {
    /// Starts to read and to write the marks. Without a folder for them they are lost at
    /// the end.
    pub(crate) fn keep_marks(&self) {
        let Some(folder) = &self.workspace.local_state else {
            return;
        };
        let keeper = (self.own).start(KeepMarks(folder.join("reviewed")), |told, cx| {
            let Some(git) = cx.services.get::<Git>() else {
                return;
            };
            let problem = match told {
                Told::Event(Kept::Read(branch, marks)) => {
                    git.marks.take(branch, marks);
                    return;
                }
                Told::Event(Kept::Failed(reason)) => Some(reason),
                Told::Ended(answer) => {
                    git.marks.give_up();
                    answer.err()
                }
            };
            if let Some(reason) = problem {
                cx.shell.report_failure(unkept(&reason));
            }
        });
        self.marks.keep(keeper);
    }

    /// Whether it is known what the user reviewed on `branch`, which the worktree at
    /// `root` is on. Otherwise that is being read. The marks of branches that are gone
    /// are removed on the way.
    pub(crate) fn know_marks(&self, root: &Path, branch: &Branch) -> bool {
        self.marks.know(branch).unwrap_or_else(|| {
            let known = branch.clone();
            let branches = (self.host).ask(FindBranches(root.to_owned()), move |names, cx| {
                if let Some((git, names)) = cx.services.get::<Git>().zip(names) {
                    git.marks.forget_others(&known, names);
                }
            });
            branches.detach();
            false
        })
    }
}

/// The marks of the branches that were reviewed since the start. They are read from
/// disk when they are first needed, and each change is written there.
#[derive(Default)]
pub(crate) struct Marks {
    /// The marks of each branch, `None` while they are read.
    branches: RefCell<BTreeMap<Branch, Option<InFiles>>>,
    /// Without it the marks are lost at the end.
    keeper: RefCell<Option<Running<Keep>>>,
}

impl Marks {
    /// Lets the marks be read and written by `keeper`, a [`KeepMarks`].
    pub(crate) fn keep(&self, keeper: Running<Keep>) {
        self.keeper.replace(Some(keeper));
    }

    /// Whether the marks of `branch` are known. If they are not, they are read, and
    /// [`take`](Self::take) learns them. Returns `None` if that begins now.
    pub(crate) fn know(&self, branch: &Branch) -> Option<bool> {
        if let Some(marks) = self.branches.borrow().get(branch) {
            return Some(marks.is_some());
        }
        let is_read = self.send(Keep::Read(branch.clone()));
        let marks = (!is_read).then(InFiles::new);
        self.branches.borrow_mut().insert(branch.clone(), marks);
        (!is_read).then_some(true)
    }

    /// Takes the marks that were read of a branch.
    pub(crate) fn take(&self, branch: Branch, marks: InFiles) {
        (self.branches.borrow_mut().entry(branch).or_default()).get_or_insert(marks);
    }

    /// Goes on without the marks that are still to be read, and writes no others.
    pub(crate) fn give_up(&self) {
        self.keeper.replace(None);
        for marks in self.branches.borrow_mut().values_mut() {
            marks.get_or_insert_default();
        }
    }

    /// Removes the marks of all branches of the repository of `branch` that are not
    /// among `names`.
    pub(crate) fn forget_others(&self, branch: &Branch, names: BTreeSet<String>) {
        self.send(Keep::Forget {
            repository: branch.repository.clone(),
            except: names,
        });
    }

    fn send(&self, keep: Keep) -> bool {
        (self.keeper.borrow().as_ref()).is_some_and(|keeper| keeper.send(keep))
    }

    /// The marks in the file with this id.
    fn of(&self, branch: &Branch, file: &str) -> Option<Arc<Mark>> {
        let branches = self.branches.borrow();
        branches.get(branch)?.as_ref()?.get(file).cloned()
    }

    /// The marks in `file`, which can be from before it was renamed.
    pub(crate) fn in_file(&self, branch: &Branch, file: &ReviewFile) -> Option<Arc<Mark>> {
        let before = || {
            let old = Path::new(file.old_path.as_ref()?);
            self.of(branch, &navigation::file_id(old))
        };
        self.of(branch, &file.id).or_else(before)
    }

    /// Replaces the marks in the file with this id.
    pub(crate) fn set(&self, branch: &Branch, file: &str, mark: Option<Mark>) {
        let mark = mark.map(Arc::new);
        {
            let mut branches = self.branches.borrow_mut();
            let marks = branches.entry(branch.clone()).or_default();
            let marks = marks.get_or_insert_default();
            match &mark {
                Some(mark) => drop(marks.insert(file.to_owned(), Arc::clone(mark))),
                None => drop(marks.remove(file)),
            }
        }
        self.send(Keep::Write {
            branch: branch.clone(),
            file: file.to_owned(),
            mark,
        });
    }

    /// The name of what the files of `branch` were compared with last.
    pub(crate) fn base(&self, branch: &Branch) -> Text {
        self.of(branch, BASE)?.old.clone()
    }

    /// Remembers what the files of `branch` are compared with.
    pub(crate) fn set_base(&self, branch: &Branch, base: String) {
        let mark = Mark {
            old: Some(base.into()),
            ..Mark::default()
        };
        self.set(branch, BASE, Some(mark));
    }
}
