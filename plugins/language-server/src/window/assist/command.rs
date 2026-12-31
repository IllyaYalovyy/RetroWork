//! Commands that a server runs for a code action, and the changes that it asks for while
//! it does.

use std::rc::Rc;

use lsp_server::RequestId;
use lsp_types::{
    ApplyWorkspaceEditResponse, ExecuteCommandParams,
    request::{ExecuteCommand, Request as _},
};
use retrowork_platform::{CommandContext, DocumentId, DocumentObserver as _, FocusTarget, Shell};

use super::{Action, Asked, Assist, Spot, report};
use crate::{
    LanguageServers, RequestError, RequestHandle,
    window::{answers, baseline::Baseline},
};

/// A command that the user chose and the server runs.
pub(super) struct Running {
    handle: RequestHandle,
    /// What the server had when it began, or after the last change that it asked for.
    asked: Asked,
    /// The title of the code action.
    label: String,
    /// Whether a change was made for it.
    has_changed: bool,
}

/// A change that a server asks for. The server goes on once it has the answer. Dropping
/// the request says that the change was not made.
pub(super) struct EditRequest {
    servers: Rc<LanguageServers>,
    generation: u64,
    /// `None` once it is answered.
    id: Option<RequestId>,
}

impl EditRequest {
    fn accept(mut self) {
        self.answer(None);
    }

    fn refuse(mut self, reason: &str) {
        self.answer(Some(reason));
    }

    fn answer(&mut self, refused: Option<&str>) {
        if let Some(id) = self.id.take() {
            let answer = ApplyWorkspaceEditResponse {
                applied: refused.is_none(),
                failure_reason: refused.map(str::to_owned),
                failed_change: None,
            };
            self.servers.answer(self.generation, id, answer);
        }
    }
}

impl Drop for EditRequest {
    fn drop(&mut self) {
        self.answer(Some("the user did not want the change"));
    }
}

/// What follows once the user has let a change be made.
pub(super) enum Next {
    /// The server hears that it was made.
    Answer(EditRequest),
    /// The server runs the command of the action with this title.
    Run {
        label: String,
        command: ExecuteCommandParams,
        document: DocumentId,
    },
}

impl Assist {
    /// Has the server run the `command` of the action `label`, once it is noted how the
    /// files are. The change that it asks for is meant for these.
    pub(super) fn run_command(
        self: &Rc<Self>,
        label: String,
        command: ExecuteCommandParams,
        spot: Spot,
        shell: &mut Shell,
    ) {
        let failed = |label: &str, error: &RequestError, shell: &mut Shell| {
            report(
                shell,
                Action::CodeActions,
                &format!("`{label}` was not run: {error}"),
            );
        };
        let Some(root) = self.servers.root(spot.document) else {
            return failed(&label, &RequestError::NotServed, shell);
        };
        shell.set_status(format!("`{label}`: reading the workspace…"));
        let baseline = Baseline::note(self.servers.host(), root, move |noted, cx| {
            let Some(assist) = cx.services.get::<Self>() else {
                return;
            };
            let baseline = assist.reading.take();
            let sent = noted
                .map_err(RequestError::Stopped)
                .and_then(|_| assist.send_command(&label, command, spot, baseline, cx.shell));
            if let Err(error) = sent {
                failed(&label, &error, cx.shell);
            }
        });
        *self.reading.borrow_mut() = Some(Rc::new(baseline));
    }

    fn send_command(
        self: &Rc<Self>,
        label: &str,
        command: ExecuteCommandParams,
        spot: Spot,
        baseline: Option<Rc<Baseline>>,
        shell: &mut Shell,
    ) -> Result<(), RequestError> {
        let asked = self.capture(Action::CodeActions, spot, baseline, shell)?;
        let server =
            (self.servers.server_of(asked.spot.document)).ok_or(RequestError::NotServed)?;
        let command = serde_json::to_value(command).expect("protocol parameters serialize");
        let this = Rc::clone(self);
        // The answer counts whatever becomes of the document meanwhile.
        let handle = self.servers.request_workspace(
            shell,
            &server,
            ExecuteCommand::METHOD,
            command,
            move |result, cx| this.command_ended(result.err(), cx.shell),
        )?;
        shell.set_status(format!("Running `{label}`…"));
        *self.command.borrow_mut() = Some(Running {
            handle,
            asked,
            label: label.to_owned(),
            has_changed: false,
        });
        Ok(())
    }

    /// Says how a command ended, unless its change says so.
    fn command_ended(&self, error: Option<RequestError>, shell: &mut Shell) {
        let Some(Running {
            label, has_changed, ..
        }) = self.command.take()
        else {
            return;
        };
        if let Some(error) = error {
            report(
                shell,
                Action::CodeActions,
                &format!("`{label}` failed: {error}"),
            );
        } else if !has_changed && self.shown.borrow().preview.is_none() {
            shell.set_status(format!("Ran `{label}`"));
        }
    }

    /// Withdraws the command that runs. Nobody hears any more how it ends.
    pub(super) fn cancel_command(&self) {
        if let Some(running) = self.command.take() {
            self.servers.cancel(&running.handle);
        }
    }

    /// Makes the change that the server process `generation` asks for, or lets the user
    /// check it. Only a command that the user has chosen may change something.
    pub(crate) fn server_edit(
        self: &Rc<Self>,
        generation: u64,
        request: lsp_server::Request,
        cx: &mut CommandContext<'_>,
    ) {
        let asking = EditRequest {
            servers: Rc::clone(&self.servers),
            generation,
            id: Some(request.id),
        };
        let running = (self.command.borrow().as_ref())
            .filter(|running| running.asked.generation == generation)
            .map(|running| (running.label.clone(), running.asked.clone()));
        let Some((label, asked)) = running else {
            return asking.refuse("the user has not asked for a change");
        };
        let files = (self.idle()).and_then(|()| answers::requested_edit(request.params));
        let files = match files {
            Ok(files) => files,
            Err(error) => return self.refuse_edit(asking, &label, &error, cx.shell),
        };
        let looking = self.look(asked, files, cx, move |assist, mut asked, found, cx| {
            let shown = found.and_then(|(files, looked)| {
                // The command cannot run once more with the texts of closed files. They
                // are as they were before it, and the user checks what becomes of them.
                let closed = looked.files.keys().map(|path| path.to_path_buf());
                asked.synchronized.extend(closed);
                (assist.offer_files(&asked, &label, &files, &looked, cx.shell))
                    .map_err(|error| error.to_string())
            });
            match shown {
                Ok(mut shown) => {
                    if let Some(preview) = &mut shown.preview {
                        preview.next = Some(Next::Answer(asking));
                    } else {
                        assist.accept_edit(asking, cx.shell);
                        cx.shell.request_focus(FocusTarget::DocumentEditor);
                    }
                    assist.show(shown, cx.shell);
                }
                Err(error) => assist.refuse_edit(asking, &label, &error, cx.shell),
            }
            Ok(())
        });
        looking.expect("a refused change is reported");
    }

    /// Tells the server that its change was made, after the texts that came of it.
    fn accept_edit(&self, asking: EditRequest, shell: &Shell) {
        self.servers.documents_changed(shell);
        if let Some(running) = &mut *self.command.borrow_mut() {
            running.has_changed = true;
            running.asked.known = self.servers.known(shell, running.asked.spot.document);
        }
        asking.accept();
    }

    /// Tells the user and the server why a change cannot be made. The command has nothing
    /// more to do then.
    fn refuse_edit(&self, asking: EditRequest, label: &str, error: &str, shell: &mut Shell) {
        report(
            shell,
            Action::CodeActions,
            &format!("`{label}` was not applied: {error}"),
        );
        asking.refuse(error);
        self.cancel_command();
    }

    /// Goes on after the user has let a change be made.
    pub(super) fn go_on(self: &Rc<Self>, next: Next, shell: &mut Shell) {
        match next {
            Next::Answer(asking) => self.accept_edit(asking, shell),
            Next::Run {
                label,
                command,
                document,
            } => {
                let session = shell
                    .document(document)
                    .and_then(|document| document.provider.analysis_session());
                if let Some(session) = session {
                    self.run_command(label, command, Spot::of(document, &session), shell);
                }
            }
        }
    }
}
