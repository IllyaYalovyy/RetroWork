//! Chooses a path on the computer that has the projects.
//!
//! The dialogs of the desktop only know the files of the user's own computer. This list
//! stands in for them when the projects are elsewhere. Its field has a path. The rows are
//! what the folder before the last slash has, as far as it fits to the rest.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::{
    files::Kind,
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    ChooserModel, ChooserRow, CommandContext, CommandError, FocusTarget, PathRequest, RowKind,
    Shell, Typed, ViewContent, ViewEvent, ViewId, ViewProvider, host::Running,
    palette::matching_names,
};

/// The list, while the user chooses.
pub(crate) const VIEW_PATHS: &str = "workbench.paths";

/// Tells what a folder has.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ListFolder(PathBuf);

/// A name in a folder. One that is no text cannot be chosen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Listed {
    name: String,
    is_folder: bool,
}

impl Question for ListFolder {
    const NAME: &'static str = "list a folder to choose from";
    type Answer = Result<Vec<Listed>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let entries = files.read_dir(&self.0).map_err(|error| error.to_string())?;
        let mut listed: Vec<_> = (entries.flatten())
            .filter_map(|entry| {
                let name = entry.name.into_string().ok()?;
                let is_folder = match entry.kind {
                    Kind::Folder => true,
                    Kind::Link => files.is_dir(&self.0.join(&name)),
                    _ => false,
                };
                Some(Listed { name, is_folder })
            })
            .collect();
        listed.sort_by_cached_key(|listed| (!listed.is_folder, listed.name.to_lowercase()));
        Ok(listed)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// What a row does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Offer {
    /// Puts this text into the field, so that the list goes to another folder.
    Go(String),
    /// Chooses the path.
    Choose(PathBuf),
}

/// Asks for paths. The core module has one.
#[derive(Default)]
pub(crate) struct PathList(RefCell<List>);

#[derive(Default)]
struct List {
    request: Option<PathRequest>,
    /// What stands in the field, and how often the list has put something there.
    typed: String,
    changes: u64,
    /// Folders that begin with `~` are below this one.
    home: PathBuf,
    folder: PathBuf,
    entries: Vec<Listed>,
    reading: Option<Running>,
    /// Enter was pressed before the folder was read, so that the first row is meant.
    takes_first: bool,
    /// Why the folder cannot be read.
    problem: Option<String>,
    offers: Vec<Offer>,
    rows: Rc<Vec<ChooserRow>>,
}

impl List {
    /// The folder before the last slash of the typed path, and what follows it.
    fn split(&self) -> (PathBuf, &str) {
        let end = self.typed.rfind('/').map_or(0, |slash| slash + 1);
        let (folder, rest) = self.typed.split_at(end);
        let folder = self.home.join(folder.strip_prefix("~/").unwrap_or(folder));
        // Without the slash at the end.
        (folder.components().collect(), rest)
    }

    /// The text for a name in a folder, with `~` for the home folder.
    fn text(&self, folder: &Path, name: &str) -> String {
        // The home folder can be unknown.
        let below = (self.home.parent()).and_then(|_| folder.strip_prefix(&self.home).ok());
        let folder = match below {
            Some(below) => Path::new("~").join(below),
            None => folder.to_owned(),
        };
        let folder = folder.display().to_string();
        format!("{}/{name}", folder.trim_end_matches('/'))
    }

    /// The name that a file gets, if the user wants a new one.
    fn new_name(&self) -> Option<&str> {
        match &self.request {
            Some(PathRequest::New(request)) => Some(&request.name),
            Some(PathRequest::Save(request)) => Some(&request.name),
            _ => None,
        }
    }

    /// Fills the rows with what fits to the typed path.
    fn update(&mut self) {
        let (folder, rest) = self.split();
        let entries = &self.entries;
        let wants_folder = matches!(self.request, Some(PathRequest::Folder(_)));
        let row = |label: &str, note: &str, letters, is_folder| ChooserRow {
            label: label.into(),
            note: note.into(),
            letters,
            kind: Some(if is_folder {
                RowKind::Folder
            } else {
                RowKind::File
            }),
            ..ChooserRow::default()
        };
        let mut rows = Vec::new();
        let go = |folder: &Path| Offer::Go(self.text(folder, self.new_name().unwrap_or_default()));
        if wants_folder && rest.is_empty() && self.problem.is_none() {
            let name = folder.file_name().unwrap_or(folder.as_os_str());
            let label = name.to_string_lossy();
            let choice = row(&label, "this folder", Vec::new(), true);
            rows.push((Offer::Choose(folder.clone()), choice));
        }
        let is_read = self.reading.is_none() && self.problem.is_none();
        if self.new_name().is_some() && !rest.is_empty() && is_read {
            let found = entries.iter().find(|listed| listed.name == rest);
            let note = match (found, &self.request) {
                (None, _) => Some("new file"),
                (Some(listed), _) if listed.is_folder => None,
                // Its command asks before anything is lost.
                (_, Some(PathRequest::Save(_))) => Some("replace this file"),
                _ => Some("exists already"),
            };
            let path = Offer::Choose(folder.join(rest));
            rows.extend(note.map(|note| (path, row(rest, note, Vec::new(), false))));
        }
        let fits = |listed: &&Listed| {
            (listed.is_folder || !wants_folder)
                && (rest.starts_with('.') || !listed.name.starts_with('.'))
        };
        let listed: Vec<_> = entries.iter().filter(fits).collect();
        let names = listed.iter().map(|listed| listed.name.as_str());
        for found in matching_names(names, rest) {
            let listed = listed[found.index];
            let path = folder.join(&listed.name);
            let offer = match (listed.is_folder, self.new_name()) {
                (true, _) => go(&path),
                // It stands there already as the name of the new file.
                (false, Some(_)) if listed.name == rest => continue,
                (false, Some(_)) => Offer::Go(self.text(&folder, &listed.name)),
                (false, None) => Offer::Choose(path),
            };
            rows.push((
                offer,
                row(&listed.name, "", found.letters, listed.is_folder),
            ));
        }
        if let Some(parent) = folder.parent().filter(|_| rest.is_empty()) {
            let up = row("..", "the folder above", Vec::new(), true);
            rows.push((go(parent), up));
        }
        let (offers, rows) = rows.into_iter().unzip();
        (self.offers, self.rows) = (offers, Rc::new(rows));
    }
}

impl PathList {
    /// Shows the list for a request, and gives its command what the user chooses.
    pub(crate) fn open(self: &Rc<Self>, request: PathRequest, cx: &mut CommandContext<'_>) {
        let home = cx.shell.computer().home.as_deref();
        let mut list = List {
            changes: self.0.borrow().changes + 1,
            home: home.unwrap_or(Path::new("/")).to_owned(),
            ..List::default()
        };
        let active = cx.shell.named_folders().active.as_deref();
        let (folder, name) = match &request {
            PathRequest::New(request) => (&*request.directory, &*request.name),
            PathRequest::Save(request) => (&*request.directory, &*request.name),
            // Projects often lie side by side.
            PathRequest::Folder(_) => {
                let beside = active.and_then(Path::parent);
                (beside.unwrap_or(&list.home), "")
            }
            PathRequest::File(_) => (active.unwrap_or(&list.home), ""),
            PathRequest::Name(_) => return,
        };
        let typed = list.text(folder, name);
        list.request = Some(request);
        self.0.replace(list);
        self.go(typed, cx);
        cx.shell.show_view(ViewId::literal(VIEW_PATHS));
        cx.shell
            .request_focus(FocusTarget::ViewInput(ViewId::literal(VIEW_PATHS)));
    }

    /// Follows the text in the field.
    fn go(self: &Rc<Self>, typed: String, cx: &mut CommandContext<'_>) {
        let mut list = self.0.borrow_mut();
        list.typed = typed;
        list.takes_first = false;
        let (folder, _) = list.split();
        if list.folder != folder {
            let paths = Rc::clone(self);
            list.reading = Some(cx.services.host().ask(
                ListFolder(folder.clone()),
                move |entries, cx| {
                    let mut list = paths.0.borrow_mut();
                    list.reading = None;
                    match entries {
                        Ok(entries) => list.entries = entries,
                        Err(reason) => list.problem = Some(reason),
                    }
                    list.update();
                    let is_awaited = list.takes_first;
                    drop(list);
                    if is_awaited {
                        paths.take(0, cx);
                    }
                },
            ));
            list.folder = folder;
            list.entries.clear();
            list.problem = None;
        }
        list.update();
    }

    /// Takes the first row for this text, as soon as there is one.
    fn submit(self: &Rc<Self>, typed: String, cx: &mut CommandContext<'_>) {
        self.go(typed, cx);
        let mut list = self.0.borrow_mut();
        list.takes_first = list.reading.is_some();
        let is_read = !list.takes_first;
        drop(list);
        if is_read {
            self.take(0, cx);
        }
    }

    /// Does what a row offers.
    fn take(self: &Rc<Self>, row: usize, cx: &mut CommandContext<'_>) {
        let offer = self.0.borrow().offers.get(row).cloned();
        match offer {
            Some(Offer::Go(text)) => {
                self.0.borrow_mut().changes += 1;
                self.go(text, cx);
            }
            Some(Offer::Choose(path)) => self.choose(&path, cx),
            None => {}
        }
    }

    /// Gives the path to the command that asked for one.
    fn choose(&self, path: &Path, cx: &mut CommandContext<'_>) {
        let Some(request) = self.0.borrow_mut().request.take() else {
            return;
        };
        cx.shell.close_dialog();
        let path = path.display().to_string();
        let (command, args) = match request {
            PathRequest::Folder(mut request) => {
                request.args.insert("directory".into(), path.into());
                (request.command, request.args.into())
            }
            PathRequest::File(command) => (command, json!({ "path": path })),
            PathRequest::New(request) => (request.command, json!({ "path": path })),
            PathRequest::Save(request) => (
                request.command,
                json!({ "document": request.document, "path": path }),
            ),
            PathRequest::Name(_) => return,
        };
        cx.shell.run_command(command, Some(args));
    }
}

/// The list as a view.
pub(crate) struct PathListView(pub(crate) Rc<PathList>);

impl ViewProvider for PathListView {
    fn content(&self, _: &Shell) -> ViewContent {
        let list = self.0.0.borrow();
        let folder = list.folder.display();
        let (empty_hint, summary) = match (&list.problem, &list.reading) {
            (Some(reason), _) => (format!("Cannot read {folder}: {reason}"), String::new()),
            (_, Some(_)) => ("Reading the folder…".into(), format!("Reading {folder}…")),
            _ => (format!("Nothing in {folder} fits"), folder.to_string()),
        };
        ViewContent::Chooser(ChooserModel {
            placeholder: "A path".into(),
            rows: Rc::clone(&list.rows),
            busy: list.reading.is_some(),
            empty_hint,
            summary,
            typed: Some(Typed {
                change: list.changes,
                text: list.typed.clone(),
            }),
            action: Some(match &list.request {
                Some(PathRequest::Folder(_)) => "Open",
                Some(PathRequest::New(_)) => "Create",
                Some(PathRequest::Save(_)) => "Save",
                _ => "Choose",
            }),
            ..ChooserModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(typed) => self.0.go(typed, cx),
            ViewEvent::RowActivate(row) => self.0.take(row, cx),
            ViewEvent::InputSubmitted(typed) => self.0.submit(typed, cx),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use retrowork_host::files::{FileSystem as _, Memory};

    use super::*;
    use crate::{
        ActivationContext, ActivationError, CommandId, DocumentId, FolderRequest, Module,
        ModuleManifest, NewPathRequest, Platform, SavePathRequest, ViewLocation, ViewTarget,
    };

    fn listed(name: &str) -> Listed {
        let folder = name.strip_suffix('/');
        Listed {
            name: folder.unwrap_or(name).into(),
            is_folder: folder.is_some(),
        }
    }

    /// The rows for a typed path, and what they do.
    fn offers(request: PathRequest, typed: &str) -> Vec<(String, Offer)> {
        let mut list = List {
            request: Some(request),
            typed: typed.into(),
            home: "/home/me".into(),
            entries: ["src/", "target/", ".git/", "main.rs"].map(listed).into(),
            ..List::default()
        };
        list.update();
        let rows = (list.rows.iter()).map(|row| format!("{} {}", row.label, row.note));
        let rows = rows.map(|row| row.trim_end().to_owned());
        rows.zip(list.offers).collect()
    }

    fn folder() -> PathRequest {
        PathRequest::Folder(FolderRequest {
            confirm: "Open".into(),
            command: CommandId::literal("test.open"),
            args: serde_json::Map::new(),
        })
    }

    fn new() -> PathRequest {
        PathRequest::New(NewPathRequest {
            directory: "/work".into(),
            name: "new.rs".into(),
            command: CommandId::literal("test.new"),
        })
    }

    fn save() -> PathRequest {
        PathRequest::Save(SavePathRequest {
            document: DocumentId(1),
            directory: "/work".into(),
            name: "new.rs".into(),
            command: CommandId::literal("test.new"),
        })
    }

    #[test]
    fn a_folder_is_chosen_from_inside() {
        let go = |path: &str| Offer::Go(path.into());
        let row = |label: &str, offer| (label.to_owned(), offer);
        assert_eq!(
            offers(folder(), "/work/"),
            [
                row("work this folder", Offer::Choose("/work".into())),
                row("src", go("/work/src/")),
                row("target", go("/work/target/")),
                row(".. the folder above", go("/")),
            ]
        );
        assert_eq!(
            offers(folder(), "/work/tar"),
            [row("target", go("/work/target/"))]
        );
        assert_eq!(offers(folder(), "~/.g"), [row(".git", go("~/.git/"))]);
        assert_eq!(offers(folder(), "sr"), [row("src", go("~/src/"))]);
        // Its parent and its neighbours have no other name.
        assert_eq!(offers(folder(), "~/").pop().unwrap().1, go("/home/"));
        assert_eq!(offers(folder(), "/home/men/")[1].1, go("/home/men/src/"));
    }

    #[test]
    fn a_file_is_chosen_at_once() {
        let file = || PathRequest::File(CommandId::literal("test.file"));
        let found = offers(file(), "/work/ma");
        assert_eq!(
            found,
            [("main.rs".into(), Offer::Choose("/work/main.rs".into()))]
        );
        let found = offers(file(), "/work/sr");
        assert_eq!(found, [("src".into(), Offer::Go("/work/src/".into()))]);
    }

    #[test]
    fn a_new_file_keeps_its_name_in_another_folder() {
        let found = offers(new(), "/work/new.rs");
        let choice = Offer::Choose("/work/new.rs".into());
        assert_eq!(found, [("new.rs new file".into(), choice)]);
        for (request, note) in [(new(), "exists already"), (save(), "replace this file")] {
            let choice = Offer::Choose("/work/main.rs".into());
            let found = offers(request, "/work/main.rs");
            assert_eq!(found, [(format!("main.rs {note}"), choice)]);
        }
        let found = offers(new(), "/work/");
        assert!(found.contains(&("src".into(), Offer::Go("/work/src/new.rs".into()))));
        let above = ".. the folder above".into();
        assert!(found.contains(&(above, Offer::Go("/new.rs".into()))));
    }

    /// Remembers what the command `test.new` gets.
    struct Takes(Rc<RefCell<Vec<String>>>);

    impl Module for Takes {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.takes", "Takes", semver::Version::new(1, 0, 0))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let taken = Rc::clone(&self.0);
            cx.command(CommandId::literal("test.new"), "New", move |cx| {
                taken.borrow_mut().push(cx.string_arg("path")?.to_owned());
                Ok(())
            })
        }
    }

    #[test]
    fn an_early_enter_waits_for_the_folder() {
        let files = Memory::new();
        files.create_dir_all(Path::new("/work/src")).unwrap();
        files.write(Path::new("/work/src/main.rs"), b"").unwrap();
        let taken = Rc::<RefCell<Vec<_>>>::default();
        let mut platform = Platform::builder()
            .files(Arc::new(files))
            .module(Takes(Rc::clone(&taken)))
            .build();
        platform.choose_path(new());
        let view = ViewTarget::View(ViewId::literal(VIEW_PATHS));
        let send = |platform: &mut Platform, event| platform.view_event(&view, event).unwrap();
        let enter = |path: &str| ViewEvent::InputSubmitted(path.into());

        // Only a name that can be there is taken.
        send(&mut platform, enter("/nowhere/new.rs"));
        platform.settle(Duration::from_secs(20));
        send(&mut platform, enter("/work/src/ma"));
        // The user thinks better of it.
        send(
            &mut platform,
            ViewEvent::FilterChanged("/work/src/m".into()),
        );
        platform.settle(Duration::from_secs(20));
        send(&mut platform, enter("/work/other.rs"));
        assert_eq!(*taken.borrow(), [""; 0]);
        assert!(platform.shell().active_view(ViewLocation::Dialog).is_some());

        platform.settle(Duration::from_secs(20));
        assert_eq!(*taken.borrow(), ["/work/other.rs"]);
        assert!(platform.shell().active_view(ViewLocation::Dialog).is_none());
    }
}
