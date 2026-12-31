//! Keeps the application running when code of a module panics.
//!
//! All code that a module registers is called through a [`ModuleGuard`]. After a panic the
//! module counts as failed and nothing new is asked of it, because its state can be half
//! changed. It still gets the answers that it waits for, as other modules can wait for it in
//! turn, and it is still asked for what protects the user's work, such as unsaved text.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

use retrowork_host::work::panic_reason;
use serde_json::Value;

use crate::{
    CloseError, CommandContext, CommandError, DocumentFactory, DocumentObserver, ModuleId,
    OpenRequest, OpenedDocument, SessionState, Shell, ViewContent, ViewEvent, ViewProvider,
    core::CORE_MODULE_ID,
    document_file::FileIdentity,
    document_session::{DocumentSession, SourceEdit},
    services::Inbox,
};

/// A module that panicked. Its commands and views are off until the application restarts.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("The module {name} ({id}) failed: {reason}")]
pub struct ModuleFailure {
    /// Id of the module.
    pub id: ModuleId,
    /// Name of the module shown to users.
    pub name: String,
    /// The message of the panic.
    pub reason: String,
}

impl From<ModuleFailure> for CommandError {
    fn from(failure: ModuleFailure) -> Self {
        Self::failed(failure.to_string())
    }
}

/// Calls code that can panic. Gives the message of the panic.
pub(crate) fn caught<T>(call: impl FnOnce() -> T) -> Result<T, String> {
    // Whoever calls does not use the state of the code that panicked.
    catch_unwind(AssertUnwindSafe(call)).map_err(panic_reason)
}

/// The core module, which the platform's own code counts for.
pub(crate) fn core_id() -> ModuleId {
    ModuleId::literal(CORE_MODULE_ID)
}

impl CommandContext<'_> {
    /// Calls code of the module that this context is for, even if that has failed. What
    /// the code asked the shell for before a panic is not done.
    pub(crate) fn guarded(&mut self, call: impl FnOnce(&mut Self)) {
        let guard = self.services.guard();
        let _ = self.keep_requests(|cx| guard.ask(|| call(cx)));
    }

    /// Forgets what `call` asked the shell for if it panicked.
    fn keep_requests<T>(
        &mut self,
        call: impl FnOnce(&mut Self) -> Result<T, ModuleFailure>,
    ) -> Result<T, ModuleFailure> {
        let pending = self.shell.requests.len();
        let called = call(self);
        if called.is_err() {
            self.shell.requests.truncate(pending);
        }
        called
    }
}

/// Remembers which modules failed, and tells the user.
#[derive(Default)]
pub(crate) struct Guard {
    /// The names of all modules, once they are known.
    names: OnceLock<BTreeMap<ModuleId, String>>,
    failed: Mutex<BTreeMap<ModuleId, ModuleFailure>>,
    inbox: Inbox,
}

impl Guard {
    /// A guard that tells the user through `inbox`.
    pub(crate) fn new(inbox: Inbox) -> Self {
        Self {
            inbox,
            ..Self::default()
        }
    }

    /// Takes the names that messages have for the modules.
    pub(crate) fn name_modules(&self, names: BTreeMap<ModuleId, String>) {
        let _ = self.names.set(names);
    }

    /// Guards the code of the module `owner`.
    pub(crate) fn of(self: &Arc<Self>, owner: &ModuleId) -> ModuleGuard {
        ModuleGuard {
            guard: Arc::clone(self),
            owner: owner.clone(),
        }
    }

    /// The modules that failed until now.
    pub(crate) fn failed(&self) -> MutexGuard<'_, BTreeMap<ModuleId, ModuleFailure>> {
        // No code of a module runs under the lock.
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks `id` as failed. The user is told of its first panic in the next turn, as this
    /// one can be in the middle of drawing the window.
    fn fail(&self, id: &ModuleId, reason: String) -> ModuleFailure {
        let name = self.names.get().and_then(|names| names.get(id));
        let failure = ModuleFailure {
            id: id.clone(),
            name: name.cloned().unwrap_or_else(|| id.to_string()),
            reason,
        };
        if let Entry::Vacant(first) = self.failed().entry(id.clone()) {
            first.insert(failure.clone());
            let told = failure.to_string();
            self.inbox.post_from_window(Box::new(move |cx| {
                cx.shell.trace_mut().record("module.failed", &told);
                cx.shell.report_failure(told);
            }));
        }
        failure
    }
}

thread_local! {
    /// The modules whose code runs on this thread, each called by the one before.
    static RUNNING: RefCell<Vec<ModuleGuard>> = const { RefCell::new(Vec::new()) };
}

/// Calls the code of one module. If that panics, the module counts as failed.
///
/// A module needs it for code that others call without the platform, such as the functions
/// that it hands to a user interface library.
#[derive(Clone)]
pub struct ModuleGuard {
    guard: Arc<Guard>,
    owner: ModuleId,
}

impl ModuleGuard {
    /// The module whose code this calls.
    pub fn owner(&self) -> &ModuleId {
        &self.owner
    }

    /// Calls code of the module, unless that has failed. The core is always called, because
    /// nobody could read Output or leave the application without it.
    pub fn call<T>(&self, call: impl FnOnce() -> T) -> Result<T, ModuleFailure> {
        if self.owner.as_str() != CORE_MODULE_ID
            && let Some(failure) = self.guard.failed().get(&self.owner)
        {
            return Err(failure.clone());
        }
        self.ask(call)
    }

    /// Calls code of the module even if that has failed. This is for what the user's work
    /// or another module depends on.
    pub(crate) fn ask<T>(&self, call: impl FnOnce() -> T) -> Result<T, ModuleFailure> {
        (self.run(call)).map_err(|reason| self.guard.fail(&self.owner, reason))
    }

    /// Calls code of the module, and only gives the message if it panics.
    pub(crate) fn run<T>(&self, call: impl FnOnce() -> T) -> Result<T, String> {
        RUNNING.with_borrow_mut(|running| running.push(self.clone()));
        let called = caught(call);
        RUNNING.with_borrow_mut(Vec::pop);
        called
    }
}

/// The module whose code runs now. A module that takes a callback from another one keeps
/// this with it, so that a panic in the callback counts for the module that wrote it.
#[derive(Clone)]
pub struct Caller(Option<ModuleGuard>);

impl Caller {
    /// The module that runs on this thread now.
    pub fn now() -> Self {
        Self(RUNNING.with_borrow(|running| running.last().cloned()))
    }

    /// Calls back code of that module, even if it has failed, because it can wait for this.
    /// Without a platform the code is just called.
    pub fn call<T>(&self, call: impl FnOnce() -> T) -> Result<T, ModuleFailure> {
        match &self.0 {
            Some(module) => module.ask(call),
            None => Ok(call()),
        }
    }

    /// Does the same with `cx`, in which the code finds the services that its own module
    /// may use. What it asked the shell for before a panic is not done.
    pub fn call_with<T>(
        &self,
        cx: &mut CommandContext<'_>,
        call: impl FnOnce(&mut CommandContext<'_>) -> T,
    ) -> Result<T, ModuleFailure> {
        let Some(module) = &self.0 else {
            return Ok(call(cx));
        };
        cx.keep_requests(|cx| {
            let mut own = CommandContext {
                services: cx.services.of(&module.owner),
                shell: cx.shell,
                args: cx.args,
            };
            module.ask(|| call(&mut own))
        })
    }
}

/// Something that a module contributed to another one. Its code is called through this, so
/// that a panic there counts for the module that contributed it.
#[derive(Clone)]
pub struct Contributed<T> {
    guard: ModuleGuard,
    value: T,
}

impl<T> Contributed<T> {
    pub(crate) fn new(guard: ModuleGuard, value: T) -> Self {
        Self { guard, value }
    }

    /// Calls the module that contributed it.
    pub fn guard(&self) -> &ModuleGuard {
        &self.guard
    }

    /// Calls code of the contribution, unless its module has failed.
    pub fn call<R>(&self, call: impl FnOnce(&T) -> R) -> Result<R, ModuleFailure> {
        self.guard.call(|| call(&self.value))
    }

    /// Does the same with `cx`. What the code asked the shell for before a panic is not
    /// done.
    pub fn call_with<R>(
        &self,
        cx: &mut CommandContext<'_>,
        call: impl FnOnce(&T, &mut CommandContext<'_>) -> R,
    ) -> Result<R, ModuleFailure> {
        cx.keep_requests(|cx| self.call(|value| call(value, cx)))
    }

    /// The contribution itself, for data. A panic in code of it would count for the caller.
    pub fn into_data(self) -> T {
        self.value
    }
}

/// Something that a module registered with the platform, called through its guard.
pub(crate) struct Guarded<T: ?Sized> {
    guard: ModuleGuard,
    inner: Rc<T>,
    /// The questions that `ask` got a panic for.
    unanswered: RefCell<BTreeSet<&'static str>>,
}

impl<T: ?Sized> Guarded<T> {
    pub(crate) fn new(guard: ModuleGuard, inner: Rc<T>) -> Self {
        Self {
            guard,
            inner,
            unanswered: RefCell::default(),
        }
    }

    /// Calls the code, unless its module has failed.
    pub(crate) fn call<R>(&self, call: impl FnOnce(&T) -> R) -> Result<R, ModuleFailure> {
        self.guard.call(|| call(&self.inner))
    }

    /// Does the same with `cx`. What the code asked the shell for before a panic is not
    /// done.
    fn tell(&self, cx: &mut CommandContext<'_>, call: impl FnOnce(&T, &mut CommandContext<'_>)) {
        let _ = cx.keep_requests(|cx| self.call(|inner| call(inner, cx)));
    }

    /// Calls the code even if its module has failed. A `question` that got a panic is not
    /// asked again, as some are asked whenever the window is drawn.
    fn ask<R>(&self, question: &'static str, call: impl FnOnce(&T) -> R) -> Option<R> {
        if self.unanswered.borrow().contains(question) {
            return None;
        }
        let answer = self.guard.ask(|| call(&self.inner)).ok();
        if answer.is_none() {
            self.unanswered.borrow_mut().insert(question);
        }
        answer
    }
}

// The lint finds a method that a trait gets later and that is not handed on here.
#[deny(clippy::missing_trait_methods)]
impl ViewProvider for Guarded<dyn ViewProvider> {
    fn can_close(&self) -> Result<(), CloseError> {
        let answer = self.ask("can_close", |inner| inner.can_close());
        let has_failed = self.call(|_| ()).is_err();
        match answer {
            // A failed module never finishes what it waits for.
            Some(Err(CloseError::Blocked(_))) if has_failed => {}
            Some(answer) => return answer,
            None => {}
        }
        match self.analysis_session().and_then(|it| it.unsaved()) {
            Some(unsaved) => Err(CloseError::Unsaved {
                revision: unsaved.revision,
            }),
            None => Ok(()),
        }
    }

    fn is_review(&self) -> bool {
        self.call(|inner| inner.is_review()).unwrap_or_default()
    }

    fn subject(&self) -> Option<PathBuf> {
        self.ask("subject", |inner| inner.subject()).flatten()
    }

    fn shows_file(&self, path: &Path) -> bool {
        self.call(|inner| inner.shows_file(path))
            .unwrap_or_default()
    }

    fn content(&self, shell: &Shell) -> ViewContent {
        self.call(|inner| inner.content(shell))
            .unwrap_or_else(ViewContent::Failed)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.call(|inner| inner.handle(event, cx))?
    }

    fn source_edits(
        &self,
        edits: &[SourceEdit],
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.call(|inner| inner.source_edits(edits, cx))?
    }

    fn session(&self) -> Option<DocumentSession> {
        self.ask("session", |inner| inner.session()).flatten()
    }

    fn analysis_session(&self) -> Option<DocumentSession> {
        self.ask("analysis_session", |inner| inner.analysis_session())
            .flatten()
    }

    fn file_identity(&self) -> Option<FileIdentity> {
        self.ask("file_identity", |inner| inner.file_identity())
            .flatten()
    }

    fn loaded(&self) -> Option<Result<(), String>> {
        self.ask("loaded", |inner| inner.loaded())
            .unwrap_or_else(|| Some(Err("The module that opened it failed".into())))
    }

    fn reopen_with_session(&self) -> bool {
        self.ask("reopen_with_session", |inner| inner.reopen_with_session())
            .unwrap_or(true)
    }

    fn persisted_state(&self) -> Option<Value> {
        self.ask("persisted_state", |inner| inner.persisted_state())
            .flatten()
    }

    fn restore_state(&self, state: &Value) {
        let _ = self.call(|inner| inner.restore_state(state));
    }

    fn export(&self, max_rows: usize) -> Option<Value> {
        self.call(|inner| inner.export(max_rows)).ok().flatten()
    }
}

#[deny(clippy::missing_trait_methods)]
impl DocumentFactory for Guarded<dyn DocumentFactory> {
    fn identify(&self, resource: &str) -> Result<String, CommandError> {
        self.call(|inner| inner.identify(resource))?
    }

    fn backing_file(&self, resource: &str) -> Option<PathBuf> {
        self.call(|inner| inner.backing_file(resource))
            .ok()
            .flatten()
    }

    fn open(
        &self,
        request: &OpenRequest<'_>,
        cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let OpenedDocument { title, provider } = self.call(|inner| inner.open(request, cx))??;
        Ok(OpenedDocument {
            title,
            provider: Rc::new(Guarded::new(self.guard.clone(), provider)),
        })
    }
}

#[deny(clippy::missing_trait_methods)]
impl DocumentObserver for Guarded<dyn DocumentObserver> {
    fn documents_changed(&self, shell: &Shell) {
        let _ = self.call(|inner| inner.documents_changed(shell));
    }

    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        self.tell(cx, |inner, cx| inner.update_documents(cx));
    }

    fn document_saved(&self, path: &Path, cx: &mut CommandContext<'_>) {
        self.tell(cx, |inner, cx| inner.document_saved(path, cx));
    }

    fn document_reloaded(&self, path: &Path, cx: &mut CommandContext<'_>) {
        self.tell(cx, |inner, cx| inner.document_reloaded(path, cx));
    }

    fn files_moved(&self, source: &Path, destination: &Path, cx: &mut CommandContext<'_>) {
        self.tell(cx, |inner, cx| inner.files_moved(source, destination, cx));
    }

    fn workspace_files_edited(&self, paths: &[PathBuf], cx: &mut CommandContext<'_>) {
        self.tell(cx, |inner, cx| inner.workspace_files_edited(paths, cx));
    }

    fn files_replaced(&self, files: &[(PathBuf, Arc<str>)], cx: &mut CommandContext<'_>) {
        cx.guarded(|cx| self.inner.files_replaced(files, cx));
    }

    fn document_save_finished(
        &self,
        path: &Path,
        aliases: &[PathBuf],
        succeeded: bool,
        cx: &mut CommandContext<'_>,
    ) {
        // A module that failed gets this, too, as another one can wait for what it does then.
        cx.guarded(|cx| {
            self.inner
                .document_save_finished(path, aliases, succeeded, cx);
        });
    }
}

/// The session of a module. After a panic it stays as it was before.
pub(crate) struct GuardedSession {
    state: Guarded<dyn SessionState>,
    last: RefCell<Value>,
}

impl GuardedSession {
    pub(crate) fn new(state: Guarded<dyn SessionState>) -> Self {
        Self {
            state,
            last: RefCell::default(),
        }
    }
}

#[deny(clippy::missing_trait_methods)]
impl SessionState for GuardedSession {
    fn save(&self) -> Value {
        if let Ok(saved) = self.state.call(|inner| inner.save()) {
            self.last.replace(saved);
        }
        self.last.borrow().clone()
    }

    fn restore(&self, saved: &Value, reopen: bool, cx: &mut CommandContext<'_>) {
        let has_failed = || self.state.call(|_| ()).is_err();
        let failed_before = has_failed();
        (self.state).tell(cx, |inner, cx| inner.restore(saved, reopen, cx));
        // A session that cannot be restored is not kept, or each start would fail.
        if failed_before || !has_failed() {
            self.last.replace(saved.clone());
        }
    }
}
