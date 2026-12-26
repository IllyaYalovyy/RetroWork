//! The Assistant module through the platform's public API, with a script in
//! the place of the program `claude`.

use std::{
    fs,
    path::Path,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

use retrowork_assistant::{
    Answer, Assistant, AssistantModule, Heard, Listener, Model, Provider, Topic,
};
use retrowork_platform::{Platform, settings::Settings, test_support::write_script};
use serde_json::json;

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

struct Fixture {
    folder: tempfile::TempDir,
    platform: Platform,
}

fn topic() -> Topic {
    Topic {
        model: Model::Quick,
        instructions: "Be kind.".into(),
        schema: json!({ "type": "object" }),
        folder: None,
    }
}

impl Fixture {
    /// `script` is the program of Claude. Without one there is none.
    fn new(script: Option<&str>) -> Self {
        Self::with_settings(script, "")
    }

    /// The user has more `settings` of the assistant.
    fn with_settings(script: Option<&str>, more: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("claude");
        if let Some(script) = script {
            let start = format!("FOLDER={:?}\n{script}", folder.path());
            write_script(&program, &start);
        }
        let settings = folder.path().join("settings.toml");
        let content = format!("[assistant]\nprogram = {program:?}\n{more}\n");
        fs::write(&settings, content).unwrap();
        let platform = Platform::builder()
            .user_settings(settings)
            .module(AssistantModule)
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        Self { folder, platform }
    }

    fn assistant(&self) -> Rc<Assistant> {
        self.platform.services().get().unwrap()
    }

    fn settle<T>(&mut self, what: &str, mut result: impl FnMut(&Self) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(result) = result(self) {
                return result;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.platform.wait(Duration::from_millis(20));
            self.platform.pump();
        }
    }

    fn listen_to_claude(&mut self, topic: &Topic) -> Result<Listener, String> {
        let assistant = self.assistant();
        let shell = self.platform.shell_mut();
        assistant.choose(Provider::Claude, shell).unwrap();
        self.settle("the setting", |fixture| fixture.assistant().name());
        let inbox = self.platform.services().inbox().clone();
        assistant.listen(topic, inbox)
    }

    /// Everything that is heard about a question, up to the answer.
    fn ask(&mut self, topic: &Topic) -> Result<Vec<Heard>, String> {
        let mut listener = self.listen_to_claude(topic)?;
        let (sender, replies) = mpsc::channel();
        listener.ask("Why?", move |heard, _| sender.send(heard).unwrap())?;
        let mut all = Vec::new();
        while !matches!(all.last(), Some(Heard::Answer(_))) {
            all.push(self.settle("an answer", |_| replies.try_recv().ok()));
        }
        Ok(all)
    }

    fn answer(&mut self) -> Result<Answer, String> {
        match self.ask(&topic())?.pop() {
            Some(Heard::Answer(answer)) => answer,
            other => panic!("an answer comes last, not {other:?}"),
        }
    }

    fn file(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.folder.path().join(name)).ok()
    }
}

#[test]
fn nobody_is_asked_before_the_user_chose_who_answers() {
    let mut fixture = Fixture::new(Some(ECHO));
    assert_eq!(fixture.assistant().name(), None);
    let inbox = fixture.platform.services().inbox().clone();
    let refused = fixture.assistant().listen(&topic(), inbox).err();
    assert_eq!(refused.unwrap(), "No assistant is chosen in the settings");
    assert_eq!(fixture.file("arguments"), None);

    let answer = fixture.answer().unwrap();
    let message = json!({ "role": "user", "content": "Why?" });
    let expected = Answer {
        value: json!({ "type": "user", "message": message }),
        price: Some(0.25),
    };
    assert_eq!(answer, expected);
    assert_eq!(
        fixture.assistant().signature(Model::Quick).unwrap(),
        "Claude (haiku)"
    );
    let settings = fixture.file("settings.toml").unwrap();
    assert!(settings.contains("provider = \"claude\""), "{settings}");
    // The program gets no tools, and what the topic says.
    let arguments = fixture.file("arguments").unwrap();
    for part in [
        "--tools\n\n",
        "--model\nhaiku\n",
        "--system-prompt\nBe kind.\n",
        "--json-schema\n{\"type\":\"object\"}\n",
    ] {
        assert!(arguments.contains(part), "{part:?} in {arguments}");
    }
}

#[test]
fn a_model_reads_only_the_folder_it_gets() {
    let mut fixture = Fixture::new(Some(ECHO));
    let project = fixture.folder.path().join("project");
    fs::create_dir(&project).unwrap();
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
    let arguments = fixture.file("arguments").unwrap();
    for part in [
        "--tools\nRead,Grep,Glob\n",
        "--disallowedTools\nRead(**/.*),Read(**/.*/**)\n",
        "--restricted\n",
        "--model\nsonnet\n",
    ] {
        assert!(arguments.contains(part), "{part:?} in {arguments}");
    }
    let place = fixture.file("place").unwrap();
    assert_eq!(Path::new(place.trim()), project.canonicalize().unwrap());
}

#[test]
fn a_model_sees_only_the_hidden_files_that_the_user_opened() {
    let topic = Topic {
        folder: Some(std::env::temp_dir()),
        ..topic()
    };
    let mut fixture = Fixture::with_settings(Some(ECHO), "hidden-files = [\".cargo/config.toml\"]");
    fixture.ask(&topic).unwrap();
    let arguments = fixture.file("arguments").unwrap();
    for part in [
        "Read(**/.*/**),Read(!/.cargo),Read(.cargo/*),Read(!/.cargo/config.toml),",
        "Be kind.\n\nHidden files are closed to your tools, apart from these: .cargo/config.toml.\n",
    ] {
        assert!(arguments.contains(part), "{part:?} in {arguments}");
    }
    let assistant = fixture.assistant();
    for path in ["src/main.rs", ".cargo/config.toml"] {
        assert_eq!(assistant.may_see(path), Ok(()));
    }
    assert_eq!(
        assistant.may_see("app/.env").unwrap_err(),
        "Claude gets no hidden files. Add app/.env to assistant.hidden-files in the settings if it \
         may read it."
    );
    // A pattern could open more than the user thinks of.
    let fixture = Fixture::with_settings(Some(ECHO), "hidden-files = [\"**/.*\"]");
    let problems = fixture
        .platform
        .services()
        .get::<Settings>()
        .unwrap()
        .problems();
    assert!(problems[0].reason.contains("is no path"), "{problems:?}");
    assert!(fixture.assistant().may_see(".env").is_err());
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
        let answer = Fixture::new(Some(&script)).answer();
        assert_eq!(answer, Err(reason.to_owned()), "{script}");
    }
    let missing = Fixture::new(None).answer().unwrap_err();
    assert!(missing.starts_with("cannot start "), "{missing}");
}

#[test]
fn a_question_is_asked_once_and_can_be_withdrawn() {
    let script = "read -r message\necho $$ > \"$FOLDER/asked\"\nsleep 60\n";
    let mut fixture = Fixture::new(Some(script));
    let mut listener = fixture.listen_to_claude(&topic()).unwrap();
    let (sender, answers) = mpsc::channel();
    listener
        .ask("Why?", move |heard, _| sender.send(heard).unwrap())
        .unwrap();
    let again = listener.ask("Why not?", |_, _| {});
    assert_eq!(again, Err("This was asked already".into()));
    let process = fixture.settle("the question", |fixture| {
        fixture
            .file("asked")
            .filter(|process| process.ends_with('\n'))
    });
    drop(listener);
    // The reply is dropped with its sender, unused.
    let refused = fixture.settle("the end", |_| match answers.try_recv() {
        Err(mpsc::TryRecvError::Empty) => None,
        answer => Some(answer),
    });
    assert_eq!(refused, Err(mpsc::TryRecvError::Disconnected));
    let process = Path::new("/proc").join(process.trim());
    fixture.settle("the end of the program", |_| {
        (!process.exists()).then_some(())
    });
}
