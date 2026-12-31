//! Questions to a model on a server that has OpenAI's interface for chats.
//! Programs that run models on the user's machine have it, and many services.
//!
//! The program `curl` makes the requests. Ending it closes the connection, and
//! then the server stops its work on an answer that nobody waits for.

use std::io::{Read, Write};

use retrowork_host::task::ProcessSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Answer, Heard, Model, Topic,
    files::{TOOLS, Tool},
    talk::{LAST_WORDS, Talk},
};

/// Uses no configuration of the user, which can change the output. An answer can
/// take minutes, but the server has to be there.
const CURL: [&str; 9] = [
    "--disable",
    "--silent",
    "--show-error",
    "--fail-with-body",
    "--globoff",
    "--proto",
    "=http,https",
    "--connect-timeout",
    "10",
];
/// The most that the server may say at once, in bytes.
const MAX_ANSWER: u64 = 8 << 20;
/// How often a model may use its tools before it has to answer.
const MAX_ROUNDS: usize = 40;
/// A token has fewer bytes than this on average, in code and in English.
const TOKEN: usize = 8;
/// The part of a request that tells how much a model thinks before it answers.
const EFFORT: &str = "reasoning_effort";

/// Added to what the model is to do if it can look at files.
const LOOK_FIRST: &str = "\
You can look at the files of the project with your tools. Do that first, as far as you need it. \
When you have seen enough, say only that you are ready. Then you will be asked for your answer.";

/// A model on a server.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Server {
    /// Where the server is, such as `http://localhost:11434/v1`.
    pub(crate) url: String,
    /// The variable of the environment with the key for the server. Empty if it
    /// wants none.
    pub(crate) key: String,
    /// The name of the model. Empty for the only one that the server has.
    pub(crate) model: String,
}

/// The talk with a model on a server.
struct Chat<'a> {
    talk: &'a Talk<'a>,
    server: &'a Server,
    topic: &'a Topic,
}

/// Who answers: a model on the user's machine, or a service.
pub(crate) fn name(url: &str) -> String {
    let (_, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|digit| digit.is_ascii_digit()) => name,
        _ => host,
    };
    let is_here = name == "localhost" || name == "[::1]" || name.starts_with("127.");
    if is_here { "Local Model" } else { name }.to_owned()
}

/// Why requests cannot go to `url`.
pub(crate) fn check_url(url: &str) -> Result<(), String> {
    let is_url = ["http://", "https://"]
        .iter()
        .any(|start| (url.strip_prefix(start)).is_some_and(|rest| !rest.is_empty()));
    let is_plain = !url.contains(|letter: char| letter.is_whitespace() || letter.is_control());
    (is_url && is_plain).then_some(()).ok_or_else(|| {
        format!("{url:?} is no address of a server, such as http://localhost:11434/v1")
    })
}

/// Why `name` cannot be a variable with a key.
pub(crate) fn check_key(name: &str) -> Result<(), String> {
    let is_name = |letter: char| letter.is_ascii_alphanumeric() || letter == '_';
    (name.chars().all(is_name)).then_some(()).ok_or_else(|| {
        format!("{name:?} is no name of a variable. The key itself does not belong here")
    })
}

/// Has the model of a server answer the question of a talk.
pub(crate) fn answer(talk: &Talk<'_>, server: &Server, topic: &Topic) -> Result<Answer, String> {
    let chat = Chat {
        talk,
        server,
        topic,
    };
    chat.answer(talk.question()?)
}

impl Chat<'_> {
    /// Has the model answer `question`. If it may see files, it first looks at
    /// them as long as it wants. The form of the answer is only asked for at the
    /// end, because many servers cannot have both in one request.
    fn answer(&self, question: &str) -> Result<Answer, String> {
        let Topic {
            instructions,
            schema,
            ..
        } = self.topic;
        let user = |text: &str| json!({ "role": "user", "content": text });
        let form = format!(
            "Give your answer now, as JSON that fits this schema, and nothing else:\n{schema}"
        );
        let mut request = json!({ "model": self.model()? });
        if self.topic.model == Model::Quick {
            request[EFFORT] = "none".into();
        }
        let mut messages = Vec::new();
        if self.topic.folder.is_some() {
            let instructions = format!("{instructions}\n\n{LOOK_FIRST}");
            messages.push(json!({ "role": "system", "content": instructions }));
            messages.push(user(question));
            let tool = |tool: &Tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.schema(),
                    },
                })
            };
            request["tools"] = TOOLS.iter().map(tool).collect();
            for _ in 0..MAX_ROUNDS {
                request["messages"] = messages.clone().into();
                let message = self.say(&mut request)?;
                let calls = message["tool_calls"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                messages.push(message);
                if calls.is_empty() {
                    break;
                }
                messages.extend(calls.iter().map(|call| {
                    let text = |name: &str| call["function"][name].as_str().unwrap_or_default();
                    let arguments = serde_json::from_str(text("arguments")).unwrap_or_default();
                    self.talk.tell(Heard::from_tool(&arguments));
                    let result = self.talk.use_tool(text("name"), &arguments);
                    let result = result.unwrap_or_else(|problem| format!("Error: {problem}"));
                    json!({ "role": "tool", "tool_call_id": call["id"], "content": result })
                }));
            }
            messages.push(user(&form));
            // The tools stay, so that the server knows the beginning of the request.
            request["tool_choice"] = "none".into();
        } else {
            messages.push(json!({ "role": "system", "content": instructions }));
            messages.push(user(&format!("{question}\n\n{form}")));
        }
        request["messages"] = messages.into();
        request["response_format"] = json!({
            "type": "json_schema",
            "json_schema": { "name": "answer", "strict": true, "schema": schema },
        });
        let message = self.say(&mut request)?;
        let text = message["content"].as_str().unwrap_or_default();
        // Without the form some models put the answer into a block of code.
        let start = text.find('{').unwrap_or_default();
        let end = text.rfind('}').map_or(text.len(), |end| end + 1);
        let value = serde_json::from_str(text.get(start..end).unwrap_or_default())
            .map_err(|error| format!("The answer is not understood: {error}"))?;
        Ok(Answer { value, price: None })
    }

    /// The model that the user chose, or else the only one.
    fn model(&self) -> Result<String, String> {
        if !self.server.model.is_empty() {
            return Ok(self.server.model.clone());
        }
        let listed = self.request("models", None)?;
        let names: Vec<_> = (listed["data"].as_array().into_iter().flatten())
            .filter_map(|model| model["id"].as_str())
            .collect();
        match names[..] {
            [] => Err("The server has no model".into()),
            [name] => Ok(name.into()),
            _ => {
                let model = self.topic.model;
                // One setting is enough for all but the quick questions.
                let model = if model.is_for_functions() {
                    Model::Capable
                } else {
                    model
                };
                let (setting, names) = (model.setting(), names.join(", "));
                Err(format!("Choose a model in {setting}: {names}"))
            }
        }
    }

    /// Sends the messages of a request, and returns the next one of the model.
    fn say(&self, request: &mut Value) -> Result<Value, String> {
        let said = match self.request("chat/completions", Some(request)) {
            // Some models cannot do without thinking.
            Err(problem) if problem.contains(EFFORT) && request.get(EFFORT).is_some() => {
                request
                    .as_object_mut()
                    .and_then(|parts| parts.remove(EFFORT));
                self.request("chat/completions", Some(request))
            }
            said => said,
        }?;
        let choice = &said["choices"][0];
        if choice["finish_reason"] == "length" {
            return Err("The answer was cut off. The model needs a larger context".into());
        }
        let message = &choice["message"];
        if !message.is_object() {
            return Err("The server sent no answer".into());
        }
        // Some servers leave out what does not fit without a word.
        let text: usize = (request["messages"].as_array().into_iter().flatten())
            .filter_map(|message| message["content"].as_str())
            .map(str::len)
            .sum();
        match said["usage"]["prompt_tokens"].as_u64() {
            Some(read @ 1..) if (read as usize) < text / TOKEN => Err(format!(
                "The model read only a part, {read} tokens of {} KB. It needs a larger context",
                text / 1024
            )),
            _ => Ok(message.clone()),
        }
    }

    /// Sends a request to the server, and returns what it says.
    fn request(&self, name: &str, body: Option<&Value>) -> Result<Value, String> {
        let Server { url, key, .. } = self.server;
        let mut spec = ProcessSpec::new("curl", std::env::temp_dir())
            .args(CURL)
            .args(["--url", &format!("{}/{name}", url.trim_end_matches('/'))]);
        if !key.is_empty() {
            if std::env::var_os(key).is_none() {
                return Err(format!(
                    "The variable {key} with the key for the server is not set"
                ));
            }
            // The program takes the key from the environment, where others do not
            // see it.
            spec = spec.args(["--variable", &format!("%{key}")]).args([
                "--expand-header",
                &format!("Authorization: Bearer {{{{{key}}}}}"),
            ]);
        }
        if body.is_some() {
            spec = spec
                .args(["--header", "Content-Type: application/json"])
                .args(["--data-binary", "@-"]);
        }
        let (process, mut input, output) = self.talk.start(&spec)?;
        if let Some(body) = body {
            // If the program ends early, it says why.
            let _ = write!(input, "{body}");
        }
        drop(input);
        let mut said = Vec::new();
        let read = output.take(MAX_ANSWER).read_to_end(&mut said);
        read.map_err(|error| format!("Cannot read the answer: {error}"))?;
        let said: Value = serde_json::from_slice(&said).unwrap_or_default();
        let error = &said["error"];
        let reason = [&error["message"], error, &said["message"], &said["detail"]]
            .into_iter()
            .find_map(Value::as_str);
        if let Some(reason) = reason {
            return Err(reason.to_owned());
        }
        // The program says nothing if the server did what it should.
        match process.stderr_tail(LAST_WORDS).pop() {
            None if said.is_object() => Ok(said),
            None => Err("The server sent no answer".into()),
            // The name of the program and the number of the error come before the reason.
            Some(problem) => Err(match problem.split_once(") ") {
                Some(("curl: (7", _)) => format!(
                    "No server answers at {url}. Start it, or name another one in \
                     assistant.server in the settings"
                ),
                Some((_, reason)) if said.is_null() => reason.to_owned(),
                Some((_, reason)) => format!("{reason}: {said}"),
                None => problem,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_called_by_its_name() {
        for (url, expected) in [
            ("http://localhost:11434/v1", "Local Model"),
            ("http://127.0.0.1:8080/v1", "Local Model"),
            ("http://[::1]:8080/v1", "Local Model"),
            ("http://[fd00::2]/v1", "[fd00::2]"),
            (
                "https://user:secret@ai.example.org:443/v1?a=b",
                "ai.example.org",
            ),
            ("https://ai.example.org", "ai.example.org"),
        ] {
            assert_eq!(name(url), expected);
            assert_eq!(check_url(url), Ok(()));
        }
        for url in [
            "",
            "localhost:1234",
            "ftp://a",
            "http://",
            "http://a b",
            "http://a\n",
        ] {
            assert!(check_url(url).is_err(), "{url:?}");
        }
    }

    #[test]
    fn a_key_is_named_and_not_told() {
        assert_eq!(check_key(""), Ok(()));
        assert_eq!(check_key("SERVER_KEY"), Ok(()));
        for key in ["sk-1", "a b", "{{A}}"] {
            assert!(check_key(key).is_err());
        }
    }
}
