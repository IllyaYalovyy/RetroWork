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

use super::records::{End, Request};
use crate::{
    Answer, Heard, Topic,
    files::UseTool,
    talk::{AskModel, Order, Reached, Said},
};

/// Gets what is heard of a model.
type Reply = Box<dyn FnMut(Heard, &mut CommandContext<'_>)>;

/// A model that waits for one question. Dropping it withdraws the question.
pub struct Listener(Rc<Asked>);

pub(super) struct Asked {
    /// What keeps the model at work, until the user stops it.
    talk: RefCell<Option<Running<Order>>>,
    request: Request,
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
    /// that of the `project`. The `request` records what comes of the question.
    pub(super) fn new(
        model: Reached,
        topic: &Topic,
        opened: Vec<String>,
        project: &Host,
        request: Request,
    ) -> Self {
        let work = AskModel {
            model,
            topic: topic.clone(),
            opened: opened.clone(),
        };
        Self(Rc::new_cyclic(|asked: &Weak<Asked>| {
            let asked = Weak::clone(asked);
            Asked {
                talk: RefCell::new(Some(project.own().start(work, move |told, cx| {
                    if let Some(asked) = asked.upgrade() {
                        asked.hear(told, cx);
                    }
                }))),
                request,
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
        if !self.0.send(Order::Ask(question.to_owned())) {
            return Err("The program has ended".into());
        }
        self.0.request.begin(question, Rc::downgrade(&self.0));
        let caller = Caller::now();
        *self.0.reply.borrow_mut() = Some(Box::new(move |heard, cx| {
            let _ = caller.call_with(cx, |cx| reply(heard, cx));
        }));
        Ok(())
    }

    /// Withdraws the question, which failed because of this `problem`.
    pub fn give_up(self, problem: &str) {
        self.0.request.end(End::Failed(problem));
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.request.end(End::Stopped);
    }
}

impl Asked {
    fn send(&self, order: Order) -> bool {
        (self.talk.borrow().as_ref()).is_some_and(|talk| talk.send(order))
    }

    /// Withdraws the question for the user, and tells whoever asked.
    pub(super) fn stop(&self, cx: &mut CommandContext<'_>) {
        self.request.end(End::Stopped);
        self.talk.take();
        if let Some(mut reply) = self.reply.take() {
            reply(Heard::Stopped, cx);
        }
    }

    fn hear(
        self: &Rc<Self>,
        told: Told<Said, Result<Answer, String>>,
        cx: &mut CommandContext<'_>,
    ) {
        let heard = match told {
            Told::Event(Said::Uses { tool, arguments }) => return self.use_tool(tool, arguments),
            Told::Event(Said::Heard(heard)) => heard,
            Told::Ended(answer) => {
                self.request.end(match &answer {
                    Ok(answer) => End::Answered(answer),
                    Err(problem) => End::Failed(problem),
                });
                Heard::Answer(answer)
            }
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
            self.send(Order::Used(refused));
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
                asked.send(Order::Used(said));
            }
        });
        *self.tool.borrow_mut() = Some(using);
    }
}
