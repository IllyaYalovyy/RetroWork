//! Serves the tools of [`Files`] to the program of a model, over the Model
//! Context Protocol. The program starts this one a second time for that, and
//! talks to it over the standard streams, with a message on each line.

use std::{
    io::{self, BufRead, Write},
    path::Path,
    process::ExitCode,
};

use serde_json::{Value, json};

use crate::files::{Files, TOOLS};

/// The first argument of a program that serves the tools. The folder of the
/// project and the hidden files that are open follow.
const SERVE: &str = "--serve-project-files";

/// The command that serves the files of `project`.
pub(crate) fn command(project: &Path, opened: &[String]) -> Result<(String, Vec<String>), String> {
    // The link works also when the file of this program was replaced meanwhile.
    let program = format!("/proc/{}/exe", std::process::id());
    let project = (project.to_str()).ok_or("The name of the project's folder is not UTF-8")?;
    let arguments = [SERVE, project].into_iter().map(str::to_owned);
    Ok((program, arguments.chain(opened.iter().cloned()).collect()))
}

/// Serves the files of a project until the input ends, if the arguments of this
/// program ask for that. The `main` function of a program with the Assistant
/// module calls this first.
pub fn serve_files(mut arguments: impl Iterator<Item = String>) -> Option<ExitCode> {
    if arguments.next()? != SERVE {
        return None;
    }
    let project = arguments.next().unwrap_or_default();
    let served = Files::new(Path::new(&project), arguments.collect())
        .and_then(|files| talk(&files, io::stdin().lock(), io::stdout().lock()));
    Some(match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    })
}

/// Answers the messages of `input`.
fn talk(files: &Files, input: impl BufRead, mut output: impl Write) -> Result<(), String> {
    for line in input.lines() {
        let message: Value = (line.map_err(|error| error.to_string()))
            .and_then(|line| serde_json::from_str(&line).map_err(|error| error.to_string()))?;
        // A message without a number wants no answer.
        let Some(id) = message.get("id") else {
            continue;
        };
        let answer = match result(files, &message) {
            Some(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            None => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "There is no such method" },
            }),
        };
        writeln!(output, "{answer}")
            .and_then(|()| output.flush())
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// What a request gets, or `None` if it is not known.
fn result(files: &Files, request: &Value) -> Option<Value> {
    let parameters = &request["params"];
    Some(match request["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": parameters["protocolVersion"],
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "retrowork", "version": env!("CARGO_PKG_VERSION") },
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
            let done = files.call(name, &parameters["arguments"]);
            let (text, is_error) = match done {
                Ok(text) => (text, false),
                Err(problem) => (problem, true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_program_uses_the_tools_with_messages() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("a.txt"), "One\n").unwrap();
        let files = Files::new(folder.path(), Vec::new()).unwrap();
        let read = |path: &str| {
            let arguments = json!({ "path": path });
            json!({ "id": path, "method": "tools/call",
                "params": { "name": "read_file", "arguments": arguments } })
        };
        let messages = [
            json!({ "id": 0, "method": "initialize", "params": { "protocolVersion": "7" } }),
            json!({ "method": "notifications/initialized" }),
            json!({ "id": 1, "method": "ping" }),
            json!({ "id": 2, "method": "tools/list" }),
            read("a.txt"),
            read("b.txt"),
            json!({ "id": 3, "method": "resources/list" }),
        ];
        let input: String = messages
            .iter()
            .map(|message| format!("{message}\n"))
            .collect();
        let mut output = Vec::new();
        talk(&files, input.as_bytes(), &mut output).unwrap();
        let answers: Vec<Value> = (output.split(|byte| *byte == b'\n'))
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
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
        assert_eq!(one["result"]["content"][0]["text"], "     1 One\n");
        assert_eq!(one["result"]["isError"], false);
        assert_eq!(missing["result"]["isError"], true);
        assert_eq!(unknown["error"]["code"], -32601);

        let broken = talk(&files, &b"{"[..], &mut Vec::new());
        assert!(broken.is_err());
    }

    #[test]
    fn a_program_serves_files_only_when_it_is_told_to() {
        let (program, arguments) = command(Path::new("/project"), &[".env".into()]).unwrap();
        assert!(Path::new(&program).exists());
        assert_eq!(arguments, [SERVE, "/project", ".env"]);
        for arguments in [&["--version"][..], &[]] {
            let arguments = arguments.iter().map(|&argument| argument.to_owned());
            assert!(serve_files(arguments).is_none());
        }
        let missing = [SERVE, "/no/such/folder"].into_iter().map(str::to_owned);
        assert_eq!(serve_files(missing), Some(ExitCode::FAILURE));
    }
}
