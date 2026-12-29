//! Questions of programs that have no terminal, such as the password that `ssh` needs.

use std::{cell::RefCell, collections::VecDeque, rc::Rc};

use retrowork_host::ask::{Answer, Asked, Expects};

use crate::{
    CommandContext, NamePart, NameRequest, Tone, activation::ActivationContext,
    command::CommandDefinition, id::CommandId, module::ActivationError,
};

/// Takes what the user types, or their refusal.
const COMMAND_ANSWER: &str = "workbench.answer-program";

struct Waiting {
    title: String,
    asked: Asked,
    answered: Box<dyn FnOnce(Answer)>,
}

/// The questions that the user has not answered yet. The window shows the first one as soon
/// as no other dialog is open. The core module keeps them.
#[derive(Default)]
pub(crate) struct ProgramQuestions(RefCell<VecDeque<Waiting>>);

impl ProgramQuestions {
    pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let questions = Rc::<Self>::default();
        cx.provide(Rc::clone(&questions))?;
        let command = CommandId::literal(COMMAND_ANSWER);
        let command = CommandDefinition::new(command, "Answer a Program", move |cx| {
            let text = cx.string_arg("name").ok().map(str::to_owned);
            let first = questions.0.borrow_mut().pop_front();
            if let Some(Waiting {
                asked, answered, ..
            }) = first
            {
                let number = asked.number;
                answered(Answer { number, text });
            }
            Ok(())
        });
        cx.register_command(command.requires_arguments())
    }

    /// What a dialog has to ask for the first one.
    pub(crate) fn first(&self) -> Option<NameRequest> {
        let waiting = self.0.borrow();
        let Waiting { title, asked, .. } = waiting.front()?;
        Some(NameRequest {
            kind: "program",
            title: title.clone(),
            detail: asked.text.trim().to_owned(),
            confirm: "Continue",
            name: String::new(),
            selected: NamePart::All,
            problem: (asked.is_again).then(|| "That was not right".into()),
            is_secret: asked.expects == Expects::Secret,
            cancel: Some(CommandId::literal(COMMAND_ANSWER)),
            command: CommandId::literal(COMMAND_ANSWER),
            args: serde_json::Map::new(),
        })
    }
}

impl CommandContext<'_> {
    /// Puts a question of a program to the user, in a dialog with this title. `answered`
    /// gets what they type, or that they do not want to answer. What needs no answer is
    /// only shown.
    pub fn ask_for_program(
        &mut self,
        title: impl Into<String>,
        asked: Asked,
        answered: impl FnOnce(Answer) + 'static,
    ) {
        let title = title.into();
        if asked.expects == Expects::Nothing {
            let note = format!("{title}: {}", asked.text.trim());
            self.shell.output().append(note.clone(), Tone::Warning);
            return self.shell.set_status(note);
        }
        let Some(questions) = self.services.get::<ProgramQuestions>() else {
            return;
        };
        questions.0.borrow_mut().push_back(Waiting {
            title,
            asked,
            answered: Box::new(answered),
        });
    }
}
