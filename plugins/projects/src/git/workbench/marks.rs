//! Keeps what the user reviewed on their own computer.

use retrowork_host::work::Told;

use super::*;
use crate::git::marks::{Branch, FindBranches, KeepMarks, Kept};

impl Git {
    /// Starts to read and to write the marks. Without a folder for them they are lost at
    /// the end.
    pub(super) fn keep_marks(&self) {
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
                let message = format!("Cannot store what was reviewed: {reason}");
                cx.shell.report_failure(message);
            }
        });
        self.marks.keep(keeper);
    }

    /// Whether it is known what the user reviewed on `branch`, which the worktree at
    /// `root` is on. Otherwise that is being read. The marks of branches that are gone
    /// are removed on the way.
    pub(super) fn know_marks(&self, root: &Path, branch: &Branch) -> bool {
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
