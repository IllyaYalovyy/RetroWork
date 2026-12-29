//! Back and Forward through the places the user navigated away from.
//!
//! Every navigation reaches its target document as [`ViewEvent::Jump`], which
//! is where the place left behind is recorded. Back and Forward move the
//! cursor with [`ViewEvent::Reveal`], so walking the history does not add to
//! it.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_platform::{
    CommandContext, Document, DocumentId, DocumentKind, DocumentObserver, Shell, TextPoint, Tone,
    ViewEvent, document_file,
};

use crate::{DOCUMENT_SOURCE, works::CheckFiles};

/// How many places each direction keeps; the oldest is forgotten first.
pub(crate) const HISTORY_LIMIT: usize = 50;

/// A jump within one file is recorded when it moves more lines than this.
const NEARBY_LINES: usize = 10;

/// Which way to walk the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Back,
    Forward,
}

impl Direction {
    fn reverse(self) -> Self {
        match self {
            Self::Back => Self::Forward,
            Self::Forward => Self::Back,
        }
    }
}

/// A cursor position in a source file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Location {
    /// The source document's resource, which is the file's path.
    resource: String,
    point: TextPoint,
    /// The document that showed the file as a part of itself, such as a review.
    host: Option<DocumentId>,
}

/// The places to return to and the document the user was in last.
#[derive(Default)]
pub(crate) struct History {
    /// The last source document that was active; it stays while another kind
    /// of document, such as a file search, is in front.
    last_source: Cell<Option<DocumentId>>,
    /// The document that held it then, if it had no tab of its own in front.
    last_host: Cell<Option<DocumentId>>,
    back: RefCell<VecDeque<Location>>,
    forward: RefCell<VecDeque<Location>>,
    /// The file and the place that the user looked at last.
    looked_at: RefCell<Option<(String, TextPoint)>>,
    /// The steps that were asked for. The first one looks at its files.
    steps: RefCell<VecDeque<Direction>>,
    /// Where the last step went.
    went_to: RefCell<Option<Location>>,
}

impl History {
    fn places(&self, direction: Direction) -> &RefCell<VecDeque<Location>> {
        match direction {
            Direction::Back => &self.back,
            Direction::Forward => &self.forward,
        }
    }

    /// Adds `location` as the next place in `direction`, once, and forgets the
    /// oldest place beyond the limit.
    fn push(&self, direction: Direction, location: Location) {
        let mut places = self.places(direction).borrow_mut();
        if places.back() == Some(&location) {
            return;
        }
        places.push_back(location);
        if places.len() > HISTORY_LIMIT {
            places.pop_front();
        }
    }

    /// Where the user is: the cursor of the active source document, or of the
    /// last one while something else is in front. Before that document has loaded
    /// and shown its cursor it is the place that a step went to there, or `None`.
    fn current(&self, shell: &Shell) -> Option<Location> {
        let document = (shell.active_document())
            .filter(|document| document.kind.as_str() == DOCUMENT_SOURCE)
            .or_else(|| shell.document(self.last_source.get()?))?;
        let is_loaded = document.provider.loaded() == Some(Ok(()));
        let Some(point) = shell.cursor(document.id).filter(|_| is_loaded) else {
            let place = self.went_to.borrow().clone();
            return place.filter(|place| place.resource == document.resource);
        };
        let host = if shell.active_document().map(|active| active.id) == Some(document.id) {
            host_of(shell, document.id)
        } else {
            self.last_host.get()
        };
        Some(Location {
            resource: document.resource.clone(),
            point,
            host,
        })
    }

    /// Records the place a jump leaves, before the target document moves its
    /// cursor to `target`. The target is the active document; the place left
    /// is the last source document seen at the end of an earlier turn. A jump
    /// within the same file counts when it goes far or an explicit result requests it.
    pub(crate) fn jumped(&self, shell: &Shell, target: Option<TextPoint>, exact: bool) {
        let Some((left, point)) = self.left(shell) else {
            return;
        };
        let same_file = shell.active_document().is_some_and(|to| to.id == left.id);
        let far = match target {
            _ if !same_file => true,
            Some(target) if exact => target != point,
            Some(target) => target.line.abs_diff(point.line) > NEARBY_LINES,
            None => false,
        };
        if far {
            self.forward.borrow_mut().clear();
            self.push(
                Direction::Back,
                Location {
                    resource: left.resource.clone(),
                    point,
                    host: self.last_host.get(),
                },
            );
        }
    }

    /// Where the user was at the end of an earlier turn.
    fn left<'a>(&self, shell: &'a Shell) -> Option<(&'a Document, TextPoint)> {
        let left = shell.document(self.last_source.get()?)?;
        let is_loaded = left.provider.loaded() == Some(Ok(()));
        Some((left, shell.cursor(left.id).filter(|_| is_loaded)?))
    }

    /// Records the place that a look at `target` leaves, unless the user only
    /// looked at that one, too. So Back returns to where they came from, however
    /// many places they looked at. The active document has the target.
    pub(crate) fn looked(&self, shell: &Shell, target: TextPoint) {
        let was_a_look = self.left(shell).is_none_or(|(left, point)| {
            let looked_at = self.looked_at.borrow();
            (looked_at.as_ref()).is_some_and(|(file, at)| *file == left.resource && *at == point)
        });
        if !was_a_look {
            self.jumped(shell, Some(target), true);
        }
        let shown = shell.active_document().map(|to| to.resource.clone());
        self.looked_at.replace(shown.map(|file| (file, target)));
    }

    /// Why Back or Forward cannot run now, for command availability.
    pub(crate) fn available(&self, direction: Direction) -> Result<(), String> {
        if self.places(direction).borrow().is_empty() {
            return Err(match direction {
                Direction::Back => "No earlier location".into(),
                Direction::Forward => "No later location".into(),
            });
        }
        Ok(())
    }

    /// Moves to the nearest place in `direction` that differs from the current
    /// one and whose file can still be read, and keeps the current place for
    /// the way back. Places of files that are gone are dropped and reported in
    /// the status and Output, also while a tab still shows their text.
    ///
    /// The files have to be looked at first. A step that is asked for in the meantime
    /// follows this one.
    pub(crate) fn go(self: &Rc<Self>, direction: Direction, cx: &CommandContext<'_>) {
        let is_waiting = !self.steps.borrow().is_empty();
        self.steps.borrow_mut().push_back(direction);
        if !is_waiting {
            self.look(direction, cx);
        }
    }

    /// Asks which files of the places in `direction` can be read, and moves then.
    fn look(self: &Rc<Self>, direction: Direction, cx: &CommandContext<'_>) {
        let here = self.current(cx.shell);
        let mut files: Vec<PathBuf> = Vec::new();
        for place in self.places(direction).borrow().iter().rev() {
            let path = Path::new(&place.resource);
            if Some(place) != here.as_ref() && !files.iter().any(|file| file == path) {
                files.push(path.to_owned());
            }
        }
        let history = Rc::clone(self);
        let looked = move |answer, cx: &mut CommandContext<'_>| {
            match answer {
                Ok(unreadable) => history.step(direction, &unreadable, cx),
                Err(reason) => cx.shell.report_failure(reason),
            }
            history.steps.borrow_mut().pop_front();
            let next = history.steps.borrow().front().copied();
            if let Some(direction) = next {
                history.look(direction, cx);
            }
        };
        (cx.services.host()).ask(CheckFiles(files), looked).detach();
    }

    /// Moves one step in `direction`, past the places in the `unreadable` files.
    fn step(
        &self,
        direction: Direction,
        unreadable: &BTreeMap<PathBuf, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let here = self.current(cx.shell);
        let mut skipped = None;
        loop {
            let Some(place) = self.places(direction).borrow_mut().pop_back() else {
                break;
            };
            if Some(&place) == here.as_ref() {
                continue;
            }
            if let Some(reason) = unreadable.get(Path::new(&place.resource)) {
                let message = format!("Skipped {}:{}: {reason}", place.resource, place.point);
                cx.shell.output().append(&message, Tone::Warning);
                skipped = Some(message);
                continue;
            }
            if let Some(here) = here {
                self.push(direction.reverse(), here);
            }
            cx.shell.set_status("");
            self.went_to.replace(Some(place.clone()));
            // A place in a review is shown there while the review is open.
            if let Some(host) = place.host {
                cx.shell.activate_open_document(host);
            }
            cx.shell.go_to_document(
                DocumentKind::literal(DOCUMENT_SOURCE),
                place.resource,
                ViewEvent::Reveal(place.point),
            );
            break;
        }
        if let Some(message) = skipped {
            cx.shell.set_status(message);
        }
    }
}

/// The document in front when it shows `document`, the active one, as a part
/// of itself.
fn host_of(shell: &Shell, document: DocumentId) -> Option<DocumentId> {
    let front = shell.front_document()?.id;
    (front != document).then_some(front)
}

impl DocumentObserver for History {
    fn documents_changed(&self, shell: &Shell) {
        if let Some(document) = shell.active_document()
            && document.kind.as_str() == DOCUMENT_SOURCE
        {
            self.last_source.set(Some(document.id));
            self.last_host.set(host_of(shell, document.id));
        }
    }

    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        for places in [&self.back, &self.forward] {
            for place in places.borrow_mut().iter_mut() {
                let moved = document_file::moved_path(place.resource.as_ref(), source, destination);
                if let Some(path) = moved {
                    place.resource = path.display().to_string();
                }
            }
        }
    }
}
