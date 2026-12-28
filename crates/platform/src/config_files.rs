//! The small text files that people configure RetroWork with.
//!
//! A work beside the files tells their texts, now and after each change, and writes
//! them. So the window has them at hand at any time. What it changes counts at once,
//! and is on the disk soon after.

mod keep;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::{files::Files, work::Told};

pub(crate) use keep::KeepTexts;
use keep::{Kept, NotWritten, Rewrite, read_all};
pub use keep::{MAX_CONFIG_BYTES, TextsAt};

use crate::{
    CommandContext, Shell, Tone,
    host::{Host, Running},
};

/// The text of a file, or why it cannot be read.
pub type Text = Result<String, String>;

/// Makes a new text from the one that a file has, if there is a file, or tells why
/// that is not possible.
type Change = Box<dyn Fn(Option<&str>) -> Result<String, String>>;

/// The texts of configuration files that belong together.
#[derive(Default)]
pub struct ConfigFiles {
    wanted: RefCell<Vec<TextsAt>>,
    files: RefCell<BTreeMap<PathBuf, ConfigFile>>,
    revision: Cell<u64>,
    keeper: RefCell<Option<Running<Rewrite>>>,
}

/// A file as the window sees it. A text that is `None` says that there is no file.
#[derive(Default)]
struct ConfigFile {
    /// What the disk has, as far as the window knows.
    disk: Option<Text>,
    /// The same with all changes.
    text: Option<Text>,
    /// What the window has changed and the disk does not have yet.
    changes: Vec<Change>,
    /// The text that is being written, and how many of the changes it has.
    written: Option<(String, usize)>,
}

impl ConfigFile {
    /// Makes the changes once more, in the text that the disk has now. Gives up those
    /// that are not possible there, and returns the reasons.
    fn redo(&mut self) -> Vec<String> {
        let mut reasons = Vec::new();
        self.text.clone_from(&self.disk);
        let text = &mut self.text;
        self.changes.retain(|change| {
            let changed = match text {
                Some(Err(reason)) => Err(reason.clone()),
                Some(Ok(text)) => change(Some(text)),
                None => change(None),
            };
            let is_possible = changed.is_ok();
            match changed {
                Ok(changed) => *text = Some(Ok(changed)),
                Err(reason) => reasons.push(reason),
            }
            is_possible
        });
        reasons
    }
}

impl ConfigFiles {
    /// Has these files followed as well. This counts from the next start on.
    pub(crate) fn want(&self, texts: TextsAt) {
        self.wanted.borrow_mut().push(texts);
    }

    /// Reads all files at once, for a window that is not open yet.
    pub(crate) fn read(&self, files: &Files) {
        let texts = read_all(files, &self.wanted.borrow());
        let texts = texts.into_iter().map(|(path, text)| (path, Some(text)));
        self.take_texts(texts.collect());
    }

    /// Follows the files until this is dropped or stopped. `changed` is called
    /// whenever one has another text without the window having changed it.
    pub(crate) fn start(
        self: &Rc<Self>,
        host: &Host,
        changed: impl Fn(&mut CommandContext<'_>) + 'static,
    ) {
        let keep = KeepTexts {
            wanted: self.wanted.borrow().clone(),
            known: (self.files.borrow().iter())
                .filter_map(|(path, file)| Some((path.clone(), file.disk.clone()?)))
                .collect(),
        };
        let files = Rc::downgrade(self);
        let keeper = host.start(keep, move |told, cx| {
            let Some(files) = files.upgrade() else { return };
            let before = files.revision();
            match told {
                Told::Event(kept) => files.take(kept, cx.shell),
                Told::Ended(Ok(())) => {}
                Told::Ended(Err(reason)) => files.give_up(&reason, cx.shell),
            }
            if files.revision() != before {
                changed(cx);
            }
        });
        self.keeper.replace(Some(keeper));
    }

    /// Follows the files no more. What the window has changed is still written.
    pub(crate) fn stop(&self) {
        let Some(keeper) = self.keeper.take() else {
            return;
        };
        for (path, file) in &*self.files.borrow() {
            if let (Some((written, count)), Some(Ok(text))) = (&file.written, &file.text)
                && *count < file.changes.len()
            {
                // These changes were waiting for the earlier ones.
                keeper.send(Rewrite {
                    path: path.clone(),
                    from: Some(written.clone()),
                    text: text.clone(),
                });
            }
        }
    }

    /// The text of a file with the changes of the window. `None` without a file.
    pub fn text(&self, path: &Path) -> Option<Text> {
        self.files.borrow().get(path)?.text.clone()
    }

    /// The files in a folder with their texts, by name.
    pub fn in_folder(&self, folder: &Path) -> Vec<(PathBuf, Text)> {
        (self.files.borrow().iter())
            .filter(|(path, _)| path.parent() == Some(folder))
            .filter_map(|(path, file)| Some((path.clone(), file.text.clone()?)))
            .collect()
    }

    /// Is another number after each change of a text.
    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    fn advance(&self) {
        self.revision.set(self.revision.get() + 1);
    }

    /// Changes the text of a file that is followed, which is made if there is none.
    ///
    /// This counts at once. If the file cannot be written, the user is told and the
    /// change is taken back. If another program changes the file meanwhile, `change`
    /// is called once more with that text.
    pub fn change(
        &self,
        path: &Path,
        change: impl Fn(Option<&str>) -> Result<String, String> + 'static,
    ) -> Result<(), String> {
        let is_kept = (self.keeper.borrow().as_ref()).is_some_and(Running::is_running);
        if !is_kept {
            return Err("nothing writes this file any more".into());
        }
        let text = self.text(path).transpose()?;
        let changed = change(text.as_deref())?;
        if text.as_ref() == Some(&changed) {
            return Ok(());
        }
        let mut files = self.files.borrow_mut();
        let file = files.entry(path.to_owned()).or_default();
        file.text = Some(Ok(changed));
        file.changes.push(Box::new(change));
        self.write(path, file);
        self.advance();
        Ok(())
    }

    /// Has the changes of a file written, unless earlier ones still are.
    fn write(&self, path: &Path, file: &mut ConfigFile) {
        if file.written.is_some() || file.changes.is_empty() {
            return;
        }
        if let (Some(Ok(text)), Some(keeper)) = (&file.text, &*self.keeper.borrow()) {
            keeper.send(Rewrite {
                path: path.to_owned(),
                from: file.disk.clone().and_then(Result::ok),
                text: text.clone(),
            });
            file.written = Some((text.clone(), file.changes.len()));
        }
    }

    /// Takes over what the work tells.
    fn take(&self, kept: Kept, shell: &mut Shell) {
        match kept {
            Kept::Texts(texts) => {
                for (path, reason) in self.take_texts(texts) {
                    tell_unwritten(&path, &reason, shell);
                }
            }
            Kept::Rewritten(path, result) => {
                if let Err(reason) = self.take_written(&path, result) {
                    tell_unwritten(&path, &reason, shell);
                }
            }
            Kept::Unwatched(reason) => tell_unwatched(&reason, shell),
        }
    }

    /// Takes over new texts of the disk. Returns the files with changes that are not
    /// possible there, and why.
    fn take_texts(&self, texts: BTreeMap<PathBuf, Option<Text>>) -> Vec<(PathBuf, String)> {
        let mut files = self.files.borrow_mut();
        let (mut is_changed, mut refused) = (false, Vec::new());
        for (path, text) in texts {
            let file = files.entry(path.clone()).or_default();
            let former = file.text.clone();
            file.disk = text;
            refused.extend(file.redo().into_iter().map(|reason| (path.clone(), reason)));
            is_changed |= file.text != former;
        }
        if is_changed {
            self.advance();
        }
        refused
    }

    /// Takes over what became of a text that was to be written, and has the next one
    /// written. Returns why nothing could be.
    fn take_written(&self, path: &Path, result: Result<(), NotWritten>) -> Result<(), String> {
        let mut files = self.files.borrow_mut();
        let file = files.entry(path.to_owned()).or_default();
        let Some((text, count)) = file.written.take() else {
            return Ok(());
        };
        match result {
            Ok(()) => {
                file.disk = Some(Ok(text));
                file.changes.drain(..count);
            }
            // The other text was told before this, and has the changes by now.
            Err(NotWritten::Changed) => {}
            Err(NotWritten::Failed(reason)) => {
                file.changes.clear();
                file.text.clone_from(&file.disk);
                self.advance();
                return Err(reason);
            }
        }
        self.write(path, file);
        Ok(())
    }

    /// Takes back all changes that nobody writes any more.
    fn give_up(&self, reason: &str, shell: &mut Shell) {
        tell_unwatched(reason, shell);
        for (path, file) in &mut *self.files.borrow_mut() {
            if !file.changes.is_empty() {
                file.changes.clear();
                file.text.clone_from(&file.disk);
                self.advance();
                tell_unwritten(path, reason, shell);
            }
        }
    }
}

fn tell_unwatched(reason: &str, shell: &mut Shell) {
    let message = format!("Settings files are not watched for changes: {reason}");
    shell.output().append(message, Tone::Warning);
}

fn tell_unwritten(path: &Path, reason: &str, shell: &mut Shell) {
    shell.report_failure(format!("Cannot change {}: {reason}", path.display()));
}
