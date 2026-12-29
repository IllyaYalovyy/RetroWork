//! Questions of programs that have no terminal.

use std::{
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::Duration,
};

use retrowork_host::{
    ask::{Answer, Asked, Expects, Questions},
    errands::Errands,
    files::{Disk, Files},
};

const LIMIT: Duration = Duration::from_secs(20);

struct Listening {
    questions: Questions,
    asked: Receiver<Asked>,
}

impl Listening {
    fn new() -> Self {
        let files: Files = Arc::new(Disk);
        let errands = Errands(env!("CARGO_BIN_EXE_retrowork-host-helper").into());
        let (tell, asked) = mpsc::channel();
        let questions = Questions::listen(&files, &errands, move |question| {
            let _ = tell.send(question);
        });
        Self {
            questions: questions.unwrap(),
            asked,
        }
    }

    /// Starts a program of a shell that asks here.
    fn start(&self, script: &str) -> Child {
        let mut shell = Command::new("sh");
        shell
            .args(["-c", script])
            .envs(self.questions.environment());
        shell.stdout(Stdio::piped()).spawn().unwrap()
    }

    fn next(&self) -> Asked {
        self.asked.recv_timeout(LIMIT).expect("a question")
    }

    fn answer(&self, asked: &Asked, text: Option<&str>) {
        let answer = Answer {
            number: asked.number,
            text: text.map(Into::into),
        };
        assert!(self.questions.answer(answer.clone()));
        assert!(!self.questions.answer(answer), "it has an answer");
    }
}

/// How the program ended, and what it printed.
fn end(program: Child) -> (Option<i32>, String) {
    let Output { status, stdout, .. } = program.wait_with_output().unwrap();
    (status.code(), String::from_utf8(stdout).unwrap())
}

#[test]
fn a_program_without_a_terminal_gets_the_answer_of_the_user() {
    let listening = Listening::new();
    for program in ["SSH_ASKPASS", "GIT_ASKPASS"] {
        let asking = listening.start(&format!("\"${program}\" \"Password for me:\n\""));
        let asked = listening.next();
        assert_eq!(asked.text, "Password for me:\n");
        assert_eq!(asked.expects, Expects::Secret);
        listening.answer(&asked, Some("open ‘sesame’ "));
        assert_eq!(end(asking), (Some(0), "open ‘sesame’ \n".into()));
    }
}

#[test]
fn an_empty_answer_is_none_that_was_refused() {
    let listening = Listening::new();
    for (answer, expected) in [
        (Some(""), (Some(0), "\n".into())),
        (None, (Some(1), "".into())),
    ] {
        let asking = listening.start("\"$SSH_ASKPASS\" question");
        listening.answer(&listening.next(), answer);
        assert_eq!(end(asking), expected);
    }
}

#[test]
fn several_programs_can_ask_at_the_same_time() {
    let listening = Listening::new();
    let first = listening.start("\"$SSH_ASKPASS\" first");
    let asked = listening.next();
    let second = listening.start("\"$SSH_ASKPASS\" second");
    listening.answer(&listening.next(), Some("2"));
    assert_eq!(end(second), (Some(0), "2\n".into()));
    assert!(listening.questions.are_open());
    listening.answer(&asked, Some("1"));
    assert!(!listening.questions.are_open());
    assert_eq!(end(first), (Some(0), "1\n".into()));
}

#[test]
fn a_program_that_asks_the_same_again_got_a_wrong_answer() {
    let listening = Listening::new();
    // One key can be for the computer and for another one on the way there.
    for _ in 0..2 {
        let asking = listening.start("for _ in 1 2; do \"$SSH_ASKPASS\" question; done; :");
        for is_again in [false, true] {
            let asked = listening.next();
            assert_eq!(asked.is_again, is_again);
            listening.answer(&asked, Some("1"));
        }
        assert_eq!(end(asking), (Some(0), "1\n1\n".into()));
    }
}

#[test]
fn a_note_waits_for_no_answer() {
    let listening = Listening::new();
    let noting = listening.start("SSH_ASKPASS_PROMPT=none \"$SSH_ASKPASS\" 'Touch your key'");
    let asked = listening.next();
    assert_eq!(
        (&*asked.text, asked.expects),
        ("Touch your key", Expects::Nothing)
    );
    assert_eq!(end(noting), (Some(0), "".into()));
}

#[test]
fn nobody_waits_for_an_answer_when_it_is_over() {
    let listening = Listening::new();
    let asking = listening.start("\"$SSH_ASKPASS\" question");
    listening.next();
    listening.questions.refuse_all();
    assert_eq!(end(asking), (Some(1), "".into()));

    let asking = listening.start("\"$SSH_ASKPASS\" question");
    listening.next();
    let (_, program) = (listening.questions.environment())
        .find(|(name, _)| name == "SSH_ASKPASS")
        .unwrap();
    drop(listening);
    assert_eq!(end(asking), (Some(1), "".into()));
    assert!(Command::new(program).arg("question").output().is_err());
}

#[test]
fn ssh_gets_the_passphrase_of_a_key() {
    let folder = tempfile::tempdir().unwrap();
    let key = folder.path().join("key");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "a long secret", "-C", "", "-f"])
        .arg(&key)
        .status();
    assert!(made.unwrap().success());
    let listening = Listening::new();
    let reading = listening.start(&format!("ssh-keygen -y -f '{}'", key.display()));
    let asked = listening.next();
    assert!(asked.text.contains("passphrase"), "{asked:?}");
    assert_eq!(asked.expects, Expects::Secret);
    listening.answer(&asked, Some("a long secret"));
    let (code, read) = end(reading);
    let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    assert_eq!((code, read.trim()), (Some(0), public.trim()));
}
