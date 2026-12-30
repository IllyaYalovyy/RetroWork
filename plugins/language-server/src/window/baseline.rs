//! Compares files with what they were when a server was asked.

use std::collections::VecDeque;

use retrowork_host::work::Told;
use retrowork_platform::{
    CommandContext, Shell,
    host::{Host, Running},
    workspace_edit::Target,
};

use crate::{
    baseline::{Concerned, KeepBaseline, Looked},
    edit_error::EditError,
    window::{Path, PathBuf, Rc, RefCell},
};

impl Looked {
    /// The file at `path`, or that there is none, as it was before the server was asked.
    pub(crate) fn closed(&self, shell: &Shell, path: &Path) -> Result<Target, EditError> {
        let target = self.target(shell, path)?;
        if self.is_unchanged(path) && target.open().is_none() {
            Ok(target)
        } else {
            Err(EditError::Changed(path.display().to_string()))
        }
    }

    /// What is at `path`, also if a document has it open.
    pub(crate) fn target(&self, shell: &Shell, path: &Path) -> Result<Target, EditError> {
        let found =
            (self.files.get(path)).ok_or_else(|| EditError::Changed(path.display().to_string()))?;
        Ok(Target::new(shell, found.captured.clone())?)
    }

    pub(crate) fn is_unchanged(&self, path: &Path) -> bool {
        (self.files.get(path)).is_some_and(|found| found.is_unchanged)
    }

    /// The path as it is named in the workspace.
    pub(crate) fn name(&self, path: &Path) -> String {
        let within = path.strip_prefix(&self.root).unwrap_or(path);
        within.display().to_string()
    }
}

/// Called with how the files are, or why that is not known.
type Wait = Box<dyn FnOnce(Result<Looked, String>, &mut CommandContext<'_>)>;

/// A [`KeepBaseline`] for the edits of one request.
pub(crate) struct Baseline {
    keeping: Running<Concerned>,
    /// Who waits for the next answers, in their order. Some may have gone away.
    waits: Rc<RefCell<VecDeque<Option<Wait>>>>,
}

impl Baseline {
    /// Notes how the files in `folder` are, and calls `noted` then.
    pub(crate) fn note(
        host: &Host,
        folder: PathBuf,
        noted: impl FnOnce(Result<Looked, String>, &mut CommandContext<'_>) + 'static,
    ) -> Self {
        let noted: Wait = Box::new(noted);
        let waits = Rc::new(RefCell::new(VecDeque::from([Some(noted)])));
        let waiting = Rc::clone(&waits);
        let keeping = host.start(KeepBaseline(folder.into()), move |told, cx| {
            let looked = match told {
                Told::Event(looked) => looked,
                Told::Ended(Ok(())) => return,
                Told::Ended(Err(reason)) => Err(reason),
            };
            let wait = waiting.borrow_mut().pop_front().flatten();
            if let Some(wait) = wait {
                wait(looked, cx);
            }
        });
        Self { keeping, waits }
    }

    /// Finds out how the files are now, and gives that to `looked`.
    pub(crate) fn look(
        &self,
        concerned: Concerned,
        cx: &mut CommandContext<'_>,
        looked: impl FnOnce(Result<Looked, String>, &mut CommandContext<'_>) + 'static,
    ) {
        if self.keeping.send(concerned) {
            self.waits.borrow_mut().push_back(Some(Box::new(looked)));
        } else {
            looked(Err("the files cannot be read any more".into()), cx);
        }
    }

    /// Nobody waits for an answer any more.
    pub(crate) fn forget(&self) {
        let gone: Vec<_> = (self.waits.borrow_mut().iter_mut())
            .map(Option::take)
            .collect();
        drop(gone);
    }
}
