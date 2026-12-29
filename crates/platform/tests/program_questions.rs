//! Questions of programs reach the user one after another.

use std::{cell::RefCell, rc::Rc};

use retrowork_host::ask::{Answer, Asked, Expects};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Module, ModuleManifest, Platform,
};
use semver::Version;

type Answers = Rc<RefCell<Vec<Answer>>>;

/// Lets a program ask with the command `test.ask`.
struct Asking(Answers);

impl Module for Asking {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.asking", "Asking", Version::new(0, 1, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let answers = Rc::clone(&self.0);
        cx.command(CommandId::literal("test.ask"), "Ask", move |cx| {
            let expected = [
                ("password: \n", Expects::Secret),
                ("Touch your key", Expects::Nothing),
                ("Username", Expects::Text),
            ];
            for (number, (text, expects)) in (1..).zip(expected) {
                let asked = Asked {
                    number,
                    text: text.into(),
                    expects,
                    is_again: number == 3,
                };
                let answers = Rc::clone(&answers);
                cx.ask_for_program("Git push", asked, move |answer| {
                    answers.borrow_mut().push(answer);
                });
            }
            Ok(())
        })
    }
}

#[test]
fn programs_ask_one_after_another() {
    let answers = Answers::default();
    let mut platform = Platform::builder()
        .module(Asking(Rc::clone(&answers)))
        .build();
    let ask = CommandId::literal("test.ask");
    platform.execute(&ask, None).unwrap();
    // What needs no answer does not wait for one.
    assert_eq!(platform.shell().status(), "Git push: Touch your key");
    // Whoever draws the window can come back to a question until it has an answer.
    for _ in 0..2 {
        let password = platform.program_question().unwrap();
        assert_eq!(
            (&*password.title, &*password.detail),
            ("Git push", "password:")
        );
        assert!(password.is_secret && password.problem.is_none());
    }

    let password = platform.program_question().unwrap();
    platform.answer_name(password, "sesame".into());
    let name = platform.program_question().unwrap();
    assert_eq!(name.detail, "Username");
    assert!(!name.is_secret);
    assert_eq!(name.problem.as_deref(), Some("That was not right"));
    platform.refuse_name(name);
    let answer = |number, text: Option<&str>| Answer {
        number,
        text: text.map(Into::into),
    };
    let expected = [answer(1, Some("sesame")), answer(3, None)];
    assert_eq!(*answers.borrow(), expected);
    assert!(platform.program_question().is_none());

    // The next one is asked as if nothing had been.
    platform.execute(&ask, None).unwrap();
    assert!(platform.program_question().unwrap().is_secret);
}
