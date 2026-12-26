//! Questions to Claude, with a script in the place of its program.

use std::path::Path;

use retrowork_assistant::{Answer, Heard, Model, Topic};
use serde_json::json;

use crate::{Fixture, topic};

const CLAUDE: &str = "provider = \"claude\"";

/// Answers with what it was sent, after messages that are no answer.
const ECHO: &str = r#"
printf '%s\n' "$@" > "$FOLDER/arguments"
pwd > "$FOLDER/place"
read -r message
echo '{"type":"system","subtype":"init"}'
echo 'no message'
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"Well"},'\
'{"type":"tool_use","name":"Read","input":{"file_path":"/src/lib.rs"}},'\
'{"type":"tool_use","name":"Grep","input":{"pattern":"fn main","path":"/src"}}]}}'
echo '{"type":"result","is_error":false,"result":"","structured_output":'"$message"',"total_cost_usd":0.25}'
sleep 60
"#;

#[test]
fn claude_answers_without_tools() {
    let mut fixture = Fixture::new(CLAUDE, ECHO);
    let answer = fixture.answer().unwrap();
    let message = json!({ "role": "user", "content": "Why?" });
    let expected = Answer {
        value: json!({ "type": "user", "message": message }),
        price: Some(0.25),
    };
    assert_eq!(answer, expected);
    fixture.expect_arguments(&[
        "--tools\n\n",
        "--model\nhaiku\n",
        "--system-prompt\nBe kind.\n",
        "--json-schema\n{\"type\":\"object\"}\n",
    ]);
}

#[test]
fn claude_reads_only_the_folder_it_gets() {
    let mut fixture = Fixture::new(CLAUDE, ECHO);
    let project = fixture.project();
    let topic = Topic {
        model: Model::Capable,
        folder: Some(project.clone()),
        ..topic()
    };
    let heard = fixture.ask(&topic).unwrap();
    let (answer, steps) = heard.split_last().unwrap();
    assert!(matches!(answer, Heard::Answer(Ok(_))), "{answer:?}");
    assert_eq!(
        steps,
        [
            Heard::Reads("/src/lib.rs".into()),
            Heard::Searches("fn main".into())
        ]
    );
    fixture.expect_arguments(&[
        "--tools\nRead,Grep,Glob\n",
        "--disallowedTools\nRead(**/.*),Read(**/.*/**)\n",
        "--restricted\n",
        "--model\nsonnet\n",
    ]);
    let place = fixture.file("place").unwrap();
    assert_eq!(Path::new(place.trim()), project);
}

#[test]
fn claude_sees_the_hidden_files_that_the_user_opened() {
    let settings = format!("{CLAUDE}\nhidden-files = [\".cargo/config.toml\"]");
    let mut fixture = Fixture::new(&settings, ECHO);
    let topic = Topic {
        folder: Some(fixture.project()),
        ..topic()
    };
    fixture.ask(&topic).unwrap();
    fixture.expect_arguments(&[
        "Read(**/.*/**),Read(!/.cargo),Read(.cargo/*),Read(!/.cargo/config.toml),",
        "Be kind.\n\nHidden files are closed to your tools, apart from these: .cargo/config.toml.\n",
    ]);
}

#[test]
fn a_question_without_an_answer_says_why() {
    let outcome =
        |fields: &str| format!("read -r message\necho '{{\"type\":\"result\"{fields}}}'\n");
    for (script, reason) in [
        (
            "echo 'One' >&2\necho 'Log in first' >&2\nexit 1\n".to_owned(),
            "Log in first",
        ),
        ("exit 0\n".to_owned(), "The program ended without an answer"),
        (
            outcome(r#","is_error":true,"result":"Too many questions""#),
            "Too many questions",
        ),
        (outcome(""), "There is no answer"),
        (
            outcome(r#","total_cost_usd":"much""#),
            "The answer is not understood: invalid type: string \"much\", expected f64",
        ),
    ] {
        let answer = Fixture::new(CLAUDE, &script).answer();
        assert_eq!(answer, Err(reason.to_owned()), "{script}");
    }
    let missing = Fixture::new(CLAUDE, "").answer().unwrap_err();
    assert!(missing.starts_with("cannot start "), "{missing}");
}
