//! Questions to a model on a server, with a thread in the place of the server.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc::{Receiver, channel},
    thread,
};

use retrowork_assistant::{Answer, Heard, Model, Topic};
use serde_json::{Value, json};

use crate::{Fixture, topic};

/// What a server got.
struct Request {
    /// Such as `GET /v1/models`.
    target: String,
    /// The lines before the body, in lower case.
    head: String,
    body: Value,
}

struct Server {
    address: String,
    requests: Receiver<Request>,
}

impl Server {
    /// Answers with these, each a status and a body, one after the other. After
    /// the last one it says nothing more, and tells when a connection is closed.
    fn start(answers: Vec<(u16, String)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (sender, requests) = channel();
        thread::spawn(move || {
            let mut answers = answers.into_iter();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let request = receive(&stream);
                let is_open = sender.send(request).is_ok();
                match answers.next() {
                    Some((status, body)) => write!(
                        stream,
                        "HTTP/1.1 {status} It\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap(),
                    None => {
                        // This is over when the other side closes the connection.
                        let _ = stream.read(&mut [0]);
                        return;
                    }
                }
                if !is_open {
                    return;
                }
            }
        });
        Self { address, requests }
    }

    fn settings(&self) -> String {
        format!(
            "provider = \"server\"\nserver = \"http://{}/v1/\"",
            self.address
        )
    }

    /// Everything that it got.
    fn requests(&self) -> Vec<Request> {
        self.requests.try_iter().collect()
    }
}

fn receive(stream: &TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let (mut target, mut head, mut length) = (String::new(), String::new(), 0);
    reader.read_line(&mut target).unwrap();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        // The value of a key is told as it is.
        let (name, value) = line.split_once(':').unwrap();
        let name = name.to_lowercase();
        if name == "content-length" {
            length = value.trim().parse().unwrap();
        }
        head += &format!("{name}:{value}");
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Request {
        target: target.trim_end_matches("HTTP/1.1\r\n").trim().to_owned(),
        head,
        body: serde_json::from_slice(&body).unwrap_or_default(),
    }
}

/// The next message of a model.
fn says(message: &Value) -> (u16, String) {
    let choice = json!({ "message": message, "finish_reason": "stop" });
    let usage = json!({ "prompt_tokens": 1_000 });
    (
        200,
        json!({ "choices": [choice], "usage": usage }).to_string(),
    )
}

fn answers(content: &str) -> (u16, String) {
    says(&json!({ "role": "assistant", "content": content }))
}

fn models(names: &[&str]) -> (u16, String) {
    let models: Vec<_> = names.iter().map(|name| json!({ "id": name })).collect();
    (200, json!({ "data": models }).to_string())
}

#[test]
fn a_model_on_this_machine_answers() {
    let server = Server::start(vec![models(&["qwen"]), answers("{\"kind\":1}")]);
    let mut fixture = Fixture::new(&server.settings(), "");
    let name = fixture.assistant().signature(Model::Quick);
    assert_eq!(name.as_deref(), Some("Local Model"));
    let answer = fixture.answer().unwrap();
    let expected = Answer {
        value: json!({ "kind": 1 }),
        price: None,
    };
    assert_eq!(answer, expected);

    let [listed, asked] = &server.requests()[..] else {
        panic!("it needs two requests");
    };
    assert_eq!(listed.target, "GET /v1/models");
    assert_eq!(asked.target, "POST /v1/chat/completions");
    assert!(!asked.head.contains("authorization"), "{}", asked.head);
    let Value::Object(mut request) = asked.body.clone() else {
        panic!("a request is an object");
    };
    let messages = request.remove("messages").unwrap();
    assert_eq!(
        Value::from(request),
        json!({
            "model": "qwen",
            "reasoning_effort": "none",
            "response_format": {
                "type": "json_schema",
                "json_schema": { "name": "answer", "strict": true, "schema": topic().schema },
            },
        })
    );
    assert_eq!(
        messages[0],
        json!({ "role": "system", "content": "Be kind." })
    );
    let question = messages[1]["content"].as_str().unwrap();
    assert!(question.starts_with("Why?\n\n") && question.ends_with("{\"type\":\"object\"}"));
}

#[test]
fn a_model_on_a_server_looks_at_files_before_it_answers() {
    let call = |id: &str, name: &str, arguments: Value| {
        let function = json!({ "name": name, "arguments": arguments.to_string() });
        json!({ "id": id, "type": "function", "function": function })
    };
    let looks = json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [
            call("a", "search", json!({ "pattern": "main|KEY" })),
            call("b", "read_file", json!({ "path": ".env" })),
            call("c", "list_files", json!({})),
        ],
    });
    let server = Server::start(vec![
        says(&looks),
        answers("I am ready."),
        answers("Here it is:\n```json\n{\"kind\":2}\n```"),
    ]);
    // There is a variable with this name for sure.
    let more = "model = \"glm\"\nserver-key = \"PATH\"";
    let mut fixture = Fixture::new(&format!("{}\n{more}", server.settings()), "");
    let topic = Topic {
        model: Model::Capable,
        folder: Some(fixture.project()),
        ..topic()
    };
    let expected = Answer {
        value: json!({ "kind": 2 }),
        price: None,
    };
    assert_eq!(
        fixture.ask(&topic).unwrap(),
        [
            Heard::Searches("main|KEY".into()),
            Heard::Reads(".env".into()),
            Heard::Answer(Ok(expected)),
        ]
    );

    let [asked, looked, last] = &server.requests()[..] else {
        panic!("it needs three requests");
    };
    let key = format!("authorization: Bearer {}", std::env::var("PATH").unwrap());
    assert!(asked.head.contains(&key), "{}", asked.head);
    let tools = asked.body["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|tool| &tool["function"]["name"]).collect();
    assert_eq!(names, ["read_file", "search", "list_files"]);
    assert_eq!(asked.body.get("response_format"), None);
    assert_eq!(asked.body.get("reasoning_effort"), None);

    let messages = looked.body["messages"].as_array().unwrap();
    let result =
        |id: &str, content: &str| json!({ "role": "tool", "tool_call_id": id, "content": content });
    assert_eq!(messages[2], looks);
    assert_eq!(
        messages[3..],
        [
            result("a", "src/main.rs:1: fn main() {}\n"),
            result("b", "Error: .env is hidden, and closed to you"),
            result("c", "src/main.rs\n"),
        ]
    );
    assert_eq!(last.body["tools"], asked.body["tools"]);
    assert_eq!(last.body["tool_choice"], "none");
    assert_eq!(last.body["response_format"]["type"], "json_schema");
}

#[test]
fn a_model_that_has_to_think_may_do_so() {
    let problem = r#"{"detail":[{"type":"extra_forbidden","loc":["body","reasoning_effort"]}]}"#;
    let server = Server::start(vec![
        models(&["glm"]),
        (422, problem.into()),
        answers("{\"kind\":3}"),
    ]);
    let answer = Fixture::new(&server.settings(), "").answer().unwrap();
    assert_eq!(answer.value, json!({ "kind": 3 }));
    let efforts: Vec<_> = (server.requests().iter())
        .map(|request| request.body.get("reasoning_effort").cloned())
        .collect();
    assert_eq!(efforts, [None, Some("none".into()), None]);
}

#[test]
fn a_server_without_an_answer_says_why() {
    let cut = json!({ "choices": [{ "message": {}, "finish_reason": "length" }] });
    let ready = || models(&["qwen"]);
    for (answers, reason) in [
        (vec![models(&[])], "The server has no model"),
        (
            vec![models(&["glm", "qwen"])],
            "Choose a model in assistant.quick-model: glm, qwen",
        ),
        (
            vec![
                ready(),
                (
                    400,
                    r#"{"error":{"message":"The text is too long"}}"#.into(),
                ),
            ],
            "The text is too long",
        ),
        (
            vec![(500, r#"{"error":"Out of memory"}"#.into())],
            "Out of memory",
        ),
        (vec![(404, r#"{"detail":"Not Found"}"#.into())], "Not Found"),
        (
            vec![(404, "<html>".into())],
            "The requested URL returned error: 404",
        ),
        (
            vec![(422, r#"{"detail":[1]}"#.into())],
            "The requested URL returned error: 422: {\"detail\":[1]}",
        ),
        (vec![(200, "<html>".into())], "The server sent no answer"),
        (
            vec![ready(), (200, cut.to_string())],
            "The answer was cut off. The model needs a larger context",
        ),
        (
            vec![ready(), (200, "{}".into())],
            "The server sent no answer",
        ),
        (
            vec![ready(), answers("I do not know.")],
            "The answer is not understood: expected value at line 1 column 1",
        ),
    ] {
        let server = Server::start(answers);
        let answer = Fixture::new(&server.settings(), "").answer();
        assert_eq!(answer, Err(reason.to_owned()));
    }
    // Some servers leave out what does not fit into the context.
    let server = Server::start(vec![ready(), answers("{}")]);
    let mut fixture = Fixture::new(&server.settings(), "");
    let long = Topic {
        instructions: "Be kind. ".repeat(1_000),
        ..topic()
    };
    let heard = fixture.ask(&long).unwrap();
    let reason = "The model read only a part, 1000 tokens of 8 KB. It needs a larger context";
    assert_eq!(heard, [Heard::Answer(Err(reason.into()))]);
}

#[test]
fn a_server_that_cannot_be_asked_is_named() {
    let unused = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let settings = format!("provider = \"server\"\nserver = \"http://{unused}/v1\"");
    assert_eq!(
        Fixture::new(&settings, "").answer(),
        Err(format!(
            "No server answers at http://{unused}/v1. Start it, or name another one in \
             assistant.server in the settings"
        ))
    );
    let settings = format!("{settings}\nserver-key = \"NO_SUCH_VARIABLE\"");
    assert_eq!(
        Fixture::new(&settings, "").answer(),
        Err("The variable NO_SUCH_VARIABLE with the key for the server is not set".into())
    );
}

#[test]
fn a_server_stops_when_the_question_is_withdrawn() {
    let server = Server::start(vec![models(&["qwen"])]);
    let mut fixture = Fixture::new(&server.settings(), "");
    let mut listener = fixture.listen(&topic()).unwrap();
    listener.ask("Why?", |_, _| {}).unwrap();
    for target in ["GET /v1/models", "POST /v1/chat/completions"] {
        let request = fixture.settle("a request", |_| server.requests.try_recv().ok());
        assert_eq!(request.target, target);
    }
    drop(listener);
    // The server is only done when the connection is closed.
    fixture.settle("the end of the connection", |_| {
        let refused = server.requests.try_recv().err();
        (refused == Some(std::sync::mpsc::TryRecvError::Disconnected)).then_some(())
    });
}

#[test]
fn functions_are_read_by_the_model_that_the_user_named() {
    let server = Server::start(vec![answers("{\"kind\":1}"), answers("{\"kind\":2}")]);
    let settings = format!("{}\nmodel = \"qwen\"", server.settings());
    let mut fixture = Fixture::new(&settings, "");
    for model in [Model::Reading, Model::Confirming] {
        fixture.ask(&Topic { model, ..topic() }).unwrap();
    }
    let requests = server.requests();
    let asked: Vec<_> = (requests.iter())
        .map(|request| (&*request.target, request.body["model"].as_str().unwrap()))
        .collect();
    assert_eq!(asked, [("POST /v1/chat/completions", "qwen"); 2]);

    // The one setting that helps for both is told.
    let server = Server::start(vec![models(&["glm", "qwen"])]);
    let mut fixture = Fixture::new(&server.settings(), "");
    let topic = Topic {
        model: Model::Reading,
        ..topic()
    };
    let problem = "Choose a model in assistant.model: glm, qwen".to_owned();
    assert_eq!(fixture.ask(&topic), Ok(vec![Heard::Answer(Err(problem))]));
}
