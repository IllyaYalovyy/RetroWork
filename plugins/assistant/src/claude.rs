//! Questions to Claude through its command line program.

use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{ChildStdin, ChildStdout},
};

use retrowork_host::task::ProcessSpec;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Answer, Heard, Topic, hidden,
    talk::{Talk, last_words},
};

/// Runs the program for messages on its standard streams, without
/// customizations, permissions that the user gave it elsewhere, or a history.
/// It reads no files outside its folder.
const ARGUMENTS: [&str; 10] = [
    "--print",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--safe-mode",
    "--restricted",
    "--strict-mcp-config",
    "--no-session-persistence",
];
/// The tools of a model that may read a folder.
const READING: &str = "Read,Grep,Glob";
/// The most that the program may say, in bytes. It repeats what it reads.
const MAX_OUTPUT: u64 = 32 << 20;
/// The last message of the program.
#[derive(Deserialize)]
struct Outcome {
    #[serde(default)]
    is_error: bool,
    /// What the model said besides the answer, or why there is none.
    #[serde(default)]
    result: String,
    structured_output: Option<Value>,
    total_cost_usd: Option<f64>,
}

/// Starts `program`, which waits for the question then, and has the model with
/// this `name` answer it.
pub(crate) fn answer(
    talk: &Talk<'_>,
    program: &str,
    name: &str,
    topic: &Topic,
    opened: &[String],
) -> Result<Answer, String> {
    let schema = topic.schema.to_string();
    let tools = if topic.folder.is_some() { READING } else { "" };
    // A model that reads nothing has no business in a project.
    let folder = topic.folder.clone().unwrap_or_else(std::env::temp_dir);
    // The rules for `Read` hold for all tools that read.
    let closed: Vec<_> = (hidden::closed(opened).iter())
        .map(|pattern| format!("Read({pattern})"))
        .collect();
    let mut instructions = topic.instructions.clone();
    if topic.folder.is_some() && !opened.is_empty() {
        instructions += &format!(
            "\n\nHidden files are closed to your tools, apart from these: {}.",
            opened.join(", ")
        );
    }
    let spec = ProcessSpec::new(program, folder)
        .args(ARGUMENTS)
        .args(["--disallowedTools", &closed.join(",")])
        .args(["--tools", tools, "--model", name])
        .args(["--system-prompt", &instructions])
        .args(["--json-schema", &schema]);
    let (process, input, output) = talk.start(&spec)?;
    let message = json!({
        "type": "user",
        "message": { "role": "user", "content": talk.question()? },
    });
    converse(talk, input, output, &message).unwrap_or_else(|| Err(last_words(&process)))
}

/// Sends `message` and reads what comes back up to the outcome. The window hears
/// what the model does until then. Returns `None` if the program ends without
/// an outcome.
fn converse(
    talk: &Talk<'_>,
    mut input: ChildStdin,
    output: ChildStdout,
    message: &Value,
) -> Option<Result<Answer, String>> {
    (writeln!(input, "{message}").and_then(|()| input.flush())).ok()?;
    let lines = BufReader::new(output.take(MAX_OUTPUT)).lines();
    let outcome = (lines.map_while(Result::ok))
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .inspect(|message| steps(message).for_each(|step| talk.tell(Some(step))))
        .find(|message| message["type"] == "result")?;
    Some(match serde_json::from_value(outcome) {
        Ok(Outcome {
            is_error: false,
            structured_output: Some(value),
            total_cost_usd,
            ..
        }) => Ok(Answer {
            value,
            price: total_cost_usd,
        }),
        Ok(Outcome { result, .. }) if !result.is_empty() => Err(result),
        Ok(_) => Err("There is no answer".into()),
        Err(error) => Err(format!("The answer is not understood: {error}")),
    })
}

/// What the model does with its tools, by one message of the program.
fn steps(message: &Value) -> impl Iterator<Item = Heard> {
    (message["message"]["content"]
        .as_array()
        .into_iter()
        .flatten())
    .filter(|part| part["type"] == "tool_use")
    .filter_map(|part| Heard::from_tool(&part["input"]))
}
