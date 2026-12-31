//! A file beside one of the texts that it had.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use chrono::{DateTime, Local};
use retrowork_editor::{DOCUMENT_SOURCE, open_source_file};
use retrowork_platform::{
    CommandContext, CommandError, CommandId, Document, DocumentKind, Shell, SourceStyle,
    ViewContent, ViewEvent, ViewProvider,
    changes::{Staged, Whitespace},
    document_session::DocumentSession,
    host::Running,
    review::{BaseKind, FileChange, ReviewBase, ReviewEvent, ReviewFile, ReviewModel},
};
use ropey::Rope;

use crate::{
    COMMAND_NEWER, COMMAND_OLDER, COMMAND_RESTORE, DOCUMENT_HISTORY, keep::Kept, store::Version,
};

/// The id of the only file.
const FILE: &str = "file";

/// The texts of a file, one of which the file is compared with.
pub(crate) struct Versions {
    style: SourceStyle,
    state: RefCell<State>,
    /// Reads the text that the file has now.
    reading: RefCell<Option<Running>>,
}

#[derive(Default)]
struct State {
    file: PathBuf,
    /// What the file is called.
    name: String,
    /// The newest first; `None` until they are read.
    kept: Option<Vec<Kept>>,
    /// The position in `kept` of the one that the file is compared with.
    chosen: usize,
    /// The text on disk, or what follows the name of the file to say why there is none.
    present: Option<Result<Arc<str>, String>>,
    whitespace: Whitespace,
    model: Rc<ReviewModel>,
}

impl Versions {
    pub(crate) fn new(file: PathBuf, style: SourceStyle) -> Self {
        let versions = Self {
            style,
            state: RefCell::default(),
            reading: RefCell::default(),
        };
        versions.move_to(file);
        versions
    }

    pub(crate) fn file(&self) -> PathBuf {
        self.state.borrow().file.clone()
    }

    /// The file has another path now.
    pub(crate) fn move_to(&self, file: PathBuf) {
        self.reading.take();
        self.update(|state| state.file = file);
    }

    /// Waits for the answer to the question about the text of the file. An earlier one
    /// does not count any more.
    pub(crate) fn wait_for(&self, reading: Running) {
        self.reading.replace(Some(reading));
    }

    /// Takes the versions of the file, the newest first, and the text it has on disk or
    /// why there is none. The chosen version stays. The first time it is the newest one
    /// that differs from what the file has now.
    pub(crate) fn set(
        &self,
        name: String,
        kept: Vec<Kept>,
        present: Result<Arc<str>, String>,
        shell: &Shell,
    ) {
        let open = self
            .session(shell)
            .map(|session| session.text().to_string());
        self.update(|state| {
            let text = open.as_deref().or(present.as_deref().ok());
            let chosen = state.chosen().map(|chosen| chosen.id());
            state.chosen = match chosen {
                Some(chosen) => kept.iter().position(|kept| kept.version.id() == chosen),
                None => (kept.iter()).position(|kept| Some(&*kept.version.text) != text),
            }
            .unwrap_or_default();
            state.name = name;
            state.kept = Some(kept);
            state.present = Some(present);
        });
    }

    /// Compares with the version before the chosen one or, unless `older`, after it.
    pub(crate) fn step(&self, older: bool) -> Result<(), String> {
        let next = self.neighbour(older)?;
        self.update(|state| state.chosen = next);
        Ok(())
    }

    /// The position of the version before the chosen one or, unless `older`, after it.
    pub(crate) fn neighbour(&self, older: bool) -> Result<usize, String> {
        let state = self.state.borrow();
        let count = state.kept.as_ref().map_or(0, Vec::len);
        if older {
            let next = Some(state.chosen + 1).filter(|next| *next < count);
            next.ok_or_else(|| "There is no older version".into())
        } else {
            (state.chosen.checked_sub(1)).ok_or_else(|| "There is no newer version".into())
        }
    }

    /// The text of the file in the editor, once that has loaded it.
    fn session(&self, shell: &Shell) -> Option<DocumentSession> {
        let file = self.file();
        let is_open = |document: &&Document| {
            document.kind.as_str() == DOCUMENT_SOURCE
                && document.backing_file() == Some(file.as_path())
        };
        shell.documents().iter().find(is_open)?.provider.session()
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state.borrow_mut();
        change(&mut state);
        let model = state.model(&self.style);
        state.model = Rc::new(model);
    }

    /// Opens the editor of the file as a part of this document.
    fn open_editor(&self, shell: &mut Shell) {
        let file = self.file();
        let is_host = |document: &&Document| {
            document.kind.as_str() == DOCUMENT_HISTORY && Path::new(&document.resource) == file
        };
        let host = shell.documents().iter().find(is_host).map(|host| host.id);
        if let Some(host) = host {
            shell.hold_document(host, DocumentKind::literal(DOCUMENT_SOURCE), file);
        }
    }

    /// The text of the chosen version and the editor that can take it.
    pub(crate) fn restorable(&self, shell: &Shell) -> Result<(DocumentSession, Arc<str>), String> {
        let state = self.state.borrow();
        let chosen = (state.chosen()).ok_or("There is no version of the file")?;
        let session = self.session(shell).ok_or("The file is not open yet")?;
        if session.text() == *chosen.text {
            return Err("The file has this text".into());
        }
        match shell.file_reservation_reason(&session.path(), session.file_identity()) {
            Some(reason) => Err(reason.into()),
            None => Ok((session, chosen.text.clone())),
        }
    }

    /// Gives the file the text of the chosen version, as an edit.
    pub(crate) fn restore(&self, shell: &mut Shell) -> Result<(), String> {
        let (session, text) = self.restorable(shell)?;
        session.replace(session.revision(), Rope::from_str(&text), None)?;
        let name = &self.state.borrow().name;
        shell.set_status(format!(
            "Restored an earlier text of {name}. Save to keep it."
        ));
        Ok(())
    }
}

impl State {
    /// The version that the file is compared with.
    fn chosen(&self) -> Option<&Version> {
        Some(&self.kept.as_ref()?.get(self.chosen)?.version)
    }

    fn model(&self, style: &SourceStyle) -> ReviewModel {
        let mut model = ReviewModel {
            base_kind: BaseKind::Version,
            whitespace: self.whitespace,
            style: style.clone(),
            empty_hint: match (&self.kept, &self.present) {
                (Some(kept), _) if kept.is_empty() => {
                    format!(
                        "There is no earlier version of {} yet. Each save keeps one.",
                        self.name
                    )
                }
                (Some(_), Some(Err(problem))) => format!("{} {problem}", self.name),
                _ => "Reading the versions…".into(),
            },
            ..ReviewModel::default()
        };
        let (Some(chosen), Some(Ok(present))) = (self.chosen(), &self.present) else {
            return model;
        };
        model.bases = (self.kept.iter().flatten())
            .map(|kept| ReviewBase {
                id: kept.version.id(),
                label: label(&kept.version),
                detail: match kept.changed {
                    Some((added, removed)) => format!("+{added} −{removed}"),
                    None => "The oldest one".into(),
                },
            })
            .collect();
        model.base = self.chosen;
        model.steps = Some([COMMAND_OLDER, COMMAND_NEWER].map(CommandId::literal));
        model.restore = Some(CommandId::literal(COMMAND_RESTORE));
        let changes = self.whitespace.line_changes(&chosen.text, present);
        model.files = vec![Arc::new(ReviewFile {
            id: FILE.into(),
            path: self.name.clone(),
            old_path: None,
            file: self.file.clone(),
            change: match changes.is_empty() {
                true => FileChange::Unchanged,
                false => FileChange::Modified,
            },
            base: Some(chosen.text.clone()),
            checked: None,
            working: Some(present.clone()),
            changes: changes.into(),
            whitespace: self.whitespace,
            state: Staged::No,
            discards: false,
            problem: None,
            uses: None,
            measured: None,
            tried: None,
            merged: None,
        })];
        model
    }
}

/// Since when the file had the text, or until when.
fn label(version: &Version) -> String {
    let (now, time) = (Local::now(), DateTime::<Local>::from(version.time));
    let label = match (now.date_naive() - time.date_naive()).num_days() {
        0 => time.format("%H:%M:%S").to_string(),
        1 => time.format("Yesterday %H:%M:%S").to_string(),
        _ => time.format("%Y-%m-%d %H:%M:%S").to_string(),
    };
    if version.is_replaced {
        format!("Before {label}")
    } else {
        label
    }
}

impl ViewProvider for Versions {
    fn is_review(&self) -> bool {
        true
    }

    fn subject(&self) -> Option<PathBuf> {
        Some(self.file())
    }

    fn shows_file(&self, path: &Path) -> bool {
        let state = self.state.borrow();
        state.file == path && !state.model.files.is_empty()
    }

    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Review(Rc::clone(&self.state.borrow().model))
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let ViewEvent::Native(event) = event else {
            return Ok(());
        };
        match event.get::<ReviewEvent>() {
            Some(ReviewEvent::Open(_)) => self.open_editor(cx.shell),
            Some(ReviewEvent::OpenTab(_)) => open_source_file(cx.shell, &self.file()),
            Some(ReviewEvent::ShowWhitespace(whitespace)) => {
                self.update(|state| state.whitespace = *whitespace);
            }
            Some(ReviewEvent::Compare(id)) => self.update(|state| {
                let mut kept = state.kept.iter().flatten();
                if let Some(chosen) = kept.position(|kept| kept.version.id() == *id) {
                    state.chosen = chosen;
                }
            }),
            _ => {}
        }
        Ok(())
    }
}
