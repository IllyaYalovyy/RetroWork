//! The Assistant module through the platform's public API. Scripts stand in for
//! the programs of the models, and a thread for a server.

mod claude;
mod codex;
mod requests;
mod server;

use std::{
    fs,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

use retrowork_assistant::{Answer, Assistant, AssistantModule, Heard, Listener, Model, Topic};
use retrowork_platform::{Platform, settings::Settings, test_support::write_script};
use serde_json::json;

struct Fixture {
    folder: tempfile::TempDir,
    platform: Platform,
}

/// A question that needs no files.
fn topic() -> Topic {
    Topic {
        purpose: "Test".into(),
        model: Model::Quick,
        instructions: "Be kind.".into(),
        schema: json!({ "type": "object" }),
        folder: None,
    }
}

impl Fixture {
    /// The user has these `settings` of the assistant. The `script` is the
    /// program of each model. It knows its folder as `$FOLDER`.
    fn new(settings: &str, script: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("program");
        if !script.is_empty() {
            let start = format!("FOLDER={:?}\n{script}", folder.path());
            write_script(&program, &start);
        }
        let file = folder.path().join("settings.toml");
        let content = format!(
            "[assistant]\nclaude-program = {program:?}\ncodex-program = {program:?}\n{settings}\n"
        );
        fs::write(&file, content).unwrap();
        let platform = Platform::builder()
            .user_settings(file)
            .module(AssistantModule)
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        Self { folder, platform }
    }

    fn assistant(&self) -> Rc<Assistant> {
        self.platform.services().get().unwrap()
    }

    /// What is wrong with the settings.
    fn problems(&self) -> Vec<String> {
        let settings = self.platform.services().get::<Settings>().unwrap();
        (settings.problems().iter())
            .map(|problem| problem.reason.clone())
            .collect()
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

    fn listen(&self, topic: &Topic) -> Result<Listener, String> {
        self.assistant().listen(topic, &self.platform.host())
    }

    /// Everything that is heard about a question, up to the answer.
    fn ask(&mut self, topic: &Topic) -> Result<Vec<Heard>, String> {
        let mut listener = self.listen(topic)?;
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

    /// A folder with the files of a project.
    fn project(&self) -> PathBuf {
        let project = self.folder.path().join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(project.join(".env"), "KEY=1\n").unwrap();
        project.canonicalize().unwrap()
    }

    fn file(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.folder.path().join(name)).ok()
    }

    /// Checks that the program was started with all `parts`.
    fn expect_arguments(&self, parts: &[&str]) {
        let arguments = self.file("arguments").unwrap();
        for part in parts {
            assert!(arguments.contains(part), "{part:?} in {arguments}");
        }
    }
}

#[test]
fn nobody_is_asked_before_the_user_chose_who_answers() {
    let fixture = Fixture::new("model = \"codex:gpt-7\"", "touch \"$FOLDER/started\"\n");
    let assistant = fixture.assistant();
    assert_eq!(assistant.name(Model::Capable), None);
    assert_eq!(assistant.signature(Model::Quick), None);
    let refused = fixture.listen(&topic()).err().unwrap();
    assert_eq!(refused, "No assistant is chosen in the settings");
    assert_eq!(fixture.file("started"), None);

    // The offer has a link for everybody who can answer.
    let offer = Assistant::offer();
    for (title, name) in [
        ("Use Claude", "Claude"),
        ("Use Codex", "Codex"),
        ("Use a Local Model", "Local Model"),
    ] {
        let (_, link) = offer.split_once(&format!("[{title}](")).unwrap();
        let (link, _) = link.split_once(')').unwrap();
        let mut fixture = Fixture::new("", "");
        let assistant = fixture.assistant();
        let shell = fixture.platform.shell_mut();
        assert_eq!(assistant.follow("https://example.org", shell), None);
        assert_eq!(assistant.follow(link, shell), Some(Ok(())));
        fixture.settle("the choice", |fixture| {
            (fixture.assistant().name(Model::Quick).as_deref() == Some(name)).then_some(())
        });
        let provider = link.split_once(':').unwrap().1;
        let setting = format!("provider = \"{provider}\"");
        fixture.settle("the choice in the file", |fixture| {
            (fixture.file("settings.toml")?.contains(&setting)).then_some(())
        });

        // Then only the settings can change that.
        let shell = fixture.platform.shell_mut();
        let refused = assistant.follow("assistant:codex", shell);
        assert!(refused.unwrap().unwrap_err().starts_with(name));
        assert!(fixture.file("settings.toml").unwrap().contains(&setting));
    }
}

#[test]
fn each_kind_of_question_can_have_its_own_model() {
    let signatures = |settings: &str| {
        let fixture = Fixture::new(settings, "");
        assert_eq!(fixture.problems(), [""; 0]);
        let assistant = fixture.assistant();
        [Model::Quick, Model::Capable].map(|model| assistant.signature(model).unwrap())
    };
    assert_eq!(
        signatures("provider = \"claude\""),
        ["Claude (haiku)", "Claude (sonnet)"]
    );
    assert_eq!(
        signatures("provider = \"codex\"\nmodel = \"gpt-7\""),
        ["Codex (gpt-6-luna)", "Codex (gpt-7)"]
    );
    // The names of models have colons, too.
    assert_eq!(
        signatures(
            "provider = \"claude\"\nquick-model = \"server:qwen3.5:9b\"\nmodel = \"codex:\""
        ),
        ["Local Model (qwen3.5:9b)", "Codex (gpt-6.2-sol)"]
    );
    assert_eq!(
        signatures(
            "provider = \"server\"\nmodel = \"qwen3.5:9b\"\nserver = \"https://ai.example.org/v1\""
        ),
        ["ai.example.org", "ai.example.org (qwen3.5:9b)"]
    );

    let reads = |settings: &str| {
        let fixture = Fixture::new(settings, "");
        assert_eq!(fixture.problems(), [""; 0]);
        let assistant = fixture.assistant();
        [Model::Reading, Model::Confirming].map(|model| assistant.signature(model).unwrap())
    };
    assert_eq!(
        reads("provider = \"claude\""),
        ["Claude (haiku)", "Claude (sonnet)"]
    );
    assert_eq!(
        reads("provider = \"codex\""),
        ["Codex (gpt-6.2-sol)", "Codex (gpt-6.2-sol)"]
    );
    assert_eq!(
        reads("provider = \"claude\"\nreading-model = \"codex:\"\nconfirming-model = \"opus\""),
        ["Codex (gpt-6.2-sol)", "Claude (opus)"]
    );
    // Without a choice, whoever answers the user reads their functions. Which model of a
    // server is right is known from there.
    assert_eq!(
        reads("provider = \"server\"\nmodel = \"qwen3.5:9b\""),
        ["Local Model (qwen3.5:9b)"; 2]
    );
    assert_eq!(
        reads("provider = \"claude\"\nmodel = \"server:qwen3.5:9b\"\nconfirming-model = \"opus\""),
        ["Local Model (qwen3.5:9b)", "Claude (opus)"]
    );
    assert_eq!(
        reads("provider = \"claude\"\nmodel = \"opus\""),
        ["Claude (haiku)", "Claude (sonnet)"]
    );
}

#[test]
fn a_model_gets_no_hidden_files_that_the_user_did_not_open() {
    let nobody = Fixture::new("", "");
    assert_eq!(
        nobody.assistant().may_see("app/.env"),
        Err(
            "The assistant gets no hidden files. Add app/.env to assistant.hidden-files in the \
             settings if it may read it."
                .into()
        )
    );
    let opened = "provider = \"codex\"\nhidden-files = [\".cargo/config.toml\"]";
    let fixture = Fixture::new(opened, "");
    let assistant = fixture.assistant();
    assert_eq!(assistant.may_see("src/main.rs"), Ok(()));
    assert_eq!(assistant.may_see(".cargo/config.toml"), Ok(()));
    let refused = assistant.may_see(".cargo/credentials.toml").unwrap_err();
    assert!(refused.starts_with("Codex gets no hidden files. Add .cargo/credentials.toml"));
    // Outside of projects, all folders around a file count.
    assert_eq!(assistant.may_see("/home/someone/notes.rs"), Ok(()));
    assert_eq!(
        assistant.may_see("/home/someone/.ssh/config"),
        Err("Codex gets no hidden files outside of projects".into())
    );
}

#[test]
fn settings_that_cannot_work_are_refused() {
    for (setting, reason) in [
        (
            "hidden-files = [\"**/.env\"]",
            "is no path of a file or folder",
        ),
        ("server = \"localhost:1234\"", "is no address of a server"),
        (
            "server-key = \"sk-123\"",
            "The key itself does not belong here",
        ),
        ("provider = \"gemini\"", "gemini"),
    ] {
        let fixture = Fixture::new(setting, "");
        let problems = fixture.problems();
        assert!(problems[0].contains(reason), "{setting}: {problems:?}");
        // Nothing of it is in effect.
        assert!(fixture.assistant().may_see(".env").is_err());
        assert_eq!(fixture.assistant().name(Model::Quick), None);
    }
}

#[test]
fn a_question_is_asked_once_and_can_be_withdrawn() {
    let script = "read -r message\necho $$ > \"$FOLDER/asked\"\nsleep 60\n";
    let mut fixture = Fixture::new("provider = \"claude\"", script);
    let mut listener = fixture.listen(&topic()).unwrap();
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
    let process = PathBuf::from("/proc").join(process.trim());
    fixture.settle("the end of the program", |_| {
        (!process.exists()).then_some(())
    });
}
