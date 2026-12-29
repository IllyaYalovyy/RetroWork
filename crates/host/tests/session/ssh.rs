//! The helper is reached through the `ssh` and `sshd` of this computer.
//!
//! `ssh` starts an `sshd` for each connection, so nothing listens at a port.

use std::{
    net::{Ipv4Addr, TcpListener},
    path::Path,
    process::Command,
    sync::mpsc::{self, Receiver},
};

use retrowork_host::{
    ask::{Answer, Asked, Expects, Questions},
    errands::Errands,
};

use super::*;

/// Another computer, whose keys only this test knows.
struct Server {
    computer: Computer,
    questions: Questions,
    /// Has a port that `ssh` is told to forward, as a terminal of the user could.
    _taken: TcpListener,
}

impl Server {
    /// `passphrase` protects the key of the user. The receiver gets the questions of `ssh`.
    fn new(passphrase: &str) -> (Self, Receiver<Asked>) {
        let mut computer = computer();
        let folder = computer.folder.path();
        for (key, passphrase) in [("host", ""), ("user", passphrase)] {
            let made = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-a", "1", "-C", ""])
                .args(["-N", passphrase, "-f"])
                .arg(folder.join(key))
                .status();
            assert!(made.unwrap().success());
        }
        let folder = folder.display();
        let server = format!(
            "HostKey {folder}/host\n\
             AuthorizedKeysFile {folder}/user.pub\n\
             PasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n\
             UsePAM no\n\
             StrictModes no\n\
             PidFile none\n\
             SetEnv HOME={folder}/home TMPDIR={folder}/tmp SHELL=/bin/sh\n"
        );
        fs::write(computer.folder.path().join("server"), server).unwrap();
        let program = ["/usr/sbin/sshd", "/usr/bin/sshd"].map(Path::new);
        let program = (program.into_iter().find(|program| program.exists())).expect("sshd");
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = taken.local_addr().unwrap();
        let client = format!(
            "Host computer\n\
             LocalForward {address} localhost:1\n\
             ExitOnForwardFailure yes\n\
             ProxyCommand {} -i -f {folder}/server -E {folder}/log\n\
             IdentityFile {folder}/user\n\
             IdentitiesOnly yes\n\
             IdentityAgent none\n\
             UserKnownHostsFile {folder}/known\n\
             GlobalKnownHostsFile /dev/null\n\
             ControlMaster auto\n\
             ControlPath {folder}/shared\n",
            program.display()
        );
        fs::write(computer.folder.path().join("client"), client).unwrap();
        let mut way = Way::ssh("computer");
        way.args.insert(0, format!("-F{folder}/client"));
        computer.way = way;

        let errands = Errands(HELPER.into());
        let (tell, asked) = mpsc::channel();
        let questions = Questions::listen(computer.place.files(), &errands, move |question| {
            let _ = tell.send(question);
        });
        let questions = questions.unwrap();
        (
            Self {
                computer,
                questions,
                _taken: taken,
            },
            asked,
        )
    }

    /// Connects, and gives these answers on the way. Returns the questions too.
    fn reach(
        &self,
        session: &Session,
        asked: &Receiver<Asked>,
        answers: &[Option<&str>],
    ) -> (Result<Reaching, Unreached>, Vec<Asked>) {
        let Computer {
            place,
            way,
            helpers,
            ..
        } = &self.computer;
        let environment = self.questions.environment();
        let mut reaching = Reaching::start(place, way, helpers, session, environment).unwrap();
        thread::scope(|scope| {
            let ended = scope.spawn(move || {
                let ended = reaching.wait(place.files(), helpers, |_| {});
                ended.map(|()| reaching)
            });
            let questions = answers.iter().map(|text| {
                let asked = asked.recv_timeout(LIMIT).expect("a question");
                self.questions.answer(Answer {
                    number: asked.number,
                    text: text.map(Into::into),
                });
                asked
            });
            let questions = questions.collect();
            (ended.join().unwrap(), questions)
        })
    }
}

#[test]
fn ssh_leads_to_a_computer_that_it_does_not_know_yet() {
    let (server, asked) = Server::new("");
    let line = Line::default();
    let connection = Connection::new(line.clone(), line.clone()).unwrap();
    let (reaching, questions) = server.reach(&new("one"), &asked, &[Some("yes")]);
    let [question] = &questions[..] else {
        panic!("{questions:?}");
    };
    assert!(question.text.contains("fingerprint"), "{question:?}");
    assert_eq!(question.expects, Expects::Text);
    let (process, carrying) = carried(reaching.unwrap(), &line);
    let home = server.computer.home();
    let lines = "echo \"$HOME\"; until [ -e \"$HOME/sign\" ]; do sleep 0.01; done; echo after";
    let (_run, told) = start(&connection, shell(lines));
    let first = told.recv_timeout(LIMIT).unwrap();
    assert!(
        matches!(first, Told::Event(RunEvent::Started { .. })),
        "{first:?}"
    );
    let Told::Event(RunEvent::Output(printed)) = told.recv_timeout(LIMIT).unwrap() else {
        panic!("it prints something");
    };
    assert_eq!(printed[0].text, home.display().to_string());

    // Otherwise a terminal of the user would end with this window.
    assert!(!server.computer.folder.path().join("shared").exists());

    // The network is gone for a while. Then nothing is asked any more.
    process.kill();
    // What `ssh` has said about the key is not the reason.
    let ended = Unreached::Away("the connection has ended".into());
    assert_eq!(carrying.join().unwrap(), Err(ended));
    fs::write(home.join("sign"), "").unwrap();
    let (reaching, _) = server.reach(&Session::Known("one".into()), &asked, &[]);
    let _connected = carried(reaching.unwrap(), &line);
    assert_eq!(output(&told), "after\n");
    assert!(asked.try_recv().is_err());
}

#[test]
fn ssh_asks_the_user_for_a_passphrase() {
    let (server, asked) = Server::new("a long secret");
    let answers = [Some("yes"), Some("a wrong one"), Some("a long secret")];
    let (reaching, questions) = server.reach(&new("one"), &asked, &answers);
    assert!(reaching.is_ok());
    for question in &questions[1..] {
        assert!(question.text.contains("passphrase"), "{question:?}");
        assert_eq!(question.expects, Expects::Secret);
    }
    drop(reaching);

    // Without an answer there is no way to get there.
    let (reaching, _) = server.reach(&new("two"), &asked, &[None]);
    let Err(Unreached::Away(reason)) = reaching.map(drop) else {
        panic!("nobody can get there");
    };
    assert!(reason.contains("Permission denied"), "{reason}");
}
