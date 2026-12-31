//! What the user can see of the requests, and how they stop them.

use std::{cell::RefCell, rc::Rc};

use retrowork_assistant::{COMMAND_SHOW_REQUESTS, COMMAND_STOP, Heard, Topic, VIEW_REQUESTS};
use retrowork_platform::{
    CommandId, Severity, StatusLabel, StatusProgress, ViewContent, ViewEvent, ViewId, ViewTarget,
};

use super::{Fixture, topic};

impl Fixture {
    /// The icon in the status bar.
    fn icon(&self) -> Option<StatusLabel> {
        let shell = self.platform.shell();
        let mut entries = self.platform.contributions().status_entries(shell);
        entries.find_map(|(id, label, _)| (id == Some("status.assistant")).then_some(label))
    }

    fn requests(&self) -> String {
        let view = ViewId::literal(VIEW_REQUESTS);
        let Some(ViewContent::Text(model)) = self.platform.view_content(&view) else {
            panic!("the requests are lines of text");
        };
        let lines = model.lines.iter().chain(&model.unfinished);
        lines.map(|line| format!("{}\n", line.text)).collect()
    }
}

#[test]
fn a_request_can_be_read_with_its_answer() {
    assert!(Fixture::new("", "").icon().is_none());
    let script = r#"
read -r message
printf '%s\n' '{"type":"result","structured_output":{"answer":"One\nTwo"},"total_cost_usd":0.0123}'
"#;
    let mut fixture = Fixture::new("provider = \"claude\"", script);
    let idle = fixture.icon().unwrap();
    assert_eq!(
        (idle.text.as_str(), idle.progress),
        ("The assistant is idle", None)
    );
    // A model that only gets ready is no request.
    drop(fixture.listen(&topic()).unwrap());
    assert_eq!(fixture.requests(), "");

    fixture.answer().unwrap();
    let requests = fixture.requests();
    let (title, rest) = requests.split_once('\n').unwrap();
    assert!(
        title.contains(" · Test · Claude (haiku) · answered in "),
        "{title}"
    );
    assert!(title.ends_with(" s · worth $0.012"), "{title}");
    let texts = "Instructions\nBe kind.\n\nQuestion\nWhy?\n\n\
                 Answer\n{\n  \"answer\": \"One\nTwo\"\n}\n\n";
    assert_eq!(rest, texts);
}

#[test]
fn a_failure_is_marked_until_the_user_has_looked() {
    let script = "echo 'Log in first' >&2\nexit 1\n";
    let mut fixture = Fixture::new("provider = \"claude\"", script);
    assert!(fixture.answer().is_err());
    let icon = fixture.icon().unwrap();
    assert_eq!(icon.severity, Some(Severity::Error));
    let detail = icon.detail.unwrap();
    assert!(
        detail.starts_with("Failed: Test, Claude (haiku): Log in first\n"),
        "{detail}"
    );
    assert!(fixture.requests().contains("\nError\nLog in first\n"));
    let show = CommandId::literal(COMMAND_SHOW_REQUESTS);
    fixture.platform.execute(&show, None).unwrap();
    fixture.platform.pump();
    // That the list is open does not mean that the failure is on the screen.
    assert_eq!(fixture.icon().unwrap().severity, Some(Severity::Error));
    let view = ViewId::literal(VIEW_REQUESTS);
    let Some(ViewContent::Text(model)) = fixture.platform.view_content(&view) else {
        panic!("the requests are lines of text");
    };
    let [unseen] = model.unseen[..] else {
        panic!("one failure is not seen: {:?}", model.unseen);
    };
    assert_eq!(
        fixture.requests().lines().nth(unseen.row),
        Some("Log in first")
    );
    assert_eq!(model.reveal.unwrap().point.line, unseen.row + 1);
    let seen = ViewEvent::LineSeen(unseen.id);
    (fixture.platform.view_event(&ViewTarget::View(view), seen)).unwrap();
    assert_eq!(fixture.icon().unwrap().severity, None);

    // Whoever asked can give up, too.
    let mut listener = fixture.listen(&topic()).unwrap();
    listener.ask("Why?", |_, _| {}).unwrap();
    listener.give_up("Too late");
    assert!(fixture.requests().ends_with("\nError\nToo late\n\n"));
}

#[test]
fn the_user_stops_everything_at_once() {
    let script = "read -r message\necho >> \"$FOLDER/asked\"\nsleep 60\n";
    let mut fixture = Fixture::new("provider = \"claude\"", script);
    let stop = CommandId::literal(COMMAND_STOP);
    assert!(fixture.platform.execute(&stop, None).is_err());
    let heard = Rc::<RefCell<Vec<_>>>::default();
    let listeners = ["One", "Two"].map(|purpose| {
        let topic = Topic {
            purpose: purpose.into(),
            ..topic()
        };
        let mut listener = fixture.listen(&topic).unwrap();
        let heard = heard.clone();
        (listener.ask("Why?", move |said, _| heard.borrow_mut().push(said))).unwrap();
        listener
    });
    fixture.settle("the questions", |fixture| {
        fixture.file("asked").filter(|asked| asked.len() == 2)
    });
    let icon = fixture.icon().unwrap();
    assert_eq!(icon.progress, Some(StatusProgress::Unknown));
    let working = "One: Claude (haiku)\nTwo: Claude (haiku)\n";
    assert!(icon.detail.unwrap().starts_with(working));
    fixture.platform.execute(&stop, None).unwrap();
    assert_eq!(*heard.borrow(), [Heard::Stopped, Heard::Stopped]);
    let icon = fixture.icon().unwrap();
    assert_eq!((icon.progress, icon.severity), (None, None));
    assert_eq!(fixture.requests().matches(" · stopped after ").count(), 2);
    drop(listeners);
}

#[test]
fn the_icon_counts_unread_comments() {
    let fixture = Fixture::new("provider = \"claude\"", "");
    fixture.assistant().show_unread(2);
    let icon = fixture.icon().unwrap();
    assert_eq!(icon.parts[0].text, "2");
    let detail = icon.detail.unwrap();
    assert!(
        detail.starts_with("2 unread comments in Comments\n"),
        "{detail}"
    );
    fixture.assistant().show_unread(0);
    assert_eq!(fixture.icon().unwrap().parts[0].text, "");
}
