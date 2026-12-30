//! What a review looks for, as the user chose it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::topic::Topic;

/// What the user wants reviews to look for from now on.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Choices {
    pub(crate) topics: BTreeSet<Topic>,
    /// What else they look for, in the user's own words, by the name of the home.
    #[serde(default)]
    pub(crate) wishes: BTreeMap<String, String>,
}

impl Default for Choices {
    /// All topics but the least important one.
    fn default() -> Self {
        let topics = Topic::OFFERED.into_iter();
        Self {
            topics: topics.filter(|topic| *topic != Topic::Nitpick).collect(),
            wishes: BTreeMap::new(),
        }
    }
}

impl Choices {
    /// The words for the files of `home`.
    pub(crate) fn wish(&self, home: &str) -> &str {
        self.wishes.get(home).map_or("", String::as_str)
    }

    /// What a review of files of `home` looks for.
    pub(crate) fn aim(&self, home: &str) -> Result<Aim, String> {
        let wish = self.wish(home).trim().to_owned();
        if self.topics.is_empty() && wish.is_empty() {
            return Err(NO_AIM.into());
        }
        let mut topics = self.topics.clone();
        topics.extend((!wish.is_empty()).then_some(Topic::Requested));
        Ok(Aim { topics, wish })
    }
}

/// What to do before a review can look for anything.
pub(crate) const NO_AIM: &str = "Switch on a topic, or say what to look for";

/// What one review looks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Aim {
    /// With [`Topic::Requested`] if there is a wish.
    pub(crate) topics: BTreeSet<Topic>,
    wish: String,
}

impl Aim {
    /// The topics for the model, one in each line. Changes can also be wrong in
    /// what they do to other code.
    pub(crate) fn list(&self, of_changes: bool) -> String {
        let line = |topic: &Topic| {
            let more = match topic {
                Topic::Mistake if of_changes => {
                    ", code elsewhere that the change breaks or forgets, a test or a document \
                     that is wrong now"
                        .to_owned()
                }
                Topic::Requested => format!(": {}", self.wish),
                _ => String::new(),
            };
            format!("- {}: {}{more}\n", topic.name(), topic.meaning())
        };
        self.topics.iter().map(line).collect()
    }

    /// Tells it in words, such as `mistakes, names and “magic numbers”`.
    pub(crate) fn words(&self) -> String {
        let mut words: Vec<_> = (self.topics.iter())
            .map(|topic| match topic {
                Topic::Requested => format!("“{}”", self.wish),
                topic => topic.sought().to_owned(),
            })
            .collect();
        match words.pop() {
            Some(last) if words.is_empty() => last,
            Some(last) => format!("{} and {last}", words.join(", ")),
            None => String::new(),
        }
    }
}
