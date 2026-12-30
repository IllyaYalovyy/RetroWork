//! The window's part while the files of an edit change.

use std::{cell::OnceCell, rc::Rc, sync::Arc};

use retrowork_host::work::Told;

use super::WorkspaceEdit;
use crate::{
    CommandContext,
    host::Running,
    recovery::FinishedEdit,
    workspace_edit::{
        EditError,
        disk::{Decision, EditFiles, Outcome, Progress},
    },
};

/// Says whether an edit is still wanted once its files are written.
pub type Check = Box<dyn FnOnce(&mut CommandContext<'_>) -> Result<(), EditError>>;

/// How to carry out an edit. The default makes all of it.
#[derive(Default)]
pub struct How {
    /// Takes the edit back instead of making it.
    pub undo: bool,
    /// Goes on without the files that cannot be changed.
    pub leaves_out: bool,
    /// Asked right before the edit becomes final.
    pub is_wanted: Option<Check>,
}

/// What came of an edit.
pub struct Finished {
    /// The edit, which can be taken back, or tried again after an error.
    pub edit: WorkspaceEdit,
    /// Why files were left out.
    pub skipped: Vec<EditError>,
    /// How many files it changed.
    pub result: Result<usize, EditError>,
}

impl WorkspaceEdit {
    /// Makes the edit, or takes it back, in the open documents and on the disk.
    ///
    /// `finished` is called once, maybe before this returns. Until then no other edit
    /// can start and nobody can open the files. When the window closes before the
    /// edit is final, the files are put back and `finished` is not called.
    pub fn carry_out(
        self,
        how: How,
        cx: &mut CommandContext<'_>,
        finished: impl FnOnce(Finished, &mut CommandContext<'_>) + 'static,
    ) {
        let mut carrying = Carrying {
            edit: self,
            forward: !how.undo,
            skipped: Vec::new(),
            is_wanted: how.is_wanted,
            sequence: cx.shell.next_resource_sequence(),
            is_final: false,
            lease: None,
            held_saves: None,
        };
        let work = match carrying.begin(how.leaves_out, cx) {
            Ok(Some(work)) => work,
            Ok(None) => {
                let count = carrying.edit.len();
                return finished(carrying.finish(Ok(count)), cx);
            }
            Err(error) => return finished(carrying.finish(Err(error)), cx),
        };
        let mut carried = Some((carrying, finished));
        let running: Rc<OnceCell<Running<Decision>>> = Rc::default();
        let control = Rc::clone(&running);
        let started = cx.services.host().start(work, move |told, cx| match told {
            Told::Event(progress) => {
                if let (Some((carrying, _)), Some(running)) = (&mut carried, control.get()) {
                    carrying.decide(progress, running, cx);
                }
            }
            Told::Ended(outcome) => {
                if let Some((carrying, finished)) = carried.take() {
                    finished(carrying.end(outcome, cx), cx);
                }
            }
        });
        // Nothing is told before this turn ends.
        let _ = running.set(started);
    }
}

/// An edit whose files are being changed.
struct Carrying {
    edit: WorkspaceEdit,
    forward: bool,
    skipped: Vec<EditError>,
    is_wanted: Option<Check>,
    /// Orders the paths that open documents get.
    sequence: u64,
    /// Whether the open documents have their new texts.
    is_final: bool,
    /// Keeps the files reserved.
    lease: Option<Arc<()>>,
    /// Keeps the new texts out of the recovery file until the disk has the edit.
    held_saves: Option<Arc<()>>,
}

impl Carrying {
    /// Checks the window and reserves the files. Returns the work for them, unless the
    /// edit needs none and is made.
    fn begin(
        &mut self,
        leaves_out: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<Option<EditFiles>, EditError> {
        if self.edit.applied == self.forward {
            return Err(self.edit.refusal("the edit is in this state already"));
        }
        self.edit.check_usable()?;
        if leaves_out {
            let refused = self.edit.refused(cx.shell);
            self.leave_out(refused);
        } else {
            self.edit.check_window(cx.shell, self.forward)?;
        }
        if !self.edit.needs_files() {
            self.check_wanted(cx)?;
            (self.edit).replace_texts(cx.shell, self.forward, self.sequence);
            self.edit.applied = self.forward;
            return Ok(None);
        }
        let changes = self.edit.disk_changes(self.forward);
        if !changes.is_empty() {
            if let Some(error) = &cx.shell.edit_recovery_error {
                let reason = format!("a crash could not be recovered from: {error}");
                return Err(self.edit.refusal(reason));
            }
            let files = changes.iter().map(|change| {
                let file = change.from.file.as_ref();
                (change.path.clone(), file.map(|file| file.file_identity()))
            });
            self.lease = cx.shell.reserve_edit(files.collect());
            if self.lease.is_none() {
                return Err(self.edit.refusal("another workspace edit is running"));
            }
        }
        Ok(Some(EditFiles {
            drafts: self.edit.drafts(cx.shell, self.forward, self.sequence),
            searched: self.edit.searched_files().cloned().collect(),
            folders: self.edit.folders.clone(),
            changes,
            leaves_out,
        }))
    }

    fn check_wanted(&mut self, cx: &mut CommandContext<'_>) -> Result<(), EditError> {
        self.is_wanted
            .take()
            .map_or(Ok(()), |is_wanted| is_wanted(cx))
    }

    fn leave_out(&mut self, refused: Vec<EditError>) {
        self.edit.leave_out(&refused);
        self.skipped.extend(refused);
    }

    /// Answers how far the work is. The texts change in the turn in which the edit
    /// becomes final, so nobody ever sees one without the other.
    fn decide(
        &mut self,
        progress: Progress,
        running: &Running<Decision>,
        cx: &mut CommandContext<'_>,
    ) {
        let files = match progress {
            Progress::Checked(refused) => {
                self.leave_out(refused);
                let refused = self.edit.refused_documents(cx.shell);
                self.leave_out(refused);
                let paths = self.skipped.iter().map(|error| error.path.clone());
                running.send(Decision::GoOn {
                    skipped: paths.collect(),
                    documents: self.edit.open_documents().map(|id| id.0).collect(),
                });
                return;
            }
            Progress::Written(files) => files,
        };
        let checked = self
            .edit
            .check_documents(cx.shell, self.forward)
            .and_then(|()| self.check_wanted(cx));
        if let Err(error) = checked {
            running.send(Decision::TakeBack(error));
        } else if running.send(Decision::Commit) {
            self.is_final = true;
            self.held_saves = Some(cx.shell.hold_saves());
            self.edit.take_found(files);
            self.edit
                .replace_texts(cx.shell, self.forward, self.sequence);
            self.edit.tell(cx.shell, self.forward);
        }
    }

    /// Takes over what became of the files.
    fn end(mut self, outcome: Outcome, cx: &mut CommandContext<'_>) -> Finished {
        let Outcome {
            result,
            restored,
            folders,
            broken,
            journal,
        } = outcome;
        self.edit.take_found(restored);
        self.edit.folders = folders;
        let is_known = broken.is_none();
        self.edit.broken = broken;
        if let Some(journal) = journal {
            let documents = self.edit.open_documents().collect();
            let finished = FinishedEdit::new(journal, documents);
            cx.shell.finished_edits.push(finished);
        }
        let result = match result {
            Ok(()) => {
                self.edit.applied = self.forward;
                if !self.forward {
                    self.edit.close_created(cx.shell);
                }
                Ok(self.edit.len())
            }
            Err(error) => {
                // The disk refused the last step, after the texts had changed.
                if self.is_final && is_known {
                    let sequence = cx.shell.next_resource_sequence();
                    self.edit.replace_texts(cx.shell, !self.forward, sequence);
                    self.edit.tell(cx.shell, !self.forward);
                }
                Err(error)
            }
        };
        self.finish(result)
    }

    fn finish(self, result: Result<usize, EditError>) -> Finished {
        Finished {
            edit: self.edit,
            skipped: self.skipped,
            result,
        }
    }
}
