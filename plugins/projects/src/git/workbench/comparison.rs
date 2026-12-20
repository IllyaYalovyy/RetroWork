//! Binds a selected Changes row to the ordinary working document.

use retrowork_platform::{
    CommandDefinition, ComparisonModel, DocumentFactory, DocumentKind, FocusTarget, OpenedDocument,
    TextModel, TextPoint,
};

use super::*;
use crate::git::review::Review;

const MISSING: &str = "git.missing-working";
const NEXT: &str = "git.next-change";
const PREVIOUS: &str = "git.previous-change";
pub(super) const REVERT: &str = "git.revert-hunk";
pub(super) const CLOSE: &str = "git.close-comparison";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ReviewKey {
    pub(super) serial: u64,
    pub(super) document: DocumentId,
    pub(super) revision: Option<u64>,
    pub(super) missing: bool,
    pub(super) unavailable: Option<String>,
    pub(super) read_only: Option<Arc<str>>,
    pub(super) staged_patch: bool,
}

impl ReviewKey {
    fn loading(&self) -> bool {
        !self.missing
            && self.revision.is_none()
            && self.read_only.is_none()
            && self.unavailable.is_none()
    }

    /// Names the base of the working document's marks. A staged patch has none
    /// because it compares the index instead of the working text.
    pub(super) fn mark_base(&self, target: &Target) -> Option<&'static str> {
        match (self.staged_patch, target.staged) {
            (true, _) => None,
            (false, true) => Some("HEAD"),
            (false, false) => Some(INDEX),
        }
    }
}

struct Selection {
    target: Target,
    serial: u64,
    arrival: Option<Direction>,
    missing: bool,
    reveal: Option<(u64, usize)>,
    staged_patch: bool,
    patch_index: usize,
}

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Next,
    Previous,
}

#[derive(Default)]
pub(super) struct ReviewState {
    sequence: u64,
    selected: Option<Selection>,
    result: Option<(ReviewKey, Review)>,
    patch: Option<Arc<[u8]>>,
}

impl Git {
    pub(super) fn contribute_review(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        cx.document_factory(DocumentKind::literal(MISSING), self.clone())?;
        for (command, label, chord, order) in [
            (NEXT, "Next Change", Some("ctrl-alt-j"), 166),
            (PREVIOUS, "Previous Change", Some("ctrl-alt-k"), 167),
            (REVERT, "Revert Hunk", Some("ctrl-alt-r"), 168),
            (CLOSE, "Close Comparison", None, 169),
        ] {
            let id = CommandId::literal(command);
            let review = self.clone();
            let available = self.clone();
            cx.register_command(
                CommandDefinition::new(id.clone(), label, move |cx| match command {
                    NEXT => review.step(Direction::Next, cx),
                    PREVIOUS => review.step(Direction::Previous, cx),
                    REVERT => review.revert(cx),
                    _ => {
                        if let Some(document) = cx.shell.active_document() {
                            if document.kind.as_str() == MISSING {
                                cx.shell.run_command(
                                    CommandId::literal(
                                        retrowork_platform::core::COMMAND_CLOSE_DOCUMENT,
                                    ),
                                    None,
                                );
                            } else {
                                cx.shell.request_focus(FocusTarget::DocumentEditor);
                            }
                        }
                        review.review.borrow_mut().selected = None;
                        Ok(())
                    }
                })
                .available_when(move |shell, _, _| {
                    let document = shell
                        .active_document()
                        .ok_or("Open a file from Git Changes")?;
                    if shell.comparison(document.id).is_none() {
                        return Err("Open a file from Git Changes".into());
                    }
                    if command == REVERT {
                        available
                            .revert_target(shell)
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(())
                }),
            )?;
            cx.menu_item(
                MenuId::literal(retrowork_platform::core::MENU_VIEW),
                command.trim_start_matches("git."),
                label,
                id.clone(),
                None,
                order,
            )?;
            if let Some(chord) = chord {
                cx.key_binding(chord, id, None)?;
            }
        }
        Ok(())
    }

    pub(super) fn open_review(
        &self,
        row: String,
        arrival: Option<Direction>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let Some(target) = self.repositories.borrow().change_target(&row) else {
            return Err(CommandError::failed(
                "The selected change is no longer listed",
            ));
        };
        let path = target.root.join(&target.path);
        let mut missing = false;
        if !open_working_file(cx.shell, &path)? {
            let draft = cx
                .shell
                .documents()
                .iter()
                .find(|document| {
                    document.backing_file() == Some(path.as_path())
                        && document.provider.session().is_some()
                })
                .map(|document| document.id);
            if let Some(document) = draft {
                cx.shell.activate_open_document(document);
            } else {
                missing = true;
                cx.shell
                    .open_document(DocumentKind::literal(MISSING), MISSING);
            }
        }
        self.selection.borrow_mut().selected = Some(row);
        let mut review = self.review.borrow_mut();
        review.sequence += 1;
        review.selected = Some(Selection {
            target,
            serial: review.sequence,
            arrival,
            missing,
            reveal: None,
            staged_patch: false,
            patch_index: 0,
        });
        review.result = None;
        review.patch = None;
        Ok(())
    }

    pub(super) fn update_review(&self, request: &mut Request, shell: &mut Shell) -> bool {
        let review = self.review.borrow();
        let next = review.selected.as_ref().and_then(|selection| {
            let mut read_only = None;
            let document = shell.active_document()?;
            let missing = selection.missing && document.kind.as_str() == MISSING;
            if !missing
                && document.backing_file()
                    != Some(selection.target.root.join(&selection.target.path).as_path())
            {
                return None;
            }
            let session = document.provider.session();
            let unavailable = if !missing && session.is_none() {
                match document.provider.loaded() {
                    Some(Ok(())) => {
                        if let ViewContent::Source(source) = document.provider.content(shell) {
                            read_only = Some(source.text);
                        }
                        None
                    }
                    Some(Err(error)) => Some(error),
                    None => None,
                }
            } else {
                None
            };
            Some((
                ReviewKey {
                    serial: selection.serial,
                    document: document.id,
                    revision: session.map(|session| session.revision()),
                    missing,
                    unavailable,
                    read_only,
                    staged_patch: selection.staged_patch,
                },
                selection.target.clone(),
            ))
        });
        if request.review == next {
            return false;
        }
        let presentation = next.as_ref().map(|(key, target)| {
            let mut model = review
                .result
                .as_ref()
                .filter(|(old, _)| old.serial == key.serial)
                .map_or_else(
                    || ComparisonModel {
                        title: target.title(),
                        message: String::new(),
                        base_patch: None,
                        base_changes: Arc::from([]),
                        snapshot: None,
                        reveal: None,
                    },
                    |(_, result)| result.model.clone(),
                );
            model.message = format!("{} · Updating comparison…", target.summary());
            (key.document, model)
        });
        shell.set_comparison(presentation);
        request.review = next;
        true
    }

    pub(super) fn publish_review(
        &self,
        key: ReviewKey,
        mut result: Review,
        patch: Option<Result<Vec<u8>, String>>,
        cx: &mut CommandContext<'_>,
    ) {
        if !self
            .request
            .lock()
            .expect("Git request")
            .review
            .as_ref()
            .is_some_and(|(wanted, _)| *wanted == key)
            || !cx.shell.active_document().is_some_and(|doc| {
                doc.id == key.document
                    && doc.provider.session().map(|session| session.revision()) == key.revision
            })
        {
            return;
        }
        let mut review = self.review.borrow_mut();
        let Some(selection) = review
            .selected
            .as_mut()
            .filter(|selected| selected.serial == key.serial)
        else {
            return;
        };
        if let Some(patch) = patch {
            match patch {
                Ok(patch) => {
                    show_patch(&mut result.model, &patch, selection.patch_index);
                    review.patch = Some(patch.into());
                }
                Err(error) => {
                    result.model.message = format!("Staged patch unavailable · {error}");
                    result.model.snapshot = Some(TextModel {
                        empty_hint: error,
                        ..TextModel::default()
                    });
                    review.patch = None;
                }
            }
            cx.shell
                .set_comparison(Some((key.document, result.model.clone())));
            review.result = Some((key, result));
            return;
        }
        if let Some((revision, base)) = key.revision.zip(key.mark_base(&selection.target)) {
            Self::show_marks(
                key.document,
                revision,
                result
                    .hunks
                    .iter()
                    .flat_map(|hunk| hunk.marks())
                    .take(MAX_GUTTER_MARKS),
                base,
                cx,
            );
        }
        if !key.loading()
            && let Some(direction) = selection.arrival.take()
        {
            let arrival = match direction {
                Direction::Next => result.hunks.first(),
                Direction::Previous => result.hunks.last(),
            };
            if let Some(hunk) = arrival {
                let _ = reveal_working(cx, hunk.line);
                selection.reveal = Some((1, hunk.base_line()));
            }
        }
        result.model.reveal = selection.reveal;
        cx.shell
            .set_comparison(Some((key.document, result.model.clone())));
        review.result = Some((key, result));
    }

    fn step(&self, direction: Direction, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut review = self.review.borrow_mut();
        let ReviewState {
            selected,
            result,
            patch,
            ..
        } = &mut *review;
        let selection = selected
            .as_mut()
            .ok_or_else(|| CommandError::failed("Open a file from Git Changes"))?;
        let (key, result) = result
            .as_mut()
            .filter(|(key, _)| !key.loading() && self.is_current(key))
            .ok_or_else(|| CommandError::failed("Wait for the comparison to refresh"))?;
        if selection.staged_patch {
            let patch = patch
                .as_ref()
                .ok_or_else(|| CommandError::failed("Wait for the staged patch"))?;
            let count = crate::git::mutation::hunks(patch).len();
            let next = match direction {
                Direction::Next => Some(selection.patch_index + 1),
                Direction::Previous => selection.patch_index.checked_sub(1),
            };
            if let Some(next) = next.filter(|&index| index < count) {
                selection.patch_index = next;
                show_patch(&mut result.model, patch, next);
                cx.shell
                    .set_comparison(Some((key.document, result.model.clone())));
            } else {
                cx.shell
                    .set_status("No more staged hunks in this direction");
            }
            return Ok(());
        }
        // The missing side has one deletion hunk and no editor cursor.
        let cursor = cx.shell.cursor(key.document).map_or_else(
            || usize::from(key.missing && selection.reveal.is_some()),
            |point| point.line,
        );
        let next = match direction {
            Direction::Next => result.hunks.iter().find(|hunk| hunk.line > cursor),
            Direction::Previous => result
                .hunks
                .iter()
                .rev()
                .find(|hunk| hunk.line < cursor && !hunk.contains(cursor)),
        };
        if let Some(hunk) = next {
            reveal_working(cx, hunk.line)?;
            let sequence = selection.reveal.map_or(1, |(sequence, _)| sequence + 1);
            selection.reveal = Some((sequence, hunk.base_line()));
            result.model.reveal = selection.reveal;
            cx.shell
                .set_comparison(Some((key.document, result.model.clone())));
            return Ok(());
        }
        let neighbors = self
            .repositories
            .borrow()
            .neighbors(&selection.target, direction);
        drop(review);
        let mut skipped = false;
        for row in neighbors {
            if self.open_review(row, Some(direction), cx).is_ok() {
                return Ok(());
            }
            skipped = true;
        }
        if !skipped {
            cx.shell
                .set_status("No more changed files in this direction");
        } else {
            cx.shell
                .set_status("No more available changes in this direction");
        }
        Ok(())
    }

    pub(super) fn is_current(&self, key: &ReviewKey) -> bool {
        self.request
            .lock()
            .expect("Git request")
            .review
            .as_ref()
            .is_some_and(|(wanted, _)| wanted == key)
    }

    pub(super) fn comparison_target(&self, shell: &Shell) -> Option<Target> {
        let document = shell.active_document()?;
        shell.comparison(document.id)?;
        self.review
            .borrow()
            .selected
            .as_ref()
            .map(|selection| selection.target.clone())
    }

    pub(super) fn invalidate_review(&self) {
        let mut review = self.review.borrow_mut();
        review.sequence += 1;
        let serial = review.sequence;
        if let Some(selection) = review.selected.as_mut() {
            selection.serial = serial;
            selection.patch_index = 0;
        }
        review.patch = None;
    }

    pub(super) fn open_staged_patch(
        &self,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.invalidate_review();
        let mut review = self.review.borrow_mut();
        let selection = review
            .selected
            .as_mut()
            .ok_or_else(|| CommandError::failed("Open a staged change first"))?;
        selection.staged_patch = true;
        drop(review);
        self.update_documents(cx);
        Ok(())
    }

    pub(super) fn working_hunk(&self, shell: &Shell) -> Result<String, CommandError> {
        self.with_working_hunk(shell, |hunk| hunk.patch())
    }

    pub(super) fn with_working_hunk<T>(
        &self,
        shell: &Shell,
        use_hunk: impl FnOnce(&crate::git::review::Hunk) -> T,
    ) -> Result<T, CommandError> {
        let document = shell
            .active_document()
            .ok_or_else(|| CommandError::failed("Open an unstaged change first"))?;
        let review = self.review.borrow();
        let (_, result) = review
            .result
            .as_ref()
            .filter(|(key, _)| {
                !key.loading()
                    && !key.staged_patch
                    && key.document == document.id
                    && key.revision
                        == document
                            .provider
                            .session()
                            .map(|session| session.revision())
                    && self.is_current(key)
            })
            .ok_or_else(|| CommandError::failed("Wait for the comparison to refresh"))?;
        let line = shell.cursor(document.id).map_or(1, |point| point.line);
        result
            .hunks
            .iter()
            .find(|hunk| hunk.contains(line))
            .map(use_hunk)
            .ok_or_else(|| CommandError::failed("Place the cursor in an unstaged hunk"))
    }

    pub(super) fn staged_hunk(&self, shell: &Shell) -> Result<(Arc<[u8]>, usize), CommandError> {
        let document = shell
            .active_document()
            .ok_or_else(|| CommandError::failed("Review staged hunks first"))?;
        let review = self.review.borrow();
        let (_, result) = review
            .result
            .as_ref()
            .filter(|(key, _)| {
                key.staged_patch && key.document == document.id && self.is_current(key)
            })
            .ok_or_else(|| CommandError::failed("Choose Review Staged Hunks first"))?;
        let index = review
            .selected
            .as_ref()
            .expect("active comparison")
            .patch_index;
        let patch = review
            .patch
            .as_ref()
            .filter(|_| {
                result
                    .model
                    .snapshot
                    .as_ref()
                    .is_some_and(|view| view.selected.is_some())
            })
            .ok_or_else(|| CommandError::failed("The staged patch has no text hunks"))?;
        Ok((patch.clone(), index))
    }

    fn revert_target(&self, shell: &Shell) -> Result<(DocumentId, usize), CommandError> {
        let document = shell
            .active_document()
            .ok_or_else(|| CommandError::failed("Open a working file"))?;
        let session = document
            .provider
            .session()
            .ok_or_else(|| CommandError::failed("There is no editable working text"))?;
        let review = self.review.borrow();
        let (key, result) = review
            .result
            .as_ref()
            .filter(|(key, _)| {
                !key.staged_patch
                    && self.is_current(key)
                    && key.document == document.id
                    && key.revision == Some(session.revision())
            })
            .ok_or_else(|| CommandError::failed("Wait for the comparison to refresh"))?;
        let line = shell.cursor(key.document).map_or(1, |cursor| cursor.line);
        let index = result
            .hunks
            .iter()
            .position(|hunk| hunk.contains(line))
            .ok_or_else(|| CommandError::failed("Place the cursor in a working hunk"))?;
        Ok((document.id, index))
    }

    fn revert(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (document, index) = self.revert_target(cx.shell)?;
        let session = cx
            .shell
            .document(document)
            .and_then(|doc| doc.provider.session())
            .ok_or_else(|| CommandError::failed("There is no editable working text"))?;
        if let Some(reason) = cx
            .shell
            .file_reservation_reason(&session.path(), session.file_identity())
        {
            return Err(CommandError::failed(reason));
        }
        let review = self.review.borrow();
        let (key, result) = review.result.as_ref().expect("revert target checked");
        let revision = key.revision.expect("revert target has a session");
        result.hunks[index]
            .revert(&session, revision)
            .map_err(CommandError::failed)?;
        cx.shell.request_focus(FocusTarget::DocumentEditor);
        Ok(())
    }
}

/// Shows the exact index patch and highlights the hunk navigation selected.
fn show_patch(model: &mut ComparisonModel, patch: &[u8], index: usize) {
    let offsets = crate::git::mutation::hunks(patch);
    let first = offsets.first().copied().unwrap_or(patch.len());
    let selected = offsets.get(index).map(|&offset| {
        patch[first..offset]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count()
    });
    model.base_changes = Arc::from([]);
    model.message = if selected.is_some() {
        format!("Staged hunk {} of {}", index + 1, offsets.len())
    } else {
        "No staged text hunks".into()
    };
    let lines = model
        .snapshot
        .as_ref()
        .map(|model| model.lines.clone())
        .unwrap_or_else(|| {
            Arc::new(
                String::from_utf8_lossy(&patch[first..])
                    .split_terminator('\n')
                    .map(|text| retrowork_platform::TextLine {
                        text: text.to_owned(),
                        tone: if text.starts_with('+') {
                            Tone::Info
                        } else if text.starts_with('-') {
                            Tone::Error
                        } else {
                            Tone::Normal
                        },
                    })
                    .collect(),
            )
        });
    model.snapshot = Some(TextModel {
        lines,
        empty_hint: "No staged changes for this path".into(),
        selected,
        ..TextModel::default()
    });
}

fn reveal_working(cx: &mut CommandContext<'_>, line: usize) -> Result<(), CommandError> {
    if let Some(document) = cx.shell.active_document() {
        let provider = document.provider.clone();
        provider.handle(ViewEvent::Reveal(TextPoint::new(line, 1)), cx)?;
    }
    Ok(())
}

struct MissingWorking;

impl ViewProvider for MissingWorking {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel {
            empty_hint: "No working file on disk".into(),
            ..TextModel::default()
        })
    }
}

impl DocumentFactory for Git {
    fn open(&self, _: &str, _: &mut CommandContext<'_>) -> Result<OpenedDocument, CommandError> {
        Ok(OpenedDocument {
            title: "Missing Working File".into(),
            provider: Rc::new(MissingWorking),
        })
    }

    fn open_restored(
        &self,
        _: &str,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        Err(CommandError::failed(
            "Open missing-file comparisons from Git Changes",
        ))
    }
}
