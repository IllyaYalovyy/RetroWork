//! Questions to Claude through its command line program.

use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{ChildStdin, ChildStdout},
    sync::{
        Arc,
        mpsc::{Sender, channel},
    },
    thread,
    time::Duration,
};

use retrowork_platform::{
    CommandContext, Inbox,
    task::{Cancellation, Process, ProcessSpec},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Answer, Heard, Topic, hidden};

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
/// How long the program may take to say why it stopped.
const LAST_WORDS: Duration = Duration::from_millis(500);

/// Gets what is heard of a model, on the thread of the window.
type Reply = Arc<dyn Fn(Heard, &mut CommandContext<'_>) + Send + Sync>;

/// A model that waits for one question. Dropping it withdraws the question.
pub struct Listener {
    process: Process,
    /// Takes the question to the thread that talks to the program.
    question: Option<Sender<(Value, Reply)>>,
    /// Tells that thread that nobody wants the answer any more.
    withdrawn: Cancellation,
}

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

impl Listener {
    pub(crate) fn start(
        program: &str,
        model: &str,
        topic: &Topic,
        opened: &[String],
        inbox: Inbox,
    ) -> Result<Self, String> {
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
            .args(["--tools", tools, "--model", model])
            .args(["--system-prompt", &instructions])
            .args(["--json-schema", &schema]);
        let (process, input, output) = Process::start(&spec)?;
        let (question, asked) = channel::<(Value, Reply)>();
        let withdrawn = Cancellation::default();
        let listener = Self {
            process: process.clone(),
            question: Some(question),
            withdrawn: withdrawn.clone(),
        };
        thread::Builder::new()
            .name("assistant".into())
            .spawn(move || {
                if let Ok((message, reply)) = asked.recv() {
                    let tell = |heard| {
                        let (reply, withdrawn) = (Arc::clone(&reply), withdrawn.clone());
                        // Without a window there is nobody to tell.
                        let _ = inbox.post_blocking(Box::new(move |cx| {
                            if !withdrawn.is_cancelled() {
                                reply(heard, cx);
                            }
                        }));
                    };
                    let answer = converse(input, output, &message, tell).unwrap_or_else(|| {
                        let said = process.stderr_tail(LAST_WORDS).pop();
                        Err(said.unwrap_or_else(|| "The program ended without an answer".into()))
                    });
                    tell(Heard::Answer(answer));
                }
                process.kill();
            })
            .map_err(|error| format!("Cannot start a thread: {error}"))?;
        Ok(listener)
    }

    /// Asks `question`, the only one of this listener. `reply` gets what is
    /// heard from the model, until the listener is dropped.
    pub fn ask(
        &mut self,
        question: &str,
        reply: impl Fn(Heard, &mut CommandContext<'_>) + Send + Sync + 'static,
    ) -> Result<(), String> {
        let asked = self.question.take().ok_or("This was asked already")?;
        let message = json!({
            "type": "user",
            "message": { "role": "user", "content": question },
        });
        (asked.send((message, Arc::new(reply)))).map_err(|_| "The program has ended".into())
    }
}

impl Drop for Listener {
    /// Ends the program. Its thread waits for that.
    fn drop(&mut self) {
        self.withdrawn.cancel();
        self.process.request_kill();
    }
}

/// Sends `message` and reads what comes back up to the outcome. `tell` gets
/// what the model does until then. Returns `None` if the program ends without
/// an outcome.
fn converse(
    mut input: ChildStdin,
    output: ChildStdout,
    message: &Value,
    tell: impl Fn(Heard),
) -> Option<Result<Answer, String>> {
    (writeln!(input, "{message}").and_then(|()| input.flush())).ok()?;
    let lines = BufReader::new(output.take(MAX_OUTPUT)).lines();
    let outcome = (lines.map_while(Result::ok))
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .inspect(|message| steps(message).for_each(&tell))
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
    .filter_map(|part| {
        let input = |name: &str| part["input"][name].as_str().map(str::to_owned);
        (input("file_path").map(Heard::Reads)).or_else(|| input("pattern").map(Heard::Searches))
    })
}
