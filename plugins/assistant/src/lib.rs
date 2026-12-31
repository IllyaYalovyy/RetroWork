//! Assistant: a bundled module that answers questions about code with a
//! language model.
//!
//! A module that wants help describes with a [`Topic`] what the model is to do
//! and which form its answer has. The user chooses in the settings who
//! answers. Until then nothing is sent anywhere.
//!
//! Claude and the models of OpenAI answer through their command line programs,
//! with the login that the user has there, and others through a server, which can
//! run on the user's machine. They change nothing and run nothing. They see the
//! question, and the files of a folder if the topic names one.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod claude;
mod codex;
mod files;
mod hidden;
mod serve;
mod server;
mod talk;
#[cfg(feature = "window")]
mod window;

use std::path::PathBuf;

use retrowork_host::work::Works;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use serve::serve_files;
#[cfg(feature = "window")]
pub use window::*;

/// What the module tells about its version, also to the program of a model.
const VERSION: Version = Version::new(0, 1, 0);

/// Which of the models that the user chose answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Model {
    /// A quick one, for suggestions while the user writes.
    Quick,
    /// A capable one, for what the user asks.
    Capable,
    /// One that reads every function that the user changed, and tells what it notices.
    Reading,
    /// One that decides which of these remarks the user gets to see.
    Confirming,
}

impl Model {
    /// Whether it looks at the functions that the user changed.
    fn is_for_functions(self) -> bool {
        matches!(self, Self::Reading | Self::Confirming)
    }

    /// The setting with its name.
    fn setting(self) -> &'static str {
        match self {
            Self::Quick => "assistant.quick-model",
            Self::Capable => "assistant.model",
            Self::Reading => "assistant.reading-model",
            Self::Confirming => "assistant.confirming-model",
        }
    }
}

/// What a kind of question has in common.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Topic {
    /// What the answer is for, in a few words for the user, such as `Answer to a comment`.
    pub purpose: String,
    /// Who is asked.
    pub model: Model,
    /// What the model is to do.
    pub instructions: String,
    /// The JSON schema of the answer.
    #[serde(with = "retrowork_host::json")]
    pub schema: Value,
    /// The folder of a project whose files the model may read, except hidden ones that the
    /// user did not open to it. Without one it sees nothing but the question.
    pub folder: Option<PathBuf>,
}

/// What a model said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// The answer in the form of the topic's schema.
    #[serde(with = "retrowork_host::json")]
    pub value: Value,
    /// Its price in US dollars at the public rates, if the model tells it. With
    /// a subscription nothing is charged.
    pub price: Option<f64>,
}

/// What is heard from a model that was asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Heard {
    /// It reads this file.
    Reads(String),
    /// It looks for this text in the files.
    Searches(String),
    /// Its answer, or why there is none. It is the last that is heard.
    Answer(Result<Answer, String>),
    /// The user stopped all that models do. It is the last that is heard. Whoever asked
    /// does what its own button for that does.
    Stopped,
}

/// Why there is no answer to a question that the user stopped.
pub const STOPPED: &str = "You stopped this";

impl Heard {
    /// The answer, or why there is none, if nothing more will be heard.
    pub fn end(self) -> Option<Result<Answer, String>> {
        match self {
            Self::Reads(_) | Self::Searches(_) => None,
            Self::Answer(answer) => Some(answer),
            Self::Stopped => Some(Err(STOPPED.into())),
        }
    }

    /// What a model does, by what it tells a tool.
    fn from_tool(arguments: &Value) -> Option<Self> {
        let text = |name: &str| {
            (arguments[name].as_str().filter(|text| !text.is_empty())).map(str::to_owned)
        };
        (text("pattern").map(Self::Searches))
            .or_else(|| text("file_path").or_else(|| text("path")).map(Self::Reads))
    }
}

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works.add::<talk::AskModel>().add::<files::UseTool>();
}
