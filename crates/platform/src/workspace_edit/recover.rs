//! Cleans up after interrupted edits, before any work looks at their files.

use std::io;
use std::path::Path;

use retrowork_host::{
    files::{Files, Kind, RANDOM_LETTERS},
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

use crate::recovery::Notice;

use super::journal::{ARCHIVED, EditJournals, Handoff, Journal, PREFIX, RETIRED, delete_retired};

/// What earlier sessions have left of their edits.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Recovered {
    pub notices: Vec<Notice>,
    /// Unsaved texts to keep before [`ForgetEdit`] deletes the journals they are in.
    pub handoffs: Vec<Handoff>,
}

/// Asks what became of the edits that earlier sessions have left.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct RecoveredEdits;

impl Question for RecoveredEdits {
    const NAME: &'static str = "recovered edits";
    type Answer = Recovered;

    fn answer(self, place: &Place) -> Recovered {
        let journals = place.shared::<EditJournals>().next();
        journals.map_or_else(Recovered::default, EditJournals::take_recovered)
    }

    fn lost(lost: Lost) -> Recovered {
        let message = format!("Cannot look for interrupted edits: {lost}");
        Recovered {
            notices: vec![Notice::warning(message)],
            handoffs: Vec::new(),
        }
    }
}

/// Deletes the journal of an edit whose unsaved texts are kept elsewhere by now.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ForgetEdit(pub String);

impl Question for ForgetEdit {
    const NAME: &'static str = "forget an edit";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let mut journals = place.shared::<EditJournals>();
        (journals.try_for_each(|journals| journals.forget(&self.0)))
            .map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Takes interrupted edits back and deletes the journals of finished ones. No work
/// of the place starts before this has ended, so none sees half an edit.
pub(crate) fn recover(place: &Place) {
    for journals in place.shared::<EditJournals>() {
        let mut recovered = Recovered::default();
        if let Err(error) = recover_all(place.files(), journals, &mut recovered) {
            let message = format!("Cannot look for interrupted edits: {error}");
            recovered.notices.push(Notice::warning(message));
        }
        journals.set_recovered(recovered);
    }
}

fn recover_all(
    files: &Files,
    journals: &EditJournals,
    recovered: &mut Recovered,
) -> io::Result<()> {
    let entries = match files.read_dir(journals.directory()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.name.to_string_lossy();
        let path = journals.directory().join(&entry.name);
        let done = if entry.kind != Kind::Folder {
            continue;
        } else if name.strip_prefix(RETIRED).is_some_and(is_journal) {
            check_private(files, &path).and_then(|()| delete_retired(files, &path))
        } else if is_journal(&name) && !files.exists(&path.join(ARCHIVED)) {
            recover_one(files, &path, journals, recovered)
        } else {
            continue;
        };
        if let Err(error) = done {
            recovered.notices.push(Notice::warning(format!(
                "Cannot recover the interrupted edit in {}: {error}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn is_journal(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|letters| {
        letters.len() == RANDOM_LETTERS && letters.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

/// Refuses a journal that somebody else could have written.
fn check_private(files: &Files, path: &Path) -> io::Result<()> {
    let found = files.symlink_metadata(path)?;
    if !found.is_dir() || found.owner != files.user() || found.mode & 0o077 != 0 {
        return Err(io::Error::other("others have access to its folder"));
    }
    Ok(())
}

fn recover_one(
    files: &Files,
    path: &Path,
    journals: &EditJournals,
    recovered: &mut Recovered,
) -> io::Result<()> {
    check_private(files, path)?;
    let Some(mut journal) = Journal::open(files, path)? else {
        return Ok(());
    };
    let is_committed = journal.is_committed();
    let unrestored = if is_committed {
        journal.changed_removals()?
    } else {
        journal.take_back()
    };
    if unrestored.is_empty() && !is_committed && journal.has_begun() {
        recovered.notices.push(Notice {
            message: "Took back an edit that was interrupted".to_owned(),
            is_warning: false,
        });
    }
    (recovered.notices).extend(unrestored.iter().map(Notice::warning));
    match journal.handoff() {
        // Held, so that no other window takes the texts as well.
        Some(handoff) => {
            recovered.handoffs.push(handoff);
            let cleaned = journal.clean_up().map(drop);
            journals.hold(journal);
            cleaned
        }
        None => journal.close(),
    }
}
