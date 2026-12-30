//! The texts as the window has them.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::{files::Files, work::Told};

use super::{
    Text, TextsAt,
    keep::{Keep, KeepTexts, Kept, NotWritten, Rewrite, read_all, unwritten},
};
use crate::{
    CommandContext, Shell, Tone,
    host::{Host, Running},
};

/// Makes a new text from the one that a file has, if there is a file, or tells why
/// that is not possible.
type Change = Box<dyn Fn(Option<&str>) -> Result<String, String>>;

type Then = Box<dyn FnOnce(&mut CommandContext<'_>)>;

/// Is called when a change that counted already is taken back.
type TakenBack = Then;

/// The texts of configuration files that belong together.
#[derive(Default)]
pub struct ConfigFiles {
    wanted: RefCell<Vec<TextsAt>>,
    files: RefCell<BTreeMap<PathBuf, ConfigFile>>,
    revision: Cell<u64>,
    keeper: RefCell<Option<Running<Keep>>>,
    /// How many texts the keeper has to write and has not told of yet.
    rewrites: Cell<usize>,
    /// How many times the files are still to be read.
    looks: Cell<usize>,
    /// What goes on after that.
    waiting: RefCell<Vec<Then>>,
}

/// A file as the window sees it. A text that is `None` says that there is no file.
#[derive(Default)]
struct ConfigFile {
    /// What the disk has, as far as the window knows.
    disk: Option<Text>,
    /// The same with all changes.
    text: Option<Text>,
    /// What the window has changed and the disk does not have yet.
    changes: Vec<(Change, TakenBack)>,
    /// The text that is being written, and how many of the changes it has.
    written: Option<(String, usize)>,
}

impl ConfigFile {
    /// Makes the changes once more, in the text that the disk has now. Gives up those
    /// that are not possible there, and returns the reasons, the latest first.
    fn redo(&mut self) -> Vec<(String, TakenBack)> {
        let mut refused = Vec::new();
        self.text.clone_from(&self.disk);
        for (change, taken_back) in std::mem::take(&mut self.changes) {
            let changed = match &self.text {
                Some(Err(reason)) => Err(reason.clone()),
                Some(Ok(text)) => change(Some(text)),
                None => change(None),
            };
            match changed {
                Ok(changed) => {
                    self.text = Some(Ok(changed));
                    self.changes.push((change, taken_back));
                }
                Err(reason) => refused.push((reason, taken_back)),
            }
        }
        refused.reverse();
        refused
    }

    /// Gives up all changes. Returns what is to be called for them, the latest first.
    fn take_back(&mut self) -> Vec<TakenBack> {
        self.written = None;
        self.text.clone_from(&self.disk);
        let changes = self.changes.drain(..).rev();
        changes.map(|(_, taken_back)| taken_back).collect()
    }

    /// The changes that wait for earlier ones.
    fn rest(&self, path: &Path) -> Option<Rewrite> {
        let (written, count) = self.written.as_ref()?;
        let text = self.text.as_ref()?.as_ref().ok()?;
        (*count < self.changes.len()).then(|| Rewrite {
            path: path.to_owned(),
            from: Some(written.clone()),
            text: text.clone(),
        })
    }
}

impl ConfigFiles {
    /// Has these files followed as well. This counts from the next start on.
    pub(crate) fn want(&self, texts: TextsAt) {
        self.wanted.borrow_mut().push(texts);
    }

    /// Follows one more file from now on. `text` is what it had a moment ago, or `None`
    /// if there was no file.
    pub fn follow(&self, path: &Path, text: Option<String>) {
        self.want(TextsAt::File(path.to_owned()));
        let disk = text.clone().map(Ok);
        let file = ConfigFile {
            text: disk.clone(),
            disk,
            ..ConfigFile::default()
        };
        self.files.borrow_mut().insert(path.to_owned(), file);
        self.advance();
        if let Some(keeper) = &*self.keeper.borrow() {
            keeper.send(Keep::Follow(path.to_owned(), text));
        }
    }

    /// Follows a file no more that [`Self::follow`] was called for. What the window has
    /// changed is still written.
    pub fn forget(&self, path: &Path) {
        let wanted = TextsAt::File(path.to_owned());
        self.wanted.borrow_mut().retain(|it| *it != wanted);
        let file = self.files.borrow_mut().remove(path);
        if let Some(keeper) = &*self.keeper.borrow() {
            if let Some(rest) = file.and_then(|file| file.rest(path)) {
                self.rewrite(keeper, rest);
            }
            keeper.send(Keep::Forget(path.to_owned()));
        }
        self.advance();
    }

    /// Reads all files at once, for a window that is not open yet.
    pub(crate) fn read(&self, files: &Files) {
        let texts = read_all(files, &self.wanted.borrow());
        let texts = texts.into_iter().map(|(path, text)| (path, Some(text)));
        self.take_texts(texts.collect());
    }

    /// Follows the files until this is dropped or stopped. `changed` is called
    /// whenever one has another text without the window having changed it.
    pub fn start(
        self: &Rc<Self>,
        host: &Host,
        changed: impl Fn(&mut CommandContext<'_>) + 'static,
    ) {
        let keep = KeepTexts {
            wanted: self.wanted.borrow().clone(),
            known: self.known(),
        };
        let files = Rc::downgrade(self);
        let keeper = host.start(keep, move |told, cx| {
            let Some(files) = files.upgrade() else { return };
            let before = files.revision();
            match told {
                Told::Event(kept) => files.take(kept, cx),
                Told::Ended(Ok(())) => {}
                Told::Ended(Err(reason)) => files.give_up(&reason, cx),
            }
            if files.revision() != before {
                changed(cx);
            }
            if !files.is_looking() {
                let waiting = files.waiting.take();
                waiting.into_iter().for_each(|then| then(cx));
            }
        });
        self.keeper.replace(Some(keeper));
    }

    /// Has all files read again now, because one of them was just written.
    pub fn look(&self) {
        if (self.keeper.borrow().as_ref()).is_some_and(|keeper| keeper.send(Keep::Look)) {
            self.looks.set(self.looks.get() + 1);
        }
    }

    /// Whether [`Self::look`] was called and not all is known yet that it leads to.
    pub fn is_looking(&self) -> bool {
        self.looks.get() > 0
    }

    /// Calls `then` once [`Self::is_looking`] is not true, which can be now.
    pub fn when_looked(
        &self,
        cx: &mut CommandContext<'_>,
        then: impl FnOnce(&mut CommandContext<'_>) + 'static,
    ) {
        if self.is_looking() {
            self.waiting.borrow_mut().push(Box::new(then));
        } else {
            then(cx);
        }
    }

    /// Follows the files no more. What the window has changed is still written.
    pub fn stop(&self) {
        let Some(keeper) = self.keeper.take() else {
            return;
        };
        for (path, file) in &*self.files.borrow() {
            if let Some(rest) = file.rest(path) {
                self.rewrite(&keeper, rest);
            }
        }
        // Without a change, nothing can be lost with it.
        if self.rewrites.take() == 0 {
            keeper.dismiss();
        }
    }

    /// Has a text written.
    fn rewrite(&self, keeper: &Running<Keep>, rewrite: Rewrite) {
        self.rewrites.set(self.rewrites.get() + 1);
        keeper.send(Keep::Rewrite(rewrite));
    }

    /// The texts that the disk has, as far as the window knows.
    fn known(&self) -> BTreeMap<PathBuf, Text> {
        (self.files.borrow().iter())
            .filter_map(|(path, file)| Some((path.clone(), file.disk.clone()?)))
            .collect()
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
        self.change_or(path, change, |_| {})
    }

    /// Does the same, and calls `taken_back` when the change is taken back. This is
    /// called for later changes first.
    pub fn change_or(
        &self,
        path: &Path,
        change: impl Fn(Option<&str>) -> Result<String, String> + 'static,
        taken_back: impl FnOnce(&mut CommandContext<'_>) + 'static,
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
        file.changes.push((Box::new(change), Box::new(taken_back)));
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
            let rewrite = Rewrite {
                path: path.to_owned(),
                from: file.disk.clone().and_then(Result::ok),
                text: text.clone(),
            };
            self.rewrite(keeper, rewrite);
            file.written = Some((text.clone(), file.changes.len()));
        }
    }

    /// Takes over what the work tells.
    fn take(&self, kept: Kept, cx: &mut CommandContext<'_>) {
        match kept {
            Kept::Texts(texts) => {
                for (path, reason, taken_back) in self.take_texts(texts) {
                    tell_unwritten(&path, &reason, cx.shell);
                    taken_back(cx);
                }
            }
            Kept::Rewritten(path, result) => {
                self.rewrites.set(self.rewrites.get().saturating_sub(1));
                if let Err((reason, taken_back)) = self.take_written(&path, result) {
                    tell_unwritten(&path, &reason, cx.shell);
                    taken_back.into_iter().for_each(|taken_back| taken_back(cx));
                }
            }
            Kept::Looked => self.looks.set(self.looks.get().saturating_sub(1)),
        }
    }

    /// Takes over new texts of the disk. Returns the files with changes that are not
    /// possible there, and why.
    fn take_texts(
        &self,
        texts: BTreeMap<PathBuf, Option<Text>>,
    ) -> Vec<(PathBuf, String, TakenBack)> {
        let mut files = self.files.borrow_mut();
        let (mut is_changed, mut refused) = (false, Vec::new());
        let wanted = self.wanted.borrow();
        let texts = (texts.into_iter()).filter(|(path, _)| wanted.iter().any(|it| it.has(path)));
        for (path, text) in texts {
            let file = files.entry(path.clone()).or_default();
            let former = file.text.clone();
            file.disk = text;
            let given_up = file.redo().into_iter();
            refused.extend(given_up.map(|(reason, taken_back)| (path.clone(), reason, taken_back)));
            is_changed |= file.text != former;
        }
        if is_changed {
            self.advance();
        }
        refused
    }

    /// Takes over what became of a text that was to be written, and has the next one
    /// written. Returns why nothing could be.
    fn take_written(
        &self,
        path: &Path,
        result: Result<(), NotWritten>,
    ) -> Result<(), (String, Vec<TakenBack>)> {
        let mut files = self.files.borrow_mut();
        let Some(file) = files.get_mut(path) else {
            // The window follows the file no more, so nothing is changed once more.
            return result.map_err(|problem| (problem.reason(), Vec::new()));
        };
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
                let taken_back = file.take_back();
                self.advance();
                return Err((reason, taken_back));
            }
        }
        self.write(path, file);
        Ok(())
    }

    /// Takes back all changes that nobody writes any more.
    fn give_up(&self, reason: &str, cx: &mut CommandContext<'_>) {
        self.looks.set(0);
        self.rewrites.set(0);
        tell_unwatched(reason, cx.shell);
        let mut given_up = Vec::new();
        for (path, file) in &mut *self.files.borrow_mut() {
            if !file.changes.is_empty() {
                given_up.extend(file.take_back());
                self.advance();
                tell_unwritten(path, reason, cx.shell);
            }
        }
        given_up.into_iter().for_each(|taken_back| taken_back(cx));
    }
}

impl Drop for ConfigFiles {
    fn drop(&mut self) {
        self.stop();
    }
}

fn tell_unwatched(reason: &str, shell: &mut Shell) {
    let message = format!("Settings files are not watched for changes: {reason}");
    shell.output().append(message, Tone::Warning);
}

fn tell_unwritten(path: &Path, reason: &str, shell: &mut Shell) {
    shell.report_failure(unwritten(path, reason));
}

impl TextsAt {
    /// Whether the text of the file at `path` is wanted.
    fn has(&self, path: &Path) -> bool {
        match self {
            Self::File(file) => file == path,
            Self::Folder {
                path: folder,
                extension,
            } => {
                path.parent() == Some(folder)
                    && path.extension().is_some_and(|it| it == extension.as_str())
            }
        }
    }
}
