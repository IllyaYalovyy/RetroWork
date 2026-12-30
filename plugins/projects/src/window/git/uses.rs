//! The uses of something, such as a changed function, that a review shows
//! beside the changes.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

use retrowork_host::RawPath;
use retrowork_platform::{
    Shell, counted,
    review::{FileChange, FileUses, ReviewFile, ReviewUses, ShownUses},
};

use super::review::shown_text;
use crate::{git::review::Text, window::navigation};

/// The lines of one file, counted from zero.
struct Found {
    /// The path of the file in the worktree.
    path: RawPath,
    /// The text that the lines are from. Without one the file was not open, and
    /// they are from the text on disk.
    text: Text,
    /// Those that use it.
    lines: BTreeSet<usize>,
    /// Those that tell where the others are.
    around: BTreeSet<usize>,
}

/// The uses that the user looks at in a review.
pub(super) struct Uses {
    asked: ReviewUses,
    /// The files that have any, by their ids.
    files: BTreeMap<String, Found>,
    /// How many are in no file of the worktree.
    outside: usize,
    /// The file and the line where the user left the changes. The files that
    /// have none stand after this file.
    from: (String, usize),
    /// The files that had no changes when they were listed.
    guests: BTreeSet<String>,
    /// Whether the review still has to go to the first use.
    entering: bool,
}

impl Uses {
    /// The places of `asked` in the worktree at `root`. `before` are the uses
    /// that were shown until now.
    pub(super) fn new(
        asked: &ReviewUses,
        root: &Path,
        shell: &Shell,
        before: Option<&Self>,
    ) -> Self {
        let mut files = BTreeMap::new();
        let mut outside = 0;
        let uses =
            (asked.uses.iter()).map(|used| (&used.place.file, Some(used.place.line), used.within));
        let definition = &asked.definition;
        for (file, line, around) in uses.chain([(&definition.file, None, Some(definition.line))]) {
            let Ok(path) = file.strip_prefix(root) else {
                outside += usize::from(line.is_some());
                continue;
            };
            let found = (files.entry(navigation::file_id(path))).or_insert_with(|| Found {
                path: path.into(),
                text: shown_text(shell, file),
                lines: BTreeSet::new(),
                around: BTreeSet::new(),
            });
            found.lines.extend(line);
            found.around.extend(around);
        }
        let at = (asked.asked.file.strip_prefix(root))
            .map_or_else(|_| String::new(), navigation::file_id);
        let from = match before {
            Some(before) if before.guests.contains(&at) => before.from.clone(),
            _ => (at, asked.asked.line),
        };
        Self {
            asked: asked.clone(),
            files,
            outside,
            from,
            guests: BTreeSet::new(),
            entering: true,
        }
    }

    /// Whether these are the uses of what `other` is about.
    pub(super) fn are_of(&self, other: &ReviewUses) -> bool {
        self.asked.definition == other.definition
    }

    /// The files that the review has to show.
    pub(super) fn paths(&self) -> impl Iterator<Item = &RawPath> {
        self.files.values().map(|found| &found.path)
    }

    pub(super) fn are_in(&self, id: &str) -> bool {
        self.files.contains_key(id)
    }

    /// Whether the file `id` is listed for its uses only.
    pub(super) fn brought(&self, id: &str) -> bool {
        self.guests.contains(id)
    }

    /// The file and the line where the user left the changes.
    pub(super) fn from(&self) -> (String, usize) {
        self.from.clone()
    }

    /// Adds the uses to `files`. The files without changes come after the one
    /// where the user left the changes, and stay there when they are edited.
    pub(super) fn arrange(&mut self, files: Vec<Arc<ReviewFile>>) -> Vec<Arc<ReviewFile>> {
        let (mut listed, mut guests) = (Vec::new(), Vec::new());
        for mut file in files {
            if let Some(found) = self.files.get_mut(&file.id) {
                if found.text.is_none() {
                    found.text.clone_from(&file.working);
                }
                let uses = found.text.as_ref().map(|text| FileUses {
                    name: self.asked.name.clone(),
                    text: Arc::clone(text),
                    lines: found.lines.iter().copied().collect(),
                    around: found.around.iter().copied().collect(),
                });
                if file.change == FileChange::Unchanged && file.id != self.from.0 {
                    self.guests.insert(file.id.clone());
                }
                Arc::make_mut(&mut file).uses = uses.map(Arc::new);
            }
            if self.guests.contains(&file.id) {
                guests.push(file);
            } else {
                listed.push(file);
            }
        }
        let before = listed.iter().position(|file| file.id == self.from.0);
        let at = before.map_or(listed.len(), |at| at + 1);
        listed.splice(at..at, guests);
        listed
    }

    /// Where the way through the uses starts, as soon as the files that have
    /// them were read, which `kept` tells: at the first one in `files` after
    /// the place where the user asked. The user is led there once.
    pub(super) fn enter(
        &mut self,
        files: &[Arc<ReviewFile>],
        kept: &BTreeSet<RawPath>,
    ) -> Option<(String, usize)> {
        if !self.entering || !self.paths().all(|path| kept.contains(path)) {
            return None;
        }
        self.entering = false;
        let asked = &self.asked.asked;
        let here = (files.iter().position(|file| file.file == asked.file))
            .map(|index| (index, asked.line));
        let mut places = (files.iter().enumerate()).flat_map(|(index, file)| {
            let lines = file.uses.iter().flat_map(|uses| &uses.lines);
            lines.map(move |line| (index, *line))
        });
        let first = places.clone().next();
        let (index, line) = places.find(|place| Some(*place) > here).or(first)?;
        Some((files[index].id.clone(), line))
    }

    fn count(&self) -> usize {
        let found = self.files.values().map(|found| found.lines.len());
        self.outside + found.sum::<usize>()
    }

    /// What the review tells about all of them when it shows `files`.
    pub(super) fn shown(&self, files: &[Arc<ReviewFile>]) -> ShownUses {
        let listed = files.iter().filter_map(|file| file.uses.as_ref());
        let listed: usize = listed.map(|uses| uses.lines.len()).sum();
        let count = self.count();
        ShownUses {
            name: self.asked.name.clone(),
            count,
            missing: if self.entering { 0 } else { count - listed },
        }
    }

    /// Tells the user what was found.
    pub(super) fn summary(&self) -> String {
        let files = self.files.values().filter(|found| !found.lines.is_empty());
        let outside = match self.outside {
            0 => String::new(),
            count => format!(" and {count} outside this worktree"),
        };
        format!(
            "Found {} of `{}` in {}{outside}",
            counted(self.count() - self.outside, "use"),
            self.asked.name,
            counted(files.count(), "file"),
        )
    }
}
