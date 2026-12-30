//! Asks for the files that a text finds.

use std::cell::{Cell, RefCell};

use retrowork_host::RawPath;
use retrowork_projects::OpenProject;

use crate::finder::{Ask, Results};

/// Longest query used, in characters.
pub(crate) const MAX_QUERY: usize = 1024;

/// The window's end of [`FindFiles`]. The work ends when this is dropped.
pub(crate) struct Finder {
    /// Hands a request to the work, unless that has ended.
    send: Box<dyn Fn(Ask) -> bool>,
    asked: Cell<u64>,
    projects: RefCell<(Vec<OpenProject>, bool)>,
    pub(crate) text: RefCell<String>,
}

impl Finder {
    pub fn new(send: impl Fn(Ask) -> bool + 'static) -> Self {
        Self {
            send: Box::new(send),
            asked: Cell::new(0),
            projects: RefCell::default(),
            text: RefCell::default(),
        }
    }

    fn ask(&self, ask: Ask) {
        if (self.send)(ask) {
            self.asked.set(self.asked.get() + 1);
        }
    }

    /// Whether these are the results of all that was asked for.
    pub fn is_answered_by(&self, results: &Results) -> bool {
        results.answers == self.asked.get()
    }

    /// Sets the open projects. Does nothing when nothing changed, so it can
    /// be called on every render.
    pub fn set_projects(&self, projects: Vec<OpenProject>, include_generated: bool) {
        let wanted = (projects, include_generated);
        if *self.projects.borrow() != wanted {
            self.projects.replace(wanted.clone());
            self.ask(Ask::Projects(wanted.0, wanted.1));
        }
    }

    /// Reads every project again.
    pub fn refresh(&self) {
        self.ask(Ask::Refresh);
    }

    /// Finds a text, of which only so much counts as somebody would type.
    pub fn query(&self, text: &str) {
        let text: String = text.chars().take(MAX_QUERY).collect();
        if *self.text.borrow() != text {
            self.text.replace(text.clone());
            self.ask(Ask::Text(text));
        }
    }

    /// Forgets the text. The files of `recent`, the last one first, come first from now on.
    pub fn start_over(&self, recent: Vec<RawPath>) {
        self.text.take();
        self.ask(Ask::StartOver(recent));
    }
}
