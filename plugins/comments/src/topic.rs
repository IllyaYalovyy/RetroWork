//! What remarks on code are about, and which of them the assistant makes by itself.

use serde::{Deserialize, Serialize};

/// What a remark is about. The ones that matter most come first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Topic {
    /// Wrong behaviour.
    Mistake,
    /// Code that runs at the same time and gets in each other's way.
    Concurrency,
    /// Needless work.
    Performance,
    /// Names and comments that say something else than the code does.
    Naming,
    /// Parts that belong apart or together.
    Structure,
    /// Code for which the language has a better form.
    Idiom,
    /// Anything smaller.
    Nitpick,
    /// What the user asked for in their own words.
    Requested,
}

impl Topic {
    /// The topics that the user can switch on and off.
    pub(crate) const OFFERED: [Self; 7] = [
        Self::Mistake,
        Self::Concurrency,
        Self::Performance,
        Self::Naming,
        Self::Structure,
        Self::Idiom,
        Self::Nitpick,
    ];

    /// How a remark and the files name it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mistake => "mistake",
            Self::Concurrency => "concurrency",
            Self::Performance => "performance",
            Self::Naming => "naming",
            Self::Structure => "structure",
            Self::Idiom => "idiom",
            Self::Nitpick => "nitpick",
            Self::Requested => "requested",
        }
    }

    /// What a review looks for if it is on.
    pub(crate) fn sought(self) -> &'static str {
        match self {
            Self::Mistake => "mistakes",
            Self::Naming => "names",
            Self::Nitpick => "nitpicks",
            other => other.name(),
        }
    }

    /// What it is, for a model.
    pub fn meaning(self) -> &'static str {
        match self {
            Self::Mistake => {
                "wrong behaviour, a case that is not handled, an error that gets lost, a leak, a \
                 security hole"
            }
            Self::Concurrency => "a race, a deadlock, a lock that is held too long",
            Self::Performance => {
                "work that grows much faster than it must, or that is done again for nothing"
            }
            Self::Naming => "a name or a comment that says something else than what the code does",
            Self::Structure => {
                "parts that belong apart or together, repeated code, flags that make several \
                 functions of one"
            }
            Self::Idiom => {
                "code that works, but for which the language or its standard library has a \
                 clearly better form"
            }
            Self::Nitpick => "anything smaller",
            Self::Requested => "what the programmer asks for in their own words",
        }
    }
}

/// How far down the list of topics the assistant comments by itself. Each step contains
/// those before it.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Level {
    /// It makes no comments by itself.
    #[default]
    Off,
    /// Mistakes that do great harm.
    CriticalMistakes,
    /// All mistakes.
    Mistakes,
    /// Also code that gets in its own way or does needless work.
    ConcurrencyAndPerformance,
    /// Also names, comments and the division into parts.
    NamesAndStructure,
    /// Also code for which the language has a better form.
    Idiom,
    /// Also anything smaller.
    Nitpicks,
}

impl Level {
    /// All steps from the first to the last.
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::CriticalMistakes,
        Self::Mistakes,
        Self::ConcurrencyAndPerformance,
        Self::NamesAndStructure,
        Self::Idiom,
        Self::Nitpicks,
    ];

    /// What the user reads where they choose it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::CriticalMistakes => "Critical mistakes",
            Self::Mistakes => "All mistakes",
            Self::ConcurrencyAndPerformance => "Up to concurrency and performance",
            Self::NamesAndStructure => "Up to names and structure",
            Self::Idiom => "Up to idiom",
            Self::Nitpicks => "Up to nitpicks",
        }
    }

    /// What it comments on, the most important first.
    pub fn topics(self) -> &'static [Topic] {
        const ALL: &[Topic] = &Topic::OFFERED;
        let count = match self {
            Self::Off => 0,
            Self::CriticalMistakes | Self::Mistakes => 1,
            Self::ConcurrencyAndPerformance => 3,
            Self::NamesAndStructure => 5,
            Self::Idiom => 6,
            Self::Nitpicks => 7,
        };
        &ALL[..count]
    }

    /// Whether it comments on something about this `topic`.
    pub fn includes(self, topic: Topic, is_critical: bool) -> bool {
        self.topics().contains(&topic) && (is_critical || self != Self::CriticalMistakes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_step_contains_those_before_it() {
        for (before, after) in Level::ALL.iter().zip(&Level::ALL[1..]) {
            assert!(before < after);
            assert!(after.topics().starts_with(before.topics()));
        }
        assert!(Level::CriticalMistakes.includes(Topic::Mistake, true));
        assert!(!Level::CriticalMistakes.includes(Topic::Mistake, false));
        assert!(!Level::Mistakes.includes(Topic::Concurrency, false));
        assert!(Level::Nitpicks.includes(Topic::Nitpick, false));
    }
}
