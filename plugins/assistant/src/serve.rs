//! Serves the tools for the files of a project to the program of a model, over the
//! Model Context Protocol. The program talks to its tools over the standard streams of
//! another program, with a message on each line. RetroWork is started a second time for
//! that, and only passes the messages on to the first one, over a socket.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
};

use retrowork_host::streams::pass_on;
use serde_json::{Value, json};

use crate::{VERSION, files::TOOLS};

/// The first argument of a program that passes messages on. The path of the socket follows.
const SERVE: &str = "--serve-project-files";
/// The name of the socket.
const SOCKET: &str = "files";

/// Does what a model asks of a tool, or says what is wrong.
type Tools<'a> = dyn Fn(&str, &Value) -> Result<String, String> + Sync + 'a;

/// Tools that wait for the program of a model.
pub(crate) struct Service {
    listener: UnixListener,
    socket: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    is_over: bool,
    /// The connection whose messages are answered.
    connection: Option<UnixStream>,
}

impl Service {
    /// Makes a socket in `folder`. Whoever can use the folder can read the files.
    pub(crate) fn new(folder: &Path) -> io::Result<Self> {
        let socket = folder.join(SOCKET);
        Ok(Self {
            listener: UnixListener::bind(&socket)?,
            socket,
            state: Mutex::default(),
        })
    }

    /// The program that gives the tools to a model, and its arguments.
    pub(crate) fn command(&self) -> Result<(String, [&str; 2]), String> {
        // The link works also when the file of this program was replaced meanwhile.
        let program = format!("/proc/{}/exe", std::process::id());
        let socket = (self.socket.to_str()).ok_or("The name of a temporary file is not UTF-8")?;
        Ok((program, [SERVE, socket]))
    }

    /// Serves the tools until `work` is done.
    pub(crate) fn serve_during<T>(
        &self,
        use_tool: &Tools<'_>,
        work: impl FnOnce() -> T,
    ) -> io::Result<T> {
        thread::scope(|scope| {
            (thread::Builder::new().name("assistant-files".into()))
                .spawn_scoped(scope, || self.serve(use_tool))?;
            let _end = End(self);
            Ok(work())
        })
    }

    /// Answers one connection after the other.
    fn serve(&self, use_tool: &Tools<'_>) {
        for stream in self.listener.incoming().map_while(Result::ok) {
            {
                let mut state = self.state();
                if state.is_over {
                    return;
                }
                state.connection = stream.try_clone().ok();
            }
            // The program hears of a problem as the end of the connection.
            let _ = talk(use_tool, BufReader::new(&stream), &stream);
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Ends a service when it is dropped.
struct End<'a>(&'a Service);

impl Drop for End<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.is_over = true;
        if let Some(connection) = &state.connection {
            let _ = connection.shutdown(Shutdown::Both);
        }
        drop(state);
        // Wakes the thread that waits for the next connection.
        let _ = UnixStream::connect(&self.0.socket);
    }
}

/// Answers the messages of `input`.
fn talk(use_tool: &Tools<'_>, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    for line in input.lines() {
        let message: Value = serde_json::from_str(&line?)?;
        // A message without a number wants no answer.
        let Some(id) = message.get("id") else {
            continue;
        };
        let answer = match result(use_tool, &message) {
            Some(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            None => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "There is no such method" },
            }),
        };
        writeln!(output, "{answer}")?;
        output.flush()?;
    }
    Ok(())
}

/// What a request gets, or `None` if it is not known.
fn result(use_tool: &Tools<'_>, request: &Value) -> Option<Value> {
    let parameters = &request["params"];
    Some(match request["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": parameters["protocolVersion"],
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "retrowork", "version": VERSION.to_string() },
        }),
        "ping" => json!({}),
        "tools/list" => {
            let tools: Vec<_> = (TOOLS.iter())
                .map(|tool| {
                    json!({
                        "name": tool.name,
                        "description": tool.description,
                        "inputSchema": tool.schema(),
                        "annotations": { "readOnlyHint": true },
                    })
                })
                .collect();
            json!({ "tools": tools })
        }
        "tools/call" => {
            let name = parameters["name"].as_str().unwrap_or_default();
            let (text, is_error) = match use_tool(name, &parameters["arguments"]) {
                Ok(text) => (text, false),
                Err(problem) => (problem, true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
        }
        _ => return None,
    })
}

/// Passes the messages of a model's program on until the talk ends, if the arguments of
/// this program ask for that. The `main` function of a program with the Assistant module
/// calls this first.
pub fn serve_files(mut arguments: impl Iterator<Item = String>) -> Option<ExitCode> {
    if arguments.next()? != SERVE {
        return None;
    }
    let socket = arguments.next().unwrap_or_default();
    let passed = connect(Path::new(&socket), io::stdin(), io::stdout());
    Some(match passed {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Cannot reach RetroWork: {error}");
            ExitCode::FAILURE
        }
    })
}

/// Sends `input` to the socket, and what comes from there to `output`.
fn connect(
    socket: &Path,
    mut input: impl Read + Send + 'static,
    mut output: impl Write,
) -> io::Result<()> {
    let mut answers = UnixStream::connect(socket)?;
    let mut messages = answers.try_clone()?;
    thread::Builder::new().spawn(move || {
        let _ = pass_on(&mut input, &mut messages);
        let _ = messages.shutdown(Shutdown::Write);
    })?;
    pass_on(&mut answers, &mut output)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool that tells the path it gets, but not every path.
    fn tell(name: &str, arguments: &Value) -> Result<String, String> {
        let path = arguments["path"].as_str().unwrap_or_default();
        match path {
            "a.txt" => Ok(format!("{name} {path}")),
            _ => Err("There is no such file".into()),
        }
    }

    /// What the tools say to each of these messages.
    fn answers(messages: &[Value]) -> Vec<Value> {
        let input: String = (messages.iter())
            .map(|message| format!("{message}\n"))
            .collect();
        let folder = tempfile::tempdir().unwrap();
        let service = Service::new(folder.path()).unwrap();
        let mut output = Vec::new();
        let program = || connect(&service.socket, io::Cursor::new(input), &mut output);
        service.serve_during(&tell, program).unwrap().unwrap();
        (output.split(|byte| *byte == b'\n'))
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    #[test]
    fn a_program_uses_the_tools_with_messages() {
        let read = |path: &str| {
            let call = json!({ "name": "read_file", "arguments": { "path": path } });
            json!({ "id": path, "method": "tools/call", "params": call })
        };
        let answers = answers(&[
            json!({ "id": 0, "method": "initialize", "params": { "protocolVersion": "7" } }),
            json!({ "method": "notifications/initialized" }),
            json!({ "id": 1, "method": "ping" }),
            json!({ "id": 2, "method": "tools/list" }),
            read("a.txt"),
            read("b.txt"),
            json!({ "id": 3, "method": "resources/list" }),
        ]);
        let [start, ping, tools, one, missing, unknown] = &answers[..] else {
            panic!("a message without a number gets no answer: {answers:?}");
        };
        assert_eq!(start["result"]["protocolVersion"], "7");
        assert_eq!(*ping, json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        let tool = &tools["result"]["tools"][1];
        assert_eq!(tool["name"], "search");
        assert_eq!(tool["inputSchema"]["required"], json!(["pattern"]));
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(one["id"], "a.txt");
        assert_eq!(one["result"]["content"][0]["text"], "read_file a.txt");
        assert_eq!(one["result"]["isError"], false);
        assert_eq!(missing["result"]["isError"], true);
        assert_eq!(unknown["error"]["code"], -32601);

        let broken = talk(&tell, &b"{"[..], &mut Vec::new());
        assert!(broken.is_err());
    }

    #[test]
    fn tools_end_with_the_talk() {
        let folder = tempfile::tempdir().unwrap();
        // Nobody uses them.
        let service = Service::new(folder.path()).unwrap();
        service.serve_during(&tell, || ()).unwrap();
        assert!(
            Service::new(folder.path()).is_err(),
            "there is a socket already"
        );
        // The other side says nothing more, and stays.
        let folder = tempfile::tempdir().unwrap();
        let service = Service::new(folder.path()).unwrap();
        let connection = service
            .serve_during(&tell, || {
                let mut connection = UnixStream::connect(&service.socket).unwrap();
                writeln!(connection, "{}", json!({ "id": 1, "method": "ping" })).unwrap();
                let mut answer = String::new();
                (BufReader::new(&connection).read_line(&mut answer)).unwrap();
                connection
            })
            .unwrap();
        assert_eq!(io::read_to_string(connection).unwrap(), "");
    }

    #[test]
    fn a_program_passes_messages_on_only_when_it_is_told_to() {
        let folder = tempfile::tempdir().unwrap();
        let service = Service::new(folder.path()).unwrap();
        let (program, arguments) = service.command().unwrap();
        assert!(Path::new(&program).exists());
        assert_eq!(arguments, [SERVE, service.socket.to_str().unwrap()]);
        for arguments in [&["--version"][..], &[]] {
            let arguments = arguments.iter().map(|&argument| argument.to_owned());
            assert!(serve_files(arguments).is_none());
        }
        let missing = [SERVE, "/no/such/socket"].into_iter().map(str::to_owned);
        assert_eq!(serve_files(missing), Some(ExitCode::FAILURE));
    }
}
