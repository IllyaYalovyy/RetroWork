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

mod claude;
mod codex;
mod files;
mod hidden;
mod listener;
mod serve;
mod server;
mod talk;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use files::UseTool;
use retrowork_host::work::Works;
use retrowork_platform::{
    ActivationContext, ActivationError, Module, ModuleManifest, Shell,
    host::Host,
    settings::{Setting, SettingDefinition, Settings},
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use server::Server;
use talk::{AskModel, Reached};

pub use listener::Listener;
pub use serve::serve_files;

/// Module id.
pub const MODULE_ID: &str = "retrowork.assistant";
/// What the module tells about its version, also to the program of a model.
const VERSION: Version = Version::new(0, 1, 0);

/// Names who answers.
const PROVIDER: &str = "assistant.provider";
/// What the links begin with that choose who answers.
const LINK: &str = "assistant:";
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
    /// The models of OpenAI, through the program `codex` and the login that it
    /// has.
    Codex,
    /// A model on a server, which can be the user's machine.
    Server,
}

impl Provider {
    /// The provider that stands before the name of a model.
    fn named(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "server" => Some(Self::Server),
            _ => None,
        }
    }

    /// What it calls the model that is right for most users. Nobody knows the
    /// models of a server.
    fn usual(self, model: Model) -> &'static str {
        match (self, model) {
            (Self::Claude, Model::Quick) => "haiku",
            (Self::Claude, Model::Capable) => "sonnet",
            (Self::Codex, Model::Quick) => "gpt-6-luna",
            (Self::Codex, Model::Capable) => "gpt-6.2-sol",
            (Self::None | Self::Server, _) => "",
        }
    }
}

/// Which of the models that the user chose answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Model {
    /// A quick one, for suggestions while the user writes.
    Quick,
    /// A capable one, for what the user asks.
    Capable,
}

impl Model {
    /// The setting with its name.
    fn setting(self) -> &'static str {
        match self {
            Self::Quick => "assistant.quick-model",
            Self::Capable => "assistant.model",
        }
    }
}

/// What a kind of question has in common.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Topic {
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
}

impl Heard {
    /// What a model does, by what it tells a tool.
    fn from_tool(arguments: &Value) -> Option<Self> {
        let text = |name: &str| {
            (arguments[name].as_str().filter(|text| !text.is_empty())).map(str::to_owned)
        };
        (text("pattern").map(Self::Searches))
            .or_else(|| text("file_path").or_else(|| text("path")).map(Self::Reads))
    }
}

/// Finds a model for the questions of other modules.
pub struct Assistant {
    provider: Setting<Provider>,
    quick: Setting<String>,
    capable: Setting<String>,
    claude: Setting<String>,
    codex: Setting<String>,
    server: Setting<String>,
    key: Setting<String>,
    /// The hidden files that a model may see.
    opened: Setting<Vec<String>>,
    settings: Rc<Settings>,
}

impl Assistant {
    /// Who answers with this model and what they call it, as the settings say.
    fn choice(&self, model: Model) -> (Provider, String) {
        let provider = self.provider.get();
        let name = match model {
            Model::Quick => self.quick.get(),
            Model::Capable => self.capable.get(),
        };
        // The names of some models have a colon, too.
        let other = (name.split_once(':'))
            .and_then(|(provider, name)| Some((Provider::named(provider)?, name)));
        let (provider, name) = match other {
            Some(other) if provider != Provider::None => other,
            _ => (provider, &*name),
        };
        let name = if name.is_empty() {
            provider.usual(model)
        } else {
            name
        };
        (provider, name.to_owned())
    }

    /// Who answers with this model, or `None` if nobody does.
    pub fn name(&self, model: Model) -> Option<String> {
        match self.choice(model).0 {
            Provider::None => None,
            Provider::Claude => Some("Claude".into()),
            Provider::Codex => Some("Codex".into()),
            Provider::Server => Some(server::name(&self.server.get())),
        }
    }

    /// Who answers with this model, as shown beside the answers, such as
    /// `Claude (haiku)`.
    pub fn signature(&self, model: Model) -> Option<String> {
        let name = self.name(model)?;
        Some(match self.choice(model).1 {
            model if model.is_empty() => name,
            model => format!("{name} ({model})"),
        })
    }

    /// Offers the user everybody who can answer, as Markdown with links that
    /// [`Self::follow`] understands.
    pub fn offer() -> String {
        let link = |provider: &str, title: &str| format!("[{title}]({LINK}{provider})");
        format!(
            "{} · {} · {}\n\nClaude and Codex answer through the programs `claude` and `codex` with \
             your login there, and your code goes to Anthropic or OpenAI. A local model runs on \
             your machine, for example with Ollama, and your code stays there.",
            link("claude", "Use Claude"),
            link("codex", "Use Codex"),
            link("server", "Use a Local Model"),
        )
    }

    /// Lets the provider answer from now on that the user chose with a link of
    /// [`Self::offer`]. Other links are not followed. There is no offer once
    /// somebody answers, so a link of this kind is refused then: it can be in what a
    /// model says, and would send the code to somebody else.
    pub fn follow(&self, link: &str, shell: &mut Shell) -> Option<Result<(), String>> {
        let provider = Provider::named(link.strip_prefix(LINK)?)?;
        if let Some(name) = self.name(Model::Capable) {
            return Some(Err(format!(
                "{name} answers already. Choose another assistant in the settings."
            )));
        }
        Some(self.settings.set_user(PROVIDER, &provider, shell))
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
        let name = self.name(Model::Capable);
        let name = name.unwrap_or_else(|| "The assistant".into());
        let path = match path.is_absolute() {
            true => return Err(format!("{name} gets no hidden files outside of projects")),
            false => path.display(),
        };
        Err(format!(
            "{name} gets no hidden files. Add {path} to {HIDDEN} in the settings if it may read it."
        ))
    }

    /// Gets a model ready for one question about `topic`. That takes a while,
    /// and can be done before it is clear whether there is a question. The
    /// `project` has the folder of the topic. It is the host of the module that
    /// asks, which can use its services when it hears something.
    pub fn listen(&self, topic: &Topic, project: &Host) -> Result<Listener, String> {
        let (provider, name) = self.choice(topic.model);
        let model = match provider {
            Provider::None => return Err("No assistant is chosen in the settings".into()),
            Provider::Claude => Reached::Claude {
                program: self.claude.get(),
                name,
            },
            Provider::Codex => Reached::Codex {
                program: self.codex.get(),
                name,
            },
            Provider::Server => Reached::Server(Server {
                url: self.server.get(),
                key: self.key.get(),
                model: name,
            }),
        };
        Ok(Listener::new(model, topic, self.opened.get(), project))
    }
}

/// The Assistant module.
pub struct AssistantModule;

impl Module for AssistantModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Assistant", VERSION)
    }

    fn works(&self, works: &mut Works) {
        works.add::<AskModel>().add::<UseTool>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let provider = cx.setting(
            SettingDefinition::new(
                PROVIDER,
                Provider::None,
                "Who answers questions about your code. That sends code there: what you ask about \
                 and, for that, other files of the project; also the structs that you pause in and \
                 the functions that you change while the Suggestions pane is open. Claude and \
                 Codex answer through their programs and your login there. A server can be a \
                 program on your machine, such as Ollama; then the code stays there.",
            )
            .one_of([
                (Provider::None, "Nobody"),
                (Provider::Claude, "Claude"),
                (Provider::Codex, "Codex"),
                (Provider::Server, "Server"),
            ])
            .user_only(),
        )?;
        let text = |key: &'static str, default: &str, description: &'static str| {
            SettingDefinition::new(key, default.to_owned(), description).user_only()
        };
        let capable = cx.setting(text(
            Model::Capable.setting(),
            "",
            "The model that answers what you ask and reads the functions that you change. Empty \
             stands for sonnet of Claude, gpt-6.2-sol of Codex, or the only model of the server. \
             A model of another provider has that in front, such as codex:gpt-6.3-astra.",
        ))?;
        let quick = cx.setting(text(
            Model::Quick.setting(),
            "",
            "The model that proposes fields and values for structs, where a quick answer counts. \
             Empty stands for haiku of Claude, gpt-6-luna of Codex, or the only model of the \
             server. A model of another provider has that in front, such as server:qwen3.5:9b.",
        ))?;
        let claude = cx.setting(text(
            "assistant.claude-program",
            "claude",
            "The command line program of Claude: its name, or its path when it is not in PATH.",
        ))?;
        let codex = cx.setting(text(
            "assistant.codex-program",
            "codex",
            "The command line program of Codex: its name, or its path when it is not in PATH.",
        ))?;
        let server = cx.setting(
            text(
                "assistant.server",
                "http://localhost:11434/v1",
                "The address of a server with OpenAI's interface for chats. The usual one is that \
                 of Ollama on this machine. LM Studio has http://localhost:1234/v1.",
            )
            .check(|url: &String| server::check_url(url)),
        )?;
        let key = cx.setting(
            text(
                "assistant.server-key",
                "",
                "The environment variable with the key for the server, such as SERVER_KEY. Programs \
                 on your machine want none.",
            )
            .check(|name: &String| server::check_key(name)),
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
            claude,
            codex,
            server,
            key,
            opened,
            settings: cx.require_service()?,
        }))
    }
}
