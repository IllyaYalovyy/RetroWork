//! Assistant: a bundled module that answers questions about code with a
//! language model.
//!
//! A module that wants help describes with a [`Topic`] what the model is to do
//! and which form its answer has. The user chooses in the settings who
//! answers. Until then nothing is sent anywhere.
//!
//! Claude answers through its command line program, with the login that the
//! user has there. The program changes nothing and runs nothing. It sees the
//! question, and the files of a folder if the topic names one.

mod claude;
mod hidden;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_platform::{
    ActivationContext, ActivationError, Inbox, Module, ModuleManifest, Shell,
    settings::{Setting, SettingDefinition, Settings},
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use claude::Listener;

/// Module id.
pub const MODULE_ID: &str = "retrowork.assistant";

/// Names who answers.
const PROVIDER: &str = "assistant.provider";
/// Lists the hidden files that a model may see.
const HIDDEN: &str = "assistant.hidden-files";

/// Who answers questions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Nobody. Nothing is sent.
    #[default]
    None,
    /// Claude, through the program `claude` and the login that it has.
    Claude,
}

/// Which of the models that the user chose answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// A quick one, for suggestions while the user writes.
    Quick,
    /// A capable one, for what the user asks.
    Capable,
}

/// What a kind of question has in common.
pub struct Topic {
    /// Who is asked.
    pub model: Model,
    /// What the model is to do.
    pub instructions: String,
    /// The JSON schema of the answer.
    pub schema: Value,
    /// The folder whose files the model may read, except hidden ones that the
    /// user did not open to it. Without one it sees nothing but the question.
    pub folder: Option<PathBuf>,
}

/// What a model said.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// The answer in the form of the topic's schema.
    pub value: Value,
    /// Its price in US dollars at the public rates, if the model tells it. With
    /// a subscription nothing is charged.
    pub price: Option<f64>,
}

/// What is heard from a model that was asked.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    /// It reads this file.
    Reads(String),
    /// It looks for this text in the files.
    Searches(String),
    /// Its answer, or why there is none. It is the last that is heard.
    Answer(Result<Answer, String>),
}

/// Finds a model for the questions of other modules.
pub struct Assistant {
    provider: Setting<Provider>,
    quick: Setting<String>,
    capable: Setting<String>,
    program: Setting<String>,
    /// The hidden files that a model may see.
    opened: Setting<Vec<String>>,
    settings: Rc<Settings>,
}

impl Assistant {
    /// Who answers, or `None` if nobody does.
    pub fn name(&self) -> Option<&'static str> {
        match self.provider.get() {
            Provider::None => None,
            Provider::Claude => Some("Claude"),
        }
    }

    /// Who answers with this model, as shown beside the answers, such as
    /// `Claude (haiku)`.
    pub fn signature(&self, model: Model) -> Option<String> {
        Some(format!("{} ({})", self.name()?, self.model(model)))
    }

    fn model(&self, model: Model) -> String {
        match model {
            Model::Quick => self.quick.get(),
            Model::Capable => self.capable.get(),
        }
    }

    /// Lets `provider` answer from now on, as the user asked.
    pub fn choose(&self, provider: Provider, shell: &mut Shell) -> Result<(), String> {
        self.settings.set_user(PROVIDER, &provider, shell)
    }

    /// Whether a question may tell what is in the file at `path`, or why not:
    /// nobody gets a hidden file that the user did not open. The path starts from
    /// the folder of the project. That of a file outside of projects is absolute,
    /// so that all folders around it count.
    pub fn may_see(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        if hidden::is_open(&self.opened.get(), path) {
            return Ok(());
        }
        let name = self.name().unwrap_or("The assistant");
        let path = match path.is_absolute() {
            true => return Err(format!("{name} gets no hidden files outside of projects")),
            false => path.display(),
        };
        Err(format!(
            "{name} gets no hidden files. Add {path} to {HIDDEN} in the settings if it may read it."
        ))
    }

    /// Gets a model ready for one question about `topic`. That takes a while,
    /// and can be done before it is clear whether there is a question. What is
    /// heard comes through `inbox`, the one of the module that asks, so that it
    /// can use its services then.
    pub fn listen(&self, topic: &Topic, inbox: Inbox) -> Result<Listener, String> {
        match self.provider.get() {
            Provider::None => Err("No assistant is chosen in the settings".into()),
            Provider::Claude => {
                let model = self.model(topic.model);
                Listener::start(
                    &self.program.get(),
                    &model,
                    topic,
                    &self.opened.get(),
                    inbox,
                )
            }
        }
    }
}

/// The Assistant module.
pub struct AssistantModule;

impl Module for AssistantModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Assistant", Version::new(0, 1, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let provider = cx.setting(
            SettingDefinition::new(
                PROVIDER,
                Provider::None,
                "Who answers questions about your code. Claude does through its program and \
                 your login there. That sends code to this service: what you ask about and, \
                 for that, other files of the project; also the structs that you pause in and \
                 the functions that you change while the Suggestions pane is open.",
            )
            .one_of([(Provider::None, "Nobody"), (Provider::Claude, "Claude")])
            .user_only(),
        )?;
        let capable = cx.setting(
            SettingDefinition::new(
                "assistant.model",
                "sonnet".to_owned(),
                "The model that answers what you ask and reads the functions that you change, \
                 by the name the program has for it, such as \"sonnet\" or \"opus\".",
            )
            .user_only(),
        )?;
        let quick = cx.setting(
            SettingDefinition::new(
                "assistant.quick-model",
                "haiku".to_owned(),
                "The model that proposes fields and values for structs, where a quick answer \
                 counts.",
            )
            .user_only(),
        )?;
        let program = cx.setting(
            SettingDefinition::new(
                "assistant.program",
                "claude".to_owned(),
                "The command line program of Claude: its name, or its path when it is not in \
                 PATH.",
            )
            .user_only(),
        )?;
        let opened = cx.setting(
            SettingDefinition::new(
                HIDDEN,
                Vec::new(),
                "The hidden files that the assistant may read, by their paths from the folder of \
                 the project, such as .cargo/config.toml. A folder stands for the files in it. \
                 All other files and folders whose names start with a dot stay closed to it, \
                 because they can hold secrets.",
            )
            .check(|paths: &Vec<String>| paths.iter().try_for_each(|path| hidden::check(path)))
            .user_only(),
        )?;
        cx.provide(Rc::new(Assistant {
            provider,
            quick,
            capable,
            program,
            opened,
            settings: cx.require_service()?,
        }))
    }
}
