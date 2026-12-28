//! Makes a rule from one change, which does the same to other code.

use std::{borrow::Cow, slice, sync::Arc};

use retrowork_host::{
    RawPath,
    place::Place,
    work::{Lost, Question},
};
use retrowork_platform::{EditorText, changes::line_changes};
use serde::{Deserialize, Serialize};

use super::{repository::Baseline, without::undone};
use crate::languages::language;

/// Why there is no change to take a rule from.
pub(super) const NO_CHANGE: &str = "Put the caret in changed lines first";

/// What a text was changed from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Before {
    /// The older text that a review shows.
    Text(Arc<str>),
    /// What Git has of the file.
    Staged(Arc<Baseline>),
}

/// Finds the rule that does elsewhere what was changed in a line of `file`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FindRule {
    pub(super) file: RawPath,
    pub(super) text: EditorText,
    pub(super) before: Before,
    /// Counted from zero.
    pub(super) line: usize,
}

impl Question for FindRule {
    const NAME: &'static str = "find the rule of a change";
    type Answer = Result<String, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let text = self.text.to_string();
        let (before, text) = match &self.before {
            Before::Text(before) => (&**before, Cow::Borrowed(&*text)),
            Before::Staged(baseline) => (&*baseline.text, baseline.stored(&text)),
        };
        let line = self.line..self.line + 1;
        let changes = line_changes(before, &text);
        let change = changes.iter().find(|change| change.touches(&line));
        let without = change.and_then(|change| undone(before, &text, slice::from_ref(change)));
        let without = without.ok_or(NO_CHANGE)?;
        let language =
            language(place, &self.file).ok_or("No module can repeat changes in this file")?;
        (language.rule)(&without, &text).ok_or_else(|| {
            "There is no rule for this. Change one expression or type, and use each value once"
                .into()
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
