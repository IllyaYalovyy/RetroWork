//! Questions to the models of OpenAI, with a script in the place of `codex`.

use std::path::Path;

use retrowork_assistant::{Answer, Heard, Model, Topic};
use serde_json::json;

use crate::{Fixture, topic};

const CODEX: &str = "provider = \"codex\"";

/// Answers once it has read the whole question, after some work.
const WORK: &str = r#"
printf '%s\n' "$@" > "$FOLDER/arguments"
ls -A > "$FOLDER/place"
cp schema.json "$FOLDER/schema"
cat > "$FOLDER/question"
echo '{"type":"thread.started","thread_id":"1"}'
echo '{"type":"item.started","item":{"type":"mcp_tool_call","tool":"search","arguments":{"pattern":"fn main"}}}'
echo '{"type":"item.completed","item":{"type":"mcp_tool_call","tool":"search","arguments":{"pattern":"fn main"}}}'
echo '{"type":"item.started","item":{"type":"mcp_tool_call","tool":"list_files","arguments":{"path":""}}}'
echo '{"type":"item.started","item":{"type":"mcp_tool_call","tool":"read_file","arguments":{"path":"src/main.rs"}}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"I look at it."}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"{\"kind\":1}"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":3}}'
sleep 60
"#;

#[test]
fn codex_answers_without_access_to_the_computer() {
    let mut fixture = Fixture::new(CODEX, WORK);
    let answer = fixture.answer().unwrap();
    let expected = Answer {
        value: json!({ "kind": 1 }),
        price: None,
    };
    assert_eq!(answer, expected);
    assert_eq!(fixture.file("question").unwrap(), "Why?");
    assert_eq!(fixture.file("schema").unwrap(), r#"{"type":"object"}"#);
    // It is in a folder with nothing but the form of the answer.
    assert_eq!(fixture.file("place").unwrap(), "schema.json\n");
    fixture.expect_arguments(&[
        "--ignore-user-config\n",
        "--disable\nshell_tool\n",
        "--model\ngpt-6-luna\n--output-schema\nschema.json\n",
        "permissions.none.filesystem={\":minimal\"=\"read\"}\n",
        "web_search=\"disabled\"\n",
        "developer_instructions=\"Be kind.\"\n",
        "model_reasoning_effort=\"low\"\n",
    ]);
    assert!(!fixture.file("arguments").unwrap().contains("mcp_servers"));
}

#[test]
fn codex_sees_files_only_through_this_program() {
    let mut fixture = Fixture::new(CODEX, WORK);
    let topic = Topic {
        model: Model::Capable,
        instructions: "Say \"no\"\nor nothing.".into(),
        folder: Some(fixture.project()),
        ..topic()
    };
    let heard = fixture.ask(&topic).unwrap();
    let (answer, steps) = heard.split_last().unwrap();
    assert!(matches!(answer, Heard::Answer(Ok(_))), "{answer:?}");
    assert_eq!(
        steps,
        [
            Heard::Searches("fn main".into()),
            Heard::Reads("src/main.rs".into())
        ]
    );
    let program = Path::new("/proc").join(std::process::id().to_string());
    fixture.expect_arguments(&[
        "--model\ngpt-6.2-sol\n",
        "developer_instructions=\"Say \\\"no\\\"\\nor nothing.\"\n",
        &format!(
            "mcp_servers.files={{command=\"{}/exe\", args=[\"--serve-project-files\", \"",
            program.display()
        ),
        "/files\"], required=true, default_tools_approval_mode=\"approve\"}\n",
    ]);
    assert!(
        !fixture
            .file("arguments")
            .unwrap()
            .contains("reasoning_effort")
    );
    assert_eq!(fixture.file("place").unwrap(), "files\nschema.json\n");
}

/// Uses the tools as `codex` does, and answers with what they say.
const LOOK: &str = r#"
printf '%s\n' "$@" > "$FOLDER/arguments"
cat > /dev/null
socket=$(sed -n 's/.*"--serve-project-files", "\([^"]*\)".*/\1/p' "$FOLDER/arguments")
exec python3 - "$socket" <<'END'
import json, socket, sys
connection = socket.socket(socket.AF_UNIX)
connection.connect(sys.argv[1])
stream = connection.makefile("rw")
said = []
for path in ["src/main.rs", ".env"]:
    call = {"name": "read_file", "arguments": {"path": path}}
    message = {"id": path, "method": "tools/call", "params": call}
    print(json.dumps(message), file=stream, flush=True)
    said.append(json.loads(stream.readline())["result"]["content"][0]["text"])
answer = {"type": "agent_message", "text": json.dumps(said)}
print(json.dumps({"type": "item.completed", "item": answer}))
print(json.dumps({"type": "turn.completed"}))
END
"#;

#[test]
fn codex_gets_the_files_of_the_project_and_no_hidden_ones() {
    let mut fixture = Fixture::new(CODEX, LOOK);
    let topic = Topic {
        folder: Some(fixture.project()),
        ..topic()
    };
    let expected = Answer {
        value: json!(["     1 fn main() {}\n", ".env is hidden, and closed to you"]),
        price: None,
    };
    assert_eq!(fixture.ask(&topic).unwrap(), [Heard::Answer(Ok(expected))]);
}

#[test]
fn a_question_without_an_answer_says_why() {
    for (script, reason) in [
        (
            "echo '{\"type\":\"turn.failed\",\"error\":{\"message\":\"Your limit is reached\"}}'",
            "Your limit is reached",
        ),
        ("echo 'Not logged in' >&2\nexit 1", "Not logged in"),
        ("exit 0", "The program ended without an answer"),
        (
            "echo '{\"type\":\"turn.completed\"}'",
            "The answer is not understood: EOF while parsing a value at line 1 column 0",
        ),
    ] {
        let script = format!("cat > /dev/null\n{script}\n");
        let answer = Fixture::new(CODEX, &script).answer();
        assert_eq!(answer, Err(reason.to_owned()), "{script}");
    }
}
