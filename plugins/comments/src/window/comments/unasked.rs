//! What the assistant comments on by itself: how far down the list of topics, and which of
//! these comments the user has seen or dismissed.

use retrowork_platform::{ActivationError, settings::SettingDefinition};

use super::*;
use crate::topic::{Level, Topic};

/// How far down the list of topics the assistant comments by itself.
const SETTING: &str = "assistant.unasked-comments";
/// It said before whether there are comments on critical mistakes.
const FORMER: &str = "suggestions.critical-comments";
/// How many dismissed comments show a model what the user does not want.
const MAX_EXAMPLES: usize = 10;

const OUTDATED: &str = "The code has changed, and this does not hold any more.";

/// An open comment that the assistant made by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unasked {
    /// Names it.
    pub id: ThreadId,
    /// What it is about.
    pub topic: Option<Topic>,
    /// The text, as Markdown.
    pub text: String,
    /// The first line that it was made on.
    pub code: String,
    /// The rows of its lines, counted from zero. `None` if the user deleted them.
    pub rows: Option<Range<usize>>,
    /// The first line of each block that the lines are or were in, the outermost first.
    pub within: Vec<String>,
}

/// Registers the choice of the user.
pub(super) fn setting(cx: &mut ActivationContext<'_>) -> Result<Setting<Level>, ActivationError> {
    let description = "How far down the list the assistant comments by itself. Each step \
                       contains those before it. When you have changed, saved and left a \
                       function, a model reads it, and a second one confirms what becomes a \
                       comment. Nothing that a compiler or a linter finds is said.";
    let definition = SettingDefinition::new(SETTING, Level::Off, description)
        .one_of(Level::ALL.map(|level| (level, level.label())))
        .replaces(FORMER, |on| {
            Some(match on.as_bool()? {
                true => Level::CriticalMistakes,
                false => Level::Off,
            })
        })
        .user_only();
    cx.setting(definition)
}

impl Comments {
    /// How far down the list of topics the assistant comments by itself.
    pub fn level(&self) -> Level {
        self.level.get()
    }

    /// Has the assistant comment by itself so far down the list from now on.
    pub(crate) fn set_level(&self, level: Level, shell: &mut Shell) -> Result<(), String> {
        self.settings.set_user(SETTING, &level, shell)
    }

    /// Why nobody comments, if no assistant is chosen.
    pub(crate) fn nobody(&self) -> Option<&'static str> {
        (self.assistant.name(ask::MODEL).is_none()).then_some(NO_ASSISTANT)
    }

    /// Says in the pane why the assistant does not comment by itself, or nothing.
    pub fn set_notice(&self, notice: Option<String>) {
        self.state.borrow_mut().notice = notice;
    }

    /// How many comments that the assistant made by itself are open and were not looked at.
    pub fn unread(&self) -> usize {
        let state = self.state.borrow();
        let threads = state.open_threads();
        threads.filter(|(_, _, thread)| thread.unread).count()
    }

    /// The open comments on the file at `path` that the assistant made by itself. Nothing is
    /// known of a file that is not open.
    pub fn unasked_on(&self, path: &Path) -> Vec<Unasked> {
        let state = self.state.borrow();
        let open = state.documents.values().find(|open| open.path == path);
        (open.into_iter().flat_map(|open| &open.places))
            .filter_map(|(id, place)| Some((id, place, state.thread(id)?)))
            .filter(|(_, _, thread)| thread.unasked && !thread.resolved)
            // Lines that are only not found can be in another version of the file.
            .filter(|(_, place, _)| !matches!(place, Place::Gone { deleted: false, .. }))
            .map(|(id, place, thread)| Unasked {
                id: id.clone(),
                topic: thread.topic,
                text: (thread.entries.first()).map_or_else(String::new, |it| it.text.clone()),
                code: thread.first_code().first().cloned().unwrap_or_default(),
                rows: place.rows().cloned(),
                within: match place {
                    Place::At(_) => thread.lines.within.clone(),
                    Place::Gone { lines, .. } => lines.within.clone(),
                },
            })
            .collect()
    }

    /// Settles a comment that the assistant made by itself because the code has changed, and
    /// says so there.
    pub fn outdate(&self, id: &ThreadId) {
        let mut state = self.state.borrow_mut();
        let Some(first) = state.thread(id).and_then(|thread| thread.entries.first()) else {
            return;
        };
        let entry = Entry {
            author: first.author.clone(),
            written: now(),
            edited: None,
            text: OUTDATED.into(),
        };
        let changes = [Change::Say(entry), Change::Resolve(true)];
        self.change(&mut state, changes.map(|it| (id.clone(), it)).into());
    }

    /// Whether the user dismissed a comment about this `topic` on the `row` of the file at
    /// `path`.
    pub fn is_dismissed(&self, path: &Path, row: usize, topic: Topic) -> bool {
        let state = self.state.borrow();
        let open = state.documents.values().find(|open| open.path == path);
        (open.into_iter().flat_map(|open| &open.places))
            .filter(|(_, place)| place.rows().is_some_and(|rows| rows.contains(&row)))
            .filter_map(|(id, _)| state.thread(id))
            .any(|thread| thread.dismissed.is_some() && thread.topic == Some(topic))
    }

    /// The comments that the user dismissed last in the repository of the file at `path`, the
    /// last one at the end.
    pub fn dismissed(&self, path: &Path) -> Vec<String> {
        let state = self.state.borrow();
        let open = state.documents.values().find(|open| open.path == path);
        let home = open
            .and_then(|open| open.file.as_ref())
            .map(|file| &file.home.name);
        let threads = (home.and_then(|home| state.kept.get(home))).map(|kept| &kept.threads);
        let mut dismissed: Vec<_> = (threads.into_iter().flat_map(BTreeMap::values))
            .filter_map(|thread| Some((thread.dismissed?, thread.entries.first()?)))
            .collect();
        dismissed.sort_by_key(|(when, _)| *when);
        let last = dismissed.split_off(dismissed.len().saturating_sub(MAX_EXAMPLES));
        last.into_iter()
            .map(|(_, entry)| entry.text.clone())
            .collect()
    }

    /// Puts a comment away for good that the assistant made by itself.
    pub(crate) fn dismiss(&self, id: &ThreadId) {
        let change = (id.clone(), Change::Dismiss(now()));
        self.change(&mut self.state.borrow_mut(), vec![change]);
    }

    /// Takes note that the user has looked at comments.
    pub(crate) fn seen(&self, ids: Vec<ThreadId>) {
        let mut state = self.state.borrow_mut();
        let is_unread = |id: &ThreadId| state.thread(id).is_some_and(|thread| thread.unread);
        let changes = (ids.into_iter().filter(is_unread))
            .map(|id| (id, Change::Read))
            .collect();
        self.change(&mut state, changes);
    }
}
