//! Questions to the models of OpenAI through the program `codex`.
//!
//! The program works in an empty folder, without its shell and without access to
//! other files. A model that may read a project gets the tools of [`Files`]
//! instead. This program serves them, so that they keep to the same rules as for
//! everybody else.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    process::{ChildStdin, ChildStdout},
};

use retrowork_host::task::ProcessSpec;
use retrowork_platform::Inbox;
use serde_json::Value;

use crate::{
    Answer, Heard, Model, Topic,
    listener::{Line, Listener, last_words},
    serve,
};

/// Runs the program for one question on its standard input, without settings,
/// rules or a history of the user.
const ARGUMENTS: [&str; 8] = [
    "exec",
    "--json",
    "--ephemeral",
    "--ignore-user-config",
    "--ignore-rules",
    "--skip-git-repo-check",
    // A version that does not know this one ends with an error.
    "--disable",
    "shell_tool",
];
/// Closes what is left to the model, such as services that the user connected.
const SETTINGS: [&str; 18] = [
    "default_permissions=\"none\"",
    "permissions.none.filesystem={\":minimal\"=\"read\"}",
    "permissions.none.network={enabled=false}",
    "web_search=\"disabled\"",
    "agents.enabled=false",
    "skills.bundled.enabled=false",
    "skills.include_instructions=false",
    "include_apps_instructions=false",
    "include_collaboration_mode_instructions=false",
    "analytics.enabled=false",
    "features.apps=false",
    "features.plugins=false",
    "features.hooks=false",
    "features.multi_agent=false",
    "features.browser_use=false",
    "features.computer_use=false",
    "features.image_generation=false",
    "features.view_image=false",
];
/// The name of the file with the form of the answer.
const SCHEMA: &str = "schema.json";
/// The most that the program may say, in bytes. It repeats what it reads.
const MAX_OUTPUT: u64 = 32 << 20;

/// Starts `program`, which waits for the question then.
pub(crate) fn listen(
    program: &str,
    model: &str,
    topic: &Topic,
    opened: &[String],
    inbox: Inbox,
) -> Result<Listener, String> {
    // The folder is gone with the talk.
    let folder = tempfile::tempdir().and_then(|folder| {
        fs::write(folder.path().join(SCHEMA), topic.schema.to_string())?;
        Ok(folder)
    });
    let folder = folder.map_err(|error| format!("Cannot write a temporary file: {error}"))?;
    // TOML has the strings of JSON.
    let text = |text: &str| Value::from(text).to_string();
    let mut settings = vec![format!(
        "developer_instructions={}",
        text(&topic.instructions)
    )];
    if topic.model == Model::Quick {
        settings.push("model_reasoning_effort=\"low\"".into());
    }
    if let Some(project) = &topic.folder {
        let (program, arguments) = serve::command(project, opened)?;
        let arguments: Vec<_> = arguments.iter().map(|argument| text(argument)).collect();
        settings.push(format!(
            "mcp_servers.files={{command={}, args=[{}], required=true, \
             default_tools_approval_mode=\"approve\"}}",
            text(&program),
            arguments.join(", "),
        ));
    }
    let mut spec = ProcessSpec::new(program, folder.path())
        .args(ARGUMENTS)
        .args(["--model", model, "--output-schema", SCHEMA]);
    for setting in SETTINGS
        .into_iter()
        .chain(settings.iter().map(String::as_str))
    {
        spec = spec.args(["--config", setting]);
    }
    let line = Line::default();
    let (process, input, output) = line.start(&spec.args(["-"]))?;
    Listener::new(line, inbox, move |question, tell| {
        let _folder = folder;
        converse(input, output, question, tell).unwrap_or_else(|| Err(last_words(&process)))
    })
}

/// Sends `question` and reads what comes back up to the end of the talk. `tell`
/// gets what the model does until then. Returns `None` if the program ends
/// without a reason.
fn converse(
    mut input: ChildStdin,
    output: ChildStdout,
    question: &str,
    tell: &dyn Fn(Heard),
) -> Option<Result<Answer, String>> {
    input.write_all(question.as_bytes()).ok()?;
    // The program starts to work when its input ends.
    drop(input);
    let lines = BufReader::new(output.take(MAX_OUTPUT)).lines();
    let mut answer = String::new();
    for event in lines.map_while(Result::ok) {
        let Ok(event) = serde_json::from_str::<Value>(&event) else {
            continue;
        };
        let item = &event["item"];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match (text(&event["type"]).as_str(), text(&item["type"]).as_str()) {
            ("item.started", "mcp_tool_call") => {
                Heard::from_tool(&item["arguments"])
                    .into_iter()
                    .for_each(tell);
            }
            // The last thing that it says is the answer.
            ("item.completed", "agent_message") => answer = text(&item["text"]),
            ("turn.failed", _) => return Some(Err(text(&event["error"]["message"]))),
            ("turn.completed", _) => {
                let answer = serde_json::from_str(&answer);
                return Some(
                    answer
                        .map(|value| Answer { value, price: None })
                        .map_err(|error| format!("The answer is not understood: {error}")),
                );
            }
            _ => {}
        }
    }
    None
}
