//! A model that waits for a question, whoever provides it.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
};

use retrowork_host::work::Told;
use retrowork_platform::{
    Caller, CommandContext,
    host::{Host, Running},
};
use serde_json::Value;

use crate::{
    Answer, Heard, Topic,
    files::UseTool,
    talk::{AskModel, Order, Reached, Said},
};

/// Gets what is heard of a model.
type Reply = Box<dyn FnMut(Heard, &mut CommandContext<'_>)>;

/// A model that waits for one question. Dropping it withdraws the question.
pub struct Listener(Rc<Asked>);

struct Asked {
    talk: Running<Order>,
    /// Where the files of the project are.
    project: Host,
    /// The folder with the files that the model may see, and the hidden ones among them.
    folder: Option<PathBuf>,
    opened: Vec<String>,
    /// The tool that the model uses.
    tool: RefCell<Option<Running>>,
    was_asked: Cell<bool>,
    /// Whoever asked. Taken out while it hears something.
    reply: RefCell<Option<Reply>>,
}

impl Listener {
    /// Gets a `model` ready on the computer of the user. The files that it may see are on
    /// that of the `project`.
    pub(crate) fn new(model: Reached, topic: &Topic, opened: Vec<String>, project: &Host) -> Self {
        let work = AskModel {
            model,
            topic: topic.clone(),
            opened: opened.clone(),
        };
        Self(Rc::new_cyclic(|asked: &Weak<Asked>| {
            let asked = Weak::clone(asked);
            Asked {
                talk: project.own().start(work, move |told, cx| {
                    if let Some(asked) = asked.upgrade() {
                        asked.hear(told, cx);
                    }
                }),
                project: project.clone(),
                folder: topic.folder.clone(),
                opened,
                tool: RefCell::default(),
                was_asked: Cell::default(),
                reply: RefCell::default(),
            }
        }))
    }

    /// Asks `question`, the only one of this listener. `reply` gets what is
    /// heard from the model, until the listener is dropped.
    pub fn ask(
        &mut self,
        question: &str,
        mut reply: impl FnMut(Heard, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), String> {
        if self.0.was_asked.replace(true) {
            return Err("This was asked already".into());
        }
        if !self.0.talk.send(Order::Ask(question.to_owned())) {
            return Err("The program has ended".into());
        }
        let caller = Caller::now();
        *self.0.reply.borrow_mut() = Some(Box::new(move |heard, cx| {
            let _ = caller.call_with(cx, |cx| reply(heard, cx));
        }));
        Ok(())
    }
}

impl Asked {
    fn hear(
        self: &Rc<Self>,
        told: Told<Said, Result<Answer, String>>,
        cx: &mut CommandContext<'_>,
    ) {
        let heard = match told {
            Told::Event(Said::Uses { tool, arguments }) => return self.use_tool(tool, arguments),
            Told::Event(Said::Heard(heard)) => heard,
            Told::Ended(answer) => Heard::Answer(answer),
        };
        let Some(mut reply) = self.reply.take() else {
            return;
        };
        reply(heard, cx);
        *self.reply.borrow_mut() = Some(reply);
    }

    /// Uses a tool for the model, beside the files of the project.
    fn use_tool(self: &Rc<Self>, name: String, arguments: Value) {
        let Some(folder) = self.folder.clone() else {
            let refused = Err("There are no files to look at".into());
            self.talk.send(Order::Used(refused));
            return;
        };
        let work = UseTool {
            folder,
            opened: self.opened.clone(),
            name,
            arguments,
        };
        let asked = Rc::downgrade(self);
        let using = self.project.ask(work, move |said, _| {
            if let Some(asked) = asked.upgrade() {
                asked.talk.send(Order::Used(said));
            }
        });
        *self.tool.borrow_mut() = Some(using);
    }
}
