//! Editable snapshots with one outstanding save and an independently tracked baseline.

use crate::{
    CommandError, ModuleId, PlacedGutterMark, Severity, TextLine, TextPoint,
    diagnostics::{self, Diagnostics},
    document_file::{Destination, Disk, DocumentFile, Replacement},
    gutter::GutterMarks,
    recovery::RecoveredText,
};
use ropey::Rope;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

/// A source token's meaning, independent of the editor's theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticKind {
    /// A type, struct, enum, trait or alias name.
    Type,
    /// A trait.
    Trait,
    /// A function or method.
    Function,
    /// A macro invocation.
    Macro,
    /// A mutable binding or reference.
    Mutable,
    /// A lifetime parameter.
    Lifetime,
    /// Code in an `unsafe` context.
    Unsafe,
    /// What a format string inserts, with its braces.
    Format,
}

/// One semantic foreground style and its UTF-8 byte range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticColor {
    /// The coloured bytes of the document text.
    pub range: Range<usize>,
    /// What the colour means.
    pub kind: SemanticKind,
}

/// Semantic foreground styles for one source snapshot.
#[derive(Clone, Debug)]
pub enum SemanticHighlighting {
    /// Byte ranges into the exact text analyzed by the server.
    Colors(Rc<[SemanticColor]>),
    /// The source or the server's result exceeded the highlighting budget.
    Reduced,
}

/// A place in the text that has to do with the name at the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    /// The bytes of the document text.
    pub range: Range<usize>,
    /// Whether the value gets a new content there.
    pub writes: bool,
}

/// Typed interactions shared by source providers and their editor views.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceEvent {
    /// The exact post-edit snapshot, including undo and redo.
    Edited(Rope),
    /// Save the current edits through the provider's worker.
    Save,
    /// Save a known tab. Every supplied alias must still name its backing file.
    SaveDocument {
        /// The tab to save.
        document: crate::DocumentId,
        /// Every path that must still name the backing file for the save to go ahead.
        through: Vec<PathBuf>,
    },
    /// Save exactly the revision approved for a project launch.
    SaveForLaunch {
        /// The tab to save.
        document: crate::DocumentId,
        /// Every path that must still name the backing file for the save to go ahead.
        through: Vec<PathBuf>,
    },
    /// Install text from an interrupted session as unsaved edits once the file is loaded.
    Recover(RecoveredText),
}

impl From<SourceEvent> for crate::ViewEvent {
    fn from(event: SourceEvent) -> Self {
        Self::Native(crate::NativeValue::new(event))
    }
}

/// A part of a text that a tool leaves for the user to fill in. All its places,
/// in bytes, get what is typed.
pub type Blank = Vec<Range<usize>>;

/// A single source edit and the snapshot immediately after it.
#[derive(Clone, Debug)]
pub struct SourceEdit {
    /// The byte range replaced in the previous snapshot.
    pub old_range: Range<usize>,
    /// The byte offset after the replacement in `text`.
    pub new_end: usize,
    /// The complete source text after this edit.
    pub text: Rope,
}

/// A document's current save state. Errors never clear unsaved changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveStatus {
    /// Whether the text differs from the saved file.
    pub dirty: bool,
    /// Whether a save is in progress.
    pub saving: bool,
    /// The message of the last failed save; `None` when it did not fail.
    pub error: Option<String>,
    /// The workspace alias that stopped the last save because it changed destination.
    pub changed_alias: Option<PathBuf>,
    /// How the file on disk disagrees with this document, until it is resolved.
    pub external: Option<ExternalChange>,
}

/// A difference between the file on disk and the document's saved baseline
/// that the document could not absorb by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalChange {
    /// Another program changed the contents while this document has unsaved edits.
    Modified,
    /// The file no longer exists.
    Removed,
    /// The file exists but cannot replace the baseline; the reason is for display.
    Unreadable(String),
}

impl ExternalChange {
    /// What the user is told about it. A file that is gone is in conflict only with
    /// unsaved edits.
    pub fn message(&self, has_edits: bool) -> String {
        match self {
            Self::Modified => "Conflict: file changed on disk".into(),
            Self::Removed if has_edits => "Conflict: file deleted on disk".into(),
            Self::Removed => "Deleted on disk. Save As… can write it again.".into(),
            Self::Unreadable(reason) => format!("Conflict: cannot read file on disk ({reason})"),
        }
    }
}

/// The effect of applying what a worker saw on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// Nothing the user needs to know; includes the echo of this document's own saves.
    Unchanged,
    /// A clean document adopted the new contents, which are returned.
    Refreshed(Arc<str>),
    /// A disagreement the document keeps until reload or save resolves it.
    Flagged(ExternalChange),
    /// The disk now agrees with the document again, ending a reported disagreement.
    Resolved,
    /// The observation predates the document's current state. Observe the file again.
    Stale,
}

/// A problem a tool found in a document's text, such as a compiler error.
/// The range ends before `end`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// Where the problem starts.
    pub start: TextPoint,
    /// Where the problem ends; not part of the range.
    pub end: TextPoint,
    /// How serious the tool judged it.
    pub severity: Severity,
    /// What the tool said.
    pub message: String,
    /// The tool that reported it, such as `rust-analyzer`.
    pub source: String,
    /// The rest of the tool's report, shown beside the list of problems.
    pub details: Arc<DiagnosticDetails>,
}

/// What a tool reported about a problem besides its message. Shared, so
/// that copying a list of problems does not copy their reports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct DiagnosticDetails {
    /// The tool's name for this kind of problem, such as `E0308`.
    pub code: Option<String>,
    /// Address of a page that explains the code.
    pub link: Option<String>,
    /// The tool's own explanation of the code, as Markdown.
    pub explanation: Option<String>,
    /// The whole report as the tool printed it.
    pub rendered: Vec<TextLine>,
    /// Labelled places, notes, help and suggestions, in the tool's order.
    pub related: Vec<RelatedInformation>,
    /// Changes of the file with the problem that the tool suggests.
    /// [`DocumentSession::fixes`] has them for the text as it is now.
    pub fixes: Vec<Fix>,
}

/// A change of a file that a tool suggests for a problem in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fix {
    /// What it does, in the words of the tool.
    pub title: String,
    /// What to replace, in the order of the text and without overlap.
    pub parts: Vec<FixPart>,
}

/// Text that a [`Fix`] replaces.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FixPart {
    /// Where the old text starts.
    pub start: TextPoint,
    /// Where the old text ends; not part of it.
    pub end: TextPoint,
    /// The lines that the old text is in, as the tool read them.
    pub lines: Vec<String>,
    /// The new text.
    pub text: String,
}

/// One remark of a [`DiagnosticDetails`], possibly about another place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RelatedInformation {
    /// The kind of remark, such as `note` or `help`; empty for a label of a place.
    pub kind: String,
    /// What the remark says.
    pub message: String,
    /// The file and the point that the remark is about.
    pub place: Option<(PathBuf, TextPoint)>,
}

/// Lines that a plugin sets apart with a light background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineTint {
    /// The lines, counted from zero.
    pub lines: Range<usize>,
    /// What the colour means.
    pub tone: crate::Tone,
    /// Whether they stand out among other tinted lines, as those of the item
    /// the user is at.
    pub strong: bool,
}

/// The tints of one plugin for one revision of the text.
#[derive(Debug)]
struct Tints {
    revision: u64,
    lines: Rc<[LineTint]>,
}

/// Shared document text and save state, independent of editor views and undo engines.
///
/// The session also carries what editors and analysis tools share about the
/// text: the cursor and selection that the editor reports and the diagnostics that a tool
/// found.
/// Rope snapshots share storage; editing does not serialize the entire document.
#[derive(Clone, Debug)]
pub struct DocumentSession(Rc<RefCell<State>>);

impl PartialEq for DocumentSession {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for DocumentSession {}

/// The file moves into a save task and returns through delivery; edits stay local.
#[derive(Debug)]
struct State {
    path: PathBuf,
    current: Rope,
    saved: Rope,
    file: Option<DocumentFile>,
    file_identity: Option<crate::document_file::FileIdentity>,
    delivery: Arc<Mutex<Option<Saved>>>,
    error: Option<SaveError>,
    external: Option<ExternalChange>,
    dirty: bool,
    removed_by_edit: bool,
    edit_protection: Weak<()>,
    dependency_read_only: bool,
    /// The digest of the saved text recovered edits started from, while the
    /// file has other text. Kept until reload or a successful save resolves it.
    stale_baseline: Option<String>,
    /// The recovered text this session installed or found already saved.
    accepted: Option<RecoveredText>,
    revision: u64,
    /// Identifies replacements the editor has yet to apply.
    replacements: u64,
    /// The text of the latest replacement or reload until the next edit: the
    /// editor reports it back as an edit, which is not one.
    echo: Option<Rope>,
    /// Where the latest replacement asked for the cursor to go, if it did.
    replacement_cursor: Option<TextPoint>,
    /// What it left for the user to fill in.
    replacement_blanks: Vec<Blank>,
    baseline: Arc<AtomicU64>,
    cursor: TextPoint,
    selection: Option<Range<usize>>,
    diagnostics: Diagnostics,
    semantic_highlighting: Option<(u64, SemanticHighlighting)>,
    occurrences: Option<(u64, Rc<[Occurrence]>)>,
    gutter: GutterMarks,
    tints: BTreeMap<ModuleId, Tints>,
}

impl State {
    fn is_read_only(&self) -> bool {
        self.dependency_read_only || self.file.as_ref().is_some_and(DocumentFile::is_read_only)
    }

    fn install_text(&mut self, text: Rope, edit: Option<(Range<usize>, usize)>) {
        self.diagnostics.follow(&self.current, &text, edit.clone());
        self.gutter.remap(&self.current, &text, edit);
        self.current = text;
    }

    fn reload_text(&mut self, text: Rope) {
        self.diagnostics.follow(&self.current, &text, None);
        self.gutter.reload(&self.current, &text);
        self.current = text;
    }
}

/// Unsaved edits and the saved text they started from.
#[derive(Clone, Debug)]
pub struct Unsaved {
    /// Changes whenever the edited text changes.
    pub revision: u64,
    /// Changes whenever the saved text changes.
    pub baseline: u64,
    /// The edited text.
    pub text: Rope,
    /// The saved text the edits are measured against.
    pub saved: Rope,
    /// The digest of the saved text recovered edits started from, when the
    /// file no longer has that text. Storing it keeps the conflict across
    /// another interruption.
    pub stale_baseline: Option<String>,
}

/// What [`DocumentSession::recover`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// The recovered text became the document's unsaved edits.
    Restored,
    /// Restored, but the file changed after the edits were recorded. Save is
    /// refused until the document is reloaded or saved under a new name.
    Stale,
    /// The file already contains the recovered text; nothing changed.
    AlreadySaved,
}

/// Returns file ownership and the exact snapshot whose save was attempted.
#[derive(Debug)]
struct Saved {
    file: DocumentFile,
    text: Rope,
    result: Result<(), SaveError>,
}

#[derive(Debug)]
struct SaveError {
    message: String,
    changed_alias: Option<PathBuf>,
}

impl From<String> for SaveError {
    fn from(message: String) -> Self {
        Self {
            message,
            changed_alias: None,
        }
    }
}

/// An owned save request. Run it on a worker, then wake the UI to collect its result.
/// Dropping an unexecuted request restores the file and reports cancellation.
pub struct SaveTask {
    required_aliases: Vec<PathBuf>,
    destination: Option<Destination>,
    saved: Option<Saved>,
    delivery: Weak<Mutex<Option<Saved>>>,
}

/// A completed write held until its UI-side identity update is finished.
/// Dropping it delivers the result; completed writes cannot be executed again.
pub struct SaveCompletion(SaveTask);

impl SaveCompletion {
    /// The write failure, if any. The session retains it after delivery.
    pub fn error(&self) -> Option<&str> {
        self.0
            .saved
            .as_ref()
            .and_then(|saved| saved.result.as_ref().err())
            .map(|error| error.message.as_str())
    }

    /// Whether publication succeeded, before delivering its baseline to the session.
    pub fn succeeded(&self) -> bool {
        self.0
            .saved
            .as_ref()
            .is_some_and(|saved| saved.result.is_ok())
    }
}

impl DocumentSession {
    /// Creates an editing session from a file already loaded on a worker.
    pub fn new(file: DocumentFile) -> Self {
        let text = Rope::from(file.text().as_ref());
        Self(Rc::new(RefCell::new(State {
            path: file.path().to_owned(),
            current: text.clone(),
            saved: text,
            file_identity: file.file_identity(),
            file: Some(file),
            delivery: Arc::new(Mutex::new(None)),
            error: None,
            external: None,
            dirty: false,
            removed_by_edit: false,
            edit_protection: Weak::new(),
            dependency_read_only: false,
            stale_baseline: None,
            accepted: None,
            revision: 0,
            replacements: 0,
            echo: None,
            replacement_cursor: None,
            replacement_blanks: Vec::new(),
            baseline: Arc::new(AtomicU64::new(0)),
            cursor: TextPoint::default(),
            selection: None,
            diagnostics: Diagnostics::default(),
            semantic_highlighting: None,
            occurrences: None,
            gutter: GutterMarks::default(),
            tints: BTreeMap::new(),
        })))
    }

    /// The current edits and their baseline, or `None` when nothing is unsaved.
    pub fn unsaved(&self) -> Option<Unsaved> {
        if !self.status().dirty {
            return None;
        }
        let state = self.0.borrow();
        Some(Unsaved {
            revision: state.revision,
            baseline: state.baseline.load(Ordering::Acquire),
            text: state.current.clone(),
            saved: state.saved.clone(),
            stale_baseline: state.stale_baseline.clone(),
        })
    }

    /// Projects the recovery state of a checked replacement without changing the session.
    pub(crate) fn workspace_draft(&self, text: Rope, retargeted: bool) -> Unsaved {
        let state = self.0.borrow();
        Unsaved {
            revision: state.revision + u64::from(text != state.current) + u64::from(retargeted),
            baseline: state.baseline.load(Ordering::Acquire) + u64::from(retargeted),
            stale_baseline: (text != state.saved)
                .then(|| state.stale_baseline.clone())
                .flatten(),
            saved: state.saved.clone(),
            text,
        }
    }

    /// Whether [`Self::recover`] installed `recovered` or found it already saved.
    pub fn accepted(&self, recovered: &RecoveredText) -> bool {
        self.0.borrow().accepted.as_ref() == Some(recovered)
    }

    /// Installs text from an interrupted session as unsaved edits. Rejects busy
    /// or edited documents so newer work is never replaced. When the saved text
    /// differs from the recovered edits' baseline, the document reports a disk
    /// conflict and refuses Save until it is reloaded or saved under a new name.
    pub fn recover(&self, recovered: &RecoveredText) -> Result<RecoveryOutcome, String> {
        if self.is_read_only() {
            return Err("Source is read-only".into());
        }
        if self.edits_protected() {
            return Err("A file update is in progress".into());
        }
        let status = self.status();
        if status.saving {
            return Err("A save is still running".into());
        }
        if status.dirty {
            return Err("The document already has unsaved edits".into());
        }
        let saved = self.0.borrow().saved.clone();
        let outcome = if saved == recovered.text {
            RecoveryOutcome::AlreadySaved
        } else {
            self.edit(recovered.text.clone());
            if recovered.is_based_on(&saved) {
                RecoveryOutcome::Restored
            } else {
                self.0.borrow_mut().stale_baseline = Some(recovered.baseline.clone());
                RecoveryOutcome::Stale
            }
        };
        self.0.borrow_mut().accepted = Some(recovered.clone());
        Ok(outcome)
    }

    /// Counts replacements of the saved baseline. A worker reads it before looking at
    /// the disk so [`Self::observe`] can reject a look that a save or reload overtook.
    pub fn baseline(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.0.borrow().baseline)
    }

    /// The text that was last read from the file or saved to it.
    pub fn saved_text(&self) -> Rope {
        self.0.borrow().saved.clone()
    }

    /// Whether a workspace edit removed this session's backing file.
    pub fn removed_by_edit(&self) -> bool {
        self.status();
        self.0.borrow().removed_by_edit
    }

    /// The path this session owns, if a workspace edit has left it backed by a file.
    pub fn backing_path(&self) -> Option<PathBuf> {
        self.status();
        let state = self.0.borrow();
        (!state.removed_by_edit).then(|| state.path.clone())
    }

    pub(crate) fn matches_saved_file(&self, file: &DocumentFile) -> bool {
        let status = self.status();
        let state = self.0.borrow();
        !status.saving
            && !state.removed_by_edit
            && status.external.is_none()
            && state.saved == *file.text()
    }

    /// Returns the saved baseline for a filesystem rename, leaving the buffer in place.
    pub fn rename_baseline(&self) -> Result<DocumentFile, String> {
        let status = self.status();
        let state = self.0.borrow();
        if status.saving || state.removed_by_edit || status.external.is_some() {
            return Err("The source has a pending save or a disk conflict".into());
        }
        if state.stale_baseline.is_some() {
            return Err("Resolve the recovered file conflict before renaming".into());
        }
        Ok(state
            .file
            .as_ref()
            .expect("idle session owns its file")
            .clone())
    }

    /// Rebinds the saved baseline after a filesystem rename. Live edits and
    /// their undo history stay with the session.
    pub fn renamed(&self, file: DocumentFile) {
        self.workspace_resource(Some(file));
    }

    /// Installs a checked resource publication without replacing the live text.
    pub(crate) fn workspace_resource(&self, file: Option<DocumentFile>) {
        let mut state = self.0.borrow_mut();
        state.removed_by_edit = file.is_none();
        if let Some(file) = file {
            state.path = file.path().to_owned();
            state.file_identity = file.file_identity();
            state.file = Some(file);
            state.external = None;
        } else {
            state.file_identity = None;
            state.external = Some(ExternalChange::Removed);
        }
        // A reload may have read the old path before the transaction reserved it.
        state.revision = state
            .revision
            .checked_add(1)
            .expect("document revision exhausted");
        state.error = None;
        state.diagnostics = Diagnostics::default();
        state.baseline.fetch_add(1, Ordering::Release);
    }

    /// Applies a worker's look at the file. `baseline` is the counter value read
    /// before that look. A clean document adopts changed contents; one with unsaved
    /// edits keeps them and records the disagreement.
    pub fn observe(&self, disk: Disk, baseline: u64) -> Observed {
        let status = self.status();
        if status.saving || self.0.borrow().baseline.load(Ordering::Acquire) != baseline {
            return Observed::Stale;
        }
        let change = match disk {
            Disk::Present(file) => {
                self.0.borrow_mut().file_identity = file.file_identity();
                if self.0.borrow().saved == *file.text() {
                    return self.set_external(None);
                }
                if status.dirty {
                    ExternalChange::Modified
                } else {
                    let text = file.text();
                    match self.reload(file, self.revision()) {
                        Ok(_) => return Observed::Refreshed(text),
                        Err(reason) => ExternalChange::Unreadable(reason),
                    }
                }
            }
            Disk::Missing => {
                self.0.borrow_mut().file_identity = None;
                ExternalChange::Removed
            }
            Disk::ReadDenied {
                reason,
                metadata,
                identity,
            } => {
                self.0.borrow_mut().file_identity = identity;
                if self
                    .0
                    .borrow()
                    .file
                    .as_ref()
                    .is_some_and(|file| file.matches_write_only_version(&metadata, identity))
                {
                    return self.set_external(None);
                }
                ExternalChange::Unreadable(reason)
            }
            Disk::Unreadable(reason, identity) => {
                self.0.borrow_mut().file_identity = identity;
                ExternalChange::Unreadable(reason)
            }
        };
        self.set_external(Some(change))
    }

    /// Records the disagreement, reporting it only when it differs from the last one.
    fn set_external(&self, change: Option<ExternalChange>) -> Observed {
        let mut state = self.0.borrow_mut();
        if state.external == change {
            return Observed::Unchanged;
        }
        state.external = change.clone();
        change.map_or(Observed::Resolved, Observed::Flagged)
    }

    /// Returns an immutable snapshot of the current edits.
    pub fn text(&self) -> Rope {
        self.0.borrow().current.clone()
    }

    /// The last observed identity for this document's path, without filesystem I/O.
    pub fn file_identity(&self) -> Option<crate::document_file::FileIdentity> {
        self.status();
        self.0.borrow().file_identity
    }

    /// Identifies the current edits so background reads cannot replace newer work.
    pub fn revision(&self) -> u64 {
        self.0.borrow().revision
    }

    /// Installs a worker-loaded baseline only if the path and edit revision still match.
    /// Rejects concurrent saves and read-only replacements, except that a clean
    /// dependency can refresh its inspection text. Failure retains all state.
    /// The caller must obtain consent before replacing unsaved edits. Returns
    /// whether the saved contents changed.
    pub fn reload(&self, file: DocumentFile, revision: u64) -> Result<bool, String> {
        if self.status().saving {
            return Err("A save is still running".into());
        }
        let mut state = self.0.borrow_mut();
        if state.revision != revision {
            return Err("Document changed while reloading; reload again".into());
        }
        if file.path() != state.path {
            return Err("File target changed while reloading".into());
        }
        if (state.is_read_only() || file.is_read_only())
            && !(state.dependency_read_only && !state.dirty)
        {
            return Err("File became read-only; current edits were kept".into());
        }
        let text = Rope::from(file.text().as_ref());
        let changed = state.saved != text;
        state.revision = state
            .revision
            .checked_add(1)
            .expect("document revision exhausted");
        state.reload_text(text.clone());
        state.echo = Some(text.clone());
        state.saved = text;
        state.selection = None;
        state.file_identity = file.file_identity();
        state.file = Some(file);
        state.error = None;
        state.external = None;
        state.dirty = false;
        state.stale_baseline = None;
        state.baseline.fetch_add(1, Ordering::Release);
        Ok(changed)
    }

    /// The last successfully saved path, without filesystem I/O.
    pub fn path(&self) -> PathBuf {
        self.status();
        self.0.borrow().path.clone()
    }

    /// Applies the current dependency classification without changing the buffer.
    pub fn set_dependency_read_only(&self, read_only: bool) {
        self.0.borrow_mut().dependency_read_only = read_only;
    }

    /// Whether this source is available for inspection only.
    pub fn is_read_only(&self) -> bool {
        self.0.borrow().is_read_only()
    }

    /// Holds this clean document read-only while a worker updates the backing file.
    /// The caller keeps the lease alive until it has finished the update.
    pub fn protect_edits(&self, lease: &Arc<()>) -> Result<(), String> {
        let status = self.status();
        if status.dirty || status.saving || self.edits_protected() || self.is_read_only() {
            return Err("The document has unsaved edits or another update in progress".into());
        }
        self.0.borrow_mut().edit_protection = Arc::downgrade(lease);
        Ok(())
    }

    /// Whether an in-flight file update has temporarily made this buffer read-only.
    pub fn edits_protected(&self) -> bool {
        self.0.borrow().edit_protection.strong_count() != 0
    }

    /// Accepts the editor's exact post-edit snapshot, including undo and redo.
    /// The editor's report of the text that a [`Self::replace`] or a
    /// [`Self::reload`] just put in is not another edit and changes nothing.
    pub fn edit(&self, text: Rope) {
        self.edit_text(text, &[]);
    }

    /// Accepts a batch of edits in application order as one revision.
    pub fn edit_ranges(&self, edits: &[SourceEdit]) {
        if let Some(last) = edits.last() {
            self.edit_text(last.text.clone(), edits);
        }
    }

    fn edit_text(&self, text: Rope, edits: &[SourceEdit]) {
        let mut state = self.0.borrow_mut();
        if state.echo.take().is_some_and(|echo| echo == text) {
            return;
        }
        if state.is_read_only() || state.edit_protection.strong_count() != 0 {
            if state.current != text {
                // A widget can report an edit just before it paints read-only.
                state.replacements += 1;
                state.echo = Some(state.current.clone());
                state.replacement_cursor = Some(state.cursor);
                state.replacement_blanks.clear();
            }
            return;
        }
        state.revision = state
            .revision
            .checked_add(1)
            .expect("document revision exhausted");
        state.dirty = text != state.saved;
        if !state.dirty {
            state.stale_baseline = None;
        }
        if edits.is_empty() {
            state.install_text(text, None);
        } else {
            for edit in edits {
                state.install_text(
                    edit.text.clone(),
                    Some((edit.old_range.clone(), edit.new_end)),
                );
            }
        }
        state.selection = None;
    }

    /// Visible marks ordered by line, plugin ID, kind and description.
    pub fn gutter_marks(&self) -> Rc<[PlacedGutterMark]> {
        self.0.borrow().gutter.visible()
    }

    pub(crate) fn accepts_gutter_line(&self, revision: u64, line: usize) -> bool {
        let state = self.0.borrow();
        state.revision == revision
            && (1..=state.current.len_lines(ropey::LineType::LF)).contains(&line)
    }

    pub(crate) fn set_gutter_mark(
        &self,
        owner: &ModuleId,
        revision: u64,
        line: usize,
        kind: &str,
        annotation: Option<(&str, crate::GutterShape, crate::Tone)>,
    ) -> Result<(), CommandError> {
        if !self.accepts_gutter_line(revision, line) {
            return Err(CommandError::failed(
                "Gutter mark does not name a line in the current revision",
            ));
        }
        let mut state = self.0.borrow_mut();
        let byte = state
            .current
            .line_to_byte_idx(line - 1, ropey::LineType::LF);
        state.gutter.set(owner, line, byte, kind, annotation)
    }

    pub(crate) fn clear_gutter_owner(&self, owner: &ModuleId) {
        self.0.borrow_mut().gutter.clear_owner(owner);
    }

    pub(crate) fn set_gutter_snapshot(
        &self,
        owner: &ModuleId,
        revision: u64,
        marks: Vec<(crate::GutterMark, crate::Tone)>,
    ) -> Result<(), CommandError> {
        let mut state = self.0.borrow_mut();
        if state.revision != revision {
            return Err(CommandError::failed("Gutter snapshot revision changed"));
        }
        let lines = state.current.len_lines(ropey::LineType::LF);
        state.gutter.set_snapshot(owner, marks, lines)
    }

    /// The tinted lines of the text as it is now, in the order of the plugins.
    pub fn line_tints(&self) -> Vec<Rc<[LineTint]>> {
        let state = self.0.borrow();
        (state.tints.values())
            .filter(|tints| tints.revision == state.revision)
            .map(|tints| Rc::clone(&tints.lines))
            .collect()
    }

    pub(crate) fn set_line_tints(
        &self,
        owner: &ModuleId,
        revision: u64,
        lines: Vec<LineTint>,
    ) -> Result<(), CommandError> {
        let mut state = self.0.borrow_mut();
        let end = state.current.len_lines(ropey::LineType::LF);
        if state.revision != revision || lines.iter().any(|tint| tint.lines.end > end) {
            return Err(CommandError::failed(
                "Tinted lines are not in the current revision",
            ));
        }
        if lines.is_empty() {
            state.tints.remove(owner);
        } else {
            let lines = lines.into();
            let tints = Tints { revision, lines };
            state.tints.insert(owner.clone(), tints);
        }
        Ok(())
    }

    pub(crate) fn clear_gutter(&self) {
        self.0.borrow_mut().gutter = GutterMarks::default();
    }

    /// Replaces the whole text if the document still has `revision`, for tools
    /// that change text on the user's behalf. The editor shows the new text as
    /// one undoable step: it notices [`Self::replacements`] growing. It moves
    /// its cursor to `cursor`, or leaves it where it was if that is `None`.
    /// Nothing changes when the revision is out of date.
    pub fn replace(
        &self,
        revision: u64,
        text: Rope,
        cursor: Option<TextPoint>,
    ) -> Result<(), String> {
        if self.is_read_only() {
            return Err("Source is read-only".into());
        }
        if self.edits_protected() {
            return Err("A file update is in progress".into());
        }
        if self.revision() != revision {
            return Err("The document changed".into());
        }
        if self.0.borrow().current != text {
            self.edit(text.clone());
            let mut state = self.0.borrow_mut();
            state.replacements += 1;
            state.echo = Some(text);
            state.replacement_cursor = cursor;
            state.replacement_blanks.clear();
        }
        Ok(())
    }

    /// Replaces the text as [`Self::replace`] does. The editor then selects the
    /// bytes `selected` of the new text, so that typing replaces them.
    pub fn replace_selecting(
        &self,
        revision: u64,
        text: Rope,
        selected: Range<usize>,
    ) -> Result<(), String> {
        self.replace_with_blanks(revision, text, vec![vec![selected]])
    }

    /// Replaces the text as [`Self::replace`] does. The editor then lets the user
    /// fill in `blanks` of the new text: it selects the first, and Tab goes on to
    /// the next. Without any the cursor stays where it was.
    pub fn replace_with_blanks(
        &self,
        revision: u64,
        text: Rope,
        blanks: Vec<Blank>,
    ) -> Result<(), String> {
        let first = blanks.first().and_then(|places| places.first());
        let cursor = first.map(|place| diagnostics::point_at(&text, place.end));
        self.replace(revision, text, cursor)?;
        self.0.borrow_mut().replacement_blanks = blanks;
        Ok(())
    }

    /// The fixes for a problem that a tool found in the saved file, at their
    /// places in the text as it is now. Those whose text was edited are left
    /// out, as are all once the text of the problem was.
    pub fn fixes(&self, problem: &DiagnosticDetails) -> Vec<Fix> {
        self.0.borrow().diagnostics.fixes(problem)
    }

    /// Makes the changes of `fix`, one of [`Self::fixes`], as one undoable step.
    /// The cursor stays at the text it is at.
    pub fn apply_fix(&self, fix: &Fix) -> Result<(), String> {
        let text = self.text();
        let fixed = diagnostics::fixed(&text, fix);
        let cursor = diagnostics::moved(&text, &fixed, self.cursor());
        self.replace(self.revision(), fixed, Some(cursor))
    }

    /// The cursor that the latest [`Self::replace`] asked for.
    pub fn replacement_cursor(&self) -> Option<TextPoint> {
        self.0.borrow().replacement_cursor
    }

    /// What the latest replacement left for the user to fill in.
    pub fn replacement_blanks(&self) -> Vec<Blank> {
        self.0.borrow().replacement_blanks.clone()
    }

    /// The serial of the latest editor synchronization. Editors apply it once.
    pub fn replacements(&self) -> u64 {
        self.0.borrow().replacements
    }

    /// Collects completed saves without filesystem I/O and reports the current state.
    pub fn status(&self) -> SaveStatus {
        let mut state = self.0.borrow_mut();
        let completed = state.delivery.lock().unwrap().take();
        if let Some(completed) = completed {
            if completed.result.is_ok() {
                state.path = completed.file.path().to_owned();
                state.removed_by_edit = false;
                state.file_identity = completed.file.file_identity();
                state.saved = completed.text;
                state.dirty = state.current != state.saved;
                state.external = None;
                state.stale_baseline = None;
                state.baseline.fetch_add(1, Ordering::Release);
            }
            state.error = completed.result.err();
            state.file = Some(completed.file);
        }
        SaveStatus {
            dirty: state.dirty,
            saving: state.file.is_none(),
            error: state.error.as_ref().map(|error| error.message.clone()),
            changed_alias: state
                .error
                .as_ref()
                .and_then(|error| error.changed_alias.clone()),
            external: state.external.clone().or(state
                .stale_baseline
                .as_ref()
                .map(|_| ExternalChange::Modified)),
        }
    }

    /// Takes a snapshot for saving. Rejects overlapping saves and unchanged documents.
    /// A later edit remains dirty when this request completes.
    pub fn save(&self) -> Result<SaveTask, String> {
        self.prepare_save(None)
    }

    /// Saves even unchanged text under a new name. The worker rejects existing files.
    pub fn save_as(&self, path: PathBuf) -> Result<SaveTask, String> {
        self.prepare_save(Some(Destination::New(path)))
    }

    /// Saves even unchanged text over an existing file, which the user agreed to
    /// replace. The worker writes nothing if that file changed since it was
    /// inspected.
    pub fn overwrite(&self, target: Replacement) -> Result<SaveTask, String> {
        self.prepare_save(Some(Destination::Existing(target)))
    }

    /// Moves file ownership into one pending save while retaining editable snapshots.
    fn prepare_save(&self, destination: Option<Destination>) -> Result<SaveTask, String> {
        if self.is_read_only() {
            return Err("Source is read-only".into());
        }
        let status = self.status();
        if status.saving {
            return Err("A save is already running".into());
        }
        if self.removed_by_edit() && destination.is_none() {
            return Err(
                "The workspace edit deleted this file. Use Save As to keep this buffer".into(),
            );
        }
        if !status.dirty && destination.is_none() {
            return Err("No changes to save".into());
        }
        if self.0.borrow().stale_baseline.is_some() && destination.is_none() {
            return Err(
                "The file changed after these edits were recovered; use Save As or Reload".into(),
            );
        }
        let mut state = self.0.borrow_mut();
        let file = state.file.take().expect("idle sessions own their file");
        state.error = None;
        Ok(SaveTask {
            required_aliases: Vec::new(),
            destination,
            saved: Some(Saved {
                file,
                text: state.current.clone(),
                result: Err("Save cancelled; retry to save your changes"
                    .to_owned()
                    .into()),
            }),
            delivery: Arc::downgrade(&state.delivery),
        })
    }

    /// Where the editor's cursor is. Starts at the beginning of the text.
    pub fn cursor(&self) -> TextPoint {
        self.0.borrow().cursor
    }

    /// Records a cursor with no text selected.
    pub fn set_cursor(&self, cursor: TextPoint) {
        let mut state = self.0.borrow_mut();
        state.cursor = cursor;
        state.selection = None;
    }

    /// Records the cursor and ordered UTF-8 byte range in the current text.
    /// A caret is an empty range at its byte offset.
    pub fn set_selection(&self, cursor: TextPoint, range: Range<usize>) {
        let mut state = self.0.borrow_mut();
        state.cursor = cursor;
        state.selection = Some(range);
    }

    /// The editor's byte range for the current text, when reported. Text
    /// changes clear it until the editor reports a range again.
    pub fn selection(&self) -> Option<Range<usize>> {
        self.0.borrow().selection.clone()
    }

    /// The rows of the selected text, counted from zero, or `None` if no text is
    /// selected.
    pub fn selected_rows(&self) -> Option<Range<usize>> {
        let bytes = self.selection().filter(|bytes| !bytes.is_empty())?;
        let text = self.text();
        let row = |byte| text.byte_to_line_idx(byte, ropey::LineType::LF);
        let (first, last) = (row(bytes.start), row(bytes.end));
        // A selection of whole lines ends before the first character of the next one.
        let end = text.line_to_byte_idx(last, ropey::LineType::LF);
        let ends_before = last > first && end == bytes.end;
        Some(first..last + usize::from(!ends_before))
    }

    /// What tools found wrong, by place, for editors to mark. Edits move the
    /// places with their text. A problem found in the saved file is left out
    /// once its own text is edited. A new list is a new allocation, so viewers
    /// can tell a change by identity.
    pub fn diagnostics(&self) -> Rc<[Diagnostic]> {
        self.0.borrow().diagnostics.shown()
    }

    /// The semantic styles of the current text, if they are known.
    pub fn semantic_highlighting(&self) -> Option<SemanticHighlighting> {
        let state = self.0.borrow();
        let (revision, highlighting) = state.semantic_highlighting.as_ref()?;
        (*revision == state.revision).then(|| highlighting.clone())
    }

    /// Whether the styles of an earlier text still hold where it was not
    /// edited, until those of the current text are known.
    pub fn keeps_semantic_colors(&self) -> bool {
        let state = self.0.borrow();
        matches!(
            &state.semantic_highlighting,
            Some((_, SemanticHighlighting::Colors(_)))
        )
    }

    /// Publishes styles for a checked revision, or drops any retained styles.
    pub fn set_semantic_highlighting(&self, revision: u64, styles: Option<SemanticHighlighting>) {
        let mut state = self.0.borrow_mut();
        if styles.is_none() || revision == state.revision {
            state.semantic_highlighting = styles.map(|styles| (revision, styles));
        }
    }

    /// The places to mark for the name at the caret, unless the text was edited
    /// since they were found.
    pub fn occurrences(&self) -> Option<Rc<[Occurrence]>> {
        let state = self.0.borrow();
        let (revision, places) = state.occurrences.as_ref()?;
        (*revision == state.revision).then(|| places.clone())
    }

    /// Marks `places` of the text with this `revision`, or none.
    pub fn set_occurrences(&self, revision: u64, places: Vec<Occurrence>) {
        let marked = (!places.is_empty()).then(|| (revision, places.into()));
        self.0.borrow_mut().occurrences = marked;
    }

    /// What the analysis of the edited text found.
    pub fn analysis_diagnostics(&self) -> Rc<[Diagnostic]> {
        self.0.borrow().diagnostics.live()
    }

    /// Replaces what the analysis found. It describes the text as it is now;
    /// the caller is responsible for not reporting an older one.
    pub fn set_diagnostics(&self, diagnostics: Vec<Diagnostic>) {
        self.0.borrow_mut().diagnostics.set_live(diagnostics);
    }

    /// What tools found in the saved file, in the order it was given, at its
    /// places in the text as it is now.
    pub fn saved_diagnostics(&self) -> Rc<[Diagnostic]> {
        self.0.borrow().diagnostics.saved()
    }

    /// Replaces what tools found in the saved file. The places are those in the
    /// file, also while the text has unsaved edits.
    pub fn set_saved_diagnostics(&self, diagnostics: Vec<Diagnostic>) {
        self.status();
        let state = &mut *self.0.borrow_mut();
        (state.diagnostics).set_saved(diagnostics, &state.saved, &state.current);
    }

    /// Explains why closing would lose work or interrupt a save.
    pub fn can_close(&self) -> Result<(), crate::CloseError> {
        let status = self.status();
        if status.saving {
            Err(crate::CloseError::Blocked("A save is still running".into()))
        } else if status.dirty {
            Err(crate::CloseError::Unsaved {
                revision: self.0.borrow().revision,
            })
        } else {
            Ok(())
        }
    }
}

impl SaveTask {
    /// Uses a formatted snapshot before the write starts.
    pub fn set_text(&mut self, text: Rope) {
        self.saved.as_mut().expect("a save task runs once").text = text;
    }

    /// Requires the worker to check a workspace alias immediately before writing.
    pub fn require_aliases(&mut self, aliases: Vec<PathBuf>) {
        self.required_aliases = aliases;
    }

    /// Skips requests whose document was dropped before execution. Once started,
    /// I/O cannot be cancelled. Completion never replaces current text or undo history.
    /// Hold the returned completion until UI-side identity updates are done; dropping it
    /// delivers the saved baseline and makes the session available for another save.
    pub fn run(mut self) -> SaveCompletion {
        if self.delivery.strong_count() == 0 {
            return SaveCompletion(self);
        }
        let saved = self.saved.as_mut().expect("a save task runs once");
        let text = Arc::from(saved.text.to_string());
        if let Some(alias) = self
            .required_aliases
            .iter()
            .find(|alias| alias.canonicalize().as_deref().ok() != Some(saved.file.path()))
        {
            saved.result = Err(SaveError {
                message: format!(
                    "{} no longer points to this file. Reopen the workspace path and retry",
                    alias.display()
                ),
                changed_alias: Some(alias.clone()),
            });
            return SaveCompletion(self);
        }
        saved.result = match &self.destination {
            Some(Destination::New(path)) => saved.file.save_as(path, text),
            Some(Destination::Existing(target)) => saved.file.overwrite(target, text),
            None => saved.file.save(text),
        }
        .map_err(|error| SaveError::from(error.to_string()));
        SaveCompletion(self)
    }
}

impl Drop for SaveTask {
    fn drop(&mut self) {
        if let Some(delivery) = self.delivery.upgrade() {
            *delivery.lock().unwrap() = self.saved.take();
        }
    }
}
