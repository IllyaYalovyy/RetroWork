//! What remarks on code are about.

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
    pub(crate) fn meaning(self) -> &'static str {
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
